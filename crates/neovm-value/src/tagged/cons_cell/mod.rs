//! Sealed cons-cell storage, non-live GC capabilities, and live write permit.
//!
//! All live cons writes funnel through `permit::store_cons_slot` (the sole
//! legal ancestor-to-child caller of `ConsWord::store_atomic_private` and
//! `ConsCdrWord::store_atomic_private`). Fresh allocation and free-list sweep
//! use distinct crate-internal slot witnesses that cannot accept a live
//! `TaggedValue` or `&ConsCell`.

use super::value::TaggedValue;
use std::cell::UnsafeCell;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(crate) mod permit;
pub(crate) mod sink;

/// A cons cell word's cdr/next-free union.
#[derive(Clone, Copy)]
#[repr(C)]
pub union ConsCdrOrNext {
    pub cdr: TaggedValue,
    pub(crate) next_free: *mut ConsCell,
}

/// One cons cell word: an interior-mutable, atomically writable place.
///
/// Write methods are private to `tagged::cons_cell`; all live mutations pass
/// through `permit::store_cons_slot`.
#[repr(transparent)]
pub struct ConsWord(UnsafeCell<TaggedValue>);

impl ConsWord {
    #[inline(always)]
    const fn new(value: TaggedValue) -> Self {
        Self(UnsafeCell::new(value))
    }

    /// Plain owner read.
    ///
    /// Sound while the only concurrent access is the marker's atomic load:
    /// two reads never conflict. A thread that writes this word must also be
    /// the thread that reads it plainly (the single-owner contract).
    #[inline(always)]
    pub fn get(&self) -> TaggedValue {
        // SAFETY: reads through an UnsafeCell are always allowed; the owner
        // contract above bounds concurrent writers.
        unsafe { *self.0.get() }
    }

    /// Atomic (relaxed) read through the interior-mutable cell.
    #[inline(always)]
    pub fn load_relaxed(&self) -> TaggedValue {
        // SAFETY: the cell is live and aligned; `UnsafeCell` supplies interior
        // mutability for atomic loads alongside single-slot atomic stores.
        let word =
            unsafe { AtomicUsize::from_ptr(self.0.get().cast::<usize>()).load(Ordering::Relaxed) };
        unsafe {
            /* SAFETY: value-internal construction from a real Value */
            TaggedValue::from_bits(word)
        }
    }

    /// Atomic (acquire) read for the concurrent marker.
    #[inline]
    pub fn load_atomic(&self) -> TaggedValue {
        // SAFETY: the cell is live and aligned; concurrent access is atomic.
        let word =
            unsafe { AtomicUsize::from_ptr(self.0.get().cast::<usize>()).load(Ordering::Acquire) };
        unsafe {
            /* SAFETY: value-internal construction from a real Value */
            TaggedValue::from_bits(word)
        }
    }

    /// Private atomic (release) store — callable only inside `tagged::cons_cell`.
    #[inline(always)]
    fn store_atomic_private(&self, value: TaggedValue) {
        // SAFETY: the cell is live and aligned, and all concurrent writes use
        // this atomic path. `UnsafeCell` supplies the write permission.
        unsafe {
            AtomicUsize::from_ptr(self.0.get().cast::<usize>())
                .store(value.bits(), Ordering::Release)
        };
    }

    /// Private plain store for unshared/reclaimed cells only.
    #[inline(always)]
    fn set_plain_private(&mut self, value: TaggedValue) {
        *self.0.get_mut() = value;
    }
}

impl std::ops::Deref for ConsWord {
    type Target = TaggedValue;

    #[inline(always)]
    fn deref(&self) -> &TaggedValue {
        // SAFETY: see `ConsWord::get`; the cell is live for `&self`'s lifetime.
        unsafe { &*self.0.get() }
    }
}

impl PartialEq<TaggedValue> for ConsWord {
    #[inline(always)]
    fn eq(&self, other: &TaggedValue) -> bool {
        self.get() == *other
    }
}

impl std::fmt::Debug for ConsWord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.get(), f)
    }
}

/// The cons cell's cdr/next-free union word, sealed like [`ConsWord`].
#[repr(transparent)]
pub struct ConsCdrWord(UnsafeCell<ConsCdrOrNext>);

impl ConsCdrWord {
    #[inline(always)]
    const fn new(cdr: TaggedValue) -> Self {
        Self(UnsafeCell::new(ConsCdrOrNext { cdr }))
    }

    /// Plain owner read of the live `cdr` member.
    #[inline(always)]
    pub fn get(&self) -> TaggedValue {
        // SAFETY: the caller keeps `cdr` the active member; every bit pattern
        // of the union's first word is a valid TaggedValue.
        unsafe { (*self.0.get()).cdr }
    }

    /// Atomic (acquire) read of the cdr word for the concurrent marker.
    #[inline]
    pub fn load_atomic(&self) -> TaggedValue {
        // SAFETY: the cell is live and aligned; concurrent access is atomic.
        let word =
            unsafe { AtomicUsize::from_ptr(self.0.get().cast::<usize>()).load(Ordering::Acquire) };
        unsafe {
            /* SAFETY: value-internal construction from a real Value */
            TaggedValue::from_bits(word)
        }
    }

    /// Private atomic (release) store of the cdr word.
    #[inline(always)]
    fn store_atomic_private(&self, value: TaggedValue) {
        // SAFETY: as `ConsWord::store_atomic_private`.
        unsafe {
            AtomicUsize::from_ptr(self.0.get().cast::<usize>())
                .store(value.bits(), Ordering::Release)
        };
    }

    /// Plain read of the free-list link from a reclaimed cell.
    ///
    /// # Safety
    /// `self` must be a free cons cell, making `next_free` the active member.
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) unsafe fn free_next(&self) -> *mut ConsCell {
        // SAFETY: the caller proves the union holds `next_free`.
        unsafe { (*self.0.get()).next_free }
    }

    /// Private plain overwrite of the whole union word for a reclaimed cell.
    #[inline(always)]
    fn set_plain_private(&mut self, word: ConsCdrOrNext) {
        *self.0.get_mut() = word;
    }
}

impl PartialEq<TaggedValue> for ConsCdrWord {
    #[inline(always)]
    fn eq(&self, other: &TaggedValue) -> bool {
        self.get() == *other
    }
}

impl std::fmt::Debug for ConsCdrWord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.get(), f)
    }
}

/// A cons cell: two sealed tagged words, no header (16 bytes on 64-bit).
///
/// Fields are private so downstream code cannot forge or overwrite live cons
/// cells directly; live writes pass through `tagged::mutate::store_cons_slot`.
#[repr(C)]
pub struct ConsCell {
    car: ConsWord,
    cdr_or_next: ConsCdrWord,
}

static_assertions::assert_eq_size!(ConsCell, [usize; 2]);
static_assertions::assert_eq_align!(ConsCell, usize);
static_assertions::assert_eq_size!(ConsWord, TaggedValue);
static_assertions::assert_eq_align!(ConsWord, TaggedValue);
static_assertions::assert_eq_size!(ConsCdrWord, ConsCdrOrNext);
static_assertions::assert_eq_align!(ConsCdrWord, ConsCdrOrNext);
const _: () = assert!(std::mem::offset_of!(ConsCell, car) == 0);
const _: () = assert!(std::mem::offset_of!(ConsCell, cdr_or_next) == std::mem::size_of::<usize>());

impl ConsCell {
    /// Byte offset of `car` within [`ConsCell`] (pinned at 0 for JIT loads).
    pub const CAR_OFFSET: usize = std::mem::offset_of!(ConsCell, car);
    /// Byte offset of `cdr_or_next` within [`ConsCell`] (pinned at `size_of::<usize>()`).
    pub const CDR_OFFSET: usize = std::mem::offset_of!(ConsCell, cdr_or_next);

    /// Plain owner read of `car`.
    #[inline(always)]
    pub fn car(&self) -> TaggedValue {
        self.car.get()
    }

    /// Atomic (relaxed) read of `car`.
    #[inline(always)]
    pub fn load_car_relaxed(&self) -> TaggedValue {
        self.car.load_relaxed()
    }

    /// Atomic (acquire) read of `car`.
    #[inline]
    pub fn load_car_atomic(&self) -> TaggedValue {
        self.car.load_atomic()
    }

    /// Read the live cons cell's cdr union member.
    ///
    /// # Safety
    /// `self` must represent an allocated cons cell, so `cdr_or_next.cdr` is
    /// the active union field rather than `next_free`.
    #[inline(always)]
    pub unsafe fn cdr(&self) -> TaggedValue {
        self.cdr_or_next.get()
    }

    /// Atomic (acquire) read of `car` — used by GC tracing.
    ///
    /// # Safety
    /// `self` must point to a live cons cell.
    #[inline]
    pub(crate) unsafe fn load_car(&self) -> TaggedValue {
        self.car.load_atomic()
    }

    /// Atomic (acquire) read of `cdr` (the cdr/next-free union word).
    ///
    /// # Safety
    /// `self` must represent a live cons cell, making `cdr` the active union field.
    #[inline]
    pub unsafe fn load_cdr(&self) -> TaggedValue {
        self.cdr_or_next.load_atomic()
    }

    /// Read the free-list link from a reclaimed cons cell.
    ///
    /// # Safety
    /// `self` must be a free cons cell, making `next_free` the active union field.
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) unsafe fn free_next(&self) -> *mut ConsCell {
        unsafe { self.cdr_or_next.free_next() }
    }

    /// Initialize an unpublished freshly allocated cons cell using Release stores
    /// (preserving `TaggedHeap::alloc_cons` / `list_from_slice` ordering).
    #[inline(always)]
    pub(in crate::tagged) fn init_fresh_release(
        slot: FreshConsSlot<'_>,
        car: TaggedValue,
        cdr: TaggedValue,
    ) -> TaggedValue {
        let cell = slot.ptr;
        // SAFETY: `FreshConsSlot` proves exclusive ownership of an unpublished,
        // live, cell-aligned slot reserved from a cons block.
        unsafe {
            (*cell).car.store_atomic_private(car);
            (*cell).cdr_or_next.store_atomic_private(cdr);
            TaggedValue::from_cons_ptr(cell)
        }
    }

    /// Initialize an unpublished freshly allocated cons cell with a plain
    /// whole-cell write (preserving owner-region bump initialization).
    #[inline(always)]
    pub(in crate::tagged) fn init_fresh_plain(
        slot: FreshConsSlot<'_>,
        car: TaggedValue,
        cdr: TaggedValue,
    ) -> TaggedValue {
        let cell = slot.ptr;
        // SAFETY: `FreshConsSlot` proves exclusive ownership of an unpublished
        // cons cell slot with no concurrent marker reading it.
        unsafe {
            cell.write(ConsCell {
                car: ConsWord::new(car),
                cdr_or_next: ConsCdrWord::new(cdr),
            });
            TaggedValue::from_cons_ptr(cell)
        }
    }

    /// Convert a reclaimed cons cell into a free-list node (GNU `sweep_conses`).
    #[inline(always)]
    pub(in crate::tagged) fn link_free_list(slot: ReclaimedConsSlot<'_>, next: *mut ConsCell) {
        slot.cell.car.set_plain_private(TaggedValue::DEAD);
        slot.cell
            .cdr_or_next
            .set_plain_private(ConsCdrOrNext { next_free: next });
    }

    /// Test-only constructor for standalone synthetic `ConsCell` fixtures.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    #[inline(always)]
    pub const fn new_unattached_for_test(car: TaggedValue, cdr: TaggedValue) -> Self {
        Self {
            car: ConsWord::new(car),
            cdr_or_next: ConsCdrWord::new(cdr),
        }
    }

    /// Test-only plain car overwrite for GC unit tests mutating unattached/reclaimed fixtures.
    #[cfg(any(test, feature = "test-support"))]
    #[inline(always)]
    pub(crate) fn set_car_plain_for_test(&mut self, value: TaggedValue) {
        self.car.set_plain_private(value);
    }

    /// Test-only Release car overwrite for internal GC unit tests.
    #[cfg(any(test, feature = "test-support"))]
    #[inline(always)]
    pub(crate) fn store_car_for_gc_test(&self, value: TaggedValue) {
        self.car.store_atomic_private(value);
    }

    /// Test-only Release cdr overwrite for internal GC unit tests.
    #[cfg(any(test, feature = "test-support"))]
    #[inline(always)]
    pub(crate) fn store_cdr_for_gc_test(&self, value: TaggedValue) {
        self.cdr_or_next.store_atomic_private(value);
    }

    /// Test-only fresh cons initialization for unpublished cons cells carved
    /// directly from a test `OwnerAllocRegion`.
    ///
    /// # Safety
    /// `cell` must point to an aligned, uniquely owned, unpublished cons slot.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    #[inline(always)]
    pub unsafe fn init_fresh_cons_for_test(
        cell: *mut ConsCell,
        car: TaggedValue,
        cdr: TaggedValue,
    ) -> TaggedValue {
        // SAFETY: caller proves `cell` is an unpublished fresh cons slot.
        let slot = unsafe { FreshConsSlot::from_raw(cell) };
        Self::init_fresh_release(slot, car, cdr)
    }
}

/// Crate-private GC witness for an unpublished freshly allocated cons slot.
/// Cannot be constructed from a live `TaggedValue` or `&ConsCell`.
pub(in crate::tagged) struct FreshConsSlot<'a> {
    ptr: *mut ConsCell,
    _marker: PhantomData<&'a mut ConsCell>,
}

impl<'a> FreshConsSlot<'a> {
    /// Mint a fresh-initialization capability for an unpublished cons slot.
    ///
    /// # Safety
    /// `ptr` must point to an aligned, uniquely owned, unpublished cons slot
    /// reserved from an allocation region or cons block for the lifetime `'a`.
    #[inline(always)]
    pub(in crate::tagged) unsafe fn from_raw(ptr: *mut ConsCell) -> Self {
        Self {
            ptr,
            _marker: PhantomData,
        }
    }
}

/// Crate-private GC witness for a reclaimed (unreachable) cons cell being
/// linked onto the free list.
pub(in crate::tagged) struct ReclaimedConsSlot<'a> {
    cell: &'a mut ConsCell,
}

impl<'a> ReclaimedConsSlot<'a> {
    /// Mint a free-list capability for a reclaimed cons cell.
    ///
    /// # Safety
    /// `ptr` must point to an aligned cons cell that is no longer reachable as
    /// a live cons, with exclusive mutable access for lifetime `'a`.
    #[inline(always)]
    pub(in crate::tagged) unsafe fn from_raw(ptr: *mut ConsCell) -> Self {
        // SAFETY: caller proves exclusive access to a reclaimed cell.
        Self {
            cell: unsafe { &mut *ptr },
        }
    }
}

#[cfg(test)]
#[path = "tests/permit_and_seal_test.rs"]
mod permit_and_seal_test;
