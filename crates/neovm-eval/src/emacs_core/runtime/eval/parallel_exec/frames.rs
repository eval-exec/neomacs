//! The root vocabulary and the `nmjit` root sources of a parallel owner.
//!
//! [`RootGroup`] is the canonical E3 private-root roster
//! (`gc_pacing::trace_root_groups`) the native frame walk reports its values
//! under. [`NmjitRootSource`] is what the parallel-owner `nmjit` runner asks
//! of the owner engine (the serial VM's owner mode) at a native boundary, and
//! [`CarriedNmjitRoots`] adds the values the runner itself holds.
//!
//! The owned frame arena that also lived here (`FrameArena`, its frame,
//! handler, bind and slot records) belonged to the deleted VmExec engine;
//! the serial owner's frames are its `Context`.

use neovm_value::tagged::gc::{HeapIdentity, RendezvousError};
use neovm_value::tagged::transport::SharedRoot;
use neovm_value::value::Value;

/// The canonical E3 private-root groups (`gc_pacing::trace_root_groups`) an
/// owner's native frames report their values under. The names are exactly
/// that roster so the owner publication shares one vocabulary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum RootGroup {
    VmFrames,
    EvalTemp,
    Bc,
    JitWindow,
    Handlers,
    Specpdl,
    Misc,
}

impl RootGroup {
    /// The complete roster, in `gc_pacing` order.
    #[doc(hidden)]
    pub const ALL: [Self; 7] = [
        Self::VmFrames,
        Self::EvalTemp,
        Self::Bc,
        Self::JitWindow,
        Self::Handlers,
        Self::Specpdl,
        Self::Misc,
    ];

    #[doc(hidden)]
    pub const fn name(self) -> &'static str {
        match self {
            Self::VmFrames => "vm_frames",
            Self::EvalTemp => "eval_temp",
            Self::Bc => "bc",
            Self::JitWindow => "jit_window",
            Self::Handlers => "handlers",
            Self::Specpdl => "specpdl",
            Self::Misc => "misc",
        }
    }
}

/// Where the owner engine's roots come from at an `nmjit` boundary
/// (INTERPRETER step (3) S3a): the one input the parallel-owner `nmjit` runner
/// takes from its engine. The serial VM's owner mode answers from its
/// `Context` (`owner_local.rs`).
pub(crate) trait NmjitRootSource {
    /// The engine's own roots, without native frames: what the owner
    /// publishes while it compiles outside `RunAccess` (`Mode::NativeStopped`).
    /// The compile reads no heap value (gcfix #19520 G2: plans and SSA
    /// snapshots are taken before the native extent). These roots do NOT
    /// hold the resolved callee: an engine publishes its call's designator
    /// (normally a symbol), and the bytecode object it resolved to is
    /// reachable only through the function cell, which Main may rebind during
    /// the extent. The runner therefore publishes through
    /// [`CarriedNmjitRoots`], which adds the callee and its arguments.
    fn engine_roots(&self, heap: HeapIdentity) -> Result<Vec<SharedRoot>, RendezvousError>;

    /// The engine's roots plus the `Value`s of every native frame on the
    /// chain from `last_anchor`, appended to `out`: the owner's publication at
    /// an `nmjit` safepoint.
    ///
    /// INVARIANT (gcfix #19520 G1): an implementation MUST record the native
    /// walk's live code ids (`NmjitCodeRegistry::record_live_code_ids`). That
    /// record is what pins the owner's running native code against the stop's
    /// `reclaim_with_grace` unmapping it under the owner's feet.
    ///
    /// # Safety
    /// `last_anchor`'s chain is live on this thread's stack, and every
    /// user-stack-map slot it names is live, for the whole call.
    unsafe fn publish_with_native(
        &self,
        heap: HeapIdentity,
        last_anchor: *const crate::emacs_core::jit::parallel::NativeFrameAnchor,
        registry: &crate::emacs_core::jit::parallel::NmjitCodeRegistry,
        out: &mut Vec<SharedRoot>,
    ) -> Result<(), RendezvousError>;
}

/// An engine's roots plus the values the parallel-owner `nmjit` runner holds
/// in Rust across its native extents: the resolved callee (the bytecode object
/// whose constants and code it compiles and runs) and the call's arguments.
/// The runner publishes through this for the whole call, the compile extent
/// and every native safepoint, so a stop that lands while Main rebinds the
/// callee's function cell and collects cannot sweep the code the owner is
/// about to run (the step (3) review's G1 compile-extent hole).
pub(crate) struct CarriedNmjitRoots<'a> {
    engine: &'a dyn NmjitRootSource,
    carried: &'a [Value],
}

impl<'a> CarriedNmjitRoots<'a> {
    pub(crate) fn new(engine: &'a dyn NmjitRootSource, carried: &'a [Value]) -> Self {
        Self { engine, carried }
    }

    fn push_carried(
        &self,
        heap: HeapIdentity,
        out: &mut Vec<SharedRoot>,
    ) -> Result<(), RendezvousError> {
        out.try_reserve(self.carried.len())
            .map_err(|_| RendezvousError::Capacity)?;
        // The runner holds every carried value in its frame until the call
        // returns, which outlives the publication.
        for value in self.carried {
            // SAFETY: `SharedRoot::in_heap_identity` requires a mutator of
            // `heap`, a live value whose traced objects belong to that heap,
            // and reachability until registration completes. The caller is
            // that mutator, and the runner holds `value` until the call
            // returns.
            out.push(unsafe { SharedRoot::in_heap_identity(heap, *value) });
        }
        Ok(())
    }
}

impl NmjitRootSource for CarriedNmjitRoots<'_> {
    fn engine_roots(&self, heap: HeapIdentity) -> Result<Vec<SharedRoot>, RendezvousError> {
        let mut out = self.engine.engine_roots(heap)?;
        self.push_carried(heap, &mut out)?;
        Ok(out)
    }

    unsafe fn publish_with_native(
        &self,
        heap: HeapIdentity,
        last_anchor: *const crate::emacs_core::jit::parallel::NativeFrameAnchor,
        registry: &crate::emacs_core::jit::parallel::NmjitCodeRegistry,
        out: &mut Vec<SharedRoot>,
    ) -> Result<(), RendezvousError> {
        // SAFETY: forwarded from this method's contract.
        unsafe {
            self.engine
                .publish_with_native(heap, last_anchor, registry, out)?;
        }
        self.push_carried(heap, out)
    }
}
