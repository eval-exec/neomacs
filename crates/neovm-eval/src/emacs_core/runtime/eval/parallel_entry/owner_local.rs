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
    CalleeAdmission, FunctionCellRead, OwnerArith, OwnerCode, OwnerEscape, OwnerNmjitDispatch,
    OwnerPlain, OwnerPoll, OwnerSealed, OwnerSerial, admits_owner_local, call_env_now,
    peek_callee_admission,
};
use super::super::parallel_exec::vm::{CallEnv, CallEscape, VmEntry, VmExec, VmOutcome};
use super::driver_core::{EscapeAttribution, EscapePhase, LocalEscapeStats, TurnStats};
use super::escape_class::classify_entry_refusal;
use super::keeper_custody::CarriedRoots;
use super::keeper_driver::{ChannelLend, ChannelPort};
use super::owner_book::{BookCloseError, OwnerAlloc, OwnerRoots, RegionClosed};
use super::owner_reserve_hub::OwnerReserveHub;
use super::serial_detach::DetachedSnapshot;
use super::serial_park::{
    KeeperPort, LendGuard, PortRefusal, SerialRebindFrame, SerialRebindState, TurnStartRefusal,
    give_back, receive,
};
use super::serial_turn::SerialHost;
use super::thread_control::{PostDetachParkError, PreDetachParkError};
use crate::emacs_core::bytecode::owner_mode::{OwnerPollCause, OwnerPollWords, OwnerVmPort};
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::bytecode::vm::bytecode_frame_bytes;
use crate::emacs_core::bytecode::{ByteCodeFunction, ByteCodeFunctionExt as _, Vm};
use crate::emacs_core::eval::world::poll::{PollOutcome, poll_vm_back_edge};
use crate::emacs_core::jit::parallel::{
    NmjitCodeRegistry, NmjitPollStatus, assert_not_in_nmjit_leaf_call,
};
#[cfg(feature = "jit")]
use crate::emacs_core::jit::parallel::{
    NmjitDeoptOut, NmjitPollContext, NmjitRunOutcome, OwnerRuntimeV2, WorldBases,
    itu_invalidation_seq,
};
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::intern::SymId;
use neovm_value::symbol::Obarray;
use neovm_value::tagged::gc::{HeapIdentity, Mutator, MutatorEntry, RendezvousError};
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
    /// What the owner may read of World variables while detached, as its
    /// last detach minted it (`TurnHostOps::detach_owner_for_collect`).
    detached: DetachedSnapshot,
    /// Shared quit request handle (owner-tagged) so detached polls and `nmjit`
    /// safepoints claim quits atomically through the ONE `try_claim_quit` path
    /// without escaping for inhibited/deferred/already-claimed presses.
    quit_requested: neovm_value::quit::QuitRequest,
    /// A `QuitClaim` already won atomically while detached, carried across
    /// the ticket request and applied in [`Self::deliver`] before `maybe_quit`.
    pending_quit_claim: Option<neovm_value::quit::QuitClaim>,
    /// The era's counters, for the per-phase ticket timings (slice 2 item 1a).
    stats: Option<Arc<TurnStats>>,
    /// Per-owner non-atomic escape accumulator flushed into `stats` on
    /// `leave()` / `Drop` so hot escapes perform zero shared atomic RMWs.
    local_stats: LocalEscapeStats,
    /// The owner's allocation book (ALLOCATION A1). Closed, and the close
    /// verified, before every publication of the owner's roots.
    book: OwnerAlloc,
}

impl<A> Drop for OwnerLocalSection<'_, '_, '_, '_, A> {
    fn drop(&mut self) {
        self.flush_local_stats();
    }
}

/// The owner's book: uses the per-era production [`OwnerReserveHub`] when
/// present; armed A1 test rows override with `test_grants::Arm`, and explicit
/// `NoGrants` rows override with `ForceNoGrantsForTest`.
fn new_owner_book(
    key: neovm_value::tagged::gc::MutatorKey,
    owner_reserves: Option<&Arc<OwnerReserveHub>>,
    gc_stress: bool,
) -> OwnerAlloc {
    #[cfg(test)]
    if super::owner_book::test_grants::enabled() {
        return OwnerAlloc::with_channel(key, super::owner_book::test_grants::channel_for(key));
    }
    #[cfg(test)]
    if super::owner_book::force_no_grants_for_test_enabled() {
        return OwnerAlloc::for_owner(key);
    }
    if let Some(hub) = owner_reserves {
        return OwnerAlloc::with_channel_and_stop_free(key, hub.endpoint_for(key), !gc_stress);
    }
    OwnerAlloc::for_owner(key)
}

/// A publication whose book would not close: the owner is detached and
/// cannot signal, so this fails closed like the other post-detach refusals.
fn fail_closed_book(error: BookCloseError, at: &str) -> ! {
    panic!(
        "neovm internal error: parallel owner's allocation book refused to close \
         before a publication ({at}): {error:?}"
    )
}

fn fail_closed(error: PostDetachParkError) -> ! {
    panic!(
        "neovm internal error: parallel owner-local section failed after detach \
         (carrier TLS parked, ticket returned): {error:?}"
    )
}

impl<'f, 'g, 'p, 'era, A> OwnerLocalSection<'f, 'g, 'p, 'era, A> {
    #[inline(always)]
    fn alloc_cons_local(&mut self, car: Value, cdr: Value) -> Option<Value> {
        match &self.phase {
            Phase::Local(state) => {
                self.book
                    .alloc_cons_with_mutator(state.port.mutator_view(), car, cdr)
            }
            Phase::Serial => self.book.alloc_cons(car, cdr),
        }
    }

    /// Leave the ticket: detach, give back, run the Mutator. `Err` leaves the
    /// owner attached under its ticket with nothing changed.
    pub(super) fn enter(
        frame: &'f Frame<'g, 'p, 'era, A>,
        ev: &mut Context,
        key: ThreadKey,
        control: Arc<Control>,
        hint: SignalHint,
        stats: Option<Arc<TurnStats>>,
        owner_reserves: Option<&Arc<OwnerReserveHub>>,
    ) -> Result<Self, PreDetachParkError> {
        let obarray: *const Obarray = &*ev.obarray;
        let state = frame.take_state().ok_or(PreDetachParkError::RebindBusy)?;
        let heap = state.home.heap;
        let owner_key = state.port.mutator_view().key();
        let mut section = Self {
            frame,
            phase: Phase::Serial,
            key,
            control,
            hint,
            heap,
            obarray,
            polls_since_lifecycle_check: 0,
            detached: DetachedSnapshot::default(),
            quit_requested: ev
                .quit_requested
                .with_non_main_owner(key != ThreadKey::Main),
            pending_quit_claim: None,
            stats,
            local_stats: LocalEscapeStats::default(),
            book: new_owner_book(owner_key, owner_reserves, ev.gc_stress),
        };
        // The owner's first detach: no ticketed work has run, nothing is
        // held outside the Context.
        match section.detach_and_give_back(ev, Box::new(state), &[]) {
            Ok(_) => Ok(section),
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
    ) -> Result<Option<Instant>, (Box<State<'g, 'p, 'era, A>>, PreDetachParkError)> {
        let t0 = self.stats.as_ref().map(|_| Instant::now());
        // The owner's roots as of the give-back: the Context's private roots
        // (walked here, before the detach parks the Context) plus the values
        // the ticket's work returned into Rust locals (`EscapeRoots`). The
        // ticket carries them; the keeper installs them as this owner's
        // published root set before it retires the grant, so a collection in
        // the give-back..leave-native window covers them.
        let heap = self.heap;
        // ALLOCATION A1: the book closes before the give-back publishes.
        let closed = match self.book.close(state.port.mutator_view()) {
            Ok(closed) => closed,
            Err(error) => return Err((state, PreDetachParkError::OwnerBook(error))),
        };
        let roots = OwnerRoots::new(ev, heap, carried, &closed).into_vec();
        let Some(epoch) = state.port.collect_root_epoch() else {
            return Err((state, PreDetachParkError::MissingEpoch));
        };
        // The detach mints what the owner may read of the World until its
        // next ticket. `ParkRootToken` is a zero-sized proof with no `Drop`
        // effect that authorizes a follow-up `request_turn_rootless`; this
        // bridge never re-enters rootless (`give_back` below carries `roots`
        // directly and `request_and_reattach` calls `request_turn_with_roots`),
        // so discarding `_park_token` here is sound.
        match state
            .ops
            .detach_owner_for_collect_closed(ev, epoch, &closed)
        {
            Ok((snapshot, _park_token)) => self.detached = snapshot,
            Err(refusal) => return Err((state, PreDetachParkError::Detach(refusal))),
        }
        // Return this OS thread's single `ReclaimParticipant` from the detached
        // `Context` back to `state.port.mutator` before `give_back` +
        // `enter_running()` so `Mode::Running` re-pins the exact same slot (Item 4).
        state.port.reclaim_from_context(ev);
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
        #[cfg(test)]
        self.book
            .note_spot_for_test(super::owner_book::test_grants::Spot::GiveBackWindow);
        #[cfg(any(test, feature = "test-support"))]
        {
            let hold = OWNER_GIVEBACK_HOLD_MILLIS_FOR_TEST.load(Ordering::Relaxed);
            if hold != 0 {
                // A row that places a grant in this window (ALLOCATION A1)
                // re-enters as soon as it is bound.
                let until = Instant::now() + std::time::Duration::from_millis(hold);
                while Instant::now() < until && !self.book.give_back_hold_done_for_test() {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
        }
        let t1 = t0.map(|start| {
            let now = Instant::now();
            self.local_stats.record_phase(
                EscapePhase::DetachGiveBack,
                now.saturating_duration_since(start),
            );
            now
        });
        loop {
            match state.port.enter_running() {
                Ok(_) => break,
                Err(PortRefusal::Retry) => std::thread::yield_now(),
                Err(PortRefusal::Poisoned) => fail_closed(PostDetachParkError::Poisoned),
                Err(PortRefusal::Failed) => fail_closed(PostDetachParkError::Failed),
            }
        }
        let t2 = t1.map(|start| {
            let now = Instant::now();
            self.local_stats.record_phase(
                EscapePhase::EnterRunning,
                now.saturating_duration_since(start),
            );
            now
        });
        #[cfg(test)]
        self.book
            .note_spot_for_test(super::owner_book::test_grants::Spot::Running);
        self.phase = Phase::Local(state);
        Ok(t2)
    }

    /// Step 5 of the park bridge: request with the arena's roots published,
    /// receive, reattach, re-enter the thread, put the state back.
    /// CLOSED: the book closed before ROOTS were walked (ALLOCATION A1); the
    /// request publishes them for the stop that lends the ticket.
    /// Returns the wait-to-grant duration (`RequestToGrant`).
    fn request_and_reattach(
        &mut self,
        ev: &mut Context,
        roots: &[SharedRoot],
        _closed: &RegionClosed,
    ) -> std::time::Duration {
        assert_not_in_nmjit_leaf_call("OwnerLocalSection::request_and_reattach");
        let Phase::Local(mut state) = std::mem::replace(&mut self.phase, Phase::Serial) else {
            return std::time::Duration::ZERO;
        };
        let t0 = self.stats.as_ref().map(|_| Instant::now());
        let (grant, guard) = loop {
            match state.port.request_turn_with_roots(roots) {
                Ok(granted) => break granted,
                Err(PortRefusal::Retry) => std::thread::yield_now(),
                Err(PortRefusal::Poisoned) => fail_closed(PostDetachParkError::Poisoned),
                Err(PortRefusal::Failed) => fail_closed(PostDetachParkError::Failed),
            }
        };
        let (wait_to_grant, t1) = match t0 {
            Some(start) => {
                let now = Instant::now();
                let wait = now.saturating_duration_since(start);
                self.local_stats
                    .record_phase(EscapePhase::RequestToGrant, wait);
                (wait, Some(now))
            }
            None => (std::time::Duration::ZERO, None),
        };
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
        let t2 = t1.map(|start| {
            let now = Instant::now();
            self.local_stats
                .record_phase(EscapePhase::Receive, now.saturating_duration_since(start));
            now
        });
        *state.local_slot = Some(local);
        *state.active_slot = Some((seat, guard));
        // G6 B.1 invariant: lend & pin this OS thread's single
        // `ReclaimParticipant` from `state.port.mutator` (currently
        // `EPOCH_INACTIVE` in `NativeStopped`) onto the `Context` BEFORE
        // `reattach_mid_turn` unstows World state, switches buffers, resumes
        // JIT pins, or retires parked RootBatchLeases.
        state.port.lend_reclaim_to_context(ev);
        if let Err(refusal) = state.ops.reattach_with(|d, t| ev.reattach_mid_turn(d, t)) {
            fail_closed(PostDetachParkError::Reattach(refusal));
        }
        ev.threads.enter_thread(self.key.id());
        self.frame.put_state(*state);
        if let Some(start) = t2 {
            let now = Instant::now();
            self.local_stats
                .record_phase(EscapePhase::Reattach, now.saturating_duration_since(start));
        }
        wait_to_grant
    }

    fn record_escape_class(
        &mut self,
        attribution: EscapeAttribution,
        wait: std::time::Duration,
        hold: std::time::Duration,
    ) {
        if self.stats.is_some() {
            self.local_stats.record_class(attribution, wait, hold);
        }
    }

    fn flush_local_stats(&mut self) {
        if let Some(stats) = &self.stats {
            self.local_stats.flush_into(stats);
        }
    }

    /// Back to owner-local after a ticket. A pre-detach refusal here leaves
    /// the owner attached: the section stays `Serial` and reports the
    /// refusal as a Lisp error so the run ends on the ticket path.
    fn detach_again<R: EscapeRoots + ?Sized>(
        &mut self,
        ev: &mut Context,
        result: &R,
    ) -> Result<Option<Instant>, Flow> {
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
        closed: &RegionClosed,
    ) {
        if matches!(self.phase, Phase::Local(_)) {
            let heap = self.heap;
            let mut carried = Vec::new();
            outcome.escape_roots(&mut carried);
            let mut roots = roots.to_vec();
            extend_with_carried(&mut roots, heap, &carried);
            self.request_and_reattach(ev, &roots, closed);
            if let Some(claim) = self.pending_quit_claim.take() {
                ev.apply_quit_claim(claim);
            }
        }
        self.flush_local_stats();
    }

    pub(super) fn is_local(&self) -> bool {
        matches!(self.phase, Phase::Local(_))
    }

    /// Close and verify the owner's book while it is between tickets: the
    /// proof every publication of its roots takes (ALLOCATION A1).
    fn close_owner_book(&mut self) -> Result<RegionClosed, BookCloseError> {
        let Self { phase, book, .. } = self;
        let Phase::Local(state) = phase else {
            return Err(BookCloseError::NotLocal);
        };
        book.close(state.port.mutator_view())
    }

    /// The serial owner's final transition: [`Self::leave`] with the
    /// Context's roots, published only after the book closes. A no-op when a
    /// signal already left the owner attached.
    pub(super) fn leave_owner<R: EscapeRoots>(&mut self, ev: &mut Context, outcome: &R) {
        if !self.is_local() {
            return;
        }
        let closed = self
            .close_owner_book()
            .unwrap_or_else(|error| fail_closed_book(error, "leave"));
        #[cfg(test)]
        self.book
            .note_spot_for_test(super::owner_book::test_grants::Spot::Exiting);
        #[cfg(test)]
        self.wait_for_exit_grant_for_test(ev, &closed);
        let roots = OwnerRoots::new(ev, self.heap, &[], &closed);
        self.leave(ev, roots.as_slice(), outcome, &closed);
    }

    /// A row that grants only at `Exiting` (ALLOCATION A1) holds the leaving
    /// owner here, after its book's last close and before its final ticket
    /// request, until a grant is bound for it. The owner keeps polling with
    /// that close's proof, so Main's collection parks it here and binds the
    /// grant; no later miss or close takes it.
    #[cfg(test)]
    fn wait_for_exit_grant_for_test(&mut self, ev: &mut Context, closed: &RegionClosed) {
        if !super::owner_book::test_grants::exit_handshake_armed() {
            return;
        }
        let heap = self.heap;
        let deadline = Instant::now() + std::time::Duration::from_secs(120);
        while !self.book.grant_waiting_for_test() {
            assert!(
                Instant::now() < deadline,
                "a grant reached the leaving owner within 120 s"
            );
            let polled = self.poll_running(
                closed,
                |mutator, roots| poll_vm_back_edge(mutator, roots),
                || Ok(OwnerRoots::new(ev, heap, &[], closed).into_vec()),
            );
            assert!(
                matches!(polled, Ok(_)),
                "the leaving owner's poll was refused: {polled:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// GNU `post_acquire_global_lock` (thread.c:146-154) for an owner whose
    /// thread function is running: `maybe_quit`, then the injected
    /// `thread-signal` error, then the closing runtime. The thread function
    /// is on the stack, so GNU's `handlerlist` is the thread's top-level
    /// handler (`run_thread`'s `internal_condition_case`, thread.c:736) and
    /// the error is re-signaled now; the ticket path's "newborn before the
    /// first handler" deferral (`deliver_parallel_turn_signal`) does not
    /// apply here, and `finish_make_thread_result` is that handler.
    fn deliver(&mut self, ev: &mut Context) -> Result<(), Flow> {
        if let Some(claim) = self.pending_quit_claim.take() {
            ev.apply_quit_claim(claim);
        }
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

    /// Non-blocking detached quit check using the ONE `QuitRequest::try_claim_quit`
    /// CAS plus `DetachedSnapshot` + interim `global_quit_flags` (`Acquire`).
    ///
    /// Split-borrow helper so `has_pending_quit_for_nmjit` checks
    /// `&self.quit_requested` directly with zero per-safepoint `Arc` clone
    /// (`#21794` F5).
    fn poll_detached_quit_fields(
        detached: &DetachedSnapshot,
        pending_quit_claim: &mut Option<neovm_value::quit::QuitClaim>,
        quit_requested: &neovm_value::quit::QuitRequest,
    ) -> bool {
        if pending_quit_claim.is_some() {
            return true;
        }
        let async_low = neovm_value::quit::ASYNC_ATTENTION.load();
        const NON_QUIT_ASYNC_MASK: u32 = (neovm_value::quit::AsyncSource::ProfilerTick as u32)
            | (neovm_value::quit::AsyncSource::OsSignal as u32)
            | (neovm_value::quit::AsyncSource::TerminationSignal as u32);
        if async_low & NON_QUIT_ASYNC_MASK != 0 {
            return true;
        }
        let global = quit_requested.load_global_quit_flags();
        let inhibit_quit = detached.inhibit_quit.resolve(global.inhibit_quit);
        let raw_quit_flag = detached.raw_quit_flag.resolve(global.quit_flag);
        let throw_on_input = detached.throw_on_input.resolve(global.throw_on_input);
        if async_low & neovm_value::quit::QUIT_REQUEST_MASK != 0 {
            let poll = neovm_value::quit::QuitPollState {
                inhibit_quit,
                raw_quit_flag_non_nil: raw_quit_flag,
            };
            match quit_requested.try_claim_quit(poll, neovm_value::quit::TtyEscapePolicy::Suppress)
            {
                claim @ (neovm_value::quit::QuitClaim::Normal { .. }
                | neovm_value::quit::QuitClaim::ForceQuit { .. }) => {
                    *pending_quit_claim = Some(claim);
                    return true;
                }
                neovm_value::quit::QuitClaim::None
                | neovm_value::quit::QuitClaim::ControllingTtyEscape => {}
            }
        }
        (raw_quit_flag || throw_on_input) && !inhibit_quit
    }

    fn poll_detached_quit(&mut self, quit_requested: &neovm_value::quit::QuitRequest) -> bool {
        Self::poll_detached_quit_fields(
            &self.detached,
            &mut self.pending_quit_claim,
            quit_requested,
        )
    }
}

impl<A> OwnerLocalSection<'_, '_, '_, '_, A> {
    /// Read the running `Mutator` (its entry, its poll word). Shared only: a
    /// poll, which can park and publish, goes through
    /// [`OwnerSerial::poll_running`], which takes the closed-book proof and
    /// carries the park signal.
    fn read_running_mutator<R>(
        &mut self,
        f: impl FnOnce(&Mutator<'_>) -> R,
    ) -> Result<R, RendezvousError> {
        let Phase::Local(state) = &mut self.phase else {
            return Err(RendezvousError::Busy);
        };
        match state.port.running_mutator() {
            Some(mutator) => Ok(f(mutator)),
            None => Err(RendezvousError::Busy),
        }
    }
}

impl<A> OwnerSerial for OwnerLocalSection<'_, '_, '_, '_, A> {
    fn heap(&self) -> HeapIdentity {
        self.heap
    }

    fn close_book(&mut self) -> Result<RegionClosed, RendezvousError> {
        self.close_owner_book().map_err(|error| {
            tracing::error!(
                ?error,
                "owner's allocation book refused to close before a publication"
            );
            RendezvousError::Publication
        })
    }

    fn poll_running(
        &mut self,
        _closed: &RegionClosed,
        poll: impl FnOnce(
            &mut Mutator<'_>,
            &mut dyn FnMut() -> Result<Vec<SharedRoot>, RendezvousError>,
        ) -> Result<PollOutcome, RendezvousError>,
        roots: impl FnMut() -> Result<Vec<SharedRoot>, RendezvousError>,
    ) -> Result<PollOutcome, RendezvousError> {
        let Phase::Local(state) = &mut self.phase else {
            return Err(RendezvousError::Busy);
        };
        let Some((mutator, park)) = state.port.running_mutator_with_park() else {
            return Err(RendezvousError::Busy);
        };
        park.poll(mutator, poll, roots)
    }

    fn native_extent_running(
        &mut self,
        _closed: &RegionClosed,
        roots: &[SharedRoot],
        body: &mut dyn FnMut(),
    ) -> Result<(), RendezvousError> {
        let Phase::Local(state) = &mut self.phase else {
            return Err(RendezvousError::Busy);
        };
        let Some((mutator, park)) = state.port.running_mutator_with_park() else {
            return Err(RendezvousError::Busy);
        };
        // The return to `Mode::Running` at the end of the extent waits out
        // an open stop, so the signal is raised once the body is done.
        let mut parked = None;
        let returned = mutator.with_native_extent(roots, |_| {
            body();
            parked = Some(park.parking());
        });
        drop(parked);
        returned.map(|_| ())
    }

    fn poll_word_load(&mut self) -> Result<u64, RendezvousError> {
        self.read_running_mutator(|m| m.poll_word_load())
    }

    fn serial<R: EscapeRoots>(
        &mut self,
        ctx: &mut Context,
        roots: &[SharedRoot],
        closed: &RegionClosed,
        f: impl FnOnce(&mut Context) -> (EscapeAttribution, R),
    ) -> Result<(R, CallEnv), Flow> {
        if !self.is_local() {
            return Err(signal(
                "error",
                vec![Value::string(
                    "neovm internal error: owner-local escape while attached under a ticket",
                )],
            ));
        }
        let started = self.stats.as_ref().map(|_| Instant::now());
        let park_ns_before = self.frame.detached_park_ns();
        let wait = self.request_and_reattach(ctx, roots, closed);
        let (attribution, result) = f(ctx);
        let env = call_env_now(ctx);
        let detached = self.detach_again(ctx, &result);
        if let Some(started) = started {
            let ended_at = detached
                .as_ref()
                .ok()
                .and_then(|t| *t)
                .unwrap_or_else(Instant::now);
            let total = ended_at.saturating_duration_since(started);
            let nested_park = std::time::Duration::from_nanos(
                self.frame.detached_park_ns().saturating_sub(park_ns_before),
            );
            let hold = total.saturating_sub(wait).saturating_sub(nested_park);
            self.record_escape_class(attribution, wait, hold);
        }
        detached?;
        Ok((result, env))
    }

    fn interrupt_pending(&mut self, ctx: &Context) -> bool {
        // Clear `POLL_QUIT_PENDING` ahead of `self.hint` / `POLL_SIGNAL_PENDING`
        // early returns (`#21887` / `#21905`) so a simultaneous stale signal
        // hint and inhibited `POLL_QUIT_PENDING` are both consumed in a single
        // `Op::Call` rewind rather than two.
        let poll_word = self.poll_word_load().ok();
        if let Some(w) = poll_word
            && w & neovm_value::tagged::gc::MutatorEntry::POLL_QUIT_PENDING != 0
        {
            let _ = self.read_running_mutator(|m| m.entry().clear_quit_pending());
        }
        if self.hint.peek_relaxed() {
            return true;
        }
        if let Some(w) = poll_word
            && w & (neovm_value::tagged::gc::MutatorEntry::POLL_SIGNAL_PENDING
                | neovm_value::tagged::gc::MutatorEntry::POLL_CLOSING)
                != 0
        {
            return true;
        }
        if self.poll_detached_quit(&ctx.quit_requested) {
            return true;
        }
        self.polls_since_lifecycle_check += 1;
        if self.polls_since_lifecycle_check >= LIFECYCLE_CHECK_PERIOD {
            self.polls_since_lifecycle_check = 0;
            return self.control.lifecycle() == Lifecycle::Closing;
        }
        false
    }

    fn has_pending_quit_for_nmjit(&mut self) -> bool {
        // Clear-before-check (`#21794` F5): clear `POLL_QUIT_PENDING` before
        // calling `try_claim_quit` so a racing subsequent `C-g` sets the bit
        // again (zero lost quit) while an inhibited/lost claim returns cleanly
        // to the compiled loop without spinning on a stale poll bit.
        // When a quit IS claimed or active (`true`), re-arm `POLL_QUIT_PENDING`
        // so the serial owner VM's post-deopt poll (`OwnerPollWords::pending`)
        // delivers `pending_quit_claim` immediately instead of interpreting the
        // callee after `pending` was already drained to 0.
        let _ = self.read_running_mutator(|m| m.entry().clear_quit_pending());
        let quit = Self::poll_detached_quit_fields(
            &self.detached,
            &mut self.pending_quit_claim,
            &self.quit_requested,
        );
        if quit {
            let _ = self.read_running_mutator(|m| m.entry().set_quit_pending());
        }
        quit
    }

    fn deliver_interrupt(
        &mut self,
        ctx: &mut Context,
        roots: &[SharedRoot],
        closed: &RegionClosed,
    ) -> Result<CallEnv, Flow> {
        self.request_and_reattach(ctx, roots, closed);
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

/// Test-only: run the next thread functions on VmExec whatever their
/// verification state, for rows that pin VmExec's own behaviour.
#[cfg(test)]
static FORCE_VMEXEC_FOR_TEST: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
pub(super) fn force_vmexec_for_test(on: bool) {
    FORCE_VMEXEC_FOR_TEST.store(on, Ordering::Relaxed);
}

/// Test-only: run the next verified thread functions on the serial VM's owner
/// mode even under `NEOVM_OWNER_INTERPRETER=vmexec`, for rows that pin the
/// serial engine's own behaviour (the serial VM is already the default for
/// verified bodies since S3c).
#[cfg(test)]
static FORCE_SERIAL_OWNER_FOR_TEST: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// RAII scope of [`FORCE_SERIAL_OWNER_FOR_TEST`].
#[cfg(test)]
pub(super) struct ForceSerialOwnerForTest(());

#[cfg(test)]
impl ForceSerialOwnerForTest {
    /// Without the `jit` feature no era is nmjit-capable, so the production
    /// selection already picks the serial VM; the hook then stays off and
    /// the rows run the path as shipped.
    pub(super) fn arm() -> Self {
        if cfg!(feature = "jit") {
            FORCE_SERIAL_OWNER_FOR_TEST.store(true, Ordering::Relaxed);
        }
        Self(())
    }
}

#[cfg(test)]
impl Drop for ForceSerialOwnerForTest {
    fn drop(&mut self) {
        FORCE_SERIAL_OWNER_FOR_TEST.store(false, Ordering::Relaxed);
    }
}

/// Which engine runs an admitted owner's thread function. Chosen once per
/// owner admission by [`OwnerEngine::select`], matched once at the dispatch
/// in [`run_owner_thread_function`]. Either engine gets the era's nmjit
/// runner when the era runs nmjit ([`era_nmjit_capable`]): the serial VM
/// enters it from its `Call` arm (INTERPRETER step (3) S3b), VmExec from
/// its own call path (77el).
///
/// INTERPRETER step (3) S3c: the serial VM's owner mode runs every verified
/// body, in jit builds too (it replaced lead ruling #18805's interim, under
/// which an nmjit era kept its owners on VmExec). VmExec remains for
/// unverified bodies and the `NEOVM_OWNER_INTERPRETER=vmexec` control knob
/// until INTERPRETER step (4) deletes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OwnerEngine {
    /// The serial byte-code VM's owner mode.
    SerialVm,
    /// VmExec: a body the serial VM's verified monomorph cannot run
    /// (unverified), or the `NEOVM_OWNER_INTERPRETER=vmexec` control knob.
    VmExec,
}

impl OwnerEngine {
    /// VERIFIED: the entry body executes verified ops.
    pub(super) fn select(verified: bool) -> Self {
        #[cfg(test)]
        if FORCE_VMEXEC_FOR_TEST.load(Ordering::Relaxed) {
            return Self::VmExec;
        }
        #[cfg(test)]
        if verified && FORCE_SERIAL_OWNER_FOR_TEST.load(Ordering::Relaxed) {
            return Self::SerialVm;
        }
        match (verified, owner_interpreter_knob()) {
            (true, OwnerInterpreterKnob::Default | OwnerInterpreterKnob::Serial) => Self::SerialVm,
            (true, OwnerInterpreterKnob::VmExec) | (false, _) => Self::VmExec,
        }
    }
}

/// Whether this era runs nmjit for its owners: both engines then attach the
/// era's runner.
#[cfg(feature = "jit")]
fn era_nmjit_capable(nmjit_registry: Option<&Arc<NmjitCodeRegistry>>) -> bool {
    // `NEOVM_NMJIT=0` leaves the registry in place but turns native loops
    // off: attaching the runner then only costs every small call a publish,
    // a dynamic call that returns `None` and a rejoin.
    nmjit_registry.is_some() && nmjit_enabled()
}

/// The owner engine control knob (`NEOVM_OWNER_INTERPRETER`), kept until
/// INTERPRETER step 4 deletes VmExec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OwnerInterpreterKnob {
    /// Unset: [`OwnerEngine::select`]'s default (the serial VM for every
    /// verified body).
    Default,
    /// `vmexec`: VmExec for every body (with nmjit when the era runs it).
    VmExec,
    /// `serial`: the default, named, so A/B scripts can spell both sides.
    Serial,
}

pub(super) fn owner_interpreter_knob() -> OwnerInterpreterKnob {
    static KNOB: std::sync::OnceLock<OwnerInterpreterKnob> = std::sync::OnceLock::new();
    *KNOB.get_or_init(|| match std::env::var("NEOVM_OWNER_INTERPRETER") {
        Ok(value) if value.trim().eq_ignore_ascii_case("vmexec") => OwnerInterpreterKnob::VmExec,
        Ok(value) if value.trim().eq_ignore_ascii_case("serial") => OwnerInterpreterKnob::Serial,
        _ => OwnerInterpreterKnob::Default,
    })
}

/// Whether the knob forces VmExec (`NEOVM_OWNER_INTERPRETER=vmexec`).
#[cfg(test)]
pub(super) fn vmexec_knob() -> bool {
    owner_interpreter_knob() == OwnerInterpreterKnob::VmExec
}

struct ActiveSerialEscape {
    attribution: EscapeAttribution,
    started: Option<Instant>,
    wait: std::time::Duration,
    park_ns_before: u64,
}

/// The serial VM's owner-mode port over the owner's section (INTERPRETER-r0
/// §1: the protocol VmExec contributed, re-pointed at the serial VM's
/// hooks): the poll words, the stop and the interrupt at a poll edge, the
/// ticket bracket around a World arm, the `Call` admission, the counters.
struct SerialOwnerPort<'f, 'g, 'p, 'era, A> {
    section: Rc<RefCell<OwnerLocalSection<'f, 'g, 'p, 'era, A>>>,
    /// The owner's registry entry, owned so the poll word inside it
    /// outlives every `Vm` the port is installed on (`poll_words`).
    entry: Arc<MutatorEntry>,
    /// The section's `SignalHint` pending flag (the section outlives the
    /// port, which holds it).
    hint: *const std::sync::atomic::AtomicBool,
    /// This World's `HeapIdentity`, copied once so turn-free `MutexKernel`
    /// enforces same-World identity with zero `RefCell` borrow.
    heap_identity: HeapIdentity,
    /// This owner's `ThreadKey::id()` ordinal, copied once so turn-free
    /// `MutexKernel` runs with zero `RefCell` borrow.
    owner_thread_id: u64,
    code: OwnerCode<ObarrayCells>,
    /// The section's [`DetachedSnapshot`], copied after every port call that
    /// can detach, so the driver's per-`Call` read borrows nothing.
    detached: DetachedSnapshot,
    stats: Option<Arc<TurnStats>>,
    /// In-flight escape bracket started by `ticket_begin` and finished on
    /// `ticket_end` (or `note_run` / `Drop` when an error exits attached).
    active_escape: Option<ActiveSerialEscape>,
    /// The era's `nmjit` runner, when the era runs `nmjit` for its owners
    /// (INTERPRETER step (3) S3b): the serial owner's `Call` arm enters a
    /// compiled loop through it, as VmExec's `step_call` does.
    #[cfg(feature = "jit")]
    nmjit: Option<ParallelOwnerNmjitRunner>,
    /// The runner's safepoint and compile extent, over this port's section
    /// (the same `OwnerPoll` VmExec hands the runner).
    #[cfg(feature = "jit")]
    nmjit_poll: OwnerPoll<OwnerLocalSection<'f, 'g, 'p, 'era, A>>,
    /// Compiled-loop calls since the last flush (`note_run`).
    #[cfg(feature = "jit")]
    nmjit_dispatches: u64,
    #[cfg(test)]
    call_escapes: Vec<CallEscape>,
}

impl<'f, 'g, 'p, 'era, A> SerialOwnerPort<'f, 'g, 'p, 'era, A> {
    /// `None` when the section is not between tickets (no running Mutator
    /// to poll), which the caller treats as "run under the ticket".
    fn new(
        section: Rc<RefCell<OwnerLocalSection<'f, 'g, 'p, 'era, A>>>,
        obarray: *const Obarray,
        stats: Option<Arc<TurnStats>>,
    ) -> Option<Self> {
        let (entry, hint, heap_identity, owner_thread_id) = {
            let mut guard = section.borrow_mut();
            let entry = guard.read_running_mutator(|mutator| mutator.entry()).ok()?;
            (
                entry,
                guard.hint.pending_word(),
                guard.heap(),
                guard.key.id(),
            )
        };
        let detached = section.borrow().detached;
        Some(Self {
            #[cfg(feature = "jit")]
            nmjit_poll: OwnerPoll::new(Rc::clone(&section)),
            section,
            entry,
            hint,
            heap_identity,
            owner_thread_id,
            code: OwnerCode::new(ObarrayCells(obarray)),
            detached,
            stats,
            active_escape: None,
            #[cfg(feature = "jit")]
            nmjit: None,
            #[cfg(feature = "jit")]
            nmjit_dispatches: 0,
            #[cfg(test)]
            call_escapes: Vec::new(),
        })
    }

    /// Attach the era's `nmjit` runner (the era runs `nmjit` for its owners).
    #[cfg(feature = "jit")]
    fn attach_nmjit(&mut self, runner: ParallelOwnerNmjitRunner) {
        self.nmjit = Some(runner);
    }

    fn heap(&self) -> HeapIdentity {
        self.section.borrow().heap()
    }

    fn finish_active_escape_with_section(
        active_escape: &mut Option<ActiveSerialEscape>,
        section: &mut OwnerLocalSection<'f, 'g, 'p, 'era, A>,
        ended_at: Option<Instant>,
    ) {
        if let Some(active) = active_escape.take()
            && let Some(started) = active.started
        {
            let total = ended_at
                .unwrap_or_else(Instant::now)
                .saturating_duration_since(started);
            let park_ns_after = section.frame.detached_park_ns();
            let nested_park = std::time::Duration::from_nanos(
                park_ns_after.saturating_sub(active.park_ns_before),
            );
            let hold = total
                .saturating_sub(active.wait)
                .saturating_sub(nested_park);
            section.record_escape_class(active.attribution, active.wait, hold);
        }
    }

    fn finish_active_escape(&mut self) {
        if self.active_escape.is_some() {
            let mut section = self.section.borrow_mut();
            Self::finish_active_escape_with_section(&mut self.active_escape, &mut section, None);
        }
    }
}

impl<A> Drop for SerialOwnerPort<'_, '_, '_, '_, A> {
    fn drop(&mut self) {
        self.finish_active_escape();
        self.section.borrow_mut().flush_local_stats();
    }
}

impl<A> OwnerVmPort for SerialOwnerPort<'_, '_, '_, '_, A> {
    fn poll_words(&self) -> OwnerPollWords {
        // SAFETY: the poll word lives inside `self.entry`, owned by this
        // port; the hint is the section's `SignalHint`, and this port holds
        // the section. A `Vm` holds these words only while this port is
        // installed on it (`Vm::for_owner` borrows the port mutably).
        unsafe {
            OwnerPollWords::new(
                self.entry.poll_word_ptr(),
                self.hint,
                self.heap_identity,
                self.owner_thread_id,
            )
        }
    }

    fn stop_or_interrupt(&mut self, ctx: &mut Context, cause: OwnerPollCause) -> Result<(), Flow> {
        #[cfg(test)]
        SERIAL_OWNER_SLOW_POLLS_FOR_TEST.fetch_add(1, Ordering::Relaxed);
        let heap = self.heap();
        let mut section = self.section.borrow_mut();
        // ALLOCATION A1: the slow path may publish (a stop, or an interrupt's
        // ticket request), so the book closes first. Closing is idempotent;
        // the next cons carves a fresh run.
        let closed = section
            .close_owner_book()
            .unwrap_or_else(|error| fail_closed_book(error, "poll"));
        // The stop, if one is requested: `Mutator::poll` re-reads the phase
        // word under the gate and publishes the Context's roots only when an
        // epoch targets this owner (the same wrapper VmExec's back edge
        // took; the poll-seam guard lists this site).
        let polled = section.poll_running(
            &closed,
            |mutator, roots| poll_vm_back_edge(mutator, roots),
            || Ok(OwnerRoots::new(ctx, heap, &[], &closed).into_vec()),
        );
        #[cfg(test)]
        super::super::parallel_exec::owner_ports::note_park_for_test(
            super::super::parallel_exec::owner_ports::ParkSiteForTest::SerialVm,
            &polled,
        );
        match polled {
            Ok(_outcome) => {}
            // A refused poll is a stop-protocol fault; the owner is detached
            // (no heap for a signal's data), so this fails closed as the
            // post-detach refusals do.
            Err(error) => {
                panic!(
                    "neovm internal error: owner-mode poll refused between tickets \
                     (carrier TLS parked): {error:?}"
                );
            }
        }
        // The interrupt: `thread-signal`, quit, the closing runtime, under a
        // ticket. `Err` leaves the owner attached (the run ends). A Closing
        // the driver's lifecycle sample saw is delivered here: closing raises
        // no hint, and the section's own 1-in-1024 lifecycle counter
        // (VmExec's sampler) would swallow it again.
        if cause == OwnerPollCause::Closing || section.interrupt_pending(ctx) {
            let roots = OwnerRoots::new(ctx, heap, &[], &closed);
            let delivered = section
                .deliver_interrupt(ctx, roots.as_slice(), &closed)
                .map(|_env| ());
            self.detached = section.detached;
            delivered
        } else {
            Ok(())
        }
    }

    fn ticket_begin(
        &mut self,
        ctx: &mut Context,
        carried: &[Value],
        attribution: EscapeAttribution,
    ) {
        let started = self.stats.as_ref().map(|_| Instant::now());
        let heap = self.heap();
        let mut section = self.section.borrow_mut();
        let park_ns_before = section.frame.detached_park_ns();
        let closed = section
            .close_owner_book()
            .unwrap_or_else(|error| fail_closed_book(error, "ticket begin"));
        let roots = OwnerRoots::new(ctx, heap, carried, &closed);
        let wait = section.request_and_reattach(ctx, roots.as_slice(), &closed);
        self.active_escape = Some(ActiveSerialEscape {
            attribution,
            started,
            wait,
            park_ns_before,
        });
    }

    fn set_active_escape_attribution(&mut self, attribution: EscapeAttribution) {
        if let Some(active) = &mut self.active_escape {
            active.attribution = attribution;
        }
    }

    fn ticket_end(&mut self, ctx: &mut Context, carried: &[Value]) -> Result<(), Flow> {
        let mut section = self.section.borrow_mut();
        let ended = section.detach_again(ctx, carried);
        self.detached = section.detached;
        let ended_at = ended.as_ref().ok().and_then(|t| *t);
        Self::finish_active_escape_with_section(&mut self.active_escape, &mut section, ended_at);
        ended.map(|_| ())
    }

    fn debug_on_next_call(&self) -> bool {
        self.detached.debug_on_next_call
    }

    fn primitive_arm(
        &mut self,
        sym: SymId,
    ) -> Option<super::super::parallel_exec::fixnum_kernel::PrimitiveArm> {
        self.code.admitted_primitive_arm(sym)
    }

    fn admits_callee(&mut self, code: &ByteCodeFunction) -> CalleeAdmission {
        peek_callee_admission(code)
    }

    fn warm_callee(&mut self, code: &ByteCodeFunction) {
        code.warm_owner_admission();
    }

    #[inline(always)]
    fn alloc_cons(&mut self, car: Value, cdr: Value) -> Option<Value> {
        self.section.borrow_mut().alloc_cons_local(car, cdr)
    }

    fn lifecycle_closing(&mut self) -> bool {
        self.section.borrow().control.lifecycle() == Lifecycle::Closing
    }

    fn note_call_escape(&mut self, escape: CallEscape) {
        #[cfg(test)]
        self.call_escapes.push(escape);
        #[cfg(not(test))]
        let _ = escape;
    }

    fn note_run(&mut self, dispatches: u64, escapes: u64) {
        self.finish_active_escape();
        self.section.borrow_mut().flush_local_stats();
        #[cfg(feature = "jit")]
        let nmjit_dispatches = std::mem::take(&mut self.nmjit_dispatches);
        if let Some(stats) = &self.stats {
            stats
                .owner_local_dispatches
                .fetch_add(dispatches, Ordering::Relaxed);
            stats.escapes.fetch_add(escapes, Ordering::Relaxed);
            #[cfg(feature = "jit")]
            stats
                .nmjit_dispatches
                .fetch_add(nmjit_dispatches, Ordering::Relaxed);
        }
    }

    #[cfg(feature = "jit")]
    fn has_nmjit(&self) -> bool {
        self.nmjit.is_some()
    }

    #[cfg(feature = "jit")]
    fn try_nmjit(
        &mut self,
        ctx: &Context,
        callee: Value,
        args: &[Value],
    ) -> Option<Result<Value, RendezvousError>> {
        let runner = self.nmjit.as_ref()?;
        // G2: the driver published its operand cursor before this call, so
        // `ctx.bc_buf`'s length covers the callee and its arguments. A live
        // cursor here would let a stop during the native run mark a stale
        // prefix.
        #[cfg(debug_assertions)]
        crate::emacs_core::bytecode::vm::debug_assert_no_live_stack_cursor();
        // ALLOCATION A1: the compile extent and every native safepoint
        // publish the Context's roots, so the book closes first. Native code
        // never allocates on it; the next cons carves a fresh run.
        let closed = self
            .section
            .borrow_mut()
            .close_owner_book()
            .unwrap_or_else(|error| fail_closed_book(error, "nmjit entry"));
        let roots = ContextNmjitRoots {
            ctx,
            closed: &closed,
        };
        let depth_room = u32::try_from(ctx.max_depth.saturating_sub(ctx.depth)).unwrap_or(u32::MAX);
        let outcome = runner.try_run_loop(callee, args, depth_room, &roots, &mut self.nmjit_poll);
        if matches!(outcome, Some(Ok(_))) {
            self.nmjit_dispatches += 1;
        }
        outcome
    }
}

/// The serial owner's roots at an `nmjit` boundary (INTERPRETER step (3)
/// S3b): its `Context` (the live `bc_buf` prefix, frames, specpdl, handlers,
/// eval temporaries, in-flight Flows; the set the owner poll publishes at a
/// stop), plus the native frames on the anchor chain at a safepoint. The
/// driver publishes its cursor before the call, so the call's designator and
/// arguments are in that prefix (gcfix #19520 G2). The resolved callee is
/// not: the runner wraps these roots in `CarriedNmjitRoots`, which adds it.
#[cfg(feature = "jit")]
struct ContextNmjitRoots<'c> {
    ctx: &'c Context,
    /// The owner's book was closed before the native call (ALLOCATION A1).
    closed: &'c RegionClosed,
}

#[cfg(feature = "jit")]
impl super::super::parallel_exec::frames::NmjitRootSource for ContextNmjitRoots<'_> {
    fn engine_roots(&self, heap: HeapIdentity) -> Result<Vec<SharedRoot>, RendezvousError> {
        #[cfg(debug_assertions)]
        crate::emacs_core::bytecode::vm::debug_assert_no_live_stack_cursor();
        Ok(OwnerRoots::new(self.ctx, heap, &[], self.closed).into_vec())
    }

    unsafe fn publish_with_native(
        &self,
        heap: HeapIdentity,
        last_anchor: *const crate::emacs_core::jit::parallel::NativeFrameAnchor,
        registry: &NmjitCodeRegistry,
        out: &mut Vec<SharedRoot>,
    ) -> Result<(), RendezvousError> {
        #[cfg(debug_assertions)]
        crate::emacs_core::bytecode::vm::debug_assert_no_live_stack_cursor();
        let context = OwnerRoots::new(self.ctx, heap, &[], self.closed);
        let mut values = Vec::new();
        let mut live_code_ids = Vec::new();
        // SAFETY: forwarded from this method's contract (the anchor chain
        // and its stack-map slots are live on this owner's stack).
        unsafe {
            crate::emacs_core::jit::parallel::push_native_roots(
                last_anchor,
                registry,
                &mut live_code_ids,
                &mut |_group, value| values.push(value),
            )?;
        }
        out.try_reserve(context.as_slice().len() + values.len())
            .map_err(|_| RendezvousError::Capacity)?;
        out.extend(context.into_vec());
        // gcfix #19520 G1: record the code these frames run in for the stop's
        // `live_on_stopped_stacks`, as the arena publication does. What keeps
        // that code mapped across every reclaim pass of the stop is the
        // runner's anchor pin around `poll.safepoint` (#19575).
        registry.record_live_code_ids(&live_code_ids)?;
        out.extend(values.into_iter().map(|value| {
            // SAFETY: this owner is the mutator of `heap`, and every value
            // is held by a native frame pinned for the publication.
            unsafe { SharedRoot::in_heap_identity(heap, value) }
        }));
        Ok(())
    }
}

struct ObarrayCells(*const Obarray);

impl FunctionCellRead for ObarrayCells {
    fn function_cell(&self, sym: SymId) -> Option<Value> {
        // SAFETY: the pointer was taken from the owner's attached `Context`
        // under a ticket and the World outlives every owner OS thread (the
        // keeper's scope joins them before the era ends). `symbol_function_id_atomic`
        // performs one `Acquire` atomic load of `LispSymbol::function` (pairing
        // with every writer's `Release` store, PARALLEL-IN-HOSTED-r6 §7 A1).
        unsafe { (*self.0).symbol_function_id_atomic(sym) }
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

/// How many thread functions this process ran on the serial VM's owner mode
/// (INTERPRETER-r0 step 1), as opposed to VmExec or the ticket.
#[cfg(test)]
static SERIAL_OWNER_RUNS_FOR_TEST: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// How many times a serial-VM owner's poll took its slow path
/// (`OwnerVmPort::stop_or_interrupt`) in this process.
#[cfg(test)]
static SERIAL_OWNER_SLOW_POLLS_FOR_TEST: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
pub(crate) fn serial_owner_slow_polls_for_test() -> u64 {
    SERIAL_OWNER_SLOW_POLLS_FOR_TEST.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(super) fn serial_owner_runs_for_test() -> u64 {
    SERIAL_OWNER_RUNS_FOR_TEST.load(Ordering::Relaxed)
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

/// Test-only: temporarily disable `nmjit` loop execution so TSan race rows
/// stay pinned to TSan-instrumented Rust interpreter paths (never silently
/// jumping into uninstrumented Cranelift JIT code).
#[cfg(all(test, feature = "jit"))]
static DISABLE_NMJIT_FOR_TEST: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// RAII guard pinning `nmjit_enabled()` to `false` for the duration of a test
/// (ref-counted by saved previous state; safe under nextest per-test processes).
#[cfg(all(test, feature = "jit"))]
pub(super) struct DisableNmjitForTest {
    prev: bool,
}

#[cfg(all(test, feature = "jit"))]
impl DisableNmjitForTest {
    pub(super) fn arm() -> Self {
        Self {
            prev: DISABLE_NMJIT_FOR_TEST.swap(true, Ordering::AcqRel),
        }
    }
}

#[cfg(all(test, feature = "jit"))]
impl Drop for DisableNmjitForTest {
    fn drop(&mut self) {
        DISABLE_NMJIT_FOR_TEST.store(self.prev, Ordering::Release);
    }
}

/// Whether Slice 3.1 `nmjit` loop execution is enabled (default: on; disable
/// with `NEOVM_NMJIT=0` for differential benchmarks).
#[cfg(feature = "jit")]
pub(crate) fn nmjit_enabled() -> bool {
    #[cfg(test)]
    if DISABLE_NMJIT_FOR_TEST.load(Ordering::Acquire) {
        return false;
    }
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("NEOVM_NMJIT").as_deref() != Some(std::ffi::OsStr::new("0"))
    })
}

/// The most arguments a parallel owner passes to a compiled `nmjit` loop: both
/// owner engines offer a call to the runner only up to this count, and the
/// runner carries the callee and its arguments in a fixed array of this size.
/// Not gated on `jit`: VmExec's call path sizes its argument array with it in
/// every build.
pub(crate) const OWNER_NMJIT_MAX_ARGS: usize = 4;

/// Test-only: park the next owner compile inside its native extent
/// (`Mode::NativeStopped`, the engine's roots published) until released, so
/// a row can rebind the callee and collect while the owner is there.
/// Test-only count of times a parallel owner entered compiled `nmjit` native
/// loop execution (`run_loop_dispatch_outcome`), used to deterministically wait
/// until compiled execution has started without `sleep-for` (`#21864` item 2).
#[cfg(all(test, feature = "jit"))]
static OWNER_NMJIT_ENTERED_FOR_TEST: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(all(test, feature = "jit"))]
pub(crate) fn owner_nmjit_entered_for_test() -> u64 {
    OWNER_NMJIT_ENTERED_FOR_TEST.load(Ordering::Acquire)
}

/// Test-only one-shot fence invoked in `bytecode/vm.rs` immediately after
/// `owner_try_nmjit` returns `None` (`#21864` item 1):
/// `0` off, `1` armed, `2` paused waiting for `owner_words.pending()` (e.g.
/// `POLL_STOP_REQUESTED` from Main's `(garbage-collect)`), `3` released.
#[cfg(all(test, feature = "jit"))]
static AFTER_OWNER_NMJIT_NONE_PARK: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

#[cfg(all(test, feature = "jit"))]
pub(crate) fn run_after_owner_nmjit_none_hook_for_test(
    owner_words: Option<&crate::emacs_core::bytecode::owner_mode::OwnerPollWords>,
) {
    if AFTER_OWNER_NMJIT_NONE_PARK
        .compare_exchange(1, 2, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while AFTER_OWNER_NMJIT_NONE_PARK.load(Ordering::Acquire) != 3
            && !owner_words.is_some_and(|w| w.pending())
            && std::time::Instant::now() < deadline
        {
            std::thread::yield_now();
        }
    }
}

/// RAII arm for [`run_after_owner_nmjit_none_hook_for_test`] (`#21864` item 1).
#[cfg(all(test, feature = "jit"))]
pub(crate) struct AfterOwnerNmjitNoneParkForTest;

#[cfg(all(test, feature = "jit"))]
impl AfterOwnerNmjitNoneParkForTest {
    pub(crate) fn arm() -> Self {
        AFTER_OWNER_NMJIT_NONE_PARK.store(1, Ordering::Release);
        Self
    }

    pub(crate) fn is_parked(&self) -> bool {
        Self::is_parked_global()
    }

    pub(crate) fn is_parked_global() -> bool {
        AFTER_OWNER_NMJIT_NONE_PARK.load(Ordering::Acquire) == 2
    }
}

#[cfg(all(test, feature = "jit"))]
impl Drop for AfterOwnerNmjitNoneParkForTest {
    fn drop(&mut self) {
        AFTER_OWNER_NMJIT_NONE_PARK.store(3, Ordering::Release);
    }
}

/// 0 off, 1 armed, 2 parked, 3 released.
#[cfg(all(test, feature = "jit"))]
static COMPILE_PARK_FOR_TEST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// When the owner reached the park (for the row's ordering check).
#[cfg(all(test, feature = "jit"))]
static COMPILE_PARKED_AT_FOR_TEST: std::sync::Mutex<Option<std::time::Instant>> =
    std::sync::Mutex::new(None);

#[cfg(all(test, feature = "jit"))]
fn park_in_compile_extent_for_test() {
    if COMPILE_PARK_FOR_TEST
        .compare_exchange(1, 2, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        *COMPILE_PARKED_AT_FOR_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(std::time::Instant::now());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while COMPILE_PARK_FOR_TEST.load(Ordering::Acquire) != 3
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

/// Arms [`park_in_compile_extent_for_test`] for the next owner compile; drop
/// releases and disarms it.
#[cfg(all(test, feature = "jit"))]
pub(super) struct CompileParkForTest;

#[cfg(all(test, feature = "jit"))]
impl CompileParkForTest {
    pub(super) fn arm() -> Self {
        *COMPILE_PARKED_AT_FOR_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        COMPILE_PARK_FOR_TEST.store(1, Ordering::Release);
        Self
    }

    /// When an owner reached the park, if it has (it stays parked until
    /// [`Self::release`]).
    pub(super) fn parked_at(&self) -> Option<std::time::Instant> {
        *COMPILE_PARKED_AT_FOR_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn release(&self) {
        COMPILE_PARK_FOR_TEST.store(3, Ordering::Release);
    }
}

#[cfg(all(test, feature = "jit"))]
impl Drop for CompileParkForTest {
    fn drop(&mut self) {
        COMPILE_PARK_FOR_TEST.store(0, Ordering::Release);
    }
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
    /// Compiled loops that returned an unboxed float on this owner: an owner
    /// cannot box it (no World heap between tickets), so the result is
    /// dropped and the call interpreted again. Skipping them saves the native
    /// run on every later call. Keyed by leaf and source, since a retired
    /// leaf's id can be reused; a stale entry only costs a missed native run.
    float_returning:
        std::cell::RefCell<Vec<(crate::emacs_core::jit::parallel::NmjitLeafId, usize)>>,
}

/// How many float-returning loops one owner remembers.
#[cfg(feature = "jit")]
const OWNER_FLOAT_RETURNING_CAP: usize = 16;

#[cfg(feature = "jit")]
impl ParallelOwnerNmjitRunner {
    fn new(
        registry: Arc<NmjitCodeRegistry>,
        mutator_entry: Arc<neovm_value::tagged::gc::MutatorEntry>,
        function_epoch_ptr: *const u64,
    ) -> Self {
        Self {
            registry,
            mutator_entry,
            function_epoch_ptr,
            float_returning: std::cell::RefCell::new(Vec::new()),
        }
    }
}

/// Test-only count of native runs that returned an unboxed float on an owner.
#[cfg(all(test, feature = "jit"))]
static OWNER_NATIVE_F64_RETURNS_FOR_TEST: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(all(test, feature = "jit"))]
pub(super) fn owner_native_f64_returns_for_test() -> usize {
    OWNER_NATIVE_F64_RETURNS_FOR_TEST.load(Ordering::Relaxed)
}

#[cfg(feature = "jit")]
impl OwnerNmjitDispatch for ParallelOwnerNmjitRunner {
    fn try_run_loop(
        &self,
        callee_code: Value,
        args: &[Value],
        depth_room: u32,
        roots: &dyn super::super::parallel_exec::frames::NmjitRootSource,
        poll: &mut dyn super::super::parallel_exec::owner_ports::OwnerNmjitPoll,
    ) -> Option<Result<Value, RendezvousError>> {
        if !nmjit_enabled() {
            return None;
        }
        // The resolved callee and the arguments, held in this frame for the
        // whole call and published with the engine's roots at every native
        // extent: the engine's own roots hold the call's designator (normally
        // a symbol), not the bytecode object it resolved to, and Main may
        // rebind the function cell and collect while this owner compiles or
        // parks at a safepoint.
        let mut carried = [Value::NIL; 1 + OWNER_NMJIT_MAX_ARGS];
        let Some(carried_args) = carried.get_mut(1..=args.len()) else {
            return None;
        };
        carried_args.copy_from_slice(args);
        carried[0] = callee_code;
        let roots = super::super::parallel_exec::frames::CarriedNmjitRoots::new(
            roots,
            &carried[..=args.len()],
        );
        let roots: &dyn super::super::parallel_exec::frames::NmjitRootSource = &roots;
        let bc = callee_code.bytecode_data_if_materialized()?;
        // Lock-free per-template fast path (`S2` / `D2` / `Q6` / `R6` / `S1`):
        // - ineligible functions return `None` in 1 Acquire load (zero mutex);
        // - compiled loops return a dispatch handle in 3 Acquire loads (zero mutex);
        // - if another thread is already compiling this source, returns `None`
        //   immediately without waiting so this call runs the bytecode VM;
        // - on tier-up compile, runs Cranelift inside `Mode::NativeStopped`
        //   (`with_native_extent`) so concurrent GC STW never blocks on it,
        //   publishes the leaf, and executes the newly compiled kernel directly
        //   once `Mode::Running` is restored (failing closed with `Some(Err(e))`
        //   if `enter_native`/`leave_native` returns a `RendezvousError` so the
        //   owner NEVER interprets bytecode while `NativeStopped`).
        // No reclaim window between this lookup and native entry (unlike
        // Main's, where `maybe_quit` can run Lisp that defaliases and
        // collects): the registry installs the leaf after the compile extent
        // returns, so from install (or the lock-free probe) to entry this
        // owner holds `RunAccess` and runs only Rust, with no safepoint, and
        // reclaim needs `AllStopped`. Main may retire the leaf meanwhile, but
        // the code stays mapped until a stop's grace reclaim, which this owner
        // reaches only through `on_poll`, after pinning its anchor and
        // publishing `carried`. Entering a retired but mapped leaf for a call
        // already resolved is the same as interpreting the resolved object.
        let dispatch = match self
            .registry
            .lookup_or_compile_loop_fast_outside_run_access(bc, |compile_work| {
                let mut result = None;
                let mut body = || {
                    #[cfg(test)]
                    park_in_compile_extent_for_test();
                    result = Some(compile_work());
                };
                poll.run_outside_run_access(roots, &mut body)?;
                Ok(result.expect("compile body ran inside native extent"))
            }) {
            Ok(Some(dispatch)) => dispatch,
            Ok(None) => return None,
            Err(crate::emacs_core::jit::parallel::NmjitRegistryError::Rendezvous(err)) => {
                return Some(Err(err));
            }
            Err(_) => return None,
        };
        // Re-read `bc` after returning to `Mode::Running` (objects are
        // non-moving, `callee_code` is rooted by `carried` across the extent,
        // and this avoids carrying any borrow across `with_native_extent`).
        let bc = callee_code.bytecode_data_if_materialized()?;
        let float_key = (dispatch.id(), std::ptr::from_ref(bc) as usize);
        if self.float_returning.borrow().contains(&float_key) {
            return None;
        }

        let world_bases = WorldBases::new(self.function_epoch_ptr, itu_invalidation_seq());
        let mut deopt_out = NmjitDeoptOut::empty();
        let mut rt = OwnerRuntimeV2::new(
            self.mutator_entry.poll_word_ptr(),
            &world_bases,
            &self.registry,
            &mut deopt_out,
            depth_room,
        );
        rt.native_depth = 1;
        // gcfix #19520 G3: a `None` from this runner is replayed by the
        // calling engine from the callee's FIRST instruction (VmExec's child
        // frame, the serial owner's iterative frame). That replay is sound
        // only because no observable effect ran natively: the owner runtime
        // has no World heap and no call hook, so every compiled body that
        // mutates, calls out, allocates a non-terminal float or calls `sqrt`
        // (`needs_world_heap`) leaves in its prologue with
        // `DeoptReason::Fallback` at pc 0, and a body that reaches its loop
        // only reads. If a later slice gives parallel owners a World heap or
        // an `on_call` hook, a deopt in the middle of a body can follow a side
        // effect, and this runner then needs Main's mid-body resume
        // (`resume_bytecode_from_deopt`) instead of a replay from pc 0.
        debug_assert!(
            rt.world_heap.is_null() && rt.poll_ctx.is_null(),
            "an owner nmjit runtime must start with no World heap and no hooks: \
             the caller replays a None from pc 0 (gcfix #19520 G3)"
        );

        let registry_ref = &*self.registry;
        let mut poll_error: Option<RendezvousError> = None;
        let mut on_poll = |rt_ref: &mut OwnerRuntimeV2, _ret_pc: usize| -> NmjitPollStatus {
            let anchor = rt_ref.last_anchor();
            // SAFETY: `anchor` was just linked by `nmjit_poll_slow_rust` on
            // the current owner thread and stays pinned on this stack frame
            // until `on_poll` returns (before `NativeAnchorScope::drop`
            // unlinks it). Pinning in `registry_ref` guarantees that every
            // `reclaim_with_grace` pass across any stop occurring while this
            // owner is parked inside `poll.safepoint` walks `anchor` and keeps
            // its compiled frames mapped (matching Main's `on_poll` in
            // `apply.rs`).
            let Ok(_code_pin) = (unsafe { registry_ref.pin_native_anchor(anchor) }) else {
                poll_error = Some(RendezvousError::Poisoned);
                return NmjitPollStatus::Error;
            };
            let mut build_roots = |heap: HeapIdentity| -> Result<Vec<SharedRoot>, RendezvousError> {
                let mut out = Vec::new();
                // SAFETY: `anchor` was just linked by `nmjit_poll_slow_rust`
                // on the current owner thread and stays pinned across the poll.
                unsafe {
                    roots.publish_with_native(heap, anchor, registry_ref, &mut out)?;
                }
                Ok(out)
            };
            match poll.safepoint(&mut build_roots) {
                Ok(status) => status,
                Err(err) => {
                    poll_error = Some(err);
                    NmjitPollStatus::Error
                }
            }
        };
        let mut poll_ctx = NmjitPollContext {
            on_poll: &mut on_poll,
            on_call: None,
            on_resume_callee_deopt: None,
            last_error: None,
        };
        rt.poll_ctx = std::ptr::from_mut(&mut poll_ctx).cast::<()>();

        #[cfg(test)]
        OWNER_NMJIT_ENTERED_FOR_TEST.fetch_add(1, Ordering::Release);
        // SAFETY: `dispatch` came from `self.registry` in the live open era,
        // the parallel owner holds active `RunAccess`, `rt` + `poll_ctx` +
        // `world_bases` + `self.mutator_entry` stay pinned for the entire call,
        // and `callee_code`/`args` are valid tagged `Value` words held in
        // `carried`, which every publication of this call includes.
        let outcome = unsafe {
            self.registry.run_loop_dispatch_outcome(
                dispatch,
                &mut rt,
                callee_code,
                bc.constants().as_slice(),
                args,
            )
        };
        drop(rt);
        drop(poll_ctx);
        drop(on_poll);

        match outcome {
            Ok(NmjitRunOutcome::Returned(result)) => Some(Ok(result)),
            // Parallel owners do not allocate on the World heap turn-free:
            // unboxed f64 returns fall back to the VM WITHOUT counting toward
            // the era-wide deopt cap (Main boxes `ReturnedF64` on the fast path;
            // `S4`). Only real runtime deopts (excluding `InterruptOrClosing`
            // and `Fallback`) count toward per-source retirement.
            Ok(NmjitRunOutcome::ReturnedF64(_)) => {
                #[cfg(test)]
                OWNER_NATIVE_F64_RETURNS_FOR_TEST.fetch_add(1, Ordering::Relaxed);
                let mut known = self.float_returning.borrow_mut();
                if known.len() < OWNER_FLOAT_RETURNING_CAP {
                    known.push(float_key);
                }
                None
            }
            Ok(NmjitRunOutcome::Deopt) => {
                if deopt_out.reason
                    != crate::emacs_core::jit::parallel::DeoptReason::InterruptOrClosing as u32
                    && deopt_out.reason
                        != crate::emacs_core::jit::parallel::DeoptReason::Fallback as u32
                {
                    let _ = self
                        .registry
                        .record_deopt_and_maybe_retire(dispatch.id(), bc);
                }
                None
            }
            Ok(NmjitRunOutcome::Error) | Ok(NmjitRunOutcome::Signal) => {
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
/// The values the Flow's payload pin holds (the condition symbol, data, raw
/// data and a memory-exhaustion binding of a signal; a throw's tag and
/// value; a yield's blocker and forms): one walk shared with that pin. A
/// signal's `bytecode_error_backtrace` (function and arguments) has its own
/// in-flight pin and is not listed here; it stays rooted through the
/// in-flight registry in the owner's published roots.
impl EscapeRoots for Flow {
    fn escape_roots(&self, out: &mut Vec<Value>) {
        self.extend_in_flight_values(out);
    }
}

/// A fallible arm's result: its success value as `T` roots it, its `Flow`
/// as above. Not a fallback: `T` must itself implement `EscapeRoots`.
impl<T: EscapeRoots> EscapeRoots for Result<T, Flow> {
    fn escape_roots(&self, out: &mut Vec<Value>) {
        match self {
            Ok(value) => value.escape_roots(out),
            Err(flow) => flow.escape_roots(out),
        }
    }
}

/// A switch target or other index: no Lisp value.
impl EscapeRoots for usize {
    fn escape_roots(&self, _out: &mut Vec<Value>) {}
}

/// A captured window configuration: one fresh heap object.
impl EscapeRoots for crate::emacs_core::builtins::SavedWindowConfiguration {
    fn escape_roots(&self, out: &mut Vec<Value>) {
        out.push(self.trace_value());
    }
}

/// The values a caller already gathered (the serial VM's port forwards the
/// list `Vm::owner_ticket_end` built through `EscapeRoots`).
impl EscapeRoots for [Value] {
    fn escape_roots(&self, out: &mut Vec<Value>) {
        out.extend_from_slice(self);
    }
}

impl EscapeRoots for VmOutcome {
    fn escape_roots(&self, out: &mut Vec<Value>) {
        match self {
            // `pending` is a root handle inside the arena, which the final
            // ticket's roots scan.
            VmOutcome::Done { .. } => {}
            VmOutcome::Signaled(flow) => flow.escape_roots(out),
            VmOutcome::InvalidBytecode => {}
            VmOutcome::VoidVariable { symbol } => out.push(*symbol),
            VmOutcome::MissingCore { .. } => {}
            // An engine fault names a contract, not a Lisp value.
            VmOutcome::Fault(_) => {}
        }
    }
}

/// The values a ticket boundary carries (`EscapeRoots`), appended to the
/// owner's published root set. The one conversion every boundary uses: the
/// give-back (`detach_and_give_back`), the final request (`leave`) and a
/// serial-VM ticket request (`SerialOwnerPort::ticket_begin`).
fn extend_with_carried(roots: &mut Vec<SharedRoot>, heap: HeapIdentity, carried: &[Value]) {
    roots.extend(carried.iter().map(|value| {
        // SAFETY: the owner is this heap's mutator, and every carried value
        // is live: it was produced under a ticket of this owner, or read
        // from this owner's rooted state, and the boundary publishing it is
        // what keeps it live until the owner holds the ticket again.
        unsafe { SharedRoot::in_heap_identity(heap, *value) }
    }));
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
    owner_reserves: Option<&Arc<OwnerReserveHub>>,
) -> EvalResult {
    struct OwnerRunTimerGuard<'a> {
        started: Instant,
        stats: Option<&'a Arc<TurnStats>>,
    }
    impl Drop for OwnerRunTimerGuard<'_> {
        fn drop(&mut self) {
            if let Some(stats) = self.stats {
                stats.record_owner_run(self.started.elapsed());
            }
        }
    }
    let _run_timer = OwnerRunTimerGuard {
        started: Instant::now(),
        stats,
    };

    let Ok(bc) = admitted_entry(function) else {
        let attribution = classify_entry_refusal(ev, function);
        let started = Instant::now();
        let park_ns_before = frame.detached_park_ns();
        let result = ev.apply(function, vec![]);
        if let Some(stats) = stats {
            let nested_park = std::time::Duration::from_nanos(
                frame.detached_park_ns().saturating_sub(park_ns_before),
            );
            let hold = started.elapsed().saturating_sub(nested_park);
            stats.record_escape_class(attribution, std::time::Duration::ZERO, hold);
        }
        return result;
    };
    // INTERPRETER-r0 step 1: the serial VM's owner mode runs the admitted
    // function (verified body: the owner driver is the verified monomorph;
    // the decode runs here, under the ticket). VmExec stays behind the knob
    // until step (4) deletes it.
    let engine = OwnerEngine::select(bc.executes_verified_ops());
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
        owner_reserves,
    ) {
        Ok(section) => Rc::new(RefCell::new(section)),
        Err(_refusal) => {
            let attribution = classify_entry_refusal(ev, function);
            let started = Instant::now();
            let park_ns_before = frame.detached_park_ns();
            let result = ev.apply(function, vec![]);
            if let Some(stats) = stats {
                let nested_park = std::time::Duration::from_nanos(
                    frame.detached_park_ns().saturating_sub(park_ns_before),
                );
                let hold = started.elapsed().saturating_sub(nested_park);
                stats.record_escape_class(attribution, std::time::Duration::ZERO, hold);
            }
            return result;
        }
    };
    let obarray = section.borrow().obarray;
    // The one dispatch on the engine (see `OwnerEngine`).
    let serial_port = match engine {
        OwnerEngine::SerialVm => SerialOwnerPort::new(Rc::clone(&section), obarray, stats.cloned()),
        OwnerEngine::VmExec => None,
    };
    if let Some(mut port) = serial_port {
        #[cfg(test)]
        SERIAL_OWNER_RUNS_FOR_TEST.fetch_add(1, Ordering::Relaxed);
        // INTERPRETER step (3) S3b: the era's `nmjit` runner, the same one
        // VmExec attaches, entered from the serial owner's `Call` arm.
        #[cfg(feature = "jit")]
        if let Some(registry) = nmjit_registry.filter(|_| era_nmjit_capable(nmjit_registry)) {
            port.attach_nmjit(ParallelOwnerNmjitRunner::new(
                Arc::clone(registry),
                Arc::clone(&port.entry),
                function_epoch_ptr,
            ));
        }
        let args_start = ev.bc_buf.len();
        // GNU charges the thread function's own funcall against
        // `max-lisp-eval-depth` (thread.c `run_thread` -> `Ffuncall`, eval.c
        // `lisp_eval_depth++`), so the body runs one level deep. VmExec
        // counts its entry frame the same way; the serial owner enters the
        // body directly, so it takes that level here. The owner's Context is
        // fresh (built at depth 0 for this thread), so the body starts at
        // depth 1, which cannot exceed the limit (GNU's floor is 100): there
        // is no check to make and nothing to signal while detached. Both
        // facts are asserted: depth 0 at entry, and the run restores the
        // depth on every exit, value or signal.
        debug_assert_eq!(ev.depth, 0, "an owner's thread function starts at depth 0");
        let depth_at_entry = ev.depth;
        // GNU `invoke_thread_function` calls the thread function through
        // `Ffuncall` (`src/thread.c:743-749`), which records it in the
        // backtrace (`src/eval.c:3204`) and, when `backtrace-debug` flags
        // that frame, calls the debugger with `(exit VAL)` on return
        // (`src/eval.c:3214-3215`). The frame lives on this owner's specpdl,
        // owner-local; it is completed below, back under the ticket, because
        // the debugger is World-class Lisp.
        let frame_base = ev.specpdl.len();
        ev.push_backtrace_frame(function, &[]);
        ev.depth += 1;
        let result = {
            let mut vm = Vm::for_owner(ev, &mut port);
            vm.execute_from_stack_args(bc, args_start, 0, function)
        };
        ev.depth -= 1;
        debug_assert_eq!(
            ev.depth,
            depth_at_entry,
            "the serial owner run restores the depth on every exit (result ok: {})",
            result.is_ok()
        );
        #[cfg(test)]
        record_call_escapes_for_test(&port.call_escapes);
        // Back under a ticket (a no-op when a signal already left the owner
        // attached). The function's value or its signal's payload is carried
        // in the request's roots (`EscapeRoots`), not left in a Rust local.
        section.borrow_mut().leave_owner(ev, &result);
        // Under the ticket now: pop the thread function's frame, running the
        // exit debugger if the frame owes one (its value replaces the
        // function's, as in `Ffuncall`).
        return ev.pop_bytecode_backtrace_frame_with_result(frame_base, result);
    }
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
            .read_running_mutator(|m| m.entry())
            .ok();
        match (engine, nmjit_registry, mutator_entry) {
            (OwnerEngine::VmExec, Some(reg), Some(entry)) if era_nmjit_capable(nmjit_registry) => {
                base.with_nmjit(Box::new(ParallelOwnerNmjitRunner::new(
                    Arc::clone(reg),
                    entry,
                    function_epoch_ptr,
                )))
            }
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
    {
        // ALLOCATION A1: VmExec never allocates on the book, but the final
        // request publishes the owner's roots, so it closes it too.
        let mut section = section.borrow_mut();
        if section.is_local() {
            let closed = section
                .close_owner_book()
                .unwrap_or_else(|error| fail_closed_book(error, "leave"));
            section.leave(ev, &roots, &outcome, &closed);
        }
    }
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
        // Attached again (after `leave`): the stepper's payload-free
        // outcome becomes the serial VM's signal here.
        VmOutcome::InvalidBytecode => Err(crate::emacs_core::bytecode::vm::invalid_bytecode_flow()),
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
