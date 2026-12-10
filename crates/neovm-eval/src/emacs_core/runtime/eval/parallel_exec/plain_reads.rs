//! PVM step 5a: a parallel owner's ticket-free reads of plain special
//! variables.
//!
//! # GNU contract
//!
//! GNU Emacs 31.1 gives every Lisp thread its own `specpdl`; a thread switch
//! unwinds the outgoing thread's `let` bindings and rewinds the incoming
//! one's (`rebind_for_thread_switch` / `unbind_for_thread_switch`,
//! `src/thread.c:87-99`, run by `post_acquire_global_lock`,
//! `src/thread.c:104-127`). A `let` of a plain variable saves the old value
//! and stores the new one in the symbol's own cell (`specbind`,
//! `src/eval.c:3664-3671`), so while a thread runs, `Bvarref` of a variable
//! (`src/bytecode.c:625-645`: the cell's value, or `Fsymbol_value` when it
//! is not `SYMBOL_PLAINVAL` or is unbound) reads the thread's innermost
//! binding, and with none the default (global) value: a thread never sees
//! another thread's `let`. Buffer-local values, C `DEFVAR`s and the default
//! value are shared by every thread (`specbind`'s `SYMBOL_LOCALIZED` /
//! `SYMBOL_FORWARDED` arm, `src/eval.c:3672-3708`; the thread-switch rewind
//! `specpdl_unrewind`, `src/eval.c:4183-4227`, exchanges only `let`
//! entries).
//!
//! # What an owner reads without a ticket
//!
//! Exactly one shape, [`PlainShape::Admitted`]: a variable whose symbol
//!
//! 1. has the trapped-write flag `SymbolTrappedWrite::Untrapped` (not a
//!    constant, `NoWrite`; not watched, `Trapped`);
//! 2. has a value cell `ValueCell::Forwarded` to the World's thread
//!    projection descriptor of its own (not the shared VOID descriptor);
//! 3. whose projection's logical arm is `CanonicalArm::Plain` (GNU
//!    `SYMBOL_PLAINVAL`), and which is neither host-projected nor `quit-flag`.
//!
//! Its value for the owner is the owner's own innermost binding (the owner
//! slab's default channel at the projection's `TlsIndex`), else the
//! projection's canonical plain word. A void result is refused
//! ([`PlainRefusal::Void`]) so the serial path signals `void-variable` with
//! GNU's data. Every other shape is refused, each with its own
//! [`PlainRefusal`]: deny by default.
//!
//! # Publication and the shape clock
//!
//! The classification is a [`PlainAdmissionTable`] built at a stop from the
//! World's obarray: by Main when it spawns a parallel owner (the era's
//! opening spawn included), and by an owner under its ticket when its read
//! found the published table stale. A detached owner never classifies a
//! symbol; it only reads a published table.
//!
//! The table records the World's variable-shape clock
//! (`Obarray::variable_shape_epoch`) it was built at. Every change that can
//! move a variable out of the admitted shape (a projection's arm changing,
//! the projection retiring to an alias, the trapped-write flag flipping, a
//! symbol becoming constant, a projection leaving or materializing off VOID)
//! is a World write made while no owner runs, and moves the clock. An owner
//! compares the clock (`Acquire`) with its table's before every read and
//! refuses with [`PlainRefusal::StaleGeneration`] when they differ; that
//! read's ticket republishes, and the next read revalidates against the new
//! table.
//!
//! E4-P2's dormant `PlainAdmissionTable` (deleted with VmExec in PVM step 4)
//! kept a per-symbol `watched_or_retired` atomic beside a table-wide shape
//! generation. Here the one live atomic is the World's shape clock, and a
//! moved clock republishes the whole table at the next stop: a symbol given a
//! value after the era opened (a `defvar` loaded later) needs a new entry,
//! which a frozen map with per-entry flags cannot take, and the clock is moved
//! from the obarray's own transition funnels, so no caller can change a shape
//! without it.
//!
//! A write is never owner-local in step 5a. A `varbind`/`unbind` waits for
//! step 5b, a `setq` of the owner's own binding for 5c, and a `setq` (or
//! `set`/`set-default`, which reach the serial call through their catalog
//! rows) of the canonical value keeps its ticket until step 10
//! ([`PlainRefusal::GlobalWrite`]).

use crate::emacs_core::eval::owner_bindings::OwnerSlab;
pub(crate) use crate::emacs_core::eval::parallel_entry::driver_core::PlainRefusal;
use neovm_value::forward::{CanonicalArm, ThreadProjectionDescriptor};
use neovm_value::intern::SymId;
use neovm_value::symbol::{LispSymbol, Obarray, SymbolTrappedWrite, ValueCell};
use neovm_value::value::Value;
use rustc_hash::FxHashMap;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

/// An admitted variable's projection, as the published table keeps it.
///
/// Only two of the descriptor's fields are ever read through this handle:
/// the immutable `TlsIndex` and the atomic canonical plain word
/// ([`ThreadProjectionDescriptor::owner_plain_word`]). The non-atomic logical
/// arm is read only while the table is built, at a stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OwnerPlainCell(NonNull<ThreadProjectionDescriptor>);

// SAFETY: a projection descriptor is leaked for its World's life, which
// outlives every era and owner, and through this handle only its immutable
// index and its atomic plain word are read (see the type).
unsafe impl Send for OwnerPlainCell {}
// SAFETY: as above; both reads are safe from any thread.
unsafe impl Sync for OwnerPlainCell {}

/// One variable's shape in a published table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlainShape {
    /// The one shape an owner reads without a ticket (module documentation).
    Admitted(OwnerPlainCell),
    /// Every other shape, with why.
    Refused(PlainRefusal),
}

/// The owner-read classification of a World's variables at one value of
/// its variable-shape clock. Immutable once built; built only at a stop
/// ([`PlainAdmissionSlot::publish_if_stale`]). A void variable has no
/// entry: absence reads as [`PlainRefusal::Void`].
#[derive(Debug)]
pub(crate) struct PlainAdmissionTable {
    epoch: u64,
    shapes: FxHashMap<SymId, PlainShape>,
}

static_assertions::assert_impl_all!(PlainAdmissionTable: Send, Sync);

impl PlainAdmissionTable {
    /// Classify every variable of OBARRAY. Runs at a stop: Main holding the
    /// World, or an owner under its ticket.
    fn build(obarray: &Obarray) -> Self {
        let epoch = obarray.variable_shape_epoch();
        let shapes = obarray
            .iter_symbols()
            .filter_map(|(id, symbol)| classify(id, symbol).map(|shape| (id, shape)))
            .collect();
        Self { epoch, shapes }
    }

    /// The variable-shape clock this table was built at.
    #[inline(always)]
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    /// How many variables this table admits, for tests.
    #[cfg(test)]
    pub(crate) fn admitted_len_for_test(&self) -> usize {
        self.shapes
            .values()
            .filter(|shape| matches!(shape, PlainShape::Admitted(_)))
            .count()
    }

    /// Whether this table admits SYM, for tests.
    #[cfg(test)]
    pub(crate) fn admits_for_test(&self, sym: SymId) -> Result<(), PlainRefusal> {
        match self.shapes.get(&sym) {
            Some(PlainShape::Admitted(_)) => Ok(()),
            Some(PlainShape::Refused(reason)) => Err(*reason),
            None => Err(PlainRefusal::Void),
        }
    }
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

/// The shape of SYMBOL's variable, `None` for a void one (no entry). The
/// single classifier: deny by default, each refusal typed.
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
            if projection.is_void() {
                return None;
            }
            if projection.host_projected() {
                return refused(PlainRefusal::HostProjected);
            }
            if projection.is_quit_flag() {
                return refused(PlainRefusal::Forwarded);
            }
            match projection.arm() {
                CanonicalArm::Plain => Some(PlainShape::Admitted(OwnerPlainCell(NonNull::from(
                    projection,
                )))),
                CanonicalArm::Localized(_) => refused(PlainRefusal::BufferLocal),
                CanonicalArm::Forwarded(_) => refused(PlainRefusal::Forwarded),
            }
        }
    }
}

/// The ONE owner-local read of a special variable (PVM step 5a): the shape
/// check against TABLE plus the read, for the serial VM's owner `VarRef`
/// arm. `Ok` is the variable's value for this owner: its own innermost
/// binding in SLAB, else the canonical plain word. `Err` says why the read
/// takes a ticket instead.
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
    table: &PlainAdmissionTable,
    obarray: &Obarray,
    slab: Option<&OwnerSlab>,
    sym: SymId,
) -> Result<Value, PlainRefusal> {
    if obarray.variable_shape_epoch() != table.epoch {
        return Err(PlainRefusal::StaleGeneration);
    }
    let cell = match table.shapes.get(&sym) {
        Some(PlainShape::Admitted(cell)) => *cell,
        Some(PlainShape::Refused(reason)) => return Err(*reason),
        None => return Err(PlainRefusal::Void),
    };
    // SAFETY: an admitted entry names a projection descriptor leaked for
    // the World's life (`OwnerPlainCell`); only its immutable index and its
    // atomic plain word are read below.
    let projection = unsafe { cell.0.as_ref() };
    #[cfg(debug_assertions)]
    debug_assert_admitted_shape_is_live(obarray, sym, projection);
    if let Some(slab) = slab
        && let Some(binding) = slab.default_slot(projection.index()).value()
    {
        return binding.bound().ok_or(PlainRefusal::Void);
    }
    let value = projection.owner_plain_word();
    if value.is_unbound() {
        Err(PlainRefusal::Void)
    } else {
        Ok(value)
    }
}

/// Debug builds: a fresh table's admitted entry still describes the live
/// cell. A shape change that did not move the clock fails here. The reads
/// rest on the stop invariant of [`owner_plain_read`].
#[cfg(debug_assertions)]
fn debug_assert_admitted_shape_is_live(
    obarray: &Obarray,
    sym: SymId,
    projection: &ThreadProjectionDescriptor,
) {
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
    assert!(
        std::ptr::eq(live, projection),
        "admitted {sym:?} changed projection without moving the shape clock"
    );
    assert_eq!(
        live.arm(),
        CanonicalArm::Plain,
        "admitted {sym:?} changed arm without moving the shape clock"
    );
}

/// Why an owner's `setq` (`Op::VarSet`) of SYM takes its ticket in step 5a:
/// the target's shape refusal, else [`PlainRefusal::BindingLocalSet`] when
/// this owner binds it, else [`PlainRefusal::GlobalWrite`]. Never `Ok`: step
/// 5a runs no write owner-locally.
pub(crate) fn owner_plain_set_refusal(
    table: Option<&PlainAdmissionTable>,
    obarray: &Obarray,
    slab: Option<&OwnerSlab>,
    sym: SymId,
) -> PlainRefusal {
    let Some(table) = table.filter(|table| table.epoch == obarray.variable_shape_epoch()) else {
        return PlainRefusal::StaleGeneration;
    };
    match table.shapes.get(&sym) {
        Some(PlainShape::Admitted(cell)) => {
            // SAFETY: as in `owner_plain_read`.
            let projection = unsafe { cell.0.as_ref() };
            let bound_here =
                slab.is_some_and(|slab| slab.default_slot(projection.index()).value().is_some());
            if bound_here {
                PlainRefusal::BindingLocalSet
            } else {
                PlainRefusal::GlobalWrite
            }
        }
        Some(PlainShape::Refused(reason)) => *reason,
        // A void variable's `setq` makes it a global value.
        None => PlainRefusal::GlobalWrite,
    }
}

impl crate::emacs_core::eval::Context {
    /// At a stop (Main holding the World, or an owner under its ticket):
    /// publish the owner-read table for the World's current variable shape,
    /// unless the published one is current (PVM step 5a). Returns whether it
    /// built one.
    pub(crate) fn publish_plain_admission_if_stale(&self) -> bool {
        self.obarray
            .plain_admission()
            .publish_if_stale(&self.obarray)
    }

    /// The World's published owner-read table, for tests.
    #[cfg(test)]
    pub(crate) fn plain_admission_table_for_test(&self) -> Option<Arc<PlainAdmissionTable>> {
        self.obarray.plain_admission().current()
    }
}

/// The World's published owner-read table (one per World, shared by Main
/// and every owner). Locked only to publish (at a stop) and when an owner
/// finds its cached table behind the shape clock.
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
    /// publish a table for OBARRAY's current shape clock, unless the
    /// published one is already at it. Returns whether it built one.
    pub(crate) fn publish_if_stale(&self, obarray: &Obarray) -> bool {
        let epoch = obarray.variable_shape_epoch();
        let mut slot = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.as_ref().is_some_and(|table| table.epoch == epoch) {
            return false;
        }
        *slot = Some(Arc::new(PlainAdmissionTable::build(obarray)));
        true
    }
}

/// One owner's side of the published table: the table it last read and the
/// refusals it counted since the last flush. Owner-private.
#[derive(Debug, Default)]
pub(crate) struct OwnerPlainReads {
    table: Option<Arc<PlainAdmissionTable>>,
    refusals: [u64; PlainRefusal::COUNT],
}

impl OwnerPlainReads {
    /// [`owner_plain_read`] against the published table, refreshing this
    /// owner's copy from SLOT when the shape clock moved past it. A refusal
    /// is counted.
    #[inline]
    pub(crate) fn read(
        &mut self,
        slot: &PlainAdmissionSlot,
        obarray: &Obarray,
        owner_slab: Option<&OwnerSlab>,
        sym: SymId,
    ) -> Result<Value, PlainRefusal> {
        let epoch = obarray.variable_shape_epoch();
        if self.table.as_ref().is_none_or(|table| table.epoch != epoch) {
            self.refresh(slot);
        }
        let read = match &self.table {
            Some(table) => owner_plain_read(table, obarray, owner_slab, sym),
            None => Err(PlainRefusal::StaleGeneration),
        };
        if let Err(reason) = read {
            self.note_refusal(reason);
        }
        read
    }

    #[cold]
    #[inline(never)]
    fn refresh(&mut self, slot: &PlainAdmissionSlot) {
        self.table = slot.current();
    }

    /// The current published table, refreshed as [`Self::read`] does, for
    /// the write-side refusals.
    pub(crate) fn current_table(
        &mut self,
        slot: &PlainAdmissionSlot,
        obarray: &Obarray,
    ) -> Option<&PlainAdmissionTable> {
        let epoch = obarray.variable_shape_epoch();
        if self.table.as_ref().is_none_or(|table| table.epoch != epoch) {
            self.refresh(slot);
        }
        self.table.as_deref()
    }

    /// Count one refusal.
    #[inline]
    pub(crate) fn note_refusal(&mut self, reason: PlainRefusal) {
        self.refusals[reason as usize] += 1;
    }

    /// The refusals counted since the last call, reset.
    pub(crate) fn take_refusals(&mut self) -> [u64; PlainRefusal::COUNT] {
        std::mem::take(&mut self.refusals)
    }
}
