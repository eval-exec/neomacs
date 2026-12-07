//! One owner's era reserve, granted at an all-owner stop.
//!
//! The reserve is whole cons blocks. Numeric allocation belongs solely to
//! the era numeric pending pool. The
//! owner carves the serial run size out of that reserve by writing only its
//! own cursors. The carve does not take the allocator mutex, does not call
//! `refill_cons_region`, and does not write `heap.jit`.
//!
//! Unused blocks are returned at the next stop, before the
//! collector sweeps, and are not charged. Pacing charges a carved run once
//! and the close subtracts the unhanded tail, the same rule as the serial
//! region. A reserve past the per-owner cap is a miss, not a larger grant.
//!
//! The miss is one witness-taking refill poll. That poll is the
//! allocation-region refill named in E4-DESIGN §5, next to the other polls.
//! pentry owns the poll body. This module reports the miss and does not
//! take the witness.
//!
//! ```compile_fail,E0599
//! use neovm_value::tagged::gc::OwnerEraReserve;
//! let _ = OwnerEraReserve::from_raw_addresses(0usize, 1usize);
//! ```
//!
//! ```compile_fail,E0451
//! use neovm_value::tagged::gc::OwnerEraReserve;
//! let _ = OwnerEraReserve {
//!     owner: None,
//!     book_id: std::cell::Cell::new(0),
//!     close_generation: 0,
//!     heap: None,
//!     cons: None,
//!     open_cons: None,
//!     _thread: std::marker::PhantomData,
//! };
//! ```

use super::super::cons_allocator::{OwnerConsLease, OwnerConsRange};
use super::super::era_cons_pool::{StopFreeBlockMeta, UNADOPTED_BLOCK_INDEX};
use super::super::*;
use super::{CONS_REGION_MAX_CELLS, ConsRegionSource};
use crate::tagged::gc::mutator_registration::{AllStopped, MutatorKey, RendezvousError};
use std::cell::Cell;
use std::marker::PhantomData;
use std::mem::size_of;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Process-unique non-zero identity generator for [`OwnerEraReserve`] instances.
static NEXT_OWNER_RESERVE_BOOK_ID: AtomicU64 = AtomicU64::new(1);

type ReservedCons = OwnerConsRange;

/// Cons blocks one owner may hold from a single stop.
///
/// The counted worker_compute pass grants 53 cons blocks. Sixty-four is the
/// bound above that pass. Past the cap the grant is a reserve miss.
pub const OWNER_RESERVE_CAP: usize = 64;

/// What the stop measured since the previous grant. Zero is the first
/// interval: the floor is one cons block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeasuredInterval {
    pub conses: u64,
}

impl MeasuredInterval {
    pub const fn zero() -> Self {
        Self { conses: 0 }
    }
}

/// How many whole units a stop grants, and whether the cap clipped it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GrantOutcome {
    pub cons_blocks: usize,
    /// The 2× interval asked for more than [`OWNER_RESERVE_CAP`].
    pub reserve_miss: bool,
}

/// Warmup misses are reported. The counted sample is the next pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefillDisclosure {
    pub first_pass_misses: u64,
    pub counted_pass_misses: u64,
}

/// Why a grant or a carve refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReserveError {
    /// This reserve belongs to a different heap lifetime.
    WrongHeap,
    /// The capability does not name a currently valid all-owner stop.
    InvalidStop,
    /// The bounded book or heap obligation count cannot represent the grant.
    Capacity,
    /// Collector work or poisoned allocation metadata excludes a grant/return.
    CollectorBusy,
    /// A book cannot discharge more blocks than the heap still retains.
    InvalidReserve,
    /// This region does not contain this book's exact open grant.
    ForeignBook,
    /// The owner cursor book is still open. Close it before the stop grants.
    RegionOpen,
    /// A previous reserve is still held. Return it before the sweep.
    ReserveHeld,
    /// The serial heap book is open. The stop closes that book first.
    SerialRegionOpen,
    /// The next run is not in this reserve. One witness-taking refill poll.
    ///
    /// The poll is pentry's allocation-region refill (E4-DESIGN §5). This
    /// arm does not take the witness and does not allocate.
    ReserveMiss,
    /// The [`ClosedBook`] token was invalidated by a later carve, close, or
    /// return on this reserve.
    StaleClosedBook,
    /// The reserve or [`ClosedBook`] belongs to a different owner registration
    /// (or was not bound to an owner registration).
    /// A `ClosedBook` or reserve does not belong to the requested owner
    /// registration.
    ForeignOwner,
    /// The reserve or `ClosedBook` is not the book currently bound to this
    /// owner's registration by the registry (e.g. a second empty book minted
    /// while the owner's granted book is live).
    NotOwnersBook,
}

/// §8.4b: misses on the warmup pass are reported and are not the sample.
pub fn disclose_refill_passes(
    first_pass_misses: u64,
    counted_pass_misses: u64,
) -> RefillDisclosure {
    RefillDisclosure {
        first_pass_misses,
        counted_pass_misses,
    }
}

/// Whole-block misses for `allocations` cells when `blocks_held` blocks are
/// already reserved. One miss is one poll for the next block.
pub fn reserve_block_misses(allocations: u64, cells_per_block: u64, blocks_held: u64) -> u64 {
    if cells_per_block == 0 {
        return 0;
    }
    allocations
        .div_ceil(cells_per_block)
        .saturating_sub(blocks_held)
}

/// Units to grant for a measured interval, before the cap.
pub fn uncapped_units(measured: u64, unit: u64) -> usize {
    if unit == 0 {
        return 0;
    }
    let cells = measured.saturating_mul(2).max(unit);
    cells.div_ceil(unit) as usize
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenConsAccounting {
    /// Pacing was charged directly onto `TaggedHeap` at `carve_cons`;
    /// closing refunds the unhanded tail directly to `TaggedHeap`.
    ChargedToHeap,
    /// Carved while detached without touching `TaggedHeap`; closing adds
    /// the handed-out cells to `OwnerConsLease::pending_pacing_conses` for
    /// folding into `TaggedHeap` at `AllStopped`.
    Deferred,
}

#[derive(Debug)]
struct OpenCons {
    slot: usize,
    start: usize,
    len: usize,
    taken: usize,
    accounting: OpenConsAccounting,
}

/// Owner identity carried by [`OwnerEraReserve`] and [`ClosedBook`].
///
/// Outside `test-support`, only [`Self::Registered`] exists, storing the full
/// [`MutatorKey`] (`heap`, `world`, `owner`, `registration`, `generation`) so
/// an empty book from a previous era with the same numeric registration ID
/// cannot pass [`ClosedBook::verify`] in a later era.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::tagged::gc) enum ReserveOwner {
    Registered(MutatorKey),
    #[cfg(any(test, feature = "test-support"))]
    RawForTest(NonZeroU64),
}

impl ReserveOwner {
    #[inline]
    pub(in crate::tagged::gc) fn registration(self) -> NonZeroU64 {
        match self {
            Self::Registered(key) => key.registration(),
            #[cfg(any(test, feature = "test-support"))]
            Self::RawForTest(reg) => reg,
        }
    }
}

/// Exclusive cons blocks for one registered owner. Not a public address grant.
///
/// Outside `test-support`, reserves can only be constructed for a registered
/// owner's [`MutatorKey`] identity via [`Self::for_registration`]; unregistered
/// construction, raw integer construction, and test-support constructors fail
/// to compile. `MutatorKey` is `Copy` identity (preventing raw-integer mistakes
/// and cross-era registration reuse); the actual runtime authority gate is
/// [`ClosedBook::verify`] (taking the `!Send` live `&Mutator<'_>`) combined
/// with the registry's `active_cons_book_id` binding:
///
/// ```compile_fail,E0599
/// use neovm_value::tagged::gc::OwnerEraReserve;
/// let _ = OwnerEraReserve::new();
/// ```
///
/// ```compile_fail,E0599
/// use neovm_value::tagged::gc::OwnerEraReserve;
/// let _ = OwnerEraReserve::for_registration_raw_for_test(std::num::NonZeroU64::new(1).unwrap());
/// ```
///
/// ```compile_fail,E0308
/// use neovm_value::tagged::gc::OwnerEraReserve;
/// let _ = OwnerEraReserve::for_registration(std::num::NonZeroU64::new(1).unwrap());
/// ```
///
/// Outside `test-support`, blocks enter only through
/// `ParallelHeapEra::grant_owner_cons_reserves_stopped` (which requires a live
/// `&AllStopped`); direct per-book grant methods are not callable from outside
/// `neovm-value`:
///
/// ```compile_fail,E0624
/// use neovm_value::tagged::gc::{
///     AllStopped, MeasuredInterval, MutatorKey, OwnerEraReserve, TaggedHeap,
/// };
/// fn attempt(
///     book: &mut OwnerEraReserve,
///     stopped: &AllStopped<'_>,
///     heap: &mut TaggedHeap,
///     owner: MutatorKey,
/// ) {
///     let _ = book.grant_at_stop_for_registration(
///         stopped,
///         heap,
///         true,
///         MeasuredInterval::zero(),
///         owner,
///     );
/// }
/// ```
///
/// ```compile_fail,E0599
/// use neovm_value::tagged::gc::{AllStopped, MeasuredInterval, OwnerEraReserve, TaggedHeap};
/// fn attempt(book: &mut OwnerEraReserve, stopped: &AllStopped<'_>, heap: &mut TaggedHeap) {
///     let _ = book.grant_at_stop(stopped, heap, true, MeasuredInterval::zero());
/// }
/// ```
///
/// Fields are private, so another crate cannot build a grant from raw addresses.
///
/// The ranges live in a lease the heap table also holds. Dropping a nonempty
/// book is loud in debug and does not discharge the lease: a stopped keeper
/// still returns it.
#[must_use = "return the cons reserve before the sweep, or the stopped keeper reclaims the lease"]
#[derive(Debug)]
pub struct OwnerEraReserve {
    /// Full owner identity (`MutatorKey` outside test-support). Always `Some`
    /// outside test-support; required by [`Self::close_for_stop_detached`].
    owner: Option<ReserveOwner>,
    /// Lazily minted process-unique non-zero identity for binding [`ClosedBook`]
    /// tokens (0 until first `identity()` call so constructors stay `const fn`;
    /// `Cell` suffices because `OwnerEraReserve` is `!Sync`).
    book_id: Cell<u64>,
    /// Monotonic generation bumped on every carve, close, grant, and return so
    /// a `ClosedBook` minted before a re-carve or later close cannot pass verify.
    close_generation: u64,
    heap: Option<HeapIdentity>,
    cons: Option<Arc<OwnerConsLease>>,
    open_cons: Option<OpenCons>,
    _thread: PhantomData<*const ()>,
}

static_assertions::assert_not_impl_any!(OwnerEraReserve: Send, Sync);

/// Owned transport of a closed cons book. Moving this value transfers the
/// whole reserve; it exposes neither a cursor nor a reference into the heap.
/// The active book stays confined to its worker. This closed form may travel
/// by value to the keeper while that worker publishes and parks.
#[must_use = "return the cons reserve before the sweep, or the stopped keeper reclaims the lease"]
#[derive(Debug)]
pub struct ClosedConsReserve {
    owner: Option<ReserveOwner>,
    book_id: u64,
    close_generation: u64,
    heap: Option<HeapIdentity>,
    cons: Option<Arc<OwnerConsLease>>,
}

static_assertions::assert_impl_all!(ClosedConsReserve: Send, Sync);
static_assertions::assert_not_impl_any!(ClosedConsReserve: Clone, Copy);

impl ClosedConsReserve {
    /// Full [`MutatorKey`] identity this closed reserve is bound to (`Some`
    /// for all production reserves created via
    /// [`OwnerEraReserve::for_registration`] or
    /// `ParallelHeapEra::grant_owner_cons_reserves_stopped`).
    #[inline]
    pub const fn owner_key(&self) -> Option<MutatorKey> {
        match self.owner {
            Some(ReserveOwner::Registered(key)) => Some(key),
            #[cfg(any(test, feature = "test-support"))]
            Some(ReserveOwner::RawForTest(_)) => None,
            None => None,
        }
    }

    /// Owner registration ID this closed reserve is bound to.
    #[inline]
    pub fn registration(&self) -> Option<NonZeroU64> {
        self.owner.map(ReserveOwner::registration)
    }

    /// Heap identity of the most recent grant on this closed reserve, if any.
    #[inline]
    pub(in crate::tagged::gc) const fn heap_identity(&self) -> Option<HeapIdentity> {
        self.heap
    }

    /// Whether this closed reserve still holds at least one leased cons block.
    #[inline]
    pub(in crate::tagged::gc) fn holds_reserve(&self) -> bool {
        self.cons
            .as_ref()
            .is_some_and(|lease| !lock_blocks(lease).is_empty())
    }

    /// Resume exclusive cursor ownership after receiving the book by value.
    pub fn into_active(self) -> OwnerEraReserve {
        let mut carried = self;
        OwnerEraReserve {
            owner: carried.owner,
            book_id: Cell::new(carried.book_id),
            close_generation: carried.close_generation,
            heap: carried.heap.take(),
            cons: carried.cons.take(),
            open_cons: None,
            _thread: PhantomData,
        }
    }
}

impl Drop for ClosedConsReserve {
    fn drop(&mut self) {
        panic_if_nonempty_book(self.cons.as_deref());
    }
}

impl OwnerEraReserve {
    /// Create an empty cons reserve bound to a registered owner's full
    /// [`MutatorKey`] identity (`heap`, `world`, `owner`, `registration`,
    /// `generation`).
    pub fn for_registration(owner: MutatorKey) -> Self {
        Self {
            owner: Some(ReserveOwner::Registered(owner)),
            book_id: Cell::new(0),
            close_generation: 0,
            heap: None,
            cons: None,
            open_cons: None,
            _thread: PhantomData,
        }
    }

    /// Test-support constructor from a raw registration ID for isolated unit
    /// tests without a live `ParallelHeapEra`. Production callers must pass a
    /// [`MutatorKey`] to [`Self::for_registration`].
    #[cfg(any(test, feature = "test-support"))]
    pub const fn for_registration_raw_for_test(registration: NonZeroU64) -> Self {
        Self {
            owner: Some(ReserveOwner::RawForTest(registration)),
            book_id: Cell::new(0),
            close_generation: 0,
            heap: None,
            cons: None,
            open_cons: None,
            _thread: PhantomData,
        }
    }

    /// Unregistered empty reserve for unit/fixture tests that exercise
    /// pre-registration attached reserve mechanics. Cannot mint [`ClosedBook`].
    #[cfg(any(test, feature = "test-support"))]
    pub const fn new() -> Self {
        Self {
            owner: None,
            book_id: Cell::new(0),
            close_generation: 0,
            heap: None,
            cons: None,
            open_cons: None,
            _thread: PhantomData,
        }
    }

    /// Owner registration this reserve is bound to (`Some` for all production
    /// reserves created via [`Self::for_registration`]).
    #[inline]
    pub fn registration(&self) -> Option<NonZeroU64> {
        self.owner.map(ReserveOwner::registration)
    }

    /// Full owner identity carried by this reserve.
    #[inline]
    pub(in crate::tagged::gc) const fn owner(&self) -> Option<ReserveOwner> {
        self.owner
    }

    /// Heap identity of the most recent grant on this reserve, if any.
    #[inline]
    pub(in crate::tagged::gc) const fn heap_identity(&self) -> Option<HeapIdentity> {
        self.heap
    }

    /// True if this book still holds an `Arc<OwnerConsLease>` whose blocks were
    /// already returned (e.g., by the keeper's full stop walk in `collection.rs`
    /// or retire reclaim without touching `&mut self`).
    #[inline]
    pub(in crate::tagged::gc) fn lease_returned_externally(&self) -> bool {
        self.cons
            .as_deref()
            .is_some_and(|lease| lease.returned.load(std::sync::atomic::Ordering::Acquire))
    }

    /// Process-unique non-zero identity for this reserve instance.
    ///
    /// Lazily initialized on first call so constructors remain `const fn`
    /// (`Cell` suffices because `OwnerEraReserve` is `!Sync`).
    pub fn identity(&self) -> u64 {
        let existing = self.book_id.get();
        if existing != 0 {
            return existing;
        }
        let fresh = NEXT_OWNER_RESERVE_BOOK_ID.fetch_add(1, Ordering::Relaxed);
        assert!(fresh != 0, "OwnerEraReserve book identity space exhausted");
        self.book_id.set(fresh);
        fresh
    }

    /// Current monotonic carve/close generation of this reserve.
    #[inline]
    pub const fn close_generation(&self) -> u64 {
        self.close_generation
    }

    #[inline]
    pub(in crate::tagged::gc) const fn has_open_cons(&self) -> bool {
        self.open_cons.is_some()
    }

    #[inline]
    fn bump_generation(&mut self) -> u64 {
        self.close_generation = self
            .close_generation
            .checked_add(1)
            .expect("OwnerEraReserve close generation exhausted");
        self.close_generation
    }

    /// Close the active ownership extent before handing the book to another
    /// thread. A refusal returns the original book without changing it.
    pub fn into_closed(self) -> Result<ClosedConsReserve, (ReserveError, Self)> {
        if self.open_cons.is_some() {
            return Err((ReserveError::RegionOpen, self));
        }
        let owner = self.owner;
        let book_id = self.identity();
        let close_generation = self.close_generation;
        let mut carried = self;
        Ok(ClosedConsReserve {
            owner,
            book_id,
            close_generation,
            heap: carried.heap.take(),
            cons: carried.cons.take(),
        })
    }

    pub fn cons_blocks_held(&self) -> usize {
        self.cons
            .as_ref()
            .map(|lease| lock_blocks(lease).len())
            .unwrap_or(0)
    }

    pub fn holds_reserve(&self) -> bool {
        self.cons_blocks_held() != 0
    }

    /// Block index of the first leased range. The session return empties the
    /// lease, so a post-state row records this before that return.
    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::tagged::gc) fn first_leased_block_for_test(&self) -> usize {
        lock_blocks(self.cons.as_ref().expect("a lease is held"))[0].block_index
    }

    /// Bytes of the open cons run not yet handed out.
    ///
    /// For heap-attached carves (`carve_cons`), pacing (`bytes_since_gc`) keeps
    /// the whole carved run and this is the tail the exact view subtracts, the
    /// same split as the serial region. For detached carves
    /// (`carve_cons_detached`), `bytes_since_gc` is not pre-charged, so this
    /// returns `0`.
    pub fn open_cons_tail_bytes(&self) -> usize {
        self.open_cons
            .as_ref()
            .filter(|open| open.accounting == OpenConsAccounting::ChargedToHeap)
            .map(|open| open.len.saturating_sub(open.taken) * size_of::<ConsCell>())
            .unwrap_or(0)
    }

    /// The owner handed out `n` cons cells of the open run.
    pub fn note_cons_taken(&mut self, n: usize) {
        if let Some(open) = self.open_cons.as_mut() {
            open.taken = open.taken.saturating_add(n).min(open.len);
        }
    }

    /// Grant at the stop, after publication has closed the owner book and
    /// the previous reserve has been returned.
    #[cfg(any(test, feature = "test-support"))]
    pub fn grant_at_stop(
        &mut self,
        stopped: &AllStopped<'_>,
        heap: &mut TaggedHeap,
        region_closed: bool,
        interval: MeasuredInterval,
    ) -> Result<GrantOutcome, ReserveError> {
        self.grant_cons_at_stop(stopped, heap, region_closed, interval, None)
    }

    /// Same grant, recorded under `owner` so one retire can reclaim it and
    /// binding `self.identity()` on `owner`'s registry entry so no second book
    /// for `owner` can verify while this lease is live.
    ///
    /// Stays crate-private (`pub(in crate::tagged::gc)`) in production builds:
    /// the only public production grant entry is
    /// `ParallelHeapEra::grant_owner_cons_reserves_stopped`.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(in crate::tagged::gc) fn grant_at_stop_for_registration(
        &mut self,
        stopped: &AllStopped<'_>,
        heap: &mut TaggedHeap,
        region_closed: bool,
        interval: MeasuredInterval,
        owner: MutatorKey,
    ) -> Result<GrantOutcome, ReserveError> {
        self.grant_cons_at_stop(stopped, heap, region_closed, interval, Some(owner))
    }

    fn grant_cons_at_stop(
        &mut self,
        stopped: &AllStopped<'_>,
        heap: &mut TaggedHeap,
        region_closed: bool,
        interval: MeasuredInterval,
        owner: Option<MutatorKey>,
    ) -> Result<GrantOutcome, ReserveError> {
        self.check_heap(heap)?;
        check_stop(stopped, heap)?;
        let registration = match (self.owner, owner) {
            (Some(_), None) => {
                // A registered book must use `grant_at_stop_for_registration`
                // so the lease is attributed to its owner and bound in the
                // registry (never an unattributed lease that retire skips).
                return Err(ReserveError::InvalidReserve);
            }
            (Some(ReserveOwner::Registered(expected)), Some(actual)) => {
                if expected != actual {
                    return Err(ReserveError::ForeignOwner);
                }
                Some(actual.registration())
            }
            #[cfg(any(test, feature = "test-support"))]
            (Some(ReserveOwner::RawForTest(expected)), Some(actual)) => {
                if expected != actual.registration() {
                    return Err(ReserveError::ForeignOwner);
                }
                Some(actual.registration())
            }
            (None, Some(actual)) => Some(actual.registration()),
            (None, None) => None,
        };
        if !region_closed {
            return Err(ReserveError::RegionOpen);
        }
        if heap.alloc_regions_open() {
            return Err(ReserveError::SerialRegionOpen);
        }
        if self.holds_reserve() {
            return Err(ReserveError::ReserveHeld);
        }
        // Never add a lease while an existing collector could already read or
        // reclaim it. Other owners' stopped reserves may remain outstanding.
        if heap.has_unfinished_concurrent_mark()
            || heap.mark_in_progress
            || heap.sweep_in_progress
            || heap.generational.major_in_progress
            || !heap.gray_queue.is_empty()
            || heap.pending_obarray_scan.is_some()
            || heap.staged_mapped_cons_scan.is_some()
            || heap.staged_mapped_veclikes.is_some()
            || heap.cons_allocator.is_poisoned()
        {
            return Err(ReserveError::CollectorBusy);
        }
        let book_id = self.identity();
        if let Some(owner_key) = owner {
            stopped.check_owner_cons_book_bindable(owner_key, book_id)?;
        }
        let (cons_blocks, cons_miss) =
            capped(uncapped_units(interval.conses, CONS_BLOCK_SIZE as u64));
        heap.cons_allocator
            .owner_reserved_blocks()
            .checked_add(cons_blocks)
            .ok_or(ReserveError::Capacity)?;
        let mut minted = Vec::new();
        minted
            .try_reserve(cons_blocks)
            .map_err(|_| ReserveError::Capacity)?;
        for _ in 0..cons_blocks {
            match mint_cons_block(heap) {
                Ok(block) => minted.push(block),
                Err(err) => {
                    for block in &minted {
                        return_cons_block(heap, block);
                    }
                    return Err(err);
                }
            }
        }
        let lease = Arc::new(OwnerConsLease {
            owner_key: heap.cons_allocator.mint_owner_cons_key(),
            registration,
            open_run: std::sync::atomic::AtomicBool::new(false),
            returned: std::sync::atomic::AtomicBool::new(false),
            pending_pacing_conses: std::sync::atomic::AtomicUsize::new(0),
            blocks: std::sync::Mutex::new(minted),
        });
        if let Some(owner_key) = owner {
            if let Err(err) = stopped.bind_owner_cons_book(owner_key, book_id) {
                let blocks = take_blocks(&lease);
                for block in &blocks {
                    return_cons_block(heap, block);
                }
                return Err(err);
            }
            if let Err(err) = stopped
                .note_owner_cons_lease_grant(owner_key.registration(), Arc::downgrade(&lease))
            {
                let _ = stopped.clear_owner_cons_book(owner_key.registration(), book_id);
                let blocks = take_blocks(&lease);
                for block in &blocks {
                    return_cons_block(heap, block);
                }
                return Err(err);
            }
        }
        // Capacity, counter overflow, block minting, and registry binding all
        // succeeded above; committing the lease to `self` and `heap` is
        // infallible.
        for _ in 0..cons_blocks {
            heap.cons_allocator.credit_owner_reserved_block();
        }
        self.heap = Some(heap.heap_identity());
        self.cons = Some(Arc::clone(&lease));
        heap.cons_allocator.insert_owner_cons_lease(lease);
        self.bump_generation();
        Ok(GrantOutcome {
            cons_blocks,
            reserve_miss: cons_miss,
        })
    }

    /// Return every uncarved block. Call this before the sweep.
    ///
    /// Carved cells that were handed out stay allocated. Cells never carved,
    /// and the unhanded tail of a closed run, are rewound when the block's
    /// `next_index` is still the grant end. A moved tail is free-listed
    /// instead, the same check as `close_cons_region`.
    pub fn return_unused_before_sweep(
        &mut self,
        stopped: &AllStopped<'_>,
        heap: &mut TaggedHeap,
    ) -> Result<(), ReserveError> {
        self.check_heap(heap)?;
        check_stop(stopped, heap)?;
        if self.open_cons.is_some() {
            return Err(ReserveError::RegionOpen);
        }
        if heap.cons_allocator.is_poisoned() {
            return Err(ReserveError::CollectorBusy);
        }
        let Some(lease) = self.cons.as_ref() else {
            return Ok(());
        };
        if lease.open_run.load(std::sync::atomic::Ordering::Acquire) {
            return Err(ReserveError::RegionOpen);
        }
        let count = lock_blocks(lease).len();
        if count == 0 {
            // The keeper already returned this lease (and folded any detached
            // pacing charge); fold defensively in case any remains and detach
            // the returned lease while bumping generation.
            fold_pending_pacing(heap, lease);
            self.cons = None;
            self.heap = None;
            self.bump_generation();
            return Ok(());
        }
        if heap.cons_allocator.owner_reserved_blocks() < count {
            return Err(ReserveError::InvalidReserve);
        }
        // An unexpected unwind loses the closed range book and keeps the heap
        // obligation, so neither a later sweep nor a repeated return can free
        // or return a partially discharged range twice.
        let cons = take_blocks(lease);
        let owner_key = lease.owner_key;
        let registration = lease.registration;
        for block in &cons {
            return_cons_block(heap, block);
        }
        fold_pending_pacing(heap, lease);
        heap.cons_allocator.return_owner_reserved_blocks(count);
        heap.cons_allocator.remove_owner_cons_lease(owner_key);
        if let Some(registration) = registration {
            stopped.note_owner_cons_lease_returned(registration, owner_key);
        }
        if let Some(reg) = self.registration() {
            stopped.clear_owner_cons_book(reg, self.identity())?;
        }
        if self.owner.is_none()
            && let Some(reg) = registration
        {
            stopped.clear_owner_cons_book(reg, self.identity())?;
        }
        self.cons = None;
        self.heap = None;
        self.bump_generation();
        Ok(())
    }

    /// Carve the next cons run from this reserve into `region`.
    pub fn carve_cons(
        &mut self,
        heap: &mut TaggedHeap,
        region: &mut OwnerAllocRegion,
    ) -> Result<(), ReserveError> {
        self.check_heap(heap)?;
        if self.open_cons.is_some() || !region.is_closed() {
            return Err(ReserveError::RegionOpen);
        }
        let want = heap.region_budget(size_of::<ConsCell>(), CONS_REGION_MAX_CELLS);
        let Some((slot, addr, n, block_index, start)) = self.take_cons_run(want) else {
            return Err(ReserveError::ReserveMiss);
        };
        region.install_granted_cons(addr, n, ConsRegionSource::BlockTail { block: block_index });
        heap.charge_conses(n);
        if let Some(lease) = self.cons.as_ref() {
            lease
                .open_run
                .store(true, std::sync::atomic::Ordering::Release);
        }
        self.open_cons = Some(OpenCons {
            slot,
            start,
            len: n,
            taken: 0,
            accounting: OpenConsAccounting::ChargedToHeap,
        });
        self.bump_generation();
        Ok(())
    }

    /// Carve the next cons run from this reserve into `region` while detached,
    /// without touching `&mut TaggedHeap`.
    ///
    /// Returns `Err(ReserveError::RegionOpen)` if this book or `region` is
    /// already open; close an exhausted run via
    /// [`Self::close_for_stop_detached`] before carving the next run.
    /// Returns `Err(ReserveError::ReserveMiss)` both when no reserve is held
    /// and when every block in the reserve is exhausted.
    ///
    /// Detached runs carve up to [`CONS_REGION_MAX_CELLS`] rather than
    /// `TaggedHeap::region_budget` because detached carving does not read
    /// `&TaggedHeap`; as a result, the collection threshold is not honoured
    /// with sub-run precision while detached and is reconciled when deferred
    /// pacing folds at the next `AllStopped`.
    ///
    /// Pacing counters (`bytes_since_gc`, `allocated_count`, `cons_live_count`,
    /// `memory_use_counts`) are not touched while detached. Instead,
    /// [`Self::close_for_stop_detached`] accumulates the net handed-out cell
    /// count on the lease and [`Self::return_unused_before_sweep`] (or the
    /// stopped keeper return) folds that count into `TaggedHeap` under
    /// `AllStopped`.
    pub fn carve_cons_detached(
        &mut self,
        region: &mut OwnerAllocRegion,
    ) -> Result<(), ReserveError> {
        if self.open_cons.is_some() || !region.is_closed() {
            return Err(ReserveError::RegionOpen);
        }
        let Some((slot, addr, n, block_index, start)) = self.take_cons_run(CONS_REGION_MAX_CELLS)
        else {
            return Err(ReserveError::ReserveMiss);
        };
        region.install_granted_cons(addr, n, ConsRegionSource::BlockTail { block: block_index });
        if let Some(lease) = self.cons.as_ref() {
            lease.open_run.store(true, Ordering::Release);
        }
        self.open_cons = Some(OpenCons {
            slot,
            start,
            len: n,
            taken: 0,
            accounting: OpenConsAccounting::Deferred,
        });
        self.bump_generation();
        Ok(())
    }

    #[inline]
    pub(in crate::tagged::gc) fn check_heap_identity(
        &self,
        expected: HeapIdentity,
    ) -> Result<(), ReserveError> {
        if self.heap.is_some_and(|heap| heap != expected) {
            return Err(ReserveError::WrongHeap);
        }
        Ok(())
    }

    #[inline]
    pub(in crate::tagged::gc) fn owner_matches_key(&self, key: MutatorKey) -> bool {
        match self.owner {
            Some(ReserveOwner::Registered(expected)) => expected == key,
            #[cfg(any(test, feature = "test-support"))]
            Some(ReserveOwner::RawForTest(expected)) => expected == key.registration(),
            None => false,
        }
    }

    /// Detach an externally returned lease (e.g. reclaimed by a prior STW
    /// collection) before attempting a fresh stop-free refill, returning any
    /// still-live lease handle if the book already holds one.
    pub(in crate::tagged::gc) fn prepare_stop_free_refill(
        &mut self,
    ) -> Result<Option<Arc<OwnerConsLease>>, ReserveError> {
        if self.open_cons.is_some() {
            return Err(ReserveError::RegionOpen);
        }
        if self.lease_returned_externally() {
            self.cons = None;
            self.heap = None;
        }
        Ok(self.cons.as_ref().map(Arc::clone))
    }

    /// Append newly handed-out stop-free block ranges to an existing live
    /// lease while holding the pool's Phase-2 commit lock.
    pub(in crate::tagged::gc) fn append_stop_free_ranges_to_lease(
        lease: &OwnerConsLease,
        metas: &[StopFreeBlockMeta],
    ) {
        let mut blocks = lock_blocks(lease);
        blocks.extend(metas.iter().map(|meta| meta.into_range()));
    }

    /// Record a freshly minted stop-free lease on this reserve book.
    pub(in crate::tagged::gc) fn install_stop_free_lease(
        &mut self,
        heap: HeapIdentity,
        lease: Arc<OwnerConsLease>,
    ) {
        self.heap = Some(heap);
        self.cons = Some(lease);
        self.bump_generation();
    }

    /// Advance close generation after appending stop-free blocks to an
    /// existing live lease so any pre-refill `ClosedBook` is invalidated.
    pub(in crate::tagged::gc) fn note_stop_free_append(&mut self) {
        self.bump_generation();
    }

    fn check_heap(&self, heap: &TaggedHeap) -> Result<(), ReserveError> {
        if self
            .heap
            .is_some_and(|expected| expected != heap.heap_identity())
        {
            return Err(ReserveError::WrongHeap);
        }
        Ok(())
    }

    fn validate_close_preflight(&self, region: &OwnerAllocRegion) -> Result<(), ReserveError> {
        // Validate the source and complete carved range before closing either
        // cursor. A foreign or independently closed region must leave this
        // book's open record and the supplied region untouched.
        match self.open_cons.as_ref() {
            Some(open) => {
                let lease = self.cons.as_ref().ok_or(ReserveError::InvalidReserve)?;
                let blocks = lock_blocks(lease);
                let block = blocks.get(open.slot).ok_or(ReserveError::InvalidReserve)?;
                let first = block.origin + open.start * size_of::<ConsCell>();
                let block_index = block.block_index;
                let matched = region.matches_granted_cons(first, open.len, block_index);
                drop(blocks);
                if !matched {
                    return Err(ReserveError::ForeignBook);
                }
            }
            None if !region.is_closed() => return Err(ReserveError::ForeignBook),
            None => {}
        }
        Ok(())
    }

    /// Close the owner books, refund unhanded carved tails, and rewind the
    /// local carve cursors. Does not return the rest of the reserve; that
    /// is [`Self::return_unused_before_sweep`].
    pub fn close_for_stop(
        &mut self,
        heap: &mut TaggedHeap,
        region: &mut OwnerAllocRegion,
    ) -> Result<OwnerRegionRefund, ReserveError> {
        self.check_heap(heap)?;
        self.validate_close_preflight(region)?;
        let refund = region.close_for_stop();
        self.apply_cons_refund(heap, refund.cons);
        self.bump_generation();
        Ok(refund)
    }

    /// Close the owner books while detached (without touching `&mut TaggedHeap`),
    /// rewind the local carve cursor, record handed-out cells for deferred
    /// pacing accounting at the next `AllStopped` return, and mint a
    /// [`ClosedBook`] proof bound to
    /// `(registration, self.identity(), self.close_generation(), region.identity())`.
    ///
    /// Succeeds on an empty registered reserve when `region` is already closed
    /// (under Q1 an ungranted serial owner still publishes at every park,
    /// ticket begin, and leave). Refuses with `Err(ReserveError::ForeignOwner)`
    /// if `self` is not bound to an owner registration, with
    /// `Err(ReserveError::ForeignBook)` when `region` does not match this
    /// book's open run (or is open while this book has no open run), and with
    /// `Err(ReserveError::InvalidReserve)` if the open run was carved via
    /// heap-attached [`Self::carve_cons`]. On any error, both `self` and
    /// `region` are untouched and no [`ClosedBook`] is minted.
    pub fn close_for_stop_detached(
        &mut self,
        region: &mut OwnerAllocRegion,
    ) -> Result<ClosedBook, ReserveError> {
        let Some(owner) = self.owner else {
            return Err(ReserveError::ForeignOwner);
        };
        if self
            .open_cons
            .as_ref()
            .is_some_and(|open| open.accounting == OpenConsAccounting::ChargedToHeap)
        {
            return Err(ReserveError::InvalidReserve);
        }
        self.validate_close_preflight(region)?;
        if self.lease_returned_externally() {
            self.cons = None;
            self.heap = None;
        }
        let refund = region.close_for_stop();
        self.apply_cons_refund_detached(refund.cons);
        let book_id = self.identity();
        let generation = self.bump_generation();
        let region_id = region.identity();
        Ok(ClosedBook::new(
            owner, book_id, generation, region_id, refund,
        ))
    }

    fn take_cons_run(&mut self, want: usize) -> Option<(usize, usize, usize, usize, usize)> {
        let lease = self.cons.as_ref()?;
        let mut blocks = lock_blocks(lease);
        let slot = blocks
            .iter()
            .position(|block| block.carve_at < block.limit)?;
        let block = &mut blocks[slot];
        let n = want.min(block.limit - block.carve_at);
        if n == 0 {
            return None;
        }
        let addr = block.origin + block.carve_at * size_of::<ConsCell>();
        let block_index = block.block_index;
        let start = block.carve_at;
        block.carve_at += n;
        Some((slot, addr, n, block_index, start))
    }

    fn apply_cons_refund(&mut self, heap: &mut TaggedHeap, refund: ConsTailRefund) {
        let Some(open) = self.open_cons.take() else {
            return;
        };
        let unused = refund_unused_cells(refund).min(open.len);
        let handed = open.len - unused;
        match open.accounting {
            OpenConsAccounting::ChargedToHeap => {
                if unused > 0 {
                    heap.refund_conses(unused);
                }
            }
            OpenConsAccounting::Deferred => {
                if handed > 0 {
                    heap.charge_conses(handed);
                }
            }
        }
        let Some(lease) = self.cons.as_ref() else {
            return;
        };
        lock_blocks(lease)[open.slot].carve_at = open.start + handed;
        lease
            .open_run
            .store(false, std::sync::atomic::Ordering::Release);
    }

    fn apply_cons_refund_detached(&mut self, refund: ConsTailRefund) {
        let Some(open) = self.open_cons.take() else {
            return;
        };
        debug_assert_eq!(open.accounting, OpenConsAccounting::Deferred);
        let unused = refund_unused_cells(refund).min(open.len);
        let handed = open.len - unused;
        let Some(lease) = self.cons.as_ref() else {
            return;
        };
        lock_blocks(lease)[open.slot].carve_at = open.start + handed;
        if handed > 0 {
            lease
                .pending_pacing_conses
                .fetch_add(handed, std::sync::atomic::Ordering::Release);
        }
        lease
            .open_run
            .store(false, std::sync::atomic::Ordering::Release);
    }
}

impl Drop for OwnerEraReserve {
    fn drop(&mut self) {
        panic_if_nonempty_book(self.cons.as_deref());
    }
}

fn refund_unused_cells(refund: ConsTailRefund) -> usize {
    match refund {
        ConsTailRefund::None => 0,
        ConsTailRefund::Rewind { cells, .. } => cells,
        ConsTailRefund::FreeList { .. } => {
            unreachable!("close preflight certifies this book's block-tail grant")
        }
    }
}

/// Fold deferred detached cons allocations into `TaggedHeap` once under
/// `AllStopped`.
///
/// `TaggedHeap` currently maintains a single legacy `MutatorGcState` in
/// production (matching attached [`OwnerEraReserve::carve_cons`]), so
/// `charge_conses` reconciles global `cons_live_count`, `bytes_since_gc`,
/// `allocated_count`, and `memory_use_counts` here; per-owner attribution
/// awaits per-registration `MutatorGcState` storage.
fn fold_pending_pacing(heap: &mut TaggedHeap, lease: &OwnerConsLease) {
    let handed = lease.pending_pacing_conses.swap(0, Ordering::AcqRel);
    if handed > 0 {
        heap.charge_conses(handed);
    }
}

fn lock_blocks(lease: &OwnerConsLease) -> std::sync::MutexGuard<'_, Vec<ReservedCons>> {
    lease
        .blocks
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

fn take_blocks(lease: &OwnerConsLease) -> Vec<ReservedCons> {
    let blocks = std::mem::take(&mut *lock_blocks(lease));
    lease
        .returned
        .store(true, std::sync::atomic::Ordering::Release);
    blocks
}

/// Loud in debug when a nonempty book is dropped outside an unwind. The lease
/// stays in the heap table either way, so the keeper can still return it.
fn panic_if_nonempty_book(lease: Option<&OwnerConsLease>) {
    #[cfg(debug_assertions)]
    if lease.is_some_and(|lease| !lock_blocks(lease).is_empty()) && !std::thread::panicking() {
        panic!("dropped a nonempty owner cons reserve");
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = lease;
    }
}

fn capped(wanted: usize) -> (usize, bool) {
    if wanted > OWNER_RESERVE_CAP {
        (OWNER_RESERVE_CAP, true)
    } else {
        (wanted, false)
    }
}

fn mint_cons_block(heap: &mut TaggedHeap) -> Result<ReservedCons, ReserveError> {
    if let Some(block_index) = heap
        .cons_blocks
        .iter()
        .position(|block| block.next_index() == 0)
    {
        let (first, n) = heap.cons_blocks[block_index].reserve_tail(CONS_BLOCK_SIZE);
        debug_assert_eq!((first, n), (0, CONS_BLOCK_SIZE));
        let base = heap.cons_blocks[block_index].base_addr();
        let origin = heap.cons_blocks[block_index].cells_ptr() as usize;
        note_cons_block(heap, origin)?;
        return Ok(ReservedCons {
            block_index,
            base,
            origin,
            limit: n,
            carve_at: 0,
        });
    }
    let (cell, n, source) = heap.reserve_cons_run_in_fresh_block(CONS_BLOCK_SIZE);
    let ConsRegionSource::BlockTail { block: block_index } = source else {
        unreachable!("a fresh cons block is a block tail");
    };
    debug_assert_eq!(n, CONS_BLOCK_SIZE);
    let origin = cell as usize;
    let base = heap.cons_blocks[block_index].base_addr();
    note_cons_block(heap, origin)?;
    Ok(ReservedCons {
        block_index,
        base,
        origin,
        limit: n,
        carve_at: 0,
    })
}

fn note_cons_block(heap: &mut TaggedHeap, origin: usize) -> Result<(), ReserveError> {
    let identity = heap.heap_identity();
    let base = ConsBlockBase::of_cell(origin as *mut ConsCell);
    let recorded = match heap._satb_layout_reserve.current_young_log_mut() {
        Ok(log) if log.id().heap_identity() != identity => {
            Err(young_registry::YoungRegistryError::WrongHeap)
        }
        Ok(log) => heap.cons_allocator.note_carve(base, log).map(|_| ()),
        Err(error) => Err(error),
    };
    if recorded.is_err() {
        if let Some(block) = heap.cons_blocks.iter_mut().find(|block| {
            block.base_addr() == ConsBlock::block_base_for_ptr(origin as *const ConsCell)
        }) {
            block.rewind_tail(0);
        }
        return Err(ReserveError::CollectorBusy);
    }
    Ok(())
}

fn return_cons_block(heap: &mut TaggedHeap, reserved: &ReservedCons) {
    let unused = reserved.limit.saturating_sub(reserved.carve_at);
    if unused == 0 {
        return;
    }
    let block_index = if reserved.block_index == UNADOPTED_BLOCK_INDEX {
        *heap
            .cons_block_index_by_base
            .get(&reserved.base)
            .expect("stop-free cons block must be adopted into TaggedHeap before return")
    } else {
        reserved.block_index
    };
    let block = &mut heap.cons_blocks[block_index];
    if block.base_addr() == reserved.base && block.next_index() == reserved.limit {
        block.rewind_tail(reserved.carve_at);
        return;
    }
    let first = (reserved.origin + reserved.carve_at * size_of::<ConsCell>()) as *mut ConsCell;
    // SAFETY: the uncarved range is this owner's exclusive grant in a live
    // block. Return runs before the sweep. The mutex serializes list writes
    // when the allocator is admitted; the sole owner holds the block.
    unsafe { heap.cons_allocator.return_unused(first, unused) };
}

fn check_stop(stopped: &AllStopped<'_>, heap: &TaggedHeap) -> Result<(), ReserveError> {
    stopped
        .check_world_roots(heap.heap_identity())
        .map_err(|error| match error {
            RendezvousError::Identity => ReserveError::WrongHeap,
            _ => ReserveError::InvalidStop,
        })
}

#[cfg(all(
    any(test, feature = "test-support"),
    not(feature = "gc-memory-telemetry")
))]
#[path = "owner_era_reserve/tests.rs"]
pub(in crate::tagged::gc) mod tests;

#[cfg(test)]
mod detached_unit_tests {
    use super::*;

    #[test]
    fn empty_reserve_carve_cons_detached_returns_reserve_miss() {
        let mut reserve = OwnerEraReserve::new();
        let mut region = OwnerAllocRegion::new();
        assert_eq!(
            reserve.carve_cons_detached(&mut region),
            Err(ReserveError::ReserveMiss)
        );
        assert!(region.is_closed());
        assert!(!reserve.holds_reserve());
    }

    #[test]
    fn empty_registered_reserve_mints_bound_closed_book_and_blocks_foreign_owner_and_region() {
        let owner_a = NonZeroU64::new(11).unwrap();
        let owner_b = NonZeroU64::new(22).unwrap();

        // Unregistered test-support reserve cannot mint ClosedBook at all.
        let mut unregistered = OwnerEraReserve::new();
        let mut unreg_region = OwnerAllocRegion::new();
        assert_eq!(
            unregistered
                .close_for_stop_detached(&mut unreg_region)
                .expect_err("unregistered reserve must refuse to mint ClosedBook"),
            ReserveError::ForeignOwner
        );

        // Registered empty reserve (ungranted Q1 owner, active_book_id == 0)
        // mints a token bound to (owner_a, book_id, generation, region_id) that
        // verifies for owner_a.
        let mut reserve_a = OwnerEraReserve::for_registration_raw_for_test(owner_a);
        let mut region_a = OwnerAllocRegion::new();
        let closed_a: ClosedBook = reserve_a
            .close_for_stop_detached(&mut region_a)
            .expect("registered empty reserve with closed region mints bound ClosedBook");
        assert_eq!(closed_a.refund().cons, ConsTailRefund::None);
        assert_eq!(closed_a.registration(), owner_a);
        assert_eq!(closed_a.book_id(), reserve_a.identity());
        assert_eq!(closed_a.generation(), reserve_a.close_generation());
        assert_eq!(closed_a.region_id(), region_a.identity());
        assert_eq!(
            closed_a.verify_raw_for_test(owner_a, 0, &reserve_a, &region_a),
            Ok(())
        );
        assert!(region_a.is_closed());

        // RED row 1: book for registration A verified as owner B -> ForeignOwner.
        assert_eq!(
            closed_a.verify_raw_for_test(owner_b, 0, &reserve_a, &region_a),
            Err(ReserveError::ForeignOwner)
        );
        let reserve_b = OwnerEraReserve::for_registration_raw_for_test(owner_b);
        assert_eq!(
            closed_a.verify_raw_for_test(owner_b, 0, &reserve_b, &region_a),
            Err(ReserveError::ForeignOwner)
        );

        // Nit (a): same owner and book, but different closed region -> ForeignBook.
        let other_closed_region = OwnerAllocRegion::new();
        assert_ne!(other_closed_region.identity(), region_a.identity());
        assert_eq!(
            closed_a.verify_raw_for_test(owner_a, 0, &reserve_a, &other_closed_region),
            Err(ReserveError::ForeignBook)
        );

        // Second book minted for owner A fails verify when checked against
        // reserve_a (ForeignBook) OR when owner A has another active book bound
        // in the registry (NotOwnersBook).
        let mut second_book_a = OwnerEraReserve::for_registration_raw_for_test(owner_a);
        let second_token_a = second_book_a
            .close_for_stop_detached(&mut region_a)
            .expect("second book mints its own token");
        assert_eq!(
            second_token_a.verify_raw_for_test(owner_a, 0, &reserve_a, &region_a),
            Err(ReserveError::ForeignBook)
        );
        assert_eq!(
            second_token_a.verify_raw_for_test(
                owner_a,
                reserve_a.identity(),
                &second_book_a,
                &region_a,
            ),
            Err(ReserveError::NotOwnersBook)
        );

        // RED row 2: a second close advances generation and invalidates prior token.
        let newer = reserve_a
            .close_for_stop_detached(&mut region_a)
            .expect("second close advances generation");
        assert_eq!(
            closed_a.verify_raw_for_test(owner_a, 0, &reserve_a, &region_a),
            Err(ReserveError::StaleClosedBook)
        );
        assert_eq!(
            newer.verify_raw_for_test(owner_a, 0, &reserve_a, &region_a),
            Ok(())
        );

        // Opening the region behind the reserve's back causes verify to refuse.
        region_a.install_cons_free_list(0x1000, 4);
        assert_eq!(
            newer.verify_raw_for_test(owner_a, 0, &reserve_a, &region_a),
            Err(ReserveError::RegionOpen)
        );
        let _ = region_a.close_for_stop();
    }

    #[test]
    fn empty_reserve_close_for_stop_detached_refuses_foreign_open_region() {
        let mut reserve =
            OwnerEraReserve::for_registration_raw_for_test(NonZeroU64::new(33).unwrap());
        let mut foreign = OwnerAllocRegion::new();
        foreign.install_cons_free_list(0x1000, 4);
        assert_eq!(
            reserve
                .close_for_stop_detached(&mut foreign)
                .expect_err("foreign open region must fail closed"),
            ReserveError::ForeignBook
        );
        assert!(!foreign.is_closed(), "refusal must leave region untouched");
        let _ = foreign.close_for_stop();
    }
}

impl TaggedHeap {
    /// Adopt whole cons blocks and newly created leases handed out stop-free
    /// from `EraConsBlockPool` into `TaggedHeap` storage.
    ///
    /// Runs strictly on the keeper thread under `AllStopped` (or during era
    /// teardown after all owners have retired). Registers each block in
    /// `cons_allocator`, `cons_blocks`, `cons_block_index_by_base`,
    /// `card_slots`, and `chunk_map`, credits `owner_reserved_blocks` 1:1 with
    /// each adopted block, inserts each new lease into `owner_cons_leases`,
    /// and queues each block base in `pending_young_cons_bases` for
    /// [`Self::flush_pending_young_cons_bases`] as soon as the legacy
    /// `YoungBlockLog` is restored.
    #[cold]
    pub(in crate::tagged::gc) fn adopt_stop_free_cons_blocks(
        &mut self,
        blocks: Vec<ConsBlock>,
        leases: Vec<Arc<OwnerConsLease>>,
    ) {
        for mut block in blocks {
            let block_base = block.base_addr();
            let (first, n) = block.reserve_tail(CONS_BLOCK_SIZE);
            debug_assert_eq!((first, n), (0, CONS_BLOCK_SIZE));
            let cells_ptr = block.cells_ptr();
            self.cons_allocator.register(&block);
            self.cons_blocks.push(block);
            let block_index = self.cons_blocks.len() - 1;
            self.cons_block_index_by_base
                .insert(block_base, block_index);
            if let Some(slots) = self.card_slots_mut() {
                slots.insert_block(block_base);
            }
            if let Some(map) = self.chunk_map.as_deref() {
                map.set(block_base, ChunkEntry::new(ChunkClass::Cons, block_index));
            }
            self.cons_allocator
                .push_pending_young_cons_base(ConsBlockBase::of_cell(cells_ptr));
            self.cons_allocator.credit_owner_reserved_block();
        }
        for lease in leases {
            self.cons_allocator.insert_owner_cons_lease(lease);
        }
    }

    /// Record every adopted stop-free cons block into the restored legacy
    /// `YoungBlockLog` so subsequent minor and major collections scan and
    /// promote/sweep those young cons cells.
    ///
    /// Must be called immediately after `restore_legacy_for_collection` (in
    /// `StoppedCollectorJob::run` before `capture_young`, in
    /// `grant_owner_cons_reserves_stopped` before refreezing legacy, and in
    /// `prepare_finish` before returning the serial collector).
    #[cold]
    pub(in crate::tagged::gc) fn flush_pending_young_cons_bases(
        &mut self,
    ) -> Result<(), ReserveError> {
        let pending = self.cons_allocator.take_pending_young_cons_bases();
        if pending.is_empty() {
            return Ok(());
        }
        let identity = self.heap_identity();
        let mut failed_at = None;
        for (idx, &base) in pending.iter().enumerate() {
            let recorded = match self._satb_layout_reserve.current_young_log_mut() {
                Ok(log) if log.id().heap_identity() != identity => {
                    Err(young_registry::YoungRegistryError::WrongHeap)
                }
                Ok(log) => self.cons_allocator.note_carve(base, log).map(|_| ()),
                Err(error) => Err(error),
            };
            if recorded.is_err() {
                failed_at = Some(idx);
                break;
            }
        }
        if let Some(idx) = failed_at {
            for &base in &pending[idx..] {
                self.cons_allocator.push_pending_young_cons_base(base);
            }
            return Err(ReserveError::CollectorBusy);
        }
        Ok(())
    }

    /// Cold lease predicate. Checks BOTH adopted allocator leases
    /// (`cons_allocator.owner_reserved_blocks()`) AND unadopted stop-free
    /// pool leases (`era_pool_shared.has_pending_leases()`) lock-free so every
    /// heap-level backstop (`facade_mark.rs`, `concurrent.rs`, `cons_storage.rs`,
    /// `stopped_world_proof.rs`, `assert_no_owner_cons_reserves`) sees live
    /// stop-free leases even before keeper adoption.
    pub(in crate::tagged::gc) fn has_owner_cons_reserves(&self) -> bool {
        self.cons_allocator.owner_reserved_blocks() != 0
            || self
                .era_pool_shared
                .as_ref()
                .is_some_and(|shared| shared.has_pending_leases())
    }

    /// Aggregate un-folded detached cons pacing bytes across active owner
    /// leases. Read only at the stopped collect decision
    /// (`EraCore::should_collect_stopped`), never per allocation.
    #[cold]
    pub(in crate::tagged::gc) fn pending_owner_cons_pacing_bytes(&self) -> usize {
        self.cons_allocator.pending_owner_cons_pacing_bytes()
    }

    /// Backstop for a direct collector entry. Those entries hold only
    /// `&mut TaggedHeap`, so they must not return a lease: the owner may
    /// still be handing the run out. The stop-session entry is
    /// `EraCore::collect_requested`. `gc_safe_point` does not use it: the
    /// safe point has no `AllStopped`, and production owner-cons grants exist
    /// only while a parallel era owns the collector (which finishes only after
    /// all leases have been returned).
    pub(in crate::tagged::gc) fn assert_no_owner_cons_reserves(&self) {
        assert!(
            !self.has_owner_cons_reserves(),
            "collection requires explicit return of every owner cons reserve"
        );
    }

    /// Return every leased range. Only the stopped session calls this.
    ///
    /// Early-returns without touching the lease table or any block tail if:
    /// - no owner cons reserves are held,
    /// - the cons allocator is poisoned (permanent; leaves the count
    ///   outstanding so `collect_stopped` reports `Publication`), or
    /// - any lease still has `open_run` set (`any_owner_cons_lease_open_run()`,
    ///   recoverable: leaves the lease table and block tails intact so
    ///   `collect_stopped` refuses with `RendezvousError::Publication` without
    ///   double-using live cells, and succeeds once that owner closes its run).
    ///
    /// A mid-return unwind can also leave a count after the lease table has
    /// been taken; the next stop walks an empty table and that count does not
    /// clear, reporting permanent `Publication`. A forgotten closed book whose
    /// lease is still in the table is returned on the next stop while the
    /// allocator is healthy. This walk still returns every owner. One
    /// registration is reclaimed earlier by `reclaim_owner_cons_registration`,
    /// which `retire_rooted` queues and the keeper applies.
    pub(in crate::tagged::gc) fn return_leased_owner_cons_reserves(&mut self) {
        if !self.has_owner_cons_reserves()
            || self.cons_allocator.is_poisoned()
            || self.cons_allocator.any_owner_cons_lease_open_run()
        {
            return;
        }
        let leases = self.cons_allocator.take_owner_cons_leases();
        let mut count = 0usize;
        for lease in &leases {
            let blocks = take_blocks(lease);
            count += blocks.len();
            for block in &blocks {
                return_cons_block(self, block);
            }
            fold_pending_pacing(self, lease);
        }
        if count > 0 {
            self.cons_allocator.return_owner_reserved_blocks(count);
        }
    }

    /// Return one registration's closed lease and discharge its count.
    ///
    /// Other leases stay. A poisoned allocator changes nothing and returns
    /// false so the caller can keep the registration queued. `retire_rooted`
    /// refuses an open cons run with `RegistrationError::OpenRegion`, and
    /// `take_owner_cons_leases_for_registration` asserts that every matching
    /// lease is closed before taking or rewinding its blocks.
    pub(in crate::tagged::gc) fn reclaim_owner_cons_registration(
        &mut self,
        registration: std::num::NonZeroU64,
    ) -> bool {
        if self.cons_allocator.is_poisoned() {
            return false;
        }
        if !self.has_owner_cons_reserves() {
            return true;
        }
        let taken = self
            .cons_allocator
            .take_owner_cons_leases_for_registration(registration);
        let mut count = 0usize;
        for lease in &taken {
            let blocks = take_blocks(lease);
            count += blocks.len();
            for block in &blocks {
                return_cons_block(self, block);
            }
            fold_pending_pacing(self, lease);
        }
        if count > 0 {
            self.cons_allocator.return_owner_reserved_blocks(count);
        }
        true
    }
}
