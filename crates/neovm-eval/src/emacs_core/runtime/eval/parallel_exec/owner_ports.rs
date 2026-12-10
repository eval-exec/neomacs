//! The owner-side ports a parallel owner's serial VM owner mode shares with
//! the rest of the runtime (PARALLEL-DEFAULT phase 4).
//!
//! - [`admits_owner_local`] and its memo ([`peek_callee_admission`],
//!   [`owner_admission_of`], [`OWNER_ADMISSION_POLICY`]): the owner-local
//!   admission of a byte-code function, under the single canonical
//!   [`admits_owner_slot`] predicate;
//! - [`OwnerCode`]: the owner-local arm of each subr an owner calls
//!   ([`OwnerCode::admitted_primitive_arm`]);
//! - [`OwnerPoll`]: the `nmjit` runner's safepoint and compile extent over the
//!   owner's `Mutator` ([`OwnerNmjitPoll`]), publishing the roots the runner
//!   hands it;
//! - [`OwnerNmjitDispatch`]: the parallel-owner `nmjit` runner, attached to
//!   the serial owner port.
//!
//! The ticket protocol itself lives behind [`OwnerSerial`], implemented in
//! `parallel_entry::owner_local` over the owner's `SerialRebindFrame`; this
//! module never names a port, a ticket or a stop.
#![forbid(unsafe_code)]

use super::dispatch::{
    AdmissionContext, admits_owner_slot, opcode_slot, primitive_slot_by_name, ready_bytecode_ops,
};
use super::fixnum_kernel::{ConsFieldKernel, IntKernel, PrimitiveArm};
use super::frames::NmjitRootSource;
use crate::emacs_core::bytecode::{ByteCodeFunction, Op};
use crate::emacs_core::eval::Context;
use crate::emacs_core::eval::parallel_entry::owner_book::RegionClosed;
use crate::emacs_core::eval::world::poll::{PollOutcome, poll_nmjit_safepoint};
use crate::emacs_core::jit::parallel::NmjitPollStatus;
use crate::emacs_core::subr::effect_schema::{ParallelArm, SealedAuthority, WorldSplit};
use neovm_value::error::Flow;
use neovm_value::intern::SymId;
use neovm_value::tagged::bytecode::chunk::OwnerAdmissionGeneration;
use neovm_value::tagged::gc::{HeapIdentity, Mutator, RendezvousError};
use neovm_value::tagged::transport::SharedRoot;
use neovm_value::value::Value;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// What the ports need from the owner's ticket protocol. One implementation:
/// `parallel_entry::owner_local::OwnerLocalSection`.
pub(crate) trait OwnerSerial {
    /// The era heap the owner's roots are published into.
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

    /// Whether an interrupt may be pending for this owner: loads only, no
    /// World access (the owner is between tickets).
    fn interrupt_pending(&mut self, ctx: &Context) -> bool;

    /// Non-blocking check for `nmjit` poll slow paths (B5: lock-free CAS only,
    /// no lock/poll/allocation): returns `true` when an async signal or
    /// claimable quit requires clean deopt back to the interpreter.
    fn has_pending_quit_for_nmjit(&mut self) -> bool;

    /// Deliver the pending interrupt under a ticket (`maybe_quit`, the
    /// thread signal, the closing runtime), with the book closed.
    /// `Err(flow)` is the delivered signal, and the owner stays attached.
    fn deliver_interrupt(
        &mut self,
        ctx: &mut Context,
        roots: &[SharedRoot],
        closed: &RegionClosed,
    ) -> Result<(), Flow>;
}

/// Every opcode of `bc` runs owner-locally under the single canonical
/// [`admits_owner_slot`] predicate (`AdmissionContext::Opcode`) or is
/// `Op::Call(n)` (classified at the call by the serial VM's owner mode), and
/// the function captures no environment. Everything else keeps the ticketed
/// path.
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
/// Generation 4: PVM step 5a admits the variable opcodes (`VarRef`,
/// `VarSet`, `VarBind`, `Unbind`).
pub(crate) const OWNER_ADMISSION_POLICY: OwnerAdmissionGeneration =
    OwnerAdmissionGeneration::new(4);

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
    /// [`OwnerPoll`]'s `nmjit` safepoint.
    Nmjit = 1,
}

#[cfg(test)]
static PARKS_FOR_TEST: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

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

/// The `nmjit` runner's poll capability over the owner's `Mutator`: the
/// native safepoint and the compile extent outside `RunAccess`, each
/// publishing the roots the runner hands it ([`OwnerNmjitPoll`]).
pub(crate) struct OwnerPoll<S> {
    section: Rc<RefCell<S>>,
}

impl<S: OwnerSerial> OwnerPoll<S> {
    pub(crate) fn new(section: Rc<RefCell<S>>) -> Self {
        Self { section }
    }
}

/// Object-safe bridge combining safepoint polling and outside-`RunAccess`
/// compilation for [`OwnerNmjitDispatch`].
pub(crate) trait OwnerNmjitPoll {
    /// Safepoint invoked by `nmjit_poll_slow_rust` (`JIT-MODERN-r1` Q3) after
    /// `NativeFrameAnchor` has been published on
    /// `OwnerRuntimeV2::last_native_frame`.
    fn safepoint(
        &mut self,
        build_roots: &mut dyn FnMut(HeapIdentity) -> Result<Vec<SharedRoot>, RendezvousError>,
    ) -> Result<NmjitPollStatus, RendezvousError>;

    /// Execute pointer-free work (e.g., `nmjit` Cranelift compilation) outside
    /// `RunAccess` (`Mode::NativeStopped`, publishing `roots`' engine roots) so
    /// concurrent GC STW never blocks on compilation (`R6`). An implementation
    /// that cannot leave `RunAccess` refuses (`Err`) and never runs `body`
    /// inline.
    fn run_outside_run_access(
        &mut self,
        roots: &dyn NmjitRootSource,
        body: &mut dyn FnMut(),
    ) -> Result<(), RendezvousError>;
}

impl<S: OwnerSerial> OwnerNmjitPoll for OwnerPoll<S> {
    fn safepoint(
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

    fn run_outside_run_access(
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

/// Optional Slice 3.1 `nmjit` loop execution hook attached to the serial
/// owner port, so this module remains `#![forbid(unsafe_code)]`.
pub(crate) trait OwnerNmjitDispatch {
    /// ROOTS is the calling engine's root source (the serial owner's
    /// `Context`). DEPTH_ROOM is the `max-lisp-eval-depth` room left at this
    /// call (the limit minus the calling engine's current depth), the budget
    /// the native code's calls would charge.
    fn try_run_loop(
        &self,
        callee_code: Value,
        args: &[Value],
        depth_room: u32,
        roots: &dyn NmjitRootSource,
        poll: &mut dyn OwnerNmjitPoll,
    ) -> Option<Result<Value, RendezvousError>>;
}

/// The owner-local arm of each subr an owner calls, resolved from the
/// catalog once per callee per run.
pub(crate) struct OwnerCode {
    /// The owner-local arm of each subr this owner has called, by symbol:
    /// the inventory lookup is a name scan, done once per callee per run.
    /// This per-callee map is the interim resolution; the end shape is an
    /// inline cache at the call site keyed on the function cell's epoch,
    /// which lands with INTERPRETER step (2) (lead #17948), so nothing is
    /// added to this path beyond the arm.
    primitive_arms: RefCell<HashMap<SymId, Option<PrimitiveArm>>>,
}

impl OwnerCode {
    pub(crate) fn new() -> Self {
        Self {
            primitive_arms: RefCell::new(HashMap::new()),
        }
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
}
