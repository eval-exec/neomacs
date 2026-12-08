//! Typed storage for a GC-visible value word (independent of [`super::ConsWord`]).

use super::TaggedValue;
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A value slot whose single owner writes while the concurrent marker reads.
///
/// Owns its own `UnsafeCell<TaggedValue>` rather than wrapping `ConsWord` so
/// cons-cell write sealing never leaks through non-cons value slots.
#[repr(transparent)]
pub struct AtomicTaggedValue(UnsafeCell<TaggedValue>);

static_assertions::assert_eq_size!(AtomicTaggedValue, TaggedValue, AtomicUsize);
static_assertions::assert_eq_align!(AtomicTaggedValue, TaggedValue, AtomicUsize);
static_assertions::assert_not_impl_any!(AtomicTaggedValue: Send, Sync);
const _: () = assert!(!std::mem::needs_drop::<AtomicTaggedValue>());

impl AtomicTaggedValue {
    #[inline(always)]
    pub const fn new(value: TaggedValue) -> Self {
        Self(UnsafeCell::new(value))
    }

    /// Plain read by the sole writer. The marker only reads this slot.
    #[inline(always)]
    pub fn get(&self) -> TaggedValue {
        // SAFETY: reads through an UnsafeCell are always allowed; the owner
        // contract bounds concurrent writers.
        unsafe { *self.0.get() }
    }

    /// Relaxed atomic read through the interior-mutable cell.
    #[inline(always)]
    pub fn load_relaxed(&self) -> TaggedValue {
        // SAFETY: the slot is live and aligned; `UnsafeCell` supplies interior
        // mutability for atomic loads alongside single-slot atomic stores.
        let word =
            unsafe { AtomicUsize::from_ptr(self.0.get().cast::<usize>()).load(Ordering::Relaxed) };
        unsafe {
            /* SAFETY: value-internal construction from a real Value */
            TaggedValue::from_bits(word)
        }
    }

    /// Acquire the owner's release publication, through the actual cell.
    #[inline(always)]
    pub fn load_atomic(&self) -> TaggedValue {
        // SAFETY: the slot is live and aligned; concurrent access is atomic.
        let word =
            unsafe { AtomicUsize::from_ptr(self.0.get().cast::<usize>()).load(Ordering::Acquire) };
        unsafe {
            /* SAFETY: value-internal construction from a real Value */
            TaggedValue::from_bits(word)
        }
    }

    /// Publish through a shared cell borrow, without creating a unique slot
    /// reference that would invalidate the marker's shared provenance.
    #[inline(always)]
    pub fn store_atomic(&self, value: TaggedValue) {
        // SAFETY: the slot is live and aligned, and all concurrent writes use
        // this atomic path. `UnsafeCell` supplies the write permission.
        unsafe {
            AtomicUsize::from_ptr(self.0.get().cast::<usize>())
                .store(value.bits(), Ordering::Release)
        };
    }
}

impl Clone for AtomicTaggedValue {
    #[inline(always)]
    fn clone(&self) -> Self {
        Self::new(self.get())
    }
}

impl From<TaggedValue> for AtomicTaggedValue {
    #[inline(always)]
    fn from(value: TaggedValue) -> Self {
        Self::new(value)
    }
}

impl std::fmt::Debug for AtomicTaggedValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.get().fmt(f)
    }
}
