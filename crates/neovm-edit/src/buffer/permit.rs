//! Capability for one buffer-text mutation.
//!
//! `prepare_to_modify_buffer` returns a [`ModificationPermit`] through
//! [`ModificationPermit::after_prepare`], which requires an [`AfterPrepare`]
//! token only `editfns` can build. Every other permit is a
//! [`SkipBeforeChange`]: a closed enum inside this module. [`raw_mint::minted`]
//! is the only constructor, and [`ModificationPermit::for_skip`] is the only
//! function that can pass a skip reason to it. Sibling modules name a variant.
//! They cannot mint for a reason that is not in the enum, and nothing outside
//! `crate::buffer` can name the enum.
//!
//! The permit is not `Clone`: a caller cannot duplicate it, and `*mut ()`
//! keeps it off other threads. It does not borrow the host. An insert
//! reborrows the buffer manager from the same host, and a lifetime tied to
//! that borrow cannot overlap the reborrow. Streaming producers hold the
//! permit and pass `&ModificationPermit` for each chunk.
//!
//! [`AfterPrepare`]: crate::emacs_core::editfns::AfterPrepare

use super::BufferId;

/// Why a storage edit may run without `before-change-functions`.
///
/// Each variant is one GNU reason. The owner that performs that edit names
/// the variant at the call to [`ModificationPermit::for_skip`]. Adding a
/// reason means adding a variant; there is no stringly mint and no public
/// constructor.
#[derive(Clone, Copy)]
pub(in crate::buffer) enum SkipBeforeChange {
    /// Hidden code-conversion work buffer. Hooks stay inhibited for its whole
    /// life, including reuse of the canonical buffer.
    CodeConversionWork,
    /// `insert-file-contents` when that call already decided not to signal
    /// before-change (`visit` without a user replace).
    FileReplace,
    /// Bytes inserted after file-read preparation. The prepare permit is not
    /// held across decode; this continuation writes the buffer the prepare
    /// named.
    PreparedFile,
    /// Unwind of the auto-coding probe buffer. GNU moves those bytes into the
    /// gap without a new before-change.
    AutoCodingProbe,
    /// `*Messages*` log text. The log is not a user edit of the current buffer.
    MessageLog,
    /// Echo-area contents. GNU clears and replaces that buffer without
    /// before-change.
    EchoArea,
    /// Minibuffer prompt install. The prompt and the initial input are one
    /// storage edit, with properties applied between them.
    Minibuffer,
    /// Process status text in the process buffer. Process output still runs
    /// before-change at its own call site.
    ProcessStatus,
    /// `call-process-region` DELETE after the region has already been copied out.
    CallProcess,
    /// Scratch buffer created with hook inhibition (`treesit-parse-string`).
    HookInhibited,
    /// `replace-match` arm that did not come from `PendingTextEdit::prepare`
    /// (string replacement, or no match data).
    ReplaceMatch,
    /// `terpri` / `write-char` into a print-target buffer. The print target is
    /// not a user edit.
    PrintOutput,
    /// `set-buffer-multibyte` rewrites storage after it has remapped markers.
    /// GNU runs no change hooks for that rewrite.
    MultibyteConversion,
    /// Coding continuation that deletes or replaces bytes the conversion
    /// already accounted for.
    CodingContinuation,
    /// Reset a buffer's text to empty (widen, delete the full range, goto 1)
    /// as a storage reset rather than a user edit.
    BufferReset,
}

mod raw_mint {
    use super::BufferId;

    /// Proof that before-change has run for `buffer_id`, or that the owner
    /// of one skip reason built its proof and passed it to `for_*`.
    pub struct ModificationPermit {
        buffer_id: BufferId,
        _thread: core::marker::PhantomData<*mut ()>,
    }

    /// The only constructor. Private to this module: a sibling owner can call
    /// `for_*` and `after_prepare`, and cannot name this function.
    fn minted(buffer_id: BufferId) -> ModificationPermit {
        ModificationPermit {
            buffer_id,
            _thread: core::marker::PhantomData,
        }
    }

    impl ModificationPermit {
        /// Permit for the buffer current when preparation returns. A hook
        /// that switches buffers retargets it. Callers that name a
        /// destination re-select that buffer and pass it here.
        ///
        /// `editfns` is not an ancestor of this module (`editing/` is a
        /// directory, not a Rust module), so `pub(in crate::emacs_core::editfns)`
        /// cannot name it. `AfterPrepare` is the capability: only `editfns`
        /// can build one. The inhibit-modification-hooks arm of prepare
        /// returns through this same function.
        pub(crate) fn after_prepare(
            buffer_id: BufferId,
            _prepared: crate::emacs_core::editfns::AfterPrepare,
        ) -> Self {
            minted(buffer_id)
        }

        /// Permit for one [`SkipBeforeChange`] reason. The match is exhaustive
        /// so a new variant cannot mint until this function names it.
        pub(in crate::buffer) fn for_skip(
            buffer_id: BufferId,
            reason: super::SkipBeforeChange,
        ) -> Self {
            match reason {
                super::SkipBeforeChange::CodeConversionWork
                | super::SkipBeforeChange::FileReplace
                | super::SkipBeforeChange::PreparedFile
                | super::SkipBeforeChange::AutoCodingProbe
                | super::SkipBeforeChange::MessageLog
                | super::SkipBeforeChange::EchoArea
                | super::SkipBeforeChange::Minibuffer
                | super::SkipBeforeChange::ProcessStatus
                | super::SkipBeforeChange::CallProcess
                | super::SkipBeforeChange::HookInhibited
                | super::SkipBeforeChange::ReplaceMatch
                | super::SkipBeforeChange::PrintOutput
                | super::SkipBeforeChange::MultibyteConversion
                | super::SkipBeforeChange::CodingContinuation
                | super::SkipBeforeChange::BufferReset => minted(buffer_id),
            }
        }

        #[cfg(any(test, feature = "test-support"))]
        pub fn fixture(buffer_id: BufferId) -> Self {
            minted(buffer_id)
        }

        pub fn buffer_id(&self) -> BufferId {
            self.buffer_id
        }
    }
}

pub use raw_mint::ModificationPermit;

#[path = "skip_owners.rs"]
pub(in crate::buffer) mod skip_owners;
