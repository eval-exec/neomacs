//! Immutable dependency buffers leased until their certificates retire.
//!
//! Free buffers contain no World handle. A live CollectionReads owns its
//! origin World and returns the buffer there, even after switching Worlds.
use super::{
    CertificateHolder, LispCollectionRevision, LiveCertificateHolders, ReleasableMemoKind,
    capture_storage::CaptureReads,
};
use crate::tagged::gc::ExposedPlistMutationEpoch;
use rustc_hash::FxHashSet;
use std::cell::Cell;
use std::mem::{MaybeUninit, align_of, size_of};

/// Monotonic incremental validation state for one immutable certificate.
///
/// A certificate's `storage.revision` is fixed at capture completion and its
/// `storage.reads` set never changes while leased. The mutator's mutation
/// journal only appends at strictly increasing sequence numbers, so:
/// - Any prefix `(storage.revision, sequence]` already checked and found clean
///   stays clean for all future validations while
///   `store.sequence() - storage.revision <= JOURNAL_SIZE`.
/// - Once invalidated (a dependency mutated or the `JOURNAL_SIZE` horizon from
///   `storage.revision` was exceeded), the certificate can never become valid
///   again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ValidationState {
    Unchecked,
    VerifiedThrough { sequence: u64 },
    Invalid,
}

#[derive(Debug)]
struct CertificateStorage {
    reads: FxHashSet<usize>,
    revision: LispCollectionRevision,
    category_watched_tick: Option<u64>,
    text_prop_watched_tick: Option<u64>,
    exposed_plist_epoch: Option<ExposedPlistMutationEpoch>,
    holder: CertificateHolder,
    validation: Cell<ValidationState>,
    #[cfg(any(test, feature = "test-support"))]
    full_validation_invocations: Cell<usize>,
    #[cfg(any(test, feature = "test-support"))]
    journal_slots_scanned: Cell<usize>,
}

/// Exact `hashbrown` 7/8-load-factor capacity ceilings for each pooled
/// [`CertificateSizeClass`]:
/// - `128` buckets -> `capacity() == 112` (`Small`: `1..=112` reads)
/// - `2_048` buckets -> `capacity() == 1_792` (`Medium`: `113..=1_792` reads)
/// - `32_768` buckets -> `capacity() == 28_672` (`Large`: `1_793..=16_384` reads)
///
/// Using the exact same tier ceilings for both `for_read_count` and
/// `for_backing_capacity` guarantees that every fresh capture recycles back
/// into the same size class that acquired it (zero boundary pool misses).
/// Any backing table grown above `LARGE_MAX_CAPACITY` (e.g. via repeated
/// [`CertificateLease::try_merge_verified`]) is dropped on recycle instead of
/// being retained in the pool.
const SMALL_MAX_CAPACITY: usize = 128 * 7 / 8;
const MEDIUM_MAX_CAPACITY: usize = 2_048 * 7 / 8;
const LARGE_MAX_CAPACITY: usize = 32_768 * 7 / 8;

const _: () = {
    assert!(SMALL_MAX_CAPACITY == 112);
    assert!(MEDIUM_MAX_CAPACITY == 1_792);
    assert!(LARGE_MAX_CAPACITY == 28_672);
    assert!(SMALL_MAX_CAPACITY < MEDIUM_MAX_CAPACITY);
    assert!(MEDIUM_MAX_CAPACITY < LARGE_MAX_CAPACITY);
    assert!(super::MAX_READS <= LARGE_MAX_CAPACITY);
};

/// Fixed per-class caps on idle pooled [`CertificateStorage`] instances.
///
/// Bounds idle memory across long GUI sessions (~900 KiB total ceiling across
/// all four classes) while preserving zero-allocation steady-state reuse for
/// repeated captures in every size class.
const EMPTY_POOL_CAP: usize = 32;
const SMALL_POOL_CAP: usize = 32;
const MEDIUM_POOL_CAP: usize = 16;
const LARGE_POOL_CAP: usize = 2;

/// Size class for pooled [`CertificateStorage`] backing tables.
///
/// Segregating idle certificates by capacity prevents cross-caller LIFO
/// capacity contamination (where tiny `WordWrap` / `observed_face_lookups`
/// memos pop and pin 160–320 KiB tables retired by large `Query` / `Layout`
/// captures) and bounds idle memory at rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CertificateSizeClass {
    Empty,
    Small,
    Medium,
    Large,
}

impl CertificateSizeClass {
    const fn for_read_count(count: usize) -> Self {
        if count == 0 {
            Self::Empty
        } else if count <= SMALL_MAX_CAPACITY {
            Self::Small
        } else if count <= MEDIUM_MAX_CAPACITY {
            Self::Medium
        } else {
            Self::Large
        }
    }

    const fn for_backing_capacity(capacity: usize) -> Option<Self> {
        if capacity == 0 {
            Some(Self::Empty)
        } else if capacity <= SMALL_MAX_CAPACITY {
            Some(Self::Small)
        } else if capacity <= MEDIUM_MAX_CAPACITY {
            Some(Self::Medium)
        } else if capacity <= LARGE_MAX_CAPACITY {
            Some(Self::Large)
        } else {
            None
        }
    }
}

/// Fixed-cap idle list for one [`CertificateSizeClass`].
///
/// `reserve_on_acquire` pre-allocates up to `CAP` pointer slots during
/// acquisition so `push_without_alloc` during retirement never allocates.
struct BoundedFreeList<const CAP: usize> {
    slots: Vec<Box<CertificateStorage>>,
}

impl<const CAP: usize> Default for BoundedFreeList<CAP> {
    fn default() -> Self {
        Self { slots: Vec::new() }
    }
}

impl<const CAP: usize> BoundedFreeList<CAP> {
    fn pop(&mut self) -> Option<Box<CertificateStorage>> {
        self.slots.pop()
    }

    fn reserve_on_acquire(&mut self) {
        if self.slots.capacity() < CAP {
            self.slots.reserve_exact(CAP - self.slots.len());
        }
    }

    /// Push `storage` if within `CAP` and already-reserved capacity; otherwise
    /// drop `storage` without allocating.
    fn push_without_alloc(&mut self, storage: Box<CertificateStorage>) {
        if self.slots.len() < CAP && self.slots.len() < self.slots.capacity() {
            self.slots.push(storage);
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.slots.len()
    }

    #[cfg(test)]
    fn total_backing_capacity(&self) -> usize {
        self.slots.iter().map(|s| s.reads.capacity()).sum()
    }
}

#[derive(Default)]
pub(super) struct CertificatePool {
    empty_free: BoundedFreeList<EMPTY_POOL_CAP>,
    small_free: BoundedFreeList<SMALL_POOL_CAP>,
    medium_free: BoundedFreeList<MEDIUM_POOL_CAP>,
    large_free: BoundedFreeList<LARGE_POOL_CAP>,
    leased: usize,
    pinned_leased: usize,
    layout_memo_leased: usize,
    query_memo_leased: usize,
    word_wrap_memo_leased: usize,
}

/// Cold handoff census of whether any certificates remain leased.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CertificateAvailability {
    Idle,
    Leased,
}

impl CertificatePool {
    fn total_holder_leased(&self) -> usize {
        self.pinned_leased
            + self.layout_memo_leased
            + self.query_memo_leased
            + self.word_wrap_memo_leased
    }

    fn pop_for_class(&mut self, class: CertificateSizeClass) -> Option<Box<CertificateStorage>> {
        match class {
            CertificateSizeClass::Empty => self.empty_free.pop(),
            CertificateSizeClass::Small => self.small_free.pop(),
            CertificateSizeClass::Medium => self.medium_free.pop(),
            CertificateSizeClass::Large => self.large_free.pop(),
        }
    }

    fn reserve_for_class(&mut self, class: CertificateSizeClass) {
        match class {
            CertificateSizeClass::Empty => self.empty_free.reserve_on_acquire(),
            CertificateSizeClass::Small => self.small_free.reserve_on_acquire(),
            CertificateSizeClass::Medium => self.medium_free.reserve_on_acquire(),
            CertificateSizeClass::Large => self.large_free.reserve_on_acquire(),
        }
    }

    fn push_or_drop_for_class(
        &mut self,
        class: CertificateSizeClass,
        storage: Box<CertificateStorage>,
    ) {
        match class {
            CertificateSizeClass::Empty => self.empty_free.push_without_alloc(storage),
            CertificateSizeClass::Small => self.small_free.push_without_alloc(storage),
            CertificateSizeClass::Medium => self.medium_free.push_without_alloc(storage),
            CertificateSizeClass::Large => self.large_free.push_without_alloc(storage),
        }
    }

    #[cfg(test)]
    fn idle_len(&self) -> usize {
        self.empty_free.len()
            + self.small_free.len()
            + self.medium_free.len()
            + self.large_free.len()
    }

    #[cfg(test)]
    fn idle_backing_capacity(&self) -> usize {
        self.empty_free.total_backing_capacity()
            + self.small_free.total_backing_capacity()
            + self.medium_free.total_backing_capacity()
            + self.large_free.total_backing_capacity()
    }

    fn holder_counter_mut(&mut self, holder: CertificateHolder) -> &mut usize {
        match holder {
            CertificateHolder::Pinned => &mut self.pinned_leased,
            CertificateHolder::ReleasableMemo(ReleasableMemoKind::Layout) => {
                &mut self.layout_memo_leased
            }
            CertificateHolder::ReleasableMemo(ReleasableMemoKind::Query) => {
                &mut self.query_memo_leased
            }
            CertificateHolder::ReleasableMemo(ReleasableMemoKind::WordWrap) => {
                &mut self.word_wrap_memo_leased
            }
        }
    }

    fn increment_holder(&mut self, holder: CertificateHolder) {
        let counter = self.holder_counter_mut(holder);
        match counter.checked_add(1) {
            Some(next) => *counter = next,
            None => {
                debug_assert!(
                    false,
                    "CertificatePool holder count overflow for {holder:?}"
                );
                tracing::error!(?holder, "CertificatePool holder count overflow");
            }
        }
    }

    fn decrement_holder(&mut self, holder: CertificateHolder) {
        let counter = self.holder_counter_mut(holder);
        match counter.checked_sub(1) {
            Some(next) => *counter = next,
            None => {
                debug_assert!(
                    false,
                    "CertificatePool holder count underflow for {holder:?}"
                );
                tracing::error!(?holder, "CertificatePool holder count underflow");
            }
        }
    }

    #[cold]
    pub(super) fn availability(&self) -> CertificateAvailability {
        debug_assert_eq!(self.total_holder_leased(), self.leased);
        if self.leased == 0 {
            CertificateAvailability::Idle
        } else {
            CertificateAvailability::Leased
        }
    }

    /// Whether any currently leased certificate is owned by a non-memo
    /// (`CertificateHolder::Pinned`) holder that
    /// `Context::release_observation_certificates_for_era_transition()` cannot
    /// drop.
    #[cold]
    pub(super) fn has_pinned_leases(&self) -> bool {
        debug_assert_eq!(self.total_holder_leased(), self.leased);
        self.pinned_leased > 0
    }

    /// Snapshot of currently leased certificates by holder class for
    /// post-release structural diagnostics.
    #[cold]
    pub(super) fn live_holders(&self, active_capture: bool) -> LiveCertificateHolders {
        debug_assert_eq!(self.total_holder_leased(), self.leased);
        LiveCertificateHolders {
            pinned: self.pinned_leased,
            layout_memo: self.layout_memo_leased,
            query_memo: self.query_memo_leased,
            word_wrap_memo: self.word_wrap_memo_leased,
            active_capture,
        }
    }

    pub(super) fn acquire(
        &mut self,
        reads: &CaptureReads,
        revision: LispCollectionRevision,
        category_watched_tick: Option<u64>,
        text_prop_watched_tick: Option<u64>,
        exposed_plist_epoch: Option<ExposedPlistMutationEpoch>,
        holder: CertificateHolder,
    ) -> CertificateLease {
        let class = CertificateSizeClass::for_read_count(reads.len());
        let mut storage = self.pop_for_class(class).unwrap_or_else(|| {
            // Reserve the class's fixed cap during acquisition so retirement
            // itself never has to allocate.
            self.reserve_for_class(class);
            Box::new(CertificateStorage {
                reads: FxHashSet::default(),
                revision,
                category_watched_tick,
                text_prop_watched_tick,
                exposed_plist_epoch,
                holder,
                validation: Cell::new(ValidationState::Unchecked),
                #[cfg(any(test, feature = "test-support"))]
                full_validation_invocations: Cell::new(0),
                #[cfg(any(test, feature = "test-support"))]
                journal_slots_scanned: Cell::new(0),
            })
        });
        storage.reads.extend(reads.keys().copied());
        storage.revision = revision;
        storage.category_watched_tick = category_watched_tick;
        storage.text_prop_watched_tick = text_prop_watched_tick;
        storage.exposed_plist_epoch = exposed_plist_epoch;
        storage.holder = holder;
        storage.validation.set(ValidationState::Unchecked);
        #[cfg(any(test, feature = "test-support"))]
        storage.full_validation_invocations.set(0);
        #[cfg(any(test, feature = "test-support"))]
        storage.journal_slots_scanned.set(0);
        match self.leased.checked_add(1) {
            Some(next) => self.leased = next,
            None => {
                debug_assert!(false, "CertificatePool leased count overflow");
                tracing::error!("CertificatePool leased count overflow");
            }
        }
        self.increment_holder(holder);
        CertificateLease {
            storage: Some(storage),
            _reserve: [MaybeUninit::uninit(); LEASE_RESERVE],
        }
    }

    pub(super) fn reclassify(
        &mut self,
        lease: &mut CertificateLease,
        new_holder: CertificateHolder,
    ) {
        let Some(storage) = lease.storage.as_mut() else {
            return;
        };
        let old_holder = storage.holder;
        if old_holder == new_holder {
            return;
        }
        storage.holder = new_holder;
        self.decrement_holder(old_holder);
        self.increment_holder(new_holder);
    }

    pub(super) fn recycle(&mut self, lease: &mut CertificateLease) {
        if let Some(mut storage) = lease.storage.take() {
            let old_holder = storage.holder;
            self.decrement_holder(old_holder);
            match self.leased.checked_sub(1) {
                Some(next) => self.leased = next,
                None => {
                    debug_assert!(false, "CertificatePool leased count underflow");
                    tracing::error!("CertificatePool leased count underflow");
                }
            }
            storage.holder = CertificateHolder::Pinned;
            storage.reads.clear();
            // Classify by actual backing capacity (which may have grown via
            // `try_merge_verified`), dropping oversized or excess entries.
            if let Some(class) =
                CertificateSizeClass::for_backing_capacity(storage.reads.capacity())
            {
                self.push_or_drop_for_class(class, storage);
            }
        }
    }
}

type LegacySet = rustc_hash::FxHashSet<usize>;
const LEASE_RESERVE: usize = size_of::<LegacySet>() - size_of::<usize>();

/// A completed certificate sees only immutable identities. Empty
/// storage occurs only during retirement; all accessors remain total there.
/// Preserve the old hash set's footprint in existing redisplay TLS caches.
#[derive(Debug)]
#[repr(C)]
pub(super) struct CertificateLease {
    storage: Option<Box<CertificateStorage>>,
    _reserve: [MaybeUninit<u8>; LEASE_RESERVE],
}

const _: () = {
    assert!(size_of::<CertificateLease>() == size_of::<LegacySet>());
    assert!(align_of::<CertificateLease>() == align_of::<LegacySet>());
};

impl CertificateLease {
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn holder(&self) -> CertificateHolder {
        self.storage
            .as_ref()
            .map_or(CertificateHolder::Pinned, |storage| storage.holder)
    }

    pub(super) fn has_category_watched_dependency(&self) -> bool {
        self.storage
            .as_ref()
            .is_some_and(|storage| storage.category_watched_tick.is_some())
    }

    pub(super) fn has_text_prop_watched_dependency(&self) -> bool {
        self.storage
            .as_ref()
            .is_some_and(|storage| storage.text_prop_watched_tick.is_some())
    }

    pub(super) fn exposed_plist_epoch_dependency(&self) -> Option<ExposedPlistMutationEpoch> {
        self.storage
            .as_ref()
            .and_then(|storage| storage.exposed_plist_epoch)
    }

    pub(super) fn validate(
        &self,
        store: &super::StoreState,
        current_category_watched_tick: u64,
        current_text_prop_watched_tick: u64,
        current_exposed_plist_epoch: ExposedPlistMutationEpoch,
    ) -> bool {
        let Some(storage) = self.storage.as_ref() else {
            return false;
        };
        if let Some(expected_tick) = storage.category_watched_tick
            && current_category_watched_tick != expected_tick
        {
            storage.validation.set(ValidationState::Invalid);
            return false;
        }
        if let Some(expected_tick) = storage.text_prop_watched_tick
            && current_text_prop_watched_tick != expected_tick
        {
            storage.validation.set(ValidationState::Invalid);
            return false;
        }
        if let Some(expected_epoch) = storage.exposed_plist_epoch
            && current_exposed_plist_epoch != expected_epoch
        {
            storage.validation.set(ValidationState::Invalid);
            return false;
        }
        let sequence = store.sequence();
        let scan_from = match storage.validation.get() {
            ValidationState::Invalid => return false,
            ValidationState::VerifiedThrough { sequence: verified } if verified == sequence => {
                return true;
            }
            ValidationState::VerifiedThrough { sequence: verified } => {
                // An observation that read zero mutable collections cannot be
                // invalidated by unrelated writes even after the bounded
                // journal wraps.
                if storage.reads.is_empty() {
                    storage
                        .validation
                        .set(ValidationState::VerifiedThrough { sequence });
                    return true;
                }
                verified
            }
            ValidationState::Unchecked => storage.revision.sequence(),
        };
        #[cfg(any(test, feature = "test-support"))]
        storage
            .full_validation_invocations
            .set(storage.full_validation_invocations.get() + 1);
        // The owner's journal cannot change without advancing its sequence;
        // this numeric validation runs no callbacks or safepoints. Keep the
        // ORIGINAL capture revision: incremental checks never rebase or extend
        // its bounded `JOURNAL_SIZE` history. World admission, lifetime and
        // transitive observation remain the caller's responsibility even when
        // this predicate is memoized.
        if !storage.reads.is_empty()
            && sequence.wrapping_sub(storage.revision.sequence()) > super::JOURNAL_SIZE as u64
        {
            storage.validation.set(ValidationState::Invalid);
            return false;
        }
        let (unchanged, scanned) =
            super::unchanged_in_range(&storage.reads, scan_from, sequence, store);
        #[cfg(any(test, feature = "test-support"))]
        storage
            .journal_slots_scanned
            .set(storage.journal_slots_scanned.get() + scanned);
        let _ = scanned;
        if unchanged {
            storage
                .validation
                .set(ValidationState::VerifiedThrough { sequence });
            true
        } else {
            storage.validation.set(ValidationState::Invalid);
            false
        }
    }

    pub(super) fn invalidate(&self) {
        if let Some(storage) = self.storage.as_ref() {
            storage.validation.set(ValidationState::Invalid);
        }
    }

    /// Merge another same-world verified certificate into `self`, preserving
    /// the more conservative (earlier) `JOURNAL_SIZE` horizon among non-empty
    /// read sets, any category-watched / text-prop-watched dependency ticks,
    /// and any exposed-plist mutation epoch dependency.
    pub(super) fn try_merge_verified(
        &mut self,
        other: &CertificateLease,
        store: &super::StoreState,
        current_category_watched_tick: u64,
        current_text_prop_watched_tick: u64,
        current_exposed_plist_epoch: ExposedPlistMutationEpoch,
    ) -> bool {
        if !self.validate(
            store,
            current_category_watched_tick,
            current_text_prop_watched_tick,
            current_exposed_plist_epoch,
        ) || !other.validate(
            store,
            current_category_watched_tick,
            current_text_prop_watched_tick,
            current_exposed_plist_epoch,
        ) {
            self.invalidate();
            return false;
        }
        let (Some(dst), Some(src)) = (self.storage.as_mut(), other.storage.as_ref()) else {
            return false;
        };
        let sequence = store.sequence();
        if !src.reads.is_empty() {
            if dst.reads.is_empty() {
                dst.revision = src.revision;
            } else if sequence.wrapping_sub(src.revision.sequence())
                > sequence.wrapping_sub(dst.revision.sequence())
            {
                dst.revision = src.revision;
            }
            dst.reads.extend(src.reads.iter().copied());
        }
        if dst.category_watched_tick.is_none() {
            dst.category_watched_tick = src.category_watched_tick;
        }
        if dst.text_prop_watched_tick.is_none() {
            dst.text_prop_watched_tick = src.text_prop_watched_tick;
        }
        if dst.exposed_plist_epoch.is_none() {
            dst.exposed_plist_epoch = src.exposed_plist_epoch;
        }
        dst.validation
            .set(ValidationState::VerifiedThrough { sequence });
        true
    }

    /// Merge a validated capture directly into `self` without allocating or
    /// filling an intermediate certificate `FxHashSet`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_merge_capture(
        &mut self,
        captured: &CaptureReads,
        captured_revision: LispCollectionRevision,
        captured_category_watched_tick: Option<u64>,
        captured_text_prop_watched_tick: Option<u64>,
        captured_exposed_plist_epoch: Option<ExposedPlistMutationEpoch>,
        store: &super::StoreState,
        current_category_watched_tick: u64,
        current_text_prop_watched_tick: u64,
        current_exposed_plist_epoch: ExposedPlistMutationEpoch,
    ) -> bool {
        if !self.validate(
            store,
            current_category_watched_tick,
            current_text_prop_watched_tick,
            current_exposed_plist_epoch,
        ) {
            self.invalidate();
            return false;
        }
        let Some(dst) = self.storage.as_mut() else {
            return false;
        };
        let sequence = store.sequence();
        if captured.len() > 0 {
            if dst.reads.is_empty() {
                dst.revision = captured_revision;
            } else if sequence.wrapping_sub(captured_revision.sequence())
                > sequence.wrapping_sub(dst.revision.sequence())
            {
                dst.revision = captured_revision;
            }
            for &bits in captured.keys() {
                dst.reads.insert(bits);
            }
        }
        if dst.category_watched_tick.is_none() {
            dst.category_watched_tick = captured_category_watched_tick;
        }
        if dst.text_prop_watched_tick.is_none() {
            dst.text_prop_watched_tick = captured_text_prop_watched_tick;
        }
        if dst.exposed_plist_epoch.is_none() {
            dst.exposed_plist_epoch = captured_exposed_plist_epoch;
        }
        dst.validation
            .set(ValidationState::VerifiedThrough { sequence });
        true
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn full_validation_invocations_for_test(&self) -> usize {
        self.storage
            .as_ref()
            .map_or(0, |storage| storage.full_validation_invocations.get())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn journal_slots_scanned_for_test(&self) -> usize {
        self.storage
            .as_ref()
            .map_or(0, |storage| storage.journal_slots_scanned.get())
    }

    #[cfg(test)]
    pub(super) fn dependencies(&self) -> Option<(&FxHashSet<usize>, LispCollectionRevision)> {
        self.storage
            .as_ref()
            .map(|storage| (&storage.reads, storage.revision))
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &usize> {
        self.storage.iter().flat_map(|storage| storage.reads.iter())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn contains(&self, bits: &usize) -> bool {
        self.storage
            .as_ref()
            .is_some_and(|storage| storage.reads.contains(bits))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn is_empty(&self) -> bool {
        self.storage
            .as_ref()
            .is_none_or(|storage| storage.reads.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pooled_certificate_does_not_retain_prior_dependencies() {
        let mut pool = CertificatePool::default();
        let mut reads = CaptureReads::default();
        for (generation, count) in [24, 512, 0, 1].into_iter().enumerate() {
            let revision = LispCollectionRevision::from_sequence(generation as u64);
            let expected: std::collections::BTreeSet<_> =
                (1..=count).map(|index| (index << 8) | generation).collect();
            for &bits in &expected {
                assert!(reads.insert_first(bits, revision));
            }
            let mut lease = pool.acquire(
                &reads,
                revision,
                None,
                None,
                None,
                CertificateHolder::Pinned,
            );
            assert_eq!(lease.dependencies().unwrap().1, revision);
            assert_eq!(lease.iter().count(), count);
            for bits in 0..=((512 << 8) | generation) {
                assert_eq!(lease.contains(&bits), expected.contains(&bits));
            }
            pool.recycle(&mut lease);
            reads.clear();
        }
        assert_eq!(pool.empty_free.len(), 1);
        assert_eq!(
            pool.small_free.len(),
            1,
            "24-read and 1-read leases reuse the same Small slot"
        );
        assert_eq!(pool.medium_free.len(), 1);
        assert_eq!(pool.large_free.len(), 0);
        assert_eq!(pool.availability(), CertificateAvailability::Idle);
    }

    #[test]
    fn retired_certificate_accessors_are_total() {
        let mut reads = CaptureReads::default();
        let revision = LispCollectionRevision::from_sequence(0);
        assert!(reads.insert_first(7, revision));
        let mut pool = CertificatePool::default();
        let mut lease = pool.acquire(
            &reads,
            revision,
            None,
            None,
            None,
            CertificateHolder::Pinned,
        );
        assert!(lease.contains(&7));
        assert_eq!(lease.dependencies().unwrap().1, revision);
        pool.recycle(&mut lease);
        assert!(lease.is_empty());
        assert!(lease.dependencies().is_none());
        assert_eq!(lease.iter().count(), 0);
        assert!(!lease.contains(&7));
        assert_eq!(lease.full_validation_invocations_for_test(), 0);
        pool.recycle(&mut lease);
        assert_eq!(pool.idle_len(), 1, "retirement cannot return a lease twice");
    }

    #[test]
    fn reacquired_certificate_resets_validation_at_the_same_sequence() {
        let mut pool = CertificatePool::default();
        let mut reads = CaptureReads::default();
        let original = LispCollectionRevision::current();
        assert!(reads.insert_first(8, original));
        let mut lease = pool.acquire(
            &reads,
            original,
            None,
            None,
            None,
            CertificateHolder::Pinned,
        );
        let epoch = crate::tagged::gc::current_exposed_plist_mutation_epoch();
        super::super::with_store(|store| {
            let revision = store.advance();
            store.record(8, revision);
            assert!(!lease.validate(store, 0, 0, epoch));
            assert_eq!(lease.full_validation_invocations_for_test(), 1);
            let sequence = store.sequence();
            pool.recycle(&mut lease);

            reads.clear();
            let current = LispCollectionRevision::from_sequence(sequence);
            assert!(reads.insert_first(16, current));
            let mut next =
                pool.acquire(&reads, current, None, None, None, CertificateHolder::Pinned);
            assert_eq!(next.full_validation_invocations_for_test(), 0);
            assert_eq!(store.sequence(), sequence);
            assert!(
                next.validate(store, 0, 0, epoch),
                "a prior rejection at this sequence belongs to the retired lease"
            );
            assert_eq!(next.full_validation_invocations_for_test(), 1);
            assert_eq!(
                pool.idle_len(),
                0,
                "the same Small backing allocation must be reused"
            );
            pool.recycle(&mut next);
            assert_eq!(pool.small_free.len(), 1);
        });
    }

    #[test]
    fn certificate_pool_tracks_pinned_vs_releasable_memo_holders() {
        use super::super::ReleasableMemoKind;

        let mut pool = CertificatePool::default();
        let reads = CaptureReads::default();
        let rev = LispCollectionRevision::from_sequence(0);

        assert_eq!(pool.availability(), CertificateAvailability::Idle);
        assert!(!pool.has_pinned_leases());

        let mut layout_memo = pool.acquire(
            &reads,
            rev,
            None,
            None,
            None,
            CertificateHolder::ReleasableMemo(ReleasableMemoKind::Layout),
        );
        assert_eq!(pool.availability(), CertificateAvailability::Leased);
        assert!(!pool.has_pinned_leases());
        assert_eq!(
            pool.live_holders(false),
            LiveCertificateHolders {
                layout_memo: 1,
                ..LiveCertificateHolders::default()
            }
        );
        assert_eq!(
            format!("{}", pool.live_holders(false)),
            "releasable_memo(Layout)=1"
        );
        assert_eq!(
            layout_memo.holder(),
            CertificateHolder::ReleasableMemo(ReleasableMemoKind::Layout)
        );

        let mut pinned = pool.acquire(&reads, rev, None, None, None, CertificateHolder::Pinned);
        assert!(pool.has_pinned_leases());
        assert_eq!(
            format!("{}", pool.live_holders(false)),
            "pinned=1, releasable_memo(Layout)=1"
        );
        assert_eq!(pinned.holder(), CertificateHolder::Pinned);

        pool.reclassify(
            &mut pinned,
            CertificateHolder::ReleasableMemo(ReleasableMemoKind::WordWrap),
        );
        assert!(!pool.has_pinned_leases());
        assert_eq!(pool.availability(), CertificateAvailability::Leased);
        assert_eq!(
            format!("{}", pool.live_holders(false)),
            "releasable_memo(Layout)=1, releasable_memo(WordWrap)=1"
        );
        assert_eq!(
            pinned.holder(),
            CertificateHolder::ReleasableMemo(ReleasableMemoKind::WordWrap)
        );

        pool.recycle(&mut layout_memo);
        let mut pinned_reused =
            pool.acquire(&reads, rev, None, None, None, CertificateHolder::Pinned);
        assert!(pool.has_pinned_leases());
        pool.recycle(&mut pinned_reused);
        assert!(!pool.has_pinned_leases());
        pool.recycle(&mut pinned);
        assert_eq!(pool.availability(), CertificateAvailability::Idle);
        assert!(pool.live_holders(false).is_empty());
        assert_eq!(pool.pinned_leased, 0);
    }

    /// Regression for #1233: large query captures retiring onto the pool must
    /// neither contaminate subsequent small memos with 160–320 KiB backing
    /// tables nor accumulate unbounded idle tables across long sessions.
    #[test]
    fn certificate_pool_prevents_cross_caller_capacity_contamination_and_bounds_idle_memory_1233() {
        let mut pool = CertificatePool::default();
        let rev = LispCollectionRevision::from_sequence(0);

        let mut large_reads = CaptureReads::default();
        for index in 1..=15_000usize {
            assert!(large_reads.insert_first((index << 8) | 1, rev));
        }
        let mut small_reads = CaptureReads::default();
        assert!(small_reads.insert_first((1 << 8) | 2, rev));
        let empty_reads = CaptureReads::default();

        let mut pinned_small_memos = Vec::new();
        for _ in 0..120 {
            let mut large = pool.acquire(
                &large_reads,
                rev,
                None,
                None,
                None,
                CertificateHolder::ReleasableMemo(ReleasableMemoKind::Query),
            );
            assert!(large.dependencies().unwrap().0.capacity() >= 15_000);
            pool.recycle(&mut large);

            // A tiny memo acquired immediately after a large capture retires
            // must receive a Small (not Large) backing table.
            let small = pool.acquire(
                &small_reads,
                rev,
                None,
                None,
                None,
                CertificateHolder::ReleasableMemo(ReleasableMemoKind::WordWrap),
            );
            assert!(
                small.dependencies().unwrap().0.capacity() <= SMALL_MAX_CAPACITY,
                "small memo was contaminated with oversized capacity {}",
                small.dependencies().unwrap().0.capacity()
            );
            pinned_small_memos.push(small);

            let mut empty = pool.acquire(
                &empty_reads,
                rev,
                None,
                None,
                None,
                CertificateHolder::ReleasableMemo(ReleasableMemoKind::Layout),
            );
            assert_eq!(empty.dependencies().unwrap().0.capacity(), 0);
            pool.recycle(&mut empty);
        }

        // Now burst 20 concurrent large leases and retire them together alongside
        // all 120 small memos: idle pool counts and total backing capacity must
        // stay strictly bounded.
        let mut burst_large: Vec<_> = (0..20)
            .map(|_| {
                pool.acquire(
                    &large_reads,
                    rev,
                    None,
                    None,
                    None,
                    CertificateHolder::ReleasableMemo(ReleasableMemoKind::Query),
                )
            })
            .collect();
        for lease in &mut burst_large {
            pool.recycle(lease);
        }
        for lease in &mut pinned_small_memos {
            pool.recycle(lease);
        }

        assert_eq!(pool.availability(), CertificateAvailability::Idle);
        assert!(pool.empty_free.len() <= EMPTY_POOL_CAP);
        assert!(pool.small_free.len() <= SMALL_POOL_CAP);
        assert!(pool.medium_free.len() <= MEDIUM_POOL_CAP);
        assert!(pool.large_free.len() <= LARGE_POOL_CAP);
        assert!(
            pool.idle_backing_capacity()
                <= SMALL_POOL_CAP * SMALL_MAX_CAPACITY
                    + MEDIUM_POOL_CAP * MEDIUM_MAX_CAPACITY
                    + LARGE_POOL_CAP * LARGE_MAX_CAPACITY,
            "idle backing capacity {} exceeded bounded ceiling",
            pool.idle_backing_capacity()
        );
    }

    /// Regression for #1233: a certificate whose backing table grows past
    /// `LARGE_MAX_CAPACITY` via `try_merge_verified` is dropped on recycle
    /// rather than retained in the pool.
    #[test]
    fn oversized_merged_certificate_is_dropped_on_recycle_1233() {
        let mut pool = CertificatePool::default();
        let epoch = crate::tagged::gc::current_exposed_plist_mutation_epoch();
        super::super::with_store(|store| {
            let rev = LispCollectionRevision::from_sequence(store.sequence());
            let mut reads_a = CaptureReads::default();
            for index in 1..=16_000usize {
                assert!(reads_a.insert_first((index << 8) | 1, rev));
            }
            let mut reads_b = CaptureReads::default();
            for index in 16_001..=32_000usize {
                assert!(reads_b.insert_first((index << 8) | 1, rev));
            }
            let mut lease_a = pool.acquire(
                &reads_a,
                rev,
                None,
                None,
                None,
                CertificateHolder::ReleasableMemo(ReleasableMemoKind::Layout),
            );
            let mut lease_b = pool.acquire(
                &reads_b,
                rev,
                None,
                None,
                None,
                CertificateHolder::ReleasableMemo(ReleasableMemoKind::Layout),
            );
            assert!(lease_a.try_merge_verified(&lease_b, store, 0, 0, epoch));
            assert!(
                lease_a.dependencies().unwrap().0.capacity() > LARGE_MAX_CAPACITY,
                "merged certificate should exceed LARGE_MAX_CAPACITY"
            );
            pool.recycle(&mut lease_a);
            assert_eq!(
                pool.large_free.len(),
                0,
                "oversized merged certificate must be dropped on recycle"
            );
            pool.recycle(&mut lease_b);
            assert_eq!(pool.large_free.len(), 1);
            assert_eq!(pool.availability(), CertificateAvailability::Idle);
        });
    }

    /// Regression for #1233: every read count across `hashbrown` tier
    /// boundaries recycles into the exact same size class that acquired it,
    /// guaranteeing steady-state single-slot reuse without pool misses.
    #[test]
    fn certificate_pool_size_classes_align_with_hashbrown_tiers_1233() {
        let rev = LispCollectionRevision::from_sequence(0);
        for count in [
            0usize, 1, 56, 57, 64, 65, 112, 113, 896, 897, 1_024, 1_025, 1_500, 1_792, 1_793,
            16_384,
        ] {
            let mut pool = CertificatePool::default();
            let mut reads = CaptureReads::default();
            for index in 1..=count {
                assert!(reads.insert_first((index << 8) | 1, rev));
            }
            let expected_class = CertificateSizeClass::for_read_count(count);
            for _ in 0..4 {
                let mut lease =
                    pool.acquire(&reads, rev, None, None, None, CertificateHolder::Pinned);
                let cap = lease.dependencies().unwrap().0.capacity();
                assert_eq!(
                    CertificateSizeClass::for_backing_capacity(cap),
                    Some(expected_class),
                    "count={count} produced backing capacity={cap} outside {expected_class:?}"
                );
                pool.recycle(&mut lease);
                assert_eq!(
                    pool.idle_len(),
                    1,
                    "count={count} must recycle into and reuse the same single {expected_class:?} slot"
                );
            }
        }
    }

    /// Regression for #1233: if a `Small` certificate grows into `Medium` via
    /// `try_merge_verified` before `medium_free` has ever been acquired,
    /// `recycle()` drops it cleanly without allocating `medium_free`.
    #[test]
    fn promoted_merge_into_unreserved_class_drops_without_allocating_1233() {
        let mut pool = CertificatePool::default();
        let epoch = crate::tagged::gc::current_exposed_plist_mutation_epoch();
        super::super::with_store(|store| {
            let rev = LispCollectionRevision::from_sequence(store.sequence());
            let mut reads_a = CaptureReads::default();
            for index in 1..=80usize {
                assert!(reads_a.insert_first((index << 8) | 1, rev));
            }
            let mut reads_b = CaptureReads::default();
            for index in 81..=160usize {
                assert!(reads_b.insert_first((index << 8) | 1, rev));
            }
            let mut lease_a = pool.acquire(
                &reads_a,
                rev,
                None,
                None,
                None,
                CertificateHolder::ReleasableMemo(ReleasableMemoKind::Layout),
            );
            let mut lease_b = pool.acquire(
                &reads_b,
                rev,
                None,
                None,
                None,
                CertificateHolder::ReleasableMemo(ReleasableMemoKind::Layout),
            );
            assert_eq!(pool.medium_free.slots.capacity(), 0);
            assert!(lease_a.try_merge_verified(&lease_b, store, 0, 0, epoch));
            assert_eq!(
                CertificateSizeClass::for_backing_capacity(
                    lease_a.dependencies().unwrap().0.capacity()
                ),
                Some(CertificateSizeClass::Medium)
            );
            pool.recycle(&mut lease_a);
            assert_eq!(
                pool.medium_free.slots.capacity(),
                0,
                "recycle() must not allocate an unreserved Medium free list"
            );
            assert_eq!(pool.medium_free.len(), 0);
            pool.recycle(&mut lease_b);
            assert_eq!(pool.small_free.len(), 1);
            assert_eq!(pool.availability(), CertificateAvailability::Idle);
        });
    }
}
