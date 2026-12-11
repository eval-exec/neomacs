//! The serial VM's owner mode (PARALLEL-DEFAULT phase 4 slice 2 item 3,
//! INTERPRETER-r0 §1/§3, step (1)).
//!
//! One byte-code interpreter runs Main, the Baton workers and a parallel
//! owner between its tickets. The mode is a const generic beside `VERIFIED`
//! on `Vm::run_interpreter_driver`, so Main's dispatch loop is the same
//! instructions; the owner monomorph adds three things, all through the
//! [`OwnerVmPort`] the owner thread installs on its `Vm`:
//!
//! 1. **Poll edges.** Every backward branch and every `Call` loads the two
//!    words of [`OwnerPollWords`] (the owner's own registry poll word, the
//!    one `Mutator::poll`'s fast path reads, and the owner's signal hint)
//!    and the Context's attention word. Inadmissible
//!    means the slow path: the cursor is written back to `bc_buf` and the
//!    frame record (INTERPRETER-r0 §2: the frame is readable at the poll
//!    because the poll site writes it back), the owner's roots are
//!    enumerated from the Context, and the owner parks in `Mutator::poll` or
//!    takes a ticket to deliver the interrupt.
//! 2. **The ticket bracket.** The driver already publishes its cursor before
//!    every operation that may allocate, collect or run Lisp (`vm_try!`,
//!    the non-iterative call, nonlocal flow) and rejoins after. In owner
//!    mode the bracket around that pair takes a ticket before the operation
//!    and gives it back after: the World arm is the serial path itself, run
//!    attached, with nothing to reconcile because it operated on the same
//!    `bc_buf`. A fixnum fast path never publishes, so it never pays.
//! 3. **Call admission.** A byte-code callee the owner may run (the lazy
//!    admission cell already warm, every opcode in the owner-local set) is
//!    installed as an iterative frame, as Main does; a subr with a catalog
//!    arm (`PrimitiveArm`, items 2 and 2b) runs with the cursor published
//!    and no ticket; everything else is the serial call under a ticket.
//!
//! What runs without a ticket in owner mode touches, outside the frame: the
//! poll word and the hint (atomic loads by design), the attention word, a
//! `Call` designator's function cell and the function epoch (World reads
//! resting on the standing stop until 1b), `debug-on-next-call` through the
//! port's snapshot taken under the last ticket (never the World's forwarded
//! Boolean), the callee's admission cell
//! (peeked; written only to renew an "admitted reads" answer at the current
//! shape clock, `ByteCodeFunctionExt::renew_owner_admission`), an admitted
//! plain special's canonical word, its resolved slot and the World's
//! variable-shape clock (PVM step 5a, `plain_reads`: atomic loads resting on
//! the same stop), the Context's own `bc_buf`, `bc_frames`,
//! specpdl, backtrace and `symbol_bytecode_call_cache` (owner-private), and
//! the arguments of an admitted subr (immediates, or a header word / cons
//! field of a rooted object). The audit per arm is in the step (1) READY.

use super::chunk::ByteCodeFunction;
use crate::emacs_core::eval::Context;
use crate::emacs_core::eval::parallel_entry::driver_core::{
    EscapeAttribution, PlainRefusal, VarOpRefusal,
};
use crate::emacs_core::eval::parallel_exec::fixnum_kernel::PrimitiveArm;
use crate::emacs_core::eval::parallel_exec::owner_ports::CalleeAdmission;
use crate::emacs_core::eval::parallel_exec::plain_reads::PendingVarOpRefusal;
use neovm_value::error::Flow;
use neovm_value::intern::SymId;
use neovm_value::tagged::gc::{HeapIdentity, MutatorEntry};
use neovm_value::value::Value;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The two words an owner's dispatch loop loads at every poll edge. Both
/// are owner-private lines written only by another thread's slow path (the
/// keeper raising a stop, a `thread-signal`), so the loads cost one cache
/// hit each between events.
#[derive(Clone, Copy, Debug)]
pub(crate) struct OwnerPollWords {
    stop: *const u64,
    hint: *const AtomicBool,
    heap_identity: HeapIdentity,
    thread_id: u64,
}

impl OwnerPollWords {
    /// # Safety
    /// `stop` is this owner's registry poll word (`Mutator::poll_word_ptr`)
    /// and `hint` is the owner's `SignalHint` pending flag; the installing
    /// port keeps both alive (it owns the registry entry and the section)
    /// for as long as the `Vm` holding these words runs. The borrows are
    /// erased here because the words outlive the port's `RefCell` borrow
    /// that produced them.
    pub(crate) unsafe fn new(
        stop: *const u64,
        hint: *const AtomicBool,
        heap_identity: HeapIdentity,
        thread_id: u64,
    ) -> Self {
        Self {
            stop,
            hint,
            heap_identity,
            thread_id,
        }
    }

    #[inline(always)]
    pub(crate) fn heap_identity(&self) -> HeapIdentity {
        self.heap_identity
    }

    #[inline(always)]
    pub(crate) fn thread_id(&self) -> u64 {
        self.thread_id
    }

    /// `Acquire` check of the owner's `SignalHint` pending flag, used by
    /// turn-free final `mutex-unlock` so a pending `thread-signal` escapes to
    /// the serial path to run GNU's `post_acquire_global_lock`.
    #[inline(always)]
    pub(crate) fn signal_hint_pending(&self) -> bool {
        // SAFETY: `self.hint` is live for the run (see `new`).
        unsafe { (*self.hint).load(Ordering::Acquire) }
    }

    /// The fast path: a stop is requested or a signal is pending. The stop
    /// test is `Mutator::poll`'s own fast path (the same word, the same
    /// bit, `Acquire`), so the inline poll takes the slow path exactly when
    /// `Mutator::poll` would act.
    #[inline(always)]
    pub(crate) fn pending(&self) -> bool {
        // SAFETY: the word is live for the run (see `new`), 8-aligned inside
        // the entry, and written only atomically; `AtomicU64::from_ptr` is
        // the reader `Mutator::poll_word_ptr` documents for Rust callers.
        let stop = unsafe { AtomicU64::from_ptr(self.stop.cast_mut()) }.load(Ordering::Acquire);
        if stop
            & (MutatorEntry::POLL_STOP_REQUESTED
                | MutatorEntry::POLL_QUIT_PENDING
                | MutatorEntry::POLL_EPOCH_ADVANCE)
            != 0
        {
            return true;
        }
        // SAFETY: as above.
        unsafe { (*self.hint).load(Ordering::Relaxed) }
    }
}

/// Why an owner's `Op::Call(n)` ran as the serial call under a ticket
/// instead of as an owner-local frame or an admitted subr arm. Every variant
/// is decided read-only, before any mutation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CallEscape {
    /// Subr without an owner arm, interpreted closure, alias, autoload,
    /// macro, non-function, unbound symbol, or symbol with position.
    NotByteCode,
    /// Unmaterialized pdump stub (`bytecode_data_if_materialized` is `None`).
    NotMaterialized,
    /// A lazy GNU decode/proof/admission `OnceLock` is not yet initialized.
    ColdAdmission,
    /// The iterative-frame predicate or the owner-local admission refuses
    /// (`env`, `&rest`, dynamic params, `max_stack > ITERATIVE_FRAME_LIMIT`,
    /// unsealed/unverified, an opcode outside the owner-local set).
    Ineligible,
    /// The owner-local admission refuses a variable opcode (PVM step 5a): a
    /// `varset`, `varbind` or `unbind`, or a `varref` of a variable the
    /// shape table refuses. The callee runs whole under ONE ticket, which
    /// settles the reason and counts it (`:var-body-refusals`).
    VariableOp(PendingVarOpRefusal),
    /// `nargs` outside `required..=nonrest`: serial signals with exact backtrace.
    WrongNargs,
    /// The call would pass `max-lisp-eval-depth`: the serial call raises
    /// GNU's floor and signals.
    Depth,
    /// `internal--compiler-function-overrides` is active (symbol callees).
    CompilerOverrides,
    /// An admitted primitive ran owner-locally and signaled (phase 4 slice 2
    /// item 2): the serial `funcall` re-runs it under the ticket so the
    /// signal takes GNU's path (`signal_or_quit`, the debugger). Every
    /// admitted arm is pure or a single-object read, so the re-run is
    /// unobservable.
    PrimitiveSignaled,
}

/// Why the owner poll took its slow path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnerPollCause {
    /// A poll word, the hint or the Context's attention word was set.
    Pending,
    /// The driver's periodic lifecycle sample saw `Lifecycle::Closing`, which
    /// raises no word: the slow path delivers it.
    Closing,
}

/// The owner side of the serial VM's owner mode (INTERPRETER-r0 §1 items 1,
/// 3, 4, 5, 6; the protocol the deleted VmExec first carried), on the serial
/// VM's hooks. `OwnerLocalSection` implements it.
pub(crate) trait OwnerVmPort {
    /// The words the dispatch loop polls (captured once per driver entry).
    fn poll_words(&self) -> OwnerPollWords;

    /// The poll's slow path, at an instruction boundary with the cursor and
    /// the frame record written back: park for the requested stop with the
    /// Context's roots published, then deliver a pending interrupt under a
    /// ticket (always, when CAUSE is the lifecycle sample's Closing). `Err`
    /// is the delivered signal; the owner then stays attached and the run
    /// ends through the driver's nonlocal flow.
    fn stop_or_interrupt(&mut self, ctx: &mut Context, cause: OwnerPollCause) -> Result<(), Flow>;

    /// Take a ticket with the Context's roots published plus CARRIED: the
    /// values the driver holds outside the published operand prefix across
    /// the request (a popped return value, an in-flight `Flow`'s data, a
    /// prepared callee). The owner is collected against the request's roots
    /// until the grant. The VM fills it through `EscapeRoots`
    /// (`Vm::owner_ticket_begin`). The next operation runs attached.
    fn ticket_begin(
        &mut self,
        ctx: &mut Context,
        carried: &[Value],
        attribution: EscapeAttribution,
    );

    /// Refine the active escape's attribution while attached under the ticket
    /// (used by `Op::Call` after acquiring the ticket so callee symbol
    /// resolution reads the World only while attached).
    fn set_active_escape_attribution(&mut self, attribution: EscapeAttribution);

    /// Give the ticket back and detach again, carrying CARRIED: the values
    /// the ticket's work returned into Rust locals, which the returned ticket
    /// publishes as part of the owner's roots (`CarriedRoots::Roots`). The VM
    /// fills it through `EscapeRoots` (`Vm::owner_ticket_end`). `Err` is a
    /// detach refusal, which ends the run as a signal.
    fn ticket_end(&mut self, ctx: &mut Context, carried: &[Value]) -> Result<(), Flow>;

    /// `debug-on-next-call` as of the owner's last ticket: an owner-private
    /// snapshot, never a detached read of the World's
    /// forwarded Boolean.
    fn debug_on_next_call(&self) -> bool;

    /// The owner-local arm of the subr named `sym`, if the catalog admits one
    /// (items 2 and 2b).
    fn primitive_arm(&mut self, sym: SymId) -> Option<PrimitiveArm>;

    /// Whether the runtime is closing (`Control::lifecycle`), sampled by the
    /// fast path once per 1024 polls because closing raises no hint.
    fn lifecycle_closing(&mut self) -> bool;

    /// Whether a byte-code callee whose iterative admission is already known
    /// may run owner-locally (`owner_ports::peek_callee_admission`: the rule
    /// through the memo, read against this owner's published shape table):
    /// `Cold` when its memo for the key in force is not written yet.
    fn admits_callee(&mut self, ctx: &Context, code: &ByteCodeFunction) -> CalleeAdmission;

    /// Under a ticket: memoize the callee's owner-local admission for the
    /// key in force, so the next classification between tickets reads it.
    fn warm_callee(&mut self, ctx: &Context, code: &ByteCodeFunction);

    /// A new cons `(CAR . CDR)` from the owner's allocation book, between
    /// tickets (ALLOCATION A1). `None`: the book missed (and asked for a
    /// reserve), so the caller takes the ticket and allocates serially.
    fn alloc_cons(&mut self, car: Value, cdr: Value) -> Option<Value>;

    /// Whether the era runs `nmjit` for this owner (INTERPRETER step (3)).
    #[cfg(feature = "jit")]
    fn has_nmjit(&self) -> bool;

    /// Run CALLEE's compiled loop on ARGS between tickets, if the era's
    /// `nmjit` has one (or compiles one now, outside `RunAccess`). `None`:
    /// nothing ran with an observable effect (no compiled loop, a deopt, an
    /// unboxed float return), so the caller interprets the call from its
    /// first instruction. `Some(Err)`: the native safepoint's publication or
    /// stop was refused. The driver has published its cursor, so the call's
    /// designator and ARGS are in CTX's roots; CALLEE (the resolved bytecode
    /// object) is not, and the runner carries it with ARGS for the whole call
    /// (`CarriedNmjitRoots`).
    #[cfg(feature = "jit")]
    fn try_nmjit(
        &mut self,
        ctx: &Context,
        callee: Value,
        args: &[Value],
    ) -> Option<Result<Value, neovm_value::tagged::gc::RendezvousError>>;

    /// PVM step 5a: SYM's value for this owner, read between tickets through
    /// this owner's published shape table
    /// (`parallel_exec::plain_reads::owner_plain_read`), for a `varref` its
    /// resolved slot did not serve; or why the `varref` takes a ticket.
    /// Counts nothing: the ticket counts the settled reason.
    fn plain_ref(&mut self, ctx: &Context, sym: SymId) -> Result<Value, PendingVarOpRefusal>;

    /// PVM step 5b: bind SYM to VALUE between tickets through this owner's
    /// published shape table and the one detached binding seam
    /// (`parallel_exec::plain_reads::OwnerPlainReads::bind`), for a
    /// `varbind` its resolved slot did not serve; or why the `varbind` takes
    /// a ticket (nothing was changed). Counts nothing: the ticket counts the
    /// settled reason.
    fn plain_bind(
        &mut self,
        ctx: &mut Context,
        sym: SymId,
        value: Value,
    ) -> Result<(), PendingVarOpRefusal>;

    /// PVM step 5a: count a variable operation that took a ticket from owner
    /// mode (a refused `varref`, `varbind` or `unbind`, and every `varset`).
    fn note_plain_refusal(&mut self, refusal: PlainRefusal);

    /// PVM step 5a: count a byte-code body that ran whole under one ticket
    /// because of a variable opcode.
    fn note_var_body_refusal(&mut self, refusal: VarOpRefusal);

    /// A `Call` took the ticket path, for this reason.
    fn note_call_escape(&mut self, escape: CallEscape);

    /// The run's dispatch and ticket counts, flushed once per driver entry.
    fn note_run(&mut self, dispatches: u64, escapes: u64);
}
