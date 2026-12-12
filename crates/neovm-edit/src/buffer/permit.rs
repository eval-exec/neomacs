//! Capability for one buffer-text mutation.
//!
//! `prepare_to_modify_buffer` returns a [`ModificationPermit`]. Storage doors
//! outside this module take that permit and edit only its buffer. The permit
//! is not `Clone`: a caller cannot duplicate it, and `*mut ()` keeps it off
//! other threads.
//!
//! It does not borrow the host. An insert reborrows the buffer manager from
//! the same host, and a lifetime tied to that borrow cannot overlap the
//! reborrow. Streaming producers (one before-change, many gap inserts) hold
//! the permit and pass `&ModificationPermit` for each chunk.
//!
//! Nothing outside `crate::buffer` can construct a permit. The prepare step
//! calls [`ModificationPermit::after_prepare`]. Edits that skip before-change
//! go through the named owners in `skip_owners`, which seal internally and
//! do not hand the permit back. Those owners are not "minted by the
//! before-change step": each name is the reason hooks did not run.

use super::BufferId;

/// Proof that before-change has run for `buffer_id`, or that a named owner
/// in this module sealed one skip reason.
pub struct ModificationPermit {
    buffer_id: BufferId,
    _thread: core::marker::PhantomData<*mut ()>,
}

impl ModificationPermit {
    /// The only constructor. Visible inside `crate::buffer` so the prepare
    /// wrapper and the skip owners can seal. Every other crate fails to name it.
    pub(in crate::buffer) fn minted(buffer_id: BufferId) -> Self {
        Self {
            buffer_id,
            _thread: core::marker::PhantomData,
        }
    }

    /// Permit for the buffer that was current when preparation started the
    /// hook step. A hook that switches buffers does not retarget it.
    ///
    /// `editfns` is not an ancestor of this module (`editing/` is a directory,
    /// not a Rust module), so `pub(in crate::emacs_core::editfns)` cannot name
    /// it. `AfterPrepare` is the capability: only `editfns` can build one.
    pub(crate) fn after_prepare(
        buffer_id: BufferId,
        _prepared: crate::emacs_core::editfns::AfterPrepare,
    ) -> Self {
        Self::minted(buffer_id)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn fixture(buffer_id: BufferId) -> Self {
        Self::minted(buffer_id)
    }

    pub fn buffer_id(&self) -> BufferId {
        self.buffer_id
    }
}
