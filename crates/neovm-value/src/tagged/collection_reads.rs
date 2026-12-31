//! Bounded dependency observations for short-lived layout queries.
//!
//! Object identities are words, never GC roots or dereferenced pointers. A
//! fixed mutation journal allows an observation to survive unrelated writes.
//! Losing journal history or exceeding the read budget always rejects reuse.
//! Pointer reads first check this mutator's existing private scope membership;
//! an inactive mutator skips the shared gate. Active reads retain the process
//! policy gate and cold recorder, while traversal selection keeps its own gate.
use super::{gc::ExposedPlistMutationEpoch, mutate::LispCollectionRevision, value::TaggedValue};
use rustc_hash::FxHashSet;
use std::cell::{Cell, RefCell};
use std::sync::{
    LazyLock,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};

/// Process knobs, read once before a heap or capture is created.
///
/// | Knob | Default | Effect |
/// | --- | --- | --- |
/// | `NEOVM_COLLECTION_READ_GLOBAL=off` | on | Use `off` to retain the inactive traversal selector's TLS membership check. |
/// | `NEOVM_COLLECTION_READ_HOIST=off` | on | Use `off` to retain observed traversal reads when this mutator has no capture. |
/// | `NEOVM_COLLECTION_WRITE_LAZY=on` | off | Skip revision/journal work until the first process capture. |
///
/// Scope state and journals remain local to each mutator. The process gates
/// contain no Lisp identities and are safe with concurrent mutators. The low
/// two bits retain legacy observation and observed traversal independently.
/// Every admitted scope contributes four, preserving both immutable flags.
/// Relaxed ordering suffices: a mutator's own begin is sequenced before its observation, so it cannot read a count from
/// before that begin. Other mutators only make the gate more conservative.
#[repr(usize)]
enum ReadPolicyBit {
    LegacyObserve = 1,
    ObservedTraversal = 2,
}

const POLICY_MASK: usize =
    ReadPolicyBit::LegacyObserve as usize | ReadPolicyBit::ObservedTraversal as usize;
const SCOPE_INCREMENT: usize = POLICY_MASK + 1;

// The count can represent usize::MAX / SCOPE_INCREMENT simultaneous scopes;
// a process cannot approach that bound. Policy bits never enter the count.
static CAPTURE_SCOPES: AtomicUsize = AtomicUsize::new(POLICY_MASK);

/// Once any mutator has started a capture, all subsequent writes keep their
/// thread's history, including writes between scopes while certificates live.
/// Never reset this gate on scope exit. No Lisp state is shared by this flag.
static HISTORY_REQUIRED: AtomicBool = AtomicBool::new(true);

#[cfg(any(test, feature = "test-support"))]
static STATE_INITIALIZATIONS: AtomicUsize = AtomicUsize::new(0);

static CONFIG: LazyLock<()> = LazyLock::new(|| {
    if std::env::var("NEOVM_COLLECTION_READ_GLOBAL").as_deref() != Ok("off") {
        CAPTURE_SCOPES.fetch_and(!(ReadPolicyBit::LegacyObserve as usize), Ordering::Relaxed);
    }
    if std::env::var("NEOVM_COLLECTION_WRITE_LAZY").as_deref() == Ok("on") {
        HISTORY_REQUIRED.store(false, Ordering::Relaxed);
    }
    if std::env::var("NEOVM_COLLECTION_READ_HOIST").as_deref() != Ok("off") {
        CAPTURE_SCOPES.fetch_and(
            !(ReadPolicyBit::ObservedTraversal as usize),
            Ordering::Relaxed,
        );
    }
});

pub(super) fn initialize() {
    LazyLock::force(&CONFIG);
}

/// Same process configuration `initialize` installs. Production stays `pub(super)`.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub(crate) fn initialize_for_test() {
    initialize();
}

/// Same three policy states, named for the re-homed fusion tests. The
/// production enum stays private.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JournalPolicyForTest {
    JournalOnly,
    BeforeFirstCapture,
    JournalAndObserve,
}

/// Same policy cell the in-crate fusion tests read. The field stays private.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn journal_policy_for_test() -> JournalPolicyForTest {
    match store_state::with_store(|store| store.mutator.policy.get()) {
        JournalPolicy::JournalOnly => JournalPolicyForTest::JournalOnly,
        JournalPolicy::BeforeFirstCapture => JournalPolicyForTest::BeforeFirstCapture,
        JournalPolicy::JournalAndObserve => JournalPolicyForTest::JournalAndObserve,
    }
}

/// Same journal slot the in-crate fusion tests read. The ring stays private.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn journal_slot_for_test(index: usize) -> usize {
    store_state::with_store(|store| store.journal()[index].get())
}

/// Hold the cold capture `RefCell` across `body`, the way the fusion tests
/// did with `with_state`. `State` itself stays private (LEAD 10:5xZ).
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub(crate) fn with_cold_state_held<R>(body: impl FnOnce() -> R) -> R {
    store_state::with_state(|cold| {
        let _borrow = cold.borrow_mut();
        body()
    })
}

/// The capture-scope thread local. Tests assert it, they do not retarget it.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn capture_active_for_test() -> bool {
    ACTIVE.with(Cell::get) != ActiveFlag::Inactive
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub(crate) fn reset_observation_state_accesses_for_test() {
    OBSERVATION_STATE_ACCESSES.with(|count| count.set(0));
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn observation_state_accesses_for_test() -> usize {
    OBSERVATION_STATE_ACCESSES.with(Cell::get)
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub const fn journal_size_for_test() -> usize {
    JOURNAL_SIZE
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub const fn max_reads_for_test() -> usize {
    MAX_READS
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub const fn max_depth_for_test() -> usize {
    MAX_DEPTH
}

#[cfg(any(test, feature = "test-support"))]
#[inline]
#[doc(hidden)]
pub fn hoist_reads() -> bool {
    CAPTURE_SCOPES.load(Ordering::Relaxed) & ReadPolicyBit::ObservedTraversal as usize == 0
}

/// Select a traversal once, before any read or synchronous callback. This
/// caches no Lisp state: each mutator checks its own membership when another
/// mutator holds a scope. Scope contribution and immutable policy share one
/// coherent atomic word, so the default inactive arm needs only one load.
#[inline]
#[doc(hidden)]
pub fn reads_need_observation() -> bool {
    #[cfg(any(debug_assertions, feature = "test-support"))]
    if FORBID_OBSERVED_READS.with(Cell::get) != 0 {
        return true;
    }
    let policy = CAPTURE_SCOPES.load(Ordering::Relaxed);
    if policy == 0 {
        return false;
    }
    policy & ReadPolicyBit::ObservedTraversal as usize != 0
        || ACTIVE.with(Cell::get) != ActiveFlag::Inactive
}

#[inline]
#[doc(hidden)]
pub fn is_active() -> bool {
    CAPTURE_SCOPES.load(Ordering::Relaxed) & !POLICY_MASK != 0
        && ACTIVE.with(Cell::get) != ActiveFlag::Inactive
}

#[inline]
pub(super) fn history_required() -> bool {
    HISTORY_REQUIRED.load(Ordering::Relaxed)
}

const JOURNAL_SIZE: usize = 8192;
const MAX_READS: usize = 16_384;
const MAX_DEPTH: usize = 8;

/// Private mutator-local observation state mirrored in `ACTIVE`. Same 1-byte
/// size and alignment as `bool`; distinguishes ordinary active captures from
/// states with suspended foreign-World captures so `observe_active` skips
/// `reject_foreign_capture_reads` unless a foreign capture is actually pending.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum ActiveFlag {
    Inactive = 0,
    Active = 1,
    ActiveWithSuspended = 2,
}

const _: () = {
    assert!(std::mem::size_of::<ActiveFlag>() == std::mem::size_of::<bool>());
    assert!(std::mem::align_of::<ActiveFlag>() == std::mem::align_of::<bool>());
};

thread_local! {
    static ACTIVE: Cell<ActiveFlag> = const { Cell::new(ActiveFlag::Inactive) };
    #[cfg(any(debug_assertions, feature = "test-support"))]
    static FORBID_OBSERVED_READS: Cell<usize> = const { Cell::new(0) };
    static RECENT_READS: RecentReads = const { RecentReads::new() };
    static STATE: store_state::StateSlot = store_state::StateSlot::default();
    #[cfg(any(test, feature = "test-support"))]
    static OBSERVATION_STATE_ACCESSES: Cell<usize> = const { Cell::new(0) };
    #[cfg(any(test, feature = "test-support"))]
    static OBSERVED_OWNER_PUBLICATIONS: Cell<usize> = const { Cell::new(0) };
    #[cfg(any(test, feature = "test-support"))]
    static RECENT_CLEARED_CELLS: Cell<usize> = const { Cell::new(0) };
    #[cfg(any(test, feature = "test-support"))]
    static RECENT_CLEARED_MASKS: Cell<usize> = const { Cell::new(0) };
}

/// The existing mutator-local read deduplication, qualified by reclamation.
/// Actual reclamation clears it on the heap's executing mutator before slot
/// reuse. Installing another heap also clears it. The shared epoch remains a
/// cold ledger-validation signal; live-owner hits keep the original word-only
/// shortcut. A heap has one executing mutator, independently of other heaps.
#[repr(C)]
struct RecentReads {
    // Keep the original word array first, including its indexed-load offset.
    words: [Cell<usize>; 256],
    // Immutable process policy, or this mutator's scalar test override. Scope
    // and policy changes refresh it before any pointer read; no Lisp state is
    // cached by this field and other mutators cannot change its value.
    observed: Cell<bool>,
    epoch: Cell<u64>,
}

const _: () = {
    #[repr(C)]
    struct LegacyRecentReads {
        words: [Cell<usize>; 256],
        observed: Cell<bool>,
        epoch: Cell<u64>,
    }
    use std::mem::{align_of, offset_of, size_of};
    assert!(size_of::<RecentReads>() == size_of::<LegacyRecentReads>());
    assert!(align_of::<RecentReads>() == align_of::<LegacyRecentReads>());
    assert!(offset_of!(RecentReads, words) == offset_of!(LegacyRecentReads, words));
    assert!(offset_of!(RecentReads, observed) == offset_of!(LegacyRecentReads, observed));
    assert!(offset_of!(RecentReads, epoch) == offset_of!(LegacyRecentReads, epoch));
};

impl RecentReads {
    const fn new() -> Self {
        Self {
            observed: Cell::new(false),
            epoch: Cell::new(0),
            words: [const { Cell::new(0) }; 256],
        }
    }

    fn clear(&self, epoch: u64) {
        if let Some(dirty) = store_state::take_recent_dirty() {
            for (block, mut mask) in dirty.into_iter().enumerate() {
                while mask != 0 {
                    let index = block * 64 + mask.trailing_zeros() as usize;
                    let word = &self.words[index];
                    if word.get() != 0 {
                        word.set(0);
                        #[cfg(any(test, feature = "test-support"))]
                        RECENT_CLEARED_CELLS.with(|count| count.set(count.get() + 1));
                    }
                    mask &= mask - 1;
                }
            }
        } else {
            // Teardown can retire STATE before the recent-read cache.
            // Keep reset total without accessing already destroyed TLS.
            for word in &self.words {
                word.set(0);
            }
            #[cfg(any(test, feature = "test-support"))]
            RECENT_CLEARED_CELLS.with(|count| count.set(count.get() + self.words.len()));
        }
        self.epoch.set(epoch);
    }

    fn forget(&self, bits: usize) {
        let slot = &self.words[((bits >> 3) ^ (bits >> 11)) & 255];
        if slot.get() == bits {
            slot.set(0);
        }
    }
}

/// This mutator's journal policy mirrors its private capture stack. It caches
/// no Lisp identity: only the process's monotonic history requirement is shared.
/// Once this mutator has observed required history, it never skips later writes,
/// including writes after its last capture while a certificate can remain live.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum JournalPolicy {
    JournalOnly,
    BeforeFirstCapture,
    JournalAndObserve,
}

// Cold capture metadata follows its World; the journal and revision share the
// stable StoreState allocation. No generated code addresses this cold State.
#[repr(C)]
struct State {
    captures: Vec<Capture>,
    // Enclosing capture stacks temporarily parked by
    // `CollectionObservationPauseGuard` (e.g. around `fontification-functions`
    // callbacks) so transient callback reads do not enter active captures or
    // `ObservedEnvelope`, while write journaling and foreign-world rejection
    // remain intact.
    paused_captures: Vec<Vec<Capture>>,
    // Exact identities and conservative bounds live in the existing mutator
    // journal. Reclamation prunes dead identities without dereferencing them;
    // Context/dump changes reclassify the surviving owner ranges.
    observed: observed_envelope::ObservedEnvelope,
    capture_pool: capture_storage::CapturePool,
    certificate_pool: certificate_storage::CertificatePool,
}

impl State {
    /// Whether any currently active capture in this World is still able to
    /// record read dependencies. Once every active capture has overflowed,
    /// `finish_capture` is guaranteed to return `None`, so publishing new heap
    /// owners into `ObservedEnvelope` and `observation_radix` is wasted work.
    #[inline]
    fn has_recording_capture(&self) -> bool {
        self.captures
            .iter()
            .any(|capture| !capture.overflow.is_overflow())
    }
}

/// Fence body partner (LEAD 10:1xZ): the ambient journal State is private to
/// this module, so the authority delegate forwards here; the State method
/// itself stays pub(crate) with no A-prime widening.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn observed_exclude_unobserved_for_test(bits: usize) -> bool {
    with_state(|state| {
        state
            .borrow_mut()
            .observed_exclude_unobserved_for_test(bits)
    })
}

/// VIS row (LEAD 10:5xZ): read-only copy of the publication predicate.
///
/// The journal `State` and its `RefCell` never cross the crate boundary. The
/// accessor borrows the mutator-local enclosure internally and copies the
/// plain bool out; no caller can reach a mutable journal view.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn observed_already_published_for_test(bits: usize) -> bool {
    with_state(|state| state.borrow().observed_already_published_for_test(bits))
}

/// VIS row (LEAD 10:5xZ): read-only copy of the conservative bounds pair.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn observed_full_bounds_for_test() -> (usize, usize) {
    with_state(|state| state.borrow().observed_full_bounds_for_test())
}

/// VIS row (LEAD 10:5xZ): read-only copy of the compiled-gate geometry.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn observed_gate_for_test() -> super::gc::CompiledObservationGate {
    with_state(|state| state.borrow().observed_gate_for_test())
}

/// VIS row (LEAD 10:5xZ): read-only copy of the last-capture epoch predicate.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn captures_last_epoch_present_for_test() -> bool {
    with_state(|state| state.borrow().captures_last_epoch_present_for_test())
}

#[cfg(any(test, feature = "test-support"))]
impl State {
    fn observed_already_published_for_test(&self, bits: usize) -> bool {
        self.observed.already_published(bits)
    }

    fn observed_full_bounds_for_test(&self) -> (usize, usize) {
        self.observed.full_bounds()
    }

    fn observed_gate_for_test(&self) -> super::gc::CompiledObservationGate {
        self.observed.gate()
    }

    /// The fence body partner keeps the original `pub(crate)` visibility with
    /// no A-prime widening (LEAD 10:1xZ / 10:5xZ).
    pub(crate) fn observed_exclude_unobserved_for_test(&mut self, bits: usize) -> bool {
        self.observed.exclude_unobserved(bits)
    }

    fn captures_last_epoch_present_for_test(&self) -> bool {
        self.captures
            .last()
            .is_some_and(|capture| capture.publication_epoch.is_some())
    }
}

impl Default for State {
    fn default() -> Self {
        #[cfg(any(test, feature = "test-support"))]
        STATE_INITIALIZATIONS.fetch_add(1, Ordering::Relaxed);
        // CONFIG cannot touch STATE or call Lisp. Force it before remembering
        // history permanently: WRITE_LAZY may clear the conservative initial flag.
        initialize();
        Self {
            captures: Vec::with_capacity(MAX_DEPTH),
            paused_captures: Vec::new(),
            observed: observed_envelope::ObservedEnvelope::new(),
            capture_pool: capture_storage::CapturePool::default(),
            certificate_pool: certificate_storage::CertificatePool::default(),
        }
    }
}

static CAPTURE_READ_OVERFLOWS: AtomicU64 = AtomicU64::new(0);
static CAPTURE_DEPTH_OVERFLOWS: AtomicU64 = AtomicU64::new(0);
static CAPTURE_JOURNAL_OVERFLOWS: AtomicU64 = AtomicU64::new(0);
static CAPTURE_FOREIGN_REJECTIONS: AtomicU64 = AtomicU64::new(0);
static CAPTURE_COHERENCE_REJECTIONS: AtomicU64 = AtomicU64::new(0);

/// Process-wide counts of `collection_reads::capture` rejections (1:1 with
/// `capture()` returning `None`). Each rejected capture increments exactly one
/// mutually exclusive bucket, so `total()` equals the exact number of rejected
/// captures. Post-capture certificate expiry/invalidation during `validate()`
/// is not counted here. Exposed via `(neomacs--heap-layout-stats)` so capture
/// overflow never degrades a cache into silent recomputation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureOverflowStats {
    /// Captures that exceeded `MAX_READS` distinct observed owners.
    pub read_overflows: u64,
    /// Captures rejected because nesting depth exceeded `MAX_DEPTH`.
    pub depth_overflows: u64,
    /// Captures rejected because intervening writes exceeded `JOURNAL_SIZE`.
    pub journal_overflows: u64,
    /// Captures rejected because a foreign World was read or became current.
    pub foreign_rejections: u64,
    /// Captures rejected because an observed dependency changed during capture.
    pub coherence_rejections: u64,
}

impl CaptureOverflowStats {
    #[inline]
    pub const fn total(self) -> u64 {
        self.read_overflows
            .saturating_add(self.depth_overflows)
            .saturating_add(self.journal_overflows)
            .saturating_add(self.foreign_rejections)
            .saturating_add(self.coherence_rejections)
    }
}

/// Snapshot process-wide capture rejection counters.
pub fn capture_overflow_stats() -> CaptureOverflowStats {
    CaptureOverflowStats {
        read_overflows: CAPTURE_READ_OVERFLOWS.load(Ordering::Relaxed),
        depth_overflows: CAPTURE_DEPTH_OVERFLOWS.load(Ordering::Relaxed),
        journal_overflows: CAPTURE_JOURNAL_OVERFLOWS.load(Ordering::Relaxed),
        foreign_rejections: CAPTURE_FOREIGN_REJECTIONS.load(Ordering::Relaxed),
        coherence_rejections: CAPTURE_COHERENCE_REJECTIONS.load(Ordering::Relaxed),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CaptureOverflowReason {
    None,
    ReadLimit,
    DepthLimit,
    ForeignRead,
}

impl CaptureOverflowReason {
    #[inline]
    const fn is_overflow(self) -> bool {
        !matches!(self, Self::None)
    }
}

struct Capture {
    reads: capture_storage::CaptureReads,
    started: LispCollectionRevision,
    category_watched_tick: Option<u64>,
    text_prop_watched_tick: Option<u64>,
    exposed_plist_epoch: Option<ExposedPlistMutationEpoch>,
    overflow: CaptureOverflowReason,
    // Each entry has a completed Observed-mode projection or a validated
    // current-epoch local publication during transitive replay. Unknown replay,
    // another epoch or a non-Observed read clears this scalar proof. It caches
    // no identity beyond the existing dependency map.
    publication_epoch: Option<u64>,
}

/// Which audited memo subsystem owns a releasable [`CollectionReads`]
/// certificate that `Context::release_observation_certificates_for_era_transition()`
/// drops before opening a parallel era.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleasableMemoKind {
    /// Display layout, scroll coverage, face lookup, and cursor-source memos
    /// owned by `DisplayAuthority` (`LayoutEngine`).
    Layout,
    /// Window-layout query cache memos owned by `DisplayAuthority`
    /// (`LayoutEngine::query_cache`).
    Query,
    /// Per-buffer `CachedWordWrapPolicy` memos owned by `BufferManager`.
    WordWrap,
}

/// Ownership class of a leased [`CollectionReads`] certificate.
///
/// [`Self::Pinned`] is the fail-closed default for [`capture`] and
/// [`capture_normalized`]. Only the audited memo caches released by
/// `Context::release_observation_certificates_for_era_transition()` classify
/// their leases as [`Self::ReleasableMemo`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertificateHolder {
    ReleasableMemo(ReleasableMemoKind),
    Pinned,
}

/// Census of live [`CollectionReads`] certificate holders on an
/// [`ObservationWorld`], used for structural diagnostics when a certificate
/// survives `Context::release_observation_certificates_for_era_transition()`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LiveCertificateHolders {
    pub pinned: usize,
    pub layout_memo: usize,
    pub query_memo: usize,
    pub word_wrap_memo: usize,
    pub active_capture: bool,
}

impl LiveCertificateHolders {
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.pinned == 0
            && self.layout_memo == 0
            && self.query_memo == 0
            && self.word_wrap_memo == 0
            && !self.active_capture
    }
}

impl std::fmt::Display for LiveCertificateHolders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut first = true;
        let mut sep = |f: &mut std::fmt::Formatter<'_>| -> std::fmt::Result {
            if first {
                first = false;
                Ok(())
            } else {
                f.write_str(", ")
            }
        };
        if self.pinned > 0 {
            sep(f)?;
            write!(f, "pinned={}", self.pinned)?;
        }
        if self.layout_memo > 0 {
            sep(f)?;
            write!(f, "releasable_memo(Layout)={}", self.layout_memo)?;
        }
        if self.query_memo > 0 {
            sep(f)?;
            write!(f, "releasable_memo(Query)={}", self.query_memo)?;
        }
        if self.word_wrap_memo > 0 {
            sep(f)?;
            write!(f, "releasable_memo(WordWrap)={}", self.word_wrap_memo)?;
        }
        if self.active_capture {
            sep(f)?;
            f.write_str("active_capture=true")?;
        }
        if first {
            f.write_str("none")?;
        }
        Ok(())
    }
}

/// Exact mutable collection reads made by one completed observation.
///
/// This grants mutation freshness, not object lifetime. Consumers must retain
/// the dependency owners, or discard their cached result when its source
/// lifetime ends. Identities are not roots: a reclaimed address can be reused
/// for an unrelated, initially unobserved object. Certificates and their
/// mutation journals remain local to the observing mutator.
#[derive(Debug)]
pub struct CollectionReads {
    reads: certificate_storage::CertificateLease,
    owner: ObservationWorld,
    _not_send: std::marker::PhantomData<*const ()>,
}

const _: () = {
    type LegacyCertificate = (FxHashSet<usize>, LispCollectionRevision);
    assert!(std::mem::size_of::<CollectionReads>() == std::mem::size_of::<LegacyCertificate>());
    assert!(std::mem::align_of::<CollectionReads>() == std::mem::align_of::<LegacyCertificate>());
    assert!(
        std::mem::size_of::<Option<CollectionReads>>()
            == std::mem::size_of::<Option<LegacyCertificate>>()
    );
    assert!(
        std::mem::align_of::<Option<CollectionReads>>()
            == std::mem::align_of::<Option<LegacyCertificate>>()
    );
};

static_assertions::assert_not_impl_any!(CollectionReads: Send, Sync);

impl CollectionReads {
    /// Ownership class of this certificate (`ReleasableMemo(_)` vs `Pinned`).
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn holder(&self) -> CertificateHolder {
        self.reads.holder()
    }

    /// Reclassify this certificate as owned by an audited releasable memo
    /// subsystem whose entries are dropped by
    /// `Context::release_observation_certificates_for_era_transition()`.
    pub fn mark_releasable_memo(&mut self, memo: ReleasableMemoKind) {
        let reads = &mut self.reads;
        self.owner.with_state(|state| {
            state
                .borrow_mut()
                .certificate_pool
                .reclassify(reads, CertificateHolder::ReleasableMemo(memo));
        });
    }

    /// Numeric identities only; origin/lifetime admission belongs to the caller.
    #[doc(hidden)]
    pub fn all_dependency_bits(&self, mut predicate: impl FnMut(usize) -> bool) -> bool {
        self.reads.iter().copied().all(&mut predicate)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn contains_owner_for_test(&self, bits: usize) -> bool {
        self.reads.contains(&bits)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn reads_empty_for_test(&self) -> bool {
        self.reads.is_empty()
    }

    pub fn unchanged(&self) -> bool {
        self.reads.validate(
            self.owner.store(),
            self.owner.category_watched_tick(),
            self.owner.text_prop_watched_tick(),
            super::gc::current_exposed_plist_mutation_epoch(),
        )
    }

    /// Validate this certificate against the currently installed mutator world
    /// without replaying its dependencies into an enclosing active capture.
    ///
    /// Use this for admission prechecks where transitive dependency observation
    /// happens at the certificate-consumption boundary (`unchanged_and_observe`).
    pub fn unchanged_in_current_world(&self) -> bool {
        self.owner.is_current() && self.unchanged()
    }

    /// Merge another certificate captured in the same current mutator world
    /// into `self`, verifying both through the current mutation sequence and
    /// preserving the tighter `JOURNAL_SIZE` horizon.
    ///
    /// Returns `false` (leaving `self` invalidated) if the worlds differ, the
    /// world is no longer current, or either certificate has already been
    /// invalidated. `other` is consumed and its pooled storage is recycled.
    pub fn try_merge_verified(&mut self, other: CollectionReads) -> bool {
        let merged = self.try_merge_verified_ref(&other);
        drop(other);
        merged
    }

    /// Borrowed counterpart of [`Self::try_merge_verified`]: merges a cached
    /// certificate's dependencies into `self` without consuming `other`.
    pub fn try_merge_verified_ref(&mut self, other: &CollectionReads) -> bool {
        if !self.owner.same_world(&other.owner) || !self.owner.is_current() {
            self.reads.invalidate();
            return false;
        }
        self.reads.try_merge_verified(
            &other.reads,
            self.owner.store(),
            self.owner.category_watched_tick(),
            self.owner.text_prop_watched_tick(),
            super::gc::current_exposed_plist_mutation_epoch(),
        )
    }

    /// Actual full mutation-journal validations performed by this lease.
    /// The counter stays in its pooled heap storage, outside redisplay TLS.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn full_validation_invocations_for_test(&self) -> usize {
        self.reads.full_validation_invocations_for_test()
    }

    /// Total mutation-journal slots scanned by this lease across incremental
    /// validations. The counter stays in pooled heap storage, outside TLS.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn journal_slots_scanned_for_test(&self) -> usize {
        self.reads.journal_slots_scanned_for_test()
    }

    /// A nested cache hit reads its original dependencies transitively.
    pub fn unchanged_and_observe(&self) -> bool {
        if !self.unchanged() {
            return false;
        }
        if !self.owner.is_current() {
            return false;
        }
        if ACTIVE.with(Cell::get) != ActiveFlag::Inactive {
            if self.reads.has_category_watched_dependency() {
                record_category_watched_dependency();
            }
            if self.reads.has_text_prop_watched_dependency() {
                record_text_prop_watched_dependency();
            }
            if let Some(epoch) = self.reads.exposed_plist_epoch_dependency() {
                record_exposed_plist_epoch_dependency(epoch);
            }
            for &bits in self.reads.iter() {
                // The original observation already published its sticky mark
                // and this mutator's envelope. Certificates retain identities,
                // not object storage: transitive reuse must not dereference an
                // old header merely to re-publish that existing metadata.
                if !recently_observed(bits) {
                    observe_uncached(bits);
                }
            }
        }
        true
    }
}

impl Drop for CollectionReads {
    fn drop(&mut self) {
        let reads = &mut self.reads;
        self.owner.with_state(|state| {
            state.borrow_mut().certificate_pool.recycle(reads);
        });
    }
}

/// Check whether any journal slot in `(after_sequence, target_sequence]`
/// mutated a dependency in `reads`.
///
/// Returns `(unchanged, slots_scanned)`. Callers must enforce the bounded
/// `JOURNAL_SIZE` horizon from the certificate's original capture revision;
/// `delta <= JOURNAL_SIZE` is also checked here defensively.
fn unchanged_in_range(
    reads: &FxHashSet<usize>,
    after_sequence: u64,
    target_sequence: u64,
    store: &StoreState,
) -> (bool, usize) {
    // An observation that read zero mutable collections cannot be invalidated
    // by unrelated writes in its own World even after the bounded journal wraps.
    if reads.is_empty() {
        return (true, 0);
    }
    let delta = target_sequence.wrapping_sub(after_sequence);
    if delta > JOURNAL_SIZE as u64 {
        return (false, 0);
    }
    let journal = store.journal();
    for offset in 1..=delta {
        let slot = after_sequence.wrapping_add(offset) as usize % JOURNAL_SIZE;
        if reads.contains(&journal[slot].get()) {
            return (false, offset as usize);
        }
    }
    (true, delta as usize)
}

/// Nested observations contribute reads to their enclosing observation too.
/// The guard cannot move across threads; unwinding restores the prior scope.
#[derive(Debug)]
#[must_use = "dropping the guard ends this mutator's collection-read capture"]
pub struct CollectionReadScope {
    active: bool,
    depth: usize,
    paused_depth: usize,
    owner: ObservationWorld,
    _not_send: std::marker::PhantomData<*const ()>,
}

static_assertions::assert_not_impl_any!(CollectionReadScope: Send, Sync);

impl CollectionReadScope {
    pub fn begin() -> Self {
        initialize();
        HISTORY_REQUIRED.store(true, Ordering::Relaxed);
        let owner = ObservationWorld::current();
        let admitted = with_state(|state| {
            let mut state = state.borrow_mut();
            with_store(|store| {
                store.mutator.policy.set(JournalPolicy::JournalAndObserve);
                store.mutator.observe.set(true);
            });
            let overflow = state.captures.len() >= MAX_DEPTH;
            if overflow {
                for capture in &mut state.captures {
                    if !capture.overflow.is_overflow() {
                        capture.overflow = CaptureOverflowReason::DepthLimit;
                    }
                }
                return None;
            }
            clear_recent_reads();
            let depth = state.captures.len();
            let paused_depth = state.paused_captures.len();
            let reads = state.capture_pool.acquire();
            state.captures.push(Capture {
                reads,
                started: LispCollectionRevision::current(),
                category_watched_tick: None,
                text_prop_watched_tick: None,
                exposed_plist_epoch: None,
                overflow: CaptureOverflowReason::None,
                publication_epoch: recent_publication_epoch(),
            });
            Some((depth, paused_depth))
        });
        ACTIVE.with(|active| {
            if active.get() == ActiveFlag::Inactive {
                active.set(ActiveFlag::Active);
            }
        });
        if admitted.is_some() {
            CAPTURE_SCOPES.fetch_add(SCOPE_INCREMENT, Ordering::Relaxed);
        }
        let (depth, paused_depth) = admitted.unwrap_or((0, 0));
        Self {
            active: admitted.is_some(),
            depth,
            paused_depth,
            owner,
            _not_send: std::marker::PhantomData,
        }
    }

    fn retry_reset(&mut self) -> CaptureRetryReset<'_> {
        CaptureRetryReset {
            depth: self.depth,
            paused_depth: self.paused_depth,
            owner: self.owner.clone(),
            active: self.active,
            _scope: std::marker::PhantomData,
        }
    }

    #[cfg(test)]
    fn finish(self) -> Option<CollectionReads> {
        self.finish_with_holder(CertificateHolder::Pinned)
    }

    fn finish_with_holder(mut self, holder: CertificateHolder) -> Option<CollectionReads> {
        if !self.active {
            // Unadmitted scopes happen only when `begin()` exceeded MAX_DEPTH.
            CAPTURE_DEPTH_OVERFLOWS.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let capture = self.take();
        let result = self.finish_capture(&capture, holder);
        self.recycle(capture);
        result
    }

    /// Validate this capture and merge its dependencies directly into `target`
    /// without building an intermediate [`CollectionReads`] certificate.
    pub fn finish_into(mut self, target: &mut CollectionReads) -> bool {
        if !self.active {
            // Unadmitted scopes happen only when `begin()` exceeded MAX_DEPTH.
            CAPTURE_DEPTH_OVERFLOWS.fetch_add(1, Ordering::Relaxed);
            target.reads.invalidate();
            return false;
        }
        let capture = self.take();
        let merged = self.validate_capture(&capture).is_some_and(|now| {
            if !self.owner.same_world(&target.owner) || !self.owner.is_current() {
                target.reads.invalidate();
                return false;
            }
            target.reads.try_merge_capture(
                &capture.reads,
                now,
                capture.category_watched_tick,
                capture.text_prop_watched_tick,
                capture.exposed_plist_epoch,
                self.owner.store(),
                self.owner.category_watched_tick(),
                self.owner.text_prop_watched_tick(),
                super::gc::current_exposed_plist_mutation_epoch(),
            )
        });
        if !merged {
            target.reads.invalidate();
        }
        self.recycle(capture);
        merged
    }

    fn validate_capture(&self, capture: &Capture) -> Option<LispCollectionRevision> {
        // Guards always retire in their own State, even when a callback
        // activates a different World. A certificate is meaningful only in
        // the World in which its captured projections were made.
        if !self.owner.is_current() {
            CAPTURE_FOREIGN_REJECTIONS.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        // Reject writes after a dependency's first read. Writes before its
        // first read (including initialization of fresh objects) are harmless.
        let now = LispCollectionRevision::from_sequence(self.owner.store().sequence());
        let count = now.sequence().wrapping_sub(capture.started.sequence());
        if capture.overflow.is_overflow() || count > JOURNAL_SIZE as u64 {
            // Mutually exclusive: each rejected capture increments exactly one
            // bucket so `total()` counts rejections 1:1.
            match capture.overflow {
                CaptureOverflowReason::ReadLimit => {
                    CAPTURE_READ_OVERFLOWS.fetch_add(1, Ordering::Relaxed);
                }
                CaptureOverflowReason::DepthLimit => {
                    CAPTURE_DEPTH_OVERFLOWS.fetch_add(1, Ordering::Relaxed);
                }
                CaptureOverflowReason::ForeignRead => {
                    CAPTURE_FOREIGN_REJECTIONS.fetch_add(1, Ordering::Relaxed);
                }
                CaptureOverflowReason::None => {
                    CAPTURE_JOURNAL_OVERFLOWS.fetch_add(1, Ordering::Relaxed);
                }
            }
            tracing::trace!(target: "neovm_core::collection_reads", reads = capture.reads.len(), writes = count, overflow = ?capture.overflow, "capture rejected");
            return None;
        }
        let coherent = {
            let store = self.owner.store();
            (1..=count).all(|offset| {
                let slot = capture.started.sequence().wrapping_add(offset) as usize % JOURNAL_SIZE;
                capture
                    .reads
                    .get(&store.journal()[slot].get())
                    .is_none_or(|read_at| {
                        offset <= read_at.sequence().wrapping_sub(capture.started.sequence())
                    })
            })
        };
        if !coherent
            || capture
                .category_watched_tick
                .is_some_and(|tick| tick != self.owner.category_watched_tick())
            || capture
                .text_prop_watched_tick
                .is_some_and(|tick| tick != self.owner.text_prop_watched_tick())
            || capture
                .exposed_plist_epoch
                .is_some_and(|epoch| epoch != super::gc::current_exposed_plist_mutation_epoch())
        {
            CAPTURE_COHERENCE_REJECTIONS.fetch_add(1, Ordering::Relaxed);
            tracing::trace!(target: "neovm_core::collection_reads", reads = capture.reads.len(), writes = count, "capture changed during observation");
            return None;
        }
        Some(now)
    }

    fn finish_capture(
        &self,
        capture: &Capture,
        holder: CertificateHolder,
    ) -> Option<CollectionReads> {
        let now = self.validate_capture(capture)?;
        let reads = self.owner.with_state(|state| {
            state.borrow_mut().certificate_pool.acquire(
                &capture.reads,
                now,
                capture.category_watched_tick,
                capture.text_prop_watched_tick,
                capture.exposed_plist_epoch,
                holder,
            )
        });
        Some(CollectionReads {
            reads,
            owner: self.owner.clone(),
            _not_send: std::marker::PhantomData,
        })
    }

    fn recycle(&self, capture: Capture) {
        self.owner.with_state(|state| {
            state.borrow_mut().capture_pool.recycle(capture.reads);
        });
    }

    fn take(&mut self) -> Capture {
        self.active = false;
        let capture = self.owner.with_state(|state| {
            let mut state = state.borrow_mut();
            let capture = state.captures.pop().expect("collection read scope");
            let active = !state.captures.is_empty();
            let store = self.owner.store();
            store.mutator.policy.set(if active {
                JournalPolicy::JournalAndObserve
            } else {
                JournalPolicy::JournalOnly
            });
            store.mutator.observe.set(active);
            if self.owner.is_current() {
                clear_recent_reads();
                ACTIVE.with(|membership| {
                    if !active && membership.get() == ActiveFlag::Active {
                        membership.set(ActiveFlag::Inactive);
                    }
                });
            }
            CAPTURE_SCOPES.fetch_sub(SCOPE_INCREMENT, Ordering::Relaxed);
            capture
        });
        store_state::refresh_membership();
        capture
    }
}

impl Drop for CollectionReadScope {
    fn drop(&mut self) {
        if self.active {
            let capture = self.take();
            self.recycle(capture);
        }
    }
}

/// Record a per-World dependency on mutations to category-watched bool-vectors
/// and sub-char-tables for all active capture scopes in this World. Used by
/// table-level category-table scans so direct `(aset (char-category-set ?x) ...)`
/// and aliased sub-char-table writes invalidate both the table's cache and any
/// enclosing layout-query capture without observing tens of thousands of
/// individual leaves or touching unrelated bool-vectors / char-tables.
#[inline]
pub(crate) fn record_category_watched_dependency() {
    if ACTIVE.with(Cell::get) == ActiveFlag::Inactive {
        return;
    }
    record_category_watched_dependency_active();
}

#[cold]
#[inline(never)]
fn record_category_watched_dependency_active() {
    let active = ACTIVE.with(Cell::get);
    if active == ActiveFlag::Inactive {
        return;
    }
    if active == ActiveFlag::ActiveWithSuspended {
        store_state::reject_foreign_capture_reads();
    }
    let tick = store_state::current_category_watched_tick();
    store_state::with_state(|state| {
        for capture in &mut state.borrow_mut().captures {
            capture.category_watched_tick.get_or_insert(tick);
        }
    });
}

/// Advance the current World's category-watched write tick after mutating a
/// `BoolVectorObj` or `SubCharTableObj` marked `CategoryWatched`. Serialized
/// with layout readers by the World Baton.
#[inline]
pub(crate) fn bump_category_watched_write_tick() {
    store_state::bump_current_category_watched_tick();
}

/// Record a per-World dependency on mutations to text-property tables whose
/// private or unmutated exposed interval plist spines were read unobserved
/// during this capture. Avoids recording per-cons-cell reads while preserving
/// exact invalidation on any typed `TextPropertyTable` mutation.
#[inline]
pub(crate) fn record_text_prop_watched_dependency() {
    if ACTIVE.with(Cell::get) == ActiveFlag::Inactive {
        return;
    }
    record_text_prop_watched_dependency_active();
}

#[cold]
#[inline(never)]
fn record_text_prop_watched_dependency_active() {
    let active = ACTIVE.with(Cell::get);
    if active == ActiveFlag::Inactive {
        return;
    }
    if active == ActiveFlag::ActiveWithSuspended {
        store_state::reject_foreign_capture_reads();
    }
    let tick = store_state::current_text_prop_watched_tick();
    store_state::with_state(|state| {
        for capture in &mut state.borrow_mut().captures {
            capture.text_prop_watched_tick.get_or_insert(tick);
        }
    });
}

/// Advance the current World's text-property watched tick after mutating a
/// `TextPropertyTable` whose interval plist spines were read unobserved during
/// an earlier capture.
#[inline]
pub(crate) fn bump_text_prop_watched_write_tick() {
    store_state::bump_current_text_prop_watched_tick();
}

/// Combined O(1) dependency recorder for unobserved private / clean-exposed
/// interval plist spine reads during an active capture: records both
/// `text_prop_watched_tick` (for typed `TextPropertyTable` writes) and
/// `exposed_plist_epoch` (for external Lisp `setcar`/`setcdr` on any exposed
/// interval plist) in a single TLS borrow.
#[inline]
pub(crate) fn record_text_prop_and_exposed_plist_dependency(epoch: ExposedPlistMutationEpoch) {
    let active = ACTIVE.with(Cell::get);
    if active == ActiveFlag::Inactive {
        return;
    }
    if active == ActiveFlag::ActiveWithSuspended {
        store_state::reject_foreign_capture_reads();
    }
    store_state::record_text_prop_and_exposed_plist_in_current_world(epoch);
}

/// Record that the active capture(s) relied on exposed text-property interval
/// plists remaining unmutated at `epoch`. Any subsequent external Lisp
/// `setcar`/`setcdr` on an exposed plist advances the epoch and invalidates
/// the resulting `CollectionReads` certificate in O(1) without per-cell reads.
#[inline]
pub(crate) fn record_exposed_plist_epoch_dependency(epoch: ExposedPlistMutationEpoch) {
    let active = ACTIVE.with(Cell::get);
    if active == ActiveFlag::Inactive {
        return;
    }
    if active == ActiveFlag::ActiveWithSuspended {
        store_state::reject_foreign_capture_reads();
    }
    store_state::with_state(|state| {
        for capture in &mut state.borrow_mut().captures {
            capture.exposed_plist_epoch.get_or_insert(epoch);
        }
    });
}

#[inline]
pub(crate) fn observe(value: TaggedValue) {
    #[cfg(any(debug_assertions, feature = "test-support"))]
    assert_eq!(
        FORBID_OBSERVED_READS.with(Cell::get),
        0,
        "observed Lisp collection read inside assert_no_observed_reads scope"
    );
    // This private membership is read afresh for each pointer projection. A
    // different mutator cannot change it, and no state is cached across reads
    // or callbacks. begin/take restore it before running any user code.
    if ACTIVE.with(Cell::get) == ActiveFlag::Inactive {
        return;
    }
    if CAPTURE_SCOPES.load(Ordering::Relaxed) & !(ReadPolicyBit::ObservedTraversal as usize) == 0 {
        return;
    }
    // SAFETY: `value` is a live `TaggedValue` whose pointer projection is in progress.
    unsafe { observe_active(value.bits()) };
}

// Inactive pointer reads return at the inline membership check. Keep active
// dependency recording cold and retain its existing private membership guard;
// neither gate runs a callback or can change this mutator's capture stack.
//
// # Safety
// `bits` must encode a live `TaggedValue` whose header remains valid for the
// duration of this call.
#[cold]
#[inline(never)]
unsafe fn observe_active(bits: usize) {
    let active = ACTIVE.with(Cell::get);
    if active == ActiveFlag::Inactive {
        return;
    }
    if active == ActiveFlag::ActiveWithSuspended {
        store_state::reject_foreign_capture_reads();
    }
    // SAFETY: caller upholds live-value contract for `bits`.
    unsafe { observe_bits(bits) };
}

fn clear_recent_reads() {
    RECENT_READS.with(|recent| {
        recent
            .observed
            .set(compiled_journal_mode() == CompiledJournalMode::Observed);
        recent.clear(super::gc::collection_observation_epoch());
    });
}

fn recent_publication_epoch() -> Option<u64> {
    RECENT_READS.with(|recent| {
        recent.observed.get().then(|| {
            let epoch = super::gc::collection_observation_epoch();
            recent.epoch.set(epoch);
            epoch
        })
    })
}

/// # Safety
/// `bits` must encode a live `TaggedValue` whose header remains valid for the
/// duration of this call.
#[inline]
unsafe fn observe_bits(bits: usize) {
    // Keep exact-identity hits outside the mutable capture state. Ordinary
    // cons/vector access can inline this check without entering the slow
    // dependency recorder. Scope changes clear it so every active scope
    // still observes nested reads; collisions only cause another lookup.
    // Hits already published before their first revision/data read. The
    // collector and heap-installation handshakes clear this shortcut before
    // a replacement address can be accepted, so only misses publish owners.
    if !recently_observed(bits) {
        // SAFETY: caller upholds live-value contract for `bits`.
        unsafe { observe_new_owner(bits) };
    }
}

#[inline]
fn recently_observed(bits: usize) -> bool {
    RECENT_READS.with(|recent| {
        let slot = &recent.words[((bits >> 3) ^ (bits >> 11)) & 255];
        bits != 0 && slot.replace(bits) == bits
    })
}

// This deliberately does not borrow STATE: fused setter projection already
// owns its mutable borrow. Each miss refreshes the ledger in its cold recorder
// before publishing the compiled gate or snapshotting a dependency.
#[cold]
#[inline(never)]
pub(super) fn reclaimed_collection_observations(epoch: u64) {
    // Keep the immutable policy branch entirely on the reclamation edge.
    // Off/Eager retain their identity-only words, but acknowledge this epoch
    // so subsequent reads do not enter the cold helper again.
    // Other heaps may reclaim concurrently; they cannot recycle this heap's
    // live owner. A migrating Context is covered by the installation reset.
    // try_with also permits final heap reclamation during TLS destruction.
    let _ = RECENT_READS.try_with(|recent| {
        if recent.observed.get() {
            recent.clear(epoch);
        } else {
            recent.epoch.set(epoch);
        }
    });
}

#[cold]
#[inline(never)]
pub(super) fn reset_recent_reads_for_heap_installation() {
    let _ = RECENT_READS.try_with(|recent| {
        recent.clear(super::gc::collection_observation_epoch());
    });
}

/// # Safety
/// `bits` must encode a live `TaggedValue` whose header remains valid for the
/// duration of this call.
#[cold]
#[inline(never)]
unsafe fn observe_new_owner(bits: usize) {
    // Misses acquire the shared epoch here, rather than on every cached read.
    // A real owner remains live while its pointer projection executes, even
    // if unrelated reclamation advances the global epoch concurrently.
    let publication_epoch = recent_publication_epoch();
    store_state::with_current_state_and_miss(bits, |state, revision| {
        let mut state = state.borrow_mut();
        if !state.has_recording_capture() {
            return;
        }
        if let Some(epoch) = publication_epoch {
            if state.observed.is_published_in_cache(epoch, bits) {
                debug_assert!(
                    bits & super::value::TAG_MASK != super::value::TAG_VECLIKE
                        || state.observed.has_slot_geometry(bits)
                        || unsafe { native_window_collection_owner(bits) }
                            != NativeWindowCollectionOwner::Slots,
                    "PublishedCache hit for live VecLike bits={bits:#x} must not skip Slots geometry promotion"
                );
                if let Some((last, outer)) = state.captures.split_last_mut()
                    && !last.overflow.is_overflow()
                    && last.publication_epoch == Some(epoch)
                {
                    match last.reads.insert_first_outcome(bits, revision) {
                        capture_storage::InsertFirstOutcome::Existing => return,
                        capture_storage::InsertFirstOutcome::Inserted => {}
                        capture_storage::InsertFirstOutcome::Overflow => {
                            last.overflow = CaptureOverflowReason::ReadLimit;
                        }
                    }
                    #[cfg(any(test, feature = "test-support"))]
                    OBSERVATION_STATE_ACCESSES.with(|count| count.set(count.get() + 1));
                    for capture in outer {
                        if capture.publication_epoch != Some(epoch) {
                            capture.publication_epoch = None;
                        }
                        if capture.overflow.is_overflow() {
                            continue;
                        }
                        if !capture.reads.insert_first(bits, revision) {
                            capture.overflow = CaptureOverflowReason::ReadLimit;
                        }
                    }
                    return;
                }
                record_observation(&mut state, bits, revision, Some(epoch));
                return;
            }
            if state.observed.was_refreshed_at(epoch)
                && state.captures.last().is_some_and(|capture| {
                    !capture.overflow.is_overflow()
                        && capture.publication_epoch == Some(epoch)
                        && capture.reads.contains_key(&bits)
                })
            {
                // First insertion recorded every active outer scope too. Keep
                // each scope's original revision; a subsequent write still makes
                // the certificate incoherent. A new nested scope starts empty.
                return;
            }
        }
        // SAFETY: caller upholds live-value contract for `bits`.
        unsafe { publish_observed_owner_in_state_at_epoch(&mut state, bits, publication_epoch) };
        record_observation(&mut state, bits, revision, publication_epoch);
    });
}

#[cold]
#[inline(never)]
fn observe_uncached(bits: usize) {
    store_state::note_recent_miss(bits);
    if ACTIVE.with(Cell::get) == ActiveFlag::ActiveWithSuspended {
        store_state::reject_foreign_capture_reads();
    }
    with_state(|state| {
        let mut state = state.borrow_mut();
        if !state.has_recording_capture() {
            return;
        }
        // A transitive cache hit must never dereference its old owner words.
        // Safe metadata filtering still refreshes its mutator's live bounds.
        refresh_observed_envelope(&mut state);
        let recent_epoch = recent_publication_epoch();
        let publication_epoch = recent_epoch.filter(|&epoch| {
            state.observed.was_refreshed_at(epoch)
                && state.observed.already_published_at_epoch(epoch, bits)
        });
        if recent_epoch.is_some() && publication_epoch.is_none() {
            // Off-mode certificates may contain an identity which was never
            // marked. Replay must not make its next real projection a RECENT
            // hit: that read alone can safely publish the live owner.
            RECENT_READS.with(|recent| recent.forget(bits));
        }
        record_observation(
            &mut state,
            bits,
            LispCollectionRevision::current(),
            publication_epoch,
        );
    });
}

// Both ordinary reads and fused setter projections use this recorder. Its
// caller owns STATE's borrow; no callback, heap barrier or recursive borrow is
// permitted here. An existing entry retains its first-read revision.
#[cold]
#[inline(never)]
fn record_observation(
    state: &mut State,
    bits: usize,
    revision: LispCollectionRevision,
    publication_epoch: Option<u64>,
) {
    #[cfg(any(test, feature = "test-support"))]
    OBSERVATION_STATE_ACCESSES.with(|count| count.set(count.get() + 1));
    for capture in &mut state.captures {
        if capture.publication_epoch != publication_epoch {
            capture.publication_epoch = None;
        }
        if capture.overflow.is_overflow() {
            continue;
        }
        if !capture.reads.insert_first(bits, revision) {
            capture.overflow = CaptureOverflowReason::ReadLimit;
        }
    }
}

/// Ordered protocol evidence for native/interpreter parity tests. Identities
/// remain words; taking this snapshot does not observe or dereference owners.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn journal_since_for_test(start: LispCollectionRevision) -> Option<Vec<usize>> {
    with_store(|store| {
        let count = store.sequence().wrapping_sub(start.sequence());
        if count > JOURNAL_SIZE as u64 {
            return None;
        }
        Some(
            (1..=count)
                .map(|offset| {
                    let sequence = start.sequence().wrapping_add(offset);
                    store.journal()[sequence as usize % JOURNAL_SIZE].get()
                })
                .collect(),
        )
    })
}

/// Complete a write in the store that already supplied its revision.
/// The caller retains that owner extent, with no callback or GC in between.
#[inline]
pub(super) fn record_write_in_store(store: &StoreState, value: TaggedValue, revision: u64) {
    store.record(value.bits(), revision);
}

/// A string byte store retains its original journal-before-read order.
/// Observation is a separate projection after this shared history step.
#[inline(always)]
pub(super) fn record_unprojected_write_in_store(store: &StoreState, value: TaggedValue) {
    if store.mutator.policy.get() == JournalPolicy::BeforeFirstCapture {
        record_unprojected_write_before_first_capture(store, value);
        return;
    }
    let revision = store.advance();
    store.record(value.bits(), revision);
}

#[cold]
#[inline(never)]
fn record_unprojected_write_before_first_capture(store: &StoreState, value: TaggedValue) {
    if history_required() {
        store.mutator.policy.set(JournalPolicy::JournalOnly);
        let revision = store.advance();
        store.record(value.bits(), revision);
    }
}

/// Preserve ordinary projection policy without an idle ACTIVE TLS read.
#[inline(always)]
pub(crate) fn observe_store_projection_in_store(store: &StoreState, value: TaggedValue) {
    if store.mutator.observe.get() {
        observe_store_projection_active(value);
    }
}

#[cold]
#[inline(never)]
fn observe_store_projection_active(value: TaggedValue) {
    observe(value);
}

/// The exact pointer projection performed by the four fused setters. A failed
/// Cons tag check observes nothing; veclike setters observe every veclike header
/// before rejecting a subtype. This is deliberately narrower than heap objects.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub enum WriteProjection {
    Cons,
    VecLike,
}

/// Journal this setter call, then observe its eligible pointer projection at
/// the new revision. Returns whether the tag permits that projection; after
/// return the caller may form its raw pointer without another observation.
///
/// This mutator alone owns STATE, ACTIVE, its revision and recent read probes.
/// Other mutators only upgrade the process history requirement. A prefix mode
/// checks that flag on every write until true, then permanently journals writes.
/// No Lisp state is cached, and STATE's borrow ends before the caller handles
/// a header, GC barrier, backing ownership, slot bounds, or the actual store.
#[inline(always)]
pub(super) fn record_projected_write(value: TaggedValue, projection: WriteProjection) -> bool {
    super::gc::with_store_state(|store| record_projected_write_in_store(store, value, projection))
}

#[inline(always)]
#[doc(hidden)]
pub fn record_projected_write_in_store(
    store: &StoreState,
    value: TaggedValue,
    projection: WriteProjection,
) -> bool {
    let projected = match projection {
        WriteProjection::Cons => value.is_cons(),
        WriteProjection::VecLike => value.is_veclike(),
    };
    if store.mutator.policy.get() != JournalPolicy::JournalOnly {
        record_projected_write_cold_policy(store, value, projected);
        return projected;
    }
    let revision = store.advance();
    store.record(value.bits(), revision);
    projected
}

// Every inline store carries only the policy-byte test and this cold edge.
// Prefix-policy transitions and active captures must not duplicate their
// bookkeeping at each native caller's store site.
#[cold]
#[inline(never)]
fn record_projected_write_cold_policy(store: &StoreState, value: TaggedValue, projected: bool) {
    match store.mutator.policy.get() {
        JournalPolicy::JournalAndObserve => {
            record_projected_write_observed(store, value, projected);
            return;
        }
        JournalPolicy::BeforeFirstCapture => {
            if !history_required() {
                return;
            }
            store.mutator.policy.set(JournalPolicy::JournalOnly);
        }
        JournalPolicy::JournalOnly => {}
    }
    let revision = store.advance();
    store.record(value.bits(), revision);
}

// Capture/recent/envelope TLS and the RefCell are confined to this active
// path. Owner publication still precedes the write; its first read records
// the new revision, so a setter-only capture rejects its own mutation.
#[cold]
#[inline(never)]
fn record_projected_write_observed(store: &StoreState, value: TaggedValue, projected: bool) {
    let recent = projected && recently_observed(value.bits());
    if projected && !recent {
        store_state::note_recent_miss(value.bits());
    }
    if projected && ACTIVE.with(Cell::get) == ActiveFlag::ActiveWithSuspended {
        store_state::reject_foreign_capture_reads();
    }
    with_state(|state| {
        let mut state = state.borrow_mut();
        let record_read = projected && !recent && state.has_recording_capture();
        if record_read {
            // SAFETY: `value` is a live projected `TaggedValue` owned by the mutator.
            unsafe { publish_observed_owner_in_state_at_epoch(&mut state, value.bits(), None) };
        }
        let revision = LispCollectionRevision::from_sequence(store.advance());
        store.record(value.bits(), revision.sequence());
        if record_read {
            record_observation(
                &mut state,
                value.bits(),
                revision,
                recent_publication_epoch(),
            );
        }
    });
}

mod capture_storage;
mod certificate_storage;
mod store_state;
// Internal only: the test-support surface publishes the read-only accessor
// functions above, never the RefCell-bearing accessor (LEAD 10:5xZ).
use store_state::with_state;
pub(crate) use store_state::{
    ObservationWorld, SourceObservationRestoreFailure, StoreState, clear_installed_store_heap,
    with_store,
};
#[doc(hidden)]
pub use store_state::{SourceObservationError, SourceObservationsDetached};

/// Address of the store protocol installed on this thread. Test census only.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn installed_store_address() -> *const StoreState {
    with_store(std::ptr::from_ref)
}

/// A detached observation owner installed as this thread's TLS sentinel.
///
/// No safe constructor. The guard keeps the extra `Rc` alive so a later census
/// still sees it. Not `Send`, `Sync`, `Clone`, or `Copy`.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub struct ObservationPlaceholderGuard {
    _owner: ObservationWorld,
    root: *const StoreState,
}

#[cfg(any(test, feature = "test-support"))]
impl ObservationPlaceholderGuard {
    /// # Safety
    /// The caller owns this thread's observation TLS and drops the guard
    /// before a sole-owner census of a different owner must succeed.
    #[doc(hidden)]
    pub unsafe fn install() -> Self {
        let owner = ObservationWorld::default();
        owner.install(crate::tagged::gc::BarrierWindow::NONE);
        let root = owner.root().as_ptr().cast_const();
        Self {
            _owner: owner,
            root,
        }
    }

    #[doc(hidden)]
    pub fn root(&self) -> *const StoreState {
        self.root
    }
}

#[cfg(any(test, feature = "test-support"))]
static_assertions::assert_not_impl_any!(ObservationPlaceholderGuard: Send, Sync, Clone, Copy);

mod compiled_journal;
#[cfg(not(feature = "test-support"))]
mod observed_envelope;
#[cfg(feature = "test-support")]
pub mod observed_envelope;
#[cfg(all(any(test, feature = "test-support"), not(feature = "test-support")))]
pub(crate) use compiled_journal::force_compiled_journal_for_test;
#[cfg(feature = "test-support")]
pub use compiled_journal::force_compiled_journal_for_test;
#[doc(hidden)]
pub use compiled_journal::{CompiledJournalMode, compiled_journal_mode, is_observed};

/// Snapshot only the current mutator's existing journal metadata. Installation
/// of a Context is exclusive on that mutator and republishes this envelope.
#[doc(hidden)]
pub fn compiled_observation_window() -> (usize, usize) {
    if compiled_journal_mode() != CompiledJournalMode::Observed
        || !super::gc::has_collection_observations()
    {
        return (usize::MAX, 0);
    }
    with_state(|state| {
        let mut state = state.borrow_mut();
        refresh_observed_envelope(&mut state);
        state.observed.full_bounds()
    })
}

/// Non-dump owner ranges and an exact empty gap for this actual heap's dump
/// span. Callers pass the new span explicitly when installing or republishing
/// a heap; the ordinary TLS barrier mirror may still describe its prior state.
#[doc(hidden)]
pub fn compiled_observation_gate(
    dump: super::gc::BarrierWindow,
) -> super::gc::CompiledObservationGate {
    compiled_observation_gate_for_world(&ObservationWorld::current(), dump)
}

/// Collector publication uses the named World's envelope even when another
/// World is selected in TLS. The caller owns its stopped/installation phase.
pub(crate) fn compiled_observation_gate_for_world(
    owner: &ObservationWorld,
    dump: super::gc::BarrierWindow,
) -> super::gc::CompiledObservationGate {
    if compiled_journal_mode() != CompiledJournalMode::Observed
        || !super::gc::has_collection_observations()
    {
        return super::gc::CompiledObservationGate::NONE;
    }
    owner.with_state(|state| {
        let mut state = state.borrow_mut();
        state.observed.refresh(dump);
        state.observed.gate()
    })
}

/// A native false-positive window hit can exclude its whole empty interval.
/// This is cold protocol refinement, not a Lisp-state cache: every locally
/// observed Cons/Vector/Record address bounds the chosen gap. A tiny cons gap
/// additionally supplies one exact exemption that survives gap replacement.
/// The caller has already rejected ordinary GC/dump barrier eligibility.
#[cold]
#[inline(never)]
pub(crate) fn exclude_unobserved_compiled_cons(bits: usize) -> bool {
    if compiled_journal_mode() != CompiledJournalMode::Observed
        || bits & super::value::TAG_MASK != super::value::TAG_CONS
        || bits & !super::value::TAG_MASK == 0
    {
        return false;
    }
    let dump = super::gc::current_collection_dump_window();
    with_state(|state| {
        let mut state = state.borrow_mut();
        let refreshed = state.observed.refresh(dump);
        let excluded = state.observed.exclude_unobserved(bits);
        if refreshed || excluded {
            super::gc::publish_collection_observation_window(state.observed.gate());
        }
        excluded
    })
}

fn publish_compiled_observation_window() {
    let dump = super::gc::current_collection_dump_window();
    let gate = compiled_observation_gate(dump);
    super::gc::publish_collection_observation_window(gate);
}

#[cold]
#[inline(never)]
fn refresh_observed_envelope(state: &mut State) {
    if compiled_journal_mode() != CompiledJournalMode::Observed {
        return;
    }
    let dump = super::gc::current_collection_dump_window();
    if state.observed.refresh(dump) {
        // The heap-side publisher accepts a prepared gate and does not call
        // back into STATE, whose borrow is already held here.
        super::gc::publish_collection_observation_window(state.observed.gate());
    }
}

#[cfg(test)]
#[cold]
#[inline(never)]
/// # Safety
/// `bits` must encode a live `TaggedValue` whose header (if non-cons) remains
/// valid and readable for the duration of this call.
unsafe fn publish_observed_owner_in_state(state: &mut State, bits: usize) -> bool {
    // SAFETY: caller upholds live-value contract for `bits`.
    unsafe { publish_observed_owner_in_state_at_epoch(state, bits, None) }
}

#[cold]
#[inline(never)]
/// # Safety
/// `bits` must encode a live `TaggedValue` whose header (if non-cons) remains
/// valid and readable for the duration of this call.
unsafe fn publish_observed_owner_in_state_at_epoch(
    state: &mut State,
    bits: usize,
    known_epoch: Option<u64>,
) -> bool {
    if compiled_journal_mode() != CompiledJournalMode::Observed {
        return false;
    }
    let epoch = known_epoch.unwrap_or_else(super::gc::collection_observation_epoch);
    // Same-epoch membership proves sticky publication, but reclamation on
    // another mutator can reuse a veclike address and mark its new lifetime
    // before this ledger refreshes. Promote cached native eligibility only
    // from a real live projection; stale certificate replay never reads a
    // header. Positive slot eligibility may conservatively survive reuse.
    let tag = bits & super::value::TAG_MASK;
    if state.observed.is_published_in_cache(epoch, bits) {
        debug_assert!(
            tag != super::value::TAG_VECLIKE
                || state.observed.has_slot_geometry(bits)
                || unsafe { native_window_collection_owner(bits) }
                    != NativeWindowCollectionOwner::Slots,
            "PublishedCache hit in publish_observed_owner_in_state_at_epoch for VecLike bits={bits:#x} must not skip Slots geometry promotion"
        );
        return false;
    }
    let promoted_geometry = if state.observed.already_published_at_epoch(epoch, bits) {
        if tag != super::value::TAG_VECLIKE || state.observed.has_slot_geometry(bits) {
            state.observed.note_published_in_cache(epoch, bits);
            return false;
        }
        // SAFETY: caller upholds live-value contract for `bits`.
        let live_geometry = unsafe { native_window_collection_owner(bits) };
        if live_geometry != NativeWindowCollectionOwner::Slots {
            state.observed.note_published_in_cache(epoch, bits);
            return false;
        }
        Some(live_geometry)
    } else {
        None
    };
    let dump = super::gc::current_collection_dump_window();
    let refreshed = state.observed.refresh(dump);
    if matches!(
        tag,
        super::value::TAG_CONS | super::value::TAG_STRING | super::value::TAG_VECLIKE
    ) && bits & !super::value::TAG_MASK != 0
    {
        // Another mutator may have published the shared mark first. Its mark
        // does not insert this identity into our private journal envelope.
        // Header subtype is immutable throughout this live owner's lifetime.
        // Capture only the eligibility fact here: reclamation and transitive
        // replay must never dereference the ledger's unrooted owner addresses.
        // SAFETY: caller upholds live-value contract for `bits`.
        let native_geometry =
            promoted_geometry.unwrap_or_else(|| unsafe { native_window_collection_owner(bits) });
        let changed = state.observed.insert(bits, native_geometry);
        // Between prunes the ledger can retain a dead lifetime's identity at
        // this reused address; its cleared mark must be published again.
        let newly = if changed || !super::gc::collection_observed_metadata(bits) {
            #[cfg(any(test, feature = "test-support"))]
            OBSERVED_OWNER_PUBLICATIONS.with(|count| count.set(count.get() + 1));
            // SAFETY: caller upholds live-value contract for `bits`.
            unsafe { super::gc::mark_collection_observed(bits) }
        } else {
            // The retained identity's exact metadata mark was found above.
            false
        };
        if refreshed || changed {
            super::gc::publish_collection_observation_window(state.observed.gate());
        }
        if let Some(current_epoch) = state.observed.current_epoch() {
            state.observed.note_published_in_cache(current_epoch, bits);
        }
        newly
    } else if refreshed {
        super::gc::publish_collection_observation_window(state.observed.gate());
        false
    } else {
        false
    }
}

/// Only these native-store owners rely on the shared address-window gate.
/// String stores use their own exact header-byte guard and journal shim, so
/// they keep marks/full ledger membership without constraining this geometry.
/// This cold publication caller owns a live pointer projection and State's
/// exclusive borrow, with no callback or safepoint. Raw tag/header decoding
/// avoids recursively observing through `as_veclike_ptr`/`veclike_type`.
/// Every owner still receives the same sticky mark and full publication-ledger
/// membership; this fact only limits native address-window geometry.
///
/// # Safety
/// If `bits` carries `TAG_VECLIKE`, `bits & !TAG_MASK` must point to a live,
/// aligned `VecLikeHeader` readable for the duration of this call.
#[inline]
unsafe fn native_window_collection_owner(bits: usize) -> NativeWindowCollectionOwner {
    use super::header::{VecLikeHeader, VecLikeType};
    match bits & super::value::TAG_MASK {
        super::value::TAG_CONS => NativeWindowCollectionOwner::Cons,
        super::value::TAG_VECLIKE => {
            // SAFETY: caller upholds that `bits` names a live non-null veclike
            // owner during its real first pointer projection.
            let header = unsafe { &*((bits & !super::value::TAG_MASK) as *const VecLikeHeader) };
            if matches!(header.type_tag, VecLikeType::Vector | VecLikeType::Record) {
                NativeWindowCollectionOwner::Slots
            } else {
                NativeWindowCollectionOwner::Other
            }
        }
        _ => NativeWindowCollectionOwner::Other,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeWindowCollectionOwner {
    Other,
    Cons,
    Slots,
}

/// Private RAII guard backing [`with_paused_capture_observations`].
///
/// Closure scoping makes escaping a `capture()`, out-of-order drops, and
/// `std::mem::forget` leaks unrepresentable at compile time.
///
/// `CAPTURE_SCOPES` stays 1:1 owned by `CollectionReadScope::begin`/`take` and
/// is NOT modified while paused: when paused in the current World with no
/// suspended foreign Worlds, `ACTIVE` is `ActiveFlag::Inactive` so `observe()`,
/// `is_active()`, and `reads_need_observation()` still take the fast inactive
/// path; when a foreign World is installed (`ActiveFlag::ActiveWithSuspended`),
/// `CAPTURE_SCOPES` remains non-zero so foreign reads deterministically invoke
/// `reject_foreign_capture_reads()` on the paused captures.
struct CollectionObservationPauseGuard {
    state: PauseGuardState,
    _not_send: std::marker::PhantomData<*const ()>,
}

enum PauseGuardState {
    NoOp,
    Paused { owner: ObservationWorld },
}

static_assertions::assert_not_impl_any!(
    CollectionObservationPauseGuard: Send,
    Sync,
    Clone,
    Copy
);

/// Execute `body` with collection-read observation temporarily suspended for
/// the current World's active capture scopes, while preserving write
/// journaling.
///
/// Used around arbitrary Lisp callbacks whose side effects are tracked
/// out-of-band (such as `fontification-functions`, whose buffer text-property
/// mutations trigger layout retries and whose declining runs are gated by
/// `snapshot_fontification_status_for_span`).
///
/// While `body` executes:
/// - Active captures in this World are parked in `State::paused_captures`, so
///   callback reads neither enter active captures nor publish transient heap
///   owners into `ObservedEnvelope` / `observation_radix`.
/// - Write journaling (`JournalPolicy::JournalOnly`), watched ticks, and
///   exposed-plist epochs stay active, so any mutation to a previously
///   observed collection or text-property table still invalidates enclosing
///   captures and retained certificates.
/// - Re-entrant nested captures opened inside `body` push onto a fresh capture
///   stack without leaking reads into the paused outer captures.
/// - Switching to a foreign World and performing reads still rejects the
///   paused captures with `CaptureOverflowReason::ForeignRead`.
/// - Returning or unwinding restores the paused captures and clears
///   `RECENT_READS`.
#[inline]
pub fn with_paused_capture_observations<R>(body: impl FnOnce() -> R) -> R {
    if ACTIVE.with(Cell::get) == ActiveFlag::Inactive {
        return body();
    }
    let _guard = pause_capture_observations_active();
    body()
}

#[cold]
#[inline(never)]
fn pause_capture_observations_active() -> CollectionObservationPauseGuard {
    let owner = ObservationWorld::current();
    let did_pause = owner.with_state(|state| {
        let mut state = state.borrow_mut();
        if state.captures.is_empty() {
            return false;
        }
        let paused = std::mem::take(&mut state.captures);
        state.paused_captures.push(paused);
        true
    });
    if !did_pause {
        return CollectionObservationPauseGuard {
            state: PauseGuardState::NoOp,
            _not_send: std::marker::PhantomData,
        };
    }
    clear_recent_reads();
    store_state::refresh_membership();
    CollectionObservationPauseGuard {
        state: PauseGuardState::Paused { owner },
        _not_send: std::marker::PhantomData,
    }
}

impl Drop for CollectionObservationPauseGuard {
    fn drop(&mut self) {
        let PauseGuardState::Paused { owner } = &self.state else {
            return;
        };
        owner.with_state(|state| {
            let mut state = state.borrow_mut();
            let paused = state
                .paused_captures
                .pop()
                .expect("balanced collection observation pause guard");
            debug_assert!(
                state.captures.is_empty(),
                "nested captures opened inside with_paused_capture_observations must exit before pause ends"
            );
            state.captures = paused;
        });
        if owner.is_current() {
            clear_recent_reads();
        }
        store_state::refresh_membership();
    }
}

/// Execute `body` while asserting (in debug and `test-support` builds) that
/// no observed Lisp collection read occurs. Compiles to a direct call with
/// zero overhead in release production builds.
///
/// Precondition: `body` must be synchronous and non-yielding (it must not park
/// a carrier or switch worlds while the scope is active).
///
/// Lazy derived-index publishers (such as `publish_endpoints_for`) wrap their
/// publication work in this scope so reintroducing a Lisp plist/heap walk
/// fails immediately instead of silently exhausting `MAX_READS` during a
/// caller's `collection_reads::capture`.
#[inline]
pub fn assert_no_observed_reads<R>(body: impl FnOnce() -> R) -> R {
    #[cfg(any(debug_assertions, feature = "test-support"))]
    {
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                FORBID_OBSERVED_READS.with(|depth| {
                    let prev = depth.get();
                    debug_assert!(prev > 0, "FORBID_OBSERVED_READS depth underflow");
                    depth.set(prev.saturating_sub(1));
                });
            }
        }
        FORBID_OBSERVED_READS.with(|depth| depth.set(depth.get() + 1));
        let _guard = Guard;
        body()
    }
    #[cfg(not(any(debug_assertions, feature = "test-support")))]
    {
        body()
    }
}

/// Observe reads made by `read`, rejecting reuse if its dependency budget or
/// coherent mutation history cannot be retained. No Lisp object is rooted.
///
/// The resulting certificate defaults to [`CertificateHolder::Pinned`]
/// (fail-closed): callers that store certificates inside an audited memo cache
/// dropped by `Context::release_observation_certificates_for_era_transition()`
/// should use [`capture_for_memo`].
pub fn capture<T>(read: impl FnOnce() -> T) -> (T, Option<CollectionReads>) {
    capture_with_holder(CertificateHolder::Pinned, read)
}

/// Like [`capture`], classifying the leased certificate as owned by an audited
/// releasable memo cache (`ReleasableMemoKind`).
pub fn capture_for_memo<T>(
    memo: ReleasableMemoKind,
    read: impl FnOnce() -> T,
) -> (T, Option<CollectionReads>) {
    capture_with_holder(CertificateHolder::ReleasableMemo(memo), read)
}

fn capture_with_holder<T>(
    holder: CertificateHolder,
    read: impl FnOnce() -> T,
) -> (T, Option<CollectionReads>) {
    let scope = CollectionReadScope::begin();
    let value = read();
    (value, scope.finish_with_holder(holder))
}

/// A bounded journal stamp for a plist synopsis held with the owning
/// interval table. It retains neither a World handle nor a certificate lease.
/// The table must discard it when the live spine membership changes.
#[derive(Debug)]
pub(crate) struct LivePlistJournal {
    reads: FxHashSet<usize>,
    journal_id: u64,
    captured: u64,
    verified: u64,
}

impl LivePlistJournal {
    /// Validate only in the producing World's current journal. Callers in an
    /// enclosing observation must inspect their own bounded plist directly.
    pub(crate) fn is_current(&mut self) -> bool {
        if is_active() || self.journal_id != ObservationWorld::current_journal_id() {
            return false;
        }
        with_store(|store| {
            let sequence = store.sequence();
            if !self.reads.is_empty() && sequence.wrapping_sub(self.captured) > JOURNAL_SIZE as u64
            {
                return false;
            }
            if self.verified != sequence
                && !unchanged_in_range(&self.reads, self.verified, sequence, store).0
            {
                return false;
            }
            self.verified = sequence;
            true
        })
    }
}

/// Materialize the read identities of a live plist traversal and release its
/// temporary lease before returning. The stamp cannot replay the reads into
/// another observation or participate in a World handoff.
pub(crate) fn capture_live_plist<T>(read: impl FnOnce() -> T) -> (T, Option<LivePlistJournal>) {
    let (value, certificate) = capture(read);
    let stamp = certificate.and_then(|certificate| {
        if !certificate.owner.is_current()
            || certificate.reads.has_category_watched_dependency()
            || certificate.reads.has_text_prop_watched_dependency()
            || certificate.reads.exposed_plist_epoch_dependency().is_some()
        {
            return None;
        }
        let sequence = certificate.owner.store().sequence();
        Some(LivePlistJournal {
            reads: certificate.reads.iter().copied().collect(),
            journal_id: ObservationWorld::current_journal_id(),
            captured: sequence,
            verified: sequence,
        })
    });
    (value, stamp)
}

/// Normalize derived inputs before observing an output. Dependencies read by
/// normalization remain live, but its own writes precede the output being
/// cached. Only this scope is rebased; an enclosing observation still rejects
/// writes to anything it read before normalization.
///
/// Defaults to [`CertificateHolder::Pinned`] (fail-closed); audited memo caches
/// should use [`capture_normalized_for_memo`].
pub fn capture_normalized<S, T>(
    state: &mut S,
    normalize: impl FnOnce(&mut S),
    read: impl FnOnce(&mut S) -> T,
) -> (T, Option<CollectionReads>) {
    capture_normalized_with_holder(CertificateHolder::Pinned, state, normalize, read)
}

/// Scoped capability to restart the owning `CollectionReadScope`'s capture
/// when a speculative read-and-retry loop discards its previous attempt and
/// starts a fresh pass from the current state (for example, after
/// `fontification-functions` mutated buffer text properties and layout retried
/// from scratch).
///
/// Bound to the exact capture slot pushed by its owning `CollectionReadScope`:
/// resetting clears only this capture (never any enclosing parent capture),
/// clears `RECENT_READS` so the fresh pass re-observes every collection it
/// reads, and rebases `started`, watched ticks, and overflow state to now.
pub struct CaptureRetryReset<'scope> {
    depth: usize,
    paused_depth: usize,
    owner: ObservationWorld,
    active: bool,
    _scope: std::marker::PhantomData<&'scope mut CollectionReadScope>,
}

static_assertions::assert_not_impl_any!(CaptureRetryReset<'static>: Send, Sync);

impl CaptureRetryReset<'_> {
    /// Discard reads recorded by a speculative attempt that is being retried
    /// from scratch, and start recording the fresh attempt from the current
    /// revision.
    pub fn reset_for_retry(&mut self) {
        if !self.active || !self.owner.is_current() {
            return;
        }
        self.owner.with_state(|state| {
            let mut state = state.borrow_mut();
            if state.paused_captures.len() != self.paused_depth
                || state.captures.len() != self.depth + 1
            {
                return;
            }
            let Some(capture) = state.captures.get_mut(self.depth) else {
                return;
            };
            clear_recent_reads();
            capture.reads.clear();
            capture.started = LispCollectionRevision::from_sequence(self.owner.store().sequence());
            capture.category_watched_tick = None;
            capture.text_prop_watched_tick = None;
            capture.exposed_plist_epoch = None;
            capture.overflow = CaptureOverflowReason::None;
            capture.publication_epoch = recent_publication_epoch();
        });
    }
}

/// Like [`capture_normalized`], classifying the leased certificate as owned by
/// an audited releasable memo cache (`ReleasableMemoKind`).
pub fn capture_normalized_for_memo<S, T>(
    memo: ReleasableMemoKind,
    state: &mut S,
    normalize: impl FnOnce(&mut S),
    read: impl FnOnce(&mut S) -> T,
) -> (T, Option<CollectionReads>) {
    capture_normalized_with_holder_and_retry(
        CertificateHolder::ReleasableMemo(memo),
        state,
        normalize,
        |state, _| read(state),
    )
}

/// Like [`capture_normalized_for_memo`], also supplying a scoped
/// [`CaptureRetryReset`] capability to the `read` closure so a converging
/// layout/query retry loop that discards an entire speculative attempt can
/// restart this capture cleanly for the fresh pass.
pub fn capture_normalized_with_retry_for_memo<S, T>(
    memo: ReleasableMemoKind,
    state: &mut S,
    normalize: impl FnOnce(&mut S),
    read: impl FnOnce(&mut S, &mut CaptureRetryReset<'_>) -> T,
) -> (T, Option<CollectionReads>) {
    capture_normalized_with_holder_and_retry(
        CertificateHolder::ReleasableMemo(memo),
        state,
        normalize,
        read,
    )
}

fn capture_normalized_with_holder<S, T>(
    holder: CertificateHolder,
    state: &mut S,
    normalize: impl FnOnce(&mut S),
    read: impl FnOnce(&mut S) -> T,
) -> (T, Option<CollectionReads>) {
    capture_normalized_with_holder_and_retry(holder, state, normalize, |state, _| read(state))
}

fn capture_normalized_with_holder_and_retry<S, T>(
    holder: CertificateHolder,
    state: &mut S,
    normalize: impl FnOnce(&mut S),
    read: impl FnOnce(&mut S, &mut CaptureRetryReset<'_>) -> T,
) -> (T, Option<CollectionReads>) {
    let mut scope = CollectionReadScope::begin();
    normalize(state);
    if scope.active {
        scope.owner.with_state(|state| {
            let mut state = state.borrow_mut();
            let capture = state.captures.last_mut().expect("normalization scope");
            let now = LispCollectionRevision::from_sequence(scope.owner.store().sequence());
            capture.started = now;
            capture.reads.rebase(now);
            if capture.category_watched_tick.is_some() {
                capture.category_watched_tick = Some(scope.owner.category_watched_tick());
            }
            if capture.text_prop_watched_tick.is_some() {
                capture.text_prop_watched_tick = Some(scope.owner.text_prop_watched_tick());
            }
            if capture.exposed_plist_epoch.is_some() {
                capture.exposed_plist_epoch =
                    Some(super::gc::current_exposed_plist_mutation_epoch());
            }
        });
    }
    let value = {
        let mut retry_reset = scope.retry_reset();
        read(state, &mut retry_reset)
    };
    (value, scope.finish_with_holder(holder))
}

#[cfg(test)]
#[path = "collection_reads/tests/collection_reads_test.rs"]
mod tests;

#[cfg(test)]
#[path = "collection_reads/tests/allocation_test.rs"]
mod allocation_tests;

#[cfg(test)]
#[path = "collection_reads/tests/recent_clear_test.rs"]
mod recent_clear_tests;

#[cfg(test)]
#[path = "collection_reads/tests/validation_cache_test.rs"]
mod validation_cache_tests;

#[cfg(test)]
#[path = "collection_reads/tests/no_op_string_clear_test.rs"]
mod no_op_string_clear_tests;

/// Round 3w (plan-3w.md section 7, C1): this World state lives in a
/// thread-local while its World's Baton holder runs, and in the World while
/// it is parked; the Green runtime moves it at each park and resume, so
/// every Lisp thread sees one value, as in GNU. The recent-read cache is
/// cleared instead: it only ever answers again. (N-mutator mode needs shared
/// storage instead: a recorded obligation.)
#[cold]
#[doc(hidden)]
pub fn world_state_placeholder() -> Box<dyn std::any::Any> {
    store_state::carried_placeholder()
}

#[cold]
#[doc(hidden)]
pub fn swap_world_state(slot: &mut dyn std::any::Any) {
    store_state::swap_carried(slot);
}

#[cfg(all(test, feature = "jit"))]
#[path = "collection_reads/tests/lazy_window_test.rs"]
mod lazy_window_tests;

#[cfg(all(test, feature = "jit"))]
#[path = "collection_reads/tests/observed_epoch_test.rs"]
mod observed_epoch_tests;

#[cfg(all(test, feature = "jit"))]
#[path = "collection_reads/tests/observed_collisions_test.rs"]
mod observed_collisions_tests;

#[cfg(all(test, feature = "jit"))]
#[path = "collection_reads/tests/observed_reused_subtype_test.rs"]
mod observed_reused_subtype_tests;

#[cfg(all(test, feature = "jit"))]
#[path = "collection_reads/tests/observed_sweep_amortization_test.rs"]
mod observed_sweep_amortization_tests;

#[cfg(all(test, feature = "jit"))]
#[path = "collection_reads/tests/observed_working_set_cache_test.rs"]
mod observed_working_set_cache_tests;

/// Carrier park: clear this thread's read-observation scope and recent-read
/// cache. `STATE` is World-carried by the swap protocol and is not touched.
#[doc(hidden)]
pub fn reset_carrier_tls() {
    ACTIVE.with(|slot| slot.set(ActiveFlag::Inactive));
    #[cfg(any(debug_assertions, feature = "test-support"))]
    FORBID_OBSERVED_READS.with(|slot| slot.set(0));
    // Epoch 0 is the fresh-thread value (`RecentReads::new`), so the snapshot
    // probe can compare a parked carrier with a fresh one; any later lookup
    // validates against the live epoch and misses.
    RECENT_READS.with(|recent| recent.clear(0));
}

/// Debug-only carrier TLS fingerprint for this module's classified records.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn carrier_tls_fingerprint(h: &mut u64) {
    crate::tls_fingerprint::mix(h, ACTIVE.with(|slot| slot.get() as u64));
    crate::tls_fingerprint::mix(h, FORBID_OBSERVED_READS.with(|slot| slot.get() as u64));
    crate::tls_fingerprint::mix(
        h,
        RECENT_READS.with(|r| {
            r.words
                .iter()
                .map(|w| w.get() as u64)
                .fold(0u64, |a, b| a.wrapping_add(b))
                ^ ((r.epoch.get()) << 1)
                ^ ((r.observed.get() as u64) << 2)
        }),
    );
}
