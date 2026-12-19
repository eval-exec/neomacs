//! Sticky collection-read observations, separate from all collector marks.
//!
//! Non-cons owners use their header's observation byte. Cons cells have no
//! header, so a process-wide side bitmap records their exact aligned address,
//! including owned, mapped and foreign cells. No Lisp value is rooted here.
//!
//! Threading: an append-only radix publishes initialized, permanent atomic
//! bitmaps with Release; queries and repeated marks use Acquire without a
//! lock or reference-count operation. Only registration of an absent granule
//! takes a mutex. Clearing requires object-lifetime exclusion at destruction;
//! a stopped mutator cannot still observe a reclaimed object. These shared
//! marks do not change the existing mutator-local journals and certificates:
//! concurrent mutation by another mutator still has no certificate-coherence
//! guarantee. Mark publication precedes the observing mutator's dependency
//! snapshot; its exclusive Context publishes the JIT gate before any store.

use super::cons_block_trailer::{CONS_BLOCK_BYTES, ConsBlockTrailer};
use crate::tagged::header::{ConsCell, GcHeader, StringObj};
use crate::tagged::value::{TAG_CONS, TAG_FLOAT, TAG_MASK, TAG_STRING, TAG_VECLIKE, TaggedValue};
use std::cell::Cell;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

#[path = "observation_radix.rs"]
mod observation_radix;

// Mapped/static cells may be only 8-aligned, unlike the 16-byte stride of an
// owned block. Index alignment-sized addresses, not owned-block cell indices.
const CONS_ADDRESS_ALIGN: usize = std::mem::align_of::<ConsCell>();
const CONS_ADDRESSES_PER_GRANULE: usize = CONS_BLOCK_BYTES / CONS_ADDRESS_ALIGN;
const CONS_OBSERVED_WORDS: usize = CONS_ADDRESSES_PER_GRANULE / u64::BITS as usize;
const OWNED_CELL_ADDRESS_STRIDE: usize = std::mem::size_of::<ConsCell>() / CONS_ADDRESS_ALIGN;

const _: () = {
    assert!(CONS_ADDRESS_ALIGN == 8);
    assert!(CONS_OBSERVED_WORDS == 128);
    assert!(OWNED_CELL_ADDRESS_STRIDE == 2);
};

// A monotonic process gate, containing no Lisp identities. Sweep needs one
// Acquire load per block and never registers metadata before the first mark.
// Publish it BEFORE its first sticky bit so a repeat observer's Acquire hit
// cannot reinstall a Context while the empty-observation guard still is false.
static HAS_CONS_MARKS: AtomicBool = AtomicBool::new(false);
static HAS_NONCONS_MARKS: AtomicBool = AtomicBool::new(false);
static HAS_EXPOSED_PLIST_MARKS: AtomicBool = AtomicBool::new(false);

/// Monotonic epoch incremented after any external Lisp `setcar`/`setcdr`
/// mutates a cons cell belonging to an exposed text-property interval plist.
///
/// Interval plists exposed via `text-properties-at` or `object-intervals`
/// remain semantically unmutated (preserving cached table facts and layout
/// snapshot reuse) as long as this epoch has not advanced since exposure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct ExposedPlistMutationEpoch(u64);

static EXPOSED_PLIST_MUTATION_EPOCH: AtomicU64 = AtomicU64::new(0);
static EXPOSED_PLIST_SPAN_LO: AtomicUsize = AtomicUsize::new(usize::MAX);
static EXPOSED_PLIST_SPAN_HI: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Nesting depth of internal `TextPropertyTable` typed plist mutations
    /// (`put-text-property`, `remove-text-properties`, etc.). Internal writes
    /// already update `property_names`, `props_modified_tick`, and family
    /// `PlistRevisions::writes`, so they must not trigger the external
    /// exposed-plist mutation epoch.
    static INTERNAL_TEXT_PROP_WRITE_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// RAII scope guard marking cons mutations on the current thread as internal
/// typed `TextPropertyTable` writes rather than external Lisp `setcar`/`setcdr`.
#[must_use = "hold InternalTextPropWriteGuard across the internal plist mutation"]
pub(crate) struct InternalTextPropWriteGuard {
    _not_send_sync: PhantomData<*const ()>,
}

static_assertions::assert_not_impl_any!(InternalTextPropWriteGuard: Send, Sync);

impl InternalTextPropWriteGuard {
    #[inline(always)]
    pub(crate) fn enter() -> Self {
        INTERNAL_TEXT_PROP_WRITE_DEPTH.with(|depth| depth.set(depth.get().saturating_add(1)));
        Self {
            _not_send_sync: PhantomData,
        }
    }
}

impl Drop for InternalTextPropWriteGuard {
    #[inline(always)]
    fn drop(&mut self) {
        INTERNAL_TEXT_PROP_WRITE_DEPTH.with(|depth| {
            let current = depth.get();
            debug_assert!(current > 0);
            depth.set(current.saturating_sub(1));
        });
    }
}

#[inline(always)]
pub(crate) fn current_exposed_plist_mutation_epoch() -> ExposedPlistMutationEpoch {
    ExposedPlistMutationEpoch(EXPOSED_PLIST_MUTATION_EPOCH.load(Ordering::Acquire))
}

#[cold]
#[inline(never)]
pub(crate) fn bump_exposed_plist_mutation_epoch() {
    EXPOSED_PLIST_MUTATION_EPOCH.fetch_add(1, Ordering::Release);
}

#[inline]
pub(crate) fn exposed_plist_barrier_window() -> super::BarrierWindow {
    if !HAS_EXPOSED_PLIST_MARKS.load(Ordering::Acquire) {
        return super::BarrierWindow::NONE;
    }
    let lo = EXPOSED_PLIST_SPAN_LO.load(Ordering::Acquire);
    let hi = EXPOSED_PLIST_SPAN_HI.load(Ordering::Acquire);
    super::BarrierWindow::span(lo, hi)
}

#[inline]
fn extend_exposed_plist_span(address: usize) -> bool {
    let end = address.saturating_add(std::mem::size_of::<ConsCell>());
    let old_lo = EXPOSED_PLIST_SPAN_LO.fetch_min(address, Ordering::AcqRel);
    let old_hi = EXPOSED_PLIST_SPAN_HI.fetch_max(end, Ordering::AcqRel);
    address < old_lo || end > old_hi
}

#[inline]
fn mark_cons_exposed_plist_cell(address: usize) -> (bool, bool) {
    let (_, index, mask) = cons_address_bit(address);
    let word = &observation_radix::lookup_or_register(address).exposed_plist[index];
    if word.load(Ordering::Acquire) & mask != 0 {
        return (false, false);
    }
    publish_has_marks(&HAS_EXPOSED_PLIST_MARKS);
    let newly_marked = word.fetch_or(mask, Ordering::Release) & mask == 0;
    let span_expanded = if newly_marked {
        extend_exposed_plist_span(address)
    } else {
        false
    };
    (newly_marked, span_expanded)
}

/// Mark every cons cell along an exposed interval plist spine (cycle-safe) and
/// publish the JIT barrier window if the exposed address hull expanded.
///
/// Uses unobserved raw cons links because publication metadata must never
/// pollute an active `collection_reads` capture.
pub(crate) fn mark_exposed_plist_spine(plist: TaggedValue) {
    if !plist.is_cons() {
        return;
    }
    let mut expanded = false;
    let mut tail = plist;
    let mut slow = plist;
    let mut step = false;
    while tail.is_cons() {
        let address = tail.bits() & !TAG_MASK;
        let (_, cell_expanded) = mark_cons_exposed_plist_cell(address);
        expanded |= cell_expanded;
        tail = tail.cons_cdr_unobserved();
        if step {
            slow = slow.cons_cdr_unobserved();
            if tail.is_cons() && tail.bits() == slow.bits() {
                break;
            }
        }
        step = !step;
    }
    if expanded {
        super::barrier_window::publish_exposed_plist_barrier_window();
    }
}

/// Mark any unmarked leading cells of an already-exposed plist (e.g. after
/// `put-text-property` prepends a new `(key val)` pair). Stops at the first
/// already-marked cell so repeat calls on an unchanged head are O(1).
pub(crate) fn mark_exposed_plist_prefix(plist: TaggedValue) {
    if !plist.is_cons() {
        return;
    }
    let mut expanded = false;
    let mut tail = plist;
    let mut slow = plist;
    let mut step = false;
    while tail.is_cons() {
        let address = tail.bits() & !TAG_MASK;
        let (newly_marked, cell_expanded) = mark_cons_exposed_plist_cell(address);
        if !newly_marked {
            break;
        }
        expanded |= cell_expanded;
        tail = tail.cons_cdr_unobserved();
        if step {
            slow = slow.cons_cdr_unobserved();
            if tail.is_cons() && tail.bits() == slow.bits() {
                break;
            }
        }
        step = !step;
    }
    if expanded {
        super::barrier_window::publish_exposed_plist_barrier_window();
    }
}

/// Mark a newly constructed 2-cell `(key . (val . _))` plist pair attached to
/// an already-exposed interval spine.
#[inline]
pub(crate) fn mark_exposed_plist_pair(pair: TaggedValue) {
    if !pair.is_cons() {
        return;
    }
    let (_, mut expanded) = mark_cons_exposed_plist_cell(pair.bits() & !TAG_MASK);
    let val_cell = pair.cons_cdr_unobserved();
    if val_cell.is_cons() {
        expanded |= mark_cons_exposed_plist_cell(val_cell.bits() & !TAG_MASK).1;
    }
    if expanded {
        super::barrier_window::publish_exposed_plist_barrier_window();
    }
}

#[cold]
#[inline(never)]
fn cons_exposed_plist(address: usize) -> bool {
    let (_, word, mask) = cons_address_bit(address);
    observation_radix::lookup(address)
        .is_some_and(|bitmap| bitmap.exposed_plist[word].load(Ordering::Acquire) & mask != 0)
}

#[inline(always)]
pub(crate) fn cons_is_exposed_plist(cell: TaggedValue) -> bool {
    if !cell.is_cons() || !HAS_EXPOSED_PLIST_MARKS.load(Ordering::Relaxed) {
        return false;
    }
    cons_exposed_plist(cell.bits() & !TAG_MASK)
}

#[inline(always)]
pub(crate) fn external_cons_write_touches_exposed_plist(cell: TaggedValue) -> bool {
    if !HAS_EXPOSED_PLIST_MARKS.load(Ordering::Relaxed) {
        return false;
    }
    external_cons_write_touches_exposed_plist_slow(cell)
}

#[cold]
#[inline(never)]
fn external_cons_write_touches_exposed_plist_slow(cell: TaggedValue) -> bool {
    if INTERNAL_TEXT_PROP_WRITE_DEPTH.with(Cell::get) != 0 {
        return false;
    }
    cons_exposed_plist(cell.bits() & !TAG_MASK)
}

// A scalar, not a Lisp identity cache. Release advancement follows metadata
// clearing and precedes allocation-slot reuse or mutator resumption. Readers
// Acquire it on cold owner publication or before narrowing a ledger. The
// collecting mutator invalidates its RECENT cache at this actual-clear edge.
static OBSERVATION_EPOCH: AtomicU64 = AtomicU64::new(0);

// Monotonic count of cleared sticky marks, published (Release) after the
// clears and before the epoch advance. A ledger that has validated its
// identities against the count it Acquired can hold at most the difference
// in dead entries, so it can defer its O(ledger) prune until that debt is
// proportional to its size instead of rescanning on every reclamation batch.
static RECLAIMED_OBSERVATIONS: AtomicU64 = AtomicU64::new(0);

#[inline]
#[doc(hidden)]
pub fn collection_observation_epoch() -> u64 {
    OBSERVATION_EPOCH.load(Ordering::Acquire)
}

#[inline]
pub(crate) fn reclaimed_collection_observation_count() -> u64 {
    RECLAIMED_OBSERVATIONS.load(Ordering::Acquire)
}

/// Complete a reclamation batch after one sticky bit has been cleared.
#[inline]
pub(crate) fn advance_collection_observation_epoch() {
    advance_collection_observation_epoch_by(1);
}

/// Complete a reclamation batch after `cleared` sticky bits have been cleared.
#[inline]
fn advance_collection_observation_epoch_by(cleared: u64) {
    RECLAIMED_OBSERVATIONS.fetch_add(cleared, Ordering::Release);
    let epoch = OBSERVATION_EPOCH
        .fetch_add(1, Ordering::Release)
        .wrapping_add(1);
    super::super::collection_reads::reclaimed_collection_observations(epoch);
}

#[inline]
fn publish_has_marks(flag: &AtomicBool) {
    if !flag.load(Ordering::Acquire) {
        // A losing first publisher must acquire the winning transition before
        // publishing its own sticky bit, just like the already-true load.
        let _ = flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire);
    }
}

/// Avoid initializing an otherwise unused mutator journal on heap installation.
/// These process flags contain no Lisp identities and never reset. Release
/// publication completes before the marking mutator snapshots a read or
/// publishes its envelope; its subsequent Acquire query cannot miss that mark.
/// Another mutator's true result only causes a conservative local lookup.
#[inline]
#[doc(hidden)]
pub fn has_collection_observations() -> bool {
    HAS_CONS_MARKS.load(Ordering::Acquire) || HAS_NONCONS_MARKS.load(Ordering::Acquire)
}

/// Select observation-aware destruction once per arena sweep, preserving its
/// ordinary inner loop until any process mutator has observed a non-cons.
#[inline]
pub(super) fn has_noncons_collection_observations() -> bool {
    HAS_NONCONS_MARKS.load(Ordering::Acquire)
}

#[inline]
fn cons_address_bit(address: usize) -> (usize, usize, u64) {
    let base = address & !(CONS_BLOCK_BYTES - 1);
    let index = (address - base) / CONS_ADDRESS_ALIGN;
    (
        base,
        index / u64::BITS as usize,
        1u64 << (index % u64::BITS as usize),
    )
}

/// Obtain a process-stable full-width atomic word for a baked Cons guard.
/// Registration is cold and does not dereference or root the owner. Clearing
/// and reuse change this word's bits, never its address. Serialized AOT code
/// must not retain this process-specific pointer.
#[cold]
#[inline(never)]
#[doc(hidden)]
pub fn cons_collection_observed_word(bits: usize) -> (&'static AtomicU64, u64) {
    debug_assert_eq!(bits & TAG_MASK, TAG_CONS);
    let address = bits & !TAG_MASK;
    debug_assert_ne!(address, 0);
    let (_, word, mask) = cons_address_bit(address);
    (
        &observation_radix::lookup_or_register(address).cons[word],
        mask,
    )
}

#[inline]
fn mark_cons_observed(address: usize) -> bool {
    let (_, index, mask) = cons_address_bit(address);
    let word = &observation_radix::lookup_or_register(address).cons[index];
    if word.load(Ordering::Acquire) & mask != 0 {
        return false;
    }
    publish_has_marks(&HAS_CONS_MARKS);
    word.fetch_or(mask, Ordering::Release) & mask == 0
}

#[inline]
fn mark_noncons_observed(address: usize, header: &GcHeader) -> bool {
    if header.collection_observed() {
        return false;
    }
    let (_, index, mask) = cons_address_bit(address);
    let word = &observation_radix::lookup_or_register(address).noncons[index];
    publish_has_marks(&HAS_NONCONS_MARKS);
    // A repeat observer may return from the header's Acquire check without
    // consulting metadata: publish the plane before the header's Release bit.
    if word.load(Ordering::Acquire) & mask == 0 {
        word.fetch_or(mask, Ordering::Release);
    }
    header.mark_collection_observed()
}

/// Publish an exact sticky mark for a live heap owner, without observing a
/// pointer projection or consulting the active heap. The caller gates this
/// API on observed mode and publishes its own JIT address envelope before
/// any subsequent compiled mutation. Returns whether the shared mark is new.
///
/// # Safety
/// If `bits` carries `TAG_STRING`, `TAG_FLOAT`, or `TAG_VECLIKE` with a
/// non-zero address, `bits & !TAG_MASK` must point to a live, properly
/// aligned heap object of that tag whose leading `GcHeader` (or `StringObj`)
/// remains valid for the duration of this call. `TAG_CONS` and immediate tags
/// do not dereference `bits`.
#[cold]
#[inline(never)]
pub(crate) unsafe fn mark_collection_observed(bits: usize) -> bool {
    let address = bits & !TAG_MASK;
    if address == 0 {
        return false;
    }
    match bits & TAG_MASK {
        TAG_CONS => mark_cons_observed(address),
        TAG_STRING => {
            // SAFETY: caller upholds that `address` names a live `StringObj`.
            // The atomic header mark survives byte-storage replacement and
            // materialization; publish it before the certificate's revision snapshot.
            let owner = unsafe { &*(address as *const StringObj) };
            mark_noncons_observed(address, &owner.header)
        }
        TAG_FLOAT | TAG_VECLIKE => {
            // SAFETY: caller upholds that `address` names a live non-cons heap
            // owner beginning with `GcHeader`. Raw tag decoding avoids
            // recursively observing while STATE is held.
            mark_noncons_observed(address, unsafe { &*(address as *const GcHeader) })
        }
        _ => false,
    }
}

/// Query a live owner's sticky mark. The side bitmap makes no assumption
/// about which Context owns a cons or whether it has an owned-block trailer.
///
/// # Safety
/// If `bits` carries `TAG_STRING`, `TAG_FLOAT`, or `TAG_VECLIKE` with a
/// non-zero address, `bits & !TAG_MASK` must point to a live, properly
/// aligned heap object whose leading `GcHeader` remains readable for the
/// duration of this call. `TAG_CONS` and immediate tags do not dereference
/// `bits`.
#[inline]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) unsafe fn collection_observed(bits: usize) -> bool {
    let address = bits & !TAG_MASK;
    if address == 0 {
        return false;
    }
    match bits & TAG_MASK {
        TAG_CONS => {
            if !HAS_CONS_MARKS.load(Ordering::Acquire) {
                return false;
            }
            cons_observed(address)
        }
        TAG_STRING | TAG_FLOAT | TAG_VECLIKE => {
            // SAFETY: caller upholds that `address` names a live heap owner
            // with a valid leading `GcHeader`.
            unsafe { &*(address as *const GcHeader) }.collection_observed()
        }
        _ => false,
    }
}

#[cold]
#[inline(never)]
fn cons_observed(address: usize) -> bool {
    let (_, word, mask) = cons_address_bit(address);
    observation_radix::lookup(address)
        .is_some_and(|bitmap| bitmap.cons[word].load(Ordering::Acquire) & mask != 0)
}

/// Query exact metadata even after the original owner has been reclaimed.
/// Neither plane lookup dereferences Lisp storage. A reused address that was
/// observed again can conservatively survive another mutator's old ledger;
/// certificates still require the caller to retain their original owners.
#[inline]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn collection_observed_metadata(bits: usize) -> bool {
    let address = bits & !TAG_MASK;
    if address == 0 {
        return false;
    }
    let (_, word, mask) = cons_address_bit(address);
    match bits & TAG_MASK {
        TAG_CONS => {
            HAS_CONS_MARKS.load(Ordering::Acquire)
                && observation_radix::lookup(address)
                    .is_some_and(|bitmap| bitmap.cons[word].load(Ordering::Acquire) & mask != 0)
        }
        TAG_STRING | TAG_FLOAT | TAG_VECLIKE => {
            HAS_NONCONS_MARKS.load(Ordering::Acquire)
                && observation_radix::lookup(address)
                    .is_some_and(|bitmap| bitmap.noncons[word].load(Ordering::Acquire) & mask != 0)
        }
        _ => false,
    }
}

/// Retire an exact non-cons identity before clearing its header/freeing it.
/// No missing entry is registered. The caller completes header clearing and
/// then advances the epoch before reuse/resumption. Different live owners in
/// this granule can continue publishing their independent atomic bits.
#[inline]
pub(crate) fn clear_noncons_collection_observed_metadata(address: usize) -> bool {
    if !HAS_NONCONS_MARKS.load(Ordering::Acquire) {
        return false;
    }
    let Some(bitmap) = observation_radix::lookup(address) else {
        return false;
    };
    let (_, index, mask) = cons_address_bit(address);
    let word = &bitmap.noncons[index];
    if word.load(Ordering::Acquire) & mask == 0 {
        return false;
    }
    word.fetch_and(!mask, Ordering::Release) & mask != 0
}

/// Clear only dead cells before a stopped-world owned-block sweep puts them
/// on the free list. Live observations survive every collection. Generational
/// sweep retains old|marked cells, matching ConsBlock's own liveness test.
#[inline]
pub(super) fn clear_cons_observed_dead(
    base: usize,
    trailer: &ConsBlockTrailer,
    cells: usize,
    generational: bool,
) {
    assert!(
        cells <= super::cons_block_trailer::CONS_BLOCK_SIZE,
        "clear_cons_observed_dead cell count {cells} exceeds CONS_BLOCK_SIZE ({})",
        super::cons_block_trailer::CONS_BLOCK_SIZE
    );
    if HAS_CONS_MARKS.load(Ordering::Acquire) || HAS_EXPOSED_PLIST_MARKS.load(Ordering::Acquire) {
        clear_cons_observed_dead_slow(base, trailer, cells, generational);
    }
}

#[cold]
#[inline(never)]
fn clear_cons_observed_dead_slow(
    base: usize,
    trailer: &ConsBlockTrailer,
    cells: usize,
    generational: bool,
) {
    let Some(bitmap) = observation_radix::lookup(base) else {
        return;
    };
    let mut cleared = 0u64;
    let cells_per_side_word = u64::BITS as usize / OWNED_CELL_ADDRESS_STRIDE;
    for word in 0..CONS_OBSERVED_WORDS {
        let observed = &bitmap.cons[word];
        let exposed = &bitmap.exposed_plist[word];
        let current_observed = observed.load(Ordering::Acquire);
        let current_exposed = exposed.load(Ordering::Acquire);
        if current_observed == 0 && current_exposed == 0 {
            continue;
        }
        let first = word * cells_per_side_word;
        let keep = if first >= cells {
            0
        } else {
            let live = trailer.live_word(first / u64::BITS as usize, generational) as u64;
            let live = (live >> (first % u64::BITS as usize)) as u32;
            let remaining = (cells - first).min(cells_per_side_word);
            let valid = u32::MAX >> (u32::BITS as usize - remaining);
            spread_live_bits(live & valid)
        };
        if current_observed & !keep != 0 {
            let previous = observed.fetch_and(keep, Ordering::Release);
            cleared += u64::from((previous & !keep).count_ones());
        }
        if current_exposed & !keep != 0 {
            let _ = exposed.fetch_and(keep, Ordering::Release);
        }
    }
    if cleared != 0 {
        advance_collection_observation_epoch_by(cleared);
    }
}

// An owned cell's 16-byte stride covers every second 8-byte address bit.
#[inline]
fn spread_live_bits(live: u32) -> u64 {
    let mut bits = u64::from(live);
    bits = (bits | (bits << 16)) & 0x0000_ffff_0000_ffff;
    bits = (bits | (bits << 8)) & 0x00ff_00ff_00ff_00ff;
    bits = (bits | (bits << 4)) & 0x0f0f_0f0f_0f0f_0f0f;
    bits = (bits | (bits << 2)) & 0x3333_3333_3333_3333;
    (bits | (bits << 1)) & 0x5555_5555_5555_5555
}

/// Reset an exclusively owned whole granule before block destruction or
/// first allocation. No live external object may occupy this allocation.
#[inline]
pub(super) fn clear_cons_observed_block(base: usize) {
    if HAS_CONS_MARKS.load(Ordering::Acquire) || HAS_EXPOSED_PLIST_MARKS.load(Ordering::Acquire) {
        clear_cons_observed_block_slow(base);
    }
}

#[cold]
#[inline(never)]
fn clear_cons_observed_block_slow(base: usize) {
    if let Some(bitmap) = observation_radix::lookup(base) {
        let mut cleared = 0u64;
        for word in &bitmap.cons {
            let current = word.load(Ordering::Acquire);
            if current != 0 {
                // Whole-granule ownership excludes concurrent new marks.
                word.store(0, Ordering::Release);
                cleared += u64::from(current.count_ones());
            }
        }
        for word in &bitmap.exposed_plist {
            if word.load(Ordering::Acquire) != 0 {
                word.store(0, Ordering::Release);
            }
        }
        if cleared != 0 {
            advance_collection_observation_epoch_by(cleared);
        }
    }
}

#[cfg(test)]
fn with_collection_observed_registry_locked<R>(f: impl FnOnce() -> R) -> R {
    observation_radix::with_insertion_locked(f)
}

#[cfg(test)]
#[path = "tests/collection_observed_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/collection_observed_registry_test.rs"]
mod registry_tests;
