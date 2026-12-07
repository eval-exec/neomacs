//! Production ports of the owner-local VM for an admitted parallel owner
//! (PARALLEL-DEFAULT phase 4, slice 1b first cut).
//!
//! The owner's thread function runs on [`VmExec`] between serial tickets.
//! Every port here is the production shape of the harness double it replaces
//! (`VmEraPoll`, `RecordingEscape`, `SimpleArith`, `NoPlain`, `NoSealed`,
//! `EntryCode` in `tests/vm_test.rs` and `tests/tier1_leaf_test.rs`):
//!
//! - [`OwnerPoll`] polls the owner's `Mutator` through the `world/poll.rs`
//!   wrappers and publishes the arena's scan at every stop, so a keeper stop
//!   that lends a ticket or collects traces the owner's live Values;
//! - [`OwnerEscape`] takes a serial ticket for the ONE escape an opcode may
//!   make and runs the serial builtin or `funcall` under it, then gives the
//!   ticket back; it also delivers interrupts (`thread-signal`, a quit, the
//!   runtime closing) at the two poll edges;
//! - [`OwnerArith`] computes the fixnum-only part of each arithmetic kind and
//!   refuses everything else to the escape, so a float, a bignum, a zero
//!   divisor or an overflow is the serial builtin's result and error data;
//! - [`OwnerPlain`] and [`OwnerSealed`] refuse: the admission
//!   ([`admits_owner_local`]) never admits a Plain variable or a sealed cons
//!   opcode in this cut, so a request here is a contract fault;
//! - [`OwnerCode`] resolves frames' code and classifies `Call(n)` with the
//!   production classifier plus the same admission scan on the callee.
//!
//! The ticket protocol itself lives behind [`OwnerSerial`], implemented in
//! `parallel_entry::owner_local` over the owner's `SerialRebindFrame`; this
//! module never names a port, a ticket or a stop.
#![forbid(unsafe_code)]

use super::super::owner_bindings::{
    Channel, OwnerBindingRecord, OwnerRecordId, SlotState, UndoTarget,
};
use super::dispatch::{AdmissionContext, admits_owner_slot, opcode_slot, primitive_slot_by_name};
use super::effective::{
    EraId, OwnerSlots, OwnerSlotsMut, PlainAccess, PlainAccessError, PlainAdmission, PlainRefusal,
    ShapeGeneration,
};
use super::engine::CoreOutcome;
use super::fixnum_kernel::{ConsFieldKernel, IntKernel, PrimitiveArm};
use super::frames::{FrameArena, NmjitRootSource};
use super::vm::{
    ArithOps, ArithRefusal, CallClass, CallEnv, CallEscape, CodeRefusal, EscapeCompletion,
    EscapeWhy, HandlerDelta, NumericClass, RecordDelta, SymbolCallLookup, UnwindCompletion, VmCode,
    VmEscape, VmEscapeRequest, VmPlain, VmPoll, VmProgram, VmSealed, classify_call_with_symbols,
    program_from_bytecode, ready_bytecode_ops, static_stack_effect,
};
use crate::emacs_core::bytecode::arith_kind::ArithGenericKind;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::bytecode::vm::ResolvedBuiltinCallee;
use crate::emacs_core::bytecode::{ByteCodeFunction, ByteCodeFunctionExt as _, Op, Vm};
use crate::emacs_core::eval::Context;
use crate::emacs_core::eval::parallel_entry::driver_core::{EscapeAttribution, TicketEscapeClass};
use crate::emacs_core::eval::parallel_entry::escape_class::classify_callee_escape;
use crate::emacs_core::eval::parallel_entry::owner_book::RegionClosed;
use crate::emacs_core::eval::parallel_entry::owner_local::EscapeRoots;
use crate::emacs_core::eval::world::poll::{
    PollOutcome, poll_nmjit_safepoint, poll_serial_request, poll_vm_back_edge, poll_vm_call,
};
use crate::emacs_core::jit::parallel::NmjitPollStatus;
use crate::emacs_core::subr::effect_schema::{ParallelArm, SealedAuthority, WorldSplit};
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::forward::TlsIndex;
use neovm_value::intern::SymId;
use neovm_value::tagged::bytecode::chunk::OwnerAdmissionGeneration;
use neovm_value::tagged::gc::{HeapIdentity, Mutator, RendezvousError};
use neovm_value::tagged::transport::SharedRoot;
use neovm_value::tagged::value::TaggedValue;
use neovm_value::value::Value;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// What the ports need from the owner's ticket protocol. One implementation:
/// `parallel_entry::owner_local::OwnerLocalSection`.
pub(crate) trait OwnerSerial {
    /// The era heap the arena's roots are published into.
    fn heap(&self) -> HeapIdentity;

    /// Close and verify the owner's allocation book (ALLOCATION A1): the
    /// proof every method below that can publish the owner's roots takes,
    /// so no port can publish with the book open. A refusal is a
    /// stop-protocol fault.
    fn close_book(&mut self) -> Result<RegionClosed, RendezvousError>;

    /// One safepoint poll of the owner's `Mutator` in `Mode::Running`, which
    /// may park the owner and publish its roots, so it takes the closed-book
    /// proof. `poll` is the `world/poll.rs` wrapper for the site; the batch
    /// closure it is handed runs `roots` only once a stop targets this owner,
    /// just before the owner parks. From then until the poll returns (or
    /// unwinds) the owner is counted as parked on the era's ring waiter
    /// (`keeper_driver::ParkSignal`, `RingWaiter::owner_parked`): Main's next
    /// explicit `thread-yield` gives its interval back once for it, so a stop
    /// held for the Baton group does not keep the owner parked through a
    /// Main yield loop. The fast path (no stop requested) is the wrapper's
    /// single poll-word load and counts nothing. `Err` when the owner is not
    /// between tickets (a contract fault: the ports only run in that state).
    fn poll_running(
        &mut self,
        closed: &RegionClosed,
        poll: impl FnOnce(
            &mut Mutator<'_>,
            &mut dyn FnMut() -> Result<Vec<SharedRoot>, RendezvousError>,
        ) -> Result<PollOutcome, RendezvousError>,
        roots: impl FnMut() -> Result<Vec<SharedRoot>, RendezvousError>,
    ) -> Result<PollOutcome, RendezvousError>;

    /// Run `body` with the owner `NativeStopped` publishing `roots`
    /// (`Mutator::with_native_extent`), under the closed-book proof. The
    /// return to `Mode::Running` waits out a stop that is open, so it raises
    /// the same park signal as [`Self::poll_running`] for the span of that
    /// return. Unlike the poll it counts every extent's return, open stop or
    /// not (two SeqCst read-modify-writes per extent): gating on an open
    /// stop would race the leave, and an extent wraps a compile.
    fn native_extent_running(
        &mut self,
        closed: &RegionClosed,
        roots: &[SharedRoot],
        body: &mut dyn FnMut(),
    ) -> Result<(), RendezvousError>;

    /// Acquire load of this owner's rendezvous `poll_word` (`JIT-MODERN-r1` Q4).
    fn poll_word_load(&mut self) -> Result<u64, RendezvousError>;

    /// Take a serial ticket, run `f` on the attached `Context`, give the
    /// ticket back. `roots` is the arena's scan, published for the stop that
    /// lends the ticket, with the book closed. The [`CallEnv`] is read under
    /// the ticket as it ends. `Err` is the typed refusal of the protocol,
    /// already a Lisp `Flow`; the section is attached and holds its ticket
    /// afterwards (the owner-local run must end).
    fn serial<R: EscapeRoots>(
        &mut self,
        ctx: &mut Context,
        roots: &[SharedRoot],
        closed: &RegionClosed,
        f: impl FnOnce(&mut Context) -> (EscapeAttribution, R),
    ) -> Result<(R, CallEnv), Flow>;

    /// Whether an interrupt may be pending for this owner: loads only, no
    /// World access (the owner is between tickets).
    fn interrupt_pending(&mut self, ctx: &Context) -> bool;

    /// Non-blocking check for `nmjit` poll slow paths (B5: lock-free CAS only,
    /// no lock/poll/allocation): returns `true` when an async signal or
    /// claimable quit requires clean deopt back to the interpreter.
    fn has_pending_quit_for_nmjit(&mut self) -> bool;

    /// Deliver the pending interrupt under a ticket (`maybe_quit`, the
    /// thread signal, the closing runtime), with the book closed.
    /// `Err(flow)` is the delivered signal; `Ok` carries the [`CallEnv`]
    /// read as the ticket ends.
    fn deliver_interrupt(
        &mut self,
        ctx: &mut Context,
        roots: &[SharedRoot],
        closed: &RegionClosed,
    ) -> Result<CallEnv, Flow>;
}

/// The arena's published scan for one stop.
/// The arena's live values pushed into a fresh Context root frame
/// (`vm_root_frames`, walked by `trace_private_roots`) for the span of a
/// ticket; `release` pops that frame. A plain pair rather than a `Drop` guard:
/// the escape needs `ctx` back for the call in between.
struct ArenaPin;

impl ArenaPin {
    fn pin(ctx: &mut Context, arena: &FrameArena) -> Self {
        ctx.push_vm_root_frame();
        for value in arena.owner_root_values() {
            ctx.push_vm_frame_root(value);
        }
        Self
    }

    fn release(self, ctx: &mut Context) {
        ctx.pop_vm_root_frame();
    }
}

fn arena_roots(arena: &FrameArena, heap: HeapIdentity) -> Result<Vec<SharedRoot>, RendezvousError> {
    let mut out = Vec::new();
    arena.publish_scan_in(heap, &mut out)?;
    Ok(out)
}

/// Every opcode of `bc` runs owner-locally under the single canonical
/// [`admits_owner_slot`] predicate (`AdmissionContext::Opcode`) or is
/// `Op::Call(n)` (classified dynamically by [`OwnerCode::classify_call`]),
/// and the function captures no environment. Everything else keeps the
/// ticketed path.
pub(crate) fn admits_owner_local(bc: &ByteCodeFunction) -> bool {
    if bc.env().is_some() {
        return false;
    }
    let Some(ops) = ready_bytecode_ops(bc) else {
        return false;
    };
    ops_admit_owner_local(ops)
}

/// The instruction half of [`admits_owner_local`]: what the memo records.
fn ops_admit_owner_local(ops: &[Op]) -> bool {
    ops.iter().all(|op| {
        matches!(op, Op::Call(_)) || admits_owner_slot(opcode_slot(op), AdmissionContext::Opcode)
    })
}

/// The generation of [`admits_owner_local`]'s accepted set. Bump it in the
/// same commit that widens or narrows that set (an opcode arm, the
/// environment rule, an admission context): every answer memoized in a
/// function's `LazyGnuCode` under an older generation then reads as unknown,
/// and the callee takes the cold-admission ticket again instead of running
/// under the old rule.
///
/// Generation 3: ALLOCATION A3 admits the `Cons`/`List` opcodes.
pub(crate) const OWNER_ADMISSION_POLICY: OwnerAdmissionGeneration =
    OwnerAdmissionGeneration::new(3);

/// Test-only override of [`OWNER_ADMISSION_POLICY`]: `0` means the const.
/// A process-wide static, not TLS: nextest runs each test in its own process.
#[cfg(test)]
static OWNER_ADMISSION_POLICY_OVERRIDE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

/// The admission policy generation in force.
#[inline(always)]
pub(crate) fn owner_admission_policy() -> OwnerAdmissionGeneration {
    #[cfg(test)]
    {
        let forced = OWNER_ADMISSION_POLICY_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed);
        if forced != 0 {
            return OwnerAdmissionGeneration::new(forced);
        }
    }
    OWNER_ADMISSION_POLICY
}

/// Bump the policy generation in force, as a commit that changes the
/// accepted set would (the memo row).
#[cfg(test)]
pub(crate) fn bump_owner_admission_policy_for_test() {
    let next = owner_admission_policy().get() + 1;
    OWNER_ADMISSION_POLICY_OVERRIDE.store(next, std::sync::atomic::Ordering::Relaxed);
}

/// How many times [`admits_owner_local`] scanned a callee's instructions for
/// [`peek_callee_admission`] or [`owner_admission_of`] (the memo row).
#[cfg(test)]
static CALLEE_ADMISSION_SCANS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
pub(crate) fn callee_admission_scans_for_test() -> u64 {
    CALLEE_ADMISSION_SCANS.load(std::sync::atomic::Ordering::Relaxed)
}

fn scan_callee(bc: &ByteCodeFunction) -> bool {
    #[cfg(test)]
    CALLEE_ADMISSION_SCANS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    admits_owner_local(bc)
}

/// What an owner may do with a byte-code callee whose iterative admission
/// is already known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CalleeAdmission {
    /// Every opcode is in the owner-local set and no environment is
    /// captured: install it as an iterative frame.
    Admitted,
    /// It runs as the serial call under a ticket.
    Refused,
    /// The memo for the policy in force is not written yet: warm it under a
    /// ticket (`ByteCodeFunctionExt::warm_owner_admission`) and classify again.
    Cold,
}

/// The owner-local admission of a callee, without writing anything: safe
/// between tickets, while other owners may be running the same function.
///
/// A GNU-backed callee answers from the memo in its shared `LazyGnuCode`
/// (constant time); a memo of another policy generation is [`Cold`]. An
/// eager callee has no shared cell to memoize in and is scanned here (its
/// call cache, not this memo, removes the scan from its repeated calls).
///
/// [`Cold`]: CalleeAdmission::Cold
#[inline]
pub(crate) fn peek_callee_admission(bc: &ByteCodeFunction) -> CalleeAdmission {
    if bc.env().is_some() {
        return CalleeAdmission::Refused;
    }
    let answer = match bc.lazy_gnu_code() {
        Some(lazy) => lazy.peek_owner_admission(owner_admission_policy()),
        None => Some(scan_callee(bc)),
    };
    match answer {
        Some(true) => CalleeAdmission::Admitted,
        Some(false) => CalleeAdmission::Refused,
        None => CalleeAdmission::Cold,
    }
}

/// The owner-local admission policy in force applied to decoded
/// instructions, with the generation that names it: what
/// `ByteCodeFunctionExt::warm_owner_admission` memoizes under a ticket. The
/// pair comes from one place so a memo cannot record one rule's answer under
/// another rule's generation.
pub(crate) fn owner_admission_of(ops: &[Op]) -> (OwnerAdmissionGeneration, bool) {
    #[cfg(test)]
    CALLEE_ADMISSION_SCANS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    (owner_admission_policy(), ops_admit_owner_local(ops))
}

/// Test-only: the owner poll sites, for counting where an owner parked.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) enum ParkSiteForTest {
    /// `SerialOwnerPort::stop_or_interrupt` (the serial VM's back edges).
    SerialVm = 0,
    /// [`OwnerPoll`]'s back edge, call and serial-request polls (VmExec).
    VmExec = 1,
    /// [`OwnerPoll`]'s `nmjit` safepoint.
    Nmjit = 2,
}

#[cfg(test)]
static PARKS_FOR_TEST: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Test-only: count a poll at SITE that parked on a stop (`Resumed`).
#[cfg(test)]
pub(crate) fn note_park_for_test(
    site: ParkSiteForTest,
    outcome: &Result<PollOutcome, RendezvousError>,
) {
    if matches!(outcome, Ok(PollOutcome::Resumed { .. })) {
        PARKS_FOR_TEST[site as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Test-only: how many polls at SITE parked on a stop in this process.
#[cfg(test)]
pub(crate) fn parks_for_test(site: ParkSiteForTest) -> u64 {
    PARKS_FOR_TEST[site as usize].load(std::sync::atomic::Ordering::Relaxed)
}

/// The owner's poll capability over its `Mutator`, publishing the arena
/// scan at every stop (the production `VmEraPoll`).
pub(crate) struct OwnerPoll<S> {
    section: Rc<RefCell<S>>,
}

impl<S: OwnerSerial> OwnerPoll<S> {
    pub(crate) fn new(section: Rc<RefCell<S>>) -> Self {
        Self { section }
    }

    fn poll_with(
        &mut self,
        arena: &FrameArena,
        poll: impl FnOnce(
            &mut Mutator<'_>,
            &mut dyn FnMut() -> Result<Vec<SharedRoot>, RendezvousError>,
        ) -> Result<PollOutcome, RendezvousError>,
    ) -> Result<PollOutcome, RendezvousError> {
        let mut section = self.section.borrow_mut();
        let heap = section.heap();
        let closed = section.close_book()?;
        let outcome = section.poll_running(&closed, poll, || arena_roots(arena, heap));
        #[cfg(test)]
        note_park_for_test(ParkSiteForTest::VmExec, &outcome);
        outcome
    }
}

impl<S: OwnerSerial> VmPoll for OwnerPoll<S> {
    fn vm_back_edge(&mut self, arena: &FrameArena) -> Result<PollOutcome, RendezvousError> {
        self.poll_with(arena, |mutator, roots| poll_vm_back_edge(mutator, roots))
    }

    fn vm_call(&mut self, arena: &FrameArena) -> Result<PollOutcome, RendezvousError> {
        self.poll_with(arena, |mutator, roots| poll_vm_call(mutator, roots))
    }

    fn serial_request(&mut self, arena: &FrameArena) -> Result<PollOutcome, RendezvousError> {
        self.poll_with(arena, |mutator, roots| poll_serial_request(mutator, roots))
    }

    /// The owner holds no allocation region in this cut ([`OwnerArith`]
    /// never allocates and no sealed cons opcode is admitted), so a refill
    /// request is a contract fault: refused, never a spin.
    fn vm_refill(
        &mut self,
        _arena: &FrameArena,
        class: NumericClass,
    ) -> Result<PollOutcome, RendezvousError> {
        tracing::error!(
            ?class,
            "owner-local VM requested a region refill with no region admitted"
        );
        Err(RendezvousError::Loan)
    }

    fn nmjit_safepoint(
        &mut self,
        build_roots: &mut dyn FnMut(HeapIdentity) -> Result<Vec<SharedRoot>, RendezvousError>,
    ) -> Result<NmjitPollStatus, RendezvousError> {
        let mut section = self.section.borrow_mut();
        let heap = section.heap();
        let closed = section.close_book()?;
        let outcome = section.poll_running(
            &closed,
            |mutator, roots| poll_nmjit_safepoint(mutator, roots),
            || build_roots(heap),
        );
        #[cfg(test)]
        note_park_for_test(ParkSiteForTest::Nmjit, &outcome);
        let _outcome = outcome?;
        let word = section.poll_word_load()?;
        if word
            & (neovm_value::tagged::gc::MutatorEntry::POLL_SIGNAL_PENDING
                | neovm_value::tagged::gc::MutatorEntry::POLL_CLOSING)
            != 0
            || section.has_pending_quit_for_nmjit()
        {
            return Ok(NmjitPollStatus::Deopt);
        }
        Ok(NmjitPollStatus::Continue)
    }

    fn nmjit_run_outside_run_access(
        &mut self,
        roots: &dyn NmjitRootSource,
        body: &mut dyn FnMut(),
    ) -> Result<(), RendezvousError> {
        let mut section = self.section.borrow_mut();
        let heap = section.heap();
        let closed = section.close_book()?;
        let roots = roots.engine_roots(heap)?;
        section.native_extent_running(&closed, &roots, body)
    }
}

/// The owner's serial side of an escape: one ticket per escape.
pub(crate) struct OwnerEscape<S> {
    section: Rc<RefCell<S>>,
    /// The `CallEnv` read under the last ticket, handed to the VM at the
    /// next [`VmEscape::refresh_call_env`].
    pending_env: Option<CallEnv>,
}

impl<S: OwnerSerial> OwnerEscape<S> {
    pub(crate) fn new(section: Rc<RefCell<S>>) -> Self {
        Self {
            section,
            pending_env: None,
        }
    }

    /// Run `f` under a ticket and record the `CallEnv` it leaves behind.
    fn serial<R: EscapeRoots>(
        &mut self,
        ctx: &mut Context,
        arena: &FrameArena,
        f: impl FnOnce(&mut Context) -> (EscapeAttribution, R),
    ) -> Result<R, Flow> {
        let mut section = self.section.borrow_mut();
        let roots = Self::roots_or_flow(&*section, arena)?;
        let closed = Self::closed_or_flow(&mut *section)?;
        // The arena's live values are pinned in a Context-traced root frame
        // for the ticket's whole span: every detach inside `f` (a park, a
        // collect, a nested collection) publishes the Context's roots and
        // would otherwise miss them, and the give-back carries them in
        // `CarriedRoots::Roots` by the same walk (gcfix #18157 B1/B2).
        let pinned = ArenaPin::pin(ctx, arena);
        let outcome = section.serial(ctx, &roots, &closed, f);
        pinned.release(ctx);
        let (result, env) = outcome?;
        self.pending_env = Some(env);
        Ok(result)
    }

    fn closed_or_flow(section: &mut S) -> Result<RegionClosed, Flow> {
        section.close_book().map_err(|error| {
            signal(
                "error",
                vec![Value::string(format!(
                    "neovm internal error: owner's allocation book refused to close: {error:?}"
                ))],
            )
        })
    }

    fn roots_or_flow(section: &S, arena: &FrameArena) -> Result<Vec<SharedRoot>, Flow> {
        arena_roots(arena, section.heap()).map_err(|error| {
            signal(
                "error",
                vec![Value::string(format!(
                    "neovm internal error: owner-local roots could not be published: {error:?}"
                ))],
            )
        })
    }

    fn completed(consumed: u16, value: Value) -> EscapeCompletion {
        EscapeCompletion::Completed {
            consumed,
            produced: vec![value],
            jump: None,
            records: RecordDelta::default(),
            handlers: HandlerDelta::default(),
        }
    }

    fn unsupported(what: &str, request: &VmEscapeRequest) -> Flow {
        tracing::error!(op = ?request.op, why = ?request.why, "unsupported owner-local {what}");
        signal(
            "error",
            vec![Value::string(format!(
                "neovm internal error: owner-local {what} for {:?} ({:?}) has no serial side in this cut",
                request.op, request.why
            ))],
        )
    }
}

/// The call-admission environment as the serial side sees it now (V7 §4).
/// `depth_limit` is the room GNU's `lisp_eval_depth` has left, capped by the
/// arena: an owner-local frame stands where a `Bcall` would have counted.
pub(crate) fn call_env_now(ctx: &mut Context) -> CallEnv {
    let room = u32::try_from(ctx.lisp_eval_depth_room()).unwrap_or(u32::MAX);
    CallEnv {
        depth_limit: room.min(CallEnv::default().depth_limit),
        debug_on_next_call: ctx.obarray.debug_on_next_call_armed_fast(),
        compiler_overrides: ctx.compiler_function_overrides_active(),
        function_epoch: ctx.obarray.function_epoch(),
    }
}

impl<S: OwnerSerial> VmEscape for OwnerEscape<S> {
    fn escape(
        &mut self,
        ctx: &mut Context,
        request: VmEscapeRequest,
        arena: &FrameArena,
        _plain: &mut dyn PlainAccess,
    ) -> EscapeCompletion {
        let segment = arena.operand_segment(request.operands);
        let depth = usize::try_from(arena.depth()).unwrap_or(usize::MAX);
        match (&request.why, &request.op) {
            // GNU `Bcall`: `Ffuncall (op + 1, &TOP)` (bytecode.c:781-795).
            (EscapeWhy::World(WorldSplit::Escape), Op::Call(n)) => {
                let consumed = usize::from(*n) + 1;
                let Some(start) = segment.len().checked_sub(consumed) else {
                    // Detached: no allocation before `self.serial` takes
                    // the ticket (lead #18676).
                    return EscapeCompletion::InvalidBytecode;
                };
                let designator = segment[start];
                let args: Vec<Value> = segment[start + 1..].to_vec();
                let cold = request.call_escape == Some(CallEscape::ColdAdmission);
                let call_escape = request.call_escape;
                match self.serial(ctx, arena, |ev| {
                    if cold && warm_cold_callee(ev, designator, *n) {
                        return (
                            EscapeAttribution::per_op(TicketEscapeClass::OtherWorld),
                            CallOutcome::Retry,
                        );
                    }
                    let attribution = classify_callee_escape(ev, designator, call_escape);
                    (
                        attribution,
                        CallOutcome::Done(
                            ev.with_lisp_eval_depth_offset(depth, |ev| ev.apply(designator, args)),
                        ),
                    )
                }) {
                    Ok(CallOutcome::Retry) => EscapeCompletion::Retry,
                    Ok(CallOutcome::Done(Ok(value))) => Self::completed(*n + 1, value),
                    Ok(CallOutcome::Done(Err(flow))) | Err(flow) => EscapeCompletion::Flow(flow),
                }
            }
            // GNU `Bplus` and friends call the builtin directly, no funcall
            // and no backtrace frame (bytecode.c:1267-1373).
            (EscapeWhy::World(WorldSplit::Arith(_)), op) => {
                let Some(kind) = ArithGenericKind::from_op(op) else {
                    return EscapeCompletion::Flow(Self::unsupported("escape", &request));
                };
                let nargs = kind.arity();
                let Some(start) = segment.len().checked_sub(nargs) else {
                    // Detached: no allocation before `self.serial` takes
                    // the ticket (lead #18676).
                    return EscapeCompletion::InvalidBytecode;
                };
                let args: Vec<Value> = segment[start..].to_vec();
                let consumed = static_stack_effect(op).consumed;
                match self.serial(ctx, arena, |ev| {
                    (
                        EscapeAttribution::per_op(TicketEscapeClass::OtherWorld),
                        ev.with_lisp_eval_depth_offset(depth, |ev| arith_builtin(ev, kind, &args)),
                    )
                }) {
                    Ok(Ok(value)) => Self::completed(consumed, value),
                    Ok(Err(flow)) | Err(flow) => EscapeCompletion::Flow(flow),
                }
            }
            // ALLOCATION A3: GNU `Bcons` is `Fcons (v1, v2)` and `BlistN` is
            // `Flist (N, &TOP)` (bytecode.c); neither signals. `VmExec` has no
            // owner-book arm, so the cells come from the World heap under
            // the ticket.
            (
                EscapeWhy::UnimplementedSealed(SealedAuthority::ConsAllocation),
                op @ (Op::Cons | Op::List(_)),
            ) => {
                let consumed = static_stack_effect(op).consumed;
                let Some(start) = segment.len().checked_sub(usize::from(consumed)) else {
                    // Detached: no allocation before `self.serial` takes
                    // the ticket (lead #18676).
                    return EscapeCompletion::InvalidBytecode;
                };
                let args: Vec<Value> = segment[start..].to_vec();
                let is_cons = matches!(op, Op::Cons);
                match self.serial(ctx, arena, |_| {
                    let value = if is_cons {
                        Value::cons(args[0], args[1])
                    } else {
                        Value::list(args)
                    };
                    (
                        EscapeAttribution::per_op(TicketEscapeClass::ConsAlloc),
                        Ok::<Value, Flow>(value),
                    )
                }) {
                    Ok(Ok(value)) => Self::completed(consumed, value),
                    Ok(Err(flow)) | Err(flow) => EscapeCompletion::Flow(flow),
                }
            }
            _ => EscapeCompletion::Flow(Self::unsupported("escape", &request)),
        }
    }

    fn unwind(
        &mut self,
        _ctx: &mut Context,
        request: VmEscapeRequest,
        _arena: &FrameArena,
        _plain: &mut dyn PlainAccess,
    ) -> UnwindCompletion {
        UnwindCompletion::Flow(Self::unsupported("unwind", &request))
    }

    fn refresh_call_env(&mut self) -> Option<CallEnv> {
        self.pending_env.take()
    }

    fn interrupt(&mut self, ctx: &mut Context, arena: &FrameArena) -> Option<Flow> {
        let mut section = self.section.borrow_mut();
        if !section.interrupt_pending(ctx) {
            return None;
        }
        let roots = match Self::roots_or_flow(&*section, arena) {
            Ok(roots) => roots,
            Err(flow) => return Some(flow),
        };
        let closed = match Self::closed_or_flow(&mut *section) {
            Ok(closed) => closed,
            Err(flow) => return Some(flow),
        };
        // As in `serial`: the arena stays reachable from the Context while the
        // interrupt is delivered under the ticket and given back.
        let pinned = ArenaPin::pin(ctx, arena);
        let delivered = section.deliver_interrupt(ctx, &roots, &closed);
        pinned.release(ctx);
        match delivered {
            Ok(env) => {
                self.pending_env = Some(env);
                None
            }
            Err(flow) => Some(flow),
        }
    }
}

enum CallOutcome {
    Retry,
    Done(Result<Value, Flow>),
}

impl EscapeRoots for CallOutcome {
    fn escape_roots(&self, out: &mut Vec<Value>) {
        match self {
            CallOutcome::Retry => {}
            CallOutcome::Done(result) => result.escape_roots(out),
        }
    }
}

/// A `Call(nargs)` that escaped because the callee's lazy admission cell was
/// cold (`CallEscape::ColdAdmission`): initialize the cell under this ticket
/// (the probe may decode a lazy GNU string) and, when the callee is admitted
/// and inside the owner-local set, ask the VM to dispatch the call again so
/// it pushes an owner-local frame instead of running the callee serially.
/// Another owner may have warmed the cell since the classification; a warm,
/// admitted cell is the same answer. `false` for every other callee: the
/// serial `funcall` runs it, and a re-dispatch could not do better.
fn warm_cold_callee(ev: &mut Context, designator: Value, nargs: u16) -> bool {
    let callee = match designator.as_bare_symbol_id() {
        Some(sym) => match ev.obarray.symbol_function_id(sym) {
            Some(callee) => callee,
            None => return false,
        },
        None => designator,
    };
    let Some(bc) = callee.bytecode_data_if_materialized() else {
        return false;
    };
    let nargs = usize::from(nargs);
    let admitted = match Vm::iterative_admission_if_known(bc, nargs) {
        Some(known) => known,
        None => bc
            .lazy_iterative_admission(nargs)
            .unwrap_or_else(|| Vm::can_enter_eager_interpreter_frame_iteratively(bc, nargs)),
    };
    admitted && admits_owner_local(bc)
}

/// The builtin for `kind` on `args`, as the serial VM's slow arm runs it:
/// the static subr, no backtrace frame (`Vm::call_arith_builtin_on_context`).
fn arith_builtin(ctx: &mut Context, kind: ArithGenericKind, args: &[Value]) -> Result<Value, Flow> {
    let start = ctx.bc_buf.len();
    ctx.bc_buf.extend_from_slice(args);
    let result = Vm::call_arith_builtin_on_context(ctx, kind, start, args.len());
    ctx.bc_buf.truncate(start);
    match result {
        Some(result) => result,
        None => Err(signal(
            "void-function",
            vec![Value::from_sym_id(kind.builtin_id())],
        )),
    }
}

/// Fixnum-only arithmetic. Operands and result both in the fixnum range, a
/// non-zero divisor for `/` and `%`; anything else is
/// [`ArithRefusal::Escape`] and the serial builtin decides (GNU's
/// `check_number_coerce_marker`, `arith_driver`, `Frem`, data.c).
pub(crate) struct OwnerArith;

impl OwnerArith {
    fn fixnum(value: i128) -> Result<Value, ArithRefusal> {
        let value = i64::try_from(value).map_err(|_| ArithRefusal::Escape)?;
        if (TaggedValue::MOST_NEGATIVE_FIXNUM..=TaggedValue::MOST_POSITIVE_FIXNUM).contains(&value)
        {
            Ok(Value::fixnum(value))
        } else {
            Err(ArithRefusal::Escape)
        }
    }

    fn truth(value: bool) -> Value {
        if value { Value::T } else { Value::NIL }
    }
}

impl ArithOps for OwnerArith {
    fn arith(&mut self, kind: ArithGenericKind, operands: &[Value]) -> Result<Value, ArithRefusal> {
        let mut fix = [0i128; 2];
        if operands.len() != kind.arity() {
            return Err(ArithRefusal::Escape);
        }
        for (slot, operand) in fix.iter_mut().zip(operands) {
            *slot = i128::from(operand.as_fixnum().ok_or(ArithRefusal::Escape)?);
        }
        let [a, b] = fix;
        match kind {
            ArithGenericKind::Add => Self::fixnum(a + b),
            ArithGenericKind::Sub => Self::fixnum(a - b),
            ArithGenericKind::Mul => Self::fixnum(a * b),
            // C truncation (`XFIXNUM (a) / XFIXNUM (b)`, data.c `arith_driver`).
            ArithGenericKind::Div if b != 0 => Self::fixnum(a / b),
            ArithGenericKind::Rem if b != 0 => Self::fixnum(a % b),
            ArithGenericKind::Div | ArithGenericKind::Rem => Err(ArithRefusal::Escape),
            ArithGenericKind::Max => Ok(operands[usize::from(b > a)]),
            ArithGenericKind::Min => Ok(operands[usize::from(b < a)]),
            ArithGenericKind::NumEq => Ok(Self::truth(a == b)),
            ArithGenericKind::Lt => Ok(Self::truth(a < b)),
            ArithGenericKind::Gt => Ok(Self::truth(a > b)),
            ArithGenericKind::Le => Ok(Self::truth(a <= b)),
            ArithGenericKind::Ge => Ok(Self::truth(a >= b)),
            ArithGenericKind::Add1 => Self::fixnum(a + 1),
            ArithGenericKind::Sub1 => Self::fixnum(a - 1),
            ArithGenericKind::Negate => Self::fixnum(-a),
        }
    }
}

/// No Plain variable is admitted in this cut: every symbol is refused to the
/// serial path, and the slot and binding entry points are unreachable.
pub(crate) struct OwnerPlain;

impl OwnerSlots for OwnerPlain {
    fn slot_state(&self, _slot: TlsIndex, _channel: Channel) -> SlotState {
        unreachable!("owner-local admission admits no Plain variable opcode")
    }
}

impl OwnerSlotsMut for OwnerPlain {
    fn set_slot_state(&mut self, _slot: TlsIndex, _channel: Channel, _state: SlotState) {
        unreachable!("owner-local admission admits no Plain variable opcode")
    }
}

impl PlainAccess for OwnerPlain {
    fn admission(&self, _sym: SymId) -> PlainAdmission {
        PlainAdmission::Refuse(PlainRefusal::NotPlain)
    }
    fn canonical_read(&mut self, _sym: SymId) -> Result<Value, PlainAccessError> {
        Ok(Value::NIL)
    }
    fn canonical_write(&mut self, _sym: SymId, _value: Value) -> Result<(), PlainAccessError> {
        Ok(())
    }
    fn canonical_bound(&mut self, _sym: SymId) -> Result<bool, PlainAccessError> {
        Ok(false)
    }
    fn push_binding(
        &mut self,
        _sym: SymId,
        _slot: TlsIndex,
        _channel: Channel,
        _undo: UndoTarget,
    ) -> OwnerRecordId {
        unreachable!("owner-local admission admits no Plain variable opcode")
    }
    fn pop_binding(&mut self, _id: OwnerRecordId) -> Option<OwnerBindingRecord> {
        None
    }
    fn unbind_needs_serial(&self, _sym: SymId) -> bool {
        false
    }
    fn record_live(&self, _id: OwnerRecordId) -> bool {
        false
    }
    fn top_record(&self) -> Option<OwnerRecordId> {
        None
    }
}

impl VmPlain for OwnerPlain {
    fn generation(&self) -> (EraId, ShapeGeneration) {
        (EraId::new(1), ShapeGeneration::new(1))
    }
}

/// Sealed cons-field reads (`Car`, `Cdr`, `CarSafe`, `CdrSafe`) run
/// owner-locally via atomic `Acquire` loads (PARALLEL-IN-HOSTED-r6 §7 A1/A3).
/// Cons writes remain refused by [`admits_owner_slot`]; cons allocation is
/// admitted (ALLOCATION A3) and escapes to a serial ticket here.
pub(crate) struct OwnerSealed;

impl VmSealed for OwnerSealed {
    fn read_cons_field(
        &mut self,
        ctx: &mut Context,
        name: &'static str,
        args: &[Value],
    ) -> CoreOutcome {
        let Some(&arg) = args.first() else {
            return CoreOutcome::MissingCore;
        };
        let res = match name {
            "car" | "error-type" => crate::emacs_core::builtins::builtin_car_1_owner(ctx, arg),
            "cdr" => crate::emacs_core::builtins::builtin_cdr_1_owner(ctx, arg),
            "car-safe" => crate::emacs_core::builtins::builtin_car_safe_1_owner(ctx, arg),
            "cdr-safe" => crate::emacs_core::builtins::builtin_cdr_safe_1_owner(ctx, arg),
            _ => return CoreOutcome::MissingCore,
        };
        match res {
            Ok(v) => CoreOutcome::Value(v),
            Err(flow) => CoreOutcome::Signal(flow),
        }
    }
    fn write_cons_field(&mut self, _: &mut Context, _: &'static str, _: &[Value]) -> CoreOutcome {
        CoreOutcome::MissingCore
    }
    /// ALLOCATION A3: `VmExec` has no owner-book arm (the serial VM owns
    /// the bump path), so an admitted `Cons`/`List` allocates under a
    /// serial ticket through [`OwnerEscape`].
    fn allocate_cons(&mut self, _: &mut Context, _: &'static str, _: &[Value]) -> CoreOutcome {
        CoreOutcome::Serial
    }
}

/// The function-cell read the classifier makes between tickets.
pub(crate) trait FunctionCellRead {
    fn function_cell(&self, sym: SymId) -> Option<Value>;
}

/// Programs and call classification for the owner (the production
/// `EntryCode`): a frame's code is its materialized bytecode; `Call(n)` is
/// classified by the production classifier and, when owner-local, the
/// callee is scanned by [`admits_owner_local`] (delegating to
/// [`admits_owner_slot`]) so a callee outside the cut escapes to the serial
/// `funcall` instead of pushing a frame. A callee that
/// is a subr whose catalog arm [`admits_owner_primitive`] runs owner-locally
/// through its production `SubrFn` ([`CallClass::Primitive`]).
/// Object-safe bridge combining safepoint polling and outside-`RunAccess`
/// compilation for [`OwnerNmjitDispatch`].
pub(crate) trait OwnerNmjitPoll {
    fn safepoint(
        &mut self,
        build_roots: &mut dyn FnMut(HeapIdentity) -> Result<Vec<SharedRoot>, RendezvousError>,
    ) -> Result<NmjitPollStatus, RendezvousError>;

    fn run_outside_run_access(
        &mut self,
        roots: &dyn NmjitRootSource,
        body: &mut dyn FnMut(),
    ) -> Result<(), RendezvousError>;
}

impl<P: VmPoll> OwnerNmjitPoll for P {
    fn safepoint(
        &mut self,
        build_roots: &mut dyn FnMut(HeapIdentity) -> Result<Vec<SharedRoot>, RendezvousError>,
    ) -> Result<NmjitPollStatus, RendezvousError> {
        self.nmjit_safepoint(build_roots)
    }

    fn run_outside_run_access(
        &mut self,
        roots: &dyn NmjitRootSource,
        body: &mut dyn FnMut(),
    ) -> Result<(), RendezvousError> {
        self.nmjit_run_outside_run_access(roots, body)
    }
}

/// Optional Slice 3.1 `nmjit` loop execution hook attached to [`OwnerCode`] so
/// `owner_ports.rs` remains `#![forbid(unsafe_code)]`.
pub(crate) trait OwnerNmjitDispatch {
    /// ROOTS is the calling engine's root source (VmExec's [`FrameArena`],
    /// or the serial owner's `Context`).
    /// DEPTH_ROOM is the `max-lisp-eval-depth` room left at this call (the
    /// limit minus the calling engine's current depth), the budget the
    /// native code's calls would charge.
    fn try_run_loop(
        &self,
        callee_code: Value,
        args: &[Value],
        depth_room: u32,
        roots: &dyn NmjitRootSource,
        poll: &mut dyn OwnerNmjitPoll,
    ) -> Option<Result<Value, RendezvousError>>;
}

pub(crate) struct OwnerCode<F> {
    cells: F,
    /// The owner-local arm of each subr this owner has called, by symbol:
    /// the inventory lookup is a name scan, done once per callee per run.
    /// This per-callee map is the interim resolution; the end shape is an
    /// inline cache at the call site keyed on the function cell's epoch,
    /// which lands with INTERPRETER step (2) (lead #17948), so nothing is
    /// added to this path beyond the arm.
    primitive_arms: RefCell<HashMap<SymId, Option<PrimitiveArm>>>,
    /// Optional Slice 3.1 `nmjit` loop executor for this parallel owner.
    nmjit: Option<Box<dyn OwnerNmjitDispatch>>,
}

impl<F: FunctionCellRead> OwnerCode<F> {
    pub(crate) fn new(cells: F) -> Self {
        Self {
            cells,
            primitive_arms: RefCell::new(HashMap::new()),
            nmjit: None,
        }
    }

    pub(crate) fn with_nmjit(mut self, runner: Box<dyn OwnerNmjitDispatch>) -> Self {
        self.nmjit = Some(runner);
        self
    }

    /// The owner-local arm of the subr named by `sym`, if the catalog admits
    /// one: a Scalar or Sealed-read row runs the subr directly; a row with
    /// the numeric arithmetic split runs the owner's integer kernel for that
    /// name (phase 4 slice 2 item 2b), and only when a kernel exists for it.
    pub(crate) fn admitted_primitive_arm(&self, sym: SymId) -> Option<PrimitiveArm> {
        *self
            .primitive_arms
            .borrow_mut()
            .entry(sym)
            .or_insert_with(|| {
                let name =
                    neovm_value::intern::resolve_name(neovm_value::intern::symbol_name_id(sym));
                if let Some(kernel) = super::fixnum_kernel::MutexKernel::for_name(name) {
                    return Some(PrimitiveArm::Mutex(kernel));
                }
                let slot = primitive_slot_by_name(name)?;
                if admits_owner_slot(slot, AdmissionContext::Primitive) {
                    return match slot.arm {
                        ParallelArm::Sealed(SealedAuthority::ConsFieldRead) => {
                            ConsFieldKernel::for_name(name).map(PrimitiveArm::ConsField)
                        }
                        _ => Some(PrimitiveArm::Direct),
                    };
                }
                match slot.arm {
                    ParallelArm::World(WorldSplit::Arith(_)) => {
                        IntKernel::for_name(name).map(PrimitiveArm::Fixnum)
                    }
                    _ => None,
                }
            })
    }

    /// The subr a `Call` designator names: a subr object, or a symbol whose
    /// function cell holds one, or a bare static builtin symbol with no cell
    /// (the serial `funcall` resolves the same way through
    /// `ResolvedBuiltinCallee`).
    fn resolve_subr(&self, designator: Value) -> Option<(Value, ResolvedBuiltinCallee)> {
        if let Some(callee) = ResolvedBuiltinCallee::from_subr_value(designator) {
            return Some((designator, callee));
        }
        let sym = designator.as_bare_symbol_id()?;
        match self.cells.function_cell(sym) {
            Some(cell) => ResolvedBuiltinCallee::from_subr_value(cell).map(|callee| (cell, callee)),
            None => {
                ResolvedBuiltinCallee::from_static_symbol(sym).map(|callee| (designator, callee))
            }
        }
    }

    /// [`CallClass::Primitive`] when the designator's subr has an admitted
    /// arm, the arity fits, and the depth room holds; otherwise the escape
    /// the production classifier chose. GNU `Ffuncall` counts a subr call
    /// in `lisp_eval_depth` and signals past the limit (eval.c:3196-3202),
    /// so the depth refusal escapes to the serial side as for a byte-code
    /// callee. A wrong arity escapes too: the serial side signals with the
    /// exact backtrace.
    fn classify_primitive(
        &self,
        designator: Value,
        nargs: u16,
        env: &CallEnv,
        arena: &FrameArena,
        escape: CallClass,
    ) -> CallClass {
        let Some((subr, callee)) = self.resolve_subr(designator) else {
            return escape;
        };
        let (sym, function, min_args, max_args) = callee.dispatch_parts();
        if function.is_none() {
            return escape;
        }
        let Some(arm) = self.admitted_primitive_arm(sym) else {
            return escape;
        };
        if nargs < min_args || max_args.is_some_and(|max| nargs > max) {
            return CallClass::Escape(CallEscape::WrongNargs);
        }
        if arena.depth().saturating_add(1) > env.depth_limit {
            return CallClass::Escape(CallEscape::Depth);
        }
        CallClass::Primitive { subr, arm }
    }
}

impl<F: FunctionCellRead> VmCode for OwnerCode<F> {
    fn program(&self, code: Value) -> Result<VmProgram<'_>, CodeRefusal> {
        program_from_bytecode(code)
    }

    fn classify_call(
        &self,
        designator: Value,
        nargs: u16,
        env: &CallEnv,
        arena: &FrameArena,
    ) -> CallClass {
        let class = classify_call_with_symbols(designator, nargs, env, arena, |sym| {
            match self.cells.function_cell(sym) {
                Some(value) => SymbolCallLookup::Bound(value),
                None => SymbolCallLookup::Unbound,
            }
        });
        match class {
            CallClass::OwnerLocal { code, .. }
                if !code
                    .bytecode_data_if_materialized()
                    .is_some_and(admits_owner_local) =>
            {
                // Single shared admission predicate across interpreter and
                // `nmjit` (`F2`): functions containing any non-admitted opcode
                // under `admits_owner_slot` escape cleanly to a serial turn.
                CallClass::Escape(CallEscape::Ineligible)
            }
            // `debug-on-next-call` and compiler overrides were refused
            // above, before resolution, as GNU checks them (eval.c §4 item 7).
            escape @ CallClass::Escape(CallEscape::NotByteCode) => {
                self.classify_primitive(designator, nargs, env, arena, escape)
            }
            class => class,
        }
    }

    /// GNU `funcall_subr`: the subr's Rust entry on the staged arguments,
    /// missing optionals padded with nil, the same dispatcher the serial
    /// `Bcall` uses. The owner's Context is detached; the admitted arms are
    /// the catalog's evidence that the body touches no World, allocates
    /// nothing, polls nowhere and runs no Lisp, so the call is a pure
    /// function of its arguments (or a single-object read) and a `Flow` from
    /// it may be re-run under a ticket.
    fn call_primitive(
        &self,
        ctx: &mut Context,
        subr: Value,
        arm: PrimitiveArm,
        args: &[Value],
    ) -> Option<EvalResult> {
        match arm {
            // The kernel's `None` is "not the fixnum case": the call escapes
            // as `NotByteCode` and the serial builtin computes the float, the
            // bignum or GNU's error data. Nothing ran, so nothing re-runs.
            PrimitiveArm::Fixnum(kernel) => kernel.run(args).map(Ok),
            PrimitiveArm::ConsField(kernel) => kernel.run(args).map(Ok),
            PrimitiveArm::Mutex(_) => None,
            PrimitiveArm::Direct => {
                let callee = ResolvedBuiltinCallee::from_subr_value(subr).or_else(|| {
                    subr.as_bare_symbol_id()
                        .and_then(ResolvedBuiltinCallee::from_static_symbol)
                })?;
                let (_sym, function, _min, max_args) = callee.dispatch_parts();
                // The owner's serial VM is not running (the owner is between
                // tickets), so its `bc_buf` is idle for the staging.
                Some(Vm::call_builtin_subr_on_context(
                    ctx, function?, max_args, args,
                ))
            }
        }
    }

    fn try_nmjit_loop<P: VmPoll>(
        &self,
        code: Value,
        args: &[Value],
        depth_room: u32,
        arena: &FrameArena,
        poll: &mut P,
    ) -> Option<Result<Value, RendezvousError>> {
        let runner = self.nmjit.as_ref()?;
        runner.try_run_loop(code, args, depth_room, arena, poll)
    }
}
