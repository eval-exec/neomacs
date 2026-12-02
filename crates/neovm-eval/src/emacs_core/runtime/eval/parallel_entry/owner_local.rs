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
use super::super::parallel_exec::owner_ports::{
    FunctionCellRead, OwnerArith, OwnerCode, OwnerEscape, OwnerPlain, OwnerPoll, OwnerSealed,
    OwnerSerial, admits_owner_local, call_env_now,
};
use super::super::parallel_exec::vm::{CallEnv, VmEntry, VmExec, VmOutcome};
use super::driver_core::{EscapePhase, TurnStats};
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
use neovm_value::error::{EvalResult, Flow, signal};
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
        match section.detach_and_give_back(ev, Box::new(state)) {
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
    ) -> Result<(), (Box<State<'g, 'p, 'era, A>>, PreDetachParkError)> {
        let started = Instant::now();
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
        give_back(seat, local, state.port);
        guard.disarm();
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
    fn detach_again(&mut self, ev: &mut Context) -> Result<(), Flow> {
        let state = self
            .frame
            .take_state()
            .ok_or_else(|| PreDetachParkError::RebindBusy.into_flow())?;
        self.detach_and_give_back(ev, Box::new(state))
            .map_err(|(state, error)| {
                self.frame.put_state(*state);
                error.into_flow()
            })
    }

    /// The final transition: attached under a ticket with the rebind state
    /// in the frame, as the body's caller expects. Idempotent.
    pub(super) fn leave(&mut self, ev: &mut Context, roots: &[SharedRoot]) {
        if matches!(self.phase, Phase::Local(_)) {
            self.request_and_reattach(ev, roots);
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

    fn serial<R>(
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
        self.detach_again(ctx)?;
        Ok((result, env))
    }

    fn interrupt_pending(&mut self, ctx: &Context) -> bool {
        if self.hint.peek_relaxed() || !ctx.maybe_quit_hot_ok() {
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
                self.detach_again(ctx)?;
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

/// Run the owner's thread `function` with no arguments: owner-locally on
/// [`VmExec`] when [`admitted_entry`] admits it, else today's `ev.apply`
/// under the ticket. Called attached under the owner's ticket; returns
/// attached under a ticket.
pub(super) fn run_owner_thread_function<A>(
    ev: &mut Context,
    frame: &Frame<'_, '_, '_, A>,
    function: Value,
    key: ThreadKey,
    control: &Arc<Control>,
    hint: &SignalHint,
    stats: Option<&Arc<TurnStats>>,
) -> EvalResult {
    let Ok(bc) = admitted_entry(function) else {
        return ev.apply(function, vec![]);
    };
    let env = call_env_now(ev);
    let frame_bytes = bytecode_frame_bytes(bc.max_stack().get());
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
    let code = OwnerCode::new(ObarrayCells(obarray));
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
    if let Some(stats) = stats {
        stats
            .owner_local_dispatches
            .fetch_add(dispatches, Ordering::Relaxed);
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
    section.borrow_mut().leave(ev, &roots);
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
