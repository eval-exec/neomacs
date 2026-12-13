//! Storage inserts that do not run a second change-hook pair.
//!
//! The permit is the before-change capability. These doors edit only the
//! buffer that permit names, so a caller cannot prepare one buffer and
//! insert into another.

use crate::buffer::{BufferManager, BufferManagerMut, ModificationPermit};
use crate::emacs_core::editfns::ModificationLease;
use neovm_value::heap_types::LispString;

impl ModificationLease {
    /// Insert `text` into the buffer the permit names.
    pub fn insert_storage(
        buffers: &mut BufferManager,
        permit: &ModificationPermit,
        text: &LispString,
    ) -> Option<()> {
        buffers.insert_lisp_string_into_buffer(permit, text)
    }

    /// [`Self::insert_storage`] for a [`BufferManagerMut`].
    pub fn insert_storage_in_view(
        buffers: &mut BufferManagerMut<'_>,
        permit: &ModificationPermit,
        text: &LispString,
    ) -> Option<()> {
        buffers.insert_lisp_string_into_buffer(permit, text)
    }

    /// Storage insert that adjusts markers as `insert_before_markers` does.
    pub fn insert_storage_before_markers(
        buffers: &mut BufferManager,
        permit: &ModificationPermit,
        text: &LispString,
    ) -> Option<()> {
        buffers.insert_lisp_string_into_buffer_before_markers(permit, text)
    }
}
