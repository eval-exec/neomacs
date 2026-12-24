//! Overlay system for buffers.
//!
//! GNU Emacs exposes overlays as first-class Lisp objects whose identity
//! outlives deletion. The buffer owns the interval index, while the overlay
//! object owns plist, buffer membership, and endpoint state. NeoVM models that
//! split by keeping overlay objects on the GC heap and storing only live object
//! ids in each buffer's overlay index.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap};
use std::rc::Rc;

use rustc_hash::FxHashMap;

use crate::buffer::BufferId;
use neovm_value::error::Flow;
use neovm_value::gc_trace::GcTrace;
use neovm_value::heap_types::OverlayData;
use neovm_value::intern::{SymId, WellKnown};
use neovm_value::plist;
use neovm_value::value::scratch_bridge::{
    push_scratch_gc_root, restore_scratch_gc_roots, save_scratch_gc_roots,
};
use neovm_value::value::{Value, ValueKind, eq_value, eq_value_swp};
use smallvec::SmallVec;

pub use super::overlay_index::OverlayPropertyFilter;
use super::overlay_index::{
    EndpointKind, EndpointScanDirection, LiveOverlayIndex, OverlayBatchOrder, OverlayEditEffect,
    OverlayEditOrder, OverlayEndpoint, OverlayEndpointRecords, OverlayIdentity, OverlayIndex,
    OverlayTextEdit, category_property_bits, category_symbol_id_from_value,
};
use super::position::{CharPos0, EmacsByteLen, EmacsBytePos, EmacsByteRange};
use super::text::{TextEditRange, TextInsertion, TextReplacement};

/// One GNU `last_overlay_modification_hooks` entry (`buffer.c`): the running
/// hook list and the overlay that triggered it, recorded by the before-change
/// scan and replayed by the after-change scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct OverlayModificationHook {
    pub(crate) hook_list: Value,
    pub(crate) overlay: Value,
}

pub type Overlay = OverlayData;

/// A conversion snapshot owned by the buffer's exclusive mutator.
/// Numeric begins are GNU's old/new character-space numbers, independently
/// of the byte ranges authoritative in the interval index. No shared cache
/// or mutable Lisp state is published by these call-local records.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct OverlayPositionRemap {
    pub overlay: Value,
    pub old_range: EmacsByteRange,
    pub range: EmacsByteRange,
    pub old_begin: CharPos0,
    pub new_begin: CharPos0,
}

/// Caller-owned property semantics used by the core overlay precedence and
/// sweep machinery.
///
/// Layout uses this seam to compose category and alias lookup without moving
/// those policies into the interval index. Closures implement it directly,
/// while hot callers may use a concrete resolver and avoid dynamic dispatch.
pub trait OverlayPropertyResolver {
    fn value_for_overlay(&mut self, overlay: Value) -> Option<Value>;

    /// Conservative endpoint-index filter for this resolver. Arbitrary
    /// properties remain unfiltered; typed hot-property resolvers may opt into
    /// a mutation-maintained summary.
    fn endpoint_filter(&self) -> OverlayPropertyFilter {
        OverlayPropertyFilter::unfiltered()
    }
}

impl<F> OverlayPropertyResolver for F
where
    F: FnMut(Value) -> Option<Value>,
{
    fn value_for_overlay(&mut self, overlay: Value) -> Option<Value> {
        self(overlay)
    }
}

/// A property value proven to be non-nil.
///
/// This proof is required before an absent overlay property can initiate an
/// endpoint traversal.  It makes the redisplay performance contract explicit:
/// a wholly negative lookup has no operation capable of scanning the buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NonNilPropertyValue(Value);

impl NonNilPropertyValue {
    pub fn new(value: Value) -> Option<Self> {
        (!value.is_nil()).then_some(Self(value))
    }

    pub fn value(self) -> Value {
        self.0
    }
}

#[cfg(test)]
pub(crate) use neovm_value::heap_types::overlay_storage::instrumentation::overlays_at_node_visit_count;
#[cfg(test)]
pub(crate) use neovm_value::test_support::authority::reset_overlays_at_node_visit_count;

#[cfg(test)]
pub(crate) use neovm_value::heap_types::overlay_storage::instrumentation::overlay_iterator_frame_push_count;
#[cfg(test)]
pub(crate) use neovm_value::test_support::authority::reset_overlay_iterator_frame_push_count;

#[cfg(test)]
static OVERLAY_PROPERTY_EXTENT_INSPECTIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn reset_overlay_property_extent_inspection_count() {
    OVERLAY_PROPERTY_EXTENT_INSPECTIONS.store(0, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn overlay_property_extent_inspection_count() -> usize {
    OVERLAY_PROPERTY_EXTENT_INSPECTIONS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
static BEST_OVERLAY_CANDIDATE_INSPECTIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn reset_best_overlay_candidate_inspection_count() {
    BEST_OVERLAY_CANDIDATE_INSPECTIONS.store(0, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn best_overlay_candidate_inspection_count() -> usize {
    BEST_OVERLAY_CANDIDATE_INSPECTIONS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
static OVERLAY_EDIT_CANDIDATE_INSPECTIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn reset_overlay_edit_candidate_inspection_count() {
    OVERLAY_EDIT_CANDIDATE_INSPECTIONS.store(0, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn overlay_edit_candidate_inspection_count() -> usize {
    OVERLAY_EDIT_CANDIDATE_INSPECTIONS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
pub(super) fn record_overlay_edit_candidate_inspection() {
    OVERLAY_EDIT_CANDIDATE_INSPECTIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) use neovm_value::heap_types::overlay_storage::instrumentation::overlay_shift_node_visit_count;
#[cfg(test)]
pub(crate) use neovm_value::test_support::authority::reset_overlay_shift_node_visit_count;

#[cfg(test)]
pub(crate) use neovm_value::heap_types::overlay_storage::instrumentation::{
    endpoint_search_node_visit_count, record_endpoint_search_node_visit,
};
#[cfg(test)]
pub(crate) use neovm_value::test_support::authority::reset_endpoint_search_node_visit_count;

#[cfg(test)]
pub(crate) use neovm_value::heap_types::overlay_storage::instrumentation::endpoint_search_summary_shift_count;
#[cfg(test)]
pub(crate) use neovm_value::test_support::authority::reset_endpoint_search_summary_shift_count;

#[cfg(test)]
static ENDPOINT_PUBLICATION_INTERVAL_READS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn reset_endpoint_publication_interval_read_count() {
    ENDPOINT_PUBLICATION_INTERVAL_READS.store(0, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn endpoint_publication_interval_read_count() -> usize {
    ENDPOINT_PUBLICATION_INTERVAL_READS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
pub(super) fn record_endpoint_publication_interval_read() {
    ENDPOINT_PUBLICATION_INTERVAL_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) use neovm_value::heap_types::overlay_storage::instrumentation::overlay_full_enumeration_visit_count;
#[cfg(test)]
pub(crate) use neovm_value::test_support::authority::reset_overlay_full_enumeration_visit_count;

/// Preserve-precedence overlay copies. `cfg(test)` increments this inside
/// neovm-edit's own tests only. Every other build, including the editor,
/// increments it only while [`overlay_layout_stats_enabled`] is set, so a
/// stats-off run does not touch the atomic.
static OVERLAY_SNAPSHOT_COPIES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Index entries attached to a redisplay overlay view.
static OVERLAY_VIEW_ENTRIES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Overlay values a layout capture passed to the native root lease.
static OVERLAY_ROOTS_RETAINED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Whole-buffer `snapshot` calls that missed the cache and rebuilt.
static OVERLAY_WHOLE_BUFFER_REBUILDS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Live overlay records a layout walk visited. Stays zero until the live
/// view exists; the accepted-frame line still prints it.
static OVERLAY_LIVE_RECORDS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// One cached bool for `NEOMACS_LAYOUT_STATS_FILE`. Empty and unset stay
/// off. No thread-local. A later change to the environment does not retarget
/// the process.
pub(crate) fn overlay_layout_stats_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("NEOMACS_LAYOUT_STATS_FILE")
            .ok()
            .is_some_and(|path| !path.is_empty())
    })
}

#[inline]
fn note_overlay_layout_stat(counter: &std::sync::atomic::AtomicUsize, n: usize) {
    if n == 0 || !overlay_layout_stats_enabled() {
        return;
    }
    counter.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

/// Count of overlay values handed to one layout-capture root lease.
pub fn note_overlay_roots_retained(n: usize) {
    note_overlay_layout_stat(&OVERLAY_ROOTS_RETAINED, n);
}

#[inline]
pub(super) fn note_overlay_live_records_visited(n: usize) {
    note_overlay_layout_stat(&OVERLAY_LIVE_RECORDS, n);
}

/// Counters for one stretch of layout work. `take_overlay_layout_stats`
/// zeros them so each accepted frame's line is that frame's delta.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OverlayLayoutStats {
    pub copies: usize,
    pub view_entries: usize,
    pub roots: usize,
    pub rebuilds: usize,
    pub live_records: usize,
}

fn load_overlay_layout_stats(take: bool) -> OverlayLayoutStats {
    let load = |counter: &std::sync::atomic::AtomicUsize| {
        if take {
            counter.swap(0, std::sync::atomic::Ordering::Relaxed)
        } else {
            counter.load(std::sync::atomic::Ordering::Relaxed)
        }
    };
    OverlayLayoutStats {
        copies: load(&OVERLAY_SNAPSHOT_COPIES),
        view_entries: load(&OVERLAY_VIEW_ENTRIES),
        roots: load(&OVERLAY_ROOTS_RETAINED),
        rebuilds: load(&OVERLAY_WHOLE_BUFFER_REBUILDS),
        live_records: load(&OVERLAY_LIVE_RECORDS),
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn overlay_layout_stats() -> OverlayLayoutStats {
    load_overlay_layout_stats(false)
}

pub fn take_overlay_layout_stats() -> OverlayLayoutStats {
    load_overlay_layout_stats(true)
}

#[cfg(any(test, feature = "test-support"))]
pub fn reset_overlay_layout_stats() {
    OVERLAY_SNAPSHOT_COPIES.store(0, std::sync::atomic::Ordering::Relaxed);
    OVERLAY_VIEW_ENTRIES.store(0, std::sync::atomic::Ordering::Relaxed);
    OVERLAY_ROOTS_RETAINED.store(0, std::sync::atomic::Ordering::Relaxed);
    OVERLAY_WHOLE_BUFFER_REBUILDS.store(0, std::sync::atomic::Ordering::Relaxed);
    OVERLAY_LIVE_RECORDS.store(0, std::sync::atomic::Ordering::Relaxed);
}

/// Keys appended to the accepted-frame `NEOMACS_LAYOUT_STATS_FILE` line.
pub fn format_overlay_layout_stats(stats: OverlayLayoutStats) -> String {
    format!(
        "overlay_copies={} overlay_view_entries={} overlay_roots={} overlay_rebuilds={} overlay_live_records={}",
        stats.copies, stats.view_entries, stats.roots, stats.rebuilds, stats.live_records
    )
}

#[cfg(test)]
pub(crate) fn reset_overlay_snapshot_copy_count() {
    OVERLAY_SNAPSHOT_COPIES.store(0, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn overlay_snapshot_copy_count() -> usize {
    OVERLAY_SNAPSHOT_COPIES.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
static OVERLAY_CONTENT_COMPONENT_SCANS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn reset_overlay_content_component_scan_count() {
    OVERLAY_CONTENT_COMPONENT_SCANS.store(0, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn overlay_content_component_scan_count() -> usize {
    OVERLAY_CONTENT_COMPONENT_SCANS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
thread_local! {
    /// Every overlay hashed on this thread, by a rebuild or by an incremental
    /// update. Per thread, so tests sharing a process do not count each other.
    static OVERLAY_CONTENT_COMPONENT_HASHES: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_overlay_content_component_hash_count() -> usize {
    OVERLAY_CONTENT_COMPONENT_HASHES.take()
}

#[cfg(test)]
static OVERLAY_MIRROR_CANDIDATES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn reset_overlay_mirror_candidate_count() {
    OVERLAY_MIRROR_CANDIDATES.store(0, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn overlay_mirror_candidate_count() -> usize {
    OVERLAY_MIRROR_CANDIDATES.load(std::sync::atomic::Ordering::Relaxed)
}

/// How many range-view copy HEADERS (each with its copied plist spine) one
/// buffer's memo may retain. This is a count of current copies, not a byte
/// budget: payload sizes vary. The revision map is separately bounded by the
/// live captured serials, and the eviction queue is compacted well below any
/// unbounded growth. Retention follows the cap and the live overlay count --
/// never the window size or the number of redisplay captures/versions. The
/// working window (tens of overlays) stays far below the cap, while a long
/// scroll evicts the oldest copies in insertion order.
pub(crate) const SNAPSHOT_COPY_MEMO_CAP: usize = 4_096;

/// One read-only overlay copy handed to a layout range view.
///
/// Valid only while its `revision` matches the list's current snapshot-copy
/// revision: every write that can change what a copy would contain bumps that
/// ONE overlay's revision, so an unrelated write (hl-line moving between
/// lines, one overlay-put) does not invalidate the other copies. Observers
/// keep an old copy alive after a bump; range views never mutate it.
struct SnapshotCopyEntry {
    revision: u64,
    /// Insertion stamp; the eviction order deque carries a matching pair, so
    /// a stale queue entry (from a superseded copy) is skipped.
    stamp: u64,
    range: EmacsByteRange,
    front_advance: bool,
    rear_advance: bool,
    buffer: Option<BufferId>,
    copy: Value,
}

#[cfg(not(any(test, feature = "test-support")))]
pub struct OverlayList {
    index: OverlayIndex,
    snapshot: RefCell<Option<OverlaySnapshot>>,
    // Commutative multiset hash of the rendered overlay content: positions and
    // rendered plist properties. A membership, position or plist write adds or
    // subtracts one overlay's component, so the whole-buffer digest redisplay
    // compares every frame is O(1). Bulk changes (a text edit shifting many
    // overlays, a remap) mark it dirty and rebuild once on demand.
    content_component_sum: Cell<u64>,
    content_unhashable: Cell<usize>,
    content_dirty: Cell<bool>,
    // A window-range view captured by `snapshot_in_range` answers completely
    // only for positions at or after the capture floor. A layout query below
    // that floor sees a subset of the overlays, so redisplay must discard the
    // attempt and retry with the whole-buffer view. None on a whole-buffer
    // list, which makes the start-side check a no-op there.
    view_query_floor: Option<EmacsBytePos>,
    view_query_underflow: Cell<bool>,
    // Range-view copies keyed by the source overlay's creation serial, with
    // the per-overlay revision each copy was made at. Writes bump only the
    // written overlay's revision; a deletion forgets its entry. The copies are
    // read only, so several range views can share one (see `GcTrace`).
    snapshot_copy_revisions: RefCell<FxHashMap<u64, u64>>,
    snapshot_copies: RefCell<FxHashMap<u64, SnapshotCopyEntry>>,
    snapshot_copy_stamp: Cell<u64>,
    snapshot_copy_insert_order: RefCell<std::collections::VecDeque<(u64, u64)>>,
}
#[cfg(any(test, feature = "test-support"))]
pub struct OverlayList {
    pub(crate) index: OverlayIndex,
    snapshot: RefCell<Option<OverlaySnapshot>>,
    // See the production struct's comment.
    content_component_sum: Cell<u64>,
    content_unhashable: Cell<usize>,
    content_dirty: Cell<bool>,
    view_query_floor: Option<EmacsBytePos>,
    view_query_underflow: Cell<bool>,
    // See the production struct's comment.
    snapshot_copy_revisions: RefCell<FxHashMap<u64, u64>>,
    snapshot_copies: RefCell<FxHashMap<u64, SnapshotCopyEntry>>,
    snapshot_copy_stamp: Cell<u64>,
    snapshot_copy_insert_order: RefCell<std::collections::VecDeque<(u64, u64)>>,
}

/// An evaluator-owned immutable overlay index. Like overlay plist values,
/// this contains Lisp objects and must not cross to a layout worker.
#[derive(Clone)]
pub struct OverlaySnapshot(Rc<OverlayList>);

impl std::ops::Deref for OverlaySnapshot {
    type Target = OverlayList;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// One overlay's contribution to the commutative content hash. A category
/// indirection cannot be hashed from the overlay alone.
#[derive(Clone, Copy)]
enum OverlayContentComponent {
    Hashable(u64),
    CategoryIndirection,
}

#[derive(Clone, Copy)]
enum OverlayCloneIdentity {
    /// GNU `copy_overlays`: the destination owns distinct Lisp objects.
    Fresh,
    /// A read snapshot owns distinct objects and position handles, but keeps
    /// the precedence identity observed at snapshot time.
    PreservePrecedence,
}

impl Clone for OverlayList {
    /// GNU `copy_overlays`: clone each Lisp overlay object and publish a fresh
    /// buffer-owned index. Sharing either the object or a partially cloned
    /// index would let a move in one indirect buffer corrupt the other.
    fn clone(&self) -> Self {
        self.clone_with_identity(OverlayCloneIdentity::Fresh)
    }
}

impl OverlayList {
    /// Reuse the immutable index until a membership, position or plist write.
    /// The live buffer roots the cached Lisp objects; callers never receive a
    /// mutable handle to the cached index. Mutation drops the cache without
    /// changing an observer already using the previous snapshot.
    ///
    /// Text edits and `overlay-put` are the exception while no observer holds
    /// the cache: they apply the same write to the cached copy, so typing in a
    /// buffer with many overlays does not re-create every overlay object. A
    /// copy kept this way keeps its object identity, as the live overlay it
    /// mirrors does, so `bits()` of a snapshot copy no longer changes on every
    /// edit or plist write.
    pub fn snapshot(&self) -> OverlaySnapshot {
        if let Some(snapshot) = self.snapshot.borrow().as_ref() {
            return snapshot.clone();
        }
        note_overlay_layout_stat(&OVERLAY_WHOLE_BUFFER_REBUILDS, 1);
        let snapshot = OverlaySnapshot(Rc::new(self.snapshot_clone()));
        *self.snapshot.borrow_mut() = Some(snapshot.clone());
        snapshot
    }

    /// Immutable view of the overlays a layout walk can observe inside
    /// `range`. Unlike [`Self::snapshot`] it copies only the in-range entries,
    /// so its cost follows the window, not the buffer's overlay count.
    pub(crate) fn snapshot_in_range(&self, range: EmacsByteRange) -> OverlaySnapshot {
        let mut view = self.snapshot_clone_in_range(range);
        // The captured view is complete from this floor up: the index query
        // above starts one position before the span so that an overlay ending
        // exactly at `range.start` is still present for its after-string.
        view.view_query_floor = Some(Self::view_query_range(range).start());
        OverlaySnapshot(Rc::new(view))
    }

    fn invalidate_snapshot(&mut self) {
        self.snapshot.get_mut().take();
    }

    /// The copy revision of one live overlay. A range-view copy made at a
    /// different revision is stale. Writes bump only the written overlay, so
    /// an unrelated write (hl-line moving between lines) still reuses the
    /// other overlays' copies.
    fn snapshot_copy_revision(&self, serial: u64) -> u64 {
        self.snapshot_copy_revisions
            .borrow()
            .get(&serial)
            .copied()
            .unwrap_or(0)
    }

    /// Invalidate one overlay's range-view copy. Called by every write that
    /// can change what a copy of it would contain: plist writes, position and
    /// advance-flag changes, retargets, and text-edit effects.
    ///
    /// With no memo copy there is nothing reusable to invalidate, so a write
    /// to an overlay this list never captured records no revision. That keeps
    /// the map bounded by captured live overlays: `overlay-put` on an overlay
    /// before it is inserted, or on a detached one, allocates no state here.
    /// A later capture always makes a fresh copy and records the revision it
    /// was made at, so skipping the bump cannot let a stale entry survive.
    fn bump_snapshot_copy_revision(&mut self, overlay: Value) {
        let Some(serial) = overlay.as_overlay_data().map(|data| data.serial.get()) else {
            return;
        };
        // The superseded copy stays alive for any observer that already holds
        // it; dropping the entry lets a later capture replace it.
        if self.snapshot_copies.get_mut().remove(&serial).is_none() {
            return;
        }
        let revisions = self.snapshot_copy_revisions.get_mut();
        let revision = revisions.entry(serial).or_insert(0);
        *revision = revision.wrapping_add(1);
    }

    /// An overlay left this list: it can never be captured here again, so its
    /// revision and copy would only retain storage.
    fn forget_snapshot_copy(&mut self, overlay: Value) {
        let Some(serial) = overlay.as_overlay_data().map(|data| data.serial.get()) else {
            return;
        };
        self.snapshot_copy_revisions.get_mut().remove(&serial);
        self.snapshot_copies.get_mut().remove(&serial);
    }

    fn clear_snapshot_copies(&mut self) {
        self.snapshot_copy_revisions.get_mut().clear();
        self.snapshot_copies.get_mut().clear();
        self.snapshot_copy_insert_order.get_mut().clear();
    }

    /// Bound the range-view memo: evict the oldest inserted copies until it
    /// is back under [`SNAPSHOT_COPY_MEMO_CAP`]. Stale order entries (a copy
    /// superseded by a bump, or forgotten) are skipped, and a long-lived map
    /// under the cap periodically compacts its queue.
    fn trim_snapshot_copy_memo(&self) {
        let mut order = self.snapshot_copy_insert_order.borrow_mut();
        loop {
            if self.snapshot_copies.borrow().len() > SNAPSHOT_COPY_MEMO_CAP {
                let Some((serial, stamp)) = order.pop_front() else {
                    break;
                };
                let mut copies = self.snapshot_copies.borrow_mut();
                if copies
                    .get(&serial)
                    .is_some_and(|entry| entry.stamp == stamp)
                {
                    copies.remove(&serial);
                }
                continue;
            }
            if order.len() > SNAPSHOT_COPY_MEMO_CAP * 4 {
                let copies = self.snapshot_copies.borrow();
                order.retain(|(serial, stamp)| {
                    copies
                        .get(serial)
                        .is_some_and(|entry| entry.stamp == *stamp)
                });
            }
            break;
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn snapshot_copy_memo_len_for_test(&self) -> usize {
        self.snapshot_copies.borrow().len()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn snapshot_copy_revision_len_for_test(&self) -> usize {
        self.snapshot_copy_revisions.borrow().len()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn snapshot_copy_memo_contains_for_test(&self, serial: u64) -> bool {
        self.snapshot_copies.borrow().contains_key(&serial)
    }

    /// Keep the cached snapshot only if no observer shares it and `update`
    /// brought it to the live state; otherwise drop it. A shared snapshot
    /// belongs to a walk whose Lisp callback is mutating this buffer, and
    /// that walk must keep seeing what it captured. `update` receives the
    /// live index and runs only when there is an unshared cache to update.
    fn retain_snapshot_if(&mut self, update: impl FnOnce(&OverlayIndex, &mut OverlayList) -> bool) {
        let Self {
            index, snapshot, ..
        } = self;
        let cache = snapshot.get_mut();
        let retained = cache
            .as_mut()
            .and_then(|snapshot| Rc::get_mut(&mut snapshot.0))
            .is_some_and(|snapshot| update(index, snapshot));
        if !retained {
            cache.take();
        }
    }

    /// Mirror a plist write on `source` onto this snapshot's copy of it: the
    /// indexed overlay carrying the source's precedence serial, which shares
    /// the source's start because every position write reaches both lists.
    /// The search examines at most `MIRROR_CANDIDATE_LIMIT` overlays touching
    /// that start. Past it the cache is dropped, so a write never costs more
    /// than a bounded search, as the next snapshot's rebuild is paid anyway.
    fn mirror_plist_write(
        &mut self,
        source: Value,
        start: EmacsBytePos,
        added_prop: Option<Value>,
        category_delta: Option<(Option<SymId>, Option<SymId>)>,
    ) -> bool {
        const MIRROR_CANDIDATE_LIMIT: usize = 32;
        let source = source
            .as_overlay_data()
            .expect("overlay_put received a non-overlay value");
        let serial = source.serial;
        let mut candidates = self.index.overlays_touching_iter(start);
        let mut found = None;
        for candidate in candidates.by_ref().take(MIRROR_CANDIDATE_LIMIT) {
            #[cfg(test)]
            OVERLAY_MIRROR_CANDIDATES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if overlay_identity_key(candidate) == serial && found.replace(candidate).is_some() {
                return false;
            }
        }
        let (Some(copy), None) = (found, candidates.next()) else {
            return false;
        };
        drop(candidates);
        let Ok(plist) = neovm_value::sequence_copy::copy_sequence_with_symbols(
            source.plist,
            neovm_value::tagged::SymbolMode::Bare,
        ) else {
            return false;
        };
        let _ = copy.with_overlay_data_mut(|data| {
            data.plist = plist;
        });
        self.content_dirty.set(true);
        self.invalidate_snapshot();
        // `overlay_put` is the only plist mutator and already resolved whether
        // a new key was prepended (`added_prop = Some`) or an existing key's
        // value was overwritten in place (`added_prop = None`). Mirror that
        // exact index update instead of rescanning the full plist keys.
        if let Some(prop) = added_prop {
            self.index
                .overlay_property_key_added_to_member(copy, prop, category_delta);
        } else if let Some((old_cat, new_cat)) = category_delta {
            self.index.overlay_category_changed(old_cat, new_cat);
        } else {
            self.index.bump_generation();
        }
        true
    }

    /// Apply a text edit to this list's index and overlay objects.
    fn apply_text_edit(&mut self, edit: OverlayTextEdit) -> OverlayEditOrder {
        // A text edit shifts or evaporates an unbounded number of overlays;
        // rebuild the commutative component sum once on the next digest.
        self.content_dirty.set(true);
        let outcome = self.index.adjust_for_text_edit(edit);
        self.apply_edit_effects(outcome.effects);
        outcome.order
    }

    /// GNU adjusts overlays in place on every insertion and deletion. The
    /// cached snapshot holds the same ranges, advance flags and plists in the
    /// same query order, so an order-preserving edit gives it the live result
    /// without re-creating its overlays. A front-advance reinsertion consults
    /// the live tree's topology, which the batch-built copy does not share.
    fn adjust_for_text_edit(&mut self, edit: OverlayTextEdit) {
        let order = self.apply_text_edit(edit);
        self.retain_snapshot_if(|_, snapshot| {
            snapshot.invalidate_snapshot();
            order == OverlayEditOrder::Preserved
                && snapshot.apply_text_edit(edit) == OverlayEditOrder::Preserved
        });
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Run the index's invariant check (VIS read arm, lead #1052).  The
    /// `index` field is `pub(crate)` in every arm; these forwarders are the
    /// only cross-crate read routes, and they never expose the index handle.
    pub(crate) fn assert_index_invariants_for_test(&self) {
        self.index.assert_invariants();
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Copied index range lookup (VIS read arm, lead #1052).
    pub(crate) fn index_range_for_test(&self, overlay: Value) -> Option<EmacsByteRange> {
        self.index.range(overlay)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Copied index property-filter answer (VIS read arm, lead #1052).
    pub(crate) fn index_may_contain_property_for_test(&self, property: Value) -> bool {
        self.index.may_contain_property(property)
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn index_mut(&mut self) -> &mut OverlayIndex {
        self.invalidate_snapshot();
        &mut self.index
    }

    /// Copy the list for an immutable observer such as redisplay.
    ///
    /// Snapshot overlays require independent position handles, so they cannot
    /// share the live Lisp objects. They do preserve each source object's
    /// precedence serial: changing that serial would change GNU's final
    /// `compare_overlays` tiebreak merely because redisplay took a snapshot.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn snapshot_clone(&self) -> Self {
        self.clone_selected_with_identity(
            self.index.all_ascending(),
            OverlayCloneIdentity::PreservePrecedence,
            false,
        )
    }

    /// Copy only the overlays an observer can read inside `range`.
    ///
    /// A layout walk reads overlays through a window-bounded view, so copying
    /// the whole buffer's overlay set makes redisplay O(total overlays). The
    /// query includes overlays that start before the range and overlap it and
    /// empty overlays inside it, exactly the set a query at an in-range
    /// position can observe.
    ///
    /// Private so the sole way to obtain a memoized range view is
    /// [`Self::snapshot_in_range`], which wraps the result in an immutable
    /// [`OverlaySnapshot`] and enforces the frozen-observer invariant by
    /// construction.
    fn snapshot_clone_in_range(&self, range: EmacsByteRange) -> Self {
        self.clone_selected_with_identity(
            self.index
                .overlays_in_region(Self::view_query_range(range), range.end()),
            OverlayCloneIdentity::PreservePrecedence,
            true,
        )
    }

    /// Include overlays that end exactly at `range.start`: a query at that
    /// position can still read their after-string. The end is kept exclusive
    /// through `accessible_end = range.end()` in the index query.
    fn view_query_range(range: EmacsByteRange) -> EmacsByteRange {
        EmacsByteRange::new(
            EmacsBytePos::new(range.start().get().saturating_sub(1)),
            range.end(),
        )
    }

    fn clone_with_identity(&self, identity: OverlayCloneIdentity) -> Self {
        self.clone_selected_with_identity(self.index.all_ascending(), identity, false)
    }

    fn clone_selected_with_identity(
        &self,
        selected: Vec<Value>,
        identity: OverlayCloneIdentity,
        memoize: bool,
    ) -> Self {
        let memoize = memoize && matches!(identity, OverlayCloneIdentity::PreservePrecedence);
        // One cached-bool load for the whole clone. Tests count every
        // preserve-copy with the env unset; the editor counts only while
        // layout stats are on. `cfg!(test)` is false in the editor binary,
        // so a stats-off run does not touch the copy atomic.
        let count_preserve_copies = matches!(identity, OverlayCloneIdentity::PreservePrecedence)
            && (cfg!(test) || overlay_layout_stats_enabled());
        let saved_roots = save_scratch_gc_roots();
        let entries: Vec<_> = selected
            .into_iter()
            .map(|overlay| {
                let data = overlay
                    .as_overlay_data()
                    .expect("overlay index contains a non-overlay value");
                let range = overlay_data_range(data);
                let serial = data.serial.get();
                // An unchanged overlay reuses its read-only range-view copy:
                // same revision, position, advance flags and buffer. Only a
                // write to this overlay bumps its revision, so an unrelated
                // write does not force a re-copy here.
                let revision = self.snapshot_copy_revision(serial);
                let reusable = if memoize {
                    self.snapshot_copies
                        .borrow()
                        .get(&serial)
                        .filter(|entry| {
                            entry.revision == revision
                                && entry.range == range
                                && entry.front_advance == data.front_advance
                                && entry.rear_advance == data.rear_advance
                                && entry.buffer == data.buffer
                        })
                        .map(|entry| entry.copy)
                } else {
                    None
                };
                let copy = if let Some(copy) = reusable {
                    push_scratch_gc_root(copy);
                    copy
                } else {
                    // `copy-sequence`'s body with its arity check proven by the
                    // single argument: the value-core copy in bare-symbol mode.
                    let plist = neovm_value::sequence_copy::copy_sequence_with_symbols(
                        data.plist,
                        neovm_value::tagged::SymbolMode::Bare,
                    )
                    .expect("a live overlay must carry a copyable plist");
                    push_scratch_gc_root(plist);
                    // GNU `copy_overlays` publishes distinct objects; redisplay
                    // observer copies must preserve the source's precedence
                    // identity or taking a snapshot could change a tie's winner.
                    let copy = Value::make_overlay(neovm_value::heap_types::OverlayDataInit {
                        serial: match identity {
                            OverlayCloneIdentity::Fresh => {
                                neovm_value::heap_types::OverlaySerialSource::Mint
                            }
                            OverlayCloneIdentity::PreservePrecedence => {
                                neovm_value::heap_types::OverlaySerialSource::Preserved(data.serial)
                            }
                        },
                        plist,
                        buffer: data.buffer,
                        start: range.start().get(),
                        end: range.end().get(),
                        front_advance: data.front_advance,
                        rear_advance: data.rear_advance,
                    });
                    push_scratch_gc_root(copy);
                    // Several range views may share this one read-only copy.
                    // Each observer answers range queries from its OWN index
                    // and the copy keeps its frozen `(start, end)` without
                    // mutating `position_handle`, so reusing it across range
                    // views never bumps `LispCollectionRevision` or invalidates
                    // an earlier `CollectionReads` certificate. A changed live
                    // range makes a fresh copy instead.
                    if memoize {
                        let stamp = self.snapshot_copy_stamp.get().wrapping_add(1);
                        self.snapshot_copy_stamp.set(stamp);
                        self.snapshot_copy_insert_order
                            .borrow_mut()
                            .push_back((serial, stamp));
                        self.snapshot_copies.borrow_mut().insert(
                            serial,
                            SnapshotCopyEntry {
                                revision,
                                stamp,
                                range,
                                front_advance: data.front_advance,
                                rear_advance: data.rear_advance,
                                buffer: data.buffer,
                                copy,
                            },
                        );
                        self.trim_snapshot_copy_memo();
                    }
                    if count_preserve_copies {
                        OVERLAY_SNAPSHOT_COPIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    copy
                };
                (copy, range)
            })
            .collect();
        let mut cloned = Self::new();
        let batch_order = match identity {
            // GNU `copy_overlays` attaches copies in the source tree's
            // ascending traversal order, intentionally reversing equal-start
            // nodes in the destination tree.
            OverlayCloneIdentity::Fresh => OverlayBatchOrder::AttachmentSequence,
            // Redisplay snapshots are observers, so their raw query order must
            // remain identical to the live buffer.
            OverlayCloneIdentity::PreservePrecedence => OverlayBatchOrder::AscendingQueryOrder,
        };
        let attached = if memoize {
            cloned
                .index
                .attach_batch_frozen_observer(&entries, batch_order)
        } else {
            cloned.index.attach_batch(&entries, batch_order)
        };
        debug_assert!(attached, "fresh overlay clone index rejected its batch");
        if attached && matches!(identity, OverlayCloneIdentity::PreservePrecedence) {
            note_overlay_layout_stat(&OVERLAY_VIEW_ENTRIES, entries.len());
        }
        cloned.content_dirty.set(true);
        restore_scratch_gc_roots(saved_roots);
        cloned
    }
}

/// A non-nil overlay property together with the overlay that won GNU
/// precedence at one position.
///
/// Construction is private so an absent or nil property cannot be passed to an
/// exact-extent query.  Callers must discover a positive winner first.
#[derive(Clone, Copy, Debug)]
pub struct OverlayPropertyWinner {
    overlay: Value,
    value: NonNilPropertyValue,
}

impl PartialEq for OverlayPropertyWinner {
    fn eq(&self, other: &Self) -> bool {
        eq_value(&self.overlay, &other.overlay) && self.value == other.value
    }
}

impl Eq for OverlayPropertyWinner {}

impl OverlayPropertyWinner {
    fn new(overlay: Value, value: NonNilPropertyValue) -> Self {
        Self { overlay, value }
    }

    pub fn overlay(self) -> Value {
        self.overlay
    }

    pub fn value(self) -> Value {
        self.value.value()
    }
}

/// Result of a cheap overlay-property lookup at one position.
pub enum OverlayPropertyAtPoint<'a, R> {
    Present(OverlayPropertyResolution<'a, R>),
    Vacant(OverlayPropertyVacancy<'a, R>),
}

/// A positive overlay-property resolution, bound to the index and resolver
/// that proved it.
///
/// Its exact-extent operation consumes the resolution, so callers cannot mix
/// a winner with another overlay list, window, position, or property resolver.
/// Shared read surface implemented by both a captured [`OverlayList`] and a
/// generation-checked [`LiveOverlayView`].
pub trait OverlayRead {
    fn is_empty(&self) -> bool;
    fn note_query_at_emacs_byte_pos(&self, pos: EmacsBytePos);
    fn may_contain_property(&self, property: Value) -> bool;
    fn overlay_plist(&self, overlay: Value) -> Option<Value>;
    fn overlay_get_named(&self, overlay: Value, prop_name: Value) -> Option<Value>;
    fn overlay_applies_to_window(&self, overlay: Value, window_id: Option<u64>) -> bool;
    fn overlay_start_emacs_byte_pos(&self, overlay: Value) -> Option<EmacsBytePos>;
    fn overlay_end_emacs_byte_pos(&self, overlay: Value) -> Option<EmacsBytePos>;
    fn overlays_at_emacs_byte_pos(&self, pos: EmacsBytePos) -> Vec<Value>;
    fn overlays_in_emacs_byte_range(&self, range: EmacsByteRange) -> Vec<Value>;
    fn overlays_with_ranges_in_emacs_byte_range(
        &self,
        range: EmacsByteRange,
    ) -> Vec<(Value, EmacsByteRange)>;
    fn overlays_in_gnu_lists_order(&self) -> Vec<Value>;
    fn next_boundary_after_emacs_byte_pos(&self, pos: EmacsBytePos) -> Option<EmacsBytePos>;
    fn next_property_boundary_after_until_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        limit: EmacsBytePos,
        properties: &[Value],
    ) -> Option<EmacsBytePos>;
    fn highest_priority_overlay_property_value_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        property: Value,
        window_id: Option<u64>,
    ) -> Option<Value>;
    fn sort_overlay_ids_by_priority_desc(&self, overlay_ids: &mut [Value]);
    fn sort_overlay_ids_by_priority_desc_with(
        &self,
        overlay_ids: &mut [Value],
        priority_of: OverlayPriorityLookup,
    );
    fn iter_overlays_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> impl Iterator<Item = Value> + '_;
    fn iter_overlays_in_accessible_emacs_byte_range(
        &self,
        range: EmacsByteRange,
        accessible_end: EmacsBytePos,
    ) -> impl Iterator<Item = Value> + '_;
    fn resolve_overlay_property_at_emacs_byte_pos<R>(
        &self,
        pos: EmacsBytePos,
        window_id: Option<u64>,
        property_value: R,
    ) -> OverlayPropertyAtPoint<'_, R>
    where
        R: OverlayPropertyResolver;
}

/// Scoped, generation-checked read view onto a buffer's live overlay tree.
///
/// Holds cloned `Arc` handles to the buffer's interval tree and shared core,
/// never `&Buffer`. Copies no overlays and retains no root lease. Every read
/// takes a short guard, verifies `core.generation == stamp`, latches `stale`
/// on any mismatch (returning empty/`None`/`false` without dereferencing
/// overlay objects), and drops all guards before returning.
#[derive(Clone, Debug)]
pub struct LiveOverlayView {
    index: LiveOverlayIndex,
    stale: Cell<bool>,
}

impl LiveOverlayView {
    /// Whether the live overlay index has advanced past this view's stamp.
    pub fn is_stale(&self) -> bool {
        self.index.is_stale(&self.stale)
    }

    /// Generation stamp recorded when this view was created.
    pub fn generation_stamp(&self) -> u64 {
        self.index.stamp()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty(&self.stale)
    }

    pub fn may_contain_property(&self, property: Value) -> bool {
        self.index.may_contain_property(property, &self.stale)
    }

    pub fn overlay_plist(&self, overlay: Value) -> Option<Value> {
        if self.is_stale() {
            return None;
        }
        let contained = self.index.contains(overlay, &self.stale);
        if self.stale.get() {
            return None;
        }
        if contained || overlay_live_buffer(overlay).is_none() {
            return overlay.as_overlay_data().map(|data| data.plist);
        }
        None
    }

    pub fn overlay_get_named(&self, overlay: Value, prop_name: Value) -> Option<Value> {
        if self.is_stale() {
            return None;
        }
        overlay_property_named(overlay, prop_name)
    }

    pub fn overlay_applies_to_window(&self, overlay: Value, window_id: Option<u64>) -> bool {
        if self.is_stale() {
            return false;
        }
        overlay_applies_to_window(overlay, window_id)
    }

    pub fn overlay_start_emacs_byte_pos(&self, overlay: Value) -> Option<EmacsBytePos> {
        if self.is_stale() {
            return None;
        }
        overlay_live_buffer(overlay)?;
        self.index
            .range(overlay, &self.stale)
            .map(EmacsByteRange::start)
    }

    pub fn overlay_end_emacs_byte_pos(&self, overlay: Value) -> Option<EmacsBytePos> {
        if self.is_stale() {
            return None;
        }
        overlay_live_buffer(overlay)?;
        self.index
            .range(overlay, &self.stale)
            .map(EmacsByteRange::end)
    }

    pub fn overlays_at_emacs_byte_pos(&self, pos: EmacsBytePos) -> Vec<Value> {
        self.index.overlays_at(pos, &self.stale)
    }

    pub fn overlays_in_emacs_byte_range(&self, range: EmacsByteRange) -> Vec<Value> {
        self.index
            .overlays_in_region(range, range.end(), &self.stale)
    }

    pub fn overlays_with_ranges_in_emacs_byte_range(
        &self,
        range: EmacsByteRange,
    ) -> Vec<(Value, EmacsByteRange)> {
        self.index
            .overlays_with_ranges_in_region(range, range.end(), &self.stale)
    }

    pub fn overlays_in_gnu_lists_order(&self) -> Vec<Value> {
        self.index.all_ascending(&self.stale)
    }

    pub fn next_boundary_after_emacs_byte_pos(&self, pos: EmacsBytePos) -> Option<EmacsBytePos> {
        self.index
            .next_boundary_after(pos, EmacsBytePos::new(usize::MAX), &self.stale)
    }

    pub fn next_property_boundary_after_until_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        limit: EmacsBytePos,
        properties: &[Value],
    ) -> Option<EmacsBytePos> {
        if pos >= limit
            || !properties
                .iter()
                .any(|&property| self.may_contain_property(property))
        {
            return None;
        }
        self.index.next_boundary_after_matching_no_publish(
            pos,
            limit,
            OverlayPropertyFilter::for_properties(properties.iter().copied()),
            &self.stale,
        )
    }

    pub fn highest_priority_overlay_property_value_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        property: Value,
        window_id: Option<u64>,
    ) -> Option<Value> {
        // `overlay_property_named` checks direct plist keys only, so an absent
        // direct key proves no live overlay carries `property` without reading
        // any plist cons cell or publishing the lazy endpoint tree.
        if !self.may_contain_property(property) {
            return None;
        }
        match self.resolve_overlay_property_at_emacs_byte_pos(pos, window_id, |overlay| {
            overlay_property_named(overlay, property)
        }) {
            OverlayPropertyAtPoint::Present(resolution) => Some(resolution.value()),
            OverlayPropertyAtPoint::Vacant(_) => None,
        }
    }

    pub fn sort_overlay_ids_by_priority_desc(&self, overlay_ids: &mut [Value]) {
        self.sort_overlay_ids_by_priority_desc_with(overlay_ids, &overlay_plist_priority);
    }

    pub fn sort_overlay_ids_by_priority_desc_with(
        &self,
        overlay_ids: &mut [Value],
        priority_of: OverlayPriorityLookup,
    ) {
        if overlay_ids.len() < 2 || self.is_stale() {
            return;
        }
        sort_overlay_ids_by_priority_desc_impl(overlay_ids, priority_of);
    }

    pub fn iter_overlays_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> impl Iterator<Item = Value> + '_ {
        self.index.overlays_at_small(pos, &self.stale).into_iter()
    }

    pub fn iter_overlays_in_accessible_emacs_byte_range(
        &self,
        range: EmacsByteRange,
        accessible_end: EmacsBytePos,
    ) -> impl Iterator<Item = Value> + '_ {
        self.index
            .overlays_in_region_small(range, accessible_end, &self.stale)
            .into_iter()
    }

    pub fn resolve_overlay_property_at_emacs_byte_pos<R>(
        &self,
        pos: EmacsBytePos,
        window_id: Option<u64>,
        mut property_value: R,
    ) -> OverlayPropertyAtPoint<'_, R>
    where
        R: OverlayPropertyResolver,
    {
        let source = OverlayReadRef::Live(self);
        let mut active = source.active_property_overlays_at(pos, window_id, &mut property_value);
        match active.winner() {
            Some(winner) => OverlayPropertyAtPoint::Present(OverlayPropertyResolution {
                overlays: source,
                at: pos,
                window_id,
                winner,
                active,
                property_value,
            }),
            None => OverlayPropertyAtPoint::Vacant(OverlayPropertyVacancy {
                overlays: source,
                at: pos,
                window_id,
                active,
                property_value,
            }),
        }
    }
}

impl OverlayRead for OverlayList {
    fn is_empty(&self) -> bool {
        OverlayList::is_empty(self)
    }
    fn note_query_at_emacs_byte_pos(&self, pos: EmacsBytePos) {
        OverlayList::note_overlay_view_query(self, pos);
    }
    fn may_contain_property(&self, property: Value) -> bool {
        OverlayList::may_contain_property(self, property)
    }
    fn overlay_plist(&self, overlay: Value) -> Option<Value> {
        OverlayList::overlay_plist(self, overlay)
    }
    fn overlay_get_named(&self, overlay: Value, prop_name: Value) -> Option<Value> {
        OverlayList::overlay_get_named(self, overlay, prop_name)
    }
    fn overlay_applies_to_window(&self, overlay: Value, window_id: Option<u64>) -> bool {
        OverlayList::overlay_applies_to_window(self, overlay, window_id)
    }
    fn overlay_start_emacs_byte_pos(&self, overlay: Value) -> Option<EmacsBytePos> {
        OverlayList::overlay_start_emacs_byte_pos(self, overlay)
    }
    fn overlay_end_emacs_byte_pos(&self, overlay: Value) -> Option<EmacsBytePos> {
        OverlayList::overlay_end_emacs_byte_pos(self, overlay)
    }
    fn overlays_at_emacs_byte_pos(&self, pos: EmacsBytePos) -> Vec<Value> {
        OverlayList::overlays_at_emacs_byte_pos(self, pos)
    }
    fn overlays_in_emacs_byte_range(&self, range: EmacsByteRange) -> Vec<Value> {
        OverlayList::overlays_in_emacs_byte_range(self, range)
    }
    fn overlays_with_ranges_in_emacs_byte_range(
        &self,
        range: EmacsByteRange,
    ) -> Vec<(Value, EmacsByteRange)> {
        OverlayList::overlays_with_ranges_in_emacs_byte_range(self, range)
    }
    fn overlays_in_gnu_lists_order(&self) -> Vec<Value> {
        OverlayList::overlays_in_gnu_lists_order(self)
    }
    fn next_boundary_after_emacs_byte_pos(&self, pos: EmacsBytePos) -> Option<EmacsBytePos> {
        OverlayList::next_boundary_after_emacs_byte_pos(self, pos)
    }
    fn next_property_boundary_after_until_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        limit: EmacsBytePos,
        properties: &[Value],
    ) -> Option<EmacsBytePos> {
        OverlayList::next_property_boundary_after_until_emacs_byte_pos(self, pos, limit, properties)
    }
    fn highest_priority_overlay_property_value_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        property: Value,
        window_id: Option<u64>,
    ) -> Option<Value> {
        OverlayList::highest_priority_overlay_property_value_at_emacs_byte_pos(
            self, pos, property, window_id,
        )
    }
    fn sort_overlay_ids_by_priority_desc(&self, overlay_ids: &mut [Value]) {
        OverlayList::sort_overlay_ids_by_priority_desc(self, overlay_ids)
    }
    fn sort_overlay_ids_by_priority_desc_with(
        &self,
        overlay_ids: &mut [Value],
        priority_of: OverlayPriorityLookup,
    ) {
        OverlayList::sort_overlay_ids_by_priority_desc_with(self, overlay_ids, priority_of)
    }
    fn iter_overlays_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> impl Iterator<Item = Value> + '_ {
        OverlayList::iter_overlays_at_emacs_byte_pos(self, pos)
    }
    fn iter_overlays_in_accessible_emacs_byte_range(
        &self,
        range: EmacsByteRange,
        accessible_end: EmacsBytePos,
    ) -> impl Iterator<Item = Value> + '_ {
        OverlayList::iter_overlays_in_accessible_emacs_byte_range(self, range, accessible_end)
    }
    fn resolve_overlay_property_at_emacs_byte_pos<R>(
        &self,
        pos: EmacsBytePos,
        window_id: Option<u64>,
        property_value: R,
    ) -> OverlayPropertyAtPoint<'_, R>
    where
        R: OverlayPropertyResolver,
    {
        OverlayList::resolve_overlay_property_at_emacs_byte_pos(
            self,
            pos,
            window_id,
            property_value,
        )
    }
}

impl OverlayRead for LiveOverlayView {
    fn is_empty(&self) -> bool {
        LiveOverlayView::is_empty(self)
    }
    fn note_query_at_emacs_byte_pos(&self, _pos: EmacsBytePos) {}
    fn may_contain_property(&self, property: Value) -> bool {
        LiveOverlayView::may_contain_property(self, property)
    }
    fn overlay_plist(&self, overlay: Value) -> Option<Value> {
        LiveOverlayView::overlay_plist(self, overlay)
    }
    fn overlay_get_named(&self, overlay: Value, prop_name: Value) -> Option<Value> {
        LiveOverlayView::overlay_get_named(self, overlay, prop_name)
    }
    fn overlay_applies_to_window(&self, overlay: Value, window_id: Option<u64>) -> bool {
        LiveOverlayView::overlay_applies_to_window(self, overlay, window_id)
    }
    fn overlay_start_emacs_byte_pos(&self, overlay: Value) -> Option<EmacsBytePos> {
        LiveOverlayView::overlay_start_emacs_byte_pos(self, overlay)
    }
    fn overlay_end_emacs_byte_pos(&self, overlay: Value) -> Option<EmacsBytePos> {
        LiveOverlayView::overlay_end_emacs_byte_pos(self, overlay)
    }
    fn overlays_at_emacs_byte_pos(&self, pos: EmacsBytePos) -> Vec<Value> {
        LiveOverlayView::overlays_at_emacs_byte_pos(self, pos)
    }
    fn overlays_in_emacs_byte_range(&self, range: EmacsByteRange) -> Vec<Value> {
        LiveOverlayView::overlays_in_emacs_byte_range(self, range)
    }
    fn overlays_with_ranges_in_emacs_byte_range(
        &self,
        range: EmacsByteRange,
    ) -> Vec<(Value, EmacsByteRange)> {
        LiveOverlayView::overlays_with_ranges_in_emacs_byte_range(self, range)
    }
    fn overlays_in_gnu_lists_order(&self) -> Vec<Value> {
        LiveOverlayView::overlays_in_gnu_lists_order(self)
    }
    fn next_boundary_after_emacs_byte_pos(&self, pos: EmacsBytePos) -> Option<EmacsBytePos> {
        LiveOverlayView::next_boundary_after_emacs_byte_pos(self, pos)
    }
    fn next_property_boundary_after_until_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        limit: EmacsBytePos,
        properties: &[Value],
    ) -> Option<EmacsBytePos> {
        LiveOverlayView::next_property_boundary_after_until_emacs_byte_pos(
            self, pos, limit, properties,
        )
    }
    fn highest_priority_overlay_property_value_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        property: Value,
        window_id: Option<u64>,
    ) -> Option<Value> {
        LiveOverlayView::highest_priority_overlay_property_value_at_emacs_byte_pos(
            self, pos, property, window_id,
        )
    }
    fn sort_overlay_ids_by_priority_desc(&self, overlay_ids: &mut [Value]) {
        LiveOverlayView::sort_overlay_ids_by_priority_desc(self, overlay_ids)
    }
    fn sort_overlay_ids_by_priority_desc_with(
        &self,
        overlay_ids: &mut [Value],
        priority_of: OverlayPriorityLookup,
    ) {
        LiveOverlayView::sort_overlay_ids_by_priority_desc_with(self, overlay_ids, priority_of)
    }
    fn iter_overlays_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> impl Iterator<Item = Value> + '_ {
        LiveOverlayView::iter_overlays_at_emacs_byte_pos(self, pos)
    }
    fn iter_overlays_in_accessible_emacs_byte_range(
        &self,
        range: EmacsByteRange,
        accessible_end: EmacsBytePos,
    ) -> impl Iterator<Item = Value> + '_ {
        LiveOverlayView::iter_overlays_in_accessible_emacs_byte_range(self, range, accessible_end)
    }
    fn resolve_overlay_property_at_emacs_byte_pos<R>(
        &self,
        pos: EmacsBytePos,
        window_id: Option<u64>,
        property_value: R,
    ) -> OverlayPropertyAtPoint<'_, R>
    where
        R: OverlayPropertyResolver,
    {
        LiveOverlayView::resolve_overlay_property_at_emacs_byte_pos(
            self,
            pos,
            window_id,
            property_value,
        )
    }
}

#[derive(Clone, Copy)]
enum OverlayReadRef<'a> {
    List(&'a OverlayList),
    Live(&'a LiveOverlayView),
}

impl<'a> OverlayReadRef<'a> {
    fn is_stale(self) -> bool {
        match self {
            Self::List(_) => false,
            Self::Live(view) => view.is_stale(),
        }
    }

    fn endpoint_records_strictly_within(
        self,
        bounds: EmacsByteRange,
        property_filter: OverlayPropertyFilter,
    ) -> OverlayEndpointRecords<'a> {
        match self {
            Self::List(list) => list
                .index
                .endpoint_records_strictly_within(bounds, property_filter),
            Self::Live(view) => {
                view.index
                    .endpoint_records_strictly_within(bounds, property_filter, &view.stale)
            }
        }
    }

    fn endpoint_records_strictly_within_reverse(
        self,
        bounds: EmacsByteRange,
        property_filter: OverlayPropertyFilter,
    ) -> OverlayEndpointRecords<'a> {
        match self {
            Self::List(list) => list
                .index
                .endpoint_records_strictly_within_reverse(bounds, property_filter),
            Self::Live(view) => view.index.endpoint_records_strictly_within_reverse(
                bounds,
                property_filter,
                &view.stale,
            ),
        }
    }

    fn active_property_overlays_at(
        self,
        pos: EmacsBytePos,
        window_id: Option<u64>,
        property_value: &mut impl OverlayPropertyResolver,
    ) -> ActivePropertyOverlays {
        let mut active = ActivePropertyOverlays::new();
        match self {
            Self::List(list) => {
                for overlay in list.iter_overlays_at_emacs_byte_pos(pos) {
                    if overlay_applies_to_window(overlay, window_id) {
                        active
                            .inspect_and_insert(overlay, property_value.value_for_overlay(overlay));
                    }
                }
            }
            Self::Live(view) => {
                for overlay in view.iter_overlays_at_emacs_byte_pos(pos) {
                    if view.is_stale() {
                        return ActivePropertyOverlays::new();
                    }
                    if overlay_applies_to_window(overlay, window_id) {
                        active
                            .inspect_and_insert(overlay, property_value.value_for_overlay(overlay));
                    }
                }
            }
        }
        active
    }

    fn property_frontier_extent(
        self,
        pos: EmacsBytePos,
        window_id: Option<u64>,
        target: Option<Value>,
        mut active: ActivePropertyOverlays,
        bounds: EmacsByteRange,
        property_value: &mut impl OverlayPropertyResolver,
    ) -> Option<EmacsByteRange> {
        if bounds.is_empty() || pos < bounds.start() || pos >= bounds.end() || self.is_stale() {
            return None;
        }

        debug_assert!(same_overlay_identity(
            active.winner().map(OverlayPropertyWinner::overlay),
            target,
        ));

        let start = self.property_frontier_start(
            pos,
            window_id,
            target,
            active.clone(),
            bounds,
            property_value,
        )?;

        let mut end = bounds.end();
        let forward_bounds = EmacsByteRange::new(pos, bounds.end());
        let endpoint_filter = property_value.endpoint_filter();
        let mut endpoints = self
            .endpoint_records_strictly_within(forward_bounds, endpoint_filter)
            .peekable();
        while let Some(boundary) = endpoints.peek().map(|endpoint| endpoint.position) {
            while endpoints
                .peek()
                .is_some_and(|endpoint| endpoint.position == boundary)
            {
                let endpoint = endpoints.next().expect("peeked overlay endpoint");
                if self.is_stale() {
                    return None;
                }
                active.apply_endpoint(
                    endpoint,
                    EndpointTraversalDirection::Forward,
                    window_id,
                    property_value,
                );
            }
            if !same_overlay_identity(active.winner().map(OverlayPropertyWinner::overlay), target) {
                end = boundary;
                break;
            }
        }

        Some(EmacsByteRange::new(start, end))
    }

    fn property_frontier_start(
        self,
        pos: EmacsBytePos,
        window_id: Option<u64>,
        target: Option<Value>,
        mut active: ActivePropertyOverlays,
        bounds: EmacsByteRange,
        property_value: &mut impl OverlayPropertyResolver,
    ) -> Option<EmacsBytePos> {
        if bounds.is_empty() || pos < bounds.start() || pos >= bounds.end() || self.is_stale() {
            return None;
        }

        debug_assert!(same_overlay_identity(
            active.winner().map(OverlayPropertyWinner::overlay),
            target,
        ));

        let mut start = bounds.start();
        let reverse_bounds = EmacsByteRange::new(
            bounds.start(),
            EmacsBytePos::new(pos.get().saturating_add(1)),
        );
        let endpoint_filter = property_value.endpoint_filter();
        let mut endpoints = self
            .endpoint_records_strictly_within_reverse(reverse_bounds, endpoint_filter)
            .peekable();
        while let Some(boundary) = endpoints.peek().map(|endpoint| endpoint.position) {
            while endpoints
                .peek()
                .is_some_and(|endpoint| endpoint.position == boundary)
            {
                let endpoint = endpoints.next().expect("peeked overlay endpoint");
                if self.is_stale() {
                    return None;
                }
                active.apply_endpoint(
                    endpoint,
                    EndpointTraversalDirection::Reverse,
                    window_id,
                    property_value,
                );
            }
            if !same_overlay_identity(active.winner().map(OverlayPropertyWinner::overlay), target) {
                start = boundary;
                break;
            }
        }
        Some(start)
    }
}

pub struct OverlayPropertyResolution<'a, R> {
    overlays: OverlayReadRef<'a>,
    at: EmacsBytePos,
    window_id: Option<u64>,
    winner: OverlayPropertyWinner,
    active: ActivePropertyOverlays,
    property_value: R,
}

impl<R> OverlayPropertyResolution<'_, R> {
    pub fn winner(&self) -> OverlayPropertyWinner {
        self.winner
    }

    pub fn overlay(&self) -> Value {
        self.winner.overlay()
    }

    pub fn value(&self) -> Value {
        self.winner.value()
    }
}

impl<'a, R> OverlayPropertyResolution<'a, R>
where
    R: OverlayPropertyResolver,
{
    pub fn extent(mut self, bounds: EmacsByteRange) -> Option<OverlayPropertyExtent> {
        let range = self.overlays.property_frontier_extent(
            self.at,
            self.window_id,
            Some(self.winner.overlay()),
            self.active,
            bounds,
            &mut self.property_value,
        )?;
        Some(OverlayPropertyExtent {
            winner: self.winner,
            range,
        })
    }

    /// Consume this at-point proof as the initial frontier of a monotonic
    /// forward sweep. No second at-point lookup is performed.
    pub fn sweep(mut self, bounds: EmacsByteRange) -> Option<OverlayPropertySweep<'a, R>> {
        if bounds.is_empty() || self.at < bounds.start() || self.at >= bounds.end() {
            return None;
        }
        let semantic_start = self.overlays.property_frontier_start(
            self.at,
            self.window_id,
            Some(self.winner.overlay()),
            self.active.clone(),
            bounds,
            &mut self.property_value,
        )?;
        Some(OverlayPropertySweep::from_frontier(
            self.overlays,
            EmacsByteRange::new(self.at, bounds.end()),
            self.window_id,
            self.property_value,
            self.active,
            semantic_start,
        ))
    }
}

/// Proof that no window-visible overlay supplied a non-nil property at one
/// position, bound to the index and resolver that established the proof.
///
/// This type deliberately exposes no endpoint traversal. Most callers discard
/// it immediately. A caller with a proven non-nil text property can promote it
/// to [`OverlayPropertyFallback`], which permits a bounded sweep.
pub struct OverlayPropertyVacancy<'a, R> {
    overlays: OverlayReadRef<'a>,
    at: EmacsBytePos,
    window_id: Option<u64>,
    active: ActivePropertyOverlays,
    property_value: R,
}

impl<'a, R> OverlayPropertyVacancy<'a, R>
where
    R: OverlayPropertyResolver,
{
    pub fn with_fallback(self, fallback: NonNilPropertyValue) -> OverlayPropertyFallback<'a, R> {
        OverlayPropertyFallback {
            vacancy: self,
            fallback,
        }
    }
}

/// A vacant overlay lookup paired with a proven non-nil fallback property.
///
/// The fallback value is intentionally part of the type even though overlay
/// partitioning only needs its presence: construction is the positive proof
/// that makes a bounded shadowing traversal useful.
pub struct OverlayPropertyFallback<'a, R> {
    vacancy: OverlayPropertyVacancy<'a, R>,
    fallback: NonNilPropertyValue,
}

impl<'a, R> OverlayPropertyFallback<'a, R>
where
    R: OverlayPropertyResolver,
{
    /// Consume this positive fallback proof as the initial frontier of a
    /// bounded monotonic sweep.
    pub fn sweep(mut self, bounds: EmacsByteRange) -> Option<OverlayPropertySweep<'a, R>> {
        let _fallback_proof = self.fallback;
        if bounds.is_empty() || self.vacancy.at < bounds.start() || self.vacancy.at >= bounds.end()
        {
            return None;
        }
        let semantic_start = self.vacancy.overlays.property_frontier_start(
            self.vacancy.at,
            self.vacancy.window_id,
            None,
            self.vacancy.active.clone(),
            bounds,
            &mut self.vacancy.property_value,
        )?;
        Some(OverlayPropertySweep::from_frontier(
            self.vacancy.overlays,
            EmacsByteRange::new(self.vacancy.at, bounds.end()),
            self.vacancy.window_id,
            self.vacancy.property_value,
            self.vacancy.active,
            semantic_start,
        ))
    }
}

/// The maximal contiguous range over which one positive overlay-property
/// winner remains effective.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayPropertyExtent {
    winner: OverlayPropertyWinner,
    range: EmacsByteRange,
}

impl OverlayPropertyExtent {
    pub fn winner(self) -> OverlayPropertyWinner {
        self.winner
    }

    pub fn overlay(self) -> Value {
        self.winner.overlay()
    }

    pub fn value(self) -> Value {
        self.winner.value()
    }

    pub fn range(self) -> EmacsByteRange {
        self.range
    }
}

/// One maximal partition of a bounded, monotonic overlay-property sweep.
///
/// `winner = None` is an explicitly bounded vacancy, not a claim about the
/// whole buffer.  Adjacent endpoint groups that leave the effective winner
/// unchanged are coalesced into one run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayPropertyRun {
    range: EmacsByteRange,
    winner: Option<OverlayPropertyWinner>,
}

impl OverlayPropertyRun {
    pub fn range(self) -> EmacsByteRange {
        self.range
    }

    pub fn winner(self) -> Option<OverlayPropertyWinner> {
        self.winner
    }
}

/// Stateful overlay-property partitions over one bounded display range.
///
/// Active overlays are initialized once. Endpoint records are then consumed
/// in ascending order from one B+ tree traversal; no per-boundary vectors or
/// predecessor/successor root searches are performed. The resolver is owned by
/// the sweep so all partitions use the same property semantics.
pub struct OverlayPropertySweep<'a, R>
where
    R: OverlayPropertyResolver,
{
    overlays: OverlayReadRef<'a>,
    bounds: EmacsByteRange,
    window_id: Option<u64>,
    property_value: R,
    active: ActivePropertyOverlays,
    endpoints: std::iter::Peekable<OverlayEndpointRecords<'a>>,
    cursor: EmacsBytePos,
    first_run_start: EmacsBytePos,
    pending_run_start: EmacsBytePos,
    last: Option<OverlayPropertyRun>,
}

impl<'a, R> OverlayPropertySweep<'a, R>
where
    R: OverlayPropertyResolver,
{
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn new(
        overlays: &'a OverlayList,
        bounds: EmacsByteRange,
        window_id: Option<u64>,
        mut property_value: R,
    ) -> Self {
        let source = OverlayReadRef::List(overlays);
        let active = if bounds.is_empty() {
            ActivePropertyOverlays::new()
        } else {
            source.active_property_overlays_at(bounds.start(), window_id, &mut property_value)
        };
        Self::from_frontier(
            source,
            bounds,
            window_id,
            property_value,
            active,
            bounds.start(),
        )
    }

    fn from_frontier(
        overlays: OverlayReadRef<'a>,
        bounds: EmacsByteRange,
        window_id: Option<u64>,
        property_value: R,
        active: ActivePropertyOverlays,
        first_run_start: EmacsBytePos,
    ) -> Self {
        let endpoint_filter = property_value.endpoint_filter();
        Self {
            overlays,
            bounds,
            window_id,
            property_value,
            active,
            endpoints: overlays
                .endpoint_records_strictly_within(bounds, endpoint_filter)
                .peekable(),
            cursor: bounds.start(),
            first_run_start,
            pending_run_start: first_run_start,
            last: None,
        }
    }

    fn restart(&mut self) {
        // Release any held `core.read()` guard on the previous endpoint cursor
        // before `active_property_overlays_at` acquires `intervals.read()`
        // (`intervals -> core` lock order).
        self.endpoints = OverlayEndpointRecords::empty().peekable();
        self.active = if self.bounds.is_empty() {
            ActivePropertyOverlays::new()
        } else {
            self.overlays.active_property_overlays_at(
                self.bounds.start(),
                self.window_id,
                &mut self.property_value,
            )
        };
        let endpoint_filter = self.property_value.endpoint_filter();
        self.endpoints = self
            .overlays
            .endpoint_records_strictly_within(self.bounds, endpoint_filter)
            .peekable();
        self.cursor = self.bounds.start();
        self.pending_run_start = self.first_run_start;
        self.last = None;
    }

    /// End of the endpoint range traversed by this sweep.
    pub fn traversal_end(&self) -> EmacsBytePos {
        self.bounds.end()
    }

    /// Return the partition containing `pos`, advancing monotonically when
    /// possible and restarting the bounded sweep only for a backwards seek.
    pub fn partition_at(&mut self, pos: EmacsBytePos) -> Option<OverlayPropertyRun> {
        if pos < self.bounds.start() || pos >= self.bounds.end() {
            return None;
        }
        if let Some(run) = self.last
            && run.range.start() <= pos
            && pos < run.range.end()
        {
            return Some(run);
        }
        if self.last.is_some_and(|run| pos < run.range.start()) || pos < self.cursor {
            self.restart();
        }
        self.by_ref()
            .find(|run| run.range.start() <= pos && pos < run.range.end())
    }
}

impl<R> Iterator for OverlayPropertySweep<'_, R>
where
    R: OverlayPropertyResolver,
{
    type Item = OverlayPropertyRun;

    fn next(&mut self) -> Option<Self::Item> {
        if self.cursor >= self.bounds.end() {
            return None;
        }

        let start = self.pending_run_start;
        let winner = self.active.winner();
        loop {
            let boundary = self
                .endpoints
                .peek()
                .map_or(self.bounds.end(), |endpoint| endpoint.position);
            if boundary >= self.bounds.end() {
                self.cursor = self.bounds.end();
                let run = OverlayPropertyRun {
                    range: EmacsByteRange::new(start, self.bounds.end()),
                    winner,
                };
                self.pending_run_start = self.bounds.end();
                self.last = Some(run);
                return Some(run);
            }

            while self
                .endpoints
                .peek()
                .is_some_and(|endpoint| endpoint.position == boundary)
            {
                let endpoint = self.endpoints.next().expect("peeked overlay endpoint");
                if self.overlays.is_stale() {
                    self.cursor = self.bounds.end();
                    return None;
                }
                self.active.apply_endpoint(
                    endpoint,
                    EndpointTraversalDirection::Forward,
                    self.window_id,
                    &mut self.property_value,
                );
            }
            self.cursor = boundary;
            if !same_overlay_identity(
                self.active.winner().map(OverlayPropertyWinner::overlay),
                winner.map(OverlayPropertyWinner::overlay),
            ) {
                let run = OverlayPropertyRun {
                    range: EmacsByteRange::new(start, boundary),
                    winner,
                };
                self.pending_run_start = boundary;
                self.last = Some(run);
                return Some(run);
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct OverlayByPrecedence(Value);

impl PartialEq for OverlayByPrecedence {
    fn eq(&self, other: &Self) -> bool {
        eq_value(&self.0, &other.0)
    }
}

impl Eq for OverlayByPrecedence {}

impl PartialOrd for OverlayByPrecedence {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OverlayByPrecedence {
    fn cmp(&self, other: &Self) -> Ordering {
        compare_overlay_precedence(self.0, other.0)
    }
}

#[derive(Clone, Debug)]
struct ActivePropertyOverlays {
    active: BTreeMap<OverlayIdentity, (Value, NonNilPropertyValue)>,
    by_precedence: BinaryHeap<OverlayByPrecedence>,
}

#[derive(Clone, Copy)]
enum EndpointTraversalDirection {
    Forward,
    Reverse,
}

impl ActivePropertyOverlays {
    fn new() -> Self {
        Self {
            active: BTreeMap::new(),
            by_precedence: BinaryHeap::new(),
        }
    }

    fn inspect_and_insert(&mut self, overlay: Value, property_value: Option<Value>) {
        #[cfg(test)]
        OVERLAY_PROPERTY_EXTENT_INSPECTIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(value) = property_value.and_then(NonNilPropertyValue::new)
            && self
                .active
                .insert(OverlayIdentity::of(overlay), (overlay, value))
                .is_none()
        {
            self.by_precedence.push(OverlayByPrecedence(overlay));
        }
    }

    fn remove(&mut self, overlay: Value) {
        self.active.remove(&OverlayIdentity::of(overlay));
    }

    fn apply_endpoint(
        &mut self,
        endpoint: OverlayEndpoint,
        direction: EndpointTraversalDirection,
        window_id: Option<u64>,
        property_value: &mut impl OverlayPropertyResolver,
    ) {
        if overlay_range(endpoint.overlay).is_none_or(|range| range.is_empty())
            || !overlay_applies_to_window(endpoint.overlay, window_id)
        {
            return;
        }
        match (direction, endpoint.kind) {
            (EndpointTraversalDirection::Forward, EndpointKind::Start)
            | (EndpointTraversalDirection::Reverse, EndpointKind::End) => self.inspect_and_insert(
                endpoint.overlay,
                property_value.value_for_overlay(endpoint.overlay),
            ),
            (EndpointTraversalDirection::Forward, EndpointKind::End)
            | (EndpointTraversalDirection::Reverse, EndpointKind::Start) => {
                self.remove(endpoint.overlay)
            }
        }
    }

    fn winner(&mut self) -> Option<OverlayPropertyWinner> {
        while self
            .by_precedence
            .peek()
            .is_some_and(|candidate| !self.active.contains_key(&OverlayIdentity::of(candidate.0)))
        {
            self.by_precedence.pop();
        }
        let overlay = self.by_precedence.peek()?.0;
        let (_, value) = self.active.get(&OverlayIdentity::of(overlay))?;
        Some(OverlayPropertyWinner::new(overlay, *value))
    }
}

impl OverlayList {
    pub fn new() -> Self {
        Self {
            index: OverlayIndex::new(),
            snapshot: RefCell::new(None),
            content_component_sum: Cell::new(0),
            content_unhashable: Cell::new(0),
            content_dirty: Cell::new(false),
            view_query_floor: None,
            view_query_underflow: Cell::new(false),
            snapshot_copy_revisions: RefCell::new(FxHashMap::default()),
            snapshot_copies: RefCell::new(FxHashMap::default()),
            snapshot_copy_stamp: Cell::new(0),
            snapshot_copy_insert_order: RefCell::new(std::collections::VecDeque::new()),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn interval_index_height(&self) -> usize {
        self.index.interval_height()
    }

    /// Capture a live, generation-stamped read view onto this overlay list
    /// without copying overlays or building a view index.
    pub fn live_view(&self) -> LiveOverlayView {
        LiveOverlayView {
            index: self.index.live_handle(),
            stale: Cell::new(false),
        }
    }

    /// Generation of the live overlay index. Writes advance it; a no-op
    /// remap does not.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn overlay_generation(&self) -> u64 {
        self.index.generation()
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn insert_overlay(&mut self, overlay: Value) {
        let data = overlay.as_overlay_data().unwrap();
        // Attach consumes the object's materialized coordinates. A live
        // overlay already owned by this index is rejected, while cross-buffer
        // moves materialize and rewrite the coordinates before reattaching.
        let range = EmacsByteRange::from_usize(data.start, data.end);
        if self.index_mut().attach(overlay, range) {
            // A cross-buffer move or reattach rewrote the object's coordinates
            // and buffer before this call; make any copy made in a previous
            // list unreusable here.
            self.bump_snapshot_copy_revision(overlay);
            self.add_overlay_content_component(overlay);
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn detach_overlay(&mut self, overlay: Value) -> bool {
        let component = self.tracked_content_component(overlay, self.index.range(overlay));
        if self.index_mut().detach(overlay).is_some() {
            self.forget_snapshot_copy(overlay);
            if let Some(component) = component {
                self.subtract_overlay_content_component(component);
            }
            true
        } else {
            false
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn delete_overlay(&mut self, overlay: Value) -> bool {
        if !self.detach_overlay(overlay) {
            return false;
        }
        let _ = overlay.with_overlay_data_mut(|data| {
            data.buffer = None;
        });
        true
    }

    pub fn delete_all_overlays(&mut self) {
        self.invalidate_snapshot();
        self.clear_snapshot_copies();
        let live: Vec<Value> = self.index.values().collect();
        for overlay in live {
            let _ = overlay.with_overlay_data_mut(|data| {
                data.buffer = None;
            });
        }
        self.index.clear();
        self.content_component_sum.set(0);
        self.content_unhashable.set(0);
        self.content_dirty.set(false);
    }

    pub(crate) fn retarget_buffer(&mut self, from: BufferId, to: BufferId) {
        self.invalidate_snapshot();
        // A whole-list retarget is rare and can affect any subset; dropping
        // the copies costs one re-copy per overlay on the next capture.
        self.clear_snapshot_copies();
        let mut changed = false;
        for overlay in self.index.values() {
            let _ = overlay.with_overlay_data_mut(|data| {
                if data.buffer == Some(from) {
                    data.buffer = Some(to);
                    changed = true;
                }
            });
        }
        if changed {
            self.index.bump_generation();
        }
    }

    /// Retarget overlays after `buffer-swap-text` swapped two buffers' lists.
    /// Always advances the generation even when this list is empty so a live
    /// view captured against the old buffer goes stale after the swap.
    pub(crate) fn retarget_buffer_for_swap(&mut self, from: BufferId, to: BufferId) {
        self.invalidate_snapshot();
        self.clear_snapshot_copies();
        for overlay in self.index.values() {
            let _ = overlay.with_overlay_data_mut(|data| {
                if data.buffer == Some(from) {
                    data.buffer = Some(to);
                }
            });
        }
        self.index.bump_generation();
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn overlay_put(
        &mut self,
        overlay: Value,
        prop: Value,
        value: Value,
    ) -> Result<bool, Flow> {
        neovm_value::symbol::SymbolPropertyRevision::observe_category_property(prop, value);
        // This inner plist step runs no Lisp and only changes the plist.
        // builtin_overlay_put_in_buffers performs any evaporate deletion
        // after we return, through the ordinary owner deletion path.
        // Membership and positions stay fixed through hashing, key accounting
        // and snapshot mirroring; resolve them once for the whole write.
        let range = self.index.range(overlay);
        // A property redisplay never reads cannot move the digest, so its
        // write leaves this overlay's component alone.
        let previous_component = match OverlayPropertyRelevance::of(prop) {
            OverlayPropertyRelevance::Unrendered => None,
            OverlayPropertyRelevance::Rendered | OverlayPropertyRelevance::CategoryIndirection => {
                self.tracked_content_component(overlay, range)
            }
        };
        let (changed, plist_replaced, prev_value) = overlay
            .with_overlay_data_mut(|data| {
                let (plist, changed, prev_value) = overlay_plist_put(data.plist, prop, value);
                let plist_replaced = plist.bits() != data.plist.bits();
                data.plist = plist;
                Ok::<_, Flow>((changed, plist_replaced, prev_value))
            })
            .unwrap()?;
        // Adding a previously absent nil property changes the plist even
        // though GNU's display-change flag remains false.
        if changed || plist_replaced {
            let category_delta = if range.is_some() && prop.bits() == category_property_bits() {
                let old_cat = prev_value.and_then(category_symbol_id_from_value);
                let new_cat = category_symbol_id_from_value(value);
                (old_cat != new_cat).then_some((old_cat, new_cat))
            } else {
                None
            };
            self.bump_snapshot_copy_revision(overlay);
            if plist_replaced && range.is_some() {
                self.index
                    .overlay_property_key_added_to_member(overlay, prop, category_delta);
            } else if let Some((old_cat, new_cat)) = category_delta {
                self.index.overlay_category_changed(old_cat, new_cat);
            } else {
                self.index.bump_generation();
            }
            if let Some(previous_component) = previous_component {
                self.subtract_overlay_content_component(previous_component);
                self.add_computed_overlay_content_component(
                    Self::overlay_content_component_at_range(overlay, range),
                );
            }
            self.retain_snapshot_if(|_live, snapshot| {
                range.is_some_and(|range| {
                    snapshot.mirror_plist_write(
                        overlay,
                        range.start(),
                        plist_replaced.then_some(prop),
                        category_delta,
                    )
                })
            });
        }
        Ok(changed)
    }

    #[cfg(test)]
    pub(crate) fn start_owner_query_count_for_test(&self) {
        super::overlay_index::start_owner_query_count_for_test(&self.index);
    }

    #[cfg(test)]
    pub(crate) fn finish_owner_query_count_for_test(&self) -> usize {
        super::overlay_index::finish_owner_query_count_for_test(&self.index)
    }

    pub(crate) fn overlay_get(&self, overlay: Value, prop: &Value) -> Option<Value> {
        plist::plist_get(overlay.as_overlay_data().unwrap().plist, prop)
    }

    pub fn overlay_get_named(&self, overlay: Value, prop_name: Value) -> Option<Value> {
        overlay_property_named(overlay, prop_name)
    }

    /// Whether `overlay`'s contributions apply in the window identified by
    /// `window_id` -- GNU `overlay_matches_window` (src/window.h):
    /// `! WINDOWP (window) || XWINDOW (window) == w`.
    ///
    /// Exposed because the rule must be the SAME one the property resolvers above
    /// apply: a path that collects overlays itself (overlay strings, which order
    /// by GNU `compare_overlay_entries` rather than by property precedence) still
    /// has to filter windowed overlays identically, and a second copy of the rule
    /// is how hl-line's per-window highlight leaked into every window before.
    pub fn overlay_applies_to_window(&self, overlay: Value, window_id: Option<u64>) -> bool {
        overlay_applies_to_window(overlay, window_id)
    }

    /// Creation serial that orders fully equal overlays (GNU's arbitrary
    /// XLI tie-break, made deterministic: later creation sorts later).
    pub fn overlay_creation_serial(&self, overlay: Value) -> Option<u64> {
        overlay.as_overlay_data().map(|data| data.serial.get())
    }

    pub fn overlay_plist(&self, overlay: Value) -> Option<Value> {
        if self.index.contains(overlay) || overlay_live_buffer(overlay).is_none() {
            return Some(overlay.as_overlay_data().unwrap().plist);
        }
        None
    }

    pub fn overlay_start_emacs_byte_pos(&self, overlay: Value) -> Option<EmacsBytePos> {
        overlay_live_buffer(overlay)?;
        self.index.range(overlay).map(EmacsByteRange::start)
    }

    pub fn overlay_end_emacs_byte_pos(&self, overlay: Value) -> Option<EmacsBytePos> {
        overlay_live_buffer(overlay)?;
        self.index.range(overlay).map(EmacsByteRange::end)
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn move_overlay_to_emacs_byte_range(
        &mut self,
        overlay: Value,
        range: EmacsByteRange,
    ) {
        let previous_component = self.tracked_content_component(overlay, self.index.range(overlay));
        if self.index_mut().move_to(overlay, range).is_none() {
            return;
        }
        let _ = overlay.with_overlay_data_mut(|data| {
            data.start = range.start().get();
            data.end = range.end().get();
        });
        self.bump_snapshot_copy_revision(overlay);
        if let Some(previous_component) = previous_component {
            self.subtract_overlay_content_component(previous_component);
            self.add_overlay_content_component(overlay);
        }
        // GNU Emacs drops empty overlays created by move-overlay when
        // `evaporate' is non-nil. Minibuffer shadow overlays depend on this
        // to avoid leaking stale before/after-strings into later prompts.
        if range.is_empty()
            && self
                .overlay_get_named(overlay, Value::symbol("evaporate"))
                .is_some_and(|value| value.is_truthy())
        {
            let _ = self.delete_overlay(overlay);
        }
    }

    /// GNU buffer.c:1031-1076 remaps an ascending snapshot using numeric begin
    /// changes, not byte-start changes. The owning buffer holds exclusive
    /// access for the complete conversion and publication.
    #[doc(hidden)]
    pub fn remap_overlay_positions(&mut self, remaps: &[OverlayPositionRemap]) {
        // GNU buffer.c:1033 skips ASCII overlay remapping. Numeric equality
        // alone is insufficient: old/new byte ranges can differ after a text
        // conversion whose numeric begins stay fixed. A true no-op retains
        // the current interval tree, endpoint publication and observer cache.
        if remaps.is_empty()
            || remaps
                .iter()
                .all(|remap| remap.old_begin == remap.new_begin && remap.old_range == remap.range)
        {
            return;
        }
        self.index_mut().remap_positions(remaps);
        for remap in remaps {
            let _ = remap.overlay.with_overlay_data_mut(|data| {
                data.start = remap.range.start().get();
                data.end = remap.range.end().get();
            });
            self.bump_snapshot_copy_revision(remap.overlay);
        }
        self.content_dirty.set(true);
    }

    /// Note that a layout query starts at `pos`. A window-range view is
    /// complete only at or above its capture floor.
    pub fn note_overlay_view_query(&self, pos: EmacsBytePos) {
        if self.view_query_floor.is_some_and(|floor| pos < floor) {
            self.view_query_underflow.set(true);
        }
    }

    /// Whether a window-range view was queried below its capture floor.
    /// Always false for a whole-buffer list.
    pub fn overlay_view_query_underflowed(&self) -> bool {
        self.view_query_underflow.get()
    }

    pub fn overlays_at_emacs_byte_pos(&self, pos: EmacsBytePos) -> Vec<Value> {
        self.note_overlay_view_query(pos);
        self.index.overlays_at(pos)
    }

    /// Borrow matching overlays without allocating an intermediate vector.
    pub fn iter_overlays_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> impl Iterator<Item = Value> + '_ {
        self.note_overlay_view_query(pos);
        self.index.overlays_at_iter(pos)
    }

    pub fn overlays_in_emacs_byte_range(&self, range: EmacsByteRange) -> Vec<Value> {
        self.overlays_in_accessible_emacs_byte_range(range, range.end())
    }

    pub fn overlays_with_ranges_in_emacs_byte_range(
        &self,
        range: EmacsByteRange,
    ) -> Vec<(Value, EmacsByteRange)> {
        self.note_overlay_view_query(range.start());
        self.index
            .overlays_with_ranges_in_region(range, range.end())
    }

    /// GNU overlay-lists intersects the full BEG..Z interval, irrespective
    /// of narrowing (buffer.c:4012; itree.c:1200-1205). Empty intervals at Z
    /// are therefore omitted when BEG differs from Z.
    pub(crate) fn overlays_in_gnu_full_region(&self, range: EmacsByteRange) -> Vec<Value> {
        self.note_overlay_view_query(range.start());
        self.index.overlays_intersecting(range)
    }

    /// Enumerate every indexed overlay in structural ascending order.
    /// Serialization and identity observers include empty end overlays too;
    /// the Lisp overlay-lists builtin uses the full-region query above.
    pub fn overlays_in_gnu_lists_order(&self) -> Vec<Value> {
        self.index.all_ascending()
    }

    /// Exact direct-key presence, including nil-valued and duplicate keys.
    /// Owner mutations maintain numeric refcounts; category inheritance and
    /// alias selection remain the caller's separate property semantics.
    pub fn may_contain_property(&self, property: Value) -> bool {
        self.index.may_contain_property(property)
    }

    /// A content digest of every live overlay: its span and its whole
    /// property list, hashed by VALUE rather than by identity.
    ///
    /// Redisplay's coarse signal is the overlay tick, which GNU also uses
    /// (`xdisp.c:22593` `if (w->last_overlay_modified != OVERLAY_MODIFF)
    /// GIVE_UP (200)`), and which cannot tell "the overlays changed" from
    /// "the same overlays were rebuilt".  Tooling rebuilds them constantly:
    /// an LSP client deletes and re-creates its diagnostic overlays on every
    /// buffer change, with the same spans and the same faces.  A digest lets
    /// a retained layout survive that, which GNU's own comment two lines
    /// below the give-up asks for and cannot have, having no per-window
    /// retained key to hang it on.
    ///
    /// Correctness rules for anyone extending this: it must cover EVERYTHING
    /// redisplay can read from an overlay, so it hashes the entire plist
    /// rather than a chosen set of display properties, and it must not use
    /// `sxhash`, whose `equal` form stops after a bounded depth and length
    /// (GNU `SXHASH_MAX_LEN`) and would therefore be systematically blind to
    /// a change in the eighth property.  Values it cannot hash structurally
    /// are folded in by identity, which can only make the digest differ more
    /// often -- over-invalidating costs a redisplay, under-invalidating
    /// leaves a stale frame on screen.
    pub fn content_digest(&self) -> Option<u64> {
        self.ensure_content_components();
        if self.content_unhashable.get() > 0 {
            None
        } else {
            Some(self.content_component_sum.get())
        }
    }

    /// Recompute the commutative component sum without the incremental
    /// update paths. Test-only: it is the oracle those paths are checked
    /// against.
    #[cfg(test)]
    pub(crate) fn content_digest_from_scratch_for_test(&self) -> Option<u64> {
        let mut sum = 0u64;
        let mut unhashable = 0usize;
        for overlay in self.index.all_ascending() {
            match self.overlay_content_component(overlay) {
                OverlayContentComponent::Hashable(hash) => sum = sum.wrapping_add(hash),
                OverlayContentComponent::CategoryIndirection => unhashable += 1,
            }
        }
        (unhashable == 0).then_some(sum)
    }

    fn ensure_content_components(&self) {
        if !self.content_dirty.get() {
            return;
        }
        let mut sum = 0u64;
        let mut unhashable = 0usize;
        for overlay in self.index.all_ascending() {
            #[cfg(test)]
            OVERLAY_CONTENT_COMPONENT_SCANS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            match self.overlay_content_component(overlay) {
                OverlayContentComponent::Hashable(hash) => sum = sum.wrapping_add(hash),
                OverlayContentComponent::CategoryIndirection => unhashable += 1,
            }
        }
        self.content_component_sum.set(sum);
        self.content_unhashable.set(unhashable);
        self.content_dirty.set(false);
    }

    fn add_overlay_content_component(&self, overlay: Value) {
        // Dirty totals are not authoritative. The next digest rebuilds from
        // the current owner set, including this insertion or replacement.
        if self.content_dirty.get() {
            return;
        }
        self.add_computed_overlay_content_component(self.overlay_content_component(overlay));
    }

    fn add_computed_overlay_content_component(&self, component: OverlayContentComponent) {
        match component {
            OverlayContentComponent::Hashable(hash) => self
                .content_component_sum
                .set(self.content_component_sum.get().wrapping_add(hash)),
            OverlayContentComponent::CategoryIndirection => {
                self.content_unhashable
                    .set(self.content_unhashable.get() + 1);
            }
        }
    }

    fn subtract_overlay_content_component(&self, component: OverlayContentComponent) {
        // A bulk edit or restore may have invalidated every cached component.
        // Do not subtract from stale totals; keep them dirty until rebuilt.
        if self.content_dirty.get() {
            return;
        }
        match component {
            OverlayContentComponent::Hashable(hash) => self
                .content_component_sum
                .set(self.content_component_sum.get().wrapping_sub(hash)),
            OverlayContentComponent::CategoryIndirection => {
                let count = self.content_unhashable.get();
                debug_assert!(count > 0, "category component removed without an owner");
                self.content_unhashable.set(count.saturating_sub(1));
            }
        }
    }

    /// The component `overlay` contributes to the running sum, taken before a
    /// mutation so the caller can subtract it afterwards. `None` while the sum
    /// is dirty: the next digest rebuilds it from scratch, so there is nothing
    /// to maintain and no reason to hash.
    fn tracked_content_component(
        &self,
        overlay: Value,
        range: Option<EmacsByteRange>,
    ) -> Option<OverlayContentComponent> {
        (!self.content_dirty.get())
            .then(|| Self::overlay_content_component_at_range(overlay, range))
    }

    /// One overlay's contribution to the commutative content hash: its
    /// positions plus every rendered plist property. A category indirection is
    /// unhashable because the real properties live on a symbol plist nothing
    /// here can watch, matching [`Self::content_digest_of`]'s refusal.
    fn overlay_content_component(&self, overlay: Value) -> OverlayContentComponent {
        Self::overlay_content_component_at_range(overlay, self.index.range(overlay))
    }

    /// `range` is the membership/position result for this owner. Ordinary
    /// overlay-put reuses it while its exclusive, callback-free write keeps
    /// attachment and geometry unchanged.
    fn overlay_content_component_at_range(
        overlay: Value,
        range: Option<EmacsByteRange>,
    ) -> OverlayContentComponent {
        use std::hash::Hasher;

        #[cfg(test)]
        OVERLAY_CONTENT_COMPONENT_HASHES.with(|count| count.set(count.get() + 1));
        let mut hasher = rustc_hash::FxHasher::default();
        hasher.write_u64(range.map_or(u64::MAX, |range| range.start().get() as u64));
        hasher.write_u64(range.map_or(u64::MAX, |range| range.end().get() as u64));
        // Preserve overlay_plist's member-or-detached visibility rule without
        // repeating a membership query already answered by `range`.
        let plist = (range.is_some() || overlay_live_buffer(overlay).is_none())
            .then(|| overlay.as_overlay_data().unwrap().plist);
        let Some(plist) = plist else {
            hasher.write_u8(0xff);
            return OverlayContentComponent::Hashable(hasher.finish());
        };
        let mut cursor = plist;
        while cursor.is_cons() {
            let key = cursor.cons_car();
            let rest = cursor.cons_cdr();
            if !rest.is_cons() {
                break;
            }
            match OverlayPropertyRelevance::of(key) {
                OverlayPropertyRelevance::CategoryIndirection => {
                    return OverlayContentComponent::CategoryIndirection;
                }
                OverlayPropertyRelevance::Rendered => {
                    hash_value_content(key, 0, &mut hasher);
                    hash_value_content(rest.cons_car(), 0, &mut hasher);
                }
                OverlayPropertyRelevance::Unrendered => {}
            }
            cursor = rest.cons_cdr();
        }
        OverlayContentComponent::Hashable(hasher.finish())
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn overlays_in_accessible_emacs_byte_range(
        &self,
        range: EmacsByteRange,
        accessible_end: EmacsBytePos,
    ) -> Vec<Value> {
        self.note_overlay_view_query(range.start());
        self.index.overlays_in_region(range, accessible_end)
    }

    /// Borrow region matches without allocating an intermediate vector.
    pub fn iter_overlays_in_accessible_emacs_byte_range(
        &self,
        range: EmacsByteRange,
        accessible_end: EmacsBytePos,
    ) -> impl Iterator<Item = Value> + '_ {
        self.note_overlay_view_query(range.start());
        self.index.overlays_in_region_iter(range, accessible_end)
    }

    /// Test whether any distinct `'category` symbol currently assigned to an
    /// attached overlay satisfies `pred`.
    #[inline]
    pub(crate) fn any_category_symbol(&self, pred: impl FnMut(SymId) -> bool) -> bool {
        self.index.any_category_symbol(pred)
    }

    /// GNU textprop.c:647-663 reduces eligible carriers in ascending tree
    /// order using concrete (zero-`dyn`) property and priority lookups and
    /// direct record ranges from `OverlayIndex`.
    pub(crate) fn property_winner_at_emacs_byte_pos_resolved<V, P, W>(
        &self,
        pos: EmacsBytePos,
        prop_of: V,
        priority_policy: OverlayPriorityResolution<P>,
        window_filter: Option<(u64, W)>,
    ) -> Option<OverlayPropertyWinner>
    where
        V: Fn(Value) -> Option<Value>,
        P: Fn(Value) -> Option<Value>,
        W: Fn(Value) -> Option<Value>,
    {
        let mut best: Option<(OverlayPropertyWinner, Option<OverlayPrecedence>)> = None;
        self.index
            .for_each_overlay_record_at(pos, |overlay, range| {
                let Some(value) = prop_of(overlay).and_then(NonNilPropertyValue::new) else {
                    return;
                };
                if let Some((window_id, ref window_of)) = window_filter
                    && window_of(overlay)
                        .and_then(Value::as_window_id)
                        .is_some_and(|overlay_window| overlay_window != window_id)
                {
                    return;
                }
                let priority = match &priority_policy {
                    OverlayPriorityResolution::UniformZero => (0, 0),
                    OverlayPriorityResolution::Lookup(priority_of) => {
                        overlay_priority_from_value(priority_of(overlay))
                    }
                };
                let key = overlay_precedence_with_range(overlay, range, priority);
                if best.is_none_or(|(current, current_key)| {
                    compare_overlay_precedence_keys(current.overlay(), current_key, overlay, key)
                        == Ordering::Less
                }) {
                    best = Some((OverlayPropertyWinner::new(overlay, value), key));
                }
            });
        best.map(|(winner, _)| winner)
    }

    /// Monotonic streaming sweep for `next-single-char-property-change` and
    /// `previous-single-char-property-change` across `bounds` (strictly inside
    /// `(bounds.start(), bounds.end())`).
    ///
    /// Maintains the active set of overlays carrying a non-nil value of the
    /// queried property incrementally across chunked endpoint groups while
    /// interleaving a cached text-property change cursor (only active when no
    /// overlay shadows text properties). When all active overlays agree with
    /// `initial_value`, or all differ from `initial_value`, boundaries decide
    /// in O(1) without precedence reduction; only mixed non-nil active sets
    /// evaluate the exact GNU sequential reduction.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn find_single_property_change_emacs_byte_pos<V, P, Tn, Tv>(
        &self,
        direction: OverlaySweepDirection,
        bounds: EmacsByteRange,
        initial_sample_byte: EmacsBytePos,
        overlay_watch_keys: &[Value],
        initial_value: Value,
        default_text_prop_value: Value,
        is_positioned: bool,
        prop_of: V,
        priority_policy: OverlayPriorityResolution<P>,
        has_text_props: bool,
        mut next_text_prop_change: Tn,
        mut text_prop_value_at_boundary: Tv,
    ) -> Option<EmacsBytePos>
    where
        V: Fn(Value) -> Option<Value>,
        P: Fn(Value) -> Option<Value>,
        Tn: FnMut(EmacsBytePos, EmacsBytePos) -> Option<EmacsBytePos>,
        Tv: FnMut(EmacsBytePos) -> Value,
    {
        if bounds.is_empty() {
            return None;
        }
        self.note_overlay_view_query(initial_sample_byte);

        // Initialize the active overlay set ONCE at the initial sample byte
        // before opening any endpoint cursor (`intervals -> core` lock order).
        #[derive(Clone, Copy)]
        struct ActiveCarrier {
            identity: OverlayIdentity,
            matches_initial: bool,
        }
        let mut active: SmallVec<[ActiveCarrier; 32]> = SmallVec::new();
        let mut differing_count: usize = 0;
        self.index
            .for_each_overlay_record_at(initial_sample_byte, |overlay, _range| {
                let Some(val) = prop_of(overlay).and_then(NonNilPropertyValue::new) else {
                    return;
                };
                let matches_initial = eq_value_swp(&val.value(), &initial_value, is_positioned);
                if !matches_initial {
                    differing_count += 1;
                }
                active.push(ActiveCarrier {
                    identity: OverlayIdentity::of(overlay),
                    matches_initial,
                });
            });

        let scan_dir = match direction {
            OverlaySweepDirection::Forward => EndpointScanDirection::Forward,
            OverlaySweepDirection::Reverse => EndpointScanDirection::Reverse,
        };
        let filter = OverlayPropertyFilter::for_properties(overlay_watch_keys.iter().copied());
        let mut endpoints = self
            .index
            .endpoint_records_chunked_strictly_within(bounds, filter, scan_dir)
            .peekable();

        let (start_cursor, limit_byte) = match direction {
            OverlaySweepDirection::Forward => (bounds.start(), bounds.end()),
            OverlaySweepDirection::Reverse => (bounds.end(), bounds.start()),
        };
        // Only track text-property boundaries while `active` is empty; any
        // active non-nil overlay shadows underlying text properties.
        let mut next_tp = if has_text_props && active.is_empty() {
            next_text_prop_change(start_cursor, limit_byte)
        } else {
            None
        };

        let mut group: SmallVec<[OverlayEndpoint; 8]> = SmallVec::new();
        loop {
            let next_ov = endpoints.peek().map(|ep| ep.position);
            let tp_comes_first = match (next_tp, next_ov) {
                (Some(_), None) => true,
                (Some(tp), Some(ov)) => match direction {
                    OverlaySweepDirection::Forward => tp < ov,
                    OverlaySweepDirection::Reverse => tp > ov,
                },
                (None, _) => false,
            };

            if tp_comes_first {
                debug_assert!(active.is_empty());
                let tp_pos = next_tp.expect("tp_comes_first implies Some");
                let tp_val = text_prop_value_at_boundary(tp_pos);
                if !eq_value_swp(&tp_val, &initial_value, is_positioned) {
                    return Some(tp_pos);
                }
                next_tp = next_text_prop_change(tp_pos, limit_byte);
                continue;
            }

            let Some(ov_pos) = next_ov else {
                return None;
            };

            // Collect all simultaneous overlay endpoints at `ov_pos`.
            group.clear();
            while endpoints.peek().is_some_and(|ep| ep.position == ov_pos) {
                group.push(endpoints.next().expect("peeked endpoint"));
            }

            let was_empty = active.is_empty();
            let mut active_changed = false;

            // Cancel empty overlays `[ov_pos, ov_pos)` that have both Start
            // and End in `group` in O(K log K) without touching `intervals`.
            if group.len() > 1 {
                group.sort_unstable_by_key(|ep| OverlayIdentity::of(ep.overlay));
            }
            let mut i = 0;
            while i < group.len() {
                let ep = group[i];
                let ep_id = OverlayIdentity::of(ep.overlay);
                if i + 1 < group.len()
                    && OverlayIdentity::of(group[i + 1].overlay) == ep_id
                    && group[i + 1].kind != ep.kind
                {
                    i += 2;
                    continue;
                }
                i += 1;
                let enters = matches!(
                    (direction, ep.kind),
                    (OverlaySweepDirection::Forward, EndpointKind::Start)
                        | (OverlaySweepDirection::Reverse, EndpointKind::End)
                );
                if enters {
                    if let Some(val) = prop_of(ep.overlay).and_then(NonNilPropertyValue::new) {
                        let matches_initial =
                            eq_value_swp(&val.value(), &initial_value, is_positioned);
                        if !matches_initial {
                            differing_count += 1;
                        }
                        active.push(ActiveCarrier {
                            identity: ep_id,
                            matches_initial,
                        });
                        active_changed = true;
                    }
                } else if let Some(idx) = active.iter().position(|c| c.identity == ep_id) {
                    let removed = active.swap_remove(idx);
                    if !removed.matches_initial {
                        differing_count -= 1;
                    }
                    active_changed = true;
                }
            }

            let tp_at_ov_pos = next_tp == Some(ov_pos);
            if !active.is_empty() {
                next_tp = None;
            } else if has_text_props && (!was_empty || tp_at_ov_pos) {
                next_tp = next_text_prop_change(ov_pos, limit_byte);
            }

            if !active_changed && !tp_at_ov_pos {
                continue;
            }

            // Decide whether the effective property changed at `ov_pos`:
            if active.is_empty() {
                let eff = if has_text_props {
                    text_prop_value_at_boundary(ov_pos)
                } else {
                    default_text_prop_value
                };
                if !eq_value_swp(&eff, &initial_value, is_positioned) {
                    return Some(ov_pos);
                }
            } else if differing_count == 0 {
                // Every active overlay matches `initial_value`; regardless of
                // precedence winner, the effective value is unchanged.
            } else if differing_count == active.len() {
                // Every active overlay differs from `initial_value`; regardless
                // of precedence winner, the effective value has changed.
                return Some(ov_pos);
            } else {
                // Mixed non-nil active overlays: run exact GNU sequential
                // reduction at `sample_byte` (no `core.read()` lock is held).
                let sample_byte = match direction {
                    OverlaySweepDirection::Forward => ov_pos,
                    OverlaySweepDirection::Reverse => EmacsBytePos::new(ov_pos.get() - 1),
                };
                let eff = self
                    .property_winner_at_emacs_byte_pos_resolved(
                        sample_byte,
                        &prop_of,
                        match &priority_policy {
                            OverlayPriorityResolution::UniformZero => {
                                OverlayPriorityResolution::UniformZero
                            }
                            OverlayPriorityResolution::Lookup(p) => {
                                OverlayPriorityResolution::Lookup(p)
                            }
                        },
                        None::<(u64, fn(Value) -> Option<Value>)>,
                    )
                    .map_or(Value::NIL, OverlayPropertyWinner::value);
                if !eq_value_swp(&eff, &initial_value, is_positioned) {
                    return Some(ov_pos);
                }
            }
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn highest_priority_overlay_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        property: Value,
    ) -> Option<Value> {
        self.best_overlay_among(
            property,
            self.index.overlays_at_iter(pos),
            |overlay| overlay_covers_pos(overlay, pos),
            &overlay_plist_property,
        )
    }

    /// Select the highest-precedence window-visible overlay whose caller-owned
    /// property resolver returns a non-nil value.
    ///
    /// The closure keeps category/alias lookup outside the interval index while
    /// this module remains the sole owner of GNU overlay precedence and window
    /// filtering.  The typed result retains both the winning object and value.
    pub fn resolve_overlay_property_at_emacs_byte_pos<R>(
        &self,
        pos: EmacsBytePos,
        window_id: Option<u64>,
        mut property_value: R,
    ) -> OverlayPropertyAtPoint<'_, R>
    where
        R: OverlayPropertyResolver,
    {
        let source = OverlayReadRef::List(self);
        let mut active = source.active_property_overlays_at(pos, window_id, &mut property_value);
        match active.winner() {
            Some(winner) => OverlayPropertyAtPoint::Present(OverlayPropertyResolution {
                overlays: source,
                at: pos,
                window_id,
                winner,
                active,
                property_value,
            }),
            None => OverlayPropertyAtPoint::Vacant(OverlayPropertyVacancy {
                overlays: source,
                at: pos,
                window_id,
                active,
                property_value,
            }),
        }
    }

    /// Create a bounded monotonic property sweep for redisplay.
    ///
    /// Unlike an exact at-point extent query, this initializes active overlays
    /// once at `bounds.start()` and streams endpoint groups in ascending order.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn overlay_property_sweep<R>(
        &self,
        bounds: EmacsByteRange,
        window_id: Option<u64>,
        property_value: R,
    ) -> OverlayPropertySweep<'_, R>
    where
        R: OverlayPropertyResolver,
    {
        OverlayPropertySweep::new(self, bounds, window_id, property_value)
    }

    /// GNU `get_char_property_and_overlay` (src/textprop.c): PROPERTY's value from
    /// the highest-precedence overlay at POS that carries it, with
    /// window-specific overlays filtered against `window_id`.
    ///
    /// `None` means *no* overlay carries the property, and only then may the
    /// caller fall back to the **text** property. An overlay that carries it
    /// SHADOWS the text property outright: the value never merges with the
    /// text-property value, and no lower-precedence overlay gets a say -- not even
    /// when the winner's value happens to mean "inactive" (an `invisible` value
    /// absent from `buffer-invisibility-spec`, say). That is the policy for
    /// `display`, `invisible`, `fontified` and `mouse-face`. `face` is the sole
    /// exception and uses
    /// [`Self::overlay_property_values_ascending_at_emacs_byte_pos`].
    ///
    /// This is the value-only form for callers whose runs are already bounded
    /// at every overlay boundary and therefore do not need an extent query or
    /// monotonic sweep.
    pub fn highest_priority_overlay_property_value_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        property: Value,
        window_id: Option<u64>,
    ) -> Option<Value> {
        // Record range-view underflow BEFORE any absent-property fast path so a
        // window-range snapshot queried below its capture floor still escalates
        // to the whole-buffer retry.
        self.note_overlay_view_query(pos);
        // `overlay_property_named` inspects direct plist keys only (no category
        // or alias indirection). When `may_contain_property(property)` is false,
        // the owner-maintained bloom/inline/refcount summary proves no live
        // overlay carries `property` without touching any plist cons cell or
        // publishing the lazy endpoint tree (0 observed collection_reads owners).
        if !self.may_contain_property(property) {
            return None;
        }
        match self.resolve_overlay_property_at_emacs_byte_pos(pos, window_id, |overlay| {
            overlay_property_named(overlay, property)
        }) {
            OverlayPropertyAtPoint::Present(resolution) => Some(resolution.value()),
            OverlayPropertyAtPoint::Vacant(_) => None,
        }
    }

    #[cfg(test)]
    /// The overlay half of GNU `face_at_buffer_position` (src/xfaces.c): every
    /// window-visible overlay's PROPERTY value at POS in ASCENDING precedence
    /// (`sort_overlays` order), for the one policy where overlay values MERGE
    /// instead of shadowing -- `face`. Higher precedence merges last and so wins.
    ///
    /// Ordering is GNU `compare_overlays`: priority, then containment weighed
    /// against the secondary priority of a `(PRIMARY . SECONDARY)` `priority`
    /// value, then a stable tiebreak. A bare `priority`-integer comparison is not
    /// equivalent -- it silently reads a cons `priority` as 0 and drops the
    /// containment rule.
    pub(crate) fn overlay_property_values_ascending_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        property: Value,
        window_id: Option<u64>,
    ) -> Vec<Value> {
        self.overlay_effective_property_values_ascending_at_emacs_byte_pos(
            pos,
            std::slice::from_ref(&property),
            window_id,
        )
    }

    #[cfg(test)]
    /// GNU `overlay-get` property lookup composed with the ascending overlay
    /// merge order used by `face_at_buffer_position`.
    ///
    /// `property_lookup_order` contains the canonical property first followed
    /// by its `char-property-alias-alist` fallbacks.  Lookup happens WITHIN
    /// each overlay before overlay precedence is considered: a high-priority
    /// overlay carrying an alias must still merge after a lower-priority
    /// overlay carrying the canonical name.  Querying each name across all
    /// overlays separately would reverse that GNU ordering.
    pub(crate) fn overlay_effective_property_values_ascending_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        property_lookup_order: &[Value],
        window_id: Option<u64>,
    ) -> Vec<Value> {
        let mut carriers: Vec<Value> = self
            .iter_overlays_at_emacs_byte_pos(pos)
            .filter(|overlay| {
                overlay_applies_to_window(*overlay, window_id)
                    && overlay_property_in_lookup_order(*overlay, property_lookup_order)
                        .is_some_and(|value| !value.is_nil())
            })
            .collect();
        // One carrier is the common case on a redisplay line, and it is
        // already in order: key nothing and allocate nothing for it.
        if carriers.len() > 1 {
            sort_overlays_by_precedence_ascending(&mut carriers);
        }
        carriers
            .into_iter()
            .filter_map(|overlay| overlay_property_in_lookup_order(overlay, property_lookup_order))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn highest_priority_overlay_for_inserted_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        property: &Value,
    ) -> Option<Value> {
        self.highest_priority_overlay_for_inserted_emacs_byte_pos_with(
            pos,
            property,
            &overlay_plist_property,
        )
    }

    /// [`Self::highest_priority_overlay_for_inserted_emacs_byte_pos`] reading
    /// `priority' the way the caller says (see [`OverlayPriorityLookup`]).
    pub(crate) fn highest_priority_overlay_for_inserted_emacs_byte_pos_with(
        &self,
        pos: EmacsBytePos,
        property: &Value,
        value_of: OverlayPropertyLookup,
    ) -> Option<Value> {
        self.best_overlay_among(
            *property,
            self.index.overlays_touching(pos),
            |overlay| {
                let Some(data) = overlay.as_overlay_data() else {
                    return false;
                };
                if data.buffer.is_none() {
                    return false;
                }
                let range = overlay_data_range(data);
                !(range.start() == pos && data.front_advance
                    || range.end() == pos && !data.rear_advance)
                    && range.start() <= pos
                    && pos <= range.end()
            },
            value_of,
        )
    }

    pub fn sort_overlay_ids_by_priority_desc(&self, overlay_ids: &mut [Value]) {
        self.sort_overlay_ids_by_priority_desc_with(overlay_ids, &overlay_plist_priority);
    }

    /// [`Self::sort_overlay_ids_by_priority_desc`] reading `priority' the way
    /// the caller says -- which is how a caller holding an obarray lets the
    /// `category' fallback decide, as GNU's `sort_overlays' does.
    pub fn sort_overlay_ids_by_priority_desc_with(
        &self,
        overlay_ids: &mut [Value],
        priority_of: OverlayPriorityLookup,
    ) {
        sort_overlay_ids_by_priority_desc_impl(overlay_ids, priority_of);
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn adjust_for_insert_at_emacs_byte_pos(
        &mut self,
        pos: EmacsBytePos,
        len: EmacsByteLen,
        before_markers: bool,
    ) {
        if len.is_empty() {
            return;
        }
        self.adjust_for_text_edit(OverlayTextEdit::Insert {
            position: pos,
            length: len,
            before_markers,
        });
    }

    pub(crate) fn adjust_for_inserted_text(
        &mut self,
        insertion: TextInsertion,
        before_markers: bool,
    ) {
        self.adjust_for_insert_at_emacs_byte_pos(
            insertion.byte_pos(),
            insertion.extent().emacs_bytes(),
            before_markers,
        );
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn adjust_for_delete_emacs_byte_range(&mut self, range: EmacsByteRange) {
        if range.is_empty() {
            return;
        }
        self.adjust_for_text_edit(OverlayTextEdit::Delete { range });
    }

    fn apply_edit_effects(&mut self, effects: Vec<OverlayEditEffect>) {
        for effect in effects {
            match effect {
                OverlayEditEffect::Resized { overlay, range } => {
                    let _ = overlay.with_overlay_data_mut(|object| {
                        object.start = range.start().get();
                        object.end = range.end().get();
                    });
                    self.bump_snapshot_copy_revision(overlay);
                }
                OverlayEditEffect::Evaporated {
                    overlay,
                    collapsed_at,
                } => {
                    let _ = overlay.with_overlay_data_mut(|object| {
                        object.start = collapsed_at.get();
                        object.end = collapsed_at.get();
                        object.buffer = None;
                    });
                    // The edit removed it from this list; no later capture can
                    // see it here.
                    self.forget_snapshot_copy(overlay);
                }
            }
        }
    }

    pub(crate) fn adjust_for_deleted_text(&mut self, range: TextEditRange) {
        self.adjust_for_delete_emacs_byte_range(range.byte_range());
    }

    pub(crate) fn adjust_for_replace_at_emacs_byte_pos(
        &mut self,
        start: EmacsBytePos,
        old_len: EmacsByteLen,
        new_len: EmacsByteLen,
    ) {
        if old_len.is_empty() {
            self.adjust_for_insert_at_emacs_byte_pos(start, new_len, false);
            return;
        }

        self.adjust_for_insert_at_emacs_byte_pos(start.add_len(old_len), new_len, true);
        self.adjust_for_delete_emacs_byte_range(EmacsByteRange::from_start_len(start, old_len));
    }

    pub(crate) fn adjust_for_replaced_text(&mut self, replacement: TextReplacement) {
        self.adjust_for_replace_at_emacs_byte_pos(
            replacement.byte_start(),
            replacement.old_byte_len(),
            replacement.new_byte_len(),
        );
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_front_advance(&mut self, overlay: Value, advance: bool) {
        self.invalidate_snapshot();
        let _ = overlay.with_overlay_data_mut(|data| {
            data.front_advance = advance;
        });
        self.index.bump_generation();
        self.bump_snapshot_copy_revision(overlay);
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_rear_advance(&mut self, overlay: Value, advance: bool) {
        self.invalidate_snapshot();
        let _ = overlay.with_overlay_data_mut(|data| {
            data.rear_advance = advance;
        });
        self.index.bump_generation();
        self.bump_snapshot_copy_revision(overlay);
    }

    pub fn get(&self, overlay: Value) -> Option<Overlay> {
        self.index
            .contains(overlay)
            .then(|| overlay.as_overlay_data().unwrap().clone())
    }

    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    pub fn next_boundary_after_emacs_byte_pos(&self, pos: EmacsBytePos) -> Option<EmacsBytePos> {
        self.next_boundary_after_until_emacs_byte_pos(pos, EmacsBytePos::new(usize::MAX))
    }

    pub(crate) fn next_boundary_after_until_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        limit: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.note_overlay_view_query(pos);
        self.index.next_boundary_after(pos, limit)
    }

    /// Next overlay boundary in `(pos, limit]` that may affect any direct key
    /// in `properties`, without publishing the lazy endpoint index.
    ///
    /// Always records `note_overlay_view_query(pos)` first so window-range
    /// underflow stays exact. When none of `properties` exist on any overlay,
    /// returns `None` in O(1) with zero observed owners and without touching
    /// the endpoint index or interval tree. When some property exists and the
    /// endpoint tree is already published, uses `OrderedFilterMask` to skip
    /// non-carrier subtrees in O(log N); when cold, falls back to the
    /// non-publishing interval boundary walk.
    pub fn next_property_boundary_after_until_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        limit: EmacsBytePos,
        properties: &[Value],
    ) -> Option<EmacsBytePos> {
        self.note_overlay_view_query(pos);
        if pos >= limit
            || !properties
                .iter()
                .any(|&property| self.may_contain_property(property))
        {
            return None;
        }
        self.index.next_boundary_after_matching_no_publish(
            pos,
            limit,
            OverlayPropertyFilter::for_properties(properties.iter().copied()),
        )
    }

    /// Next overlay boundary in `(pos, limit]` that may affect any direct key
    /// in `properties`, publishing the lazy endpoint index on first hit so
    /// repeated single-property scans skip unrelated overlay subtrees in
    /// O(log N).
    #[cfg(test)]
    pub(crate) fn next_property_boundary_after_until_emacs_byte_pos_indexed(
        &self,
        pos: EmacsBytePos,
        limit: EmacsBytePos,
        properties: &[Value],
    ) -> Option<EmacsBytePos> {
        self.note_overlay_view_query(pos);
        if pos >= limit
            || !properties
                .iter()
                .any(|&property| self.may_contain_property(property))
        {
            return None;
        }
        self.index.next_boundary_after_matching_published(
            pos,
            limit,
            OverlayPropertyFilter::for_properties(properties.iter().copied()),
        )
    }

    /// Previous overlay boundary in `[limit, pos)` that may affect any direct
    /// key in `properties`, publishing the lazy endpoint index on first hit so
    /// repeated single-property scans skip unrelated overlay subtrees in
    /// O(log N).
    #[cfg(test)]
    pub(crate) fn previous_property_boundary_before_since_emacs_byte_pos_indexed(
        &self,
        pos: EmacsBytePos,
        limit: EmacsBytePos,
        properties: &[Value],
    ) -> Option<EmacsBytePos> {
        self.note_overlay_view_query(pos);
        if pos <= limit
            || !properties
                .iter()
                .any(|&property| self.may_contain_property(property))
        {
            return None;
        }
        self.index.previous_boundary_before_matching_published(
            pos,
            limit,
            OverlayPropertyFilter::for_properties(properties.iter().copied()),
        )
    }

    /// Return the next endpoint without allocating or publishing a lazy index.
    /// Until the endpoint index exists, this combines the next interval start
    /// with ends of intervals containing `pos`; later queries reuse the tree.
    #[doc(hidden)]
    pub fn next_boundary_after_until_emacs_byte_pos_no_alloc(
        &self,
        pos: EmacsBytePos,
        limit: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.note_overlay_view_query(pos);
        self.index.next_boundary_after_no_alloc(pos, limit)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn previous_boundary_before_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.previous_boundary_before_since_emacs_byte_pos(pos, EmacsBytePos::ZERO)
    }

    pub(crate) fn previous_boundary_before_since_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        limit: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.note_overlay_view_query(pos);
        self.index.previous_boundary_before(pos, limit)
    }

    #[doc(hidden)]
    pub fn dump_overlays(&self) -> Vec<Value> {
        self.index.values().collect()
    }

    #[doc(hidden)]
    pub fn from_dump(overlays: Vec<Value>) -> Self {
        let mut list = Self::new();
        let entries: Vec<_> = overlays
            .into_iter()
            .filter_map(|overlay| {
                let data = overlay.as_overlay_data()?;
                data.buffer?;
                Some((
                    overlay,
                    EmacsByteRange::new(EmacsBytePos::new(data.start), EmacsBytePos::new(data.end)),
                ))
            })
            .collect();
        let attached = list
            .index
            .attach_batch(&entries, OverlayBatchOrder::AscendingQueryOrder);
        debug_assert!(attached, "fresh overlay list rejected its dump batch");
        // Batch attachment bypasses the incremental component updates.
        list.content_dirty.set(true);
        list
    }

    fn best_overlay_among<I, F>(
        &self,
        property: Value,
        candidates: I,
        predicate: F,
        value_of: OverlayPropertyLookup,
    ) -> Option<Value>
    where
        I: IntoIterator<Item = Value>,
        F: Fn(Value) -> bool,
    {
        let priority_of = |overlay: Value| value_of(overlay, priority_value());
        let priority_of: OverlayPriorityLookup = &priority_of;
        let mut best: Option<Value> = None;
        for overlay in candidates {
            #[cfg(test)]
            BEST_OVERLAY_CANDIDATE_INSPECTIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if !predicate(overlay) {
                continue;
            }
            let Some(value) = value_of(overlay, property) else {
                continue;
            };
            if value.is_nil() {
                continue;
            }
            match best {
                None => best = Some(overlay),
                Some(current)
                    if compare_overlay_precedence_keys(
                        current,
                        overlay_precedence(current, priority_of),
                        overlay,
                        overlay_precedence(overlay, priority_of),
                    ) == Ordering::Less =>
                {
                    best = Some(overlay);
                }
                _ => {}
            }
        }
        best
    }
}

fn sort_overlay_ids_by_priority_desc_impl(
    overlay_ids: &mut [Value],
    priority_of: OverlayPriorityLookup,
) {
    if overlay_ids.len() < 2 {
        return;
    }
    // Key once per overlay, then sort (see `OverlayPrecedence`).
    let mut keyed: Vec<(Value, Option<OverlayPrecedence>)> = overlay_ids
        .iter()
        .map(|overlay| (*overlay, overlay_precedence(*overlay, priority_of)))
        .collect();
    gnu_sort_overlay_keys_ascending(&mut keyed);
    keyed.reverse();
    for (slot, (overlay, _)) in overlay_ids.iter_mut().zip(keyed) {
        *slot = overlay;
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn overlay_live_buffer(overlay: Value) -> Option<crate::buffer::BufferId> {
    overlay.as_overlay_data().and_then(|d| d.buffer)
}

fn overlay_data_range(data: &OverlayData) -> EmacsByteRange {
    let (start, end) = data.current_range();
    EmacsByteRange::new(EmacsBytePos::new(start), EmacsBytePos::new(end))
}

fn overlay_range(overlay: Value) -> Option<EmacsByteRange> {
    let data = overlay.as_overlay_data()?;
    data.buffer.map(|_| overlay_data_range(data))
}

#[cfg(any(test, feature = "test-support"))]
fn overlay_covers_pos(overlay: Value, pos: EmacsBytePos) -> bool {
    let Some(data) = overlay.as_overlay_data() else {
        return false;
    };
    if data.buffer.is_none() {
        return false;
    }
    let range = overlay_data_range(data);
    range.start() <= pos && pos < range.end()
}

fn same_overlay_identity(left: Option<Value>, right: Option<Value>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => eq_value(&left, &right),
        (None, None) => true,
        _ => false,
    }
}

fn overlay_property_named(overlay: Value, prop_name: Value) -> Option<Value> {
    let plist = overlay.as_overlay_data()?.plist;
    plist::plist_get(plist, &prop_name)
}

#[cfg(test)]
fn overlay_property_in_lookup_order(
    overlay: Value,
    property_lookup_order: &[Value],
) -> Option<Value> {
    let (canonical, aliases) = property_lookup_order.split_first()?;

    // GNU `lookup_char_property` returns a directly present canonical value
    // immediately, even when that value is nil.  A canonical nil therefore
    // blocks alias fallback; the caller subsequently decides that this
    // overlay is not a carrier and may continue to a lower overlay.
    if let Some(value) = overlay_property_named(overlay, *canonical) {
        return Some(value);
    }

    // Aliases are fallback candidates: GNU keeps scanning while their values
    // are nil and returns the first non-nil one.
    aliases.iter().find_map(|property| {
        overlay_property_named(overlay, *property).filter(|value| !value.is_nil())
    })
}

/// Whether `overlay`'s contributions apply in the window being laid out. GNU
/// restricts an overlay carrying a `window` property to that window only (e.g.
/// hl-line with a non-sticky flag). A missing or non-window `window` property is
/// unrestricted, and `window_id == None` (no window context) applies every
/// overlay. Mirrors the layout engine's same-named check, one abstraction level
/// down (raw overlay `Value` rather than a buffer view).
fn overlay_applies_to_window(overlay: Value, window_id: Option<u64>) -> bool {
    let Some(window_prop) = overlay_property_named(
        overlay,
        Value::from_sym_id(neovm_value::intern::WellKnown::Window.id()),
    ) else {
        return true;
    };
    let Some(target) = window_prop.as_window_id() else {
        return true;
    };
    window_id.is_none_or(|current| current == target)
}

/// Everything `compare_overlay_precedence` reads from one overlay: its
/// priorities, its range and its identity.  A sort reads this once per
/// overlay instead of recomputing the range and walking the plist on every
/// comparison (GNU `sort_overlays` likewise loads each overlay once).
#[derive(Clone, Copy)]
struct OverlayPrecedence {
    priority: i64,
    subpriority: i64,
    range: EmacsByteRange,
    identity: neovm_value::heap_types::OverlaySerial,
}

/// How overlay priority is resolved during a property-winner reduction.
#[derive(Clone, Copy, Debug)]
pub(crate) enum OverlayPriorityResolution<P> {
    /// Neither `'priority`, `'category`, nor any priority alias is present in
    /// the buffer's overlays, so every overlay has `(0, 0)` priority.
    UniformZero,
    /// Resolve priority per overlay using caller-supplied concrete lookup.
    Lookup(P),
}

/// Direction of a monotonic single-property-change sweep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlaySweepDirection {
    Forward,
    Reverse,
}

fn overlay_precedence_with_range(
    overlay: Value,
    range: EmacsByteRange,
    (priority, subpriority): (i64, i64),
) -> Option<OverlayPrecedence> {
    let data = overlay.as_overlay_data().filter(|d| d.buffer.is_some())?;
    Some(OverlayPrecedence {
        priority,
        subpriority,
        range,
        identity: data.serial,
    })
}

fn overlay_precedence(
    overlay: Value,
    priority_of: OverlayPriorityLookup,
) -> Option<OverlayPrecedence> {
    let data = overlay.as_overlay_data().filter(|d| d.buffer.is_some())?;
    let (priority, subpriority) = overlay_priority(overlay, priority_of);
    Some(OverlayPrecedence {
        priority,
        subpriority,
        range: overlay_data_range(data),
        identity: overlay_identity_key(overlay),
    })
}

#[cfg(test)]
/// Order `overlays` by ascending precedence, reading each overlay's key once.
fn sort_overlays_by_precedence_ascending(overlays: &mut [Value]) {
    let mut keyed: Vec<(Value, Option<OverlayPrecedence>)> = overlays
        .iter()
        .map(|overlay| {
            (
                *overlay,
                overlay_precedence(*overlay, &overlay_plist_priority),
            )
        })
        .collect();
    gnu_sort_overlay_keys_ascending(&mut keyed);
    for (slot, (overlay, _)) in overlays.iter_mut().zip(keyed) {
        *slot = overlay;
    }
}

/// GNU buffer.c:3347 calls the host's qsort in ascending order, then
/// Foverlays_at reverses its result (buffer.c:3917). The comparator is not a
/// total order: using Rust's sort or reversing the comparator changes cyclic
/// cases and can panic. Keys are call-local immutable scalar snapshots taken
/// before sorting, with no Lisp callbacks or state shared between mutators.
fn gnu_sort_overlay_keys_ascending(keyed: &mut [(Value, Option<OverlayPrecedence>)]) {
    unsafe extern "C" fn compare(
        left: *const libc::c_void,
        right: *const libc::c_void,
    ) -> libc::c_int {
        // SAFETY: qsort passes aligned pointers to initialized elements of
        // the slice below; it only relocates Copy records within that slice.
        let (left, left_key) = unsafe { *left.cast::<(Value, Option<OverlayPrecedence>)>() };
        let (right, right_key) = unsafe { *right.cast::<(Value, Option<OverlayPrecedence>)>() };
        match compare_overlay_precedence_keys(left, left_key, right, right_key) {
            Ordering::Less => -1,
            Ordering::Equal => 0,
            Ordering::Greater => 1,
        }
    }
    // SAFETY: the slice contains initialized Copy values, its allocation is
    // writable for len * size bytes, and the callback cannot run Lisp/panic.
    unsafe {
        libc::qsort(
            keyed.as_mut_ptr().cast(),
            keyed.len(),
            std::mem::size_of::<(Value, Option<OverlayPrecedence>)>(),
            Some(compare),
        );
    }
}

fn compare_overlay_precedence(left: Value, right: Value) -> Ordering {
    compare_overlay_precedence_keys(
        left,
        overlay_precedence(left, &overlay_plist_priority),
        right,
        overlay_precedence(right, &overlay_plist_priority),
    )
}

fn compare_overlay_precedence_keys(
    left: Value,
    left_key: Option<OverlayPrecedence>,
    right: Value,
    right_key: Option<OverlayPrecedence>,
) -> Ordering {
    let Some(left_key) = left_key else {
        return Ordering::Less;
    };
    let Some(right_key) = right_key else {
        return Ordering::Greater;
    };
    let (left_priority, left_subpriority) = (left_key.priority, left_key.subpriority);
    let (right_priority, right_subpriority) = (right_key.priority, right_key.subpriority);
    let left_range = left_key.range;
    let right_range = right_key.range;

    if left_priority != right_priority {
        return left_priority.cmp(&right_priority);
    }
    if left_range.start() < right_range.start() {
        if left_range.end() < right_range.end() && left_subpriority > right_subpriority {
            Ordering::Greater
        } else {
            Ordering::Less
        }
    } else if left_range.start() > right_range.start() {
        if left_range.end() > right_range.end() && left_subpriority < right_subpriority {
            Ordering::Less
        } else {
            Ordering::Greater
        }
    } else if left_range.end() != right_range.end() {
        if right_range.end() < left_range.end() {
            Ordering::Less
        } else {
            Ordering::Greater
        }
    } else if left_subpriority != right_subpriority {
        left_subpriority.cmp(&right_subpriority)
    } else if eq_value(&left, &right) {
        Ordering::Equal
    } else if left_key.identity < right_key.identity {
        // GNU buffer.c:3281 compares XLI(overlay) here, an order it documents
        // as arbitrary. The identity is instead the overlay's creation serial
        // (OverlaySerial): later creation sorts later and wins, deterministically.
        Ordering::Less
    } else {
        Ordering::Greater
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn overlay_identity_key(overlay: Value) -> neovm_value::heap_types::OverlaySerial {
    overlay
        .as_overlay_data()
        .expect("overlay identity needs an overlay payload")
        .serial
}

/// The symbol `priority', interned once.
fn priority_symbol_id() -> neovm_value::intern::SymId {
    static ID: std::sync::OnceLock<neovm_value::intern::SymId> = std::sync::OnceLock::new();
    *ID.get_or_init(|| neovm_value::intern::intern("priority"))
}

/// How the sort reads an overlay's `priority'.
///
/// GNU's `sort_overlays' asks `Foverlay_get', which falls back to the
/// `category' symbol's plist when the overlay carries none of its own. That
/// fallback needs an obarray, which this layer has none of, so a caller that
/// has one passes the lookup in; callers without one read the overlay's own
/// plist, which is what this layer did for everyone before.
pub(crate) type OverlayPriorityLookup<'a> = &'a dyn Fn(Value) -> Option<Value>;

/// How a caller reads any property of an overlay -- `Foverlay_get' when the
/// caller has an obarray (so `category' is followed), the overlay's own plist
/// otherwise.
pub(crate) type OverlayPropertyLookup<'a> = &'a dyn Fn(Value, Value) -> Option<Value>;

#[cfg(any(test, feature = "test-support"))]
fn overlay_plist_property(overlay: Value, property: Value) -> Option<Value> {
    overlay_property_named(overlay, property)
}

fn priority_value() -> Value {
    Value::from_sym_id(priority_symbol_id())
}

fn overlay_plist_priority(overlay: Value) -> Option<Value> {
    plist_get_by_symbol_id(overlay.as_overlay_data()?.plist, priority_symbol_id())
}

#[inline]
fn overlay_priority_from_value(value: Option<Value>) -> (i64, i64) {
    match value.filter(|value| !value.is_nil()) {
        None => (0, 0),
        Some(value) => match value.kind() {
            ValueKind::Fixnum(n) => (n, 0),
            ValueKind::Cons => (
                priority_component(value.cons_car()),
                priority_component(value.cons_cdr()),
            ),
            _ => (0, 0),
        },
    }
}

fn overlay_priority(overlay: Value, priority_of: OverlayPriorityLookup) -> (i64, i64) {
    overlay_priority_from_value(priority_of(overlay))
}

fn priority_component(value: Value) -> i64 {
    match value.kind() {
        ValueKind::Fixnum(n) => n,
        _ => 0,
    }
}

/// A plist lookup by symbol identity.  Resolving each key to its NAME and
/// comparing strings cost a name lookup per entry, on every comparison of
/// the sort `get-char-property' makes over the overlays at a position.
fn plist_get_by_symbol_id(plist: Value, prop: neovm_value::intern::SymId) -> Option<Value> {
    let mut tail = plist;
    loop {
        if !tail.is_cons() {
            return None;
        };
        let pair_car = tail.cons_car();
        let pair_cdr = tail.cons_cdr();
        if !pair_cdr.is_cons() {
            return None;
        };
        if pair_car.as_bare_symbol_id() == Some(prop) {
            return Some(pair_cdr.cons_car());
        }
        tail = pair_cdr.cons_cdr();
    }
}

fn overlay_plist_put(plist: Value, prop: Value, value: Value) -> (Value, bool, Option<Value>) {
    let mut tail = plist;
    while tail.is_cons() {
        let rest = tail.cons_cdr();
        if !rest.is_cons() {
            break;
        }
        if eq_value(&tail.cons_car(), &prop) {
            let old = rest.cons_car();
            let changed = !eq_value(&old, &value);
            rest.set_car(value);
            return (plist, changed, Some(old));
        }
        tail = rest.cons_cdr();
    }
    (
        Value::cons(prop, Value::cons(value, plist)),
        !value.is_nil(),
        None,
    )
}

impl Default for OverlayList {
    fn default() -> Self {
        Self::new()
    }
}

impl GcTrace for OverlayList {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        self.trace_roots_with(&mut |value| roots.push(value));
    }

    fn trace_roots_with(&self, visit: &mut dyn FnMut(Value)) {
        for overlay in self.index.values() {
            visit(overlay);
        }
        for entry in self.snapshot_copies.borrow().values() {
            visit(entry.copy);
        }
        if let Some(snapshot) = self.snapshot.borrow().as_ref() {
            snapshot.trace_roots_with(visit);
        }
    }
}

/// Fold a Lisp value into `hasher` by CONTENT, following conses and strings.
///
/// `depth` only bounds pathological self-referential structure; a plist that
/// deep is folded by identity from there down, which over-invalidates rather
/// than under-invalidates. Unlike `sxhash`, nothing is skipped for being long.
/// What an overlay property means to [`OverlayList::content_digest`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlayPropertyRelevance {
    /// Redisplay reads it, so the digest must fold its value.
    Rendered,
    /// `category`: the value is a SYMBOL whose plist supplies the real
    /// properties, and that plist can be rewritten without touching any
    /// overlay, so no digest of the overlay itself can be trusted.
    CategoryIndirection,
    /// Nothing that builds a glyph can see it.
    Unrendered,
}

/// The overlay properties redisplay reads, and therefore the only ones a
/// content digest has to cover.
///
/// This is an ALLOWLIST rather than "hash the whole plist", and the reason is
/// concrete: application code routinely parks freshly allocated objects on
/// overlays that nothing renders. The `rust-lsp-typing` fixture puts a
/// `json-parse-string` hash table under `lsp-diagnostic` on every overlay it
/// makes, so a digest that folded the whole plist would move on every frame --
/// not conservatively slow, simply inert.
///
/// The list is auditable, not guessed: redisplay resolves a fixed set of
/// property NAMES, so a property outside the set cannot reach a glyph. It was
/// taken by reading the layout engine's property lookups, and anything added
/// there has to be added here. `help-echo` is deliberately absent: the layout
/// engine names it only in its own tests, and mouse highlight re-reads overlays
/// live rather than consulting the glyph matrix.
///
/// Fixed `WellKnown` identities, as GNU compares against `Qface` and friends:
/// no obarray lookup, and nothing a pdump load can make stale.
const RENDERED_OVERLAY_PROPERTIES: [WellKnown; 12] = [
    WellKnown::Face,
    WellKnown::Display,
    WellKnown::Invisible,
    WellKnown::BeforeString,
    WellKnown::AfterString,
    WellKnown::LinePrefix,
    WellKnown::WrapPrefix,
    WellKnown::Priority,
    WellKnown::Window,
    WellKnown::Cursor,
    WellKnown::MouseFace,
    WellKnown::NeomacsCursorEffect,
];

impl OverlayPropertyRelevance {
    #[inline]
    fn of(key: Value) -> Self {
        let is = |property: WellKnown| key.bits() == Value::symbol(property).bits();
        if is(WellKnown::Category) {
            Self::CategoryIndirection
        } else if RENDERED_OVERLAY_PROPERTIES.into_iter().any(is) {
            Self::Rendered
        } else {
            Self::Unrendered
        }
    }
}

fn hash_value_content(value: Value, depth: u32, hasher: &mut rustc_hash::FxHasher) {
    use neovm_value::value::ValueKind;
    use std::hash::Hasher;

    const MAX_DEPTH: u32 = 32;
    if depth > MAX_DEPTH {
        hasher.write_u64(value.bits() as u64);
        return;
    }
    match value.kind() {
        ValueKind::Nil => hasher.write_u8(1),
        ValueKind::T => hasher.write_u8(2),
        ValueKind::Fixnum(n) => {
            hasher.write_u8(3);
            hasher.write_i64(n);
        }
        ValueKind::Symbol(id) | ValueKind::Subr(id) => {
            hasher.write_u8(4);
            hasher.write_u32(id.to_raw());
        }
        ValueKind::String => {
            hasher.write_u8(5);
            match value.as_lisp_string() {
                Some(s) => {
                    hasher.write(s.as_bytes());
                    // A `before-string`'s own text properties are part of what
                    // it renders as, and `put-text-property` on it moves no
                    // overlay tick. Folding the interval table's mutation
                    // counter catches that; two strings built the same way
                    // reach the same counter, so it does not over-invalidate
                    // an honest rebuild.
                    hasher.write_u64(s.intervals().mutation_tick());
                }
                None => hasher.write_u64(value.bits() as u64),
            }
        }
        ValueKind::Cons => {
            hasher.write_u8(6);
            let mut cursor = value;
            // Iterative along the cdr so a long plist cannot recurse deeply.
            let mut seen = 0u32;
            while cursor.is_cons() && seen < 4096 {
                hash_value_content(cursor.cons_car(), depth + 1, hasher);
                cursor = cursor.cons_cdr();
                seen += 1;
            }
            if !cursor.is_nil() {
                hash_value_content(cursor, depth + 1, hasher);
            }
        }
        // Floats, vectors, records, buffers, markers, hash tables and anything
        // else fold in by identity: a rebuilt one differs, which escalates.
        _ => {
            hasher.write_u8(7);
            hasher.write_u64(value.bits() as u64);
        }
    }
}

#[doc(hidden)]
impl OverlayModificationHook {
    #[inline]
    pub fn hook_list(&self) -> Value {
        self.hook_list
    }
    #[inline]
    pub fn overlay(&self) -> Value {
        self.overlay
    }
}

#[cfg(test)]
#[path = "overlay/tests/overlay_test.rs"]
mod tests;
