//! Cold canonical registration, rooted rendezvous and scoped stopped collection.
//! Running authority admits rooted cons and sealed hash-table allocation.
//! The serial inline iterator remains the Sim representation. The overlap executor
//! is `restricted_lisp`, compiled for tests and `test-support`. Evaluator boot
//! stays in the core shell; this crate must not name that upper layer in the
//! dependency build.
//! Production still has no public Lisp overlap entry.
//!
//! An era owns the actual World Baton and the quiescent heap loan. Only a
//! metadata permit crosses a thread boundary; owner buffers are built there.
//! Unfinished teardown retains both authority and backing instead of returning
//! a usable serial World after an abandoned owner.
#![allow(dead_code)]

mod admission;
#[cfg(any(
    test,
    all(feature = "test-support", not(feature = "gc-memory-telemetry"))
))]
mod admission_probe;
#[cfg(all(
    any(test, feature = "test-support"),
    not(feature = "gc-memory-telemetry")
))]
pub(crate) use admission_probe::{
    AdmissionProbeCase, install_admission_probe_runner, run_admission_probe_control,
    run_admission_probe_test,
};
mod authority_word;
mod collection;
mod cons_allocation;
mod numeric_allocation;
pub use numeric_allocation::{NumericAllocError, NumericClass};
mod cons_catalog;
mod construction;
#[cfg(feature = "test-support")]
pub(crate) use construction::run_construction_nmjit_test;
#[cfg(not(feature = "test-support"))]
mod execution;
#[cfg(feature = "test-support")]
pub mod execution;
#[cfg(any(test, feature = "test-support"))]
pub(crate) mod test_fences;
pub(crate) use execution::EraCoreExecutionExt;
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) use symbol_authority::{
    EraCoreHofExt, EraCoreUnaryExt, RunAccessHofExt, RunAccessUnaryExt,
};
pub(super) mod facade;
pub use execution::ParallelExecutionAdmission;
#[doc(hidden)]
pub use execution::{
    CellRead, CellReadError, ExecutionActivation, HofError, HofScratch, HofSingleton,
    ImmediateResult, ImmediateResultError,
};
mod wrappers;
pub(crate) use wrappers::EraFinishFailure;
pub use wrappers::ParallelHeapEra;
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub use wrappers::RetainedAuthority;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use wrappers::{
    ProofEra as GenericProofEra, ProofEraFinishFailure as GenericProofEraFinishFailure,
};
mod keeper;
#[doc(hidden)]
pub use keeper::EraKeeper;
#[doc(hidden)]
pub use keeper::{FrozenFunctionRoots, FrozenLegacyRoots};
mod world_loan;
// `cfg(test)` alone leaves these types `pub(crate)`. A `pub use` in that
// build is rejected. Eval tests see them through `test-support`, which also
// makes the types and this module public.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use world_loan::retained::{
    OwnerRecoveryError, RetainedEraOwner, RetainedOwnerRecoveryFailure,
};
#[doc(hidden)]
pub use world_loan::{EraWorldLoan, SymbolRootDesignators, WorldIdentity, WorldLoan};
mod entry_image;
mod gate;
use entry_image::EntryImageSlot;
#[cfg(not(feature = "test-support"))]
mod image;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod image;
mod native_extent;
mod root_slot;
mod run_slice;
mod table_allocation;
mod table_authority;
mod weak_policy;
pub(in crate::tagged::gc) use collection::supported as preflight_era_supported;
pub use collection::{CollectionError, CollectionReport, MinorCollectionError};
use gate::RegistryGuard;
pub use root_slot::OwnerRootSlot;
pub use run_slice::RunSlice;
pub use run_slice::SliceRoot;
#[cfg(all(
    feature = "test-support",
    not(test),
    not(feature = "gc-memory-telemetry")
))]
pub(crate) mod c5_intern_testkit;
pub(crate) mod custody_brand;
mod rendezvous;
mod summaries;
#[cfg(not(feature = "test-support"))]
mod symbol_authority;
#[cfg(feature = "test-support")]
pub mod symbol_authority;
#[cfg(any(test, feature = "test-support"))]
pub mod symbol_functions;
#[cfg(test)]
#[cfg(not(feature = "test-support"))]
mod symbol_globals;
#[cfg(feature = "test-support")]
pub mod symbol_globals;
mod symbol_intern;
pub use symbol_authority::FunctionCallCache;
#[cfg(any(test, feature = "test-support"))]
pub use symbol_authority::FunctionOpKind;
pub use symbol_authority::SymbolMut;
pub(crate) use symbol_authority::SymbolReadToken;
pub use symbol_authority::SymbolRef;
#[doc(hidden)]
pub use symbol_authority::SymbolWriteToken;
pub use symbol_authority::{
    FunctionActivation, FunctionError, FunctionSelection, KeeperSymbols, PlainSymbolBacking,
    SymbolHandle,
};
pub use symbol_authority::{FunctionStep, GlobalError, InitialInternError};
mod token;
// The extent API ships ahead of its first production call site (the Green
// mutex/condition release points); the re-export is for that integration.
pub use native_extent::NativeReturn;
#[allow(unused_imports)]
pub use native_extent::NativeRoots;
pub use rendezvous::Rendezvous;
pub use rendezvous::ResumeGcImage;
pub(in crate::tagged::gc) use rendezvous::TraceWitness;
pub use rendezvous::{AllStopped, Mode, Phase, PollOutcome, RendezvousError, Request, Snapshot};
pub use rendezvous::{AllStoppedFailure, ResumeGcImageFailure, RootedRetireFailure, SerialGrant};
#[doc(hidden)]
pub use rendezvous::{EraGraceReceipt, SymbolTableGraceReclaim};
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) use rendezvous::{OwnerRootAdmission, StoppedRootAdmission};
#[cfg(any(test, feature = "test-support"))]
pub use rendezvous::{RetireOutcome, max_retained_root_batches_for_test, retire_outcomes_for_test};
pub use rendezvous::{RingClient, SerialClient};
pub use rendezvous::{StopAttempt, StopPending};

pub use summaries::{RegistrationCensus, StoppedSummaries};
pub use table_authority::KeeperTableMut;
pub use table_authority::SealedTableAccess;
pub use table_authority::TableMut;
pub use table_authority::TableRef;
pub use token::MutatorPermit;
pub use token::OwnerPublication;
pub use token::{Mutator, RunAccess};
pub use token::{MutatorFinishFailure, MutatorStartFailure, YoungWorkerLoan};

use admission::{AdmissionWord, PhaseLine, admissions_quiescent};
use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
use std::num::NonZeroU64;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::ThreadId;

use rustc_hash::FxHashMap;

use super::young_registry::{YoungBlockLog, YoungRegistrationId, YoungRegistryError};
use super::{HeapIdentity, QuiescentCollector};

/// VIS row: copied entry-image presence for the re-homed native-extent oracle.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn entry_image_present_for_test(entry: &MutatorEntry) -> Result<bool, RendezvousError> {
    rendezvous::entry_state(entry).map(|state| state.image.is_some())
}

/// VIS row: copied entry image epoch for the re-homed native-extent oracle.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn entry_image_epoch_for_test(entry: &MutatorEntry) -> Result<u64, RendezvousError> {
    rendezvous::entry_state(entry).map(|state| state.rendezvous.image_epoch)
}
use image::{ImageError, OwnerGcState, PublishedGcImage, RestoreImageFailure};
use weak_policy::WeakSweepPermit;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistrationError {
    WrongHeap,
    WrongOwner,
    StaleRegistration,
    DuplicateOwner,
    /// The call ran on the wrong thread. Also: the keeper asked the era for
    /// stopped summaries while it holds a stop; under a stop it takes them
    /// through `AllStopped::summaries`, so this is the keeper calling from
    /// the wrong place, not a contention to retry.
    WrongThread,
    Poisoned,
    Busy,
    /// A live owner-cons lease. Cleared only by collection or an explicit return.
    OwnerReserveHeld,
    Exhausted,
    Capacity,
    OutstandingLoan,
    OpenRegion,
    ResidualSatb,
    Publication,
    PendingRoots,
    PendingYoung,
}

impl std::fmt::Display for RegistrationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "mutator registration refused: {self:?}")
    }
}
impl std::error::Error for RegistrationError {}

impl From<YoungRegistryError> for RegistrationError {
    fn from(error: YoungRegistryError) -> Self {
        match error {
            YoungRegistryError::WrongHeap => Self::WrongHeap,
            #[cfg(any(test, feature = "test-support"))]
            YoungRegistryError::RegistrationExhausted => Self::Exhausted,
            _ => Self::OutstandingLoan,
        }
    }
}

// Heap/owner pairs and local registration ordinals can recur in a later era.
// A checked generation never does, including for the frozen legacy entry.
static NEXT_REGISTRATION_GENERATION: AtomicU64 = AtomicU64::new(1);
// Process-unique monotonic era identifier for binding `OwnerReservesDrained`
// proofs to one exact `ParallelHeapEra` instance.
static NEXT_ERA_ID: AtomicU64 = AtomicU64::new(1);

/// Sealed, single-use proof that all retired owner cons reserves for one live
/// parallel era have been reclaimed and the heap holds zero live owner cons
/// leases as of `grant_epoch`.
///
/// Minted solely by [`ParallelHeapEra::drain_owner_cons_reserves_for_finish`]
/// on the keeper thread and consumed by [`ParallelHeapEra::finish_drained`].
/// `!Copy + !Clone + !Send + !Sync` and unforgeable outside this module.
#[must_use = "pass OwnerReservesDrained to ParallelHeapEra::finish_drained"]
#[derive(Debug)]
pub struct OwnerReservesDrained {
    era_id: NonZeroU64,
    heap: HeapIdentity,
    grant_epoch: u64,
    _not_send_sync: PhantomData<*const ()>,
}

static_assertions::assert_not_impl_any!(OwnerReservesDrained: Copy, Clone, Send, Sync);

fn issue_generation(counter: &AtomicU64) -> Result<NonZeroU64, RegistrationError> {
    let issued = counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
            next.checked_add(1)
        })
        .map_err(|_| RegistrationError::Exhausted)?;
    NonZeroU64::new(issued).ok_or(RegistrationError::Exhausted)
}

/// Copyable identity, never execution or World authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MutatorKey {
    heap: HeapIdentity,
    world: HeapIdentity,
    owner: u64,
    registration: NonZeroU64,
    generation: NonZeroU64,
}

impl MutatorKey {
    /// VIS row: copied fixture owner tag for the native-extent oracle.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn owner_for_test(self) -> u64 {
        self.owner
    }

    pub fn heap_identity(self) -> HeapIdentity {
        self.heap
    }
    pub fn owner(self) -> u64 {
        self.owner
    }
    pub fn registration(self) -> NonZeroU64 {
        self.registration
    }
    pub fn generation(self) -> NonZeroU64 {
        self.generation
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) enum EntryPhase {
    Frozen,
    Starting,
    Running,
    Published,
    Retiring,
    Retired,
}

struct EntryState {
    phase: EntryPhase,
    owner_thread: Option<ThreadId>,
    publication_generation: u64,
    epoch: u64,
    image: EntryImageSlot,
    run_loan: bool,
    worker_loan: bool,
    readers: usize,
    rendezvous: rendezvous::control::OwnerState,
    roots: Option<crate::tagged::transport::ParallelRootBatchLease>,
    retained_roots: Vec<crate::tagged::transport::ParallelRootBatchLease>,
}

/// Cacheline-isolated per-owner safepoint poll word (`F9`).
///
/// Kept on its own 64-byte cacheline inside [`MutatorEntry`] so hot owner
/// safepoint polls never false-share with `admission`, `keeper_held`, or the
/// entry `state` mutex.
#[repr(align(64))]
struct PollWordLine(AtomicU64);

impl PollWordLine {
    const fn new() -> Self {
        Self(AtomicU64::new(0))
    }
}

/// Stable Send + Sync metadata. It never contains a Context, heap reference,
/// owner-state borrow, or owner-confined SATB buffer.
/// Line-padded so adjacent entries' admission words and the entry mutex
/// never share a cacheline across owners.
#[repr(align(64))]
pub struct MutatorEntry {
    key: MutatorKey,
    young: YoungRegistrationId,
    cancelled_start: AtomicBool,
    /// Owner-written slice admission word (single writer: the owner thread).
    admission: AtomicU64,
    /// Per-owner cacheline-isolated safepoint poll word.
    ///
    /// - Bit 0 ([`Self::POLL_STOP_REQUESTED`]): set by keeper under the
    ///   registry gate after `request_epoch.store(Release)` for frozen entries,
    ///   or on era poison (`poison_with_gate`); cleared by the owning mutator
    ///   under the registry gate + entry lock on resume (`resume.rs`).
    /// - Bit 1 ([`Self::POLL_SIGNAL_PENDING`]): set/cleared under the
    ///   scheduler's `Control.state` lock alongside the per-owner `SignalHint`
    ///   (`thread-signal` delivery, independent of keyboard `C-g`).
    /// - Bit 2 ([`Self::POLL_CLOSING`]): monotonic era-shutdown latch set when
    ///   the open parallel era closes; never cleared.
    /// - Bit 3 ([`Self::POLL_QUIT_PENDING`]): keyboard `C-g` raised while Main
    ///   does not own keyboard quit (`#21794` F5), directing compiled `nmjit`
    ///   loops on parallel owners into their safepoint slow path.
    /// - Bit 4 ([`Self::POLL_EPOCH_ADVANCE`]): set by always-on QSBR/epoch
    ///   reclamation when this owner's pinned epoch lags behind a retiring
    ///   writer (`PVM-ARCHITECTURE.md` r7 §5.5 R1f); cleared by the owner at
    ///   its next safepoint after refreshing its epoch.
    poll_word: PollWordLine,
    /// Set while the stopped keeper holds `state` across a body it runs
    /// (`rendezvous::keeper_hold`). Only the keeper thread writes or reads
    /// it, so a set flag is exactly the keeper's own guard.
    keeper_held: AtomicBool,
    /// Identity (`OwnerEraReserve::identity()`) of the cons reserve book
    /// currently granted to this registration, or `0` when no lease is active.
    /// Written by the keeper under `AllStopped` (or after retire reclaim) and
    /// read lock-free (`Acquire`) by `ClosedBook::verify(&owner, ...)` so an
    /// owner cannot forge a second empty book while its granted book is live.
    active_cons_book_id: AtomicU64,
    state: Mutex<EntryState>,
}

impl std::fmt::Debug for MutatorEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MutatorEntry")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

fn entry_lock_error<T>(error: std::sync::TryLockError<T>) -> RegistrationError {
    match error {
        std::sync::TryLockError::WouldBlock => RegistrationError::Busy,
        std::sync::TryLockError::Poisoned(_) => RegistrationError::Poisoned,
    }
}

impl MutatorEntry {
    /// Bit 0 of [`Self::poll_word`]: stop requested by the keeper (for frozen
    /// entries) or era poisoned. Cleared by the owner under the registry gate
    /// when resuming to `Mode::Running`.
    pub const POLL_STOP_REQUESTED: u64 = 1 << 0;
    /// Bit 1 of [`Self::poll_word`]: a targeted `thread-signal` is pending on
    /// this owner (`Control.state` lock pairs this bit with the per-owner
    /// `SignalHint`).
    pub const POLL_SIGNAL_PENDING: u64 = 1 << 1;
    /// Bit 2 of [`Self::poll_word`]: the open parallel era is closing
    /// (monotonic shutdown latch; never cleared).
    pub const POLL_CLOSING: u64 = 1 << 2;
    /// Bit 3 of [`Self::poll_word`]: keyboard `C-g` raised while Main does not
    /// own keyboard quit (`#21794` F5). Cleared by the owner at its `nmjit`
    /// safepoint before checking `try_claim_quit`.
    pub const POLL_QUIT_PENDING: u64 = 1 << 3;
    /// Bit 4 of [`Self::poll_word`]: always-on QSBR/epoch reclamation asked
    /// this owner to refresh its pinned epoch at its next safepoint
    /// (`PVM-ARCHITECTURE.md` r7 §5.5 R1f).
    pub const POLL_EPOCH_ADVANCE: u64 = 1 << 4;

    pub fn key(&self) -> MutatorKey {
        self.key
    }

    /// Read-only raw pointer to this owner's cacheline-isolated safepoint poll
    /// word (`*const u64`, never `&AtomicU64`).
    ///
    /// # Validity & Ordering
    /// - `MutatorEntry` is always heap-allocated inside `Arc<MutatorEntry>`, so
    ///   the address is stable and valid for as long as any strong
    ///   `Arc<MutatorEntry>` lives (the owner's [`Mutator`] holds one for
    ///   `'era`).
    /// - **Rust callers** MUST read via [`Self::poll_word_load`] or
    ///   `AtomicU64::from_ptr(ptr.cast_mut()).load(Ordering::Acquire)` — NEVER
    ///   a plain Rust read or `read_volatile` racing concurrent atomic writes.
    /// - **JIT-compiled machine code** may perform a plain aligned 64-bit load
    ///   of this address and MUST follow any nonzero observation with a
    ///   synchronizing slow-path call (e.g. [`Mutator::poll`]).
    #[inline(always)]
    pub fn poll_word_ptr(&self) -> *const u64 {
        std::ptr::from_ref(&self.poll_word.0).cast::<u64>()
    }

    /// Acquire load of this owner's safepoint poll word.
    ///
    /// A zero result means no stop or poison has been mirrored for this owner;
    /// any nonzero result directs the caller to the canonical slow path
    /// ([`Mutator::poll`]) under the registry gate.
    #[inline(always)]
    pub fn poll_word_load(&self) -> u64 {
        self.poll_word.0.load(Ordering::Acquire)
    }

    #[inline(always)]
    pub(super) fn stop_requested(&self) -> bool {
        self.poll_word_load() & Self::POLL_STOP_REQUESTED != 0
    }

    #[inline]
    pub(super) fn set_stop_requested(&self) {
        self.poll_word
            .0
            .fetch_or(Self::POLL_STOP_REQUESTED, Ordering::Release);
    }

    #[inline]
    pub(super) fn clear_stop_requested(&self) {
        self.poll_word
            .0
            .fetch_and(!Self::POLL_STOP_REQUESTED, Ordering::AcqRel);
    }

    /// Mirror a targeted `thread-signal` pending on this owner into bit 1 of
    /// [`Self::poll_word`]. Called under `Control.state` lock alongside the
    /// owner's `SignalHint`.
    #[inline]
    #[doc(hidden)]
    pub fn set_signal_pending(&self) {
        self.poll_word
            .0
            .fetch_or(Self::POLL_SIGNAL_PENDING, Ordering::SeqCst);
    }

    /// Clear bit 1 of [`Self::poll_word`] once the targeted `thread-signal`
    /// hint has been cleared under `Control.state` lock.
    #[inline]
    #[doc(hidden)]
    pub fn clear_signal_pending(&self) {
        self.poll_word
            .0
            .fetch_and(!Self::POLL_SIGNAL_PENDING, Ordering::SeqCst);
    }

    /// Latch bit 2 of [`Self::poll_word`] when the open parallel era begins
    /// closing so compiled loops exit promptly. Monotonic; never cleared.
    #[inline]
    #[doc(hidden)]
    pub fn set_closing(&self) {
        self.poll_word
            .0
            .fetch_or(Self::POLL_CLOSING, Ordering::Release);
    }

    /// Mirror a pending keyboard `C-g` into bit 3 of [`Self::poll_word`] so
    /// compiled `nmjit` loops on parallel owners take their safepoint slow
    /// path (`#21794` F5).
    #[inline]
    #[doc(hidden)]
    pub fn set_quit_pending(&self) {
        self.poll_word
            .0
            .fetch_or(Self::POLL_QUIT_PENDING, Ordering::SeqCst);
    }

    /// Clear bit 3 of [`Self::poll_word`] before the owner checks
    /// `try_claim_quit` at its `nmjit` safepoint (`#21794` F5).
    #[inline]
    #[doc(hidden)]
    pub fn clear_quit_pending(&self) {
        self.poll_word
            .0
            .fetch_and(!Self::POLL_QUIT_PENDING, Ordering::SeqCst);
    }

    /// Raise [`Self::POLL_EPOCH_ADVANCE`] on this owner's safepoint poll word
    /// (R1f).
    #[inline]
    pub fn set_epoch_advance(&self) {
        self.poll_word
            .0
            .fetch_or(Self::POLL_EPOCH_ADVANCE, Ordering::Release);
    }

    /// Consume [`Self::POLL_EPOCH_ADVANCE`] on this owner's safepoint poll
    /// word; returns whether it was set.
    #[inline]
    pub fn take_epoch_advance(&self) -> bool {
        (self
            .poll_word
            .0
            .fetch_and(!Self::POLL_EPOCH_ADVANCE, Ordering::AcqRel)
            & Self::POLL_EPOCH_ADVANCE)
            != 0
    }

    /// Test-only helper verifying the documented `AtomicU64::from_ptr` Rust
    /// reader contract on a live [`Self::poll_word_ptr`] (never `read_volatile`).
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn atomic_load_poll_word_ptr_for_test(&self) -> u64 {
        let ptr = self.poll_word_ptr();
        // SAFETY: `self` is borrowed live for this call, so the `AtomicU64`
        // inside `self.poll_word` is valid and properly aligned for an atomic
        // `Acquire` load.
        unsafe { AtomicU64::from_ptr(ptr.cast_mut()).load(Ordering::Acquire) }
    }

    /// Copied cancellation fact for the re-homed lifecycle tests (C4 VIS).
    /// The entry field stays private (N1).
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn cancelled_start_for_test(&self) -> bool {
        self.cancelled_start.load(Ordering::Acquire)
    }

    /// Copied entry phase for the re-homed lifecycle tests (C4 VIS). Takes the
    /// entry mutex once; the state payload never leaves.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn phase_for_test(&self) -> EntryPhase {
        self.state.lock().unwrap().phase
    }

    /// Copied published-image root census for the re-homed lifecycle tests
    /// (C4 VIS): `None` when no image is published, otherwise the image's
    /// root-word count.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn image_root_words_for_test(&self) -> Option<usize> {
        self.state
            .lock()
            .unwrap()
            .image
            .as_ref_for(self.key.heap, self.young)
            .expect("entry image identity must match entry")
            .map(|image| image.root_words_for_test())
    }

    /// Copied worker-loan flag for the re-homed lifecycle tests (C4 VIS).
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn worker_loan_for_test(&self) -> bool {
        self.state.lock().unwrap().worker_loan
    }

    /// Copied count of superseded root batches still retained (phase 4 slice
    /// 2 item 1a): the keeper's stop completion retires them once their
    /// readers are proven gone, so after a completed stop this is 0.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn retained_root_batches_for_test(&self) -> usize {
        self.state.lock().unwrap().retained_roots.len()
    }
}

struct RegistryState {
    entries: Vec<Arc<MutatorEntry>>,
    // An index into the SAME entry set, never another payload/owner registry.
    young_index: FxHashMap<YoungRegistrationId, usize>,
    next_registration: u64,
    generation_limit: u64,
    catalog_transition: bool,
    rendezvous: rendezvous::control::State,
}

/// Per-acquisition gate words packed on one line: a single exclusive
/// cacheline transfer per lock covers both the mutex word and the owner tag.
#[repr(align(64))]
struct GateLine {
    state: Mutex<RegistryState>,
    gate_owner: AtomicU64,
}

/// Park/poison/notify words on their own line. `parked` is read on every
/// run-slice drop, so it must not ride the gate line's transfers, and the
/// condvar is RMW'd only while some waiter is parked.
#[repr(align(64))]
struct ParkLine {
    parked: AtomicUsize,
    poisoned: AtomicBool,
    wake: std::sync::Condvar,
}

#[derive(Default)]
struct OwnerConsRetireQueue {
    /// Registration-tagged leases currently tracked by this era. Weak handles
    /// stay alive while the heap lease table (or a live book) holds the `Arc`.
    leased: FxHashMap<NonZeroU64, Vec<std::sync::Weak<super::cons_allocator::OwnerConsLease>>>,
    /// Retired registrations whose closed leases await keeper reclaim.
    retired: Vec<NonZeroU64>,
}

struct Registry {
    era_id: NonZeroU64,
    heap: HeapIdentity,
    world: HeapIdentity,
    gate: GateLine,
    park: ParkLine,
    /// Read-mostly phase word; the only shared line the per-slice fast
    /// path loads. Kept off the gate and park lines so gate transfers and
    /// park RMWs never invalidate an owner's poll.
    phase: PhaseLine,
    request_epoch: AtomicU64,
    completed_epoch: AtomicU64,
    keeper_thread: ThreadId,
    root_epoch: super::FacadeEpochRetention,
    cons_catalog: super::cons_storage::ConsCatalog,
    symbols: symbol_authority::SymbolSidecar,
    /// Monotonic counter incremented on every owner-cons reserve grant so a
    /// pre-grant `OwnerReservesDrained` proof cannot finish a post-grant era.
    owner_cons_grant_epoch: AtomicU64,
    /// Registration-tagged leases and retired registrations handed to the
    /// keeper. The owner thread has no heap loan, so blocks are returned by
    /// `EraCore::reclaim_retired_owner_cons` or the next full stop walk.
    owner_cons_retire: std::sync::Mutex<OwnerConsRetireQueue>,
    /// Era-scoped stop-free cons block pool for non-collecting owner reserve
    /// refills bounded by an atomic per-cycle pacing budget.
    era_cons_pool: super::era_cons_pool::EraConsBlockPool,
    /// Heap's always-on QSBR/epoch reclamation registry (G6).
    reclaim: Arc<super::qsbr_reclaim::ReclaimRegistry>,
    #[cfg(any(test, feature = "test-support", debug_assertions))]
    parallel_remembered: super::mutator_gc::ParallelRememberedTracker,
}

impl Registry {
    /// Check under `AllStopped` that `owner` is a live registration in this
    /// registry and is not already bound to a different active cons reserve
    /// book.
    pub(super) fn check_owner_cons_book_bindable(
        &self,
        owner: MutatorKey,
        book_id: u64,
    ) -> Result<(), super::ReserveError> {
        let gate = self
            .lock_for_keeper()
            .map_err(|_| super::ReserveError::CollectorBusy)?;
        let Some(entry) = gate.entries.iter().find(|entry| entry.key == owner) else {
            return Err(super::ReserveError::ForeignOwner);
        };
        let current = entry.active_cons_book_id.load(Ordering::Acquire);
        if current != 0 && current != book_id {
            return Err(super::ReserveError::NotOwnersBook);
        }
        Ok(())
    }

    /// Bind `owner`'s registration to `book_id` at grant time under
    /// `AllStopped` so `ClosedBook::verify(&owner, ...)` refuses any second
    /// book minted for `owner` while this lease is live.
    pub(super) fn bind_owner_cons_book(
        &self,
        owner: MutatorKey,
        book_id: u64,
    ) -> Result<(), super::ReserveError> {
        let gate = self
            .lock_for_keeper()
            .map_err(|_| super::ReserveError::CollectorBusy)?;
        let Some(entry) = gate.entries.iter().find(|entry| entry.key == owner) else {
            return Err(super::ReserveError::ForeignOwner);
        };
        let current = entry.active_cons_book_id.load(Ordering::Acquire);
        if current != 0 && current != book_id {
            return Err(super::ReserveError::NotOwnersBook);
        }
        entry.active_cons_book_id.store(book_id, Ordering::Release);
        self.owner_cons_grant_epoch.fetch_add(1, Ordering::Release);
        Ok(())
    }

    /// Clear `registration`'s active cons book binding when `book_id` is
    /// returned explicitly via `return_unused_before_sweep`.
    pub(super) fn clear_owner_cons_book(
        &self,
        registration: NonZeroU64,
        book_id: u64,
    ) -> Result<(), super::ReserveError> {
        let gate = self
            .lock_for_keeper()
            .map_err(|_| super::ReserveError::CollectorBusy)?;
        if let Some(entry) = gate
            .entries
            .iter()
            .find(|entry| entry.key.registration == registration)
        {
            let _ = entry.active_cons_book_id.compare_exchange(
                book_id,
                0,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
        Ok(())
    }

    /// Clear every entry's active cons book binding after the keeper's full
    /// stop walk (`return_leased_owner_cons_reserves`) returns all leases.
    pub(super) fn clear_all_owner_cons_books(&self) -> Result<(), RendezvousError> {
        let gate = self.lock_for_keeper()?;
        for entry in &gate.entries {
            entry.active_cons_book_id.store(0, Ordering::Release);
        }
        Ok(())
    }

    /// Clear `registration`'s active cons book binding after retired-owner
    /// reclaim returns its closed lease.
    pub(super) fn clear_owner_cons_book_any(
        &self,
        registration: NonZeroU64,
    ) -> Result<(), RegistrationError> {
        let gate = self
            .lock_for_keeper()
            .map_err(|_| RegistrationError::Poisoned)?;
        if let Some(entry) = gate
            .entries
            .iter()
            .find(|entry| entry.key.registration == registration)
        {
            entry.active_cons_book_id.store(0, Ordering::Release);
        }
        Ok(())
    }

    /// Track a registration-tagged lease so `retire_rooted` can check that its
    /// book is closed and queue only owners that hold a lease.
    pub(super) fn note_owner_cons_lease_grant(
        &self,
        registration: NonZeroU64,
        lease: std::sync::Weak<super::cons_allocator::OwnerConsLease>,
    ) -> Result<(), super::ReserveError> {
        let mut queue = self
            .owner_cons_retire
            .lock()
            .map_err(|_| super::ReserveError::CollectorBusy)?;
        if !queue.leased.contains_key(&registration) {
            queue
                .leased
                .try_reserve(1)
                .map_err(|_| super::ReserveError::Capacity)?;
        }
        let list = queue.leased.entry(registration).or_default();
        list.try_reserve(1)
            .map_err(|_| super::ReserveError::Capacity)?;
        list.push(lease);
        Ok(())
    }

    /// Remove a lease returned explicitly by `return_unused_before_sweep`.
    pub(super) fn note_owner_cons_lease_returned(&self, registration: NonZeroU64, owner_key: u64) {
        let Ok(mut queue) = self.owner_cons_retire.lock() else {
            return;
        };
        if let Some(list) = queue.leased.get_mut(&registration) {
            list.retain(|weak| {
                weak.upgrade().is_some_and(|lease| {
                    lease.owner_key != owner_key
                        && !lease
                            .blocks
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .is_empty()
                })
            });
            if list.is_empty() {
                queue.leased.remove(&registration);
            }
        }
    }

    /// Refuse retirement if this registration still holds an open cons run.
    pub(super) fn check_owner_cons_closed(
        &self,
        registration: NonZeroU64,
    ) -> Result<(), RegistrationError> {
        let queue = self
            .owner_cons_retire
            .lock()
            .map_err(|_| RegistrationError::Poisoned)?;
        if let Some(list) = queue.leased.get(&registration) {
            for weak in list {
                if let Some(lease) = weak.upgrade() {
                    if lease.open_run.load(Ordering::Acquire) {
                        return Err(RegistrationError::OpenRegion);
                    }
                }
            }
        }
        Ok(())
    }

    /// Record one retiring registration if it still holds a closed cons lease.
    ///
    /// Refuses with `OpenRegion` when any lease under `registration` still has
    /// an open run. Owners with no live lease are not enqueued.
    pub(super) fn note_retired_owner_cons(
        &self,
        registration: std::num::NonZeroU64,
    ) -> Result<(), RegistrationError> {
        let mut queue = self
            .owner_cons_retire
            .lock()
            .map_err(|_| RegistrationError::Poisoned)?;
        let Some(list) = queue.leased.get_mut(&registration) else {
            return Ok(());
        };
        for weak in list.iter() {
            if let Some(lease) = weak.upgrade() {
                if lease.open_run.load(Ordering::Acquire) {
                    return Err(RegistrationError::OpenRegion);
                }
            }
        }
        list.retain(|weak| {
            weak.upgrade().is_some_and(|lease| {
                !lease
                    .blocks
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .is_empty()
            })
        });
        if list.is_empty() {
            queue.leased.remove(&registration);
            return Ok(());
        }
        queue
            .retired
            .try_reserve(1)
            .map_err(|_| RegistrationError::Capacity)?;
        queue.retired.push(registration);
        Ok(())
    }

    /// Clear queued retirements and lease records after a full stop walk
    /// returned every lease on the heap.
    pub(super) fn drain_retired_owner_cons_after_full_walk(&self) {
        if let Ok(mut queue) = self.owner_cons_retire.lock() {
            queue.retired.clear();
            queue.leased.clear();
        }
    }

    fn validate(
        &self,
        state: &RegistryState,
        key: MutatorKey,
    ) -> Result<Arc<MutatorEntry>, RegistrationError> {
        let entry = self.validate_ref(state, key)?;
        Ok(Arc::clone(entry))
    }

    /// Admission identity check without the per-slice reference-count RMW.
    /// The borrow is only used while the caller still holds the gate.
    fn validate_ref<'a>(
        &self,
        state: &'a RegistryState,
        key: MutatorKey,
    ) -> Result<&'a Arc<MutatorEntry>, RegistrationError> {
        if key.heap != self.heap || key.world != self.world {
            return Err(RegistrationError::WrongHeap);
        }
        let index = usize::try_from(key.registration.get() - 1)
            .map_err(|_| RegistrationError::StaleRegistration)?;
        let entry = state
            .entries
            .get(index)
            .ok_or(RegistrationError::StaleRegistration)?;
        if entry.key.owner != key.owner {
            return Err(RegistrationError::WrongOwner);
        }
        if entry.key != key {
            return Err(RegistrationError::StaleRegistration);
        }
        Ok(entry)
    }
}

/// Keeper-confined RAII admission, with both heap and World retained.
/// There is deliberately no Deref, heap accessor, or constructor from IDs.
#[must_use = "finish explicitly; abandonment retains the World and poisons the era"]
struct EraCore<'heap, K: EraKeeper> {
    collector: RefCell<Option<QuiescentCollector<'heap>>>,
    suspended_cons: RefCell<Option<super::facade_mark::SuspendedConsCollector<'heap>>>,
    legacy_roots: Option<FrozenLegacyRoots>,
    #[cfg(any(test, feature = "test-support"))]
    symbol_table_admission_charge: super::symbol_table::publication::RetainedTableBytes,
    #[cfg(any(test, feature = "test-support"))]
    weak_sweep: Option<WeakSweepPermit>,
    keeper: Option<K>,
    registry: Option<Arc<Registry>>,
    _thread: PhantomData<Rc<()>>,
}

#[doc(hidden)]
pub struct EraAdmissionFailure<'heap, K: EraKeeper> {
    pub(super) reason: RegistrationError,
    pub(super) collector: QuiescentCollector<'heap>,
    pub(super) keeper: K,
}

impl<K: EraKeeper> std::fmt::Debug for EraAdmissionFailure<'_, K> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("EraAdmissionFailure")
            .field(&self.reason)
            .finish()
    }
}

impl<'heap, K: EraKeeper> EraAdmissionFailure<'heap, K> {
    /// The reason the refused admission was rejected.
    #[inline]
    pub fn reason(&self) -> &RegistrationError {
        &self.reason
    }

    /// Recover the collector and keeper from the refused admission.
    pub fn into_parts(self) -> (RegistrationError, QuiescentCollector<'heap>, K) {
        (self.reason, self.collector, self.keeper)
    }
}
impl<K: EraKeeper> std::fmt::Debug for EraCore<'_, K> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EraCore")
            .field("heap", &self.registry.as_ref().map(|r| r.heap))
            .finish_non_exhaustive()
    }
}

/// A refused finish returns its private semantic core to the nominal wrapper.
struct CoreFinishFailure<'heap, K: EraKeeper> {
    reason: RegistrationError,
    core: EraCore<'heap, K>,
}

#[cfg(any(test, feature = "test-support"))]
enum InitialTablePreparation {
    Actual,
    RefuseOnce,
}

impl<'heap, K: EraKeeper> EraCore<'heap, K> {
    #[cold]
    #[inline(never)]
    fn admit<A: construction::CoreAdmission<'heap, K>>(
        admission: A,
        prepare: impl FnOnce(
            &K,
        ) -> Result<
            (super::FacadeEpochRetention, symbol_authority::SymbolBacking),
            RegistrationError,
        >,
    ) -> Result<(Self, A::Evidence), EraAdmissionFailure<'heap, K>> {
        let (checked, witness) = admission.into_checked();
        Self::admit_checked(
            checked,
            witness,
            prepare,
            #[cfg(any(test, feature = "test-support"))]
            InitialTablePreparation::Actual,
        )
    }

    fn admit_checked<W: construction::ConstructionEvidence>(
        checked: construction::CheckedCollector<'heap, K>,
        witness: W,
        prepare: impl FnOnce(
            &K,
        ) -> Result<
            (super::FacadeEpochRetention, symbol_authority::SymbolBacking),
            RegistrationError,
        >,
        #[cfg(any(test, feature = "test-support"))] preparation: InitialTablePreparation,
    ) -> Result<(Self, W), EraAdmissionFailure<'heap, K>> {
        let (mut collector, keeper) = checked.into_parts();
        let heap = collector.heap_identity();
        let generation = match issue_generation(&NEXT_REGISTRATION_GENERATION) {
            Ok(generation) => generation,
            Err(reason) => {
                return Err(EraAdmissionFailure {
                    reason,
                    collector,
                    keeper,
                });
            }
        };
        let (root_epoch, backing) = match prepare(&keeper) {
            Ok(prepared) => prepared,
            Err(reason) => {
                return Err(EraAdmissionFailure {
                    reason,
                    collector,
                    keeper,
                });
            }
        };
        // All fallible pointer-table preparation precedes detaching the legacy
        // image, so refusal returns both original construction inputs intact.
        #[cfg(any(test, feature = "test-support"))]
        match preparation {
            InitialTablePreparation::Actual => {}
            InitialTablePreparation::RefuseOnce => {
                // SAFETY: exclusive checked collector and held keeper retain
                // this freshly created backing before any table or participant.
                unsafe {
                    super::symbol_table::SymbolTableBacking::arm_initial_table_refusal_for_test(
                        &backing,
                    );
                }
            }
        }
        // SAFETY: exclusive checked collector and retained keeper, with no
        // participant yet published and all ordinary execution excluded.
        let tables = match unsafe {
            super::symbol_table::SymbolTableBacking::prepare_initial_symbol_table(&backing)
        }
        .and_then(|initial| {
            super::symbol_table::publication::PublishedSymbolTables::new(
                initial,
                super::symbol_table::publication::TableLimits::default(),
            )
            .map_err(super::symbol_table::publication_error)
        }) {
            Ok(tables) => tables,
            Err(reason) => {
                return Err(EraAdmissionFailure {
                    reason,
                    collector,
                    keeper,
                });
            }
        };
        let table_bytes = match tables.retained_bytes() {
            Ok(bytes) => bytes,
            Err(error) => {
                return Err(EraAdmissionFailure {
                    reason: super::symbol_table::publication_error(error),
                    collector,
                    keeper,
                });
            }
        };
        // SAFETY: era entry holds exclusive stopped-world `&mut TaggedHeap`
        // authority over the serial collector heap being frozen into entry 0.
        let mut image =
            match unsafe { PublishedGcImage::from_legacy(collector.registration_heap_mut()) } {
                Ok(image) => image,
                Err(error) => {
                    return Err(EraAdmissionFailure {
                        reason: error.into(),
                        collector,
                        keeper,
                    });
                }
            };
        image.charge_symbol_tables(table_bytes);
        let young = image.young_id();
        let key = MutatorKey {
            heap,
            world: heap,
            owner: 0,
            registration: NonZeroU64::MIN,
            generation,
        };
        let mut image_slot = EntryImageSlot::empty();
        // SAFETY: `image` was just frozen from `collector.registration_heap_mut()`
        // on `heap` and carries its canonical legacy `young` registration ID.
        unsafe { image_slot.install(heap, young, image) }
            .expect("fresh legacy image matches entry identity");
        let entry = Arc::new(MutatorEntry {
            key,
            young,
            cancelled_start: AtomicBool::new(false),
            admission: AtomicU64::new(AdmissionWord::OUT),
            poll_word: PollWordLine::new(),
            keeper_held: AtomicBool::new(false),
            active_cons_book_id: AtomicU64::new(0),
            state: Mutex::new(EntryState {
                phase: EntryPhase::Frozen,
                owner_thread: Some(std::thread::current().id()),
                publication_generation: 1,
                epoch: 0,
                image: image_slot,
                run_loan: false,
                worker_loan: false,
                readers: 0,
                rendezvous: rendezvous::control::OwnerState::new(rendezvous::Mode::StartingStopped),
                roots: None,
                retained_roots: Vec::new(),
            }),
        });
        let mut young_index = FxHashMap::default();
        young_index.insert(young, 0);
        let symbols = symbol_authority::SymbolSidecar::new(backing, generation, tables);
        let initial_stop_free_budget =
            super::era_cons_pool::compute_stop_free_budget_bytes(collector.registration_heap_mut());
        let era_cons_pool = super::era_cons_pool::EraConsBlockPool::new(initial_stop_free_budget);
        collector
            .registration_heap_mut()
            .attach_era_pool_shared(era_cons_pool.shared());
        let reclaim = Arc::clone(collector.registration_heap_mut().reclaim_registry());
        #[cfg(any(test, feature = "test-support", debug_assertions))]
        let parallel_remembered = collector
            .registration_heap_mut()
            ._satb_layout_reserve
            .parallel_remembered_tracker();
        Ok((
            Self {
                collector: RefCell::new(Some(collector)),
                suspended_cons: RefCell::new(None),
                legacy_roots: None,
                #[cfg(any(test, feature = "test-support"))]
                symbol_table_admission_charge: table_bytes,
                #[cfg(any(test, feature = "test-support"))]
                weak_sweep: None,
                keeper: Some(keeper),
                registry: Some(Arc::new(Registry {
                    era_id: issue_generation(&NEXT_ERA_ID).expect("era identity counter exhausted"),
                    heap,
                    world: heap,
                    gate: GateLine {
                        state: Mutex::new(RegistryState {
                            entries: vec![entry],
                            young_index,
                            next_registration: 2,
                            generation_limit: u64::MAX,
                            catalog_transition: false,
                            rendezvous: rendezvous::control::State::new(),
                        }),
                        gate_owner: AtomicU64::new(0),
                    },
                    park: ParkLine {
                        parked: AtomicUsize::new(0),
                        poisoned: AtomicBool::new(false),
                        wake: std::sync::Condvar::new(),
                    },
                    phase: PhaseLine::new(),
                    request_epoch: AtomicU64::new(0),
                    completed_epoch: AtomicU64::new(0),
                    keeper_thread: std::thread::current().id(),
                    root_epoch,
                    cons_catalog: super::cons_storage::ConsCatalog::new(heap),
                    symbols,
                    owner_cons_grant_epoch: AtomicU64::new(0),
                    owner_cons_retire: std::sync::Mutex::new(OwnerConsRetireQueue::default()),
                    era_cons_pool,
                    reclaim,
                    #[cfg(any(test, feature = "test-support", debug_assertions))]
                    parallel_remembered,
                })),
                _thread: PhantomData,
            },
            witness,
        ))
    }

    fn registry(&self) -> &Registry {
        self.registry.as_ref().expect("live era")
    }

    pub fn heap_identity(&self) -> HeapIdentity {
        self.registry().heap
    }

    /// Always-on QSBR/epoch reclamation registry for this era's heap (G6).
    #[inline]
    pub fn reclaim_registry(&self) -> &Arc<super::qsbr_reclaim::ReclaimRegistry> {
        &self.registry().reclaim
    }

    #[cold]
    #[inline(never)]
    fn register<W: construction::ConstructionEvidence>(
        &self,
        _witness: &W,
        owner: u64,
        root_capacity: usize,
    ) -> Result<MutatorPermit<'_>, RegistrationError> {
        if owner == 0 {
            return Err(RegistrationError::WrongOwner);
        }
        let registry = self.registry();
        let mut state = registry.lock()?;
        for entry in &state.entries {
            if entry.key.owner == owner && !entry.cancelled_start.load(Ordering::Acquire) {
                let current = entry.state.try_lock().map_err(entry_lock_error)?;
                if current.phase != EntryPhase::Retired {
                    return Err(RegistrationError::DuplicateOwner);
                }
            }
        }
        let next = state.next_registration;
        let following = next
            .checked_add(1)
            .filter(|n| *n <= state.generation_limit)
            .ok_or(RegistrationError::Exhausted)?;
        let registration = NonZeroU64::new(next).ok_or(RegistrationError::Exhausted)?;
        state
            .entries
            .try_reserve(1)
            .map_err(|_| RegistrationError::Capacity)?;
        state
            .young_index
            .try_reserve(1)
            .map_err(|_| RegistrationError::Capacity)?;
        let young = YoungRegistrationId::issue_parallel(registry.heap)
            .map_err(|_| RegistrationError::Exhausted)?;
        let generation = issue_generation(&NEXT_REGISTRATION_GENERATION)?;
        let key = MutatorKey {
            heap: registry.heap,
            world: registry.world,
            owner,
            registration,
            generation,
        };
        let entry = Arc::new(MutatorEntry {
            key,
            young,
            cancelled_start: AtomicBool::new(false),
            admission: AtomicU64::new(AdmissionWord::OUT),
            poll_word: PollWordLine::new(),
            keeper_held: AtomicBool::new(false),
            active_cons_book_id: AtomicU64::new(0),
            state: Mutex::new(EntryState {
                phase: EntryPhase::Starting,
                owner_thread: None,
                publication_generation: 0,
                epoch: 0,
                image: EntryImageSlot::empty(),
                run_loan: false,
                worker_loan: false,
                readers: 0,
                rendezvous: rendezvous::control::OwnerState::new(rendezvous::Mode::StartingStopped),
                roots: None,
                retained_roots: Vec::new(),
            }),
        });
        let index = state.entries.len();
        state.young_index.insert(young, index);
        state.entries.push(Arc::clone(&entry));
        state.next_registration = following;
        Ok(MutatorPermit {
            registry,
            entry,
            root_capacity,
            armed: true,
            _unshared: PhantomData,
        })
    }

    pub(crate) fn stopped_summaries(&self) -> Result<StoppedSummaries<'_>, RegistrationError> {
        StoppedSummaries::new(self.registry())
    }

    /// Return cons blocks for registrations `retire_rooted` recorded.
    ///
    /// The owner thread has no heap loan, and the quiescent collector is not
    /// `Sync`, so the keeper calls this on its own thread while the collector
    /// is free. A poisoned allocator puts the registration back on the queue.
    /// Leases granted without a registration stay for the full-table stop walk.
    ///
    /// # Exclusion outside `AllStopped`
    ///
    /// This runs without a stop proof and relies on two invariants:
    /// 1. It requires `collector.try_borrow_mut()` with `collector.as_mut()`
    ///    present. Whenever the cons catalog is installed,
    ///    `transfer_cons_storage(install)` has moved the collector into
    ///    `suspended_cons`, so reclaim sees `None`, re-queues the pending
    ///    registrations, and returns `Busy` without touching placeholder cons
    ///    fields.
    /// 2. `ConsCatalog::install` and `resume_cons_storage` refuse with
    ///    `OwnerReserveHeld` while any owner-cons lease is live, so whenever a
    ///    lease exists to reclaim, serial cons storage belongs exclusively to
    ///    the keeper. Each lease holds whole blocks (`mint_cons_block` takes
    ///    blocks with `next_index == 0` or fresh blocks), so other running
    ///    owners only bump their own `OwnerAllocRegion` cursors inside their
    ///    own disjoint leased blocks, while the retiring owner already passed
    ///    `Mode::NativeStopped` and closed its book before `retire_rooted`.
    /// Reclaim closed owner-cons leases for a specific set of registrations
    /// during an [`AllStopped`] stop (used both for non-collecting reserve
    /// refills after an owner exhausts its prior block and for eager reclaim
    /// of books retired by exiting or unwinding owners).
    ///
    /// Returns the number of registrations reclaimed. Refuses with `OpenRegion`
    /// if any listed registration still has an open run, or `Poisoned` if the
    /// cons allocator is poisoned, without touching those leases.
    #[cold]
    pub(crate) fn reclaim_owner_cons_registrations_stopped(
        &self,
        stopped: &AllStopped<'_>,
        registrations: &[NonZeroU64],
    ) -> Result<usize, RegistrationError> {
        if std::thread::current().id() != self.registry().keeper_thread {
            return Err(RegistrationError::WrongThread);
        }
        if !stopped.matches_registry(self.registry()) {
            return Err(RegistrationError::WrongHeap);
        }
        if registrations.is_empty() {
            return Ok(0);
        }
        let mut collector_ref = self
            .collector
            .try_borrow_mut()
            .map_err(|_| RegistrationError::Busy)?;
        let Some(active) = collector_ref.as_mut() else {
            return Err(RegistrationError::Busy);
        };
        let heap = active.registration_heap_mut();
        self.adopt_pending_owner_cons_blocks_stopped(heap);
        if heap.cons_allocator.is_poisoned() {
            return Err(RegistrationError::Poisoned);
        }
        for &registration in registrations {
            if heap
                .cons_allocator
                .owner_cons_registration_has_open_run(registration)
            {
                return Err(RegistrationError::OpenRegion);
            }
        }
        let mut reclaimed = Vec::with_capacity(registrations.len());
        for &registration in registrations {
            if heap.reclaim_owner_cons_registration(registration) {
                reclaimed.push(registration);
            }
        }
        drop(collector_ref);
        if !reclaimed.is_empty() {
            {
                let mut queue = self
                    .registry()
                    .owner_cons_retire
                    .lock()
                    .map_err(|_| RegistrationError::Poisoned)?;
                for registration in &reclaimed {
                    queue.leased.remove(registration);
                }
            }
            for &registration in &reclaimed {
                self.registry().clear_owner_cons_book_any(registration)?;
            }
        }
        Ok(reclaimed.len())
    }

    #[cold]
    pub(crate) fn reclaim_retired_owner_cons(&self) -> Result<(), RegistrationError> {
        self.reclaim_retired_owner_cons_as(std::thread::current().id())
    }

    pub(super) fn reclaim_retired_owner_cons_as(
        &self,
        caller: std::thread::ThreadId,
    ) -> Result<(), RegistrationError> {
        if caller != self.registry().keeper_thread {
            return Err(RegistrationError::WrongThread);
        }
        let pending = {
            let mut queue = self
                .registry()
                .owner_cons_retire
                .lock()
                .map_err(|_| RegistrationError::Poisoned)?;
            std::mem::take(&mut queue.retired)
        };
        if pending.is_empty() {
            return Ok(());
        }
        let mut collector_ref = match self.collector.try_borrow_mut() {
            Ok(guard) => guard,
            Err(_) => {
                self.requeue_retired_owner_cons(pending)?;
                return Err(RegistrationError::Busy);
            }
        };
        let Some(active) = collector_ref.as_mut() else {
            drop(collector_ref);
            self.requeue_retired_owner_cons(pending)?;
            return Err(RegistrationError::Busy);
        };
        debug_assert!(
            self.suspended_cons
                .try_borrow()
                .is_ok_and(|suspended| suspended.is_none()),
            "keeper-held collector excludes an installed cons catalog"
        );
        let heap = active.registration_heap_mut();
        let pool_has_pending = self.registry().era_cons_pool.has_pending();
        let mut reclaimed = Vec::new();
        let mut deferred = Vec::new();
        for registration in pending {
            if pool_has_pending {
                // Unadopted stop-free leases cannot be adopted outside
                // `AllStopped` while peer owners may still run; retain the
                // registration for the next stop or era finish drain.
                deferred.push(registration);
            } else if heap.reclaim_owner_cons_registration(registration) {
                reclaimed.push(registration);
            } else {
                deferred.push(registration);
            }
        }
        drop(collector_ref);
        if !reclaimed.is_empty() || !deferred.is_empty() {
            {
                let mut queue = self
                    .registry()
                    .owner_cons_retire
                    .lock()
                    .map_err(|_| RegistrationError::Poisoned)?;
                for registration in &reclaimed {
                    queue.leased.remove(registration);
                }
                if !deferred.is_empty() {
                    deferred.append(&mut queue.retired);
                    queue.retired = deferred;
                }
            }
            for registration in reclaimed {
                self.registry().clear_owner_cons_book_any(registration)?;
            }
        }
        Ok(())
    }

    fn requeue_retired_owner_cons(
        &self,
        mut front: Vec<std::num::NonZeroU64>,
    ) -> Result<(), RegistrationError> {
        let mut queue = self
            .registry()
            .owner_cons_retire
            .lock()
            .map_err(|_| RegistrationError::Poisoned)?;
        front.append(&mut queue.retired);
        queue.retired = front;
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn retired_owner_cons_len_for_test(&self) -> usize {
        self.registry()
            .owner_cons_retire
            .lock()
            .expect("retired owner cons queue")
            .retired
            .len()
    }

    /// Reclaim all retired owner cons leases — both registrations queued by
    /// `retire_rooted` and closed reserves submitted through `retired` (such as
    /// books dropped by panicking owners unwinding through `OwnerAlloc::drop`
    /// or un-taken mailbox grants) — and verify that the heap holds zero live
    /// owner cons reserves, minting the single-use [`OwnerReservesDrained`]
    /// proof consumed by [`Self::finish_drained`].
    ///
    /// Fails closed with `OwnerReserveHeld` if any unretired owner still holds
    /// a lease or the cons allocator is poisoned, forgetting any still-nonempty
    /// books in `retired` so debug `Drop` does not double-panic.
    #[cold]
    pub(crate) fn drain_owner_cons_reserves_for_finish(
        &self,
        retired: impl IntoIterator<Item = super::ClosedConsReserve>,
    ) -> Result<OwnerReservesDrained, RegistrationError> {
        let retired: Vec<super::ClosedConsReserve> = retired.into_iter().collect();
        let forget_nonempty = |books: Vec<super::ClosedConsReserve>| {
            for book in books {
                if book.holds_reserve() {
                    std::mem::forget(book);
                }
            }
        };
        if std::thread::current().id() != self.registry().keeper_thread {
            forget_nonempty(retired);
            return Err(RegistrationError::WrongThread);
        }
        // Adopt any stop-free cons blocks and leases committed before all
        // owners joined, and drop all recycled pool blocks so zero backing
        // storage is retained past the era.
        let expected_heap = self.registry().heap;
        for book in &retired {
            if book
                .heap_identity()
                .is_some_and(|heap| heap != expected_heap)
            {
                forget_nonempty(retired);
                return Err(RegistrationError::WrongHeap);
            }
            if book.holds_reserve() && book.registration().is_none() {
                forget_nonempty(retired);
                return Err(RegistrationError::OwnerReserveHeld);
            }
        }
        {
            let mut collector_ref = match self.collector.try_borrow_mut() {
                Ok(guard) => guard,
                Err(_) => {
                    forget_nonempty(retired);
                    return Err(RegistrationError::Busy);
                }
            };
            let Some(active) = collector_ref.as_mut() else {
                drop(collector_ref);
                forget_nonempty(retired);
                return Err(RegistrationError::Busy);
            };
            let batch = self.registry().era_cons_pool.drain_for_finish();
            if !batch.is_empty() {
                active
                    .registration_heap_mut()
                    .adopt_stop_free_cons_blocks(batch.blocks, batch.leases);
            }
        }
        if let Err(err) = self.reclaim_retired_owner_cons() {
            forget_nonempty(retired);
            return Err(err);
        }
        let mut collector_ref = match self.collector.try_borrow_mut() {
            Ok(guard) => guard,
            Err(_) => {
                forget_nonempty(retired);
                return Err(RegistrationError::Busy);
            }
        };
        let Some(active) = collector_ref.as_mut() else {
            drop(collector_ref);
            forget_nonempty(retired);
            return Err(RegistrationError::Busy);
        };
        let heap = active.registration_heap_mut();
        let mut reclaimed_regs = Vec::new();
        for book in &retired {
            if !book.holds_reserve() {
                continue;
            }
            let Some(reg) = book.registration() else {
                drop(collector_ref);
                forget_nonempty(retired);
                return Err(RegistrationError::OwnerReserveHeld);
            };
            if !heap.reclaim_owner_cons_registration(reg) {
                drop(collector_ref);
                forget_nonempty(retired);
                return Err(RegistrationError::OwnerReserveHeld);
            }
            reclaimed_regs.push(reg);
        }
        let still_held = heap.has_owner_cons_reserves();
        drop(collector_ref);
        if !reclaimed_regs.is_empty() {
            {
                let mut queue = match self.registry().owner_cons_retire.lock() {
                    Ok(queue) => queue,
                    Err(_) => {
                        forget_nonempty(retired);
                        return Err(RegistrationError::Poisoned);
                    }
                };
                for reg in &reclaimed_regs {
                    queue.leased.remove(reg);
                }
            }
            for reg in reclaimed_regs {
                if let Err(err) = self.registry().clear_owner_cons_book_any(reg) {
                    forget_nonempty(retired);
                    return Err(err);
                }
            }
        }
        if still_held {
            forget_nonempty(retired);
            return Err(RegistrationError::OwnerReserveHeld);
        }
        drop(retired);
        Ok(OwnerReservesDrained {
            era_id: self.registry().era_id,
            heap: expected_heap,
            grant_epoch: self
                .registry()
                .owner_cons_grant_epoch
                .load(Ordering::Acquire),
            _not_send_sync: PhantomData,
        })
    }

    /// Finish the era after proving via [`OwnerReservesDrained`] that all
    /// retired owner cons reserves for this exact era and grant epoch have been
    /// reclaimed.
    pub(crate) fn finish_drained(
        self,
        drained: OwnerReservesDrained,
    ) -> Result<(QuiescentCollector<'heap>, K), CoreFinishFailure<'heap, K>> {
        let registry = self.registry();
        if drained.era_id != registry.era_id || drained.heap != registry.heap {
            return Err(CoreFinishFailure {
                reason: RegistrationError::WrongHeap,
                core: self,
            });
        }
        if drained.grant_epoch != registry.owner_cons_grant_epoch.load(Ordering::Acquire) {
            return Err(CoreFinishFailure {
                reason: RegistrationError::OwnerReserveHeld,
                core: self,
            });
        }
        self.finish()
    }

    /// Explicit teardown performs no collection or implicit owner resumption.
    /// Collection and owner handoff must discharge young logs and execution
    /// roots before this terminal transfer can restore serial ownership.
    pub(crate) fn finish(
        mut self,
    ) -> Result<(QuiescentCollector<'heap>, K), CoreFinishFailure<'heap, K>> {
        if let Err(reason) = self.prepare_finish() {
            return Err(CoreFinishFailure { reason, core: self });
        }
        let collector = self.collector.get_mut().take().expect("live era");
        let keeper = self.keeper.take().expect("live era");
        self.registry.take();
        Ok((collector, keeper))
    }

    fn prepare_finish(&mut self) -> Result<(), RegistrationError> {
        self.registry().symbols.ready()?;
        self.registry().symbols.functions.finish_ready()?;
        if self.suspended_cons.get_mut().is_some() {
            return Err(RegistrationError::OpenRegion);
        }
        if self.registry().era_cons_pool.has_pending()
            || self.collector.get_mut().as_mut().is_some_and(|collector| {
                collector.registration_heap_mut().has_owner_cons_reserves()
            })
        {
            return Err(RegistrationError::OwnerReserveHeld);
        }
        // Ensure zero recycled blocks stay alive past era teardown even on
        // direct `finish()` paths that bypassed `drain_owner_cons_reserves_for_finish`.
        let leftover = self.registry().era_cons_pool.drain_for_finish();
        debug_assert!(
            leftover.is_empty(),
            "has_pending() preflight guarantees drain_for_finish finds no unadopted blocks"
        );
        use crate::tagged::transport::{ParallelRootBatchError, RootBatchError};

        fn entry_guard<'a>(
            registry: &Registry,
            entry: &'a MutatorEntry,
        ) -> Result<MutexGuard<'a, EntryState>, RegistrationError> {
            match entry.state.try_lock() {
                Ok(current) => Ok(current),
                Err(std::sync::TryLockError::WouldBlock) => Err(RegistrationError::Busy),
                Err(std::sync::TryLockError::Poisoned(_)) => {
                    registry.poison();
                    Err(RegistrationError::Poisoned)
                }
            }
        }

        fn control_ready(state: &RegistryState) -> Result<(), RegistrationError> {
            if state.rendezvous.phase == rendezvous::Phase::Poisoned {
                return Err(RegistrationError::Poisoned);
            }
            if state.rendezvous.phase != rendezvous::Phase::Idle
                || !state.rendezvous.debt.is_empty()
                || state.rendezvous.queued
            {
                return Err(RegistrationError::Busy);
            }
            if state.rendezvous.active_readers != 0 {
                return Err(RegistrationError::OutstandingLoan);
            }
            Ok(())
        }

        fn entry_ready(
            entry: &MutatorEntry,
            index: usize,
            current: &EntryState,
        ) -> Result<(), RegistrationError> {
            if entry.admitted() || current.run_loan || current.worker_loan || current.readers != 0 {
                return Err(RegistrationError::OutstandingLoan);
            }
            if entry.cancelled_start.load(Ordering::Acquire) {
                // A cancelled permit never acquired an image or root lease.
                return if current.phase == EntryPhase::Starting
                    && current.image.is_none()
                    && current.roots.is_none()
                    && current.retained_roots.is_empty()
                {
                    Ok(())
                } else {
                    Err(RegistrationError::Publication)
                };
            }
            if (index == 0 && current.phase != EntryPhase::Frozen)
                || (index != 0 && current.phase != EntryPhase::Retiring)
            {
                return Err(RegistrationError::Busy);
            }
            let image = current
                .image
                .as_ref_for(entry.key.heap, entry.young)?
                .ok_or(RegistrationError::Publication)?;
            if !image.roots_empty() {
                return Err(RegistrationError::PendingRoots);
            }
            if index != 0 && !image.young_empty() {
                return Err(RegistrationError::PendingYoung);
            }
            // Validate every nonempty publication before retiring ANY lease.
            // Retained generations are ordered by replacement; a previous
            // successful cleanup attempt may already have removed any suffix.
            let mut previous = 0;
            for roots in &current.retained_roots {
                let identity = roots.identity();
                let generation = identity.publication_generation().get();
                if identity.key() != entry.key
                    || generation <= previous
                    || generation > current.publication_generation
                    || identity.publication_epoch() > current.epoch
                {
                    return Err(RegistrationError::Publication);
                }
                previous = generation;
            }
            if let Some(roots) = &current.roots {
                let identity = roots.identity();
                if identity.key() != entry.key
                    || identity.publication_generation().get() != current.publication_generation
                    || identity.publication_generation().get() <= previous
                    || identity.publication_epoch() != current.epoch
                {
                    return Err(RegistrationError::Publication);
                }
            }
            Ok(())
        }

        fn root_error(error: ParallelRootBatchError) -> RegistrationError {
            match error {
                ParallelRootBatchError::Transport(RootBatchError::Busy) => RegistrationError::Busy,
                ParallelRootBatchError::Transport(RootBatchError::ReadersOutstanding {
                    ..
                }) => RegistrationError::OutstandingLoan,
                ParallelRootBatchError::Transport(RootBatchError::ForeignHeap { .. }) => {
                    RegistrationError::WrongHeap
                }
                _ => RegistrationError::Publication,
            }
        }

        let registry = self.registry.as_ref().expect("live era");
        let entries = {
            let state = registry.lock()?;
            control_ready(&state)?;
            for (index, entry) in state.entries.iter().enumerate() {
                registry.validate(&state, entry.key)?;
                entry_ready(entry, index, &*entry_guard(registry, entry)?)?;
            }
            // All owners are now terminal: an earlier zero word/clean flag
            // alone could race an owner's last write before retirement.
            registry.symbols.functions.finish_ready()?;
            // Only Arc snapshots of the canonical set: no second owner or
            // payload registry. All image/root preflight precedes any removal.
            let mut entries = Vec::new();
            entries
                .try_reserve_exact(state.entries.len())
                .map_err(|_| RegistrationError::Capacity)?;
            entries.extend(state.entries.iter().cloned());
            entries
        };

        // Root-table operations never overlap the canonical control gate.
        // Preflight every reader obligation before the first root retirement.
        for (index, entry) in entries.iter().enumerate() {
            let current = entry_guard(registry, entry)?;
            entry_ready(entry, index, &current)?;
            if let Some(roots) = &current.roots {
                roots.validate_no_readers().map_err(root_error)?;
            }
            for roots in &current.retained_roots {
                roots.validate_no_readers().map_err(root_error)?;
            }
        }
        for entry in &entries {
            let mut current = entry_guard(registry, entry)?;
            if let Some(roots) = current.roots.take() {
                if let Err(failure) = roots.try_finish() {
                    let (roots, error) = failure.into_parts();
                    current.roots = Some(roots);
                    return Err(root_error(error));
                }
            }
            while let Some(roots) = current.retained_roots.pop() {
                if let Err(failure) = roots.try_finish() {
                    let (roots, error) = failure.into_parts();
                    // Pop retained its capacity, so restoring cannot allocate.
                    current.retained_roots.push(roots);
                    return Err(root_error(error));
                }
            }
        }

        let state = registry.lock()?;
        control_ready(&state)?;
        if state.entries.len() != entries.len()
            || state
                .entries
                .iter()
                .zip(&entries)
                .any(|(current, snapshot)| !Arc::ptr_eq(current, snapshot))
        {
            return Err(RegistrationError::Publication);
        }
        // Acquire every entry guard before taking the first GC image. A
        // contended later entry must return Busy without partially merging or
        // retiring any canonical owner image.
        let mut entry_guards = Vec::new();
        entry_guards
            .try_reserve_exact(state.entries.len())
            .map_err(|_| RegistrationError::Capacity)?;
        for (index, entry) in state.entries.iter().enumerate() {
            let current = entry_guard(registry, entry)?;
            entry_ready(entry, index, &current)?;
            if current.roots.is_some() || !current.retained_roots.is_empty() {
                return Err(RegistrationError::Busy);
            }
            entry_guards.push(current);
        }
        let (legacy, owners) = entry_guards
            .split_first_mut()
            .ok_or(RegistrationError::Publication)?;
        let legacy_entry = &state.entries[0];
        let mut image = legacy
            .image
            .take_for(legacy_entry.key.heap, legacy_entry.young)
            .map_err(RegistrationError::from)?
            .expect("preflighted frozen image");
        for (entry, current) in state.entries.iter().skip(1).zip(owners.iter_mut()) {
            if entry.cancelled_start.load(Ordering::Acquire) {
                continue;
            }
            let other = match current.image.take_for(entry.key.heap, entry.young) {
                Ok(Some(img)) => img,
                Ok(None) => {
                    // SAFETY: returning untouched legacy image taken above.
                    // Poison-only: era is poisoned immediately below, so any
                    // forgotten `TrackedRememberedSet` counts are benign.
                    if let Err(reinstall) = unsafe {
                        legacy
                            .image
                            .install(legacy_entry.key.heap, legacy_entry.young, image)
                    } {
                        std::mem::forget(reinstall.image);
                    }
                    registry.poison();
                    return Err(RegistrationError::Publication);
                }
                Err(error) => {
                    // SAFETY: returning untouched legacy image taken above.
                    // Poison-only: era is poisoned immediately below, so any
                    // forgotten `TrackedRememberedSet` counts are benign.
                    if let Err(reinstall) = unsafe {
                        legacy
                            .image
                            .install(legacy_entry.key.heap, legacy_entry.young, image)
                    } {
                        std::mem::forget(reinstall.image);
                    }
                    registry.poison();
                    return Err(error.into());
                }
            };
            if let Err(failure) = image.merge_non_young(other) {
                // SAFETY: returning the untouched images just taken from `entry` and `legacy_entry`.
                if let Err(reinstall) = unsafe {
                    current
                        .image
                        .install(entry.key.heap, entry.young, failure.image)
                } {
                    std::mem::forget(reinstall.image);
                }
                if let Err(reinstall) = unsafe {
                    legacy
                        .image
                        .install(legacy_entry.key.heap, legacy_entry.young, image)
                } {
                    std::mem::forget(reinstall.image);
                }
                registry.poison();
                return Err(failure.error.into());
            }
            current.phase = EntryPhase::Retired;
        }
        // SAFETY: era finish runs on the keeper thread with all owners retired
        // and exclusive `&mut TaggedHeap` ownership; `image` came from this era.
        let finish_heap = self
            .collector
            .get_mut()
            .as_mut()
            .expect("live era")
            .registration_heap_mut();
        if let Err(failure) =
            unsafe { image.restore_legacy_for_collection(finish_heap, |_moved_id| None) }
        {
            // SAFETY: returning the untouched legacy image just taken from `legacy_entry`.
            if let Err(reinstall) = unsafe {
                legacy
                    .image
                    .install(legacy_entry.key.heap, legacy_entry.young, failure.image)
            } {
                std::mem::forget(reinstall.image);
            }
            registry.poison();
            return Err(failure.error.into());
        }
        if finish_heap.flush_pending_young_cons_bases().is_err() {
            registry.poison();
            return Err(RegistrationError::Publication);
        }
        finish_heap.detach_era_pool_shared();
        legacy.phase = EntryPhase::Retired;
        Ok(())
    }
}

impl<K: EraKeeper> Drop for EraCore<'_, K> {
    fn drop(&mut self) {
        let Some(registry) = self.registry.take() else {
            return;
        };
        registry.poison();
        // Poison serializes with the predicate gate; no collection, join,
        // callback, or implicit serial resumption follows.
        // The leaked keeper retains World/heap backing and facade exclusion.
        std::mem::forget(registry);
        if let Some(keeper) = self.keeper.take() {
            std::mem::forget(keeper);
        }
    }
}

static_assertions::assert_impl_all!(MutatorEntry: Send, Sync);
static_assertions::assert_impl_all!(MutatorKey: Send, Sync, Copy);

#[cfg(all(
    any(test, feature = "test-support"),
    not(feature = "gc-memory-telemetry")
))]
mod collection_tests;
#[cfg(all(
    any(test, feature = "test-support"),
    not(feature = "gc-memory-telemetry")
))]
pub(crate) use collection_tests::{
    AfterWords, CollectionCase, Graph, RequestersFixture, ThenFixture, run_collection_test,
};
#[cfg(test)]
mod image_tests;
#[cfg(all(feature = "test-support", not(feature = "gc-memory-telemetry")))]
mod peer_young_collection_tests;
#[cfg(all(feature = "test-support", not(feature = "gc-memory-telemetry")))]
pub(crate) use peer_young_collection_tests::run_peer_young_collection_test;
#[cfg(any(test, feature = "test-support"))]
mod tests;
#[cfg(feature = "test-support")]
pub(crate) use tests::run_mutator_registration_era_test;

#[cfg(all(test, not(feature = "gc-memory-telemetry")))]
mod collection_scalar_tests;

#[cfg(all(
    any(test, feature = "test-support"),
    not(feature = "gc-memory-telemetry")
))]
mod cons_allocation_tests;
#[cfg(all(
    any(test, feature = "test-support"),
    not(feature = "gc-memory-telemetry")
))]
pub(crate) use cons_allocation_tests::{
    ConsAllocationCase, CreditsFixture, CreditsResult, RootsFixture, run_cons_allocation_test,
};

#[cfg(all(
    any(test, feature = "test-support"),
    not(feature = "gc-memory-telemetry")
))]
pub use collection::{
    StoppedAdapterEphemeronFixture, StoppedAdapterResourceFixture,
    assert_stopped_adapter_ephemerons, assert_stopped_adapter_resources,
    prepare_stopped_adapter_ephemerons, prepare_stopped_adapter_resources,
};
#[cfg(all(
    any(test, feature = "test-support"),
    not(feature = "gc-memory-telemetry")
))]
pub(crate) use collection::{WeakPolicyCase, WeakPolicyHost, run_weak_policy_case};
#[cfg(any(test, feature = "test-support"))]
pub(crate) use rendezvous::fixture_helpers::RootedRendezvousCase;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use rendezvous::rooted_tests::install_rooted_mapping_runner;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use rendezvous::run_rooted_mutator_case;
#[cfg(all(
    any(test, feature = "test-support"),
    not(feature = "gc-memory-telemetry")
))]
pub(crate) use symbol_authority::combined_inputs::{CombinedInputsCase, run_combined_inputs_case};
#[cfg(any(test, feature = "test-support"))]
pub(crate) use symbol_authority::{SymbolAuthorityCase, run_symbol_authority_case};

#[cfg(all(test, not(feature = "test-support")))]
mod a8_probes;
#[cfg(feature = "test-support")]
pub mod a8_probes;
pub(crate) mod name_ops;
pub(crate) mod restricted_lisp;

// Shared dormant production-entry contention vocabulary.
pub(crate) mod retry;

// Direct storage aliasing qualification; full-World admission/rooting rows stay
// native. No fixture authority or code is present in shipping builds.
#[cfg(all(test, miri))]
#[path = "mutator_registration/numeric_storage_miri.rs"]
mod numeric_storage_miri;

/// A heap-word proof for the test-support ownership probes.
///
/// `TaggedValue` is thread-confined, so tests that hand a value's word to
/// another thread carry this type instead. Its constructor is crate-private:
/// only a live `TaggedValue` can mint one, so a safe caller cannot pass an
/// arbitrary word to `owns_heap_word_for_test`.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct HeapWord(usize);

#[cfg(any(test, feature = "test-support"))]
impl HeapWord {
    pub(crate) fn new(bits: usize) -> Self {
        Self(bits)
    }

    pub fn bits(self) -> usize {
        self.0
    }
}
