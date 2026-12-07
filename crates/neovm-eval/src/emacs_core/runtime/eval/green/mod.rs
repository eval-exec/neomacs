//! The Green runtime (Phase 0 step 2, round 3d): GNU's Lisp threads as one
//! OS thread per Lisp thread, over one World, one running at a time.
//!
//! A Green World ([`ThreadingMode::Green`](super::ThreadingMode)) starts its
//! runtime at the first `make-thread`. That admits threads (round 3c), then
//! captures what a further owner is built from ([`GreenBootstrap`]) and
//! issues the World's [`Baton`](super::world::Baton). Each Lisp thread then
//! runs on its own OS thread, with its own [`Context`] over the same World
//! views: its own specpdl, handlers and current buffer, and its own owner
//! slab of dynamic bindings. Only the thread holding the Baton runs Lisp.
//!
//! What a further owner shares, copies or starts fresh is the
//! thread-local audit in design-r3.md §11.

mod api;
mod bootstrap;
mod carried;
mod carrier;
pub(crate) mod carrier_tls;
pub(crate) mod condition_wait;
pub mod fd_wait_table;
#[allow(
    dead_code,
    reason = "S2 control service stays dormant until owned host adapters activate"
)]
mod host_service;
mod owner_carried;
mod root_registry;
mod scheduler;
pub(super) mod switch;

#[cfg(any(test, feature = "test-support"))]
pub use api::HostServiceTurnForTest;
pub(crate) use api::mutex_depth_exhausted;
#[doc(hidden)]
pub use api::{green_make_thread, green_world, host_service_turn_active_here};
#[cfg(debug_assertions)]
pub(crate) use bootstrap::debug_assert_native_tables_open;
pub(crate) use bootstrap::{GreenBootstrap, SavedNativeTables};
pub(crate) use carried::{
    SourceWorldCarriers, clear_current_thread_observations_without_ticket,
    restore_current_thread_observations, stash_current_thread_observations,
};
#[doc(hidden)]
pub use fd_wait_table::{
    ClaimOutcome, FdKey, FdOwnerLock, FdWaitEntry, ProcessSelectInterest, WaiterInterest,
};
pub(crate) use host_service::HostRequestKey;
#[doc(hidden)]
pub use host_service::{ParallelTarget, SerialTurnId};
pub(crate) use root_registry::retire_transfer_publication_on_main;
#[doc(hidden)]
pub use scheduler::ThreadKey;
pub(crate) use scheduler::{
    AbortUnstartedOutcome, ConditionId, Control, EraCloseError, Lifecycle, MutexId, OwnerWake,
    ParallelWaitOutcome, QuitClaim, SchedulerIndexInconsistency, SelectClaimRelease, SignalHint,
    Wait,
};
#[doc(hidden)]
pub use switch::{
    FdWaitBlockGuard, GreenSeat, SelectTurn, WaitFdClaimReleaseGuard, WaitReadingDepthGuard,
};
pub(crate) use switch::{WorldSeatParkedRoots, switch_refusal};

use super::admission::AdmissionError;
use super::{Context, ThreadingMode};
use neovm_value::tagged::gc::{CollectorQuiescenceError, FacadeMarkExclusionError};

/// What an in-place carrier-TLS resume did with the four native subr tables
/// ([`Context::reset_carrier_tls_for_resume`]).
///
/// This type replaces the `bool` that used to report the same fact: the
/// clear -> install obligation cannot be dropped because a `Sim` resume hands
/// the [`ClearedNativeTables`] proof to its caller instead of a flag.
#[derive(Debug)]
pub(in crate::emacs_core::eval) enum CarrierTlsResume {
    /// A Green runtime was present and its bootstrap reinstalled the tables
    /// here; the obligation is discharged.
    GreenReinstalled,
    /// No Green runtime (Sim): the owner carried its own saved tables and must
    /// reinstall them, consuming this proof.
    SimNeedsInstall(carrier_tls::ClearedNativeTables),
}

/// Identity of one owner's registered `OwnerSlab` (stable for the life of its
/// `World`, because `OwnerSlabRegistry` retains slabs until World drop).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OwnerSlabId(usize);

impl OwnerSlabId {
    pub(super) fn from_slab(slab: &super::owner_bindings::OwnerSlab) -> Self {
        Self(slab as *const super::owner_bindings::OwnerSlab as usize)
    }
}

/// Which owner currently holds the World's carried TLS and warm
/// `OwnerCarried` state on its OS thread, or whether both are stowed in
/// [`GreenRuntime`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CarriedHolder {
    /// Both `carried` and `owner_carried` are stowed in `GreenRuntime`.
    Stowed,
    /// Held inline by the Context whose `OwnerSlab` has identity `slab` on `thread`.
    Held {
        slab: OwnerSlabId,
        thread: std::thread::ThreadId,
    },
}

/// The World's Green runtime, once started: what further owners are built
/// from, the scheduler, and the state every Lisp thread shares. Held by the
/// World and traced with it.
pub(crate) struct GreenRuntime {
    pub(super) bootstrap: GreenBootstrap,
    pub(super) control: std::sync::Arc<scheduler::Control>,
    /// Each parked thread's private roots (plan-3d §4).
    pub(super) parked: std::cell::RefCell<host_service::WorldRootRegistry>,
    /// A started thread's function until its OS thread runs it.
    pub(super) pending_starts:
        std::cell::RefCell<rustc_hash::FxHashMap<ThreadKey, neovm_value::value::Value>>,
    /// The World's thread-local state while its holder is parked, and
    /// placeholders for it otherwise (`carried`, plan-3w.md section 7).
    pub(super) carried: std::cell::RefCell<carried::CarriedState>,
    /// The warm GNU-global state while its holder is parked
    /// (`owner_carried`, plan-3w.md section 10).
    pub(super) owner_carried: std::cell::RefCell<Option<owner_carried::OwnerCarried>>,
    /// Ownership of `carried` and `owner_carried`: either stowed in this
    /// runtime or held by one specific Context on its OS thread.
    pub(super) carried_holder: std::cell::Cell<CarriedHolder>,
    /// A `kill-emacs` run by another thread, for main to exit with.
    pub(super) exit: std::cell::Cell<Option<super::ShutdownRequest>>,
    /// GNU reports an outgoing owner's failed constant exchange in the next
    /// owner, which has already become current. Scalar identities need no GC
    /// roots. A same-owner reacquire consumes the marker without signalling.
    pub(super) outgoing_constant_error:
        std::cell::Cell<Option<(ThreadKey, neovm_value::intern::SymId)>>,
    /// The bounded carrier OS-thread pool (S-track). Carriers share its
    /// `Arc` while idle; each live slot owns that carrier's join handle.
    /// Visible to the Green module and its children only, matching
    /// `CarrierPool`.
    carriers: carrier::CarrierPool,

    /// The standard case table, one for every thread as in GNU:
    /// `set-standard-case-table` sets it here, and each thread installs it
    /// as it resumes.
    pub(super) standard_case_table: std::cell::Cell<Option<neovm_value::value::Value>>,
    /// Thread IDs admitted to parallel opt-in execution via
    /// `neomacs-make-parallel-thread` (E6-P.4). Stored here rather than on
    /// `ThreadManager` or `Context` to preserve both ABI layout pins; remains
    /// readable after thread exit/`thread-join`.
    pub(crate) parallel_admitted: std::cell::RefCell<rustc_hash::FxHashSet<u64>>,
    /// Live keeper era opened on first opt-in admission (E6-P.4), torn down
    /// cleanly by `green_teardown`.
    pub(crate) live_era:
        std::cell::RefCell<Option<super::parallel_entry::live_admission::LiveEraRuntime>>,
    /// Phase 2 opt-in gate allowing a live parallel era inside a hosted
    /// display/input session (`PARALLEL-IN-HOSTED-r6` §6; deleted wholesale in
    /// Phase 5 alongside `LiveEraOpenError::HostedSession`).
    pub(crate) allow_hosted_parallel_era: std::cell::Cell<bool>,
    /// Test-only observation hook invoked in `try_synthesize_quit_char_for_read_char`
    /// right before the idle-reader quit claim (on r4: between the gate read and
    /// the take). Absent from production layouts. The hook is `Send` so this
    /// test-support field adds no non-`Send` leaf to `Context`'s auto-trait
    /// contract goldens.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) before_quit_claim: std::cell::RefCell<Option<Box<dyn FnMut() + Send>>>,
}

impl std::fmt::Debug for GreenRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GreenRuntime").finish_non_exhaustive()
    }
}

impl GreenRuntime {
    /// The process exit KEY takes on resuming, if any: main exits with a
    /// `kill-emacs` another thread ran, and every other thread ends once
    /// main has ended.
    pub(crate) fn exit_for(
        &self,
        key: ThreadKey,
        control: &scheduler::Control,
    ) -> Option<super::ShutdownRequest> {
        match key {
            ThreadKey::Main => self.exit.take(),
            ThreadKey::Worker(_) => {
                (control.lifecycle() == scheduler::Lifecycle::Closing).then(|| {
                    self.exit.get().unwrap_or(super::ShutdownRequest {
                        exit_code: 0,
                        restart: false,
                    })
                })
            }
        }
    }

    /// Whether the World's carried TLS and warm `OwnerCarried` are currently
    /// stowed in this runtime rather than held inline by a running Context.
    pub(crate) fn carried_is_stowed(&self) -> bool {
        self.carried_holder.get() == CarriedHolder::Stowed
    }

    /// Visit every value the runtime holds. Out of line: the World's trace
    /// reaches it only in a Green World.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn trace_roots(&self, visit: &mut dyn FnMut(neovm_value::value::Value)) {
        self.bootstrap.trace_roots(visit);
        // Parked RootBatches are traced by the heap's transport root table,
        // including compiled operand windows and the pinned source objects.
        for value in self.pending_starts.borrow().values() {
            visit(*value);
        }
        if let Some(table) = self.standard_case_table.get() {
            visit(table);
        }
        if let Some(state) = self.owner_carried.borrow().as_ref() {
            state.trace_roots(visit);
        }
    }

    /// Visit the 7 shared registries held by `self.bootstrap.registries` for a
    /// stopped parallel-era collection, reusing caller-supplied `scratch`.
    /// Kept separate from [`Self::trace_roots`] so serial GC in Green mode
    /// (which already walks the same registries in `gc_pacing.rs`) does not
    /// walk them twice through `Context::trace_owner_slabs`.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn trace_shared_registry_roots(
        &self,
        visit: &mut dyn FnMut(neovm_value::value::Value),
        scratch: &mut Vec<neovm_value::value::Value>,
    ) {
        self.bootstrap.trace_shared_registry_roots(visit, scratch);
    }
}

/// Cold scheduling selection, not a Lisp-visible error. A refused World uses
/// the existing ordinary thread implementation and never issues a Baton.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GreenAdmissionRefusal {
    NativeReadinessUnavailable {
        cause: crate::host_effect::wake::NativeReadinessCause,
    },
}

/// Thread startup additionally requires native readiness. The lower keeper
/// constructor's errors remain unchanged for serial collection/parallel owners.
#[derive(Debug, thiserror::Error)]
pub(crate) enum GreenThreadStartError {
    #[error("green native readiness is unavailable: {0:?}")]
    Admission(GreenAdmissionRefusal),
    #[error(transparent)]
    Runtime(#[from] GreenStartError),
}

/// Why the Green runtime could not start, or a Green operation refused.
#[derive(Debug, thiserror::Error)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum GreenStartError {
    #[error("the World does not run green Lisp threads")]
    NotGreen,
    #[error("green Lisp threads cannot start while garbage collection is inhibited")]
    GcInhibited,
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error(transparent)]
    Collector(#[from] CollectorQuiescenceError),
    #[error(transparent)]
    MarkExclusion(#[from] FacadeMarkExclusionError),
}

impl Context {
    #[cold]
    pub(crate) fn green_admission_readiness(&self) -> Result<(), GreenAdmissionRefusal> {
        self.processes.green_native_readiness().map_err(|cause| {
            self.processes.observe_green_admission_refusal(|cause| {
                let refusal = GreenAdmissionRefusal::NativeReadinessUnavailable { cause };
                tracing::warn!(target: "neovm::green::admission", ?refusal,
                    "Green admission refused; retaining ordinary Lisp threads");
            });
            GreenAdmissionRefusal::NativeReadinessUnavailable { cause }
        })
    }

    /// Start this World's Green runtime from its first owner: admit
    /// threads, capture the bootstrap further owners are built from, and
    /// issue the World's Baton to this thread. Refused unless the World is
    /// Green, no display or input host is attached and
    /// collection is not inhibited.
    #[cold]
    #[inline(never)]
    pub(crate) fn start_green_runtime(&mut self) -> Result<super::world::Baton, GreenStartError> {
        if let Some(refusal) = api::green_start_refusal(self) {
            return Err(refusal);
        }
        if !self.threads_admitted() {
            self.admit_threads()?;
        }
        let main_slab = OwnerSlabId::from_slab(self.ensure_owner_slab());
        let main_thread = std::thread::current().id();
        let bootstrap = GreenBootstrap::capture(self);
        let baton = self.issue_green_baton()?;
        let control: std::sync::Arc<scheduler::Control> = Default::default();
        control.attach_quit_request(self.quit_requested.clone());
        self.processes.set_green_fd_wait_control(Some(&control));
        self.install_green_runtime(Box::new(GreenRuntime {
            bootstrap,
            control,
            parked: std::cell::RefCell::new(host_service::WorldRootRegistry::new(
                self.tagged_heap.heap_identity(),
            )),
            pending_starts: Default::default(),
            exit: Default::default(),
            carried: std::cell::RefCell::new(carried::CarriedState::placeholders()),
            owner_carried: Default::default(),
            carried_holder: std::cell::Cell::new(CarriedHolder::Held {
                slab: main_slab,
                thread: main_thread,
            }),
            standard_case_table: std::cell::Cell::new(self.cached_standard_case_table),
            outgoing_constant_error: std::cell::Cell::new(None),
            carriers: carrier::CarrierPool::new(),
            parallel_admitted: Default::default(),
            live_era: Default::default(),
            allow_hosted_parallel_era: std::cell::Cell::new(
                std::env::var_os("NEOVM_PARALLEL_HOSTED").is_some_and(|v| v == "1" || v == "true"),
            ),
            #[cfg(any(test, feature = "test-support"))]
            before_quit_claim: Default::default(),
        }));
        Ok(baton)
    }

    /// Whether this Context belongs to a Green World whose carried TLS and
    /// warm `OwnerCarried` are not stowed in `GreenRuntime` (i.e., any
    /// `CarriedHolder::Held { .. }` state fails closed; a detached owner cannot
    /// legally hold the World because detaching a holder moves it to `Stowed`).
    ///
    /// Returns `false` for a Sim World (which has no `GreenRuntime`).
    #[cold]
    pub(in crate::emacs_core::eval) fn serial_world_held_elsewhere(&self) -> bool {
        self.green_runtime_ref()
            .as_ref()
            .is_some_and(|runtime| runtime.carried_holder.get() != CarriedHolder::Stowed)
    }

    /// Whether this Context belongs to a Green World whose carried TLS and
    /// warm `OwnerCarried` are currently stowed in `GreenRuntime`.
    ///
    /// Kept un-gated so `debug_assert!` in `reattach_serial_owner` type-checks
    /// in release builds (where `debug_assert!` expands to `if cfg!(...)`).
    #[cold]
    pub(in crate::emacs_core::eval) fn serial_world_is_stowed(&self) -> bool {
        self.green_runtime_ref()
            .as_ref()
            .is_some_and(|runtime| runtime.carried_holder.get() == CarriedHolder::Stowed)
    }

    /// Whether this Context on this OS thread currently holds the Green
    /// World's carried TLS and warm `OwnerCarried`.
    ///
    /// Returns `false` for a Sim World or when the carriers are stowed or held
    /// by another owner/thread.
    #[cold]
    pub(in crate::emacs_core::eval) fn holds_serial_world_here(&self) -> bool {
        let Some(my_slab) = self.owner.slab().map(OwnerSlabId::from_slab) else {
            return false;
        };
        let expected_holder = CarriedHolder::Held {
            slab: my_slab,
            thread: std::thread::current().id(),
        };
        self.green_runtime_ref()
            .as_ref()
            .is_some_and(|runtime| runtime.carried_holder.get() == expected_holder)
    }

    /// Move the World's carried TLS and warm `OwnerCarried` into `GreenRuntime`
    /// during a serial detach, only when this Context on this OS thread
    /// currently holds them.
    ///
    /// Returns `true` if this detach stowed them, or `false` when this is a
    /// Sim World or when the World's carried state is held elsewhere (e.g., an
    /// unparked main) or is already stowed in `GreenRuntime`.
    #[cold]
    pub(in crate::emacs_core::eval) fn stow_serial_world_state(&mut self) -> bool {
        if !self.holds_serial_world_here() {
            return false;
        }
        let warm = owner_carried::OwnerCarried::take(self);
        let runtime = self.green_runtime_ref();
        let runtime = runtime
            .as_ref()
            .expect("a Green runtime was present at the start of this stow");
        {
            let mut slot = runtime.owner_carried.borrow_mut();
            assert!(slot.is_none(), "the warm carrier is in two places");
            *slot = Some(warm);
        }
        runtime.carried.borrow_mut().stow();
        runtime.carried_holder.set(CarriedHolder::Stowed);
        true
    }

    /// Complete a deferred [`carrier_tls::reset_carrier_tls`] for an existing
    /// `Context` resuming in place on this OS thread: clear the deferred
    /// caches, pre-reserve the thread-local intern cache, and reinstall the
    /// four startup native subr tables (`GLOBAL_SUBR_TABLE`,
    /// `INLINE_SUBR_TABLE`, `SUBR_LEAVES`, `STATIC_SUBR_OBJECTS`) from
    /// `GreenRuntime::bootstrap` (matching [`Self::new_green_owner_with_turn`]
    /// and [`Self::new_unseated_serial_owner`]).
    ///
    /// The clear -> install obligation is carried in the return value, never in
    /// a bool a caller can forget: a Green runtime reinstalls here
    /// ([`CarrierTlsResume::GreenReinstalled`]); a Sim `Context` has no
    /// bootstrap, so it hands the [`ClearedNativeTables`] proof to the caller,
    /// whose only way to reinstall is to consume it with
    /// `SavedNativeTables::install`.
    #[cold]
    #[inline(never)]
    pub(in crate::emacs_core::eval) fn reset_carrier_tls_for_resume(&self) -> CarrierTlsResume {
        let cleared = carrier_tls::reset_carrier_tls();
        neovm_value::intern::prepare_thread_symbol_caches();
        let runtime = self.green_runtime_ref();
        if let Some(runtime) = runtime.as_ref() {
            runtime.bootstrap.reinstall_native_tables(cleared);
            CarrierTlsResume::GreenReinstalled
        } else {
            CarrierTlsResume::SimNeedsInstall(cleared)
        }
    }

    /// Same-OS-thread, same-Context, same-World fast reattach: keep the
    /// immutable startup native subr tables and GC-epoch-valid caches intact,
    /// invalidating only cross-thread-mutable caches. Caller must have already
    /// verified the fail-closed fast-reattach guard (exact carrier identity,
    /// shared Green World, unchanged `gc_collections()`, and populated native
    /// subr tables).
    #[cold]
    #[inline(never)]
    pub(in crate::emacs_core::eval) fn reset_carrier_tls_for_fast_reattach(&self) {
        carrier_tls::reset_same_world_mutable_caches();
    }

    /// Acquire the World's stowed carried TLS and warm `OwnerCarried` onto this
    /// Context and OS thread during a serial reattach, before `resume_owner`
    /// (matching Green's resume order in `switch.rs`).
    ///
    /// Callers check [`Self::serial_world_held_elsewhere`] first, so a Green
    /// World always arrives here with `CarriedHolder::Stowed`; a Sim World has
    /// no runtime and skips.
    #[cold]
    pub(in crate::emacs_core::eval) fn unstow_serial_world_state(&mut self) {
        let stowed = self
            .green_runtime_ref()
            .as_ref()
            .is_some_and(|runtime| runtime.carried_holder.get() == CarriedHolder::Stowed);
        if !stowed {
            return;
        }
        let my_slab = OwnerSlabId::from_slab(self.ensure_owner_slab());
        let warm = {
            let runtime = self.green_runtime_ref();
            let Some(runtime) = runtime.as_ref() else {
                return;
            };
            if runtime.carried_holder.get() != CarriedHolder::Stowed {
                return;
            }
            runtime.carried.borrow_mut().unstow();
            let warm = runtime.owner_carried.borrow_mut().take();
            runtime.carried_holder.set(CarriedHolder::Held {
                slab: my_slab,
                thread: std::thread::current().id(),
            });
            warm
        };
        if let Some(warm) = warm {
            warm.put(self);
        }
    }

    /// `(carried holds the world, warm carrier is stowed)`. `None` when this
    /// World has no Green runtime. The serial detach's row reads it.
    #[cfg(test)]
    pub(crate) fn serial_world_parked_for_test(&self) -> Option<(bool, bool)> {
        let runtime = self.green_runtime_ref();
        let runtime = runtime.as_ref()?;
        Some((
            runtime.carried.borrow().holds_world(),
            runtime.owner_carried.borrow().is_some(),
        ))
    }

    /// A further owner of the World BATON belongs to, on this OS thread,
    /// which holds the Baton: its own execution state over the World's
    /// views, starting in the creator's current buffer, with the World's
    /// canonical registries and the startup subr tables.
    #[cold]
    #[inline(never)]
    pub(crate) fn new_green_owner(baton: &super::world::Baton) -> Context {
        let (seed, current, case_table) = {
            let runtime = baton.green_runtime();
            let bootstrap = &runtime
                .as_ref()
                .expect("a started Green runtime issued this Baton")
                .bootstrap;
            bootstrap.install_native_tables();
            (
                bootstrap.seed(),
                bootstrap.current_buffer,
                runtime
                    .as_ref()
                    .and_then(|runtime| runtime.standard_case_table.get()),
            )
        };
        let views = baton.owner_views(current);
        Self::assemble_green_owner(views, seed, case_table)
    }

    /// [`Self::new_green_owner`] for a carrier whose prologue already ran
    /// [`carrier_tls::reset_carrier_tls`]: the returned proof is the only way
    /// to reinstall the tables, so this constructor cannot be called with an
    /// unmet obligation. Reaching the plain constructor with a token in hand
    /// would drop it and trip the fence.
    #[cold]
    #[inline(never)]
    pub(crate) fn new_green_owner_after_carrier_reset(
        baton: &super::world::Baton,
        cleared: carrier_tls::ClearedNativeTables,
    ) -> Context {
        let (seed, current, case_table) = {
            let runtime = baton.green_runtime();
            let bootstrap = &runtime
                .as_ref()
                .expect("a started Green runtime issued this Baton")
                .bootstrap;
            bootstrap.reinstall_native_tables(cleared);
            (
                bootstrap.seed(),
                bootstrap.current_buffer,
                runtime
                    .as_ref()
                    .and_then(|runtime| runtime.standard_case_table.get()),
            )
        };
        let views = baton.owner_views(current);
        Self::assemble_green_owner(views, seed, case_table)
    }

    /// A further owner of the World TURN belongs to, on this OS thread,
    /// under either a `Solo(Baton)` or an active `Era` `WorldTurn`.
    #[cold]
    #[inline(never)]
    pub(crate) fn new_green_owner_with_turn(turn: &super::world::TurnRight) -> Context {
        let (seed, current, case_table) = {
            let runtime = turn.green_runtime();
            let bootstrap = &runtime
                .as_ref()
                .expect("a started Green runtime issued this turn right")
                .bootstrap;
            bootstrap.install_native_tables();
            (
                bootstrap.seed(),
                bootstrap.current_buffer,
                runtime
                    .as_ref()
                    .and_then(|runtime| runtime.standard_case_table.get()),
            )
        };
        let views = turn.owner_views(current);
        Self::assemble_green_owner(views, seed, case_table)
    }

    /// [`Self::new_green_owner_with_turn`] for a reused carrier whose prologue
    /// already cleared the native subr tables; see
    /// [`Self::new_green_owner_after_carrier_reset`].
    #[cold]
    #[inline(never)]
    pub(crate) fn new_green_owner_with_turn_after_carrier_reset(
        turn: &super::world::TurnRight,
        cleared: carrier_tls::ClearedNativeTables,
    ) -> Context {
        let (seed, current, case_table) = {
            let runtime = turn.green_runtime();
            let bootstrap = &runtime
                .as_ref()
                .expect("a started Green runtime issued this turn right")
                .bootstrap;
            bootstrap.reinstall_native_tables(cleared);
            (
                bootstrap.seed(),
                bootstrap.current_buffer,
                runtime
                    .as_ref()
                    .and_then(|runtime| runtime.standard_case_table.get()),
            )
        };
        let views = turn.owner_views(current);
        Self::assemble_green_owner(views, seed, case_table)
    }

    /// Build an unseated same-World `Context` for an admitted opt-in parallel
    /// owner while holding its first keeper-lent `SerialSeat` (E6-P.4).
    ///
    /// Installs no `GreenSeat` so `SerialHost::detach` accepts it, and keeps
    /// its own dynamic-module registry handle so dropping the dormant owner
    /// never retires the shared World's registry.
    #[cold]
    #[inline(never)]
    pub(crate) fn new_unseated_serial_owner(
        handle: &super::world::EraWorldHandle,
        seat: &super::parallel_entry::serial_ticket::SerialDestination,
    ) -> Self {
        neovm_value::intern::prepare_thread_symbol_caches();
        let (seed, current, case_table) = {
            let runtime = handle.green_runtime_under_serial_seat(seat);
            let runtime = runtime
                .as_ref()
                .expect("live parallel era has a started GreenRuntime");
            runtime.bootstrap.install_native_tables();
            (
                runtime.bootstrap.seed(),
                runtime.bootstrap.current_buffer,
                runtime.standard_case_table.get(),
            )
        };
        let mut views = handle.owner_views_under_serial_seat(seat, current);
        views.tagged_heap.install_tagged_heap();
        // Parallel owner OS threads own ONE ReclaimParticipant (created on
        // their `Mutator` and lent to this Context only while attached to a
        // serial turn), never a second Main-role participant (Item 4).
        let mut owner =
            Context::assemble_without_reclaim(views, seed, super::ContextRole::ParallelOwner);
        owner.dynamic_module_registry =
            super::data::dynamic_module_registry::DynamicModuleRegistryHandle::new(Vec::new());
        owner.cached_standard_case_table = case_table;
        owner.gc_count = owner.tagged_heap.gc_collections() as u64;
        owner.ensure_owner_slab();
        owner.setup_thread_locals();
        owner.republish_owner_mirrors();
        owner.unstow_serial_world_state();
        // Adopt all 5 World frontend seams at construction (strictly AFTER
        // `unstow_serial_world_state` sets `CarriedHolder::Held` so
        // `world_held_here()` holds) so hosted parallel owners see the same
        // frontend hooks as Green Baton owners (`PARALLEL-IN-HOSTED-r6` §2.4).
        owner.adopt_frontend_seams_at_construction();
        owner
    }

    #[cold]
    #[inline(never)]
    fn assemble_green_owner(
        mut views: super::world::ReadyWorld,
        seed: super::construct::ExecutionSeed,
        case_table: Option<neovm_value::value::Value>,
    ) -> Context {
        // The job prologue restored the World's carried state before this
        // call (the carrier reset and `unstow_carried_state` run in
        // `run_carrier_job`). This owner is about to run on this OS thread;
        // reserve the dense SymId cache once instead of regrowing it from
        // empty.
        neovm_value::intern::prepare_thread_symbol_caches();
        views.tagged_heap.install_tagged_heap();
        let mut owner = Context::assemble_with_role(views, seed, super::ContextRole::Green);
        owner.cached_standard_case_table = case_table;
        owner.gc_count = owner.tagged_heap.gc_collections() as u64;
        owner.ensure_owner_slab();
        debug_assert!(
            owner.green_seat().is_none(),
            "a newly assembled Green owner holds no seat"
        );
        owner.setup_thread_locals();
        owner.republish_owner_mirrors();
        // The World's frontend seams: this owner's redisplay and display
        // queries run here, on its own thread, under the Baton (R4).
        owner.adopt_frontend_seams_at_construction();
        owner
    }

    /// Retire a further owner on its own OS thread, holding the Baton: its
    /// thread-local installations go; the World's shared registries stay
    /// (a Context's drop clears its dynamic-module registry, which a
    /// further owner shares with the rest of the World).
    #[cold]
    #[inline(never)]
    pub(crate) fn retire_green_owner(mut self) {
        self.dynamic_module_registry =
            super::data::dynamic_module_registry::DynamicModuleRegistryHandle::new(Vec::new());
        drop(self);
    }
}

#[cfg(any(test, feature = "test-support"))]
fn main_native_wait_observation(
    event: scheduler::MainNativeWaitEvent,
) -> super::MainNativeWaitObservation {
    match event {
        scheduler::MainNativeWaitEvent::Released => super::MainNativeWaitObservation::Released,
        scheduler::MainNativeWaitEvent::PhysicalBlockEntered => {
            super::MainNativeWaitObservation::PhysicalBlockEntered
        }
        scheduler::MainNativeWaitEvent::PhysicalBlockReturned => {
            super::MainNativeWaitObservation::PhysicalBlockReturned
        }
        scheduler::MainNativeWaitEvent::Reacquired => super::MainNativeWaitObservation::Reacquired,
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Context {
    /// Copied owner-park count. The registry stays inside Green.
    pub(crate) fn parked_owner_len_for_test(&self) -> usize {
        self.with_green_runtime(|runtime| runtime.parked.borrow().len())
    }

    /// Whether every parked owner and host record is gone.
    pub(crate) fn parked_owners_empty_for_test(&self) -> bool {
        self.with_green_runtime(|runtime| runtime.parked.borrow().is_empty())
    }

    /// Whether main's owner batch is parked.
    pub(crate) fn parked_contains_main_for_test(&self) -> bool {
        self.with_green_runtime(|runtime| runtime.parked.borrow().contains_key(&ThreadKey::Main))
    }

    /// Park this owner as runnable. `Wait` stays crate-private.
    pub(crate) fn green_park_runnable_for_test(&mut self) -> Result<(), super::Flow> {
        self.green_park(Wait::Runnable)
    }

    /// Start Green threads. The start-error enum stays crate-private.
    pub(crate) fn start_green_threads_for_test(&mut self) -> Result<(), String> {
        self.start_green_threads()
            .map_err(|error| error.to_string())
    }

    /// Copied main-native wait log. The scheduler vec stays crate-private.
    pub(crate) fn main_native_wait_events_for_test(&self) -> Vec<super::MainNativeWaitObservation> {
        self.with_green_runtime(|runtime| {
            runtime
                .control
                .main_native_events_for_test()
                .into_iter()
                .map(main_native_wait_observation)
                .collect()
        })
    }

    /// The next served requester is queued rather than resumed at once, so a
    /// runnable main runs first (test-only, S3b.1 hop-roots).
    pub(crate) fn hold_next_served_requester_for_test(&self) {
        self.with_green_runtime(|runtime| runtime.control.hold_next_served_requester_for_test())
    }

    /// Defer `MainJob` dispatch until at least `min_queued` `MainJob` requests
    /// are concurrently queued in `Reserved` (test-only, S3b.3 R1).
    pub(crate) fn defer_main_job_until_queued_for_test(&self, min_queued: usize) {
        self.with_green_runtime(|runtime| {
            runtime
                .control
                .defer_main_job_until_queued_for_test(min_queued)
        })
    }

    /// Host requests main has started to serve in this World (test-only).
    pub(crate) fn served_host_calls_for_test(&self) -> u64 {
        self.with_green_runtime(|runtime| runtime.parked.borrow_mut().services.served_host_calls())
    }

    /// The next host request a worker routes to main settles with a quit
    /// (QUIT) or a closed host instead of running its host half.
    pub(crate) fn interrupt_next_host_call_for_test(&self, quit: bool) {
        use crate::host_effect::native_outcome::{CancelReason, NativeOutcome};
        let outcome = if quit {
            NativeOutcome::Interrupted(CancelReason::TargetQuit)
        } else {
            NativeOutcome::HostClosed
        };
        self.with_green_runtime(|runtime| {
            runtime
                .parked
                .borrow_mut()
                .services
                .interrupt_next_host_call(outcome)
        });
    }

    /// Install the fixture GC handshake and forward the worker thread id.
    ///
    /// The completion sender stored on the service stays the private
    /// `FixtureGcCompleted` channel. This helper forwards only the worker id
    /// the re-homed test compares.
    pub(crate) fn install_host_fixture_completion_for_test(
        &self,
        sender: std::sync::mpsc::Sender<std::thread::ThreadId>,
        count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let (inner, incoming) = std::sync::mpsc::channel();
        self.with_green_runtime(|runtime| {
            runtime
                .parked
                .borrow_mut()
                .services
                .install_fixture_completion(inner, count);
        });
        std::thread::spawn(move || {
            if let Ok(completed) = incoming.recv() {
                let _ = sender.send(completed.worker);
            }
        });
    }

    /// Finish the fixture GC the same way the host-service primitive does.
    /// A stage error becomes the same `error` signal the eval test built.
    pub(crate) fn finish_host_fixture_gc_for_test(&self) -> Result<(), super::Flow> {
        self.with_green_runtime(|runtime| runtime.parked.borrow_mut().services.finish_fixture_gc())
            .map_err(|error| {
                neovm_value::error::signal(
                    "error",
                    vec![neovm_value::value::Value::string(error.to_string())],
                )
            })
    }
}

#[cfg(test)]
pub(crate) struct TestGreenBootstrap {
    bootstrap: GreenBootstrap,
    standard_case_table: Option<neovm_value::value::Value>,
}

// SAFETY: test-only fixture transfer across the `keeper_serve` spawn edge while
// the closed World is escrowed in `PreparedEraStart`.
#[cfg(test)]
unsafe impl Send for TestGreenBootstrap {}

#[cfg(test)]
impl GreenRuntime {
    pub(crate) fn new_stowed_for_test(
        heap: neovm_value::tagged::gc::HeapIdentity,
        captured: TestGreenBootstrap,
    ) -> Box<Self> {
        Box::new(Self {
            bootstrap: captured.bootstrap,
            control: Default::default(),
            parked: std::cell::RefCell::new(host_service::WorldRootRegistry::new(heap)),
            pending_starts: Default::default(),
            exit: Default::default(),
            carried: std::cell::RefCell::new(carried::CarriedState::placeholders()),
            owner_carried: Default::default(),
            carried_holder: std::cell::Cell::new(CarriedHolder::Stowed),
            standard_case_table: std::cell::Cell::new(captured.standard_case_table),
            outgoing_constant_error: std::cell::Cell::new(None),
            carriers: carrier::CarrierPool::new(),
            parallel_admitted: Default::default(),
            live_era: Default::default(),
            allow_hosted_parallel_era: std::cell::Cell::new(
                std::env::var_os("NEOVM_PARALLEL_HOSTED").is_some_and(|v| v == "1" || v == "true"),
            ),
            #[cfg(any(test, feature = "test-support"))]
            before_quit_claim: Default::default(),
        })
    }

    pub(crate) fn parked_is_empty_for_test(&self) -> bool {
        self.parked.borrow().is_empty()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Context {
    /// Test-only: install a hook invoked in `try_synthesize_quit_char_for_read_char`
    /// right before the idle-reader quit claim.
    #[doc(hidden)]
    pub fn set_before_quit_claim_for_test(&mut self, hook: Option<Box<dyn FnMut() + Send>>) {
        if self.green_runtime_started() {
            self.with_green_runtime(|runtime| {
                *runtime.before_quit_claim.borrow_mut() = hook;
            });
        }
    }

    pub(crate) fn run_before_quit_claim_for_test(&mut self) {
        if !self.green_runtime_started() {
            return;
        }
        let hook = self.with_green_runtime(|runtime| runtime.before_quit_claim.borrow_mut().take());
        if let Some(mut hook) = hook {
            hook();
            self.with_green_runtime(|runtime| {
                let mut slot = runtime.before_quit_claim.borrow_mut();
                if slot.is_none() {
                    *slot = Some(hook);
                }
            });
        }
    }
}

#[cfg(test)]
impl Context {
    /// Capture bootstrap metadata from a serial source Context before
    /// `close(source).prepare_era()`, leaving `world.green` unset so A5 legacy
    /// root capture continues to refuse pre-existing Green runtimes.
    pub(crate) fn capture_green_bootstrap_for_test(&self) -> TestGreenBootstrap {
        TestGreenBootstrap {
            bootstrap: GreenBootstrap::capture(self),
            standard_case_table: self.cached_standard_case_table,
        }
    }

    /// Build and seat a Green worker Context over an already-open era's
    /// `World` without holding the `Baton` inline (the keeper holds it).
    /// Callers must serialize construction against the era's World turns.
    pub(crate) fn new_seated_era_worker_for_test(
        handle: &super::world::TestBatonWorldHandle,
        worker_id: u64,
    ) -> Self {
        neovm_value::intern::prepare_thread_symbol_caches();
        let (seed, current, case_table, control) = {
            let runtime = handle.green_runtime_for_test();
            let runtime = runtime
                .as_ref()
                .expect("era test installs GreenRuntime before spawning seated worker");
            runtime.bootstrap.install_native_tables();
            (
                runtime.bootstrap.seed(),
                runtime.bootstrap.current_buffer,
                runtime.standard_case_table.get(),
                std::sync::Arc::clone(&runtime.control),
            )
        };
        let mut views = handle.owner_views_for_test(current);
        views.tagged_heap.install_tagged_heap();
        let mut owner = Context::assemble_with_role(views, seed, super::ContextRole::Green);
        owner.cached_standard_case_table = case_table;
        owner.gc_count = owner.tagged_heap.gc_collections() as u64;
        owner.ensure_owner_slab();
        owner.setup_thread_locals();
        owner.republish_owner_mirrors();
        let key = ThreadKey::Worker(
            std::num::NonZeroU64::new(worker_id).expect("worker_id must be nonzero"),
        );
        let (_tx, rx) = std::sync::mpsc::channel();
        owner.take_green_seat_without_baton_for_test(key, control, rx);
        owner.unstow_serial_world_state();
        owner
    }

    /// Test-only: construct a seated `ThreadKey::Main` `Context` inside an
    /// already-open live `KeeperEra` fixture, installing its `SelectHandleToken`
    /// and seating it with the initial keeper-lent `TurnRight::Era`.
    pub(crate) fn new_seated_era_main_for_test(
        handle: &super::world::TestBatonWorldHandle,
        mut initial_turn: super::world::TurnRight,
    ) -> Self {
        initial_turn.clear_stowed_for_return();
        initial_turn.enter();
        neovm_value::intern::prepare_thread_symbol_caches();
        let (seed, current, case_table, control) = {
            let runtime = handle.green_runtime_for_test();
            let runtime = runtime
                .as_ref()
                .expect("era test installs GreenRuntime before spawning seated main");
            runtime.bootstrap.install_native_tables();
            (
                runtime.bootstrap.seed(),
                runtime.bootstrap.current_buffer,
                runtime.standard_case_table.get(),
                std::sync::Arc::clone(&runtime.control),
            )
        };
        let mut views = handle.owner_views_for_test(current);
        views.tagged_heap.install_tagged_heap();
        let mut owner = Context::assemble(views, seed);
        owner.cached_standard_case_table = case_table;
        owner.gc_count = owner.tagged_heap.gc_collections() as u64;
        owner.ensure_owner_slab();
        owner.setup_thread_locals();
        owner.republish_owner_mirrors();
        control.install_select(crate::emacs_core::eval::process_hooks::select_handle(
            &mut owner,
        ));
        owner.processes.set_green_fd_wait_control(Some(&control));
        let receiver = control.register_main();
        owner.take_green_seat(ThreadKey::Main, control, receiver, initial_turn);
        owner.unstow_serial_world_state();
        owner
    }

    /// Build an unseated same-World `Context` over an already-open era's
    /// `World` for `SerialHost` / `SerialTurn` testing (L6.7c). Unlike
    /// [`Self::new_seated_era_worker_for_test`], this installs NO `GreenSeat`
    /// so `SerialHost::detach` accepts it, and replaces its dynamic-module
    /// registry handle so dropping the dormant owner does not retire the
    /// shared World's registry.
    pub(crate) fn new_unseated_serial_owner_for_test(
        handle: &super::world::TestBatonWorldHandle,
    ) -> Self {
        neovm_value::intern::prepare_thread_symbol_caches();
        let (seed, current, case_table) = {
            let runtime = handle.green_runtime_for_test();
            let runtime = runtime
                .as_ref()
                .expect("era test installs GreenRuntime before spawning serial owner");
            runtime.bootstrap.install_native_tables();
            (
                runtime.bootstrap.seed(),
                runtime.bootstrap.current_buffer,
                runtime.standard_case_table.get(),
            )
        };
        let mut views = handle.owner_views_for_test(current);
        views.tagged_heap.install_tagged_heap();
        let mut owner = Context::assemble_with_role(views, seed, super::ContextRole::ParallelOwner);
        owner.dynamic_module_registry =
            super::data::dynamic_module_registry::DynamicModuleRegistryHandle::new(Vec::new());
        owner.cached_standard_case_table = case_table;
        owner.gc_count = owner.tagged_heap.gc_collections() as u64;
        owner.ensure_owner_slab();
        owner.setup_thread_locals();
        owner.republish_owner_mirrors();
        owner.unstow_serial_world_state();
        // Adopt all 5 World frontend seams at construction (strictly AFTER
        // `unstow_serial_world_state` sets `CarriedHolder::Held` so
        // `world_held_here()` holds) so hosted parallel owners see the same
        // frontend hooks as Green Baton owners (`PARALLEL-IN-HOSTED-r6` §2.4).
        owner.adopt_frontend_seams_at_construction();
        owner
    }
    /// Seat this main owner with an already-issued Baton (after
    /// `start_green_runtime`), keeping `scheduler::Wake` inside Green.
    pub(crate) fn seat_green_main_for_test(&mut self, baton: super::world::Baton) {
        let control = self.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let receiver = control.register_main();
        self.take_green_seat(ThreadKey::Main, control, receiver, baton.into());
    }

    /// Carrier pool `(slot count, join-handle count)`.
    ///
    /// `cfg(test)` only. The test-support build does not call it, and
    /// `CarrierPool::counts_for_test` is not part of that feature.
    pub(crate) fn carrier_pool_counts_for_test(&self) -> (usize, usize) {
        self.with_green_runtime(|runtime| runtime.carriers.counts_for_test())
    }
}

#[cfg(test)]
#[path = "../tests/green_owner_test.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/green_switch_test.rs"]
mod switch_tests;

#[cfg(test)]
#[path = "../tests/green_p15_completion_test.rs"]
mod p15_completion_tests;

#[cfg(test)]
#[path = "../tests/carrier_pool_test.rs"]
mod carrier_pool_tests;

#[cfg(all(test, feature = "perf-probes"))]
#[path = "../tests/baton_cost_micro_test.rs"]
mod baton_cost_micro_tests;

// This child bounds its virtual address space through Linux /proc and
// setrlimit; portable refusal injection lives in the GC unit-test family.
#[cfg(all(test, target_os = "linux"))]
#[path = "../tests/collector_spawn_failure_test.rs"]
mod collector_spawn_failure_tests;

#[cfg(test)]
#[path = "../tests/green_spawn_refusal_test.rs"]
mod spawn_refusal_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "../tests/green_spawn_failure_test.rs"]
mod spawn_failure_tests;

#[cfg(test)]
#[path = "../tests/green_thread_retirement_test.rs"]
mod thread_retirement_tests;

#[cfg(test)]
#[path = "../tests/green_parked_root_equivalence_test.rs"]
mod parked_root_equivalence_tests;

#[cfg(test)]
#[path = "../tests/green_root_lifecycle_test.rs"]
mod root_lifecycle_tests;

#[cfg(all(test, feature = "jit"))]
#[path = "../tests/green_jit_switch_test.rs"]
mod jit_switch_tests;

#[cfg(all(test, feature = "jit"))]
#[path = "../tests/green_jit_inline2_test.rs"]
mod jit_inline2_tests;

#[cfg(test)]
#[path = "../tests/green_signal_depth_test.rs"]
mod signal_depth_tests;

#[cfg(test)]
#[path = "../tests/green_host_refusal_test.rs"]
mod host_refusal_tests;

#[cfg(test)]
#[path = "../tests/green_gc_inhibit_dispatch_test.rs"]
mod gc_inhibit_dispatch_tests;

// Approved private fixtures; core supplies the canonical runtime factory.
#[cfg(feature = "test-support")]
#[path = "../tests/green_switch_class_b_driver.rs"]
mod green_switch_class_b_driver;
#[cfg(feature = "test-support")]
pub(crate) use green_switch_class_b_driver::run_a_sim_worlds_waits_never_slice_fixture;
#[cfg(feature = "test-support")]
pub(crate) use green_switch_class_b_driver::run_fd_readiness_wakes_a_green_select_while_a_peer_yields_fixture;
