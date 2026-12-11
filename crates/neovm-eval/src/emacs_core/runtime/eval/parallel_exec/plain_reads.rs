//! PVM steps 5a and 5b: a parallel owner's ticket-free reads, `let`s and
//! unbinds of plain special variables.
//!
//! # GNU contract
//!
//! GNU Emacs 31.1 gives every Lisp thread its own `specpdl`; a thread switch
//! unwinds the outgoing thread's variable bindings and rewinds the incoming
//! one's (`rebind_for_thread_switch` / `unbind_for_thread_switch`,
//! `src/thread.c:87-99`, run by `post_acquire_global_lock`,
//! `src/thread.c:104-127`). Both call `specpdl_unrewind` (`src/eval.c:4134`)
//! with `vars_only`, which exchanges every variable binding the thread made:
//! a `SPECPDL_LET` of a plain variable (the symbol's own cell), and through
//! its fall-through and the next two arms a `SPECPDL_LET_DEFAULT` (the default
//! value of a buffer-local or per-buffer variable the `let` bound globally)
//! and a `SPECPDL_LET_LOCAL` (a buffer-local value bound in its buffer).
//! `specbind` (`src/eval.c:3656-3708`) picks the kind: `SPECPDL_LET` for a
//! `SYMBOL_PLAINVAL` variable (`:3664-3671`), and for a `SYMBOL_LOCALIZED` or
//! `SYMBOL_FORWARDED` one `SPECPDL_LET_LOCAL`, `SPECPDL_LET_DEFAULT` or
//! `SPECPDL_LET` by where the binding lands (`:3672-3708`). So a thread never
//! sees another thread's `let` of any variable; what threads share is every
//! value no other thread's `let` has swapped in: the global value, the
//! default and buffer-local values, a C variable's value. While a thread
//! runs, `Bvarref` (`src/bytecode.c:625-645`: the cell's value, or
//! `Fsymbol_value` when it is not `SYMBOL_PLAINVAL` or is unbound) reads the
//! thread's innermost binding, and with none the shared value.
//!
//! # What an owner reads without a ticket
//!
//! Exactly one shape (deny by default): a variable whose symbol
//!
//! 1. has the trapped-write flag `SymbolTrappedWrite::Untrapped` (not a
//!    constant, `NoWrite`; not watched, `Trapped`);
//! 2. has a value cell `ValueCell::Forwarded` to the World's thread
//!    projection descriptor of its own (not the shared VOID descriptor);
//! 3. whose projection's logical arm is `CanonicalArm::Plain` (GNU
//!    `SYMBOL_PLAINVAL`), and which is neither host-projected nor `quit-flag`
//!    ([`ThreadProjectionDescriptor::owner_read_shape`]).
//!
//! Its value for the owner is the owner's own innermost binding (the owner
//! slab's default channel at the projection's `TlsIndex`), else the
//! projection's canonical plain word. A void result is refused
//! ([`PlainRefusal::Void`]) so the serial path signals `void-variable` with
//! GNU's data. Every other shape is refused, each with its own
//! [`PlainRefusal`].
//!
//! # Publication and the shape clock
//!
//! The admitted variables are a [`PlainAdmissionTable`] built at a stop from
//! the World's obarray: by Main when it spawns a parallel owner (the era's
//! opening spawn included), and by an owner under a ticket when the table it
//! found was behind the World's variable-shape clock. The table lists the
//! admitted variables only; a variable it does not list is refused, and the
//! ticket that refusal takes names why ([`ShapeView::AtStop`] runs the
//! classifier). A detached owner never classifies a symbol; it only reads a
//! published table.
//!
//! The table records the clock (`Obarray::variable_shape_epoch`) it was built
//! at. Every change that can move a variable out of the admitted shape (a
//! projection's arm changing, the projection retiring to an alias, the
//! trapped-write flag flipping, a symbol becoming constant, a projection
//! leaving or materializing off VOID) is a World write made while no owner
//! runs, and moves the clock.
//!
//! # Body admission and the resolved slots
//!
//! A byte-code body runs owner-locally only when every variable opcode in it
//! is a `varref` of a variable the table admits (`owner_ports::body_verdict`,
//! the one rule for a thread function's entry and for a callee). The answer
//! is memoized in the function's shared `LazyGnuCode` under the key (owner
//! admission policy generation, shape clock), with each `varref` constant
//! resolved to its projection ([`OwnerVarCell`], per constant index). An
//! owner's `varref` then costs one clock compare against the memo word, the
//! constant's symbol compared with the resolved one, the slab check and the
//! canonical load ([`owner_read_resolved`]): no table lookup and no counter.
//! Anything else (a clock that moved since the body was admitted, an eager
//! function with no memo, a `make-closure` instance whose constant differs
//! from the resolving one) takes the table read ([`OwnerPlainReads::read`]),
//! and a refusal there takes a per-op ticket: the fail-safe.
//!
//! A shape change made while an admitted frame runs (Main's
//! `make-local-variable` or `add-variable-watcher` of a variable the frame
//! uses, at a stop) is caught at the frame's next variable opcode, which
//! takes the ticket; the owner then keeps that ticket for the rest of the
//! invocation (`Vm::owner_hold_ticket_for_invocation`), so the frame's
//! remaining variable opcodes run on the serial path under it, not one
//! ticket each (r2 LOW-4). The next call of the function is classified
//! again.
//!
//! # Owner-local `let` and unbind (PVM step 5b)
//!
//! A `varbind` of a variable the table admits for a `let` (admitted, and not
//! one whose binding the Context republishes to a host mirror) is admitted
//! in a body like a `varref`, its constant resolved to the same slot. The
//! owner's `let` is then pushed on its own slab and specpdl through the one
//! seam, `owner_bindings::DetachedOwnerBindings` ([`owner_bind_resolved`],
//! else [`OwnerPlainReads::bind`]), which records the shape clock on the
//! binding. An `unbind` is admitted with them: among the owner-local
//! opcodes only `varbind` pushes a specpdl entry, so it pops only such
//! bindings, and it runs owner-locally when every entry it pops is one made
//! at the clock in force (`Context::owner_plain_unbind`), all or nothing.
//! The slab writes skip the SATB pre-image note, which a detached owner
//! cannot make and no concurrent mark needs during an era
//! (`OwnerSlab::replace_default_slot_unnoted`). A non-local exit (`throw`,
//! `signal`, a `condition-case` in the owner) unwinds under the ticket its
//! flow takes, through the serial unbind.
//!
//! A `setq` is never owner-local yet: a body with a `varset` runs whole under
//! one ticket per call (one of the owner's own binding waits for step 5c,
//! and one of the canonical value keeps its ticket until step 10,
//! [`PlainRefusal::GlobalWrite`]). The owner-mode arms of all four opcodes
//! stay as fail-safes for a shape that moved mid-body and count a typed
//! refusal.

use crate::emacs_core::bytecode::ByteCodeFunction;
use crate::emacs_core::eval::owner_bindings::OwnerSlab;
pub(crate) use crate::emacs_core::eval::parallel_entry::driver_core::PlainRefusal;
use crate::emacs_core::eval::parallel_entry::driver_core::VarOpRefusal;
use neovm_value::forward::{OwnerPlainCell, OwnerReadShape};
use neovm_value::intern::SymId;
use neovm_value::symbol::{LispSymbol, Obarray, SymbolTrappedWrite, ValueCell};
use neovm_value::tagged::bytecode::chunk::OwnerVarCell;
use neovm_value::value::Value;
use rustc_hash::FxHashMap;
use std::sync::{Arc, Mutex};

/// The owner-read table of a World's variables at one value of its
/// variable-shape clock: the ADMITTED variables only, each with its
/// projection. Immutable once built; built only at a stop
/// ([`PlainAdmissionSlot::current_at_stop`]).
#[derive(Debug)]
pub(crate) struct PlainAdmissionTable {
    epoch: u64,
    admitted: FxHashMap<SymId, AdmittedVar>,
}

/// An admitted variable as the table keeps it: its projection, and whether
/// an owner also binds it owner-locally (PVM step 5b).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AdmittedVar {
    cell: OwnerPlainCell,
    bind: BindShape,
}

/// Whether an owner's `let` of an admitted variable runs owner-locally.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BindShape {
    /// GNU `specbind`'s untrapped `SPECPDL_LET` store: owner-local.
    Bindable,
    /// The Context republishes a binding of it to a host mirror
    /// (`Context::runtime_binding_has_projection`: a display-affecting
    /// variable, a GC setting, a keyboard map, a core mirror), which reads
    /// World state: the `let` keeps the serial path, refused as
    /// [`PlainRefusal::HostProjected`]. Fixed per symbol: the mirrored set
    /// is a list of names resolved at the Context's construction.
    Mirrored,
}

static_assertions::assert_impl_all!(PlainAdmissionTable: Send, Sync);

impl PlainAdmissionTable {
    /// Collect every admitted variable of OBARRAY. Runs at a stop: Main
    /// holding the World, or an owner under its ticket. It still visits every
    /// symbol (the obarray keeps no list of projected variables), but keeps
    /// only the admitted ones. MIRRORS is the Context's mirrored-binding mask
    /// (`Context::runtime_projection_mask`, one bit per symbol id).
    fn build(obarray: &Obarray, mirrors: &[u64]) -> Self {
        let epoch = obarray.variable_shape_epoch();
        let admitted = obarray
            .iter_symbols()
            .filter_map(|(id, symbol)| match classify(id, symbol) {
                Some(PlainShape::Admitted(cell)) => Some((
                    id,
                    AdmittedVar {
                        cell,
                        bind: bind_shape(id, mirrors),
                    },
                )),
                Some(PlainShape::Refused(_)) | None => None,
            })
            .collect();
        Self { epoch, admitted }
    }

    /// The variable-shape clock this table was built at.
    #[inline(always)]
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    /// SYM's projection when this table admits it.
    #[inline]
    pub(crate) fn admitted(&self, sym: SymId) -> Option<OwnerPlainCell> {
        self.admitted.get(&sym).map(|var| var.cell)
    }

    /// SYM's projection when this table admits a `let` of it: `None` when it
    /// does not list SYM, `Err` when it lists it but refuses the `let`.
    #[inline]
    fn bindable(&self, sym: SymId) -> Option<Result<OwnerPlainCell, PlainRefusal>> {
        self.admitted.get(&sym).map(|var| match var.bind {
            BindShape::Bindable => Ok(var.cell),
            BindShape::Mirrored => Err(PlainRefusal::HostProjected),
        })
    }

    /// [`Self::build`] with a mirrored-binding mask of the test's choosing.
    #[cfg(test)]
    pub(crate) fn build_for_test(obarray: &Obarray, mirrors: &[u64]) -> Self {
        Self::build(obarray, mirrors)
    }

    /// How many variables this table admits, for tests.
    #[cfg(test)]
    pub(crate) fn admitted_len_for_test(&self) -> usize {
        self.admitted.len()
    }
}

/// One variable's shape, as the classifier finds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlainShape {
    /// The one shape an owner reads without a ticket (module documentation).
    Admitted(OwnerPlainCell),
    /// Every other valued shape, with why.
    Refused(PlainRefusal),
}

/// Test-only mutation control: classify every variable as
/// [`PlainRefusal::Unadmitted`]. A process-wide static, not thread-local:
/// nextest runs each test in its own process, and the classifier runs on
/// whichever thread publishes.
#[cfg(test)]
static FORCE_UNADMITTED_FOR_TEST: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Make the classifier refuse every variable (`true`) or classify normally.
/// A table published before the call is not rebuilt until the shape clock
/// moves; the caller moves it.
#[cfg(test)]
pub(crate) fn force_unadmitted_for_test(force: bool) {
    FORCE_UNADMITTED_FOR_TEST.store(force, std::sync::atomic::Ordering::SeqCst);
}

/// Whether a `let` of the admitted variable ID runs owner-locally, by the
/// Context's mirrored-binding mask MIRRORS.
#[inline]
fn bind_shape(id: SymId, mirrors: &[u64]) -> BindShape {
    let raw = id.to_raw() as usize;
    let mirrored = mirrors
        .get(raw / 64)
        .is_some_and(|word| word & (1 << (raw % 64)) != 0);
    if mirrored {
        BindShape::Mirrored
    } else {
        BindShape::Bindable
    }
}

/// The shape of SYMBOL's variable, `None` for a void one. The single
/// classifier: deny by default, each refusal typed. Runs only at a stop.
fn classify(id: SymId, symbol: &LispSymbol) -> Option<PlainShape> {
    #[cfg(test)]
    if FORCE_UNADMITTED_FOR_TEST.load(std::sync::atomic::Ordering::SeqCst) {
        return Some(PlainShape::Refused(PlainRefusal::Unadmitted));
    }
    let refused = |reason| Some(PlainShape::Refused(reason));
    match symbol.trapped_write() {
        SymbolTrappedWrite::Untrapped => {}
        SymbolTrappedWrite::NoWrite => return refused(PlainRefusal::Constant),
        SymbolTrappedWrite::Trapped => return refused(PlainRefusal::Watched),
    }
    match symbol.value_cell() {
        ValueCell::Alias(_) => refused(PlainRefusal::Alias),
        ValueCell::Localized(_) => refused(PlainRefusal::BufferLocal),
        ValueCell::Plain(value) => {
            if neovm_edit::buffer::buffer::DedicatedBufferLocal::from_sym_id(id).is_some() {
                refused(PlainRefusal::BufferLocal)
            } else if value.is_unbound() {
                None
            } else {
                refused(PlainRefusal::Unadmitted)
            }
        }
        ValueCell::Forwarded(fwd) => {
            let Some(projection) = fwd.thread_projection() else {
                return refused(PlainRefusal::Forwarded);
            };
            match projection.owner_read_shape() {
                OwnerReadShape::Void => None,
                OwnerReadShape::HostProjected => refused(PlainRefusal::HostProjected),
                OwnerReadShape::QuitFlag | OwnerReadShape::Forwarded => {
                    refused(PlainRefusal::Forwarded)
                }
                OwnerReadShape::Localized => refused(PlainRefusal::BufferLocal),
                OwnerReadShape::Plain(cell) => Some(PlainShape::Admitted(cell)),
            }
        }
    }
}

/// The variable opcodes the shape table answers for: a read and a `let`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VarAccess {
    /// `varref`.
    Ref,
    /// `varbind` (PVM step 5b).
    Bind,
}

impl VarAccess {
    /// The settled refusal of this access for REASON.
    #[inline]
    pub(crate) const fn refused(self, reason: PlainRefusal) -> VarOpRefusal {
        match self {
            Self::Ref => VarOpRefusal::Ref(reason),
            Self::Bind => VarOpRefusal::Bind(reason),
        }
    }
}

/// A variable-opcode refusal as the rule found it. A detached owner reads
/// only the published table, which lists admitted variables: a `varref` or
/// `varbind` of a variable it does not list is [`Self::Unlisted`], and the
/// ticket that refusal takes runs the classifier to name why
/// ([`Self::settle`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PendingVarOpRefusal {
    /// The reason is known.
    Settled(VarOpRefusal),
    /// A `varref` or `varbind` (OP) of SYM, which the published table does
    /// not list.
    Unlisted { sym: SymId, op: VarAccess },
}

impl PendingVarOpRefusal {
    /// The reason, at a stop. An unlisted variable is classified; one the
    /// current table admits was refused only because the owner's table was
    /// behind the clock.
    pub(crate) fn settle(self, view: &ShapeView<'_>) -> VarOpRefusal {
        match self {
            Self::Settled(refusal) => refusal,
            Self::Unlisted { sym, op } => match view.access(sym, op) {
                Ok(_) => op.refused(PlainRefusal::StaleGeneration),
                Err(Self::Settled(refusal)) => refusal,
                // `AtStop` always settles; a detached view keeps the reason
                // pending, and the stale table is the only thing known.
                Err(Self::Unlisted { .. }) => op.refused(PlainRefusal::StaleGeneration),
            },
        }
    }
}

/// How the admission rule and the reads see the World's variable shapes.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ShapeView<'a> {
    /// A detached owner: the World's shape clock now, and the published
    /// table when it was built at that clock (`None`: the owner's table is
    /// behind it). It never classifies a symbol.
    Detached {
        clock: u64,
        table: Option<&'a PlainAdmissionTable>,
    },
    /// At a stop (Main, or an owner under its ticket): the current table
    /// (built at the World's clock, [`PlainAdmissionSlot::current_at_stop`])
    /// and the classifier for a variable it does not list.
    AtStop {
        table: &'a PlainAdmissionTable,
        obarray: &'a Obarray,
    },
}

impl ShapeView<'_> {
    /// The shape clock this view answers for.
    #[inline]
    pub(crate) fn clock(&self) -> u64 {
        match self {
            Self::Detached { clock, .. } => *clock,
            Self::AtStop { table, .. } => table.epoch(),
        }
    }

    /// SYM's projection when the table this view reads admits it.
    #[inline]
    pub(crate) fn admitted(&self, sym: SymId) -> Option<OwnerPlainCell> {
        match self {
            Self::Detached { table, .. } => table.and_then(|table| table.admitted(sym)),
            Self::AtStop { table, .. } => table.admitted(sym),
        }
    }

    /// Whether an owner reads SYM without a ticket at this view's clock, and
    /// through which projection; else why not.
    #[inline]
    pub(crate) fn varref(&self, sym: SymId) -> Result<OwnerPlainCell, PendingVarOpRefusal> {
        self.access(sym, VarAccess::Ref)
    }

    /// Whether an owner binds SYM without a ticket at this view's clock (PVM
    /// step 5b), and through which projection; else why not.
    #[inline]
    pub(crate) fn varbind(&self, sym: SymId) -> Result<OwnerPlainCell, PendingVarOpRefusal> {
        self.access(sym, VarAccess::Bind)
    }

    /// The one shape rule for OP of SYM at this view's clock.
    pub(crate) fn access(
        &self,
        sym: SymId,
        op: VarAccess,
    ) -> Result<OwnerPlainCell, PendingVarOpRefusal> {
        let refused = |reason| Err(PendingVarOpRefusal::Settled(op.refused(reason)));
        let listed = |table: &PlainAdmissionTable| match op {
            VarAccess::Ref => table.admitted(sym).map(Ok),
            VarAccess::Bind => table.bindable(sym),
        };
        match self {
            Self::Detached { table: None, .. } => refused(PlainRefusal::StaleGeneration),
            Self::Detached {
                table: Some(table), ..
            } => match listed(table) {
                Some(Ok(cell)) => Ok(cell),
                Some(Err(reason)) => refused(reason),
                None => Err(PendingVarOpRefusal::Unlisted { sym, op }),
            },
            Self::AtStop { table, obarray } => {
                match listed(table) {
                    Some(Ok(cell)) => return Ok(cell),
                    Some(Err(reason)) => return refused(reason),
                    None => {}
                }
                match obarray
                    .get_by_id(sym)
                    .and_then(|symbol| classify(sym, symbol))
                {
                    None => refused(PlainRefusal::Void),
                    Some(PlainShape::Refused(reason)) => refused(reason),
                    Some(PlainShape::Admitted(_)) => {
                        debug_assert!(
                            false,
                            "{sym:?} is admitted but missing from a table at the World's clock"
                        );
                        refused(PlainRefusal::Unadmitted)
                    }
                }
            }
        }
    }
}

/// An owner's `varref` of constant IDX (whose symbol is SYM) in BC through
/// the resolved slot its body's admission memoized: the hot path. `None`
/// sends the read to [`OwnerPlainReads::read`] (and a refusal there to a
/// ticket).
///
/// The memo word holds the answer `AdmittedVars` for the clock it was
/// computed at, and the slots were checked against the table at that clock
/// before the word was published (`Release`, after the slots' `OnceLock`).
/// Loading the clock (`Acquire`) and finding the word equal to the
/// `AdmittedVars` word for it (`Acquire`) proves each resolved slot is its
/// symbol's admitted projection at the World's clock now. The slot's symbol
/// is compared with SYM: a `make-closure` instance shares the memo with
/// constants of its own.
///
/// # Safety argument (the stop invariant)
///
/// As [`owner_plain_read`]: the clock, the canonical word and the memo word
/// are atomics; the only non-atomic fact read is the slot, published once
/// through its `OnceLock`; SLAB is this owner's own.
#[inline(always)]
pub(crate) fn owner_read_resolved(
    bc: &ByteCodeFunction,
    idx: u16,
    ctx: &crate::emacs_core::eval::Context,
) -> Option<Value> {
    use crate::emacs_core::eval::parallel_exec::owner_ports::{MemoAnswer, OwnerAdmissionKey};
    let lazy = bc.lazy_gnu_code().as_deref()?;
    let obarray: &Obarray = &ctx.obarray;
    let key = OwnerAdmissionKey::current(obarray);
    if Some(lazy.owner_admission_word()) != key.word(MemoAnswer::AdmittedVars) {
        return None;
    }
    let slot = (*lazy.owner_var_cells()?.get(usize::from(idx))?)?;
    // The constant still names the slot's symbol (a `make-closure` instance
    // shares the memo with constants of its own). One word compare: a bare
    // symbol constant is `Value::from_sym_id` of its id; any other constant
    // (a symbol with position) misses here and takes the table read.
    let constant = *bc.constants().as_slice().get(usize::from(idx))?;
    if constant.bits() != Value::from_sym_id(slot.sym()).bits() {
        return None;
    }
    #[cfg(debug_assertions)]
    debug_assert_admitted_shape_is_live(obarray, slot.sym(), slot.cell());
    let value = read_cell(slot.cell(), ctx.owner.slab_for_owner_read()).ok();
    #[cfg(test)]
    if value.is_some() {
        RESOLVED_SLOT_HITS_FOR_TEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    value
}

/// Test-only: owner `varref`s served by a resolved slot
/// ([`owner_read_resolved`]) and by the table read ([`OwnerPlainReads::read`])
/// in this process. Process-wide statics, not TLS: nextest runs each test in
/// its own process.
#[cfg(test)]
static RESOLVED_SLOT_HITS_FOR_TEST: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
#[cfg(test)]
static TABLE_READ_HITS_FOR_TEST: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Test-only: `(resolved-slot hits, table-read hits)` so far.
#[cfg(test)]
pub(crate) fn owner_read_hits_for_test() -> (u64, u64) {
    (
        RESOLVED_SLOT_HITS_FOR_TEST.load(std::sync::atomic::Ordering::Relaxed),
        TABLE_READ_HITS_FOR_TEST.load(std::sync::atomic::Ordering::Relaxed),
    )
}

/// The proof that an owner's `let` of SYM may run owner-locally (PVM step
/// 5b): SYM's projection slot, admitted and unmirrored at shape clock CLOCK.
/// Made here only, by the shape check ([`owner_bind_resolved`],
/// [`OwnerPlainReads::bind`]); spent by the one detached binding seam's
/// door, `Context::owner_detached_bind`, which records CLOCK on the binding
/// so its unbind runs owner-locally only while the shape holds. Neither
/// `Clone` nor `Copy`: a proof is spent once, at the clock it was made at.
#[derive(Debug)]
pub(crate) struct AdmittedBindTarget {
    sym: SymId,
    index: neovm_value::forward::TlsIndex,
    clock: u64,
}

impl AdmittedBindTarget {
    /// The bound variable.
    #[inline(always)]
    pub(crate) fn sym(&self) -> SymId {
        self.sym
    }

    /// Its projection's slot in the owner's slab.
    #[inline(always)]
    pub(crate) fn index(&self) -> neovm_value::forward::TlsIndex {
        self.index
    }

    /// The shape clock the check held at.
    #[inline(always)]
    pub(crate) fn clock(&self) -> u64 {
        self.clock
    }
}

/// The shape clock a detached owner's unbind runs at (PVM step 5b): the
/// World's clock when [`Context::owner_plain_unbind`] read it. Made here
/// only; spent by the seam's door `Context::owner_detached_unbind_to`, which
/// pops only bindings made at this clock. Neither `Clone` nor `Copy`.
#[derive(Debug)]
pub(crate) struct AdmittedUnbindClock {
    clock: u64,
}

impl AdmittedUnbindClock {
    /// The clock.
    #[inline(always)]
    pub(crate) fn clock(&self) -> u64 {
        self.clock
    }
}

/// An owner's `varbind` of constant IDX (whose symbol is SYM) in BC to VALUE
/// through the resolved slot its body's admission memoized: the hot path of
/// the owner-local `let` (PVM step 5b). `false`, with nothing changed, sends
/// the `let` to [`OwnerPlainReads::bind`] (and a refusal there to a ticket).
///
/// The memo word holding `AdmittedVars` at the World's clock proves each
/// resolved slot is its symbol's admitted projection at that clock, and a
/// `varbind` constant is resolved only when the table admitted its `let`
/// ([`ShapeView::varbind`]); the slot's symbol is compared with SYM as in
/// [`owner_read_resolved`].
///
/// GNU `specbind` (`src/eval.c:3664-3671`) of a `SYMBOL_PLAINVAL` variable
/// records a `SPECPDL_LET` holding the old value and stores the new one
/// (`do_specbind`, `:3618-3620`, untrapped: no watcher runs, no type rule
/// applies); each thread's binding is its own (`specpdl_unrewind` at a
/// thread switch, `:4134`, `src/thread.c:87-127`). Here it is pushed on the
/// owner's slab and specpdl through the one seam,
/// `owner_bindings::DetachedOwnerBindings`.
///
/// # Safety argument
///
/// The shape rests on the stop invariant of [`owner_plain_read`]. The writes
/// are this owner's own: its slab (written only by its owner, read by the
/// collector only at a stop this owner has not acknowledged while it runs
/// here) and its specpdl.
#[inline(always)]
pub(crate) fn owner_bind_resolved(
    bc: &ByteCodeFunction,
    idx: u16,
    sym: SymId,
    ctx: &mut crate::emacs_core::eval::Context,
    value: Value,
) -> bool {
    use crate::emacs_core::eval::parallel_exec::owner_ports::{MemoAnswer, OwnerAdmissionKey};
    let Some(lazy) = bc.lazy_gnu_code().as_deref() else {
        return false;
    };
    let clock = ctx.obarray.variable_shape_epoch();
    if Some(lazy.owner_admission_word())
        != OwnerAdmissionKey::at(clock).word(MemoAnswer::AdmittedVars)
    {
        return false;
    }
    let Some(slot) = lazy
        .owner_var_cells()
        .and_then(|slots| slots.get(usize::from(idx)).copied().flatten())
    else {
        return false;
    };
    if slot.sym() != sym {
        return false;
    }
    #[cfg(debug_assertions)]
    debug_assert_admitted_shape_is_live(&ctx.obarray, sym, slot.cell());
    let target = AdmittedBindTarget {
        sym,
        index: slot.cell().index(),
        clock,
    };
    ctx.owner_detached_bind(target, value)
}

/// The owner's value of the admitted variable CELL: its own innermost
/// binding in SLAB, else the canonical plain word. `Err` for a void value.
#[inline(always)]
fn read_cell(cell: OwnerPlainCell, slab: Option<&OwnerSlab>) -> Result<Value, PlainRefusal> {
    if let Some(slab) = slab
        && slab.has_bindings()
        && let Some(binding) = slab.default_slot(cell.index()).value()
    {
        return binding.bound().ok_or(PlainRefusal::Void);
    }
    let value = cell.plain_word();
    if value.is_unbound() {
        Err(PlainRefusal::Void)
    } else {
        Ok(value)
    }
}

/// The owner-local read of a special variable through TABLE (PVM step 5a),
/// for a `varref` the resolved slot did not serve. `Ok` is the variable's
/// value for this owner: its own innermost binding in SLAB, else the
/// canonical plain word. `Err` says why the read takes a ticket instead.
///
/// # Safety argument (the stop invariant)
///
/// Every write this read could race is a World write: a canonical value
/// store (`setq`/`set-default` of a global), every shape change (module
/// documentation), the publication of a table. A World write is made by
/// Main or by an owner under its serial ticket, and the keeper cuts a ticket
/// inside its stop, so while any of them runs no parallel owner runs (and
/// Main never runs beside owners). An owner's read therefore meets only
/// other owners' reads, and the stop's resume orders it after every write.
/// The table entry is valid while the shape clock equals the table's; the
/// clock is loaded (`Acquire`) before the entry is used, and the canonical
/// word is read with an `Acquire` load of its atomic slot, so a later step
/// that lets a canonical write run beside owners (step 10) pairs with this
/// reader unchanged. SLAB is this owner's own, never read by another thread
/// while the owner runs.
#[inline]
pub(crate) fn owner_plain_read(
    view: &ShapeView<'_>,
    obarray: &Obarray,
    slab: Option<&OwnerSlab>,
    sym: SymId,
) -> Result<Value, PendingVarOpRefusal> {
    let cell = view.varref(sym)?;
    #[cfg(debug_assertions)]
    debug_assert_admitted_shape_is_live(obarray, sym, cell);
    #[cfg(not(debug_assertions))]
    let _ = obarray;
    read_cell(cell, slab).map_err(|reason| PendingVarOpRefusal::Settled(VarOpRefusal::Ref(reason)))
}

/// Debug builds: an admitted entry at the World's clock still describes the
/// live cell. A shape change that did not move the clock fails here. The
/// reads rest on the stop invariant of [`owner_plain_read`].
#[cfg(debug_assertions)]
fn debug_assert_admitted_shape_is_live(obarray: &Obarray, sym: SymId, cell: OwnerPlainCell) {
    let symbol = obarray
        .get_by_id(sym)
        .expect("an admitted variable has a symbol cell");
    assert_eq!(
        symbol.trapped_write(),
        SymbolTrappedWrite::Untrapped,
        "admitted {sym:?} became trapped without moving the shape clock"
    );
    let live = symbol
        .forwarded_descriptor()
        .and_then(|fwd| fwd.thread_projection())
        .expect("admitted variable left its projection without moving the shape clock");
    assert_eq!(
        live.owner_read_shape(),
        OwnerReadShape::Plain(cell),
        "admitted {sym:?} changed projection or arm without moving the shape clock"
    );
}

/// At a stop: why an owner's `setq` (`Op::VarSet`) of SYM takes its ticket
/// in step 5a: the target's shape refusal, else
/// [`PlainRefusal::BindingLocalSet`] when this owner binds it, else
/// [`PlainRefusal::GlobalWrite`]. Never `Ok`: step 5a runs no write
/// owner-locally.
pub(crate) fn owner_plain_set_refusal(
    view: &ShapeView<'_>,
    slab: Option<&OwnerSlab>,
    sym: SymId,
) -> PlainRefusal {
    match view.varref(sym) {
        Ok(cell) => {
            let bound_here =
                slab.is_some_and(|slab| slab.default_slot(cell.index()).value().is_some());
            if bound_here {
                PlainRefusal::BindingLocalSet
            } else {
                PlainRefusal::GlobalWrite
            }
        }
        // A void variable's `setq` makes it a global value.
        Err(PendingVarOpRefusal::Settled(VarOpRefusal::Ref(PlainRefusal::Void))) => {
            PlainRefusal::GlobalWrite
        }
        Err(PendingVarOpRefusal::Settled(VarOpRefusal::Ref(reason))) => reason,
        Err(pending) => match pending.settle(view) {
            VarOpRefusal::Ref(reason) => reason,
            VarOpRefusal::Set | VarOpRefusal::Bind(_) => PlainRefusal::GlobalWrite,
        },
    }
}

/// Resolve the variable slots of a body whose every `varref` and `varbind`
/// VIEW admits: one slot per constant index, `Some` where a `varref` or a
/// `varbind` names it (the projection is the same for both). `Err` is the
/// first refused one.
pub(crate) fn resolve_var_slots(
    var_ops: impl Iterator<Item = (u16, SymId, VarAccess)>,
    constants_len: usize,
    view: &ShapeView<'_>,
) -> Result<Box<[Option<OwnerVarCell>]>, PendingVarOpRefusal> {
    let mut slots = vec![None; constants_len].into_boxed_slice();
    for (idx, sym, op) in var_ops {
        let cell = view.access(sym, op)?;
        if let Some(slot) = slots.get_mut(usize::from(idx)) {
            *slot = Some(OwnerVarCell::new(sym, cell));
        }
    }
    Ok(slots)
}

/// Whether every resolved slot in SLOTS is still its symbol's admitted
/// projection in VIEW; else the first slot's symbol that is not. A slot a
/// `varbind` resolved needs nothing more: whether a `let` of an admitted
/// variable is mirrored is fixed per symbol (`BindShape`).
pub(crate) fn slots_still_admitted(
    slots: &[Option<OwnerVarCell>],
    view: &ShapeView<'_>,
) -> Result<(), SymId> {
    for slot in slots.iter().flatten() {
        if view.admitted(slot.sym()) != Some(slot.cell()) {
            return Err(slot.sym());
        }
    }
    Ok(())
}

impl crate::emacs_core::eval::Context {
    /// At a stop (Main holding the World, or an owner under its ticket):
    /// publish the owner-read table for the World's current variable shape,
    /// unless the published one is current (PVM step 5a). Returns whether it
    /// built one.
    pub(crate) fn publish_plain_admission_if_stale(&self) -> bool {
        self.obarray
            .plain_admission()
            .current_at_stop(&self.obarray, self.runtime_projection_mask())
            .1
    }

    /// The ONE owner-local unbind (PVM step 5b), for the serial VM's owner
    /// `Unbind` arm between tickets: pop every specpdl entry above COUNT
    /// when ALL of them are owner-local `let`s this owner made at the World's
    /// current shape clock, else change nothing and say why the whole unbind
    /// takes a ticket (`owner_bindings::DetachedOwnerBindings::unbind_to`).
    ///
    /// GNU `unbind_to` (`src/eval.c:3940-3962`) pops each entry with
    /// `do_one_unbind`; a `SPECPDL_LET` of a variable still
    /// `SYMBOL_PLAINVAL` and untrapped restores the saved value with one
    /// store (`:3849-3858`). Its `quit-flag` bracket is the identity here: no
    /// Lisp runs between the save and the restore.
    ///
    /// A variable that left the admitted shape while bound (made
    /// buffer-local, watched, aliased, forwarded: each under a stop, which
    /// moves the shape clock) is refused here as
    /// [`PlainRefusal::StaleGeneration`], and the serial unbind restores it
    /// through the paths GNU takes for that shape (`do_one_unbind`'s
    /// fall-through to `set_default_internal`, `:3859-3865`, or
    /// `set_internal` with the `unlet` watchers, `:3855`).
    #[inline]
    pub(crate) fn owner_plain_unbind(&mut self, count: usize) -> Result<(), PlainRefusal> {
        let clock = AdmittedUnbindClock {
            clock: self.obarray.variable_shape_epoch(),
        };
        self.owner_detached_unbind_to(count, clock)
    }

    /// At a stop: the World's current owner-read table, published first if
    /// the shape clock moved past the published one.
    pub(crate) fn plain_table_at_stop(&self) -> Arc<PlainAdmissionTable> {
        self.obarray
            .plain_admission()
            .current_at_stop(&self.obarray, self.runtime_projection_mask())
            .0
    }

    /// The World's published owner-read table, for tests.
    #[cfg(test)]
    pub(crate) fn plain_admission_table_for_test(&self) -> Option<Arc<PlainAdmissionTable>> {
        self.obarray.plain_admission().current()
    }

    /// At a stop, for tests: whether an owner reads SYM without a ticket,
    /// else why not.
    #[cfg(test)]
    pub(crate) fn plain_shape_for_test(&self, sym: SymId) -> Result<(), PlainRefusal> {
        let table = self.plain_table_at_stop();
        let view = ShapeView::AtStop {
            table: &table,
            obarray: &self.obarray,
        };
        match view.varref(sym) {
            Ok(_) => Ok(()),
            Err(pending) => match pending.settle(&view) {
                VarOpRefusal::Ref(reason) => Err(reason),
                other => panic!("a varref settles to a read refusal, not {other:?}"),
            },
        }
    }
}

/// The World's published owner-read table (one per World, shared by Main
/// and every owner). A leaf lock: taken only to publish (at a stop) and when
/// an owner finds its cached table behind the shape clock, never held across
/// a poll, a ticket or another lock. No atomic `Arc` swap is in the
/// workspace's dependencies, and the hot read path never takes it (the
/// resolved slots, [`owner_read_resolved`]).
#[derive(Debug, Default)]
pub(crate) struct PlainAdmissionSlot(Mutex<Option<Arc<PlainAdmissionTable>>>);

impl PlainAdmissionSlot {
    /// The published table, if any.
    pub(crate) fn current(&self) -> Option<Arc<PlainAdmissionTable>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// At a stop (Main holding the World, or an owner under its ticket):
    /// the table for OBARRAY's current shape clock, built and published
    /// unless the published one is already at it, and whether it built one.
    pub(crate) fn current_at_stop(
        &self,
        obarray: &Obarray,
        mirrors: &[u64],
    ) -> (Arc<PlainAdmissionTable>, bool) {
        let epoch = obarray.variable_shape_epoch();
        let mut slot = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(table) = slot.as_ref().filter(|table| table.epoch == epoch) {
            return (Arc::clone(table), false);
        }
        let table = Arc::new(PlainAdmissionTable::build(obarray, mirrors));
        *slot = Some(Arc::clone(&table));
        (table, true)
    }
}

/// One owner's side of the published table: the table it last read and the
/// per-op refusals it counted since the last flush. Owner-private.
#[derive(Debug, Default)]
pub(crate) struct OwnerPlainReads {
    table: Option<Arc<PlainAdmissionTable>>,
    refusals: [u64; PlainRefusal::COUNT],
}

impl OwnerPlainReads {
    /// This owner's detached view at OBARRAY's clock, refreshing its copy of
    /// the table from SLOT when the clock moved past it.
    #[inline]
    pub(crate) fn detached_view<'a>(
        &'a mut self,
        slot: &PlainAdmissionSlot,
        obarray: &Obarray,
    ) -> ShapeView<'a> {
        let clock = obarray.variable_shape_epoch();
        if self.table.as_ref().is_none_or(|table| table.epoch != clock) {
            self.refresh(slot);
        }
        ShapeView::Detached {
            clock,
            table: self.table.as_deref().filter(|table| table.epoch == clock),
        }
    }

    /// [`owner_plain_read`] against this owner's detached view. Counts
    /// nothing: the ticket a refusal takes counts the settled reason.
    #[inline]
    pub(crate) fn read(
        &mut self,
        slot: &PlainAdmissionSlot,
        obarray: &Obarray,
        owner_slab: Option<&OwnerSlab>,
        sym: SymId,
    ) -> Result<Value, PendingVarOpRefusal> {
        let view = self.detached_view(slot, obarray);
        let read = owner_plain_read(&view, obarray, owner_slab, sym);
        #[cfg(test)]
        if read.is_ok() {
            TABLE_READ_HITS_FOR_TEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        read
    }

    /// The owner-local `let` of SYM to VALUE against this owner's detached
    /// view, for a `varbind` its resolved slot did not serve
    /// ([`owner_bind_resolved`]): the same shape check
    /// ([`ShapeView::varbind`]) and the same seam. Counts nothing: the
    /// ticket a refusal takes counts the settled reason.
    #[inline]
    pub(crate) fn bind(
        &mut self,
        ctx: &mut crate::emacs_core::eval::Context,
        sym: SymId,
        value: Value,
    ) -> Result<(), PendingVarOpRefusal> {
        let (cell, clock) = {
            let view = self.detached_view(ctx.obarray.plain_admission(), &ctx.obarray);
            (view.varbind(sym)?, view.clock())
        };
        #[cfg(debug_assertions)]
        debug_assert_admitted_shape_is_live(&ctx.obarray, sym, cell);
        let target = AdmittedBindTarget {
            sym,
            index: cell.index(),
            clock,
        };
        if ctx.owner_detached_bind(target, value) {
            Ok(())
        } else {
            // A parallel owner makes its slab when it is assembled.
            Err(PendingVarOpRefusal::Settled(VarOpRefusal::Bind(
                PlainRefusal::Unadmitted,
            )))
        }
    }

    #[cold]
    #[inline(never)]
    fn refresh(&mut self, slot: &PlainAdmissionSlot) {
        self.table = slot.current();
    }

    /// Count one per-op refusal.
    #[inline]
    pub(crate) fn note_refusal(&mut self, reason: PlainRefusal) {
        self.refusals[reason as usize] += 1;
    }

    /// The refusals counted since the last call, reset.
    pub(crate) fn take_refusals(&mut self) -> [u64; PlainRefusal::COUNT] {
        std::mem::take(&mut self.refusals)
    }
}
