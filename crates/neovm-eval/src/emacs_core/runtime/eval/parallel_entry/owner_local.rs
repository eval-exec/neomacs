//! The owner-local section of a parallel owner's body (PARALLEL-DEFAULT
//! phase 4, slice 1b): the stretch between two serial tickets in which the
//! owner steps its admitted byte-code on [`VmExec`] with no World access, and
//! the two transitions around it.
//!
//! Before this slice a parallel owner ran its whole body inside ONE ticket
//! (`run_parallel_opt_in_owner` -> `ev.apply`), so the owner-local VM and the
//! admitted catalog were dormant and the turn-free share was 0. The section
//! is the park bridge's protocol (`with_park_scope_on_frame`) with the wait
//! replaced by execution:
//!
//! - **to local**: facade-mark epoch, detach the host (`RootBatchLease` over
//!   the Context's private roots), return the ticket, then
//!   [`ChannelPort::enter_running`] so the Mutator polls instead of sitting
//!   native-stopped;
//! - **owner-local**: `VmExec` steps; every poll edge publishes the
//!   `FrameArena` scan ([`OwnerPoll`]); an escape or an interrupt goes
//!   through [`OwnerSerial::serial`];
//! - **to serial**: request a ticket with the arena's roots published,
//!   receive, reattach, re-enter the owner's thread, and put the rebind state
//!   back in the frame so Lisp that parks inside the ticket finds the bridge.
//!
//! The Mutator never leaves [`ChannelPort`]; the section lends it per poll.
//! Post-detach failures fail closed exactly as the park bridge does
//! (`PostDetachParkError`, F6.1): carrier TLS is parked and the ticket is
//! gone, so no Lisp handler may run on the detached Context.

use super::super::Context;
use super::super::green::{Control, Lifecycle, SignalHint, ThreadKey};
use super::super::parallel_exec::frames::FrameArena;
use super::super::parallel_exec::owner_ports::{
    FunctionCellRead, OwnerArith, OwnerCode, OwnerEscape, OwnerNmjitDispatch, OwnerPlain,
    OwnerPoll, OwnerSealed, OwnerSerial, admits_owner_local, call_env_now,
};
use super::super::parallel_exec::vm::{CallEnv, VmEntry, VmExec, VmOutcome};
use super::driver_core::{EscapePhase, TurnStats};
use super::keeper_custody::CarriedRoots;
use super::keeper_driver::{ChannelLend, ChannelPort};
use super::serial_park::{
    KeeperPort, LendGuard, PortRefusal, SerialRebindFrame, SerialRebindState, TurnStartRefusal,
    give_back, receive,
};
use super::serial_turn::SerialHost;
use super::thread_control::{PostDetachParkError, PreDetachParkError};
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::bytecode::vm::bytecode_frame_bytes;
use crate::emacs_core::bytecode::{ByteCodeFunction, ByteCodeFunctionExt as _, Vm};
use crate::emacs_core::jit::parallel::{
    NmjitCodeRegistry, NmjitPollStatus, assert_not_in_nmjit_leaf_call,
};
#[cfg(feature = "jit")]
use crate::emacs_core::jit::parallel::{
    NmjitDeoptOut, NmjitLoopExit, NmjitPollContext, OwnerRuntimeV2, WorldBases,
    itu_invalidation_seq,
};
use neovm_value::error::{EvalResult, Flow, FlowRef, signal};
use neovm_value::intern::SymId;
use neovm_value::symbol::Obarray;
use neovm_value::tagged::gc::{HeapIdentity, Mutator, RendezvousError};
use neovm_value::tagged::transport::SharedRoot;
use neovm_value::value::Value;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

/// How many poll edges pass between two reads of `Control::lifecycle()`,
/// which takes the scheduler lock. The quit word and the signal hint are
/// atomics and are read at every edge.
const LIFECYCLE_CHECK_PERIOD: u32 = 1024;

type State<'g, 'p, 'era, A> = SerialRebindState<'g, 'p, ChannelLend, ChannelPort<'era>, A>;
type Frame<'g, 'p, 'era, A> = SerialRebindFrame<'g, 'p, ChannelLend, ChannelPort<'era>, A>;

/// Where the owner is relative to its ticket.
enum Phase<'g, 'p, 'era, A> {
    /// Between tickets: the rebind state is held here, the host is detached,
    /// the Mutator is `Mode::Running`.
    Local(Box<State<'g, 'p, 'era, A>>),
    /// Attached under a ticket: the rebind state is in the frame.
    Serial,
}

pub(super) struct OwnerLocalSection<'f, 'g, 'p, 'era, A> {
    frame: &'f Frame<'g, 'p, 'era, A>,
    phase: Phase<'g, 'p, 'era, A>,
    key: ThreadKey,
    control: Arc<Control>,
    hint: SignalHint,
    heap: HeapIdentity,
    /// The World's obarray, read between tickets for the function cell of a
    /// `Call(symbol)` (the row-(j) list in the READY). Safe today because a
    /// ticket is lent inside a keeper stop and the Baton group only runs
    /// inside a standing stop: no writer runs while an owner is between
    /// tickets. Phase 5 removes the standing stop and makes this read an M3
    /// publication obligation.
    obarray: *const Obarray,
    polls_since_lifecycle_check: u32,
    /// The era's counters, for the per-phase ticket timings (slice 2 item 1a).
    stats: Option<Arc<TurnStats>>,
}

fn fail_closed(error: PostDetachParkError) -> ! {
    panic!(
        "neovm internal error: parallel owner-local section failed after detach \
         (carrier TLS parked, ticket returned): {error:?}"
    )
}

impl<'f, 'g, 'p, 'era, A> OwnerLocalSection<'f, 'g, 'p, 'era, A> {
    /// Leave the ticket: detach, give back, run the Mutator. `Err` leaves the
    /// owner attached under its ticket with nothing changed.
    pub(super) fn enter(
        frame: &'f Frame<'g, 'p, 'era, A>,
        ev: &mut Context,
        key: ThreadKey,
        control: Arc<Control>,
        hint: SignalHint,
        stats: Option<Arc<TurnStats>>,
    ) -> Result<Self, PreDetachParkError> {
        let obarray: *const Obarray = &*ev.obarray;
        let state = frame.take_state().ok_or(PreDetachParkError::RebindBusy)?;
        let heap = state.home.heap;
        let mut section = Self {
            frame,
            phase: Phase::Serial,
            key,
            control,
            hint,
            heap,
            obarray,
            polls_since_lifecycle_check: 0,
            stats,
        };
        // The owner's first detach: no ticketed work has run, nothing is
        // held outside the Context.
        match section.detach_and_give_back(ev, Box::new(state), &[]) {
            Ok(()) => Ok(section),
            Err((state, error)) => {
                frame.put_state(*state);
                Err(error)
            }
        }
    }

    /// Steps 1 and 3 of the park bridge: epoch, detach, return the ticket,
    /// then `enter_running`. On a pre-detach refusal the state comes back.
    fn detach_and_give_back(
        &mut self,
        ev: &mut Context,
        mut state: Box<State<'g, 'p, 'era, A>>,
        carried: &[Value],
    ) -> Result<(), (Box<State<'g, 'p, 'era, A>>, PreDetachParkError)> {
        let started = Instant::now();
        // The owner's roots as of the give-back: the Context's private roots
        // (walked here, before the detach parks the Context) plus the values
        // the ticket's work returned into Rust locals (`EscapeRoots`). The
        // ticket carries them; the keeper installs them as this owner's
        // published root set before it retires the grant, so a collection in
        // the give-back..leave-native window covers them.
        let heap = self.heap;
        let mut roots = context_roots(ev, heap);
        roots.extend(carried.iter().map(|value| {
            // SAFETY: the owner is this heap's mutator, attached under its
            // ticket; `value` was produced under that ticket and is live.
            unsafe { SharedRoot::in_heap_identity(heap, *value) }
        }));
        let Some(epoch) = state.port.collect_root_epoch() else {
            return Err((state, PreDetachParkError::MissingEpoch));
        };
        if let Err(refusal) = state
            .ops
            .detach_with(|t| ev.detach_serial_owner_for_collect(epoch, t))
        {
            return Err((state, PreDetachParkError::Detach(refusal)));
        }
        let local = state
            .local_slot
            .take()
            .expect("live serial turn holds its local owner before the owner-local section");
        let (seat, guard) = state
            .active_slot
            .take()
            .expect("live serial turn holds its seat and guard before the owner-local section");
        give_back(seat, local, state.port, CarriedRoots::Roots(roots));
        guard.disarm();
        #[cfg(any(test, feature = "test-support"))]
        {
            let hold = OWNER_GIVEBACK_HOLD_MILLIS_FOR_TEST.load(Ordering::Relaxed);
            if hold != 0 {
                std::thread::sleep(std::time::Duration::from_millis(hold));
            }
        }
        self.record(EscapePhase::DetachGiveBack, started.elapsed());
        let started = Instant::now();
        loop {
            match state.port.enter_running() {
                Ok(_) => break,
                Err(PortRefusal::Retry) => std::thread::yield_now(),
                Err(PortRefusal::Poisoned) => fail_closed(PostDetachParkError::Poisoned),
                Err(PortRefusal::Failed) => fail_closed(PostDetachParkError::Failed),
            }
        }
        self.record(EscapePhase::EnterRunning, started.elapsed());
        self.phase = Phase::Local(state);
        Ok(())
    }

    /// Step 5 of the park bridge: request with the arena's roots published,
    /// receive, reattach, re-enter the thread, put the state back.
    fn request_and_reattach(&mut self, ev: &mut Context, roots: &[SharedRoot]) {
        assert_not_in_nmjit_leaf_call("OwnerLocalSection::request_and_reattach");
        let Phase::Local(mut state) = std::mem::replace(&mut self.phase, Phase::Serial) else {
            return;
        };
        let started = Instant::now();
        let (grant, guard) = loop {
            match state.port.request_turn_with_roots(roots) {
                Ok(granted) => break granted,
                Err(PortRefusal::Retry) => std::thread::yield_now(),
                Err(PortRefusal::Poisoned) => fail_closed(PostDetachParkError::Poisoned),
                Err(PortRefusal::Failed) => fail_closed(PostDetachParkError::Failed),
            }
        };
        self.record(EscapePhase::RequestToGrant, started.elapsed());
        let started = Instant::now();
        let (seat, local, guard) = match receive::<ChannelPort<'era>, std::convert::Infallible, A>(
            state.home,
            grant,
            guard,
            state.port,
            |local| (state.activate)(local),
        ) {
            Ok(resumed) => resumed,
            Err(TurnStartRefusal::Receive(reason)) => {
                fail_closed(PostDetachParkError::Receive(reason))
            }
            Err(TurnStartRefusal::Activate(_)) => fail_closed(PostDetachParkError::Activate),
            Err(TurnStartRefusal::Port(PortRefusal::Poisoned)) => {
                fail_closed(PostDetachParkError::Poisoned)
            }
            Err(TurnStartRefusal::Port(PortRefusal::Failed | PortRefusal::Retry)) => {
                fail_closed(PostDetachParkError::Failed)
            }
            Err(TurnStartRefusal::Turn(_)) => unreachable!("receive does not call Turn::resume"),
        };
        self.record(EscapePhase::Receive, started.elapsed());
        let started = Instant::now();
        *state.local_slot = Some(local);
        *state.active_slot = Some((seat, guard));
        if let Err(refusal) = state.ops.reattach_with(|d, t| ev.reattach(d, t)) {
            fail_closed(PostDetachParkError::Reattach(refusal));
        }
        ev.threads.enter_thread(self.key.id());
        self.frame.put_state(*state);
        self.record(EscapePhase::Reattach, started.elapsed());
    }

    fn record(&self, phase: EscapePhase, took: std::time::Duration) {
        if let Some(stats) = &self.stats {
            stats.record_escape_phase(phase, took);
        }
    }

    /// Back to owner-local after a ticket. A pre-detach refusal here leaves
    /// the owner attached: the section stays `Serial` and reports the
    /// refusal as a Lisp error so the run ends on the ticket path.
    fn detach_again<R: EscapeRoots>(&mut self, ev: &mut Context, result: &R) -> Result<(), Flow> {
        let state = self
            .frame
            .take_state()
            .ok_or_else(|| PreDetachParkError::RebindBusy.into_flow())?;
        let mut carried = Vec::new();
        result.escape_roots(&mut carried);
        self.detach_and_give_back(ev, Box::new(state), &carried)
            .map_err(|(state, error)| {
                self.frame.put_state(*state);
                error.into_flow()
            })
    }

    /// The final transition: attached under a ticket with the rebind state
    /// in the frame, as the body's caller expects. Idempotent.
    pub(super) fn leave<R: EscapeRoots>(
        &mut self,
        ev: &mut Context,
        roots: &[SharedRoot],
        outcome: &R,
    ) {
        if matches!(self.phase, Phase::Local(_)) {
            let heap = self.heap;
            let mut carried = Vec::new();
            outcome.escape_roots(&mut carried);
            let mut roots = roots.to_vec();
            roots.extend(carried.iter().map(|value| {
                // SAFETY: the owner is this heap's mutator; the outcome's
                // values are live until the request is granted.
                unsafe { SharedRoot::in_heap_identity(heap, *value) }
            }));
            self.request_and_reattach(ev, &roots);
        }
    }

    pub(super) fn is_local(&self) -> bool {
        matches!(self.phase, Phase::Local(_))
    }

    /// GNU `post_acquire_global_lock` (thread.c:146-154) for an owner whose
    /// thread function is running: `maybe_quit`, then the injected
    /// `thread-signal` error, then the closing runtime. The thread function
    /// is on the stack, so GNU's `handlerlist` is the thread's top-level
    /// handler (`run_thread`'s `internal_condition_case`, thread.c:736) and
    /// the error is re-signaled now; the ticket path's "newborn before the
    /// first handler" deferral (`deliver_parallel_turn_signal`) does not
    /// apply here, and `finish_make_thread_result` is that handler.
    fn deliver(&self, ev: &mut Context) -> Result<(), Flow> {
        ev.maybe_quit()?;
        if self.hint.check_acquire() || ev.threads.has_pending_thread_signal(self.key.id()) {
            let pending = ev.threads.take_pending_thread_signal(self.key.id());
            self.control.clear_parallel_signal_hint(self.key);
            if let Some(flow) = pending {
                return Err(flow);
            }
        }
        ev.check_parallel_shutdown(self.key)
    }
}

impl<A> OwnerSerial for OwnerLocalSection<'_, '_, '_, '_, A> {
    fn heap(&self) -> HeapIdentity {
        self.heap
    }

    fn with_running_mutator<R>(
        &mut self,
        f: impl FnOnce(&mut Mutator<'_>) -> R,
    ) -> Result<R, RendezvousError> {
        let Phase::Local(state) = &mut self.phase else {
            return Err(RendezvousError::Busy);
        };
        match state.port.running_mutator() {
            Some(mutator) => Ok(f(mutator)),
            None => Err(RendezvousError::Busy),
        }
    }

    fn poll_word_load(&mut self) -> Result<u64, RendezvousError> {
        self.with_running_mutator(|m| m.poll_word_load())
    }

    fn serial<R: EscapeRoots>(
        &mut self,
        ctx: &mut Context,
        roots: &[SharedRoot],
        f: impl FnOnce(&mut Context) -> R,
    ) -> Result<(R, CallEnv), Flow> {
        if !self.is_local() {
            return Err(signal(
                "error",
                vec![Value::string(
                    "neovm internal error: owner-local escape while attached under a ticket",
                )],
            ));
        }
        self.request_and_reattach(ctx, roots);
        let result = f(ctx);
        let env = call_env_now(ctx);
        self.detach_again(ctx, &result)?;
        Ok((result, env))
    }

    fn interrupt_pending(&mut self, ctx: &Context) -> bool {
        if self.hint.peek_relaxed() || !ctx.maybe_quit_hot_ok() {
            return true;
        }
        if self.poll_word_load().is_ok_and(|w| {
            w & (neovm_value::tagged::gc::MutatorEntry::POLL_SIGNAL_PENDING
                | neovm_value::tagged::gc::MutatorEntry::POLL_CLOSING)
                != 0
        }) {
            return true;
        }
        self.polls_since_lifecycle_check += 1;
        if self.polls_since_lifecycle_check >= LIFECYCLE_CHECK_PERIOD {
            self.polls_since_lifecycle_check = 0;
            return self.control.lifecycle() == Lifecycle::Closing;
        }
        false
    }

    fn deliver_interrupt(
        &mut self,
        ctx: &mut Context,
        roots: &[SharedRoot],
    ) -> Result<CallEnv, Flow> {
        self.request_and_reattach(ctx, roots);
        let delivered = self.deliver(ctx);
        let env = call_env_now(ctx);
        match delivered {
            Ok(()) => {
                self.detach_again(ctx, &())?;
                Ok(env)
            }
            // The signal ends the run: stay attached, the caller's `leave`
            // is a no-op and the body records the error under this ticket.
            Err(flow) => Err(flow),
        }
    }
}

struct ObarrayCells(*const Obarray);

impl FunctionCellRead for ObarrayCells {
    fn function_cell(&self, sym: SymId) -> Option<Value> {
        // SAFETY: the pointer was taken from the owner's attached `Context`
        // under a ticket and the World outlives every owner OS thread (the
        // keeper's scope joins them before the era ends). The read happens
        // between tickets; see `OwnerLocalSection::obarray` for why no
        // writer runs then today, and the M3 obligation that replaces it.
        unsafe { (*self.0).symbol_function_id(sym) }
    }
}

/// Whether `function` is a thread function this cut runs owner-locally:
/// materialized, decoded byte-code with no environment, no required
/// parameters, every opcode admitted, and an iterative frame shape. The lazy
/// admission cell is initialized here, under the ticket, so the classifier
/// between tickets never writes it.
fn admitted_entry(function: Value) -> Result<&'static ByteCodeFunction, &'static str> {
    let bc = function
        .bytecode_data_if_materialized()
        .ok_or("not materialized byte-code")?;
    // The probe decodes a lazy GNU string and initializes the shared
    // admission cell; it runs under the ticket, so the classifier between
    // tickets reads a warm cell for this function.
    let admitted = bc
        .lazy_iterative_admission(0)
        .unwrap_or_else(|| Vm::can_enter_eager_interpreter_frame_iteratively(bc, 0));
    if !admitted {
        return Err("the iterative frame admission refused");
    }
    if !admits_owner_local(bc) {
        return Err("an opcode or the environment is outside the owner-local set");
    }
    Ok(bc)
}

/// Why `function` would not run owner-locally, or `None` when it would.
#[cfg(test)]
pub(super) fn entry_refusal_for_test(function: Value) -> Option<&'static str> {
    admitted_entry(function).err()
}

#[cfg(test)]
static CALL_ESCAPES_FOR_TEST: std::sync::Mutex<Vec<super::super::parallel_exec::vm::CallEscape>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn record_call_escapes_for_test(escapes: &[super::super::parallel_exec::vm::CallEscape]) {
    CALL_ESCAPES_FOR_TEST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .extend_from_slice(escapes);
}

/// The `Call(n)` escape reasons every owner-local run recorded so far in
/// this process, then cleared.
#[cfg(test)]
pub(super) fn take_call_escapes_for_test() -> Vec<super::super::parallel_exec::vm::CallEscape> {
    std::mem::take(
        &mut *CALL_ESCAPES_FOR_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

/// Whether Slice 3.1 `nmjit` loop execution is enabled (default: on; disable
/// with `NEOVM_NMJIT=0` for differential benchmarks).
#[cfg(feature = "jit")]
pub(crate) fn nmjit_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("NEOVM_NMJIT").as_deref() != Some(std::ffi::OsStr::new("0"))
    })
}

/// Parallel-owner Slice 3.1 `nmjit` loop runner (`JIT-MODERN-r1`).
///
/// Holds only non-TLS pointers (`poll_word_ptr` pinned in `Arc<MutatorEntry>`
/// and `function_epoch_ptr` pinned in the World's `Obarray::dispatch_cells`)
/// plus `Arc<NmjitCodeRegistry>`.
#[cfg(feature = "jit")]
struct ParallelOwnerNmjitRunner {
    registry: Arc<NmjitCodeRegistry>,
    /// Keep the owner's `MutatorEntry` alive so `poll_word_ptr()` stays valid
    /// for the entire owner-local section.
    mutator_entry: Arc<neovm_value::tagged::gc::MutatorEntry>,
    function_epoch_ptr: *const u64,
    depth_limit: u32,
}

#[cfg(feature = "jit")]
impl OwnerNmjitDispatch for ParallelOwnerNmjitRunner {
    fn try_run_loop(
        &self,
        callee_code: Value,
        args: &[Value],
        arena: &FrameArena,
        safepoint: &mut dyn FnMut(
            &mut dyn FnMut(HeapIdentity) -> Result<Vec<SharedRoot>, RendezvousError>,
        ) -> Result<NmjitPollStatus, RendezvousError>,
    ) -> Option<Result<Value, RendezvousError>> {
        if !nmjit_enabled() {
            return None;
        }
        let bc = callee_code.bytecode_data_if_materialized()?;
        // Lock-free per-template fast path (`S2` / `D2` / `Q6`):
        // - ineligible functions return `None` in 1 Acquire load (zero mutex);
        // - compiled loops return a dispatch handle in 3 Acquire loads (zero mutex).
        let dispatch = self
            .registry
            .lookup_or_compile_loop_fast(bc)
            .ok()
            .flatten()?;

        let world_bases = WorldBases::new(self.function_epoch_ptr, itu_invalidation_seq());
        let mut deopt_out = NmjitDeoptOut::empty();
        let mut rt = OwnerRuntimeV2::new(
            self.mutator_entry.poll_word_ptr(),
            &world_bases,
            &self.registry,
            &mut deopt_out,
            self.depth_limit,
        );
        rt.native_depth = 1;

        let registry_ref = &*self.registry;
        let mut poll_error: Option<RendezvousError> = None;
        let mut on_poll = |rt_ref: &mut OwnerRuntimeV2, _ret_pc: usize| -> NmjitPollStatus {
            let anchor = rt_ref.last_anchor();
            let mut build_roots = |heap: HeapIdentity| -> Result<Vec<SharedRoot>, RendezvousError> {
                let mut out = Vec::new();
                // SAFETY: `anchor` was just linked by `nmjit_poll_slow_rust`
                // on the current owner thread and stays pinned across the poll.
                unsafe {
                    arena.publish_scan_with_native_in(heap, anchor, registry_ref, &mut out)?;
                }
                Ok(out)
            };
            match safepoint(&mut build_roots) {
                Ok(status) => status,
                Err(err) => {
                    poll_error = Some(err);
                    NmjitPollStatus::Error
                }
            }
        };
        let mut poll_ctx = NmjitPollContext {
            on_poll: &mut on_poll,
            last_error: None,
        };
        rt.poll_ctx = std::ptr::from_mut(&mut poll_ctx).cast::<()>();

        let mut result = Value::NIL;
        // SAFETY: `dispatch` came from `self.registry` in the live open era,
        // the parallel owner holds active `RunAccess`, `rt` + `poll_ctx` +
        // `world_bases` + `self.mutator_entry` stay pinned for the entire call,
        // and `callee_code`/`args` are valid tagged `Value` words rooted in
        // `FrameArena`.
        let exit = unsafe {
            self.registry.run_loop_dispatch(
                dispatch,
                &mut rt,
                callee_code,
                bc.constants().as_slice(),
                args,
                &mut result,
            )
        };
        rt.poll_ctx = std::ptr::null_mut();

        match exit {
            Ok(NmjitLoopExit::Returned) => Some(Ok(result)),
            Ok(NmjitLoopExit::Deopt) => None,
            Ok(NmjitLoopExit::Error) => {
                Some(Err(poll_error.unwrap_or(RendezvousError::Publication)))
            }
            Err(_) => None,
        }
    }
}

/// What a ticketed escape returns into Rust locals and must publish before the
/// ticket goes back: the boundary a value may not cross unrooted.
///
/// The owner is `NativeStopped` from the give-back until it leaves native, and
/// a keeper collection in that window reads the owner's published root set
/// without waiting for it. Every type an escape can return therefore says,
/// here, which `Value`s it holds outside the Context; `detach_again` carries
/// them into the returned ticket (`CarriedRoots::Roots`) and the keeper
/// installs them as the owner's roots before the grant is retired.
///
/// No blanket impl, no default method body, never reached through a generic
/// helper that could pick a fallback: a new escape arm with a new return type
/// does not compile until it says what it roots (the contract fixture
/// `escape_roots_requires_an_impl` holds that line). A `Flow` carries its
/// payload too: its in-flight pin roots it only while the pin's registry is
/// the Context's, which a `Flow` built while detached does not have.
#[doc(hidden)]
pub trait EscapeRoots {
    fn escape_roots(&self, out: &mut Vec<Value>);
}

/// A delivered interrupt returns no value: `deliver` ran `maybe_quit` and the
/// pending `thread-signal` under the ticket, and a `Flow` it raised is pinned.
impl EscapeRoots for () {
    fn escape_roots(&self, _out: &mut Vec<Value>) {}
}

impl EscapeRoots for Value {
    fn escape_roots(&self, out: &mut Vec<Value>) {
        out.push(*self);
    }
}

/// A `Flow`'s Lisp payload. Its in-flight pin roots it only while the pin's
/// registry is the Context's; a `Flow` built while the owner is detached
/// (`Phase::Local`, the carrier TLS parked) pins into an orphan registry no
/// walk reaches (gcfix #18157 B3), so the payload is carried explicitly.
impl EscapeRoots for Flow {
    fn escape_roots(&self, out: &mut Vec<Value>) {
        match self.kind() {
            FlowRef::Signal(signal) => {
                out.extend(signal.data.iter().copied());
                if let Some(raw) = signal.raw_data {
                    out.push(raw);
                }
            }
            FlowRef::Throw(throw) => {
                out.push(throw.tag);
                out.push(throw.value);
            }
            FlowRef::ThreadBlocked(blocked) => {
                out.push(blocked.blocker);
                out.push(blocked.remaining_forms);
            }
            FlowRef::Shutdown(_) => {}
        }
    }
}

impl EscapeRoots for EvalResult {
    fn escape_roots(&self, out: &mut Vec<Value>) {
        match self {
            Ok(value) => out.push(*value),
            Err(flow) => flow.escape_roots(out),
        }
    }
}

impl EscapeRoots for VmOutcome {
    fn escape_roots(&self, out: &mut Vec<Value>) {
        match self {
            // `pending` is a root handle inside the arena, which the final
            // ticket's roots scan.
            VmOutcome::Done { .. } => {}
            VmOutcome::Signaled(flow) => flow.escape_roots(out),
            VmOutcome::VoidVariable { symbol } => out.push(*symbol),
            VmOutcome::MissingCore { .. } => {}
            // An engine fault names a contract, not a Lisp value.
            VmOutcome::Fault(_) => {}
        }
    }
}

/// The owner Context's private roots as shared roots of HEAP: every word of
/// `trace_private_roots` (a bare symbol is not `is_heap_object`, an uninterned
/// one is a heap root; the collector ignores immediates).
fn context_roots(ctx: &Context, heap: HeapIdentity) -> Vec<SharedRoot> {
    let mut values = Vec::new();
    ctx.trace_private_roots(&mut values);
    values
        .into_iter()
        // SAFETY: `SharedRoot::in_heap_identity` requires a mutator of `heap`
        // and a live value whose traced objects belong to that heap. The owner
        // is that mutator and its Context holds every value until the
        // publication completes.
        .map(|value| unsafe { SharedRoot::in_heap_identity(heap, value) })
        .collect()
}

/// Test-only stimulus for the give-back window: hold the owner between the
/// give-back and leaving native for this long, so Main's next collection runs
/// while the owner is `NativeStopped` and covered by the roots its ticket
/// carried. Forces the interleaving the parallel-owner rows describe instead
/// of waiting for it.
#[cfg(any(test, feature = "test-support"))]
static OWNER_GIVEBACK_HOLD_MILLIS_FOR_TEST: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn arm_owner_giveback_hold_for_test(hold: std::time::Duration) {
    OWNER_GIVEBACK_HOLD_MILLIS_FOR_TEST.store(
        u64::try_from(hold.as_millis()).unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
}

/// Run the owner's thread `function` with no arguments: owner-locally on
/// [`VmExec`] (with Slice 3.1 `nmjit` loop dispatch when available) when
/// [`admitted_entry`] admits it, else today's `ev.apply` under the ticket.
/// Called attached under the owner's ticket; returns attached under a ticket.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_owner_thread_function<A>(
    ev: &mut Context,
    frame: &Frame<'_, '_, '_, A>,
    function: Value,
    key: ThreadKey,
    control: &Arc<Control>,
    hint: &SignalHint,
    stats: Option<&Arc<TurnStats>>,
    nmjit_registry: Option<&Arc<NmjitCodeRegistry>>,
) -> EvalResult {
    let Ok(bc) = admitted_entry(function) else {
        return ev.apply(function, vec![]);
    };
    let env = call_env_now(ev);
    let frame_bytes = bytecode_frame_bytes(bc.max_stack().get());
    #[cfg(feature = "jit")]
    let function_epoch_ptr: *const u64 = ev.obarray.function_epoch_word_ptr();
    let section = match OwnerLocalSection::enter(
        frame,
        ev,
        key,
        Arc::clone(control),
        hint.clone(),
        stats.cloned(),
    ) {
        Ok(section) => Rc::new(RefCell::new(section)),
        Err(_refusal) => return ev.apply(function, vec![]),
    };
    let obarray = section.borrow().obarray;
    let mut vm = VmExec::new(
        &(),
        OwnerEscape::new(Rc::clone(&section)),
        OwnerSealed,
        OwnerArith,
        OwnerPlain,
        OwnerPoll::new(Rc::clone(&section)),
    );
    vm.set_call_env(env);
    #[cfg(feature = "jit")]
    let code = {
        let base = OwnerCode::new(ObarrayCells(obarray));
        let mutator_entry = section
            .borrow_mut()
            .with_running_mutator(|m| m.entry())
            .ok();
        match (nmjit_registry, mutator_entry) {
            (Some(reg), Some(entry)) => base.with_nmjit(Box::new(ParallelOwnerNmjitRunner {
                registry: Arc::clone(reg),
                mutator_entry: entry,
                function_epoch_ptr,
                depth_limit: env.depth_limit,
            })),
            _ => base,
        }
    };
    #[cfg(not(feature = "jit"))]
    let code = {
        let _ = nmjit_registry;
        OwnerCode::new(ObarrayCells(obarray))
    };
    let outcome = vm.run_with_code(
        ev,
        &code,
        VmEntry {
            function,
            code: function,
            frame_bytes,
        },
    );
    #[cfg(test)]
    record_call_escapes_for_test(vm.call_escapes());
    let (dispatches, escapes) = vm.take_run_counters();
    let nmjit_dispatches = vm.take_nmjit_dispatches();
    if let Some(stats) = stats {
        stats
            .owner_local_dispatches
            .fetch_add(dispatches, Ordering::Relaxed);
        stats
            .nmjit_dispatches
            .fetch_add(nmjit_dispatches, Ordering::Relaxed);
        stats.escapes.fetch_add(escapes, Ordering::Relaxed);
    }
    // Back under a ticket with the arena's roots (the `Done` root among
    // them) published for the stop that lends it.
    let roots = {
        let section = section.borrow();
        let mut out = Vec::new();
        if let Err(error) = vm.arena().publish_scan_in(section.heap(), &mut out) {
            tracing::error!(
                ?error,
                "owner-local arena scan refused before the final ticket"
            );
            fail_closed(PostDetachParkError::Failed);
        }
        out
    };
    section.borrow_mut().leave(ev, &roots, &outcome);
    match outcome {
        VmOutcome::Done { pending } => vm.take(pending).map_err(|error| {
            signal(
                "error",
                vec![Value::string(format!(
                    "neovm internal error: owner-local result root refused: {error:?}"
                ))],
            )
        }),
        VmOutcome::Signaled(flow) => Err(flow),
        VmOutcome::VoidVariable { symbol } => Err(signal("void-variable", vec![symbol])),
        VmOutcome::MissingCore { name } => Err(signal(
            "error",
            vec![Value::string(format!(
                "neovm internal error: owner-local VM has no core for {name}"
            ))],
        )),
        VmOutcome::Fault(fault) => {
            tracing::error!(?fault, "owner-local VM fault");
            Err(signal(
                "error",
                vec![Value::string(format!(
                    "neovm internal error: owner-local VM fault: {fault:?}"
                ))],
            ))
        }
    }
}
