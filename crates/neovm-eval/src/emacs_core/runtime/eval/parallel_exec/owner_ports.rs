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
use super::dispatch::opcode_slot;
use super::effective::{
    EraId, OwnerSlots, OwnerSlotsMut, PlainAccess, PlainAccessError, PlainAdmission, PlainRefusal,
    ShapeGeneration,
};
use super::engine::CoreOutcome;
use super::frames::FrameArena;
use super::vm::{
    ArithOps, ArithRefusal, CallClass, CallEnv, CallEscape, CodeRefusal, EscapeCompletion,
    EscapeWhy, HandlerDelta, NumericClass, RecordDelta, SymbolCallLookup, UnwindCompletion, VmCode,
    VmEscape, VmEscapeRequest, VmPlain, VmPoll, VmProgram, VmSealed, classify_call_with_symbols,
    program_from_bytecode, ready_bytecode_ops, static_stack_effect,
};
use crate::emacs_core::bytecode::arith_kind::ArithGenericKind;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::bytecode::{ByteCodeFunction, ByteCodeFunctionExt as _, Op, Vm};
use crate::emacs_core::eval::Context;
use crate::emacs_core::eval::world::poll::{
    PollOutcome, poll_serial_request, poll_vm_back_edge, poll_vm_call,
};
use crate::emacs_core::subr::effect_schema::{ParallelArm, WorldSplit};
use neovm_value::error::{Flow, signal};
use neovm_value::forward::TlsIndex;
use neovm_value::intern::SymId;
use neovm_value::tagged::gc::{HeapIdentity, Mutator, RendezvousError};
use neovm_value::tagged::transport::SharedRoot;
use neovm_value::tagged::value::TaggedValue;
use neovm_value::value::Value;
use std::cell::RefCell;
use std::rc::Rc;

/// What the ports need from the owner's ticket protocol. One implementation:
/// `parallel_entry::owner_local::OwnerLocalSection`.
pub(crate) trait OwnerSerial {
    /// The era heap the arena's roots are published into.
    fn heap(&self) -> HeapIdentity;

    /// Lend the owner's `Mutator` in `Mode::Running` for one poll. `Err` when
    /// the owner is not between tickets (a contract fault: the ports only run
    /// in that state).
    fn with_running_mutator<R>(
        &mut self,
        f: impl FnOnce(&mut Mutator<'_>) -> R,
    ) -> Result<R, RendezvousError>;

    /// Take a serial ticket, run `f` on the attached `Context`, give the
    /// ticket back. `roots` is the arena's scan, published for the stop that
    /// lends the ticket. The [`CallEnv`] is read under the ticket as it ends.
    /// `Err` is the typed refusal of the protocol, already a Lisp `Flow`; the
    /// section is attached and holds its ticket afterwards (the owner-local
    /// run must end).
    fn serial<R>(
        &mut self,
        ctx: &mut Context,
        roots: &[SharedRoot],
        f: impl FnOnce(&mut Context) -> R,
    ) -> Result<(R, CallEnv), Flow>;

    /// Whether an interrupt may be pending for this owner: loads only, no
    /// World access (the owner is between tickets).
    fn interrupt_pending(&mut self, ctx: &Context) -> bool;

    /// Deliver the pending interrupt under a ticket (`maybe_quit`, the
    /// thread signal, the closing runtime). `Err(flow)` is the delivered
    /// signal; `Ok` carries the [`CallEnv`] read as the ticket ends.
    fn deliver_interrupt(
        &mut self,
        ctx: &mut Context,
        roots: &[SharedRoot],
    ) -> Result<CallEnv, Flow>;
}

/// The arena's published scan for one stop.
fn arena_roots(arena: &FrameArena, heap: HeapIdentity) -> Result<Vec<SharedRoot>, RendezvousError> {
    let mut out = Vec::new();
    arena.publish_scan_in(heap, &mut out)?;
    Ok(out)
}

/// Every opcode of `bc` runs owner-locally in this cut: Scalar, numeric
/// arithmetic, `Return`, or `Call(n)` (classified at run time), and the
/// function captures no environment. Everything else keeps today's ticket
/// path. The callee of an admitted `Call` is scanned the same way by
/// [`OwnerCode::classify_call`].
pub(crate) fn admits_owner_local(bc: &ByteCodeFunction) -> bool {
    if bc.env().is_some() {
        return false;
    }
    let Some(ops) = ready_bytecode_ops(bc) else {
        return false;
    };
    ops.iter().all(|op| match opcode_slot(op).arm {
        ParallelArm::Scalar => true,
        ParallelArm::World(WorldSplit::Arith(_)) => true,
        ParallelArm::World(WorldSplit::Return(_)) => true,
        ParallelArm::World(WorldSplit::Escape) => matches!(op, Op::Call(_)),
        ParallelArm::Sealed(_) | ParallelArm::World(WorldSplit::PlainVar(_)) => false,
    })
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
        let mut roots = || arena_roots(arena, heap);
        section.with_running_mutator(|mutator| poll(mutator, &mut roots))?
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
    fn serial<R>(
        &mut self,
        ctx: &mut Context,
        arena: &FrameArena,
        f: impl FnOnce(&mut Context) -> R,
    ) -> Result<R, Flow> {
        let mut section = self.section.borrow_mut();
        let roots = Self::roots_or_flow(&*section, arena)?;
        let (result, env) = section.serial(ctx, &roots, f)?;
        self.pending_env = Some(env);
        Ok(result)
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
                    return EscapeCompletion::Flow(signal(
                        "error",
                        vec![Value::string("Invalid byte-code")],
                    ));
                };
                let designator = segment[start];
                let args: Vec<Value> = segment[start + 1..].to_vec();
                let cold = request.call_escape == Some(CallEscape::ColdAdmission);
                match self.serial(ctx, arena, |ev| {
                    if cold && warm_cold_callee(ev, designator, *n) {
                        return CallOutcome::Retry;
                    }
                    CallOutcome::Done(
                        ev.with_lisp_eval_depth_offset(depth, |ev| ev.apply(designator, args)),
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
                    return EscapeCompletion::Flow(signal(
                        "error",
                        vec![Value::string("Invalid byte-code")],
                    ));
                };
                let args: Vec<Value> = segment[start..].to_vec();
                let consumed = static_stack_effect(op).consumed;
                match self.serial(ctx, arena, |ev| {
                    ev.with_lisp_eval_depth_offset(depth, |ev| arith_builtin(ev, kind, &args))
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
        match section.deliver_interrupt(ctx, &roots) {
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

/// No sealed cons opcode is admitted in this cut.
pub(crate) struct OwnerSealed;

impl VmSealed for OwnerSealed {
    fn read_cons_field(&mut self, _: &mut Context, _: &'static str, _: &[Value]) -> CoreOutcome {
        CoreOutcome::MissingCore
    }
    fn write_cons_field(&mut self, _: &mut Context, _: &'static str, _: &[Value]) -> CoreOutcome {
        CoreOutcome::MissingCore
    }
    fn allocate_cons(&mut self, _: &mut Context, _: &'static str, _: &[Value]) -> CoreOutcome {
        CoreOutcome::MissingCore
    }
}

/// The function-cell read the classifier makes between tickets.
pub(crate) trait FunctionCellRead {
    fn function_cell(&self, sym: SymId) -> Option<Value>;
}

/// Programs and call classification for the owner (the production
/// `EntryCode`): a frame's code is its materialized bytecode; `Call(n)` is
/// classified by the production classifier and, when owner-local, the
/// callee is scanned by [`admits_owner_local`] so a callee outside the cut
/// escapes to the serial `funcall` instead of pushing a frame.
pub(crate) struct OwnerCode<F> {
    cells: F,
}

impl<F: FunctionCellRead> OwnerCode<F> {
    pub(crate) fn new(cells: F) -> Self {
        Self { cells }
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
                CallClass::Escape(CallEscape::Ineligible)
            }
            class => class,
        }
    }
}
