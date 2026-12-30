//! Lisp value representation and fundamental operations.
//!
//! After the tagged pointer migration, `Value` is a type alias for
//! `TaggedValue`.  This module provides:
//!
//! - The `Value` type alias and re-exports of `ValueKind`, `VecLikeType`
//! - Convenience constructors that allocate on the thread-local heap
//! - Data types: `LambdaData`, `LambdaParams`, `LispHashTable`, `HashKey`, etc.
//! - Equality functions: `eq_value`, `eql_value`, `equal_value`
//! - List helpers: `list_to_vec`, `list_length`
//! - Lexical environment helpers: `lexenv_*`
//! - String text property helpers

use malachite::integer::Integer;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::Hash;
use std::str::FromStr;
use std::sync::OnceLock;

use num_enum::{IntoPrimitive, TryFromPrimitive};
use strum::{EnumString, IntoStaticStr};

use self::buffer_vocab::BufferId;
use self::positions::{CharPos0, CharRange};
use self::text_props::{PropertyInterval, TextPropertyPlistRun, TextPropertyTable};
use crate::error::{Flow, LispCondition, signal};
use crate::heap_types::LispString;
use crate::intern::{SymId, intern};
use crate::tagged::gc::{
    HeapWriteKind, MEMORY_USE_COUNT_LEN, MemoryUseCountSlot, note_heap_write, with_tagged_heap,
};
use crate::tagged::header::{
    BoolVectorObj, BufferObj, ByteCodeObj, CHAR_TABLE_TOP_SLOTS, CharTableObj, ConsCell,
    FontEntityData, FontEntityObj, FontObj, FontObjectData, FrameObj, HashTableObj, LambdaObj,
    LispValueSlice, MacroObj, MarkerObj, ObarrayObj, OverlayObj, ProcessObj, RecordObj,
    SubCharTableObj, SurfaceObj, TimerObj, VectorObj, VideoObj, WindowObj, XwidgetObj,
    XwidgetViewObj,
};
use crate::tagged::mutate;
use crate::tagged::value::{TAG_BITS, TAG_MASK, TaggedValue};

// ---------------------------------------------------------------------------
// The Value type — now a tagged pointer
// ---------------------------------------------------------------------------

/// Runtime Lisp value.
///
/// This is a type alias for `TaggedValue` — a single machine word (8 bytes on
/// 64-bit) encoding type and payload via tag bits.  Pattern matching uses
/// `value.kind()` → `ValueKind`.
pub type Value = TaggedValue;
pub use crate::tagged::heap_ref::{HeapMut, HeapRef};

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
#[doc(hidden)]
pub enum FunctionSourceIdentity {
    ByteCode(u64),
}

/// GNU `print_vectorlike_unreadable` (`src/print.c:1969-2006`) prints a
/// thread/mutex/condvar's Lisp string name when present, otherwise its hex
/// heap object address.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum ThreadingHandlePrintLabel<'a> {
    Named(&'a LispString),
    Address(usize),
}

pub mod buffer_vocab;
pub(crate) mod bytecode_semantics;
pub(crate) mod hook_publication;

pub(crate) use bytecode_semantics::bytecode_semantics;
pub mod flow_vocab;
mod hash_mutation;
#[doc(hidden)]
pub use hash_mutation::HashTableWrite;
#[doc(hidden)]
pub mod jit_runtime;
pub mod positions;
pub mod scratch_bridge;
pub mod text_props;

// Re-export tagged types for downstream use.
pub use crate::tagged::header::VecLikeType;

/// The logical fields `equal` compares for a marker: the owning buffer (raw
/// id) and, when attached, the byte position. A detached marker compares
/// equal to every other detached marker regardless of its stale position.
/// Reading the raw fields here keeps the bottom layer free of the editing
/// layer's marker helpers; `editing::marker` delegates to this.
#[doc(hidden)]
pub fn marker_equal_logical_fields(value: &Value) -> Option<(Option<u64>, usize)> {
    let data = value.as_marker_data()?;
    let bytepos = if data.buffer_id().is_some() {
        data.bytepos.get()
    } else {
        0
    };
    Some((data.buffer_id().map(|buffer| buffer.0), bytepos))
}

/// [`HashKey`] for a marker, derived from the same logical fields.
#[doc(hidden)]
pub fn marker_equal_hash_key_value(value: &Value) -> HashKey {
    match marker_equal_logical_fields(value) {
        Some(parts) => HashKey::Marker(Box::new(parts)),
        None => HashKey::Ptr(value.bits()),
    }
}

/// Bumped by every char-table mutation (allocation included). Consumers that
/// cache derived per-table state (the syntax parser's flat ASCII entry
/// table) key their cache on (table identity, this tick): any char-table
/// write anywhere invalidates all such caches, which is coarse but cheap -
/// syntax tables are effectively immutable during editing, and a refill is
/// ~18K Ir amortized over thousands of parses. Lives here because Value's
/// char-table allocation mints a new table identity; the text layer reads it
/// downward.
static CHAR_TABLE_WRITE_TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[inline]
#[doc(hidden)]
pub fn char_table_write_tick() -> u64 {
    CHAR_TABLE_WRITE_TICK.load(std::sync::atomic::Ordering::Relaxed)
}

#[inline]
#[doc(hidden)]
pub fn bump_char_table_write_tick() {
    CHAR_TABLE_WRITE_TICK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Bumped when an in-place cons mutation (`setcar` / `setcdr`) can alter a
/// syntax-table entry `(CODE+FLAGS . MATCHING-CHAR)` without touching the
/// enclosing char-table slots. Kept separate from [`CHAR_TABLE_WRITE_TICK`] so
/// char-table-only observers keep their exact tick contract while syntax
/// caches invalidate immediately on in-place `setcar`/`setcdr`.
static SYNTAX_CONS_WRITE_TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[inline]
#[doc(hidden)]
pub fn syntax_cons_write_tick() -> u64 {
    SYNTAX_CONS_WRITE_TICK
        .load(std::sync::atomic::Ordering::Relaxed)
        .wrapping_add(crate::tagged::gc::current_heap_jit_cons_write_tick())
}

#[inline]
pub(crate) fn bump_syntax_cons_write_tick() {
    SYNTAX_CONS_WRITE_TICK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
pub(crate) fn advance_syntax_cons_write_tick(delta: u64) {
    SYNTAX_CONS_WRITE_TICK.fetch_add(delta, std::sync::atomic::Ordering::Relaxed);
}
pub use crate::tagged::value::ValueKind;

// ---------------------------------------------------------------------------
// Data structures (unchanged — not part of the Value enum)
// ---------------------------------------------------------------------------

/// An insertion-order-preserving map from SymId to Value.
///
/// Used for lexical and dynamic environment frames where iteration order must
/// match the original binding order. This is critical for oclosure
/// compatibility: `oclosure--copy` reads the closure's env via `aref` and
/// pairs variables positionally with new arg values. A `HashMap` loses
/// insertion order and causes wrong variable-to-value bindings.
#[derive(Debug, Clone)]
pub(crate) struct OrderedSymMap {
    entries: Vec<(SymId, Value)>,
}

impl PartialEq for OrderedSymMap {
    fn eq(&self, other: &Self) -> bool {
        if self.entries.len() != other.entries.len() {
            return false;
        }
        self.entries
            .iter()
            .zip(other.entries.iter())
            .all(|((k1, v1), (k2, v2))| k1 == k2 && eq_value(v1, v2))
    }
}

impl Default for OrderedSymMap {
    fn default() -> Self {
        Self::new()
    }
}

impl OrderedSymMap {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Reconstruct from a vec of entries (for pdump load).
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(crate) fn from_entries(entries: Vec<(SymId, Value)>) -> Self {
        Self { entries }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RuntimeBindingValue {
    Bound(Value),
    Void,
}

impl RuntimeBindingValue {
    pub fn as_value(self) -> Option<Value> {
        match self {
            Self::Bound(value) => Some(value),
            Self::Void => None,
        }
    }

    pub(crate) fn as_ref(&self) -> Option<&Value> {
        match self {
            Self::Bound(value) => Some(value),
            Self::Void => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct OrderedRuntimeBindingMap {
    entries: Vec<(SymId, RuntimeBindingValue)>,
}

impl PartialEq for OrderedRuntimeBindingMap {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

impl Default for OrderedRuntimeBindingMap {
    fn default() -> Self {
        Self::new()
    }
}

impl OrderedRuntimeBindingMap {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            entries: Vec::with_capacity(cap),
        }
    }

    pub fn get(&self, key: &SymId) -> Option<&Value> {
        self.get_binding(key).and_then(RuntimeBindingValue::as_ref)
    }

    pub(crate) fn get_binding(&self, key: &SymId) -> Option<&RuntimeBindingValue> {
        self.entries
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    pub fn insert(&mut self, key: SymId, value: Value) {
        self.insert_binding(key, RuntimeBindingValue::Bound(value));
    }

    pub(crate) fn insert_binding(&mut self, key: SymId, value: RuntimeBindingValue) {
        if let Some(entry) = self.entries.iter_mut().rev().find(|(k, _)| *k == key) {
            entry.1 = value;
        } else {
            self.entries.push((key, value));
        }
    }

    pub fn contains_key(&self, key: &SymId) -> bool {
        self.entries.iter().any(|(k, _)| k == key)
    }

    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.entries.iter().filter_map(|(_, v)| v.as_ref())
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut Value> {
        self.entries.iter_mut().filter_map(|(_, v)| match v {
            RuntimeBindingValue::Bound(value) => Some(value),
            RuntimeBindingValue::Void => None,
        })
    }

    pub fn iter(&self) -> impl Iterator<Item = (&SymId, &RuntimeBindingValue)> {
        self.entries.iter().map(|(k, v)| (k, v))
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(crate) fn from_entries(entries: Vec<(SymId, RuntimeBindingValue)>) -> Self {
        Self { entries }
    }
}

// ---------------------------------------------------------------------------
// Allocation statistics counters
// ---------------------------------------------------------------------------

struct LocalAllocationCounts {
    allocated: Cell<[u64; MEMORY_USE_COUNT_LEN]>,
    interval_retirements: Cell<u64>,
}

impl LocalAllocationCounts {
    const fn new() -> Self {
        Self {
            allocated: Cell::new([0; MEMORY_USE_COUNT_LEN]),
            interval_retirements: Cell::new(0),
        }
    }

    fn flush_interval_retirements(&self) {
        text_props::publish_interval_retirements(self.interval_retirements.replace(0));
    }
}

impl Drop for LocalAllocationCounts {
    fn drop(&mut self) {
        self.flush_interval_retirements();
    }
}

thread_local! {
    static THREAD_LOCAL_ALLOCATION_COUNTS: LocalAllocationCounts =
        const { LocalAllocationCounts::new() };

    #[cfg(any(test, feature = "test-support"))]
    static BYTECODE_DATA_ACCESS_COUNT: Cell<usize> = const { Cell::new(0) };

    #[cfg(test)]
    static LATE_ALLOCATION_DROP: std::cell::RefCell<Option<allocation_counts_tests::LateAllocationDrop>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub(crate) fn reset_bytecode_data_access_count() {
    BYTECODE_DATA_ACCESS_COUNT.with(|count| count.set(0));
}

/// See [`TaggedValue::bytecode_interactive_probe`].
#[doc(hidden)]
pub struct BytecodeInteractiveProbe {
    pub(crate) slot_count: usize,
    pub(crate) interactive: Option<Value>,
    pub(crate) doc_form: Option<Value>,
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn bytecode_data_access_count() -> usize {
    BYTECODE_DATA_ACCESS_COUNT.with(Cell::get)
}

/// Count one byte-code data projection in test builds. The projections
/// themselves live in `bytecode::value_api`; the counter stays with the
/// module's test accessors so tests that reset/read it keep one home.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn note_bytecode_data_access() {
    BYTECODE_DATA_ACCESS_COUNT.with(|count| count.set(count.get() + 1));
}

/// Charge one allocation-counter slot. Thread-local by design: the counters
/// are drained on the thread that allocated. The symbol registry and the
/// interval tree allocate outside the tagged heap, so they call this directly.
#[inline(always)]
pub(crate) fn add_wrapping(counter: MemoryUseCountSlot, delta: u64) {
    // Another TLS destructor may still allocate after this telemetry carrier
    // has been destroyed. The allocation remains valid; its dying thread no
    // longer has a local counter in which to record the charge.
    let _ = THREAD_LOCAL_ALLOCATION_COUNTS.try_with(|counts| {
        let mut values = counts.allocated.get();
        let slot = counter.index();
        values[slot] = values[slot].wrapping_add(delta);
        counts.allocated.set(values);
    });
}

/// This mutator's allocation counts that have not been drained into its
/// `MutatorGcState` yet, for a heap-side reader that already holds the heap
/// and cannot take [`Value::memory_use_counts_snapshot`]'s `with_tagged_heap`.
#[inline]
pub(crate) fn thread_local_allocation_counts() -> [u64; MEMORY_USE_COUNT_LEN] {
    THREAD_LOCAL_ALLOCATION_COUNTS
        .try_with(|counts| counts.allocated.get())
        .unwrap_or([0; MEMORY_USE_COUNT_LEN])
}

#[cfg(test)]
pub(crate) fn pending_interval_retirements_for_test() -> u64 {
    THREAD_LOCAL_ALLOCATION_COUNTS
        .try_with(|counts| counts.interval_retirements.get())
        .unwrap_or(0)
}

#[inline]
pub(crate) fn retire_intervals(count: u64) {
    let result = THREAD_LOCAL_ALLOCATION_COUNTS.try_with(|counts| {
        let retired = &counts.interval_retirements;
        retired.set(retired.get().wrapping_add(count));
    });
    if result.is_err() {
        // A different thread-local can drop interval trees at OS thread exit.
        text_props::publish_interval_retirements(count);
    }
}

pub(crate) fn flush_interval_retirements() {
    let _ =
        THREAD_LOCAL_ALLOCATION_COUNTS.try_with(LocalAllocationCounts::flush_interval_retirements);
}

fn as_neovm_int(value: u64) -> i64 {
    value as i64
}

/// A borrow was taken of a string object the collector has already reclaimed.
///
/// The check that reaches here is the string-side twin of `deadp`
/// (`src/alloc.c:425-429`) reading back `dead_object ()`: GNU nulls
/// `s->u.s.data` in `sweep_strings` "so that we know it's free"
/// (`src/alloc.c:1878-1882`), and `LispString::drop` now does the same. Its
/// job is DIVERGENCES.md 161 §6's: make the crime legible at the scene rather
/// than thirty frames downstream in the printer or the symbol resolver.
///
/// Deliberately loud. A defensive `None` here would trade a crash for a quiet
/// wrong answer over memory that is still corrupt.
#[cold]
#[inline(never)]
fn reclaimed_string_borrowed(ptr: *const crate::tagged::header::StringObj) -> ! {
    panic!(
        "use-after-free: borrowed a string object the collector has reclaimed \
         (StringObj at {ptr:?} has a null data pointer, GNU sweep_strings' \
         free marker). A `&LispString` outlived its object — see \
         `Value::as_lisp_string` and DIVERGENCES.md 163."
    )
}

// ---------------------------------------------------------------------------
// String text properties
// ---------------------------------------------------------------------------

fn string_text_props(value: Value) -> Option<&'static TextPropertyTable> {
    let ptr = value.as_string_ptr()?;
    // SAFETY: callers keep their live string rooted on its mutator while the
    // interval borrow is used, with no callback or collection that can free
    // the table. The read view returns its actual table borrow, or None for
    // an interval-free string; it never manufactures an empty table borrow.
    unsafe { (*ptr).data.intervals().as_table() }
}

/// String text properties now live on the string object itself.
///
/// Heap resets automatically discard them with the owning string, so there is
/// no side table to clear anymore.
pub fn reset_string_text_properties() {}

pub fn set_string_text_properties_table_for_value(value: Value, table: TextPropertyTable) {
    if table.is_empty() {
        // Normalize "no properties" to a NULL interval pointer instead of
        // Some(empty-table): every string property write-back funnels through
        // here (`save_string_props_for_value`), so a removal that empties the
        // table (remove-text-properties, set-text-properties nil over a
        // subrange, ...) nulls the field like GNU's interval-free state. This
        // keeps such strings eligible for the concurrent GC's interval-free
        // claim instead of deferring them to the STW drain forever; readers
        // already treat an empty table and no table identically
        // (`get_string_text_properties_table_for_value` returns None for both).
        clear_string_text_properties_for_value(value);
        return;
    }
    let len = value
        .as_lisp_string()
        .map(|string| string.schars())
        .unwrap_or(0);
    // Skip only an `eq` plist spine with the same boundaries. `equal` values
    // still replace the conses `text-properties-at` returns. A string with no
    // table must not pay for that comparison.
    if let Some(existing) = string_text_props(value)
        && existing.same_eq_plist_boundaries(&table, len)
    {
        return;
    }
    if mutate::with_string_text_props_mut(value, |props| {
        *props = table;
    })
    .is_some()
    {
        mutate::LispCollectionRevision::changed(value);
    }
}

/// Mutate a string's interval tree IN PLACE.
///
/// The read-modify-write shape -- `get_string_text_properties_table_for_value`
/// (which ends in `table.clone()`), mutate the copy, then
/// `save_string_props_for_value` it back -- duplicates the WHOLE tree on every
/// write, so building a propertized string one run at a time is O(runs^2).
/// GNU mutates the string's interval tree directly (`add_text_properties_1`,
/// src/textprop.c); it has no copy to make.
///
/// The empty-table normalisation of `set_string_text_properties_table_for_value`
/// is preserved: a mutation that empties the tree nulls the interval pointer,
/// so the string stays eligible for the concurrent GC's interval-free claim
/// instead of holding a `Some(empty)` forever.
pub fn mutate_string_text_properties<R>(
    value: Value,
    f: impl FnOnce(&mut TextPropertyTable) -> R,
) -> Option<R> {
    let (had, result) = mutate::with_string_text_props_mut_with_had(value, f)?;
    let props = string_text_props(value);
    let empty = props.is_some_and(TextPropertyTable::is_empty);
    let changed = props.is_some_and(TextPropertyTable::journal_mark_changed);
    if empty {
        if had || changed {
            // One journal: `clear_string_intervals` records the drop. The
            // closure itself no longer journals.
            clear_string_text_properties_for_value(value);
        } else {
            mutate::drop_unmodified_string_intervals(value);
        }
    } else if changed {
        mutate::LispCollectionRevision::changed(value);
    }
    Some(result)
}

pub fn clear_string_text_properties_for_value(value: Value) {
    let _ = mutate::clear_string_intervals(value);
}

pub fn string_has_text_property_interval_tree(value: Value) -> bool {
    let Some(ptr) = value.as_string_ptr() else {
        return false;
    };
    unsafe { (*ptr).data.has_intervals() }
}

pub fn set_string_text_properties_for_value(value: Value, runs: Vec<StringTextPropertyRun>) {
    if let Some(table) = bulk_string_text_property_table(&runs) {
        set_string_text_properties_table_for_value(value, table);
        return;
    }

    let mut intervals = Vec::with_capacity(runs.len());
    for run in runs {
        if let Some(items) = list_to_vec(&run.plist) {
            let mut properties = HashMap::new();
            let mut key_order = Vec::new();
            for chunk in items.chunks(2) {
                if chunk.len() == 2 {
                    if !key_order.iter().any(|seen| eq_value(seen, &chunk[0])) {
                        key_order.push(chunk[0]);
                    }
                    properties.insert(chunk[0], chunk[1]);
                }
            }
            if !properties.is_empty() {
                intervals.push(PropertyInterval {
                    start: run.start,
                    end: run.end,
                    properties,
                    key_order,
                });
            }
        }
    }
    let table = TextPropertyTable::from_dump(intervals);
    set_string_text_properties_table_for_value(value, table);
}

fn bulk_string_text_property_table(runs: &[StringTextPropertyRun]) -> Option<TextPropertyTable> {
    let mut plist_runs = Vec::with_capacity(runs.len());
    for run in runs {
        if run.start >= run.end {
            continue;
        }
        let mut plist = Vec::new();
        if let Some(items) = list_to_vec(&run.plist) {
            for chunk in items.chunks(2) {
                if let [key, value] = chunk {
                    string_text_prop_plist_put(&mut plist, *key, *value);
                }
            }
        }
        plist_runs.push(TextPropertyPlistRun::new(
            CharRange::new(CharPos0::new(run.start), CharPos0::new(run.end)),
            plist,
        ));
    }

    if plist_runs.is_empty() {
        return Some(TextPropertyTable::new());
    }

    let mut sorted_bounds: Vec<CharRange> = plist_runs.iter().map(|run| run.range()).collect();
    sorted_bounds.sort_unstable_by_key(|range| (range.start(), range.end()));
    if sorted_bounds
        .windows(2)
        .any(|window| window[1].start() < window[0].end())
    {
        return None;
    }

    Some(TextPropertyTable::from_plist_runs(plist_runs))
}

fn string_text_prop_plist_put(plist: &mut Vec<(Value, Value)>, key: Value, value: Value) {
    for (name, existing) in plist.iter_mut() {
        if eq_value(name, &key) {
            *existing = value;
            return;
        }
    }
    // Preserve source order. The reader applies the whole property list at
    // once with `Fset_text_properties` semantics (GNU lread.c
    // `string_props_from_rev_list`), which keeps the plist in the written
    // order. Appending (not prepending) makes `text-properties-at` on a read
    // `#("..." S E (k1 v1 k2 v2 ...))` return `(k1 v1 k2 v2 ...)` like GNU.
    plist.push((key, value));
}

pub fn get_string_text_properties_for_value(value: Value) -> Option<Vec<StringTextPropertyRun>> {
    let table = string_text_props(value)?;
    if table.is_empty() {
        return None;
    }
    let mut runs = Vec::new();
    for interval in table.intervals_snapshot() {
        if interval.properties.is_empty() {
            continue;
        }
        let mut plist_items = Vec::new();
        for (key, val) in interval.ordered_properties() {
            plist_items.push(key);
            plist_items.push(*val);
        }
        runs.push(StringTextPropertyRun {
            start: interval.start,
            end: interval.end,
            plist: Value::list(plist_items),
        });
    }
    if runs.is_empty() { None } else { Some(runs) }
}

pub fn string_has_text_properties_for_value(value: Value) -> bool {
    string_text_props(value).is_some_and(|table| !table.is_empty())
}

pub fn get_string_text_properties_table_for_value(value: Value) -> Option<TextPropertyTable> {
    let table = string_text_props(value)?;
    if table.is_empty() {
        None
    } else {
        Some(table.clone())
    }
}

/// [`get_string_text_properties_table_for_value`] without the clone, for a
/// read-only primitive (`get-text-property', `text-properties-at', the
/// property-change walks on a string).  Cloning copied the whole interval
/// tree on every call, so walking a propertized string was quadratic.  The
/// caller holds the string (its argument) and runs no Lisp while it reads,
/// so the table can neither be freed nor mutated under the borrow.
pub fn borrow_string_text_properties_table_for_value(
    value: Value,
) -> Option<&'static TextPropertyTable> {
    string_text_props_nonempty(value)
}

/// Borrow a string's live interval table for a read-only comparison, with the
/// same empty→None normalization as `get_string_text_properties_table_for_value`
/// but WITHOUT cloning the tree.  `equal-including-properties` only reads the
/// tables (no allocation / no GC in the walk), so the borrow stays valid for the
/// comparison; the clone was pure waste on every propertied-string compare.
fn string_text_props_nonempty(value: Value) -> Option<&'static TextPropertyTable> {
    let table = string_text_props(value)?;
    if table.is_empty() { None } else { Some(table) }
}

/// `equal-including-properties` string-interval comparison.  Two propertyless
/// strings are trivially property-equal, so skip the interval walk entirely in
/// that (dominant) case; otherwise compare the borrowed tables the way GNU's
/// `compare_string_intervals` does.  Semantically identical to calling
/// `TextPropertyTable::equal_including_property_values` with both tables — the
/// both-`None` walk already returns `true` — just cheaper and allocation-free.
fn string_intervals_equal_including_values(left: Value, right: Value, len: usize) -> bool {
    let left_props = string_text_props_nonempty(left);
    let right_props = string_text_props_nonempty(right);
    if left_props.is_none() && right_props.is_none() {
        return true;
    }
    TextPropertyTable::equal_including_property_values(left_props, right_props, len)
}

pub fn get_string_text_properties_interval_table_for_value(
    value: Value,
) -> Option<TextPropertyTable> {
    if !string_has_text_property_interval_tree(value) {
        return None;
    }
    Some(string_text_props(value)?.clone())
}

/// A string text property run used by printed propertized-string literals.
/// Bounds are 0-based character indices, as in GNU string intervals.
#[derive(Clone, Debug, PartialEq)]
pub struct StringTextPropertyRun {
    pub start: usize,
    pub end: usize,
    pub plist: Value,
}

// ---------------------------------------------------------------------------
// LambdaData, LambdaParams
// ---------------------------------------------------------------------------

/// Shared representation for lambda and macro bodies.
#[derive(Clone, Debug)]
pub struct LambdaData {
    pub params: LambdaParams,
    /// Body forms as a list of Values (Lisp forms to evaluate).
    pub body: Vec<Value>,
    /// For lexical closures: captured environment as a cons alist
    /// mirroring GNU Emacs's `Vinternal_interpreter_environment`.
    pub env: Option<Value>,
    pub docstring: Option<LispString>,
    /// Slot 4 in the closure vector: the `:documentation` form result.
    pub doc_form: Option<Value>,
    /// Slot 5 in GNU Emacs's closure vector: the interactive specification.
    pub interactive: Option<Value>,
}

/// Describes a lambda parameter list including &optional and &rest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LambdaParams {
    pub required: Vec<SymId>,
    pub optional: Vec<SymId>,
    pub rest: Option<SymId>,
}

impl LambdaParams {
    pub fn simple(names: Vec<SymId>) -> Self {
        Self {
            required: names,
            optional: Vec::new(),
            rest: None,
        }
    }

    pub fn min_arity(&self) -> usize {
        self.required.len()
    }

    pub fn max_arity(&self) -> Option<usize> {
        if self.rest.is_some() {
            None
        } else {
            Some(self.required.len() + self.optional.len())
        }
    }
}

use crate::tagged::header::{
    CLOSURE_ARGLIST, CLOSURE_CODE, CLOSURE_CONSTANTS, CLOSURE_DOC_STRING, CLOSURE_INTERACTIVE,
};

/// The symbol identity of a Lisp value, treating an unbound symbol-with-position
/// wrapper as absent (GNU's `SYMBOLP` plus the unbound check the obarray paths
/// share). Lives here so the bottom layer's own users -- error-condition
/// matching included -- need no obarray builtins for it.
#[doc(hidden)]
pub fn symbol_id(value: &Value, mode: crate::tagged::SymbolMode) -> Option<SymId> {
    value.as_symbol_id(mode).filter(|_| !value.is_unbound())
}

/// Parse a Lisp arglist Value into LambdaParams.
pub fn parse_lambda_params_from_value(arglist: &Value) -> Result<LambdaParams, Flow> {
    use crate::intern::intern;
    let items = list_to_vec(arglist).unwrap_or_default();
    let mut required = Vec::new();
    let mut optional = Vec::new();
    let mut rest = None;
    let mut mode = 0; // 0=required, 1=optional, 2=rest
    for item in &items {
        let item = if item.is_symbol_with_pos() {
            item.as_symbol_with_pos_sym().unwrap()
        } else {
            *item
        };
        if let Some(name) = item.as_bare_symbol_name() {
            match name {
                "&optional" => {
                    mode = 1;
                    continue;
                }
                "&rest" => {
                    mode = 2;
                    continue;
                }
                _ => {}
            }
        }
        let sym_id = item.as_bare_symbol_id().unwrap_or_else(|| intern("_"));
        match mode {
            0 => required.push(sym_id),
            1 => optional.push(sym_id),
            2 => {
                rest = Some(sym_id);
                break;
            }
            _ => {}
        }
    }
    Ok(LambdaParams {
        required,
        optional,
        rest,
    })
}

/// Convert LambdaParams to a Lisp list (a b &optional c &rest d).
pub fn lambda_params_to_value(params: &LambdaParams) -> Value {
    let mut elements = Vec::new();
    for p in &params.required {
        elements.push(Value::from_sym_id(*p));
    }
    if !params.optional.is_empty() {
        elements.push(Value::symbol("&optional"));
        for p in &params.optional {
            elements.push(Value::from_sym_id(*p));
        }
    }
    if let Some(ref rest) = params.rest {
        elements.push(Value::symbol("&rest"));
        elements.push(Value::from_sym_id(*rest));
    }
    Value::list(elements)
}

impl LambdaData {
    /// Convert LambdaData to a GNU-compatible closure slot vector.
    ///
    /// Layout: [arglist, body, env, depth, docstring, interactive]
    /// All slots are GC-managed Values.
    pub(crate) fn to_closure_slots(&self) -> Vec<Value> {
        // Slot 0: arglist as Lisp list
        let arglist = lambda_params_to_value(&self.params);

        // Slot 1: body as Lisp list of forms
        let body = Value::list(self.body.clone());

        // Slot 2: lexical environment (or nil for dynamic)
        let env = match self.env {
            Some(env_val) if env_val.is_nil() => Value::list(vec![Value::T]),
            Some(env_val) => env_val,
            None => Value::NIL,
        };

        // Slot 4: docstring
        let doc = self
            .doc_form
            .or_else(|| {
                self.docstring
                    .as_ref()
                    .map(|d| Value::heap_string(d.clone()))
            })
            .unwrap_or(Value::NIL);

        let mut slots = vec![arglist, body, env];
        if self.interactive.is_some() || !doc.is_nil() {
            // Slot 3: stack depth (nil for interpreted)
            slots.push(Value::NIL);
            slots.push(doc);
            if let Some(interactive) = self.interactive {
                // Slot 5: interactive spec.  Presence is significant even
                // when the value is nil.
                slots.push(interactive);
            }
        }
        slots
    }
}

// ---------------------------------------------------------------------------
// LispHashTable, HashKey
// ---------------------------------------------------------------------------

/// Hash table with configurable test function.
///
/// The user-test nesting count and the sealed authority word are metadata
/// on [`crate::tagged::header::HashTableObj`], beside this payload. Replacing
/// a `LispHashTable` inside an edit must not clear either one. `Clone`
/// copies contents only; a new object starts its own word and depth at zero.
///
/// Cold metadata (`test_name`, `user_cmp_function`, `user_hash_function`,
/// user-hash memo maps, and parked pdump entries) lives in
/// `HashTableStorage::extra: Option<Box<HashTableExtra>>` so ordinary
/// `:test 'eq`/`'eql`/`'equal` tables stay compact (120B payload, 152B object).
/// Obsolete `rehash-size` / `rehash-threshold` are not stored, matching GNU
/// Emacs 31.1 `struct Lisp_Hash_Table` (`src/lisp.h:2562-2635`).
#[derive(Clone, Debug)]
pub struct LispHashTable {
    pub data: HashTableStorage,
    pub size: i64,
    pub test: HashTableTest,
    pub weakness: Option<HashTableWeakness>,
}

/// Nominal value returned by GNU Emacs 31.1 `Fhash_table_rehash_size`
/// (`src/fns.c:5826`).
pub const GNU_HASH_TABLE_REHASH_SIZE: f64 = 1.5;

/// Nominal value returned by GNU Emacs 31.1 `Fhash_table_rehash_threshold`
/// (`src/fns.c:5838`).
pub const GNU_HASH_TABLE_REHASH_THRESHOLD: f64 = 0.8125;

#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct HashTableEntry {
    pub key: Value,
    pub value: Value,
}

/// Non-zero 1-based slot index for the intrusive vacant-slot freelist.
///
/// Using `NonZeroU32` gives `Option<FreeSlotNode>` a 4-byte niche layout so
/// `HashTableStorage` stores the freelist head inline in 4 bytes (zero heap
/// allocation on `remhash`), and vacant slots store the next link in their
/// unused `HashTableSlot::value` word as an immediate Lisp fixnum (or `nil`
/// for end-of-list), keeping both slot words safe for GC/concurrent scans.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub(crate) struct FreeSlotNode(std::num::NonZeroU32);

impl FreeSlotNode {
    #[inline(always)]
    pub(crate) fn from_slot(slot: HashSlot) -> Self {
        let index = u32::try_from(slot.index())
            .expect("hash table slot index exceeds u32 intrusive freelist capacity");
        let non_zero = index
            .checked_add(1)
            .and_then(std::num::NonZeroU32::new)
            .expect("hash table slot index exceeds u32::MAX - 1");
        Self(non_zero)
    }

    #[inline(always)]
    pub(crate) const fn slot(self) -> HashSlot {
        HashSlot((self.0.get() - 1) as usize)
    }

    #[inline(always)]
    pub(crate) const fn raw_index(self) -> u32 {
        self.0.get() - 1
    }
}

/// Compact 16-byte hash-table slot (matching GNU's `key_and_value` pair).
///
/// Vacant slots store `key = Value::HASH_UNUSED` (matching GNU
/// `HASH_UNUSED_ENTRY_KEY = INVALID_LISP_VALUE`, `src/lisp.h:2651-2654`) and
/// link the intrusive freelist through `value` as either `Value::NIL`
/// (end-of-list) or `Value::fixnum(next_slot_index)`. Because `TaggedValue` is
/// an 8-byte `usize` with no Rust niche, `Option<HashTableEntry>` was 24 bytes
/// per slot; using the crate-private non-Lisp `HASH_UNUSED` sentinel keeps
/// every slot 16 bytes with zero padding, admits every valid Lisp value
/// (including `Value::UNBOUND`) as a key, and keeps both words initialized
/// non-heap immediates for concurrent GC snapshot scans.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct HashTableSlot {
    entry: HashTableEntry,
}

const _: () = {
    assert!(size_of::<FreeSlotNode>() == 4);
    assert!(size_of::<Option<FreeSlotNode>>() == 4);
    assert!(size_of::<HashTableEntry>() == 16);
    assert!(size_of::<HashTableSlot>() == 16);
};

impl HashTableSlot {
    pub const VACANT: Self = Self {
        entry: HashTableEntry {
            key: Value::HASH_UNUSED,
            value: Value::NIL,
        },
    };

    /// Build a vacant slot linked to `next` on the intrusive freelist.
    #[inline(always)]
    pub(crate) fn vacant_linked(next: Option<FreeSlotNode>) -> Self {
        let value = match next {
            None => Value::NIL,
            Some(node) => Value::fixnum(i64::from(node.raw_index())),
        };
        Self {
            entry: HashTableEntry {
                key: Value::HASH_UNUSED,
                value,
            },
        }
    }

    /// Read the next freelist node stored inside a vacant slot.
    #[inline(always)]
    pub(crate) fn vacant_next(self) -> Option<FreeSlotNode> {
        debug_assert!(self.is_vacant());
        if self.entry.value.is_nil() {
            None
        } else {
            let index = self
                .entry
                .value
                .as_fixnum()
                .and_then(|n| usize::try_from(n).ok())
                .expect("vacant hash-table slot freelist link must be nil or non-negative fixnum");
            Some(FreeSlotNode::from_slot(HashSlot(index)))
        }
    }

    #[inline(always)]
    pub fn occupied(key: Value, value: Value) -> Self {
        debug_assert!(
            !key.is_hash_unused(),
            "HashTableSlot reserves crate-private Value::HASH_UNUSED as vacant sentinel"
        );
        Self {
            entry: HashTableEntry { key, value },
        }
    }

    #[inline(always)]
    pub fn is_occupied(&self) -> bool {
        !self.entry.key.is_hash_unused()
    }

    #[inline(always)]
    pub fn is_vacant(&self) -> bool {
        self.entry.key.is_hash_unused()
    }

    #[inline(always)]
    pub fn as_entry(&self) -> Option<&HashTableEntry> {
        self.is_occupied().then_some(&self.entry)
    }

    #[inline(always)]
    pub fn as_entry_mut(&mut self) -> Option<&mut HashTableEntry> {
        self.is_occupied().then_some(&mut self.entry)
    }

    #[inline(always)]
    pub fn take(&mut self) -> Option<HashTableEntry> {
        if self.is_occupied() {
            Some(std::mem::replace(&mut self.entry, Self::VACANT.entry))
        } else {
            None
        }
    }

    /// Remove an occupied entry and link the vacated slot onto the intrusive
    /// freelist ahead of `next`.
    #[inline(always)]
    pub(crate) fn take_into_freelist(
        &mut self,
        next: Option<FreeSlotNode>,
    ) -> Option<HashTableEntry> {
        if self.is_occupied() {
            Some(std::mem::replace(
                &mut self.entry,
                Self::vacant_linked(next).entry,
            ))
        } else {
            None
        }
    }
}

/// Cold metadata allocated lazily only for hash tables that carry a custom
/// test name, `define-hash-table-test` callbacks/memo maps, or parked pdump
/// entries awaiting hydration.
#[derive(Clone, Debug, Default)]
pub(crate) struct HashTableExtra {
    test_name: Option<SymId>,
    user_cmp_function: Option<Value>,
    user_hash_function: Option<Value>,
    /// What the table's user-defined hash function last answered for each
    /// stored slot.
    ///
    /// A table made by `define-hash-table-test` files entries in `index` by
    /// identity (`eq_value_hash`) and resolves lookups through `user_buckets`
    /// plus the user's equality predicate. Keying both memo maps by
    /// [`HashSlot`] avoids cloning or hashing any materialized `HashKey`.
    user_hashes: rustc_hash::FxHashMap<HashSlot, i64>,
    /// The reverse of `user_hashes`: which live slots carry a given user hash.
    ///
    /// INVARIANT: a slot appears here under `h` exactly when `user_hashes` maps
    /// it to `h`, and neither map holds a vacant slot. Every removal path drops
    /// the memo before linking the slot onto the intrusive freelist.
    user_buckets: rustc_hash::FxHashMap<i64, smallvec::SmallVec<[HashSlot; 1]>>,
    /// Dump entries not yet hydrated into `index`/`slots` (GNU pdumper's
    /// hash_rehash_needed, lazily). Each entry is `(key, value)`.
    pending: Option<PendingHashEntries>,
}

impl HashTableExtra {
    #[inline]
    fn has_runtime_metadata(&self) -> bool {
        self.test_name.is_some()
            || self.user_cmp_function.is_some()
            || self.user_hash_function.is_some()
            || !self.user_hashes.is_empty()
            || !self.user_buckets.is_empty()
    }

    #[inline]
    fn is_empty(&self) -> bool {
        !self.has_runtime_metadata() && self.pending.is_none()
    }
}

/// Stack-only description of materialized backing, excluding parked entries.
/// Byte conversion stays in one place and is unnecessary for unchanged edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HashTableStorageCapacities {
    index: usize,
    slots: usize,
    /// True when `HashTableStorage::extra` carries runtime metadata (custom
    /// test name, user callbacks, or user-hash memos). Pending-only pdump
    /// tables remain unmaterialized (`has_extra == false`).
    has_extra: bool,
}

impl HashTableStorageCapacities {
    pub(crate) fn materialized_bytes(self) -> usize {
        self.index
            .saturating_mul(size_of::<hash_index::IndexEntry>())
            .saturating_add(self.slots.saturating_mul(size_of::<HashTableSlot>()))
            .saturating_add(if self.has_extra {
                size_of::<HashTableExtra>()
            } else {
                0
            })
    }
}

/// Compact backing store for a Lisp hash table.
///
/// The hash index files each entry under the hash computed when it was made
/// (GNU `h->hash[i]`), beside the key as then materialized and a stable slot
/// number; slot order provides GNU-compatible iteration while storing only
/// the original Lisp key and value. See [`hash_index`] for how an `equal`
/// table finds a key.
///
/// The sealed authority word is not stored here. It lives on the hash-table
/// object, so cloning or replacing this storage cannot clear a live writer.
#[derive(Debug, Default)]
pub struct HashTableStorage {
    index: HashIndex,
    slots: Vec<HashTableSlot>,
    /// How many times the table object has been through
    /// `with_hash_table_mut`, the choke point every mutation of a published
    /// table takes: equal epochs of ONE table object mean equal contents.
    /// JIT code that answers a jump table inline guards on it
    /// ([`switch_plan::SWITCH_EPOCH_OFFSET`]).
    pub(crate) switch_epoch: u64,
    /// The compiled plan `switch` dispatches through when this table is a
    /// jump table (`switch_plan.rs`). Built on the table's second dispatch;
    /// dropped by every mutation.
    pub(crate) switch_plan: switch_plan::SwitchPlanCache,
    /// Cold metadata (custom test name, user-defined hash/cmp callbacks and
    /// memo maps, parked pdump entries). `None` for ordinary runtime tables.
    extra: Option<Box<HashTableExtra>>,
    /// Intrusive freelist head for vacant entries inside `slots` (GNU
    /// `h->next_free`). Stored inline in 4 bytes with zero heap allocation on
    /// removal; vacant slots link via `HashTableSlot::value`.
    free_head: Option<FreeSlotNode>,
}

impl Clone for HashTableStorage {
    fn clone(&self) -> Self {
        Self {
            index: self.index.clone(),
            slots: self.slots.clone(),
            switch_epoch: self.switch_epoch,
            switch_plan: self.switch_plan.clone(),
            extra: self.extra.clone(),
            free_head: self.free_head,
        }
    }
}

/// Dump entries parked in `HashTableStorage::pending`: each pair is
/// `(key, value)`.
type PendingHashEntries = Vec<(Value, Value)>;

/// Where `puthash` puts a key: the slot of the entry it already has, or --
/// when it has none -- the hash a new entry for it is filed under, so the
/// insertion does not hash the key a second time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HashProbe {
    Found(HashSlot),
    Absent(IndexHash),
}

pub struct HashTableIter<'a> {
    index: hashbrown::hash_table::Iter<'a, hash_index::IndexEntry>,
    slots: &'a [HashTableSlot],
}

impl<'a> Iterator for HashTableIter<'a> {
    type Item = (&'a Value, &'a Value);

    fn next(&mut self) -> Option<Self::Item> {
        for entry in self.index.by_ref() {
            if let Some(slot) = self
                .slots
                .get(entry.slot.index())
                .and_then(HashTableSlot::as_entry)
            {
                return Some((&slot.key, &slot.value));
            }
        }
        None
    }
}

impl<'a> IntoIterator for &'a HashTableStorage {
    type Item = (&'a Value, &'a Value);
    type IntoIter = HashTableIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

fn vec_storage_bytes<T>(values: &Vec<T>) -> usize {
    values.capacity().saturating_mul(size_of::<T>())
}

/// Next occupied entry discovered at or after a given slot index during
/// `maphash` slot-order iteration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaphashSlotEntry {
    pub next_slot: usize,
    pub key: Value,
    pub value: Value,
}

impl HashTableStorage {
    fn try_with_capacity(
        capacity: crate::alloc::HashTableSize,
    ) -> Result<Self, crate::error::Flow> {
        use crate::alloc::AllocLen;
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(capacity.capacity())
            .map_err(|_| crate::alloc::memory_exhausted())?;
        Ok(Self::with_index_and_slots(
            HashIndex::try_with_capacity(capacity.capacity())?,
            slots,
        ))
    }

    fn with_capacity(capacity: usize) -> Self {
        Self::with_index_and_slots(
            HashIndex::with_capacity(capacity),
            Vec::with_capacity(capacity),
        )
    }

    fn with_index_and_slots(index: HashIndex, slots: Vec<HashTableSlot>) -> Self {
        Self {
            index,
            slots,
            switch_epoch: 0,
            switch_plan: switch_plan::SwitchPlanCache::default(),
            extra: None,
            free_head: None,
        }
    }

    #[inline]
    fn extra_mut(&mut self) -> &mut HashTableExtra {
        self.extra
            .get_or_insert_with(|| Box::new(HashTableExtra::default()))
    }

    #[inline]
    fn prune_empty_extra(&mut self) {
        if self.extra.as_deref().is_some_and(HashTableExtra::is_empty) {
            self.extra = None;
        }
    }

    pub fn len(&self) -> usize {
        self.index.len()
    }

    fn set_pending(&mut self, entries: PendingHashEntries) {
        self.extra_mut().pending = Some(entries);
    }

    fn take_pending(&mut self) -> Option<PendingHashEntries> {
        let pending = self.extra.as_deref_mut()?.pending.take();
        self.prune_empty_extra();
        pending
    }

    /// Parked dump entries awaiting hydration, for the GC enumerations that
    /// reach storage without passing an accessor choke point. Each pair is
    /// `(key, value)`.
    #[inline]
    pub fn pending_entries(&self) -> Option<&[(Value, Value)]> {
        self.extra
            .as_deref()
            .and_then(|extra| extra.pending.as_deref())
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.index.capacity()
    }

    #[inline(always)]
    fn slot_value(&self, slot: HashSlot) -> Option<&Value> {
        self.slots
            .get(slot.index())
            .and_then(HashTableSlot::as_entry)
            .map(|entry| &entry.value)
    }

    /// The value of the entry in `slot`, for a [`HashProbe::Found`] answer.
    #[inline]
    pub fn slot_value_mut(&mut self, slot: HashSlot) -> Option<&mut Value> {
        self.slots
            .get_mut(slot.index())
            .and_then(HashTableSlot::as_entry_mut)
            .map(|entry| &mut entry.value)
    }

    #[inline]
    pub fn slot_entry(&self, slot: HashSlot) -> Option<&HashTableEntry> {
        self.slots
            .get(slot.index())
            .and_then(HashTableSlot::as_entry)
    }

    #[inline]
    pub fn slot_entry_mut(&mut self, slot: HashSlot) -> Option<&mut HashTableEntry> {
        self.slots
            .get_mut(slot.index())
            .and_then(HashTableSlot::as_entry_mut)
    }

    /// `get` for a Lisp key: GNU `hash_lookup`, probing by the key object's
    /// own hash. An `equal` comparison that signals (GNU "Stack overflow in
    /// equal") counts as a miss here; [`Self::try_lookup`] propagates it.
    pub fn get_by_value(
        &self,
        value: Value,
        test: HashTableTest,
        symbols_with_pos_enabled: bool,
    ) -> Option<&Value> {
        let slot = self.slot_by_value(value, test, symbols_with_pos_enabled)?;
        self.slot_value(slot)
    }

    pub fn contains_value(
        &self,
        value: Value,
        test: HashTableTest,
        symbols_with_pos_enabled: bool,
    ) -> bool {
        self.slot_by_value(value, test, symbols_with_pos_enabled)
            .is_some()
    }

    /// The slot `value`'s entry occupies.
    ///
    /// Kept out of line: the hashed lookup is the cold fallback for a table
    /// with a switch plan, while the plan path must stay lean.  When the
    /// split moved this file to a different crate than the VM, the inliner
    /// pulled this body into `vm_switch_target`, whose 100M-call plan path
    /// then carried a callee-saved frame for a branch it never takes
    /// (elb-pcase VM +1.4%, b288A had kept this out of line).
    #[inline(never)]
    pub(crate) fn slot_by_value(
        &self,
        value: Value,
        test: HashTableTest,
        symbols_with_pos_enabled: bool,
    ) -> Option<HashSlot> {
        match test {
            HashTableTest::Equal => self
                .equal_entry_by_value(value, equal_value_hash(value), symbols_with_pos_enabled)
                .ok()
                .flatten()
                .map(|(_, slot)| slot),
            HashTableTest::Eq | HashTableTest::Eql => self
                .identity_entry_by_value(
                    value,
                    value_hash_for_test(value, test),
                    test,
                    symbols_with_pos_enabled,
                )
                .map(|(_, slot)| slot),
        }
    }

    /// `(hash, slot)` of `value`'s entry in an `eq`/`eql` table, probed in
    /// place against the live key object stored in `slots[entry.slot]`.
    #[inline]
    pub(super) fn identity_entry_by_value(
        &self,
        value: Value,
        hash: IndexHash,
        test: HashTableTest,
        symbols_with_pos_enabled: bool,
    ) -> Option<(IndexHash, HashSlot)> {
        let slots = &self.slots;
        let entry = self.index.find(hash, |entry| {
            let Some(stored) = slots
                .get(entry.slot.index())
                .and_then(HashTableSlot::as_entry)
            else {
                return false;
            };
            entry.hash == hash
                && identity_value_matches(value, stored.key, test, symbols_with_pos_enabled)
        })?;
        Some((entry.hash, entry.slot))
    }

    /// `(hash, slot)` of `value`'s entry in an `equal` table, `value`
    /// hashing to `hash` ([`equal_value_hash`]): GNU `hash_find_with_hash`,
    /// which takes a stored key that is `eq` to `value` at once and compares
    /// the others that hash alike with `equal` against the LIVE key object.
    /// `Err` is the `equal` comparison signalling.
    fn equal_entry_by_value(
        &self,
        value: Value,
        hash: IndexHash,
        symbols_with_pos_enabled: bool,
    ) -> Result<Option<(IndexHash, HashSlot)>, Flow> {
        let slots = &self.slots;
        let mut failure = None;
        let found = self.index.find(hash, |entry| {
            let Some(stored) = slots
                .get(entry.slot.index())
                .and_then(HashTableSlot::as_entry)
            else {
                return false;
            };
            if stored.key.bits() == value.bits() {
                return true;
            }
            if entry.hash != hash || failure.is_some() {
                return false;
            }
            // Two strings -- what most `equal` tables are keyed by -- compare
            // exactly as `equal`'s string arm does, without the general
            // walk's setup.
            if let (Some(wanted), Some(held)) =
                (value.as_lisp_string(), stored.key.as_lisp_string())
            {
                return wanted.schars() == held.schars()
                    && wanted.sbytes() == held.sbytes()
                    && wanted.as_bytes() == held.as_bytes();
            }
            match try_equal_value_swp(&value, &stored.key, 0, symbols_with_pos_enabled) {
                Ok(equal) => equal,
                Err(flow) => {
                    failure = Some(flow);
                    // Short-circuit hashbrown's probe loop immediately once
                    // `equal` signals (matching GNU's non-local signal exit).
                    true
                }
            }
        });
        match failure {
            Some(flow) => Err(flow),
            None => Ok(found.map(|entry| (entry.hash, entry.slot))),
        }
    }

    /// `(hash, slot)` of `value`'s entry under `test`; `Err` is an `equal`
    /// comparison signalling.
    fn try_entry_by_value(
        &self,
        value: Value,
        test: HashTableTest,
        symbols_with_pos_enabled: bool,
    ) -> Result<Option<(IndexHash, HashSlot)>, Flow> {
        match test {
            HashTableTest::Equal => {
                self.equal_entry_by_value(value, equal_value_hash(value), symbols_with_pos_enabled)
            }
            HashTableTest::Eq | HashTableTest::Eql => Ok(self.identity_entry_by_value(
                value,
                value_hash_for_test(value, test),
                test,
                symbols_with_pos_enabled,
            )),
        }
    }

    /// The lookup `gethash` and both `switch` arms make: an `equal` table
    /// goes straight to [`Self::get_by_value`] (checking for the scan there
    /// cost elb-pcase's 100M `equal` lookups 8 instructions each), an
    /// `eq`/`eql` table tries [`Self::small_identity_scan`] first.
    #[inline(always)]
    pub fn lookup(
        &self,
        value: Value,
        test: HashTableTest,
        symbols_with_pos_enabled: bool,
    ) -> Option<&Value> {
        if matches!(test, HashTableTest::Equal) {
            return self.get_by_value(value, test, symbols_with_pos_enabled);
        }
        self.get_by_identity_value(value, test, symbols_with_pos_enabled)
    }

    /// [`Self::lookup`] for `gethash`, which signals what the `equal`
    /// comparison signals, as GNU `Fgethash` does.
    #[inline]
    pub fn try_lookup(
        &self,
        value: Value,
        test: HashTableTest,
        symbols_with_pos_enabled: bool,
    ) -> Result<Option<&Value>, Flow> {
        if matches!(test, HashTableTest::Equal) {
            let found = self.equal_entry_by_value(
                value,
                equal_value_hash(value),
                symbols_with_pos_enabled,
            )?;
            return Ok(found.and_then(|(_, slot)| self.slot_value(slot)));
        }
        Ok(self.get_by_identity_value(value, test, symbols_with_pos_enabled))
    }

    #[inline(never)]
    fn get_by_identity_value(
        &self,
        value: Value,
        test: HashTableTest,
        symbols_with_pos_enabled: bool,
    ) -> Option<&Value> {
        if let Some(found) = self.small_identity_scan(value, symbols_with_pos_enabled) {
            return found;
        }
        self.get_by_value(value, test, symbols_with_pos_enabled)
    }

    /// `get` on a small `eq`/`eql` table by a fixnum or bare-symbol key: a
    /// scan of the slots comparing bits, instead of hashing a probe. For
    /// those keys both tests ARE bit identity, and no other key shape can
    /// equal them, so a miss over every live slot is a real miss — except
    /// with `symbols-with-pos-enabled`, where a positioned key `eq`s its bare
    /// symbol, so that declines. `None` = not applicable; `Some(hit)` is the
    /// answer. Jump tables are this shape: bindat's `pcase` dispatches hash
    /// 6-16 entries, where hashing cost ~110 instructions a lookup.
    #[inline]
    fn small_identity_scan(
        &self,
        value: Value,
        symbols_with_pos_enabled: bool,
    ) -> Option<Option<&Value>> {
        const SCAN_SLOTS: usize = 32;
        if self.slots.len() > SCAN_SLOTS
            || symbols_with_pos_enabled
            || !(value.is_fixnum() || value.is_bare_symbol())
        {
            return None;
        }
        let bits = value.bits();
        Some(
            self.slots
                .iter()
                .filter_map(HashTableSlot::as_entry)
                .find(|entry| entry.key.bits() == bits)
                .map(|entry| &entry.value),
        )
    }

    /// `puthash`'s probe: where `value`'s entry is, or the hash a new entry
    /// for it is filed under ([`Self::insert_absent`]).
    #[inline(always)]
    pub fn try_probe_for_insert(
        &self,
        value: Value,
        test: HashTableTest,
        symbols_with_pos_enabled: bool,
    ) -> Result<HashProbe, Flow> {
        match test {
            HashTableTest::Equal => {
                let hash = equal_value_hash(value);
                Ok(
                    match self.equal_entry_by_value(value, hash, symbols_with_pos_enabled)? {
                        Some((_, slot)) => HashProbe::Found(slot),
                        None => HashProbe::Absent(hash),
                    },
                )
            }
            HashTableTest::Eq | HashTableTest::Eql => {
                let hash = value_hash_for_test(value, test);
                Ok(
                    match self.identity_entry_by_value(value, hash, test, symbols_with_pos_enabled)
                    {
                        Some((_, slot)) => HashProbe::Found(slot),
                        None => HashProbe::Absent(hash),
                    },
                )
            }
        }
    }

    /// File a new entry for a key [`Self::try_probe_for_insert`] found
    /// absent under `hash`. Zero structural key materialization.
    pub fn insert_absent(&mut self, hash: IndexHash, key: Value, value: Value) -> HashSlot {
        let slot = self.alloc_slot(key, value);
        self.index.insert_new(hash, slot);
        slot
    }

    /// `remove` counterpart of [`Self::get_by_value`].
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn remove_by_value(
        &mut self,
        value: Value,
        test: HashTableTest,
        symbols_with_pos_enabled: bool,
    ) -> Option<Value> {
        self.try_remove_by_value(value, test, symbols_with_pos_enabled)
            .ok()
            .flatten()
    }

    /// [`Self::remove_by_value`] for `remhash`, which signals what the
    /// `equal` comparison signals.
    #[inline(always)]
    pub fn try_remove_by_value(
        &mut self,
        value: Value,
        test: HashTableTest,
        symbols_with_pos_enabled: bool,
    ) -> Result<Option<Value>, Flow> {
        let Some((hash, slot)) = self.try_entry_by_value(value, test, symbols_with_pos_enabled)?
        else {
            return Ok(None);
        };
        Ok(self.remove_found(hash, slot))
    }

    /// The key object of `value`'s entry, found as [`Self::get_by_value`]
    /// finds it.
    pub fn key_by_value(
        &self,
        value: Value,
        test: HashTableTest,
        symbols_with_pos_enabled: bool,
    ) -> Option<&Value> {
        let slot = self.slot_by_value(value, test, symbols_with_pos_enabled)?;
        self.slots
            .get(slot.index())
            .and_then(HashTableSlot::as_entry)
            .map(|entry| &entry.key)
    }

    pub fn replace_key_by_value(
        &mut self,
        key_value: Value,
        test: HashTableTest,
        symbols_with_pos_enabled: bool,
    ) {
        let Some(slot) = self.slot_by_value(key_value, test, symbols_with_pos_enabled) else {
            return;
        };
        self.slots[slot.index()]
            .as_entry_mut()
            .expect("hash index points to an empty entry slot")
            .key = key_value;
    }

    fn alloc_slot(&mut self, key: Value, value: Value) -> HashSlot {
        self.alloc_slot_with_growth(key, value, &mut |_| {})
    }

    /// Insert or update `(key, value)` using the table's built-in `test`.
    pub fn insert_by_value(
        &mut self,
        key: Value,
        value: Value,
        test: HashTableTest,
        symbols_with_pos_enabled: bool,
    ) -> Result<Option<Value>, Flow> {
        match self.try_probe_for_insert(key, test, symbols_with_pos_enabled)? {
            HashProbe::Found(slot) => {
                let entry = self.slots[slot.index()]
                    .as_entry_mut()
                    .expect("hash index points to an empty entry slot");
                Ok(Some(std::mem::replace(&mut entry.value, value)))
            }
            HashProbe::Absent(hash) => {
                self.insert_absent(hash, key, value);
                Ok(None)
            }
        }
    }

    /// Insert or update `(key, value)`, also replacing the stored key object on
    /// overwrite (used by internal symbol caches such as frame face tables).
    pub(crate) fn insert_replacing_key_by_value(
        &mut self,
        key: Value,
        value: Value,
        test: HashTableTest,
        symbols_with_pos_enabled: bool,
    ) -> Result<Option<Value>, Flow> {
        match self.try_probe_for_insert(key, test, symbols_with_pos_enabled)? {
            HashProbe::Found(slot) => {
                let entry = self.slots[slot.index()]
                    .as_entry_mut()
                    .expect("hash index points to an empty entry slot");
                entry.key = key;
                Ok(Some(std::mem::replace(&mut entry.value, value)))
            }
            HashProbe::Absent(hash) => {
                self.insert_absent(hash, key, value);
                Ok(None)
            }
        }
    }

    /// Insert a new entry in a user-defined hash table (`define-hash-table-test`),
    /// filing it in `index` by identity (`eq_value_hash`) and returning its
    /// [`HashSlot`]. If an identical (`eq`) key object already occupies a slot,
    /// updates its value in place and returns that slot.
    pub fn insert_user_entry(&mut self, key: Value, value: Value) -> HashSlot {
        let hash = eq_value_hash(key);
        if let Some((_, slot)) = self.identity_entry_by_value(key, hash, HashTableTest::Eq, false) {
            let entry = self.slots[slot.index()]
                .as_entry_mut()
                .expect("hash index points to an empty entry slot");
            entry.value = value;
            return slot;
        }
        self.insert_absent(hash, key, value)
    }

    /// Remove a user-defined hash-table entry at `slot` if it still holds
    /// `expected_key` (by identity). Falls back to identity lookup if the slot
    /// was relocated by a callback.
    pub fn remove_user_slot(&mut self, slot: HashSlot, expected_key: Value) -> Option<Value> {
        let hash = eq_value_hash(expected_key);
        if self
            .slot_entry(slot)
            .is_some_and(|entry| entry.key.bits() == expected_key.bits())
        {
            if self
                .index
                .remove_matching(hash, |entry| entry.slot == slot)
                .is_some()
                || self.index.remove_slot_linear(slot)
            {
                self.forget_user_hash(slot);
                return self.remove_slot(slot);
            }
            return None;
        }
        let (found_hash, found_slot) =
            self.identity_entry_by_value(expected_key, hash, HashTableTest::Eq, false)?;
        self.remove_found(found_hash, found_slot)
    }

    /// Free the entry at `slot` (already unlinked from the index) and hand
    /// its value back; the slot joins the intrusive freelist for LIFO reuse.
    fn remove_slot(&mut self, slot: HashSlot) -> Option<Value> {
        let entry = self.slots[slot.index()]
            .take_into_freelist(self.free_head)
            .expect("hash index points to an empty entry slot");
        self.free_head = Some(FreeSlotNode::from_slot(slot));
        Some(entry.value)
    }

    // Keep the complete clear's field effects visible to the completion
    // guard. The index can recover usable capacity while the Vec retains it.
    #[inline(always)]
    pub fn clear(&mut self) {
        self.switch_plan.invalidate();
        self.index.clear();
        self.slots.clear();
        self.free_head = None;
        if let Some(extra) = self.extra.as_deref_mut()
            && (!extra.user_hashes.is_empty() || !extra.user_buckets.is_empty())
        {
            Self::clear_user_hash_maps(&mut extra.user_hashes, &mut extra.user_buckets);
        }
    }

    /// Custom-test memo maps are disjoint from the paced backing. Keep their
    /// clear out of line from the ordinary clear's fixed-capacity wrapper.
    #[cold]
    #[inline(never)]
    fn clear_user_hash_maps(
        hashes: &mut rustc_hash::FxHashMap<HashSlot, i64>,
        buckets: &mut rustc_hash::FxHashMap<i64, smallvec::SmallVec<[HashSlot; 1]>>,
    ) {
        hashes.clear();
        buckets.clear();
    }

    /// What the user-defined hash function answered for `slot`, if it has been
    /// asked since the entry was stored.
    pub fn user_hash(&self, slot: HashSlot) -> Option<i64> {
        self.extra.as_deref()?.user_hashes.get(&slot).copied()
    }

    /// Remember what the user-defined hash function answered for `slot`.
    pub fn set_user_hash(&mut self, slot: HashSlot, hash: i64) {
        let extra = self.extra_mut();
        if let Some(previous) = extra.user_hashes.insert(slot, hash) {
            if previous == hash {
                return;
            }
            // The user's hash function answered differently for a key it has
            // already been asked about. Move it to the new bucket so it is not
            // stranded in the old one.
            drop_from_user_bucket_in(&mut extra.user_buckets, previous, slot);
        }
        extra.user_buckets.entry(hash).or_default().push(slot);
    }

    /// The live slots whose remembered user hash is `hash`.
    ///
    /// These are candidates, not answers: the caller still runs the user's
    /// equality function over them, exactly as GNU compares `hash ==
    /// HASH_HASH (h, i)` before calling `cmpfn` (fns.c:5095-5099).
    pub fn user_candidates(&self, hash: i64) -> &[HashSlot] {
        self.extra
            .as_deref()
            .and_then(|extra| extra.user_buckets.get(&hash))
            .map_or(&[][..], |slots| slots)
    }

    /// Whether any live entry's user hash is NOT remembered, in which case a
    /// bucket probe can miss and the caller must fall back to the full walk.
    ///
    /// Exact only because no removal path leaves a memo behind -- see the
    /// invariant on `user_buckets`.
    pub fn user_hash_incomplete(&self) -> bool {
        let remembered = self
            .extra
            .as_deref()
            .map_or(0, |extra| extra.user_hashes.len());
        self.index.len() != remembered
    }

    /// Forget `slot`'s remembered hash, keeping both maps in step.
    #[inline]
    pub(super) fn forget_user_hash(&mut self, slot: HashSlot) {
        if let Some(extra) = self.extra.as_deref_mut()
            && !extra.user_hashes.is_empty()
        {
            forget_user_hash_in(&mut extra.user_hashes, &mut extra.user_buckets, slot);
        }
    }

    /// Every slot with a remembered user hash, for consistency tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn remembered_user_hash_slots(&self) -> Vec<HashSlot> {
        self.extra.as_deref().map_or_else(Vec::new, |extra| {
            extra.user_hashes.keys().copied().collect()
        })
    }

    pub(crate) fn reserve(&mut self, additional: usize) {
        self.index.reserve(additional);
        self.slots.reserve(additional);
    }

    pub fn iter(&self) -> HashTableIter<'_> {
        HashTableIter {
            index: self.index.iter(),
            slots: &self.slots,
        }
    }

    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.slots
            .iter()
            .filter_map(HashTableSlot::as_entry)
            .map(|entry| &entry.value)
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut Value> {
        self.slots
            .iter_mut()
            .filter_map(HashTableSlot::as_entry_mut)
            .map(|entry| &mut entry.value)
    }

    pub fn key_snapshots(&self) -> impl Iterator<Item = &Value> {
        self.slots
            .iter()
            .filter_map(HashTableSlot::as_entry)
            .map(|entry| &entry.key)
    }

    pub fn entries_in_slot_order(&self) -> impl DoubleEndedIterator<Item = &HashTableEntry> {
        self.slots.iter().filter_map(HashTableSlot::as_entry)
    }

    pub fn slotted_entries_in_slot_order(
        &self,
    ) -> impl Iterator<Item = (HashSlot, &HashTableEntry)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| slot.as_entry().map(|e| (HashSlot(idx), e)))
    }

    /// Iterate every live entry alongside its slot and the insertion-time
    /// [`IndexHash`] stored in the index (for `internal--hash-table-buckets`).
    pub(crate) fn slotted_entries_with_hashes(
        &self,
    ) -> impl Iterator<Item = (HashSlot, IndexHash, &HashTableEntry)> {
        self.index.iter().filter_map(|entry| {
            self.slots
                .get(entry.slot.index())
                .and_then(HashTableSlot::as_entry)
                .map(|stored| (entry.slot, entry.hash, stored))
        })
    }

    pub fn entry_at(&self, slot: usize) -> Option<&HashTableEntry> {
        self.slots.get(slot).and_then(HashTableSlot::as_entry)
    }

    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    /// Scan forward from `from_slot` for the next occupied slot inline,
    /// returning its `(key, value)` and the next slot index to resume from.
    #[inline]
    pub fn next_entry_from_slot(&self, from_slot: usize) -> Option<MaphashSlotEntry> {
        let tail = self.slots.get(from_slot..)?;
        for (offset, slot) in tail.iter().enumerate() {
            if let Some(entry) = slot.as_entry() {
                return Some(MaphashSlotEntry {
                    next_slot: from_slot + offset + 1,
                    key: entry.key,
                    value: entry.value,
                });
            }
        }
        None
    }

    /// Capture the slots allocation before a concurrent hash-table mark.
    ///
    /// The collector must keep this allocation attached and unchanged, or
    /// retire it through `clone_slots_for_concurrent_mark`, until an admitted
    /// reader completes its lease. After DONE or DEFERRED, the collector must
    /// never dereference this pointer again. Every [`HashTableSlot`] holds two
    /// initialized `Value` words (`Value::HASH_UNUSED` key marks a vacant slot).
    #[inline]
    pub(crate) fn concurrent_slots_snapshot(&self) -> (*const HashTableSlot, usize) {
        (self.slots.as_ptr(), self.slots.len())
    }

    /// Detach the immutable start-of-cycle allocation before its first write.
    ///
    /// The index and free-slot numbers continue to describe the cloned slots.
    /// The collector owns the returned original until every snapshot reader
    /// has joined and the cycle's termination has completed.
    #[inline]
    pub(crate) fn clone_slots_for_concurrent_mark(&mut self) -> Vec<HashTableSlot> {
        let replacement = self.slots.clone();
        std::mem::replace(&mut self.slots, replacement)
    }

    /// Remove every entry `keep(key, value)` rejects, in index order (the
    /// order [`Self::remove_by_value`] over [`Self::iter`] would free the slots
    /// in), without re-hashing or cloning a key.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn retain_entries(&mut self, mut keep: impl FnMut(Value, Value) -> bool) {
        // Never a store for the weak tables the GC sweeps: they are never
        // planned. Here so a storage-level removal is safe on its own.
        self.switch_plan.invalidate();
        let slots = &mut self.slots;
        let free_head = &mut self.free_head;
        let extra = self.extra.as_deref_mut();
        let (mut user_hashes, mut user_buckets) = match extra {
            Some(extra) if !extra.user_hashes.is_empty() => {
                (Some(&mut extra.user_hashes), Some(&mut extra.user_buckets))
            }
            _ => (None, None),
        };
        self.index.retain(|entry| {
            let slot = entry.slot;
            let stored = slots[slot.index()]
                .as_entry()
                .expect("hash index points to an empty entry slot");
            if keep(stored.key, stored.value) {
                return true;
            }
            if let (Some(hashes), Some(buckets)) =
                (user_hashes.as_deref_mut(), user_buckets.as_deref_mut())
            {
                forget_user_hash_in(hashes, buckets, slot);
            }
            slots[slot.index()] = HashTableSlot::vacant_linked(*free_head);
            *free_head = Some(FreeSlotNode::from_slot(slot));
            false
        });
    }

    /// Remove every entry `keep(key, value)` rejects, in index order, as
    /// [`Self::retain_entries`] does.
    pub fn retain(&mut self, mut keep: impl FnMut(Value, &mut Value) -> bool) {
        self.switch_plan.invalidate();
        let slots = &mut self.slots;
        let free_head = &mut self.free_head;
        let extra = self.extra.as_deref_mut();
        let (mut user_hashes, mut user_buckets) = match extra {
            Some(extra) if !extra.user_hashes.is_empty() => {
                (Some(&mut extra.user_hashes), Some(&mut extra.user_buckets))
            }
            _ => (None, None),
        };
        self.index.retain(|entry| {
            let slot = entry.slot;
            let stored = slots[slot.index()]
                .as_entry_mut()
                .expect("hash index points to an empty entry slot");
            if keep(stored.key, &mut stored.value) {
                return true;
            }
            if let (Some(hashes), Some(buckets)) =
                (user_hashes.as_deref_mut(), user_buckets.as_deref_mut())
            {
                forget_user_hash_in(hashes, buckets, slot);
            }
            slots[slot.index()] = HashTableSlot::vacant_linked(*free_head);
            *free_head = Some(FreeSlotNode::from_slot(slot));
            false
        });
    }

    #[cfg(test)]
    pub(crate) fn free_slot_count(&self) -> usize {
        let mut count = 0usize;
        let mut cursor = self.free_head;
        while let Some(node) = cursor {
            let slot = self.slots[node.slot().index()];
            assert!(
                slot.is_vacant(),
                "intrusive freelist contains occupied slot"
            );
            count += 1;
            assert!(
                count <= self.slots.len(),
                "intrusive freelist contains a cycle"
            );
            cursor = slot.vacant_next();
        }
        count
    }

    #[inline]
    pub(super) fn has_runtime_extra(&self) -> bool {
        self.extra
            .as_deref()
            .is_some_and(HashTableExtra::has_runtime_metadata)
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn known_storage_bytes(&self) -> usize {
        let pending_extra = self.extra.as_deref().map_or(0, |extra| {
            // `materialized_storage_bytes` already counts `HashTableExtra` when
            // `has_runtime_metadata()` is true; count it here only when the box
            // exists solely for parked pdump entries so it is never counted twice.
            let box_if_pending_only = if extra.has_runtime_metadata() {
                0
            } else {
                size_of::<HashTableExtra>()
            };
            box_if_pending_only.saturating_add(extra.pending.as_ref().map_or(0, vec_storage_bytes))
        });
        self.materialized_storage_bytes()
            .saturating_add(pending_extra)
    }

    /// Runtime backing, excluding parked decoded image entries. GNU thaws
    /// hash/index/next arrays eagerly and counts key/value storage on growth;
    /// Neo materializes its index and slots together on first access.
    pub(crate) fn materialized_storage_bytes(&self) -> usize {
        self.materialized_storage_capacities().materialized_bytes()
    }

    #[inline]
    pub(crate) fn materialized_storage_capacities(&self) -> HashTableStorageCapacities {
        HashTableStorageCapacities {
            index: self.index.capacity(),
            slots: self.slots.capacity(),
            has_extra: self.has_runtime_extra(),
        }
    }

    /// What a proof-2 sealed edit charges its owner for growth (§4 Rev R3):
    /// [`Self::known_storage_bytes`] plus the user-hash memo maps (a
    /// `define-hash-table-test` table's hash and bucket maps, plus their
    /// `SmallVec` spill past one element per bucket).
    ///
    /// Because [`hash_index::IndexEntry`], [`PendingHashEntries`], and both
    /// memo maps hold only `Copy` words with zero heap-allocated `HashKey`
    /// trees, this measurement is exact and `O(1)`.
    pub(crate) fn sealed_storage_bytes(&self) -> usize {
        let base = self.known_storage_bytes();
        let Some(extra) = self.extra.as_deref() else {
            return base;
        };
        let memo_slot = extra
            .user_hashes
            .capacity()
            .saturating_mul(size_of::<HashSlot>() + size_of::<i64>() + 1)
            .saturating_add(extra.user_buckets.capacity().saturating_mul(
                size_of::<i64>() + size_of::<smallvec::SmallVec<[HashSlot; 1]>>() + 1,
            ));
        let spill = extra
            .user_hashes
            .len()
            .saturating_sub(extra.user_buckets.len())
            .saturating_mul(size_of::<HashSlot>());
        base.saturating_add(memo_slot).saturating_add(spill)
    }
}

fn drop_from_user_bucket_in(
    user_buckets: &mut rustc_hash::FxHashMap<i64, smallvec::SmallVec<[HashSlot; 1]>>,
    hash: i64,
    slot: HashSlot,
) {
    if let Some(bucket) = user_buckets.get_mut(&hash) {
        bucket.retain(|stored| *stored != slot);
        if bucket.is_empty() {
            user_buckets.remove(&hash);
        }
    }
}

/// Forget `slot`'s remembered user hash in both memo maps.
fn forget_user_hash_in(
    user_hashes: &mut rustc_hash::FxHashMap<HashSlot, i64>,
    user_buckets: &mut rustc_hash::FxHashMap<i64, smallvec::SmallVec<[HashSlot; 1]>>,
    slot: HashSlot,
) {
    if let Some(hash) = user_hashes.remove(&slot) {
        drop_from_user_bucket_in(user_buckets, hash, slot);
    }
}

/// Standard hash-table tests. The numeric codes mirror GNU
/// `hash_table_std_test_t` (`src/lisp.h`): `eql=0`, `eq=1`, `equal=2`.
#[repr(u8)]
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr, IntoPrimitive, TryFromPrimitive,
)]
#[strum(serialize_all = "kebab-case")]
pub enum HashTableTest {
    Eq = 1,
    Eql = 0,
    Equal = 2,
}

impl HashTableTest {
    #[inline]
    pub const fn sym_id(self) -> SymId {
        match self {
            Self::Eq => crate::intern::WellKnown::Eq.id(),
            Self::Eql => crate::intern::WellKnown::Eql.id(),
            Self::Equal => crate::intern::WellKnown::Equal.id(),
        }
    }

    #[inline]
    pub const fn from_sym_id(id: SymId) -> Option<Self> {
        if id.0 == crate::intern::WellKnown::Eq.id().0 {
            Some(Self::Eq)
        } else if id.0 == crate::intern::WellKnown::Eql.id().0 {
            Some(Self::Eql)
        } else if id.0 == crate::intern::WellKnown::Equal.id().0 {
            Some(Self::Equal)
        } else {
            None
        }
    }

    pub fn from_gnu_code(code: u8) -> Option<Self> {
        Self::try_from(code).ok()
    }

    pub fn gnu_code(self) -> u8 {
        self.into()
    }

    pub fn from_symbol_name(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    pub fn from_symbol_value(value: &Value) -> Option<Self> {
        Self::from_symbol_name(value.as_bare_symbol_name()?)
    }

    pub fn name(self) -> &'static str {
        self.into()
    }
}

/// Weak hash-table modes. GNU `Weak_None=0` is represented by
/// `Option<HashTableWeakness>::None`; the enum covers the non-nil Lisp
/// weakness symbols.
#[repr(u8)]
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr, IntoPrimitive, TryFromPrimitive,
)]
#[strum(serialize_all = "kebab-case")]
pub enum HashTableWeakness {
    Key = 1,
    Value = 2,
    KeyOrValue = 3,
    KeyAndValue = 4,
}

impl HashTableWeakness {
    #[inline]
    pub const fn sym_id(self) -> SymId {
        match self {
            Self::Key => crate::intern::WellKnown::Key.id(),
            Self::Value => crate::intern::WellKnown::Value.id(),
            Self::KeyOrValue => crate::intern::WellKnown::KeyOrValue.id(),
            Self::KeyAndValue => crate::intern::WellKnown::KeyAndValue.id(),
        }
    }

    #[inline]
    pub const fn from_sym_id(id: SymId) -> Option<Self> {
        if id.0 == crate::intern::WellKnown::Key.id().0 {
            Some(Self::Key)
        } else if id.0 == crate::intern::WellKnown::Value.id().0 {
            Some(Self::Value)
        } else if id.0 == crate::intern::WellKnown::KeyOrValue.id().0 {
            Some(Self::KeyOrValue)
        } else if id.0 == crate::intern::WellKnown::KeyAndValue.id().0 {
            Some(Self::KeyAndValue)
        } else {
            None
        }
    }

    pub fn from_gnu_code(code: u8) -> Option<Self> {
        Self::try_from(code).ok()
    }

    pub fn gnu_code(self) -> u8 {
        self.into()
    }

    pub fn from_symbol_name(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    pub fn from_symbol_value(value: &Value) -> Option<Self> {
        Self::from_symbol_name(value.as_bare_symbol_name()?)
    }

    pub fn name(self) -> &'static str {
        self.into()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(prefix = ":", serialize_all = "kebab-case")]
#[doc(hidden)]
pub enum HashTableMakeKeyword {
    Test,
    Size,
    Purecopy,
    RehashSize,
    RehashThreshold,
    Weakness,
}

impl HashTableMakeKeyword {
    /// Match a canonical `make-hash-table` keyword by compile-time `WellKnown`
    /// `SymId` (GNU `BASE_EQ` semantics: zero symbol-table lock, zero `strum`
    /// string parsing, survives `unintern`/pdump restore, and rejects
    /// uninterned lookalikes).
    #[inline]
    #[doc(hidden)]
    pub const fn from_sym_id(id: SymId) -> Option<Self> {
        if id.0 == crate::intern::WellKnown::KeywordTest.id().0 {
            Some(Self::Test)
        } else if id.0 == crate::intern::WellKnown::KeywordSize.id().0 {
            Some(Self::Size)
        } else if id.0 == crate::intern::WellKnown::KeywordWeakness.id().0 {
            Some(Self::Weakness)
        } else if id.0 == crate::intern::WellKnown::KeywordRehashSize.id().0 {
            Some(Self::RehashSize)
        } else if id.0 == crate::intern::WellKnown::KeywordRehashThreshold.id().0 {
            Some(Self::RehashThreshold)
        } else if id.0 == crate::intern::WellKnown::KeywordPurecopy.id().0 {
            Some(Self::Purecopy)
        } else {
            None
        }
    }

    pub(crate) fn from_symbol_name(name: &str) -> Option<Self> {
        name.strip_prefix(':')?.parse().ok()
    }

    #[doc(hidden)]
    pub fn from_symbol_value(value: &Value) -> Option<Self> {
        Self::from_symbol_name(value.as_bare_symbol_name()?)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(crate) fn name(self) -> &'static str {
        self.into()
    }
}

/// Compile-time canonical `SymId` for the `hash-table-test` symbol property
/// (GNU `DEFSYM (Qhash_table_test, "hash-table-test")`, `src/fns.c:6749`).
#[inline]
#[doc(hidden)]
pub const fn hash_table_test_prop_sym_id() -> SymId {
    crate::intern::WellKnown::HashTableTest.id()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
#[doc(hidden)]
pub enum HashTableLiteralKey {
    Test,
    Size,
    Purecopy,
    RehashSize,
    RehashThreshold,
    Weakness,
    Data,
}

impl HashTableLiteralKey {
    pub(crate) fn from_symbol_name(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    #[doc(hidden)]
    pub fn from_symbol_value(value: &Value) -> Option<Self> {
        Self::from_symbol_name(value.as_bare_symbol_name()?)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(crate) fn name(self) -> &'static str {
        self.into()
    }
}

/// Domain-tagged structural evidence for one byte-code key part.
///
/// Keeping these cases distinct prevents an internal marker such as absence
/// or decoded instructions from aliasing an ordinary Lisp value with matching
/// contents.  `HashKey::ByteCode` also makes this representation unavailable
/// to keys produced by regular Lisp vectors.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ByteCodeKeyPart {
    ObservableSlotCount(usize),
    Value(HashKey),
    Bytes(Box<[u8]>),
    /// Decoded instructions packed one lossless `u64` per op (see the
    /// byte-code module's key encoder); the value layer never names `Op`.
    Ops(Box<[u64]>),
    Values(Box<[HashKey]>),
    Text {
        char_count: usize,
        bytes: Box<[u8]>,
    },
    Absent,
}

/// Key type that supports hashing for `eq`, `eql`, and `equal` tests.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub enum HashKey {
    Nil,
    True,
    Int(i64),
    /// Value-based key for bignums, holding the canonical two's-complement
    /// little-endian limbs. Two numerically-equal bignums (which are `eql`
    /// and `equal`) yield equal limb vectors, so they collide in the table
    /// instead of hashing by heap address.
    Bignum(Box<[u64]>),
    Float(u64),
    FloatEq(u64, u32),
    Symbol(SymId),
    Keyword(SymId),
    Char(char),
    Window(u64),
    Frame(u64),
    /// Pointer identity for eq hash tables (tagged pointer bits).
    Ptr(usize),
    /// Structural cons key for `equal`-test hash tables.
    EqualCons(Box<HashKey>, Box<HashKey>),
    /// Structural pseudovector key for `equal`-test hash tables.
    EqualVec(Box<[HashKey]>),
    /// Structural byte-code key. Its nested enum preserves the semantic kind
    /// of every part rather than encoding type information as sentinel text.
    ByteCode(Box<[ByteCodeKeyPart]>),
    /// Structural marker key for `equal`-test hash tables.
    Marker(Box<(Option<u64>, usize)>),
    /// Structural overlay key for `equal`-test hash tables.
    Overlay(Box<(Option<u64>, usize, usize, HashKey)>),
    /// Structural key for a packed bool-vector (`BoolVectorObj`): its bit
    /// count and words (trailing bits zero).
    BoolVector(Box<(usize, Box<[u64]>)>),
    /// Structural key for symbol-with-pos objects when they are not transparent.
    SymbolWithPos(Box<HashKey>, Box<HashKey>),
    /// Back-reference marker used when structural objects recurse.
    Cycle(u32),
    /// Owned textual key used for structural hashing.
    ///
    /// This is a TAG, built from a `&str` the runtime chose (a lambda's
    /// shape, a JSON member name). A Lisp string VALUE is never keyed with
    /// it -- see `StringContent`.
    Text(Box<str>),
    /// A Lisp string keyed by its content, whatever its bytes.
    ///
    /// GNU keys every string by content under `equal`: `Fequal` compares
    /// SCHARS, SBYTES and then the bytes (src/fns.c). Keying by `Box<str>`
    /// instead lost information twice -- a non-UTF-8 string fell back to an
    /// IDENTITY key, and a unibyte string whose bytes happened to be valid
    /// UTF-8 collided with the MULTIBYTE string of those same bytes even
    /// though the two are not `equal`.
    ///
    /// `schars` is carried because the bytes alone do not decide equality:
    /// equal bytes imply equal SBYTES, so the character count is the only
    /// thing left that can differ.
    ///
    /// Boxed as a pair, like `Marker` and `Overlay`: `HashKey` sits inline in
    /// every bucket, and a test pins it at three words or fewer.
    StringContent(Box<(Box<[u8]>, usize)>),
}

/// Feed `text` to `state` the way GNU `hash_char_array` (src/fns.c) does.
///
/// GNU deliberately does NOT hash every byte. It seeds with the LENGTH,
/// strides through at most eight machine words, and then adds the LAST word
/// -- "because that is often the part where strings differ", as its comment
/// puts it. A hash table keyed by long strings would otherwise pay O(len) on
/// every probe, including every miss: 2,000 `gethash` misses against a
/// 320,000-character key took 39.7ms here against GNU's flat 0.7ms.
///
/// Sampling can only produce COLLISIONS, never wrong answers -- `equal` still
/// compares the strings in full, so a collision costs one comparison.
///
/// Feeds string/text keys through GNU's strided sampling for [`HashKey::hash`].
fn hash_char_array<H: std::hash::Hasher>(bytes: &[u8], state: &mut H) {
    const WORD: usize = size_of::<u64>();
    state.write_usize(bytes.len());
    if bytes.len() < WORD {
        state.write(bytes);
        return;
    }
    // GNU: `step = max (sizeof hash, (end - p) >> 3)`, i.e. at most 8 strides.
    let step = WORD.max(bytes.len() >> 3);
    let mut at = 0;
    while at + WORD <= bytes.len() {
        state.write_u64(u64::from_ne_bytes(
            bytes[at..at + WORD].try_into().expect("WORD bytes"),
        ));
        at += step;
    }
    let tail = bytes.len() - WORD;
    state.write_u64(u64::from_ne_bytes(
        bytes[tail..].try_into().expect("WORD bytes"),
    ));
}

impl std::hash::Hash for HashKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // A proper list is one `EqualCons` cdr chain. Hashing that chain by
        // recursion overflows near 1e5 cells. Cars stay recursive: the builder
        // caps car nesting at depth 200.
        if let HashKey::EqualCons(car, cdr) = self {
            12u8.hash(state);
            car.hash(state);
            let mut rest = cdr.as_ref();
            while let HashKey::EqualCons(next_car, next_cdr) = rest {
                12u8.hash(state);
                next_car.hash(state);
                rest = next_cdr.as_ref();
            }
            rest.hash(state);
            return;
        }
        let tag: u8 = match self {
            HashKey::Nil => 0,
            HashKey::True => 1,
            HashKey::Int(_) => 2,
            HashKey::Bignum(_) => 21,
            HashKey::Float(_) => 3,
            HashKey::FloatEq(_, _) => 4,
            HashKey::Symbol(_) => 5,
            HashKey::Char(_) => 7,
            HashKey::Window(_) => 8,
            HashKey::Frame(_) => 9,
            HashKey::Ptr(_) => 10,
            HashKey::EqualVec(_) => 13,
            HashKey::ByteCode(_) => 22,
            HashKey::Keyword(_) => 14,
            HashKey::Cycle(_) => 15,
            HashKey::Text(_) => 16,
            HashKey::StringContent(_) => 23,
            HashKey::SymbolWithPos(_, _) => 17,
            HashKey::Marker(_) => 18,
            HashKey::Overlay(_) => 19,
            HashKey::BoolVector(_) => 24,
            HashKey::EqualCons(_, _) => unreachable!("spines are hashed above"),
        };
        tag.hash(state);
        match self {
            HashKey::Nil | HashKey::True => {}
            HashKey::Int(n) => n.hash(state),
            HashKey::Bignum(limbs) => limbs.hash(state),
            HashKey::Float(bits) => bits.hash(state),
            HashKey::FloatEq(bits, id) => {
                bits.hash(state);
                id.hash(state);
            }
            HashKey::Symbol(id) | HashKey::Keyword(id) => id.hash(state),
            HashKey::Char(c) => c.hash(state),
            HashKey::Window(id) | HashKey::Frame(id) => id.hash(state),
            HashKey::Ptr(p) => p.hash(state),
            HashKey::EqualCons(_, _) => {}
            HashKey::EqualVec(items) => {
                items.len().hash(state);
                for item in items {
                    item.hash(state);
                }
            }
            HashKey::ByteCode(parts) => parts.hash(state),
            HashKey::Marker(parts) => {
                parts.0.hash(state);
                parts.1.hash(state);
            }
            HashKey::Overlay(parts) => {
                parts.0.hash(state);
                parts.1.hash(state);
                parts.2.hash(state);
                parts.3.hash(state);
            }
            HashKey::BoolVector(parts) => {
                parts.0.hash(state);
                parts.1.hash(state);
            }
            HashKey::SymbolWithPos(sym, pos) => {
                sym.hash(state);
                pos.hash(state);
            }
            HashKey::Cycle(index) => index.hash(state),
            HashKey::Text(text) => hash_char_array(text.as_bytes(), state),
            HashKey::StringContent(content) => {
                hash_char_array(&content.0, state);
                content.1.hash(state);
            }
        }
    }
}

impl PartialEq for HashKey {
    fn eq(&self, other: &Self) -> bool {
        let mut left = self;
        let mut right = other;
        loop {
            match (left, right) {
                (HashKey::EqualCons(a_car, a_cdr), HashKey::EqualCons(b_car, b_cdr)) => {
                    // Cars recurse (nesting is capped at 200). The cdr chain
                    // stays in this loop so a long proper list does not blow
                    // the stack.
                    if a_car != b_car {
                        return false;
                    }
                    left = a_cdr.as_ref();
                    right = b_cdr.as_ref();
                }
                (HashKey::Nil, HashKey::Nil) | (HashKey::True, HashKey::True) => return true,
                (HashKey::Int(a), HashKey::Int(b)) => return a == b,
                (HashKey::Bignum(a), HashKey::Bignum(b)) => return a == b,
                (HashKey::Float(a), HashKey::Float(b)) => return a == b,
                (HashKey::FloatEq(a, id_a), HashKey::FloatEq(b, id_b)) => {
                    return a == b && id_a == id_b;
                }
                (HashKey::Symbol(a), HashKey::Symbol(b)) => return a == b,
                (HashKey::Keyword(a), HashKey::Keyword(b)) => return a == b,
                (HashKey::Char(a), HashKey::Char(b)) => return a == b,
                (HashKey::Window(a), HashKey::Window(b))
                | (HashKey::Frame(a), HashKey::Frame(b)) => return a == b,
                (HashKey::Ptr(a), HashKey::Ptr(b)) => return a == b,
                (HashKey::EqualVec(a), HashKey::EqualVec(b)) => return a == b,
                (HashKey::ByteCode(a), HashKey::ByteCode(b)) => return a == b,
                (HashKey::Marker(a), HashKey::Marker(b)) => return a == b,
                (HashKey::Overlay(a), HashKey::Overlay(b)) => return a == b,
                (HashKey::BoolVector(a), HashKey::BoolVector(b)) => return a == b,
                (HashKey::SymbolWithPos(a_sym, a_pos), HashKey::SymbolWithPos(b_sym, b_pos)) => {
                    return a_sym == b_sym && a_pos == b_pos;
                }
                (HashKey::Cycle(a), HashKey::Cycle(b)) => return a == b,
                (HashKey::Text(a), HashKey::Text(b)) => return a == b,
                (HashKey::StringContent(a), HashKey::StringContent(b)) => return a == b,
                _ => return false,
            }
        }
    }
}

impl Eq for HashKey {}

impl Clone for HashKey {
    fn clone(&self) -> Self {
        if let HashKey::EqualCons(_, _) = self {
            return clone_equal_cons_spine(self);
        }
        match self {
            HashKey::Nil => HashKey::Nil,
            HashKey::True => HashKey::True,
            HashKey::Int(n) => HashKey::Int(*n),
            HashKey::Bignum(limbs) => HashKey::Bignum(limbs.clone()),
            HashKey::Float(bits) => HashKey::Float(*bits),
            HashKey::FloatEq(bits, id) => HashKey::FloatEq(*bits, *id),
            HashKey::Symbol(id) => HashKey::Symbol(id.clone()),
            HashKey::Keyword(id) => HashKey::Keyword(id.clone()),
            HashKey::Char(c) => HashKey::Char(*c),
            HashKey::Window(id) => HashKey::Window(*id),
            HashKey::Frame(id) => HashKey::Frame(*id),
            HashKey::Ptr(ptr) => HashKey::Ptr(*ptr),
            HashKey::EqualVec(items) => HashKey::EqualVec(items.clone()),
            HashKey::ByteCode(parts) => HashKey::ByteCode(parts.clone()),
            HashKey::Marker(parts) => HashKey::Marker(parts.clone()),
            HashKey::Overlay(parts) => HashKey::Overlay(parts.clone()),
            HashKey::BoolVector(parts) => HashKey::BoolVector(parts.clone()),
            HashKey::SymbolWithPos(sym, pos) => HashKey::SymbolWithPos(sym.clone(), pos.clone()),
            HashKey::Cycle(index) => HashKey::Cycle(*index),
            HashKey::Text(text) => HashKey::Text(text.clone()),
            HashKey::StringContent(content) => HashKey::StringContent(content.clone()),
            HashKey::EqualCons(_, _) => unreachable!("spines are cloned above"),
        }
    }
}

/// Clone one `EqualCons` cdr chain without a stack frame per cell.
fn clone_equal_cons_spine(key: &HashKey) -> HashKey {
    let mut cars = Vec::new();
    let mut node = key;
    let tail = loop {
        match node {
            HashKey::EqualCons(car, cdr) => {
                cars.push(car.as_ref());
                node = cdr.as_ref();
            }
            other => break other.clone(),
        }
    };
    let mut cloned = tail;
    while let Some(car) = cars.pop() {
        cloned = HashKey::EqualCons(Box::new(car.clone()), Box::new(cloned));
    }
    cloned
}

impl Drop for HashKey {
    fn drop(&mut self) {
        // A proper list is one cdr chain. Walk it by taking each tail out of
        // its box and leaving `Nil`, then drop that cell normally. The cell's
        // own `Drop` sees a nil cdr, so it does not follow the chain, and a
        // 100k-cell key does not recurse one frame per cons. The car drops
        // with the cell; car nesting stays within the depth cap.
        let HashKey::EqualCons(_, cdr) = self else {
            return;
        };
        let mut next = std::mem::replace(cdr.as_mut(), HashKey::Nil);
        while let HashKey::EqualCons(_, cdr) = &mut next {
            let rest = std::mem::replace(cdr.as_mut(), HashKey::Nil);
            next = rest;
        }
    }
}

/// Pointers already entered by the structural `equal` key walk, in visit order.
///
/// [`HashKey::Cycle`] stores that visit index, so a short key stays
/// bit-identical to the linear scan. Once `order` reaches
/// [`SEEN_INDEX_THRESHOLD`], lookup switches to a map: a list of a few
/// thousand cells was an O(n²) scan, past the cost of the old depth cap.
/// `cars` is scratch shared by nested cons walks so each cons does not
/// allocate its own vector.
pub struct EqualKeySeen {
    order: Vec<usize>,
    index: Option<HashMap<usize, u32>>,
    cars: Vec<HashKey>,
    #[cfg(test)]
    compares: u64,
}

/// Length of `order` at which [`EqualKeySeen`] builds its pointer map.
const SEEN_INDEX_THRESHOLD: usize = 32;

impl EqualKeySeen {
    pub fn new() -> Self {
        Self {
            order: Vec::new(),
            index: None,
            cars: Vec::new(),
            #[cfg(test)]
            compares: 0,
        }
    }

    fn len(&self) -> usize {
        self.order.len()
    }

    fn index_of(&mut self, ptr: usize) -> Option<u32> {
        if let Some(index) = &self.index {
            #[cfg(test)]
            {
                self.compares = self.compares.saturating_add(1);
            }
            return index.get(&ptr).copied();
        }
        for (at, seen) in self.order.iter().enumerate() {
            #[cfg(test)]
            {
                self.compares = self.compares.saturating_add(1);
            }
            if *seen == ptr {
                return Some(at as u32);
            }
        }
        None
    }

    fn push(&mut self, ptr: usize) {
        let at = self.order.len() as u32;
        self.order.push(ptr);
        if let Some(index) = &mut self.index {
            index.insert(ptr, at);
        } else if self.order.len() >= SEEN_INDEX_THRESHOLD {
            let mut index = HashMap::with_capacity(self.order.len());
            for (at, seen) in self.order.iter().enumerate() {
                index.insert(*seen, at as u32);
            }
            self.index = Some(index);
        }
    }

    fn pop(&mut self) {
        let Some(ptr) = self.order.pop() else {
            return;
        };
        if let Some(index) = &mut self.index {
            index.remove(&ptr);
        }
    }

    fn truncate(&mut self, len: usize) {
        if len >= self.order.len() {
            return;
        }
        if let Some(index) = &mut self.index {
            for ptr in self.order.drain(len..) {
                index.remove(&ptr);
            }
        } else {
            self.order.truncate(len);
        }
    }

    fn cars_len(&self) -> usize {
        self.cars.len()
    }

    fn push_car(&mut self, key: HashKey) {
        self.cars.push(key);
    }

    fn pop_car(&mut self) -> Option<HashKey> {
        self.cars.pop()
    }
}

/// Seen-pointer comparisons performed while building one unbounded equal key.
#[cfg(test)]
fn equal_key_compare_count_for_test(value: Value) -> u64 {
    let mut seen = EqualKeySeen::new();
    let mut budget = usize::MAX;
    let _key = value.to_equal_key_depth_budgeted(0, &mut seen, false, &mut budget);
    seen.compares
}

impl HashKey {
    /// Create a string hash key by allocating on the heap.
    // This constructor accepts owned or borrowed text, unlike `FromStr`, and
    // is an established public helper used by table clients.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: impl Into<String>) -> Self {
        // The key a Lisp string with this text would get: content, not a tag.
        let text = s.into();
        HashKey::string_content(text.as_bytes(), text.chars().count())
    }

    /// The `equal` key for a Lisp string: its raw internal bytes and SCHARS.
    pub fn string_content(bytes: &[u8], schars: usize) -> Self {
        HashKey::StringContent(Box::new((bytes.into(), schars)))
    }
}

impl LispHashTable {
    pub fn new(test: HashTableTest) -> Self {
        Self::new_with_options(test, 0, None)
    }

    #[inline]
    pub fn test_name(&self) -> Option<SymId> {
        self.data.extra.as_deref().and_then(|e| e.test_name)
    }

    #[inline]
    pub fn set_test_name(&mut self, name: Option<SymId>) {
        match name {
            Some(id) if id != self.test.sym_id() => self.data.extra_mut().test_name = Some(id),
            _ => {
                if let Some(extra) = self.data.extra.as_deref_mut() {
                    extra.test_name = None;
                    self.data.prune_empty_extra();
                }
            }
        }
    }

    #[inline]
    pub fn user_cmp_function(&self) -> Option<Value> {
        self.data.extra.as_deref().and_then(|e| e.user_cmp_function)
    }

    #[inline]
    pub fn user_hash_function(&self) -> Option<Value> {
        self.data
            .extra
            .as_deref()
            .and_then(|e| e.user_hash_function)
    }

    #[inline]
    pub fn user_test_pair(&self) -> Option<(Value, Value)> {
        let extra = self.data.extra.as_deref()?;
        Some((extra.user_cmp_function?, extra.user_hash_function?))
    }

    #[inline]
    pub fn set_user_cmp_function(&mut self, func: Option<Value>) {
        match func {
            Some(f) => self.data.extra_mut().user_cmp_function = Some(f),
            None => {
                if let Some(extra) = self.data.extra.as_deref_mut() {
                    extra.user_cmp_function = None;
                    self.data.prune_empty_extra();
                }
            }
        }
    }

    #[inline]
    pub fn set_user_hash_function(&mut self, func: Option<Value>) {
        match func {
            Some(f) => self.data.extra_mut().user_hash_function = Some(f),
            None => {
                if let Some(extra) = self.data.extra.as_deref_mut() {
                    extra.user_hash_function = None;
                    self.data.prune_empty_extra();
                }
            }
        }
    }

    #[inline]
    pub fn set_user_test(&mut self, cmp_function: Value, hash_function: Value) {
        let extra = self.data.extra_mut();
        extra.user_cmp_function = Some(cmp_function);
        extra.user_hash_function = Some(hash_function);
    }

    #[inline]
    pub fn clear_user_test(&mut self) {
        if let Some(extra) = self.data.extra.as_deref_mut() {
            extra.user_cmp_function = None;
            extra.user_hash_function = None;
            self.data.prune_empty_extra();
        }
    }

    /// GNU logical growth for one new key. `size` is the visible allocation
    /// size, not a Rust capacity. Zero grows to 6; sizes through 64 grow by
    /// 4x; larger sizes grow by 2x. Backing maps grow with inserted entries.
    ///
    /// Shared by the typed serial writer and restricted Lisp without naming
    /// the evaluator. The unrestricted evaluator path keeps the same policy.
    pub(crate) fn maybe_resize_for_insert(&mut self, inserting_new_key: bool) {
        if !inserting_new_key {
            return;
        }
        let current_size = usize::try_from(self.size.max(0)).unwrap_or(usize::MAX);
        if self.data.len() < current_size {
            return;
        }
        // Zero-sized tables grow to 6 slots on first insertion; small tables
        // then grow by 4x (up to size 64), larger tables grow by 2x.
        // `size` is the GNU-visible logical allocation size, not a requirement
        // to reserve every Rust-side index to the same capacity. A single Lisp
        // entry is mirrored across several maps/vectors; eagerly reserving all
        // of them at each logical growth boundary multiplies otherwise-unused
        // capacity. Let each backing collection grow with the entries inserted.
        let min_size = 6_i64;
        let base = self.size.max(min_size).min(i64::MAX / 2);
        self.size = if self.size == 0 {
            min_size
        } else if base <= 64 {
            base.saturating_mul(4)
        } else {
            base.saturating_mul(2)
        };
    }

    #[doc(hidden)]
    pub fn new_unpopulated_with_options(
        test: HashTableTest,
        size: i64,
        weakness: Option<HashTableWeakness>,
    ) -> Self {
        Self::with_storage(test, size, weakness, HashTableStorage::default())
    }

    pub fn new_with_options(
        test: HashTableTest,
        size: i64,
        weakness: Option<HashTableWeakness>,
    ) -> Self {
        Self::with_storage(
            test,
            size,
            weakness,
            HashTableStorage::with_capacity(size.max(0) as usize),
        )
    }

    fn with_storage(
        test: HashTableTest,
        size: i64,
        weakness: Option<HashTableWeakness>,
        data: HashTableStorage,
    ) -> Self {
        Self {
            data,
            size,
            test,
            weakness,
        }
    }

    pub fn get_value(&self, key: Value) -> Option<&Value> {
        self.data.lookup(key, self.test, false)
    }

    /// Fallible counterpart of [`Self::get_value`], propagating `equal`
    /// comparison errors (e.g. `"Stack overflow in equal"`).
    pub fn try_get_value(&self, key: Value) -> Result<Option<&Value>, Flow> {
        self.data.try_lookup(key, self.test, false)
    }

    /// Look up an existing `BoolVector` key in an `equal` table by its raw
    /// `(nbits, words)` without allocating a temporary `BoolVectorObj`.
    pub fn key_by_bool_vector_words(&self, nbits: usize, words: &[u64]) -> Option<&Value> {
        debug_assert_eq!(self.test, HashTableTest::Equal);
        let hash = hash_index::equal_bool_vector_hash(nbits, words);
        let entry = self.data.index.find(hash, |candidate| {
            self.data
                .slot_entry(candidate.slot)
                .and_then(|stored| stored.key.as_bool_vector_obj())
                .is_some_and(|bv| bv.nbits == nbits && bv.words() == words)
        })?;
        self.data.slot_entry(entry.slot).map(|stored| &stored.key)
    }

    pub fn insert_value(&mut self, key: Value, value: Value) -> Result<Option<Value>, Flow> {
        self.data.insert_by_value(key, value, self.test, false)
    }

    /// Insert or update `(key, value)` for callers whose keys cannot signal in
    /// `equal` (e.g. `eq`/`eql` tables, string-keyed JSON objects, pdump
    /// hydration).
    pub fn insert_value_unchecked(&mut self, key: Value, value: Value) -> Option<Value> {
        self.data
            .insert_by_value(key, value, self.test, false)
            .ok()
            .flatten()
    }

    /// Insert or update an entry while replacing its stored key object.
    /// Used by internal symbol caches such as frame face tables.
    pub fn upsert_value_replacing_key(&mut self, key: Value, value: Value) {
        let _ = self
            .data
            .insert_replacing_key_by_value(key, value, self.test, false);
    }

    pub fn replace_key_by_value(&mut self, key: Value) {
        self.data.replace_key_by_value(key, self.test, false);
    }

    pub fn key_snapshots(&self) -> impl Iterator<Item = &Value> {
        self.data.key_snapshots()
    }

    pub fn entries_in_slot_order(&self) -> impl DoubleEndedIterator<Item = &HashTableEntry> {
        self.data.entries_in_slot_order()
    }

    pub fn slotted_entries_in_slot_order(
        &self,
    ) -> impl Iterator<Item = (HashSlot, &HashTableEntry)> {
        self.data.slotted_entries_in_slot_order()
    }

    pub fn entry_at(&self, slot: usize) -> Option<&HashTableEntry> {
        self.data.entry_at(slot)
    }

    pub fn entry_slot_count(&self) -> usize {
        self.data.slot_count()
    }

    /// Scan forward from `from_slot` for the next occupied entry in slot order.
    #[inline]
    pub fn next_entry_from_slot(&self, from_slot: usize) -> Option<MaphashSlotEntry> {
        self.data.next_entry_from_slot(from_slot)
    }

    /// Rebuild from insertion-ordered `(key, value)` pairs: one bounded hash
    /// per entry, zero structural key allocations and no `equal` comparisons
    /// (matching GNU pdumper `hash_rehash_needed`, so deep colliding `equal`
    /// entries are never dropped during hydration).
    pub fn rebuild_from_ordered_entries(&mut self, entries: Vec<(Value, Value)>) {
        self.data.clear();
        self.data.reserve(entries.len());
        let is_user_defined = self.user_cmp_function().is_some();
        let test = self.test;
        for (key, value) in entries {
            let hash = if is_user_defined {
                eq_value_hash(key)
            } else {
                value_hash_for_test(key, test)
            };
            self.data.insert_absent(hash, key, value);
        }
    }

    /// Park decoded dump entries for lazy hydration (see
    /// `HashTableStorage::pending`). The table must be otherwise empty.
    pub fn set_pending_dump_entries(&mut self, entries: Vec<(Value, Value)>) {
        debug_assert!(self.data.is_empty() && self.data.pending_entries().is_none());
        self.data.set_pending(entries);
    }

    /// True when parked dump entries have not been hydrated yet.
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn needs_hydration(&self) -> bool {
        self.data.pending_entries().is_some()
    }

    /// Build `index`/`slots` from parked dump entries. Idempotent.
    #[cold]
    pub(crate) fn hydrate_pending(&mut self) {
        if let Some(entries) = self.data.take_pending() {
            self.rebuild_from_ordered_entries(entries);
        }
    }
}

/// Custom equality and hash function pair from `define-hash-table-test`.
///
/// Bundling both hooks makes half-configured user-defined tables
/// unrepresentable at the literal-builder boundary.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct UserHashTableTest {
    pub cmp_function: Value,
    pub hash_function: Value,
}

#[doc(hidden)]
pub fn build_hash_table_literal_value(
    test: HashTableTest,
    test_name: Option<SymId>,
    user_test: Option<UserHashTableTest>,
    size: i64,
    weakness: Option<HashTableWeakness>,
    entries: Vec<(Value, Value)>,
) -> Value {
    let mut table = LispHashTable::new_with_options(test, size, weakness);
    if let Some(name) = test_name
        && (user_test.is_some() || name != test.sym_id())
    {
        table.set_test_name(Some(name));
    }
    if let Some(user_test) = user_test {
        table.set_user_test(user_test.cmp_function, user_test.hash_function);
        for (key_value, val_value) in entries {
            table.data.insert_user_entry(key_value, val_value);
        }
    } else {
        for (key_value, val_value) in entries {
            match table
                .data
                .try_probe_for_insert(key_value, table.test, false)
            {
                Ok(HashProbe::Found(slot)) => {
                    if let Some(stored) = table.data.slot_value_mut(slot) {
                        *stored = val_value;
                    }
                }
                Ok(HashProbe::Absent(hash)) => {
                    table.data.insert_absent(hash, key_value, val_value);
                }
                // Built-in literal tables have no user comparison function;
                // if a deep key collides and exceeds `equal`'s depth limit,
                // preserve the entry directly under its bounded hash rather
                // than dropping it.
                Err(_) => {
                    let hash = value_hash_for_test(key_value, table.test);
                    table.data.insert_absent(hash, key_value, val_value);
                }
            }
        }
    }
    // SAFETY: pure allocation (`alloc_hash_table`); never collects,
    // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
    // mutates existing payloads.
    unsafe { with_tagged_heap(|h| h.alloc_hash_table(table)) }
}

// ---------------------------------------------------------------------------
// Conversion traits for flexible constructors
// ---------------------------------------------------------------------------

/// Trait for types that can be converted to a symbol Value.
/// Implemented by `&str`, `String`, `SymId`.
pub trait IntoSymbol {
    fn into_symbol(self) -> Value;
}

/// A dynamic symbol producer's exact immutable name projection.
///
/// Only constructed from the actual bare symbol Value. This owns no Lisp
/// heap object and retains no canonical-membership proof: conversion checks
/// registry epoch/membership at each use. Not a name-to-ID cache.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct ProducerSymbolName {
    symbol: SymId,
    spelling: &'static str,
}

static_assertions::assert_impl_all!(ProducerSymbolName: Send, Sync);

impl ProducerSymbolName {
    #[doc(hidden)]
    pub fn from_value(value: Value) -> Option<Self> {
        let symbol = value.as_bare_symbol_id()?;
        let atom = crate::intern::resolve_sym_lisp_string(symbol);
        Some(Self {
            symbol,
            spelling: atom.as_utf8_str()?,
        })
    }

    #[doc(hidden)]
    pub fn spelling(&self) -> &'static str {
        self.spelling
    }
}

impl IntoSymbol for &ProducerSymbolName {
    fn into_symbol(self) -> Value {
        // Face tables are eq-keyed by the symbol object (GNU
        // `lface_from_face_name_no_resolve`, src/xfaces.c:2060-2075). A
        // same-spelling object is not that key, so this never interns.
        if !crate::intern::is_canonical_id(self.symbol) {
            return TaggedValue::from_sym_id(self.symbol);
        }
        match self.spelling {
            "nil" => Value::NIL,
            "t" => Value::T,
            name => {
                // Symbol accounting is per allocated symbol, charged by the
                // registry; naming an existing symbol allocates nothing.
                if name.starts_with(':') {
                    TaggedValue::from_kw_id(self.symbol)
                } else {
                    TaggedValue::from_sym_id(self.symbol)
                }
            }
        }
    }
}

impl IntoSymbol for SymId {
    fn into_symbol(self) -> Value {
        TaggedValue::from_sym_id(self)
    }
}

impl IntoSymbol for &'static str {
    fn into_symbol(self) -> Value {
        if self == "nil" {
            Value::NIL
        } else if self == "t" {
            Value::T
        } else if self.starts_with(':') {
            TaggedValue::from_kw_id(intern(self))
        } else {
            TaggedValue::from_sym_id(intern(self))
        }
    }
}

// A fixed DEFSYM identity is already allocated; the registry charged it when
// the symbol id was created. The table's compile-time checks exclude nil, t
// and keyword spellings, so the tag is always a plain canonical symbol; no
// runtime name inspection is needed (or possible to get wrong).
impl IntoSymbol for crate::intern::WellKnown {
    #[inline]
    fn into_symbol(self) -> Value {
        TaggedValue::from_sym_id(self.id())
    }
}

impl IntoSymbol for &crate::intern::WellKnown {
    #[inline]
    fn into_symbol(self) -> Value {
        (*self).into_symbol()
    }
}

fn canonical_keyword_name(name: &str) -> String {
    if name.starts_with(':') {
        name.to_owned()
    } else {
        format!(":{name}")
    }
}

/// Sentinel for a stored structural key whose node budget was exhausted.
///
/// `Cycle` is already reserved for structural back-references, and
/// `switch_plan::flatten` rejects every `Cycle` (a plan needs exact keys), so
/// this value can never be treated as a real key by an exact-key consumer.
/// An index of `u32::MAX` cannot arise from a real back-reference: it would
/// require more than four billion objects on the path.
pub(crate) const TRUNCATED_KEY_CYCLE: u32 = u32::MAX;

/// Node budget for the structural key stored beside an equal-table entry.
///
/// The stored key feeds iteration, dumping and switch-plan compilation; it is
/// not what decides equal-table membership.  Ordinary keys are far below this
/// bound; a shared DAG's unfolded key tree stops here instead of expanding
/// exponentially with depth.
const EQUAL_KEY_NODE_BUDGET: usize = 4096;

// ---------------------------------------------------------------------------
// Convenience constructors on TaggedValue
// ---------------------------------------------------------------------------

impl TaggedValue {
    /// Create a symbol from a string (with nil/t/keyword canonicalization) or SymId.
    pub fn symbol(s: impl IntoSymbol) -> Self {
        s.into_symbol()
    }

    /// Create a keyword by interning a canonical `:name` symbol. The registry
    /// charges the symbol counter when the spelling is new; a hit is free.
    pub fn keyword(s: &'static str) -> Self {
        TaggedValue::from_kw_id(intern(&canonical_keyword_name(s.as_ref())))
    }

    /// Wrap an existing interned keyword symbol id.
    ///
    /// Callers must only pass SymIds whose canonical names already start with `:`.
    pub(crate) fn keyword_id(id: SymId) -> Self {
        TaggedValue::from_kw_id(id)
    }

    /// Convert bool to Value (T or NIL).
    #[inline]
    pub fn bool(b: bool) -> Self {
        if b { Value::T } else { Value::NIL }
    }

    // -- Heap-allocating constructors --

    /// Allocate a string on the heap (old API name).
    pub fn string(s: impl Into<String>) -> Self {
        Self::make_string(s)
    }

    /// Allocate a string on the heap.
    /// ASCII-only strings are created as unibyte (matching GNU Emacs
    /// where make_string with pure ASCII is effectively unibyte).
    /// Non-ASCII strings are created as multibyte.
    pub fn make_string(s: impl Into<String>) -> Self {
        let s = s.into();
        let multibyte = !s.is_ascii();
        // SAFETY: pure arena allocation (`alloc_string`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_string(LispString::new(s, multibyte))) }
    }

    /// Allocate a string from a pre-built LispString.
    pub fn heap_string(s: LispString) -> Self {
        // SAFETY: pure arena allocation (`alloc_string`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_string(s)) }
    }

    /// Allocate a multibyte string.
    pub fn multibyte_string(s: impl Into<String>) -> Self {
        let s = s.into();
        // SAFETY: pure arena allocation (`alloc_string`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_string(LispString::new(s, true))) }
    }

    /// Allocate a unibyte string.
    pub fn unibyte_string(s: impl Into<String>) -> Self {
        let s = s.into();
        // SAFETY: pure arena allocation (`alloc_string`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_string(LispString::new(s, false))) }
    }

    /// Allocate a string with text properties.
    pub fn string_with_text_properties(
        s: impl Into<String>,
        runs: Vec<StringTextPropertyRun>,
    ) -> Self {
        let value = Self::make_string(s);
        set_string_text_properties_for_value(value, runs);
        value
    }

    /// Allocate a multibyte string with text properties.
    pub fn multibyte_string_with_text_properties(
        s: impl Into<String>,
        runs: Vec<StringTextPropertyRun>,
    ) -> Self {
        let value = Self::multibyte_string(s);
        set_string_text_properties_for_value(value, runs);
        value
    }

    /// Allocate a float on the heap.
    pub fn make_float(f: f64) -> Self {
        // SAFETY: pure arena allocation (`alloc_float`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_float(f)) }
    }

    /// Allocate a bignum on the heap. Caller is responsible for ensuring
    /// the value is outside fixnum range — internal callers should
    /// almost always use [`Value::make_integer`] instead, which mirrors
    /// GNU `make_integer_mpz` (`src/bignum.c:146`) by returning a
    /// fixnum when the value fits and only allocating a bignum on
    /// promotion.
    pub fn bignum(value: Integer) -> Self {
        // SAFETY: pure allocation (`alloc_bignum`); never collects, sweeps,
        // re-enters `with_tagged_heap`, mints capability tokens, or mutates
        // existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_bignum(value)) }
    }

    /// [`Self::bignum`] with the arena allocation inlined into the caller:
    /// for the out-of-line arithmetic result constructors only, so a
    /// kernel's result goes from registers straight into its slot. The 53
    /// other callers keep the out-of-line `bignum`.
    #[inline(always)]
    #[doc(hidden)]
    pub fn bignum_inline(value: Integer) -> Self {
        // SAFETY: pure allocation (`alloc_bignum_inline`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_bignum_inline(value)) }
    }

    /// Canonical "make a Lisp integer from this machine integer" fast
    /// path. Mirrors GNU `make_int` (`src/lisp.h:3041`): return an
    /// immediate fixnum when possible and allocate a bignum only when
    /// the value is outside the fixnum range.
    #[inline]
    pub fn make_int(value: i64) -> Self {
        match crate::tagged::value::Fixnum::try_from(value) {
            Ok(value) => Self::from_fixnum(value),
            Err(crate::tagged::value::FixnumRangeError::OutOfRange(_)) => {
                Self::bignum_from_i64(value)
            }
        }
    }

    /// [`Self::make_int`]'s promotion, out of line: its hot callers (the
    /// fixnum arithmetic arms) stay small, and a promotion is rare.
    #[cold]
    #[inline(never)]
    fn bignum_from_i64(value: i64) -> Self {
        Self::bignum(Integer::from(value))
    }

    /// The fixnum a sign and a one-limb magnitude denote, if it is one:
    /// GNU `make_integer_mpz`'s demotion test (`src/bignum.c:146`) on the
    /// sign and magnitude a kernel already has in registers, with no
    /// `Integer` to inspect. `MOST_NEGATIVE_FIXNUM` is `-(2^61)`, one more
    /// in magnitude than `MOST_POSITIVE_FIXNUM`.
    #[inline(always)]
    #[doc(hidden)]
    pub const fn fixnum_from_sign_magnitude(negative: bool, m: u64) -> Option<i64> {
        const MAX: u64 = TaggedValue::MOST_POSITIVE_FIXNUM as u64;
        if !negative {
            if m <= MAX { Some(m as i64) } else { None }
        } else if m <= MAX + 1 {
            Some((m as i64).wrapping_neg())
        } else {
            None
        }
    }

    /// Canonical "make a Lisp integer from this malachite::Integer" entry
    /// point. Mirrors GNU `make_integer_mpz` (`src/bignum.c:146`):
    /// returns a fixnum if the value fits in fixnum range, otherwise
    /// allocates a bignum object. A fixnum has at most one limb of
    /// magnitude, so the test reads the limb count and that limb instead of
    /// converting the whole value (`i64::try_from(&Integer)`).
    pub fn make_integer(value: Integer) -> Self {
        let limbs = value.unsigned_abs_ref().as_limbs_asc();
        if limbs.len() <= 1 {
            let magnitude = limbs.first().copied().unwrap_or(0);
            let negative = malachite::base::num::arithmetic::traits::Sign::sign(&value)
                == std::cmp::Ordering::Less;
            if let Some(n) = Self::fixnum_from_sign_magnitude(negative, magnitude) {
                return Self::fixnum(n);
            }
        }
        Self::bignum(value)
    }

    /// Convenience used by the dump loader to materialize a bignum from
    /// its decimal representation. If parsing fails (which would
    /// indicate a corrupt dump) it falls back to 0 rather than
    /// panicking — the dump format guarantees a valid base-10 string.
    pub fn make_integer_from_str_or_zero(text: &str) -> Self {
        match Integer::from_str(text) {
            Ok(value) => Self::make_integer(value),
            Err(_) => Self::fixnum(0),
        }
    }

    /// Allocate a cons cell (old API name).
    #[inline]
    pub fn cons(car: Value, cdr: Value) -> Self {
        Self::make_cons(car, cdr)
    }

    /// Allocate a cons cell.
    #[inline(always)]
    pub fn make_cons(car: Value, cdr: Value) -> Self {
        // Keep the expensive corruption diagnostic out of release allocation hot paths.
        #[cfg(debug_assertions)]
        if let Some(ptr) = car.as_string_ptr() {
            let hdr = unsafe { &(*ptr).header };
            if !matches!(hdr.kind, crate::tagged::header::HeapObjectKind::String) {
                // Check if the address is actually a VecLike — dump its type_tag
                let vlh = unsafe { &*(ptr as *const crate::tagged::header::VecLikeHeader) };
                let expected_tagged = ptr as usize | 0b101; // what the VecLike tag would be
                panic!(
                    "CONS CAR BUG: car={:#x} (ptr {:?}, kind={:?}) is corrupt string.\n\
                     VecLikeHeader.type_tag={:?}\n\
                     If this were tagged as VecLike it would be {:#x}\n\
                     car XOR veclike_tagged = {:#x}",
                    car.0,
                    ptr,
                    hdr.kind,
                    vlh.type_tag,
                    expected_tagged,
                    car.0 ^ expected_tagged,
                );
            }
        }
        // SAFETY: pure cons-region allocation (`alloc_cons`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_cons(car, cdr)) }
    }

    /// Build a proper list from a Vec.
    pub fn list(values: Vec<Value>) -> Self {
        Self::list_from_slice(&values)
    }

    /// Build a proper list from a slice without first cloning into a `Vec`.
    ///
    /// GNU `Flist` (`src/alloc.c:2699`), which conses from the end and roots
    /// nothing: the accumulator crosses only cons allocation, which cannot
    /// collect or run Lisp (see `TaggedHeap::alloc_cons`), and the elements
    /// belong to the caller that is holding them across this call -- an
    /// operand-stack span, a subr argument span, or its own rooted locals.
    /// One heap borrow for the whole list; the per-element scratch-root
    /// pushes this used to make were inert.
    pub fn list_from_slice(values: &[Value]) -> Self {
        if values.is_empty() {
            return Value::NIL;
        }
        // SAFETY: pure cons-region allocation (`list_from_slice`); never
        // collects, sweeps, re-enters `with_tagged_heap`, mints capability
        // tokens, or mutates existing payloads.
        unsafe { with_tagged_heap(|heap| heap.list_from_slice(values)) }
    }

    /// Allocate a vector (old API name).
    pub fn vector(values: Vec<Value>) -> Self {
        Self::make_vector(values)
    }

    /// Allocate a vector.
    pub fn make_vector(values: Vec<Value>) -> Self {
        // SAFETY: pure arena allocation (`alloc_vector`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_vector(values)) }
    }

    /// Allocate a GNU-shaped char-table.
    pub fn make_char_table(purpose: Value, init: Value, n_extras: usize) -> Self {
        // A new table can reuse a collected table's address; caches keyed on
        // (table bits, char-table write tick) must not match across that.
        bump_char_table_write_tick();
        // SAFETY: pure allocation (`alloc_char_table`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_char_table(purpose, init, n_extras)) }
    }

    /// Allocate Lisp-supplied extra slots only after GNU count validation.
    #[doc(hidden)]
    pub fn try_char_table(
        purpose: Value,
        init: Value,
        count: crate::alloc::CharTableExtras,
    ) -> Result<Self, crate::error::Flow> {
        use crate::alloc::{AllocLen, reserved_values};
        let mut extras = reserved_values(count)?;
        extras.resize(count.capacity(), init);
        bump_char_table_write_tick();
        // SAFETY: pure allocation (`alloc_char_table_with_extras`); never
        // collects, sweeps, re-enters `with_tagged_heap`, mints capability
        // tokens, or mutates existing payloads.
        Ok(unsafe { with_tagged_heap(|h| h.alloc_char_table_with_extras(purpose, init, extras)) })
    }

    /// Allocate a GNU-shaped sub-char-table.
    pub fn make_sub_char_table(depth: i32, min_char: i32, contents: Vec<Value>) -> Self {
        // SAFETY: pure allocation (`alloc_sub_char_table`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_sub_char_table(depth, min_char, contents)) }
    }

    /// Allocate a record.
    pub fn make_record(values: Vec<Value>) -> Self {
        // SAFETY: pure arena allocation (`alloc_record`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_record(values)) }
    }

    /// Allocate a native tree-sitter parser with private, GC-traced slots.
    /// Ordinary Lisp records cannot acquire this pseudovector type.
    #[doc(hidden)]
    pub fn make_treesit_parser(values: Vec<Value>) -> Self {
        // SAFETY: pure arena allocation (`alloc_treesit_parser`); never
        // collects, sweeps, re-enters `with_tagged_heap`, mints capability
        // tokens, or mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_treesit_parser(values)) }
    }

    /// Allocate a native tree-sitter node with private, GC-traced slots.
    /// Ordinary Lisp records cannot acquire this pseudovector type.
    #[doc(hidden)]
    pub fn make_treesit_node(values: Vec<Value>) -> Self {
        // SAFETY: pure arena allocation (`alloc_treesit_node`); never
        // collects, sweeps, re-enters `with_tagged_heap`, mints capability
        // tokens, or mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_treesit_node(values)) }
    }

    /// Allocate a compiled tree-sitter query with private, GC-traced slots.
    /// Ordinary Lisp records cannot acquire this pseudovector type.
    #[doc(hidden)]
    pub fn make_treesit_compiled_query(values: Vec<Value>) -> Self {
        // SAFETY: pure arena allocation (`alloc_treesit_compiled_query`); never
        // collects, sweeps, re-enters `with_tagged_heap`, mints capability
        // tokens, or mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_treesit_compiled_query(values)) }
    }

    /// Allocate an opaque opened-font pseudovector (`PVEC_FONT`).
    #[doc(hidden)]
    pub fn make_font(data: FontObjectData) -> Self {
        // SAFETY: pure allocation (`alloc_font`); never collects, sweeps,
        // re-enters `with_tagged_heap`, mints capability tokens, or mutates
        // existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_font(data)) }
    }

    /// Allocate an opaque `font-spec` pseudovector (`PVEC_FONT`, 13 fixed slots).
    #[doc(hidden)]
    pub fn make_font_spec(slots: [Value; crate::display_vocab::FontSpecSlot::COUNT]) -> Self {
        // SAFETY: pure arena allocation (`alloc_font_spec`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_font_spec(slots.to_vec())) }
    }

    /// Allocate an empty opaque `font-spec` pseudovector (13 `nil` slots).
    #[doc(hidden)]
    pub fn make_empty_font_spec() -> Self {
        Self::make_font_spec([Value::NIL; crate::display_vocab::FontSpecSlot::COUNT])
    }

    /// Allocate an opaque `font-entity` pseudovector (`PVEC_FONT`, 14 fixed
    /// slots plus typed host identity metadata).
    #[doc(hidden)]
    pub fn make_font_entity(data: FontEntityData) -> Self {
        // SAFETY: pure allocation (`alloc_font_entity`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_font_entity(data)) }
    }

    /// Allocate an empty opaque `font-entity` pseudovector (14 `nil` slots,
    /// empty host metadata).
    #[doc(hidden)]
    pub fn make_empty_font_entity() -> Self {
        Self::make_font_entity(FontEntityData::empty())
    }

    /// Allocate a window-configuration pseudovector (distinct type tag, same
    /// `{header, data}` storage as a record).
    pub fn make_window_configuration(values: Vec<Value>) -> Self {
        // SAFETY: pure arena allocation (`alloc_window_configuration`); never
        // collects, sweeps, re-enters `with_tagged_heap`, mints capability
        // tokens, or mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_window_configuration(values)) }
    }

    /// Allocate a lambda. Converts LambdaData to a Value vector for GC safety.
    pub fn make_lambda(data: LambdaData) -> Self {
        // SAFETY: pure arena allocation (`alloc_lambda_from_data`); never
        // collects, sweeps, re-enters `with_tagged_heap`, mints capability
        // tokens, or mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_lambda_from_data(data)) }
    }

    /// Allocate a lambda from already-validated GNU closure slots.
    pub fn make_lambda_with_slots(slots: Vec<Value>) -> Self {
        // SAFETY: pure arena allocation (`alloc_lambda`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_lambda(slots)) }
    }

    /// Allocate a macro. Converts LambdaData to a Value vector for GC safety.
    pub fn make_macro(data: LambdaData) -> Self {
        // SAFETY: pure arena allocation (`alloc_macro_from_data`); never
        // collects, sweeps, re-enters `with_tagged_heap`, mints capability
        // tokens, or mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_macro_from_data(data)) }
    }

    /// Allocate a hash table.
    pub fn hash_table(test: HashTableTest) -> Self {
        // SAFETY: pure allocation (`alloc_hash_table`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_hash_table(LispHashTable::new(test))) }
    }

    /// Allocate a hash table with options.
    pub fn hash_table_with_options(
        test: HashTableTest,
        size: i64,
        weakness: Option<HashTableWeakness>,
    ) -> Self {
        // SAFETY: pure allocation (`alloc_hash_table`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe {
            with_tagged_heap(|h| {
                h.alloc_hash_table(LispHashTable::new_with_options(test, size, weakness))
            })
        }
    }

    /// Allocate a hash table after validating the Lisp capacity and reserving
    /// all of its backing storage through fallible collection APIs.
    #[doc(hidden)]
    pub fn try_hash_table_with_options(
        test: HashTableTest,
        size: crate::alloc::HashTableSize,
        weakness: Option<HashTableWeakness>,
    ) -> Result<Self, crate::error::Flow> {
        Self::try_make_hash_table(test, size, weakness, None, None)
    }

    /// Allocate a fully-configured hash table in a single heap allocation
    /// (with optional custom `test_name` and `user_test` already attached so
    /// callers never pay a post-allocation `with_hash_table_mut`).
    #[doc(hidden)]
    pub fn try_make_hash_table(
        test: HashTableTest,
        size: crate::alloc::HashTableSize,
        weakness: Option<HashTableWeakness>,
        test_name: Option<SymId>,
        user_test: Option<UserHashTableTest>,
    ) -> Result<Self, crate::error::Flow> {
        use crate::alloc::AllocLen;
        let data = HashTableStorage::try_with_capacity(size)?;
        let mut table = LispHashTable::with_storage(test, size.capacity() as i64, weakness, data);
        if let Some(user_test) = user_test {
            let extra = table.data.extra_mut();
            extra.test_name = test_name;
            extra.user_cmp_function = Some(user_test.cmp_function);
            extra.user_hash_function = Some(user_test.hash_function);
        } else if let Some(name) = test_name
            && name != test.sym_id()
        {
            table.set_test_name(Some(name));
        }
        // SAFETY: pure allocation (`alloc_hash_table`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        Ok(unsafe { with_tagged_heap(|h| h.alloc_hash_table(table)) })
    }

    /// Allocate a GNU-shaped obarray object.
    pub fn obarray(size: usize) -> Self {
        // SAFETY: pure allocation (`alloc_obarray`); never collects, sweeps,
        // re-enters `with_tagged_heap`, mints capability tokens, or mutates
        // existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_obarray(vec![Value::NIL; size])) }
    }

    /// Allocate obarray buckets after validating GNU's size-hint boundary.
    #[doc(hidden)]
    pub fn try_obarray(size: crate::alloc::ObarrayBits) -> Result<Self, crate::error::Flow> {
        use crate::alloc::{AllocLen, reserved_values};
        let mut buckets = reserved_values(size)?;
        buckets.resize(size.capacity(), Value::NIL);
        // SAFETY: pure allocation (`alloc_obarray`); never collects, sweeps,
        // re-enters `with_tagged_heap`, mints capability tokens, or mutates
        // existing payloads.
        Ok(unsafe { with_tagged_heap(|h| h.alloc_obarray(buckets)) })
    }

    /// Allocate a marker.
    pub fn make_marker(data: crate::heap_types::LispMarker) -> Self {
        // SAFETY: pure arena allocation (`alloc_marker`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_marker(data)) }
    }

    /// Allocate an overlay. A fresh object's precedence serial is minted by
    /// the World's heap before the value is published; `Preserved` sources
    /// (observer copies, buffered copies, image loads) keep their identity.
    pub fn make_overlay(init: crate::heap_types::OverlayDataInit) -> Self {
        // SAFETY: pure allocation (`alloc_overlay`); never collects, sweeps,
        // re-enters `with_tagged_heap`, mints capability tokens, or mutates
        // existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_overlay(init)) }
    }

    /// Allocate a buffer reference.
    pub fn make_buffer(id: BufferId) -> Self {
        // SAFETY: looks up or allocates+registers a buffer handle in the
        // heap's handle table; never collects, sweeps, re-enters
        // `with_tagged_heap`, mints capability tokens, or mutates payloads.
        unsafe {
            with_tagged_heap(|h| {
                if let Some(value) = h.buffer_value(id) {
                    value
                } else {
                    let value = h.alloc_buffer(id);
                    h.register_buffer_value(id, value);
                    value
                }
            })
        }
    }

    /// Allocate a window reference.
    pub fn make_window(id: u64) -> Self {
        // SAFETY: looks up or allocates+registers a window handle in the
        // heap's handle table; never collects, sweeps, re-enters
        // `with_tagged_heap`, mints capability tokens, or mutates payloads.
        unsafe {
            with_tagged_heap(|h| {
                if let Some(value) = h.window_value(id) {
                    value
                } else {
                    let value = h.alloc_window(id);
                    h.register_window_value(id, value);
                    value
                }
            })
        }
    }

    /// The window object when the registry still has `id`.
    ///
    /// Unlike [`Self::make_window`], a missing entry returns `None` and does
    /// not allocate or insert.
    pub fn registered_window(id: u64) -> Option<Self> {
        // SAFETY: read-only window-handle registry lookup; never allocates,
        // collects, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates Lisp payloads.
        unsafe { with_tagged_heap(|h| h.window_value(id)) }
    }

    /// Return the frame object for `id`.
    ///
    /// Frame creation ([`Self::mint_frame`]) is the only mint. A missing
    /// registry entry means the frame was reclaimed or never created. This
    /// lookup does not allocate and does not reinsert.
    pub fn make_frame(id: u64) -> Self {
        // SAFETY: read-only frame-handle registry lookup; never allocates,
        // collects, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates Lisp payloads.
        unsafe {
            with_tagged_heap(|h| match h.frame_value(id) {
                Some(value) => value,
                None => {
                    tracing::error!(
                        frame_id = id,
                        "make_frame refused a missing frame id; a missing registry entry means the frame was reclaimed or never existed"
                    );
                    debug_assert!(
                        false,
                        "make_frame({id}) on a missing frame registry entry (reclaimed or never existed)"
                    );
                    Value::NIL
                }
            })
        }
    }

    /// The frame object when the registry still has `id`.
    ///
    /// Unlike [`Self::make_frame`], a missing entry returns `None` and does
    /// not assert. Callers that can observe a deleted id use this so a
    /// reclaimed id never reaches the refusal. A structure that keeps the id
    /// must root the returned object or clear the id at delete.
    pub fn registered_frame(id: u64) -> Option<Self> {
        // SAFETY: read-only frame-handle registry lookup; never allocates,
        // collects, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates Lisp payloads.
        unsafe { with_tagged_heap(|h| h.frame_value(id)) }
    }

    /// Mint the heap object for a frame at the moment the frame is created.
    ///
    /// Idempotent: an id that is already registered returns that object.
    /// [`Self::make_frame`] is the later lookup and never mints.
    pub fn mint_frame(id: u64) -> Self {
        // SAFETY: looks up or allocates+registers a frame handle in the
        // heap's handle table; never collects, sweeps, re-enters
        // `with_tagged_heap`, mints capability tokens, or mutates payloads.
        unsafe {
            with_tagged_heap(|h| {
                if let Some(value) = h.frame_value(id) {
                    return value;
                }
                let value = h.alloc_frame(id);
                h.register_frame_value(id, value);
                value
            })
        }
    }

    /// Allocate a timer reference.
    pub fn make_timer(id: u64) -> Self {
        // SAFETY: looks up or allocates+registers a timer handle in the
        // heap's handle table; never collects, sweeps, re-enters
        // `with_tagged_heap`, mints capability tokens, or mutates payloads.
        unsafe {
            with_tagged_heap(|h| {
                if let Some(value) = h.timer_value(id) {
                    value
                } else {
                    let value = h.alloc_timer(id);
                    h.register_timer_value(id, value);
                    value
                }
            })
        }
    }

    /// Allocate a process reference.
    ///
    /// Returns the same value for the same id (eq-ness) via the process value
    /// cache, exactly like `make_buffer`/`make_timer`.  A process that has
    /// exited is still a process object in GNU (status `exit`/`signal`), so the
    /// cached value is never evicted on `delete-process`.
    pub fn make_process(id: u64) -> Self {
        // SAFETY: looks up or allocates+registers a process handle in the
        // heap's handle table; never collects, sweeps, re-enters
        // `with_tagged_heap`, mints capability tokens, or mutates payloads.
        unsafe {
            with_tagged_heap(|h| {
                if let Some(value) = h.process_value(id) {
                    value
                } else {
                    let value = h.alloc_process(id);
                    h.register_process_value(id, value);
                    value
                }
            })
        }
    }

    /// Allocate a GNU-shaped terminal object.
    pub fn make_terminal(id: u64) -> Self {
        // SAFETY: pure allocation (`alloc_terminal`); never collects, sweeps,
        // re-enters `with_tagged_heap`, mints capability tokens, or mutates
        // existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_terminal(id)) }
    }

    /// Allocate a GNU-shaped xwidget model object.
    pub fn make_xwidget(
        type_: Value,
        title: Value,
        buffer: Value,
        width: i32,
        height: i32,
        xwidget_id: u32,
        webview_id: neovm_display_identity::WebViewId,
    ) -> Self {
        // SAFETY: pure allocation (`alloc_xwidget`); never collects, sweeps,
        // re-enters `with_tagged_heap`, mints capability tokens, or mutates
        // existing payloads.
        unsafe {
            with_tagged_heap(|h| {
                h.alloc_xwidget(type_, title, buffer, width, height, xwidget_id, webview_id)
            })
        }
    }

    /// Allocate a bool-vector of `nbits` bits from `words` (`⌈nbits/64⌉`
    /// of them, GNU's PVEC_BOOL_VECTOR layout). Lisp-level constructors go
    /// through `boolvec`.
    pub fn make_bool_vector(nbits: usize, words: Vec<u64>) -> Self {
        // SAFETY: pure allocation (`alloc_bool_vector`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_bool_vector(nbits, words)) }
    }

    /// Allocate a bool-vector of `nbits` bits directly from a borrowed word
    /// slice, avoiding any temporary `Vec<u64>` for inline (`<= 128`-bit)
    /// bool-vectors.
    #[inline]
    pub(crate) fn make_bool_vector_from_slice(nbits: usize, words: &[u64]) -> Self {
        // SAFETY: pure allocation (`alloc_bool_vector_from_slice`); never
        // collects, sweeps, re-enters `with_tagged_heap`, mints capability
        // tokens, or mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_bool_vector_from_slice(nbits, words)) }
    }

    /// Allocate a GC-managed shader-surface handle wrapping a host surface
    /// id (`neomacs-surface-create`). When the handle becomes unreachable,
    /// the GC sweep queues the id for a best-effort
    /// `DisplayHost::destroy_shader_surface`, so a handle Lisp drops without
    /// an explicit `neomacs-surface-destroy` still frees its GPU objects.
    pub fn make_surface_handle(surface_id: u32) -> Self {
        // SAFETY: pure allocation (`alloc_surface_handle`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_surface_handle(surface_id)) }
    }

    /// Allocate a GC-managed video-session handle. The stable `VideoId` is
    /// destroyed through the display host when Lisp drops the final reference.
    pub fn make_video_handle(video_id: neovm_display_identity::VideoId) -> Self {
        // SAFETY: pure allocation (`alloc_video_handle`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_video_handle(video_id)) }
    }

    /// The native scheduler key inside a thread, mutex or condition variable.
    /// This does not establish registry membership or extend object liveness.
    #[doc(hidden)]
    pub fn threading_handle_id(self) -> Option<u64> {
        use crate::tagged::header::{CondVarObj, MutexObj, ThreadObj};
        let header = self.as_veclike_ptr()?;
        // SAFETY: the observed live vectorlike value owns its initialized
        // header. Each exhaustive tag arm selects the matching concrete
        // layout and copies only its immutable native identity.
        unsafe {
            match (*header).type_tag {
                VecLikeType::Thread => {
                    Some((*(header as *const ThreadObj)).payload.id().native_key())
                }
                VecLikeType::Mutex => Some((*(header as *const MutexObj)).payload.id.native_key()),
                VecLikeType::CondVar => {
                    Some((*(header as *const CondVarObj)).payload.id.native_key())
                }
                VecLikeType::Vector
                | VecLikeType::Bignum
                | VecLikeType::Marker
                | VecLikeType::Overlay
                | VecLikeType::Finalizer
                | VecLikeType::SymbolWithPos
                | VecLikeType::UserPtr
                | VecLikeType::Process
                | VecLikeType::Frame
                | VecLikeType::Window
                | VecLikeType::BoolVector
                | VecLikeType::Buffer
                | VecLikeType::HashTable
                | VecLikeType::Obarray
                | VecLikeType::Terminal
                | VecLikeType::WindowConfiguration
                | VecLikeType::TsParser
                | VecLikeType::TsNode
                | VecLikeType::TsCompiledQuery
                | VecLikeType::Subr
                | VecLikeType::Xwidget
                | VecLikeType::XwidgetView
                | VecLikeType::ModuleFunction
                | VecLikeType::Sqlite
                | VecLikeType::Lambda
                | VecLikeType::CharTable
                | VecLikeType::SubCharTable
                | VecLikeType::Record
                | VecLikeType::Font
                | VecLikeType::FontSpec
                | VecLikeType::FontEntity
                | VecLikeType::Macro
                | VecLikeType::ByteCode
                | VecLikeType::Timer
                | VecLikeType::SurfaceHandle
                | VecLikeType::VideoHandle => None,
            }
        }
    }

    /// GNU `print_vectorlike_unreadable` (`src/print.c:1969-2006`) prints a
    /// thread/mutex/condvar's Lisp string name when set, otherwise its hex
    /// heap pointer (`%p`).
    #[doc(hidden)]
    pub fn threading_handle_print_label(&self) -> Option<ThreadingHandlePrintLabel<'_>> {
        use crate::tagged::header::{CondVarObj, MutexObj, ThreadObj};
        let header = self.as_veclike_ptr()?;
        // SAFETY: `self` keeps the observed vectorlike header live for the
        // duration of this borrow, and each exhaustive tag arm reads only the
        // matching concrete object's immutable name slot or address.
        unsafe {
            match (*header).type_tag {
                VecLikeType::Thread => {
                    let name = (*(header as *const ThreadObj))
                        .payload
                        .children
                        .name
                        .stored();
                    if let Some(str_ptr) = name.as_string_ptr() {
                        Some(ThreadingHandlePrintLabel::Named(&(*str_ptr).data))
                    } else {
                        Some(ThreadingHandlePrintLabel::Address(header as usize))
                    }
                }
                VecLikeType::Mutex => {
                    if let Some(ls) = (*(header as *const MutexObj)).payload.name.as_ref() {
                        Some(ThreadingHandlePrintLabel::Named(ls))
                    } else {
                        Some(ThreadingHandlePrintLabel::Address(header as usize))
                    }
                }
                VecLikeType::CondVar => {
                    if let Some(ls) = (*(header as *const CondVarObj)).payload.name.as_ref() {
                        Some(ThreadingHandlePrintLabel::Named(ls))
                    } else {
                        Some(ThreadingHandlePrintLabel::Address(header as usize))
                    }
                }
                VecLikeType::Vector
                | VecLikeType::Bignum
                | VecLikeType::Marker
                | VecLikeType::Overlay
                | VecLikeType::Finalizer
                | VecLikeType::SymbolWithPos
                | VecLikeType::UserPtr
                | VecLikeType::Process
                | VecLikeType::Frame
                | VecLikeType::Window
                | VecLikeType::BoolVector
                | VecLikeType::Buffer
                | VecLikeType::HashTable
                | VecLikeType::Obarray
                | VecLikeType::Terminal
                | VecLikeType::WindowConfiguration
                | VecLikeType::TsParser
                | VecLikeType::TsNode
                | VecLikeType::TsCompiledQuery
                | VecLikeType::Subr
                | VecLikeType::Xwidget
                | VecLikeType::XwidgetView
                | VecLikeType::ModuleFunction
                | VecLikeType::Sqlite
                | VecLikeType::Lambda
                | VecLikeType::CharTable
                | VecLikeType::SubCharTable
                | VecLikeType::Record
                | VecLikeType::Font
                | VecLikeType::FontSpec
                | VecLikeType::FontEntity
                | VecLikeType::Macro
                | VecLikeType::ByteCode
                | VecLikeType::Timer
                | VecLikeType::SurfaceHandle
                | VecLikeType::VideoHandle => None,
            }
        }
    }

    /// Allocate an opaque SQLite database or statement object.
    #[doc(hidden)]
    pub fn make_sqlite(id: i64, kind: crate::tagged::header::SqliteObjKind) -> Self {
        // SAFETY: pure allocation (`alloc_sqlite_with_kind`); never collects,
        // sweeps, re-enters `with_tagged_heap`, mints capability tokens, or
        // mutates existing payloads.
        unsafe { with_tagged_heap(|h| h.alloc_sqlite_with_kind(id, kind)) }
    }

    // -- Veclike accessor helpers --

    /// Check if this is a lambda.
    #[inline]
    pub fn is_lambda(self) -> bool {
        self.veclike_type() == Some(VecLikeType::Lambda)
    }

    /// Check if this is a macro.
    #[inline]
    pub fn is_macro(self) -> bool {
        self.veclike_type() == Some(VecLikeType::Macro)
    }

    /// Check if this is a bytecode function.
    #[inline(always)]
    pub fn is_bytecode(self) -> bool {
        self.veclike_type() == Some(VecLikeType::ByteCode)
    }

    /// Check if this is a buffer.
    #[inline]
    pub fn is_buffer(self) -> bool {
        self.veclike_type() == Some(VecLikeType::Buffer)
    }

    /// Check if this is a window.
    #[inline]
    pub fn is_window(self) -> bool {
        self.veclike_type() == Some(VecLikeType::Window)
    }

    /// Check if this is a frame.
    #[inline]
    pub fn is_frame(self) -> bool {
        self.veclike_type() == Some(VecLikeType::Frame)
    }

    /// Check if this is a timer.
    #[inline]
    pub(crate) fn is_timer(self) -> bool {
        self.veclike_type() == Some(VecLikeType::Timer)
    }

    /// Check if this is a process.
    #[inline]
    pub fn is_process(self) -> bool {
        self.veclike_type() == Some(VecLikeType::Process)
    }

    /// Check if this is a marker.
    #[inline]
    pub fn is_marker(self) -> bool {
        self.veclike_type() == Some(VecLikeType::Marker)
    }

    /// Check if this is an overlay.
    #[inline]
    pub fn is_overlay(self) -> bool {
        self.veclike_type() == Some(VecLikeType::Overlay)
    }

    /// Check if this is a terminal handle.
    #[inline]
    pub fn is_terminal(self) -> bool {
        self.veclike_type() == Some(VecLikeType::Terminal)
    }

    /// Check if this is an xwidget.
    #[inline]
    pub fn is_xwidget(self) -> bool {
        self.veclike_type() == Some(VecLikeType::Xwidget)
    }

    /// Check if this is an xwidget view.
    #[inline]
    pub fn is_xwidget_view(self) -> bool {
        self.veclike_type() == Some(VecLikeType::XwidgetView)
    }

    /// Check if this is a GC-managed shader-surface handle.
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn is_surface_handle(self) -> bool {
        self.veclike_type() == Some(VecLikeType::SurfaceHandle)
    }

    /// Check if this is a GC-managed video-session handle.
    #[inline]
    pub fn is_video_handle(self) -> bool {
        self.veclike_type() == Some(VecLikeType::VideoHandle)
    }

    // -- Data accessors for heap types --

    /// Get an owned copy of the string contents.
    pub fn as_str_owned(self) -> Option<String> {
        self.as_utf8_str().map(|s| s.to_owned())
    }

    /// Get an owned, lossily-decoded `String` view of a Lisp string: valid
    /// Unicode (including real Private-Use glyphs) is preserved exactly, while
    /// raw eight-bit bytes become U+FFFD. Test-only convenience; production code
    /// uses `as_lisp_string` for byte-faithful access.
    pub fn as_runtime_string_owned(self) -> Option<String> {
        self.as_lisp_string()
            .map(|string| crate::emacs_char::to_utf8_lossy(string.as_bytes()))
    }

    /// Borrow the `LispString` for a string value, for no longer than the
    /// `Value` place it was read from.
    ///
    /// # What the lifetime does and does not say (DIVERGENCES.md 163, 167)
    ///
    /// The referent lives in a mark-sweep, partly-concurrent heap. When the
    /// collector reclaims the object, `sweep_range` runs `drop_in_place`,
    /// which frees the byte buffer. Until 167 this function returned
    /// `&'static LispString` at ~500 production sites, which told the borrow
    /// checker the referent outlives the process and so opted every one of
    /// them out of the check it would otherwise run. It is `&self` now, so a
    /// borrow that ESCAPES its `Value` -- returned from a closure that owns
    /// the value, parked in a `'static` field, handed out of the function that
    /// read it -- is a compile error. That cost 20 of them, and every one was
    /// either a temporary or a genuine escape.
    ///
    /// It is NOT the safepoint property: a `Value` local can outlive a
    /// safepoint and still be unrooted, so keeping the place alive is not
    /// keeping the object alive. Two rules are what make the surviving borrows
    /// sound, and they are the ones to check before adding another:
    ///
    /// 1. **Rooting.** A value need only be rooted before the next SAFEPOINT,
    ///    not the next allocation (`tagged/CONCURRENT_GC.md`, "precise-rooting
    ///    precondition"). A subr's own arguments are rooted for the whole
    ///    call by the backtrace frame `apply_internal` pushes — GNU roots the
    ///    same thing by name in `mark_specpdl`'s `SPECPDL_BACKTRACE` arm
    ///    (`src/eval.c`) — so `args[i].as_lisp_string()` cannot be collected
    ///    out from under the borrow.
    /// 2. **Relocation.** `LispString::mutate_bytes` can move the payload, so
    ///    a live borrow is also invalidated by `aset` on the same string with
    ///    no collection involved. GNU has the identical hazard and is
    ///    explicit about it: `compact_small_strings` relocates small string
    ///    data on every GC, which is what `pin_string` exists for.
    ///
    /// Prefer [`Value::lisp_string_in`] / `Context::lisp_string` when either
    /// rule is in doubt: the borrow they return is tied to a shared borrow of
    /// the heap, and every safepoint in this engine needs `&mut Context`, so
    /// holding one across a safepoint is a BORROW ERROR instead of a review
    /// question.
    ///
    /// The escape property is a compile-time one, so this is the only place it
    /// can be pinned. Restoring the `&'static` return type makes this doctest
    /// stop failing, which is the red measurement for 167:
    ///
    /// ```compile_fail,E0515
    /// use neovm_value::heap_types::LispString;
    /// use neovm_value::value::Value;
    ///
    /// // A borrow of a heap string cannot outlive the `Value` it was read
    /// // from: the collector is free to take the object the moment nothing
    /// // roots it, and a `Value` on the Rust stack roots nothing.
    /// fn escapes(value: Value) -> Option<&'static LispString> {
    ///     value.as_lisp_string()
    /// }
    /// ```
    pub fn as_lisp_string(&self) -> Option<&LispString> {
        // SAFETY: the anchor is `self` -- the returned borrow is tied to the
        // `Value` place it was read from, which is the strongest claim this
        // function is entitled to make.
        unsafe { self.as_lisp_string_reanchored() }
    }

    /// Borrow the `LispString` with an anchor this function cannot check.
    ///
    /// [`Value::as_lisp_string`] ties its result to the `Value` PLACE it was
    /// read from. That is the honest thing to say about a `Copy` word pointing
    /// into a mark-sweep heap, and it is what turns "is this borrow held
    /// across a safepoint" from a review question into a compile question,
    /// because every safepoint in this engine needs `&mut Context`.
    ///
    /// Three callers need to anchor the borrow somewhere ELSE. Each is listed
    /// here, and the list is the point of the function:
    ///
    /// * [`Value::as_lisp_string`] itself, anchored to `&self`.
    /// * [`Value::lisp_string_in`], anchored to a shared borrow of the heap --
    ///   a STRONGER anchor than the place, and the one that makes holding the
    ///   borrow across a safepoint a borrow error.
    /// * [`Value::closure_docstring`], anchored to the closure the docstring
    ///   slot belongs to.
    ///
    /// # Safety
    ///
    /// The caller must name the anchor the returned borrow is tied to, and
    /// that anchor must keep the string object alive for all of it. This is
    /// the only remaining launderer of a heap borrow's lifetime in `Value`
    /// (DIVERGENCES.md 167); a fourth call site is an argument to be had, not
    /// an edit to be made.
    #[inline]
    unsafe fn as_lisp_string_reanchored<'a>(self) -> Option<&'a LispString> {
        self.as_string_ptr().map(|p| {
            let string = unsafe { &(*p).data };
            if string.is_reclaimed() {
                reclaimed_string_borrowed(p);
            }
            string
        })
    }

    /// Borrow the `LispString` for as long as the collector provably cannot
    /// run — the honest sibling of [`Value::as_lisp_string`].
    ///
    /// The returned borrow is tied to `heap`. Every GC safepoint in this
    /// engine (`Context::gc_safe_point`, `eval_sub`, `apply_internal`, the
    /// bytecode branch poll, and the `garbage-collect` subr) reaches
    /// collection through a `&mut Context` that owns the heap, so the borrow
    /// checker rejects any attempt to hold this reference across one. That is
    /// the whole point: the type system already models "the collector may run
    /// here", and it spells it `&mut`.
    ///
    /// This does NOT cover a `Value` parked in a `Vec`/`HashMap`/struct field
    /// — a `Copy` word with no borrow to track. Those need an explicit root
    /// (DIVERGENCES.md 161/162's `InFlightRoots`), not a lifetime.
    #[inline]
    pub fn lisp_string_in<'h>(self, _heap: HeapRef<'h>) -> Option<&'h LispString> {
        // SAFETY: the anchor is `heap`. Reaching a collection, teardown, or
        // bulk replacement needs `&mut Context` / `&mut TaggedHeap` / `&mut HeapMut`,
        // so this borrow cannot coexist with one.
        unsafe { self.as_lisp_string_reanchored() }
    }

    /// [`Value::lisp_string_in`] with GNU's `CHECK_STRING` signal — the
    /// field-precise sibling of `Context::expect_lisp_string`, and the answer
    /// to the one false positive that accessor is measured to have.
    ///
    /// `Context::expect_lisp_string` takes `&self` on the WHOLE `Context`, so
    /// its borrow blocks a safepoint (which is the entire point — every
    /// safepoint in this engine is a `&mut Context` method) but it also blocks
    /// `&mut ctx.buffers`, `&mut ctx.treesit` and every other disjoint field,
    /// none of which can reach a safepoint. Naming the heap directly is
    /// strictly more precise and gives up nothing:
    ///
    /// * `&mut *ctx` — still `E0502`, because a borrow of `ctx.tagged_heap`
    ///   conflicts with a mutable borrow of the whole struct. The collector
    ///   still cannot run while this borrow lives.
    /// * `&mut ctx.buffers` — now allowed, because the borrow checker knows
    ///   the two fields are disjoint.
    ///
    /// Use this where a site must mutate one field while reading a string;
    /// use `Context::expect_lisp_string` everywhere else, since it reads
    /// better and the extra strictness costs nothing at a site that does not
    /// need it. DIVERGENCES.md 175 §5 measured the false positive
    /// (`builtins/treesit.rs`, `E0502` ×3 on `eval.buffers`), and 185 §2 is
    /// this.
    #[inline]
    pub fn expect_lisp_string_in<'h>(self, heap: HeapRef<'h>) -> Result<&'h LispString, Flow> {
        self.lisp_string_in(heap).ok_or_else(|| {
            signal(
                crate::error::LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), self],
            )
        })
    }

    /// Check if a string is multibyte.
    pub fn string_is_multibyte(self) -> bool {
        self.as_lisp_string().is_some_and(|s| s.is_multibyte())
    }

    /// Get the closure slot vector for a Lambda or Macro.
    ///
    /// Tied to this `Value` place. A later collection does not conflict with
    /// this borrow.
    pub fn closure_slots(&self) -> Option<&LispValueSlice> {
        let header = self.as_veclike_ptr()?;
        match unsafe { (*header).type_tag } {
            VecLikeType::Lambda => {
                let ptr = header as *const LambdaObj;
                Some(unsafe { (*ptr).data.as_value_slice() })
            }
            VecLikeType::Macro => {
                let ptr = header as *const MacroObj;
                Some(unsafe { (*ptr).data.as_value_slice() })
            }
            _ => None,
        }
    }

    /// Replace the entire closure slot vector through the centralized write path.
    pub fn replace_closure_slots(self, slots: Vec<Value>) -> bool {
        mutate::replace_closure_slots(self, slots)
    }

    fn closure_parsed_params_cell(self) -> Option<&'static OnceLock<LambdaParams>> {
        let header = self.as_veclike_ptr()?;
        match unsafe { (*header).type_tag } {
            VecLikeType::Lambda => {
                let ptr = header as *const LambdaObj;
                Some(unsafe { &(*ptr).parsed_params })
            }
            VecLikeType::Macro => {
                let ptr = header as *const MacroObj;
                Some(unsafe { &(*ptr).parsed_params })
            }
            _ => None,
        }
    }

    pub fn closure_slot(self, index: usize) -> Option<Value> {
        self.closure_slots().and_then(|slots| slots.get(index))
    }

    /// Parsed parameter list.
    ///
    /// Tied to this `Value` place. A later collection does not conflict with
    /// this borrow.
    pub fn closure_params(&self) -> Option<&LambdaParams> {
        let cell = self.closure_parsed_params_cell()?;
        Some(cell.get_or_init(|| {
            let arglist = self.closure_slot(CLOSURE_ARGLIST).unwrap_or(Value::NIL);
            parse_lambda_params_from_value(&arglist)
                .unwrap_or_else(|_| LambdaParams::simple(vec![]))
        }))
    }

    pub fn closure_body_value(self) -> Option<Value> {
        self.closure_slot(CLOSURE_CODE)
    }

    pub fn closure_env(self) -> Option<Option<Value>> {
        self.closure_slot(CLOSURE_CONSTANTS)
            .map(|env| (!env.is_nil()).then_some(env))
    }

    pub fn closure_doc_value(self) -> Option<Value> {
        self.closure_slot(CLOSURE_DOC_STRING)
    }

    pub fn closure_doc_form(self) -> Option<Option<Value>> {
        self.closure_doc_value().map(|doc| {
            if doc.is_nil() || doc.is_string() {
                None
            } else {
                Some(doc)
            }
        })
    }

    pub fn closure_docstring(&self) -> Option<Option<&LispString>> {
        self.closure_doc_value().map(|doc| {
            if doc.is_string() {
                // SAFETY: the anchor is `self`. `doc` is this closure's own
                // CLOSURE_DOC_STRING slot, so the string is reachable from the
                // closure and outlives it only if the closure does; tying the
                // borrow to `&self` says exactly that. The `doc` local is a
                // copy of the slot and anchors nothing, which is why the safe
                // accessor cannot express it.
                unsafe { doc.as_lisp_string_reanchored() }
            } else {
                None
            }
        })
    }

    /// Return GNU's `CLOSURE_INTERACTIVE` slot when it is present.
    ///
    /// Presence, rather than the Lisp truth of the stored value, determines
    /// whether a closure is a command: `(interactive)` stores `nil` in this
    /// slot and is still interactive.  `Option<Value>` represents those two
    /// states without permitting callers to accidentally flatten away a
    /// present `nil` slot.
    pub fn closure_interactive(self) -> Option<Value> {
        self.closure_slot(CLOSURE_INTERACTIVE)
    }

    /// The word a byte-code object's `runtime` field holds (`None` for any
    /// other value): the source identity a compiled closure-source guard
    /// compares (`jit_layout::BYTECODE_RUNTIME_WORD_OFFSET`), 0 on a pdump
    /// stub. Never materializes a stub. The call-target recorder's key.
    #[cfg(feature = "jit")]
    #[inline(always)]
    #[doc(hidden)]
    pub fn bytecode_runtime_word(self) -> Option<usize> {
        if self.veclike_type()? != VecLikeType::ByteCode {
            return None;
        }
        let ptr = (self.bits() & !TAG_MASK) as *const ByteCodeObj;
        // SAFETY: a live byte-code object (the type test above); the field
        // is one word (`Option<Runtime>`'s null niche, asserted in
        // `bytecode::chunk`), read without forming a reference to the
        // function, which a stub has not filled.
        Some(unsafe {
            std::ptr::addr_of!((*ptr).data.runtime)
                .cast::<usize>()
                .read()
        })
    }

    /// Get the buffer ID from a buffer value.
    pub fn as_buffer_id(self) -> Option<BufferId> {
        if self.is_buffer() {
            let ptr = self.as_veclike_ptr().unwrap() as *const BufferObj;
            Some(unsafe { (*ptr).id })
        } else {
            None
        }
    }

    /// Get the window ID from a window value.
    pub fn as_window_id(self) -> Option<u64> {
        if self.is_window() {
            let ptr = self.as_veclike_ptr().unwrap() as *const WindowObj;
            Some(unsafe { (*ptr).id })
        } else {
            None
        }
    }

    /// Get the frame ID from a frame value.
    pub fn as_frame_id(self) -> Option<u64> {
        if self.is_frame() {
            let ptr = self.as_veclike_ptr().unwrap() as *const FrameObj;
            Some(unsafe { (*ptr).id })
        } else {
            None
        }
    }

    /// Get the timer ID from a timer value.
    pub fn as_timer_id(self) -> Option<u64> {
        if self.is_timer() {
            let ptr = self.as_veclike_ptr().unwrap() as *const TimerObj;
            Some(unsafe { (*ptr).id })
        } else {
            None
        }
    }

    /// Get the process ID from a process value.
    pub fn as_process_id(self) -> Option<u64> {
        if self.is_process() {
            let ptr = self.as_veclike_ptr().unwrap() as *const ProcessObj;
            Some(unsafe { (*ptr).id })
        } else {
            None
        }
    }

    /// Get the host surface id from a shader-surface handle value.
    pub fn as_surface_handle(self) -> Option<u32> {
        if self.is_surface_handle() {
            let ptr = self.as_veclike_ptr().unwrap() as *const SurfaceObj;
            Some(unsafe { (*ptr).surface_id })
        } else {
            None
        }
    }

    /// Get the stable protocol id from a video-session handle.
    pub fn as_video_handle(self) -> Option<neovm_display_identity::VideoId> {
        if self.is_video_handle() {
            let ptr = self.as_veclike_ptr().unwrap() as *const VideoObj;
            Some(unsafe { (*ptr).video_id })
        } else {
            None
        }
    }

    /// Get the xwidget payload from an xwidget value.
    ///
    /// Tied to this `Value` place. A later collection does not conflict with
    /// this borrow.
    pub fn as_xwidget(&self) -> Option<&XwidgetObj> {
        if self.is_xwidget() {
            let ptr = self.as_veclike_ptr().unwrap() as *const XwidgetObj;
            Some(unsafe { &*ptr })
        } else {
            None
        }
    }

    /// Mutate xwidget data through the centralized tagged-runtime write path.
    pub fn with_xwidget_mut<R>(self, f: impl FnOnce(&mut XwidgetObj) -> R) -> Option<R> {
        mutate::with_xwidget_mut(self, f)
    }

    /// Get the xwidget-view payload from an xwidget-view value.
    ///
    /// Tied to this `Value` place. A later collection does not conflict with
    /// this borrow.
    pub fn as_xwidget_view(&self) -> Option<&XwidgetViewObj> {
        if self.is_xwidget_view() {
            let ptr = self.as_veclike_ptr().unwrap() as *const XwidgetViewObj;
            Some(unsafe { &*ptr })
        } else {
            None
        }
    }

    /// Get the marker data from a marker value.
    ///
    /// Tied to this `Value` place. A later collection does not conflict with
    /// this borrow.
    pub fn as_marker_data(&self) -> Option<&crate::heap_types::LispMarker> {
        if self.is_marker() {
            let ptr = self.as_veclike_ptr().unwrap() as *const MarkerObj;
            Some(unsafe { &(*ptr).data })
        } else {
            None
        }
    }

    /// Mutate marker data through the centralized tagged-runtime write path.
    pub fn with_marker_data_mut<R>(
        self,
        f: impl FnOnce(&mut crate::heap_types::LispMarker) -> R,
    ) -> Option<R> {
        mutate::with_marker_data_mut(self, f)
    }

    /// Get the overlay data from an overlay value.
    ///
    /// Tied to this `Value` place. A later collection does not conflict with
    /// this borrow.
    pub fn as_overlay_data(&self) -> Option<&crate::heap_types::OverlayData> {
        if self.is_overlay() {
            let ptr = self.as_veclike_ptr().unwrap() as *const OverlayObj;
            Some(unsafe { &(*ptr).data })
        } else {
            None
        }
    }

    /// Mutate overlay data through the centralized tagged-runtime write path.
    pub fn with_overlay_data_mut<R>(
        self,
        f: impl FnOnce(&mut crate::heap_types::OverlayData) -> R,
    ) -> Option<R> {
        mutate::with_overlay_data_mut(self, f)
    }

    /// Get vector elements.
    ///
    /// Tied to this `Value` place. A later collection does not conflict with
    /// this borrow.
    #[inline]
    pub fn as_vector_data(&self) -> Option<&LispValueSlice> {
        let header = self.as_veclike_ptr()?;
        if unsafe { (*header).type_tag } == VecLikeType::Vector {
            let ptr = header as *const VectorObj;
            Some(unsafe { (*ptr).data.as_value_slice() })
        } else {
            None
        }
    }

    /// Mutate vector elements in place through the centralized tagged-runtime write path.
    pub fn with_vector_data_mut<R>(self, f: impl FnOnce(&mut [Value]) -> R) -> Option<R> {
        mutate::with_vector_data_mut(self, f)
    }

    /// Replace the entire contents of a vector value.
    pub fn replace_vector_data(self, values: Vec<Value>) -> bool {
        mutate::replace_vector_data(self, values)
    }

    /// Update a single vector slot through the centralized write path.
    pub fn set_vector_slot(self, index: usize, value: Value) -> bool {
        mutate::set_vector_slot(self, index, value)
    }

    /// Is this a packed bool-vector ([`BoolVectorObj`])? The legacy
    /// tagged-vector encoding answers false; `boolvec::is_bool_vector` asks
    /// about both.
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn is_bool_vector_obj(self) -> bool {
        self.veclike_type() == Some(VecLikeType::BoolVector)
    }

    /// Borrow a packed bool-vector.
    ///
    /// Tied to this `Value` place. A later collection does not conflict with
    /// this borrow.
    #[inline]
    pub fn as_bool_vector_obj(&self) -> Option<&BoolVectorObj> {
        if self.is_bool_vector_obj() {
            let ptr = self.as_veclike_ptr().unwrap() as *const BoolVectorObj;
            Some(unsafe { &*ptr })
        } else {
            None
        }
    }

    /// Mutate packed bits through the centralized collection journal.
    /// Bool-vectors contain no Lisp references and need no GC pointer barrier.
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn with_bool_vector_mut<R>(
        self,
        f: impl FnOnce(&mut crate::tagged::header::BoolVectorMut<'_>) -> R,
    ) -> Option<R> {
        mutate::with_bool_vector_mut(self, f)
    }

    /// Borrow a GNU-shaped char-table object.
    ///
    /// Tied to this `Value` place. A later collection does not conflict with
    /// this borrow.
    pub fn as_char_table_obj(&self) -> Option<&CharTableObj> {
        let header = self.as_veclike_ptr()?;
        if unsafe { (*header).type_tag } == VecLikeType::CharTable {
            let ptr = header as *const CharTableObj;
            Some(unsafe { &*ptr })
        } else {
            None
        }
    }

    /// Write a char-table through its barriered fixed-slot capability.
    /// The closure cannot expose mutable slots or resize the backing.
    pub fn with_char_table_mut<R>(
        self,
        f: impl FnOnce(&mut mutate::CharTableWrite<'_>) -> R,
    ) -> Option<R> {
        mutate::with_char_table_write(self, f)
    }

    /// Borrow a GNU-shaped sub-char-table object.
    ///
    /// Tied to this `Value` place. A later collection does not conflict with
    /// this borrow.
    pub fn as_sub_char_table_obj(&self) -> Option<&SubCharTableObj> {
        let header = self.as_veclike_ptr()?;
        if unsafe { (*header).type_tag } == VecLikeType::SubCharTable {
            let ptr = header as *const SubCharTableObj;
            Some(unsafe { &*ptr })
        } else {
            None
        }
    }

    /// Write an interior node through its barriered fixed-slot capability.
    pub fn with_sub_char_table_mut<R>(
        self,
        f: impl FnOnce(&mut mutate::SubCharTableWrite<'_>) -> R,
    ) -> Option<R> {
        mutate::with_sub_char_table_write(self, f)
    }

    /// Expose GNU's readable char-table slots:
    /// DEFAULT PARENT PURPOSE ASCII CONTENTS[64] EXTRAS...
    pub fn char_table_external_slots(self) -> Option<Vec<Value>> {
        let table = self.as_char_table_obj()?;
        let mut slots = Vec::with_capacity(4 + CHAR_TABLE_TOP_SLOTS + table.extras.len());
        slots.push(table.defalt.get());
        slots.push(table.parent.get());
        slots.push(table.purpose.get());
        slots.push(table.ascii.get());
        slots.extend(table.contents.iter().map(|cell| cell.get()));
        slots.extend_from_slice(table.extras.as_slice());
        Some(slots)
    }

    /// Get record elements.
    ///
    /// Tied to this `Value` place. A later collection does not conflict with
    /// this borrow.
    pub fn as_record_data(&self) -> Option<&LispValueSlice> {
        let header = self.as_veclike_ptr()?;
        if unsafe { (*header).type_tag } == VecLikeType::Record {
            let ptr = header as *const RecordObj;
            Some(unsafe { (*ptr).data.as_value_slice() })
        } else {
            None
        }
    }

    /// Borrow the private GC-traced slots of a native tree-sitter node.
    /// This does not establish backend freshness or parser liveness.
    ///
    /// Tied to this `Value` place. A later collection does not conflict with
    /// this borrow.
    /// Borrow the private GC-traced slots of a native tree-sitter parser.
    ///
    /// Tied to this `Value` place. A later collection does not conflict with
    /// this borrow.
    #[doc(hidden)]
    pub fn as_treesit_parser_data(&self) -> Option<&LispValueSlice> {
        let header = self.as_veclike_ptr()?;
        if unsafe { (*header).type_tag } == VecLikeType::TsParser {
            // SAFETY: TsParser allocations share the RecordObj storage layout,
            // selected here only after checking their intrinsic header tag.
            let ptr = header as *const RecordObj;
            Some(unsafe { (*ptr).data.as_value_slice() })
        } else {
            None
        }
    }

    #[doc(hidden)]
    pub fn as_treesit_node_data(&self) -> Option<&LispValueSlice> {
        let header = self.as_veclike_ptr()?;
        if unsafe { (*header).type_tag } == VecLikeType::TsNode {
            // SAFETY: TsNode allocations share the RecordObj storage layout,
            // selected here only after checking their intrinsic header tag.
            let ptr = header as *const RecordObj;
            Some(unsafe { (*ptr).data.as_value_slice() })
        } else {
            None
        }
    }

    /// Borrow the private GC-traced slots of a compiled tree-sitter query.
    ///
    /// Tied to this `Value` place. A later collection does not conflict with
    /// this borrow.
    #[doc(hidden)]
    pub fn as_treesit_compiled_query_data(&self) -> Option<&LispValueSlice> {
        let header = self.as_veclike_ptr()?;
        if unsafe { (*header).type_tag } == VecLikeType::TsCompiledQuery {
            // SAFETY: TsCompiledQuery allocations share the RecordObj storage
            // layout, selected here only after checking their intrinsic header tag.
            let ptr = header as *const RecordObj;
            Some(unsafe { (*ptr).data.as_value_slice() })
        } else {
            None
        }
    }

    /// Borrow the 13 fixed GC-traced slots of an opaque `font-spec`
    /// pseudovector (`VecLikeType::FontSpec`).
    #[doc(hidden)]
    pub fn as_font_spec_data(&self) -> Option<&LispValueSlice> {
        let header = self.as_veclike_ptr()?;
        if unsafe { (*header).type_tag } == VecLikeType::FontSpec {
            // SAFETY: FontSpec allocations share the RecordObj storage layout,
            // selected here only after checking their intrinsic header tag.
            let ptr = header as *const RecordObj;
            Some(unsafe { (*ptr).data.as_value_slice() })
        } else {
            None
        }
    }

    /// Read one fixed slot of an opaque `font-spec` pseudovector.
    #[inline]
    pub fn font_spec_slot(&self, slot: crate::display_vocab::FontSpecSlot) -> Option<Value> {
        let slots = self.as_font_spec_data()?;
        let index = slot.index();
        (index < slots.len()).then(|| slots.at(index))
    }

    /// Borrow the typed payload of an opaque `font-entity` pseudovector
    /// (`VecLikeType::FontEntity`).
    #[doc(hidden)]
    pub fn as_font_entity_data(&self) -> Option<&FontEntityData> {
        let header = self.as_veclike_ptr()?;
        if unsafe { (*header).type_tag } == VecLikeType::FontEntity {
            // SAFETY: header tag verified as `VecLikeType::FontEntity`.
            let ptr = header as *const FontEntityObj;
            Some(unsafe { &(*ptr).data })
        } else {
            None
        }
    }

    /// Borrow the 14 fixed GC-traced slots of an opaque `font-entity`
    /// pseudovector (`VecLikeType::FontEntity`).
    #[doc(hidden)]
    pub fn as_font_entity_slots(&self) -> Option<&LispValueSlice> {
        Some(self.as_font_entity_data()?.slots.as_value_slice())
    }

    /// Read one fixed slot of an opaque `font-entity` pseudovector.
    #[inline]
    pub fn font_entity_slot(&self, slot: crate::display_vocab::FontEntitySlot) -> Option<Value> {
        let slots = self.as_font_entity_slots()?;
        let index = slot.index();
        (index < slots.len()).then(|| slots.at(index))
    }

    /// Borrow the typed native payload of an opened-font pseudovector.
    ///
    /// Tied to this `Value` place. A later collection does not conflict with
    /// this borrow.
    #[doc(hidden)]
    pub fn as_font_data(&self) -> Option<&FontObjectData> {
        if self.is_font_object() {
            let ptr = self.as_veclike_ptr().unwrap() as *const FontObj;
            Some(unsafe { &(*ptr).data })
        } else {
            None
        }
    }

    /// Replace an opened font-object's extra-property alist (`FONT_EXTRA_INDEX`)
    /// through the GC write barrier.
    #[inline]
    pub fn set_font_extra(self, extra: Value) -> bool {
        mutate::set_font_extra(self, extra)
    }

    /// Borrow the data slots of a window-configuration pseudovector. Distinct
    /// from `as_vector_data`/`as_record_data` so that a window-configuration is
    /// never mistaken for a vector or a record by the type predicates.
    ///
    /// Tied to this `Value` place. A later collection does not conflict with
    /// this borrow.
    pub fn as_window_configuration_data(&self) -> Option<&LispValueSlice> {
        if self.is_window_configuration() {
            let ptr = self.as_veclike_ptr().unwrap() as *const RecordObj;
            Some(unsafe { (*ptr).data.as_value_slice() })
        } else {
            None
        }
    }

    /// Mutate record elements in place through the centralized tagged-runtime write path.
    pub fn with_record_data_mut<R>(self, f: impl FnOnce(&mut [Value]) -> R) -> Option<R> {
        mutate::with_record_data_mut(self, f)
    }

    /// Replace the entire contents of a record value.
    pub fn replace_record_data(self, values: Vec<Value>) -> bool {
        mutate::replace_record_data(self, values)
    }

    /// Update a single record slot through the centralized write path.
    pub fn set_record_slot(self, index: usize, value: Value) -> bool {
        mutate::set_record_slot(self, index, value)
    }

    /// Update a private slot of a native tree-sitter parser
    /// (`VecLikeType::TsParser`) through the GC write barrier.
    #[doc(hidden)]
    pub fn set_treesit_parser_slot(self, index: usize, value: Value) -> bool {
        mutate::set_treesit_parser_slot(self, index, value)
    }

    /// Update a private slot of a compiled tree-sitter query
    /// (`VecLikeType::TsCompiledQuery`), used during pdump load and lazy
    /// post-load query registration.
    #[doc(hidden)]
    pub fn set_treesit_compiled_query_slot(self, index: usize, value: Value) -> bool {
        mutate::set_treesit_compiled_query_slot(self, index, value)
    }

    /// Update a slot of an opaque `font-spec` pseudovector
    /// (`VecLikeType::FontSpec`) through the GC write barrier.
    #[doc(hidden)]
    pub fn set_font_spec_slot(
        self,
        slot: crate::display_vocab::FontSpecSlot,
        value: Value,
    ) -> bool {
        mutate::set_font_spec_slot(self, slot.index(), value)
    }

    /// Update a raw slot index of an opaque `font-spec` pseudovector
    /// (`VecLikeType::FontSpec`) through the GC write barrier (used during
    /// pdump load).
    #[doc(hidden)]
    pub fn set_font_spec_slot_index(self, index: usize, value: Value) -> bool {
        mutate::set_font_spec_slot(self, index, value)
    }

    /// Update a slot of an opaque `font-entity` pseudovector
    /// (`VecLikeType::FontEntity`) through the GC write barrier.
    #[doc(hidden)]
    pub fn set_font_entity_slot(
        self,
        slot: crate::display_vocab::FontEntitySlot,
        value: Value,
    ) -> bool {
        mutate::set_font_entity_slot(self, slot.index(), value)
    }

    /// Update a raw slot index of an opaque `font-entity` pseudovector
    /// (`VecLikeType::FontEntity`) through the GC write barrier (used during
    /// pdump load).
    #[doc(hidden)]
    pub fn set_font_entity_slot_index(self, index: usize, value: Value) -> bool {
        mutate::set_font_entity_slot(self, index, value)
    }

    /// Get hash table reference.
    ///
    /// Tied to this `Value` place. A later collection does not conflict with
    /// this borrow.
    #[inline]
    pub fn as_hash_table(&self) -> Option<&LispHashTable> {
        if self.is_hash_table() {
            let ptr = self.as_veclike_ptr().unwrap() as *mut HashTableObj;
            // Lazy dump hydration happens through the raw pointer BEFORE the
            // shared reference exists; this and `with_hash_table_mut` are the
            // only engine paths to a table, so a pending table can never be
            // observed unhydrated by Lisp. Single predictable branch when
            // already hydrated (the permanent state).
            unsafe {
                if (*ptr).table.needs_hydration() {
                    self.hydrate_hash_table_for_access(ptr);
                }
                Some(&(*ptr).table)
            }
        } else {
            None
        }
    }

    // Keep the generation-aware hydration repair out of the hot accessor:
    // outlining the already-hydrated read adds work to every gethash/puthash.
    #[cold]
    #[inline(never)]
    /// # Safety
    /// `ptr` must point to a live, initialized `HashTableObj` owned by the current heap.
    unsafe fn hydrate_hash_table_for_access(self, ptr: *mut HashTableObj) {
        // A parked structural key without a snapshot can be reconstructed as
        // a fresh heap object. Remember the owner before creating that edge.
        note_heap_write(self, HeapWriteKind::HashTableData);
        // SAFETY: this cold serial path owns the initialized table until
        // hydration completes and the caller publishes its shared reference.
        let _storage_charge = unsafe { crate::tagged::gc::SerialHashTableStorageCharge::new(ptr) };
        // SAFETY: as_hash_table has checked the type and holds no reference
        // to the payload until this pre-publication hydration has completed.
        unsafe { (*ptr).table.hydrate_pending() };
    }

    /// Mutate a hash table through the centralized tagged-runtime write path.
    pub fn with_hash_table_mut<R>(self, f: impl FnOnce(&mut LispHashTable) -> R) -> Option<R> {
        mutate::with_hash_table_mut(self, f)
    }

    /// Base mutation accessor after an immediate inactive Tier-H dispatch.
    ///
    /// # Safety
    /// Tier-H must stay inactive until return. The closure must not invoke
    /// Lisp or collect, and the mode decision must not span a GC safepoint.
    #[inline]
    #[doc(hidden)]
    pub unsafe fn with_hash_table_mut_inactive<R>(
        self,
        f: impl FnOnce(&mut LispHashTable) -> R,
    ) -> Option<R> {
        // SAFETY: the caller supplies the same inactive-mutation contract.
        // Generic mutation meters the verified payload; sealed/typed owners
        // retain the shared unmetered body and their own allocation reporters.
        unsafe { mutate::with_hash_table_mut_inactive_metered(self, f) }
    }

    /// Active mutation accessor for a caller that has already dispatched.
    #[inline]
    #[doc(hidden)]
    pub fn with_hash_table_mut_concurrent<R>(
        self,
        f: impl FnOnce(&mut LispHashTable) -> R,
    ) -> Option<R> {
        mutate::with_hash_table_mut_concurrent(self, f)
    }

    /// Replace the entire contents of a hash table value.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn replace_hash_table(self, table: LispHashTable) -> bool {
        self.with_hash_table_mut(|current| *current = table)
            .is_some()
    }

    /// Borrow a GNU-shaped obarray object.
    pub fn as_obarray_obj(self) -> Option<&'static ObarrayObj> {
        if self.is_obarray() {
            let ptr = self.as_veclike_ptr().unwrap() as *const ObarrayObj;
            Some(unsafe { &*ptr })
        } else {
            None
        }
    }

    /// Mutate a GNU-shaped obarray object.
    pub fn with_obarray_mut<R>(self, f: impl FnOnce(&mut ObarrayObj) -> R) -> Option<R> {
        if !self.is_veclike() {
            return None;
        }
        let raw = (self.bits() & !TAG_MASK) as usize;
        // Acquire the release re-entrancy guard BEFORE reading `(*header).type_tag`
        // so caught re-entry cannot alias an outer `&mut *ptr`.
        let _guard = mutate::HeapMutClosureGuard::enter_object(raw);
        // SAFETY: `is_veclike()` proved `raw` is a live veclike header and `_guard` excludes re-entry.
        if unsafe { mutate::checked_veclike_type_under_guard(raw) } != VecLikeType::Obarray {
            return None;
        }
        // Write barrier — see `with_char_table_mut`. Obarrays are dumped and
        // mutated by `intern`; this chokepoint feeds the GC remembered set.
        mutate::LispCollectionRevision::changed(self);
        let ptr = self.as_veclike_ptr().unwrap() as *mut ObarrayObj;
        note_heap_write(self, HeapWriteKind::ObarrayData);
        // SAFETY: `checked_veclike_type_under_guard` validated `ptr` as a live
        // `ObarrayObj`, and `_guard` excludes re-entry or collection while `&mut *ptr` is live.
        Some(f(unsafe { &mut *ptr }))
    }

    /// TEST-ONLY: mutate bytecode data through the centralized
    /// tagged-runtime write path. Post-publish bytecode is IMMUTABLE in
    /// production — see `mutate::with_bytecode_data_mut_for_test` for the
    /// invariant this gate enforces.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn with_bytecode_data_mut_for_test<R>(
        self,
        f: impl FnOnce(&mut crate::tagged::bytecode::chunk::ByteCodeFunction) -> R,
    ) -> Option<R> {
        mutate::with_bytecode_data_mut_for_test(self, f)
    }

    /// Fixture-only unrestricted string edits through the tagged write path.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_lisp_string_mut<R>(self, f: impl FnOnce(&mut LispString) -> R) -> Option<R> {
        mutate::with_lisp_string_mut(self, f)
    }

    /// Edit only the string's existing byte extent through its write barrier.
    pub fn with_string_bytes_mut<R>(self, f: impl FnOnce(&mut [u8]) -> R) -> Option<R> {
        mutate::with_string_bytes_mut(self, f)
    }

    /// Clear contents without permitting arbitrary backing replacement.
    pub fn clear_string_contents(self) -> bool {
        mutate::clear_string_contents(self)
    }

    /// Pin published bytecode storage without replacing an owned backing.
    pub fn pin_string_immovable(self) -> bool {
        mutate::pin_string_immovable(self)
    }

    /// See [`mutate::set_string_byte_same_char_count`].
    pub fn set_string_byte_same_char_count(self, byte_pos: usize, byte: u8) -> bool {
        mutate::set_string_byte_same_char_count(self, byte_pos, byte)
    }

    // -----------------------------------------------------------------------
    // Phase 1c: HeapRef-anchored payload readers and HeapMut-gated bulk mutators
    //
    // SAFETY INVARIANT FOR ALL `*_in(&self, _heap: HeapRef<'h>)` READERS:
    // Returning `&'h T` tied to `HeapRef<'h>` is sound while:
    // (a) `self` was allocated in the `TaggedHeap` that minted `_heap`
    //     (heap-identity branding is not yet enforced at compile time; see
    //     `tagged::heap_ref`'s "Not yet enforced" section);
    // (b) no collection or sweep runs during `'h`, enforced by `HeapRef<'h>`
    //     holding `&'h TaggedHeap` while collection requires `&mut Context`
    //     / `&mut TaggedHeap` and `with_tagged_heap` is `unsafe fn`;
    // (c) no structural/bulk payload mutation runs during `'h` — Phase 1c.0
    //     provides `*_in(&mut HeapMut)` counterparts, and Phase 1c.1 withdraws
    //     the tokenless bulk mutators;
    // (d) for `&'h LispValueSlice` readers, Phase 1b enforces interior-mutable
    //     `[AtomicTaggedValue]` storage with relaxed atomic loads (no raw
    //     `&[TaggedValue]`), so single-slot atomic stores never alias a live
    //     slice view.
    // -----------------------------------------------------------------------

    /// Borrow the closure slot vector for a Lambda or Macro, anchored to `heap`.
    #[inline]
    pub fn closure_slots_in<'h>(self, _heap: HeapRef<'h>) -> Option<&'h LispValueSlice> {
        let header = self.as_veclike_ptr()?;
        // SAFETY: `header` is a valid veclike header; lifetime `'h` is tied to
        // `_heap` under the Phase 1c `*_in` invariant (a)–(d) above.
        match unsafe { (*header).type_tag } {
            VecLikeType::Lambda => {
                let ptr = header as *const LambdaObj;
                Some(unsafe { (*ptr).data.as_value_slice() })
            }
            VecLikeType::Macro => {
                let ptr = header as *const MacroObj;
                Some(unsafe { (*ptr).data.as_value_slice() })
            }
            _ => None,
        }
    }

    /// Borrow parsed closure parameters, anchored to `heap`.
    #[inline]
    pub fn closure_params_in<'h>(self, _heap: HeapRef<'h>) -> Option<&'h LambdaParams> {
        // SAFETY: `closure_parsed_params_cell` returns the `OnceLock` owned by
        // the closure object; its lifetime is tied to `_heap` under invariant
        // (a)–(c) above.
        let cell = self.closure_parsed_params_cell()?;
        Some(cell.get_or_init(|| {
            let arglist = self.closure_slot(CLOSURE_ARGLIST).unwrap_or(Value::NIL);
            parse_lambda_params_from_value(&arglist)
                .unwrap_or_else(|_| LambdaParams::simple(vec![]))
        }))
    }

    /// Borrow the xwidget payload, anchored to `heap`.
    #[inline]
    pub fn xwidget_in<'h>(self, _heap: HeapRef<'h>) -> Option<&'h XwidgetObj> {
        if self.is_xwidget() {
            let ptr = self.as_veclike_ptr().unwrap() as *const XwidgetObj;
            // SAFETY: `self.is_xwidget()` verified the header tag; `'h` is
            // tied to `_heap` under the Phase 1c `*_in` invariant (a)–(c).
            Some(unsafe { &*ptr })
        } else {
            None
        }
    }

    /// Borrow the xwidget-view payload, anchored to `heap`.
    #[inline]
    pub fn xwidget_view_in<'h>(self, _heap: HeapRef<'h>) -> Option<&'h XwidgetViewObj> {
        if self.is_xwidget_view() {
            let ptr = self.as_veclike_ptr().unwrap() as *const XwidgetViewObj;
            // SAFETY: `self.is_xwidget_view()` verified the header tag; `'h` is
            // tied to `_heap` under the Phase 1c `*_in` invariant (a)–(c).
            Some(unsafe { &*ptr })
        } else {
            None
        }
    }

    /// Borrow marker data, anchored to `heap`.
    #[inline]
    pub fn marker_data_in<'h>(
        self,
        _heap: HeapRef<'h>,
    ) -> Option<&'h crate::heap_types::LispMarker> {
        if self.is_marker() {
            let ptr = self.as_veclike_ptr().unwrap() as *const MarkerObj;
            // SAFETY: `self.is_marker()` verified the header tag; `'h` is tied
            // to `_heap` under the Phase 1c `*_in` invariant (a)–(c).
            Some(unsafe { &(*ptr).data })
        } else {
            None
        }
    }

    /// Borrow overlay data, anchored to `heap`.
    #[inline]
    pub fn overlay_data_in<'h>(
        self,
        _heap: HeapRef<'h>,
    ) -> Option<&'h crate::heap_types::OverlayData> {
        if self.is_overlay() {
            let ptr = self.as_veclike_ptr().unwrap() as *const OverlayObj;
            // SAFETY: `self.is_overlay()` verified the header tag; `'h` is tied
            // to `_heap` under the Phase 1c `*_in` invariant (a)–(c).
            Some(unsafe { &(*ptr).data })
        } else {
            None
        }
    }

    /// Borrow vector elements, anchored to `heap`.
    ///
    /// On an `Owned` vector, a live `&'h LispValueSlice` observes subsequent
    /// single-slot stores (`set_vector_slot`). On a `Mapped` (pdump) vector,
    /// the first single-slot store copy-promotes to a fresh `Owned` buffer;
    /// an earlier `&'h LispValueSlice` stays sound as an immutable snapshot of
    /// the pre-promotion mapped slots, so callers needing post-write values
    /// must re-borrow.
    #[inline]
    pub fn vector_data_in<'h>(self, _heap: HeapRef<'h>) -> Option<&'h LispValueSlice> {
        let header = self.as_veclike_ptr()?;
        // SAFETY: `header` is a valid veclike header; after confirming
        // `VecLikeType::Vector`, `'h` is tied to `_heap` under invariant (a)–(d).
        if unsafe { (*header).type_tag } == VecLikeType::Vector {
            let ptr = header as *const VectorObj;
            Some(unsafe { (*ptr).data.as_value_slice() })
        } else {
            None
        }
    }

    /// Borrow a packed bool-vector, anchored to `heap`.
    #[inline]
    pub fn bool_vector_obj_in<'h>(self, _heap: HeapRef<'h>) -> Option<&'h BoolVectorObj> {
        if self.is_bool_vector_obj() {
            let ptr = self.as_veclike_ptr().unwrap() as *const BoolVectorObj;
            // SAFETY: `self.is_bool_vector_obj()` verified the header tag; `'h`
            // is tied to `_heap` under the Phase 1c `*_in` invariant (a)–(c).
            Some(unsafe { &*ptr })
        } else {
            None
        }
    }

    /// Borrow a GNU-shaped char-table object, anchored to `heap`.
    #[inline]
    pub fn char_table_obj_in<'h>(self, _heap: HeapRef<'h>) -> Option<&'h CharTableObj> {
        let header = self.as_veclike_ptr()?;
        // SAFETY: `header` is a valid veclike header; after confirming
        // `VecLikeType::CharTable`, `'h` is tied to `_heap` under invariant (a)–(c).
        if unsafe { (*header).type_tag } == VecLikeType::CharTable {
            let ptr = header as *const CharTableObj;
            Some(unsafe { &*ptr })
        } else {
            None
        }
    }

    /// Borrow a GNU-shaped sub-char-table object, anchored to `heap`.
    #[inline]
    pub fn sub_char_table_obj_in<'h>(self, _heap: HeapRef<'h>) -> Option<&'h SubCharTableObj> {
        let header = self.as_veclike_ptr()?;
        // SAFETY: `header` is a valid veclike header; after confirming
        // `VecLikeType::SubCharTable`, `'h` is tied to `_heap` under invariant (a)–(c).
        if unsafe { (*header).type_tag } == VecLikeType::SubCharTable {
            let ptr = header as *const SubCharTableObj;
            Some(unsafe { &*ptr })
        } else {
            None
        }
    }

    /// Borrow record elements, anchored to `heap`.
    #[inline]
    pub fn record_data_in<'h>(self, _heap: HeapRef<'h>) -> Option<&'h LispValueSlice> {
        let header = self.as_veclike_ptr()?;
        // SAFETY: `header` is a valid veclike header; after confirming
        // `VecLikeType::Record`, `'h` is tied to `_heap` under invariant (a)–(d).
        if unsafe { (*header).type_tag } == VecLikeType::Record {
            let ptr = header as *const RecordObj;
            Some(unsafe { (*ptr).data.as_value_slice() })
        } else {
            None
        }
    }

    /// Borrow tree-sitter node slots, anchored to `heap`.
    #[inline]
    #[doc(hidden)]
    pub fn treesit_node_data_in<'h>(self, _heap: HeapRef<'h>) -> Option<&'h LispValueSlice> {
        let header = self.as_veclike_ptr()?;
        // SAFETY: `header` is a valid veclike header; after confirming
        // `VecLikeType::TsNode`, `'h` is tied to `_heap` under invariant (a)–(d).
        if unsafe { (*header).type_tag } == VecLikeType::TsNode {
            let ptr = header as *const RecordObj;
            Some(unsafe { (*ptr).data.as_value_slice() })
        } else {
            None
        }
    }

    /// Borrow opened-font pseudovector data, anchored to `heap`.
    #[inline]
    #[doc(hidden)]
    pub fn font_data_in<'h>(self, _heap: HeapRef<'h>) -> Option<&'h FontObjectData> {
        if self.is_font_object() {
            let ptr = self.as_veclike_ptr().unwrap() as *const FontObj;
            // SAFETY: `self.is_font_object()` verified the header tag; `'h` is
            // tied to `_heap` under the Phase 1c `*_in` invariant (a)–(c).
            Some(unsafe { &(*ptr).data })
        } else {
            None
        }
    }

    /// Borrow window-configuration slots, anchored to `heap`.
    #[inline]
    pub fn window_configuration_data_in<'h>(
        self,
        _heap: HeapRef<'h>,
    ) -> Option<&'h LispValueSlice> {
        if self.is_window_configuration() {
            let ptr = self.as_veclike_ptr().unwrap() as *const RecordObj;
            // SAFETY: `self.is_window_configuration()` verified the header tag;
            // `'h` is tied to `_heap` under invariant (a)–(d).
            Some(unsafe { (*ptr).data.as_value_slice() })
        } else {
            None
        }
    }

    /// Borrow a hash table, anchored to `heap`.
    #[inline]
    pub fn hash_table_in<'h>(self, _heap: HeapRef<'h>) -> Option<&'h LispHashTable> {
        if self.is_hash_table() {
            let ptr = self.as_veclike_ptr().unwrap() as *mut HashTableObj;
            // SAFETY: `self.is_hash_table()` verified the header tag; lazy
            // hydration initializes internal buckets once before sharing, and
            // `'h` is tied to `_heap` under invariant (a)–(c).
            unsafe {
                if (*ptr).table.needs_hydration() {
                    self.hydrate_hash_table_for_access(ptr);
                }
                Some(&(*ptr).table)
            }
        } else {
            None
        }
    }

    /// Replace closure slots under exclusive [`HeapMut`] capability.
    #[inline]
    pub fn replace_closure_slots_in(self, _heap: &mut HeapMut<'_>, slots: Vec<Value>) -> bool {
        mutate::replace_closure_slots(self, slots)
    }

    /// Mutate xwidget data under exclusive [`HeapMut`] capability.
    #[inline]
    pub fn with_xwidget_mut_in<R>(
        self,
        _heap: &mut HeapMut<'_>,
        f: impl FnOnce(&mut XwidgetObj) -> R,
    ) -> Option<R> {
        mutate::with_xwidget_mut(self, f)
    }

    /// Mutate xwidget-view data under exclusive [`HeapMut`] capability.
    #[inline]
    pub fn with_xwidget_view_mut_in<R>(
        self,
        _heap: &mut HeapMut<'_>,
        f: impl FnOnce(&mut XwidgetViewObj) -> R,
    ) -> Option<R> {
        mutate::with_xwidget_view_mut(self, f)
    }

    /// Mutate marker data under exclusive [`HeapMut`] capability.
    #[inline]
    pub fn with_marker_data_mut_in<R>(
        self,
        _heap: &mut HeapMut<'_>,
        f: impl FnOnce(&mut crate::heap_types::LispMarker) -> R,
    ) -> Option<R> {
        mutate::with_marker_data_mut(self, f)
    }

    /// Mutate overlay data under exclusive [`HeapMut`] capability.
    #[inline]
    pub fn with_overlay_data_mut_in<R>(
        self,
        _heap: &mut HeapMut<'_>,
        f: impl FnOnce(&mut crate::heap_types::OverlayData) -> R,
    ) -> Option<R> {
        mutate::with_overlay_data_mut(self, f)
    }

    /// Mutate vector elements in place under exclusive [`HeapMut`] capability.
    #[inline]
    pub fn with_vector_data_mut_in<R>(
        self,
        _heap: &mut HeapMut<'_>,
        f: impl FnOnce(&mut [Value]) -> R,
    ) -> Option<R> {
        mutate::with_vector_data_mut(self, f)
    }

    /// Replace vector elements under exclusive [`HeapMut`] capability.
    #[inline]
    pub fn replace_vector_data_in(self, _heap: &mut HeapMut<'_>, values: Vec<Value>) -> bool {
        mutate::replace_vector_data(self, values)
    }

    /// Mutate char-table slots under exclusive [`HeapMut`] capability.
    #[inline]
    pub fn with_char_table_mut_in<R>(
        self,
        _heap: &mut HeapMut<'_>,
        f: impl FnOnce(&mut mutate::CharTableWrite<'_>) -> R,
    ) -> Option<R> {
        mutate::with_char_table_write(self, f)
    }

    /// Mutate sub-char-table slots under exclusive [`HeapMut`] capability.
    #[inline]
    pub fn with_sub_char_table_mut_in<R>(
        self,
        _heap: &mut HeapMut<'_>,
        f: impl FnOnce(&mut mutate::SubCharTableWrite<'_>) -> R,
    ) -> Option<R> {
        mutate::with_sub_char_table_write(self, f)
    }

    /// Mutate record elements in place under exclusive [`HeapMut`] capability.
    #[inline]
    pub fn with_record_data_mut_in<R>(
        self,
        _heap: &mut HeapMut<'_>,
        f: impl FnOnce(&mut [Value]) -> R,
    ) -> Option<R> {
        mutate::with_record_data_mut(self, f)
    }

    /// Replace record elements under exclusive [`HeapMut`] capability.
    #[inline]
    pub fn replace_record_data_in(self, _heap: &mut HeapMut<'_>, values: Vec<Value>) -> bool {
        mutate::replace_record_data(self, values)
    }

    /// Mutate a hash table under exclusive [`HeapMut`] capability.
    #[inline]
    pub fn with_hash_table_mut_in<R>(
        self,
        _heap: &mut HeapMut<'_>,
        f: impl FnOnce(&mut LispHashTable) -> R,
    ) -> Option<R> {
        mutate::with_hash_table_mut(self, f)
    }

    /// Mutate an obarray under exclusive [`HeapMut`] capability.
    #[inline]
    pub fn with_obarray_mut_in<R>(
        self,
        _heap: &mut HeapMut<'_>,
        f: impl FnOnce(&mut ObarrayObj) -> R,
    ) -> Option<R> {
        self.with_obarray_mut(f)
    }

    /// Fixture-only string edits under exclusive [`HeapMut`] capability.
    #[inline]
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_lisp_string_mut_in<R>(
        self,
        _heap: &mut HeapMut<'_>,
        f: impl FnOnce(&mut LispString) -> R,
    ) -> Option<R> {
        mutate::with_lisp_string_mut(self, f)
    }

    /// Edit string bytes in place under exclusive [`HeapMut`] capability.
    #[inline]
    pub fn with_string_bytes_mut_in<R>(
        self,
        _heap: &mut HeapMut<'_>,
        f: impl FnOnce(&mut [u8]) -> R,
    ) -> Option<R> {
        mutate::with_string_bytes_mut(self, f)
    }

    /// Clear string contents under exclusive [`HeapMut`] capability.
    #[inline]
    pub fn clear_string_contents_in(self, _heap: &mut HeapMut<'_>) -> bool {
        mutate::clear_string_contents(self)
    }

    /// Clear string intervals under exclusive [`HeapMut`] capability.
    #[inline]
    pub fn clear_string_intervals_in(self, _heap: &mut HeapMut<'_>) -> bool {
        mutate::clear_string_intervals(self)
    }

    /// Convert to hash key based on the hash table test.
    pub fn to_hash_key(&self, test: &HashTableTest) -> HashKey {
        match test {
            HashTableTest::Eq => self.to_eq_key(),
            HashTableTest::Eql => self.to_eql_key(),
            HashTableTest::Equal => self.to_equal_key(),
        }
    }

    /// Convert to hash key with optional symbol-with-pos transparency.
    pub fn to_hash_key_swp(&self, test: &HashTableTest, symbols_with_pos_enabled: bool) -> HashKey {
        match test {
            HashTableTest::Eq => self.to_eq_key_swp(symbols_with_pos_enabled),
            HashTableTest::Eql => self.to_eql_key_swp(symbols_with_pos_enabled),
            HashTableTest::Equal => self.to_equal_key_swp(symbols_with_pos_enabled),
        }
    }

    /// Structural `equal` key with a hard node budget.
    ///
    /// See [`Self::to_equal_key_depth_budgeted`]: the walk emits
    /// [`TRUNCATED_KEY_CYCLE`] once `max_nodes` key nodes have been built.
    pub fn to_equal_key_bounded(
        &self,
        max_nodes: usize,
        symbols_with_pos_enabled: bool,
    ) -> HashKey {
        let mut budget = max_nodes;
        self.to_equal_key_depth_budgeted(
            0,
            &mut EqualKeySeen::new(),
            symbols_with_pos_enabled,
            &mut budget,
        )
    }

    /// The materialized key filed beside a new entry of a table with `test`.
    ///
    /// An equal table decides membership with `equal_value_hash` plus a live
    /// `equal`; the stored key exists for iteration, dumping and switch
    /// plans.  It is therefore budgeted: a shared DAG can otherwise unfold
    /// into an exponential key tree at insertion.  Exact-key consumers reject
    /// a truncated key, and every ordinary key is unchanged.
    pub fn to_hash_key_for_insert(
        self,
        test: HashTableTest,
        symbols_with_pos_enabled: bool,
    ) -> HashKey {
        match test {
            HashTableTest::Equal => {
                self.to_equal_key_bounded(EQUAL_KEY_NODE_BUDGET, symbols_with_pos_enabled)
            }
            HashTableTest::Eq | HashTableTest::Eql => {
                self.to_hash_key_swp(&test, symbols_with_pos_enabled)
            }
        }
    }

    /// EQ hash key with optional symbol-with-pos transparency.
    pub(crate) fn to_eq_key_swp(&self, symbols_with_pos_enabled: bool) -> HashKey {
        if symbols_with_pos_enabled && self.is_symbol_with_pos() {
            let sym = self.as_symbol_with_pos_sym().unwrap();
            return sym.to_eq_key();
        }
        self.to_eq_key()
    }

    /// EQL hash key with optional symbol-with-pos transparency.
    pub(crate) fn to_eql_key_swp(&self, symbols_with_pos_enabled: bool) -> HashKey {
        if symbols_with_pos_enabled && self.is_symbol_with_pos() {
            let sym = self.as_symbol_with_pos_sym().unwrap();
            return sym.to_eql_key();
        }
        self.to_eql_key()
    }

    #[doc(hidden)]
    pub fn to_eq_key(self) -> HashKey {
        match self.kind() {
            ValueKind::Nil => HashKey::Nil,
            ValueKind::T => HashKey::True,
            ValueKind::Fixnum(n) => HashKey::Int(n),
            ValueKind::Float => {
                // For eq, each float allocation is unique (pointer identity)
                HashKey::Ptr(self.bits())
            }
            ValueKind::Symbol(id) => HashKey::Symbol(id),
            // Static subrs: use bit pattern identity (each SymId
            // encodes to a unique immediate value).
            ValueKind::Subr(_) => HashKey::Ptr(self.bits()),
            // All heap types: use pointer identity
            ValueKind::Cons | ValueKind::String | ValueKind::Veclike(_) => {
                HashKey::Ptr(self.bits())
            }
            // `Qunbound` collapses to its unique bit pattern — two
            // UNBOUND values are `eq`. Ordinary Lisp code should
            // never stash `Qunbound` in a hash table; this arm
            // exists only so the match stays exhaustive.
            ValueKind::Unbound | ValueKind::Unknown => HashKey::Ptr(self.bits()),
        }
    }

    fn to_eql_key(self) -> HashKey {
        match self.kind() {
            ValueKind::Fixnum(n) => HashKey::Int(n),
            ValueKind::Float => HashKey::Float(self.xfloat().to_bits()),
            // Bignums are `eql` (and `equal`) by value, not by heap address.
            ValueKind::Veclike(VecLikeType::Bignum) => self.bignum_hash_key(),
            _ => self.to_eq_key(),
        }
    }

    /// Build a value-based [`HashKey`] for a bignum from its canonical
    /// two's-complement little-endian limbs. Falls back to pointer identity
    /// only if the value is somehow not a bignum.
    fn bignum_hash_key(&self) -> HashKey {
        match self.as_bignum() {
            Some(bignum) => {
                HashKey::Bignum(bignum.to_twos_complement_limbs_asc().into_boxed_slice())
            }
            None => self.to_eq_key(),
        }
    }

    fn to_equal_key(self) -> HashKey {
        let mut seen = EqualKeySeen::new();
        self.to_equal_key_depth_swp(0, &mut seen, false)
    }

    fn to_equal_key_swp(self, symbols_with_pos_enabled: bool) -> HashKey {
        let mut seen = EqualKeySeen::new();
        self.to_equal_key_depth_swp(0, &mut seen, symbols_with_pos_enabled)
    }

    #[doc(hidden)]
    pub fn to_equal_key_depth_swp(
        self,
        depth: usize,
        seen: &mut EqualKeySeen,
        symbols_with_pos_enabled: bool,
    ) -> HashKey {
        let mut budget = usize::MAX;
        self.to_equal_key_depth_budgeted(depth, seen, symbols_with_pos_enabled, &mut budget)
    }

    /// Equal-hash of one cons, walking the cdr spine at `depth`.
    ///
    /// GNU `equal` does not count list length as nesting. This walk keeps
    /// the stored key aligned with `PartialEq` for an acyclic list of one
    /// shape: a tail past depth 200 used to become a pointer key, so two
    /// long equal lists hashed apart. Two values can still be `equal` and
    /// hash apart when their cycle shapes differ.
    /// Each cons still spends one budget node. Cars and the non-cons tail
    /// are hashed at `depth + 1`.
    fn equal_cons_key(
        self,
        depth: usize,
        seen: &mut EqualKeySeen,
        symbols_with_pos_enabled: bool,
        budget: &mut usize,
    ) -> HashKey {
        let seen_start = seen.len();
        let cars_start = seen.cars_len();
        let mut tail = self;
        let mut first = true;
        let terminal = loop {
            if !tail.is_cons() {
                break tail.to_equal_key_depth_budgeted(
                    depth + 1,
                    seen,
                    symbols_with_pos_enabled,
                    budget,
                );
            }
            if !first {
                if *budget == 0 {
                    break HashKey::Cycle(TRUNCATED_KEY_CYCLE);
                }
                *budget -= 1;
            }
            first = false;
            let ptr = tail.bits();
            if let Some(index) = seen.index_of(ptr) {
                break HashKey::Cycle(index);
            }
            seen.push(ptr);
            let car_key = tail.cons_car().to_equal_key_depth_budgeted(
                depth + 1,
                seen,
                symbols_with_pos_enabled,
                budget,
            );
            seen.push_car(car_key);
            tail = tail.cons_cdr();
        };
        seen.truncate(seen_start);
        let mut key = terminal;
        while seen.cars_len() > cars_start {
            let car_key = seen.pop_car().expect("cons car key");
            key = HashKey::EqualCons(Box::new(car_key), Box::new(key));
        }
        key
    }

    /// [`Self::to_equal_key_depth_swp`] with a hard node budget.
    ///
    /// A structural key unfolds a DAG into a tree, so its size is exponential
    /// in depth even though the object graph is small.  GNU bounds its equal
    /// hash (`SXHASH_MAX_DEPTH`/`SXHASH_MAX_LEN`); the stored key used for
    /// iteration, dumping and switch plans had no such bound, so a 30-level
    /// shared pair of conses expands to 2^30 key nodes.  Once `budget` is
    /// exhausted the walk emits [`TRUNCATED_KEY_CYCLE`], which exact-key
    /// consumers (the switch plan) reject.  Equal-table membership is decided
    /// by `equal_value_hash` plus a live `equal`, so truncation cannot change
    /// a lookup answer.
    #[doc(hidden)]
    pub fn to_equal_key_depth_budgeted(
        self,
        depth: usize,
        seen: &mut EqualKeySeen,
        symbols_with_pos_enabled: bool,
        budget: &mut usize,
    ) -> HashKey {
        if depth > 200 {
            return self.to_eq_key();
        }
        if *budget == 0 {
            return HashKey::Cycle(TRUNCATED_KEY_CYCLE);
        }
        *budget -= 1;
        match self.kind() {
            ValueKind::Nil => HashKey::Nil,
            ValueKind::T => HashKey::True,
            ValueKind::Fixnum(n) => HashKey::Int(n),
            ValueKind::Float => HashKey::Float(self.xfloat().to_bits()),
            // Bignums are `equal` by value, not by heap address.
            ValueKind::Veclike(VecLikeType::Bignum) => self.bignum_hash_key(),
            ValueKind::Symbol(id) => HashKey::Symbol(id),
            ValueKind::Veclike(VecLikeType::SymbolWithPos) => {
                let swp = self.as_symbol_with_pos().unwrap();
                if symbols_with_pos_enabled {
                    return swp.sym.to_equal_key_depth_budgeted(
                        depth + 1,
                        seen,
                        symbols_with_pos_enabled,
                        budget,
                    );
                }
                HashKey::SymbolWithPos(
                    Box::new(swp.sym.to_eq_key()),
                    Box::new(swp.pos.to_equal_key_depth_budgeted(
                        depth + 1,
                        seen,
                        symbols_with_pos_enabled,
                        budget,
                    )),
                )
            }
            ValueKind::String => match self.as_lisp_string() {
                // Content, always -- GNU has no UTF-8 notion to fall back on.
                Some(string) => HashKey::string_content(string.as_bytes(), string.schars()),
                None => self.to_eq_key(),
            },
            ValueKind::Cons => self.equal_cons_key(depth, seen, symbols_with_pos_enabled, budget),
            ValueKind::Veclike(VecLikeType::BoolVector) => match self.as_bool_vector_obj() {
                Some(bv) => HashKey::BoolVector(Box::new((bv.nbits, bv.words().into()))),
                None => self.to_eq_key(),
            },
            ValueKind::Veclike(kind)
                if matches!(
                    kind,
                    VecLikeType::Vector
                        | VecLikeType::Record
                        | VecLikeType::TsNode
                        | VecLikeType::FontSpec
                        | VecLikeType::FontEntity
                        | VecLikeType::CharTable
                        | VecLikeType::SubCharTable
                ) =>
            {
                let ptr = self.bits();
                if let Some(index) = seen.index_of(ptr) {
                    return HashKey::Cycle(index);
                }
                seen.push(ptr);
                let view = StructuralPseudovectorView::from_value(&self, kind)
                    .expect("structural pseudovector kind must expose its storage");
                let mut keys = Vec::with_capacity(view.len() + 3);
                keys.push(HashKey::Text(view.hash_tag().into()));
                view.append_shape_hash_keys(&mut keys);
                for index in 0..view.len() {
                    keys.push(view.slot(index).to_equal_key_depth_budgeted(
                        depth + 1,
                        seen,
                        symbols_with_pos_enabled,
                        budget,
                    ));
                }
                seen.pop();
                HashKey::EqualVec(keys.into_boxed_slice())
            }
            ValueKind::Veclike(VecLikeType::Marker) => marker_equal_hash_key_value(&self),
            ValueKind::Veclike(VecLikeType::Overlay) => {
                if let Some(overlay) = self.as_overlay_data() {
                    let (start, end) = overlay.current_range();
                    HashKey::Overlay(Box::new((
                        overlay.buffer.map(|buffer| buffer.0),
                        start,
                        end,
                        overlay.plist.to_equal_key_depth_budgeted(
                            depth + 1,
                            seen,
                            symbols_with_pos_enabled,
                            budget,
                        ),
                    )))
                } else {
                    self.to_eq_key()
                }
            }
            ValueKind::Veclike(VecLikeType::ByteCode) => {
                let ptr = self.bits();
                if let Some(index) = seen.index_of(ptr) {
                    return HashKey::Cycle(index);
                }
                seen.push(ptr);
                let key = bytecode_semantics().to_equal_key(
                    self,
                    depth + 1,
                    seen,
                    symbols_with_pos_enabled,
                    budget,
                );
                seen.pop();
                key
            }
            ValueKind::Veclike(VecLikeType::Lambda) => {
                let ptr = self.bits();
                if let Some(index) = seen.index_of(ptr) {
                    return HashKey::Cycle(index);
                }
                seen.push(ptr);
                let key = closure_to_equal_key(
                    self,
                    depth + 1,
                    seen,
                    crate::tagged::SymbolMode::from(symbols_with_pos_enabled),
                    budget,
                );
                seen.pop();
                key
            }
            _ => self.to_eq_key(),
        }
    }

    #[doc(hidden)]
    pub fn memory_use_counts_snapshot() -> [i64; 7] {
        // SAFETY: reads allocation counter telemetry only; never collects,
        // re-enters `with_tagged_heap`, mints capability tokens, or mutates
        // any Lisp payload.
        let mut counts = unsafe { with_tagged_heap(|heap| heap.memory_use_counts_snapshot()) };
        flush_interval_retirements();
        let thread_local_counts = thread_local_allocation_counts();
        for (count, extra) in counts.iter_mut().zip(thread_local_counts) {
            *count = count.wrapping_add(extra);
        }
        [
            as_neovm_int(counts[MemoryUseCountSlot::ConsCells.index()]),
            as_neovm_int(counts[MemoryUseCountSlot::Floats.index()]),
            as_neovm_int(counts[MemoryUseCountSlot::VectorCells.index()]),
            as_neovm_int(counts[MemoryUseCountSlot::Symbols.index()]),
            as_neovm_int(counts[MemoryUseCountSlot::StringChars.index()]),
            as_neovm_int(counts[MemoryUseCountSlot::Intervals.index()]),
            as_neovm_int(counts[MemoryUseCountSlot::Strings.index()]),
        ]
    }

    /// Return the live cons-cell count for `(garbage-collect)` statistics.
    #[doc(hidden)]
    pub fn cons_live_count_snapshot() -> i64 {
        // SAFETY: computes read-only live cons count; never collects,
        // re-enters `with_tagged_heap`, mints capability tokens, or mutates
        // any Lisp payload.
        unsafe { with_tagged_heap(|heap| heap.cons_live_count_exact() as i64) }
    }
}

// ---------------------------------------------------------------------------
// Equality
// ---------------------------------------------------------------------------

/// `eq` — identity comparison (pointer equality for heap types).
/// Characters are fixnums, so `(eq ?A 65)` is `t` (same bit pattern).
pub fn eq_value(left: &Value, right: &Value) -> bool {
    left.bits() == right.bits()
}

/// EQ with optional symbol-with-pos transparency.
pub fn eq_value_swp(left: &Value, right: &Value, symbols_with_pos_enabled: bool) -> bool {
    if left.bits() == right.bits() {
        return true;
    }
    if !symbols_with_pos_enabled {
        return false;
    }
    let l = left.as_symbol_with_pos_sym().unwrap_or(*left);
    let r = right.as_symbol_with_pos_sym().unwrap_or(*right);
    l.bits() == r.bits()
}

/// `eql` — like `eq` but also value-equality for numbers of same type.
pub fn eql_value(left: &Value, right: &Value) -> bool {
    if left.bits() == right.bits() {
        return true;
    }
    match (left.kind(), right.kind()) {
        (ValueKind::Float, ValueKind::Float) => left.xfloat().to_bits() == right.xfloat().to_bits(),
        (ValueKind::Veclike(VecLikeType::Bignum), ValueKind::Veclike(VecLikeType::Bignum)) => {
            left.as_bignum().expect("left bignum") == right.as_bignum().expect("right bignum")
        }
        _ => false,
    }
}

/// EQL with optional symbol-with-pos transparency.
pub fn eql_value_swp(left: &Value, right: &Value, symbols_with_pos_enabled: bool) -> bool {
    if eq_value_swp(left, right, symbols_with_pos_enabled) {
        return true;
    }
    match (left.kind(), right.kind()) {
        (ValueKind::Float, ValueKind::Float) => left.xfloat().to_bits() == right.xfloat().to_bits(),
        (ValueKind::Veclike(VecLikeType::Bignum), ValueKind::Veclike(VecLikeType::Bignum)) => {
            left.as_bignum().expect("left bignum") == right.as_bignum().expect("right bignum")
        }
        _ => false,
    }
}

/// GNU `internal_equal` on two bool-vectors (`fns.c`): the same size and
/// the same bits. The trailing bits are zero in both, so whole words
/// compare.
fn bool_vectors_equal(left: Value, right: Value) -> bool {
    match (left.as_bool_vector_obj(), right.as_bool_vector_obj()) {
        (Some(a), Some(b)) => a.nbits == b.nbits && a.words() == b.words(),
        _ => false,
    }
}

/// `equal` — structural comparison.
pub fn equal_value(left: &Value, right: &Value, depth: usize) -> bool {
    let mut seen = None;
    equal_value_inner(left, right, depth, &mut seen, false, EqualKind::Plain)
}

/// `equal` — structural comparison with optional symbol-with-pos transparency.
pub fn equal_value_swp(
    left: &Value,
    right: &Value,
    depth: usize,
    symbols_with_pos_enabled: bool,
) -> bool {
    let mut seen = None;
    equal_value_inner(
        left,
        right,
        depth,
        &mut seen,
        symbols_with_pos_enabled,
        EqualKind::Plain,
    )
}

pub fn try_equal_value_swp(
    left: &Value,
    right: &Value,
    depth: usize,
    symbols_with_pos_enabled: bool,
) -> Result<bool, Flow> {
    let mut seen = None;
    try_equal_value_inner(
        left,
        right,
        depth,
        &mut seen,
        symbols_with_pos_enabled,
        EqualKind::Plain,
    )
}

pub fn try_equal_value_including_properties(
    left: &Value,
    right: &Value,
    depth: usize,
) -> Result<bool, Flow> {
    try_equal_value_including_properties_swp(left, right, depth, false)
}

/// `equal-including-properties` honoring `symbols-with-pos-enabled`.  GNU's
/// `Fequal_including_properties` funnels through the same `internal_equal`
/// that reads the `symbols_with_pos_enabled` global, so a position-symbol is
/// compared to its bare symbol (and to another position of the same symbol)
/// when the flag is set — exactly like plain `equal`.  The builtin passes the
/// live `Context` flag here; a hardcoded `false` silently diverged from GNU
/// inside the byte-compiler, which binds the flag to `t`.
pub fn try_equal_value_including_properties_swp(
    left: &Value,
    right: &Value,
    depth: usize,
    symbols_with_pos_enabled: bool,
) -> Result<bool, Flow> {
    let mut seen = None;
    try_equal_value_inner(
        left,
        right,
        depth,
        &mut seen,
        symbols_with_pos_enabled,
        EqualKind::IncludingProperties,
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum EqualKind {
    Plain,
    IncludingProperties,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[doc(hidden)]
pub struct EqualSeenPair {
    left_bits: usize,
    right_bits: usize,
}

impl EqualSeenPair {
    #[doc(hidden)]
    pub fn new(left: Value, right: Value) -> Self {
        Self {
            left_bits: left.bits(),
            right_bits: right.bits(),
        }
    }
}

/// Borrowed GNU-visible storage for vectorlikes compared element-by-element.
///
/// GNU `internal_equal_1` treats normal vectors, records, char tables, and
/// sub-char-tables as structural pseudovectors.  Their Rust layouts differ,
/// so exposing one typed view keeps the two equality engines on the same
/// exhaustive layout mapping without materializing temporary vectors. Native
/// tree-sitter wrappers retain their existing private slot equality here; this
/// does not expose their slots through ordinary Lisp record or sequence APIs.
#[derive(Clone, Copy)]
pub(crate) enum StructuralPseudovectorView<'a> {
    Vector(&'a LispValueSlice),
    Record(&'a LispValueSlice),
    // Keep the existing private wrapper slot equality/hash contract while
    // excluding nodes from ordinary record access and cross-type equality.
    TsNode(&'a LispValueSlice),
    // GNU `PVEC_FONT` compares all 13 `font-spec` slots and all 14
    // `font-entity` slots structurally (`src/fns.c:2989`).
    FontSpec(&'a LispValueSlice),
    FontEntity(&'a LispValueSlice),
    CharTable(&'a CharTableObj),
    SubCharTable(&'a SubCharTableObj),
}

impl<'a> StructuralPseudovectorView<'a> {
    pub(crate) fn from_value(value: &'a Value, kind: VecLikeType) -> Option<Self> {
        match kind {
            VecLikeType::Vector => value.as_vector_data().map(Self::Vector),
            VecLikeType::Record => value.as_record_data().map(Self::Record),
            VecLikeType::TsNode => value.as_treesit_node_data().map(Self::TsNode),
            VecLikeType::FontSpec => value.as_font_spec_data().map(Self::FontSpec),
            VecLikeType::FontEntity => value.as_font_entity_slots().map(Self::FontEntity),
            VecLikeType::CharTable => value.as_char_table_obj().map(Self::CharTable),
            VecLikeType::SubCharTable => value.as_sub_char_table_obj().map(Self::SubCharTable),
            _ => None,
        }
    }

    fn same_shape(self, other: Self) -> bool {
        match (self, other) {
            (Self::Vector(left), Self::Vector(right))
            | (Self::Record(left), Self::Record(right))
            | (Self::TsNode(left), Self::TsNode(right))
            | (Self::FontSpec(left), Self::FontSpec(right))
            | (Self::FontEntity(left), Self::FontEntity(right)) => left.len() == right.len(),
            (Self::CharTable(left), Self::CharTable(right)) => {
                left.extras.len() == right.extras.len()
            }
            (Self::SubCharTable(left), Self::SubCharTable(right)) => {
                left.depth == right.depth
                    && left.min_char == right.min_char
                    && left.contents.len() == right.contents.len()
            }
            _ => false,
        }
    }

    pub(crate) fn len(self) -> usize {
        match self {
            Self::Vector(slots)
            | Self::Record(slots)
            | Self::TsNode(slots)
            | Self::FontSpec(slots)
            | Self::FontEntity(slots) => slots.len(),
            Self::CharTable(table) => 4 + CHAR_TABLE_TOP_SLOTS + table.extras.len(),
            Self::SubCharTable(table) => table.contents.len(),
        }
    }

    pub(crate) fn slot(self, index: usize) -> Value {
        match self {
            Self::Vector(slots)
            | Self::Record(slots)
            | Self::TsNode(slots)
            | Self::FontSpec(slots)
            | Self::FontEntity(slots) => slots.at(index),
            Self::CharTable(table) => match index {
                0 => table.defalt.get(),
                1 => table.parent.get(),
                2 => table.purpose.get(),
                3 => table.ascii.get(),
                index if index < 4 + CHAR_TABLE_TOP_SLOTS => table.contents[index - 4].get(),
                _ => table.extras.as_slice()[index - 4 - CHAR_TABLE_TOP_SLOTS],
            },
            // GNU stores DEPTH and MIN_CHAR in the packed, non-Lisp prefix of
            // a sub-char-table. `same_shape` compares those typed fields;
            // only CONTENTS are recursively interpreted as Lisp values.
            Self::SubCharTable(table) => table.contents.as_slice()[index],
        }
    }

    fn hash_tag(self) -> &'static str {
        match self {
            Self::Vector(_) => "#<vector>",
            Self::Record(_) => "#<record>",
            Self::TsNode(_) => "#<treesit-node>",
            Self::FontSpec(_) => "#<font-spec>",
            Self::FontEntity(_) => "#<font-entity>",
            Self::CharTable(_) => "#<char-table>",
            Self::SubCharTable(_) => "#<sub-char-table>",
        }
    }

    fn append_shape_hash_keys(self, keys: &mut Vec<HashKey>) {
        if let Self::SubCharTable(table) = self {
            keys.push(HashKey::Int(i64::from(table.depth)));
            keys.push(HashKey::Int(i64::from(table.min_char)));
        }
    }
}

#[doc(hidden)]
pub fn equal_value_inner(
    left: &Value,
    right: &Value,
    depth: usize,
    seen: &mut Option<HashSet<EqualSeenPair>>,
    symbols_with_pos_enabled: bool,
    kind: EqualKind,
) -> bool {
    if depth > 200 {
        return false;
    }

    let mut left = *left;
    let mut right = *right;
    if symbols_with_pos_enabled {
        if left.is_symbol_with_pos() {
            left = left.as_symbol_with_pos_sym().unwrap();
        }
        if right.is_symbol_with_pos() {
            right = right.as_symbol_with_pos_sym().unwrap();
        }
    }

    if left.bits() == right.bits() {
        return true;
    }

    if left.is_fixnum() || right.is_fixnum() || left.is_bare_symbol() || right.is_bare_symbol() {
        return false;
    }

    if left.is_float() {
        return right.is_float() && left.xfloat().to_bits() == right.xfloat().to_bits();
    }
    if left.is_string() {
        return if right.is_string() {
            match (left.as_lisp_string(), right.as_lisp_string()) {
                (Some(left_string), Some(right_string)) => {
                    left_string.schars() == right_string.schars()
                        && left_string.sbytes() == right_string.sbytes()
                        && left_string.as_bytes() == right_string.as_bytes()
                        && (kind == EqualKind::Plain
                            || string_intervals_equal_including_values(
                                left,
                                right,
                                left_string.schars(),
                            ))
                }
                _ => false,
            }
        } else {
            false
        };
    }
    if left.is_cons() {
        if !right.is_cons() {
            return false;
        }
        // GNU fns.c:2916-2934 (`FOR_EACH_TAIL_BASIC`): list length does not
        // raise depth. Cars use `depth + 1`. A non-cons tail recurses once.
        // This bool walk returns false past depth 200. It does not signal;
        // `try_equal_value_inner` is the Lisp `equal` that does.
        if depth > 10 {
            let pair = EqualSeenPair::new(left, right);
            if !seen.get_or_insert_with(HashSet::new).insert(pair) {
                return true;
            }
        }
        let mut left_tail = left;
        let mut right_tail = right;
        let mut tail_guard = EqualTailGuard::new(left_tail);
        while left_tail.is_cons() {
            if !right_tail.is_cons() {
                return false;
            }
            let left_car = left_tail.cons_car();
            let right_car = right_tail.cons_car();
            if !equal_value_inner(
                &left_car,
                &right_car,
                depth + 1,
                seen,
                symbols_with_pos_enabled,
                kind,
            ) {
                return false;
            }
            let left_cdr = left_tail.cons_cdr();
            right_tail = right_tail.cons_cdr();
            if left_cdr.bits() == right_tail.bits() {
                return true;
            }
            left_tail = left_cdr;
            if tail_guard.found_cycle_after_advance(left_tail) {
                return if right_tail.is_cons() {
                    equal_value_cycle_bool(
                        right_tail,
                        left_tail,
                        depth,
                        seen,
                        symbols_with_pos_enabled,
                        kind,
                    )
                } else {
                    false
                };
            }
        }
        return equal_value_inner(
            &left_tail,
            &right_tail,
            depth + 1,
            seen,
            symbols_with_pos_enabled,
            kind,
        );
    }

    if !left.is_veclike() || !right.is_veclike() {
        return false;
    }

    let Some(left_type) = left.veclike_type() else {
        return false;
    };
    let Some(right_type) = right.veclike_type() else {
        return false;
    };
    if left_type != right_type {
        return false;
    }

    match left_type {
        VecLikeType::Marker => {
            marker_equal_logical_fields(&left) == marker_equal_logical_fields(&right)
        }
        VecLikeType::Bignum => {
            left.as_bignum().expect("left bignum") == right.as_bignum().expect("right bignum")
        }
        VecLikeType::BoolVector => bool_vectors_equal(left, right),
        VecLikeType::Overlay => {
            let Some(left_overlay) = left.as_overlay_data() else {
                return false;
            };
            let Some(right_overlay) = right.as_overlay_data() else {
                return false;
            };
            let left_range = left_overlay.current_range();
            let right_range = right_overlay.current_range();
            left_overlay.buffer == right_overlay.buffer
                && left_range == right_range
                && equal_value_inner(
                    &left_overlay.plist,
                    &right_overlay.plist,
                    depth + 1,
                    seen,
                    symbols_with_pos_enabled,
                    kind,
                )
        }
        VecLikeType::Vector
        | VecLikeType::Record
        | VecLikeType::TsNode
        | VecLikeType::FontSpec
        | VecLikeType::FontEntity
        | VecLikeType::CharTable
        | VecLikeType::SubCharTable => {
            let (Some(left_view), Some(right_view)) = (
                StructuralPseudovectorView::from_value(&left, left_type),
                StructuralPseudovectorView::from_value(&right, right_type),
            ) else {
                return false;
            };
            if !left_view.same_shape(right_view) {
                return false;
            }
            if depth > 10 {
                let pair = EqualSeenPair::new(left, right);
                if !seen.get_or_insert_with(HashSet::new).insert(pair) {
                    return true;
                }
            }
            for index in 0..left_view.len() {
                if !equal_value_inner(
                    &left_view.slot(index),
                    &right_view.slot(index),
                    depth + 1,
                    seen,
                    symbols_with_pos_enabled,
                    kind,
                ) {
                    return false;
                }
            }
            true
        }
        VecLikeType::HashTable => false,
        VecLikeType::ByteCode => {
            bytecode_semantics().equal(&left, &right, depth, seen, symbols_with_pos_enabled, kind)
        }
        VecLikeType::Lambda => {
            if depth > 10 {
                let pair = EqualSeenPair::new(left, right);
                if !seen.get_or_insert_with(HashSet::new).insert(pair) {
                    return true;
                }
            }
            closure_equal(
                &left,
                &right,
                depth + 1,
                seen,
                symbols_with_pos_enabled,
                kind,
            )
        }
        VecLikeType::SymbolWithPos => {
            if symbols_with_pos_enabled {
                unreachable!("symbol-with-pos values are unwrapped before equality dispatch")
            } else {
                let l = left.as_symbol_with_pos().unwrap();
                let r = right.as_symbol_with_pos().unwrap();
                l.sym.bits() == r.sym.bits() && l.pos.bits() == r.pos.bits()
            }
        }
        _ => false,
    }
}

struct EqualTailGuard {
    tortoise: Value,
    power: usize,
    distance: usize,
}

impl EqualTailGuard {
    fn new(tail: Value) -> Self {
        Self {
            tortoise: tail,
            power: 1,
            distance: 0,
        }
    }

    fn found_cycle_after_advance(&mut self, tail: Value) -> bool {
        if !tail.is_cons() {
            return false;
        }
        self.distance = self.distance.saturating_add(1);
        if tail.bits() == self.tortoise.bits() {
            return true;
        }
        if self.distance == self.power {
            self.tortoise = tail;
            self.power = self.power.saturating_mul(2).max(1);
            self.distance = 0;
        }
        false
    }
}

/// Port of GNU `internal_equal_cycle` (fns.c): the slow path taken once the left
/// list has been found circular.  `o1` is the right list, `o2` the left.  Returns
/// `true` iff the right list is also circular with matching elements (cars equal
/// up to its own cycle); `false` if the right list terminates first.  This mirrors
/// GNU's rule that two circular lists with no element differences are `equal`,
/// regardless of differing cycle structure — a cycle is not an error.
fn equal_value_cycle(
    o1: Value,
    o2: Value,
    depth: usize,
    seen: &mut Option<HashSet<EqualSeenPair>>,
    symbols_with_pos_enabled: bool,
    kind: EqualKind,
) -> Result<bool, Flow> {
    let mut o1_tail = o1;
    let mut o2_tail = o2;
    let mut guard = EqualTailGuard::new(o1_tail);
    while o1_tail.is_cons() {
        if !o2_tail.is_cons() {
            return Ok(false);
        }
        let o1_car = o1_tail.cons_car();
        let o2_car = o2_tail.cons_car();
        if !try_equal_value_inner(
            &o1_car,
            &o2_car,
            depth + 1,
            seen,
            symbols_with_pos_enabled,
            kind,
        )? {
            return Ok(false);
        }
        let o1_cdr = o1_tail.cons_cdr();
        o2_tail = o2_tail.cons_cdr();
        if o1_cdr.bits() == o2_tail.bits() {
            return Ok(true);
        }
        o1_tail = o1_cdr;
        if guard.found_cycle_after_advance(o1_tail) {
            // Cycle in o1 (right) detected.  Since o2 (left) is circular too and
            // no differences were found, the lists are `equal'.
            return Ok(true);
        }
    }
    // o1 (right) terminated but o2 (left) is circular: not equal.
    Ok(false)
}

/// Bool twin of [`equal_value_cycle`]. Car comparison uses
/// [`equal_value_inner`], so a nest past depth 200 is `false` and
/// `PartialEq` does not build a signal.
fn equal_value_cycle_bool(
    o1: Value,
    o2: Value,
    depth: usize,
    seen: &mut Option<HashSet<EqualSeenPair>>,
    symbols_with_pos_enabled: bool,
    kind: EqualKind,
) -> bool {
    let mut o1_tail = o1;
    let mut o2_tail = o2;
    let mut guard = EqualTailGuard::new(o1_tail);
    while o1_tail.is_cons() {
        if !o2_tail.is_cons() {
            return false;
        }
        let o1_car = o1_tail.cons_car();
        let o2_car = o2_tail.cons_car();
        if !equal_value_inner(
            &o1_car,
            &o2_car,
            depth + 1,
            seen,
            symbols_with_pos_enabled,
            kind,
        ) {
            return false;
        }
        let o1_cdr = o1_tail.cons_cdr();
        o2_tail = o2_tail.cons_cdr();
        if o1_cdr.bits() == o2_tail.bits() {
            return true;
        }
        o1_tail = o1_cdr;
        if guard.found_cycle_after_advance(o1_tail) {
            return true;
        }
    }
    false
}

#[doc(hidden)]
pub fn try_equal_value_inner(
    left: &Value,
    right: &Value,
    depth: usize,
    seen: &mut Option<HashSet<EqualSeenPair>>,
    symbols_with_pos_enabled: bool,
    kind: EqualKind,
) -> Result<bool, Flow> {
    if depth > 200 {
        return Err(signal(
            LispCondition::Error,
            vec![Value::string("Stack overflow in equal")],
        ));
    }

    let mut left = *left;
    let mut right = *right;
    if symbols_with_pos_enabled {
        if left.is_symbol_with_pos() {
            left = left.as_symbol_with_pos_sym().unwrap();
        }
        if right.is_symbol_with_pos() {
            right = right.as_symbol_with_pos_sym().unwrap();
        }
    }

    if left.bits() == right.bits() {
        return Ok(true);
    }

    if left.is_fixnum() || right.is_fixnum() || left.is_bare_symbol() || right.is_bare_symbol() {
        return Ok(false);
    }

    if left.is_float() {
        return Ok(right.is_float() && left.xfloat().to_bits() == right.xfloat().to_bits());
    }
    if left.is_string() {
        return Ok(if right.is_string() {
            match (left.as_lisp_string(), right.as_lisp_string()) {
                (Some(left_string), Some(right_string)) => {
                    left_string.schars() == right_string.schars()
                        && left_string.sbytes() == right_string.sbytes()
                        && left_string.as_bytes() == right_string.as_bytes()
                        && (kind == EqualKind::Plain
                            || string_intervals_equal_including_values(
                                left,
                                right,
                                left_string.schars(),
                            ))
                }
                _ => false,
            }
        } else {
            false
        });
    }
    if left.is_cons() {
        if !right.is_cons() {
            return Ok(false);
        }
        // GNU fns.c:2860-2885 remembers object pairs past depth ten.
        // The tail guard covers cdr cycles; this shared pair table also covers
        // cycles reached through cars or mixed cons/vector edges.
        if depth > 10 {
            let pair = EqualSeenPair::new(left, right);
            if !seen.get_or_insert_with(HashSet::new).insert(pair) {
                return Ok(true);
            }
        }
        let mut left_tail = left;
        let mut right_tail = right;
        let mut tail_guard = EqualTailGuard::new(left_tail);
        while left_tail.is_cons() {
            if !right_tail.is_cons() {
                return Ok(false);
            }
            let left_car = left_tail.cons_car();
            let right_car = right_tail.cons_car();
            if !try_equal_value_inner(
                &left_car,
                &right_car,
                depth + 1,
                seen,
                symbols_with_pos_enabled,
                kind,
            )? {
                return Ok(false);
            }
            let left_cdr = left_tail.cons_cdr();
            right_tail = right_tail.cons_cdr();
            if left_cdr.bits() == right_tail.bits() {
                return Ok(true);
            }
            left_tail = left_cdr;
            if tail_guard.found_cycle_after_advance(left_tail) {
                // GNU internal_equal_1: a cycle in the left list is not an error.
                // The lists are `equal' iff the right list is also circular with
                // matching elements; a finite right list terminates first → not
                // equal.  (internal_equal_cycle, called with the right list.)
                return if right_tail.is_cons() {
                    equal_value_cycle(
                        right_tail,
                        left_tail,
                        depth,
                        seen,
                        symbols_with_pos_enabled,
                        kind,
                    )
                } else {
                    Ok(false)
                };
            }
        }
        return try_equal_value_inner(
            &left_tail,
            &right_tail,
            depth + 1,
            seen,
            symbols_with_pos_enabled,
            kind,
        );
    }

    if !left.is_veclike() || !right.is_veclike() {
        return Ok(false);
    }

    let Some(left_type) = left.veclike_type() else {
        return Ok(false);
    };
    let Some(right_type) = right.veclike_type() else {
        return Ok(false);
    };
    if left_type != right_type {
        return Ok(false);
    }

    match left_type {
        VecLikeType::Marker => {
            Ok(marker_equal_logical_fields(&left) == marker_equal_logical_fields(&right))
        }
        VecLikeType::Bignum => {
            Ok(left.as_bignum().expect("left bignum") == right.as_bignum().expect("right bignum"))
        }
        VecLikeType::BoolVector => Ok(bool_vectors_equal(left, right)),
        VecLikeType::Overlay => {
            let Some(left_overlay) = left.as_overlay_data() else {
                return Ok(false);
            };
            let Some(right_overlay) = right.as_overlay_data() else {
                return Ok(false);
            };
            let left_range = left_overlay.current_range();
            let right_range = right_overlay.current_range();
            Ok(left_overlay.buffer == right_overlay.buffer
                && left_range == right_range
                && try_equal_value_inner(
                    &left_overlay.plist,
                    &right_overlay.plist,
                    depth + 1,
                    seen,
                    symbols_with_pos_enabled,
                    kind,
                )?)
        }
        VecLikeType::Vector
        | VecLikeType::Record
        | VecLikeType::TsNode
        | VecLikeType::FontSpec
        | VecLikeType::FontEntity
        | VecLikeType::CharTable
        | VecLikeType::SubCharTable => {
            let (Some(left_view), Some(right_view)) = (
                StructuralPseudovectorView::from_value(&left, left_type),
                StructuralPseudovectorView::from_value(&right, right_type),
            ) else {
                return Ok(false);
            };
            if !left_view.same_shape(right_view) {
                return Ok(false);
            }
            if depth > 10 {
                let pair = EqualSeenPair::new(left, right);
                if !seen.get_or_insert_with(HashSet::new).insert(pair) {
                    return Ok(true);
                }
            }
            for index in 0..left_view.len() {
                if !try_equal_value_inner(
                    &left_view.slot(index),
                    &right_view.slot(index),
                    depth + 1,
                    seen,
                    symbols_with_pos_enabled,
                    kind,
                )? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        VecLikeType::HashTable => Ok(false),
        VecLikeType::ByteCode => bytecode_semantics().try_equal(
            &left,
            &right,
            depth,
            seen,
            symbols_with_pos_enabled,
            kind,
        ),
        VecLikeType::Lambda => {
            if depth > 10 {
                let pair = EqualSeenPair::new(left, right);
                if !seen.get_or_insert_with(HashSet::new).insert(pair) {
                    return Ok(true);
                }
            }
            try_closure_equal(
                &left,
                &right,
                depth + 1,
                seen,
                symbols_with_pos_enabled,
                kind,
            )
        }
        VecLikeType::SymbolWithPos => {
            if symbols_with_pos_enabled {
                unreachable!("symbol-with-pos values are unwrapped before equality dispatch")
            } else {
                let l = left.as_symbol_with_pos().unwrap();
                let r = right.as_symbol_with_pos().unwrap();
                Ok(l.sym.bits() == r.sym.bits() && l.pos.bits() == r.pos.bits())
            }
        }
        _ => Ok(false),
    }
}

fn closure_to_equal_key(
    value: Value,
    depth: usize,
    seen: &mut EqualKeySeen,
    symbol_mode: crate::tagged::SymbolMode,
    budget: &mut usize,
) -> HashKey {
    let symbols_with_pos_enabled = match symbol_mode {
        crate::tagged::SymbolMode::Bare => false,
        crate::tagged::SymbolMode::Positioned => true,
    };
    if depth > 200 {
        return HashKey::Text("#<lambda-depth-limit>".into());
    }

    let Some(arglist) = value.closure_slot(CLOSURE_ARGLIST) else {
        return HashKey::Text("#<invalid-lambda>".into());
    };

    let mut slots = vec![
        HashKey::Text("lambda".into()),
        arglist.to_equal_key_depth_budgeted(depth + 1, seen, symbols_with_pos_enabled, budget),
        value.closure_body_value().map_or(HashKey::Nil, |body| {
            body.to_equal_key_depth_budgeted(depth + 1, seen, symbols_with_pos_enabled, budget)
        }),
        match value.closure_env().unwrap_or(None) {
            Some(env) => {
                env.to_equal_key_depth_budgeted(depth + 1, seen, symbols_with_pos_enabled, budget)
            }
            None => HashKey::Text("dynamic".into()),
        },
    ];

    if let Some(doc_value) = value.closure_doc_value()
        && !doc_value.is_nil()
    {
        slots.push(HashKey::Nil);
        // Issue #131: key the docstring by content the same way as any other
        // string value (valid UTF-8 -> text key, eight-bit -> eq key) instead of
        // the retired storage form, whose in-Unicode sentinels would collide a
        // real Private-Use glyph with a raw byte in the equal hash key.
        let doc = doc_value.to_equal_key_depth_budgeted(
            depth + 1,
            seen,
            symbols_with_pos_enabled,
            budget,
        );
        slots.push(doc);
    }

    HashKey::EqualVec(slots.into_boxed_slice())
}

fn closure_equal(
    left: &Value,
    right: &Value,
    depth: usize,
    seen: &mut Option<HashSet<EqualSeenPair>>,
    symbols_with_pos_enabled: bool,
    kind: EqualKind,
) -> bool {
    let (Some(left_args), Some(right_args)) = (
        left.closure_slot(CLOSURE_ARGLIST),
        right.closure_slot(CLOSURE_ARGLIST),
    ) else {
        return false;
    };
    if !equal_value_inner(
        &left_args,
        &right_args,
        depth + 1,
        seen,
        symbols_with_pos_enabled,
        kind,
    ) {
        return false;
    }

    let body_equal = match (left.closure_body_value(), right.closure_body_value()) {
        (Some(left_body), Some(right_body)) => equal_value_inner(
            &left_body,
            &right_body,
            depth + 1,
            seen,
            symbols_with_pos_enabled,
            kind,
        ),
        (None, None) => true,
        _ => false,
    };
    if !body_equal {
        return false;
    }

    let env_equal = match (
        left.closure_env().unwrap_or(None),
        right.closure_env().unwrap_or(None),
    ) {
        (None, None) => true,
        (Some(l), Some(r)) => {
            equal_value_inner(&l, &r, depth + 1, seen, symbols_with_pos_enabled, kind)
        }
        _ => false,
    };
    if !env_equal || left.closure_docstring().flatten() != right.closure_docstring().flatten() {
        return false;
    }

    match (
        left.closure_doc_form().flatten(),
        right.closure_doc_form().flatten(),
    ) {
        (None, None) => true,
        (Some(l), Some(r)) => {
            equal_value_inner(&l, &r, depth + 1, seen, symbols_with_pos_enabled, kind)
        }
        _ => false,
    }
}

fn try_closure_equal(
    left: &Value,
    right: &Value,
    depth: usize,
    seen: &mut Option<HashSet<EqualSeenPair>>,
    symbols_with_pos_enabled: bool,
    kind: EqualKind,
) -> Result<bool, Flow> {
    let (Some(left_args), Some(right_args)) = (
        left.closure_slot(CLOSURE_ARGLIST),
        right.closure_slot(CLOSURE_ARGLIST),
    ) else {
        return Ok(false);
    };
    if !try_equal_value_inner(
        &left_args,
        &right_args,
        depth + 1,
        seen,
        symbols_with_pos_enabled,
        kind,
    )? {
        return Ok(false);
    }

    let body_equal = match (left.closure_body_value(), right.closure_body_value()) {
        (Some(left_body), Some(right_body)) => try_equal_value_inner(
            &left_body,
            &right_body,
            depth + 1,
            seen,
            symbols_with_pos_enabled,
            kind,
        )?,
        (None, None) => true,
        _ => false,
    };
    if !body_equal {
        return Ok(false);
    }

    let env_equal = match (
        left.closure_env().unwrap_or(None),
        right.closure_env().unwrap_or(None),
    ) {
        (None, None) => true,
        (Some(l), Some(r)) => {
            try_equal_value_inner(&l, &r, depth + 1, seen, symbols_with_pos_enabled, kind)?
        }
        _ => false,
    };
    if !env_equal || left.closure_docstring().flatten() != right.closure_docstring().flatten() {
        return Ok(false);
    }

    match (
        left.closure_doc_form().flatten(),
        right.closure_doc_form().flatten(),
    ) {
        (None, None) => Ok(true),
        (Some(l), Some(r)) => {
            try_equal_value_inner(&l, &r, depth + 1, seen, symbols_with_pos_enabled, kind)
        }
        _ => Ok(false),
    }
}

// ---------------------------------------------------------------------------
// List iteration helpers
// ---------------------------------------------------------------------------

/// Pointer-identity token for a Lisp cons cell (GNU `EQ` / `XCONS` address).
///
/// Wraps the raw tagged word so `PartialEq`, `Eq`, and `Hash` compare O(1)
/// cell identity rather than [`Value`]'s structural `equal` semantics.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ConsIdentity(usize);

impl ConsIdentity {
    /// Extract the pointer identity of a cons cell, or `None` for non-cons values.
    #[inline]
    pub fn from_value(value: Value) -> Option<Self> {
        value.is_cons().then_some(Self(value.bits()))
    }
}

enum ConsVisitedStorage<const N: usize> {
    Inline {
        entries: [ConsIdentity; N],
        len: usize,
    },
    Overflow(rustc_hash::FxHashSet<ConsIdentity>),
}

/// Small-buffer-optimized visited set for cons graphs keyed strictly by
/// [`ConsIdentity`], avoiding heap allocation up to `N` cells and preventing
/// accidental structural `Value` equality/hashing.
pub struct ConsVisitedSet<const N: usize = 16>(ConsVisitedStorage<N>);

impl<const N: usize> Default for ConsVisitedSet<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> ConsVisitedSet<N> {
    #[inline]
    pub fn new() -> Self {
        Self(ConsVisitedStorage::Inline {
            entries: [ConsIdentity(0); N],
            len: 0,
        })
    }

    /// Record `id` as visited. Returns `true` if newly inserted, `false` if
    /// already seen.
    #[inline]
    pub fn insert(&mut self, id: ConsIdentity) -> bool {
        match &mut self.0 {
            ConsVisitedStorage::Overflow(set) => set.insert(id),
            ConsVisitedStorage::Inline { entries, len } => {
                if entries[..*len].contains(&id) {
                    return false;
                }
                if *len < N {
                    entries[*len] = id;
                    *len += 1;
                    return true;
                }
                let mut set = rustc_hash::FxHashSet::default();
                set.reserve(N.saturating_mul(2).max(16));
                set.extend(entries[..*len].iter().copied());
                let inserted = set.insert(id);
                self.0 = ConsVisitedStorage::Overflow(set);
                inserted
            }
        }
    }
}

/// How a [`ListIter`] traversal terminated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListTermination {
    /// Ended cleanly at `nil`.
    Proper,
    /// Ended at a non-`nil`, non-cons atom (improper / dotted list).
    Dotted(Value),
    /// Detected a cycle via Floyd's tortoise-and-hare (`ConsIdentity`).
    Cyclic,
}

/// Walk a Lisp list without materializing it.
///
/// The safe thing and the cheap thing should be the same thing. Before this
/// existed the only way to consume a list was [`list_to_vec`], which
/// allocates, or a hand-rolled cons walk, which is where cycle bugs come
/// from -- and the allocating one is what a hot loop reached for, because it
/// was the only one. The automatic-composition scan asked `list_to_vec` a
/// question once per character of the whole buffer and paid a 16-element
/// malloc/free for every character that had no answer.
///
/// Circular lists TERMINATE the iteration cleanly; callers that need to
/// distinguish a proper list from a dotted or cyclic list can inspect
/// [`ListIter::termination`] or [`ListIter::finish_termination`] without
/// allocating.
pub struct ListIter {
    hare: Value,
    tortoise: Value,
    step: u64,
    cyclic: bool,
}

impl ListIter {
    /// Return the termination kind once the iterator has finished, or `None`
    /// while more cons cells remain.
    #[inline]
    pub fn termination(&self) -> Option<ListTermination> {
        if self.cyclic {
            Some(ListTermination::Cyclic)
        } else if self.hare.is_cons() {
            None
        } else if self.hare.is_nil() {
            Some(ListTermination::Proper)
        } else {
            Some(ListTermination::Dotted(self.hare))
        }
    }

    /// Consume any remaining cons cells and return how the list terminated.
    #[inline]
    pub fn finish_termination(mut self) -> ListTermination {
        while self.next().is_some() {}
        self.termination()
            .expect("exhausted ListIter always has a termination state")
    }
}

impl Iterator for ListIter {
    type Item = Value;

    fn next(&mut self) -> Option<Value> {
        if !self.hare.is_cons() {
            return None;
        }
        let car = self.hare.cons_car();
        self.hare = self.hare.cons_cdr();
        self.step += 1;
        // Floyd, exactly as `list_to_vec` does it: advance the tortoise every
        // other step and stop if the hare laps it (O(1) ConsIdentity equality,
        // only comparing live cons cells so in-place truncation to `nil` can
        // never falsely flag a cycle).
        if self.step.is_multiple_of(2) && self.tortoise.is_cons() {
            self.tortoise = self.tortoise.cons_cdr();
            if let (Some(tortoise_id), Some(hare_id)) = (
                ConsIdentity::from_value(self.tortoise),
                ConsIdentity::from_value(self.hare),
            ) && tortoise_id == hare_id
            {
                self.cyclic = true;
                self.hare = Value::NIL;
            }
        }
        Some(car)
    }
}

/// Iterate the elements of a Lisp list. See [`ListIter`].
pub fn list_iter(value: Value) -> ListIter {
    ListIter {
        hare: value,
        tortoise: value,
        step: 0,
        cyclic: false,
    }
}

#[inline(never)]
pub fn list_to_vec(value: &Value) -> Option<Vec<Value>> {
    // Answer the two non-list cases BEFORE reserving anything. The capacity
    // below is deliberate but it is not free, and callers in hot loops ask
    // this question of nil far more often than of a real list: the automatic
    // composition scan asked it once per character of the whole buffer, and
    // paid a 16-element malloc/free for every character that had no
    // composition rule. `Vec::new()` does not allocate.
    if value.is_nil() {
        return Some(Vec::new());
    }
    if !value.is_cons() {
        return None;
    }
    // Argument lists and parse states are short; one allocation instead of
    // the 0->4->8->16 growth chain (three reallocations for an 11-element
    // `parse-partial-sexp' state, ~600 Ir of a 1K call).
    let mut result = Vec::with_capacity(16);
    let mut tortoise = *value;
    let mut hare = *value;
    let mut step = 0u64;
    loop {
        if hare.is_nil() {
            return Some(result);
        } else if hare.is_cons() {
            result.push(hare.cons_car());
            hare = hare.cons_cdr();
            step += 1;
            if step.is_multiple_of(2) {
                if tortoise.is_cons() {
                    tortoise = tortoise.cons_cdr();
                }
                if tortoise.bits() == hare.bits() {
                    return None; // cycle
                }
            }
        } else {
            return None;
        }
    }
}

/// Length of a list (counts cons cells).
///
/// Argument lists are almost always short and acyclic, so the first
/// [`LIST_LENGTH_SHORT_LIMIT`] cells are walked without Floyd's tortoise.
/// A list that reaches the limit is re-walked from the head with the cycle
/// check, so a circular input is still rejected; the only cost is one extra
/// pass over the first few cells of a genuinely long list.
#[inline]
pub fn list_length(value: &Value) -> Option<usize> {
    let mut len = 0usize;
    let mut tail = *value;
    while len < LIST_LENGTH_SHORT_LIMIT {
        if tail.is_nil() {
            return Some(len);
        }
        if !tail.is_cons() {
            return None; // improper tail
        }
        len += 1;
        tail = tail.cons_cdr();
    }
    list_length_checked(*value)
}

/// The long/circular arm of [`list_length`]: Floyd's tortoise and hare over
/// the whole value, including the cells the short walk already counted.
fn list_length_checked(value: Value) -> Option<usize> {
    let mut len = 0;
    let mut tortoise = value;
    let mut hare = value;
    loop {
        if hare.is_nil() {
            return Some(len);
        } else if hare.is_cons() {
            len += 1;
            hare = hare.cons_cdr();
            if hare.is_nil() {
                return Some(len);
            } else if hare.is_cons() {
                len += 1;
                hare = hare.cons_cdr();
            } else {
                return None; // improper
            }
            if tortoise.is_cons() {
                tortoise = tortoise.cons_cdr();
            }
            if tortoise.bits() == hare.bits() {
                return None; // cycle
            }
        } else {
            return None;
        }
    }
}

/// Cells walked by [`list_length`]'s unchecked short path before it falls
/// back to the cycle-checking walk.
const LIST_LENGTH_SHORT_LIMIT: usize = 16;

// ---------------------------------------------------------------------------
// Display
// ---------------------------------------------------------------------------

impl fmt::Display for TaggedValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        display_hook::format_value(self, f)
    }
}

/// One-time formatting table for `Display for TaggedValue`.
///
/// `TaggedValue` moves to the value crate while the Lisp printer (and the
/// symbol names and signal payloads it reads) stays in `neovm-core`. The
/// upper crate installs its one formatting algorithm through this typed
/// table at the two install seams, evaluator construction and image restore;
/// until then `Display` renders the distinguishable placeholder `<Value>`
/// and never panics. No print logic crosses the boundary, only this function
/// pointer.
///
/// Seal (PC2): the table field is private and the only constructor is
/// [`ValueDisplayFormatter::new`]; installing is `unsafe` with the seam
/// contract; re-installing the same table is idempotent, while a different
/// table is refused with [`DisplayFormatterInstallError`] instead of being
/// ignored. Exactly two production sites install it, `Context::new_inner`
/// and `Context::from_dump`, enforced by
/// `architecture_value_display_hook_guard_test`.
pub mod display_hook {
    use super::TaggedValue;
    use std::fmt::{self, Formatter};
    use std::ptr::fn_addr_eq;
    use std::sync::OnceLock;

    /// The evaluator's `TaggedValue` formatting algorithm.
    ///
    /// The field is private so a table can only be built through
    /// [`ValueDisplayFormatter::new`]; forging one around an arbitrary
    /// function is a compile error.
    #[derive(Clone, Copy)]
    pub struct ValueDisplayFormatter {
        fmt: fn(&TaggedValue, &mut Formatter<'_>) -> fmt::Result,
    }

    impl ValueDisplayFormatter {
        /// Build the table around the upper printer's algorithm.
        pub const fn new(fmt: fn(&TaggedValue, &mut Formatter<'_>) -> fmt::Result) -> Self {
            Self { fmt }
        }

        #[inline]
        fn format(&self, value: &TaggedValue, f: &mut Formatter<'_>) -> fmt::Result {
            (self.fmt)(value, f)
        }
    }

    /// Why an install was refused.
    ///
    /// A different table can only come from a second, conflicting installer,
    /// which the unsafe install contract forbids. The first table stays in
    /// effect and the caller must treat the refusal as an error rather than
    /// ignore it.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum DisplayFormatterInstallError {
        /// A different formatting table already owns the slot.
        DifferentTable,
    }

    static VALUE_DISPLAY_FORMATTER: OnceLock<ValueDisplayFormatter> = OnceLock::new();

    /// Install the evaluator's formatter.
    ///
    /// Re-installing the same table is idempotent (every `Context`
    /// construction and every image restore calls it); a different table is
    /// refused.
    ///
    /// # Safety
    ///
    /// The caller must be one of the two one-time install seams, evaluator
    /// construction (`Context::new_inner`) or image restore
    /// (`Context::from_dump`). The formatter must not call
    /// `Display for TaggedValue` (it would recurse); the upper printer
    /// satisfies that because it formats through `print_value`.
    pub unsafe fn install_value_display_formatter(
        formatter: ValueDisplayFormatter,
    ) -> Result<(), DisplayFormatterInstallError> {
        install_once(&VALUE_DISPLAY_FORMATTER, formatter)
    }

    /// Install into `slot`: the same table is idempotent, a different one is
    /// refused. Split out so the refusal path is testable without touching
    /// the process-global table.
    fn install_once(
        slot: &OnceLock<ValueDisplayFormatter>,
        formatter: ValueDisplayFormatter,
    ) -> Result<(), DisplayFormatterInstallError> {
        // `OnceLock::set` hands back the *offered* table on failure, not the
        // installed one, so the installed table is read from the cell.
        if let Some(existing) = slot.get() {
            return if fn_addr_eq(existing.fmt, formatter.fmt) {
                Ok(())
            } else {
                Err(DisplayFormatterInstallError::DifferentTable)
            };
        }
        match slot.set(formatter) {
            Ok(()) => Ok(()),
            // Lost a race with another installer: accept only the same table.
            Err(_) => match slot.get() {
                Some(existing) if fn_addr_eq(existing.fmt, formatter.fmt) => Ok(()),
                _ => Err(DisplayFormatterInstallError::DifferentTable),
            },
        }
    }

    /// Whether an evaluator has installed the formatter. Read-only
    /// observation for the install-seam tests; the hook never goes away.
    #[inline]
    pub fn value_display_formatter_installed() -> bool {
        VALUE_DISPLAY_FORMATTER.get().is_some()
    }

    /// Format `value` for `Display`: the installed table when there is one,
    /// the signed placeholder `<Value>` before any evaluator exists.
    #[inline]
    pub(super) fn format_value(value: &TaggedValue, f: &mut Formatter<'_>) -> fmt::Result {
        format_with(value, f, VALUE_DISPLAY_FORMATTER.get())
    }

    /// Format with an explicitly supplied table so the placeholder and the
    /// delegation branch are both testable without process-global state.
    fn format_with(
        value: &TaggedValue,
        f: &mut Formatter<'_>,
        table: Option<&ValueDisplayFormatter>,
    ) -> fmt::Result {
        match table {
            Some(table) => table.format(value, f),
            None => f.write_str("<Value>"),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::super::Value;
        use super::{
            DisplayFormatterInstallError, ValueDisplayFormatter, format_with, install_once,
        };
        use std::fmt::{self, Formatter};
        use std::sync::OnceLock;

        struct Probe<'a> {
            value: &'a Value,
            table: Option<&'a ValueDisplayFormatter>,
        }

        impl fmt::Display for Probe<'_> {
            fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
                format_with(self.value, formatter, self.table)
            }
        }

        fn hooked(_value: &Value, formatter: &mut Formatter<'_>) -> fmt::Result {
            formatter.write_str("HOOKED")
        }

        fn other(_value: &Value, formatter: &mut Formatter<'_>) -> fmt::Result {
            formatter.write_str("OTHER")
        }

        #[test]
        fn uninstalled_fallback_is_the_signed_placeholder() {
            assert_eq!(
                format!(
                    "{}",
                    Probe {
                        value: &Value::NIL,
                        table: None
                    }
                ),
                "<Value>"
            );
        }

        #[test]
        fn installed_table_receives_the_value_and_formatter() {
            let table = ValueDisplayFormatter::new(hooked);
            assert_eq!(
                format!(
                    "{}",
                    Probe {
                        value: &Value::NIL,
                        table: Some(&table)
                    }
                ),
                "HOOKED"
            );
        }

        #[test]
        fn distinct_formatters_have_distinct_addresses() {
            let first: fn(&Value, &mut Formatter<'_>) -> fmt::Result = hooked;
            let second: fn(&Value, &mut Formatter<'_>) -> fmt::Result = other;
            assert!(
                !std::ptr::fn_addr_eq(first, second),
                "the refusal test needs distinct formatters: first={:p} second={:p}",
                first as *const (),
                second as *const ()
            );
        }

        #[test]
        fn reinstalling_the_same_table_is_idempotent() {
            let slot = OnceLock::new();
            let table = ValueDisplayFormatter::new(hooked);
            assert_eq!(install_once(&slot, table), Ok(()));
            assert_eq!(install_once(&slot, table), Ok(()));
        }

        #[test]
        fn a_different_table_is_refused_and_the_first_one_stays() {
            let slot = OnceLock::new();
            assert_eq!(
                install_once(&slot, ValueDisplayFormatter::new(hooked)),
                Ok(())
            );
            assert_eq!(
                install_once(&slot, ValueDisplayFormatter::new(other)),
                Err(DisplayFormatterInstallError::DifferentTable)
            );
            assert_eq!(
                format!(
                    "{}",
                    Probe {
                        value: &Value::NIL,
                        table: slot.get()
                    }
                ),
                "HOOKED"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Flat cons-alist lexical environment helpers
// ---------------------------------------------------------------------------

/// Walk a cons-alist lexenv for a symbol. Returns the cons cell Value
/// of the `(sym . val)` binding, or `None` if not found.
pub fn lexenv_assq(lexenv: Value, sym_id: SymId) -> Option<Value> {
    lexenv_assq_indexed(lexenv, sym_id).0
}

/// [`lexenv_assq`] with the number of cells the walk examined: the 1-based
/// index of the matching cell, or the walk length when there is no match.
///
/// GNU `Fassq` (src/fns.c:1966-1974) walks with `FOR_EACH_TAIL`, whose
/// stepper polls `maybe_quit` after step 2 and after each `2^(k+1) - 2`-th
/// step (src/lisp.h:5886-5889). A caller that must reproduce that quit point
/// derives the number of polls from this count with
/// [`gnu_assq_quit_polls`].
pub fn lexenv_assq_indexed(lexenv: Value, sym_id: SymId) -> (Option<Value>, usize) {
    let mut cursor = lexenv;
    let mut examined = 0usize;
    while cursor.is_cons() {
        // Mirrors GNU `Fassq`: after CONSP succeeds, use direct XCAR/XCDR
        // style loads instead of re-running generic accessor checks.
        let cursor_ptr = cons_ptr_unchecked(cursor);
        let car = unsafe { cons_car_unchecked(cursor_ptr) };
        if car.is_cons() {
            let car_ptr = cons_ptr_unchecked(car);
            let binding_sym = unsafe { cons_car_unchecked(car_ptr) };
            if lexenv_binding_symbol_matches(binding_sym, sym_id) {
                return (Some(car), examined + 1);
            }
        }
        cursor = unsafe { cons_cdr_unchecked(cursor_ptr) };
        examined += 1;
    }
    (None, examined)
}

/// How many `maybe_quit` calls GNU's `FOR_EACH_TAIL` makes while examining
/// the first `examined` cells, with a match at the 1-based `matched` cell
/// (`0` when nothing matches).
///
/// The stepper runs after every examined cell except the one that returns the
/// match, so a hit counts poll steps `p < matched` and a miss counts
/// `p <= examined`. `p` starts at 2 and becomes `2 * p + 2` after each poll,
/// matching the `q`/`max` reset in src/lisp.h:5886-5889 for any list shorter
/// than 65534 cells (a lexical environment always is).
pub fn gnu_assq_quit_polls(matched: usize, examined: usize) -> usize {
    let steps = if matched == 0 { examined } else { matched - 1 };
    let mut polls = 0usize;
    let mut next = 2usize;
    while next <= steps {
        polls += 1;
        next = next.saturating_mul(2).saturating_add(2);
    }
    polls
}

#[inline(always)]
fn lexenv_binding_symbol_matches(value: Value, sym_id: SymId) -> bool {
    let bits = value.bits();
    bits != Value::UNBOUND.bits() && bits == (sym_id.0 as usize) << TAG_BITS
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn lexenv_binding_symbol_value(sym_id: SymId) -> Value {
    TaggedValue::from_sym_id(sym_id)
}

/// Return true if the lexical environment contains a bare-symbol declaration
/// marking SYM_ID as locally special/dynamic.
pub fn lexenv_declares_special(lexenv: Value, sym_id: SymId) -> bool {
    let mut cursor = lexenv;
    let target_bits = TaggedValue::from_sym_id(sym_id).bits();
    while cursor.is_cons() {
        let cursor_ptr = cons_ptr_unchecked(cursor);
        let car = unsafe { cons_car_unchecked(cursor_ptr) };
        if car.bits() == target_bits {
            return true;
        }
        cursor = unsafe { cons_cdr_unchecked(cursor_ptr) };
    }
    false
}

#[inline(always)]
fn cons_ptr_unchecked(value: Value) -> *const ConsCell {
    crate::tagged::collection_reads::observe(value);
    (value.bits() & !TAG_MASK) as *const ConsCell
}

#[inline(always)]
unsafe fn cons_car_unchecked(ptr: *const ConsCell) -> Value {
    // SAFETY: caller proves `ptr` names a live cons cell; `get` is a plain
    // owner load of the interior-mutable word.
    unsafe { (*ptr).car() }
}

#[inline(always)]
unsafe fn cons_cdr_unchecked(ptr: *const ConsCell) -> Value {
    // SAFETY: as `cons_car_unchecked`; `cdr` is the active union member.
    unsafe { (*ptr).cdr() }
}

/// Mutate a binding in place: set cdr of the `(sym . val)` cons cell.
pub fn lexenv_set(cell: Value, value: Value) {
    cell.set_cdr(value);
}

// ---------------------------------------------------------------------------
// Test assertion helpers
// ---------------------------------------------------------------------------

pub(crate) mod hash_index;
#[doc(hidden)]
pub mod switch_plan;

use hash_index::HashIndex;
pub use hash_index::{HashSlot, IndexHash};
pub(crate) use hash_index::{
    eq_value_hash, equal_value_hash, identity_value_matches, value_hash_for_test,
};

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
#[cfg(test)]
#[path = "tests/value_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/allocation_counts_test.rs"]
mod allocation_counts_tests;

/// Round 3w (plan-3w.md section 7, C1): this World state lives in a
/// thread-local while its World's Baton holder runs, and in the World while
/// it is parked; the Green runtime moves it at each park and resume, so
/// every Lisp thread sees one value, as in GNU. (N-mutator mode needs shared
/// storage instead: a recorded obligation.)
#[cold]
#[doc(hidden)]
pub fn world_state_placeholder() -> Box<dyn std::any::Any> {
    Box::new([0_u64; MEMORY_USE_COUNT_LEN])
}

#[cold]
#[doc(hidden)]
pub fn swap_world_state(slot: &mut dyn std::any::Any) {
    let slot = slot
        .downcast_mut::<[u64; MEMORY_USE_COUNT_LEN]>()
        .expect("carried World state");
    // Teardown can restore a carried World after this OS thread's counter
    // carrier is gone. Leave its saved counts intact when no slot can accept
    // them, and do not attempt to resurrect the destroyed TLS key.
    let _ = THREAD_LOCAL_ALLOCATION_COUNTS.try_with(|counts| {
        counts.flush_interval_retirements();
        *slot = counts.allocated.replace(*slot);
    });
}

#[cfg(test)]
#[path = "tests/p2ht_authority_test.rs"]
mod p2ht_authority;

impl BytecodeInteractiveProbe {
    #[inline]
    #[doc(hidden)]
    pub fn doc_form(&self) -> Option<Value> {
        self.doc_form
    }
    #[inline]
    #[doc(hidden)]
    pub fn interactive(&self) -> Option<Value> {
        self.interactive
    }
    #[inline]
    #[doc(hidden)]
    pub fn slot_count(&self) -> usize {
        self.slot_count
    }
}

impl BytecodeInteractiveProbe {
    #[doc(hidden)]
    pub fn new(slot_count: usize, interactive: Option<Value>, doc_form: Option<Value>) -> Self {
        Self {
            slot_count,
            interactive,
            doc_form,
        }
    }
}

/// VIS read row (lead #1052): the epoch field stays pub(crate) for the
/// crate's own hash-table writers (tagged/mutate.rs) and its JIT offset
/// constant; this copy getter is the cross-crate test route.
#[cfg(any(test, feature = "test-support"))]
impl HashTableStorage {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn switch_epoch(&self) -> u64 {
        self.switch_epoch
    }
}

#[cfg(test)]
pub(crate) mod b13_test_hooks {
    use super::*;
    impl TaggedValue {
        pub(crate) fn replace_vectorlike_sequence_data(self, values: Vec<Value>) -> bool {
            match self.veclike_type() {
                Some(VecLikeType::Vector) => self.replace_vector_data(values),
                Some(VecLikeType::Record) => self.replace_record_data(values),
                _ => false,
            }
        }
    }
    impl HashTableStorage {
        pub(crate) fn get_mut_by_value(
            &mut self,
            value: Value,
            test: HashTableTest,
            symbols_with_pos_enabled: bool,
        ) -> Option<&mut Value> {
            let slot = self.slot_by_value(value, test, symbols_with_pos_enabled)?;
            self.slot_value_mut(slot)
        }
    }
    impl HashTableWeakness {
        pub(crate) fn option_from_gnu_code(code: u8) -> Option<Option<Self>> {
            if code == 0 {
                Some(None)
            } else {
                Self::from_gnu_code(code).map(Some)
            }
        }
    }
}
