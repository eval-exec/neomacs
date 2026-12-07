//! E5.3 / E5.4: thread control for opt-in parallel owners over the L6 serial
//! ring and Green `Control` (`E5.3-E5.4-THREAD-CONTROL.md`, Q1–Q8 rulings).
//!
//! Keeps `serial_turn.rs` minimal and self-contained for `e51_turn_contracts.rs`
//! (Q5a) while providing:
//! - [`ParkWait`] (Q5b): the typed wait reasons a parallel serial turn parks on;
//! - [`TurnEntryKind`]: distinguishes normal turn entry from V8 `SerialUnwind`
//!   entry (which must not deliver a pending signal at entry, `E5.1-TYPES.md §6`);
//! - [`ParallelOwnerControl`]: owner-thread-confined (`!Send, !Sync`) control
//!   state holding the owner's `ThreadKey`, `OwnerWake`, `SignalHint`, and
//!   `Arc<Control>`;
//! - [`with_world_parkable`]: scoped in-stack park bridge (Q6a, same pattern as
//!   L6.7c(c)'s `LiveSerial::with_world_collectible` + `SerialTurn::with_world_rebind`)
//!   so blocking Lisp builtins called inside a serial turn park the live turn
//!   cleanly instead of falling through to simulated threading.

use super::super::Context;
use super::super::green::condition_wait::{
    ConditionSeat, ConditionWait, invalid_wait_state, wait_with_seat,
};
use super::super::green::{
    ConditionId, Control, HostRequestKey, MutexId, OwnerWake, ParallelWaitOutcome,
    SelectClaimRelease, SignalHint, ThreadKey, Wait, mutex_depth_exhausted,
};
use super::super::owner_bindings::OwnerSlabHandle;
use super::keeper_custody::CarriedRoots;
use super::keeper_driver::ChannelPort;
use super::serial_detach::{ActiveSerialTurn, HostRefusal};
#[cfg(test)]
use super::serial_park::SerialHome;
use super::serial_park::{
    KeeperPort, LendGuard, LiveSerial, PortRefusal, RootlessTurnWitness, SerialRebindFrame,
    TurnStartRefusal, give_back, receive,
};
use super::serial_ticket::{LocalSerialOwner, ReceiveReason};
use super::serial_turn::{OwnerSerialState, SerialHost, TurnRefusal};
use crate::emacs_core::threads::{CondVarHandle, MutexAcquisition, MutexHandle, WaitCondvar};
use neovm_value::error::{EvalResult, Flow, LispCondition, expect_args, signal};
use neovm_value::tagged::gc::RendezvousError;
use neovm_value::value::Value;
use std::cell::Cell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;

type Confined = PhantomData<Rc<()>>;

/// What a parallel owner's parked serial turn waits on (E5.1-TYPES §1, Q5b).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParkWait {
    /// `(thread-yield)` inside a serial turn: release ticket, yield, re-request
    /// at the ring tail (GNU `yield_callback`, `src/thread.c:725-732`).
    Yield,
    /// `(mutex-lock MUTEX)` or `condition-wait` mutex relock.
    Mutex(MutexId),
    /// `(condition-wait COND)`.
    Condition(ConditionId),
    /// `(thread-join THREAD)`.
    Join(ThreadKey),
    /// Bounded `sleep-for` / `select-wait` park (`Wait::ParallelSelect`):
    /// not interrupted by ordinary `thread-signal` (`src/thread.c:974-982`),
    /// woken by targeted `FdWaitTable` OS I/O readiness, deadline expiry,
    /// `C-g` when Main is idle, or `Control::close()`.
    Select {
        wait_end: std::time::Instant,
        interest: super::super::green::WaiterInterest,
        /// When to release `FdWaitTable` claims: `AtWaitExit` keeps claims
        /// alive across the post-select read pass so `WaitFdClaimReleaseGuard`
        /// releases them on `wait_reading_process_output_inner` exit (Ruling 4);
        /// `AtSelectExit` releases immediately when the standalone select wait
        /// returns.
        claim_release: SelectClaimRelease,
    },
    /// Placeholder until E5.5 wires `NativePlan`: not interrupted by
    /// `thread-signal` (GNU `thread_select`, `src/thread.c:612-640`; Row 3).
    Native,
    /// Routed host request (`HostRequestKey`): not interrupted by `thread-signal`
    /// directly (Row 3).
    ///
    /// Forward note (`PVM-ARCHITECTURE` r7 B9 / `#22126` L6): when `L_load`
    /// lands, `ParkWait::Host` MUST also release `L_load` across the park
    /// (alongside `Join`, `Mutex`, `Condition`, `Select`, and `Yield`) so a
    /// requester calling `make-terminal-frame` inside `load` cannot hold
    /// `L_load` across a `MainJob` wait (unless `OpenTty` and its deferred
    /// redisplay installer are proven `L_load`-free).
    Host(HostRequestKey),
}

/// How a parallel owner is entering a serial turn for D2 signal delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnEntryKind {
    /// Ordinary escape or post-wait resume: delivers a pending signal when the
    /// owner's `condition_stack` is non-empty (GNU `thread.c:146-154`).
    Normal,
    /// V8 `EscapeWhy::SerialUnwind` (`E5.1-TYPES.md §6`): MUST NOT deliver a
    /// pending signal at turn entry, because delivery could pick a handler that
    /// the same unwind request is about to pop.
    SerialUnwind,
}

/// Pre-detach failures inside [`with_world_parkable`]: the owner's `Context` is
/// still attached on this OS thread and still holds its serial ticket, so the
/// wait registration is rolled back, `SERIAL_TURN_PARK_SCOPE` is restored, and
/// a Lisp error `Flow` can safely be returned.
#[derive(Debug)]
pub(crate) enum PreDetachParkError {
    RebindBusy,
    MissingEpoch,
    Detach(HostRefusal),
    /// The owner's allocation book could not be closed and verified before
    /// the give-back published its roots (ALLOCATION A1).
    OwnerBook(super::owner_book::BookCloseError),
}

/// Post-detach failures inside [`with_world_parkable`]: carrier TLS is already
/// parked and the serial ticket has already been returned. Failing closed via
/// panic (matching L6.7c(c)'s `gc_collect_serial_turn`, F6.1) guarantees no
/// Lisp `Value` is allocated with parked carrier TLS, no broken scope is
/// restored, and no Lisp handler can resume on a detached `Context`.
#[derive(Debug)]
pub(crate) enum PostDetachParkError {
    Poisoned,
    Failed,
    Receive(ReceiveReason),
    Activate,
    Reattach(HostRefusal),
}

/// Typed failure split for [`with_world_parkable`]: separates recoverable
/// pre-detach refusals from fail-closed post-detach breaches.
#[derive(Debug)]
pub(crate) enum SerialParkFailure {
    PreDetach(PreDetachParkError),
    PostDetach(PostDetachParkError),
}

impl PreDetachParkError {
    pub(super) fn into_flow(self) -> Flow {
        signal(
            LispCondition::Error,
            vec![Value::string(format!(
                "neovm internal error: parallel serial park refused before detach: {self:?}"
            ))],
        )
    }
}

/// Convert a [`ParallelWaitOutcome::Deadlock`] into the exact same Lisp signal
/// as Baton's `DeadlockVerdict` (`green/switch.rs:1085-1102`, Q2b).
pub(crate) fn parallel_deadlock_flow(
    invariant: Result<(), crate::emacs_core::eval::green::SchedulerIndexInconsistency>,
) -> Flow {
    match invariant {
        Ok(()) => signal(
            LispCondition::Error,
            vec![Value::string(
                "All threads are blocked: this one would wait forever \
                 (GNU Emacs hangs here; neomacs signals)",
            )],
        ),
        Err(error) => {
            let message =
                format!("neomacs internal error: scheduler wait-index invariant violated: {error}");
            tracing::error!("{message}");
            signal(LispCondition::Error, vec![Value::string(message)])
        }
    }
}

/// Pre-registered `Participant::Parallel` handle (`Send`) created synchronously
/// on Main during `spawn_parallel_opt_in_thread` and transferred into the newly
/// spawned parallel owner OS thread to construct [`ParallelOwnerControl`]
/// (`E6-P.4` Gap 4).
///
/// Registering synchronously on Main closes the spawn-vs-teardown race:
/// `Control::wait_all_parallel_participants_exited` and `Control::close_era`
/// see the owner immediately, while `Drop` calls `control.unregister_parallel`
/// if enqueue/drain/spawn fails before the OS thread adopts it. Preserves
/// D8's `enrolled_owners <= parallel_participant_count` invariant (`0 <= 1`
/// before enroll, `1 <= 1` after) with `Wait::ParallelActive`.
pub(crate) struct RegisteredParallelOwner {
    key: ThreadKey,
    wake: OwnerWake,
    signal_hint: SignalHint,
    control: Arc<Control>,
    registered: bool,
}

static_assertions::assert_impl_all!(RegisteredParallelOwner: Send);

impl RegisteredParallelOwner {
    pub(crate) fn register(control: Arc<Control>, key: ThreadKey) -> Self {
        debug_assert_ne!(
            key,
            ThreadKey::Main,
            "ThreadKey::Main is a Baton participant and cannot register as a parallel owner"
        );
        let (wake, signal_hint) = control.register_parallel(key);
        Self {
            key,
            wake,
            signal_hint,
            control,
            registered: true,
        }
    }

    #[inline]
    pub(crate) fn key(&self) -> ThreadKey {
        self.key
    }

    #[inline]
    pub(crate) fn control(&self) -> &Arc<Control> {
        &self.control
    }
}

impl Drop for RegisteredParallelOwner {
    fn drop(&mut self) {
        if self.registered {
            self.registered = false;
            self.control.unregister_parallel(self.key);
        }
    }
}

/// Per-parallel-owner control state confined to the owner's OS thread
/// (`!Send, !Sync`, Q5a). Registered with Green `Control` on creation and
/// paired with `OwnerSerialState` on the owner's OS thread.
///
/// Implements `Drop` (Nit D8-1) so even if the owner thread unwinds before
/// calling `unregister()`, its `Participant::Parallel` record is retired from
/// `Control` and never leaves a zombie parked entry that could skew D8's
/// `enrolled_owners <= parallel_participant_count` check.
#[allow(dead_code)] // Dormant E5.3a; E5.3b/E5.4a/E6-P wire full lifecycle.
pub(crate) struct ParallelOwnerControl {
    key: ThreadKey,
    wake: OwnerWake,
    signal_hint: SignalHint,
    control: Arc<Control>,
    registered: bool,
    confined: Confined,
}

static_assertions::assert_not_impl_any!(ParallelOwnerControl: Send, Sync);

impl Drop for ParallelOwnerControl {
    fn drop(&mut self) {
        if self.registered {
            self.registered = false;
            self.control.unregister_parallel(self.key);
        }
    }
}

#[allow(dead_code)]
impl ParallelOwnerControl {
    /// Adopt a pre-registered [`RegisteredParallelOwner`] onto this owner's OS
    /// thread as a thread-confined `!Send, !Sync` [`ParallelOwnerControl`].
    pub(crate) fn from_registered(mut registered: RegisteredParallelOwner) -> Self {
        let key = registered.key;
        let wake = registered.wake.clone();
        let signal_hint = registered.signal_hint.clone();
        let control = Arc::clone(&registered.control);
        let active = registered.registered;
        registered.registered = false;
        Self {
            key,
            wake,
            signal_hint,
            control,
            registered: active,
            confined: PhantomData,
        }
    }

    /// Register KEY as a `Participant::Parallel` in `control` and return its
    /// thread-confined control handle.
    pub(crate) fn register(control: Arc<Control>, key: ThreadKey) -> Self {
        Self::from_registered(RegisteredParallelOwner::register(control, key))
    }

    /// Unregister this parallel owner from `Control` (publishes `Wait::Exited`
    /// and removes its participant record).
    pub(crate) fn unregister(mut self) {
        if self.registered {
            self.registered = false;
            self.control.unregister_parallel(self.key);
        }
    }

    /// G5 Step 6 (E5.3b): consume `RetiredCompletion`, publish `Wait::Exited`,
    /// wake all Baton and parallel joiners, remove this participant from
    /// `Control`, and disarm `Drop`.
    pub(crate) fn publish_exit_and_unregister(
        mut self,
        completion: crate::emacs_core::threads::RetiredCompletion,
    ) {
        if self.registered {
            self.registered = false;
            self.control
                .publish_parallel_owner_exit(self.key, completion);
        }
    }

    #[inline]
    pub(crate) fn key(&self) -> ThreadKey {
        self.key
    }

    #[inline]
    pub(crate) fn wake(&self) -> &OwnerWake {
        &self.wake
    }

    #[inline]
    pub(crate) fn signal_hint(&self) -> &SignalHint {
        &self.signal_hint
    }

    #[inline]
    pub(crate) fn control(&self) -> &Arc<Control> {
        &self.control
    }

    /// Owner-local fast-path poll (`Relaxed`, E5.3 D2). Returns `true` when
    /// another thread has written a pending signal and the owner should enter a
    /// serial turn to deliver it.
    #[inline]
    pub(crate) fn poll_signal_hint(&self) -> bool {
        self.signal_hint.peek_relaxed()
    }

    /// Deliver a pending signal at serial-turn entry, honoring both:
    /// - `TurnEntryKind::SerialUnwind` (never delivers at entry, `E5.1-TYPES §6`),
    /// - GNU `post_acquire_global_lock` (`src/thread.c:146-154`, Q6c): defers
    ///   while `ctx.condition_stack.is_empty()` (newborn before top-level
    ///   handler installation).
    pub(crate) fn deliver_signal_at_entry(
        &self,
        ctx: &mut Context,
        entry_kind: TurnEntryKind,
    ) -> Result<(), Flow> {
        match entry_kind {
            TurnEntryKind::SerialUnwind => Ok(()),
            TurnEntryKind::Normal => {
                if !self.signal_hint.check_acquire()
                    && !ctx.threads.has_pending_thread_signal(self.key.id())
                {
                    return Ok(());
                }
                ctx.deliver_parallel_turn_signal(self.key)
            }
        }
    }

    /// E5.3 D6: `(thread-yield)` called OUTSIDE a serial turn (owner-local
    /// parallel execution, Row 5).
    ///
    /// Never takes a serial ticket when no signal is pending: polls
    /// `SignalHint` (relaxed) and calls `std::thread::yield_now()`. If a signal
    /// IS pending, invokes `on_signal` so the caller enters a serial turn and
    /// delivers it.
    pub(crate) fn yield_outside_turn<R>(
        &self,
        on_signal: impl FnOnce() -> Result<R, Flow>,
    ) -> Result<Option<R>, Flow> {
        if self.poll_signal_hint() {
            return on_signal().map(Some);
        }
        std::thread::yield_now();
        if self.poll_signal_hint() {
            return on_signal().map(Some);
        }
        Ok(None)
    }
}

mod erased_bridge {
    use super::{Context, ParallelWaitOutcome, ParkWait, SerialParkFailure};

    /// Type-erased trampoline function pointer paired with a matching `*mut ()`
    /// closure pointer inside [`ErasedParkBridge`].
    ///
    /// # Safety
    /// Callers must pass a `data` pointer that:
    /// - is non-null, properly aligned for the exact concrete `F` used to
    ///   instantiate the trampoline, and points to a live, initialized `F`;
    /// - remains valid and uniquely accessible (no aliasing `&F` or `&mut F`
    ///   anywhere) for the entire duration of the call.
    type SerialParkBridgeCall = unsafe fn(
        data: *mut (),
        ev: &mut Context,
        wait: ParkWait,
        native_body: Option<Box<dyn FnOnce()>>,
    ) -> Result<ParallelWaitOutcome, SerialParkFailure>;

    /// Sealed `(data, call)` trampoline pair whose fields are private to this
    /// module so a mismatched `(data, call)` pair is unconstructible even
    /// inside `thread_control`.
    pub(super) struct ErasedParkBridge {
        data: *mut (),
        call: SerialParkBridgeCall,
    }

    impl ErasedParkBridge {
        /// Construct a type-paired [`ErasedParkBridge`] from a mutable
        /// reference to a concrete closure `F`.
        ///
        /// Both `data` (`std::ptr::from_mut(bridge_fn).cast::<()>()`) and
        /// `call` (`Self::call_bridge::<F>`) are produced in the same generic
        /// instantiation, so `call`'s `F` is `data`'s pointee type; the scope
        /// cannot be installed or reused with a mismatched pair.
        pub(super) fn new<F>(bridge_fn: &mut F) -> Self
        where
            F: FnMut(
                &mut Context,
                ParkWait,
                Option<Box<dyn FnOnce()>>,
            ) -> Result<ParallelWaitOutcome, SerialParkFailure>,
        {
            Self {
                data: std::ptr::from_mut(bridge_fn).cast::<()>(),
                call: Self::call_bridge::<F>,
            }
        }

        /// Invoke the erased bridge closure.
        ///
        /// # Safety
        /// [`Self::new`] guarantees `self.call` and `self.data` share the exact
        /// same concrete type `F` (proper type and alignment). The caller must
        /// guarantee that:
        /// - the stack-allocated `F` originally passed to [`Self::new`] is
        ///   still live and initialized for the entire duration of this call;
        /// - no other reference (`&F` or `&mut F`) aliases that `F` for the
        ///   entire duration of this call (including across re-entrant calls on
        ///   the same OS thread).
        pub(super) unsafe fn call(
            &self,
            ev: &mut Context,
            wait: ParkWait,
            native_body: Option<Box<dyn FnOnce()>>,
        ) -> Result<ParallelWaitOutcome, SerialParkFailure> {
            // SAFETY: By construction in `Self::new::<F>`, `self.data` is
            // non-null, properly aligned for `self.call`'s concrete `F`, and
            // has `F` as its pointee type. Liveness, initialization, and
            // exclusive `&mut F` access for the duration of this call are
            // discharged by this method's `# Safety` preconditions.
            unsafe { (self.call)(self.data, ev, wait, native_body) }
        }

        /// Monomorphized trampoline for [`Self::new::<F>`].
        ///
        /// # Safety
        /// Callers must pass a `data` pointer that is non-null, properly
        /// aligned for `F`, points to a live and initialized `F`, and has
        /// exclusive access (no aliasing `&F` or `&mut F`) for the entire
        /// duration of the call.
        unsafe fn call_bridge<F>(
            data: *mut (),
            ev: &mut Context,
            wait: ParkWait,
            native_body: Option<Box<dyn FnOnce()>>,
        ) -> Result<ParallelWaitOutcome, SerialParkFailure>
        where
            F: FnMut(
                &mut Context,
                ParkWait,
                Option<Box<dyn FnOnce()>>,
            ) -> Result<ParallelWaitOutcome, SerialParkFailure>,
        {
            // SAFETY: Discharged by `call_bridge<F>`'s `# Safety`
            // preconditions: `data` is non-null, properly aligned for `F`,
            // points to a live and initialized `F`, and is uniquely accessible
            // (no aliasing `&F` or `&mut F`) for the duration of this call.
            let bridge = unsafe { &mut *data.cast::<F>() };
            bridge(ev, wait, native_body)
        }
    }
}

use erased_bridge::ErasedParkBridge;

/// Thread-local RAII hook for in-stack parking inside [`with_world_parkable`].
/// Reuses [`ActiveSerialTurn`] (`{ ctx_addr, heap, context_id }`, NIT-1) as the
/// closed, deny-by-default exact identity key, storing zero heap `Value`s and
/// zero `TaggedHeap` pointers (Q2 / L6.7c(c) pattern), so `park_carrier_tls()`
/// never interacts with it.
struct ActiveSerialParkScope {
    owner: ActiveSerialTurn,
    key: ThreadKey,
    bridge: ErasedParkBridge,
}

std::thread_local! {
    static SERIAL_TURN_PARK_SCOPE: Cell<Option<ActiveSerialParkScope>> = const { Cell::new(None) };
}

/// Return this OS thread's active parallel-owner [`ThreadKey`] when `ctx` is
/// running inside a parkable `SerialTurn` scope (`with_park_scope_on_frame`).
pub(crate) fn active_serial_park_key(ctx: &Context) -> Option<ThreadKey> {
    let expected = ActiveSerialTurn::for_context(ctx);
    SERIAL_TURN_PARK_SCOPE.with(|slot| {
        let taken = slot.take();
        let key = taken
            .as_ref()
            .and_then(|scope| (scope.owner == expected).then_some(scope.key));
        slot.set(taken);
        key
    })
}

#[cfg(test)]
pub(crate) fn has_active_serial_park_scope_for_test() -> bool {
    SERIAL_TURN_PARK_SCOPE.with(|slot| {
        let taken = slot.take();
        let active = taken.is_some();
        slot.set(taken);
        active
    })
}

struct SerialParkScopeGuard {
    previous: Option<ActiveSerialParkScope>,
}

impl SerialParkScopeGuard {
    fn install(scope: ActiveSerialParkScope) -> Self {
        let previous = SERIAL_TURN_PARK_SCOPE.with(|slot| slot.replace(Some(scope)));
        Self { previous }
    }
}

impl Drop for SerialParkScopeGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        SERIAL_TURN_PARK_SCOPE.with(|slot| slot.set(previous));
    }
}

/// Install ONLY `SERIAL_TURN_PARK_SCOPE` over an existing
/// [`SerialRebindFrame`] (`#16127` Option A).
///
/// Keeps `SERIAL_TURN_PARK_SCOPE` completely independent of
/// `SERIAL_TURN_COLLECT_SCOPE`: callers needing both explicit `(garbage-collect)`
/// and wait parking (`run_parallel_opt_in_owner`) compose
#[cfg(test)]
type BeforeParkRegrantHook = std::sync::Arc<dyn Fn() + Send + Sync>;

#[cfg(test)]
static BEFORE_PARK_REGRANT_HOOK: std::sync::Mutex<Option<BeforeParkRegrantHook>> =
    std::sync::Mutex::new(None);

/// Test-only hook (PARALLEL-IN-HOSTED-r6 §2.2 B4a, §5 P1 row 2(c)) invoked
/// strictly inside the wake-to-regrant window — AFTER `owner_wake` wakes a
/// parked parallel owner and BEFORE `state.port.request_turn_rootless(...)`
/// requests its follow-up `SerialTurn` (while `e.roots` is empty and only the
/// parked `RootBatchLease` in `TransportRootTable` keeps live values rooted).
#[cfg(test)]
pub(crate) fn set_before_park_regrant_hook_for_test(
    hook: Option<BeforeParkRegrantHook>,
) -> Option<BeforeParkRegrantHook> {
    let mut slot = BEFORE_PARK_REGRANT_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    std::mem::replace(&mut *slot, hook)
}

#[cfg(test)]
fn invoke_before_park_regrant_hook_for_test() {
    let hook = BEFORE_PARK_REGRANT_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(hook) = hook {
        hook();
    }
}

/// `frame.with_collect_scope(...)` and `with_park_scope_on_frame(...)`
/// explicitly over one `SerialRebindFrame` backed by `Cell::take`/`set`.
#[cold]
#[inline(never)]
pub(super) fn with_park_scope_on_frame<G, P, A, R>(
    frame: &SerialRebindFrame<'_, '_, G, P, A>,
    ctx: &mut Context,
    owner: &mut ParallelOwnerControl,
    body: impl FnOnce(&mut Context) -> R,
) -> R
where
    G: LendGuard,
    P: KeeperPort<LendGuard = G>,
{
    let owner_key = owner.key;
    let owner_wake = owner.wake.clone();
    let control = Arc::clone(&owner.control);
    let owner_identity = ActiveSerialTurn::for_context(ctx);
    let mut bridge_fn = |ev: &mut Context,
                         wait: ParkWait,
                         native_body: Option<Box<dyn FnOnce()>>|
     -> Result<ParallelWaitOutcome, SerialParkFailure> {
        let mut state = frame
            .take_state()
            .ok_or(SerialParkFailure::PreDetach(PreDetachParkError::RebindBusy))?;

        // 1. Obtain the era's facade-mark exclusion epoch BEFORE mutating
        //    `Control` wait state or detaching (Blocker 1: every parked
        //    serial turn MUST publish a `RootBatchLease` covering its
        //    private stack/specpdl/lexenv/catch_stack/TLS/JIT roots so GC
        //    running while parked across Yield/Mutex/Condition/Join/Native/
        //    Host can never sweep live values).
        let epoch = match state.port.collect_root_epoch() {
            Some(epoch) => epoch,
            None => {
                frame.put_state(state);
                return Err(SerialParkFailure::PreDetach(
                    PreDetachParkError::MissingEpoch,
                ));
            }
        };

        // 2. Register wait in Green `Control` BEFORE detaching/returning
        //    the ticket so wakes/deadlock checks see the wait atomically.
        //    For routed `ParkWait::Host(hk)` (`native_body.is_none()`),
        //    `Control::submit_parallel_host_request` already atomically
        //    registered `Wait::HostRequest(hk)`, set `OwnerLocation::Receiving`,
        //    cleared `parallel.wake`, queued the request, and nudged Main —
        //    calling `begin_parallel_wait` a second time would risk clobbering
        //    a fast Main completion's wake. Synthetic test `ParkWait::Host(hk)`
        //    calls that supply an explicit `native_body` still register via
        //    `begin_parallel_wait` and run `native_body` to completion.
        let is_routed_host_wait = matches!(wait, ParkWait::Host(_)) && native_body.is_none();
        let park_started = std::time::Instant::now();
        let registered_wait = !matches!(wait, ParkWait::Yield) && !is_routed_host_wait;
        let select_claim_release = match wait {
            ParkWait::Select { claim_release, .. } => claim_release,
            ParkWait::Yield
            | ParkWait::Mutex(_)
            | ParkWait::Condition(_)
            | ParkWait::Join(_)
            | ParkWait::Native
            | ParkWait::Host(_) => SelectClaimRelease::AtWaitExit,
        };
        match wait {
            ParkWait::Yield => {}
            ParkWait::Mutex(id) => control.begin_parallel_wait(owner_key, Wait::Mutex(id)),
            ParkWait::Condition(id) => {
                control.begin_parallel_wait(owner_key, Wait::Condition(id));
            }
            ParkWait::Join(target) => {
                control.begin_parallel_wait(owner_key, Wait::Join(target));
            }
            ParkWait::Select {
                wait_end, interest, ..
            } => {
                // Claim-before-poll (`PARALLEL-IN-HOSTED-r6` §3.3): publish
                // `waiting_thread` under `Control.state` BEFORE re-checking
                // nonblocking OS readiness or releasing the serial ticket.
                let outcome =
                    control.begin_parallel_select_wait(owner_key, wait_end, interest, &[]);
                if !outcome.already_ready
                    && interest.processes != super::super::green::ProcessSelectInterest::None
                    && let Some(events) = ev.processes().wait_backend.wait_for_events(
                        ev.processes().process_map(),
                        std::time::Duration::ZERO,
                        super::super::data::process_state::ProcessWaitBackendInterest::ProcessesOnly,
                    )
                {
                    let jto_target = interest.processes.just_this_one_target();
                    let ready_admitted = events
                        .ready_processes
                        .iter()
                        .chain(events.writable_processes.iter())
                        .any(|&pid| {
                            interest.processes.matches(pid)
                                && ev.process_read_admission(pid, jto_target).is_ok()
                        });
                    if ready_admitted {
                        control.wake_select_owner(owner_key);
                    }
                }
            }
            ParkWait::Native => control.begin_parallel_wait(owner_key, Wait::Native),
            ParkWait::Host(hk) => {
                if !is_routed_host_wait {
                    control.begin_parallel_wait(owner_key, Wait::HostRequest(hk));
                }
            }
        }

        // 3. Publish parked roots (`RootBatchLease` into `TransportRootTable`
        //    + `GreenRuntime::parked`), detach host, and return the ticket
        //    before blocking. If detach refuses, roll back `Control`'s wait
        //    registration (Blocker 2) while still attached under the ticket.
        let (_snapshot, park_token) = match state.ops.detach_owner_for_collect(ev, epoch) {
            Ok(parts) => parts,
            Err(refusal) => {
                // Note (`#22269` L-A): for `is_routed_host_wait` (`ParkWait::Host`
                // with `native_body.is_none()`), `registered_wait` is `false` and
                // `switch.rs::parallel_host_submit_and_settle` owns the single
                // `abort_unstarted` / `abandon_claimed` rollback on `Err(park_err)`
                // so rollback never runs twice.
                if registered_wait {
                    // Release `FdWaitTable` claims ONLY for standalone
                    // `SelectClaimRelease::AtSelectExit` select waits; for
                    // `AtWaitExit` or non-select waits inside a filter,
                    // `WaitFdClaimReleaseGuard` owns claim release on
                    // `wait_reading_process_output_inner` exit.
                    control.end_parallel_wait(owner_key, select_claim_release);
                }
                frame.put_state(state);
                return Err(SerialParkFailure::PreDetach(PreDetachParkError::Detach(
                    refusal,
                )));
            }
        };
        // Return the owner's single ReclaimParticipant to Mutator BEFORE
        // parking / `request_turn_rootless` -> `leave_native()` (G6 / N6).
        let reclaimed_from_ctx = state.port.reclaim_from_context(ev);
        let local = state
            .local_slot
            .take()
            .expect("live serial turn holds its local owner before park");
        let (seat, guard) = state
            .active_slot
            .take()
            .expect("live serial turn holds its seat and guard before park");
        give_back(seat, local, state.port, CarriedRoots::ContextPublished);
        guard.disarm();

        // 4. Block outside the ticket (holding zero World/Context views,
        //    with all private Lisp roots published in `TransportRootTable`).
        let outcome = match wait {
            ParkWait::Yield => {
                std::thread::yield_now();
                ParallelWaitOutcome::Woken
            }
            ParkWait::Mutex(_) | ParkWait::Condition(_) | ParkWait::Join(_) => {
                control.wait_parallel_parked(owner_key, &owner_wake, state.port)
            }
            ParkWait::Select {
                wait_end,
                claim_release,
                ..
            } => control.wait_parallel_select(owner_key, &owner_wake, wait_end, claim_release),
            ParkWait::Host(hk) if is_routed_host_wait => {
                control.wait_parallel_host_settlement(owner_key, hk, &owner_wake)
            }
            ParkWait::Native | ParkWait::Host(_) => {
                // Row 3: `thread-signal` does NOT wake `Wait::Native` or
                // synthetic `Wait::HostRequest`; run the native wait to its
                // own completion, then transition back to `ParallelActive`
                // without disturbing any enclosing `FdWaitTable` claims.
                if let Some(run_wait) = native_body {
                    run_wait();
                }
                control.end_parallel_wait(owner_key, SelectClaimRelease::AtWaitExit);
                ParallelWaitOutcome::Woken
            }
        };

        // 5. Re-request a fresh serial turn at the ring tail and reattach
        //    (reattach retires the `RootBatchLease`, restores JIT pins, and
        //    restores `DetachedOwner::saved_thread_id`).
        let host_route_settled = is_routed_host_wait.then(std::time::Instant::now);
        #[cfg(test)]
        invoke_before_park_regrant_hook_for_test();
        let witness = RootlessTurnWitness::parked_in_transport_table(park_token);
        let (grant, guard2) = loop {
            match state.port.request_turn_rootless(&witness) {
                Ok(granted) => break granted,
                Err(PortRefusal::Retry) => std::thread::yield_now(),
                Err(PortRefusal::Poisoned) => {
                    return Err(SerialParkFailure::PostDetach(PostDetachParkError::Poisoned));
                }
                Err(PortRefusal::Failed) => {
                    return Err(SerialParkFailure::PostDetach(PostDetachParkError::Failed));
                }
            }
        };
        let host_route_regranted = is_routed_host_wait.then(std::time::Instant::now);
        let (seat2, local2, guard2) = match receive::<P, std::convert::Infallible, A>(
            state.home,
            grant,
            guard2,
            state.port,
            |local| (state.activate)(local),
        ) {
            Ok(resumed) => resumed,
            Err(TurnStartRefusal::Receive(reason)) => {
                return Err(SerialParkFailure::PostDetach(PostDetachParkError::Receive(
                    reason,
                )));
            }
            Err(TurnStartRefusal::Activate(_)) => {
                return Err(SerialParkFailure::PostDetach(PostDetachParkError::Activate));
            }
            Err(TurnStartRefusal::Port(PortRefusal::Poisoned)) => {
                return Err(SerialParkFailure::PostDetach(PostDetachParkError::Poisoned));
            }
            Err(TurnStartRefusal::Port(PortRefusal::Failed | PortRefusal::Retry)) => {
                return Err(SerialParkFailure::PostDetach(PostDetachParkError::Failed));
            }
            Err(TurnStartRefusal::Turn(_)) => {
                unreachable!("receive does not call Turn::resume")
            }
        };
        *state.local_slot = Some(local2);
        *state.active_slot = Some((seat2, guard2));
        // Re-lend and pin the owner's ReclaimParticipant onto `ev` BEFORE
        // reattaching iff it was lent before park (G6 / N6 / N10).
        if reclaimed_from_ctx {
            state.port.lend_reclaim_to_context(ev);
        }
        state
            .ops
            .reattach_with(|d, t| ev.reattach_mid_turn(d, t))
            .map_err(|r| SerialParkFailure::PostDetach(PostDetachParkError::Reattach(r)))?;
        // Enforce this parallel owner's ThreadKey on resume (matching
        // `green/switch.rs:1000` and `reattach_serial_owner`).
        ev.threads.enter_thread(owner_key.id());
        let park_ended = std::time::Instant::now();
        let park_total = park_ended.saturating_duration_since(park_started);
        let park_total_ns = u64::try_from(park_total.as_nanos()).unwrap_or(u64::MAX);
        frame.add_detached_park_ns(park_total_ns);
        if let (Some(settled), Some(regranted)) = (host_route_settled, host_route_regranted) {
            let wait = regranted.saturating_duration_since(settled);
            let hold = park_total.saturating_sub(wait);
            if let Some(stats) = ev.parallel_turn_stats() {
                stats.record_escape_class(
                    super::driver_core::EscapeAttribution::per_op(
                        super::driver_core::TicketEscapeClass::HostRoute,
                    ),
                    wait,
                    hold,
                );
            }
        }
        frame.put_state(state);
        Ok(outcome)
    };

    // Establish this parallel owner's World-global `ThreadManager::current_thread`
    // BEFORE `body(ctx)` runs a single form (E5.4a R3 Blocker 1), so even a
    // first turn before any park never snapshots stale Main (id 0).
    ctx.threads.enter_thread(owner_key.id());
    let _scope_guard = SerialParkScopeGuard::install(ActiveSerialParkScope {
        owner: owner_identity,
        key: owner_key,
        bridge: ErasedParkBridge::new(&mut bridge_fn),
    });
    body(ctx)
}

/// Lend the owner's `Context` to `body` while routing blocking Lisp primitives
/// (`thread-yield` in E5.3a; `thread-join` in E5.3b; `mutex-lock` and
/// `condition-wait` in E5.4a; `Native`/`Host` waits in Row 3 / E5.5) through
/// the L6 serial-ring park/resume protocol (Q6a, same pattern as L6.7c(c)'s
/// [`LiveSerial::with_world_collectible`]).
#[cold]
#[inline(never)]
#[allow(dead_code)] // Dormant E5.3a; E6-P parallel owner loop is the production caller.
pub(crate) fn with_world_parkable<G, P, A, R>(
    live: &mut LiveSerial<'_, Context, G>,
    owner: &mut ParallelOwnerControl,
    port: &mut P,
    activate: impl FnMut(&mut LocalSerialOwner) -> Result<(), A>,
    body: impl for<'g> FnOnce(&'g mut Context) -> R,
) -> R
where
    G: LendGuard,
    P: KeeperPort<LendGuard = G>,
{
    live.with_rebind_frame(port, activate, |ctx, frame| {
        with_park_scope_on_frame(frame, ctx, owner, body)
    })
}

/// RAII guard for blocking parallel-owner wait loops (`parallel_thread_join`,
/// `parallel_mutex_lock`) that roots `blocker` (and any extra stack `Value`s
/// such as a pre-wait signal snapshot) in a VM root frame and pairs
/// `set_thread_blocker` / `set_wait_condvar` with cleanup in `Drop`.
///
/// Coupling invariant: `Self` is constructed immediately after
/// `push_vm_root_frame()` so even a panic while installing `thread_blocker` or
/// `wait_condvar` unwinds the root frame cleanly (Nit 4). `Drop` clears
/// `wait_condvar` and `thread_blocker` (guarded by `tagged_heap_is_current` so
/// a fail-closed `PostDetachParkError` Rust panic unwind never touches heap
/// storage with parked carrier TLS) strictly before popping the VM root frame.
pub(super) struct ParallelWaitRootGuard<'a> {
    pub(super) ctx: &'a mut Context,
    thread_id: u64,
    blocker_set: bool,
    wait_condvar_set: bool,
}

impl<'a> ParallelWaitRootGuard<'a> {
    pub(super) fn enter(
        ctx: &'a mut Context,
        thread_id: u64,
        blocker: Value,
        extra_roots: &[Value],
        wait_condvar: Option<crate::emacs_core::threads::WaitCondvar>,
    ) -> Self {
        ctx.push_vm_root_frame();
        let mut guard = Self {
            ctx,
            thread_id,
            blocker_set: false,
            wait_condvar_set: false,
        };
        guard.ctx.push_vm_frame_root(blocker);
        for &value in extra_roots {
            guard.ctx.push_vm_frame_root(value);
        }
        guard.ctx.threads.set_thread_blocker(thread_id, blocker);
        guard.blocker_set = true;
        if let Some(kind) = wait_condvar {
            guard.ctx.threads.set_wait_condvar(thread_id, Some(kind));
            guard.wait_condvar_set = true;
        }
        guard
    }
}

impl Drop for ParallelWaitRootGuard<'_> {
    fn drop(&mut self) {
        if neovm_value::tagged::gc::tagged_heap_is_current(&self.ctx.tagged_heap) {
            if self.wait_condvar_set {
                self.ctx.threads.set_wait_condvar(self.thread_id, None);
            }
            if self.blocker_set {
                self.ctx.threads.clear_thread_blocker(self.thread_id);
            }
        }
        self.ctx.pop_vm_root_frame();
    }
}

/// Parallel-owner seat for `green::condition_wait::wait_with_seat` (E5.4a D4),
/// backed by `OwnerSlab::parallel_condition_wait` so Baton and parallel owners
/// share the single `ValidatedWait` + `ConditionWait` state machine.
struct ParallelConditionSeat;

impl ConditionSeat for ParallelConditionSeat {
    fn key(&self, ctx: &mut Context) -> Result<ThreadKey, Flow> {
        if !ctx.in_active_serial_turn() || !ctx.green_runtime_started() {
            return Err(invalid_wait_state());
        }
        // B14a-2: refuse thread switches while GC is inhibited (e.g. inside a
        // hash-table custom `:test` guard with `test_depth > 0`) strictly
        // BEFORE `ValidatedWait::unlock` releases the mutex.
        if let Some(refusal) = super::super::green::switch::switch_refusal(ctx) {
            return Err(signal(LispCondition::Error, vec![Value::string(refusal)]));
        }
        // Validate the park bridge BEFORE `ValidatedWait::unlock` runs (Nit 3)
        // and return `scope.key` so `ConditionSeat` cannot disagree with
        // `parallel_park_in_turn`.
        let key = ctx.verify_active_serial_park_bridge("condition-wait")?;
        debug_assert_eq!(
            ctx.threads.current_thread_id(),
            key.id(),
            "ParallelConditionSeat::key current_thread_id must match active park scope key"
        );
        Ok(key)
    }

    fn condition_wait<'a>(&self, ctx: &'a mut Context) -> Result<&'a ConditionWait, Flow> {
        Ok(&ctx.ensure_owner_slab().parallel_condition_wait)
    }

    fn condition_wait_mut<'a>(&self, ctx: &'a mut Context) -> Result<&'a mut ConditionWait, Flow> {
        Ok(&mut ctx.ensure_owner_slab().parallel_condition_wait)
    }

    fn push_wait_roots(&self, ctx: &mut Context, condition: CondVarHandle) {
        let mutex = ctx.threads.condition_variable_mutex(condition);
        ctx.push_vm_root_frame();
        ctx.push_vm_frame_root(condition.value());
        ctx.push_vm_frame_root(mutex.value());
    }

    fn leave_wait_cleanup(&self, ctx: &mut Context, key: ThreadKey) {
        if neovm_value::tagged::gc::tagged_heap_is_current(&ctx.tagged_heap) {
            ctx.threads.set_wait_condvar(key.id(), None);
            ctx.threads.clear_thread_blocker(key.id());
        }
        if let Some(slab) = ctx.owner.slab_mut() {
            slab.parallel_condition_wait = ConditionWait::Completed;
        }
        ctx.pop_vm_root_frame();
    }

    fn wake_mutex_waiters(&self, ctx: &mut Context, mutex: MutexId) -> Result<(), Flow> {
        ctx.green_control().wake_waiting_for(Wait::Mutex(mutex));
        Ok(())
    }

    fn park_condition(
        &self,
        ctx: &mut Context,
        key: ThreadKey,
        condition: ConditionId,
    ) -> Result<(), Flow> {
        ctx.threads
            .set_wait_condvar(key.id(), Some(WaitCondvar::Condition));
        let res =
            ctx.parallel_park_in_turn("condition-wait", ParkWait::Condition(condition), &(), None);
        // On non-panicking return (`Ok` or `Err(PreDetach)`/`Err(Shutdown)`),
        // heap TLS is installed (fail-closed `PostDetachParkError` panics
        // straight to `WaitOwner::drop`, Nit 7).
        ctx.threads.set_wait_condvar(key.id(), None);
        let (_k, outcome) = res?;
        if let ParallelWaitOutcome::Deadlock { invariant } = outcome {
            return Err(parallel_deadlock_flow(invariant));
        }
        Ok(())
    }

    fn park_mutex_relock(
        &self,
        ctx: &mut Context,
        key: ThreadKey,
        mutex: MutexId,
    ) -> Result<(), Flow> {
        ctx.threads
            .set_wait_condvar(key.id(), Some(WaitCondvar::Mutex));
        let res = ctx.parallel_park_in_turn("condition-wait", ParkWait::Mutex(mutex), &(), None);
        ctx.threads.set_wait_condvar(key.id(), None);
        let (_k, outcome) = res?;
        if let ParallelWaitOutcome::Deadlock { invariant } = outcome {
            return Err(parallel_deadlock_flow(invariant));
        }
        Ok(())
    }

    fn deliver_signal(&self, ctx: &mut Context, key: ThreadKey) -> Result<(), Flow> {
        ctx.deliver_parallel_turn_signal(key)
    }
}

impl Context {
    /// `(mutex-lock MUTEX)` inside a parallel owner's serial turn (E5.4a D3,
    /// GNU `lisp_mutex_lock_for_thread` + `mutex_lock_callback`,
    /// `src/thread.c:212-244, 330-341`).
    #[cold]
    #[inline(never)]
    pub(crate) fn parallel_mutex_lock(&mut self, mutex: MutexHandle) -> EvalResult {
        match self.threads.mutex_lock(mutex) {
            MutexAcquisition::Acquired => return Ok(Value::NIL),
            MutexAcquisition::Blocked => {}
            MutexAcquisition::DepthExhausted => return Err(mutex_depth_exhausted()),
        }
        let locker_key = self.verify_active_serial_park_bridge("mutex-lock")?;
        let locker_id = locker_key.id();
        debug_assert_eq!(
            self.threads.current_thread_id(),
            locker_id,
            "parallel_mutex_lock current_thread_id must match active park scope key"
        );
        let guard = ParallelWaitRootGuard::enter(
            self,
            locker_id,
            mutex.value(),
            &[],
            Some(WaitCondvar::Mutex),
        );
        loop {
            if guard.ctx.threads.has_pending_thread_signal(locker_id) {
                guard.ctx.deliver_parallel_turn_signal(locker_key)?;
                // GNU `lisp_mutex_lock_for_thread` (`src/thread.c:232-238`): a
                // fresh contended lock exits without parking or acquiring
                // whenever `error_symbol` is set, even if
                // `post_acquire_global_lock` deferred raising because
                // `condition_stack` is empty.
                return Ok(Value::NIL);
            }
            let (_k, outcome) = guard.ctx.parallel_park_in_turn(
                "mutex-lock",
                ParkWait::Mutex(MutexId::new(mutex.native_key())),
                &(),
                None,
            )?;
            if let ParallelWaitOutcome::Deadlock { invariant } = outcome {
                return Err(parallel_deadlock_flow(invariant));
            }
            guard.ctx.deliver_parallel_turn_signal(locker_key)?;
            match guard.ctx.threads.mutex_lock(mutex) {
                MutexAcquisition::Acquired => return Ok(Value::NIL),
                MutexAcquisition::Blocked => {}
                MutexAcquisition::DepthExhausted => return Err(mutex_depth_exhausted()),
            }
        }
    }

    /// `(condition-wait COND)` inside a parallel owner's serial turn (E5.4a D4,
    /// GNU `Fcondition_wait` + `condition_wait_callback`, `src/thread.c:445-504`):
    /// verifies the park bridge before unlocking any mutex, then runs the shared
    /// `ConditionSeat` state machine (`green::condition_wait::wait_with_seat`)
    /// over `ParallelConditionSeat`.
    #[cold]
    #[inline(never)]
    pub(crate) fn parallel_condition_wait(&mut self, condition: CondVarHandle) -> EvalResult {
        self.verify_active_serial_park_bridge("condition-wait")?;
        wait_with_seat(self, ParallelConditionSeat, condition)
    }

    /// Verify that `SERIAL_TURN_PARK_SCOPE` is installed for this exact
    /// `Context` (`ActiveSerialTurn`) and return its `ThreadKey`, failing
    /// loudly on unbridged serial turns without mutating wait/mutex state.
    #[cold]
    #[inline(never)]
    pub(super) fn verify_active_serial_park_bridge(
        &self,
        op_name: &str,
    ) -> Result<ThreadKey, Flow> {
        let actual = ActiveSerialTurn::for_context(self);
        let taken = SERIAL_TURN_PARK_SCOPE.with(Cell::take);
        let Some(scope) = taken else {
            return Err(signal(
                LispCondition::Error,
                vec![Value::string(format!(
                    "neovm internal error: {op_name} called in an unbridged parallel serial turn"
                ))],
            ));
        };
        let expected = scope.owner;
        let key = scope.key;
        SERIAL_TURN_PARK_SCOPE.with(|slot| slot.set(Some(scope)));
        if expected != actual {
            return Err(signal(
                LispCondition::Error,
                vec![Value::string(format!(
                    "neovm internal error: {op_name} park bridge mismatch for parallel serial turn (expected {expected:?}, got {actual:?})"
                ))],
            ));
        }
        Ok(key)
    }

    /// Mirror Baton (`green/switch.rs:1076-1082`): once the Green runtime
    /// enters `Lifecycle::Closing`, surface `Flow::shutdown` so parked wait
    /// loops terminate cleanly instead of spinning.
    #[cold]
    #[inline(never)]
    pub(super) fn check_parallel_shutdown(&mut self, key: ThreadKey) -> Result<(), Flow> {
        if self.green_runtime_started() {
            let control = self.green_control();
            let exit = self.with_green_runtime(|runtime| runtime.exit_for(key, &control));
            if let Some(request) = exit {
                self.set_shutdown_request(Some(request));
                self.command_loop.running = false;
                return Err(Flow::shutdown(request));
            }
        }
        Ok(())
    }

    /// Validate all pre-park invariants (`switch_refusal`, installed
    /// `SERIAL_TURN_PARK_SCOPE` matching `ActiveSerialTurn::for_context(self)`,
    /// and `check_parallel_shutdown`) BEFORE submitting a side-effecting host
    /// request to `Control` (`#20299` Item 4).
    #[cold]
    #[inline(never)]
    pub(crate) fn preflight_parallel_park_in_turn(
        &mut self,
        op_name: &str,
    ) -> Result<ThreadKey, Flow> {
        if let Some(refusal) = super::super::green::switch::switch_refusal(self) {
            return Err(signal(LispCondition::Error, vec![Value::string(refusal)]));
        }
        let actual = ActiveSerialTurn::for_context(self);
        let Some(scope) = SERIAL_TURN_PARK_SCOPE.with(Cell::take) else {
            return Err(signal(
                LispCondition::Error,
                vec![Value::string(format!(
                    "neovm internal error: {op_name} called in an unbridged parallel serial turn"
                ))],
            ));
        };
        let key = scope.key;
        let expected = scope.owner;
        let owner_matches = expected == actual;
        SERIAL_TURN_PARK_SCOPE.with(|slot| slot.set(Some(scope)));
        if !owner_matches {
            return Err(signal(
                LispCondition::Error,
                vec![Value::string(format!(
                    "neovm internal error: {op_name} park bridge mismatch for parallel serial turn (expected {expected:?}, got {actual:?})"
                ))],
            ));
        }
        self.check_parallel_shutdown(key)?;
        Ok(key)
    }

    /// Park the currently active parallel serial turn through the scoped
    /// [`with_world_parkable`] bridge (Q6a). Fails loudly if no bridge is
    /// installed for this exact `(ctx_addr, HeapIdentity, context_instance_id)`
    /// (`ActiveSerialTurn`, NIT-1).
    ///
    /// Error discipline (Blocker 2 / L6.7c(c) F6.1):
    /// - `Ok(outcome)` or `Err(PreDetach(_))`: `Context` is attached and holds
    ///   its serial ticket, so `SERIAL_TURN_PARK_SCOPE` is restored cleanly.
    /// - `Err(PostDetach(error))`: carrier TLS is parked and the ticket was
    ///   returned, so we fail closed via `panic!` without restoring the broken
    ///   scope, without allocating on the detached heap, and without returning
    ///   a catchable Lisp `Flow::Signal`.
    #[cold]
    #[inline(never)]
    pub(crate) fn parallel_park_in_turn<H: super::owner_local::EscapeRoots + ?Sized>(
        &mut self,
        op_name: &str,
        wait: ParkWait,
        held: &H,
        native_body: Option<Box<dyn FnOnce()>>,
    ) -> Result<(ThreadKey, ParallelWaitOutcome), Flow> {
        // B14a-2: enforce the same `switch_refusal` contract as Baton
        // (`green/switch.rs:463-473,1073,1787`) strictly before detaching so a
        // parallel owner can never park and release its serial ticket while
        // `gc_inhibit_depth > 0` (which would leave a weak hash table's
        // `test_depth > 0` across a stopped collection).
        if let Some(refusal) = super::super::green::switch::switch_refusal(self) {
            return Err(signal(LispCondition::Error, vec![Value::string(refusal)]));
        }
        let actual = ActiveSerialTurn::for_context(self);
        let taken = SERIAL_TURN_PARK_SCOPE.with(Cell::take);
        let Some(scope) = taken else {
            return Err(signal(
                LispCondition::Error,
                vec![Value::string(format!(
                    "neovm internal error: {op_name} called in an unbridged parallel serial turn"
                ))],
            ));
        };
        if scope.owner != actual {
            let expected = scope.owner;
            SERIAL_TURN_PARK_SCOPE.with(|slot| slot.set(Some(scope)));
            return Err(signal(
                LispCondition::Error,
                vec![Value::string(format!(
                    "neovm internal error: {op_name} park bridge mismatch for parallel serial turn (expected {expected:?}, got {actual:?})"
                ))],
            ));
        }
        let key = scope.key;
        // Fast-path shutdown BEFORE registering a wait or detaching if the
        // Green runtime has already entered `Lifecycle::Closing` (Blocker 2).
        if let Err(flow) = self.check_parallel_shutdown(key) {
            SERIAL_TURN_PARK_SCOPE.with(|slot| slot.set(Some(scope)));
            return Err(flow);
        }
        // Pin all caller-held Lisp values (PARALLEL-IN-HOSTED-r6 §2.2 X1) onto
        // `specpdl` roots BEFORE `detach_owner_for_collect` walks
        // `trace_private_roots`, so every held value is published into
        // `TransportRootTable` for the full park + wake-to-regrant window.
        let mut held_roots = Vec::new();
        held.escape_roots(&mut held_roots);
        let root_scope = (!held_roots.is_empty()).then(|| {
            let saved = self.save_specpdl_roots();
            for value in held_roots {
                self.push_specpdl_root(value);
            }
            saved
        });
        // SAFETY:
        // - Type pairing & alignment: `scope.bridge` is an `ErasedParkBridge`
        //   constructed exclusively via `ErasedParkBridge::new::<F>(&mut bridge_fn)`,
        //   so `call`'s `F` is `data`'s pointee type and alignment.
        // - Stack liveness & initialization: `with_world_parkable` is
        //   synchronous and declares `_scope_guard` strictly after `bridge_fn`,
        //   so Rust drops `_scope_guard` (removing `scope` from TLS) strictly
        //   before `bridge_fn` drops on both normal return and panic unwind;
        //   `bridge_fn` is live and initialized throughout this call.
        // - Unique access (no aliasing): `scope` matched this exact
        //   `ActiveSerialTurn` (`ctx_addr`, `HeapIdentity`, `context_instance_id`)
        //   and was moved out of `SERIAL_TURN_PARK_SCOPE` via `Cell::take`
        //   before invoking `call`, so TLS holds `None` across the entire
        //   dynamic extent of this call and no re-entrant `&mut F` borrow can
        //   coexist.
        let bridge_outcome = unsafe { scope.bridge.call(self, wait, native_body) };
        match bridge_outcome {
            Ok(outcome) => {
                if let Some(saved) = root_scope {
                    self.restore_specpdl_roots(saved);
                }
                SERIAL_TURN_PARK_SCOPE.with(|slot| slot.set(Some(scope)));
                self.check_parallel_shutdown(key)?;
                Ok((key, outcome))
            }
            Err(SerialParkFailure::PreDetach(error)) => {
                if let Some(saved) = root_scope {
                    self.restore_specpdl_roots(saved);
                }
                SERIAL_TURN_PARK_SCOPE.with(|slot| slot.set(Some(scope)));
                Err(error.into_flow())
            }
            Err(SerialParkFailure::PostDetach(error)) => {
                panic!(
                    "parallel serial-turn park failed closed after detach ({op_name}): {error:?}"
                )
            }
        }
    }

    /// `(thread-yield)` inside a parallel owner's serial turn (E5.3 D6, Q6a):
    /// parks via `ParkWait::Yield` (releasing the ticket and re-requesting at
    /// the ring tail), then runs GNU `post_acquire_global_lock` signal delivery
    /// (`src/thread.c:725-732`).
    #[cold]
    #[inline(never)]
    pub(crate) fn parallel_thread_yield(&mut self) -> EvalResult {
        let (key, outcome) =
            self.parallel_park_in_turn("thread-yield", ParkWait::Yield, &(), None)?;
        if let ParallelWaitOutcome::Deadlock { invariant } = outcome {
            return Err(parallel_deadlock_flow(invariant));
        }
        self.deliver_parallel_turn_signal(key)?;
        Ok(Value::NIL)
    }

    /// Bounded `sleep-for` / `select-wait` inside a parallel owner's serial
    /// turn (Task #222; mirrors Baton's `green_select_turn` and GNU's
    /// `thread_select`, `src/thread.c:613-643`, `974-982`, `141-154`):
    /// - Zero timeouts or `switch_refusal` return `SelectTurn::Block(wait_time)`
    ///   without releasing the serial ticket.
    /// - Positive timeouts park via `ParkWait::Select { wait_end }`, releasing
    ///   the serial ticket while publishing private Lisp roots for GC, and
    ///   waking on OS I/O readiness, deadline expiry, or `Control::close()`.
    /// - Upon reacquiring a serial turn, runs GNU `post_acquire_global_lock`
    ///   signal delivery (`deliver_parallel_turn_signal`).
    #[cold]
    #[inline(never)]
    pub(crate) fn parallel_select_turn(
        &mut self,
        wait_time: std::time::Duration,
    ) -> Result<super::super::SelectTurn, Flow> {
        self.parallel_select_turn_with_interest(
            wait_time,
            super::super::green::WaiterInterest::sleep_only(),
            None,
        )
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn parallel_select_turn_with_interest(
        &mut self,
        wait_time: std::time::Duration,
        interest: super::super::green::WaiterInterest,
        wait_release_guard: Option<&mut super::super::green::WaitFdClaimReleaseGuard>,
    ) -> Result<super::super::SelectTurn, Flow> {
        if wait_time.is_zero() || super::super::green::switch::switch_refusal(self).is_some() {
            return Ok(super::super::SelectTurn::Block(wait_time));
        }
        let now = std::time::Instant::now();
        let wait_end = now
            .checked_add(wait_time)
            .unwrap_or_else(|| now + std::time::Duration::from_secs(365 * 86_400));
        let claim_release = if let Some(outer) = wait_release_guard
            && let Some(control) = self.green_control_if_started()
            && let Some(owner_key) = active_serial_park_key(self)
        {
            outer.arm(control, owner_key);
            SelectClaimRelease::AtWaitExit
        } else {
            SelectClaimRelease::AtSelectExit
        };
        let (key, outcome) = self.parallel_park_in_turn(
            "select-wait",
            ParkWait::Select {
                wait_end,
                interest,
                claim_release,
            },
            &(),
            None,
        )?;
        if let ParallelWaitOutcome::Deadlock { invariant } = outcome {
            return Err(parallel_deadlock_flow(invariant));
        }
        self.deliver_parallel_turn_signal(key)?;
        Ok(super::super::SelectTurn::Switched)
    }

    /// `(thread-join THREAD)` inside a parallel owner's serial turn (E5.3b D5,
    /// Row 4; GNU `Fthread_join`, `src/thread.c:1118-1144`):
    /// - Rejects self-join (`"Cannot join current thread"`).
    /// - Snapshots TARGET's injected `thread-signal` error BEFORE waiting and
    ///   roots both `args[0]` and every `Value` in that snapshot in a
    ///   `Drop`-guarded VM root frame (`ParallelWaitRootGuard`) across
    ///   `parallel_park_in_turn` so GC while parked cannot sweep snapshot
    ///   payloads even if TARGET catches and clears its own error.
    /// - Verifies the active park bridge before mutating wait state so
    ///   `joiner_key` always matches `scope.key`.
    /// - Marks join observed, re-raises TARGET's snapshot if present, else
    ///   returns TARGET's stored result.
    #[cold]
    #[inline(never)]
    pub(crate) fn parallel_thread_join(&mut self, args: &[Value]) -> EvalResult {
        expect_args("thread-join", args, 1)?;
        let target_id = crate::emacs_core::threads::expect_thread_id(&self.threads, &args[0])?;
        let joiner_id = self.threads.current_thread_id();
        if target_id == joiner_id {
            return Err(signal(
                "error",
                vec![Value::string("Cannot join current thread")],
            ));
        }
        let pending = self.threads.pending_thread_signal_for_value(args[0]);
        let target_key = ThreadKey::from_id(target_id);
        let control = self.green_control();
        if !control.exited(target_key) {
            let joiner_key = self.verify_active_serial_park_bridge("thread-join")?;
            debug_assert_eq!(
                joiner_id,
                joiner_key.id(),
                "parallel_thread_join current_thread_id must match active park scope key"
            );
            let extra_roots: Vec<Value> = pending
                .as_ref()
                .and_then(Flow::as_signal)
                .map(|sig| sig.data.clone())
                .unwrap_or_default();
            {
                let guard = ParallelWaitRootGuard::enter(
                    self,
                    joiner_key.id(),
                    args[0],
                    &extra_roots,
                    Some(crate::emacs_core::threads::WaitCondvar::Join),
                );
                while !control.exited(target_key)
                    && !guard.ctx.threads.has_pending_thread_signal(joiner_key.id())
                {
                    let (_k, outcome) = guard.ctx.parallel_park_in_turn(
                        "thread-join",
                        ParkWait::Join(target_key),
                        &(),
                        None,
                    )?;
                    if let ParallelWaitOutcome::Deadlock { invariant } = outcome {
                        return Err(parallel_deadlock_flow(invariant));
                    }
                }
            }
            self.deliver_parallel_turn_signal(joiner_key)?;
        }
        self.threads.join_thread_for_value(args[0]);
        if let Some(flow) = pending {
            return Err(flow);
        }
        Ok(self.threads.thread_result_for_value(args[0]))
    }
}

/// Summary returned by [`retire_parallel_owner`] once all 6 G5 steps complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Dormant E5.3b; E6-P parallel owner loop is the production caller.
pub(crate) struct ParallelRetireReport {
    /// True if this owner had a registered `OwnerSlab` and G5 Step 5 removed
    /// and freed it from `World::owner_slabs`.
    pub(crate) slab_unregistered: bool,
}

/// Failure reported by [`retire_parallel_owner`].
///
/// Pre-retirement refusals (`Port`, `Receive`, `Activate`, `Begin`) occur
/// before `prepare_thread_completion`, `Context::drop`, or slab unregistration.
/// Once `prepare_thread_completion` has run, non-poisoned failures in Steps
/// 1+2, 3a, 4, 5, and 6 are terminal (`std::process::abort()`). The sole
/// post-retirement `Err` is [`Self::EraPoisonedAfterRetire`]: the era was
/// already poisoned (`RendezvousError::Poisoned`) when Step 4 retired the
/// `Mutator`; Step 6 exit publication still runs to wake any parked joiners,
/// and the caller MUST NOT continue using the poisoned era.
#[derive(Debug, PartialEq, Eq)]
#[allow(dead_code)] // Dormant E5.3b; E6-P parallel owner loop is the production caller.
pub(crate) enum ParallelRetireError {
    Port(PortRefusal),
    Receive(ReceiveReason),
    Activate,
    Begin(TurnRefusal<HostRefusal>),
    /// Step 4 observed `RendezvousError::Poisoned` after the owner had already
    /// retired (`Context` dropped, completion retired, slab unregistered).
    /// Step 6 exit publication still ran to wake parked joiners; the caller
    /// MUST NOT continue using this poisoned era.
    EraPoisonedAfterRetire,
}

/// Retire a parallel owner's [`Mutator`](neovm_value::tagged::gc::Mutator) from
/// the collector (G5 Step 4), retrying transient `RendezvousError::Busy` until
/// retired or permanently refused.
#[cold]
#[inline(never)]
pub(crate) fn retire_mutator_rooted(
    mut mutator: neovm_value::tagged::gc::Mutator<'_>,
) -> Result<(), RendezvousError> {
    loop {
        match mutator.retire_rooted(&[]) {
            Ok(()) => return Ok(()),
            Err(failure) if failure.reason == RendezvousError::Busy => {
                mutator = failure.into_owner();
                std::thread::yield_now();
            }
            Err(failure) => return Err(failure.reason),
        }
    }
}

/// Completed G5 Steps 1–3a state returned by [`finish_live_turn_for_retire`]
/// once the live turn has detached and released its borrow on
/// [`OwnerSerialState`], ready for [`complete_parallel_owner_retirement`].
pub(super) struct FinishedRetireTurn<G: LendGuard> {
    seat: super::serial_ticket::SerialDestination,
    local: LocalSerialOwner,
    guard: G,
    completion: crate::emacs_core::threads::CompletingThread,
    retire_world: super::super::world::ParallelRetireWorld,
    slab_ptr: Option<std::ptr::NonNull<super::super::owner_bindings::OwnerSlab>>,
}

/// G5 Steps 1, 2, and 3a on an already-live serial turn (`E6-P.4` Gap 5):
/// keeps result recording inside the same live turn so zero unrooted
/// `EvalResult` / `Value` crosses a turn boundary, unwinds remaining `specpdl`
/// to depth 0, mints `CompletingThread` with `exit_kind`, detaches the shared
/// dynamic-module registry, and runs `turn.end()`.
#[cold]
#[inline(never)]
pub(super) fn finish_live_turn_for_retire<G: LendGuard>(
    live: LiveSerial<'_, Context, G>,
    key: ThreadKey,
    exit_kind: crate::emacs_core::threads::CompletionExit,
    finalize: impl FnOnce(&mut Context),
) -> FinishedRetireTurn<G> {
    let (mut turn, seat, guard) = live.into_parts_for_retire();
    let (completion, retire_world, slab_ptr) = turn.with_world(|ev| {
        ev.threads.enter_thread(key.id());
        let completion_id = match ev.threads.get_thread(key.id()) {
            Some(thread) => thread.id(),
            None => std::process::abort(),
        };
        finalize(ev);
        // G5 Step 2: unwind any remaining `specpdl` bindings to depth 0
        // while this thread is still entered (GNU `src/thread.c:743-748`).
        // The outcome is already rooted in `ThreadPayload` above.
        ev.unbind_to(0);
        assert!(
            ev.specpdl.is_empty(),
            "G5 Step 2: parallel owner specpdl must be empty after unbind_to(0)"
        );
        // Mark thread terminal (`thread-live-p` -> nil) and mint the
        // linear `CompletingThread` token.
        let completion = match ev
            .threads
            .prepare_thread_completion(completion_id, exit_kind)
        {
            Ok(completion) => completion,
            Err(error) => error.fail_stop(),
        };
        // Detach the World's shared dynamic-module registry before
        // `Context::drop`, matching `Context::retire_green_owner`.
        ev.detach_shared_dynamic_module_registry_for_retire();
        let retire_world = ev.parallel_retire_world();
        let slab_ptr = ev.owner.raw_slab_ptr();
        (completion, retire_world, slab_ptr)
    });
    // G5 Step 3a: final detach (`park_owner`, stow World carriers, close
    // alloc regions, `park_carrier_tls`). After `prepare_thread_completion`
    // no rollback is valid; a detach refusal fails closed like Baton's
    // `AbortOnPanic` / `CompletionError::fail_stop`.
    let local = match turn.end() {
        Ok(local) => local,
        Err((_turn, refusal)) => {
            tracing::error!(
                ?refusal,
                "G5 Step 3a: final detach refused after thread completion; aborting fail-closed"
            );
            std::process::abort();
        }
    };
    FinishedRetireTurn {
        seat,
        local,
        guard,
        completion,
        retire_world,
        slab_ptr,
    }
}

/// G5 Steps 5, 3b, 4, and 6 after [`finish_live_turn_for_retire`] has ended
/// the borrow on `state`.
#[cold]
#[inline(never)]
pub(super) fn complete_parallel_owner_retirement<'era>(
    state: OwnerSerialState<Context, LocalSerialOwner>,
    owner: ParallelOwnerControl,
    slab_handle: Option<OwnerSlabHandle>,
    mut port: ChannelPort<'era>,
    finished: FinishedRetireTurn<super::keeper_driver::ChannelLend>,
    retire_mutator: impl FnOnce(neovm_value::tagged::gc::Mutator<'era>) -> Result<(), RendezvousError>,
) -> Result<ParallelRetireReport, ParallelRetireError> {
    drop(slab_handle);
    let FinishedRetireTurn {
        seat,
        local,
        guard,
        completion,
        retire_world,
        slab_ptr,
    } = finished;

    // G5 Step 5 (under exclusive final serial ticket `(seat, local, guard)`
    // BEFORE `give_back` so `World::owner_slabs` and `ThreadManager::threads`
    // cannot race with Baton or the collector):
    // 1. Drop `state` (`Context::drop` runs safely while detached, with its
    //    shared dynamic-module registry detached and slab still live).
    // 2. Retire the native live-thread root edge -> `RetiredCompletion`.
    // 3. Remove and free this owner's `OwnerSlab` from `OwnerSlabRegistry`.
    super::serial_park::drop_under_ticket(&local, state);
    let retired = retire_world.retire_thread_completion(&local, completion);
    let slab_unregistered = if let Some(slab) = slab_ptr {
        // SAFETY: `slab_handle` was dropped at entry, `state` (owning the
        // retiring `Context` and its `OwnerSlot`) was just dropped above, and
        // `&local` proves exclusive serial-turn World authority on this thread.
        unsafe { retire_world.unregister_owner_slab(&local, slab) }
    } else {
        false
    };
    drop(retire_world);

    // Deterministically drop this OS thread's TLS `ObservationWorld` clone
    // UNDER the final ticket (the clone's `Rc` strong count is non-atomic and
    // the next ticket holder's reattach swaps the same block: ThreadSanitizer
    // caught the clear after the give-back racing `swap_carried`), and before
    // publishing exit so `era.finish()` -> `ReturnedEraEnd::from_transfer`
    // never races OS thread TLS teardown. `local` is the witness.
    super::serial_park::clear_thread_observations_under_ticket(&local);

    // G5 Step 3b: return the final serial ticket so the keeper can leave the
    // stop and process `KeeperMsg::Exit` + `Mutator::retire_rooted`.
    give_back(seat, local, &mut port, CarriedRoots::ContextRetired);
    guard.disarm();

    // G5 Step 4: send `KeeperMsg::Exit` (shrinks `Driver::owners`) and retire
    // the `Mutator` from the collector.
    //
    // At this point the owner is ALREADY retired (`Context` dropped, live
    // completion unlinked, slab unregistered, final ticket returned):
    // - `Ok(())`: proceed to Step 6 normally.
    // - `Err(RendezvousError::Poisoned)`: the era is already poisoned; still
    //   run Step 6 (`publish_exit_and_unregister`) so parked joiners wake
    //   instead of wedging, then return `Err(EraPoisonedAfterRetire)` (caller
    //   MUST NOT continue using the poisoned era).
    // - Any other `Err(reason)` in a live, non-poisoned era: terminal
    //   `abort()`, matching Steps 1+2 and 3a, rather than leaving a registered
    //   `Mutator` with no owner.
    let mutator = port.exit();
    match retire_mutator(mutator) {
        Ok(()) => {
            // G5 Step 6: publish `Wait::Exited` in `Control` (consuming
            // `RetiredCompletion` as proof of Steps 1–5), wake all Baton and
            // parallel joiners, and remove the retired participant record.
            owner.publish_exit_and_unregister(retired);
            Ok(ParallelRetireReport { slab_unregistered })
        }
        Err(RendezvousError::Poisoned) => {
            owner.publish_exit_and_unregister(retired);
            Err(ParallelRetireError::EraPoisonedAfterRetire)
        }
        Err(reason) => {
            tracing::error!(
                ?reason,
                "G5 Step 4: owner already retired (Context dropped, completion retired, slab unregistered) but mutator retirement refused in a live era; aborting fail-closed rather than leaving a registered mutator with no owner"
            );
            std::process::abort();
        }
    }
}

/// G5 6-step parallel-owner retirement (`E6P-INTEGRATION-MAP.md` §4 G5,
/// `E5.3-E5.4-THREAD-CONTROL.md` Q7 ruling), as the e53b_thread_join_retire
/// and e54a_mutex_condvar harnesses drive it (this crate's tests). The
/// production owner loop (`run_parallel_opt_in_owner`) retires through
/// `finish_live_turn_for_retire` + `complete_parallel_owner_retirement`
/// directly.
#[cfg(test)]
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn retire_parallel_owner<'era, A>(
    mut state: OwnerSerialState<Context, LocalSerialOwner>,
    owner: ParallelOwnerControl,
    slab_handle: Option<OwnerSlabHandle>,
    mut port: ChannelPort<'era>,
    home: SerialHome,
    activate: impl FnOnce(&mut LocalSerialOwner) -> Result<(), A>,
    finalize: impl FnOnce(&mut Context) -> EvalResult,
    retire_mutator: impl FnOnce(neovm_value::tagged::gc::Mutator<'era>) -> Result<(), RendezvousError>,
) -> Result<ParallelRetireReport, ParallelRetireError> {
    // Drop the parallel slab handle first so no handle or `OwnerSlabLease`
    // can outlive Step 5.
    drop(slab_handle);

    let retire_witness = RootlessTurnWitness::for_test();
    let (grant, guard) = loop {
        match port.request_turn_rootless(&retire_witness) {
            Ok(granted) => break granted,
            Err(PortRefusal::Retry) => std::thread::yield_now(),
            Err(PortRefusal::Poisoned) => {
                return Err(ParallelRetireError::Port(PortRefusal::Poisoned));
            }
            Err(PortRefusal::Failed) => {
                return Err(ParallelRetireError::Port(PortRefusal::Failed));
            }
        }
    };
    let (seat, local, guard) =
        match receive::<ChannelPort<'_>, HostRefusal, A>(home, grant, guard, &mut port, activate) {
            Ok(resumed) => resumed,
            Err(TurnStartRefusal::Receive(reason)) => {
                return Err(ParallelRetireError::Receive(reason));
            }
            Err(TurnStartRefusal::Activate(_)) => return Err(ParallelRetireError::Activate),
            Err(TurnStartRefusal::Port(refusal)) => return Err(ParallelRetireError::Port(refusal)),
            Err(TurnStartRefusal::Turn(_)) => unreachable!("receive does not call Turn::begin"),
        };

    let key = owner.key();
    // A refused `begin` hands the ticket owner out of the block so `state`
    // (the Context and its `ObservationWorld` clone) dies under the ticket,
    // inside the releasing give-back, after the block's borrow of it ends.
    let mut seat_guard = Some((seat, guard));
    let mut refused: Option<(LocalSerialOwner, TurnRefusal<HostRefusal>)> = None;
    let finished = 'begun: {
        let turn = match state.begin(local) {
            Ok(turn) => turn,
            Err(refusal) => {
                refused = Some(refusal);
                break 'begun None;
            }
        };
        let (seat, guard) = seat_guard
            .take()
            .expect("the seat and guard are untouched before begin");
        let live = LiveSerial::from_parts(turn, seat, guard, home);
        Some(finish_live_turn_for_retire(
            live,
            key,
            crate::emacs_core::threads::CompletionExit::Executed,
            |ev| {
                let outcome = finalize(ev);
                crate::emacs_core::threads::release_dying_thread_processes(ev, key.id());
                let _ = crate::emacs_core::threads::finish_make_thread_result(
                    &mut ev.threads,
                    key.id(),
                    outcome,
                );
            },
        ))
    };
    let Some(finished) = finished else {
        let (local, refusal) = refused.expect("a refused begin hands the ticket owner back");
        let (seat, guard) = seat_guard
            .take()
            .expect("a refused begin leaves the seat and guard untouched");
        super::serial_park::give_back_initial_seat_releasing(seat, local, guard, &mut port, state);
        return Err(ParallelRetireError::Begin(refusal));
    };
    complete_parallel_owner_retirement(state, owner, None, port, finished, retire_mutator)
}
