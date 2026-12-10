//! Stable shared storage, with one permanently confined Context owner.
//!
//! Storage extraction grants no scheduling or cross-thread access. Every owning
//! view carries its own cold allocation lease; hot borrowing reads only its
//! leading manager pointer. No mutable aggregate World reference reaches Lisp.

use super::*;
use crate::emacs_core::defvar_bool::ByteBooleanVars;
use crate::emacs_core::reader::ObarrayReadSymbolsExt;
use neovm_edit::buffer::buffer::{BufferSelection, BufferStorage, OwnedBufferStorageParts};
use neovm_value::cold_retained::{ColdRetained, ColdWorldLease};
use neovm_value::heap_types::LispString;
use neovm_value::symbol::CanonicalAccess;
use neovm_value::symbol::{
    CanonicalDispatchCells, ConcealOutcome, DebuggerDescriptor, FunctionEpoch, FunctionEpochBump,
    LispVariableLocality, MakeAliasError, NotPlain, OBARRAY_DISPATCH_CELLS_OFFSET,
    RevealedProjection, SetInternalAlist, SetInternalBind,
};
use std::any::Any;
use std::cell::{Cell, RefCell, UnsafeCell};
use std::fmt;
use std::marker::PhantomData;
use std::num::NonZeroUsize;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

mod era;
#[cfg(test)]
pub(crate) use era::ParallelHeapEraWorldCollectExt;
pub(crate) use era::ParallelHeapEraWorldExt;
pub use era::WorldEra;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use era::WorldProofEra;
#[cfg(test)]
pub(crate) use era::WorldProofEraExt;
#[cfg(test)]
pub(crate) use era::WorldProofEraFinishFailure;
pub(crate) use era::prepare_keeper_backing;
mod era_world_loan;
mod function_write_hooks;
mod green_owner;
mod heap_transfer_adapter;
pub(crate) mod load_turn;
pub(crate) use heap_transfer_adapter::{
    PreparedHeapTransferProductionEra, freeze_live_legacy_roots, prepare_reference_free_transfer,
    recover_transferred_source,
};
#[cfg(test)]
#[path = "world/tests/display_authority.rs"]
mod display_authority_tests;
#[cfg(test)]
#[path = "world/tests/heap_transfer.rs"]
mod heap_transfer_tests;
/// Production safepoint polls. Dormant until the E4 engine slice calls them.
pub(crate) mod poll;
/// #7712 gate surface. cfg(test) only, beside the symbol fixture. Not on the
/// test-support re-export, so another crate's tests cannot call it.
#[cfg(test)]
#[path = "world/tests/serial_gate.rs"]
pub(crate) mod serial_gate;
/// Product retarget of the E2 thread doubles onto the #7712 names.
#[cfg(test)]
#[path = "world/tests/serial_gate_retarget.rs"]
mod serial_gate_retarget;
/// Second-thread product cases. The ticket stays on the keeper.
#[cfg(test)]
#[path = "world/tests/serial_gate_threads.rs"]
mod serial_gate_threads;
mod slot;
mod source_entry;
// Crate-visible so the public test-support re-export in eval/mod.rs can name
// the driver class directly. This stays crate-internal; the struct itself is
// public only in the test-support cfg arm.
pub(crate) mod sole_owner;
#[allow(unused_imports)]
pub use green_owner::Baton;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use green_owner::OwnedProofProjection;
#[cfg(test)]
pub(crate) use green_owner::TestBatonWorldHandle;
#[allow(unused_imports)]
pub(crate) use green_owner::{EraTurnRight, EraWorldHandle, TurnRight};
#[allow(unused_imports)]
pub(crate) use green_owner::{
    FrozenLegacyRoots, OwnedParallelError, OwnedParallelProjection, SerialRecovery,
};
pub(crate) use slot::WorldSlot;
pub(crate) use sole_owner::{
    PublishedSoleOwnerDriver, SoleOwnerDriver, SoleOwnerRegistration, SoleOwnerVm,
};

/// Allocations only: no view or lease points back into this owner.
struct World {
    sole_context: sole_owner::SoleContextConstruction,
    owned_roots: Box<UnsafeCell<crate::emacs_core::owned_roots::OwnedRootRegistry>>,
    /// The heap's single provenance root (see
    /// [`neovm_value::tagged::gc::AliasableBox`]): the owning accessors, the
    /// `Context`'s heap view and the TLS slot all derive from this pointer.
    tagged_heap: neovm_value::tagged::gc::AliasableBox<neovm_value::tagged::gc::TaggedHeap>,
    /// World-owned ITU cons-write watch tables, per-prototype `Pending` words,
    /// and sink state (AM2 §8 / H2 / C4). Declared strictly AFTER `tagged_heap`
    /// so `World::drop` drops `tagged_heap` before `itu_write_state` and every
    /// bound sink callback pointer stays valid for the full heap lifetime.
    itu_write_state: Box<super::itu::WorldItuWriteState>,
    obarray: Box<UnsafeCell<Obarray>>,
    features: Box<UnsafeCell<Vec<SymId>>>,
    watchers: Box<UnsafeCell<VariableWatcherList>>,
    active_variable_watchers: Box<UnsafeCell<HashSet<SymId>>>,
    autoloads: Box<UnsafeCell<AutoloadManager>>,
    treesit: Box<UnsafeCell<neovm_text::emacs_core::treesit::TreeSitterManager>>,
    frames: Box<UnsafeCell<FrameManager>>,
    coding_systems: Box<UnsafeCell<CodingSystemManager>>,
    macro_perf_stats: Box<UnsafeCell<MacroPerfStats>>,
    buffers: Box<UnsafeCell<BufferStorage>>,
    /// GNU-global state every owner shares (round 3w).
    global: Box<UnsafeCell<super::global_state::GlobalState>>,
    /// Every owner's slab of dynamic bindings (Phase 0 step 2), for
    /// allocation and the collector's root phase.
    owner_slabs: std::cell::RefCell<super::owner_bindings::OwnerSlabRegistry>,
    /// Owner-local variable slot assignments (Phase 0 step 2): the
    /// descriptors admission and later materialization issue. Its stable
    /// address (inside the shared World allocation) is what a projection
    /// scope names (`symbol::ProjectionScope`).
    thread_projections: std::cell::RefCell<neovm_value::forward::ThreadProjectionTable>,
    /// How this World runs Lisp threads, fixed at construction.
    threading: Cell<super::admission::ThreadingMode>,
    /// The Green runtime (round 3d), once started.
    green: std::cell::RefCell<Option<Box<super::green::GreenRuntime>>>,
    /// The OS thread holding the World's Baton, in a Green World
    /// (`green_owner`'s safety argument; checked in debug builds).
    baton_holder: Cell<Option<std::thread::ThreadId>>,
    /// The cut-4 flip's one activation authority. Minted with the World
    /// allocation, taken once by the main owner's hosted activation, and kept
    /// off every builtin path by its visibility.
    activation_authority: Cell<Option<super::activation::ActivationAuthority>>,
    /// Set once by the main owner's hosted cold activation. A worker owner
    /// reads it to choose the routed host arm for a host-affine primitive:
    /// without it an unhosted Green session must keep the serial TLS-cache
    /// path. Written and read under the Baton; never cleared (there is no
    /// host detach, and a rolled-back session is still hosted).
    hosted_session: Cell<bool>,
    /// Monotonic session-lifetime flag set once when Main commits its first
    /// live parallel keeper era and withdraws legacy serial JIT
    /// (`live_admission.rs`). Never reset to `false` on `green_teardown()`
    /// because `DetachedSourceCache`/`DetachedSourceBackend`/`SourceCompilerClosed`
    /// permanently retain their `ManuallyDrop` payloads for the session. Read
    /// live by every bytecode call/dispatch/OSR seam and fail-closed
    /// `jit/cache.rs` guard across Main, Baton workers, and admitted parallel
    /// owners.
    legacy_jit_withdrawn: AtomicBool,
    /// Fast-path flag for `BetweenCommands` (`false` while `Inactive`/`Refused`;
    /// `true` while `PendingUpgrade`/`Active`). One predicted-not-taken byte
    /// load on default and `make-thread`-only sessions (E7-P.2 §0 Q3).
    parallel_activation_fast: Cell<bool>,
    /// Lock-free mirror of `ParallelActivationState::tag()` (`AtomicU8` is
    /// `Send + Sync`, zero auto-trait impact, eliminates mutex locking on the
    /// active Q-A fast path; E7-P.2 MEDIUM #7).
    parallel_activation_tag: std::sync::atomic::AtomicU8,
    /// Active outermost interactive `CommandLoopBaseline` witness installed by
    /// `run_exit_wrapped_command_loop` (E7-P D1). Stored behind `Mutex` rather
    /// than `Cell` so cold World slots do not perturb `Context`/`ParallelHeapEra`
    /// auto-trait bounds (`p1rv_contracts`, `thread_safety_contracts`).
    command_loop_baseline: std::sync::Mutex<
        Option<super::parallel_entry::between_commands::CommandLoopBaselineRecord>,
    >,
    /// Explicit E7-P.2 `BetweenCommands` activation state machine (E7-P §1.3).
    /// Gated on the hot path by `parallel_activation_fast: Cell<bool>` so the
    /// default / no-opt-in path never touches this lock.
    parallel_activation:
        std::sync::Mutex<super::parallel_entry::between_commands::ParallelActivationState>,
    /// The one display authority (C4b-redisplay R2 + Step 11 P3). Every
    /// installed display authority implements [`DisplayAuthority`] so it
    /// must release retained `CollectionReads` observation certificates before
    /// an era heap transfer or teardown. Non-Send by construction: installed
    /// once, and obtained only as an owned `Rc` clone under the Baton, so no
    /// World borrow spans a redisplay callback or a park.
    display_authority: RefCell<Option<Rc<dyn DisplayAuthority>>>,
    /// The frontend's display seams (C4b-redisplay R3): one registration per
    /// World, reached by every owner through a zero-capture forwarder in its
    /// `Context` field. A seam is lent out for the length of one call, so no
    /// borrow of this cell spans a frontend callback or a park.
    frontend_seams: RefCell<super::frontend_seams::FrontendSeams>,
    /// The host input connection (input routing, CUT4C §1.7): the one
    /// representation. Main publishes it when the host attaches and every
    /// owner reads it through `Context::host_input_receiver`, so an owner
    /// that existed before the attach (a daemon's startup worker) reads it
    /// too. Events land in the World's one keyboard queue (`command_loop`
    /// is a World slot), so whichever owner reads first takes a key, as with
    /// GNU's single kbd_buffer. A `Mutex`, not a `RefCell`: a parallel
    /// owner's wait reads it without the Baton.
    host_input: std::sync::Mutex<super::host_input::HostInputReceiver>,
    /// Lock-free mirror of whether `host_input` holds a `Some(Receiver)`.
    /// Updated under `host_input`'s mutex in `publish_host_input` /
    /// `retract_host_input` so batch hot paths (`swallow_events`, `redisplay`)
    /// avoid locking the mutex when no host input channel is attached.
    host_input_attached: AtomicBool,
    /// The World's shared cross-thread quit request (GNU single-representation
    /// `Vquit_flag` bridge): main, every Green worker, and every input producer
    /// share this one cell so whichever Lisp thread polls `maybe_quit` or
    /// `read_char` first consumes a physical quit char exactly once.
    quit_requested: neovm_value::quit::QuitRequest,
    /// `frame-alpha-lower-limit` as the display reads it (`f32::to_bits`).
    /// GNU reads `Vframe_alpha_lower_limit` inside `x_set_frame_alpha`
    /// (xterm.c:6954) on every alpha set and focus (un)highlight; here the
    /// highlight runs on the render thread, which cannot read Lisp, so every
    /// owner's store of the variable writes this cell and the renderer
    /// reads it when it applies alpha. No host call, no parking.
    frame_alpha_lower_limit: std::sync::Arc<std::sync::atomic::AtomicU32>,
    /// The owner-read classification of this World's variables (PVM step
    /// 5a), published at a stop and read by every parallel owner. A `Mutex`,
    /// not a `RefCell`: a detached owner refreshes its copy without the
    /// Baton.
    plain_admission: super::parallel_exec::plain_reads::PlainAdmissionSlot,
}

impl Drop for World {
    fn drop(&mut self) {
        // Frontend seams go first, while the heap fields still live (fields
        // drop in declaration order after this body; this one is last).
        drop(self.frontend_seams.take());
        self.finish_green_registry();
        // The obarray's projection scope names this World's table; it goes
        // with the World, on the World's own thread.
        let generation = self.obarray.get_mut().generation();
        neovm_value::symbol::leave_projection_scope(generation);
        // Purge any remaining SQLite handles owned by this World now that every
        // Context (Main, Baton workers, parallel owners) and keeper lease has
        // dropped.
        super::lifecycle::retire_sqlite_world(self.tagged_heap.heap_identity());
    }
}

impl fmt::Debug for World {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("World")
            .field("storage", &"sealed manager allocations")
            .finish_non_exhaustive()
    }
}
static_assertions::assert_not_impl_any!(World: Send, Sync);

/// The World is an opaque cold allocation below this point (stage-3 W
/// ruling): edit's `BufferBacking` retains it only through
/// [`ColdWorldLease`], which grants no reach back.
impl ColdRetained for World {}

/// Allocation lifetime, never mutator authority or Lisp-object reachability.
/// Duplication and destruction occur only at cold ownership boundaries.
pub(crate) struct WorldLease(Arc<World>);
static_assertions::assert_not_impl_any!(WorldLease: Send, Sync, Clone);
static_assertions::assert_eq_size!(WorldLease, Arc<World>);

/// C4b-redisplay R2 display-authority outcomes. `AlreadyInstalled` is the
/// install invariant; `Missing`/`TypeMismatch` are the frontend accessor's
/// typed internal errors (never a silent skip).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayAuthorityError {
    Missing,
    AlreadyInstalled,
    TypeMismatch,
}

/// Why a [`DisplayAuthority`] could not release its retained `CollectionReads`
/// observation certificates at an era-transition boundary (`Step 11 P3 M2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayAuthorityCertificateReleaseError {
    /// The primary layout engine is actively borrowed or inside a pass (`EngineSlot::InPass`).
    EngineBusy,
    /// The reentrant window-layout query engine is actively borrowed.
    ReentrantQueryEngineBusy,
}

/// Typed World-owned frontend display authority (C4b-redisplay R2 + Step 11 P3).
///
/// Every installed display authority must implement
/// [`Self::release_observation_certificates`] so no hook-less install path can
/// silently leave `CollectionReads` certificates leased across an era transfer
/// or teardown.
pub trait DisplayAuthority: Any {
    /// Drop all memoized `CollectionReads` observation certificates held by
    /// this authority without discarding pre-warmed font/query engines.
    fn release_observation_certificates(
        &self,
    ) -> Result<(), DisplayAuthorityCertificateReleaseError>;
}

impl WorldLease {
    /// World-owned ITU cons-write invalidation state (watch tables, `Pending`
    /// words, and sink counters). Shared provenance only.
    #[inline(always)]
    pub(in crate::emacs_core::eval) fn itu_write_state(&self) -> &super::itu::WorldItuWriteState {
        &self.0.itu_write_state
    }

    /// Take the session's one activation authority. The first call returns
    /// `Some`; every later call returns `None`. Visibility stops at
    /// `emacs_core::eval`, so a builtin module cannot name this accessor.
    pub(in crate::emacs_core::eval) fn take_activation_authority(
        &self,
    ) -> Option<super::activation::ActivationAuthority> {
        self.0.activation_authority.take()
    }

    /// Mark this World's hosted Green session. Only the main owner's cold
    /// activation writes it, before it takes the authority; a re-attach after
    /// the authority is consumed still marks the session hosted.
    pub(in crate::emacs_core::eval) fn mark_hosted_session(&self) {
        self.0.hosted_session.set(true);
    }

    /// Whether the main owner's cold activation marked this World hosted.
    pub(in crate::emacs_core::eval) fn hosted_session(&self) -> bool {
        self.0.hosted_session.get()
    }
    /// Permanently mark Main's legacy serial JIT withdrawn for the remainder
    /// of this World's session (monotonic `false -> true`, never cleared on
    /// era teardown; matches [`Self::mark_hosted_session`]).
    #[cold]
    pub(in crate::emacs_core::eval) fn mark_legacy_jit_withdrawn(&self) {
        self.0.legacy_jit_withdrawn.store(true, Ordering::Release);
    }

    /// Whether Main's legacy serial JIT has been withdrawn for this World.
    #[inline(always)]
    pub(in crate::emacs_core::eval) fn legacy_jit_withdrawn(&self) -> bool {
        self.0.legacy_jit_withdrawn.load(Ordering::Acquire)
    }

    #[inline(always)]
    pub(in crate::emacs_core::eval) fn parallel_activation_fast(&self) -> bool {
        self.0.parallel_activation_fast.get()
    }

    #[inline]
    pub(in crate::emacs_core::eval) fn set_parallel_activation_fast(&self, active: bool) {
        self.0.parallel_activation_fast.set(active);
    }

    #[inline(always)]
    pub(in crate::emacs_core::eval) fn parallel_activation_tag_raw(&self) -> u8 {
        self.0
            .parallel_activation_tag
            .load(std::sync::atomic::Ordering::Acquire)
    }

    #[inline]
    pub(in crate::emacs_core::eval) fn set_parallel_activation_tag_raw(&self, tag: u8) {
        self.0
            .parallel_activation_tag
            .store(tag, std::sync::atomic::Ordering::Release);
    }

    #[inline]
    pub(in crate::emacs_core::eval) fn command_loop_baseline(
        &self,
    ) -> Option<super::parallel_entry::between_commands::CommandLoopBaselineRecord> {
        *self
            .0
            .command_loop_baseline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    #[inline]
    pub(in crate::emacs_core::eval) fn set_command_loop_baseline(
        &self,
        baseline: Option<super::parallel_entry::between_commands::CommandLoopBaselineRecord>,
    ) {
        *self
            .0
            .command_loop_baseline
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = baseline;
    }

    #[inline]
    pub(in crate::emacs_core::eval) fn lock_parallel_activation(
        &self,
    ) -> std::sync::MutexGuard<'_, super::parallel_entry::between_commands::ParallelActivationState>
    {
        self.0
            .parallel_activation
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Install the one typed display authority. A second install is an
    /// invariant violation, not a replacement: the stored concrete type is
    /// fixed by the single typed install site in the frontend.
    pub(in crate::emacs_core::eval) fn install_display_authority(
        &self,
        authority: Rc<dyn DisplayAuthority>,
    ) -> Result<(), DisplayAuthorityError> {
        let mut slot = self.0.display_authority.borrow_mut();
        if slot.is_some() {
            return Err(DisplayAuthorityError::AlreadyInstalled);
        }
        *slot = Some(authority);
        Ok(())
    }

    /// Clone the installed authority as `Rc<dyn Any>` for the frontend's single
    /// typed downcast site. The `RefCell` borrow ends inside this accessor;
    /// the caller holds only the returned owned handle.
    pub(in crate::emacs_core::eval) fn display_authority(&self) -> Option<Rc<dyn Any>> {
        self.0
            .display_authority
            .borrow()
            .as_ref()
            .map(|authority| Rc::clone(authority) as Rc<dyn Any>)
    }

    /// Release all retained `CollectionReads` observation certificates held by
    /// the installed display authority, if any. The `RefCell` borrow ends
    /// before invoking the authority method.
    pub(in crate::emacs_core::eval) fn release_display_authority_observation_certificates(
        &self,
    ) -> Result<(), DisplayAuthorityCertificateReleaseError> {
        let authority = self.0.display_authority.borrow().as_ref().map(Rc::clone);
        match authority {
            Some(authority) => authority.release_observation_certificates(),
            None => Ok(()),
        }
    }

    /// The World's frontend seam registry (R3). Callers borrow it only inside
    /// the take/restore helpers in `frontend_seams`, never across a call.
    pub(in crate::emacs_core::eval) fn frontend_seams(
        &self,
    ) -> &RefCell<super::frontend_seams::FrontendSeams> {
        // Same debug invariant as the display authority: an owner reaches
        // the seams only while it holds the World (the Baton, or the serial
        // World under a parallel owner's ticket).
        debug_assert!(self.world_held_here());
        &self.0.frontend_seams
    }

    /// The World's published owner-read table slot (PVM step 5a).
    #[inline(always)]
    pub(in crate::emacs_core::eval) fn plain_admission(
        &self,
    ) -> &super::parallel_exec::plain_reads::PlainAdmissionSlot {
        &self.0.plain_admission
    }

    /// The `frame-alpha-lower-limit` cell the display reads (S3b.1).
    pub(in crate::emacs_core::eval) fn frame_alpha_lower_limit(
        &self,
    ) -> &std::sync::Arc<std::sync::atomic::AtomicU32> {
        &self.0.frame_alpha_lower_limit
    }

    /// The World's host input receiver (input routing). Locked only inside
    /// the accessors in `host_input`, never across a call.
    pub(in crate::emacs_core::eval) fn host_input(
        &self,
    ) -> std::sync::MutexGuard<'_, super::host_input::HostInputReceiver> {
        self.0
            .host_input
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[inline(always)]
    pub(in crate::emacs_core::eval) fn has_host_input_fast(&self) -> bool {
        self.0.host_input_attached.load(Ordering::Acquire)
    }

    #[inline(always)]
    pub(in crate::emacs_core::eval) fn set_host_input_attached(&self, attached: bool) {
        self.0
            .host_input_attached
            .store(attached, Ordering::Release);
    }

    /// The World's single shared cross-thread quit request.
    pub(in crate::emacs_core::eval) fn quit_requested(&self) -> &neovm_value::quit::QuitRequest {
        &self.0.quit_requested
    }
}

impl ReadyWorld {
    pub(in crate::emacs_core::eval) fn quit_requested(&self) -> &neovm_value::quit::QuitRequest {
        self.obarray.lease.quit_requested()
    }
}

impl WorldLease {
    /// `Some(true/false)` in a Green World (the Baton holder must be the
    /// current OS thread); `None` in the single-owner Sim world, where no
    /// second owner exists to compare against.
    pub(in crate::emacs_core::eval) fn baton_held_here(&self) -> Option<bool> {
        self.0
            .baton_holder
            .get()
            .map(|holder| holder == std::thread::current().id())
    }

    /// Whether this OS thread may touch the World's Baton-guarded slots (the
    /// display authority, the frontend seams): it holds the Baton (a Green
    /// owner), the World is a single-owner Sim World, or it is a parallel
    /// owner holding the serial World under a ticket. A ticket lends the
    /// World exclusively, like the Baton, but does not move `baton_holder`
    /// (that names the era's escrowing holder until the lend returns,
    /// `KeeperHolderRestore`); the attach records the holder in the Green
    /// runtime's `CarriedHolder::Held` instead (`unstow_serial_world_state`).
    pub(in crate::emacs_core::eval) fn world_held_here(&self) -> bool {
        self.baton_held_here() != Some(false) || self.serial_world_held_here()
    }

    fn serial_world_held_here(&self) -> bool {
        // A runtime mid-mutation is never a ticket holder's state.
        let Ok(green) = self.0.green.try_borrow() else {
            return false;
        };
        green.as_ref().is_some_and(|runtime| {
            matches!(
                runtime.carried_holder.get(),
                super::green::CarriedHolder::Held { thread, .. }
                    if thread == std::thread::current().id()
            )
        })
    }
}

impl Context {
    /// Eval-private access to this Context's `WorldLease` for cold World-level
    /// coordination slots (`BetweenCommands` activation & baseline witness).
    #[inline(always)]
    pub(in crate::emacs_core::eval) fn world_lease(&self) -> &WorldLease {
        &self.obarray.lease
    }
}

#[cfg(test)]
mod activation_slot {
    use super::activation::ActivationAuthority;

    /// The activation slot is one byte: the authority is a ZST and `Option`
    /// carries only the discriminant. Context layout is unaffected because
    /// the slot lives inside the World allocation, not in Context.
    #[test]
    fn activation_authority_slot_is_one_byte() {
        assert_eq!(std::mem::size_of::<ActivationAuthority>(), 0);
        assert_eq!(std::mem::size_of::<Option<ActivationAuthority>>(), 1);
        assert!(std::mem::size_of::<super::World>() > 0);
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Context {
    /// Observe allocation lifetime without extending it or exposing World data.
    /// Widening-hub read view (#1871): the re-homed tests hold the probe and
    /// ask whether the World is still alive; the World and lease stay private.
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn world_lifetime_probe_for_test(&self) -> impl Fn() -> bool + use<> {
        let world = Arc::downgrade(&self.obarray.lease.0);
        move || world.upgrade().is_some()
    }
}

impl fmt::Debug for WorldLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorldLease")
            .field("owners", &Arc::strong_count(&self.0))
            .finish()
    }
}

impl WorldLease {
    #[cold]
    pub(crate) fn duplicate_for_view(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    /// Erase the concrete World, yielding the cold token edit stores. An
    /// unsizing coercion of the SAME `Arc`, so the strong count is shared
    /// unchanged: `into_exclusive` still reports [`OutstandingWorldViews`]
    /// while any World-backed or detached-clone buffer view is alive.
    #[cold]
    #[doc(hidden)]
    pub fn erase(self) -> ColdWorldLease {
        ColdWorldLease::from_erased(self.0)
    }

    #[cold]
    pub(crate) fn into_exclusive(self) -> Result<ExclusiveWorldFinish, OutstandingWorldViews> {
        match Arc::try_unwrap(self.0) {
            Ok(world) => Ok(ExclusiveWorldFinish(world)),
            Err(world) => {
                // try_unwrap failed, so at least one other owning view exists.
                // Confinement forbids concurrent retirement; the fallback is
                // defensive metadata, never an access or reclamation permit.
                let count = NonZeroUsize::new(Arc::strong_count(&world).saturating_sub(1))
                    .unwrap_or(NonZeroUsize::MIN);
                Err(OutstandingWorldViews(count))
            }
        }
    }
}

/// A unique manager view. Moving the view also moves allocation lifetime.
#[repr(C)]
#[doc(hidden)]
pub struct WorldView<T> {
    ptr: NonNull<T>,
    lease: WorldLease,
}
static_assertions::assert_not_impl_any!(WorldView<Obarray>: Send, Sync, Copy, Clone);
const _: () = assert!(std::mem::offset_of!(WorldView<Obarray>, ptr) == 0);

impl<T> fmt::Debug for WorldView<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorldView")
            .field("address", &self.ptr)
            .finish_non_exhaustive()
    }
}
impl<T> Deref for WorldView<T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        // SAFETY: the closed constructor creates exactly one mutable view of
        // this cell. Its strong lease retains allocation lifetime; this shared
        // borrow excludes a mutable borrow through the same owning view.
        unsafe { self.ptr.as_ref() }
    }
}
impl<T> DerefMut for WorldView<T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: this unique view is exclusively borrowed. World exposes no
        // independent manager accessor and no safe second-view constructor.
        unsafe { self.ptr.as_mut() }
    }
}

impl<T> WorldView<T> {
    /// Provenance root for a pointer held across later borrows of this view.
    ///
    /// A pointer taken from `&mut *view` is a child tag. The next reborrow of
    /// the view invalidates it. [`Self::heap_root`] is this root for the heap.
    #[inline(always)]
    pub(crate) fn provenance_root(&self) -> NonNull<T> {
        self.ptr
    }
}
impl WorldView<neovm_value::tagged::gc::TaggedHeap> {
    /// The heap's provenance root.
    ///
    /// Raw-pointer users that keep a heap pointer across other heap accesses
    /// must start here, not at a `&mut *view` reborrow: a reference-derived
    /// pointer is a child tag that the next sibling reborrow freezes or pops
    /// (Tree/Stacked Borrows respectively).
    pub(crate) fn heap_root(&self) -> NonNull<neovm_value::tagged::gc::TaggedHeap> {
        self.ptr
    }

    /// Install this view's heap in the calling thread's allocation slot.
    ///
    /// The slot is set from the view's provenance root, which is the same
    /// root every access through the view derives from, so later `&mut`
    /// reborrows through the view cannot invalidate the installed pointer.
    pub(crate) fn install_tagged_heap(&mut self) {
        // SAFETY: `self.ptr` is the World's AliasableBox provenance root.
        // It lives as long as this view. `&mut self` is what makes a live
        // heap reference fail to compile across the install. Refuses with a
        // cold release panic if a different live heap is already installed.
        unsafe { neovm_value::tagged::gc::install_tagged_heap_root_refusing_foreign(self.ptr) };
    }
}

impl<T> AsRef<T> for WorldView<T> {
    #[inline(always)]
    fn as_ref(&self) -> &T {
        self
    }
}
impl<T> AsMut<T> for WorldView<T> {
    #[inline(always)]
    fn as_mut(&mut self) -> &mut T {
        self
    }
}

impl<'a, T> IntoIterator for &'a WorldView<T>
where
    &'a T: IntoIterator,
{
    type Item = <&'a T as IntoIterator>::Item;
    type IntoIter = <&'a T as IntoIterator>::IntoIter;
    #[inline(always)]
    fn into_iter(self) -> Self::IntoIter {
        self.deref().into_iter()
    }
}

/// Shared-only root bookkeeping; its existing RefCell owns short write phases.
#[repr(C)]
pub(crate) struct OwnedRootRegistryView {
    ptr: NonNull<crate::emacs_core::owned_roots::OwnedRootRegistry>,
    lease: WorldLease,
}
static_assertions::assert_not_impl_any!(OwnedRootRegistryView: Send, Sync, Copy, Clone);
const _: () = assert!(std::mem::offset_of!(OwnedRootRegistryView, ptr) == 0);
impl fmt::Debug for OwnedRootRegistryView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnedRootRegistryView")
            .field("address", &self.ptr)
            .finish_non_exhaustive()
    }
}
impl Deref for OwnedRootRegistryView {
    type Target = crate::emacs_core::owned_roots::OwnedRootRegistry;
    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        // SAFETY: the lease retains this registry; no mutable registry view is
        // exposed. Its own RefCell protects the existing bookkeeping phase.
        unsafe { self.ptr.as_ref() }
    }
}

/// Owner-private admission words, never an independent World observer.
///
/// The epoch and stable debugger descriptor are copied only after a canonical
/// writer's manager loan has ended. The Boolean behind the descriptor remains
/// live: a collector or callback may change it before the next admission.
#[repr(C)]
#[derive(Debug)]
struct AdmissionHeader {
    epoch: Cell<FunctionEpoch>,
    debugger: Cell<DebuggerDescriptor>,
    thread_confined: PhantomData<*const ()>,
}
static_assertions::assert_not_impl_any!(AdmissionHeader: Send, Sync, Clone, Copy);
static_assertions::assert_impl_all!(AdmissionHeader: fmt::Debug);
static_assertions::assert_eq_size!(Cell<FunctionEpoch>, u64);
static_assertions::assert_eq_size!(Cell<DebuggerDescriptor>, usize);
const _: () = {
    assert!(std::mem::offset_of!(AdmissionHeader, epoch) == 0);
    assert!(std::mem::offset_of!(AdmissionHeader, debugger) == std::mem::size_of::<u64>());
    assert!(
        std::mem::size_of::<AdmissionHeader>()
            == (std::mem::size_of::<u64>() + std::mem::size_of::<usize>())
                .next_multiple_of(std::mem::align_of::<AdmissionHeader>())
    );
};

impl AdmissionHeader {
    #[inline(always)]
    #[doc(hidden)]
    pub fn new(canonical: &CanonicalDispatchCells) -> Self {
        Self {
            epoch: Cell::new(canonical.admission_epoch()),
            debugger: Cell::new(canonical.admission_debugger()),
            thread_confined: PhantomData,
        }
    }

    /// The ONE retirement hook. It never resolves, allocates, asserts, calls
    /// Lisp, increments a clock, takes a lock, or waits for marker completion.
    ///
    /// An owner's own debugger cell stays: it names the owner's binding of
    /// `debug-on-next-call`, which no canonical write changes, and only the
    /// owner's unbind gives the canonical descriptor back
    /// ([`ObarrayView::point_debugger`]).
    #[inline(always)]
    pub(crate) fn retire_current_admission(&self, canonical: &CanonicalDispatchCells) {
        self.epoch.set(canonical.admission_epoch());
        if !self.debugger.get().is_owner() {
            self.debugger.set(canonical.admission_debugger());
        }
    }

    /// The retirement of a function-cell write: only the function clock
    /// moves. Such a write never changes the canonical debugger descriptor
    /// (resolution and installation do, in full-dispatch phases), so the
    /// header's debugger -- canonical, or this owner's own cell -- stays.
    #[inline(always)]
    pub(crate) fn retire_function_epoch(&self, canonical: &CanonicalDispatchCells) {
        self.epoch.set(canonical.admission_epoch());
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn function_epoch(&self) -> u64 {
        self.epoch.get().into()
    }

    #[inline(always)]
    pub(crate) fn debug_on_next_call_armed_fast(&self) -> bool {
        self.debugger.get().armed()
    }
}

/// Manager, canonical provenance, owner-private header and allocation lease
/// move together. No independently extracted header or mutable manager exists.
#[repr(C)]
#[doc(hidden)]
pub struct ObarrayView {
    ptr: NonNull<Obarray>,
    dispatch: NonNull<CanonicalDispatchCells>,
    admission: AdmissionHeader,
    lease: WorldLease,
}
static_assertions::assert_not_impl_any!(ObarrayView: Send, Sync, Copy, Clone);
static_assertions::assert_impl_all!(ObarrayView: fmt::Debug);
const _: () = {
    assert!(std::mem::offset_of!(ObarrayView, ptr) == 0);
    assert!(std::mem::offset_of!(ObarrayView, dispatch) == std::mem::size_of::<usize>());
    assert!(std::mem::offset_of!(ObarrayView, admission) == 2 * std::mem::size_of::<usize>());
};
impl ObarrayView {
    /// Disjoint read-only access to this World's ITU cons-write invalidation
    /// state without borrowing `Context.itu` or `Context.tagged_heap`.
    #[inline(always)]
    pub(in crate::emacs_core::eval) fn itu_write_state(&self) -> &super::itu::WorldItuWriteState {
        self.lease.itu_write_state()
    }

    /// This World's published owner-read table slot (PVM step 5a).
    #[inline(always)]
    pub(in crate::emacs_core::eval) fn plain_admission(
        &self,
    ) -> &super::parallel_exec::plain_reads::PlainAdmissionSlot {
        self.lease.plain_admission()
    }

    /// Read-only raw pointer to the canonical atomic `function_epoch` word for
    /// non-TLS `WorldBases`, derived directly from `World`'s pinned
    /// `Box<UnsafeCell<Obarray>>` projection (`self.dispatch`) without forming
    /// an `&Obarray` shared reference (`F6`).
    ///
    /// Valid while this `World` stays alive (`self.lease`). Rust-side readers
    /// must access it via `AtomicU64::from_ptr` (`Acquire`), never a plain or
    /// volatile non-atomic read.
    #[inline(always)]
    pub(crate) fn function_epoch_word_ptr(&self) -> *const u64 {
        // SAFETY: `self.dispatch` was projected from `World`'s pinned
        // `UnsafeCell<Obarray>` root via `OBARRAY_DISPATCH_CELLS_OFFSET` and
        // remains alive and unmoved for the lifetime of `self.lease`.
        unsafe { CanonicalDispatchCells::function_epoch_word_ptr_from_raw(self.dispatch.as_ptr()) }
    }
    /// The canonical function clock (`Acquire`), not this owner's admission
    /// header: a function-cell write by ANY holder (another owner under its
    /// ticket, or Main) stores the cell, then moves this word with `Release`
    /// (`Obarray::note_function_redefined`), and such a write can land while
    /// this owner runs between its tickets. A reader that loads it BEFORE
    /// resolving and records THAT value with what it resolved can therefore
    /// never record an older cell under a newer clock. The header copy is
    /// refreshed only when the owner resumes from a ticket, so it lags every
    /// redefinition made while the owner runs detached.
    #[inline(always)]
    pub(crate) fn canonical_function_epoch(&self) -> u64 {
        // SAFETY: `function_epoch_word_ptr` names the live, aligned atomic
        // word for this view's lease (see there); it is read atomically.
        unsafe { std::sync::atomic::AtomicU64::from_ptr(self.function_epoch_word_ptr().cast_mut()) }
            .load(Ordering::Acquire)
    }

    /// Provenance root of this World's `Obarray` allocation (for read-only
    /// cold-path lookups in the live quit-poll hook, #18052 r9 Item 1).
    #[inline(always)]
    pub(crate) fn provenance_root(&self) -> NonNull<Obarray> {
        self.ptr
    }
}

impl fmt::Debug for ObarrayView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ObarrayView")
            .field("manager", &self.ptr)
            .field("canonical", &self.dispatch)
            .field("admission", &self.admission)
            .finish_non_exhaustive()
    }
}
/// TEST-SUPPORT-VIS row: moved tests mutate the owning manager through the
/// view (the same sole-owner assumption ObarrayWriteAccess's closed
/// operations already make). Absent from every product build.
#[cfg(any(test, feature = "test-support"))]
impl std::ops::DerefMut for ObarrayView {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Obarray {
        // SAFETY: the exclusive borrow of this view covers the manager phase;
        // no manager reference escapes the borrow.
        unsafe { self.ptr.as_mut() }
    }
}

impl Deref for ObarrayView {
    type Target = Obarray;
    #[inline(always)]
    fn deref(&self) -> &Obarray {
        // SAFETY: this sole owning view retains the stable manager allocation.
        // Shared readers exclude its closed mutation phases. Canonical lazy
        // resolution requires a mutable manager and cannot bypass retirement.
        unsafe { self.ptr.as_ref() }
    }
}

/// A read-complete descriptor publication on exactly its current owner.
///
/// Discovery finishes before construction, so a panic during discovery cannot
/// leave a canonical write or retirement obligation. The private receiver loan
/// excludes owner replacement, another writer or a callback before consuming
/// publication. This capability never transports a cached Boolean.
#[must_use]
struct PreparedDebuggerPublication<'owner> {
    owner: &'owner mut ObarrayView,
    resolved: Option<&'static neovm_value::forward::LispBoolFwd>,
}
static_assertions::assert_not_impl_any!(PreparedDebuggerPublication<'static>: Send, Sync, Copy, Clone);
impl fmt::Debug for PreparedDebuggerPublication<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedDebuggerPublication")
            .field("owner", &std::ptr::from_ref(self.owner))
            .field("descriptor", &self.resolved.map(std::ptr::from_ref))
            .finish()
    }
}
impl PreparedDebuggerPublication<'_> {
    /// Only the no-fail pointer installation is inside the ONE retirement
    /// phase. There is no lookup, allocation, assertion or callback here.
    #[inline(always)]
    #[doc(hidden)]
    pub fn publish(self) -> Option<&'static neovm_value::forward::LispBoolFwd> {
        let Self { owner, resolved } = self;
        owner.with_dispatch_write(|manager| manager.publish_debug_on_next_call_descriptor(resolved))
    }
}

/// A private phase-local retirement obligation. The destination is derived
/// from the CURRENT receiver, never retained by canonical World storage.
#[must_use]
struct AdmissionRetirement<'phase> {
    source: NonNull<CanonicalDispatchCells>,
    destination: NonNull<AdmissionHeader>,
    scope: RetirementScope,
    owner: PhantomData<&'phase mut ObarrayView>,
}

/// What a canonical-changing phase can have changed, so what its
/// retirement republishes. Fixed per call site, so it folds away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RetirementScope {
    /// Anything: the function clock and the debugger descriptor.
    Dispatch,
    /// A function cell: the function clock alone.
    FunctionCell,
}
static_assertions::assert_not_impl_any!(AdmissionRetirement<'static>: Send, Sync, Clone, Copy);
impl fmt::Debug for AdmissionRetirement<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdmissionRetirement")
            .field("source", &self.source)
            .field("destination", &self.destination)
            .field("scope", &self.scope)
            .finish()
    }
}
impl<'phase> AdmissionRetirement<'phase> {
    #[inline(always)]
    #[doc(hidden)]
    pub fn new(view: &'phase mut ObarrayView, scope: RetirementScope) -> Self {
        Self {
            source: view.dispatch,
            destination: NonNull::from(&mut view.admission),
            scope,
            owner: PhantomData,
        }
    }
}
impl Drop for AdmissionRetirement<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        // SAFETY: the enclosing exclusive phase retains both the current
        // receiver and its bundled allocation lease. Its nonescaping manager
        // loan has ended (also when unwinding) before this guard retires. The
        // source derives from the finalized UnsafeCell root, not a temporary
        // manager reference. No callback observes this phase-local guard.
        unsafe {
            let destination = self.destination.as_ref();
            match self.scope {
                RetirementScope::Dispatch => {
                    destination.retire_current_admission(self.source.as_ref());
                }
                RetirementScope::FunctionCell => {
                    destination.retire_function_epoch(self.source.as_ref());
                }
            }
        }
    }
}

/// Safe method-only mutable access to an owning Obarray view.
///
/// There is no mutable Deref, raw manager/interior accessor, pending Drop
/// obligation, or independently movable header. Every canonical-changing
/// method publishes before returning, including Rust unwind; forgetting this
/// adapter cannot skip retirement. Data-only methods expose only their audited
/// operation. The private borrow prevents moving/swapping the owning view.
#[must_use]
pub struct ObarrayWriteAccess<'ctx> {
    view: &'ctx mut ObarrayView,
}
static_assertions::assert_not_impl_any!(ObarrayWriteAccess<'static>: Send, Sync, Copy, Clone);
static_assertions::assert_impl_all!(ObarrayWriteAccess<'static>: fmt::Debug);
static_assertions::assert_eq_size!(ObarrayWriteAccess<'static>, usize);
impl fmt::Debug for ObarrayWriteAccess<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ObarrayWriteAccess")
            .field("view", &self.view)
            .finish()
    }
}
impl Deref for ObarrayWriteAccess<'_> {
    type Target = Obarray;
    #[inline(always)]
    fn deref(&self) -> &Obarray {
        self.view
    }
}
// There is deliberately no `DerefMut for ObarrayWriteAccess`: the adapter is
// the closed, method-only view, and every write goes through an audited
// operation. A mutable deref would hand out `&mut Obarray` (and with it the
// raw symbol accessors), which is exactly what the compile contracts reject.
impl<'ctx> ObarrayWriteAccess<'ctx> {
    #[inline(always)]
    #[doc(hidden)]
    pub fn new(view: &'ctx mut ObarrayView) -> Self {
        Self { view }
    }
}

impl ObarrayView {
    /// Issue a pointer-free phase registration from the closed World policy.
    ///
    /// The existing lease keeps allocations alive; its Arc count does not
    /// establish sole Context ownership. The private construction marker does.
    /// This grants no second manager view and performs no lease operation.
    #[inline(always)]
    pub(crate) fn sole_owner_registration(&self) -> SoleOwnerRegistration {
        self.lease.0.sole_context.registration()
    }

    #[cfg(feature = "jit")]
    pub(crate) const ADMISSION_HEADER_OFFSET: usize = std::mem::offset_of!(Self, admission);
    #[cfg(feature = "jit")]
    pub(crate) const ADMISSION_EPOCH_OFFSET: usize =
        Self::ADMISSION_HEADER_OFFSET + std::mem::offset_of!(AdmissionHeader, epoch);
    #[cfg(feature = "jit")]
    pub(crate) const ADMISSION_DEBUGGER_OFFSET: usize =
        Self::ADMISSION_HEADER_OFFSET + std::mem::offset_of!(AdmissionHeader, debugger);

    #[cold]
    pub(crate) fn closing_lease(&self) -> WorldLease {
        self.lease.duplicate_for_view()
    }

    /// Refresh only this original owner's current receiver after cold setup.
    /// This grants no second owner or scheduling authority. If a later stage
    /// admits a second owner, its admission and ORIGINAL returning continuation
    /// must refresh through their own current receiver before reading the header.
    /// Neither the scheduler nor World may retain a destination or refresh a
    /// parked Context beneath its live protector; that protocol is not built here.
    #[cold]
    pub(crate) fn refresh_admission(&mut self) {
        // SAFETY: no manager loan overlaps this exclusive receiver borrow;
        // canonical source and current destination are kept by one view/lease.
        self.admission
            .retire_current_admission(unsafe { self.dispatch.as_ref() });
    }

    /// Name OWNER_CELL as this owner's `debug-on-next-call` while the owner
    /// binds it, or the canonical descriptor again (`None`).
    #[cold]
    pub(crate) fn point_debugger(
        &mut self,
        owner_cell: Option<&'static neovm_value::forward::LispBoolFwd>,
    ) {
        let descriptor = match owner_cell {
            Some(cell) => DebuggerDescriptor::owner(cell),
            // SAFETY: as in `refresh_admission`.
            None => unsafe { self.dispatch.as_ref() }.admission_debugger(),
        };
        self.admission.debugger.set(descriptor);
    }

    /// Test the actual descriptor identity, not just two equal Boolean values.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn admission_matches_canonical(&self) -> bool {
        // SAFETY: this shared borrow excludes both manager writers and header
        // retirement; the allocation-root source is kept by this same lease.
        let canonical = unsafe { self.dispatch.as_ref() };
        self.admission.epoch.get() == canonical.admission_epoch()
            && self.admission.debugger.get() == canonical.admission_debugger()
    }

    /// Canonical-changing proxies alone use this private, noncalling phase.
    #[inline(always)]
    pub(crate) fn with_dispatch_write<R>(
        &mut self,
        write: impl for<'manager> FnOnce(&'manager mut Obarray) -> R,
    ) -> R {
        self.with_retiring_write(RetirementScope::Dispatch, write)
    }

    /// [`Self::with_dispatch_write`] for a function-cell write, which moves
    /// only the function clock ([`AdmissionHeader::retire_function_epoch`]).
    #[inline(always)]
    pub(crate) fn with_function_write<R>(
        &mut self,
        write: impl for<'manager> FnOnce(&'manager mut Obarray) -> R,
    ) -> R {
        self.with_retiring_write(RetirementScope::FunctionCell, write)
    }

    #[inline(always)]
    pub(crate) fn with_retiring_write<R>(
        &mut self,
        scope: RetirementScope,
        write: impl for<'manager> FnOnce(&'manager mut Obarray) -> R,
    ) -> R {
        let mut manager = self.ptr;
        let retirement = AdmissionRetirement::new(self, scope);
        // SAFETY: this sole view is exclusively borrowed; the closure's manager
        // loan cannot escape, call Lisp or overlap an admission reader. Every
        // private caller uses canonical producers, preserving manager storage.
        let result = write(unsafe { manager.as_mut() });
        drop(retirement);
        result
    }

    /// Compatibility quarantine for existing helpers requiring a whole manager.
    /// Safe public callers instead use ObarrayWriteAccess's closed operations.
    ///
    /// # Safety
    /// The phase must not call Lisp or admit native/JIT execution. It must
    /// preserve this admitted manager's storage/generation: no replacement,
    /// swap, or independently retained raw/interior mutation authority. Function
    /// writes must use canonical Obarray producers, never raw LispSymbol fields;
    /// descriptor writes must use the canonical installation/resolution hooks.
    /// No manager, canonical or header reader may overlap the mutable phase.
    #[inline(always)]
    pub(crate) unsafe fn with_legacy_storage_write<R>(
        &mut self,
        write: impl for<'manager> FnOnce(&'manager mut Obarray) -> R,
    ) -> R {
        self.with_dispatch_write(write)
    }

    /// Data-only compatibility quarantine, with NO admission publication.
    ///
    /// # Safety
    /// The helper must neither call Lisp nor mutate function cells, function
    /// stamps/floors/clock, the canonical debugger descriptor, manager storage
    /// identity or generation. It may perform audited value/property/BLV-cache
    /// operations and live forwarded Boolean stores. No raw or interior mutable
    /// authority may escape or overlap another manager/header phase. A new
    /// helper needs its own data-only audit; the stronger contract is not
    /// interchangeable with with_legacy_storage_write's publishing effect.
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn with_legacy_value_write<R>(
        &mut self,
        write: impl for<'manager> FnOnce(&'manager mut Obarray) -> R,
    ) -> R {
        // SAFETY: this sole view's exclusive borrow covers the nonescaping
        // manager phase; the caller supplies the audited data-only effect.
        write(unsafe { self.ptr.as_mut() })
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn function_epoch(&self) -> u64 {
        self.admission.function_epoch()
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn debug_on_next_call_armed_fast(&self) -> bool {
        self.admission.debug_on_next_call_armed_fast()
    }

    #[inline(always)]
    pub(crate) fn debug_on_next_call_bool_fwd_cached(
        &self,
    ) -> Option<&'static neovm_value::forward::LispBoolFwd> {
        self.admission.debugger.get().resolved()
    }

    #[inline(always)]
    pub(crate) fn debug_on_next_call_bool_fwd(
        &mut self,
        id: SymId,
    ) -> Option<&'static neovm_value::forward::LispBoolFwd> {
        // Discovery is a pure manager read. Its loan ends and any possible
        // panic precedes the publication capability and retirement guard.
        let resolved = self.discover_debug_on_next_call_descriptor(id);
        PreparedDebuggerPublication {
            owner: self,
            resolved,
        }
        .publish()
    }

    /// Ensure storage without exposing mutable LispSymbol function/flag fields.
    #[inline(always)]
    pub fn ensure_symbol_id(&mut self, id: SymId) {
        // SAFETY: the exclusive view grants this short nonpublishing phase.
        // Only membership/storage changes; no mutable interior leaves it.
        let _ = unsafe { self.ptr.as_mut().ensure_symbol_id(id) };
    }

    /// Intern membership without exposing a mutable LispSymbol.
    #[inline(always)]
    pub fn get_or_intern(&mut self, name: &str) {
        // SAFETY: this same sealed membership-only phase returns no interior.
        let _ = unsafe { self.ptr.as_mut().get_or_intern(name) };
    }

    /// Localize storage, preserving the stable forwarded descriptor identity.
    /// The manager's raw BLV designator is deliberately not returned.
    #[inline(always)]
    pub fn make_symbol_localized(&mut self, id: SymId, default: Value) {
        // SAFETY: this short exclusive phase preserves canonical dispatch;
        // neither the newly allocated nor existing mutable BLV escapes.
        let _ = unsafe { self.ptr.as_mut().make_symbol_localized(id, default) };
    }

    #[inline(always)]
    pub fn replace_symbol_plist_id<I>(&mut self, symbol: SymId, entries: I)
    where
        I: IntoIterator<Item = (SymId, Value)>,
    {
        // SAFETY: the private exclusive phase changes only the property list;
        // no manager/interior reference escapes the iterator-driven operation.
        unsafe { self.ptr.as_mut().replace_symbol_plist_id(symbol, entries) }
    }
}

impl ObarrayWriteAccess<'_> {
    /// Read the current owner's coherent function clock without a World hop.
    #[inline(always)]
    pub fn function_epoch(&self) -> u64 {
        self.view.function_epoch()
    }
    // Audited closed operation, test-support surface: the core tests raise the
    // function clock through this adapter method instead of a mutable deref.
    #[cfg(any(test, feature = "test-support"))]
    #[inline(always)]
    pub(crate) fn invalidate_all_function_bindings(&mut self, why: FunctionEpochBump) {
        self.view.invalidate_all_function_bindings(why);
    }
    #[inline(always)]
    pub fn ensure_symbol_id(&mut self, id: SymId) {
        self.view.ensure_symbol_id(id);
    }
    #[inline(always)]
    pub fn get_or_intern(&mut self, name: &str) {
        self.view.get_or_intern(name);
    }
    #[inline(always)]
    pub fn make_symbol_localized(&mut self, id: SymId, default: Value) {
        self.view.make_symbol_localized(id, default);
    }
    #[inline(always)]
    pub fn replace_symbol_plist_id<I>(&mut self, symbol: SymId, entries: I)
    where
        I: IntoIterator<Item = (SymId, Value)>,
    {
        self.view.replace_symbol_plist_id(symbol, entries);
    }
}

/// A non-swappable exclusive capability over the World's obarray view.
///
/// `ObarrayView` embeds the World's manager, dispatch and lease pointers.
/// Handing out `&mut ObarrayView` to safe code lets it `mem::swap` two
/// Contexts' views and cross-link their Worlds, which is UB. This capability
/// forwards the audited `&mut self` operations callers need, but it never
/// yields `&mut ObarrayView` and implements no `DerefMut`, so the view value
/// cannot be swapped, replaced or moved out by safe code.
#[must_use]
#[doc(hidden)]
pub struct ObarrayViewMut<'ctx> {
    view: &'ctx mut ObarrayView,
}
static_assertions::assert_not_impl_any!(ObarrayViewMut<'static>: Send, Sync, Copy, Clone);
impl<'ctx> ObarrayViewMut<'ctx> {
    #[inline(always)]
    pub(crate) fn new(view: &'ctx mut ObarrayView) -> Self {
        Self { view }
    }
}
impl std::ops::Deref for ObarrayViewMut<'_> {
    type Target = ObarrayView;
    #[inline(always)]
    fn deref(&self) -> &ObarrayView {
        &*self.view
    }
}
impl ObarrayViewMut<'_> {
    /// Run the audited legacy value-write phase through this capability.
    ///
    /// # Safety
    ///
    /// The caller supplies a nonescaping, data-only effect; the capability's
    /// exclusive borrow covers the manager phase.
    #[doc(hidden)]
    #[inline(always)]
    pub unsafe fn with_legacy_value_write<R>(
        &mut self,
        write: impl for<'manager> FnOnce(&'manager mut Obarray) -> R,
    ) -> R {
        // SAFETY: forwarded contract; the exclusive borrow of this
        // capability covers the nonescaping manager phase.
        unsafe { self.view.with_legacy_value_write(write) }
    }

    /// Localize storage, preserving the stable forwarded descriptor identity.
    #[doc(hidden)]
    #[inline(always)]
    pub fn make_symbol_localized(&mut self, id: SymId, default: Value) {
        ObarrayView::make_symbol_localized(self.view, id, default);
    }
}

// An explicit sealed list, not a generic safe mutable-manager escape. Adding a
// new Obarray writer does not automatically expose it on an owning view. The
// compiler rejects its use until its data/dispatch effect is classified here.
macro_rules! obarray_write_operation {
    (data, $view:expr, $name:ident, $($arg:ident),*) => {{
        // SAFETY: the sole view's exclusive borrow covers this audited
        // data-only operation. No manager/interior reference escapes and no
        // canonical function clock or debugger descriptor can change.
        unsafe { $view.ptr.as_mut().$name($($arg),*) }
    }};
    (dispatch, $view:expr, $name:ident, $($arg:ident),*) => {
        $view.with_dispatch_write(|manager| manager.$name($($arg),*))
    };
    (function, $view:expr, $name:ident, $($arg:ident),*) => {
        $view.with_function_write(|manager| manager.$name($($arg),*))
    };
}
// Effect and access are independent compile-time domains. Internal-only
// operations stay on the confined View; only needed methods reach the public
// adapter. Neither axis introduces a run-time mode check or fallback arm.
macro_rules! obarray_method_proxies {
    ($phase:ident; view_only; $( $(#[$attr:meta])* $visibility:vis fn $name:ident(
        $($arg:ident: $ty:ty),* $(,)?
    ) $(-> $result:ty)?; )*) => {
        impl ObarrayView {
            $(
                $(#[$attr])*
                #[inline(always)]
                $visibility fn $name(&mut self, $($arg: $ty),*) $(-> $result)? {
                    obarray_write_operation!($phase, self, $name, $($arg),*)
                }
            )*
        }
    };
    ($phase:ident; public_access; $( $(#[$attr:meta])* $visibility:vis fn $name:ident(
        $($arg:ident: $ty:ty),* $(,)?
    ) $(-> $result:ty)?; )*) => {
        obarray_method_proxies! {
            $phase; view_only;
            $(
                $(#[$attr])*
                $visibility fn $name($($arg: $ty),*) $(-> $result)?;
            )*
        }
        impl ObarrayWriteAccess<'_> {
            $(
                $(#[$attr])*
                #[inline(always)]
                $visibility fn $name(&mut self, $($arg: $ty),*) $(-> $result)? {
                    self.view.$name($($arg),*)
                }
            )*
        }
        impl ObarrayViewMut<'_> {
            $(
                $(#[$attr])*
                #[doc(hidden)]
                #[inline(always)]
                $visibility fn $name(&mut self, $($arg: $ty),*) $(-> $result)? {
                    // Call the view's audited operation explicitly; the
                    // capability has no DerefMut, so an unqualified call could
                    // not fall through to the raw manager.
                    ObarrayView::$name(self.view, $($arg),*)
                }
            )*
        }
    };
    // Like `public_access`, but the method is not exposed on the owning
    // `ObarrayViewMut` capability (its only writers hold the write access or
    // the confined view).  Keeps the adapter surface exactly the used one.
    ($phase:ident; no_view_mut; $( $(#[$attr:meta])* $visibility:vis fn $name:ident(
        $($arg:ident: $ty:ty),* $(,)?
    ) $(-> $result:ty)?; )*) => {
        obarray_method_proxies! {
            $phase; view_only;
            $(
                $(#[$attr])*
                $visibility fn $name($($arg: $ty),*) $(-> $result)?;
            )*
        }
        impl ObarrayWriteAccess<'_> {
            $(
                $(#[$attr])*
                #[inline(always)]
                $visibility fn $name(&mut self, $($arg: $ty),*) $(-> $result)? {
                    self.view.$name($($arg),*)
                }
            )*
        }
    };
}

obarray_method_proxies! {
    data; public_access;
    pub fn intern_member(name: &str) -> SymId;
    pub fn intern_member_lisp_string(name: &LispString) -> SymId;
    pub fn intern_member_lisp_value(name_value: neovm_value::tagged::value::TaggedValue) -> SymId;
    pub fn ensure_interned_global_id(id: SymId);
    #[doc(hidden)]
    pub fn intern_member_symbols_in(value: Value);
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_symbol_value(name: &str, value: Value);
    pub fn seed_value(name: &str, value: Value);
    pub fn set_canonical_value_by_name(access: CanonicalAccess,
            name: &str,
            value: Value,
        );
    pub fn define_lisp_variable(name: &str,
            value: Value,
            locality: LispVariableLocality,
        );
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_symbol_value_id(id: SymId, value: Value);
    pub fn set_canonical_value(access: CanonicalAccess,
            id: SymId,
            value: Value,
        );
    pub fn set_canonical_value_raw(access: CanonicalAccess,
            id: SymId,
            value: Value,
        );
    pub fn set_blv_local_if_set(id: SymId, local_if_set: bool);
    pub fn reset_blv_cache_to_default(id: SymId);
    pub fn reset_blv_cache_for_buffer(id: SymId, buffer: Value);
    pub fn find_symbol_value_in_buffer(id: SymId,
            _current_buffer_id: Option<neovm_edit::buffer::BufferId>,
            current_buffer_value: Value,
            local_var_alist: Value,
            current_buffer_slots: Option<&[Value]>,
            current_buffer_local_flags: u64,
            buffer_defaults: Option<&[Value]>,
        ) -> Option<Value>;
    pub fn for_each_value_cell_mut(f: impl FnMut(&mut Value));
    pub fn makunbound_canonical_by_name(access: CanonicalAccess,
            name: &str,
        );
    pub fn makunbound_canonical(access: CanonicalAccess, id: SymId);
    // Macro-input declaration: obarray_method_proxies! emits the audited
    // ObarrayView/ObarrayWriteAccess proxies from this list; the proxies are
    // called from Context::store_variable (variable_access.rs). Deleting the
    // line removes them (E0596), so the lint's `never used` is about the
    // declaration, not the routed operation.
    #[allow(dead_code)]
    pub(crate) fn set_canonical_value_routed(id: SymId,
            value: Value,
        ) -> neovm_value::symbol::CanonicalWrite;
    pub fn put_property(name: &str, prop: &str, value: Value) -> Result<(), Flow>;
    pub fn put_property_id(symbol: SymId,
            prop: SymId,
            value: Value,
        ) -> Result<(), Flow>;
    pub fn set_symbol_plist_id(symbol: SymId, plist: Value);
    pub fn make_special(name: &str);
    pub fn define_special_variable(name: &str, value: Value);
    pub fn define_c_hook_variable(name: &str);
    pub fn make_special_id(id: SymId);
    pub fn make_non_special(name: &str);
    pub fn make_non_special_id(id: SymId);
    pub fn set_constant(name: &str);
    pub fn set_constant_id(id: SymId);
    pub fn make_buffer_local(name: &str, local_if_set: bool);
    pub fn make_alias(id: SymId, target: SymId) -> Result<(), MakeAliasError>;
    pub fn delete_variable_alias_id(id: SymId);
    pub fn make_variable_alias(new_alias: SymId,
            base: SymId,
        ) -> Result<(), MakeAliasError>;
}

obarray_method_proxies! {
    data; view_only;
    pub(crate) fn note_watchers_changed(id: SymId, has_watchers: bool);
    pub(crate) fn swap_plain_untrapped_value_id(id: SymId,
            value: Value,
        ) -> Option<Value>;
    pub(crate) fn set_plain_untrapped_value_id(id: SymId, value: Value) -> bool;
    pub(crate) fn mark_runtime_projected_id(id: SymId);
    pub(crate) fn reveal_projection(id: SymId) -> Option<RevealedProjection>;
    pub(crate) fn owned_thread_projection(id: SymId)
        -> Option<&'static neovm_value::forward::ThreadProjectionDescriptor>;
    pub(crate) fn conceal_projection(revealed: RevealedProjection) -> ConcealOutcome;
    pub(crate) fn store_plain_value_id(id: SymId, value: Value) -> Result<(), NotPlain>;
    pub(crate) fn set_internal_localized(sym_id: SymId,
            value: Value,
            target_buf: Value,
            target_alist: Value,
            bindflag: SetInternalBind,
            let_shadows: bool,
        ) -> SetInternalAlist;
    pub(crate) fn set_internal_localized_with(sym_id: SymId,
            value: Value,
            target_buf: Value,
            target_alist: Value,
            bindflag: SetInternalBind,
            let_shadows: impl FnOnce() -> bool,
        ) -> SetInternalAlist;
}

obarray_method_proxies! {
    dispatch; public_access;
    pub fn install_buffer_objfwd(id: SymId,
            fwd: &'static neovm_value::forward::LispBufferObjFwd,
        );
    pub fn install_boolfwd(id: SymId,
            fwd: &'static neovm_value::forward::LispBoolFwd,
        );
    pub fn define_bool_variable(name: &str,
            initial: bool,
            byte_boolean_vars: ByteBooleanVars,
        );
    pub fn reattach_localized_forwarder(id: SymId,
            kind: neovm_value::symbol::LocalizedForwarderKind,
        );
    pub fn install_intfwd(id: SymId,
            fwd: &'static neovm_value::forward::LispIntFwd,
        );
    pub fn install_objfwd(id: SymId,
            fwd: &'static neovm_value::forward::LispObjFwd,
        );
    pub fn install_kboard_objfwd(id: SymId,
            fwd: &'static neovm_value::forward::LispKboardObjFwd,
        );
    pub fn define_int_variable(name: &str, initial: i64);
    pub fn unintern_name(name: &str) -> bool;
    pub fn unintern_lisp_string(name: &LispString) -> bool;
    pub fn unintern_id(id: SymId) -> bool;
}

obarray_method_proxies! {
    dispatch; view_only;
    pub(crate) fn invalidate_all_function_bindings(why: FunctionEpochBump);
}

// Function-cell writes: they move the function clock and never the
// canonical debugger descriptor.
obarray_method_proxies! {
    function; public_access;
    pub fn set_symbol_function(name: &str, function: Value);
    pub fn set_symbol_function_id(id: SymId, function: Value);
    pub fn fmakunbound(name: &str);
    pub fn fmakunbound_id(id: SymId);
    pub fn clear_function_silent(name: &str);
    pub fn clear_function_silent_id(id: SymId);
}

obarray_method_proxies! {
    function; no_view_mut;
    pub(crate) fn set_symbol_function_id_for(id: SymId,
            function: Value,
            why: FunctionEpochBump,
        );
}

// Emptying a dead uninterned symbol's cell clears its function binding
// through the function clock (`Obarray::release_unreached_symbol`).
obarray_method_proxies! {
    function; view_only;
    pub(crate) fn release_unreached_symbol(id: SymId) -> bool;
}

/// Pure Context-bound owner-header read; no manager reference spans Lisp.
#[must_use]
pub(crate) struct DispatchReadProjection<'ctx> {
    ptr: NonNull<AdmissionHeader>,
    owner: PhantomData<&'ctx Context>,
}
static_assertions::assert_not_impl_any!(DispatchReadProjection<'static>: Send, Sync, Copy, Clone);
static_assertions::assert_eq_size!(DispatchReadProjection<'static>, usize);
impl fmt::Debug for DispatchReadProjection<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DispatchReadProjection")
            .field("address", &self.ptr)
            .finish()
    }
}
impl DispatchReadProjection<'_> {
    #[inline(always)]
    #[doc(hidden)]
    pub fn function_epoch(&self) -> u64 {
        // SAFETY: this pointer derives from the CURRENT Context receiver;
        // its borrow excludes writer retirement and retains the bundled view.
        unsafe { self.ptr.as_ref().function_epoch() }
    }
    #[inline(always)]
    #[doc(hidden)]
    pub fn debug_on_next_call_armed_fast(&self) -> bool {
        // SAFETY: the same current borrowed header contains a stable
        // descriptor; its live forwarded Boolean is reread, never mirrored.
        unsafe { self.ptr.as_ref().debug_on_next_call_armed_fast() }
    }
}

/// Existing exclusive clock read, tied to the whole mutable Context phase.
#[must_use]
#[cfg(feature = "jit")]
pub(crate) struct DispatchExclusiveProjection<'ctx> {
    ptr: NonNull<AdmissionHeader>,
    owner: PhantomData<&'ctx mut Context>,
}
#[cfg(feature = "jit")]
static_assertions::assert_not_impl_any!(DispatchExclusiveProjection<'static>: Send, Sync, Copy, Clone);
#[cfg(feature = "jit")]
static_assertions::assert_eq_size!(DispatchExclusiveProjection<'static>, usize);
#[cfg(feature = "jit")]
impl fmt::Debug for DispatchExclusiveProjection<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DispatchExclusiveProjection")
            .field("address", &self.ptr)
            .finish()
    }
}
#[cfg(feature = "jit")]
impl DispatchExclusiveProjection<'_> {
    #[inline(always)]
    #[doc(hidden)]
    pub fn function_epoch(&mut self) -> u64 {
        // SAFETY: the originating whole-Context mutable borrow excludes every
        // other header or writer phase. No second World facade exists.
        unsafe { self.ptr.as_ref().function_epoch() }
    }
    #[inline(always)]
    #[doc(hidden)]
    pub fn debug_on_next_call_armed_fast(&self) -> bool {
        // SAFETY: this pointer names the current exclusive owner's header.
        unsafe { self.ptr.as_ref().debug_on_next_call_armed_fast() }
    }
}
impl Context {
    #[inline(always)]
    pub(crate) fn dispatch_projection(&self) -> DispatchReadProjection<'_> {
        DispatchReadProjection {
            ptr: NonNull::from(&self.obarray.admission),
            owner: PhantomData,
        }
    }
    #[inline(always)]
    #[cfg(feature = "jit")]
    pub(crate) fn dispatch_projection_exclusive(&mut self) -> DispatchExclusiveProjection<'_> {
        DispatchExclusiveProjection {
            ptr: NonNull::from(&mut self.obarray.admission),
            owner: PhantomData,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0} World storage views remain after Context retirement")]
pub struct OutstandingWorldViews(NonZeroUsize);
static_assertions::assert_impl_all!(OutstandingWorldViews: Send,Sync);

#[derive(Debug, thiserror::Error)]
pub enum ContextShutdownError {
    #[error("GC marker completion failed: {0}")]
    MarkerFinish(#[from] neovm_value::tagged::gc::MarkFinishError),
    #[error("World storage is still leased: {0}")]
    OutstandingViews(#[from] OutstandingWorldViews),
}
static_assertions::assert_impl_all!(ContextShutdownError: Send,Sync);

#[must_use]
struct ExclusiveWorldFinish(World);
static_assertions::assert_not_impl_any!(ExclusiveWorldFinish: Send,Sync);
impl fmt::Debug for ExclusiveWorldFinish {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExclusiveWorldFinish")
            .finish_non_exhaustive()
    }
}
impl ExclusiveWorldFinish {
    #[cold]
    #[doc(hidden)]
    pub fn finish(mut self) -> Result<(), ContextShutdownError> {
        // SAFETY: consuming uniqueness proof means no Context or extracted
        // owning view survives. Marker completion and TLS retirement already
        // happened; only noncalling destruction follows explicit reclamation.
        unsafe {
            self.0.tagged_heap.get_mut().shutdown_owned_resources()?;
        }
        Ok(())
    }
}

#[inline]
fn cell_ptr<T>(cell: &UnsafeCell<T>) -> NonNull<T> {
    // SAFETY: UnsafeCell::get points into this live cell allocation and cannot
    // be null. Derive from the cell authority, never a temporary T reference.
    unsafe { NonNull::new_unchecked(cell.get()) }
}

/// Closed factory input; managers are finalized before any view is published.
pub(super) struct WorldStorageBuilder {
    pub(super) owned_roots: crate::emacs_core::owned_roots::OwnedRootRegistry,
    pub(super) tagged_heap:
        neovm_value::tagged::gc::AliasableBox<neovm_value::tagged::gc::TaggedHeap>,
    pub(super) obarray: Obarray,
    pub(super) features: Vec<SymId>,
    pub(super) watchers: VariableWatcherList,
    pub(super) active_variable_watchers: HashSet<SymId>,
    pub(super) autoloads: AutoloadManager,
    pub(super) treesit: neovm_text::emacs_core::treesit::TreeSitterManager,
    pub(super) frames: FrameManager,
    pub(super) coding_systems: CodingSystemManager,
    pub(super) macro_perf_stats: MacroPerfStats,
    pub(super) buffers: OwnedBufferStorageParts,
    pub(super) global: super::global_state::GlobalState,
}

static_assertions::assert_not_impl_any!(WorldStorageBuilder: Send, Sync, Clone);
impl fmt::Debug for WorldStorageBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorldStorageBuilder")
            .field("storage", &"unpublished manager allocations")
            .finish_non_exhaustive()
    }
}

pub(super) struct ReadyWorld {
    pub(super) owned_roots: OwnedRootRegistryView,
    pub(super) tagged_heap: WorldView<neovm_value::tagged::gc::TaggedHeap>,
    pub(super) obarray: ObarrayView,
    pub(super) features: WorldView<Vec<SymId>>,
    pub(super) watchers: WorldView<VariableWatcherList>,
    pub(super) active_variable_watchers: WorldView<HashSet<SymId>>,
    pub(super) autoloads: WorldView<AutoloadManager>,
    pub(super) treesit: WorldView<neovm_text::emacs_core::treesit::TreeSitterManager>,
    pub(super) frames: WorldView<FrameManager>,
    pub(super) coding_systems: WorldView<CodingSystemManager>,
    pub(super) macro_perf_stats: WorldView<MacroPerfStats>,
    pub(super) buffers: BufferManager,
    pub(super) global: super::global_state::GlobalSlots,
}

static_assertions::assert_not_impl_any!(ReadyWorld: Send, Sync, Clone);
impl fmt::Debug for ReadyWorld {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadyWorld")
            .field("storage", &"unique leased views")
            .finish_non_exhaustive()
    }
}

impl WorldStorageBuilder {
    #[cold]
    #[doc(hidden)]
    pub fn build(self) -> ReadyWorld {
        let (buffers, selection) = self.buffers.into_parts();
        // The owner already holds the allocation's single provenance root, so
        // moving it into the World is a plain move: the address and the root
        // tag survive it. The TLS installation below re-derives from that
        // root, never from a `&mut` borrow of the heap.
        let mut heap = self.tagged_heap;
        let itu_write_state = Box::new(super::itu::WorldItuWriteState::new());
        let world_generation = self.obarray.generation();
        let cons_sink = itu_write_state.make_sink(heap.get_mut().heap_identity(), world_generation);
        // SAFETY: `itu_write_state` is a stable heap-allocated `Sync`
        // `WorldItuWriteState` placed after `tagged_heap` in `struct World`, so
        // `tagged_heap` drops before `itu_write_state` and every vtable hook
        // uses shared provenance only.
        let install_status = unsafe { heap.get_mut().install_cons_write_sink(cons_sink) }
            .expect("fresh World TaggedHeap must accept its WorldItuWriteState cons write sink");
        debug_assert_eq!(install_status, neovm_value::HookInstallStatus::Installed);
        let lease = WorldLease(Arc::new(World {
            sole_context: sole_owner::SoleContextConstruction::new(),
            owned_roots: Box::new(UnsafeCell::new(self.owned_roots)),
            tagged_heap: heap,
            itu_write_state,
            obarray: Box::new(UnsafeCell::new(self.obarray)),
            features: Box::new(UnsafeCell::new(self.features)),
            watchers: Box::new(UnsafeCell::new(self.watchers)),
            active_variable_watchers: Box::new(UnsafeCell::new(self.active_variable_watchers)),
            autoloads: Box::new(UnsafeCell::new(self.autoloads)),
            treesit: Box::new(UnsafeCell::new(self.treesit)),
            frames: Box::new(UnsafeCell::new(self.frames)),
            coding_systems: Box::new(UnsafeCell::new(self.coding_systems)),
            macro_perf_stats: Box::new(UnsafeCell::new(self.macro_perf_stats)),
            buffers,
            global: Box::new(UnsafeCell::new(self.global)),
            owner_slabs: Default::default(),
            thread_projections: Default::default(),
            threading: Cell::new(super::admission::ThreadingMode::from_env()),
            green: Default::default(),
            baton_holder: Cell::new(None),
            // SAFETY: this is the World factory, the mint's only caller. The
            // value stays in the private slot and is taken only by the
            // eval-scoped activation path; no builtin can name the mint or
            // the take.
            activation_authority: Cell::new(Some(unsafe {
                super::activation::ActivationAuthority::mint()
            })),
            hosted_session: Cell::new(false),
            legacy_jit_withdrawn: AtomicBool::new(false),
            parallel_activation_fast: Cell::new(false),
            parallel_activation_tag: std::sync::atomic::AtomicU8::new(0),
            command_loop_baseline: std::sync::Mutex::new(None),
            parallel_activation: std::sync::Mutex::new(
                super::parallel_entry::between_commands::ParallelActivationState::Inactive,
            ),
            display_authority: RefCell::new(None),
            frontend_seams: RefCell::new(super::frontend_seams::FrontendSeams::default()),
            host_input: std::sync::Mutex::new(super::host_input::HostInputReceiver::default()),
            host_input_attached: AtomicBool::new(false),
            quit_requested: neovm_value::quit::QuitRequest::new(),
            // GNU's default: 20 (frame.c:7424), i.e. 0.2.
            frame_alpha_lower_limit: std::sync::Arc::new(std::sync::atomic::AtomicU32::new(
                0.2f32.to_bits(),
            )),
            plain_admission: Default::default(),
        }));
        // Reinstall the upstream TLS slot from the finalized heap's root
        // before any allocation-capable Context setup resumes. The root (not
        // a `&mut` borrow) is what makes the slot survive every sibling
        // access the owner later takes.
        // SAFETY: `lease` owns the AliasableBox root this view installs.
        unsafe {
            neovm_value::tagged::gc::install_tagged_heap_root_refusing_foreign(
                lease.0.tagged_heap.root(),
            )
        };
        Self::publish_views(&lease, selection)
    }

    /// The unique set of manager views one owner Context holds over the
    /// World LEASE names, with SELECTION as its current buffer.
    #[cold]
    pub(crate) fn publish_views(lease: &WorldLease, selection: BufferSelection) -> ReadyWorld {
        let ptr = cell_ptr(&lease.0.obarray);
        // SAFETY: final stable UnsafeCell allocation root, not a temporary
        // manager reference. Embedded repr(C) canonical pair has this const
        // offset; whole-manager phases finish before subsequent raw reads.
        let dispatch = unsafe {
            NonNull::new_unchecked(
                ptr.as_ptr()
                    .cast::<u8>()
                    .add(OBARRAY_DISPATCH_CELLS_OFFSET)
                    .cast::<CanonicalDispatchCells>(),
            )
        };
        ReadyWorld {
            owned_roots: OwnedRootRegistryView {
                ptr: cell_ptr(&lease.0.owned_roots),
                lease: lease.duplicate_for_view(),
            },
            tagged_heap: WorldView {
                // The heap's provenance root, not a fresh `UnsafeCell::get`
                // (there is no cell around the heap any more): this copy and
                // the TLS slot must name the same tag.
                ptr: lease.0.tagged_heap.root(),
                lease: lease.duplicate_for_view(),
            },
            obarray: ObarrayView {
                ptr,
                dispatch,
                // SAFETY: this finalized canonical root has no manager loan;
                // both constructors install a valid non-null sentinel/cell.
                admission: AdmissionHeader::new(unsafe { dispatch.as_ref() }),
                lease: lease.duplicate_for_view(),
            },
            features: WorldView {
                ptr: cell_ptr(&lease.0.features),
                lease: lease.duplicate_for_view(),
            },
            watchers: WorldView {
                ptr: cell_ptr(&lease.0.watchers),
                lease: lease.duplicate_for_view(),
            },
            active_variable_watchers: WorldView {
                ptr: cell_ptr(&lease.0.active_variable_watchers),
                lease: lease.duplicate_for_view(),
            },
            autoloads: WorldView {
                ptr: cell_ptr(&lease.0.autoloads),
                lease: lease.duplicate_for_view(),
            },
            treesit: WorldView {
                ptr: cell_ptr(&lease.0.treesit),
                lease: lease.duplicate_for_view(),
            },
            frames: WorldView {
                ptr: cell_ptr(&lease.0.frames),
                lease: lease.duplicate_for_view(),
            },
            coding_systems: WorldView {
                ptr: cell_ptr(&lease.0.coding_systems),
                lease: lease.duplicate_for_view(),
            },
            macro_perf_stats: WorldView {
                ptr: cell_ptr(&lease.0.macro_perf_stats),
                lease: lease.duplicate_for_view(),
            },
            // SAFETY: the World's stable cell, kept alive by this owner's
            // leases; World state is touched by one owner at a time.
            global: unsafe { super::global_state::GlobalSlots::over(cell_ptr(&lease.0.global)) },
            // SAFETY: World owns the exact stable cell and this is its sole
            // selection/view; the supplied lease is for that same World.
            buffers: unsafe {
                BufferManager::from_world_parts(
                    cell_ptr(&lease.0.buffers),
                    selection,
                    lease.duplicate_for_view().erase(),
                )
            },
        }
    }
}

/// Owner slabs (Phase 0 step 2): the World allocates and traces them.
impl Context {
    /// Allocate this Context's owner slab in its World's registry.
    #[cold]
    #[inline(never)]
    pub(crate) fn register_owner_slab(
        &mut self,
    ) -> std::ptr::NonNull<super::owner_bindings::OwnerSlab> {
        let heap = self.tagged_heap.tagged_heap_identity();
        self.obarray.lease.0.owner_slabs.borrow_mut().register(heap)
    }

    /// Capture a thread-confined handle to this Context's World allocation and
    /// heap identity for G5 Step 5 parallel-owner retirement (E5.3b).
    ///
    /// Holding [`ParallelRetireWorld`] grants no access by itself; both
    /// retirement operations require `&LocalSerialOwner` proving exclusive
    /// serial-turn authority on this OS thread for the matching heap.
    #[cold]
    #[inline(never)]
    pub(in crate::emacs_core::eval) fn parallel_retire_world(&self) -> ParallelRetireWorld {
        ParallelRetireWorld {
            world: Arc::clone(&self.obarray.lease.0),
            heap: self.tagged_heap.heap_identity(),
            _confined: PhantomData,
        }
    }

    /// Detach the World's shared dynamic-module registry from this retiring
    /// parallel owner's `Context` before drop, matching
    /// `Context::retire_green_owner` (`green/mod.rs:468-472`) so dropping the
    /// parallel owner never clears the World's shared modules.
    #[cold]
    #[inline(never)]
    pub(in crate::emacs_core::eval) fn detach_shared_dynamic_module_registry_for_retire(&mut self) {
        self.dynamic_module_registry =
            super::data::dynamic_module_registry::DynamicModuleRegistryHandle::new(Vec::new());
    }

    /// Visit every owner slab's values -- each owner's bindings are roots,
    /// whether or not that owner is running -- and the canonical plain word
    /// of every projected variable, which the World's table roots.
    pub(crate) fn trace_owner_slabs(&self, heap_id: usize, visit: &mut dyn FnMut(Value)) {
        let world = &self.obarray.lease.0;
        world.owner_slabs.borrow().trace_roots(heap_id, visit);
        world.thread_projections.borrow().trace_roots(visit);
        if let Some(runtime) = world.green.borrow().as_ref() {
            runtime.trace_roots(visit);
        }
    }
}

/// Thread-confined World handle used exclusively between G5 Step 3a (final
/// detach + `Context::drop`) and G5 Step 3b (`give_back` of the final serial
/// ticket) to unlink the retiring parallel owner's native thread registration
/// and unregister its `OwnerSlab` under exclusive serial-turn authority.
pub(in crate::emacs_core::eval) struct ParallelRetireWorld {
    world: Arc<World>,
    heap: neovm_value::tagged::gc::HeapIdentity,
    _confined: PhantomData<std::rc::Rc<()>>,
}

static_assertions::assert_not_impl_any!(ParallelRetireWorld: Send, Sync, Clone);

impl ParallelRetireWorld {
    /// Unlink the retiring parallel owner from `ThreadManager::threads` after
    /// its `Context` has detached and dropped, while this OS thread still holds
    /// the final serial ticket (`local: &LocalSerialOwner`).
    #[cold]
    #[inline(never)]
    pub(in crate::emacs_core::eval) fn retire_thread_completion(
        &self,
        local: &super::parallel_entry::serial_ticket::LocalSerialOwner,
        completion: crate::emacs_core::threads::CompletingThread,
    ) -> crate::emacs_core::threads::RetiredCompletion {
        if local.identity().heap != self.heap || completion.heap_identity() != self.heap {
            // No installed heap remains after final detach; fail-stop on an
            // impossible authority/World mismatch instead of releasing another
            // World's registration.
            std::process::abort();
        }
        // SAFETY: `local: &LocalSerialOwner` is `!Send` and proves this OS
        // thread holds the keeper's active serial ticket for `self.heap`,
        // excluding every other World access and collector stop. The retiring
        // `Context` has already detached and dropped, no manager borrow
        // survives, and `retire_thread_completion` touches only native
        // `ThreadManager` map storage without reading or mutating any heap word
        // or carrier TLS.
        unsafe { (&mut (*self.world.global.get()).threads).retire_thread_completion(completion) }
    }

    /// Remove and free the retiring parallel owner's `OwnerSlab` from this
    /// World's `OwnerSlabRegistry` while this OS thread still holds the final
    /// serial ticket (`local: &LocalSerialOwner`).
    ///
    /// # Safety
    /// Both the retiring `Context` (whose `OwnerSlot` named `slab`) and any
    /// `OwnerSlabHandle` minted for `slab` must already have been dropped on
    /// this OS thread before calling this method.
    #[cold]
    #[inline(never)]
    pub(in crate::emacs_core::eval) unsafe fn unregister_owner_slab(
        &self,
        local: &super::parallel_entry::serial_ticket::LocalSerialOwner,
        slab: NonNull<super::owner_bindings::OwnerSlab>,
    ) -> bool {
        if local.identity().heap != self.heap {
            std::process::abort();
        }
        // SAFETY: `local: &LocalSerialOwner` proves exclusive serial-turn World
        // authority on this OS thread for `self.heap`, excluding any concurrent
        // `OwnerSlabRegistry` borrow or collector root walk; the caller's
        // `# Safety` precondition guarantees the owning `Context` and any
        // `OwnerSlabHandle` have already been dropped.
        unsafe { self.world.owner_slabs.borrow_mut().unregister(slab) }
    }
}

/// Threading mode and admission state (Phase 0 step 2).
impl Context {
    /// How this Context's World runs Lisp threads.
    #[inline]
    pub(crate) fn threading_mode(&self) -> super::admission::ThreadingMode {
        self.obarray.lease.0.threading.get()
    }

    /// Re-read `NEOVM_THREADS` for a freshly forked batch-zygote child whose
    /// request environment has just been applied.
    ///
    /// The zygote parent fixes its threading mode at World construction, before
    /// any request's env exists, and the child inherits it across `fork`. Without
    /// this refresh a child pinned by `NEOVM_THREADS=sim` (the compatibility
    /// escape) would silently run with the parent's mode. Legal only before
    /// admission: once threads are admitted the mode is sticky, because
    /// admitted owners already have their bindings.
    #[doc(hidden)]
    pub fn refresh_threading_mode_from_env_before_start(&mut self) {
        debug_assert!(
            !self.threads_admitted(),
            "the threading mode is sticky once threads are admitted"
        );
        self.obarray
            .lease
            .0
            .threading
            .set(super::admission::ThreadingMode::from_env());
    }

    #[cfg(test)]
    pub(crate) fn set_threading_mode_for_test(&mut self, mode: super::admission::ThreadingMode) {
        self.obarray.lease.0.threading.set(mode);
    }

    /// Take the World's one activation authority through this Context's
    /// lease. `pub(in ...eval)` keeps every builtin module out.
    pub(in crate::emacs_core::eval) fn take_activation_authority(
        &self,
    ) -> Option<super::activation::ActivationAuthority> {
        self.obarray.lease.take_activation_authority()
    }

    /// Whether this World has a hosted Green session: main's cold activation
    /// marked it before installing the Local selection arm. Read by the
    /// owner selector to route a host-affine worker call; false for Sim,
    /// unhosted Green and every batch session.
    #[inline]
    pub(crate) fn in_hosted_green_session(&self) -> bool {
        self.obarray.lease.hosted_session()
    }

    /// Mark the session hosted. Only the main owner's cold activation calls
    /// this (`activation_owner.rs`).
    #[cold]
    pub(in crate::emacs_core::eval) fn mark_hosted_session(&self) {
        self.obarray.lease.mark_hosted_session()
    }

    /// Whether legacy serial JIT has been withdrawn for this World's live
    /// parallel era. Consulted live at every bytecode call, `Bcall`, and OSR
    /// seam, and enforced fail-closed at `jit/cache.rs` entry points.
    #[inline(always)]
    pub(crate) fn legacy_jit_withdrawn(&self) -> bool {
        self.obarray.lease.legacy_jit_withdrawn()
    }

    /// Permanently mark legacy serial JIT withdrawn on this World at era-open
    /// commit (`live_admission.rs`). Monotonic `false -> true` for the session
    /// lifetime: never reset on `green_teardown()`.
    #[cold]
    pub(in crate::emacs_core::eval) fn mark_legacy_jit_withdrawn(&self) {
        self.obarray.lease.mark_legacy_jit_withdrawn();
    }

    /// Install the one typed display authority for this World. The frontend
    /// calls this once at display startup; a second install is an internal
    /// error. The Baton guard is a debug invariant: a Green owner must hold
    /// the Baton, and Sim has no second owner to compare against.
    #[doc(hidden)]
    pub fn install_display_authority(
        &self,
        authority: Rc<dyn DisplayAuthority>,
    ) -> Result<(), DisplayAuthorityError> {
        debug_assert!(self.display_authority_baton_ok());
        self.obarray.lease.install_display_authority(authority)
    }

    /// Clone the installed display authority. The World borrow ends inside
    /// this accessor; a caller holds only the returned owned handle, never a
    /// borrow across a redisplay callback or a park.
    #[doc(hidden)]
    pub fn display_authority(&self) -> Option<Rc<dyn Any>> {
        debug_assert!(self.display_authority_baton_ok());
        self.obarray.lease.display_authority()
    }

    fn display_authority_baton_ok(&self) -> bool {
        self.obarray.lease.world_held_here()
    }

    /// Fix the World's threading mode. Only construction calls this, before
    /// any Lisp runs (`Context::new_with_threading`).
    #[cold]
    pub(crate) fn set_threading_mode_at_construction(
        &mut self,
        mode: super::admission::ThreadingMode,
    ) {
        debug_assert!(
            !self.threads_admitted(),
            "the mode is fixed before admission"
        );
        self.obarray.lease.0.threading.set(mode);
    }

    /// Whether thread admission has run in this World.
    #[inline]
    pub(crate) fn threads_admitted(&self) -> bool {
        self.tagged_heap.threads_admitted()
    }

    /// Make room for admission to project OWNED variables onto descriptors
    /// of their own, plus the VOID one: arena pages and the issued list. A
    /// refusal changes nothing a reader sees.
    pub(crate) fn reserve_thread_projections(&mut self, owned: usize) -> Result<(), ()> {
        self.obarray
            .lease
            .0
            .thread_projections
            .borrow_mut()
            .try_reserve(owned)
            .map_err(|_| ())
    }

    /// The index the ORDINAL-th next projection this World issues will get.
    pub(crate) fn upcoming_thread_projection(
        &self,
        ordinal: usize,
    ) -> neovm_value::forward::TlsIndex {
        self.obarray
            .lease
            .0
            .thread_projections
            .borrow()
            .upcoming_index(ordinal)
    }

    /// Admission's projection of CELLS, each as its plan says, in one
    /// canonical-changing phase. Allocates nothing once
    /// [`Self::reserve_thread_projections`] covered them.
    pub(crate) fn project_admitted_cells(
        &mut self,
        cells: &[(SymId, neovm_value::symbol::AdmissionPlanCell)],
    ) {
        let world = Arc::clone(&self.obarray.lease.0);
        let mut table = world.thread_projections.borrow_mut();
        self.obarray.with_dispatch_write(|obarray| {
            for &(id, plan) in cells {
                obarray.project_admitted_cell(id, plan, &mut table);
            }
            // Every cell's shape is new: one clock move for the whole
            // admission (PVM step 5a), not one per cell.
            obarray.note_variable_shape_change();
        });
    }

    /// Enter this World's projection scope, so its obarray births symbols
    /// on VOID. Allocates nothing once
    /// `reserve_projection_scope` and the table's reservation ran.
    pub(crate) fn enter_world_projection_scope(&self) {
        let world = &self.obarray.lease.0;
        let void = world.thread_projections.borrow_mut().void_descriptor();
        // SAFETY: the table is this World's, which owns the obarray of this
        // generation and leaves the scope when it drops (`World::drop`).
        unsafe {
            neovm_value::symbol::enter_projection_scope(
                self.obarray.generation(),
                &world.thread_projections,
                void,
            );
        }
    }
}

/// Thread-projection hooks for tests (Phase 0 step 2): no production path
/// projects a variable yet.
#[cfg(any(test, feature = "test-support"))]
impl Context {
    /// Project `id`'s variable through this World's table
    /// (`Obarray::project_thread_variable_for_test`, a redirect change and
    /// so a canonical-changing phase).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn project_thread_variable_for_test(
        &mut self,
        id: SymId,
    ) -> Option<&'static neovm_value::forward::ThreadProjectionDescriptor> {
        // `buffer-undo-list` keeps its storage in the buffer's shared undo
        // state, not a cell; its bindings swap with their owner instead
        // (`owner_mirrors`).
        if id == super::buffer_undo_list_symbol() {
            return None;
        }
        // A Context that can see a projected cell holds an owner slab: the
        // owner-aware variable API's dormant answer relies on it.
        self.ensure_owner_slab();
        let world = Arc::clone(&self.obarray.lease.0);
        let mut table = world.thread_projections.borrow_mut();
        self.obarray
            .with_dispatch_write(|obarray| obarray.project_thread_variable_for_test(id, &mut table))
    }

    /// The projection CELL's header heads, resolved by the World's table.
    pub(crate) fn thread_projection_for_test(
        &self,
        id: SymId,
    ) -> Option<&'static neovm_value::forward::ThreadProjectionDescriptor> {
        let fwd = self.obarray.get_by_id(id)?.forwarded_descriptor()?;
        self.obarray
            .lease
            .0
            .thread_projections
            .borrow()
            .projection(fwd)
    }

    /// How many projections this World's table has issued.
    ///
    /// Copy count. The projection table stays inside the World.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn thread_projection_count_for_test(&self) -> usize {
        self.obarray.lease.0.thread_projections.borrow().len()
    }

    /// Whether this World has allocated a `GreenRuntime` (false while Green is
    /// dormant on the no-thread path).
    #[cfg(test)]
    pub(crate) fn has_green_runtime_for_test(&self) -> bool {
        self.obarray.lease.0.green.borrow().is_some()
    }

    /// Current Baton holder thread, if a Green Baton has been issued.
    #[cfg(test)]
    pub(crate) fn baton_holder_for_test(&self) -> Option<std::thread::ThreadId> {
        self.obarray.lease.0.baton_holder.get()
    }

    /// Number of owner slabs registered in this World's `OwnerSlabRegistry`.
    #[cfg(test)]
    pub(crate) fn owner_slab_count_for_test(&self) -> usize {
        self.obarray.lease.0.owner_slabs.borrow().len_for_test()
    }
}

impl Context {
    #[cold]
    pub(crate) fn shutdown_world(mut self: Box<Self>) -> Result<(), ContextShutdownError> {
        self.finish_concurrent_mark()?;
        // The frontend seams drop while this owner and its heap are still
        // live, as they did when they were this Context's fields; `finish`
        // below reclaims the heap before the World itself drops.
        let seams = self.world_lease().frontend_seams().take();
        drop(seams);
        let closing = self.obarray.closing_lease();
        // Context Drop retracts owner TLS/registries before its views retire.
        drop(self);
        closing.into_exclusive()?.finish()
    }
}

#[cfg(test)]
#[path = "tests/world_storage_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/sole_owner_phase_test.rs"]
mod sole_owner_tests;
