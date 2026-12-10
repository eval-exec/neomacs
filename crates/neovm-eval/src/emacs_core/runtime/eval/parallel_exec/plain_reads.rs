//! PVM step 5a: a parallel owner's ticket-free reads of plain special
//! variables.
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
//! Known cost, left for step 5b (r2 LOW-4): a shape change made while an
//! admitted frame runs (Main's `make-local-variable` or
//! `add-variable-watcher` of a variable the frame reads, at a stop) is
//! caught per read, not per frame. Every later `varref` of that variable in
//! the same invocation refuses at the table and takes its own per-op ticket,
//! so a long loop in that frame pays one ticket per read until it returns
//! (before step 5a such a body ran whole under one ticket). The next call of
//! the function is classified again and runs whole under one ticket. The
//! intended fix is to keep the ticket for the rest of the invocation after
//! such a refusal.
//!
//! A write is never owner-local in step 5a: a body with a `varset`, `varbind`
//! or `unbind` runs whole under one ticket per call. The owner-mode arms of
//! those opcodes stay as a fail-safe and count a typed refusal (`varbind` and
//! `unbind` wait for step 5b, a `setq` of the owner's own binding for 5c, and
//! a `setq` of the canonical value keeps its ticket until step 10,
//! [`PlainRefusal::GlobalWrite`]).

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
    admitted: FxHashMap<SymId, OwnerPlainCell>,
}

static_assertions::assert_impl_all!(PlainAdmissionTable: Send, Sync);

impl PlainAdmissionTable {
    /// Collect every admitted variable of OBARRAY. Runs at a stop: Main
    /// holding the World, or an owner under its ticket. It still visits every
    /// symbol (the obarray keeps no list of projected variables), but keeps
    /// only the admitted ones.
    fn build(obarray: &Obarray) -> Self {
        let epoch = obarray.variable_shape_epoch();
        let admitted = obarray
            .iter_symbols()
            .filter_map(|(id, symbol)| match classify(id, symbol) {
                Some(PlainShape::Admitted(cell)) => Some((id, cell)),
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
        self.admitted.get(&sym).copied()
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

/// A variable-opcode refusal as the rule found it. A detached owner reads
/// only the published table, which lists admitted variables: a `varref` of a
/// variable it does not list is [`Self::Unlisted`], and the ticket that
/// refusal takes runs the classifier to name why ([`Self::settle`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PendingVarOpRefusal {
    /// The reason is known.
    Settled(VarOpRefusal),
    /// A `varref` of SYM, which the published table does not list.
    Unlisted(SymId),
}

impl PendingVarOpRefusal {
    /// The reason, at a stop. An unlisted variable is classified; one the
    /// current table admits was refused only because the owner's table was
    /// behind the clock.
    pub(crate) fn settle(self, view: &ShapeView<'_>) -> VarOpRefusal {
        match self {
            Self::Settled(refusal) => refusal,
            Self::Unlisted(sym) => match view.varref(sym) {
                Ok(_) => VarOpRefusal::Ref(PlainRefusal::StaleGeneration),
                Err(Self::Settled(refusal)) => refusal,
                // `AtStop` always settles; a detached view keeps the reason
                // pending, and the stale table is the only thing known.
                Err(Self::Unlisted(_)) => VarOpRefusal::Ref(PlainRefusal::StaleGeneration),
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
    pub(crate) fn varref(&self, sym: SymId) -> Result<OwnerPlainCell, PendingVarOpRefusal> {
        let refused = |reason| Err(PendingVarOpRefusal::Settled(VarOpRefusal::Ref(reason)));
        match self {
            Self::Detached { table: None, .. } => refused(PlainRefusal::StaleGeneration),
            Self::Detached {
                table: Some(table), ..
            } => table
                .admitted(sym)
                .ok_or(PendingVarOpRefusal::Unlisted(sym)),
            Self::AtStop { table, obarray } => {
                if let Some(cell) = table.admitted(sym) {
                    return Ok(cell);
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
/// The memo word holds the answer `AdmittedReads` for the clock it was
/// computed at, and the slots were checked against the table at that clock
/// before the word was published (`Release`, after the slots' `OnceLock`).
/// Loading the clock (`Acquire`) and finding the word equal to the
/// `AdmittedReads` word for it (`Acquire`) proves each resolved slot is its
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
    sym: SymId,
    ctx: &crate::emacs_core::eval::Context,
) -> Option<Value> {
    use crate::emacs_core::eval::parallel_exec::owner_ports::{MemoAnswer, OwnerAdmissionKey};
    let lazy = bc.lazy_gnu_code().as_deref()?;
    let obarray: &Obarray = &ctx.obarray;
    let key = OwnerAdmissionKey::current(obarray);
    if Some(lazy.owner_admission_word()) != key.word(MemoAnswer::AdmittedReads) {
        return None;
    }
    let slot = (*lazy.owner_var_cells()?.get(usize::from(idx))?)?;
    if slot.sym() != sym {
        return None;
    }
    #[cfg(debug_assertions)]
    debug_assert_admitted_shape_is_live(obarray, sym, slot.cell());
    let value = read_cell(slot.cell(), ctx.owner.slab()).ok();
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

/// The owner's value of the admitted variable CELL: its own innermost
/// binding in SLAB, else the canonical plain word. `Err` for a void value.
#[inline(always)]
fn read_cell(cell: OwnerPlainCell, slab: Option<&OwnerSlab>) -> Result<Value, PlainRefusal> {
    if let Some(slab) = slab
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
            VarOpRefusal::Set | VarOpRefusal::Bind | VarOpRefusal::Unbind => {
                PlainRefusal::GlobalWrite
            }
        },
    }
}

/// Resolve the `varref` slots of a body whose every `varref` VIEW admits:
/// one slot per constant index, `Some` where a `varref` names it. `Err` is
/// the first refused `varref`.
pub(crate) fn resolve_varref_slots(
    varrefs: impl Iterator<Item = (u16, SymId)>,
    constants_len: usize,
    view: &ShapeView<'_>,
) -> Result<Box<[Option<OwnerVarCell>]>, PendingVarOpRefusal> {
    let mut slots = vec![None; constants_len].into_boxed_slice();
    for (idx, sym) in varrefs {
        let cell = view.varref(sym)?;
        if let Some(slot) = slots.get_mut(usize::from(idx)) {
            *slot = Some(OwnerVarCell::new(sym, cell));
        }
    }
    Ok(slots)
}

/// Whether every resolved slot in SLOTS is still its symbol's admitted
/// projection in VIEW; else the first slot's symbol that is not.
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
            .current_at_stop(&self.obarray)
            .1
    }

    /// At a stop: the World's current owner-read table, published first if
    /// the shape clock moved past the published one.
    pub(crate) fn plain_table_at_stop(&self) -> Arc<PlainAdmissionTable> {
        self.obarray
            .plain_admission()
            .current_at_stop(&self.obarray)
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
    pub(crate) fn current_at_stop(&self, obarray: &Obarray) -> (Arc<PlainAdmissionTable>, bool) {
        let epoch = obarray.variable_shape_epoch();
        let mut slot = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(table) = slot.as_ref().filter(|table| table.epoch == epoch) {
            return (Arc::clone(table), false);
        }
        let table = Arc::new(PlainAdmissionTable::build(obarray));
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
