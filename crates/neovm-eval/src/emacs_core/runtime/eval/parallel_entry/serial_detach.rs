//! L6.4, the suspend half (SERIAL-TURN-CONTEXT r1 point 3, E5.1-TYPES §2
//! `end`): the typed proofs that a serial turn took its owner off this OS
//! thread, and the one way back onto it.
//!
//! Detachment first refuses, in release builds too, when this Context holds a
//! Green thread seat (`HostRefusal::Seated`), or unless this Context's own
//! heap is the one installed on the thread (`HostRefusal::NotInstalled`): a
//! Context swapped into the turn would otherwise take down the live Context's
//! TLS. It then runs in a fixed order:
//! 1. the owner's host bindings swap out (`park_owner`, GNU's
//!    `unbind_for_thread_switch`, src/thread.c:95-99). This writes buffer
//!    storage, so the heap must still be installed;
//! 2. when a Green runtime exists and this Context on this OS thread currently
//!    holds the World's carried state and warm carrier, both leave this thread
//!    into `GreenRuntime` (`stow_serial_world_state`). A Sim World, or a
//!    further owner whose World carriers are held elsewhere or already stowed,
//!    skips and records `DetachedWorldCarriers::NotStowed`;
//! 3. any open bump-allocation regions on this Context's heap are closed
//!    (`close_alloc_regions`, L6.7c (b)), so the next keeper stop or collection
//!    never meets `ImageError::RegionsOpen`;
//! 4. the carrier TLS goes down (`park_carrier_tls`): the heap slot, its
//!    hot-path mirrors and every heap-pointer record are null, so a
//!    collection while the owner is detached cannot meet a stale pointer on
//!    this thread.
//!
//! Reattachment reverses it in Green's order (`green/switch.rs`). It first
//! refuses, in release builds too, when this thread already has a heap
//! installed: one ACTIVE Context per OS thread, any number dormant. It then:
//! 1. clears the deferred caches (`reset_carrier_tls`), as a reused Green
//!    carrier does, before restoring carried TLS so `value` and
//!    `collection_reads` resets cannot clobber restored counters;
//! 2. acquires the World's carried TLS and warm `OwnerCarried` when they are
//!    stowed in `GreenRuntime` (`unstow_serial_world_state`);
//! 3. reinstalls the owner's TLS and swaps its host bindings back in
//!    (`resume_owner`), so terminal reconciliation and display-variable
//!    swap-in invalidations land on the restored World state rather than
//!    placeholders.
//!
//! Scope: [`DetachedTls`] covers the carrier's heap-pointer TLS only.
//! A serial owner is not entered on the thread manager and is not a
//! mutator-census entry, so this detach removes nothing from those rosters.
//! The World's owner slab stays registered: `trace_owner_slabs` traces every
//! owner whether or not it is running. A later activation that registers
//! this Context on either roster removes it in this same detach, before the
//! detach returns.
//!
//! The proofs are `!Send`: each one is a fact about this OS thread. They are
//! produced together and consumed together, so a half-detached owner cannot
//! exist, and a panic between these steps aborts the process. Only
//! [`SerialHost`] reaches the two steps, and only `OwnerSerialState` can call
//! it, so a proof always lies beside its own Context in that state's
//! `DormantContext`. It is dropped only together with that Context, and
//! dropping a dormant Context is ordinary teardown.

use super::super::Context;
use super::super::ParkedOwner;
use super::super::green::SavedNativeTables;
use super::super::green::carrier_tls::park_carrier_tls;
use super::serial_turn::{HostTransition, SerialHost};
use std::marker::PhantomData;

/// The owner's in-place buffer bindings are out of shared host storage.
#[must_use = "a detached owner returns only through `SerialHost::reattach`"]
#[derive(Debug)]
pub(crate) struct DetachedHostBindings {
    parked: ParkedOwner,
}

/// This OS thread's carrier heap-pointer TLS names no heap.
#[must_use = "a detached owner returns only through `SerialHost::reattach`"]
#[derive(Debug)]
pub(crate) struct DetachedTls {
    _thread: PhantomData<*const ()>,
}

/// Whether this detachment stowed the World's carried TLS and warm
/// `OwnerCarried` into `GreenRuntime`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DetachedWorldCarriers {
    /// Sim World, or this Context did not hold the World's carried state when
    /// it detached (either held on another thread or already stowed).
    NotStowed,
    /// This Context held the World's carried TLS and warm `OwnerCarried` on
    /// this OS thread, and this detach stowed both into `GreenRuntime`.
    Stowed,
}

static NEXT_SERIAL_PARK_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_serial_park_id() -> std::num::NonZeroU64 {
    let id = NEXT_SERIAL_PARK_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::num::NonZeroU64::new(id).expect("serial park id counter exhausted")
}

/// Ownership of a serial-turn parked `RootBatchLease` across a mid-turn keeper
/// collection (L6.7c (c) F4):
/// - On a Green World, the lease is stored inside `GreenRuntime::parked`
///   under a unique key so an abnormal owner unwind never triggers
///   `RootBatchLease::drop`'s `std::mem::forget`; `GreenRuntime::finish_terminated_roots`
///   retires any remaining lease cleanly at World teardown.
/// - On a non-Green Sim era without a `GreenRuntime`, the lease stays inline
///   and dropping it unretired aborts fail-closed (matching Q3).
#[derive(Debug)]
enum SerialParkedLease {
    Green(std::num::NonZeroU64),
    Inline(Option<neovm_value::tagged::transport::RootBatchLease>),
}

impl Drop for SerialParkedLease {
    fn drop(&mut self) {
        if let Self::Inline(Some(_)) = self {
            tracing::error!(
                "non-Green serial-turn parked RootBatchLease dropped unretired without a GreenRuntime; aborting fail-closed (L6.7c (c) Q3/F4)"
            );
            std::process::abort();
        }
    }
}

/// Parked private roots published across a mid-turn keeper collection
/// (L6.7c (c)), kept beside `DetachedOwner` so reattach restores JIT pins
/// and retires the `RootBatchLease` under Q2 in exact reverse order.
#[derive(Debug)]
struct SerialParkedRoots {
    lease: SerialParkedLease,
    #[cfg(feature = "jit")]
    jit: crate::emacs_core::jit::green_owner::ParkedJit,
}

#[cfg(any(debug_assertions, test))]
thread_local! {
    /// Nesting depth of authorized drops of a shared-World
    /// `OwnerSerialState<Context, _>` (entered via
    /// `serial_park::drop_under_ticket(&LocalSerialOwner, ...)` or the
    /// explicit `#[cfg(test)]` single-threaded/post-drain opt-out).
    static AUTHORIZED_SHARED_OWNER_DROP_DEPTH: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// Drop guard embedded in [`DetachedOwner`] for shared-World (Green/era)
/// owners. Disarmed on [`Context::reattach_serial_owner`]; if a dormant
/// shared-World `OwnerSerialState<Context, _>` is dropped without holding a
/// serial ticket witness (`&LocalSerialOwner` via
/// `serial_park::drop_under_ticket` / `give_back_initial_seat_releasing` /
/// `HeldReleaseTicket::give_back_releasing` /
/// `retire_dormant_state_under_ticket_for_test`), debug and test builds panic
/// immediately rather than silently racing `ObservationWorld`'s non-atomic
/// `Rc` refcount with another owner's reattach.
#[derive(Debug)]
struct SharedOwnerDropGuard {
    #[cfg(any(debug_assertions, test))]
    armed: bool,
}

impl SharedOwnerDropGuard {
    #[inline]
    fn new(shared_world: bool) -> Self {
        #[cfg(not(any(debug_assertions, test)))]
        let _ = shared_world;
        Self {
            #[cfg(any(debug_assertions, test))]
            armed: shared_world,
        }
    }

    #[inline]
    fn disarm(mut self) {
        #[cfg(any(debug_assertions, test))]
        {
            self.armed = false;
        }
        std::mem::forget(self);
    }
}

#[cfg(any(debug_assertions, test))]
impl Drop for SharedOwnerDropGuard {
    fn drop(&mut self) {
        if !self.armed || std::thread::panicking() {
            return;
        }
        let authorized = AUTHORIZED_SHARED_OWNER_DROP_DEPTH.with(|d| d.get() > 0);
        assert!(
            authorized,
            "shared-World OwnerSerialState<Context, _> dropped without holding a serial ticket; \
             drop it under `&LocalSerialOwner` via `serial_park::drop_under_ticket` / \
             `give_back_initial_seat_releasing` / `HeldReleaseTicket::give_back_releasing` / \
             `retire_dormant_state_under_ticket_for_test` (or \
             `drop_shared_owner_state_without_ticket_for_test` in single-threaded or post-drain tests)"
        );
    }
}

/// Execute `f` inside an authorized shared-World `OwnerSerialState` drop
/// scope. Callers must hold `&LocalSerialOwner` (via
/// `serial_park::drop_under_ticket`) or be in an explicit single-threaded /
/// post-drain test opt-out (`drop_shared_owner_state_without_ticket_for_test`).
#[inline]
pub(super) fn with_authorized_shared_owner_drop<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(any(debug_assertions, test))]
    {
        struct DepthGuard;
        impl Drop for DepthGuard {
            fn drop(&mut self) {
                AUTHORIZED_SHARED_OWNER_DROP_DEPTH.with(|d| d.set(d.get() - 1));
            }
        }
        AUTHORIZED_SHARED_OWNER_DROP_DEPTH.with(|d| d.set(d.get() + 1));
        let _guard = DepthGuard;
        f()
    }
    #[cfg(not(any(debug_assertions, test)))]
    {
        f()
    }
}

/// Both proofs of one detachment, plus whether this detach stowed the World's
/// carried state and any mid-turn collect root lease.
#[must_use = "a detached owner returns only through `SerialHost::reattach`"]
#[derive(Debug)]
pub(crate) struct DetachedOwner {
    host: DetachedHostBindings,
    tls: DetachedTls,
    world: DetachedWorldCarriers,
    parked_roots: Option<SerialParkedRoots>,
    /// World-global `ThreadManager::current_thread` active when this serial
    /// owner detached, restored in `reattach_serial_owner` so Baton or peer
    /// turns running while detached cannot leave stale thread identity across
    /// `begin_turn`, `ParkedSerial::resume`, `with_world_parkable`, or
    /// `with_world_collectible` (E5.4a R3 Blocker 1).
    saved_thread_id: u64,
    /// Snapshot of the four startup subr TLS tables captured ONLY when this
    /// owner has no `GreenRuntime` (Sim mode), so `reattach_serial_owner` can
    /// restore them after `reset_carrier_tls()`. Always `None` for Green
    /// Worlds, which restore directly from `GreenRuntime::bootstrap`.
    sim_native_tables: Option<SavedNativeTables>,
    drop_guard: SharedOwnerDropGuard,
    /// `TaggedHeap::gc_collections()` captured at detach time so
    /// `reattach_serial_owner` can fail closed to a full carrier-TLS reset
    /// whenever a collection occurred while detached.
    detached_gc_epoch: usize,
    saved_reclaim_pin: u32,
    /// What the owner may read of World variables while detached, minted
    /// here while still attached (lead #18524: every detach mints it).
    snapshot: DetachedSnapshot,
}

impl DetachedOwner {
    #[cfg(test)]
    pub(crate) fn world_carriers(&self) -> DetachedWorldCarriers {
        self.world
    }

    /// The World variables a detached owner consults, as of this detach.
    pub(crate) fn snapshot(&self) -> DetachedSnapshot {
        self.snapshot
    }
}

/// How a detached parallel owner resolves one of the three quit-affecting
/// special variables (`inhibit-quit`, `quit-flag`, `throw-on-input`).
///
/// Matches GNU per-thread `specbind` vs global `setq` semantics:
/// - [`Self::Local`] preserves a per-thread `let` or buffer-local binding
///   captured when the owner detached (immune to Main's global `setq`).
/// - [`Self::Global`] inherits the global symbol value, loaded with `Acquire`
///   from the interim `QuitRequest::global_quit_flags` mirror on every
///   detached poll (so a global `setq`/`set-default` on Main is observed on
///   the very next poll, without requiring a reattach).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum QuitFlagBinding {
    #[default]
    Global,
    Local(bool),
}

impl QuitFlagBinding {
    #[inline(always)]
    pub(crate) fn resolve(self, global: bool) -> bool {
        match self {
            Self::Global => global,
            Self::Local(local) => local,
        }
    }
}

/// The World variables a detached owner consults, as of its last detach.
/// Every detach mints one: [`Context::detach_serial_owner`] and
/// [`Context::detach_serial_owner_for_collect`] take it while the owner is
/// still attached, before anything is parked. So between tickets an owner
/// never reads the World's forwarded cells, which Main may be writing.
/// VmExec's `CallEnv` is the same contract for its engine.
///
/// Refresh contract (Step 11 P2a Condition 2):
/// - `debug_on_next_call` and the `Local` vs `Global` classification of
///   `inhibit_quit`, `raw_quit_flag`, and `throw_on_input` are refreshed on
///   every reattach -> detach transition.
/// - Any binding classified as [`QuitFlagBinding::Global`] observes Main's
///   global `setq`/`set-default` on the VERY NEXT detached poll via
///   `QuitRequest::load_global_quit_flags` (`Acquire`, interim until Step 6a).
/// - Any binding classified as [`QuitFlagBinding::Local`] stays pinned to this
///   owner's per-thread `let` / buffer-local value while detached.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[must_use = "a detach's snapshot is what the detached owner may read; dropping it reads stale World state"]
pub(crate) struct DetachedSnapshot {
    /// `debug-on-next-call` (GNU `Bcall` tests it, bytecode.c:795-799): an
    /// armed flag steers a `Call` onto the ticket path.
    pub(crate) debug_on_next_call: bool,
    /// Effective `inhibit-quit` binding classification at detach.
    pub(crate) inhibit_quit: QuitFlagBinding,
    /// Effective raw `quit-flag` binding classification at detach.
    pub(crate) raw_quit_flag: QuitFlagBinding,
    /// Effective `throw-on-input` binding classification at detach.
    pub(crate) throw_on_input: QuitFlagBinding,
}

impl DetachedSnapshot {
    fn take(ev: &Context) -> Self {
        ev.sync_global_quit_flags_to_request();
        let inhibit_quit = if ev.has_local_binding_for_quit_symbol(ev.inhibit_quit_symbol) {
            QuitFlagBinding::Local(ev.is_inhibit_quit_live())
        } else {
            QuitFlagBinding::Global
        };
        let raw_quit_flag = if ev.has_local_binding_for_quit_symbol(ev.quit_flag_symbol) {
            QuitFlagBinding::Local(!ev.raw_quit_flag_value().is_nil())
        } else {
            QuitFlagBinding::Global
        };
        let throw_on_input = if ev.has_local_binding_for_quit_symbol(ev.throw_on_input_symbol) {
            QuitFlagBinding::Local(!ev.variable_value_or_nil(ev.throw_on_input_symbol).is_nil())
        } else {
            QuitFlagBinding::Global
        };
        Self {
            debug_on_next_call: ev.obarray.debug_on_next_call_armed_fast(),
            inhibit_quit,
            raw_quit_flag,
            throw_on_input,
        }
    }
}

impl super::serial_turn::TurnHostOps<'_, Context> {
    /// Detach the owner and publish its private roots into `TransportRootTable`
    /// for a collection or a park inside a ticket: the detach mints the owner's
    /// [`DetachedSnapshot`] and [`super::serial_park::ParkRootToken`] and this
    /// returns both. The architecture guard `detached_snapshot_funnel_guard_test`
    /// keeps this the only caller of `detach_serial_owner_for_collect`. Only
    /// the serial park and the ticket path's thread control call it; an
    /// owner-local section takes [`Self::detach_owner_for_collect_closed`].
    pub(super) fn detach_owner_for_collect(
        &mut self,
        ev: &mut Context,
        epoch: neovm_value::tagged::gc::FacadeEpochRetention,
    ) -> Result<(DetachedSnapshot, super::serial_park::ParkRootToken), HostRefusal> {
        self.detach_owner_for_collect_inner(ev, epoch)
    }

    /// [`Self::detach_owner_for_collect`] for a parallel owner-local section:
    /// its allocation book must be closed (ALLOCATION A1), so the detach takes
    /// the proof. The architecture guard keeps `owner_local.rs` on this
    /// variant.
    pub(super) fn detach_owner_for_collect_closed(
        &mut self,
        ev: &mut Context,
        epoch: neovm_value::tagged::gc::FacadeEpochRetention,
        _closed: &super::owner_book::RegionClosed,
    ) -> Result<(DetachedSnapshot, super::serial_park::ParkRootToken), HostRefusal> {
        self.detach_owner_for_collect_inner(ev, epoch)
    }

    fn detach_owner_for_collect_inner(
        &mut self,
        ev: &mut Context,
        epoch: neovm_value::tagged::gc::FacadeEpochRetention,
    ) -> Result<(DetachedSnapshot, super::serial_park::ParkRootToken), HostRefusal> {
        self.detach_with(|t| ev.detach_serial_owner_for_collect(epoch, t))?;
        let snapshot = self
            .detached()
            .map(DetachedOwner::snapshot)
            .expect("a successful detach stores its proof");
        Ok((
            snapshot,
            super::serial_park::ParkRootToken::mint_from_detach(SerialDetachRootSeal(())),
        ))
    }
}

/// Module-private capability seal proving the caller has just detached a
/// serial owner's roots into `TransportRootTable` inside `serial_detach.rs`
/// (`#20302` Item b).
pub(super) struct SerialDetachRootSeal(());

/// Why an owner did not leave, or did not come back onto, this OS thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostRefusal {
    /// Reattach: another Context's heap is installed on this thread, so its
    /// turn is live.
    HeapInstalled,
    /// Reattach: this Context belongs to a Green World whose carried TLS and
    /// warm `OwnerCarried` are still held by another owner rather than stowed
    /// in `GreenRuntime`; reattaching would run against placeholders.
    WorldHeldElsewhere,
    /// Detach: this Context's heap is not the one installed on this thread,
    /// so taking the TLS down would take down another Context's.
    NotInstalled,
    /// Detach: this Context holds a Green thread seat (Main or Worker); a
    /// serial owner must remain unseated so `Context::drop` does not run
    /// Green scheduler teardown.
    Seated,
}

static_assertions::assert_not_impl_any!(DetachedHostBindings: Send, Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(DetachedTls: Send, Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(DetachedOwner: Send, Sync, Clone, Copy);

/// Aborts the process when a panic unwinds out of a detach or reattach. The
/// owner would be left half-detached (bindings out with the TLS up, or the
/// TLS reset with the bindings still out), which nothing can repair.
///
/// Uses an explicit `armed` flag rather than `std::thread::panicking()` alone
/// (matching `world_seat.rs` and `green/switch.rs`) so clean detach/reattach
/// sequences executed during an outer unwind disarm cleanly instead of falsely
/// aborting the process.
///
/// Every normal exit must call `disarm()`; an early `?`/`return` inside the
/// window aborts.
struct AbortOnPanic {
    step: &'static str,
    armed: bool,
}

impl AbortOnPanic {
    fn new(step: &'static str) -> Self {
        Self { step, armed: true }
    }

    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for AbortOnPanic {
    fn drop(&mut self) {
        if self.armed {
            tracing::error!(
                step = self.step,
                "a serial owner panicked between its detach steps; it would stay half-detached, so the process aborts"
            );
            std::process::abort();
        }
    }
}

impl Context {
    /// Take this owner off its OS thread at the end of a serial turn: refuse
    /// when seated in a Green runtime or unless its own heap is the installed
    /// one, else host bindings out, then the carried world (when this Context
    /// on this OS thread holds it), then the carrier TLS down.
    #[cold]
    #[inline(never)]
    fn detach_serial_owner(&mut self) -> Result<DetachedOwner, HostRefusal> {
        if self.owner.slab().and_then(|s| s.green_seat()).is_some() {
            return Err(HostRefusal::Seated);
        }
        if !neovm_value::tagged::gc::tagged_heap_is_current(&self.tagged_heap) {
            return Err(HostRefusal::NotInstalled);
        }
        // Still attached: what the owner may read of the World until it
        // is attached again.
        let snapshot = DetachedSnapshot::take(self);
        neovm_value::tagged::mutate::assert_no_heap_mut_closure();
        let abort = AbortOnPanic::new("detach");
        let saved_thread_id = self.threads.current_thread_id();
        // Record this owner's current buffer on its thread record before
        // parking (GNU `release_global_lock`, `src/thread.c:105-110`;
        // `green/switch.rs:1179-1180`) so a peer running `kill-buffer` while
        // detached observes its real buffer and moves it or honors
        // `thread-buffer-disposition`.
        let current_buffer = self.edit.buffers.current_buffer_id();
        self.threads
            .set_thread_current_buffer(saved_thread_id, current_buffer);
        let shared_world = self.green_runtime_ref().is_some();
        let detached_gc_epoch = self.tagged_heap.gc_collections();
        let sim_native_tables = (!shared_world).then(SavedNativeTables::capture);
        let parked = self.park_owner();
        let world = if self.stow_serial_world_state() {
            DetachedWorldCarriers::Stowed
        } else {
            DetachedWorldCarriers::NotStowed
        };
        // L6.7c (b): close any bump-allocation regions opened during this
        // serial turn before taking down carrier TLS, so the keeper's next
        // stop / collection never observes `ImageError::RegionsOpen`.
        self.tagged_heap.close_alloc_regions();
        // SAFETY: `self` has parked its owner bindings and stowed carried
        // World state under `AbortOnPanic`; no TLS heap loan is live, and
        // `reattach_serial_owner` calls `reset_carrier_tls_for_resume()` before
        // returning.
        unsafe { park_carrier_tls() };
        let saved_reclaim_pin = self.suspend_reclaim_for_park();
        self.assert_reclaim_inactive_for_park("detach_serial_owner");
        abort.disarm();
        Ok(DetachedOwner {
            host: DetachedHostBindings { parked },
            tls: DetachedTls {
                _thread: PhantomData,
            },
            world,
            parked_roots: None,
            saved_thread_id,
            sim_native_tables,
            drop_guard: SharedOwnerDropGuard::new(shared_world),
            detached_gc_epoch,
            saved_reclaim_pin,
            snapshot,
        })
    }

    /// Take this owner off its OS thread for a mid-turn keeper collection
    /// (L6.7c (c)): mirrors `green_park_impl` / `park_world_seat_with_roots`
    /// ordering under one `AbortOnPanic` so every World object held only by
    /// this parked `SerialTurn`'s private execution state (`specpdl`,
    /// `vm_frames`, `lexenv`, `catch_stack`, TLS scratch, JIT pins) is rooted
    /// in the heap's `TransportRootTable` before the keeper's collecting stop.
    #[cold]
    #[inline(never)]
    fn detach_serial_owner_for_collect(
        &mut self,
        epoch: neovm_value::tagged::gc::FacadeEpochRetention,
        _: HostTransition,
    ) -> Result<DetachedOwner, HostRefusal> {
        if self.owner.slab().and_then(|s| s.green_seat()).is_some() {
            return Err(HostRefusal::Seated);
        }
        if !neovm_value::tagged::gc::tagged_heap_is_current(&self.tagged_heap) {
            return Err(HostRefusal::NotInstalled);
        }
        // Still attached: what the owner may read of the World until it
        // is attached again.
        let snapshot = DetachedSnapshot::take(self);
        neovm_value::tagged::mutate::assert_no_heap_mut_closure();
        let abort = AbortOnPanic::new("serial-collect-detach");
        let saved_thread_id = self.threads.current_thread_id();
        // Record this owner's current buffer on its thread record before
        // parking (GNU `release_global_lock`, `src/thread.c:105-110`;
        // `green/switch.rs:1179-1180`).
        let current_buffer = self.edit.buffers.current_buffer_id();
        self.threads
            .set_thread_current_buffer(saved_thread_id, current_buffer);
        let shared_world = self.green_runtime_ref().is_some();
        let sim_native_tables = (!shared_world).then(SavedNativeTables::capture);
        // 1. L6.7c (b): close open bump-allocation regions before the keeper's
        //    collecting stop.
        self.tagged_heap.close_alloc_regions();
        // 2. Capture JIT pins before host-binding exchange.
        #[cfg(feature = "jit")]
        let parked_jit = crate::emacs_core::jit::green_owner::ParkedJit::prepare(self)
            .expect("serial turn JIT root preparation must succeed before collect park");
        // 3. Swap in-place buffer bindings out into `specpdl`/slab BEFORE
        //    tracing private roots (Catch 2).
        let parked = self.park_owner();
        // 4. Collect private execution roots + thread-local roots + JIT roots.
        let mut roots = Vec::new();
        self.trace_private_roots(&mut roots);
        let heap_id = self.tagged_heap.tagged_heap_identity();
        let gc_epoch = self.tagged_heap.gc_collections();
        let scan = neovm_value::tagged::gc::CacheRootScan::Parked;
        super::super::for_each_thread_local_root_source(heap_id, gc_epoch, scan, |_, collect| {
            collect(&mut roots);
        });
        #[cfg(feature = "jit")]
        roots.extend_from_slice(parked_jit.roots());
        // 5. Reserve, finalize, and publish `RootBatchLease` into the heap's
        //    `TransportRootTable` (traced by `EraCore::collect_stopped_kind`
        //    via `collect_shared_root_gc_roots`).
        let prepared = neovm_value::tagged::transport::PreparedRootBatch::reserve_retained(
            &self.tagged_heap,
            epoch,
            roots.len(),
        )
        .expect("serial turn parked root batch reservation must succeed");
        // SAFETY: this serial turn holds exclusive World access on this OS
        // thread after `park_owner` completed. Every root in `roots` is live
        // on `self.tagged_heap`, and no GC, Lisp, or handoff occurs between
        // collection, finalization, and publication.
        let finalized = unsafe { prepared.finalize(&roots) }
            .expect("serial turn parked root batch finalization must succeed");
        let lease = finalized
            .publish_finalized_root_batch()
            .expect("serial turn parked root batch publication must succeed");
        drop(roots);
        // 6. Hand lease ownership to `GreenRuntime::parked` when a Green
        //    runtime exists (F4: prevents `RootBatchLease::drop` leak on
        //    abnormal unwind), then stow World carriers and park carrier TLS.
        let parked_lease = {
            let runtime = self.green_runtime_ref();
            if let Some(runtime) = runtime.as_ref() {
                let id = next_serial_park_id();
                let replaced = runtime.parked.borrow_mut().insert_serial(id, lease);
                debug_assert!(
                    replaced.is_none(),
                    "monotonic serial park id must be unique"
                );
                SerialParkedLease::Green(id)
            } else {
                SerialParkedLease::Inline(Some(lease))
            }
        };
        let world = if self.stow_serial_world_state() {
            DetachedWorldCarriers::Stowed
        } else {
            DetachedWorldCarriers::NotStowed
        };
        // SAFETY: owner bindings are parked and World state stowed under
        // `AbortOnPanic`; `reattach_serial_owner` resets carrier TLS before reuse.
        unsafe { park_carrier_tls() };
        if shared_world {
            self.arm_fast_reattach_marker();
        }
        let saved_reclaim_pin = self.suspend_reclaim_for_park();
        self.assert_reclaim_inactive_for_park("detach_serial_owner_for_collect");
        abort.disarm();
        Ok(DetachedOwner {
            host: DetachedHostBindings { parked },
            tls: DetachedTls {
                _thread: PhantomData,
            },
            world,
            parked_roots: Some(SerialParkedRoots {
                lease: parked_lease,
                #[cfg(feature = "jit")]
                jit: parked_jit,
            }),
            saved_thread_id,
            sim_native_tables,
            drop_guard: SharedOwnerDropGuard::new(shared_world),
            detached_gc_epoch: gc_epoch,
            saved_reclaim_pin,
            snapshot,
        })
    }

    /// Q2 non-marking phase retirement for a serial-turn collect
    /// `RootBatchLease`: fast-path `try_finish()` without `drain_to_quiescent`,
    /// also draining any previously deferred leases in `GreenRuntime::parked`
    /// (pentry NIT-2), falling back to `GreenRuntime::parked.retained`
    /// (fail-closed over-rooting), and aborting fail-closed if deferral occurs
    /// on a non-Green Sim era with no `GreenRuntime` (Q3).
    #[cold]
    #[inline(never)]
    fn retire_serial_parked_root_lease(
        &self,
        lease: neovm_value::tagged::transport::RootBatchLease,
    ) {
        let phase_safe = !self.gc_driver_active
            && matches!(
                self.tagged_heap.mark_phase(),
                neovm_value::tagged::gc::MarkPhase::Idle
                    | neovm_value::tagged::gc::MarkPhase::Sweeping
            )
            && !self.tagged_heap.gc_locks_poisoned();
        let finish_retrying = |mut lease: neovm_value::tagged::transport::RootBatchLease| loop {
            match lease.try_finish() {
                Ok(_) => return Ok(()),
                Err(failure)
                    if matches!(
                        failure.error(),
                        neovm_value::tagged::transport::RootBatchError::Busy
                    ) =>
                {
                    (lease, _) = failure.into_parts();
                    std::thread::yield_now();
                }
                Err(failure) => return Err(failure.into_parts().0),
            }
        };
        let deferred = if phase_safe {
            finish_retrying(lease).err()
        } else {
            Some(lease)
        };
        if let Some(lease) = deferred {
            let runtime = self.green_runtime_ref();
            if let Some(runtime) = runtime.as_ref() {
                runtime.parked.borrow_mut().push_retained(lease);
            } else {
                tracing::error!(
                    "cannot defer serial-turn parked RootBatchLease retirement without a GreenRuntime; aborting fail-closed (L6.7c (c) Q3)"
                );
                std::process::abort();
            }
        } else if phase_safe {
            let runtime = self.green_runtime_ref();
            if let Some(runtime) = runtime.as_ref() {
                runtime
                    .parked
                    .borrow_mut()
                    .drain_retained_with(finish_retrying);
            }
        }
    }

    /// Mid-turn reattach (`TurnHostOps::reattach_with` inside `with_world_rebind`
    /// where `SerialTurn` is already entered and `enter_turn` will NOT run again).
    /// Claims the parked fast-reattach marker (or restores the live
    /// `ActiveSerialTurn` on fallback) so `in_active_serial_turn()` stays true.
    #[cold]
    #[inline(never)]
    pub(super) fn reattach_mid_turn(
        &mut self,
        detached: DetachedOwner,
        _: HostTransition,
    ) -> Result<(), (DetachedOwner, HostRefusal)> {
        self.reattach_serial_owner(detached, ReattachKind::MidTurn)
    }

    /// Put this owner back on the OS thread for the next serial turn: refuse
    /// while another Context's heap is installed here or while this Green
    /// World's carried state is still held by another owner, else clear the
    /// deferred caches, acquire the carried world when stowed (Green's order),
    /// then return the owner's TLS and host bindings.
    #[cold]
    #[inline(never)]
    fn reattach_serial_owner(
        &mut self,
        detached: DetachedOwner,
        kind: ReattachKind,
    ) -> Result<(), (DetachedOwner, HostRefusal)> {
        if !neovm_value::tagged::gc::carrier_heap_is_acceptable_for_job_start() {
            return Err((detached, HostRefusal::HeapInstalled));
        }
        if self.serial_world_held_elsewhere() {
            return Err((detached, HostRefusal::WorldHeldElsewhere));
        }
        let abort = AbortOnPanic::new("reattach");
        let DetachedOwner {
            host,
            tls: DetachedTls { .. },
            world,
            parked_roots,
            saved_thread_id,
            sim_native_tables,
            drop_guard,
            detached_gc_epoch,
            saved_reclaim_pin,
            snapshot: _,
        } = detached;
        drop_guard.disarm();
        // G6 B.1 invariant: `reattach_serial_owner` requires a `Some`
        // ReclaimParticipant before unstowing World state, switching buffers,
        // resuming JIT pins, or retiring parked RootBatchLeases. Parallel
        // owners lend & pin their Mutator's single participant BEFORE calling
        // `reattach_serial_owner`; non-lent Contexts (Main / unit tests)
        // arrive with their participant still installed and suspended, and
        // resume it here before the post-resume invariant check below.
        let participant = self.reclaim_participant.as_deref_mut().expect(
            "G6 B.1 invariant violated: Context reattached without a ReclaimParticipant (lend_reclaim_to_context must run BEFORE reattach)",
        );
        if participant.is_inactive() {
            if saved_reclaim_pin > 0 {
                participant.resume_from_park(saved_reclaim_pin);
            } else {
                participant.ensure_pinned();
            }
        }
        // Post-resume invariant check: participant must now be actively pinned.
        assert!(
            !participant.is_inactive(),
            "G6 B.1 invariant violated: Context ReclaimParticipant must be pinned after reattach resume (pin_depth={}, epoch={})",
            participant.pin_depth(),
            participant.pinned_epoch()
        );
        match world {
            DetachedWorldCarriers::Stowed => {
                debug_assert!(
                    self.serial_world_is_stowed(),
                    "a detach that stowed the World's carriers must meet them stowed at reattach"
                );
            }
            DetachedWorldCarriers::NotStowed => {}
        }
        let carrier_intact = match kind {
            ReattachKind::MidTurn => self.try_claim_fast_reattach_marker(),
            ReattachKind::FreshTurn => false,
        };
        // Comparing completed `gc_collections()` against `detached_gc_epoch` is
        // exact here: the keeper grants a `SerialTurn` ticket only outside any
        // active STW collection (so no STW collection is in progress while
        // `reattach_serial_owner` runs), and during concurrent marking the
        // owner's published roots / `RootBatchLease` keep cached objects live
        // until the cycle finishes and increments `gc_collections()`.
        let fast_reattach = carrier_intact
            && self.green_runtime_ref().is_some()
            && self.tagged_heap.gc_collections() == detached_gc_epoch
            && self.native_subr_tables_present();
        if fast_reattach {
            #[cfg(test)]
            FAST_REATTACH_HITS_FOR_TEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.reset_carrier_tls_for_fast_reattach();
        } else {
            #[cfg(test)]
            FULL_REATTACH_FALLBACKS_FOR_TEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            match self.reset_carrier_tls_for_resume() {
                super::super::green::CarrierTlsResume::GreenReinstalled => {}
                super::super::green::CarrierTlsResume::SimNeedsInstall(cleared) => {
                    match sim_native_tables {
                        // The proof is what makes the Sim install legal: there is
                        // no bool to forget and no way to install without it.
                        Some(native) => native.install(cleared),
                        None => {
                            debug_assert!(
                                false,
                                "reattach without a GreenRuntime must have captured SavedNativeTables at detach; otherwise the 4 subr tables would stay empty"
                            );
                            drop(cleared);
                        }
                    }
                }
            }
            // Fail closed in both debug and release builds: resuming a mid-turn
            // park/collect/escape (where `enter_turn` will NOT run again) must
            // leave `in_active_serial_turn() == true` even if a stale foreign
            // parked marker occupied the slot before fallback cleared it.
            // Fresh-turn `SerialHost::reattach` (`OwnerSerialState::begin` /
            // `ParkedTurn::resume`) runs BEFORE `enter_turn`, so it MUST NOT
            // populate `ACTIVE_SERIAL_TURN` (even when `detached.parked_roots`
            // is `Some` from an earlier fail-closed post-detach unwind).
            if kind == ReattachKind::MidTurn {
                self.restore_active_serial_turn_after_fallback();
            }
        }
        self.unstow_serial_world_state();
        // Restore this serial owner's World-global `ThreadManager::current_thread`
        // (matching `green/switch.rs:1325`) before checking moved buffer state
        // or syncing buffer runtime tables, so Baton or peer turns running
        // while detached cannot leave stale thread identity across
        // `begin_turn`, `ParkedSerial::resume`, `with_world_parkable`, or
        // `with_world_collectible`.
        self.threads.enter_thread(saved_thread_id);
        // GNU `post_acquire_global_lock` (`src/thread.c:129-132`): if a peer
        // killed this owner's current buffer while it was detached,
        // `move_threads_off_killed_buffer` moved its thread record to a live
        // replacement buffer. Switch `self.edit.buffers` BEFORE `resume_owner`
        // so owner mirrors refresh from the live buffer instead of
        // dereferencing a freed `BufferManager::current_ptr`
        // (`green/switch.rs:1347-1359`).
        let moved = self
            .threads
            .thread_current_buffer(saved_thread_id)
            .filter(|buffer| {
                self.edit.buffers.current_buffer_id() != Some(*buffer)
                    && self.edit.buffers.get(*buffer).is_some()
            });
        if let Some(buffer) = moved {
            let _ = self.edit.buffers.switch_current_unrecorded(buffer);
        }
        self.edit.buffers.clear_current_if_dead();
        if let Some(mut parked_roots) = parked_roots {
            // Restore JIT pins with explicit heap identity (`pin_redefined_function_for_heap`,
            // F1) while `lease` still roots them, before `resume_owner` swaps host bindings
            // back in (Catch 2).
            #[cfg(feature = "jit")]
            parked_roots
                .jit
                .resume(self)
                .expect("the original serial owner resumes in its own heap");
            self.resume_owner(host.parked);
            let lease = match &mut parked_roots.lease {
                SerialParkedLease::Green(id) => {
                    let id = *id;
                    self.green_runtime_ref()
                        .as_ref()
                        .expect("GreenRuntime present across serial collect reattach")
                        .parked
                        .borrow_mut()
                        .remove_serial(id)
                        .expect("serial parked RootBatchLease present on reattach")
                }
                SerialParkedLease::Inline(slot) => slot
                    .take()
                    .expect("inline serial parked RootBatchLease present on reattach"),
            };
            self.retire_serial_parked_root_lease(lease);
        } else {
            self.resume_owner(host.parked);
        }
        abort.disarm();
        if moved.is_some() {
            let _ = self.sync_current_buffer_runtime_state();
        }
        Ok(())
    }
}

/// Distinguishes fresh-turn reattach (`SerialHost::reattach`, followed
/// immediately by `SerialHost::enter_turn`) from mid-turn reattach
/// (`TurnHostOps::reattach_with`, inside an already-entered `SerialTurn` where
/// `enter_turn` will not run again).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReattachKind {
    FreshTurn,
    MidTurn,
}

/// Thread-local marker for the currently active `SerialTurn` on this OS thread
/// (L6.7c (c) F3 / Q2 + NIT-1): stores zero bytes on `#[repr(C)] Context`,
/// zero heap `Value`s, and zero `TaggedHeap` pointers, so `Context` layout
/// stays pinned and `park_carrier_tls()` never interacts with it. Includes
/// monotonic `context_id` (`Context::context_instance_id()`) so two `Context`s
/// sharing the same World `HeapIdentity` at a reused or swapped address cannot
/// falsely match.
const _: () = assert!(std::mem::align_of::<Context>() >= 2);
const FAST_REATTACH_TAG: usize = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ActiveSerialTurn {
    /// Low bit (bit 0) encodes the same-World fast-reattach state in this
    /// existing 24-byte TLS slot (zero new TLS bytes):
    /// - `0`: live attached `SerialTurn` (`in_active_serial_turn() == true`).
    /// - `1`: detached via `detach_serial_owner_for_collect` with immutable
    ///   carrier subr tables intact; cleared by any `park_carrier_tls`,
    ///   `reset_carrier_tls`, or foreign `setup_thread_locals_inner`.
    ctx_addr: usize,
    heap: neovm_value::tagged::gc::HeapIdentity,
    context_id: u64,
}

impl ActiveSerialTurn {
    #[inline]
    pub(super) fn for_context(ctx: &Context) -> Self {
        Self {
            ctx_addr: std::ptr::from_ref(ctx) as usize,
            heap: ctx.tagged_heap.heap_identity(),
            context_id: ctx.context_instance_id(),
        }
    }

    #[inline]
    fn parked_for_fast_reattach(ctx: &Context) -> Self {
        Self {
            ctx_addr: (std::ptr::from_ref(ctx) as usize) | FAST_REATTACH_TAG,
            heap: ctx.tagged_heap.heap_identity(),
            context_id: ctx.context_instance_id(),
        }
    }

    #[inline]
    fn is_parked_fast_reattach(self) -> bool {
        (self.ctx_addr & FAST_REATTACH_TAG) != 0
    }

    /// Closed exact-identity match: true ONLY when address (with tag bit 0),
    /// `HeapIdentity`, and monotonic `context_instance_id` all match `ctx`.
    #[inline]
    pub(super) fn matches(self, ctx: &Context) -> bool {
        self == Self::for_context(ctx)
    }

    #[inline]
    fn matches_ignoring_park_tag(self, ctx: &Context) -> bool {
        self == Self::for_context(ctx) || self == Self::parked_for_fast_reattach(ctx)
    }
}

std::thread_local! {
    static ACTIVE_SERIAL_TURN: std::cell::Cell<Option<ActiveSerialTurn>> =
        const { std::cell::Cell::new(None) };
}

/// Clear any parked same-World fast-reattach marker on this OS thread so the
/// detached owner fails closed to a full `reset_carrier_tls_for_resume`.
/// Leaves a live attached `SerialTurn` marker (bit 0 == 0) untouched.
#[inline]
pub(in crate::emacs_core::eval) fn clear_fast_reattach_marker() {
    ACTIVE_SERIAL_TURN.with(|slot| {
        if slot
            .get()
            .is_some_and(ActiveSerialTurn::is_parked_fast_reattach)
        {
            slot.set(None);
        }
    });
}

#[cfg(test)]
static FAST_REATTACH_HITS_FOR_TEST: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
#[cfg(test)]
static FULL_REATTACH_FALLBACKS_FOR_TEST: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
pub(crate) fn fast_reattach_counts_for_test() -> (u64, u64) {
    (
        FAST_REATTACH_HITS_FOR_TEST.load(std::sync::atomic::Ordering::Relaxed),
        FULL_REATTACH_FALLBACKS_FOR_TEST.load(std::sync::atomic::Ordering::Relaxed),
    )
}

impl Context {
    fn arm_fast_reattach_marker(&self) {
        let active = ActiveSerialTurn::for_context(self);
        let parked = ActiveSerialTurn::parked_for_fast_reattach(self);
        ACTIVE_SERIAL_TURN.with(|slot| {
            if slot.get() == Some(active) {
                slot.set(Some(parked));
            }
        });
    }

    fn try_claim_fast_reattach_marker(&self) -> bool {
        let active = ActiveSerialTurn::for_context(self);
        let parked = ActiveSerialTurn::parked_for_fast_reattach(self);
        ACTIVE_SERIAL_TURN.with(|slot| {
            if slot.get() == Some(parked) {
                slot.set(Some(active));
                true
            } else {
                false
            }
        })
    }

    fn restore_active_serial_turn_after_fallback(&self) {
        let active = ActiveSerialTurn::for_context(self);
        ACTIVE_SERIAL_TURN.with(|slot| match slot.get() {
            None => slot.set(Some(active)),
            Some(existing) if existing == active || existing.is_parked_fast_reattach() => {
                slot.set(Some(active));
            }
            Some(foreign_live) => {
                panic!(
                    "cannot resume serial turn on carrier holding a live foreign ActiveSerialTurn: {foreign_live:?}"
                );
            }
        });
    }

    fn native_subr_tables_present(&self) -> bool {
        super::super::GLOBAL_SUBR_TABLE.with(|t| !t.borrow().is_empty())
            && super::super::INLINE_SUBR_TABLE.with(|t| !t.borrow().is_empty())
            && crate::emacs_core::subr::leaf::has_leaf_table()
            && neovm_value::tagged::value::has_static_subr_objects()
    }
    /// True while this `Context` is inside a live `SerialTurn` on this OS
    /// thread (`SerialHost::enter_turn` .. `leave_turn`). Deny-by-default:
    /// returns `false` when no turn is active or any field of
    /// [`ActiveSerialTurn`] differs. Ensures unbridged `SerialTurn::with_world`
    /// turns never fall through to direct `TaggedHeap` STW collection even
    /// under `NEOVM_HASH_TEST_PARITY=off` or direct `gc_collect_exact` calls
    /// (L6.7c (c) F3 / Q2 + NIT-1).
    #[inline]
    pub(crate) fn in_active_serial_turn(&self) -> bool {
        ACTIVE_SERIAL_TURN.with(|slot| slot.get().is_some_and(|active| active.matches(self)))
    }
}

#[cfg(test)]
pub(crate) fn has_any_active_serial_turn_marker_for_test() -> bool {
    ACTIVE_SERIAL_TURN.with(|slot| slot.get().is_some())
}

/// The only non-test `SerialHost`: a [`HostTransition`] arrives by value, and
/// a host must never forward it to another host. The guard row
/// `l64_context_is_the_only_production_serial_host` keeps it so.
impl SerialHost for Context {
    type Detached = DetachedOwner;
    type Refusal = HostRefusal;

    fn detach(&mut self, _: HostTransition) -> Result<DetachedOwner, HostRefusal> {
        self.detach_serial_owner()
    }

    fn reattach(
        &mut self,
        detached: DetachedOwner,
        _: HostTransition,
    ) -> Result<(), (DetachedOwner, HostRefusal)> {
        self.reattach_serial_owner(detached, ReattachKind::FreshTurn)
    }

    /// L6.7c (a) + F3 + Q4-(b): mark this OS thread inside a live `SerialTurn`
    /// via the zero-ABI `ACTIVE_SERIAL_TURN` TLS slot so safe-point threshold
    /// GC and unbridged direct STW GC stay inhibited without bumping
    /// `gc_inhibit_depth` (which would falsely trip Baton's `switch_refusal`
    /// or leak a depth offset into `ActiveSerialCollectScope`).
    fn enter_turn(&mut self, _: HostTransition) {
        let current = ActiveSerialTurn::for_context(self);
        ACTIVE_SERIAL_TURN.with(|slot| {
            let prev = slot.replace(Some(current));
            debug_assert!(
                prev.is_none(),
                "at most one active SerialTurn per OS thread"
            );
        });
    }

    #[cfg(test)]
    fn has_active_turn_marker_for_test(&self) -> bool {
        has_any_active_serial_turn_marker_for_test()
    }

    /// L6.7c (a) + F3 + Q4-(b): paired 1:1 with `enter_turn` by `SerialTurn`'s
    /// RAII lifecycle (`end`, `park`, or unwind `Drop`), so the TLS marker
    /// cannot leak.
    fn leave_turn(&mut self, _: HostTransition) {
        ACTIVE_SERIAL_TURN.with(|slot| {
            if slot
                .get()
                .is_some_and(|active| active.matches_ignoring_park_tag(self))
            {
                slot.set(None);
            }
        });
    }
}

#[cfg(test)]
#[path = "tests/serial_detach_test.rs"]
mod tests;
