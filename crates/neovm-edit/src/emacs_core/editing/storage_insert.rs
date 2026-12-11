//! Storage inserts that do not run a second change-hook pair.
//!
//! These doors live outside `editfns/mod.rs` so a red-first revert of the
//! hook lease still typechecks. Callers that already bracket their own
//! before/after protocol use them instead of the crate-private mutators.

use crate::buffer::{BufferId, BufferManager, BufferManagerMut};
use crate::emacs_core::editfns::ModificationLease;
use neovm_value::heap_types::LispString;

impl ModificationLease {
    /// The only storage insert visible outside this crate.
    pub fn insert_storage(
        buffers: &mut BufferManager,
        id: BufferId,
        text: &LispString,
    ) -> Option<()> {
        buffers.insert_lisp_string_into_buffer(id, text)
    }

    /// [`Self::insert_storage`] for a [`BufferManagerMut`].
    pub fn insert_storage_in_view(
        buffers: &mut BufferManagerMut<'_>,
        id: BufferId,
        text: &LispString,
    ) -> Option<()> {
        buffers.insert_lisp_string_into_buffer(id, text)
    }

    /// Storage insert that adjusts markers as `insert_before_markers` does.
    pub fn insert_storage_before_markers(
        buffers: &mut BufferManager,
        id: BufferId,
        text: &LispString,
    ) -> Option<()> {
        buffers.insert_lisp_string_into_buffer_before_markers(id, text)
    }
}
