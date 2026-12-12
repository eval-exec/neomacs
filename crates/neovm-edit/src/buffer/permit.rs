//! Capability for one buffer-text mutation.
//!
//! `prepare_to_modify_buffer` mints a [`ModificationPermit`]. Storage doors
//! outside this module take that permit and edit only its buffer. The permit
//! is not `Clone`: a caller cannot duplicate it, and `*mut ()` keeps it off
//! other threads.
//!
//! It does not borrow the host. An insert reborrows the buffer manager from
//! the same host, and a lifetime tied to that borrow cannot overlap the
//! reborrow. Streaming producers (one before-change, many gap inserts) hold
//! the permit and pass `&ModificationPermit` for each chunk.

use super::BufferId;

/// Proof that before-change has run for `buffer_id`, or that the caller is a
/// continuation of that decision (`from_hook_decision`).
pub struct ModificationPermit {
    buffer_id: BufferId,
    _thread: core::marker::PhantomData<*mut ()>,
}

impl ModificationPermit {
    pub(crate) fn minted(buffer_id: BufferId) -> Self {
        Self {
            buffer_id,
            _thread: core::marker::PhantomData,
        }
    }

    /// The caller already ran before-change, or it is the hook-policy site
    /// that decided not to (inhibit, or a file/coding continuation whose
    /// prepare already returned). This does not itself run hooks.
    #[doc(hidden)]
    pub fn from_hook_decision(buffer_id: BufferId) -> Self {
        Self::minted(buffer_id)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn fixture(buffer_id: BufferId) -> Self {
        Self::minted(buffer_id)
    }

    pub fn buffer_id(&self) -> BufferId {
        self.buffer_id
    }
}
