//! Read-only authority for motion observations of one shared live text owner.
//! Raw property-table installation retains its existing paired-byte-edit or
//! fresh-construction precondition; see BufferText::text_props_replace.
use super::BufferTextStorage;
use crate::buffer::{Buffer, CharRange};
use std::cell::{Ref, RefCell};
use std::rc::{Rc, Weak};

/// Identity and byte-content revision, independent of Lisp modification
/// counters and text properties. This may survive Lisp: it retains only a
/// Weak text owner, with no bytes, Lisp values or active storage borrow.
/// Property-only changes intentionally do not invalidate it, unlike motion
/// authority. Callers must still check the buffer's required storage mode.
#[derive(Clone, Debug)]
pub struct BufferContentRevision {
    owner: Weak<RefCell<BufferTextStorage>>,
    content_epoch: u64,
}

impl BufferContentRevision {
    /// Whether this is still the same text owner with unchanged actual content.
    /// This ignores property-only changes and does not certify a storage mode.
    pub fn matches_buffer(&self, buffer: &Buffer) -> bool {
        self.owner.as_ptr() == Rc::as_ptr(&buffer.text.storage)
            && buffer
                .text
                .storage
                .try_borrow()
                .is_ok_and(|storage| storage.content_epoch == self.content_epoch)
    }
}

#[cfg(not(any(test, feature = "test-support")))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SourceRevision {
    content_epoch: u64,
    all_properties: u64,
}
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceRevision {
    pub(crate) content_epoch: u64,
    pub(crate) all_properties: u64,
}

impl SourceRevision {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn of(source: &BufferTextStorage) -> Self {
        Self {
            content_epoch: source.content_epoch,
            all_properties: source.text_props.mutation_tick(),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Copied content epoch (VIS read arm, lead #1052).  The field is
    /// `pub(crate)` in every arm; these getters are the only cross-crate
    /// read routes.
    pub(crate) fn content_epoch_for_test(&self) -> u64 {
        self.content_epoch
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Copied all-properties mutation tick (VIS read arm, lead #1052).
    pub(crate) fn all_properties_for_test(&self) -> u64 {
        self.all_properties
    }
}

#[cfg(not(any(test, feature = "test-support")))]
/// Motion-observation authority for one mutator's shared live text owner.
/// This owns no inner byte/property storage or Lisp Value, adds no edit work,
/// and is not a root/lifetime certificate for nested Lisp dependencies.
#[derive(Clone, Debug)]
pub struct BufferSourceAuthority {
    owner: Weak<RefCell<BufferTextStorage>>,
    revision: SourceRevision,
}
#[cfg(any(test, feature = "test-support"))]
/// Motion-observation authority for one mutator's shared live text owner.
/// This owns no inner byte/property storage or Lisp Value, adds no edit work,
/// and is not a root/lifetime certificate for nested Lisp dependencies.
#[derive(Clone, Debug)]
pub struct BufferSourceAuthority {
    owner: Weak<RefCell<BufferTextStorage>>,
    pub(crate) revision: SourceRevision,
}

#[cfg(any(test, feature = "test-support"))]
impl BufferSourceAuthority {
    /// Whether this captured authority still names `text`'s live storage owner.
    ///
    /// Observe-only identity check: it compares the `Weak` owner pointer with
    /// the buffer text's `Rc` storage pointer.  The carrier field stays
    /// private in both cfg arms, so this exposes neither a borrow nor an
    /// upgrade handle.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn is_owner_of(&self, buffer: &Buffer) -> bool {
        self.owner.as_ptr() == Rc::as_ptr(&buffer.text.storage)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Copied captured revision (VIS read arm, lead #1052).  The field is
    /// `pub(crate)` in every arm; this getter is the only cross-crate route.
    pub(crate) fn revision_for_test(&self) -> SourceRevision {
        self.revision
    }
}

/// Short read phase only; do not retain across Lisp, edits or safepoints.
/// Opaque until stage3 closes the read/lifetime contract. In particular this
/// provides no public dereference, raw Value, mutable borrow or owner escape.
#[must_use]
pub struct BufferSourceReadLease<'source> {
    // Borrow from the live source Buffer, not from the local upgraded Rc.
    // The field lifetime makes this non-self-referential and the actual Ref
    // excludes writes through any indirect alias of the same outer owner.
    _storage: Ref<'source, BufferTextStorage>,
    _owner: Rc<RefCell<BufferTextStorage>>,
}

impl Buffer {
    /// Capture a content-only witness that can be checked after Lisp runs,
    /// without retaining a byte snapshot or a read lease across the callback.
    pub fn capture_content_revision(&self) -> BufferContentRevision {
        BufferContentRevision {
            owner: Rc::downgrade(&self.text.storage),
            content_epoch: self.text.storage.borrow().content_epoch,
        }
    }

    /// Capture the native revision before a motion walk. The property facts
    /// for the resulting source span must be checked when validating it.
    pub fn capture_motion_source_authority(&self) -> Option<BufferSourceAuthority> {
        if self.name_value().is_nil() {
            return None;
        }
        let storage = self.text.storage.try_borrow().ok()?;
        let revision = SourceRevision::of(&storage);
        Some(BufferSourceAuthority {
            owner: Rc::downgrade(&self.text.storage),
            revision,
        })
    }
}

impl BufferSourceAuthority {
    /// Validate against the current live source and its entire property table.
    ///
    /// # Safety
    /// The caller must establish a closed inert native read phase and keep
    /// the returned lease entirely within it. No Lisp, callbacks, reentry,
    /// collection, safepoints or source mutation may occur while that lease
    /// is alive. Drop the lease before leaving the phase. Its opaque Ref
    /// prevents checked storage writes but does not exclude the collector's
    /// existing raw marker-head access or establish nested Lisp lifetimes.
    #[cfg(any(test, feature = "test-support"))]
    pub unsafe fn validate<'source>(
        &self,
        source: &'source Buffer,
    ) -> Option<BufferSourceReadLease<'source>> {
        self.validate_for_range(source, None)
    }

    /// Validate the native revision and plist facts within the observed
    /// source span. Query context, logical buffer/window owner, restrictions
    /// and source dependencies remain separately mandatory.
    ///
    /// # Safety
    /// The caller must establish a closed inert native read phase and keep
    /// the lease entirely within it. No Lisp, callbacks, reentry, collection,
    /// safepoints or source mutation may occur while the lease is alive.
    /// The range must cover every source position the motion may observe.
    pub unsafe fn validate_in_char_range<'source>(
        &self,
        source: &'source Buffer,
        range: CharRange,
    ) -> Option<BufferSourceReadLease<'source>> {
        self.validate_for_range(source, Some(range))
    }

    fn validate_for_range<'source>(
        &self,
        source: &'source Buffer,
        range: Option<CharRange>,
    ) -> Option<BufferSourceReadLease<'source>> {
        if source.name_value().is_nil() {
            return None;
        }
        let owner = self.owner.upgrade()?;
        if !Rc::ptr_eq(&owner, &source.text.storage) {
            return None;
        }
        let storage = source.text.storage.try_borrow().ok()?;
        if SourceRevision::of(&storage) != self.revision {
            return None;
        }
        let plists_current = match range {
            Some(range) => storage.text_props.plist_facts_are_current_in_range(range),
            None => storage.text_props.plist_facts_are_current(),
        };
        if !plists_current {
            return None;
        }
        Some(BufferSourceReadLease {
            _storage: storage,
            _owner: owner,
        })
    }
}

static_assertions::assert_not_impl_any!(BufferSourceAuthority: Send, Sync);
static_assertions::assert_not_impl_any!(BufferSourceReadLease<'static>: Send, Sync);

impl std::fmt::Debug for BufferSourceReadLease<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BufferSourceReadLease")
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[path = "tests/source_authority_test.rs"]
mod tests;
