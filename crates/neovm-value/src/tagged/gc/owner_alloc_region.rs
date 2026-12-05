//! One owner's cons-only allocation cursor.
//!
//! The serial bump stays in [`super::alloc_region`] and writes `JitHeapState`
//! (both cons and serial/JIT float bump windows). Parallel float and bignum
//! allocation belongs solely to N2 (`NumericStorage`), which mints owner pages
//! with zero allocation bits and publishes each slot via
//! `RunCore::commit_initialized_slot` only after payload initialization.
//!
//! This value is owned by the owner's `FrameArena` (`!Send` + `!Sync`). Its
//! bump writes only these cons cursor cells. A second owner has a second value,
//! so two owners' cursors cannot alias.
//!
//! The hot path does not refill. An exhausted run returns `None`; the cold
//! grant that fills the next run is carved from [`super::OwnerEraReserve`].

use super::ConsCell;
use super::alloc_region::ConsRegionSource;
use std::cell::Cell;
use std::marker::PhantomData;
use std::mem::size_of;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

const CONS_STRIDE: usize = size_of::<ConsCell>();

/// Process-unique non-zero identity generator for [`OwnerAllocRegion`] instances.
static NEXT_OWNER_REGION_ID: AtomicU64 = AtomicU64::new(1);

/// Cons-only allocation cursor for one parallel owner. Not a copy of `heap.jit`.
///
/// `PhantomData<*const ()>` keeps the value off other threads. Cloning it
/// would hand the same run to two owners, so this type is not `Clone`.
pub struct OwnerAllocRegion {
    /// Lazily assigned process-unique non-zero identity for binding
    /// [`ClosedBook`] tokens (0 until first `identity()` call so `new()` stays
    /// `const fn`; `Cell` suffices because `OwnerAllocRegion` is `!Sync`).
    region_id: Cell<u64>,
    cons_cur: Cell<usize>,
    cons_lim: Cell<usize>,
    cons: ConsRegionSource,
    _thread: PhantomData<*const ()>,
}

static_assertions::assert_not_impl_any!(OwnerAllocRegion: Send, Sync, Clone, Copy);

/// What a stop-publication close does with the unhanded cons tail.
///
/// This is the decision. The era reserve's `close_for_stop` applies it and
/// re-checks a block tail's `next_index` before rewinding. A cursor installed
/// from a raw address has no reserve behind it, so applying that decision
/// would write the shared free list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ConsTailRefund {
    None,
    /// `[first, first + cells)` goes back on the block free list.
    FreeList {
        first: usize,
        cells: usize,
    },
    /// The block's bump tail rewinds to `first`. The reserve's apply re-checks
    /// `next_index` the way `close_cons_region` does, and free-lists the
    /// range if another grant extended the tail past this limit.
    Rewind {
        block: usize,
        first: usize,
        cells: usize,
    },
}

/// Refund record returned by [`OwnerAllocRegion::close_for_stop`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct OwnerRegionRefund {
    pub cons: ConsTailRefund,
}

/// Proof that a registered owner's [`super::OwnerEraReserve`] and
/// [`OwnerAllocRegion`] were closed at a specific generation before stop or
/// publication.
///
/// Prep commit: the `DetachedSnapshot` publication consumer lands in A1, which
/// makes `DetachedSnapshot` non-`Default` and requires a verified `ClosedBook`
/// before publishing. Because `ClosedBook` is `!Send` and [`Self::verify`]
/// borrows `&Mutator<'_>` (also `!Send`, owner-thread confined), A1 calls
/// `ClosedBook::verify(&owner, &book, &region)` on the owner thread inside the
/// publication funnel before minting `DetachedSnapshot`; the token never
/// crosses to the keeper thread.
///
/// Only [`super::OwnerEraReserve::close_for_stop_detached`] on a registered
/// reserve (created from an unforgeable `MutatorKey`) can mint this token,
/// binding it to
/// `(registration, book.identity(), book.close_generation(), region.identity())`.
/// [`Self::verify`] checks the unforgeable `&Mutator<'_>`'s registration AND
/// the registry's `active_cons_book_id` bound at grant time:
/// - a token or book for a different owner fails with `ReserveError::ForeignOwner`,
/// - a second book minted for the same owner while its granted book is live
///   (open or closed) fails with `ReserveError::NotOwnersBook`,
/// - a token checked against a different reserve or region fails with
///   `ReserveError::ForeignBook`,
/// - a stale token after a later carve/close/grant/return fails with
///   `ReserveError::StaleClosedBook`, and
/// - an open book or region fails with `ReserveError::RegionOpen`.
///
/// ```compile_fail,E0451
/// use neovm_value::tagged::gc::ClosedBook;
/// let _ = ClosedBook {
///     owner: unreachable!(),
///     book_id: 1,
///     generation: 1,
///     region_id: 1,
///     refund: unreachable!(),
///     _thread: std::marker::PhantomData,
/// };
/// ```
///
/// ```compile_fail,E0599
/// use neovm_value::tagged::gc::ClosedBook;
/// let _ = ClosedBook::default();
/// ```
///
/// ```compile_fail,E0599
/// use neovm_value::tagged::gc::{ClosedBook, OwnerAllocRegion, OwnerEraReserve};
/// fn reject_raw_test_verify(token: &ClosedBook, book: &OwnerEraReserve, region: &OwnerAllocRegion) {
///     let _ = token.verify_raw_for_test(std::num::NonZeroU64::new(1).unwrap(), 0, book, region);
/// }
/// ```
///
/// ```compile_fail,E0308
/// use neovm_value::tagged::gc::{ClosedBook, OwnerAllocRegion, OwnerEraReserve};
/// fn reject_raw_int(token: &ClosedBook, book: &OwnerEraReserve, region: &OwnerAllocRegion) {
///     let _ = token.verify(std::num::NonZeroU64::new(1).unwrap(), book, region);
/// }
/// ```
#[must_use = "verify and consume ClosedBook at the publication funnel, or explicitly discard on intra-reserve refill"]
#[derive(Debug)]
pub struct ClosedBook {
    owner: super::alloc_region::owner_era_reserve::ReserveOwner,
    book_id: u64,
    generation: u64,
    region_id: u64,
    refund: OwnerRegionRefund,
    _thread: PhantomData<*const ()>,
}

static_assertions::assert_not_impl_any!(ClosedBook: Send, Sync, Clone, Copy);

impl ClosedBook {
    pub(in crate::tagged::gc) const fn new(
        owner: super::alloc_region::owner_era_reserve::ReserveOwner,
        book_id: u64,
        generation: u64,
        region_id: u64,
        refund: OwnerRegionRefund,
    ) -> Self {
        Self {
            owner,
            book_id,
            generation,
            region_id,
            refund,
            _thread: PhantomData,
        }
    }

    /// Verify on the owner thread that this token was minted by the most
    /// recent close of `owner`'s active `book` and `region` and that both are
    /// still closed.
    ///
    /// Refuses:
    /// - `ReserveError::ForeignOwner` if `self.owner` or `book.owner()` does
    ///   not match `owner.key()` (full `(heap, world, owner, registration,
    ///   generation)` identity, refusing cross-era books with the same numeric
    ///   registration ID) or if `book` carries a foreign heap identity,
    /// - `ReserveError::NotOwnersBook` if `owner` holds a registry-granted
    ///   book whose identity differs from `self.book_id` / `book.identity()`
    ///   (preventing an owner from forging a second empty book while its
    ///   granted book is open or closed), or if `owner` has no registry-bound
    ///   book while `book` claims to hold a reserve,
    /// - `ReserveError::ForeignBook` if `self` was minted for a different
    ///   reserve instance or a different `OwnerAllocRegion`,
    /// - `ReserveError::StaleClosedBook` if `book` has carved, closed,
    ///   granted, or had its lease returned (either explicitly via
    ///   `return_unused_before_sweep` or by the keeper's full-walk / retire
    ///   lease return) since this token was minted,
    /// - `ReserveError::RegionOpen` if `region` or `book` is currently open.
    pub fn verify(
        &self,
        owner: &super::Mutator<'_>,
        book: &super::OwnerEraReserve,
        region: &OwnerAllocRegion,
    ) -> Result<(), super::ReserveError> {
        let expected =
            super::alloc_region::owner_era_reserve::ReserveOwner::Registered(owner.key());
        if self.owner != expected || book.owner() != Some(expected) {
            return Err(super::ReserveError::ForeignOwner);
        }
        if book
            .heap_identity()
            .is_some_and(|heap| heap != owner.key().heap_identity())
        {
            return Err(super::ReserveError::ForeignOwner);
        }
        self.verify_post_owner(owner.active_cons_book_id(), book, region)
    }

    /// Test-support verification entry for isolated unit tests without a live
    /// `ParallelHeapEra`/`Mutator`. Production callers must use [`Self::verify`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn verify_raw_for_test(
        &self,
        owner: NonZeroU64,
        active_book_id: u64,
        book: &super::OwnerEraReserve,
        region: &OwnerAllocRegion,
    ) -> Result<(), super::ReserveError> {
        if self.owner.registration() != owner || book.registration() != Some(owner) {
            return Err(super::ReserveError::ForeignOwner);
        }
        self.verify_post_owner(active_book_id, book, region)
    }

    fn verify_post_owner(
        &self,
        active_book_id: u64,
        book: &super::OwnerEraReserve,
        region: &OwnerAllocRegion,
    ) -> Result<(), super::ReserveError> {
        if active_book_id != 0
            && (self.book_id != active_book_id || book.identity() != active_book_id)
        {
            return Err(super::ReserveError::NotOwnersBook);
        }
        if active_book_id == 0 && book.holds_reserve() {
            return Err(super::ReserveError::NotOwnersBook);
        }
        if self.book_id != book.identity() {
            return Err(super::ReserveError::ForeignBook);
        }
        if book.lease_returned_externally() || self.generation != book.close_generation() {
            return Err(super::ReserveError::StaleClosedBook);
        }
        if self.region_id != region.identity() {
            return Err(super::ReserveError::ForeignBook);
        }
        if !region.is_closed() || book.has_open_cons() {
            return Err(super::ReserveError::RegionOpen);
        }
        Ok(())
    }

    /// The owner registration this close proof is bound to.
    #[inline]
    pub fn registration(&self) -> NonZeroU64 {
        self.owner.registration()
    }

    /// The reserve identity this close proof is bound to.
    #[inline]
    pub const fn book_id(&self) -> u64 {
        self.book_id
    }

    /// The close generation this proof is bound to.
    #[inline]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// The region identity this close proof is bound to.
    #[inline]
    pub const fn region_id(&self) -> u64 {
        self.region_id
    }

    /// The refund record produced when the region closed.
    #[doc(hidden)]
    pub const fn refund(&self) -> OwnerRegionRefund {
        self.refund
    }
}

impl OwnerAllocRegion {
    pub const fn new() -> Self {
        Self {
            region_id: Cell::new(0),
            cons_cur: Cell::new(0),
            cons_lim: Cell::new(0),
            cons: ConsRegionSource::Closed,
            _thread: PhantomData,
        }
    }

    /// Process-unique non-zero identity for this region instance.
    pub fn identity(&self) -> u64 {
        let existing = self.region_id.get();
        if existing != 0 {
            return existing;
        }
        let fresh = NEXT_OWNER_REGION_ID.fetch_add(1, Ordering::Relaxed);
        assert!(fresh != 0, "OwnerAllocRegion identity space exhausted");
        self.region_id.set(fresh);
        fresh
    }

    /// Read-only close preflight for one cons reserve's exact carved range.
    /// The source, limit, and cursor must all belong to that run.
    pub(in crate::tagged::gc) fn matches_granted_cons(
        &self,
        first: usize,
        cells: usize,
        block: usize,
    ) -> bool {
        let Some(limit) = cells
            .checked_mul(CONS_STRIDE)
            .and_then(|bytes| first.checked_add(bytes))
        else {
            return false;
        };
        let current = self.cons_cur.get();
        matches!(self.cons, ConsRegionSource::BlockTail { block: actual } if actual == block)
            && self.cons_lim.get() == limit
            && first <= current
            && current <= limit
            && (current - first).is_multiple_of(CONS_STRIDE)
    }

    /// Cons book closed and cursor pair zero.
    pub fn is_closed(&self) -> bool {
        !cons_source_open(self.cons) && self.cons_cur.get() == 0 && self.cons_lim.get() == 0
    }

    /// Test seam: install a free-list cons run. Does not read or write `heap.jit`.
    ///
    /// Absent from a product build. A real run is installed by a sealed
    /// reserve grant, not by a caller-supplied address.
    ///
    /// # Panics
    ///
    /// The cons book is already open, or `cells` is 0. A second grant has
    /// to close first; an empty run is not a region.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn install_cons_free_list(&mut self, first: usize, cells: usize) {
        self.install_cons(first, cells, ConsRegionSource::FreeListRun);
    }

    /// Test seam: install a block-tail cons run. Does not read or write `heap.jit`.
    ///
    /// Absent from a product build.
    ///
    /// # Panics
    ///
    /// The cons book is already open, or `cells` is 0.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn install_cons_block_tail(&mut self, first: usize, cells: usize, block: usize) {
        self.install_cons(first, cells, ConsRegionSource::BlockTail { block });
    }

    /// The next cons cell, or `None` when the run is exhausted or closed.
    ///
    /// The miss is cold. This function does not refill and does not touch
    /// the heap cursors.
    #[inline(always)]
    pub fn take_cons_cell(&self) -> Option<usize> {
        take(&self.cons_cur, &self.cons_lim, CONS_STRIDE)
    }

    /// The next cell of the open run, initialized as `(CAR . CDR)`. `None`
    /// when the run is exhausted or closed (the miss is the caller's carve
    /// or ticket; this function does not refill).
    #[inline(always)]
    pub fn alloc_cons(
        &self,
        car: crate::tagged::value::TaggedValue,
        cdr: crate::tagged::value::TaggedValue,
    ) -> Option<crate::tagged::value::TaggedValue> {
        use crate::tagged::header::{ConsCdrWord, ConsWord};
        let cell = self.take_cons_cell()? as *mut ConsCell;
        // SAFETY: `take_cons_cell` handed out this cell exclusively. An open
        // cons run is installed only by `OwnerEraReserve::carve_cons` /
        // `carve_cons_detached` from a live, cell-aligned `ConsBlock` that
        // belongs to this owner until `close_for_stop*` returns the tail, and
        // this region is `!Send`, so no other thread reaches the cell. A plain
        // whole-cell write with no barrier is sound because open-era
        // collections stop the world and `return_leased_owner_cons_reserves`
        // returns every owner lease before any mark starts: no mark ever runs
        // while an owner bumps into its run (gcfix #19953 Q-C). Both words are
        // written before the value exists.
        unsafe {
            cell.write(ConsCell {
                car: ConsWord::new(car),
                cdr_or_next: ConsCdrWord::new(cdr),
            });
            Some(crate::tagged::value::TaggedValue::from_cons_ptr(cell))
        }
    }

    /// Refund the unused cons tail and leave the book closed.
    ///
    /// Only a publication that precedes a stop calls this. A poll that does
    /// not block must not. The returned record is the give-back; this method
    /// does not write the shared free list or `heap.jit`.
    ///
    /// A run carved from an [`super::OwnerEraReserve`] must instead use
    /// [`super::OwnerEraReserve::close_for_stop`] so its book records the
    /// refund. Closing that run here alone strands the book and leaves
    /// collection refused.
    pub fn close_for_stop(&mut self) -> OwnerRegionRefund {
        let cons_cur = self.cons_cur.get();
        let cons_lim = self.cons_lim.get();
        let cons_source = self.cons;
        self.cons_cur.set(0);
        self.cons_lim.set(0);
        self.cons = ConsRegionSource::Closed;
        OwnerRegionRefund {
            cons: cons_refund(cons_source, cons_cur, cons_lim, CONS_STRIDE),
        }
    }

    /// Install a run the stopped collector already reserved.
    ///
    /// Not a raw-address seam. The era reserve is the only caller.
    pub(in crate::tagged::gc) fn install_granted_cons(
        &mut self,
        first: usize,
        cells: usize,
        source: ConsRegionSource,
    ) {
        self.install_cons(first, cells, source);
    }

    fn install_cons(&mut self, first: usize, cells: usize, source: ConsRegionSource) {
        assert!(
            matches!(self.cons, ConsRegionSource::Closed),
            "cons region is already open"
        );
        assert!(cells >= 1, "a cons region grants at least one cell");
        self.cons_cur.set(first);
        self.cons_lim.set(first + cells * CONS_STRIDE);
        self.cons = source;
    }
}

#[inline(always)]
fn take(cur: &Cell<usize>, lim: &Cell<usize>, step: usize) -> Option<usize> {
    let here = cur.get();
    if here < lim.get() {
        cur.set(here + step);
        Some(here)
    } else {
        None
    }
}

fn unused(cur: usize, lim: usize, step: usize) -> usize {
    lim.saturating_sub(cur) / step
}

/// A new [`ConsRegionSource`] variant fails this match. Closed is the only
/// state that publishes.
fn cons_refund(source: ConsRegionSource, cur: usize, lim: usize, step: usize) -> ConsTailRefund {
    let cells = unused(cur, lim, step);
    match source {
        ConsRegionSource::Closed => {
            debug_assert_eq!((cur, lim), (0, 0));
            ConsTailRefund::None
        }
        ConsRegionSource::FreeListRun => {
            if cells == 0 {
                ConsTailRefund::None
            } else {
                ConsTailRefund::FreeList { first: cur, cells }
            }
        }
        ConsRegionSource::BlockTail { block } => {
            if cells == 0 {
                ConsTailRefund::None
            } else {
                ConsTailRefund::Rewind {
                    block,
                    first: cur,
                    cells,
                }
            }
        }
    }
}

impl super::TaggedHeap {
    /// Copied read of the heap JIT float window.
    ///
    /// Lives here so the heap root stays under its line ceiling. The owner
    /// bump does not call it.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn jit_float_window_for_test(&self) -> (usize, usize) {
        (self.jit.float_cur(), self.jit.float_lim())
    }
}

fn cons_source_open(cons: ConsRegionSource) -> bool {
    match cons {
        ConsRegionSource::Closed => false,
        ConsRegionSource::FreeListRun | ConsRegionSource::BlockTail { .. } => true,
    }
}

#[cfg(test)]
mod alloc_cons_tests {
    use super::*;
    use crate::tagged::header::{ConsCdrWord, ConsWord};
    use crate::tagged::value::TaggedValue;

    /// `alloc_cons` hands out the open run's cells in order, each written as
    /// the requested `(car . cdr)`, and misses once the run is exhausted or
    /// the region is closed (ALLOCATION A1, gcfix #19966).
    #[test]
    fn alloc_cons_fills_the_open_run_then_misses() {
        const CELLS: usize = 4;
        let mut storage: Vec<ConsCell> = (0..CELLS)
            .map(|_| ConsCell {
                car: ConsWord::new(TaggedValue::NIL),
                cdr_or_next: ConsCdrWord::new(TaggedValue::NIL),
            })
            .collect();
        let first = storage.as_mut_ptr() as usize;
        let mut region = OwnerAllocRegion::new();
        region.install_cons_block_tail(first, CELLS, 0);
        let mut handed = Vec::new();
        for i in 0..CELLS as i64 {
            let cons = region
                .alloc_cons(TaggedValue::fixnum(i), TaggedValue::fixnum(i * 10))
                .expect("the run has a cell");
            handed.push(cons);
        }
        assert!(
            region
                .alloc_cons(TaggedValue::NIL, TaggedValue::NIL)
                .is_none(),
            "an exhausted run misses"
        );
        for (i, cons) in handed.iter().enumerate() {
            let i = i as i64;
            assert_eq!(cons.cons_car(), TaggedValue::fixnum(i));
            assert_eq!(cons.cons_cdr(), TaggedValue::fixnum(i * 10));
            assert_eq!(
                cons.as_cons_ptr().map(|cell| cell as usize),
                Some(first + i as usize * CONS_STRIDE),
                "cells come out of the run in order"
            );
        }
        let _ = region.close_for_stop();
        assert!(
            region
                .alloc_cons(TaggedValue::NIL, TaggedValue::NIL)
                .is_none(),
            "a closed region misses"
        );
        drop(storage);
    }
}
