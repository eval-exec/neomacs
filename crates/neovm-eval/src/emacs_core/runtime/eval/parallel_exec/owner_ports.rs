//! The owner-side ports a parallel owner's serial VM owner mode shares with
//! the rest of the runtime (PARALLEL-DEFAULT phase 4).
//!
//! - [`body_verdict`] and its memo ([`peek_callee_admission`],
//!   [`admission_at_stop`], [`OwnerAdmissionKey`], [`OWNER_ADMISSION_POLICY`]):
//!   the owner-local admission of a byte-code function, under the single
//!   canonical [`admits_owner_slot`] predicate and the published variable
//!   shape table (`plain_reads`);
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
use super::plain_reads::{
    PendingVarOpRefusal, PlainRefusal, ShapeView, VarAccess, resolve_var_slots,
    slots_still_admitted,
};
use crate::emacs_core::bytecode::chunk::ByteCodeFunctionExt;
use crate::emacs_core::bytecode::{ByteCodeFunction, Op};
use crate::emacs_core::eval::Context;
use crate::emacs_core::eval::parallel_entry::driver_core::VarOpRefusal;
use crate::emacs_core::eval::parallel_entry::owner_book::RegionClosed;
use crate::emacs_core::eval::world::poll::{PollOutcome, poll_nmjit_safepoint};
use crate::emacs_core::jit::parallel::NmjitPollStatus;
use crate::emacs_core::subr::effect_schema::{ParallelArm, SealedAuthority, WorldSplit};
use neovm_value::error::Flow;
use neovm_value::intern::SymId;
use neovm_value::tagged::bytecode::chunk::{OwnerAdmissionGeneration, OwnerVarCell};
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

/// The variable opcodes of a body, as the admission rule sees them before
/// any variable's shape: the static half of [`body_verdict`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StaticOps {
    /// Every opcode owner-local and no variable opcode.
    Pure,
    /// Every opcode owner-local; the variable opcodes are `varref`s,
    /// `varbind`s and `unbind`s, each `varref` and `varbind` admitted when
    /// the shape table admits it for its variable.
    Vars,
    /// An opcode outside the owner-local set.
    Outside,
    /// Every other opcode owner-local, but a `setq` (no step so far runs one
    /// owner-locally).
    Write(VarOpRefusal),
}

/// The static half of the rule. An opcode outside the owner-local set
/// decides before a `setq`: such a body would stay off the owner without
/// its variable opcodes, so they are not why it is refused.
///
/// An `unbind` needs no shape of its own (PVM step 5b): among the
/// owner-local opcodes only `varbind` pushes a specpdl entry
/// (`unwind-protect`, `save-excursion`, `save-restriction`,
/// `save-current-buffer`, `catch` and `condition-case` are World escapes,
/// pinned by `dispatch_test`), and a frame unbinds only what it pushed
/// (`BindStack::consume`), so in a body whose every `varbind` is admitted an
/// `unbind` pops only owner-local `let`s that body made. A shape that moved
/// mid-body is the unbind's per-op fail-safe (`Context::owner_plain_unbind`).
fn static_ops(ops: &[Op]) -> StaticOps {
    let mut answer = StaticOps::Pure;
    for op in ops {
        let write = match op {
            Op::VarRef(_) | Op::VarBind(_) | Op::Unbind(_) => {
                if answer == StaticOps::Pure {
                    answer = StaticOps::Vars;
                }
                continue;
            }
            Op::VarSet(_) => VarOpRefusal::Set,
            Op::Call(_) => continue,
            // Only the four arms above may admit a variable op. Any other
            // opcode the dispatch table classifies as `PlainVar` (a future
            // split read, say) is refused here rather than admitted by the
            // slot fallback below, which would run it detached with no
            // shape check, no resolved slot and no clock key.
            op if matches!(
                opcode_slot(op).arm,
                ParallelArm::World(WorldSplit::PlainVar(_))
            ) =>
            {
                return StaticOps::Outside;
            }
            op if admits_owner_slot(opcode_slot(op), AdmissionContext::Opcode) => continue,
            _ => return StaticOps::Outside,
        };
        if !matches!(answer, StaticOps::Write(_)) {
            answer = StaticOps::Write(write);
        }
    }
    answer
}

/// The owner-local admission of one byte-code body (PVM steps 5a and 5b):
/// what [`body_verdict`] answers.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BodyVerdict {
    /// Every opcode owner-local, no variable opcode.
    Admitted,
    /// Every opcode owner-local and every variable opcode a `varref` or
    /// `varbind` of a variable the view admits for it, or an `unbind`; each
    /// `varref` and `varbind` constant resolved to its projection, by
    /// constant index.
    AdmittedVars(Box<[Option<OwnerVarCell>]>),
    /// An opcode outside the owner-local set.
    Refused,
    /// A variable opcode an owner cannot serve owner-locally: the body runs
    /// whole under one ticket per call.
    VariableOp(PendingVarOpRefusal),
}

/// THE rule, for a thread function's entry and for a callee alike: a
/// byte-code body runs owner-locally only when every opcode is in the
/// owner-local set ([`admits_owner_slot`], `AdmissionContext::Opcode`) or is
/// `Op::Call` (classified at the call), and every variable opcode is a
/// `varref` of a variable VIEW admits (`plain_reads::ShapeView::varref`), a
/// `varbind` of a variable VIEW admits for a `let`
/// (`plain_reads::ShapeView::varbind`, PVM step 5b), or an `unbind`
/// ([`static_ops`]). A `varset` refuses it whatever the variable: no `setq`
/// is owner-local yet, and a per-op ticket for each made a global `setq`
/// loop take one ticket per iteration; so does a `let` of a variable the
/// table refuses (a `let` of `case-fold-search` keeps the body whole under
/// one ticket per call). The captured environment is checked by the
/// callers.
pub(crate) fn body_verdict(ops: &[Op], constants: &[Value], view: &ShapeView<'_>) -> BodyVerdict {
    #[cfg(test)]
    CALLEE_ADMISSION_SCANS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    match static_ops(ops) {
        StaticOps::Pure => BodyVerdict::Admitted,
        StaticOps::Outside => BodyVerdict::Refused,
        StaticOps::Write(write) => BodyVerdict::VariableOp(PendingVarOpRefusal::Settled(write)),
        StaticOps::Vars => {
            match resolve_var_slots(var_ops(ops, constants), constants.len(), view) {
                Ok(slots) => BodyVerdict::AdmittedVars(slots),
                Err(pending) => BodyVerdict::VariableOp(pending),
            }
        }
    }
}

/// The `varref`s and `varbind`s of OPS: constant index, the symbol the VM's
/// `VarRef`/`VarBind` arm names there (`vm.rs` `sym_id_at`), and which.
fn var_ops<'o>(
    ops: &'o [Op],
    constants: &'o [Value],
) -> impl Iterator<Item = (u16, SymId, VarAccess)> + 'o {
    ops.iter().filter_map(|op| {
        let (idx, access) = match op {
            Op::VarRef(idx) => (*idx, VarAccess::Ref),
            Op::VarBind(idx) => (*idx, VarAccess::Bind),
            _ => return None,
        };
        Some((
            idx,
            crate::emacs_core::bytecode::vm::sym_id_at(constants, idx),
            access,
        ))
    })
}

/// [`body_verdict`] for an eager callee (no `LazyGnuCode` to memoize in),
/// classified on every call between tickets: the same rule, without
/// resolving slots (an eager callee's reads take the table read), so the
/// peek allocates nothing.
fn eager_admission(ops: &[Op], constants: &[Value], view: &ShapeView<'_>) -> CalleeAdmission {
    #[cfg(test)]
    CALLEE_ADMISSION_SCANS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    match static_ops(ops) {
        StaticOps::Pure => CalleeAdmission::Admitted,
        StaticOps::Outside => CalleeAdmission::Refused,
        StaticOps::Write(write) => CalleeAdmission::VariableOp(PendingVarOpRefusal::Settled(write)),
        StaticOps::Vars => {
            match var_ops(ops, constants)
                .try_for_each(|(_, sym, op)| view.access(sym, op).map(drop))
            {
                Ok(()) => CalleeAdmission::Admitted,
                Err(pending) => CalleeAdmission::VariableOp(pending),
            }
        }
    }
}

/// Test-only: how many "admitted reads" memos a detached owner renewed at a
/// new shape clock (`peek_callee_admission`, the renew path).
#[cfg(test)]
static MEMO_RENEWALS_FOR_TEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
pub(crate) fn memo_renewals_for_test() -> u64 {
    MEMO_RENEWALS_FOR_TEST.load(std::sync::atomic::Ordering::Relaxed)
}

/// The static half of the rule over BC, for tests: `true` when every opcode
/// is owner-local and no variable opcode is a `varset` (so the body is
/// admitted once the table admits its `varref`s and `varbind`s).
#[cfg(test)]
pub(crate) fn static_ops_admit_for_test(bc: &ByteCodeFunction) -> bool {
    bc.env().is_none()
        && ready_bytecode_ops(bc)
            .is_some_and(|ops| matches!(static_ops(ops), StaticOps::Pure | StaticOps::Vars))
}

/// The generation of [`body_verdict`]'s rule. Bump it in the same commit
/// that widens or narrows the rule (an opcode arm, the environment rule, an
/// admission context, the variable-opcode condition): every answer memoized
/// in a function's `LazyGnuCode` under an older generation then reads as
/// unknown, and the callee takes the cold-admission ticket again instead of
/// running under the old rule.
///
/// Generation 3: ALLOCATION A3 admits the `Cons`/`List` opcodes.
/// Generation 4: PVM step 5a admits the variable opcodes (`VarRef`,
/// `VarSet`, `VarBind`, `Unbind`).
/// Generation 5: PVM step 5a admits a body only when every variable opcode
/// is a `varref` of a variable the shape table admits; the memo answer is
/// keyed on the shape clock too ([`OwnerAdmissionKey`]).
/// Generation 6: PVM step 5b also admits a `varbind` of a variable the table
/// admits for a `let`, and an `unbind`.
pub(crate) const OWNER_ADMISSION_POLICY: OwnerAdmissionGeneration =
    OwnerAdmissionGeneration::new(6);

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

/// How many times [`body_verdict`] scanned a body's instructions (the memo
/// row).
#[cfg(test)]
static CALLEE_ADMISSION_SCANS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
pub(crate) fn callee_admission_scans_for_test() -> u64 {
    CALLEE_ADMISSION_SCANS.load(std::sync::atomic::Ordering::Relaxed)
}

/// What an owner may do with a byte-code callee whose iterative admission
/// is already known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CalleeAdmission {
    /// The rule admits it: install it as an iterative frame.
    Admitted,
    /// An opcode is outside the owner-local set, or an environment is
    /// captured: it runs as the serial call under a ticket.
    Refused,
    /// A variable opcode the owner cannot serve owner-locally: it runs as the
    /// serial call under ONE ticket, and that ticket settles and counts why.
    VariableOp(PendingVarOpRefusal),
    /// The memo for the key in force is not written yet: warm it under a
    /// ticket (`ByteCodeFunctionExt::warm_owner_admission`) and classify
    /// again.
    Cold,
}

impl From<MemoAnswer> for CalleeAdmission {
    fn from(answer: MemoAnswer) -> Self {
        match answer {
            MemoAnswer::Admitted | MemoAnswer::AdmittedVars => Self::Admitted,
            MemoAnswer::Refused => Self::Refused,
            MemoAnswer::VariableOp(refusal) => {
                Self::VariableOp(PendingVarOpRefusal::Settled(refusal))
            }
        }
    }
}

impl From<BodyVerdict> for CalleeAdmission {
    fn from(verdict: BodyVerdict) -> Self {
        match verdict {
            BodyVerdict::Admitted | BodyVerdict::AdmittedVars(_) => Self::Admitted,
            BodyVerdict::Refused => Self::Refused,
            BodyVerdict::VariableOp(pending) => Self::VariableOp(pending),
        }
    }
}

/// The owner-local admission of a callee between tickets, through VIEW (a
/// detached owner's view: it reads the published table and never classifies
/// a symbol or builds a table). Safe while other owners run the same
/// function.
///
/// A GNU-backed callee answers from the memo in its shared `LazyGnuCode`
/// under the key in force (one load); a memo of another policy generation
/// is [`Cold`]. A shape-dependent answer computed at another shape clock is
/// classified again here: with the owner's table behind the World's clock it
/// is refused as stale (the whole-callee ticket republishes the table); an
/// admission whose resolved slots the current table still admits is renewed
/// at the new clock; anything else is [`Cold`] (the warm ticket classifies
/// it at the stop). An eager callee has no shared cell to memoize in and is
/// classified here on every call.
///
/// [`Cold`]: CalleeAdmission::Cold
#[inline]
pub(crate) fn peek_callee_admission(
    bc: &ByteCodeFunction,
    view: &ShapeView<'_>,
) -> CalleeAdmission {
    if bc.env().is_some() {
        return CalleeAdmission::Refused;
    }
    let Some(lazy) = bc.lazy_gnu_code() else {
        let Some(ops) = ready_bytecode_ops(bc) else {
            return CalleeAdmission::Refused;
        };
        return eager_admission(ops, bc.constants().as_slice(), view);
    };
    let key = OwnerAdmissionKey::at(view.clock());
    match key.read(lazy.owner_admission_word()) {
        MemoPeek::Unknown => CalleeAdmission::Cold,
        MemoPeek::Current(answer) => answer.into(),
        MemoPeek::Stale(_) if matches!(view, ShapeView::Detached { table: None, .. }) => {
            CalleeAdmission::VariableOp(PendingVarOpRefusal::Settled(VarOpRefusal::Ref(
                PlainRefusal::StaleGeneration,
            )))
        }
        MemoPeek::Stale(MemoAnswer::AdmittedVars) => {
            match lazy
                .owner_var_cells()
                .map(|slots| slots_still_admitted(slots, view))
            {
                Some(Ok(())) if bc.renew_owner_admission(key) => {
                    #[cfg(test)]
                    MEMO_RENEWALS_FOR_TEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    CalleeAdmission::Admitted
                }
                _ => CalleeAdmission::Cold,
            }
        }
        MemoPeek::Stale(_) => CalleeAdmission::Cold,
    }
}

/// The owner-local admission of a byte-code body at a stop: what the rule
/// answers there, the reason settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StopAdmission {
    /// The rule admits it.
    Admitted,
    /// An opcode outside the owner-local set, a captured environment, or
    /// instructions not decoded yet.
    Refused,
    /// A variable opcode the owner cannot serve owner-locally.
    VariableOp(VarOpRefusal),
}

/// At a stop (Main, or an owner under its ticket), with VIEW the
/// `ShapeView::AtStop` of the current table: BC's admission under the key in
/// force, from the memo or classified now and memoized. The thread
/// function's entry uses it; so does the warm ticket of a cold callee
/// (through `ByteCodeFunctionExt::warm_owner_admission`), so both run the
/// one rule under one key.
pub(crate) fn admission_at_stop(bc: &ByteCodeFunction, view: &ShapeView<'_>) -> StopAdmission {
    debug_assert!(matches!(view, ShapeView::AtStop { .. }));
    if bc.env().is_some() {
        return StopAdmission::Refused;
    }
    let answer = match bc.lazy_gnu_code() {
        Some(lazy) => match OwnerAdmissionKey::at(view.clock()).read(lazy.owner_admission_word()) {
            MemoPeek::Current(answer) => Some(answer),
            MemoPeek::Unknown | MemoPeek::Stale(_) => bc.warm_owner_admission(view),
        },
        None => {
            let Some(ops) = ready_bytecode_ops(bc) else {
                return StopAdmission::Refused;
            };
            return match body_verdict(ops, bc.constants().as_slice(), view) {
                BodyVerdict::Admitted | BodyVerdict::AdmittedVars(_) => StopAdmission::Admitted,
                BodyVerdict::Refused => StopAdmission::Refused,
                BodyVerdict::VariableOp(pending) => StopAdmission::VariableOp(pending.settle(view)),
            };
        }
    };
    match answer {
        Some(MemoAnswer::Admitted | MemoAnswer::AdmittedVars) => StopAdmission::Admitted,
        Some(MemoAnswer::VariableOp(refusal)) => StopAdmission::VariableOp(refusal),
        Some(MemoAnswer::Refused) | None => StopAdmission::Refused,
    }
}

/// What the admission memo in a function's `LazyGnuCode` records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemoAnswer {
    /// [`BodyVerdict::Admitted`]: independent of the shape clock.
    Admitted,
    /// [`BodyVerdict::AdmittedVars`] at the key's shape clock; the resolved
    /// slots are in the cell's `owner_var_cells`, and every one of them is
    /// its symbol's admitted projection at that clock.
    AdmittedVars,
    /// [`BodyVerdict::Refused`]: independent of the shape clock.
    Refused,
    /// A settled variable-opcode refusal. A `setq`'s is independent of the
    /// shape clock; a `varref`'s or `varbind`'s holds at the key's clock
    /// only.
    VariableOp(VarOpRefusal),
}

impl MemoAnswer {
    /// Whether the answer holds only at the shape clock it was computed at.
    #[inline(always)]
    const fn shape_dependent(self) -> bool {
        matches!(
            self,
            Self::AdmittedVars | Self::VariableOp(VarOpRefusal::Ref(_) | VarOpRefusal::Bind(_))
        )
    }

    #[inline(always)]
    const fn tag(self) -> u8 {
        match self {
            Self::Admitted => 1,
            Self::AdmittedVars => 2,
            Self::Refused => 3,
            Self::VariableOp(VarOpRefusal::Set) => 4,
            Self::VariableOp(VarOpRefusal::Ref(reason)) => MEMO_REF_TAG_BASE + reason as u8,
            Self::VariableOp(VarOpRefusal::Bind(reason)) => MEMO_BIND_TAG_BASE + reason as u8,
        }
    }

    fn from_tag(tag: u8) -> Option<Self> {
        Some(match tag {
            1 => Self::Admitted,
            2 => Self::AdmittedVars,
            3 => Self::Refused,
            4 => Self::VariableOp(VarOpRefusal::Set),
            tag if tag >= MEMO_BIND_TAG_BASE => Self::VariableOp(VarOpRefusal::Bind(
                *PlainRefusal::ALL.get(usize::from(tag - MEMO_BIND_TAG_BASE))?,
            )),
            tag => Self::VariableOp(VarOpRefusal::Ref(
                *PlainRefusal::ALL.get(usize::from(tag.checked_sub(MEMO_REF_TAG_BASE)?))?,
            )),
        })
    }
}

/// The first memo tag of a `varref` refusal: `MEMO_REF_TAG_BASE + reason`.
const MEMO_REF_TAG_BASE: u8 = 16;
/// The first memo tag of a `varbind` refusal: `MEMO_BIND_TAG_BASE + reason`.
const MEMO_BIND_TAG_BASE: u8 = MEMO_REF_TAG_BASE + PlainRefusal::COUNT as u8;
const _: () = assert!(MEMO_BIND_TAG_BASE as usize + PlainRefusal::COUNT <= u8::MAX as usize);

/// A memo word is `shape_epoch << 16 | tag << 8 | policy generation`; a
/// shape-independent answer stores clock `0`. A shape-dependent answer at a
/// clock past the word's 48 bits is never memoized (it would take 2^48 shape
/// changes; such a callee is classified again at each call's warm ticket).
const MEMO_EPOCH_SHIFT: u32 = 16;
const MEMO_EPOCH_LIMIT: u64 = 1 << (64 - MEMO_EPOCH_SHIFT);

/// The key an owner-local admission answer is valid under (PVM step 5a):
/// the admission policy generation and the World's variable-shape clock
/// (`Obarray::variable_shape_epoch`). The thread function's entry and an
/// owner's `Call` read and write the memo under this one key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OwnerAdmissionKey {
    pub(crate) policy: OwnerAdmissionGeneration,
    pub(crate) shape_epoch: u64,
}

impl OwnerAdmissionKey {
    /// The key in force: the policy generation and OBARRAY's shape clock
    /// (`Acquire`).
    #[inline(always)]
    pub(crate) fn current(obarray: &neovm_value::symbol::Obarray) -> Self {
        Self::at(obarray.variable_shape_epoch())
    }

    /// The key in force at shape clock EPOCH.
    #[inline(always)]
    pub(crate) fn at(shape_epoch: u64) -> Self {
        Self {
            policy: owner_admission_policy(),
            shape_epoch,
        }
    }

    /// The memo word recording ANSWER under this key (never `0`, which reads
    /// as "never computed"), or `None` when a shape-dependent answer's clock
    /// is past the word's bits.
    #[inline(always)]
    pub(crate) fn word(self, answer: MemoAnswer) -> Option<u64> {
        let epoch = if answer.shape_dependent() {
            if self.shape_epoch >= MEMO_EPOCH_LIMIT {
                return None;
            }
            self.shape_epoch
        } else {
            0
        };
        Some(
            (epoch << MEMO_EPOCH_SHIFT)
                | (u64::from(answer.tag()) << 8)
                | u64::from(self.policy.get()),
        )
    }

    /// What WORD says under this key.
    fn read(self, word: u64) -> MemoPeek {
        if word & 0xff != u64::from(self.policy.get()) {
            return MemoPeek::Unknown;
        }
        let Some(answer) = MemoAnswer::from_tag(((word >> 8) & 0xff) as u8) else {
            return MemoPeek::Unknown;
        };
        if answer.shape_dependent() && Some(word) != self.word(answer) {
            MemoPeek::Stale(answer)
        } else {
            MemoPeek::Current(answer)
        }
    }
}

/// A memo word read under a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MemoPeek {
    /// Never computed, or computed under another policy generation.
    Unknown,
    /// The answer for this key.
    Current(MemoAnswer),
    /// A shape-dependent answer computed at another shape clock.
    Stale(MemoAnswer),
}

/// What the memo in BC's `LazyGnuCode` says under KEY (`None`: unknown, or
/// a shape-dependent answer of another clock), for tests.
#[cfg(test)]
pub(crate) fn memo_answer_for_test(
    bc: &ByteCodeFunction,
    key: OwnerAdmissionKey,
) -> Option<MemoAnswer> {
    let lazy = bc.lazy_gnu_code().as_ref()?;
    match key.read(lazy.owner_admission_word()) {
        MemoPeek::Current(answer) => Some(answer),
        MemoPeek::Unknown | MemoPeek::Stale(_) => None,
    }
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
