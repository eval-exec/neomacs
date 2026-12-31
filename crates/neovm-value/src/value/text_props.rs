//! Text-property interval storage for buffers and strings.
//!
//! GNU Emacs represents text properties as an interval tree rooted from the
//! owning string or buffer.  This module keeps the existing Rust API name
//! (`TextPropertyTable`) for callers while preserving GNU's mutation shape:
//! split at the edit range, change the affected interval plists, and preserve
//! raw interval boundaries.  Higher-level property-change queries decide
//! whether adjacent interval plists are semantically equal.
//!
//! | Knob | Default | Values | Effect |
//! |---|---|---|---|
//! | `NEOMACS_WATCHED_PROP_DEMAND` | `on` | `off`; `on`/`1`/`true`/`yes` | Advance bounded watched-property scans only after another interval is needed; generic cursors remain eager. |

use crate::intern::SymId;
use std::cell::{Cell, OnceCell, Ref, RefCell};
use std::collections::HashMap;
use std::num::NonZeroU64;
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};

use rustc_hash::FxHashSet;

use super::positions::{CharLen, CharPos0, CharRange};
use super::scratch_bridge::{
    push_scratch_gc_root, restore_scratch_gc_roots, save_scratch_gc_roots,
};
use super::{Value, eq_value, equal_value};
use crate::error::{Flow, LispCondition, signal};
use crate::gc_trace::GcTrace;
use crate::tagged::collection_reads::{self, LivePlistJournal};
use crate::tagged::gc::{
    ExposedPlistMutationEpoch, cons_is_exposed_plist, current_exposed_plist_mutation_epoch,
    mark_exposed_plist_pair, mark_exposed_plist_prefix, mark_exposed_plist_spine,
};

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static INTERVAL_BALANCE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn reset_interval_balance_calls_for_test() {
    INTERVAL_BALANCE_CALLS.with(|calls| calls.set(0));
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn interval_balance_calls_for_test() -> usize {
    INTERVAL_BALANCE_CALLS.with(std::cell::Cell::get)
}

// Actual nodes visited by GC operand enumeration, including nil plists.
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEXT_PROPERTY_ROOT_NODE_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn reset_text_property_root_node_visits_for_test() {
    TEXT_PROPERTY_ROOT_NODE_VISITS.with(|visits| visits.set(0));
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn text_property_root_node_visits_for_test() -> usize {
    TEXT_PROPERTY_ROOT_NODE_VISITS.with(std::cell::Cell::get)
}

// ---------------------------------------------------------------------------
// PropertyInterval
// ---------------------------------------------------------------------------

/// Public snapshot of one text-property interval.
///
/// Runtime storage uses the same start/end/plist shape.  This type remains the
/// serialization and inspection shape used by pdump/tests.  Bounds are character
/// positions, matching GNU intervals; buffer owners convert byte positions at
/// the boundary.
#[derive(Clone, Debug)]
pub struct PropertyInterval {
    /// Character position where this interval starts (inclusive).
    pub start: usize,
    /// Character position where this interval ends (exclusive).
    pub end: usize,
    /// Snapshot map for the interval plist.
    pub properties: HashMap<Value, Value>,
    /// Property keys in GNU plist order, newest first.
    #[cfg(feature = "test-support")]
    pub(crate) key_order: Vec<Value>,
    #[cfg(not(feature = "test-support"))]
    pub(crate) key_order: Vec<Value>,
}

/// GNU `object-intervals` shaped run for the complete object partition.
///
/// Bounds are character positions.  Unlike [`PropertyInterval`], this also
/// represents nil-property gaps once an interval tree exists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectIntervalRun {
    start: CharPos0,
    end: CharPos0,
    properties: Vec<(Value, Value)>,
}

impl ObjectIntervalRun {
    pub fn new(start: CharPos0, end: CharPos0, properties: Vec<(Value, Value)>) -> Self {
        Self {
            start,
            end,
            properties,
        }
    }

    pub fn start(&self) -> CharPos0 {
        self.start
    }

    pub fn end(&self) -> CharPos0 {
        self.end
    }

    pub fn properties(&self) -> &[(Value, Value)] {
        &self.properties
    }

    pub fn into_parts(self) -> (CharPos0, CharPos0, Vec<(Value, Value)>) {
        (self.start, self.end, self.properties)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ObjectIntervalPlistRun {
    start: CharPos0,
    end: CharPos0,
    plist: Value,
}

impl ObjectIntervalPlistRun {
    fn new(start: CharPos0, end: CharPos0, plist: Value) -> Self {
        debug_assert!(start.get() <= end.get());
        Self { start, end, plist }
    }

    fn start(&self) -> CharPos0 {
        self.start
    }

    fn end(&self) -> CharPos0 {
        self.end
    }

    fn plist(&self) -> Value {
        self.plist
    }

    fn into_parts(self) -> (CharPos0, CharPos0, Value) {
        (self.start, self.end, self.plist)
    }
}

enum IntervalPlistPublication<'a> {
    Point(IntervalId),
    Runs(&'a [ObjectIntervalPlistRun]),
}

/// A plist spine borrowed from an interval table.
///
/// Keys and values are readable without handing out the mutable conses that
/// hold them. Keep the source rooted across any Lisp evaluation or GC.
#[derive(Clone, Copy)]
pub struct BorrowedIntervalPlist<'a> {
    source: &'a TextPropertyTable,
    position: CharPos0,
    plist: Value,
    watched_props: Option<WatchedPropFlags>,
}

impl<'a> BorrowedIntervalPlist<'a> {
    #[inline]
    fn new(
        source: &'a TextPropertyTable,
        position: CharPos0,
        plist: Value,
        watched_props: Option<WatchedPropFlags>,
    ) -> Self {
        Self {
            source,
            position,
            plist,
            watched_props,
        }
    }

    #[inline]
    pub fn is_nil(self) -> bool {
        self.plist.is_nil()
    }

    /// Pairs in plist order. An incomplete final pair has no value.
    ///
    /// Uses Floyd's tortoise-and-hare cycle detection so circular plists
    /// (possible when Lisp mutates a plist returned by `text-properties-at`)
    /// terminate without looping indefinitely.
    #[inline]
    pub fn entries(self) -> impl Iterator<Item = (Value, Option<Value>)> + use<'a> {
        let mode = self.source.spine_read_mode();
        let mut tail = self.plist;
        let mut slow = self.plist;
        let mut advance_slow = false;
        std::iter::from_fn(move || {
            if !tail.is_cons() {
                return None;
            }
            let (name, rest) = match mode {
                SpineReadMode::Observed => (tail.cons_car(), tail.cons_cdr()),
                SpineReadMode::Unobserved => {
                    (tail.cons_car_unobserved(), tail.cons_cdr_unobserved())
                }
            };
            if !rest.is_cons() {
                tail = Value::NIL;
                return Some((name, None));
            }
            let (value, next_tail) = match mode {
                SpineReadMode::Observed => (rest.cons_car(), rest.cons_cdr()),
                SpineReadMode::Unobserved => {
                    (rest.cons_car_unobserved(), rest.cons_cdr_unobserved())
                }
            };
            tail = next_tail;
            if advance_slow {
                if slow.is_cons() {
                    let slow_rest = match mode {
                        SpineReadMode::Observed => slow.cons_cdr(),
                        SpineReadMode::Unobserved => slow.cons_cdr_unobserved(),
                    };
                    slow = if slow_rest.is_cons() {
                        match mode {
                            SpineReadMode::Observed => slow_rest.cons_cdr(),
                            SpineReadMode::Unobserved => slow_rest.cons_cdr_unobserved(),
                        }
                    } else {
                        Value::NIL
                    };
                }
                if tail.is_cons() && tail.bits() == slow.bits() {
                    tail = Value::NIL;
                }
            }
            advance_slow = !advance_slow;
            Some((name, Some(value)))
        })
    }

    /// The non-cons operand when the plist starts with an atom.
    #[doc(hidden)]
    #[inline]
    pub fn atom(self) -> Option<Value> {
        (!self.plist.is_cons()).then_some(self.plist)
    }

    /// Visit spine elements and the terminal atom without exposing any of the
    /// conses that link them. A caller that needs a bounded structural walk
    /// (for example a fingerprint) can stop even for a cyclic live plist.
    #[doc(hidden)]
    #[inline]
    pub fn spine_cells(self) -> impl Iterator<Item = (Value, Option<Value>)> + use<'a> {
        let mode = self.source.spine_read_mode();
        let mut tail = self.plist;
        std::iter::from_fn(move || {
            if !tail.is_cons() {
                return None;
            }
            let (car, next) = match mode {
                SpineReadMode::Observed => (tail.cons_car(), tail.cons_cdr()),
                SpineReadMode::Unobserved => {
                    (tail.cons_car_unobserved(), tail.cons_cdr_unobserved())
                }
            };
            tail = next;
            Some((car, (!tail.is_cons()).then_some(tail)))
        })
    }

    #[inline]
    pub fn get_eq(self, name: Value) -> Option<Value> {
        let ctx = self.source.spine_read_context();
        if let Some(watched_props) = self.watched_props
            && ctx.watched_flags_current
        {
            let key_flag = WatchedPropFlags::for_key(name);
            if !key_flag.is_empty() && !watched_props.intersects(key_flag) {
                return None;
            }
        }
        plist_value_get_mode(self.plist, name, ctx.mode)
    }

    /// Lookup with the same malformed and circular-list handling as Lisp
    /// `plist-get`.
    #[inline]
    pub fn get(self, name: Value) -> Option<Value> {
        crate::plist::plist_get(self.plist, &name)
    }

    /// Find `name` and remember the last fallback seen before it. A direct
    /// hit ends the walk without examining later conses.
    #[doc(hidden)]
    #[inline]
    pub fn get_eq_with_fallback(
        self,
        name: Value,
        fallback: Value,
    ) -> (Option<Value>, Option<Value>) {
        let mode = self.source.spine_read_mode();
        plist_value_get_with_fallback_mode(self.plist, name, fallback, mode)
    }

    #[inline]
    pub fn eq_spine(self, other: BorrowedIntervalPlist<'_>) -> bool {
        eq_value(&self.plist, &other.plist)
    }

    /// Return the original mutable spine, recording its exposure first.
    pub fn expose_to_lisp(self) -> Value {
        self.source.expose_interval_plist(self.position, self.plist);
        self.plist
    }
}

/// Probe related property names at one character, seating its interval on
/// demand. Subsequent probes read the actual plist of the same interval.
#[doc(hidden)]
/// Result of a single-descent text-property display-stop probe at one character
/// position when overlays, `char-property-alias-alist`, and
/// `default-text-properties` are absent.
#[derive(Clone, Copy, Debug)]
pub enum DirectDisplayStop {
    /// Neither `invisible`, `display`, `composition`, nor `category` is present
    /// in the interval covering `pos`. `until_char` is the exclusive end of
    /// that interval (`None` when the table is empty or `pos` is past the end).
    Clear { until_char: Option<CharPos0> },
    /// At least one display-stop or `category` property is present in the
    /// interval covering `pos`.
    HasRelevantProp {
        /// Direct `invisible` property value in this interval, if present.
        invisible: Option<Value>,
        /// Whether `category` is present (requiring plist resolution on the category).
        has_category: bool,
        /// Exclusive end of this interval.
        until_char: CharPos0,
    },
}

pub struct PointPropertyRead<'a> {
    table: &'a TextPropertyTable,
    pos: CharPos0,
    node: OnceCell<Option<&'a IntervalNode>>,
}

impl PointPropertyRead<'_> {
    /// True when the text-property interval at `self.pos` carries an empty
    /// (`nil`) plist (or the object has no interval tree at all).
    #[inline]
    pub fn is_empty(&self) -> bool {
        if !self.table.interval_tree_present() {
            return true;
        }
        let Some(node) = *self
            .node
            .get_or_init(|| self.table.find_interval(self.pos).map(|(_, node)| node))
        else {
            return true;
        };
        node.plist.is_nil()
    }

    #[inline]
    pub fn get(&self, name: Value) -> Option<Value> {
        if self.node.get().is_none() && self.table.can_prove_name_absent_without_plist_read(name) {
            return None;
        }
        let node = (*self
            .node
            .get_or_init(|| self.table.find_interval(self.pos).map(|(_, node)| node)))?;
        let ctx = self.table.spine_read_context();
        let key_flag = WatchedPropFlags::for_key(name);
        plist_value_get_node(node, name, key_flag, ctx)
    }
}

#[derive(Clone, Copy)]
pub struct BorrowedObjectIntervalPlistRun<'a> {
    source: &'a TextPropertyTable,
    run: ObjectIntervalPlistRun,
}

impl<'a> BorrowedObjectIntervalPlistRun<'a> {
    pub fn start(self) -> CharPos0 {
        self.run.start()
    }

    pub fn end(self) -> CharPos0 {
        self.run.end()
    }

    #[inline]
    pub fn plist(self) -> BorrowedIntervalPlist<'a> {
        BorrowedIntervalPlist::new(self.source, self.run.start(), self.run.plist(), None)
    }
}

impl PartialEq<(usize, usize, Vec<(Value, Value)>)> for ObjectIntervalRun {
    fn eq(&self, other: &(usize, usize, Vec<(Value, Value)>)) -> bool {
        self.start.get() == other.0 && self.end.get() == other.1 && self.properties == other.2
    }
}

impl PropertyInterval {
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    fn new(range: CharRange) -> Self {
        Self {
            start: range.start().get(),
            end: range.end().get(),
            properties: HashMap::new(),
            key_order: Vec::new(),
        }
    }

    fn from_plist(range: CharRange, plist: &[(Value, Value)]) -> Self {
        let mut properties = HashMap::new();
        for (key, value) in plist.iter().rev() {
            properties.insert(*key, *value);
        }
        let mut key_order = Vec::new();
        for (key, _) in plist {
            if !key_order.iter().any(|seen| eq_value(seen, key)) {
                key_order.push(*key);
            }
        }
        Self {
            start: range.start().get(),
            end: range.end().get(),
            properties,
            key_order,
        }
    }

    fn into_plist(self) -> Vec<(Value, Value)> {
        let mut plist = Vec::new();
        for key in &self.key_order {
            if let Some(value) = self.properties.get(key)
                && !plist.iter().any(|(seen, _)| eq_value(seen, key))
            {
                plist.push((*key, *value));
            }
        }
        for (key, value) in self.properties {
            if !plist.iter().any(|(seen, _)| eq_value(seen, &key)) {
                plist.push((key, value));
            }
        }
        plist
    }

    /// Iterate properties in GNU plist order.
    pub fn ordered_properties(&self) -> impl Iterator<Item = (Value, &Value)> {
        self.key_order
            .iter()
            .filter_map(move |key| self.properties.get(key).map(|value| (*key, value)))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct TextPropertyPlistRun {
    range: CharRange,
    plist: Vec<(Value, Value)>,
}

impl TextPropertyPlistRun {
    pub(crate) fn new(range: CharRange, plist: Vec<(Value, Value)>) -> Self {
        Self { range, plist }
    }

    pub(crate) fn range(&self) -> CharRange {
        self.range
    }

    fn into_interval_run(self) -> Option<IntervalRun> {
        (!self.range.is_empty()).then(|| {
            IntervalRun::new_in_char_range(self.range, plist_value_from_pairs(&self.plist))
        })
    }
}

type IntervalPlist = Value;

fn plist_value_from_pairs(plist: &[(Value, Value)]) -> Value {
    let mut items = Vec::with_capacity(plist.len() * 2);
    for (key, value) in plist {
        crate::symbol::SymbolPropertyRevision::observe_category_property(*key, *value);
        items.push(*key);
        items.push(*value);
    }
    Value::list(items)
}

/// Build a fresh plist with new cons cells holding the same keys/values, like
/// GNU `Fcopy_sequence` of an interval plist.  The (atom-or-not) values are
/// shared; only the spine cons cells are new, so an in-place value-cell
/// rewrite of the copy cannot reach the original plist that may have been
/// handed to Lisp by `text-properties-at`.
fn copy_plist_value(plist: Value) -> Value {
    if plist.is_nil() {
        return Value::NIL;
    }
    // One cons walk into a stack buffer, then one list build: every raw
    // split of a propertied interval lands here, and the pairs `Vec` plus
    // the flattened `Vec` it used to build were two heap round trips per
    // copy. Same shape as before -- a dangling odd key is dropped -- and no
    // rooting is needed: the elements are held by `plist` itself, and cons
    // allocation cannot collect (`Value::list_from_slice`).
    let mut items: smallvec::SmallVec<[Value; 16]> = smallvec::SmallVec::new();
    let mut tail = plist;
    while tail.is_cons() {
        let rest = tail.cons_cdr();
        if !rest.is_cons() {
            break;
        }
        items.push(tail.cons_car());
        items.push(rest.cons_car());
        tail = rest.cons_cdr();
    }
    Value::list_from_slice(&items)
}

/// Interned names used by syntax-property queries.
struct SyntaxPropertySymbols {
    syntax_table: SymId,
    category: SymId,
}

struct WatchedPropertySymbols {
    syntax_table: SymId,
    category: SymId,
    invisible: SymId,
    display: SymId,
    line_prefix: SymId,
    wrap_prefix: SymId,
    composition: SymId,
    font_lock_face: SymId,
}

fn watched_property_symbols() -> &'static WatchedPropertySymbols {
    static SYMS: std::sync::OnceLock<WatchedPropertySymbols> = std::sync::OnceLock::new();
    SYMS.get_or_init(|| WatchedPropertySymbols {
        syntax_table: crate::intern::intern("syntax-table"),
        category: crate::intern::intern("category"),
        invisible: crate::intern::intern("invisible"),
        display: crate::intern::intern("display"),
        line_prefix: crate::intern::intern("line-prefix"),
        wrap_prefix: crate::intern::intern("wrap-prefix"),
        composition: crate::intern::intern("composition"),
        font_lock_face: crate::intern::intern("font-lock-face"),
    })
}

/// Compact 8-bit presence summary stored inline on every [`IntervalNode`] (in
/// the same single byte previously occupied by `has_syntax_prop: bool`, adding
/// zero bytes to `IntervalNode`). Each bit records whether the node's plist
/// contains the corresponding well-known display/motion/syntax key, allowing
/// hot scans (`invisible`, `display`, `line-prefix`, `wrap-prefix`,
/// `composition`, `syntax-table`, `category`, `font-lock-face`) to prove key
/// absence on an interval in O(1) without walking unrelated properties.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct WatchedPropFlags(u8);

impl WatchedPropFlags {
    const NONE: Self = Self(0);
    const SYNTAX_TABLE: Self = Self(1 << 0);
    const CATEGORY: Self = Self(1 << 1);
    const INVISIBLE: Self = Self(1 << 2);
    const DISPLAY: Self = Self(1 << 3);
    const LINE_PREFIX: Self = Self(1 << 4);
    const WRAP_PREFIX: Self = Self(1 << 5);
    const COMPOSITION: Self = Self(1 << 6);
    const FONT_LOCK_FACE: Self = Self(1 << 7);

    const SYNTAX_MASK: u8 = Self::SYNTAX_TABLE.0 | Self::CATEGORY.0;
    const DISPLAY_STOP_MASK: u8 =
        Self::INVISIBLE.0 | Self::DISPLAY.0 | Self::COMPOSITION.0 | Self::CATEGORY.0;

    #[inline(always)]
    const fn has_syntax(self) -> bool {
        (self.0 & Self::SYNTAX_MASK) != 0
    }

    #[inline(always)]
    const fn has_display_stop(self) -> bool {
        (self.0 & Self::DISPLAY_STOP_MASK) != 0
    }

    #[inline(always)]
    const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) != 0
    }

    #[inline(always)]
    const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline(always)]
    const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    #[inline(always)]
    const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[inline]
    fn for_key(key: Value) -> Self {
        let Some(id) = key.as_bare_symbol_id() else {
            return Self::NONE;
        };
        let syms = watched_property_symbols();
        if id == syms.syntax_table {
            Self::SYNTAX_TABLE
        } else if id == syms.category {
            Self::CATEGORY
        } else if id == syms.invisible {
            Self::INVISIBLE
        } else if id == syms.display {
            Self::DISPLAY
        } else if id == syms.line_prefix {
            Self::LINE_PREFIX
        } else if id == syms.wrap_prefix {
            Self::WRAP_PREFIX
        } else if id == syms.composition {
            Self::COMPOSITION
        } else if id == syms.font_lock_face {
            Self::FONT_LOCK_FACE
        } else {
            Self::NONE
        }
    }
}

static_assertions::const_assert_eq!(std::mem::size_of::<WatchedPropFlags>(), 1);

fn syntax_property_symbols() -> &'static SyntaxPropertySymbols {
    static SYMS: std::sync::OnceLock<SyntaxPropertySymbols> = std::sync::OnceLock::new();
    SYMS.get_or_init(|| {
        let watched = watched_property_symbols();
        SyntaxPropertySymbols {
            syntax_table: watched.syntax_table,
            category: watched.category,
        }
    })
}

/// Where a newly added key lands in an interval plist.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NewPropertyPosition {
    /// GNU `add_properties`: prepend (what most text-property writes do).
    Prepend,
    /// GNU `plist_put`: append after the last pair (mode-line attribution).
    Append,
}

fn plist_pairs(plist: Value) -> Vec<(Value, Value)> {
    let mut pairs = Vec::new();
    let mut tail = plist;
    while tail.is_cons() {
        let key = tail.cons_car();
        let rest = tail.cons_cdr();
        if !rest.is_cons() {
            break;
        }
        pairs.push((key, rest.cons_car()));
        tail = rest.cons_cdr();
    }
    pairs
}

fn plist_value_prepend_pair(plist: Value, key: Value, value: Value) -> Value {
    crate::symbol::SymbolPropertyRevision::observe_category_property(key, value);
    let saved = save_scratch_gc_roots();
    push_scratch_gc_root(plist);
    push_scratch_gc_root(key);
    push_scratch_gc_root(value);

    let value_cell = Value::cons(value, plist);
    push_scratch_gc_root(value_cell);
    let result = Value::cons(key, value_cell);

    restore_scratch_gc_roots(saved);
    result
}

/// Whether an interval plist spine traversal must record per-cons-cell
/// `collection_reads` dependencies (`Observed`) or may walk spine links
/// unobserved (`Unobserved`) because either no capture is active or the
/// enclosing capture is already guarded by O(1) `text_prop_watched_tick` +
/// `exposed_plist_epoch` dependencies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpineReadMode {
    Observed,
    Unobserved,
}

#[derive(Clone, Copy, Debug)]
struct SpineReadContext {
    mode: SpineReadMode,
    watched_flags_current: bool,
}

#[inline]
fn plist_value_get_node(
    node: &IntervalNode,
    key: Value,
    key_flag: WatchedPropFlags,
    ctx: SpineReadContext,
) -> Option<Value> {
    if ctx.watched_flags_current && !key_flag.is_empty() && !node.watched_props.intersects(key_flag)
    {
        return None;
    }
    plist_value_get_mode(node.plist, key, ctx.mode)
}

#[inline]
fn plist_value_get_impl<const OBSERVED: bool>(plist: Value, key: Value) -> Option<Value> {
    let mut tail = plist;
    while tail.is_cons() {
        let name = if OBSERVED {
            tail.cons_car()
        } else {
            tail.cons_car_unobserved()
        };
        let rest = if OBSERVED {
            tail.cons_cdr()
        } else {
            tail.cons_cdr_unobserved()
        };
        if !rest.is_cons() {
            return None;
        }
        if eq_value(&name, &key) {
            return Some(if OBSERVED {
                rest.cons_car()
            } else {
                rest.cons_car_unobserved()
            });
        }
        tail = if OBSERVED {
            rest.cons_cdr()
        } else {
            rest.cons_cdr_unobserved()
        };
    }
    None
}

#[inline]
fn plist_value_get_mode(plist: Value, key: Value, mode: SpineReadMode) -> Option<Value> {
    match mode {
        SpineReadMode::Observed => plist_value_get_impl::<true>(plist, key),
        SpineReadMode::Unobserved => plist_value_get_impl::<false>(plist, key),
    }
}

#[inline]
fn plist_value_get(plist: Value, key: Value) -> Option<Value> {
    plist_value_get_impl::<true>(plist, key)
}

#[inline]
fn plist_value_get_with_fallback_impl<const OBSERVED: bool>(
    plist: Value,
    name: Value,
    fallback: Value,
) -> (Option<Value>, Option<Value>) {
    let mut fallback_value = None;
    let mut tail = plist;
    while tail.is_cons() {
        let key = if OBSERVED {
            tail.cons_car()
        } else {
            tail.cons_car_unobserved()
        };
        let rest = if OBSERVED {
            tail.cons_cdr()
        } else {
            tail.cons_cdr_unobserved()
        };
        if !rest.is_cons() {
            break;
        }
        if eq_value(&key, &name) {
            let val = if OBSERVED {
                rest.cons_car()
            } else {
                rest.cons_car_unobserved()
            };
            return (Some(val), fallback_value);
        }
        if eq_value(&key, &fallback) {
            let val = if OBSERVED {
                rest.cons_car()
            } else {
                rest.cons_car_unobserved()
            };
            fallback_value = Some(val);
        }
        tail = if OBSERVED {
            rest.cons_cdr()
        } else {
            rest.cons_cdr_unobserved()
        };
    }
    (None, fallback_value)
}

#[inline]
fn plist_value_get_with_fallback_mode(
    plist: Value,
    name: Value,
    fallback: Value,
    mode: SpineReadMode,
) -> (Option<Value>, Option<Value>) {
    match mode {
        SpineReadMode::Observed => {
            plist_value_get_with_fallback_impl::<true>(plist, name, fallback)
        }
        SpineReadMode::Unobserved => {
            plist_value_get_with_fallback_impl::<false>(plist, name, fallback)
        }
    }
}

/// Revisions are local to the mutator. `LispString::clone` can share
/// this link, but interval tables and their views cannot cross owners.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SharedRevision {
    Tracked(u64),
    /// A checked increment exhausted the revision space.
    Escaped,
}

impl SharedRevision {
    const ZERO: Self = Self::Tracked(0);

    fn next(self) -> Self {
        match self {
            Self::Tracked(revision) => revision.checked_add(1).map_or(Self::Escaped, Self::Tracked),
            Self::Escaped => Self::Escaped,
        }
    }

    fn matches(self, observed: Self) -> bool {
        self != Self::Escaped && self == observed
    }
}

impl Default for SharedRevision {
    fn default() -> Self {
        Self::ZERO
    }
}

/// Sticky watch marker recording that an active `collection_reads` capture read
/// this table's interval plist spines unobserved under `text_prop_watched_tick`.
/// Any subsequent typed mutation to this table (or any shallow-clone sibling
/// sharing its `PlistRevisions` family) bumps `text_prop_watched_tick`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum SpineReadWatch {
    #[default]
    Unwatched,
    Watched,
}

#[derive(Clone, Copy, Debug, Default)]
struct PlistRevisionState {
    writes: SharedRevision,
    exposures: SharedRevision,
    spine_watch: SpineReadWatch,
}

/// Observation of typed writes and publication in a shallow-copy family.
/// A writer can preserve its own metadata while a sibling's facts grow
/// stale. Publication instead changes the affected spine's exposure marker;
/// the family exposure revision tells siblings to refresh their sparse index.
/// Trust state of one spine in the native index.
///
/// A `Private` spine is covered by the native property-name index. An
/// `Exposed` spine was handed to Lisp, which can splice it without a typed
/// write; it is covered only by the journaled exposure summary (range scans
/// and read views), and the point-read proof never trusts it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NodePlistState {
    Private,
    Exposed,
}

#[derive(Debug, Default)]
struct PlistRevisions {
    shared: OnceCell<Rc<Cell<PlistRevisionState>>>,
    observed: Cell<PlistRevisionState>,
}

impl Clone for PlistRevisions {
    fn clone(&self) -> Self {
        self.share(self.shared.get().is_some())
    }
}

impl PlistRevisions {
    fn shared(&self) -> &Rc<Cell<PlistRevisionState>> {
        self.shared
            .get_or_init(|| Rc::new(Cell::new(self.observed.get())))
    }

    fn share(&self, has_intervals: bool) -> Self {
        if !has_intervals {
            return Self::default();
        }
        Self {
            shared: OnceCell::from(Rc::clone(self.shared())),
            observed: Cell::new(self.observed.get()),
        }
    }

    fn typed_writes_are_current(&self) -> bool {
        self.shared
            .get()
            .is_none_or(|revision| revision.get().writes.matches(self.observed.get().writes))
    }

    fn exposures_are_current(&self) -> bool {
        self.shared.get().is_none_or(|revision| {
            revision
                .get()
                .exposures
                .matches(self.observed.get().exposures)
        })
    }

    fn remember_current_exposures(&self) {
        if let Some(shared) = self.shared.get() {
            let mut observed = self.observed.get();
            observed.exposures = shared.get().exposures;
            self.observed.set(observed);
        }
    }

    fn exposure_count(&self) -> u64 {
        self.shared
            .get()
            .map_or(0, |shared| match shared.get().exposures {
                SharedRevision::Tracked(revision) => revision,
                SharedRevision::Escaped => u64::MAX,
            })
    }

    fn note_exposure(&self) {
        let shared = self.shared();
        let mut revision = shared.get();
        revision.exposures = revision.exposures.next();
        shared.set(revision);
        self.remember_current_exposures();
    }

    #[inline]
    fn mark_spine_watched(&self) {
        if let Some(shared) = self.shared.get() {
            let mut state = shared.get();
            if state.spine_watch != SpineReadWatch::Watched {
                state.spine_watch = SpineReadWatch::Watched;
                shared.set(state);
            }
            return;
        }
        let mut observed = self.observed.get();
        if observed.spine_watch != SpineReadWatch::Watched {
            observed.spine_watch = SpineReadWatch::Watched;
            self.observed.set(observed);
        }
    }

    #[inline]
    fn note_spine_mutation(&self) {
        let watched = match self.shared.get() {
            Some(shared) => shared.get().spine_watch == SpineReadWatch::Watched,
            None => self.observed.get().spine_watch == SpineReadWatch::Watched,
        };
        if watched {
            collection_reads::bump_text_prop_watched_write_tick();
        }
    }

    fn note_shared_write(&self) {
        self.note_spine_mutation();
        let Some(shared) = self.shared.get() else {
            return;
        };
        if Rc::strong_count(shared) == 1 {
            return;
        }
        let mut revision = shared.get();
        let mut observed = self.observed.get();
        let was_current = revision.writes.matches(observed.writes);
        revision.writes = revision.writes.next();
        shared.set(revision);
        if was_current {
            observed.writes = revision.writes;
            self.observed.set(observed);
        }
    }
}

fn plist_value_put_replace(
    plist: &mut Value,
    key: Value,
    value: Value,
    revisions: &PlistRevisions,
) -> bool {
    crate::symbol::SymbolPropertyRevision::observe_category_property(key, value);
    let mut tail = *plist;
    while tail.is_cons() {
        let name = tail.cons_car();
        let rest = tail.cons_cdr();
        if !rest.is_cons() {
            break;
        }
        if eq_value(&name, &key) {
            let existing = rest.cons_car();
            if eq_value(&existing, &value) {
                return false;
            }
            revisions.note_shared_write();
            rest.set_car_from_text_property_table(value);
            return true;
        }
        tail = rest.cons_cdr();
    }

    // Missing key: prepend the pair onto the EXISTING plist — two new cons
    // cells sharing the old spine, exactly GNU `add_properties`
    // (`i->plist = Fcons (sym, Fcons (val, i->plist))`). The interval owns its
    // plist (splits copy it), so sharing the tail is private. The old code
    // materialized every pair into a Vec and rebuilt the whole plist — n new
    // conses + a Vec per added property, 1,269 times in the type-sim window.
    let old_head = *plist;
    let updated = plist_value_prepend_pair(old_head, key, value);
    if cons_is_exposed_plist(old_head) {
        mark_exposed_plist_pair(updated);
    }
    *plist = updated;
    true
}

/// GNU `plist_put` order: an existing key keeps its position and takes the
/// new value; a key that is absent is appended after the last complete pair.
/// This is the order GNU's mode-line formatter exposes at the END of its
/// pipeline (xdisp store_mode_line_string computes its property list with
/// `plist_put`, so `mode-line-elt-no` lands last when the source plist did
/// not already carry it). `plist_value_put_replace` above mirrors
/// `add_properties`, which PREPENDS; the two are not interchangeable.
fn plist_value_put_replace_appending_new(
    plist: &mut Value,
    key: Value,
    value: Value,
    revisions: &PlistRevisions,
) -> bool {
    crate::symbol::SymbolPropertyRevision::observe_category_property(key, value);
    let mut prev = Value::NIL;
    let mut tail = *plist;
    while tail.is_cons() {
        let name = tail.cons_car();
        let rest = tail.cons_cdr();
        if !rest.is_cons() {
            break;
        }
        if eq_value(&name, &key) {
            let existing = rest.cons_car();
            if eq_value(&existing, &value) {
                return false;
            }
            revisions.note_shared_write();
            rest.set_car_from_text_property_table(value);
            return true;
        }
        prev = tail;
        tail = rest.cons_cdr();
    }

    let saved = save_scratch_gc_roots();
    push_scratch_gc_root(*plist);
    push_scratch_gc_root(key);
    push_scratch_gc_root(value);

    if prev.is_nil() {
        // GNU plist_put's empty/no-complete-pair branch conses in front,
        // keeping any malformed tail.
        let old_head = *plist;
        let value_cell = Value::cons(value, old_head);
        push_scratch_gc_root(value_cell);
        let pair = Value::cons(key, value_cell);
        if cons_is_exposed_plist(old_head) {
            mark_exposed_plist_pair(pair);
        }
        *plist = pair;
    } else {
        let value_cell = Value::cons(value, Value::NIL);
        push_scratch_gc_root(value_cell);
        let pair = Value::cons(key, value_cell);
        if cons_is_exposed_plist(prev) {
            mark_exposed_plist_pair(pair);
        }
        // `prev` is the last complete pair's key cell; its cdr is the pair's
        // value cell, whose cdr is the malformed tail or nil.
        revisions.note_shared_write();
        prev.cons_cdr().set_cdr_from_text_property_table(pair);
    }
    restore_scratch_gc_roots(saved);
    true
}

/// Remove KEY from a property list IN PLACE, mirroring GNU `remove_properties`
/// (src/textprop.c). `text-properties-at` returns the live interval plist, so a
/// captured snapshot aliases these cons cells; rebuilding the plist (the old
/// behavior) left that snapshot stale. Head matches advance the plist pointer
/// without mutating the old head cell; body matches are spliced out via
/// `set_cdr`. Allocates nothing.
fn plist_value_remove(plist: &mut Value, key: Value, revisions: &PlistRevisions) -> bool {
    let mut changed = false;

    // Phase 1: strip matching pairs at the head (GNU advances
    // current_plist = XCDR(XCDR(current_plist)) without mutating the old head).
    let mut current = *plist;
    while current.is_cons() {
        let rest = current.cons_cdr();
        if !rest.is_cons() {
            break;
        }
        if eq_value(&current.cons_car(), &key) {
            current = rest.cons_cdr();
            changed = true;
        } else {
            break;
        }
    }

    // Phase 2: splice out body matches in place
    // (GNU `Fsetcdr (XCDR (tail2), XCDR (XCDR (this)))`).
    let mut tail = current;
    while tail.is_cons() {
        let val_cell = tail.cons_cdr(); // XCDR(tail2)
        if !val_cell.is_cons() {
            break;
        }
        let this = val_cell.cons_cdr(); // next key cell
        if this.is_cons() && eq_value(&this.cons_car(), &key) {
            let this_val = this.cons_cdr();
            if this_val.is_cons() {
                revisions.note_shared_write();
                val_cell.set_cdr_from_text_property_table(this_val.cons_cdr());
                changed = true;
                continue; // stay on the same tail; another match may follow
            }
        }
        tail = this;
    }

    if changed {
        *plist = current;
    }
    changed
}

// ---------------------------------------------------------------------------
// IntervalNode — GNU-shaped internal interval tree node
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct IntervalId(usize, #[cfg(debug_assertions)] u64);

impl IntervalId {
    #[inline(always)]
    fn assign(index: usize, node: &mut IntervalNode) -> Self {
        #[cfg(debug_assertions)]
        {
            static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
            node.generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
            assert_ne!(node.generation, 0, "interval ID generation exhausted");
        }
        Self::assigned(index, node)
    }

    #[inline(always)]
    fn assigned(index: usize, _node: &IntervalNode) -> Self {
        #[cfg(debug_assertions)]
        {
            Self(index, _node.generation)
        }
        #[cfg(not(debug_assertions))]
        {
            Self(index)
        }
    }

    #[inline(always)]
    fn assert_current(self, _node: &IntervalNode) {
        #[cfg(debug_assertions)]
        assert_eq!(_node.generation, self.1, "stale interval ID {}", self.0);
    }
}

impl std::ops::Index<IntervalId> for Vec<IntervalNode> {
    type Output = IntervalNode;

    #[inline(always)]
    fn index(&self, id: IntervalId) -> &IntervalNode {
        let node = &self[id.0];
        id.assert_current(node);
        node
    }
}

impl std::ops::IndexMut<IntervalId> for Vec<IntervalNode> {
    #[inline(always)]
    fn index_mut(&mut self, id: IntervalId) -> &mut IntervalNode {
        let node = &mut self[id.0];
        id.assert_current(node);
        node
    }
}

#[derive(Debug, Default)]
struct IntervalIdMemo {
    index: AtomicUsize,
    #[cfg(debug_assertions)]
    generation: AtomicU64,
}

impl IntervalIdMemo {
    #[inline(always)]
    fn load(&self) -> IntervalId {
        let index = self.index.load(Ordering::Relaxed);
        #[cfg(debug_assertions)]
        {
            IntervalId(index, self.generation.load(Ordering::Relaxed))
        }
        #[cfg(not(debug_assertions))]
        {
            IntervalId(index)
        }
    }

    #[inline(always)]
    fn store(&self, id: IntervalId) {
        self.index.store(id.0, Ordering::Relaxed);
        #[cfg(debug_assertions)]
        self.generation.store(id.1, Ordering::Relaxed);
    }
}

/// Internal interval node.
///
/// This mirrors GNU `struct interval`: each node stores subtree
/// `total_length`, a cached `position`, parent/left/right links, cached bits,
/// and the Lisp plist.  A node's own length is derived from `total_length`
/// minus the left and right subtree lengths, just like GNU's `LENGTH` macro.
#[derive(Clone, Debug)]
struct IntervalNode {
    #[cfg(debug_assertions)]
    generation: u64,
    total_length: CharLen,
    position: CharPos0,
    left: Option<IntervalId>,
    right: Option<IntervalId>,
    parent: Option<IntervalId>,
    /// Compact presence summary for hot display/motion/syntax property keys
    /// (including `syntax-table` and `category`).
    watched_props: WatchedPropFlags,
    plist: IntervalPlist,
}

impl IntervalNode {
    fn new(length: CharLen, position: CharPos0, plist: IntervalPlist) -> Self {
        let watched_props = Self::plist_watched_props(plist);
        Self {
            #[cfg(debug_assertions)]
            generation: 0,
            total_length: length,
            position,
            left: None,
            right: None,
            parent: None,
            watched_props,
            plist,
        }
    }

    fn with_cached(
        length: CharLen,
        position: CharPos0,
        watched_props: WatchedPropFlags,
        plist: IntervalPlist,
    ) -> Self {
        Self {
            #[cfg(debug_assertions)]
            generation: 0,
            total_length: length,
            position,
            left: None,
            right: None,
            parent: None,
            watched_props,
            plist,
        }
    }

    #[inline(always)]
    fn has_syntax_prop(&self) -> bool {
        self.watched_props.has_syntax()
    }

    fn is_empty_plist(&self) -> bool {
        self.plist.is_nil()
    }

    fn plist_watched_props(mut plist: Value) -> WatchedPropFlags {
        if !plist.is_cons() {
            return WatchedPropFlags::NONE;
        }
        let mut flags = WatchedPropFlags::NONE;
        while plist.is_cons() {
            let key = plist.cons_car_unobserved();
            let rest = plist.cons_cdr_unobserved();
            if !rest.is_cons() {
                break;
            }
            flags = flags.union(WatchedPropFlags::for_key(key));
            plist = rest.cons_cdr_unobserved();
        }
        flags
    }

    fn plist_has_syntax_property(mut plist: Value) -> bool {
        let symbols = syntax_property_symbols();
        while plist.is_cons() {
            let key = plist.cons_car();
            let rest = plist.cons_cdr();
            if !rest.is_cons() {
                break;
            }
            if key
                .as_bare_symbol_id()
                .is_some_and(|id| id == symbols.syntax_table || id == symbols.category)
            {
                return true;
            }
            plist = rest.cons_cdr();
        }
        false
    }

    fn refresh_cache(&mut self) {
        self.watched_props = Self::plist_watched_props(self.plist);
    }
}

/// Publication state shared across shallow clones of a single interval plist
/// spine. Recording the monotonic [`ExposedPlistMutationEpoch`] at exposure
/// distinguishes read-only exposure (`text-properties-at`) from an actual
/// external Lisp cons mutation (`setcar`/`setcdr`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum SharedPlistExposure {
    #[default]
    Unexposed,
    ExposedAt(ExposedPlistMutationEpoch),
}

impl SharedPlistExposure {
    #[inline]
    fn is_exposed(self) -> bool {
        matches!(self, Self::ExposedAt(_))
    }

    #[inline]
    fn exposed_epoch(self) -> Option<ExposedPlistMutationEpoch> {
        match self {
            Self::Unexposed => None,
            Self::ExposedAt(epoch) => Some(epoch),
        }
    }

    #[inline]
    fn is_mutated_at(self, current_epoch: ExposedPlistMutationEpoch) -> bool {
        matches!(self, Self::ExposedAt(epoch) if epoch != current_epoch)
    }
}

/// Table-wide mutation status of exposed interval plist spines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExposedMutationStatus {
    /// No interval plist in this table is exposed to Lisp.
    NoneExposed,
    /// One or more interval plists were exposed to Lisp, and zero external
    /// cons writes (`setcar`/`setcdr`) have touched any exposed interval plist
    /// since the earliest exposure.
    AllClean,
    /// At least one exposed interval plist predates an external cons write to
    /// an exposed interval plist and may have been mutated in place.
    SomeMayBeMutated,
}

/// The origin of a nonempty spine. A shallow native copy shares the marker.
/// Independent copies may need indexing before native facts cover their names.
#[derive(Clone, Debug, Default)]
enum PlistProvenance {
    #[default]
    Native,
    Shared(Rc<Cell<SharedPlistExposure>>),
    CopiedLive,
}

impl PlistProvenance {
    #[inline]
    fn is_exposed(&self) -> bool {
        matches!(self, Self::Shared(marker) if marker.get().is_exposed())
    }

    #[inline]
    fn exposed_epoch(&self) -> Option<ExposedPlistMutationEpoch> {
        match self {
            Self::Shared(marker) => marker.get().exposed_epoch(),
            Self::Native | Self::CopiedLive => None,
        }
    }

    #[inline]
    fn is_mutated_exposed_at(&self, current_epoch: ExposedPlistMutationEpoch) -> bool {
        matches!(self, Self::Shared(marker) if marker.get().is_mutated_at(current_epoch))
    }

    #[inline]
    fn is_mutated_exposed(&self) -> bool {
        self.is_mutated_exposed_at(current_exposed_plist_mutation_epoch())
    }

    fn for_copy(&self, copy: IntervalPlist) -> Self {
        if !copy.is_nil() && (matches!(self, Self::CopiedLive) || self.is_mutated_exposed()) {
            Self::CopiedLive
        } else {
            Self::Native
        }
    }

    fn share(&mut self) -> &Rc<Cell<SharedPlistExposure>> {
        if matches!(self, Self::Native) {
            *self = Self::Shared(Rc::new(Cell::new(SharedPlistExposure::Unexposed)));
        }
        let Self::Shared(marker) = self else {
            unreachable!("a copied plist must be indexed before publication or cloning");
        };
        marker
    }
}

#[derive(Clone, Debug)]
struct IntervalRun {
    range: CharRange,
    watched_props: WatchedPropFlags,
    plist: IntervalPlist,
    provenance: PlistProvenance,
    /// How many times this run refreshed its syntax flag. Slice copies the
    /// total onto the table it returns; a dropped run would hide the call.
    #[cfg(test)]
    syntax_refreshes: Cell<usize>,
    /// Set when normalization emitted this run. The tree that keeps the run
    /// records the call.
    #[cfg(test)]
    normalizations: Cell<usize>,
}

impl IntervalRun {
    fn default_in_char_range(range: CharRange) -> Self {
        Self::new_in_char_range(range, Value::NIL)
    }

    fn new_in_char_range(range: CharRange, plist: IntervalPlist) -> Self {
        let watched_props = IntervalNode::plist_watched_props(plist);
        Self {
            range,
            watched_props,
            plist,
            provenance: PlistProvenance::Native,
            #[cfg(test)]
            syntax_refreshes: Cell::new(0),
            #[cfg(test)]
            normalizations: Cell::new(0),
        }
    }

    fn from_node(
        start: CharPos0,
        node: &IntervalNode,
        length: CharLen,
        provenance: PlistProvenance,
    ) -> Self {
        Self {
            range: CharRange::from_start_len(start, length),
            watched_props: node.watched_props,
            plist: node.plist,
            provenance,
            #[cfg(test)]
            syntax_refreshes: Cell::new(0),
            #[cfg(test)]
            normalizations: Cell::new(0),
        }
    }

    #[inline(always)]
    fn has_syntax_prop(&self) -> bool {
        self.watched_props.has_syntax()
    }

    fn start(&self) -> CharPos0 {
        self.range.start()
    }

    fn end(&self) -> CharPos0 {
        self.range.end()
    }

    fn set_start(&mut self, start: CharPos0) {
        self.range = CharRange::new(start, self.end());
    }

    fn set_end(&mut self, end: CharPos0) {
        self.range = CharRange::new(self.start(), end);
    }

    fn shift_by(&mut self, offset: CharLen) {
        self.range = CharRange::new(self.start().add_len(offset), self.end().add_len(offset));
    }

    fn len(&self) -> CharLen {
        self.range.len()
    }

    fn is_empty_plist(&self) -> bool {
        self.plist.is_nil()
    }

    fn refresh_cache(&mut self) {
        #[cfg(test)]
        self.syntax_refreshes.set(self.syntax_refreshes.get() + 1);
        self.watched_props = IntervalNode::plist_watched_props(self.plist);
    }

    fn replace_with_fresh_plist(&mut self, plist: IntervalPlist) {
        self.plist = plist;
        self.provenance = PlistProvenance::Native;
        self.refresh_cache();
    }

    fn replace_with_copied_plist(&mut self, plist: IntervalPlist) {
        self.provenance = self.provenance.for_copy(plist);
        self.plist = plist;
        self.refresh_cache();
    }

    fn to_node(&self) -> IntervalNode {
        IntervalNode::with_cached(
            self.len(),
            self.range.start(),
            self.watched_props,
            self.plist,
        )
    }
}

/// GNU counts every logical allocation, including reused slots, and reports
/// the live count after sweep (alloc.c:`make_interval`, `sweep_intervals`).
/// Retirements published by mutators at a statistics read or owner handoff.
static INTERVALS_RETIRED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn publish_interval_retirements(count: u64) {
    if count != 0 {
        INTERVALS_RETIRED.fetch_add(count, Ordering::Relaxed);
    }
}

/// Nodes still owned by a live interval tree, given the allocated total (the
/// `Intervals` slot of the per-mutator memory-use accounting, summed over
/// owners by the caller).
#[inline]
pub(crate) fn intervals_live_from(allocated: u64) -> u64 {
    crate::value::flush_interval_retirements();
    allocated.saturating_sub(INTERVALS_RETIRED.load(Ordering::Relaxed))
}

#[derive(Clone, Debug, Default)]
struct TrackedPlistSlot {
    provenance: PlistProvenance,
    subtree_exposed: bool,
}

/// Allocated on publication, a real shallow clone, or import of a spine with
/// unresolved names. Slots follow the node arena, including its vacant slots.
/// The index owns provenance and derived facts. Lisp roots stay in the nodes.
#[derive(Debug, Default)]
struct TrackedPlists {
    slots: Vec<TrackedPlistSlot>,
    native_owners: Option<Rc<()>>,
    exposed: FxHashSet<IntervalId>,
    /// Earliest `ExposedPlistMutationEpoch` among all currently exposed nodes
    /// in `self.exposed`. When `Some(epoch)` equals
    /// `current_exposed_plist_mutation_epoch()`, every exposed spine in this
    /// table is provably unmutated by external Lisp `setcar`/`setcdr`.
    earliest_exposed_epoch: Option<ExposedPlistMutationEpoch>,
    pending_copies: FxHashSet<IntervalId>,
    names: ExposedNameCache,
    #[cfg(test)]
    exposure_updates: Cell<usize>,
}

impl TrackedPlists {
    fn with_slots(len: usize) -> Self {
        Self {
            slots: vec![TrackedPlistSlot::default(); len],
            ..Self::default()
        }
    }

    #[inline]
    fn record_exposed_epoch(&mut self, epoch: Option<ExposedPlistMutationEpoch>) {
        if let Some(epoch) = epoch {
            self.earliest_exposed_epoch = Some(
                self.earliest_exposed_epoch
                    .map_or(epoch, |cur| cur.min(epoch)),
            );
        }
    }

    fn recompute_earliest_exposed_epoch(&mut self) {
        self.earliest_exposed_epoch = self
            .exposed
            .iter()
            .filter_map(|&id| self.slots[id.0].provenance.exposed_epoch())
            .min();
    }

    #[inline]
    fn exposed_mutation_status(&self) -> ExposedMutationStatus {
        match self.earliest_exposed_epoch {
            None => ExposedMutationStatus::NoneExposed,
            Some(earliest) if earliest == current_exposed_plist_mutation_epoch() => {
                ExposedMutationStatus::AllClean
            }
            Some(_) => ExposedMutationStatus::SomeMayBeMutated,
        }
    }

    #[inline]
    fn has_mutated_exposed_nodes(&self) -> bool {
        self.exposed_mutation_status() == ExposedMutationStatus::SomeMayBeMutated
    }

    fn can_release(&self) -> bool {
        self.exposed.is_empty()
            && self.pending_copies.is_empty()
            && self
                .native_owners
                .as_ref()
                .is_none_or(|owners| Rc::strong_count(owners) == 1)
            && !self.slots.iter().any(|slot| {
                matches!(&slot.provenance, PlistProvenance::Shared(marker)
                    if Rc::strong_count(marker) != 1)
            })
    }

    fn subtree_has_exposure(&self, id: Option<IntervalId>) -> bool {
        id.is_some_and(|id| self.slots[id.0].subtree_exposed)
    }

    fn update_subtree_exposure(&mut self, nodes: &[IntervalNode], id: IntervalId) -> bool {
        #[cfg(test)]
        self.exposure_updates.set(self.exposure_updates.get() + 1);
        let node = &nodes[id.0];
        id.assert_current(node);
        let exposed = self.slots[id.0].provenance.is_exposed()
            || self.subtree_has_exposure(node.left)
            || self.subtree_has_exposure(node.right);
        std::mem::replace(&mut self.slots[id.0].subtree_exposed, exposed) != exposed
    }

    fn propagate(&mut self, nodes: &[IntervalNode], mut id: Option<IntervalId>) {
        while let Some(current) = id {
            if !self.update_subtree_exposure(nodes, current) {
                break;
            }
            id = nodes[current.0].parent;
        }
    }

    fn rebuild(&mut self, nodes: &[IntervalNode], root: Option<IntervalId>) {
        self.exposed.clear();
        self.earliest_exposed_epoch = None;
        self.pending_copies.clear();
        self.rebuild_subtree(nodes, root);
        self.names.clear();
    }

    fn rebuild_subtree(&mut self, nodes: &[IntervalNode], root: Option<IntervalId>) {
        let Some(id) = root else { return };
        let node = &nodes[id.0];
        self.rebuild_subtree(nodes, node.left);
        self.rebuild_subtree(nodes, node.right);
        let exposed_epoch = self.slots[id.0].provenance.exposed_epoch();
        let is_copied = matches!(self.slots[id.0].provenance, PlistProvenance::CopiedLive);
        if let Some(epoch) = exposed_epoch {
            self.exposed.insert(id);
            self.record_exposed_epoch(Some(epoch));
        }
        if is_copied {
            self.pending_copies.insert(id);
        }
        self.update_subtree_exposure(nodes, id);
    }

    fn sync_node_membership(&mut self, id: IntervalId) -> bool {
        let exposed_epoch = self.slots[id.0].provenance.exposed_epoch();
        let exposed = exposed_epoch.is_some();
        let changed = if exposed {
            let inserted = self.exposed.insert(id);
            self.record_exposed_epoch(exposed_epoch);
            inserted
        } else {
            let removed = self.exposed.remove(&id);
            if removed {
                if self.exposed.is_empty() {
                    self.earliest_exposed_epoch = None;
                } else {
                    self.recompute_earliest_exposed_epoch();
                }
            }
            removed
        };
        // A new root can keep the same membership when it retains the tail.
        if exposed || changed {
            self.names.clear();
        }
        if matches!(self.slots[id.0].provenance, PlistProvenance::CopiedLive) {
            self.pending_copies.insert(id);
        } else {
            self.pending_copies.remove(&id);
        }
        changed
    }
}

/// Counters for tests that used to read process-wide thread locals. Each
/// count stays on the tree the test holds, including totals copied off runs
/// that the operation then drops.
#[cfg(test)]
#[derive(Debug, Default)]
struct IntervalTestCounts {
    point_lookups: Cell<usize>,
    provenance_reads: Cell<usize>,
    exposed_id_loans: Cell<usize>,
    normalizations: Cell<usize>,
    syntax_refreshes: Cell<usize>,
    observation_refreshes: Cell<usize>,
    syntax_range_searches: Cell<usize>,
    syntax_ignore_checks: Cell<usize>,
}

#[derive(Debug, Default)]
struct IntervalTree {
    root: Option<IntervalId>,
    nodes: Vec<IntervalNode>,
    /// Vacant slots are unreachable from root. Their parent field links the
    /// free list, as in GNU's interval allocator.
    free_head: Option<IntervalId>,
    free_len: usize,
    tracked_plists: RefCell<Option<Box<TrackedPlists>>>,
    #[cfg(test)]
    exposed_search_visits: Cell<usize>,
    #[cfg(test)]
    test_counts: IntervalTestCounts,
    /// Positional last-descent memo for `find_id`: `(start, end, id)` of the most
    /// recently located interval, tagged with the tree version it was valid for.
    /// A lookup that lands inside `[start, end)` returns in O(1) instead of
    /// re-descending the order-statistic tree O(log n). font-lock reads text
    /// properties at adjacent positions, so consecutive lookups overwhelmingly hit
    /// the same interval. GNU's `find_interval` re-descends from the root on every
    /// call, so this beats it.
    ///
    /// Stored as plain atomics (not a `Cell`) because `TextPropertyTable` once
    /// backed a process-wide empty sentinel; it holds Lisp values and is now
    /// confined to its mutator thread like them. Structural and positional
    /// edits bump `version`. A lookup trusts the memo only
    /// when `cache_gen == gen`, so any such mutation invalidates it. Plist-value
    /// changes (`set_node_plist`) deliberately do NOT bump `version`: they move no
    /// interval boundary, the `pos -> interval` mapping is unchanged, and the
    /// caller reads the node's plist fresh via the returned id. Access is
    /// cooperatively single-threaded, so `Relaxed` ordering suffices and the memo
    /// cannot tear. `find_id_uncached` (test-only) plus a randomized differential
    /// test prove the memo never disagrees with a fresh descent.
    version: AtomicU64,
    cache_gen: MemoGeneration,
    cache_start: AtomicUsize,
    cache_end: AtomicUsize,
    cache_id: IntervalIdMemo,
    /// In-order-last node memo for `prune_trailing_empty_intervals`, keyed by
    /// `version` exactly like the find memo (see `rightmost_id_memo`).
    rightmost_gen: MemoGeneration,
    rightmost_id_cache: IntervalIdMemo,
}

impl Drop for IntervalTree {
    fn drop(&mut self) {
        self.credit_remaining_live_nodes();
    }
}

/// Generation tag pairing a memo with the tree version it was computed for.
///
/// A newtype with its own `Default` so that "no memo yet" is the value a
/// container gets for free. `IntervalTree` previously derived `Default`, which
/// produced `cache_gen == 0` -- equal to the starting `version` -- so a
/// brand-new tree reported its memo VALID while `cache_id` still pointed at a
/// node that did not exist. The containment check masked it (`0 <= pos && pos
/// < 0` never holds) until the sequential finger's `pos == cache_end` arm,
/// which IS satisfied at position 0, indexed an empty node vec.
///
/// Encoding the empty state here rather than in a hand-written `Default` means
/// the derive is correct again: adding a field cannot silently reintroduce the
/// bug, and every construction path gets the sentinel without having to know
/// about it.
#[derive(Debug)]
struct MemoGeneration(AtomicU64);

impl MemoGeneration {
    /// No memo has been stored. Distinct from every real version, which start
    /// at 0 and only increment.
    const EMPTY: u64 = u64::MAX;

    #[inline]
    fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    #[inline]
    fn set(&self, version: u64) {
        self.0.store(version, Ordering::Relaxed);
    }
}

impl Default for MemoGeneration {
    fn default() -> Self {
        Self(AtomicU64::new(Self::EMPTY))
    }
}

impl Clone for IntervalTree {
    fn clone(&self) -> Self {
        // Vacant slots are copied to keep the links stable but carry no charge.
        crate::value::add_wrapping(
            crate::tagged::gc::MemoryUseCountSlot::Intervals,
            self.live_node_count() as u64,
        );
        let tracking = (!self.is_empty()).then(|| {
            // A real native clone can publish or edit the same spines.
            let mut entry = self.tracked_plists.borrow_mut();
            let tracked =
                entry.get_or_insert_with(|| Box::new(TrackedPlists::with_slots(self.nodes.len())));
            let owners = tracked.native_owners.get_or_insert_with(|| Rc::new(()));
            for (node, slot) in self.nodes.iter().zip(&mut tracked.slots) {
                if !node.plist.is_nil() {
                    slot.provenance.share();
                }
            }
            Box::new(TrackedPlists {
                slots: tracked.slots.clone(),
                native_owners: Some(Rc::clone(owners)),
                ..TrackedPlists::default()
            })
        });
        // A clone starts with a fresh (empty) memo; it will populate its own.
        let cloned = Self {
            root: self.root,
            nodes: self.nodes.clone(),
            free_head: self.free_head,
            free_len: self.free_len,
            tracked_plists: RefCell::new(tracking),
            #[cfg(test)]
            exposed_search_visits: Cell::new(0),
            #[cfg(test)]
            test_counts: IntervalTestCounts::default(),
            version: AtomicU64::new(0),
            cache_gen: MemoGeneration::default(),
            cache_start: AtomicUsize::new(0),
            cache_end: AtomicUsize::new(0),
            cache_id: IntervalIdMemo::default(),
            rightmost_gen: MemoGeneration::default(),
            rightmost_id_cache: IntervalIdMemo::default(),
        };
        cloned.refresh_exposed_nodes();
        cloned
    }
}

/// Process policy for bounded watched-property scans. It contains no Lisp
/// state; `OnceLock` publishes one immutable selector to concurrent readers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WatchedPropDemandMode {
    Off,
    On,
}

fn parse_watched_prop_demand_mode(value: Option<&str>) -> WatchedPropDemandMode {
    if value.is_none_or(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "on" | "1" | "true" | "yes"
        )
    }) {
        WatchedPropDemandMode::On
    } else {
        WatchedPropDemandMode::Off
    }
}

/// Only an absent setting selects the default; a present non-Unicode
/// setting keeps the explicit OFF path. This pure parser retains no state and
/// can be called concurrently.
fn parse_watched_prop_demand_os_mode(value: Option<&std::ffi::OsStr>) -> WatchedPropDemandMode {
    match value {
        None => parse_watched_prop_demand_mode(None),
        Some(value) => value.to_str().map_or(WatchedPropDemandMode::Off, |value| {
            parse_watched_prop_demand_mode(Some(value))
        }),
    }
}

#[cfg(test)]
thread_local! {
    static WATCHED_PROP_DEMAND_OVERRIDE: std::cell::Cell<Option<WatchedPropDemandMode>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn with_watched_prop_demand_mode_for_test<T>(
    mode: WatchedPropDemandMode,
    body: impl FnOnce() -> T,
) -> T {
    let restore = crate::tls_scope::TlsScope::new(&WATCHED_PROP_DEMAND_OVERRIDE, Some(mode));
    let result = body();
    drop(restore);
    result
}

#[inline]
fn watched_prop_demand_mode() -> WatchedPropDemandMode {
    #[cfg(test)]
    if let Some(mode) = WATCHED_PROP_DEMAND_OVERRIDE.with(std::cell::Cell::get) {
        return mode;
    }
    static MODE: std::sync::OnceLock<WatchedPropDemandMode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        parse_watched_prop_demand_os_mode(
            std::env::var_os("NEOMACS_WATCHED_PROP_DEMAND").as_deref(),
        )
    })
}

/// Forward in-order iterator over a tree's intervals (see [`IntervalTree::cursor_at`]).
/// Yields `(start, end, &node)` per interval; `start` is carried via `interval_end`
/// so no `find_id` re-descent (or stale per-node position) is ever needed after the
/// initial seat.
struct IntervalCursor<'a> {
    tree: &'a IntervalTree,
    next: Option<(CharPos0, IntervalId)>,
}

impl<'a> Iterator for IntervalCursor<'a> {
    type Item = (CharPos0, CharPos0, &'a IntervalNode);

    fn next(&mut self) -> Option<Self::Item> {
        let (start, id) = self.next?;
        let end = self.tree.interval_end(start, id);
        let node = &self.tree.nodes[id];
        self.next = self.tree.next_id(id).map(|next_id| (end, next_id));
        Some((start, end, node))
    }
}

/// Backward in-order iterator over a tree's intervals (see
/// [`IntervalTree::reverse_cursor_at`]). Yields `(start, end, &node)` for the
/// interval containing the seed position, then each preceding interval; the
/// predecessor's start is derived as `start - node_len(prev)`, never from the
/// dead per-node position.
struct ReverseIntervalCursor<'a> {
    tree: &'a IntervalTree,
    next: Option<(CharPos0, IntervalId)>,
}

impl<'a> Iterator for ReverseIntervalCursor<'a> {
    type Item = (CharPos0, CharPos0, &'a IntervalNode);

    fn next(&mut self) -> Option<Self::Item> {
        let (start, id) = self.next?;
        let end = self.tree.interval_end(start, id);
        let node = &self.tree.nodes[id];
        self.next = self.tree.prev_id(id).map(|prev_id| {
            let prev_start = start.saturating_sub_len(self.tree.node_len(prev_id));
            (prev_start, prev_id)
        });
        Some((start, end, node))
    }
}

impl IntervalTree {
    fn new() -> Self {
        Self::default()
    }

    fn has_tracking(&self) -> bool {
        self.tracked_plists.borrow().is_some()
    }

    /// The caller has reconciled its revisions and every pending copy.
    fn release_unused_tracking(&self) {
        let mut tracking = self.tracked_plists.borrow_mut();
        if tracking.as_deref().is_some_and(TrackedPlists::can_release) {
            *tracking = None;
        }
    }

    fn plist_provenance(&self, id: IntervalId) -> PlistProvenance {
        #[cfg(test)]
        self.test_counts
            .provenance_reads
            .set(self.test_counts.provenance_reads.get() + 1);
        self.tracked_plists
            .borrow()
            .as_deref()
            .map_or(PlistProvenance::Native, |tracked| {
                tracked.slots[id.0].provenance.clone()
            })
    }

    fn copied_plist_provenance(&self, id: IntervalId, copy: IntervalPlist) -> PlistProvenance {
        self.tracked_plists
            .borrow()
            .as_deref()
            .map_or(PlistProvenance::Native, |tracked| {
                tracked.slots[id.0].provenance.for_copy(copy)
            })
    }

    /// Publish the original spine before handing it to Lisp. A marker shared
    /// by native owners can publish more than one local node.
    fn expose_plist_at(&self, id: IntervalId) -> bool {
        let plist = self.nodes[id].plist;
        if plist.is_nil() {
            return false;
        }
        let mut entry = self.tracked_plists.borrow_mut();
        let tracked =
            entry.get_or_insert_with(|| Box::new(TrackedPlists::with_slots(self.nodes.len())));
        if tracked.exposed.contains(&id) {
            // A typed prepend (`put-text-property`) may have added new head
            // cells since initial exposure; mark any unmarked prefix in O(1).
            mark_exposed_plist_prefix(plist);
            return false;
        }
        // Mark the exposed spine and publish the JIT barrier window BEFORE
        // capturing the mutation epoch so no subsequent Lisp `setcar`/`setcdr`
        // (interpreter or JIT) can escape undetected.
        mark_exposed_plist_spine(plist);
        let epoch = current_exposed_plist_mutation_epoch();
        let marker = tracked.slots[id.0].provenance.share();
        let unique = Rc::strong_count(marker) == 1;
        if !marker.get().is_exposed() {
            marker.set(SharedPlistExposure::ExposedAt(epoch));
        }
        let recorded_epoch = marker.get().exposed_epoch();
        if unique {
            tracked.exposed.insert(id);
            tracked.record_exposed_epoch(recorded_epoch);
            tracked.names.clear();
            tracked.propagate(&self.nodes, Some(id));
        } else {
            tracked.rebuild(&self.nodes, self.root);
        }
        true
    }

    /// Batch publication rebuilds membership at most once.
    fn expose_plists_at_runs(&self, runs: &[ObjectIntervalPlistRun]) -> bool {
        let mut runs = runs.iter().filter(|run| run.plist().is_cons()).peekable();
        if runs.peek().is_none() {
            return false;
        }
        let mut entry = self.tracked_plists.borrow_mut();
        let tracked =
            entry.get_or_insert_with(|| Box::new(TrackedPlists::with_slots(self.nodes.len())));
        let mut published = false;
        for run in runs {
            let (_, id) = self
                .find_id(run.start())
                .expect("a published run is seated in its original table");
            let plist = self.nodes[id].plist;
            mark_exposed_plist_spine(plist);
            let epoch = current_exposed_plist_mutation_epoch();
            let marker = tracked.slots[id.0].provenance.share();
            if !marker.get().is_exposed() {
                marker.set(SharedPlistExposure::ExposedAt(epoch));
                published = true;
            }
        }
        if published {
            tracked.rebuild(&self.nodes, self.root);
        }
        published
    }

    /// Reconcile a foreign publication or remap membership after compaction.
    fn refresh_exposed_nodes(&self) {
        if let Some(tracked) = self.tracked_plists.borrow_mut().as_deref_mut() {
            tracked.rebuild(&self.nodes, self.root);
        }
    }

    /// Table reconciliation observes copied names before accepting a proof.
    fn with_fresh_copy_nodes<R>(&self, f: impl FnOnce(&FxHashSet<IntervalId>) -> R) -> R {
        match self.tracked_plists.borrow().as_deref() {
            Some(tracked) => f(&tracked.pending_copies),
            None => f(&FxHashSet::default()),
        }
    }

    fn finish_fresh_copy_nodes(&self) {
        if let Some(tracked) = self.tracked_plists.borrow_mut().as_deref_mut() {
            for id in tracked.pending_copies.drain() {
                tracked.slots[id.0].provenance = PlistProvenance::Native;
            }
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn has_exposed_nodes(&self) -> bool {
        self.tracked_plists
            .borrow()
            .as_deref()
            .is_some_and(|tracked| tracked.subtree_has_exposure(self.root))
    }

    fn has_mutated_exposed_nodes(&self) -> bool {
        self.has_mutated_exposed_nodes_at(current_exposed_plist_mutation_epoch())
    }

    #[inline]
    fn has_mutated_exposed_nodes_at(&self, current_epoch: ExposedPlistMutationEpoch) -> bool {
        self.tracked_plists
            .borrow()
            .as_deref()
            .is_some_and(|tracked| {
                tracked.subtree_has_exposure(self.root)
                    && matches!(
                        tracked.earliest_exposed_epoch,
                        Some(earliest) if earliest != current_epoch
                    )
            })
    }

    fn earliest_exposed_epoch(&self) -> Option<ExposedPlistMutationEpoch> {
        self.tracked_plists
            .borrow()
            .as_deref()
            .and_then(|tracked| tracked.earliest_exposed_epoch)
    }

    /// The caller has confirmed the family revisions; check the remaining
    /// unindexed state and release tracking in the same borrow.
    /// Returns `(all_covered, has_clean_exposures)`.
    fn unindexed_plists_absent_and_release_at(
        &self,
        current_epoch: ExposedPlistMutationEpoch,
    ) -> (bool, bool) {
        let mut tracking = self.tracked_plists.borrow_mut();
        let Some(tracked) = tracking.as_deref_mut() else {
            return (true, false);
        };
        let has_exposed = tracked.subtree_has_exposure(self.root);
        let has_mutated_exposure = has_exposed
            && matches!(
                tracked.earliest_exposed_epoch,
                Some(earliest) if earliest != current_epoch
            );
        let absent = !has_mutated_exposure && tracked.pending_copies.is_empty();
        if absent && tracked.can_release() {
            *tracking = None;
            return (true, false);
        }
        (absent, has_exposed && !has_mutated_exposure)
    }

    /// Sparse access after reconciliation. The callback reads the named
    /// nodes while their membership is borrowed.
    fn with_exposed_nodes<R>(&self, f: impl FnOnce(&FxHashSet<IntervalId>) -> R) -> R {
        match self.tracked_plists.borrow().as_deref() {
            Some(tracked) => {
                #[cfg(test)]
                self.test_counts
                    .exposed_id_loans
                    .set(self.test_counts.exposed_id_loans.get() + 1);
                f(&tracked.exposed)
            }
            None => f(&FxHashSet::default()),
        }
    }

    fn exposed_may_contain_any(&self, names: &[Value]) -> bool {
        let tracking = self.tracked_plists.borrow();
        tracking.as_deref().is_some_and(|tracked| {
            tracked.subtree_has_exposure(self.root)
                && tracked
                    .names
                    .may_contain_any(names, || self.summarize_exposed_plists(tracked))
        })
    }

    fn inspect_exposed_names<R>(
        &self,
        query: impl FnOnce(&ConservativePropertyNames, bool) -> R,
    ) -> Option<R> {
        let tracking = self.tracked_plists.borrow();
        let tracked = tracking.as_deref()?;
        tracked
            .names
            .inspect(|| self.summarize_exposed_plists(tracked), query)
    }

    #[cold]
    fn node_plist_state(&self, tracked: &TrackedPlists, id: IntervalId) -> NodePlistState {
        if tracked.slots[id.0].provenance.is_exposed() {
            NodePlistState::Exposed
        } else {
            NodePlistState::Private
        }
    }

    fn summarize_exposed_plists(
        &self,
        tracked: &TrackedPlists,
    ) -> (ConservativePropertyNames, bool) {
        #[cfg(test)]
        self.test_counts
            .exposed_id_loans
            .set(self.test_counts.exposed_id_loans.get() + 1);
        ExposedNameCache::summarize(tracked.exposed.iter().map(|&id| {
            debug_assert_eq!(
                self.node_plist_state(tracked, id),
                NodePlistState::Exposed,
                "only exposed spines may enter the journaled exposure summary"
            );
            let node = &self.nodes[id];
            (node.plist, node.has_syntax_prop())
        }))
    }

    /// Whether both the live plists and the indexed facts agree that exposed
    /// intervals carry neither syntax key. Private intervals may carry them.
    fn exposed_plists_are_syntax_neutral(&self) -> bool {
        !self.has_mutated_exposed_nodes()
            || self
                .inspect_exposed_names(|_, neutral| neutral)
                .unwrap_or(false)
    }

    /// Read category absence and syntax neutrality from the same synopsis.
    /// Missing evidence cannot admit a category-independent scan.
    fn exposed_syntax_neutrality_without_category(&self) -> Option<bool> {
        self.inspect_exposed_names(|names, neutral| {
            if neutral {
                return Some(true);
            }
            let [_, category] = syntax_relevant_names();
            (names.presence(category) == PropertyNamePresence::DefinitelyAbsent).then_some(false)
        })
        .flatten()
    }

    fn propagate_subtree_exposure(&mut self, id: Option<IntervalId>) {
        if let Some(tracked) = self.tracked_plists.get_mut().as_deref_mut() {
            tracked.propagate(&self.nodes, id);
        }
    }

    /// Return the full bounds of the first exposed interval touching the query
    /// that may have been externally mutated since exposure.
    fn mutated_exposed_range_in(&self, range: CharRange) -> Option<CharRange> {
        debug_assert!(!range.is_empty());
        let root = self.root?;
        let tracking = self.tracked_plists.borrow();
        let tracked = tracking.as_deref()?;
        if !tracked.slots[root.0].subtree_exposed || !tracked.has_mutated_exposed_nodes() {
            return None;
        }
        let current_epoch = current_exposed_plist_mutation_epoch();
        let pos = range.start();
        // The position memo covers geometry. Read the node's current
        // exposure separately because publication moves no boundaries.
        if self.cache_gen.get() == self.version.load(Ordering::Relaxed) {
            let start = CharPos0::new(self.cache_start.load(Ordering::Relaxed));
            let end = CharPos0::new(self.cache_end.load(Ordering::Relaxed));
            if start <= pos && pos < end {
                if tracked.slots[self.cache_id.load().0]
                    .provenance
                    .is_mutated_exposed_at(current_epoch)
                {
                    return Some(CharRange::new(start, end));
                }
                if range.end() <= end {
                    return None;
                }
            }
        }
        self.first_mutated_exposed_range(tracked, Some(root), CharPos0::ZERO, pos, current_epoch)
            .filter(|exposed| exposed.start() < range.end())
    }

    /// Return the full bounds of the first exposed interval touching the query
    /// regardless of whether it has been mutated externally.
    #[cfg(test)]
    fn exposed_range_in(&self, range: CharRange) -> Option<CharRange> {
        debug_assert!(!range.is_empty());
        let root = self.root?;
        let tracking = self.tracked_plists.borrow();
        let tracked = tracking.as_deref()?;
        if !tracked.slots[root.0].subtree_exposed {
            return None;
        }
        let pos = range.start();
        if self.cache_gen.get() == self.version.load(Ordering::Relaxed) {
            let start = CharPos0::new(self.cache_start.load(Ordering::Relaxed));
            let end = CharPos0::new(self.cache_end.load(Ordering::Relaxed));
            if start <= pos && pos < end {
                if tracked.slots[self.cache_id.load().0]
                    .provenance
                    .is_exposed()
                {
                    return Some(CharRange::new(start, end));
                }
                if range.end() <= end {
                    return None;
                }
            }
        }
        self.first_exposed_range(tracked, Some(root), CharPos0::ZERO, pos)
            .filter(|exposed| exposed.start() < range.end())
    }

    /// The contiguous in-order partition restricts the walk to the search
    /// path for pos and the path to the next mutated exposed node.
    fn first_mutated_exposed_range(
        &self,
        tracked: &TrackedPlists,
        root: Option<IntervalId>,
        subtree_start: CharPos0,
        pos: CharPos0,
        current_epoch: ExposedPlistMutationEpoch,
    ) -> Option<CharRange> {
        let id = root?;
        #[cfg(test)]
        self.exposed_search_visits
            .set(self.exposed_search_visits.get() + 1);
        let node = &self.nodes[id];
        let slot = &tracked.slots[id.0];
        let subtree_end = subtree_start.add_len(node.total_length);
        if !slot.subtree_exposed || subtree_end <= pos {
            return None;
        }
        let start = subtree_start.add_len(self.subtree_len(node.left));
        if pos < start
            && let Some(range) = self.first_mutated_exposed_range(
                tracked,
                node.left,
                subtree_start,
                pos,
                current_epoch,
            )
        {
            return Some(range);
        }
        let end = subtree_end.saturating_sub_len(self.subtree_len(node.right));
        if pos < end && slot.provenance.is_mutated_exposed_at(current_epoch) {
            return Some(CharRange::new(start, end));
        }
        self.first_mutated_exposed_range(tracked, node.right, end, pos, current_epoch)
    }

    #[cfg(test)]
    fn first_exposed_range(
        &self,
        tracked: &TrackedPlists,
        root: Option<IntervalId>,
        subtree_start: CharPos0,
        pos: CharPos0,
    ) -> Option<CharRange> {
        let id = root?;
        self.exposed_search_visits
            .set(self.exposed_search_visits.get() + 1);
        let node = &self.nodes[id];
        let slot = &tracked.slots[id.0];
        let subtree_end = subtree_start.add_len(node.total_length);
        if !slot.subtree_exposed || subtree_end <= pos {
            return None;
        }
        let start = subtree_start.add_len(self.subtree_len(node.left));
        if pos < start
            && let Some(range) = self.first_exposed_range(tracked, node.left, subtree_start, pos)
        {
            return Some(range);
        }
        let end = subtree_end.saturating_sub_len(self.subtree_len(node.right));
        if pos < end && slot.provenance.is_exposed() {
            return Some(CharRange::new(start, end));
        }
        self.first_exposed_range(tracked, node.right, end, pos)
    }

    fn mutated_exposed_range_at_or_before(&self, pos: CharPos0) -> Option<CharRange> {
        let tracking = self.tracked_plists.borrow();
        let tracked = tracking.as_deref()?;
        if !tracked.has_mutated_exposed_nodes() {
            return None;
        }
        let current_epoch = current_exposed_plist_mutation_epoch();
        self.last_mutated_exposed_range(tracked, self.root, CharPos0::ZERO, pos, current_epoch)
    }

    #[cfg(test)]
    fn exposed_range_at_or_before(&self, pos: CharPos0) -> Option<CharRange> {
        let tracking = self.tracked_plists.borrow();
        self.last_exposed_range(tracking.as_deref()?, self.root, CharPos0::ZERO, pos)
    }

    #[cfg(test)]
    fn last_exposed_range(
        &self,
        tracked: &TrackedPlists,
        root: Option<IntervalId>,
        subtree_start: CharPos0,
        pos: CharPos0,
    ) -> Option<CharRange> {
        let id = root?;
        self.exposed_search_visits
            .set(self.exposed_search_visits.get() + 1);
        let node = &self.nodes[id];
        let slot = &tracked.slots[id.0];
        if !slot.subtree_exposed || pos < subtree_start {
            return None;
        }
        let start = subtree_start.add_len(self.subtree_len(node.left));
        let end = subtree_start
            .add_len(node.total_length)
            .saturating_sub_len(self.subtree_len(node.right));
        if end <= pos
            && let Some(range) = self.last_exposed_range(tracked, node.right, end, pos)
        {
            return Some(range);
        }
        if start <= pos && slot.provenance.is_exposed() {
            return Some(CharRange::new(start, end));
        }
        self.last_exposed_range(tracked, node.left, subtree_start, pos)
    }

    /// Reverse counterpart of first_mutated_exposed_range. A boundary belongs
    /// to the interval on its right.
    fn last_mutated_exposed_range(
        &self,
        tracked: &TrackedPlists,
        root: Option<IntervalId>,
        subtree_start: CharPos0,
        pos: CharPos0,
        current_epoch: ExposedPlistMutationEpoch,
    ) -> Option<CharRange> {
        let id = root?;
        #[cfg(test)]
        self.exposed_search_visits
            .set(self.exposed_search_visits.get() + 1);
        let node = &self.nodes[id];
        let slot = &tracked.slots[id.0];
        if !slot.subtree_exposed || pos < subtree_start {
            return None;
        }
        let start = subtree_start.add_len(self.subtree_len(node.left));
        let end = subtree_start
            .add_len(node.total_length)
            .saturating_sub_len(self.subtree_len(node.right));
        if end <= pos
            && let Some(range) =
                self.last_mutated_exposed_range(tracked, node.right, end, pos, current_epoch)
        {
            return Some(range);
        }
        if start <= pos && slot.provenance.is_mutated_exposed_at(current_epoch) {
            return Some(CharRange::new(start, end));
        }
        self.last_mutated_exposed_range(tracked, node.left, subtree_start, pos, current_epoch)
    }

    /// Install an arena slot's provenance and update exposure membership.
    /// Ordinary assignments return before doing any slot or index work.
    fn attach_plist_provenance(&mut self, id: IntervalId, provenance: PlistProvenance) {
        let tracking = self.tracked_plists.get_mut();
        if tracking.is_none() && matches!(provenance, PlistProvenance::Native) {
            return;
        }
        let tracked =
            tracking.get_or_insert_with(|| Box::new(TrackedPlists::with_slots(self.nodes.len())));
        if tracked.slots.len() < self.nodes.len() {
            tracked
                .slots
                .resize_with(self.nodes.len(), TrackedPlistSlot::default);
        }
        tracked.slots[id.0].provenance = provenance;
        if tracked.sync_node_membership(id) {
            tracked.propagate(&self.nodes, Some(id));
        }
    }

    fn refresh_written_plist(&mut self, id: IntervalId, previous: Value) {
        let node = &mut self.nodes[id];
        let had_syntax_prop = node.has_syntax_prop();
        node.refresh_cache();
        if let Some(tracked) = self.tracked_plists.get_mut().as_deref_mut()
            && tracked.slots[id.0].provenance.is_exposed()
            && (node.plist.bits() != previous.bits() || node.has_syntax_prop() != had_syntax_prop)
        {
            // The cons journal does not cover root moves or cached bits.
            tracked.names.clear();
        }
    }

    fn from_runs(runs: Vec<IntervalRun>) -> Self {
        let runs = Self::normalize_runs(runs);
        Self::from_normalized_runs(runs)
    }

    fn from_runs_preserving_shape(runs: Vec<IntervalRun>) -> Self {
        let runs = Self::normalize_runs_preserving_shape(runs);
        Self::from_normalized_runs(runs)
    }

    fn replace_runs_preserving_aliases(&mut self, runs: Vec<IntervalRun>) {
        let mut replacement = Self::from_runs_preserving_shape(runs);
        if !replacement.is_empty()
            && let Some(old) = self.tracked_plists.get_mut().as_deref_mut()
        {
            let len = replacement.nodes.len();
            let tracked = replacement
                .tracked_plists
                .get_mut()
                .get_or_insert_with(|| Box::new(TrackedPlists::with_slots(len)));
            tracked.native_owners = old.native_owners.take();
        }
        *self = replacement;
    }

    fn from_normalized_runs(runs: Vec<IntervalRun>) -> Self {
        // Assign after `default()`: a struct-update expression cannot move
        // fields out of a type that implements `Drop`.
        let mut tree = Self::default();
        #[cfg(test)]
        tree.test_counts
            .normalizations
            .set(runs.iter().map(|run| run.normalizations.get()).sum());
        tree.build_normalized_runs(&runs);
        tree
    }

    /// Build into fresh storage from ordered, contiguous runs starting at zero.
    fn build_normalized_runs(&mut self, runs: &[IntervalRun]) {
        debug_assert!(self.nodes.is_empty());
        self.nodes = Vec::with_capacity(runs.len());
        self.root = self.build_balanced(runs, 0, runs.len(), None);
    }

    fn normalize_runs(mut runs: Vec<IntervalRun>) -> Vec<IntervalRun> {
        Self::normalize_runs_impl(&mut runs, false)
    }

    fn normalize_runs_preserving_shape(mut runs: Vec<IntervalRun>) -> Vec<IntervalRun> {
        Self::normalize_runs_impl(&mut runs, true)
    }

    fn normalize_runs_impl(runs: &mut Vec<IntervalRun>, preserve_empty: bool) -> Vec<IntervalRun> {
        runs.retain(|run| run.start() < run.end());
        runs.sort_by_key(|run| run.start());

        let mut normalized = Vec::new();
        let mut cursor = CharPos0::ZERO;
        for mut run in runs.drain(..) {
            if run.end() <= cursor {
                continue;
            }
            if run.start() < cursor {
                run.set_start(cursor);
            }
            if cursor < run.start() {
                normalized.push(IntervalRun::default_in_char_range(CharRange::new(
                    cursor,
                    run.start(),
                )));
            }
            cursor = run.end();
            normalized.push(run);
        }

        if normalized.iter().all(IntervalRun::is_empty_plist) {
            return Vec::new();
        }
        if !preserve_empty {
            while normalized.last().is_some_and(IntervalRun::is_empty_plist) {
                normalized.pop();
            }
        }
        // One call, recorded on a run the caller still holds. An empty result
        // has no run to carry it; callers that build a tree copy the stamp.
        #[cfg(test)]
        if let Some(run) = normalized.first_mut() {
            run.normalizations.set(run.normalizations.get() + 1);
        }
        normalized
    }

    fn build_balanced(
        &mut self,
        runs: &[IntervalRun],
        start: usize,
        end: usize,
        parent: Option<IntervalId>,
    ) -> Option<IntervalId> {
        if start >= end {
            return None;
        }

        let mid = start + (end - start) / 2;
        let mut node = runs[mid].to_node();
        let id = IntervalId::assign(self.nodes.len(), &mut node);
        // GNU `intervals-consed` (`src/alloc.c:7442`) counts every interval
        // node allocated; this balanced build is one allocation site.
        crate::value::add_wrapping(crate::tagged::gc::MemoryUseCountSlot::Intervals, 1);
        self.nodes.push(node);
        self.attach_plist_provenance(id, runs[mid].provenance.clone());

        let left = self.build_balanced(runs, start, mid, Some(id));
        let right = self.build_balanced(runs, mid + 1, end, Some(id));

        let left_len = self.subtree_len(left);
        let right_len = self.subtree_len(right);
        let node_len = runs[mid].len().get();
        let node = &mut self.nodes[id];
        node.left = left;
        node.right = right;
        node.parent = parent;
        node.total_length = CharLen::new(left_len.get() + node_len + right_len.get());
        node.position = runs[mid].start();
        if let Some(tracked) = self.tracked_plists.get_mut().as_deref_mut() {
            tracked.update_subtree_exposure(&self.nodes, id);
        }

        Some(id)
    }

    fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    fn len(&self) -> CharLen {
        self.root
            .map(|root| self.nodes[root].total_length)
            .unwrap_or(CharLen::ZERO)
    }

    fn subtree_len(&self, id: Option<IntervalId>) -> CharLen {
        id.map(|id| self.nodes[id].total_length)
            .unwrap_or(CharLen::ZERO)
    }

    fn node_len(&self, id: IntervalId) -> CharLen {
        let node = &self.nodes[id];
        CharLen::new(
            node.total_length.get()
                - self.subtree_len(node.left).get()
                - self.subtree_len(node.right).get(),
        )
    }

    fn push_node(&mut self, mut node: IntervalNode, provenance: PlistProvenance) -> IntervalId {
        self.invalidate_find_cache();
        // GNU's allocation counter advances even when it reuses a slot.
        crate::value::add_wrapping(crate::tagged::gc::MemoryUseCountSlot::Intervals, 1);
        let id = if let Some(vacant) = self.free_head {
            self.free_head = self.nodes[vacant.0].parent;
            self.free_len -= 1;
            let id = IntervalId::assign(vacant.0, &mut node);
            self.nodes[vacant.0] = node;
            id
        } else {
            let id = IntervalId::assign(self.nodes.len(), &mut node);
            self.nodes.push(node);
            id
        };
        self.attach_plist_provenance(id, provenance);
        if let Some(tracked) = self.tracked_plists.get_mut().as_deref_mut() {
            tracked.update_subtree_exposure(&self.nodes, id);
        }
        id
    }

    fn live_node_count(&self) -> usize {
        self.nodes.len() - self.free_len
    }

    fn credit_remaining_live_nodes(&self) {
        let live = self.live_node_count();
        if live != 0 {
            crate::value::retire_intervals(live as u64);
        }
    }

    /// Return a slot only after repairing the root and all links to it.
    fn recycle_unlinked_node(&mut self, id: IntervalId) {
        if let Some(tracked) = self.tracked_plists.get_mut().as_deref_mut() {
            if tracked.exposed.remove(&id) {
                tracked.names.clear();
            }
            tracked.pending_copies.remove(&id);
            tracked.slots[id.0] = TrackedPlistSlot::default();
        }
        let vacant = &mut self.nodes[id];
        vacant.left = None;
        vacant.right = None;
        vacant.parent = self.free_head;
        vacant.total_length = CharLen::ZERO;
        vacant.plist = Value::NIL;
        #[cfg(debug_assertions)]
        {
            vacant.generation = 0;
        }
        // Position and cached flags are overwritten on reuse.
        self.free_head = Some(id);
        self.free_len += 1;
        crate::value::retire_intervals(1);
    }

    fn release_arena(&mut self) {
        self.credit_remaining_live_nodes();
        self.invalidate_find_cache();
        self.root = None;
        self.nodes = Vec::new();
        *self.tracked_plists.get_mut() = None;
        self.free_head = None;
        self.free_len = 0;
    }

    /// Compact at the end of the edit, after temporary IDs fall out of use.
    #[inline]
    fn compact_if_sparse(&mut self) {
        let live = self.live_node_count();
        if self.free_len > live.saturating_mul(2) {
            self.compact(live);
        }
    }

    /// More than two vacant slots per live node pays for the linear copy.
    /// Preserve the topology and plist handles without charging allocations.
    #[cold]
    fn compact(&mut self, live: usize) {
        let Some(root) = self.root else {
            self.release_arena();
            return;
        };

        let mut dense = Vec::with_capacity(live);
        let mut tracking = self.tracked_plists.get_mut().take();
        let mut dense_slots = tracking.as_ref().map(|old| {
            let mut slots = Vec::with_capacity(live);
            slots.push(old.slots[root.0].clone());
            slots
        });
        let mut root_node = self.nodes[root].clone();
        let new_root = IntervalId::assign(0, &mut root_node);
        root_node.parent = None;
        dense.push(root_node);
        // Unvisited copies still hold source child IDs. Rewrite each pair as
        // its children are queued, then publish the complete dense tree.
        let mut index = 0;
        while index < dense.len() {
            let (left, right) = (dense[index].left, dense[index].right);
            let parent = IntervalId::assigned(index, &dense[index]);
            let mut copy_child = |child: IntervalId| {
                let mut node = self.nodes[child].clone();
                let new_id = IntervalId::assign(dense.len(), &mut node);
                node.parent = Some(parent);
                dense.push(node);
                if let (Some(old), Some(slots)) = (&tracking, &mut dense_slots) {
                    slots.push(old.slots[child.0].clone());
                }
                new_id
            };
            let left = left.map(&mut copy_child);
            let right = right.map(&mut copy_child);
            dense[index].left = left;
            dense[index].right = right;
            index += 1;
        }
        debug_assert_eq!(dense.len(), live);

        self.invalidate_find_cache();
        self.root = Some(new_root);
        self.nodes = dense;
        if let (Some(tracked), Some(slots)) = (&mut tracking, dense_slots) {
            tracked.slots = slots;
            tracked.rebuild(&self.nodes, self.root);
        }
        *self.tracked_plists.get_mut() = tracking;
        self.free_head = None;
        self.free_len = 0;
    }

    fn leftmost_id(&self, mut id: IntervalId) -> IntervalId {
        while let Some(left) = self.nodes[id].left {
            id = left;
        }
        id
    }

    /// In-order predecessor of `id` -- the mirror of [`IntervalTree::next_id`]
    /// (rightmost of the left subtree, else climb to the first right-child
    /// ancestor). O(1) amortized over a full reverse walk.
    fn prev_id(&self, id: IntervalId) -> Option<IntervalId> {
        if let Some(left) = self.nodes[id].left {
            return Some(self.rightmost_id(left));
        }

        let mut child = id;
        while let Some(parent) = self.nodes[child].parent {
            if self.nodes[parent].right == Some(child) {
                return Some(parent);
            }
            child = parent;
        }
        None
    }

    fn rightmost_id(&self, mut id: IntervalId) -> IntervalId {
        while let Some(right) = self.nodes[id].right {
            id = right;
        }
        id
    }

    fn next_id(&self, id: IntervalId) -> Option<IntervalId> {
        if let Some(right) = self.nodes[id].right {
            return Some(self.leftmost_id(right));
        }

        let mut child = id;
        while let Some(parent) = self.nodes[child].parent {
            if self.nodes[parent].left == Some(child) {
                return Some(parent);
            }
            child = parent;
        }
        None
    }

    /// A forward in-order walk over intervals, seated at the interval containing
    /// `pos` (or empty when `pos` is past the last interval). Mirrors GNU's
    /// `find_interval` + `next_interval` access pattern: ONE `find_id` descent to
    /// seat, then O(1) amortized `next_id` steps, with each interval's start
    /// carried forward via `interval_end` (contiguous partition). Property scans
    /// use this instead of re-descending the tree (`find_id`) per boundary, which
    /// was the O(N log n) hotspot. Encapsulating the walk in an iterator is also
    /// the misuse guard: callers get correct `(start, end)` for free and cannot
    /// accidentally re-search or read the stale per-node position.
    fn cursor_at(&self, pos: CharPos0) -> IntervalCursor<'_> {
        IntervalCursor {
            tree: self,
            next: self.find_id(pos),
        }
    }

    /// Seat a [`ReverseIntervalCursor`] at an explicit `(start, id)` so callers
    /// can begin the backward walk at a chosen interval (e.g. the one *before* a
    /// boundary, or the last interval when a position is past the tree end).
    fn reverse_cursor_from(
        &self,
        seat: Option<(CharPos0, IntervalId)>,
    ) -> ReverseIntervalCursor<'_> {
        ReverseIntervalCursor {
            tree: self,
            next: seat,
        }
    }

    /// `(start, id)` of the last interval, or None when the tree is empty.
    fn last_interval(&self) -> Option<(CharPos0, IntervalId)> {
        let root = self.root?;
        let id = self.rightmost_id(root);
        let end = CharPos0::ZERO.add_len(self.len());
        Some((end.saturating_sub_len(self.node_len(id)), id))
    }

    fn interval_end(&self, start: CharPos0, id: IntervalId) -> CharPos0 {
        start.add_len(self.node_len(id))
    }

    pub(crate) fn add_length_to_ancestors(&mut self, mut id: Option<IntervalId>, delta: isize) {
        self.invalidate_find_cache();
        while let Some(current) = id {
            let total = &mut self.nodes[current].total_length;
            if delta >= 0 {
                *total = CharLen::new(total.get() + delta as usize);
            } else {
                *total = CharLen::new(total.get() - (-delta) as usize);
            }
            id = self.nodes[current].parent;
        }
    }

    /// Node `id`, reached through `root` or another node's link, without
    /// the bounds check. Linked IDs index occupied slots. Retirement unlinks
    /// each slot before reuse, and compaction remaps every link before
    /// replacing the arena. Compaction runs at edit boundaries after temporary
    /// IDs are no longer used, and invalidates both memo generations. The
    /// balancing code below is the one user: it reads and rewrites a handful
    /// of neighbouring nodes per step, and the checks were over a quarter of
    /// its instructions on org's put path.
    #[inline(always)]
    fn linked(&self, id: IntervalId) -> &IntervalNode {
        debug_assert!(id.0 < self.nodes.len(), "unlinked interval id {}", id.0);
        // SAFETY: a linked id is in bounds (see above).
        let node = unsafe { self.nodes.get_unchecked(id.0) };
        id.assert_current(node);
        node
    }

    /// [`Self::linked`], mutably.
    #[inline(always)]
    fn linked_mut(&mut self, id: IntervalId) -> &mut IntervalNode {
        debug_assert!(id.0 < self.nodes.len(), "unlinked interval id {}", id.0);
        // SAFETY: a linked id is in bounds (see `linked`).
        let node = unsafe { self.nodes.get_unchecked_mut(id.0) };
        id.assert_current(node);
        node
    }

    /// `subtree_len` of a linked child.
    #[inline(always)]
    fn linked_len(&self, id: Option<IntervalId>) -> usize {
        match id {
            Some(id) => self.linked(id).total_length.get(),
            None => 0,
        }
    }

    fn rotate_right<const TRACKED: bool>(&mut self, a: IntervalId) -> IntervalId {
        let b = self
            .linked(a)
            .left
            .expect("rotate_right requires a left child");
        let c = self.linked(b).right;
        let a_parent = self.linked(a).parent;
        let a_was_left = a_parent.is_some_and(|parent| self.linked(parent).left == Some(a));
        let old_total = self.linked(a).total_length;
        let b_old_total = self.linked(b).total_length.get();
        let c_total = self.linked_len(c);

        if let Some(parent) = a_parent {
            if a_was_left {
                self.linked_mut(parent).left = Some(b);
            } else {
                self.linked_mut(parent).right = Some(b);
            }
        } else {
            self.root = Some(b);
        }
        let b_node = self.linked_mut(b);
        b_node.parent = a_parent;
        b_node.right = Some(a);
        b_node.total_length = old_total;

        let a_node = self.linked_mut(a);
        a_node.parent = Some(b);
        a_node.left = c;
        a_node.total_length = CharLen::new(old_total.get() - (b_old_total - c_total));
        if let Some(c) = c {
            self.linked_mut(c).parent = Some(a);
        }
        if TRACKED {
            self.refresh_rotation_exposure(a, b);
        }
        b
    }

    fn rotate_left<const TRACKED: bool>(&mut self, a: IntervalId) -> IntervalId {
        let b = self
            .linked(a)
            .right
            .expect("rotate_left requires a right child");
        let c = self.linked(b).left;
        let a_parent = self.linked(a).parent;
        let a_was_left = a_parent.is_some_and(|parent| self.linked(parent).left == Some(a));
        let old_total = self.linked(a).total_length;
        let b_old_total = self.linked(b).total_length.get();
        let c_total = self.linked_len(c);

        if let Some(parent) = a_parent {
            if a_was_left {
                self.linked_mut(parent).left = Some(b);
            } else {
                self.linked_mut(parent).right = Some(b);
            }
        } else {
            self.root = Some(b);
        }
        let b_node = self.linked_mut(b);
        b_node.parent = a_parent;
        b_node.left = Some(a);
        b_node.total_length = old_total;

        let a_node = self.linked_mut(a);
        a_node.parent = Some(b);
        a_node.right = c;
        a_node.total_length = CharLen::new(old_total.get() - (b_old_total - c_total));
        if let Some(c) = c {
            self.linked_mut(c).parent = Some(a);
        }
        if TRACKED {
            self.refresh_rotation_exposure(a, b);
        }
        b
    }

    fn refresh_rotation_exposure(&mut self, lower: IntervalId, upper: IntervalId) {
        let tracked = self
            .tracked_plists
            .get_mut()
            .as_deref_mut()
            .expect("tracked rotation has an exposure index");
        tracked.update_subtree_exposure(&self.nodes, lower);
        tracked.update_subtree_exposure(&self.nodes, upper);
    }

    fn balance_an_interval<const TRACKED: bool>(&mut self, mut id: IntervalId) -> IntervalId {
        #[cfg(any(test, feature = "test-support"))]
        INTERVAL_BALANCE_CALLS.with(|calls| calls.set(calls.get() + 1));
        loop {
            let node = self.linked(id);
            let (left, right, total) = (node.left, node.right, node.total_length.get() as isize);
            let old_diff = self.linked_len(left) as isize - self.linked_len(right) as isize;
            if old_diff > 0 {
                let left = left.expect("positive left/right diff requires left child");
                let left_node = self.linked(left);
                let new_diff = total - left_node.total_length.get() as isize
                    + self.linked_len(left_node.right) as isize
                    - self.linked_len(left_node.left) as isize;
                if new_diff.abs() >= old_diff {
                    break;
                }
                id = self.rotate_right::<TRACKED>(id);
                if let Some(right) = self.linked(id).right {
                    self.balance_an_interval::<TRACKED>(right);
                }
            } else if old_diff < 0 {
                let right = right.expect("negative left/right diff requires right child");
                let right_node = self.linked(right);
                let new_diff = total - right_node.total_length.get() as isize
                    + self.linked_len(right_node.left) as isize
                    - self.linked_len(right_node.right) as isize;
                if new_diff.abs() >= -old_diff {
                    break;
                }
                id = self.rotate_left::<TRACKED>(id);
                if let Some(left) = self.linked(id).left {
                    self.balance_an_interval::<TRACKED>(left);
                }
            } else {
                break;
            }
        }
        id
    }

    fn balance_upwards(&mut self, id: Option<IntervalId>) {
        if self.tracked_plists.get_mut().is_some() {
            self.balance_upwards_impl::<true>(id);
        } else {
            self.balance_upwards_impl::<false>(id);
        }
    }

    fn balance_upwards_impl<const TRACKED: bool>(&mut self, mut id: Option<IntervalId>) {
        while let Some(current) = id {
            let balanced = self.balance_an_interval::<TRACKED>(current);
            id = self.nodes[balanced].parent;
            if id.is_none() {
                self.root = Some(balanced);
            }
        }
    }

    /// Balance after a raw split of `id`: at the split node, then upward only
    /// while a rotation actually happened.
    ///
    /// A split leaves every ancestor's `total_length` as it was, so an
    /// ancestor that was in balance before the split still is -- the only
    /// node whose own condition changed is the one that was split (it lost
    /// length and gained a child). GNU's `split_interval_right`/`left` balance
    /// exactly that node (`balance_an_interval (new)`) and nothing above it.
    /// A rotation there does change what its parent sees as grandchildren,
    /// so the climb continues one level per rotation and stops at the first
    /// level that stands pat. `balance_upwards`' unconditional climb to the
    /// root cost more than the split itself on org's tree (seven levels of
    /// length compares per split, a quarter of a put) and rotated nowhere
    /// above the split node.
    ///
    /// Balancing only at the root before the descent (GNU's
    /// `balance_possible_root_interval`) is not enough: font-lock's forward
    /// walk splits the default tail once per put, and while the tail keeps
    /// the same weight the root never rotates, so the pieces hung off it one
    /// level deeper each time (depth 2001 for 4000 intervals in the test).
    fn balance_after_split(&mut self, id: IntervalId) {
        if self.tracked_plists.get_mut().is_some() {
            self.balance_after_split_impl::<true>(id);
        } else {
            self.balance_after_split_impl::<false>(id);
        }
    }

    fn balance_after_split_impl<const TRACKED: bool>(&mut self, mut id: IntervalId) {
        loop {
            let balanced = self.balance_an_interval::<TRACKED>(id);
            let rotated = balanced != id;
            match self.nodes[balanced].parent {
                Some(parent) if rotated => id = parent,
                Some(_) => return,
                None => {
                    self.root = Some(balanced);
                    return;
                }
            }
        }
    }

    fn append_default_interval(&mut self, range: CharRange) {
        if range.is_empty() {
            return;
        }

        if self.root.is_none() {
            let root = self.push_node(
                IntervalNode::new(range.len(), range.start(), Value::NIL),
                PlistProvenance::Native,
            );
            self.root = Some(root);
            return;
        }

        let rightmost = self.rightmost_id(self.root.expect("root checked above"));
        let id = self.push_node(
            IntervalNode::new(range.len(), range.start(), Value::NIL),
            PlistProvenance::Native,
        );
        self.nodes[id].parent = Some(rightmost);
        self.nodes[rightmost].right = Some(id);
        self.add_length_to_ancestors(Some(rightmost), range.len().get() as isize);
        self.balance_upwards(Some(rightmost));
    }

    pub(crate) fn ensure_cover(&mut self, end: CharPos0) {
        let current_end = CharPos0::ZERO.add_len(self.len());
        if current_end < end {
            self.append_default_interval(CharRange::new(current_end, end));
        }
    }

    fn insert_default_at(&mut self, pos: CharPos0, len: CharLen) {
        if len.is_empty() || self.root.is_none() {
            return;
        }
        let tree_len = CharPos0::ZERO.add_len(self.len());
        // A gap before the insertion (pos past the tree) is rare and not on the
        // buffer-insert hot path; keep the simple rebuild for it.
        if pos > tree_len {
            return self.insert_default_at_slow(pos, len);
        }
        if pos == tree_len {
            // Append a fresh property-free interval at the very end.
            self.insert_default_node_before(None, len);
            return;
        }
        let Some((start, id)) = self.find_id(pos) else {
            return;
        };
        if pos == start {
            // At an interval boundary: splice a default interval in front of it.
            self.insert_default_node_before(Some(id), len);
        } else if self.nodes[id].is_empty_plist() {
            // Inside an interval with no properties: stretch it (and shift
            // everything after) by `len` -- O(log n), no new node.
            self.add_length_to_ancestors(Some(id), len.get() as isize);
        } else {
            // Inside a property-bearing interval: split it at `pos` and splice a
            // default interval between the halves, so the inserted text does not
            // inherit the surrounding properties (mirrors GNU
            // `adjust_intervals_for_insertion`).
            let Some(right) = self.split_at(pos) else {
                return;
            };
            self.insert_default_node_before(Some(right), len);
        }
    }

    /// Splice a fresh, property-free interval of `len` chars into the tree as
    /// the in-order predecessor of `before` (or at the very end when `None`),
    /// shifting every later interval by `len`.  Local: O(log n), no rebuild.
    fn insert_default_node_before(&mut self, before: Option<IntervalId>, len: CharLen) {
        let d_id = self.push_node(
            IntervalNode::new(len, CharPos0::ZERO, Value::NIL),
            PlistProvenance::Native,
        );
        match before {
            Some(n) => {
                if let Some(left) = self.nodes[n].left {
                    let mut cur = left;
                    while let Some(right) = self.nodes[cur].right {
                        cur = right;
                    }
                    self.nodes[cur].right = Some(d_id);
                    self.nodes[d_id].parent = Some(cur);
                } else {
                    self.nodes[n].left = Some(d_id);
                    self.nodes[d_id].parent = Some(n);
                }
            }
            None => {
                let mut cur = self.root.expect("non-empty tree");
                while let Some(right) = self.nodes[cur].right {
                    cur = right;
                }
                self.nodes[cur].right = Some(d_id);
                self.nodes[d_id].parent = Some(cur);
            }
        }
        let parent = self.nodes[d_id].parent;
        self.add_length_to_ancestors(parent, len.get() as isize);
        self.balance_upwards(parent);
    }

    fn insert_default_at_slow(&mut self, pos: CharPos0, len: CharLen) {
        if len.is_empty() || self.root.is_none() {
            return;
        }

        let mut runs = self.runs();
        let tree_len = CharPos0::ZERO.add_len(self.len());
        if pos >= tree_len {
            if tree_len < pos {
                runs.push(IntervalRun::default_in_char_range(CharRange::new(
                    tree_len, pos,
                )));
            }
            runs.push(IntervalRun::default_in_char_range(
                CharRange::from_start_len(pos, len),
            ));
            self.replace_runs_preserving_aliases(runs);
            return;
        }

        let mut adjusted = Vec::with_capacity(runs.len() + 2);
        let mut inserted = false;

        for run in runs {
            if run.end() <= pos {
                adjusted.push(run);
                continue;
            }

            if run.start() >= pos {
                if !inserted {
                    adjusted.push(IntervalRun::default_in_char_range(
                        CharRange::from_start_len(pos, len),
                    ));
                    let mut shifted = run;
                    shifted.shift_by(len);
                    adjusted.push(shifted);
                    inserted = true;
                } else {
                    let mut shifted = run;
                    shifted.shift_by(len);
                    adjusted.push(shifted);
                }
                continue;
            }

            if run.is_empty_plist() {
                let mut extended = run;
                extended.set_end(extended.end().add_len(len));
                adjusted.push(extended);
            } else {
                let right_plist = copy_plist_value(run.plist);
                let mut left = run.clone();
                left.set_end(pos);
                let inserted_run =
                    IntervalRun::default_in_char_range(CharRange::from_start_len(pos, len));
                let mut right = run;
                right.set_start(pos.add_len(len));
                right.set_end(right.end().add_len(len));
                right.replace_with_copied_plist(right_plist);
                adjusted.push(left);
                adjusted.push(inserted_run);
                adjusted.push(right);
            }
            inserted = true;
        }

        self.replace_runs_preserving_aliases(adjusted);
    }

    pub(crate) fn split_at(&mut self, pos: CharPos0) -> Option<IntervalId> {
        if pos == CharPos0::ZERO {
            return self.find_id(CharPos0::ZERO).map(|(_, id)| id);
        }

        let (start, id) = self.find_id(pos)?;
        let len = self.node_len(id);
        if pos == start {
            return Some(id);
        }
        if pos >= start.add_len(len) {
            return self.next_id(id);
        }

        let offset = pos.saturating_offset_from(start);
        let new_len = len.saturating_sub(offset);
        let old_right = self.nodes[id].right;
        let plist = copy_plist_value(self.nodes[id].plist);
        let mut new = IntervalNode::with_cached(new_len, pos, self.nodes[id].watched_props, plist);
        let provenance = self.copied_plist_provenance(id, plist);
        if matches!(provenance, PlistProvenance::CopiedLive) {
            new.refresh_cache();
        }
        new.parent = Some(id);
        new.right = old_right;
        new.total_length = CharLen::new(new.total_length.get() + self.subtree_len(old_right).get());
        let new_id = self.push_node(new, provenance);

        if let Some(old_right) = old_right {
            self.nodes[old_right].parent = Some(new_id);
        }
        self.nodes[id].right = Some(new_id);
        self.propagate_subtree_exposure(Some(id));
        self.balance_upwards(Some(id));
        self.find_id(pos).map(|(_, id)| id)
    }

    /// Split the interval `id` (which starts at `node_start`) at `pos`, strictly
    /// inside it, WITHOUT rebalancing: the new right part hangs as `id`'s right
    /// child above `id`'s former right subtree, so `id`'s `total_length` and
    /// every ancestor's are unchanged and no upward walk is needed.  GNU
    /// `split_interval_left`, which likewise leaves balancing to the caller.
    /// `right` supplies the new node's plist and cached flags; its length and
    /// links are overwritten here.  Returns the new right node.
    fn split_node_right_raw(
        &mut self,
        id: IntervalId,
        node_start: CharPos0,
        pos: CharPos0,
        (mut right, provenance): (IntervalNode, PlistProvenance),
    ) -> IntervalId {
        let len = self.node_len(id);
        let offset = pos.saturating_offset_from(node_start);
        debug_assert!(!offset.is_empty() && offset < len);
        let new_len = len.saturating_sub(offset);
        let old_right = self.nodes[id].right;
        right.position = pos;
        right.parent = Some(id);
        right.left = None;
        right.right = old_right;
        right.total_length = CharLen::new(new_len.get() + self.subtree_len(old_right).get());
        let new_id = self.push_node(right, provenance);
        if let Some(old_right) = old_right {
            self.nodes[old_right].parent = Some(new_id);
        }
        self.nodes[id].right = Some(new_id);
        self.propagate_subtree_exposure(Some(id));
        new_id
    }

    /// A detached node carrying `id`'s cached flags and `plist` (the shape a
    /// raw split hands to the remainder that keeps its plist object).
    fn node_shaped_like(
        &self,
        id: IntervalId,
        plist: IntervalPlist,
    ) -> (IntervalNode, PlistProvenance) {
        let node = &self.nodes[id];
        let mut result =
            IntervalNode::with_cached(CharLen::ZERO, CharPos0::ZERO, node.watched_props, plist);
        let tracking = self.tracked_plists.borrow();
        let Some(tracked) = tracking.as_deref() else {
            return (result, PlistProvenance::Native);
        };
        let previous = &tracked.slots[id.0].provenance;
        if !plist.is_nil() && eq_value(&plist, &node.plist) {
            return (result, previous.clone());
        }
        let provenance = previous.for_copy(plist);
        if matches!(provenance, PlistProvenance::CopiedLive) {
            result.refresh_cache();
        }
        (result, provenance)
    }

    /// `copy_properties (over, this)`: node `id` takes `plist` (already a fresh
    /// copy of `run`'s) and `run`'s cached flags, which depend only on the
    /// plist's content.
    fn set_node_plist_from_run(&mut self, id: IntervalId, run: &IntervalRun, plist: IntervalPlist) {
        let node = &mut self.nodes[id];
        node.plist = plist;
        let provenance = run.provenance.for_copy(plist);
        if matches!(provenance, PlistProvenance::CopiedLive) {
            node.refresh_cache();
        } else {
            node.watched_props = run.watched_props;
        }
        self.attach_plist_provenance(id, provenance);
    }

    /// GNU `graft_intervals_into_buffer` (src/intervals.c) over the contiguous
    /// source `runs` shifted by `offset`; see
    /// `TextPropertyTable::append_shifted_raw` for the contract.
    ///
    /// One descent finds `under`, the target interval at the graft start; if
    /// the graft begins inside it the unchanged left part is split off and
    /// re-homed onto a fresh plist (`copy_properties (under, end_unchanged)`)
    /// while the right part keeps the original plist object.  The runs are then
    /// walked against the target with the current interval tracked by id: a run
    /// ending inside the target interval splits it (`split_interval_left`,
    /// remainder keeps the plist object), a target interval ending at or before
    /// the run's end takes the run whole (its boundary survives) and the walk
    /// advances with `next_id`.  Every covered target interval receives a fresh
    /// copy of the run's plist.  Balancing happens once, climbing from the
    /// deepest node the splits created.
    fn graft_shifted_runs(
        &mut self,
        runs: &[IntervalRun],
        offset: CharLen,
        mut new_root: impl FnMut(Value),
    ) {
        let runs: Vec<&IntervalRun> = runs.iter().filter(|run| run.start() < run.end()).collect();
        let (Some(first), Some(last)) = (runs.first(), runs.last()) else {
            return;
        };
        let start = first.start().add_len(offset);
        let end = last.end().add_len(offset);
        self.ensure_cover(end);
        let Some((seat_start, mut id)) = self.find_id(start) else {
            return;
        };
        let mut node_start = seat_start;
        // Each node a raw split creates is the right child of the node split
        // -- the previous split's node while the walk stays on fresh nodes --
        // so consecutive splits form a right-spine hanging off the first
        // split node; it is relinked balanced whenever the walk moves on to an
        // existing node and at the end.
        let mut spine: Vec<IntervalId> = Vec::new();
        if seat_start < start {
            let original = self.nodes[id].plist;
            let right = self.node_shaped_like(id, original);
            let right_id = self.split_node_right_raw(id, node_start, start, right);
            if !original.is_nil() {
                // Same content, so the cached flags stay valid.
                let fresh = copy_plist_value(original);
                self.set_node_plist_from_copy(id, fresh);
                new_root(fresh);
            }
            id = right_id;
            node_start = start;
            spine.push(right_id);
        } else if start > CharPos0::ZERO {
            // Insertion at an interval boundary.  GNU's
            // `adjust_intervals_for_insertion` would have STRETCHED the
            // preceding (rear-sticky) interval over the inserted text, so its
            // graft splits that interval and `copy_properties (under,
            // end_unchanged)` re-homes the remainder onto a fresh plist; our
            // insert-adjust splices a default interval instead, so the same
            // re-home must happen here.  Without it a plist cons already
            // returned to Lisp by `text-properties-at' stayed attached to the
            // predecessor and a later in-place `put-text-property' (undo's
            // property-change entry) mutated the value Lisp held: oracle
            // cases div_cx19/40/43/46 read `(face nil)' where GNU keeps
            // `(face bold)'.
            new_root(self.rehome_predecessor_plist(start));
        }
        let mut cursor = start;
        'runs: for run in runs {
            let run_end = run.end().add_len(offset);
            debug_assert_eq!(run.start().add_len(offset), cursor);
            while cursor < run_end {
                let node_end = self.interval_end(node_start, id);
                let fresh = copy_plist_value(run.plist);
                new_root(fresh);
                if node_end > run_end {
                    let original = self.nodes[id].plist;
                    let right = self.node_shaped_like(id, original);
                    let right_id = self.split_node_right_raw(id, node_start, run_end, right);
                    self.set_node_plist_from_run(id, run, fresh);
                    id = right_id;
                    node_start = run_end;
                    cursor = run_end;
                    spine.push(right_id);
                } else {
                    self.set_node_plist_from_run(id, run, fresh);
                    cursor = node_end;
                    node_start = node_end;
                    if cursor < end {
                        // The next split will hang off an existing node, so
                        // the chain built so far ends here.
                        self.rebalance_spine(&spine);
                        spine.clear();
                        let Some(next) = self.next_id(id) else {
                            break 'runs;
                        };
                        id = next;
                    }
                }
            }
        }
        self.invalidate_find_cache();
        self.rebalance_spine(&spine);
    }

    /// Relink the right-spine `spine` (each node the right child of the one
    /// before it; the first hangs off its split parent, the last carries the
    /// original right subtree) into a balanced subtree in O(k), then climb
    /// from the anchor once.  Balancing the chain incrementally instead costs
    /// ~10 `balance_an_interval` calls per node (rotations cascade down a
    /// degenerate chain).
    fn rebalance_spine(&mut self, spine: &[IntervalId]) {
        let (Some(&first), Some(&last)) = (spine.first(), spine.last()) else {
            return;
        };
        let Some(anchor) = self.nodes[first].parent else {
            return;
        };
        debug_assert_eq!(self.nodes[anchor].right, Some(first));
        let tail = self.nodes[last].right;
        // Own lengths are derived from `total_length` minus the children's, so
        // capture them before any link changes.
        let lens: Vec<usize> = spine.iter().map(|&id| self.node_len(id).get()).collect();

        fn build<const TRACKED: bool>(
            tree: &mut IntervalTree,
            spine: &[IntervalId],
            lens: &[usize],
            tail: Option<IntervalId>,
            lo: usize,
            hi: usize,
            parent: Option<IntervalId>,
        ) -> (Option<IntervalId>, usize) {
            if lo >= hi {
                return (None, 0);
            }
            let mid = lo + (hi - lo) / 2;
            let id = spine[mid];
            let (left, left_total) = build::<TRACKED>(tree, spine, lens, tail, lo, mid, Some(id));
            let (right, right_total) = if mid + 1 == spine.len() {
                if let Some(tail) = tail {
                    tree.nodes[tail].parent = Some(id);
                }
                (tail, tree.subtree_len(tail).get())
            } else {
                build::<TRACKED>(tree, spine, lens, tail, mid + 1, hi, Some(id))
            };
            let node = &mut tree.nodes[id];
            node.left = left;
            node.right = right;
            node.parent = parent;
            node.total_length = CharLen::new(lens[mid] + left_total + right_total);
            if TRACKED {
                let tracked = tree
                    .tracked_plists
                    .get_mut()
                    .as_deref_mut()
                    .expect("tracked spine rebuild has an exposure index");
                tracked.update_subtree_exposure(&tree.nodes, id);
            }
            (Some(id), lens[mid] + left_total + right_total)
        }

        let (root, total) = if self.tracked_plists.get_mut().is_some() {
            build::<true>(self, spine, &lens, tail, 0, spine.len(), Some(anchor))
        } else {
            build::<false>(self, spine, &lens, tail, 0, spine.len(), Some(anchor))
        };
        debug_assert_eq!(
            total,
            lens.iter().sum::<usize>() + self.subtree_len(tail).get()
        );
        self.nodes[anchor].right = root;
        self.propagate_subtree_exposure(Some(anchor));
        self.invalidate_find_cache();
        self.balance_upwards(Some(anchor));
    }

    #[cfg(any(test, feature = "test-support"))]
    fn assert_invariants_for_test(&self) {
        fn walk(tree: &IntervalTree, id: IntervalId, parent: Option<IntervalId>) -> (usize, usize) {
            let node = &tree.nodes[id];
            assert_eq!(node.parent, parent, "parent link of node {}", id.0);
            let (left_total, left_depth) = node
                .left
                .map(|left| walk(tree, left, Some(id)))
                .unwrap_or((0, 0));
            let (right_total, right_depth) = node
                .right
                .map(|right| walk(tree, right, Some(id)))
                .unwrap_or((0, 0));
            assert!(
                node.total_length.get() >= left_total + right_total,
                "total_length of node {} smaller than its subtrees",
                id.0
            );
            (node.total_length.get(), 1 + left_depth.max(right_depth))
        }
        if let Some(root) = self.root {
            walk(self, root, None);
        }
    }

    fn intervals_overlapping_after_splits(
        &mut self,
        range: CharRange,
    ) -> Vec<(CharPos0, IntervalId)> {
        if range.is_empty() {
            return Vec::new();
        }

        self.ensure_cover(range.end());
        let first = self.split_at(range.start());
        self.split_at(range.end());
        self.ids_from_split(first, range)
    }

    fn existing_intervals_overlapping_after_splits(
        &mut self,
        range: CharRange,
    ) -> Vec<(CharPos0, IntervalId)> {
        if range.is_empty() || self.root.is_none() {
            return Vec::new();
        }
        let first = self.split_at(range.start());
        self.split_at(range.end());
        self.ids_from_split(first, range)
    }

    /// The intervals overlapping `range`, walked forward from `first` — the
    /// interval `split_at(range.start())` returned, which begins exactly at
    /// `range.start()`. `split_at(range.end())` cannot move it: a split keeps the
    /// original node as the LEFT piece and pushes a new node for the right one,
    /// and rotations preserve in-order with arena-stable ids. Walking from it
    /// replaces a `find_id` descent that also evicted the position memo the
    /// caller's next lookup wanted (GNU keeps its interval pointer across the
    /// split for the same reason: `add_text_properties_1` never re-finds).
    fn ids_from_split(
        &self,
        first: Option<IntervalId>,
        range: CharRange,
    ) -> Vec<(CharPos0, IntervalId)> {
        let mut result = Vec::new();
        let Some(mut id) = first else {
            return result;
        };
        let mut node_start = range.start();
        while node_start < range.end() {
            let node_end = self.interval_end(node_start, id);
            if node_end > range.start() {
                result.push((node_start, id));
            }
            let Some(next_id) = self.next_id(id) else {
                break;
            };
            node_start = node_end;
            id = next_id;
        }
        result
    }

    /// Assign a fresh independent spine, or nil. Existing-spine moves must
    /// use set_node_plist_from_node or carry provenance through IntervalRun.
    fn set_node_plist(&mut self, id: IntervalId, plist: Value) {
        let node = &mut self.nodes[id];
        node.plist = plist;
        node.refresh_cache();
        self.attach_plist_provenance(id, PlistProvenance::Native);
    }

    /// The fresh spine was copied from this node's previous original spine.
    fn set_node_plist_from_copy(&mut self, id: IntervalId, plist: Value) {
        let provenance = self.copied_plist_provenance(id, plist);
        let node = &mut self.nodes[id];
        node.plist = plist;
        node.refresh_cache();
        self.attach_plist_provenance(id, provenance);
    }

    fn set_node_plist_from_node(&mut self, target: IntervalId, source: IntervalId) {
        // The successor is retired in this edit. Move its provenance with
        // the original spine that survives the merge.
        let plist = self.nodes[source].plist;
        let provenance = self.plist_provenance(source);
        let node = &mut self.nodes[target];
        node.plist = plist;
        node.refresh_cache();
        self.attach_plist_provenance(target, provenance);
    }

    /// Re-home the interval ending exactly at `boundary` (the in-order
    /// predecessor of the interval starting at `boundary`) onto a fresh
    /// `copy-sequence` of its plist, mirroring GNU
    /// `graft_intervals_into_buffer`'s `copy_properties (under, end_unchanged)`.
    ///
    /// The boundary must already be a clean interval edge (the caller has split
    /// there).  This detaches the original plist cons -- which may alias a value
    /// already returned by `text-properties-at` -- from the buffer so a later
    /// in-place `put-text-property` cannot mutate the value held in Lisp.  Empty
    /// plists are left alone (GNU's `copy_properties` short-circuits on
    /// DEFAULT_INTERVAL_P).
    fn rehome_predecessor_plist(&mut self, boundary: CharPos0) -> Value {
        if boundary == CharPos0::ZERO {
            return Value::NIL;
        }
        let prev = CharPos0::new(boundary.get() - 1);
        let Some((_, id)) = self.find_id(prev) else {
            return Value::NIL;
        };
        let node = &self.nodes[id];
        if node.is_empty_plist() {
            return Value::NIL;
        }
        let fresh = copy_plist_value(node.plist);
        self.set_node_plist_from_copy(id, fresh);
        fresh
    }

    fn delete_node(&mut self, id: IntervalId) -> Option<IntervalId> {
        self.invalidate_find_cache();
        let left = self.nodes[id].left;
        let right = self.nodes[id].right;

        match (left, right) {
            (None, None) => None,
            (Some(left), None) => Some(left),
            (None, Some(right)) => Some(right),
            (Some(migrate), Some(right)) => {
                let migrate_len = self.nodes[migrate].total_length;
                let mut cursor = right;
                self.nodes[cursor].total_length =
                    self.nodes[cursor].total_length.add_len(migrate_len);
                while let Some(left) = self.nodes[cursor].left {
                    cursor = left;
                    self.nodes[cursor].total_length =
                        self.nodes[cursor].total_length.add_len(migrate_len);
                }
                self.nodes[cursor].left = Some(migrate);
                self.nodes[migrate].parent = Some(cursor);
                self.propagate_subtree_exposure(Some(cursor));
                Some(right)
            }
        }
    }

    /// Fuse every adjacent pair whose shared boundary lies in
    /// `[range.start, range.end]` and whose plists are `eq`-equal and non-nil,
    /// each right interval absorbed into its predecessor in place (GNU
    /// `merge_interval_left`).  Returns whether anything merged.
    ///
    /// Only the intervals whose boundary is inside `range` are visited: the
    /// one containing `range.start` (or the last interval when `range.start`
    /// is the tree end), its predecessor when `range.start` is itself a
    /// boundary, then successors while their boundary is at or before
    /// `range.end`.  A merge widens the left interval, so its new boundary is
    /// re-examined before moving on — the cascade the whole-buffer restart
    /// loop used to produce.
    fn merge_equal_neighbors_in(&mut self, range: CharRange) -> bool {
        if self.root.is_none() || self.len().is_empty() {
            return false;
        }
        let start = range.start();
        let end = range.end();
        let tree_end = CharPos0::ZERO.add_len(self.len());
        let located = if start < tree_end {
            self.find_id(start)
        } else {
            self.last_interval()
        };
        let Some((mut left_start, mut left)) = located else {
            return false;
        };
        let mut merged_any = false;
        // `start` on a boundary: the pair straddling it qualifies too.
        if left_start == start
            && let Some(predecessor) = self.prev_id(left)
            && self.plists_mergeable(predecessor, left)
        {
            let predecessor_start = left_start.saturating_sub_len(self.node_len(predecessor));
            self.merge_into_predecessor(predecessor, left);
            left = predecessor;
            left_start = predecessor_start;
            merged_any = true;
        }
        loop {
            let boundary = left_start.add_len(self.node_len(left));
            if boundary > end {
                break;
            }
            let Some(right) = self.next_id(left) else {
                break;
            };
            if self.plists_mergeable(left, right) {
                self.merge_into_predecessor(left, right);
                merged_any = true;
            } else {
                left_start = boundary;
                left = right;
            }
        }
        merged_any
    }

    /// The merge condition: a non-nil left plist `eq`-equal to the right one.
    /// Two property-free neighbours are deliberately left apart (the
    /// partition shape is preserved, as `normalize_runs_preserving_shape`
    /// preserves it).
    fn plists_mergeable(&self, left: IntervalId, right: IntervalId) -> bool {
        let left_plist = self.nodes[left].plist;
        if left_plist.is_nil() {
            return false;
        }
        plists_equal_eq(
            &plist_pairs(left_plist),
            &plist_pairs(self.nodes[right].plist),
        )
    }

    /// Absorb `right` into its in-order predecessor `left`: `left` grows by
    /// `right`'s length, `right` shrinks to zero and is unlinked.  Subtree
    /// totals stay consistent because both adjustments walk the ancestor
    /// chain; the unlink may shorten a spine, so balance is restored from the
    /// unlinked node's former parent.
    pub(crate) fn merge_into_predecessor(&mut self, left: IntervalId, right: IntervalId) {
        debug_assert_eq!(self.next_id(left), Some(right));
        let absorbed = self.node_len(right);
        let parent = self.nodes[right].parent;
        self.add_length_to_ancestors(Some(left), absorbed.get() as isize);
        self.add_length_to_ancestors(Some(right), -(absorbed.get() as isize));
        self.delete_zero_length_interval(right);
        self.balance_upwards(parent.or(self.root));
    }

    fn delete_zero_length_interval(&mut self, id: IntervalId) {
        debug_assert_eq!(self.node_len(id), CharLen::ZERO);
        let parent = self.nodes[id].parent;
        let replacement = self.delete_node(id);

        if let Some(parent) = parent {
            if self.nodes[parent].left == Some(id) {
                self.nodes[parent].left = replacement;
            } else {
                debug_assert_eq!(self.nodes[parent].right, Some(id));
                self.nodes[parent].right = replacement;
            }
            if let Some(replacement) = replacement {
                self.nodes[replacement].parent = Some(parent);
            }
        } else {
            self.root = replacement;
            if let Some(replacement) = replacement {
                self.nodes[replacement].parent = None;
            }
        }

        self.propagate_subtree_exposure(parent);
        self.recycle_unlinked_node(id);
    }

    fn interval_deletion_adjustment(
        &mut self,
        id: IntervalId,
        from: CharLen,
        amount: CharLen,
    ) -> CharLen {
        if amount.is_empty() {
            return CharLen::ZERO;
        }

        let left_len = self.subtree_len(self.nodes[id].left);
        if from < left_len {
            let left = self.nodes[id]
                .left
                .expect("left branch length requires a left child");
            let subtract = self.interval_deletion_adjustment(left, from, amount);
            self.nodes[id].total_length = self.nodes[id].total_length.saturating_sub(subtract);
            return subtract;
        }

        let total_len = self.nodes[id].total_length;
        let right_len = self.subtree_len(self.nodes[id].right);
        let right_start = total_len.saturating_sub(right_len);
        if from >= right_start {
            let right = self.nodes[id]
                .right
                .expect("right branch length requires a right child");
            let subtract =
                self.interval_deletion_adjustment(right, from.saturating_sub(right_start), amount);
            self.nodes[id].total_length = self.nodes[id].total_length.saturating_sub(subtract);
            return subtract;
        }

        let subtract = right_start.saturating_sub(from).min(amount);

        self.nodes[id].total_length = self.nodes[id].total_length.saturating_sub(subtract);
        if self.node_len(id).is_empty() {
            self.delete_zero_length_interval(id);
        }
        subtract
    }

    fn delete_range(&mut self, range: CharRange) {
        self.invalidate_find_cache();
        if range.is_empty() || self.root.is_none() {
            return;
        }
        let start = range.start().saturating_offset_from(CharPos0::ZERO);
        let end = range.end().saturating_offset_from(CharPos0::ZERO);

        let tree_len = self.len();
        if start >= tree_len {
            return;
        }

        let mut left_to_delete = end.min(tree_len).saturating_sub(start);
        if left_to_delete == tree_len {
            self.release_arena();
            return;
        }

        while !left_to_delete.is_empty() {
            let Some(root) = self.root else {
                break;
            };
            if left_to_delete == self.nodes[root].total_length {
                self.release_arena();
                return;
            }
            let deleted = self.interval_deletion_adjustment(root, start, left_to_delete);
            if deleted.is_empty() {
                break;
            }
            left_to_delete = left_to_delete.saturating_sub(deleted);
        }
    }

    pub(crate) fn merge_interval_left(&mut self, id: IntervalId) -> Option<IntervalId> {
        self.invalidate_find_cache();
        let absorb = self.node_len(id);
        if absorb.is_empty() {
            return None;
        }

        if let Some(left) = self.nodes[id].left {
            let mut predecessor = left;
            while let Some(right) = self.nodes[predecessor].right {
                self.nodes[predecessor].total_length =
                    self.nodes[predecessor].total_length.add_len(absorb);
                predecessor = right;
            }
            self.nodes[predecessor].total_length =
                self.nodes[predecessor].total_length.add_len(absorb);
            self.delete_zero_length_interval(id);
            return Some(predecessor);
        }

        self.nodes[id].total_length = self.nodes[id].total_length.saturating_sub(absorb);
        let mut predecessor = id;
        while let Some(parent) = self.nodes[predecessor].parent {
            if self.nodes[parent].right == Some(predecessor) {
                self.delete_zero_length_interval(id);
                return Some(parent);
            }
            predecessor = parent;
            self.nodes[predecessor].total_length =
                self.nodes[predecessor].total_length.saturating_sub(absorb);
        }

        None
    }

    fn remove_rightmost_interval(&mut self) -> Option<CharLen> {
        let root = self.root?;
        let id = self.rightmost_id(root);
        let removed_len = self.node_len(id);
        let left = self.nodes[id].left;
        let parent = self.nodes[id].parent;

        if let Some(parent) = parent {
            debug_assert_eq!(self.nodes[parent].right, Some(id));
            self.nodes[parent].right = left;
            if let Some(left) = left {
                self.nodes[left].parent = Some(parent);
            }
            self.propagate_subtree_exposure(Some(parent));
            self.add_length_to_ancestors(Some(parent), -(removed_len.get() as isize));
            self.balance_upwards(Some(parent));
        } else {
            self.root = left;
            if let Some(left) = left {
                self.nodes[left].parent = None;
            }
            // The other branch bumps `version` through `add_length_to_ancestors`;
            // removing the root itself is just as structural.
            self.invalidate_find_cache();
        }

        self.recycle_unlinked_node(id);
        Some(removed_len)
    }

    /// The in-order-last interval, memoized against the structural `version`.
    /// Rotations preserve in-order and node IDs. Insertions and deletions can
    /// change the rightmost node, and compaction bumps `version` to invalidate
    /// remapped IDs. The per-put trailing prune costs one node read in the
    /// steady state, avoiding a right-spine walk on every put.
    fn rightmost_id_memo(&self, root: IntervalId) -> IntervalId {
        let version = self.version.load(Ordering::Relaxed);
        if self.rightmost_gen.get() == version {
            return self.rightmost_id_cache.load();
        }
        let id = self.rightmost_id(root);
        self.rightmost_id_cache.store(id);
        self.rightmost_gen.set(version);
        id
    }

    fn prune_trailing_empty_intervals(&mut self) {
        while let Some(root) = self.root {
            let rightmost = self.rightmost_id_memo(root);
            if !self.nodes[rightmost].is_empty_plist() {
                break;
            }
            self.remove_rightmost_interval();
        }
    }

    fn live_plists(&self, id: Option<IntervalId>, f: &mut impl FnMut(Value)) {
        let Some(id) = id else {
            return;
        };
        #[cfg(any(test, feature = "test-support"))]
        TEXT_PROPERTY_ROOT_NODE_VISITS.with(|visits| visits.set(visits.get() + 1));
        let node = &self.nodes[id];
        self.live_plists(node.left, f);
        f(node.plist);
        self.live_plists(node.right, f);
    }

    fn runs(&self) -> Vec<IntervalRun> {
        let mut runs = Vec::new();
        let tracked = self.tracked_plists.borrow();
        self.push_runs(self.root, CharPos0::ZERO, tracked.as_deref(), &mut runs);
        runs
    }

    fn push_runs(
        &self,
        id: Option<IntervalId>,
        base: CharPos0,
        tracked: Option<&TrackedPlists>,
        runs: &mut Vec<IntervalRun>,
    ) -> CharPos0 {
        let Some(id) = id else {
            return base;
        };
        let node = &self.nodes[id];
        let after_left = self.push_runs(node.left, base, tracked, runs);
        let length = self.node_len(id);
        let provenance = tracked.map_or(PlistProvenance::Native, |tracked| {
            tracked.slots[id.0].provenance.clone()
        });
        runs.push(IntervalRun::from_node(after_left, node, length, provenance));
        self.push_runs(node.right, after_left.add_len(length), tracked, runs)
    }

    fn find(&self, pos: CharPos0) -> Option<(CharPos0, &IntervalNode)> {
        let (start, id) = self.find_id(pos)?;
        Some((start, &self.nodes[id]))
    }

    /// Successor steps the position memo tries before falling back to a root
    /// descent (see the walk in `find_id`).
    const FIND_MEMO_WALK_BUDGET: usize = 8;

    pub(crate) fn find_id(&self, pos: CharPos0) -> Option<(CharPos0, IntervalId)> {
        #[cfg(test)]
        self.test_counts
            .point_lookups
            .set(self.test_counts.point_lookups.get() + 1);
        let mut id = self.root?;
        // Positional last-descent memo (see the `version`/`cache_*` fields): a lookup
        // that lands inside the previously located interval, at the same tree
        // version, returns without re-descending.
        let version = self.version.load(Ordering::Relaxed);
        if self.cache_gen.get() == version {
            let start = CharPos0::new(self.cache_start.load(Ordering::Relaxed));
            let end = CharPos0::new(self.cache_end.load(Ordering::Relaxed));
            if start <= pos && pos < end {
                return Some((start, self.cache_id.load()));
            }

            // Sequential-scan finger. The containment memo above cannot serve a
            // forward property scan: `SyntaxPropRange` caches whole RUNS, so it
            // only calls back when it has consumed one and wants the position
            // one PAST it -- never a position inside the cached interval. That
            // pattern lands here every time, which is why a font-lock scroll
            // profiled as almost pure root-descent (find_id 8.29% of self time,
            // its hot instructions all parent/child pointer chasing).
            //
            // Such a lookup is asking for the tree-order successor, reachable in
            // O(1) amortized via `next_id` instead of an O(log n) descent.
            // Intervals tile the text contiguously (the invariant the forward
            // walker in `intervals_from` already relies on), so the successor
            // begins exactly where the cached interval ended. Zero-length nodes
            // contain no position and are stepped over.
            //
            // A position a few intervals PAST the memo is the same shape one
            // level up: font-lock's next keyword range starts a couple of
            // intervals after the last one it wrote. Walk up to
            // `FIND_MEMO_WALK_BUDGET` successors before giving up on the memo
            // and descending — every step is O(1) and a descent is O(log n).
            if pos >= end {
                let mut id = self.cache_id.load();
                let mut start = end;
                let mut steps = 0usize;
                while let Some(next) = self.next_id(id) {
                    steps += 1;
                    if steps > Self::FIND_MEMO_WALK_BUDGET {
                        break;
                    }
                    let next_end = start.add_len(self.node_len(next));
                    if pos < next_end {
                        self.cache_start.store(start.get(), Ordering::Relaxed);
                        self.cache_end.store(next_end.get(), Ordering::Relaxed);
                        self.cache_id.store(next);
                        self.cache_gen.set(version);
                        return Some((start, next));
                    }
                    id = next;
                    start = next_end;
                }
            }
        }
        let mut base = CharPos0::ZERO;
        loop {
            let node = &self.nodes[id];
            let left_len = self.subtree_len(node.left);
            let node_start = base.add_len(left_len);
            let node_len = self.node_len(id);
            if pos < node_start {
                id = node.left?;
            } else if pos < node_start.add_len(node_len) {
                let node_end = node_start.add_len(node_len);
                self.cache_start.store(node_start.get(), Ordering::Relaxed);
                self.cache_end.store(node_end.get(), Ordering::Relaxed);
                self.cache_id.store(id);
                self.cache_gen.set(version);
                return Some((node_start, id));
            } else {
                base = node_start.add_len(node_len);
                id = node.right?;
            }
        }
    }

    /// Invalidate the `find_id` memo by advancing the tree version. Called by the
    /// operations that change positions or node IDs.
    #[inline]
    fn invalidate_find_cache(&self) {
        self.version.fetch_add(1, Ordering::Relaxed);
    }

    /// `find_id` without consulting or updating the memo -- the ground truth used
    /// by the differential test to prove the cache never goes stale.
    #[allow(
        dead_code,
        reason = "test-only reference descent used by the differential interval tables"
    )]
    #[cfg(any(test, feature = "test-support"))]
    fn find_id_uncached(&self, pos: CharPos0) -> Option<(CharPos0, IntervalId)> {
        let mut id = self.root?;
        let mut base = CharPos0::ZERO;
        loop {
            let node = &self.nodes[id];
            let left_len = self.subtree_len(node.left);
            let node_start = base.add_len(left_len);
            let node_len = self.node_len(id);
            if pos < node_start {
                id = node.left?;
            } else if pos < node_start.add_len(node_len) {
                return Some((node_start, id));
            } else {
                base = node_start.add_len(node_len);
                id = node.right?;
            }
        }
    }

    fn first_id_after(&self, current: CharPos0) -> Option<(CharPos0, IntervalId)> {
        let mut best = None;
        self.find_first_id_after(self.root, CharPos0::ZERO, current, &mut best);
        best
    }

    fn first_start_after(&self, current: CharPos0) -> Option<CharPos0> {
        self.first_id_after(current).map(|(start, _)| start)
    }

    fn first_id_overlapping(&self, range: CharRange) -> Option<(CharPos0, IntervalId)> {
        if range.is_empty() {
            return None;
        }
        if let Some((interval_start, id)) = self.find_id(range.start())
            && self.interval_end(interval_start, id) > range.start()
        {
            return Some((interval_start, id));
        }
        self.first_id_after(range.start())
            .filter(|(next_start, _)| *next_start < range.end())
    }

    fn find_first_id_after(
        &self,
        id: Option<IntervalId>,
        base: CharPos0,
        current: CharPos0,
        best: &mut Option<(CharPos0, IntervalId)>,
    ) {
        let Some(id) = id else {
            return;
        };
        let node = &self.nodes[id];
        let left_len = self.subtree_len(node.left);
        let node_start = base.add_len(left_len);
        let node_len = self.node_len(id);
        if node_start > current {
            let replace = best.is_none_or(|(old_start, _)| node_start < old_start);
            if replace {
                *best = Some((node_start, id));
            }
            self.find_first_id_after(node.left, base, current, best);
        } else {
            self.find_first_id_after(node.right, node_start.add_len(node_len), current, best);
        }
    }
}

// ---------------------------------------------------------------------------
// Plist helpers
// ---------------------------------------------------------------------------

/// True when `left` and `right` agree (by `eq`) on every property in `keys`,
/// reading each plist straight off its interval-node `Value` spine (no `Vec`
/// materialization). An absent key reads as nil, so two plists differing only in
/// e.g. `face` compare equal for the watched display keys, and passing
/// `Value::NIL` as `right` tests whether `left`'s watched keys are all nil.
/// `syntax-table` and `category`, the plist keys syntax resolution reads.
fn syntax_relevant_names() -> [Value; 2] {
    static IDS: std::sync::OnceLock<(SymId, SymId)> = std::sync::OnceLock::new();
    let (syntax_table, category) = *IDS.get_or_init(|| {
        (
            crate::intern::intern("syntax-table"),
            crate::intern::intern("category"),
        )
    });
    [
        Value::from_sym_id(syntax_table),
        Value::from_sym_id(category),
    ]
}

const WATCHED_STACK_CAP: usize = 8;

/// Pre-extracted watched-key values from the starting interval of a scan,
/// eliminating redundant per-interval re-walks of the starting plist and
/// pairing each key with its [`WatchedPropFlags`] bit for O(1) absence skips.
enum WatchedKeyValues {
    Stack {
        len: usize,
        flags: [WatchedPropFlags; WATCHED_STACK_CAP],
        values: [Value; WATCHED_STACK_CAP],
    },
    Heap {
        flags: Vec<WatchedPropFlags>,
        values: Vec<Value>,
    },
}

impl WatchedKeyValues {
    #[inline]
    fn from_node(node: &IntervalNode, keys: &[Value], ctx: SpineReadContext) -> Self {
        if keys.len() <= WATCHED_STACK_CAP {
            let mut flags = [WatchedPropFlags::NONE; WATCHED_STACK_CAP];
            let mut values = [Value::NIL; WATCHED_STACK_CAP];
            for (index, &key) in keys.iter().enumerate() {
                let flag = WatchedPropFlags::for_key(key);
                flags[index] = flag;
                values[index] = plist_value_get_node(node, key, flag, ctx).unwrap_or(Value::NIL);
            }
            Self::Stack {
                len: keys.len(),
                flags,
                values,
            }
        } else {
            let mut flags = Vec::with_capacity(keys.len());
            let mut values = Vec::with_capacity(keys.len());
            for &key in keys {
                let flag = WatchedPropFlags::for_key(key);
                flags.push(flag);
                values.push(plist_value_get_node(node, key, flag, ctx).unwrap_or(Value::NIL));
            }
            Self::Heap { flags, values }
        }
    }

    #[inline]
    fn slices(&self) -> (&[WatchedPropFlags], &[Value]) {
        match self {
            Self::Stack { len, flags, values } => (&flags[..*len], &values[..*len]),
            Self::Heap { flags, values } => (flags.as_slice(), values.as_slice()),
        }
    }

    #[inline]
    fn matches_node(&self, keys: &[Value], node: &IntervalNode, ctx: SpineReadContext) -> bool {
        let (flags, values) = self.slices();
        for index in 0..keys.len() {
            let candidate =
                plist_value_get_node(node, keys[index], flags[index], ctx).unwrap_or(Value::NIL);
            if !eq_value(&values[index], &candidate) {
                return false;
            }
        }
        true
    }

    #[inline]
    fn all_nil(&self) -> bool {
        let (_, values) = self.slices();
        values.iter().all(|value| eq_value(value, &Value::NIL))
    }
}

/// Presence-aware counterpart of [`WatchedKeyValues`], distinguishing absent
/// keys (`None`) from explicit `nil` values (`Some(Value::NIL)`).
enum WatchedKeyStates {
    Stack {
        len: usize,
        flags: [WatchedPropFlags; WATCHED_STACK_CAP],
        states: [Option<Value>; WATCHED_STACK_CAP],
    },
    Heap {
        flags: Vec<WatchedPropFlags>,
        states: Vec<Option<Value>>,
    },
}

impl WatchedKeyStates {
    #[inline]
    fn from_node(node: &IntervalNode, keys: &[Value], ctx: SpineReadContext) -> Self {
        if keys.len() <= WATCHED_STACK_CAP {
            let mut flags = [WatchedPropFlags::NONE; WATCHED_STACK_CAP];
            let mut states = [None; WATCHED_STACK_CAP];
            for (index, &key) in keys.iter().enumerate() {
                let flag = WatchedPropFlags::for_key(key);
                flags[index] = flag;
                states[index] = plist_value_get_node(node, key, flag, ctx);
            }
            Self::Stack {
                len: keys.len(),
                flags,
                states,
            }
        } else {
            let mut flags = Vec::with_capacity(keys.len());
            let mut states = Vec::with_capacity(keys.len());
            for &key in keys {
                let flag = WatchedPropFlags::for_key(key);
                flags.push(flag);
                states.push(plist_value_get_node(node, key, flag, ctx));
            }
            Self::Heap { flags, states }
        }
    }

    #[inline]
    fn all_absent(keys: &[Value]) -> Self {
        if keys.len() <= WATCHED_STACK_CAP {
            let mut flags = [WatchedPropFlags::NONE; WATCHED_STACK_CAP];
            for (index, &key) in keys.iter().enumerate() {
                flags[index] = WatchedPropFlags::for_key(key);
            }
            Self::Stack {
                len: keys.len(),
                flags,
                states: [None; WATCHED_STACK_CAP],
            }
        } else {
            let flags = keys
                .iter()
                .copied()
                .map(WatchedPropFlags::for_key)
                .collect();
            let states = vec![None; keys.len()];
            Self::Heap { flags, states }
        }
    }

    #[inline]
    fn slices(&self) -> (&[WatchedPropFlags], &[Option<Value>]) {
        match self {
            Self::Stack { len, flags, states } => (&flags[..*len], &states[..*len]),
            Self::Heap { flags, states } => (flags.as_slice(), states.as_slice()),
        }
    }

    #[inline]
    fn matches_node(&self, keys: &[Value], node: &IntervalNode, ctx: SpineReadContext) -> bool {
        let (flags, states) = self.slices();
        for index in 0..keys.len() {
            let candidate = plist_value_get_node(node, keys[index], flags[index], ctx);
            match (states[index], candidate) {
                (None, None) => {}
                (Some(expected), Some(actual)) if eq_value(&expected, &actual) => {}
                _ => return false,
            }
        }
        true
    }

    #[inline]
    fn is_all_absent(&self) -> bool {
        let (_, states) = self.slices();
        states.iter().all(Option::is_none)
    }
}

#[inline]
fn watched_keys_equal_eq_plist_mode(
    left: Value,
    right: Value,
    keys: &[Value],
    mode: SpineReadMode,
) -> bool {
    match mode {
        SpineReadMode::Observed => keys.iter().all(|k| {
            let a = plist_value_get_impl::<true>(left, *k).unwrap_or(Value::NIL);
            let b = plist_value_get_impl::<true>(right, *k).unwrap_or(Value::NIL);
            eq_value(&a, &b)
        }),
        SpineReadMode::Unobserved => keys.iter().all(|k| {
            let a = plist_value_get_impl::<false>(left, *k).unwrap_or(Value::NIL);
            let b = plist_value_get_impl::<false>(right, *k).unwrap_or(Value::NIL);
            eq_value(&a, &b)
        }),
    }
}

/// Return whether `plist` contains any `(key, val)` pair matching by `eq`
/// (allocation-free mirror of `plist_pairs(plist).iter().any(...)`).
fn plist_contains_pair_eq(plist: Value, key: Value, val: Value) -> bool {
    let mut tail = plist;
    while tail.is_cons() {
        let name = tail.cons_car();
        let rest = tail.cons_cdr();
        if !rest.is_cons() {
            break;
        }
        if eq_value(&name, &key) && eq_value(&rest.cons_car(), &val) {
            return true;
        }
        tail = rest.cons_cdr();
    }
    false
}

/// Allocation-free `eq` plist comparison matching the existing `plists_equal_eq`
/// semantics (including key-order independence and duplicate-key handling) with
/// an O(1) pointer-equality fast path when two intervals share the same plist.
fn plist_values_equal_eq(left: Value, right: Value) -> bool {
    if eq_value(&left, &right) {
        return true;
    }
    let mut left_cur = left;
    let mut right_len_cur = right;
    while left_cur.is_cons() {
        let key = left_cur.cons_car();
        let left_rest = left_cur.cons_cdr();
        if !left_rest.is_cons() {
            break;
        }
        let val = left_rest.cons_car();
        left_cur = left_rest.cons_cdr();

        // Advance right_len_cur by one complete pair to verify equal pair counts.
        if !right_len_cur.is_cons() {
            return false;
        }
        let right_rest = right_len_cur.cons_cdr();
        if !right_rest.is_cons() {
            return false;
        }
        right_len_cur = right_rest.cons_cdr();

        if !plist_contains_pair_eq(right, key, val) {
            return false;
        }
    }
    // `right` must have no remaining complete pairs.
    !(right_len_cur.is_cons() && right_len_cur.cons_cdr().is_cons())
}

fn plists_equal_eq(left: &[(Value, Value)], right: &[(Value, Value)]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter().all(|(left_key, left_value)| {
        right.iter().any(|(right_key, right_value)| {
            eq_value(left_key, right_key) && eq_value(left_value, right_value)
        })
    })
}

fn plists_equal_values_equal(left: &[(Value, Value)], right: &[(Value, Value)]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter().all(|(left_key, left_value)| {
        right.iter().any(|(right_key, right_value)| {
            eq_value(left_key, right_key) && equal_value(left_value, right_value, 0)
        })
    })
}

// ---------------------------------------------------------------------------
// TextPropertyTable
// ---------------------------------------------------------------------------

/// How an ordered property plist is applied to an interval.
///
/// This makes GNU's two distinct ordering policies explicit at call sites,
/// instead of encoding them as an easy-to-reverse iterator convention.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum PropertyPlistApplication {
    /// Apply pairs in plist order, as GNU `Fadd_text_properties` does.
    ///
    /// Each newly added pair is prepended, so a fresh destination observes the
    /// reverse of the supplied plist order.
    AddProperties,
    /// Apply pairs in reverse so the destination retains their supplied order.
    ///
    /// GNU `propertize` obtains this effect by reversing its plist before
    /// calling `add-text-properties`.
    PreserveSuppliedOrder,
}

/// One property-bearing string participating in a concatenation.
///
/// The offset is a character length, not an untyped byte/character integer:
/// interval storage and GNU's string-property positions are character based
/// even when the destination string is multibyte.
#[doc(hidden)]
pub struct ShiftedTextPropertySource {
    table: TextPropertyTable,
    char_offset: CharLen,
}

impl ShiftedTextPropertySource {
    #[doc(hidden)]
    pub fn new(table: TextPropertyTable, char_offset: CharLen) -> Self {
        Self { table, char_offset }
    }
}

/// Conservative answer to whether a text-property name can occur in a table.
///
/// `DefinitelyAbsent` is proof and may be used to skip an interval-tree walk.
/// `PossiblyPresent` is not proof of presence: removals deliberately need not
/// recount the whole tree, so it can remain positive after the last occurrence
/// is removed.  Making the asymmetry an enum prevents a plain `bool` from
/// inviting callers to infer more than the index guarantees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum PropertyNamePresence {
    DefinitelyAbsent,
    PossiblyPresent,
}

/// End of a syntax run, with the result of its live-plist admission check.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum SyntaxPropertyRunEnd {
    Private(CharPos0),
    Untracked(CharPos0),
}

impl SyntaxPropertyRunEnd {
    pub fn position(self) -> CharPos0 {
        match self {
            Self::Private(end) | Self::Untracked(end) => end,
        }
    }
}

#[derive(Clone, Copy)]
enum SyntaxPlistCoverage {
    Private,
    NeutralExposures,
}

/// Plist facts checked for a synchronous syntax scan.
///
/// The admission is scoped to ONE scan of `range()` and is minted once by
/// [`TextPropertyTable::syntax_scan_plists`]. It cannot outlive the shared
/// borrow of the table it was minted from: `TextPropertyTable` is `!Sync`, so
/// the token is `!Send`, and a `&mut` path to the admitted text is a compile
/// error while the scan holds it. A quit poll that can run Lisp ENDS the
/// admission; the scan re-admits after the poll, the same way a
/// `PropertizeFrontier` restarts a match. No syntax-propertize, hook, or
/// allocation that can run Lisp may happen between the mint and the last use.
#[doc(hidden)]
pub enum SyntaxScanPlists<'a> {
    Private(SyntaxPrivatePlists<'a>),
    NeutralExposures(SyntaxNeutralPlists<'a>),
}

impl SyntaxScanPlists<'_> {
    /// The character range the admission proves (never extend a read beyond it).
    pub fn range(&self) -> CharRange {
        match self {
            Self::Private(private) => private.range(),
            Self::NeutralExposures(neutral) => neutral.range(),
        }
    }
}

/// Proof that every spine in `range` is private and the family's write and
/// exposure revisions are current. The borrow witness ties the proof to the
/// one shared table borrow used at the mint; its only constructor is
/// [`TextPropertyTable::syntax_scan_plists`].
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct SyntaxPrivatePlists<'a> {
    range: CharRange,
    table: std::marker::PhantomData<&'a TextPropertyTable>,
}

impl SyntaxPrivatePlists<'_> {
    pub fn range(self) -> CharRange {
        self.range
    }
}

/// All exposed spines agree with the native index that they carry neither
/// syntax key. This view must be dropped before Lisp or an edit can run.
#[doc(hidden)]
pub struct SyntaxNeutralPlists<'a> {
    table: Ref<'a, TextPropertyTable>,
    range: CharRange,
}

/// What the native index proves about a run under a neutral plist view.
#[doc(hidden)]
pub enum SyntaxNeutralRun<'a> {
    PropertyFree(CharRange),
    ReadPlist {
        plist: Option<BorrowedIntervalPlist<'a>>,
        start: CharPos0,
        end: CharPos0,
    },
}

impl SyntaxNeutralPlists<'_> {
    pub fn describes_table(&self, table: &TextPropertyTable) -> bool {
        std::ptr::eq(&*self.table, table)
    }

    pub fn range(&self) -> CharRange {
        self.range
    }

    pub fn run(&self, pos: CharPos0, cap: CharPos0) -> SyntaxNeutralRun<'_> {
        if pos < cap
            && let Some(range) = self.table.indexed_free_syntax_run(
                pos,
                cap,
                Some(&self.table.syntax_prop_range_hint),
                CharRange::new,
            )
        {
            return SyntaxNeutralRun::PropertyFree(range);
        }
        self.table
            .with_interval_syntax_prop_run(pos, cap, |plist, start, end| {
                SyntaxNeutralRun::ReadPlist { plist, start, end }
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PropertyNameIdentity(usize);

impl PropertyNameIdentity {
    fn membership_bit(self) -> u64 {
        let bits = self.0 >> crate::tagged::value::TAG_BITS;
        1 << ((bits ^ (bits >> 6)) & 63)
    }
}

impl From<Value> for PropertyNameIdentity {
    fn from(value: Value) -> Self {
        Self(value.bits())
    }
}

/// Property names known to have been assigned since the last exact rebuild.
///
/// Identities are raw tagged bits rather than `Value`s so a stale conservative
/// entry is not a GC root.  While a name is live in an interval its plist is the
/// real root; after removal, identity reuse can only cause a harmless false
/// positive (`PossiblyPresent`), never a false `DefinitelyAbsent`.
#[derive(Clone, Debug, Default)]
enum ConservativePropertyNames {
    /// The common no-properties case has no heap allocation.
    #[default]
    Empty,
    /// Snapshots share the summary in O(1); the next mutation detaches it.
    Assigned(Arc<AssignedPropertyNames>),
}

#[derive(Clone, Debug, Default)]
struct AssignedPropertyNames {
    identities: FxHashSet<PropertyNameIdentity>,
    membership_mask: u64,
    #[cfg(test)]
    probes: Cell<usize>,
}

impl AssignedPropertyNames {
    fn insert(&mut self, identity: PropertyNameIdentity) {
        self.membership_mask |= identity.membership_bit();
        self.identities.insert(identity);
    }

    fn contains(&self, identity: PropertyNameIdentity) -> bool {
        // A set bit can belong to another identity. Keep the exact lookup
        // for every occupied bit.
        if self.membership_mask & identity.membership_bit() == 0 {
            return false;
        }
        #[cfg(test)]
        self.probes.set(self.probes.get() + 1);
        self.identities.contains(&identity)
    }
}

impl ConservativePropertyNames {
    fn from_runs(runs: &[IntervalRun]) -> Self {
        let mut names = Self::default();
        for run in runs {
            names.observe_plist(run.plist);
        }
        names
    }

    fn observe(&mut self, name: Value) {
        let identity = name.into();
        match self {
            Self::Empty => {
                let mut assigned = AssignedPropertyNames::default();
                assigned.insert(identity);
                *self = Self::Assigned(Arc::new(assigned));
            }
            Self::Assigned(assigned) => {
                // A put of a name already on record is the common case
                // (font-lock writes the same few names over and over): a
                // read probe answers it without `make_mut`'s reference-count
                // check and the insert's write path.
                if !assigned.identities.contains(&identity) {
                    Arc::make_mut(assigned).insert(identity);
                }
            }
        }
    }

    fn observe_plist(&mut self, mut plist: Value) {
        while plist.is_cons() {
            let name = plist.cons_car();
            let rest = plist.cons_cdr();
            if !rest.is_cons() {
                break;
            }
            self.observe(name);
            plist = rest.cons_cdr();
        }
    }

    fn include(&mut self, other: &Self) {
        let Self::Assigned(other) = other else {
            return;
        };
        match self {
            Self::Empty => *self = Self::Assigned(Arc::clone(other)),
            Self::Assigned(assigned) if !Arc::ptr_eq(assigned, other) => {
                let assigned = Arc::make_mut(assigned);
                assigned.membership_mask |= other.membership_mask;
                assigned.identities.extend(other.identities.iter().copied());
            }
            Self::Assigned(_) => {}
        }
    }

    #[cfg(test)]
    fn hash_probes(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Assigned(assigned) => assigned.probes.get(),
        }
    }

    #[cfg(test)]
    fn reset_hash_probes(&self) {
        if let Self::Assigned(assigned) = self {
            assigned.probes.set(0);
        }
    }

    fn presence(&self, name: Value) -> PropertyNamePresence {
        let is_known = match self {
            Self::Empty => false,
            Self::Assigned(assigned) => assigned.contains(name.into()),
        };
        if is_known {
            PropertyNamePresence::PossiblyPresent
        } else {
            PropertyNamePresence::DefinitelyAbsent
        }
    }
}

/// An absence proof for escaped plist spines is valid only while the exact
/// cons cells read by the scan remain unchanged. Raw Lisp cons writes use
/// the same collection journal as native writes. Bulk proofs stay outside
/// enclosing captures so a point read can observe only its own plist.
#[derive(Debug)]
enum ExposedNameSummary {
    Observed {
        names: ConservativePropertyNames,
        journal: LivePlistJournal,
        syntax_neutral: bool,
    },
    // A bounded collection capture can run out of room. Keeping a
    // conservative result avoids repeating a large scan on every query.
    Unavailable,
}

#[derive(Debug, Default)]
struct ExposedNameCache {
    cached: RefCell<Option<Box<ExposedNameSummary>>>,
    #[cfg(any(test, feature = "test-support"))]
    inspections: Cell<usize>,
}

impl Clone for ExposedNameCache {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl ExposedNameCache {
    fn clear(&self) {
        self.cached.borrow_mut().take();
    }

    fn may_contain_any(
        &self,
        names: &[Value],
        summarize: impl FnOnce() -> (ConservativePropertyNames, bool),
    ) -> bool {
        self.inspect(summarize, |known, _| {
            names
                .iter()
                .any(|&name| known.presence(name) == PropertyNamePresence::PossiblyPresent)
        })
        .unwrap_or(true)
    }

    #[cold]
    fn summarize(plists: impl Iterator<Item = (Value, bool)>) -> (ConservativePropertyNames, bool) {
        let mut names = ConservativePropertyNames::default();
        let mut syntax_neutral = true;
        for (mut tail, indexed_syntax) in plists {
            // Walk the live spine even after a Lisp splice. The cons
            // accessors record the values read by the synopsis.
            let mut guard = crate::symbol::plist_core::SafeTailGuard::new(tail);
            while tail.is_cons() {
                let rest = tail.cons_cdr();
                if !rest.is_cons() {
                    break;
                }
                names.observe(tail.cons_car());
                tail = rest.cons_cdr();
                if guard.found_cycle_after_advance(tail) {
                    break;
                }
            }
            syntax_neutral &= !indexed_syntax && tail.is_nil();
        }
        syntax_neutral &= syntax_relevant_names()
            .iter()
            .all(|&name| names.presence(name) == PropertyNamePresence::DefinitelyAbsent);
        (names, syntax_neutral)
    }

    fn inspect<R>(
        &self,
        summarize: impl FnOnce() -> (ConservativePropertyNames, bool),
        query: impl FnOnce(&ConservativePropertyNames, bool) -> R,
    ) -> Option<R> {
        // An enclosing capture would have to observe every exposed spine to
        // prove global absence. Leave that query conservative and let callers
        // observe whichever range or plist they actually inspect.
        if collection_reads::is_active() {
            return None;
        }
        #[cfg(any(test, feature = "test-support"))]
        self.inspections.set(self.inspections.get() + 1);
        let mut cached = self.cached.borrow_mut();
        match cached.as_deref_mut() {
            Some(ExposedNameSummary::Observed {
                names,
                journal,
                syntax_neutral,
            }) => {
                if journal.is_current() {
                    return Some(query(names, *syntax_neutral));
                }
            }
            Some(ExposedNameSummary::Unavailable) => return None,
            None => {}
        }
        let ((known, syntax_neutral), journal) = collection_reads::capture_live_plist(summarize);
        let Some(journal) = journal else {
            *cached = Some(Box::new(ExposedNameSummary::Unavailable));
            return None;
        };
        let result = query(&known, syntax_neutral);
        *cached = Some(Box::new(ExposedNameSummary::Observed {
            names: known,
            journal,
            syntax_neutral,
        }));
        Some(result)
    }
}

/// Effect a wholesale interval-tree replacement can have on property names.
///
/// Requiring this at the replacement boundary makes a mutation that can add
/// names declare its source.  Pure structural rewrites retain the shared
/// summary without an O(intervals) recount.
enum ReplacementPropertyNames<'a> {
    Include(&'a ConservativePropertyNames),
}

/// An owned native read projection of a text-property interval partition.
///
/// This copies live ranges and their ORIGINAL plist heads, not interval nodes
/// or Lisp cons cells. It therefore keeps the existing table-clone aliasing
/// contract: range replacement does not change these ranges, while mutation
/// of an already-shared plist remains visible through that plist identity.
///
/// This is NOT a GC root. Before invoking Lisp or collecting, its owner must
/// register this view's traced roots as well as the source string's root. The
/// source string needs a root even when this view is absent or empty, because
/// layout also retains the string as the object of later display sites.
/// A liveness lease does not grant mutation freshness or replay authority.
#[derive(Clone, Debug)]
pub struct TextPropertyReadView {
    // Same contiguous, zero-based partition as IntervalTree::cursor_at(0),
    // including nil-property nodes and the tree's actual trailing extent.
    runs: Vec<ObjectIntervalPlistRun>,
    // Capture the summary and the shared-spine revision together.
    property_names: ConservativePropertyNames,
    exposed_plists: Vec<Value>,
    earliest_exposed_epoch: Option<ExposedPlistMutationEpoch>,
    exposed_names: ExposedNameCache,
    plist_revisions: PlistRevisions,
}

static_assertions::assert_not_impl_any!(TextPropertyReadView: Send, Sync);

impl TextPropertyTable {
    /// Capture a read projection without allocating Lisp intervals.
    ///
    /// Capture is synchronous and callback-free. No source table borrow
    /// escapes; callers must install roots before any subsequent safepoint.
    pub fn read_view(&self) -> TextPropertyReadView {
        self.refresh_plist_observations();
        let exposed_plists = self.intervals.with_exposed_nodes(|ids| {
            ids.iter()
                .map(|&id| self.intervals.nodes[id].plist)
                .collect()
        });
        let earliest_exposed_epoch = self.intervals.earliest_exposed_epoch();
        TextPropertyReadView {
            runs: self
                .intervals
                .cursor_at(CharPos0::ZERO)
                .map(|(start, end, node)| ObjectIntervalPlistRun::new(start, end, node.plist))
                .collect(),
            property_names: self.property_names.borrow().clone(),
            exposed_plists,
            earliest_exposed_epoch,
            exposed_names: ExposedNameCache::default(),
            plist_revisions: self.plist_revisions.share(!self.intervals.is_empty()),
        }
    }
}

impl TextPropertyReadView {
    fn property_name_presence(&self, name: Value) -> PropertyNamePresence {
        if !self.plist_revisions.exposures_are_current()
            || !self.plist_revisions.typed_writes_are_current()
            || self.property_names.presence(name) == PropertyNamePresence::PossiblyPresent
        {
            return PropertyNamePresence::PossiblyPresent;
        }
        if !self.exposed_plists.is_empty() {
            let current_epoch = current_exposed_plist_mutation_epoch();
            if self.earliest_exposed_epoch == Some(current_epoch) {
                if collection_reads::is_active() {
                    collection_reads::record_exposed_plist_epoch_dependency(current_epoch);
                }
                return PropertyNamePresence::DefinitelyAbsent;
            }
            if self.exposed_names.may_contain_any(&[name], || {
                ExposedNameCache::summarize(self.exposed_plists.iter().map(|&plist| (plist, false)))
            }) {
                return PropertyNamePresence::PossiblyPresent;
            }
        }
        PropertyNamePresence::DefinitelyAbsent
    }

    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    fn rank_at(&self, pos: CharPos0) -> Option<usize> {
        let rank = self
            .runs
            .partition_point(|run| run.start() <= pos)
            .checked_sub(1)?;
        (pos < self.runs[rank].end()).then_some(rank)
    }

    fn plist_at(&self, pos: CharPos0) -> Option<Value> {
        self.rank_at(pos).map(|rank| self.runs[rank].plist())
    }

    #[inline]
    fn spine_read_mode(&self) -> SpineReadMode {
        if !collection_reads::is_active() {
            return SpineReadMode::Unobserved;
        }
        if !self.plist_revisions.typed_writes_are_current()
            || !self.plist_revisions.exposures_are_current()
        {
            return SpineReadMode::Observed;
        }
        let current_epoch = current_exposed_plist_mutation_epoch();
        if !self.exposed_plists.is_empty() && self.earliest_exposed_epoch != Some(current_epoch) {
            return SpineReadMode::Observed;
        }
        self.plist_revisions.mark_spine_watched();
        collection_reads::record_text_prop_and_exposed_plist_dependency(current_epoch);
        SpineReadMode::Unobserved
    }

    pub fn get_property_at_char_pos(&self, pos: CharPos0, name: Value) -> Option<Value> {
        if self.property_name_presence(name) == PropertyNamePresence::DefinitelyAbsent {
            return None;
        }
        let mode = self.spine_read_mode();
        plist_value_get_mode(self.plist_at(pos)?, name, mode)
    }

    /// Preserve the existing first-key-wins map projection, used by layout's
    /// composition comparison after removing face/font-lock-face keys.
    pub fn get_properties_at_char_pos(&self, pos: CharPos0) -> HashMap<Value, Value> {
        let Some(rank) = self.rank_at(pos) else {
            return HashMap::new();
        };
        let run = &self.runs[rank];
        PropertyInterval::from_plist(
            CharRange::new(run.start(), run.end()),
            &plist_pairs(run.plist()),
        )
        .properties
    }

    pub fn has_any_non_nil_property_in_char_range(&self, range: CharRange, keys: &[Value]) -> bool {
        if range.is_empty()
            || keys.is_empty()
            || keys.iter().all(|key| {
                self.property_name_presence(*key) == PropertyNamePresence::DefinitelyAbsent
            })
        {
            return false;
        }
        let Some(rank) = self.rank_at(range.start()) else {
            return false;
        };
        let mode = self.spine_read_mode();
        self.runs[rank..]
            .iter()
            .take_while(|run| run.start() < range.end())
            .any(|run| !watched_keys_equal_eq_plist_mode(run.plist(), Value::NIL, keys, mode))
    }

    /// Like TextPropertyTable, ignore raw boundaries with EQ-equivalent
    /// complete plists, including duplicates and reordered plist pairs.
    pub fn next_property_change_after_char_pos(&self, pos: CharPos0) -> Option<CharPos0> {
        let rank = self.rank_at(pos)?;
        let current = plist_pairs(self.runs[rank].plist());
        for run in &self.runs[rank + 1..] {
            if !plists_equal_eq(&current, &plist_pairs(run.plist())) {
                return Some(run.start());
            }
        }
        let end = self.runs.last()?.end();
        (!plists_equal_eq(&current, &[])).then_some(end)
    }

    /// Previous raw interval boundary strictly before `pos` (or `CharPos0::ZERO`
    /// when `pos > 0` lies in the first interval or before any interval).
    pub fn previous_property_boundary_before_char_pos(&self, pos: CharPos0) -> Option<CharPos0> {
        if pos == CharPos0::ZERO {
            return None;
        }
        let prev = CharPos0::new(pos.get() - 1);
        match self.rank_at(prev) {
            Some(rank) => Some(self.runs[rank].start()),
            None => Some(
                self.runs
                    .last()
                    .map(ObjectIntervalPlistRun::end)
                    .filter(|&end| end < pos)
                    .unwrap_or(CharPos0::ZERO),
            ),
        }
    }

    pub fn next_single_property_change_after_char_pos(
        &self,
        pos: CharPos0,
        name: Value,
    ) -> Option<CharPos0> {
        if self.property_name_presence(name) == PropertyNamePresence::DefinitelyAbsent {
            return None;
        }
        let rank = self.rank_at(pos)?;
        let mode = self.spine_read_mode();
        let current =
            plist_value_get_mode(self.runs[rank].plist(), name, mode).unwrap_or(Value::NIL);
        let mut boundary = self.runs[rank].end();
        for run in &self.runs[rank + 1..] {
            let value = plist_value_get_mode(run.plist(), name, mode).unwrap_or(Value::NIL);
            if !eq_value(&current, &value) {
                return Some(run.start());
            }
            boundary = run.end();
        }
        (!eq_value(&current, &Value::NIL)).then_some(boundary)
    }

    pub fn previous_single_property_change_before_char_pos(
        &self,
        pos: CharPos0,
        name: Value,
    ) -> Option<CharPos0> {
        if self.property_name_presence(name) == PropertyNamePresence::DefinitelyAbsent {
            return None;
        }
        let mode = self.spine_read_mode();
        let (current, mut boundary, mut previous) = match self.rank_at(pos) {
            Some(rank) => (
                plist_value_get_mode(self.runs[rank].plist(), name, mode),
                self.runs[rank].start(),
                rank.checked_sub(1),
            ),
            None => {
                let rank = self.runs.len().checked_sub(1)?;
                (None, self.runs[rank].end(), Some(rank))
            }
        };
        let current_normalized = current.unwrap_or(Value::NIL);
        loop {
            if boundary == CharPos0::ZERO {
                return current.is_some().then_some(CharPos0::ZERO);
            }
            let Some(rank) = previous else {
                return current.is_some().then_some(CharPos0::ZERO);
            };
            let run = &self.runs[rank];
            let before = plist_value_get_mode(run.plist(), name, mode).unwrap_or(Value::NIL);
            if !eq_value(&current_normalized, &before) {
                return Some(boundary);
            }
            boundary = run.start();
            previous = rank.checked_sub(1);
        }
    }
}

/// Text-property interval storage.
///
/// The backing store is a GNU-shaped augmented interval tree.  Callers still
/// use absolute character positions; internally node starts are derived from
/// subtree lengths.
/// See `TextPropertyTable::journal_mark`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum JournalMark {
    Fresh,
    Armed,
    Dirty,
}

#[derive(Debug)]
pub struct TextPropertyTable {
    intervals: IntervalTree,
    /// GNU `buffer_intervals (buffer) != NULL`: the interval tree EXISTS.
    ///
    /// GNU creates the tree on the first property store and keeps it after
    /// the last property is removed; only these sites set it back to NULL:
    /// deleting the whole text (`src/intervals.c:1324-1328` and `:1346`),
    /// `reset_buffer` (`src/buffer.c:633`), killing the buffer
    /// (`src/buffer.c:2136`), and `set-auto-coding`'s whole-text delete
    /// (`src/fileio.c:3871`).  `current_column` dispatches on this state
    /// (`src/indent.c:365-370`), not on whether any property is present, so
    /// the two must stay distinct.
    pub(crate) interval_tree_present: bool,
    property_names: RefCell<ConservativePropertyNames>,
    // Shallow clones and read views observe stores into the same conses.
    plist_revisions: PlistRevisions,
    /// Bumped by every mutating entry point; run-caching scanners key their
    /// memos on it (together with the buffer content epoch) so a property
    /// change invalidates them. Monotonic, wraps never (u64).
    pub(crate) mutation_tick: u64,
    /// String collection-journal state. Not a Lisp root.
    ///
    /// `Fresh` is a new or wholesale-replaced table. `Armed` means
    /// `with_string_text_props_mut` entered the closure. `Dirty` means a
    /// mutator changed property contents. Fresh and Dirty both count as
    /// changed, because replacing the table installs a Fresh one that must
    /// journal. Armed means the closure ran and did not dirty.
    ///
    /// A future `&mut self` mutator that forgets `mark_journal_dirty` silently
    /// drops that journal and leaves a stale collection capture.
    journal_mark: JournalMark,
    /// Bumped only by mutations that can change `syntax-table`/`category`
    /// presence or values: exact for by-name put/remove, conservative for
    /// bulk plist replacement, and NOT bumped by pure position adjusts
    /// (those always ride a content-epoch change). The syntax-run memo keys
    /// on this so font-lock's per-token `face` writes stop invalidating it.
    pub(crate) syntax_prop_tick: u64,
    // A split can preserve a Lisp-written syntax key in a private spine.
    // This change need not lie within the mutator's requested character range.
    copied_syntax_tick: Cell<u64>,
    /// Monotonic high-water tick bumped whenever an external Lisp cons write
    /// advances `EXPOSED_PLIST_MUTATION_EPOCH` while this table has exposed
    /// interval plists. Never decreases when exposed intervals are later
    /// detached, preventing revision-key collisions in syntax/fontified memos.
    exposed_mutation_tick: Cell<u64>,
    observed_exposed_mutation_epoch: Cell<Option<ExposedPlistMutationEpoch>>,
    /// Lazy "does ANY interval carry a syntax-relevant key?" memo, packed as
    /// `((syntax_prop_tick + 1) << 1) | any` — the +1 makes the default `0`
    /// never match, and the answer self-recomputes on first query after a
    /// syntax-relevant mutation. One full-tree bit scan per such mutation,
    /// zero per-mutation bookkeeping. Atomic (not Cell) from when the table
    /// backed a shared empty static; ordering is Relaxed — a racing recompute
    /// is just repeated work.
    pub(crate) syntax_prop_any: std::sync::atomic::AtomicU64,
    /// Lazy sorted list of the bit-set intervals' `[start, end)` bounds,
    /// tagged with the `syntax_prop_tick + 1` it was built at (0 = never).
    /// Sparse in practice (elisp-mode marks ~21 docstring delimiters in a
    /// 50k-interval fontified buffer), so queries binary-search this instead
    /// of walking thousands of face intervals. A Mutex from when the table
    /// backed a shared empty static; the table is thread-confined, so it is
    /// uncontended — and a failed try_lock just falls back to the cursor walk.
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) syntax_prop_ranges: std::sync::Mutex<(u64, Vec<(CharPos0, CharPos0)>)>,
    /// Test-support spelling: same field, `pub` only in the test-support build
    /// (attribute macros cannot decorate struct fields; see B3 V1 note).
    #[cfg(any(test, feature = "test-support"))]
    syntax_prop_ranges: std::sync::Mutex<(u64, Vec<(CharPos0, CharPos0)>)>,
    /// Last partition used by an admitted neutral scan. Recheck either side
    /// against the index before using it, including after range edits.
    syntax_prop_range_hint: Cell<usize>,
}

/// Absence of string text properties, with no Lisp values or table storage.
///
/// This state can be shared between threads. A real interval table remains
/// borrowed from its string on the mutator that owns it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct EmptyTextProperties {
    _private: (),
}

static_assertions::assert_impl_all!(EmptyTextProperties: Send, Sync, Clone, Copy, std::fmt::Debug, Default, Eq, PartialEq, std::hash::Hash);
const _: () = {
    assert!(std::mem::size_of::<EmptyTextProperties>() == 0);
    assert!(std::mem::align_of::<EmptyTextProperties>() == 1);
};

impl EmptyTextProperties {
    /// Construct the property-free state without allocating a table.
    pub const fn new() -> Self {
        Self { _private: () }
    }

    /// Read the empty state on the receiving thread.
    pub const fn view(self) -> TextPropertiesRef<'static> {
        TextPropertiesRef { table: None }
    }
}

/// A read-only string interval view, including the absence of a table.
///
/// Copying this view copies its borrow; [`Self::to_owned_table`] explicitly
/// copies table storage. An attached empty table stays distinguishable from
/// absence through [`Self::as_table`], including its revision history.
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
pub struct TextPropertiesRef<'a> {
    table: Option<&'a TextPropertyTable>,
}

static_assertions::assert_impl_all!(TextPropertiesRef<'static>: Clone, Copy, std::fmt::Debug);
static_assertions::assert_not_impl_any!(TextPropertiesRef<'static>: Send, Sync);
const _: () = {
    assert!(std::mem::size_of::<TextPropertiesRef<'static>>() == std::mem::size_of::<usize>());
    assert!(std::mem::align_of::<TextPropertiesRef<'static>>() == std::mem::align_of::<usize>());
    assert!(std::mem::offset_of!(TextPropertiesRef<'static>, table) == 0);
};

impl<'a> TextPropertiesRef<'a> {
    pub(crate) const fn from_table(table: &'a TextPropertyTable) -> Self {
        Self { table: Some(table) }
    }

    /// The actual borrowed table, if the string owns one.
    #[inline]
    pub const fn as_table(self) -> Option<&'a TextPropertyTable> {
        self.table
    }

    #[inline]
    pub fn is_empty(self) -> bool {
        self.table.is_none_or(TextPropertyTable::is_empty)
    }

    #[inline]
    pub fn mutation_tick(self) -> u64 {
        self.table.map_or(0, TextPropertyTable::mutation_tick)
    }

    /// Copy a real table, or create an empty owned table for later mutation.
    #[inline]
    pub fn to_owned_table(self) -> TextPropertyTable {
        self.table.map_or_else(TextPropertyTable::new, Clone::clone)
    }

    #[inline]
    pub fn get_property_at_char_pos(self, pos: CharPos0, name: Value) -> Option<Value> {
        self.table
            .and_then(|table| table.get_property_at_char_pos(pos, name))
    }

    #[inline]
    pub fn slice_char_range(self, range: CharRange) -> TextPropertyTable {
        self.table.map_or_else(TextPropertyTable::new, |table| {
            table.slice_char_range(range)
        })
    }

    #[inline]
    pub fn object_interval_runs_for_char_len(self, len: CharLen) -> Vec<ObjectIntervalRun> {
        self.table.map_or_else(Vec::new, |table| {
            table.object_interval_runs_for_char_len(len)
        })
    }

    #[inline]
    pub fn object_interval_plist_runs_for_char_len(
        self,
        len: CharLen,
    ) -> Vec<BorrowedObjectIntervalPlistRun<'a>> {
        self.table.map_or_else(Vec::new, |table| {
            table.object_interval_plist_runs_for_char_len(len)
        })
    }

    #[inline]
    pub fn for_each_interval_from_char_pos(
        self,
        pos: CharPos0,
        f: impl FnMut(CharPos0, CharPos0, BorrowedIntervalPlist<'a>) -> bool,
    ) {
        if let Some(table) = self.table {
            table.for_each_interval_from_char_pos(pos, f);
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn for_each_root(self, f: impl FnMut(Value)) {
        if let Some(table) = self.table {
            table.for_each_root(f);
        }
    }

    #[cfg(feature = "gc-memory-telemetry")]
    #[inline]
    pub(crate) fn memory_telemetry_storage(self) -> TextPropertyMemoryStorage {
        self.table.map_or_else(
            TextPropertyMemoryStorage::default,
            TextPropertyTable::memory_telemetry_storage,
        )
    }
}

/// Clip a cached-range endpoint for a deletion of `range` (length
/// `del_len`): positions past the deletion shift down, positions inside
/// clamp to its start.
fn clip_char_pos_for_delete(pos: CharPos0, range: CharRange, del_len: CharLen) -> CharPos0 {
    if pos >= range.end() {
        CharPos0::new(pos.get() - del_len.get())
    } else if pos > range.start() {
        range.start()
    } else {
        pos
    }
}

// How many whole interval trees have been copied, for tests.
//
// A copy is invisible to every correctness assertion -- the copy holds the
// same intervals -- so the only way to pin "this primitive reads the tree
// instead of duplicating it" is to count the duplications.
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TABLE_CLONES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn reset_text_property_table_clones_for_test() {
    TABLE_CLONES.with(|c| c.set(0));
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn text_property_table_clones_for_test() -> usize {
    TABLE_CLONES.with(std::cell::Cell::get)
}

impl Clone for TextPropertyTable {
    fn clone(&self) -> Self {
        use std::sync::atomic::Ordering;
        self.refresh_plist_observations();
        #[cfg(any(test, feature = "test-support"))]
        TABLE_CLONES.with(|c| c.set(c.get() + 1));
        Self {
            intervals: self.intervals.clone(),
            interval_tree_present: self.interval_tree_present,
            property_names: self.property_names.clone(),
            plist_revisions: self.plist_revisions.share(!self.intervals.is_empty()),
            mutation_tick: self.mutation_tick,
            // A copy is a new table. Resetting the sentinel makes a wholesale
            // replacement inside an armed closure visible to the journal.
            journal_mark: JournalMark::Fresh,
            syntax_prop_tick: self.syntax_prop_tick,
            copied_syntax_tick: Cell::new(self.copied_syntax_tick.get()),
            exposed_mutation_tick: Cell::new(self.exposed_mutation_tick.get()),
            observed_exposed_mutation_epoch: Cell::new(self.observed_exposed_mutation_epoch.get()),
            syntax_prop_any: std::sync::atomic::AtomicU64::new(
                self.syntax_prop_any.load(Ordering::Relaxed),
            ),
            syntax_prop_ranges: std::sync::Mutex::new(
                self.syntax_prop_ranges
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or((0, Vec::new())),
            ),
            syntax_prop_range_hint: Cell::new(0),
        }
    }
}

/// `(start, end, plist pairs)` of one interval, as
/// [`TextPropertyTable::interval_plist_runs_for_test`] reports it.
#[cfg(any(test, feature = "test-support"))]
pub(crate) type IntervalPlistRun = (usize, usize, Vec<(Value, Value)>);

#[cfg(feature = "gc-memory-telemetry")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TextPropertyMemoryStorage {
    /// LispString owns the table in a unique Box. An inline buffer table's
    /// struct must instead be counted by its owner; callers choose correctly.
    pub(crate) table_struct_bytes: usize,
    pub(crate) node_logical_bytes: usize,
    pub(crate) node_capacity_bytes: usize,
    pub(crate) cached_range_logical_bytes: Option<usize>,
    pub(crate) cached_range_capacity_bytes: Option<usize>,
    /// Property-name summaries are Arc-shared. Usable hash capacity does not
    /// reveal bucket-allocation bytes, so these are reference counts only.
    pub(crate) shared_property_names: usize,
    pub(crate) shared_property_name_capacity_entries: usize,
    pub(crate) shared_property_name_owners: usize,
}

#[cfg(feature = "gc-memory-telemetry")]
impl TextPropertyMemoryStorage {
    pub(crate) fn known_boxed_owned_capacity_bytes(self) -> usize {
        self.table_struct_bytes
            .saturating_add(self.node_capacity_bytes)
            .saturating_add(self.cached_range_capacity_bytes.unwrap_or(0))
    }
}

#[cfg(feature = "gc-memory-telemetry")]
impl TextPropertyTable {
    pub(crate) fn memory_telemetry_storage(&self) -> TextPropertyMemoryStorage {
        use std::mem::size_of;
        let (
            shared_property_names,
            shared_property_name_capacity_entries,
            shared_property_name_owners,
        ) = match &*self.property_names.borrow() {
            ConservativePropertyNames::Empty => (0, 0, 0),
            ConservativePropertyNames::Assigned(names) => (
                names.identities.len(),
                names.identities.capacity(),
                Arc::strong_count(names),
            ),
        };
        let cached_ranges = self.syntax_prop_ranges.try_lock().ok().map(|guard| {
            (
                guard
                    .1
                    .len()
                    .saturating_mul(size_of::<(CharPos0, CharPos0)>()),
                guard
                    .1
                    .capacity()
                    .saturating_mul(size_of::<(CharPos0, CharPos0)>()),
            )
        });
        TextPropertyMemoryStorage {
            table_struct_bytes: size_of::<Self>(),
            node_logical_bytes: self
                .intervals
                .live_node_count()
                .saturating_mul(size_of::<IntervalNode>()),
            node_capacity_bytes: self
                .intervals
                .nodes
                .capacity()
                .saturating_mul(size_of::<IntervalNode>()),
            cached_range_logical_bytes: cached_ranges.map(|(logical, _)| logical),
            cached_range_capacity_bytes: cached_ranges.map(|(_, capacity)| capacity),
            shared_property_names,
            shared_property_name_capacity_entries,
            shared_property_name_owners,
        }
    }
}

/// Stopping rule for backward watched-property scans in [`TextPropertyTable`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviousBoundaryFloor {
    /// Unbounded scan down to buffer start (`0`, inclusive of a synthetic change
    /// against implicit `NIL` before `0`).
    StartOfBuffer,
    /// Bounded scan returning only state changes strictly after `floor`
    /// (symmetric for both `floor == 0` and `floor > 0`).
    Exclusive(CharPos0),
}

impl TextPropertyTable {
    pub fn new() -> Self {
        Self {
            intervals: IntervalTree::new(),
            interval_tree_present: false,
            property_names: RefCell::default(),
            plist_revisions: PlistRevisions::default(),
            mutation_tick: 0,
            journal_mark: JournalMark::Fresh,
            syntax_prop_tick: 0,
            copied_syntax_tick: Cell::new(0),
            exposed_mutation_tick: Cell::new(0),
            observed_exposed_mutation_epoch: Cell::new(None),
            syntax_prop_any: std::sync::atomic::AtomicU64::new(0),
            syntax_prop_ranges: std::sync::Mutex::new((0, Vec::new())),
            syntax_prop_range_hint: Cell::new(0),
        }
    }

    /// Record that an interval tree now exists (GNU `create_root_interval`).
    ///
    /// Call this after any creation/graft and *before* any mutation that can
    /// empty the interval set: GNU's tree is persistent, so a table that once
    /// held an interval must keep reporting one after its last property or
    /// interval is removed.
    #[inline]
    fn note_interval_tree_presence(&mut self) {
        if !self.intervals.is_empty() {
            self.interval_tree_present = true;
        }
    }

    /// GNU `buffer_intervals (buffer) != NULL`: an interval tree exists,
    /// even if it currently carries no properties.
    ///
    /// Holding an interval is itself proof of the tree: every path that
    /// creates intervals (put/set, grafted text-property runs, casify and
    /// transposition rebuilds) therefore reports presence without needing a
    /// bookkeeping call at each site.  The bit additionally keeps the answer
    /// true after pruning removes the last interval.
    pub fn interval_tree_present(&self) -> bool {
        self.interval_tree_present || !self.intervals.is_empty()
    }

    /// GNU `set_buffer_intervals (buffer, NULL)`: discard the tree. Callers
    /// are the whole-text-delete, reset, kill and set-auto-coding paths only.
    #[doc(hidden)]
    pub fn clear_interval_tree_presence(&mut self) {
        self.interval_tree_present = false;
    }

    /// Carry the previous storage's tree presence across a wholesale table
    /// replacement.  GNU's interval tree is a persistent object: edits and
    /// property rewrites never discard it, only the whole-text-delete/reset/
    /// kill/set-auto-coding sites do.  A replacement table built from runs
    /// alone therefore must not report "no tree" just because its runs are
    /// empty.
    #[doc(hidden)]
    pub fn inherit_interval_tree_presence(&mut self, previous: &Self) {
        self.interval_tree_present |= previous.interval_tree_present;
    }

    /// Current mutation tick — see the field doc.
    pub fn mutation_tick(&self) -> u64 {
        self.mutation_tick
    }

    /// Increment `mutation_tick` and notify `collection_reads` if any earlier
    /// capture read this table's interval plist spines unobserved.
    #[inline]
    fn bump_mutation_tick(&mut self) {
        self.mutation_tick = self.mutation_tick.wrapping_add(1);
        self.plist_revisions.note_spine_mutation();
    }

    /// Choose whether an interval plist spine walk on this table may use
    /// unobserved cons reads.
    #[inline]
    fn spine_read_mode(&self) -> SpineReadMode {
        self.spine_read_context().mode
    }

    /// Choose spine-read observation mode and whether per-node
    /// [`WatchedPropFlags`] are provably current for this table.
    #[inline]
    fn spine_read_context(&self) -> SpineReadContext {
        if !collection_reads::is_active() {
            let watched_flags_current = if !self.intervals.has_tracking() {
                true
            } else {
                self.plist_revisions.typed_writes_are_current()
                    && self.plist_revisions.exposures_are_current()
                    && !self.intervals.has_mutated_exposed_nodes()
            };
            return SpineReadContext {
                mode: SpineReadMode::Unobserved,
                watched_flags_current,
            };
        }
        self.spine_read_context_in_capture()
    }

    #[inline]
    fn spine_read_context_in_capture(&self) -> SpineReadContext {
        if !self.plist_revisions.typed_writes_are_current()
            || !self.plist_revisions.exposures_are_current()
        {
            return SpineReadContext {
                mode: SpineReadMode::Observed,
                watched_flags_current: false,
            };
        }
        let current_epoch = current_exposed_plist_mutation_epoch();
        if self.intervals.has_mutated_exposed_nodes_at(current_epoch) {
            return SpineReadContext {
                mode: SpineReadMode::Observed,
                watched_flags_current: false,
            };
        }
        self.plist_revisions.mark_spine_watched();
        collection_reads::record_text_prop_and_exposed_plist_dependency(current_epoch);
        SpineReadContext {
            mode: SpineReadMode::Unobserved,
            watched_flags_current: true,
        }
    }

    /// Armed by `with_string_text_props_mut` before the closure runs.
    pub(crate) fn arm_journal_mark(&mut self) {
        self.journal_mark = JournalMark::Armed;
    }

    /// Property contents changed. A no-op put or remove leaves the mark armed.
    pub(crate) fn mark_journal_dirty(&mut self) {
        self.journal_mark = JournalMark::Dirty;
    }

    /// The closure replaced the table or changed property contents.
    pub(crate) fn journal_mark_changed(&self) -> bool {
        self.journal_mark != JournalMark::Armed
    }

    /// Monotonic tick recording each external exposed-plist mutation epoch
    /// observed while this table holds exposed interval plists.
    #[inline]
    fn current_exposed_mutation_tick(&self) -> u64 {
        if self.intervals.has_mutated_exposed_nodes() {
            let current = current_exposed_plist_mutation_epoch();
            if self.observed_exposed_mutation_epoch.get() != Some(current) {
                self.observed_exposed_mutation_epoch.set(Some(current));
                self.exposed_mutation_tick
                    .set(self.exposed_mutation_tick.get().wrapping_add(1));
            }
        }
        self.exposed_mutation_tick.get()
    }

    /// Current syntax-relevant mutation tick — see the field doc.
    pub fn syntax_prop_tick(&self) -> u64 {
        if self.intervals.with_fresh_copy_nodes(|ids| !ids.is_empty()) {
            self.refresh_plist_observations();
        }
        self.native_syntax_prop_tick()
            .wrapping_add(self.copied_syntax_tick.get())
            .wrapping_add(self.current_exposed_mutation_tick())
    }

    /// Mutate an owned table and report the syntax change attributable to
    /// this write. A copied Lisp plist reconciled during the write can affect
    /// an earlier range, so its revision belongs only in the cache key.
    #[doc(hidden)]
    #[inline]
    pub fn mutate_with_syntax_delta<R>(
        table: &mut Rc<Self>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> (R, Option<NonZeroU64>) {
        let before = table.native_syntax_prop_tick();
        let result = f(Rc::make_mut(table));
        let delta = table.native_syntax_prop_tick().wrapping_sub(before);
        (result, NonZeroU64::new(delta))
    }

    fn native_syntax_prop_tick(&self) -> u64 {
        // A parser memo can predate publication even after the exposed
        // spine is detached. Its key must include the exposure revision.
        self.syntax_prop_tick
            .wrapping_add(self.plist_revisions.exposure_count())
    }

    pub fn fontified_span_revision(&self) -> u64 {
        self.mutation_tick
            .wrapping_add(self.plist_revisions.exposure_count())
            .wrapping_add(self.current_exposed_mutation_tick())
    }

    /// Whether a property NAME can influence syntax resolution.
    /// Whether `name` is `syntax-table` or `category`, the two properties
    /// the syntax scanner reads. Compared by symbol id, as GNU compares
    /// against `Qsyntax_table`/`Qcategory`: the scanner never reads an
    /// uninterned symbol of the same name, and comparing names resolved the
    /// symbol's string twice on every put.
    fn name_is_syntax_relevant(name: Value) -> bool {
        let ids = syntax_property_symbols();
        name.as_bare_symbol_id()
            .is_some_and(|id| id == ids.syntax_table || id == ids.category)
    }

    #[inline]
    fn refresh_plist_observations(&self) {
        let tracking = self.intervals.tracked_plists.borrow();
        let Some(tracked) = tracking.as_deref() else {
            return;
        };
        // A populated, current exposure index cannot be released. A warm
        // reader can validate its plist journal without reconciling the tree.
        if !tracked.exposed.is_empty()
            && tracked.pending_copies.is_empty()
            && self.plist_revisions.exposures_are_current()
        {
            return;
        }
        drop(tracking);
        self.reconcile_plist_observations();
    }

    #[cold]
    #[inline(never)]
    fn reconcile_plist_observations(&self) {
        #[cfg(test)]
        self.intervals
            .test_counts
            .observation_refreshes
            .set(self.intervals.test_counts.observation_refreshes.get() + 1);
        if !self.plist_revisions.exposures_are_current() {
            self.intervals.refresh_exposed_nodes();
            self.plist_revisions.remember_current_exposures();
        }
        let observed_copies = self.intervals.with_fresh_copy_nodes(|ids| {
            if ids.is_empty() {
                return None;
            }
            let mut names = self.property_names.borrow_mut();
            let mut copied_syntax = false;
            for &id in ids {
                let node = &self.intervals.nodes[id];
                names.observe_plist(node.plist);
                copied_syntax |= node.has_syntax_prop();
            }
            Some(copied_syntax)
        });
        if let Some(copied_syntax) = observed_copies {
            if copied_syntax {
                self.copied_syntax_tick
                    .set(self.copied_syntax_tick.get().wrapping_add(1));
            }
            // A detached plist may contain keys added since the native
            // syntax ranges were built.
            self.intervals.finish_fresh_copy_nodes();
            self.syntax_prop_any.store(0, Ordering::Relaxed);
            self.syntax_prop_ranges
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .0 = 0;
        }
        if self.plist_revisions.typed_writes_are_current()
            && self.plist_revisions.exposures_are_current()
        {
            self.intervals.release_unused_tracking();
        }
    }

    /// Query historical native names and the current keys in exposed spines.
    #[inline]
    pub fn property_name_presence(&self, name: Value) -> PropertyNamePresence {
        if self.intervals.is_empty() {
            return PropertyNamePresence::DefinitelyAbsent;
        }
        let indexed = self.property_names.borrow().presence(name);
        // Reconciliation can add names to the conservative index. A possible
        // hit already gives the final answer.
        if indexed == PropertyNamePresence::PossiblyPresent
            || self.indexed_property_names_cover_all_plists()
        {
            return indexed;
        }
        if self.property_names_absent_with_plist_observations(&[name]) {
            PropertyNamePresence::DefinitelyAbsent
        } else {
            PropertyNamePresence::PossiblyPresent
        }
    }

    /// Prove all requested names absent with the same exposed-plist observation.
    #[doc(hidden)]
    #[inline]
    pub fn property_names_are_absent(&self, names: &[Value]) -> bool {
        names.is_empty()
            || self.intervals.is_empty()
            || (self.indexed_property_names_are_absent(names)
                && (self.indexed_property_names_cover_all_plists()
                    || self.property_names_absent_with_plist_observations(names)))
    }

    #[inline]
    fn indexed_property_names_are_absent(&self, names: &[Value]) -> bool {
        let indexed = self.property_names.borrow();
        names
            .iter()
            .all(|&name| indexed.presence(name) == PropertyNamePresence::DefinitelyAbsent)
    }

    #[cold]
    fn property_names_absent_with_plist_observations(&self, names: &[Value]) -> bool {
        self.refresh_plist_observations();
        self.plist_revisions.typed_writes_are_current()
            && self.indexed_property_names_are_absent(names)
            && !self.intervals.exposed_may_contain_any(names)
    }

    /// Whether the indexed facts cover every spine the table still references.
    ///
    /// This is the point read's evidence gate: the family's write and exposure
    /// revisions must be current, and no exposed or unobserved spine may
    /// remain. Exposures are never trusted here; the point reads its interval
    /// directly instead (the journaled exposure summary is the scan/read-view
    /// evidence, not a point-read shortcut). The revision state is read once
    /// for both fields, and the unindexed check releases tracking in the same
    /// borrow.
    fn indexed_property_names_cover_all_plists(&self) -> bool {
        if !self.intervals.has_tracking() {
            return true;
        }
        let revisions_are_current = match self.plist_revisions.shared.get() {
            Some(shared) => {
                let state = shared.get();
                let observed = self.plist_revisions.observed.get();
                state.writes.matches(observed.writes) && state.exposures.matches(observed.exposures)
            }
            None => true,
        };
        if !revisions_are_current {
            return false;
        }
        let current_epoch = current_exposed_plist_mutation_epoch();
        let (absent, has_clean_exposures) = self
            .intervals
            .unindexed_plists_absent_and_release_at(current_epoch);
        if absent && has_clean_exposures && collection_reads::is_active() {
            // Tie the active capture's certificate to the exposed-plist
            // mutation epoch so any subsequent Lisp `setcar`/`setcdr` on an
            // exposed plist invalidates the certificate in O(1) without
            // observing every exposed spine cell.
            collection_reads::record_exposed_plist_epoch_dependency(current_epoch);
        }
        absent
    }

    /// Take the cheap absence path before seating a single interval.
    /// A point read can inspect the relevant plist when the index is uncertain.
    #[doc(hidden)]
    pub fn can_prove_name_absent_without_plist_read(&self, name: Value) -> bool {
        if self.intervals.is_empty() {
            return true;
        }
        let possibly_present =
            self.property_names.borrow().presence(name) == PropertyNamePresence::PossiblyPresent;
        !possibly_present && self.indexed_property_names_cover_all_plists()
    }

    /// Whether cached facts cover all spines the table still references.
    pub fn plist_facts_are_current(&self) -> bool {
        // Tracking covers publication, writable sibling aliases, and
        // pending copies. An old family revision can outlive those spines.
        if !self.intervals.has_tracking() {
            return true;
        }
        self.refresh_plist_observations();
        self.intervals.is_empty()
            || (self.plist_revisions.typed_writes_are_current()
                && self.plist_revisions.exposures_are_current()
                && !self.intervals.has_mutated_exposed_nodes())
    }

    /// Whether a cache may reuse facts about this character range.
    pub fn plist_facts_are_current_in_range(&self, range: CharRange) -> bool {
        range.is_empty()
            || self.intervals.is_empty()
            || !self.intervals.has_tracking()
            || (self.plist_range_revisions_are_current()
                && self.intervals.mutated_exposed_range_in(range).is_none())
    }

    /// Whether cached interval syntax can be reused in this range. Callers
    /// must independently account for aliases and other Lisp-based resolution.
    #[doc(hidden)]
    pub fn syntax_plist_facts_are_current_in_range(&self, range: CharRange) -> bool {
        self.syntax_plist_coverage(range).is_some()
    }

    /// Admit a category-independent scan. A private range does not authorize
    /// consulting the native index beyond that range.
    #[doc(hidden)]
    pub fn syntax_scan_plists<'a>(
        table: Ref<'a, Self>,
        range: CharRange,
    ) -> Option<SyntaxScanPlists<'a>> {
        match table.category_independent_syntax_plist_coverage(range)? {
            SyntaxPlistCoverage::Private => Some(SyntaxScanPlists::Private(SyntaxPrivatePlists {
                range,
                table: std::marker::PhantomData,
            })),
            SyntaxPlistCoverage::NeutralExposures => {
                Some(SyntaxScanPlists::NeutralExposures(SyntaxNeutralPlists {
                    table,
                    range,
                }))
            }
        }
    }

    fn category_independent_syntax_plist_coverage(
        &self,
        range: CharRange,
    ) -> Option<SyntaxPlistCoverage> {
        let [_, category] = syntax_relevant_names();
        if self.intervals.is_empty() {
            return Some(SyntaxPlistCoverage::Private);
        }
        if range.is_empty() {
            return (self.property_name_presence(category)
                == PropertyNamePresence::DefinitelyAbsent)
                .then_some(SyntaxPlistCoverage::Private);
        }
        if !self.plist_range_revisions_are_current()
            || self.property_names.borrow().presence(category)
                == PropertyNamePresence::PossiblyPresent
        {
            return None;
        }
        if !self.intervals.has_exposed_nodes()
            || (!collection_reads::is_active() && !self.intervals.has_mutated_exposed_nodes())
        {
            return Some(SyntaxPlistCoverage::Private);
        }
        let neutral = self
            .intervals
            .exposed_syntax_neutrality_without_category()?;
        self.classify_syntax_plist_range(range, neutral)
    }

    fn syntax_plist_coverage(&self, range: CharRange) -> Option<SyntaxPlistCoverage> {
        if range.is_empty() || self.intervals.is_empty() {
            return Some(SyntaxPlistCoverage::Private);
        }
        if !self.plist_range_revisions_are_current() {
            return None;
        }
        if !self.intervals.has_exposed_nodes()
            || (!collection_reads::is_active() && !self.intervals.has_mutated_exposed_nodes())
        {
            return Some(SyntaxPlistCoverage::Private);
        }
        let neutral = self.intervals.exposed_plists_are_syntax_neutral();
        self.classify_syntax_plist_range(range, neutral)
    }

    fn classify_syntax_plist_range(
        &self,
        range: CharRange,
        neutral: bool,
    ) -> Option<SyntaxPlistCoverage> {
        if neutral {
            return Some(SyntaxPlistCoverage::NeutralExposures);
        }
        self.intervals
            .mutated_exposed_range_in(range)
            .is_none()
            .then_some(SyntaxPlistCoverage::Private)
    }

    fn plist_range_revisions_are_current(&self) -> bool {
        self.refresh_plist_observations();
        self.plist_revisions.typed_writes_are_current()
            && self.plist_revisions.exposures_are_current()
    }

    /// True when `name` is not provably absent from every interval. Used by
    /// display scans to skip boundary walks when a watched key cannot occur.
    pub fn has_property_anywhere(&self, name: Value) -> bool {
        self.property_name_presence(name) != PropertyNamePresence::DefinitelyAbsent
    }

    /// Copy interval nodes and plist cons spines, while preserving plist
    /// values by reference.  GNU `copy_intervals` copies intervals and
    /// `copy_properties` copies `interval->plist` with `copy-sequence`.
    pub fn copy_interval_plist_spines(&self) -> Self {
        let mut runs = self.intervals.runs();
        for run in &mut runs {
            let copied = copy_plist_value(run.plist);
            run.replace_with_copied_plist(copied);
            run.refresh_cache();
        }
        Self::from_interval_runs_preserving_shape(runs)
    }

    // -- Query helpers -------------------------------------------------------

    /// Find the interval containing `pos`, returning its (start, node) pair.
    fn find_interval(&self, pos: CharPos0) -> Option<(CharPos0, &IntervalNode)> {
        self.intervals.find(pos)
    }

    /// Find the first stored interval that overlaps `[start, end)`.
    ///
    /// GNU interval users first locate the interval at START and then advance
    /// with `next_interval`; they don't scan from the beginning of the object.
    /// Keep that traversal shape centralized so callers follow GNU's
    /// interval-access path instead of depending on the tree representation.
    fn first_interval_overlapping(&self, range: CharRange) -> Option<(CharPos0, IntervalId)> {
        self.intervals.first_id_overlapping(range)
    }

    fn for_each_interval_overlapping(
        &self,
        range: CharRange,
        mut f: impl FnMut(usize, usize, IntervalId, &IntervalNode),
    ) {
        let Some((mut node_start, mut id)) = self.first_interval_overlapping(range) else {
            return;
        };
        loop {
            if node_start >= range.end() {
                break;
            }
            let node_end = self.intervals.interval_end(node_start, id);
            if node_end > range.start() {
                let node = &self.intervals.nodes[id];
                f(node_start.get(), node_end.get(), id, node);
            }
            let Some(next_id) = self.intervals.next_id(id) else {
                break;
            };
            node_start = node_end;
            id = next_id;
        }
    }

    fn any_interval_overlapping(
        &self,
        range: CharRange,
        mut predicate: impl FnMut(usize, &IntervalNode) -> bool,
    ) -> bool {
        let Some((mut node_start, mut id)) = self.first_interval_overlapping(range) else {
            return false;
        };
        loop {
            if node_start >= range.end() {
                return false;
            }
            let node_end = self.intervals.interval_end(node_start, id);
            let node = &self.intervals.nodes[id];
            if node_end > range.start() && predicate(node_start.get(), node) {
                return true;
            }
            let Some(next_id) = self.intervals.next_id(id) else {
                return false;
            };
            node_start = node_end;
            id = next_id;
        }
    }

    fn try_for_each_interval_overlapping<E>(
        &self,
        range: CharRange,
        mut f: impl FnMut(CharRange, &IntervalNode) -> Result<(), E>,
    ) -> Result<(), E> {
        let Some((mut node_start, mut id)) = self.first_interval_overlapping(range) else {
            return Ok(());
        };
        loop {
            if node_start >= range.end() {
                break;
            }
            let node_end = self.intervals.interval_end(node_start, id);
            if node_end > range.start() {
                let node = &self.intervals.nodes[id];
                f(CharRange::new(node_start, node_end), node)?;
            }
            let Some(next_id) = self.intervals.next_id(id) else {
                break;
            };
            node_start = node_end;
            id = next_id;
        }
        Ok(())
    }

    fn from_interval_runs(runs: Vec<IntervalRun>) -> Self {
        let interval_tree_present = !runs.is_empty();
        let property_names = ConservativePropertyNames::from_runs(&runs);
        Self {
            intervals: IntervalTree::from_runs(runs),
            interval_tree_present,
            property_names: RefCell::new(property_names),
            plist_revisions: PlistRevisions::default(),
            mutation_tick: 0,
            journal_mark: JournalMark::Fresh,
            syntax_prop_tick: 0,
            copied_syntax_tick: Cell::new(0),
            exposed_mutation_tick: Cell::new(0),
            observed_exposed_mutation_epoch: Cell::new(None),
            syntax_prop_any: std::sync::atomic::AtomicU64::new(0),
            syntax_prop_ranges: std::sync::Mutex::new((0, Vec::new())),
            syntax_prop_range_hint: Cell::new(0),
        }
    }

    fn from_interval_runs_preserving_shape(runs: Vec<IntervalRun>) -> Self {
        let property_names = ConservativePropertyNames::from_runs(&runs);
        Self::with_runs_and_names(runs, property_names)
    }

    /// A fresh table over `runs` (shape preserved) with an already-known
    /// conservative name summary.
    fn with_runs_and_names(
        runs: Vec<IntervalRun>,
        property_names: ConservativePropertyNames,
    ) -> Self {
        let interval_tree_present = !runs.is_empty();
        Self {
            intervals: IntervalTree::from_runs_preserving_shape(runs),
            interval_tree_present,
            property_names: RefCell::new(property_names),
            plist_revisions: PlistRevisions::default(),
            mutation_tick: 0,
            journal_mark: JournalMark::Fresh,
            syntax_prop_tick: 0,
            copied_syntax_tick: Cell::new(0),
            exposed_mutation_tick: Cell::new(0),
            observed_exposed_mutation_epoch: Cell::new(None),
            syntax_prop_any: std::sync::atomic::AtomicU64::new(0),
            syntax_prop_ranges: std::sync::Mutex::new((0, Vec::new())),
            syntax_prop_range_hint: Cell::new(0),
        }
    }

    /// Compose disjoint, shifted source tables into one balanced interval tree.
    ///
    /// GNU `concat_to_string` first owns the complete result and then applies
    /// each source interval through `add-text-properties`.  Replaying those
    /// writes against a growing tree is unnecessarily quadratic in NeoMacs:
    /// every property can split, search, and rebalance the interval tree.  This
    /// constructor performs the same ordered-plist transformation in memory,
    /// then builds the destination tree once from all known runs.
    #[doc(hidden)]
    pub fn from_shifted_sources(
        sources: Vec<ShiftedTextPropertySource>,
        application: PropertyPlistApplication,
    ) -> Self {
        fn applied_to_empty_destination(
            properties: Vec<(Value, Value)>,
            application: PropertyPlistApplication,
        ) -> Vec<(Value, Value)> {
            let mut destination = Vec::with_capacity(properties.len());
            let mut apply = |(name, value): (Value, Value)| {
                if let Some((_, existing)) = destination
                    .iter_mut()
                    .find(|(existing_name, _)| eq_value(existing_name, &name))
                {
                    *existing = value;
                } else {
                    destination.insert(0, (name, value));
                }
            };

            match application {
                PropertyPlistApplication::AddProperties => {
                    properties.into_iter().for_each(&mut apply);
                }
                PropertyPlistApplication::PreserveSuppliedOrder => {
                    properties.into_iter().rev().for_each(&mut apply);
                }
            }
            destination
        }

        let saved_roots = save_scratch_gc_roots();
        let mut runs = Vec::new();
        for source in sources {
            for run in source.table.intervals.runs() {
                if run.is_empty_plist() {
                    continue;
                }
                let properties = applied_to_empty_destination(plist_pairs(run.plist), application);
                let plist = plist_value_from_pairs(&properties);
                // Later plist construction may collect.  Keep every fresh
                // destination spine alive until the finished tree owns it.
                push_scratch_gc_root(plist);
                runs.push(IntervalRun::new_in_char_range(
                    CharRange::new(
                        run.start().add_len(source.char_offset),
                        run.end().add_len(source.char_offset),
                    ),
                    plist,
                ));
            }
        }
        let table = Self::from_interval_runs_preserving_shape(runs);
        restore_scratch_gc_roots(saved_roots);
        table
    }

    fn replace_runs_preserving_shape(
        &mut self,
        runs: Vec<IntervalRun>,
        property_names: ReplacementPropertyNames<'_>,
    ) {
        self.bump_mutation_tick();
        // The replacement can be empty (every grafted run nil), but the table
        // already owned GNU's tree.
        self.note_interval_tree_presence();
        match property_names {
            ReplacementPropertyNames::Include(names) => {
                self.property_names.get_mut().include(names)
            }
        }
        self.intervals.replace_runs_preserving_aliases(runs);
    }

    fn split_runs_at(runs: &mut Vec<IntervalRun>, pos: CharPos0) {
        if pos == CharPos0::ZERO {
            return;
        }
        let Some(index) = runs
            .iter()
            .position(|run| run.start() < pos && pos < run.end())
        else {
            return;
        };

        let right_plist = copy_plist_value(runs[index].plist);
        let mut right = runs[index].clone();
        right.set_start(pos);
        right.replace_with_copied_plist(right_plist);
        runs[index].set_end(pos);
        runs.insert(index + 1, right);
    }

    fn ensure_runs_cover(runs: &mut Vec<IntervalRun>, end: CharPos0) {
        let current_end = runs.last().map(IntervalRun::end).unwrap_or(CharPos0::ZERO);
        if current_end < end {
            runs.push(IntervalRun::default_in_char_range(CharRange::new(
                current_end,
                end,
            )));
        }
    }

    // -- Public API ----------------------------------------------------------

    pub fn put_property_in_char_range(
        &mut self,
        range: CharRange,
        name: Value,
        value: Value,
    ) -> bool {
        self.put_property_raw(range, name, value, NewPropertyPosition::Prepend)
    }

    /// Add NAME/VALUE with GNU `plist_put` order: an existing key keeps its
    /// position; a new key is appended at the end of each interval's plist.
    /// Mode-line element attribution uses this because GNU's final observable
    /// order appends `mode-line-elt-no` after the source plist.
    pub fn put_property_appending_new_in_char_range(
        &mut self,
        range: CharRange,
        name: Value,
        value: Value,
    ) -> bool {
        self.put_property_raw(range, name, value, NewPropertyPosition::Append)
    }

    fn put_property_raw(
        &mut self,
        range: CharRange,
        name: Value,
        value: Value,
        new_position: NewPropertyPosition,
    ) -> bool {
        self.bump_mutation_tick();
        if Self::name_is_syntax_relevant(name) {
            self.syntax_prop_tick += 1;
            self.syntax_ranges_note_put(range);
        }
        if range.is_empty() {
            return false;
        }
        self.property_names.get_mut().observe(name);
        let mut changed = false;

        let affected = self.intervals.intervals_overlapping_after_splits(range);
        for (_, id) in affected {
            let node = &mut self.intervals.nodes[id];
            let previous = node.plist;
            let updated = match new_position {
                NewPropertyPosition::Prepend => {
                    plist_value_put_replace(&mut node.plist, name, value, &self.plist_revisions)
                }
                NewPropertyPosition::Append => plist_value_put_replace_appending_new(
                    &mut node.plist,
                    name,
                    value,
                    &self.plist_revisions,
                ),
            };
            if updated {
                self.intervals.refresh_written_plist(id, previous);
                changed = true;
            }
        }
        self.intervals.prune_trailing_empty_intervals();
        self.intervals.compact_if_sparse();
        self.note_interval_tree_presence();
        if changed {
            self.mark_journal_dirty();
        }
        changed
    }

    pub fn put_property_for_object_char_len(
        &mut self,
        range: CharRange,
        object_len: CharLen,
        name: Value,
        value: Value,
    ) -> bool {
        self.put_property_for_object_len_raw(range, object_len, name, value)
    }

    #[doc(hidden)]
    pub fn apply_property_plist_for_object_char_len(
        &mut self,
        range: CharRange,
        object_len: CharLen,
        properties: &[(Value, Value)],
        application: PropertyPlistApplication,
    ) -> bool {
        if range.is_empty() || properties.is_empty() {
            return false;
        }
        if properties.len() == 1 {
            let (name, value) = properties[0];
            return self.put_property_for_object_len_raw(range, object_len, name, value);
        }
        // Single-pass walk when all property names are distinct (the common
        // `add-text-properties` / `propertize` case): descends and splits the
        // interval tree once instead of `properties.len()` times.
        let has_duplicate_key = properties.len() > 32
            || properties.iter().enumerate().any(|(i, &(name, _))| {
                properties[i + 1..]
                    .iter()
                    .any(|&(other, _)| eq_value(&name, &other))
            });
        if !has_duplicate_key {
            return self.apply_distinct_property_plist_for_object_len_raw(
                range,
                object_len,
                properties,
                application,
            );
        }
        let mut changed = false;
        let mut apply = |&(name, value): &(Value, Value)| {
            changed |= self.put_property_for_object_len_raw(range, object_len, name, value);
        };
        match application {
            PropertyPlistApplication::AddProperties => properties.iter().for_each(&mut apply),
            PropertyPlistApplication::PreserveSuppliedOrder => {
                properties.iter().rev().for_each(&mut apply);
            }
        }
        changed
    }

    fn apply_distinct_property_plist_for_object_len_raw(
        &mut self,
        range: CharRange,
        object_len: CharLen,
        properties: &[(Value, Value)],
        application: PropertyPlistApplication,
    ) -> bool {
        self.bump_mutation_tick();
        let mut any_syntax_relevant = false;
        for &(name, _) in properties {
            self.property_names.get_mut().observe(name);
            if Self::name_is_syntax_relevant(name) {
                any_syntax_relevant = true;
            }
        }
        if any_syntax_relevant {
            self.syntax_prop_tick += 1;
        }
        let (changed, written) =
            self.apply_distinct_property_plist_walk(range, object_len, properties, application);
        self.note_interval_tree_presence();
        if any_syntax_relevant {
            let noted = written.unwrap_or_else(|| CharRange::new(range.start(), range.start()));
            self.syntax_ranges_note_put(noted);
        }
        if changed {
            self.mark_journal_dirty();
        }
        changed
    }

    fn apply_distinct_property_plist_walk(
        &mut self,
        range: CharRange,
        object_len: CharLen,
        properties: &[(Value, Value)],
        application: PropertyPlistApplication,
    ) -> (bool, Option<CharRange>) {
        self.intervals
            .ensure_cover(CharPos0::ZERO.add_len(object_len).max(range.end()));

        let Some((seat_start, mut id)) = self.intervals.find_id(range.start()) else {
            return (false, None);
        };
        let has_all_properties = |plist: Value| {
            properties.iter().all(|&(name, value)| {
                plist_value_get(plist, name).is_some_and(|existing| eq_value(&existing, &value))
            })
        };
        let apply_all_to_node = |table: &mut Self, node_id: IntervalId| -> bool {
            let previous = table.intervals.nodes[node_id].plist;
            let mut node_changed = false;
            match application {
                PropertyPlistApplication::AddProperties => {
                    for &(name, value) in properties {
                        node_changed |= plist_value_put_replace(
                            &mut table.intervals.nodes[node_id].plist,
                            name,
                            value,
                            &table.plist_revisions,
                        );
                    }
                }
                PropertyPlistApplication::PreserveSuppliedOrder => {
                    for &(name, value) in properties.iter().rev() {
                        node_changed |= plist_value_put_replace(
                            &mut table.intervals.nodes[node_id].plist,
                            name,
                            value,
                            &table.plist_revisions,
                        );
                    }
                }
            }
            if node_changed {
                table.intervals.refresh_written_plist(node_id, previous);
            }
            node_changed
        };

        let mut node_start = seat_start;
        let mut node_end = self.intervals.interval_end(node_start, id);
        if has_all_properties(self.intervals.nodes[id].plist) {
            loop {
                if node_end >= range.end() {
                    return (false, None);
                }
                let Some(next) = self.intervals.next_id(id) else {
                    return (false, None);
                };
                id = next;
                node_start = node_end;
                node_end = self.intervals.interval_end(node_start, id);
                if !has_all_properties(self.intervals.nodes[id].plist) {
                    break;
                }
            }
        } else if seat_start < range.start() {
            let original = self.intervals.nodes[id].plist;
            let right = self
                .intervals
                .node_shaped_like(id, copy_plist_value(original));
            let right_id =
                self.intervals
                    .split_node_right_raw(id, node_start, range.start(), right);
            self.intervals.balance_after_split(id);
            id = right_id;
            node_start = range.start();
        }

        let written_start = node_start;
        let mut changed = false;
        loop {
            if node_end >= range.end() {
                if has_all_properties(self.intervals.nodes[id].plist) {
                    let written = (written_start < node_start)
                        .then(|| CharRange::new(written_start, node_start));
                    return (changed, written);
                }
                if node_end > range.end() {
                    let original = self.intervals.nodes[id].plist;
                    let right = self.intervals.node_shaped_like(id, original);
                    self.intervals
                        .split_node_right_raw(id, node_start, range.end(), right);
                    let copied = copy_plist_value(original);
                    self.intervals.set_node_plist_from_copy(id, copied);
                    self.intervals.balance_after_split(id);
                }
                changed |= apply_all_to_node(self, id);
                return (changed, Some(CharRange::new(written_start, range.end())));
            }
            changed |= apply_all_to_node(self, id);
            let Some(next) = self.intervals.next_id(id) else {
                return (changed, Some(CharRange::new(written_start, node_end)));
            };
            id = next;
            node_start = node_end;
            node_end = self.intervals.interval_end(node_start, id);
        }
    }

    fn put_property_for_object_len_raw(
        &mut self,
        range: CharRange,
        object_len: CharLen,
        name: Value,
        value: Value,
    ) -> bool {
        self.bump_mutation_tick();
        let syntax_relevant = Self::name_is_syntax_relevant(name);
        if syntax_relevant {
            self.syntax_prop_tick += 1;
        }
        let (changed, written) = self.put_property_walk(range, object_len, name, value);
        self.note_interval_tree_presence();
        if syntax_relevant {
            // Keep the cached bit-set ranges truthful, exactly as
            // `put_property_raw` does. Its absence here was not a
            // string-only concession: `text_props_put_property_in_emacs_byte_range`
            // -- the BUFFER put -- routes through this function, so every
            // `put-text-property` of `syntax-table`/`category` on a buffer
            // bumped the tick and left the list stale, and the next
            // `syntax_prop_free_run_end` query rebuilt it by walking the whole
            // interval tree. `org-editing-heavy` did that ~192 times per
            // operation.
            //
            // The list's entries mirror interval boundaries, so it is told
            // the span the walk actually WROTE, not the span it was asked
            // for: an interval that already carried the property is left
            // whole (GNU's rule, below), and noting the requested range
            // would cut its entry at a position that is no boundary.
            let noted = written.unwrap_or_else(|| CharRange::new(range.start(), range.start()));
            self.syntax_ranges_note_put(noted);
        }
        if changed {
            self.mark_journal_dirty();
        }
        changed
    }

    /// The buffer put's tree walk. Returns whether any plist changed and the
    /// span of intervals that received the property (`None` when every
    /// interval in `range` already had it): its ends are interval boundaries.
    fn put_property_walk(
        &mut self,
        range: CharRange,
        object_len: CharLen,
        name: Value,
        value: Value,
    ) -> (bool, Option<CharRange>) {
        if range.is_empty() {
            return (false, None);
        }
        self.property_names.get_mut().observe(name);

        self.intervals
            .ensure_cover(CharPos0::ZERO.add_len(object_len).max(range.end()));

        // GNU `add_text_properties_1`: ONE descent seats the walk at the
        // interval holding START, and the walk itself decides where a
        // boundary is missing. The old shape -- `split_at (start)`,
        // `split_at (end)`, then `first_id_overlapping` -- descended the tree
        // up to five times per put (each `split_at` descends once, and again
        // after a real split to re-seat) for a result the walk already had in
        // hand; on org font-lock, at ~10K intervals, those descents were
        // most of a put.
        //
        // Two GNU rules ride along. An interval that already carries the
        // property is never split, so a put whose ends fall inside such
        // intervals adds no boundaries (GNU's leading "we can skip it" loop
        // and its `interval_has_all_properties` test on the last interval).
        // And when a split is made, the part that receives the property takes
        // the fresh plist copy (`copy_properties`) while the untouched
        // remainder keeps the original object -- so a plist cons Lisp already
        // holds from `text-properties-at` stays with the text whose
        // properties did not change. `put_property_raw` is the string path
        // and keeps its own shape.
        //
        // Balancing is GNU's too: at the split node, climbing only while a
        // rotation happened (`balance_after_split`); `split_at`'s climb to
        // the root cost more than the split itself here.
        let Some((seat_start, mut id)) = self.intervals.find_id(range.start()) else {
            return (false, None);
        };
        let has_property = |plist: Value| {
            plist_value_get(plist, name).is_some_and(|existing| eq_value(&existing, &value))
        };
        let mut node_start = seat_start;
        let mut node_end = self.intervals.interval_end(node_start, id);
        if has_property(self.intervals.nodes[id].plist) {
            // Skip the leading intervals that already have it; the first one
            // that does not begins on a boundary, so no split is needed.
            loop {
                if node_end >= range.end() {
                    return (false, None);
                }
                let Some(next) = self.intervals.next_id(id) else {
                    return (false, None);
                };
                id = next;
                node_start = node_end;
                node_end = self.intervals.interval_end(node_start, id);
                if !has_property(self.intervals.nodes[id].plist) {
                    break;
                }
            }
        } else if seat_start < range.start() {
            // `split_interval_right` + `copy_properties (unchanged, i)`: the
            // remainder [start, node_end) is written below, so it takes the
            // copy; [seat_start, start) keeps the plist object.
            let original = self.intervals.nodes[id].plist;
            let right = self
                .intervals
                .node_shaped_like(id, copy_plist_value(original));
            let right_id =
                self.intervals
                    .split_node_right_raw(id, node_start, range.start(), right);
            self.intervals.balance_after_split(id);
            id = right_id;
            node_start = range.start();
        }

        let written_start = node_start;
        let mut changed = false;
        loop {
            if node_end >= range.end() {
                if has_property(self.intervals.nodes[id].plist) {
                    // Not written: the span ends at this interval's start.
                    let written = (written_start < node_start)
                        .then(|| CharRange::new(written_start, node_start));
                    return (changed, written);
                }
                if node_end > range.end() {
                    // `split_interval_left` + `copy_properties`: [node_start,
                    // end) is written and takes the copy; [end, node_end)
                    // keeps the plist object.
                    let original = self.intervals.nodes[id].plist;
                    let right = self.intervals.node_shaped_like(id, original);
                    self.intervals
                        .split_node_right_raw(id, node_start, range.end(), right);
                    let copied = copy_plist_value(original);
                    self.intervals.set_node_plist_from_copy(id, copied);
                    self.intervals.balance_after_split(id);
                }
                let previous = self.intervals.nodes[id].plist;
                if plist_value_put_replace(
                    &mut self.intervals.nodes[id].plist,
                    name,
                    value,
                    &self.plist_revisions,
                ) {
                    self.intervals.refresh_written_plist(id, previous);
                    changed = true;
                }
                return (changed, Some(CharRange::new(written_start, range.end())));
            }
            let previous = self.intervals.nodes[id].plist;
            if plist_value_put_replace(
                &mut self.intervals.nodes[id].plist,
                name,
                value,
                &self.plist_revisions,
            ) {
                self.intervals.refresh_written_plist(id, previous);
                changed = true;
            }
            let Some(next) = self.intervals.next_id(id) else {
                return (changed, Some(CharRange::new(written_start, node_end)));
            };
            id = next;
            node_start = node_end;
            node_end = self.intervals.interval_end(node_start, id);
        }
    }

    pub(crate) fn from_plist_runs(runs: Vec<TextPropertyPlistRun>) -> Self {
        Self::from_interval_runs_preserving_shape(
            runs.into_iter()
                .filter_map(TextPropertyPlistRun::into_interval_run)
                .collect(),
        )
    }

    pub fn get_property_at_char_pos(&self, pos: CharPos0, name: Value) -> Option<Value> {
        self.get_property_raw(pos, name)
    }

    /// Direct interval property lookup for callers that already proved `name`
    /// may exist in this immutable table view, skipping the redundant
    /// `can_prove_name_absent_without_plist_read` hash-table probe.
    #[inline]
    pub fn get_property_at_char_pos_known_possible(
        &self,
        pos: CharPos0,
        name: Value,
    ) -> Option<Value> {
        let (_, node) = self.find_interval(pos)?;
        let ctx = self.spine_read_context();
        let key_flag = WatchedPropFlags::for_key(name);
        plist_value_get_node(node, name, key_flag, ctx)
    }

    /// The plist of the interval covering `pos`, or `None` when no interval
    /// does -- GNU `interval_of` (src/textprop.c), whose NULL result means the
    /// character has no properties at all.
    ///
    /// Distinct from [`Self::interval_plist_run_at_char_pos`]: a caller that
    /// only needs the character's properties must not pay for the run bounds,
    /// which cost an interval-end computation and, in a gap, a walk to the next
    /// property change. That walk ran per character on the byte-addressed
    /// scanners (regexp matching, forward-comment) until this existed.
    pub fn interval_plist_at_char_pos(&self, pos: CharPos0) -> Option<BorrowedIntervalPlist<'_>> {
        self.find_interval(pos).map(|(start, node)| {
            BorrowedIntervalPlist::new(self, start, node.plist, Some(node.watched_props))
        })
    }

    fn get_property_raw(&self, pos: CharPos0, name: Value) -> Option<Value> {
        // Most motion and column scanner probes can prove a name absent
        // without descending into the tree.
        if self.can_prove_name_absent_without_plist_read(name) {
            return None;
        }
        let (_, node) = self.find_interval(pos)?;
        let ctx = self.spine_read_context();
        let key_flag = WatchedPropFlags::for_key(name);
        plist_value_get_node(node, name, key_flag, ctx)
    }

    #[doc(hidden)]
    #[inline]
    pub fn point_property_read(&self, pos: CharPos0) -> PointPropertyRead<'_> {
        PointPropertyRead {
            table: self,
            pos,
            node: OnceCell::new(),
        }
    }

    /// Returns property `name` at `pos` together with the `[start, end)` char
    /// run over which it stays constant (the interval containing `pos`, or the
    /// gap up to the next property boundary when no interval covers it).
    ///
    /// Mirrors GNU `syntax.c` `update_syntax_table`, which loads
    /// `gl_state.b_property` / `gl_state.e_property` from the interval at the
    /// position so a scan range-checks per char and only refetches when it
    /// leaves the run.  `total` bounds the gap run at the buffer end.
    pub fn get_property_run_at_char_pos(
        &self,
        pos: CharPos0,
        name: Value,
        total: usize,
    ) -> (Option<Value>, CharPos0, CharPos0) {
        match self.intervals.find_id(pos) {
            Some((start, id)) => {
                let node = &self.intervals.nodes[id];
                let end = self.intervals.interval_end(start, id);
                let ctx = self.spine_read_context();
                let key_flag = WatchedPropFlags::for_key(name);
                (plist_value_get_node(node, name, key_flag, ctx), start, end)
            }
            None => {
                let end = self
                    .next_property_change_raw(pos, None)
                    .unwrap_or_else(|| CharPos0::new(total));
                (None, pos, end)
            }
        }
    }

    /// Returns the plist of the interval covering `pos` together with its
    /// `[start, end)` char run, or `None` for the plist when no interval covers
    /// `pos` (the run then spans up to the next property boundary).
    ///
    /// This is the shape GNU's `update_syntax_table` (src/syntax.c) works in:
    /// it takes `interval_of (charpos)`, keeps `i->position` /
    /// `INTERVAL_LAST_POS (i)` as the run, and resolves the property from
    /// `i->plist` with `textget` -- and returns early with NO property when
    /// there is no interval, which is why the missing case is distinguished
    /// from an interval whose plist lacks the property.
    pub fn interval_plist_run_at_char_pos(
        &self,
        pos: CharPos0,
        total: usize,
    ) -> (Option<BorrowedIntervalPlist<'_>>, CharPos0, CharPos0) {
        match self.intervals.find_id(pos) {
            Some((start, id)) => {
                let node = &self.intervals.nodes[id];
                let end = self.intervals.interval_end(start, id);
                (
                    Some(BorrowedIntervalPlist::new(
                        self,
                        start,
                        node.plist,
                        Some(node.watched_props),
                    )),
                    start,
                    end,
                )
            }
            None => {
                let end = self
                    .next_property_change_raw(pos, None)
                    .unwrap_or_else(|| CharPos0::new(total));
                (None, pos, end)
            }
        }
    }

    /// The next char position in `(pos, cap)` where any property in `keys`
    /// changes VALUE from its value at `pos`, or `cap` if none change first.
    ///
    /// Mirrors GNU `compute_stop_pos` (src/xdisp.c): record the watched keys'
    /// values at `pos`, then step interval boundaries comparing ONLY those keys,
    /// so a run that is constant in `keys` but split by other properties (e.g.
    /// dense `face` intervals from font-lock) is coalesced in one walk instead of
    /// stopping at every boundary. Gaps (no interval) read as all-nil, matching
    /// `next_property_change_raw`. This lets a per-char display scanner learn the
    /// span over which invisible/display/composition cannot change and skip the
    /// expensive per-char property probes across it.
    pub fn next_watched_property_change(
        &self,
        pos: CharPos0,
        cap: CharPos0,
        keys: &[Value],
    ) -> CharPos0 {
        if cap <= pos {
            return cap;
        }
        if watched_prop_demand_mode() == WatchedPropDemandMode::On {
            return self.next_watched_property_change_demand(pos, cap, keys);
        }
        // Same locate-once-then-step-siblings walk as
        // `next_single_property_change_after_char_pos`, comparing the watched keys
        // directly off each node's plist spine and bounded by `cap`.
        let mut cursor = self.intervals.cursor_at(pos);
        let Some((_, mut boundary, first_node)) = cursor.next() else {
            return cap;
        };
        let ctx = self.spine_read_context();
        if let &[key] = keys {
            let key_flag = WatchedPropFlags::for_key(key);
            let current =
                plist_value_get_node(first_node, key, key_flag, ctx).unwrap_or(Value::NIL);
            loop {
                if boundary >= cap {
                    return cap;
                }
                match cursor.next() {
                    Some((_, end, node)) => {
                        let candidate =
                            plist_value_get_node(node, key, key_flag, ctx).unwrap_or(Value::NIL);
                        if !eq_value(&current, &candidate) {
                            return boundary;
                        }
                        boundary = end;
                    }
                    None => {
                        if !eq_value(&current, &Value::NIL) {
                            return boundary;
                        }
                        return cap;
                    }
                }
            }
        }
        let current = WatchedKeyValues::from_node(first_node, keys, ctx);
        loop {
            if boundary >= cap {
                return cap;
            }
            match cursor.next() {
                Some((_, end, node)) => {
                    if !current.matches_node(keys, node, ctx) {
                        return boundary;
                    }
                    boundary = end;
                }
                None => {
                    // Trailing implicit-nil region at the tree end.
                    if !current.all_nil() {
                        return boundary;
                    }
                    return cap;
                }
            }
        }
    }

    /// Presence-aware variant of [`Self::next_watched_property_change`].
    ///
    /// A key moving between absent and explicitly nil is reported as a change
    /// even though both read as nil. Layout effective-property scans need this
    /// to notice when an explicit nil starts (or stops) shadowing a lower
    /// priority alias, category, or `default-text-properties`.
    pub fn next_watched_property_state_change(
        &self,
        pos: CharPos0,
        cap: CharPos0,
        keys: &[Value],
    ) -> CharPos0 {
        if cap <= pos || self.property_names_are_absent(keys) {
            return cap;
        }
        let mut cursor = self.intervals.cursor_at(pos);
        let Some((_, mut boundary, first_node)) = cursor.next() else {
            return cap;
        };
        let ctx = self.spine_read_context();
        let current = WatchedKeyStates::from_node(first_node, keys, ctx);
        loop {
            if boundary >= cap {
                return cap;
            }
            match cursor.next() {
                Some((_, end, node)) => {
                    if !current.matches_node(keys, node, ctx) {
                        return boundary;
                    }
                    boundary = end;
                }
                None => {
                    // Trailing implicit-nil region at the tree end.
                    if !current.is_all_absent() {
                        return boundary;
                    }
                    return cap;
                }
            }
        }
    }

    /// Keep the watched-key comparisons of GNU `compute_stop_pos`, but use
    /// the carried end to reject an unused lookahead before `next_id`. Only
    /// this bounded query selects the loop; generic cursors keep their policy.
    ///
    /// Each query borrows an immutable tree and keeps its seat and boundary in
    /// local variables. No Lisp state is cached or published; independent
    /// queries can read a shared tree concurrently under its existing contract.
    #[inline]
    fn next_watched_property_change_demand(
        &self,
        pos: CharPos0,
        cap: CharPos0,
        keys: &[Value],
    ) -> CharPos0 {
        let Some((start, mut id)) = self.intervals.find_id(pos) else {
            return cap;
        };
        let ctx = self.spine_read_context();
        let first_node = &self.intervals.nodes[id];
        let mut boundary = self.intervals.interval_end(start, id);
        if let &[key] = keys {
            let key_flag = WatchedPropFlags::for_key(key);
            let current =
                plist_value_get_node(first_node, key, key_flag, ctx).unwrap_or(Value::NIL);
            loop {
                if boundary >= cap {
                    return cap;
                }
                match self.intervals.next_id(id) {
                    Some(next_id) => {
                        let node = &self.intervals.nodes[next_id];
                        let candidate =
                            plist_value_get_node(node, key, key_flag, ctx).unwrap_or(Value::NIL);
                        if !eq_value(&current, &candidate) {
                            return boundary;
                        }
                        boundary = self.intervals.interval_end(boundary, next_id);
                        id = next_id;
                    }
                    None => {
                        if !eq_value(&current, &Value::NIL) {
                            return boundary;
                        }
                        return cap;
                    }
                }
            }
        }
        let current = WatchedKeyValues::from_node(first_node, keys, ctx);
        loop {
            if boundary >= cap {
                return cap;
            }
            match self.intervals.next_id(id) {
                Some(next_id) => {
                    let node = &self.intervals.nodes[next_id];
                    if !current.matches_node(keys, node, ctx) {
                        return boundary;
                    }
                    boundary = self.intervals.interval_end(boundary, next_id);
                    id = next_id;
                }
                None => {
                    // The region beyond tree coverage reads as implicit nil.
                    if !current.all_nil() {
                        return boundary;
                    }
                    return cap;
                }
            }
        }
    }

    /// The end of the run from `pos` (capped at `cap`) over which the
    /// `syntax-table`/`category` keys are provably constant: from a bit-free
    /// interval, up to the first interval that carries either key; from a
    /// bit-set interval, over the following intervals whose two key values
    /// are `eq` to its own (face-only splits inside one `syntax-table` put).
    ///
    /// The cached range list only ever COVERS the bit-set intervals — removals,
    /// inserts and `category` puts leave entries wider than, and not constant
    /// over, what they cover — so it answers "prop-free until the next entry"
    /// and nothing else; a position inside an entry takes the interval walk.
    pub fn syntax_prop_free_run_end(&self, pos: CharPos0, cap: CharPos0) -> CharPos0 {
        self.syntax_prop_run_end(pos, cap).position()
    }

    /// Compute the end and report whether this read proved the run private.
    #[doc(hidden)]
    pub fn syntax_prop_run_end(&self, pos: CharPos0, cap: CharPos0) -> SyntaxPropertyRunEnd {
        if cap <= pos {
            return SyntaxPropertyRunEnd::Private(cap);
        }
        if !self.intervals.has_tracking() {
            let end = self.native_syntax_prop_run_end(pos, cap);
            // Exhausted exposure keys disable run memoization.
            return if self.plist_revisions.exposure_count() == u64::MAX {
                SyntaxPropertyRunEnd::Untracked(end)
            } else {
                SyntaxPropertyRunEnd::Private(end)
            };
        }
        self.refresh_plist_observations();
        if !self.plist_revisions.typed_writes_are_current() {
            let end = self.next_watched_property_state_change(pos, cap, &syntax_relevant_names());
            return SyntaxPropertyRunEnd::Untracked(end);
        }
        let cap = match self
            .intervals
            .mutated_exposed_range_in(CharRange::new(pos, cap))
        {
            Some(exposed) if exposed.start() <= pos => {
                // Resolve the live interval, then refill at its edge.
                return SyntaxPropertyRunEnd::Untracked(cap.min(exposed.end()));
            }
            Some(exposed) => cap.min(exposed.start()),
            None => cap,
        };
        let end = self.native_syntax_prop_run_end(pos, cap);
        if self.plist_revisions.exposures_are_current() {
            SyntaxPropertyRunEnd::Private(end)
        } else {
            SyntaxPropertyRunEnd::Untracked(end)
        }
    }

    /// End of a syntax run inside an admitted scan.
    ///
    /// A `Private` admission has already proved, once for the whole scan, the
    /// two family revisions current and the range free of exposed spines, so
    /// none of the per-run revision/exposure checks in
    /// [`Self::syntax_prop_run_end`] carry information here. The run is still
    /// clamped to the admitted range: a token never authorizes a native read
    /// beyond what it proved. A `NeutralExposures` admission keeps its summary
    /// admission and therefore keeps the ordinary per-run path.
    #[doc(hidden)]
    pub fn syntax_prop_run_end_admitted(
        &self,
        pos: CharPos0,
        cap: CharPos0,
        plists: &SyntaxScanPlists<'_>,
    ) -> SyntaxPropertyRunEnd {
        let cap = cap.min(plists.range().end());
        match plists {
            SyntaxScanPlists::Private(_) => {
                if cap <= pos {
                    return SyntaxPropertyRunEnd::Private(cap);
                }
                SyntaxPropertyRunEnd::Private(self.native_syntax_prop_run_end(pos, cap))
            }
            SyntaxScanPlists::NeutralExposures(_) => self.syntax_prop_run_end(pos, cap),
        }
    }

    fn native_syntax_prop_run_end(&self, pos: CharPos0, cap: CharPos0) -> CharPos0 {
        self.indexed_free_syntax_run(pos, cap, None, |_, end| end)
            .unwrap_or_else(|| self.interval_syntax_prop_run_end(pos, cap))
    }

    /// Project a gap in the index. The index can overcover property intervals,
    /// so a covered position still needs the interval walk.
    fn indexed_free_syntax_run<R>(
        &self,
        pos: CharPos0,
        cap: CharPos0,
        hint: Option<&Cell<usize>>,
        project: impl FnOnce(CharPos0, CharPos0) -> R,
    ) -> Option<R> {
        // Whole-table fast path: no interval anywhere carries a
        // syntax-relevant key (the overwhelmingly common buffer), so every
        // run extends to the cap without walking anything.
        if !self.has_any_indexed_syntax_prop_interval() {
            return Some(project(CharPos0::ZERO, cap));
        }
        // Sparse fast path: binary-search the lazily built list of bit-set
        // intervals instead of stepping every face interval up to the cap.
        let mut guard = self.syntax_prop_ranges.try_lock().ok()?;
        if guard.0 != self.syntax_prop_tick + 1 {
            let mut ranges = Vec::new();
            for (start, end, node) in self.intervals.cursor_at(CharPos0::ZERO) {
                if node.has_syntax_prop() {
                    ranges.push((start, end));
                }
            }
            *guard = (self.syntax_prop_tick + 1, ranges);
        }
        let ranges = &guard.1;
        let idx = hint
            .and_then(|hint| Self::nearby_syntax_range_index(ranges, pos, hint.get()))
            .unwrap_or_else(|| {
                #[cfg(test)]
                self.intervals
                    .test_counts
                    .syntax_range_searches
                    .set(self.intervals.test_counts.syntax_range_searches.get() + 1);
                ranges.partition_point(|&(_, end)| end <= pos)
            });
        if let Some(hint) = hint {
            hint.set(idx);
        }
        let end = match ranges.get(idx) {
            Some(&(start, _)) if start > pos => start.min(cap),
            Some(_) => return None,
            None => cap,
        };
        let start = idx.checked_sub(1).map_or(CharPos0::ZERO, |i| ranges[i].1);
        Some(project(start, end))
    }

    /// Find the first range ending after `pos` if it is at most one entry away
    /// from the hint. The two surrounding ends prove the partition regardless
    /// of any shifts or changes to the ranges since the previous lookup.
    fn nearby_syntax_range_index(
        ranges: &[(CharPos0, CharPos0)],
        pos: CharPos0,
        hint: usize,
    ) -> Option<usize> {
        let hint = hint.min(ranges.len());
        if let Some(previous) = hint.checked_sub(1)
            && pos < ranges[previous].1
        {
            return (previous == 0 || ranges[previous - 1].1 <= pos).then_some(previous);
        }
        if hint == ranges.len() || pos < ranges[hint].1 {
            return Some(hint);
        }
        let next = hint + 1;
        (next == ranges.len() || pos < ranges[next].1).then_some(next)
    }

    fn interval_syntax_prop_run_end(&self, pos: CharPos0, cap: CharPos0) -> CharPos0 {
        self.with_interval_syntax_prop_run(pos, cap, |_, _, end| end)
    }

    /// Use the cursor's first interval for the point plist and its successors
    /// for the coalesced end. A caller interested only in the boundary can
    /// discard the point value without another lookup.
    fn with_interval_syntax_prop_run<'a, R>(
        &'a self,
        pos: CharPos0,
        cap: CharPos0,
        project: impl FnOnce(Option<BorrowedIntervalPlist<'a>>, CharPos0, CharPos0) -> R,
    ) -> R {
        let mut cursor = self.intervals.cursor_at(pos);
        let Some((start, mut boundary, first)) = cursor.next() else {
            return project(None, pos, cap);
        };
        let end = if first.has_syntax_prop() {
            let keys = syntax_relevant_names();
            let ctx = self.spine_read_context();
            let current = WatchedKeyStates::from_node(first, &keys, ctx);
            loop {
                if boundary >= cap {
                    break cap;
                }
                match cursor.next() {
                    Some((_, end, node))
                        if node.has_syntax_prop() && current.matches_node(&keys, node, ctx) =>
                    {
                        boundary = end;
                    }
                    _ => break boundary,
                }
            }
        } else {
            loop {
                if boundary >= cap {
                    break cap;
                }
                match cursor.next() {
                    Some((_, end, node)) => {
                        if node.has_syntax_prop() {
                            break boundary;
                        }
                        boundary = end;
                    }
                    None => break cap,
                }
            }
        };
        project(
            Some(BorrowedIntervalPlist::new(
                self,
                start,
                first.plist,
                Some(first.watched_props),
            )),
            start,
            end,
        )
    }

    /// Start of the run containing `pos` over which `syntax-table` and
    /// `category` are constant in presence AND value.
    ///
    /// Runs are located through the cached syntax-range list, so alternating
    /// category spans near the end of a long history need only their own
    /// ranges inspected; a prop-free gap starts at the previous covered
    /// range's end. This mirrors `syntax_prop_free_run_end` in the backward
    /// direction and is used by effective-property extents that must walk
    /// out from the queried position, not from the buffer start.
    pub fn previous_syntax_prop_state_run_start_at_char_pos(&self, pos: CharPos0) -> CharPos0 {
        if pos == CharPos0::ZERO {
            return CharPos0::ZERO;
        }
        self.refresh_plist_observations();
        if !self.plist_revisions.typed_writes_are_current() {
            return self
                .previous_watched_property_state_change_before_char_pos(
                    pos,
                    &syntax_relevant_names(),
                )
                .unwrap_or(CharPos0::ZERO);
        }
        let floor = match self.intervals.mutated_exposed_range_at_or_before(pos) {
            Some(exposed) if pos < exposed.end() => return exposed.start(),
            Some(exposed) => exposed.end(),
            None => CharPos0::ZERO,
        };
        self.previous_indexed_syntax_prop_state_start(pos)
            .max(floor)
    }

    fn previous_indexed_syntax_prop_state_start(&self, pos: CharPos0) -> CharPos0 {
        if pos == CharPos0::ZERO || !self.has_any_indexed_syntax_prop_interval() {
            return CharPos0::ZERO;
        }
        let keys = syntax_relevant_names();
        let Some((start, id)) = self.intervals.find_id(pos) else {
            // A pruned tail is implicitly prop-free, not an empty table.
            // If the last real interval carries syntax/category, its end is
            // the gap start. Otherwise extend that interval's prop-free run
            // backward; this second lookup is inside the tree.
            let Some((last_start, last_id)) = self.intervals.last_interval() else {
                return CharPos0::ZERO;
            };
            return if self.intervals.nodes[last_id].has_syntax_prop() {
                CharPos0::ZERO.add_len(self.intervals.len())
            } else {
                self.previous_indexed_syntax_prop_state_start(last_start)
            };
        };
        let first_node = &self.intervals.nodes[id];
        if first_node.has_syntax_prop() {
            // Inside a prop-carrying run: step contiguous real intervals and
            // stop at the first gap or state change. Ranges are NOT trusted as
            // constant runs: an incremental put may merge several intervals,
            // and a later removal can leave stale/wider coverage.
            let mut run_start = start;
            let seat = self.intervals.prev_id(id).map(|previous| {
                let previous_start = start.saturating_sub_len(self.intervals.node_len(previous));
                (previous_start, previous)
            });
            let mut cursor = self.intervals.reverse_cursor_from(seat);
            let ctx = self.spine_read_context();
            let current = WatchedKeyStates::from_node(first_node, &keys, ctx);
            while let Some((previous_start, previous_end, previous)) = cursor.next() {
                if previous_end != run_start || !previous.has_syntax_prop() {
                    break;
                }
                if !current.matches_node(&keys, previous, ctx) {
                    break;
                }
                run_start = previous_start;
            }
            return run_start;
        }

        // Prop-free gap. The cached ranges are only hints for where a real
        // prop-carrying interval may live; verify each candidate against the
        // interval tree before returning its end as the gap start.
        if let Ok(mut guard) = self.syntax_prop_ranges.try_lock() {
            if guard.0 != self.syntax_prop_tick + 1 {
                let mut ranges = Vec::new();
                for (start, end, node) in self.intervals.cursor_at(CharPos0::ZERO) {
                    if node.has_syntax_prop() {
                        ranges.push((start, end));
                    }
                }
                *guard = (self.syntax_prop_tick + 1, ranges);
            }
            let ranges = &guard.1;
            let mut index = ranges.partition_point(|&(range_start, _)| range_start < pos);
            while index > 0 {
                index -= 1;
                let (range_start, range_end) = ranges[index];
                let window_end = range_end.min(pos);
                if window_end <= range_start {
                    continue;
                }
                let mut probe = window_end.saturating_sub_len(CharLen::new(1));
                loop {
                    let Some((interval_start, interval_id)) = self.intervals.find_id(probe) else {
                        break;
                    };
                    let interval_end = self.intervals.interval_end(interval_start, interval_id);
                    if self.intervals.nodes[interval_id].has_syntax_prop() {
                        return interval_end.min(pos);
                    }
                    if interval_start <= range_start {
                        break;
                    }
                    probe = interval_start.saturating_sub_len(CharLen::new(1));
                }
            }
            return CharPos0::ZERO;
        }

        // Lock-free fallback: bool-only scan; it reads no plists, so it cannot
        // exhaust the layout dependency budget, but it may cross a gap.
        let mut probe = pos.saturating_sub_len(CharLen::new(1));
        loop {
            let Some((interval_start, interval_id)) = self.intervals.find_id(probe) else {
                return CharPos0::ZERO;
            };
            if self.intervals.nodes[interval_id].has_syntax_prop() {
                return self
                    .intervals
                    .interval_end(interval_start, interval_id)
                    .min(pos);
            }
            if interval_start == CharPos0::ZERO {
                return CharPos0::ZERO;
            }
            probe = interval_start.saturating_sub_len(CharLen::new(1));
        }
    }

    /// `put` of a syntax-relevant property over `range`: keep the cached
    /// range list truthful incrementally (drop overlapped entries, insert the
    /// put range as one merged entry — the put wrote ONE value across it, so
    /// treating it as a single constant run is sound), then revalidate the
    /// guard for the just-bumped tick. Invalidating instead would cost a
    /// full-tree rebuild scan on the next query — per syntax-propertize
    /// write, which typing triggers constantly.
    fn syntax_ranges_note_put(&mut self, range: CharRange) {
        let Ok(mut guard) = self.syntax_prop_ranges.lock() else {
            return;
        };
        // Valid for the PRE-bump tick (we just incremented)?
        if guard.0 != self.syntax_prop_tick {
            *guard = (0, Vec::new());
            return;
        }
        if !range.is_empty() {
            let (put_start, put_end) = (range.start(), range.end());
            let mut ranges = Vec::with_capacity(guard.1.len() + 2);
            for &(start, end) in &guard.1 {
                if end <= put_start || start >= put_end {
                    ranges.push((start, end));
                    continue;
                }
                // The parts of an overlapped entry outside the put still
                // carry their own properties: keep covering them. Dropping the
                // whole entry left those intervals out of the list, so
                // `syntax_prop_free_run_end` called them prop-free and scans
                // ignored their `syntax-table` property.
                if start < put_start {
                    ranges.push((start, put_start));
                }
                if end > put_end {
                    ranges.push((put_end, end));
                }
            }
            let idx = ranges.partition_point(|&(s, _)| s < put_start);
            ranges.insert(idx, (put_start, put_end));
            guard.1 = ranges;
        }
        guard.0 = self.syntax_prop_tick + 1;
        // The any-flag is monotone under put; refresh it too.
        self.syntax_prop_any.store(
            ((self.syntax_prop_tick + 1) << 1) | 1,
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    /// Revalidate the cached ranges for the just-bumped tick without
    /// touching their contents (see `remove_property_raw`).
    fn syntax_ranges_revalidate(&mut self) {
        let Ok(mut guard) = self.syntax_prop_ranges.lock() else {
            return;
        };
        if guard.0 == self.syntax_prop_tick {
            guard.0 = self.syntax_prop_tick + 1;
            let packed = self
                .syntax_prop_any
                .load(std::sync::atomic::Ordering::Relaxed);
            if packed >> 1 == self.syntax_prop_tick {
                self.syntax_prop_any.store(
                    ((self.syntax_prop_tick + 1) << 1) | (packed & 1),
                    std::sync::atomic::Ordering::Relaxed,
                );
            }
        } else {
            *guard = (0, Vec::new());
        }
    }

    /// Test hook: every bit-set interval is covered by the cached range list
    /// when that list is valid, and the any-flag agrees with the tree.
    #[cfg(any(test, feature = "test-support"))]
    pub fn debug_syntax_caches_consistent(&self) -> Result<(), String> {
        use std::sync::atomic::Ordering;
        let actual: Vec<(usize, usize)> = self
            .intervals
            .cursor_at(CharPos0::ZERO)
            .filter(|(_, _, node)| node.has_syntax_prop())
            .map(|(s, e, _)| (s.get(), e.get()))
            .collect();
        let packed = self.syntax_prop_any.load(Ordering::Relaxed);
        if packed >> 1 == self.syntax_prop_tick + 1 && packed & 1 == 0 && !actual.is_empty() {
            return Err(format!("any flag {} but actual {:?}", packed & 1, actual));
        }
        if let Ok(guard) = self.syntax_prop_ranges.try_lock()
            && guard.0 == self.syntax_prop_tick + 1
        {
            for &(s, e) in &actual {
                let covered = guard
                    .1
                    .iter()
                    .any(|&(rs, re)| rs.get() <= s && e <= re.get());
                if !covered {
                    return Err(format!(
                        "interval [{s}, {e}) not covered by ranges {:?} (tick {})",
                        guard
                            .1
                            .iter()
                            .map(|(a, b)| (a.get(), b.get()))
                            .collect::<Vec<_>>(),
                        self.syntax_prop_tick
                    ));
                }
            }
        }
        Ok(())
    }

    /// Whether a scan can ignore both interval syntax keys despite exposed plists.
    /// Callers must separately rule out aliases and default text properties.
    #[doc(hidden)]
    #[inline]
    pub fn can_ignore_syntax_properties_with_exposed_plists(&self) -> bool {
        // Current native coverage is enough to decline this absence shortcut.
        // An absence proof still needs current observations of the live plists.
        let packed = self.syntax_prop_any.load(Ordering::Relaxed);
        if packed >> 1 == self.syntax_prop_tick + 1 && packed & 1 != 0 {
            return false;
        }
        self.prove_ignorable_syntax_properties()
    }

    #[cold]
    #[inline(never)]
    fn prove_ignorable_syntax_properties(&self) -> bool {
        #[cfg(test)]
        self.intervals
            .test_counts
            .syntax_ignore_checks
            .set(self.intervals.test_counts.syntax_ignore_checks.get() + 1);
        if collection_reads::is_active() {
            return false;
        }
        self.refresh_plist_observations();
        self.intervals.has_exposed_nodes()
            && self.plist_revisions.typed_writes_are_current()
            && !self.has_any_indexed_syntax_prop_interval()
            && self.intervals.exposed_plists_are_syntax_neutral()
    }

    /// Whether ANY interval in the table carries a syntax-relevant plist key
    /// (see the `syntax_prop_any` field doc for the lazy memo contract).
    fn has_any_syntax_prop_interval(&self) -> bool {
        self.refresh_plist_observations();
        if !self.plist_revisions.typed_writes_are_current() {
            return self
                .intervals
                .cursor_at(CharPos0::ZERO)
                .any(|(_, _, node)| IntervalNode::plist_has_syntax_property(node.plist));
        }
        self.has_any_indexed_syntax_prop_interval()
            || (self.intervals.has_mutated_exposed_nodes()
                && self
                    .intervals
                    .exposed_may_contain_any(&syntax_relevant_names()))
    }

    fn has_any_indexed_syntax_prop_interval(&self) -> bool {
        use std::sync::atomic::Ordering;
        let packed = self.syntax_prop_any.load(Ordering::Relaxed);
        if packed >> 1 == self.syntax_prop_tick + 1 {
            return packed & 1 == 1;
        }
        // The range list answers this question and `syntax_ranges_note_put`
        // already keeps it truthful across puts -- which is the whole reason
        // that function exists. Deriving the answer from it turns a put into
        // O(1) here instead of a full-tree bit scan on the next query.
        //
        // This is what made `org-editing-heavy` walk the interval tree ~193
        // times per operation: org marks emphasis and source blocks with
        // syntax-table properties, so syntax-relevant writes are CONSTANT
        // there, and the memo's "one full-tree scan per such mutation"
        // assumed they were rare.
        if let Ok(guard) = self.syntax_prop_ranges.try_lock()
            && guard.0 == self.syntax_prop_tick + 1
        {
            let any = !guard.1.is_empty();
            self.syntax_prop_any.store(
                ((self.syntax_prop_tick + 1) << 1) | u64::from(any),
                Ordering::Relaxed,
            );
            return any;
        }
        let any = self
            .intervals
            .cursor_at(CharPos0::ZERO)
            .any(|(_, _, node)| node.has_syntax_prop());
        self.syntax_prop_any.store(
            ((self.syntax_prop_tick + 1) << 1) | u64::from(any),
            Ordering::Relaxed,
        );
        any
    }

    /// Whether any property in `keys` has a non-nil value on the half-open
    /// character `range`.
    ///
    /// The [`CharRange`] argument makes the scan limit part of the operation's
    /// type instead of an optional caller convention.  The interval tree is
    /// located once at `range.start()` and then traversed in order only until
    /// `range.end()`, matching GNU redisplay's bounded, multi-property walk in
    /// `compute_stop_pos`.
    pub fn has_any_non_nil_property_in_char_range(&self, range: CharRange, keys: &[Value]) -> bool {
        if range.is_empty() || keys.is_empty() {
            return false;
        }
        // Same conservative-name short-circuit as
        // `range_has_any_property_named_raw`: a never-assigned key is nil in
        // every interval, so no interval can hold a non-nil value for it.
        if keys
            .iter()
            .all(|key| self.property_name_presence(*key) == PropertyNamePresence::DefinitelyAbsent)
        {
            return false;
        }

        let ctx = self.spine_read_context();
        if let &[key] = keys {
            let key_flag = WatchedPropFlags::for_key(key);
            return self
                .intervals
                .cursor_at(range.start())
                .take_while(|(start, _, _)| *start < range.end())
                .any(|(_, _, node)| {
                    !plist_value_get_node(node, key, key_flag, ctx)
                        .unwrap_or(Value::NIL)
                        .is_nil()
                });
        }
        let nil_target = if keys.len() <= WATCHED_STACK_CAP {
            let mut flags = [WatchedPropFlags::NONE; WATCHED_STACK_CAP];
            for (index, &key) in keys.iter().enumerate() {
                flags[index] = WatchedPropFlags::for_key(key);
            }
            WatchedKeyValues::Stack {
                len: keys.len(),
                flags,
                values: [Value::NIL; WATCHED_STACK_CAP],
            }
        } else {
            WatchedKeyValues::Heap {
                flags: keys
                    .iter()
                    .copied()
                    .map(WatchedPropFlags::for_key)
                    .collect(),
                values: vec![Value::NIL; keys.len()],
            }
        };
        self.intervals
            .cursor_at(range.start())
            .take_while(|(start, _, _)| *start < range.end())
            .any(|(_, _, node)| !nil_target.matches_node(keys, node, ctx))
    }

    pub fn get_properties_at_char_pos(&self, pos: CharPos0) -> HashMap<Value, Value> {
        self.get_properties_raw(pos)
    }

    fn get_properties_raw(&self, pos: CharPos0) -> HashMap<Value, Value> {
        let Some((start, id)) = self.intervals.find_id(pos) else {
            return HashMap::new();
        };
        let node = &self.intervals.nodes[id];
        let end = self.intervals.interval_end(start, id);
        PropertyInterval::from_plist(CharRange::new(start, end), &plist_pairs(node.plist))
            .properties
    }

    pub fn get_properties_ordered_at_char_pos(&self, pos: CharPos0) -> Vec<(Value, Value)> {
        self.get_properties_ordered_raw(pos)
    }

    fn get_properties_ordered_raw(&self, pos: CharPos0) -> Vec<(Value, Value)> {
        let Some((_, node)) = self.find_interval(pos) else {
            return Vec::new();
        };
        plist_pairs(node.plist)
    }

    /// Expose the original Lisp plist, whose conses can be mutated directly.
    pub fn expose_properties_plist_at_char_pos(&self, pos: CharPos0) -> Value {
        let Some((_, id)) = self.intervals.find_id(pos) else {
            return Value::NIL;
        };
        let plist = self.intervals.nodes[id].plist;
        if plist.is_cons() {
            self.publish_interval_plists(IntervalPlistPublication::Point(id));
        }
        plist
    }

    pub fn range_has_all_properties_in_char_range(
        &self,
        range: CharRange,
        properties: &[(Value, Value)],
    ) -> bool {
        self.range_has_all_properties_raw(range, properties)
    }

    fn range_has_all_properties_raw(
        &self,
        range: CharRange,
        properties: &[(Value, Value)],
    ) -> bool {
        if range.is_empty() || properties.is_empty() {
            return true;
        }

        let Some((mut interval_start, mut id)) = self.intervals.find_id(range.start()) else {
            return false;
        };
        let mut cursor = range.start();
        while cursor < range.end() {
            let node = &self.intervals.nodes[id];
            for (name, value) in properties {
                let Some(existing) = plist_value_get(node.plist, *name) else {
                    return false;
                };
                if !eq_value(&existing, value) {
                    return false;
                }
            }
            let node_end = self.intervals.interval_end(interval_start, id);
            if node_end <= cursor {
                return false;
            }
            cursor = node_end.min(range.end());
            if cursor < range.end() {
                let Some(next_id) = self.intervals.next_id(id) else {
                    return false;
                };
                interval_start = node_end;
                id = next_id;
            }
        }

        true
    }

    pub fn range_has_any_property_named_in_char_range(
        &self,
        range: CharRange,
        names: &[Value],
    ) -> bool {
        self.range_has_any_property_named_raw(range, names)
    }

    fn range_has_any_property_named_raw(&self, range: CharRange, names: &[Value]) -> bool {
        if range.is_empty() || names.is_empty() {
            return false;
        }
        // Use the native negative index when it covers all plists. The
        // bounded removal probe otherwise reads the requested range directly.
        if self.indexed_property_names_cover_all_plists() && {
            let indexed = self.property_names.borrow();
            names
                .iter()
                .all(|&name| indexed.presence(name) == PropertyNamePresence::DefinitelyAbsent)
        } {
            return false;
        }

        self.any_interval_overlapping(range, |_, node| {
            names
                .iter()
                .any(|name| plist_value_get(node.plist, *name).is_some())
        })
    }

    pub fn range_has_any_interval_in_char_range(&self, range: CharRange) -> bool {
        self.range_has_any_interval_raw(range)
    }

    fn range_has_any_interval_raw(&self, range: CharRange) -> bool {
        if range.is_empty() {
            return false;
        }

        self.any_interval_overlapping(range, |_, node| !node.is_empty_plist())
    }

    pub fn remove_property_in_char_range(&mut self, range: CharRange, name: Value) -> bool {
        self.remove_property_raw(range, name)
    }

    fn remove_property_raw(&mut self, range: CharRange, name: Value) -> bool {
        self.remove_properties_in_char_range(range, &[name])
    }

    /// Strip every property in `names` over `range` in one interval walk.
    ///
    /// GNU `Fremove_text_properties` (textprop.c:1597-1619, 1646-1670) and
    /// `Fremove_list_of_text_properties` (1723-1745, 1757-1789) check explicit
    /// plist membership before splitting either range edge. Intervals without
    /// any requested name retain their boundaries even when another changes.
    pub fn remove_properties_in_char_range(&mut self, range: CharRange, names: &[Value]) -> bool {
        if range.is_empty() || names.is_empty() {
            return false;
        }
        let Some((mut node_start, mut id)) = self.first_interval_overlapping(range) else {
            return false;
        };
        let mut changed = false;
        while node_start < range.end() {
            let node_end = self.intervals.interval_end(node_start, id);
            // GNU removes names directly from whole interior intervals
            // (textprop.c:1677-1679). Probe only while finding the first
            // change or before splitting the last interval. Inspect the
            // live plist: Lisp can add names through `text-properties-at`.
            let visit = (changed && node_end <= range.end())
                || names
                    .iter()
                    .any(|name| plist_value_get(self.intervals.nodes[id].plist, *name).is_some());
            if visit {
                if !changed {
                    self.bump_mutation_tick();
                    if names
                        .iter()
                        .any(|name| Self::name_is_syntax_relevant(*name))
                    {
                        self.syntax_prop_tick += 1;
                        // Presence entries only bound runs; keep them and
                        // revalidate the guard instead of rebuilding.
                        self.syntax_ranges_revalidate();
                    }
                }
                if node_start < range.start() {
                    id = self
                        .intervals
                        .split_at(range.start())
                        .expect("the first changed interval contains the range start");
                }
                if node_end > range.end() {
                    self.intervals.split_at(range.end());
                }
                let node = &mut self.intervals.nodes[id];
                let previous = node.plist;
                let mut node_changed = false;
                for name in names {
                    node_changed |=
                        plist_value_remove(&mut node.plist, *name, &self.plist_revisions);
                }
                if node_changed {
                    if node.plist.is_nil() {
                        self.intervals.set_node_plist(id, Value::NIL);
                    } else {
                        self.intervals.refresh_written_plist(id, previous);
                    }
                    changed = true;
                }
            }
            if node_end >= range.end() {
                break;
            }
            let Some(next_id) = self.intervals.next_id(id) else {
                break;
            };
            node_start = node_end;
            id = next_id;
        }
        if changed {
            self.mark_journal_dirty();
        }
        changed
    }

    pub fn remove_all_properties_in_char_range(&mut self, range: CharRange) {
        self.remove_all_properties_raw(range);
    }

    fn remove_all_properties_raw(&mut self, range: CharRange) {
        self.bump_mutation_tick();
        self.syntax_prop_tick += 1;
        // Pure removal: stale-presence entries only shorten runs (values
        // always resolve fresh) — keep them and revalidate the guard.
        self.syntax_ranges_revalidate();
        if range.is_empty() {
            return;
        }
        // GNU's tree outlives the last property: latch presence before the
        // prune below can remove every interval.
        self.note_interval_tree_presence();

        let affected = self
            .intervals
            .existing_intervals_overlapping_after_splits(range);
        let wrote = !affected.is_empty();
        for (_, id) in affected {
            self.intervals.set_node_plist(id, Value::NIL);
        }
        self.intervals.prune_trailing_empty_intervals();
        self.intervals.compact_if_sparse();
        if wrote {
            self.mark_journal_dirty();
        }
    }

    pub fn set_properties_for_object_char_len(
        &mut self,
        range: CharRange,
        object_len: CharLen,
        plist: Vec<(Value, Value)>,
    ) {
        self.set_properties_for_object_len_raw(range, object_len, plist);
    }

    fn set_properties_for_object_len_raw(
        &mut self,
        range: CharRange,
        object_len: CharLen,
        plist: Vec<(Value, Value)>,
    ) {
        self.bump_mutation_tick();
        self.syntax_prop_tick += 1;
        if plist
            .iter()
            .any(|&(name, _)| Self::name_is_syntax_relevant(name))
        {
            self.syntax_ranges_note_put(range);
        } else {
            self.syntax_ranges_revalidate();
        }
        if range.is_empty() {
            return;
        }
        if plist.is_empty() && self.intervals.is_empty() {
            return;
        }
        for (name, _) in &plist {
            self.property_names.get_mut().observe(*name);
        }

        self.intervals
            .ensure_cover(CharPos0::ZERO.add_len(object_len).max(range.end()));
        self.intervals.split_at(range.start());
        self.intervals.split_at(range.end());

        let new_plist = plist_value_from_pairs(&plist);
        let mut cursor = range.start();
        let mut first = true;
        while cursor < range.end() {
            let Some((node_start, id)) = self.intervals.find_id(cursor) else {
                break;
            };
            let node_end = self.intervals.interval_end(node_start, id);
            self.intervals.set_node_plist(id, new_plist);
            if first {
                first = false;
            } else {
                self.intervals.merge_interval_left(id);
            }
            if node_end <= cursor {
                break;
            }
            cursor = node_end;
        }
        self.intervals.compact_if_sparse();
        self.note_interval_tree_presence();
        self.mark_journal_dirty();
    }

    /// GNU `Ftext_property_not_all`'s walk (src/textprop.c): ONE descent
    /// seats it at the interval holding `range.start`, then each interval
    /// overlapping `range` is asked `differs(plist)` in order. Returns the
    /// first position (clamped to `range.start`) whose interval's plist
    /// differs. Text past the last interval has no properties and is asked
    /// about with a nil plist; zero-length intervals hold no text and are
    /// stepped over.
    pub fn first_char_pos_where(
        &self,
        range: CharRange,
        mut differs: impl FnMut(Value) -> bool,
    ) -> Option<CharPos0> {
        if range.is_empty() {
            return None;
        }
        let Some((mut start, mut id)) = self.intervals.find_id(range.start()) else {
            return differs(Value::NIL).then_some(range.start());
        };
        loop {
            let end = self.intervals.interval_end(start, id);
            if end > start && differs(self.intervals.nodes[id].plist) {
                return Some(start.max(range.start()));
            }
            if end >= range.end() {
                return None;
            }
            match self.intervals.next_id(id) {
                Some(next) => {
                    start = end;
                    id = next;
                }
                None => return differs(Value::NIL).then_some(end),
            }
        }
    }

    pub fn next_property_change_after_char_pos(&self, pos: CharPos0) -> Option<CharPos0> {
        self.next_property_change_raw(pos, None)
    }

    /// [`Self::next_property_change_after_char_pos`] that gives up at the
    /// first interval boundary at or past `bound`: GNU `Fnext_property_change`
    /// stops its interval walk at LIMIT, so a change beyond it costs nothing.
    pub fn next_property_change_after_char_pos_before(
        &self,
        pos: CharPos0,
        bound: CharPos0,
    ) -> Option<CharPos0> {
        self.next_property_change_raw(pos, Some(bound))
    }

    /// Like `next_property_change_after_char_pos`, but only reports a change of
    /// the single property `name` (compared by `eq`), ignoring changes to any
    /// other property.  Mirrors GNU `next_single_char_property_change`'s
    /// text-property half: walk interval boundaries and stop when the value of
    /// `name` differs from its value at `pos`.
    pub fn next_single_property_change_after_char_pos(
        &self,
        pos: CharPos0,
        name: Value,
    ) -> Option<CharPos0> {
        if self.property_name_presence(name) == PropertyNamePresence::DefinitelyAbsent {
            return None;
        }
        self.next_single_property_change_after_char_pos_limited(pos, name, None)
    }

    /// Display-engine variant of [`Self::next_single_property_change_after_char_pos`]
    /// that stops scanning at `limit` and reports `Some(limit)` as a soft
    /// boundary when `name` has not changed by then. Mirrors GNU's
    /// `TEXT_PROP_DISTANCE_LIMIT` cap in `compute_stop_pos`: the display code
    /// only needs the next boundary within the visible window, and a boundary
    /// that is *too small* merely makes the caller re-check sooner -- it never
    /// changes what is rendered, because the invisible/display status at each
    /// position is looked up exactly and independently. This turns the layout's
    /// per-redisplay invisible/display scan from O(buffer) into O(window).
    /// A definitely absent raw name has no transition and returns `None`
    /// without a soft stop, as in the unbounded method.
    ///
    /// Lisp `next-single-property-change` MUST return the exact boundary, so it
    /// keeps calling the unbounded method above (the `None` limit path).
    pub fn next_single_property_change_after_char_pos_bounded(
        &self,
        pos: CharPos0,
        name: Value,
        limit: CharPos0,
    ) -> Option<CharPos0> {
        // This is only the raw text-property half of the display scan. A
        // never-assigned key cannot change, so no soft stop is needed; callers
        // still combine overlay stops and resolve the value at each position.
        if self.property_name_presence(name) == PropertyNamePresence::DefinitelyAbsent {
            return None;
        }
        self.next_single_property_change_after_char_pos_limited(pos, name, Some(limit))
    }

    fn next_single_property_change_after_char_pos_limited(
        &self,
        pos: CharPos0,
        name: Value,
        limit: Option<CharPos0>,
    ) -> Option<CharPos0> {
        // GNU's Fnext_single_property_change shape: locate the interval at `pos`
        // once, capture `name`'s value there, then step siblings comparing only
        // `name` and return the first boundary where it differs -- O(log n + N)
        // instead of two find_id descents per boundary.
        let mut cursor = self.intervals.cursor_at(pos);
        let (_, first_end, first_node) = cursor.next()?;
        let ctx = self.spine_read_context();
        let key_flag = WatchedPropFlags::for_key(name);
        let current = plist_value_get_node(first_node, name, key_flag, ctx).unwrap_or(Value::NIL);
        let mut boundary = first_end;
        for (start, end, node) in cursor {
            // Soft cap: once the next interval begins at or beyond `limit`, stop
            // and report `limit` -- `name` has held `current` continuously across
            // it, so this is a valid (merely early) boundary. Checked on `start`
            // only: the natural tail below still handles running out of intervals
            // within `[pos, limit]`, so a `limit` past the tree end reduces to the
            // exact unbounded answer (never a spurious stop at buffer end).
            if limit.is_some_and(|limit| start >= limit) {
                return limit;
            }
            let value = plist_value_get_node(node, name, key_flag, ctx).unwrap_or(Value::NIL);
            if !eq_value(&current, &value) {
                return Some(start);
            }
            boundary = end;
        }
        // Past the last interval the buffer is implicitly nil: report the change
        // to nil at the tree end (matching the old walk, which read nil there).
        if !eq_value(&current, &Value::NIL) {
            return Some(boundary);
        }
        None
    }

    /// Single-descent probe for `invisible`, `display`, `composition`, and
    /// `category` at `pos`, returning the covering interval's exclusive end so
    /// motion/display scanners can advance their stop cache without re-searching
    /// the interval tree.
    #[inline]
    pub fn display_stop_probe_at_char_pos(&self, pos: CharPos0) -> DirectDisplayStop {
        if !self.interval_tree_present() {
            return DirectDisplayStop::Clear { until_char: None };
        }
        let Some((start, id)) = self.intervals.find_id(pos) else {
            return DirectDisplayStop::Clear { until_char: None };
        };
        let node = &self.intervals.nodes[id];
        let until_char = self.intervals.interval_end(start, id);
        if !node.watched_props.has_display_stop() {
            return DirectDisplayStop::Clear {
                until_char: Some(until_char),
            };
        }
        let has_category = node.watched_props.contains(WatchedPropFlags::CATEGORY);
        let invisible = if node.watched_props.contains(WatchedPropFlags::INVISIBLE) {
            let ctx = self.spine_read_context();
            plist_value_get_node(
                node,
                Value::symbol("invisible"),
                WatchedPropFlags::INVISIBLE,
                ctx,
            )
        } else {
            None
        };
        DirectDisplayStop::HasRelevantProp {
            invisible,
            has_category,
            until_char,
        }
    }

    pub fn run_end_while_property_char_pos(
        &self,
        start: CharPos0,
        limit: CharPos0,
        name: Value,
        category_sym: Value,
        mut resolve_category: impl FnMut(Value) -> Option<Value>,
        mut predicate: impl FnMut(Value) -> bool,
    ) -> Option<CharPos0> {
        if start >= limit || !self.interval_tree_present() {
            return None;
        }
        let mut cursor = self.intervals.cursor_at(start);
        let (_, first_end, first_node) = cursor.next()?;
        let ctx = self.spine_read_context();
        let key_flag = WatchedPropFlags::for_key(name);
        let cat_flag = WatchedPropFlags::for_key(category_sym);
        let mut resolve_node = |node: &IntervalNode| -> Value {
            if node.plist.is_nil() {
                return Value::NIL;
            }
            if let Some(val) = plist_value_get_node(node, name, key_flag, ctx) {
                return val;
            }
            if let Some(cat) = plist_value_get_node(node, category_sym, cat_flag, ctx)
                && let Some(val) = resolve_category(cat)
            {
                return val;
            }
            Value::NIL
        };
        if !predicate(resolve_node(first_node)) {
            return None;
        }
        let mut boundary = first_end.min(limit);
        if boundary >= limit {
            return Some(limit);
        }
        for (iv_start, iv_end, node) in cursor {
            if iv_start >= limit {
                return Some(limit);
            }
            if !predicate(resolve_node(node)) {
                return Some(iv_start);
            }
            boundary = iv_end.min(limit);
            if boundary >= limit {
                return Some(limit);
            }
        }
        Some(boundary)
    }

    fn next_property_change_raw(&self, pos: CharPos0, bound: Option<CharPos0>) -> Option<CharPos0> {
        let mut cursor = self.intervals.cursor_at(pos);
        let Some((_, mut boundary, first_node)) = cursor.next() else {
            return None;
        };
        let current = first_node.plist;
        loop {
            if bound.is_some_and(|bound| boundary >= bound) {
                return None;
            }
            match cursor.next() {
                Some((_, end, node)) => {
                    if !plist_values_equal_eq(current, node.plist) {
                        return Some(boundary);
                    }
                    boundary = end;
                }
                None => {
                    // Past the last interval the buffer is implicitly nil.
                    return (!plist_values_equal_eq(current, Value::NIL)).then_some(boundary);
                }
            }
        }
    }

    pub fn previous_property_change_before_char_pos(&self, pos: CharPos0) -> Option<CharPos0> {
        self.previous_property_change_raw(pos)
    }

    /// Previous boundary where the single property `name` changes, ignoring
    /// unrelated plist changes. The active value is the one at `pos`.
    pub fn previous_single_property_change_before_char_pos(
        &self,
        pos: CharPos0,
        name: Value,
    ) -> Option<CharPos0> {
        if self.property_name_presence(name) == PropertyNamePresence::DefinitelyAbsent {
            return None;
        }
        // Backward mirror of next_single_property_change_after_char_pos. `current`
        // is `name`'s value at pos (nil past the tree end); `boundary` is the start
        // of the run of `current` reached so far. We step the intervals STRICTLY
        // BEFORE `boundary` via prev_id, comparing `current` to each one's value
        // (the value just before `boundary`) and returning `boundary` on the first
        // difference -- the same positions the old two-find_id-per-boundary walk
        // reported, with one seat + O(1) steps.
        let ctx = self.spine_read_context();
        let key_flag = WatchedPropFlags::for_key(name);
        let (current, mut boundary, seat) = match self.intervals.find_id(pos) {
            Some((start, id)) => {
                let current = plist_value_get_node(&self.intervals.nodes[id], name, key_flag, ctx);
                let seat = self.intervals.prev_id(id).map(|prev| {
                    let prev_start = start.saturating_sub_len(self.intervals.node_len(prev));
                    (prev_start, prev)
                });
                (current, start, seat)
            }
            None => {
                // pos is past the last interval: the value there is nil, and the
                // nearest change back is at the tree end (last interval's value vs
                // the implicit trailing nil).
                let last = self.intervals.last_interval()?;
                let tree_len = CharPos0::ZERO.add_len(self.intervals.len());
                (None, tree_len, Some(last))
            }
        };
        let current_norm = current.unwrap_or(Value::NIL);
        let mut cursor = self.intervals.reverse_cursor_from(seat);
        loop {
            if boundary == CharPos0::ZERO {
                return current.is_some().then_some(CharPos0::ZERO);
            }
            match cursor.next() {
                Some((start, _, node)) => {
                    let value_before =
                        plist_value_get_node(node, name, key_flag, ctx).unwrap_or(Value::NIL);
                    if !eq_value(&current_norm, &value_before) {
                        return Some(boundary);
                    }
                    boundary = start;
                }
                None => return current.is_some().then_some(CharPos0::ZERO),
            }
        }
    }

    /// Presence-aware mirror of
    /// [`Self::previous_single_property_change_before_char_pos`] for several
    /// keys.  The active state is the one at `pos`.
    pub fn previous_watched_property_state_change_before_char_pos(
        &self,
        pos: CharPos0,
        keys: &[Value],
    ) -> Option<CharPos0> {
        self.previous_watched_property_state_change_before_char_pos_with_floor(
            pos,
            PreviousBoundaryFloor::StartOfBuffer,
            keys,
        )
    }

    /// Bounded variant of
    /// [`Self::previous_watched_property_state_change_before_char_pos`] that
    /// preserves the inclusive-at-`pos` starting contract (`find_id(pos)`) and
    /// stops once the scan reaches or passes `floor`, returning only state
    /// changes strictly after `floor` (symmetric for both `floor == 0` and
    /// `floor > 0`).
    pub fn previous_watched_property_state_change_before_char_pos_bounded(
        &self,
        pos: CharPos0,
        floor: CharPos0,
        keys: &[Value],
    ) -> Option<CharPos0> {
        self.previous_watched_property_state_change_before_char_pos_with_floor(
            pos,
            PreviousBoundaryFloor::Exclusive(floor),
            keys,
        )
    }

    fn previous_watched_property_state_change_before_char_pos_with_floor(
        &self,
        pos: CharPos0,
        floor: PreviousBoundaryFloor,
        keys: &[Value],
    ) -> Option<CharPos0> {
        if self.property_names_are_absent(keys) {
            return None;
        }
        let ctx = self.spine_read_context();
        let (current, mut boundary, seat) = match self.intervals.find_id(pos) {
            Some((start, id)) => {
                let current = WatchedKeyStates::from_node(&self.intervals.nodes[id], keys, ctx);
                let seat = self.intervals.prev_id(id).map(|prev| {
                    let prev_start = start.saturating_sub_len(self.intervals.node_len(prev));
                    (prev_start, prev)
                });
                (current, start, seat)
            }
            None => {
                // Past the tree end every key is absent.
                let last = self.intervals.last_interval()?;
                let tree_len = CharPos0::ZERO.add_len(self.intervals.len());
                (WatchedKeyStates::all_absent(keys), tree_len, Some(last))
            }
        };
        let mut cursor = self.intervals.reverse_cursor_from(seat);
        loop {
            match floor {
                PreviousBoundaryFloor::Exclusive(exclusive_floor)
                    if boundary <= exclusive_floor =>
                {
                    return None;
                }
                PreviousBoundaryFloor::StartOfBuffer if boundary == CharPos0::ZERO => {
                    return (!current.is_all_absent()).then_some(CharPos0::ZERO);
                }
                _ => {}
            }
            match cursor.next() {
                Some((start, _, node)) => {
                    if !current.matches_node(keys, node, ctx) {
                        return Some(boundary);
                    }
                    boundary = start;
                }
                None => match floor {
                    PreviousBoundaryFloor::StartOfBuffer => {
                        return (!current.is_all_absent()).then_some(CharPos0::ZERO);
                    }
                    PreviousBoundaryFloor::Exclusive(_) => return None,
                },
            }
        }
    }

    fn previous_property_change_raw(&self, pos: CharPos0) -> Option<CharPos0> {
        if pos == CharPos0::ZERO {
            return None;
        }

        let scan_pos = pos.saturating_sub_len(CharLen::new(1));
        let (current, mut boundary, seat) = match self.intervals.find_id(scan_pos) {
            Some((start, id)) => {
                let current = self.intervals.nodes[id].plist;
                let seat = self.intervals.prev_id(id).map(|prev| {
                    let prev_start = start.saturating_sub_len(self.intervals.node_len(prev));
                    (prev_start, prev)
                });
                (current, start, seat)
            }
            None => {
                let last = self.intervals.last_interval()?;
                let end = CharPos0::ZERO.add_len(self.intervals.len());
                (Value::NIL, end, Some(last))
            }
        };

        for (start, _, node) in self.intervals.reverse_cursor_from(seat) {
            if boundary == CharPos0::ZERO {
                return None;
            }
            if !plist_values_equal_eq(node.plist, current) {
                return Some(boundary);
            }
            boundary = start;
        }
        None
    }

    /// Return the next raw interval boundary after `pos`, even when adjacent
    /// interval plists are equal.  This matches GNU's `next_interval` path used
    /// by `(next-property-change POS OBJECT t)`.
    /// Walk the intervals forward from the one containing `pos`, in tree
    /// order, calling `f(start, end, plist)` for each until it returns
    /// `false`.  O(1) amortized per step (`next_id`), no per-step descent or
    /// position conversion -- the shape of GNU's `next_interval` loops.
    /// Positions past the tree's cover yield nothing: the trailing
    /// property-free text has no interval.
    pub fn for_each_interval_from_char_pos<'a, F>(&'a self, pos: CharPos0, mut f: F)
    where
        F: FnMut(CharPos0, CharPos0, BorrowedIntervalPlist<'a>) -> bool,
    {
        for (start, end, node) in self.intervals.cursor_at(pos) {
            if !f(
                start,
                end,
                BorrowedIntervalPlist::new(self, start, node.plist, Some(node.watched_props)),
            ) {
                return;
            }
        }
    }

    pub fn next_interval_boundary_after_char_pos(&self, pos: CharPos0) -> Option<CharPos0> {
        self.next_interval_boundary_raw(pos)
    }

    fn next_interval_boundary_raw(&self, pos: CharPos0) -> Option<CharPos0> {
        if let Some((start, id)) = self.intervals.find_id(pos) {
            return Some(self.intervals.interval_end(start, id));
        }

        self.intervals.first_start_after(pos)
    }

    /// Return the previous raw interval boundary before `pos`.
    pub fn previous_interval_boundary_before_char_pos(&self, pos: CharPos0) -> Option<CharPos0> {
        self.previous_interval_boundary_raw(pos)
    }

    fn previous_interval_boundary_raw(&self, pos: CharPos0) -> Option<CharPos0> {
        if pos == CharPos0::ZERO {
            return None;
        }

        let scan_pos = pos.saturating_sub_len(CharLen::new(1));
        if let Some((start, _)) = self.intervals.find_id(scan_pos) {
            return Some(start);
        }

        let tree_len = CharPos0::ZERO.add_len(self.intervals.len());
        (tree_len > CharPos0::ZERO && tree_len < pos).then_some(tree_len)
    }

    pub fn adjust_for_insert_at_char_pos(&mut self, pos: CharPos0, len: CharLen) {
        self.adjust_for_insert_raw(pos, len);
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn adjust_for_insert_raw(&mut self, pos: CharPos0, len: CharLen) {
        self.bump_mutation_tick();
        if len.is_empty() {
            return;
        }
        // Position shifts don't bump syntax_prop_tick (values are unchanged),
        // but the cached bit-set-interval RANGES hold positions — shift them
        // in place so they stay truthful. (Serving stale positions here was a
        // real bug: the interactive sim's typing phase doubled and could
        // misclassify syntax runs near shifted properties.)
        if let Ok(mut guard) = self.syntax_prop_ranges.lock()
            && guard.0 == self.syntax_prop_tick + 1
        {
            for (start, end) in guard.1.iter_mut() {
                if *start >= pos {
                    *start = start.add_len(len);
                    *end = end.add_len(len);
                } else if *end > pos {
                    *end = end.add_len(len);
                }
            }
        }

        self.intervals.insert_default_at(pos, len);
    }

    pub fn adjust_for_delete_char_range(&mut self, range: CharRange) {
        self.adjust_for_delete_raw(range);
    }

    fn adjust_for_delete_raw(&mut self, range: CharRange) {
        self.bump_mutation_tick();
        if range.is_empty() {
            return;
        }
        // Deleting the last interval-owning text keeps GNU's tree object
        // (only `set_buffer_intervals (buffer, NULL)` discards it, and that is
        // the buffer-level whole-text delete).
        self.note_interval_tree_presence();
        // See adjust_for_insert_raw: keep the cached ranges positionally
        // truthful. Deletion clips; an entry emptied by the clip is removed.
        if let Ok(mut guard) = self.syntax_prop_ranges.lock()
            && guard.0 == self.syntax_prop_tick + 1
        {
            let del_len = range.len();
            for (start, end) in guard.1.iter_mut() {
                *start = clip_char_pos_for_delete(*start, range, del_len);
                *end = clip_char_pos_for_delete(*end, range, del_len);
            }
            guard.1.retain(|(start, end)| end > start);
        }

        self.intervals.delete_range(range);
        self.intervals.compact_if_sparse();
    }

    pub fn adjust_for_replace_at_char_pos(
        &mut self,
        start: CharPos0,
        old_len: CharLen,
        new_len: CharLen,
    ) {
        self.adjust_for_replace_raw(start, old_len, new_len);
    }

    fn adjust_for_replace_raw(&mut self, start: CharPos0, old_len: CharLen, new_len: CharLen) {
        self.bump_mutation_tick();
        // A replace is a position adjustment, and this function performs it by
        // delegating to exactly the insert/delete adjusters below -- the same
        // calls that transform the interval tree. Those already keep the
        // cached bit-set ranges positionally truthful, so the ranges follow
        // the tree for free.
        //
        // Dropping them here instead DEFEATED that: the delegates only touch
        // the list when it is valid for the current tick, so clearing it first
        // made them no-ops and left every later query to rebuild by walking
        // the whole tree. The old comment justified the drop as "rare relative
        // to plain inserts/deletes", which is not true of a buffer being
        // edited: `org-todo` rewriting TODO to DONE and `org-table-align`
        // rewriting a row are both replaces, and `org-editing-heavy` did about
        // 192 whole-tree rebuilds per operation because of it.
        //
        // `Equal` moves nothing, so the ranges stay valid untouched.
        match new_len.cmp(&old_len) {
            std::cmp::Ordering::Greater => {
                self.adjust_for_insert_raw(start, CharLen::new(new_len.get() - old_len.get()));
            }
            std::cmp::Ordering::Less => {
                self.adjust_for_delete_raw(CharRange::from_start_len(
                    start,
                    CharLen::new(old_len.get() - new_len.get()),
                ));
            }
            std::cmp::Ordering::Equal => {}
        }
    }

    pub fn intervals_snapshot(&self) -> Vec<PropertyInterval> {
        self.intervals
            .runs()
            .into_iter()
            .filter(|run| !run.is_empty_plist())
            .map(|run| PropertyInterval::from_plist(run.range, &plist_pairs(run.plist)))
            .collect()
    }

    /// Return GNU `object-intervals' shaped runs for a string of `len' chars.
    ///
    /// Unlike `intervals_snapshot', this keeps nil-property gaps once an
    /// interval tree exists.  GNU reports those gaps so callers can observe the
    /// complete interval partition of the string.
    pub fn object_interval_runs_for_char_len(&self, len: CharLen) -> Vec<ObjectIntervalRun> {
        self.object_interval_runs_raw(len)
    }

    fn object_interval_runs_raw(&self, len: CharLen) -> Vec<ObjectIntervalRun> {
        let mut runs = Vec::new();
        self.for_each_object_interval_plist_run(len, |run| {
            runs.push(ObjectIntervalRun::new(
                run.start(),
                run.end(),
                plist_pairs(run.plist()),
            ));
        });
        runs
    }

    /// Borrow the live interval plists without exposing mutable spine conses.
    pub fn object_interval_plist_runs_for_char_len(
        &self,
        len: CharLen,
    ) -> Vec<BorrowedObjectIntervalPlistRun<'_>> {
        let mut runs = Vec::new();
        self.for_each_object_interval_plist_run(len, |run| {
            runs.push(BorrowedObjectIntervalPlistRun { source: self, run });
        });
        runs
    }

    /// Return live interval plists to Lisp as GNU `collect_interval` does.
    pub fn expose_object_interval_plist_runs_for_char_len(
        &self,
        len: CharLen,
    ) -> Vec<(CharPos0, CharPos0, Value)> {
        let mut runs = Vec::new();
        self.for_each_object_interval_plist_run(len, |run| runs.push(run));
        self.publish_interval_plists(IntervalPlistPublication::Runs(&runs));
        runs.into_iter()
            .map(ObjectIntervalPlistRun::into_parts)
            .collect()
    }

    fn expose_interval_plist(&self, position: CharPos0, plist: Value) {
        if !plist.is_cons() {
            return;
        }
        let (_, id) = self
            .intervals
            .find_id(position)
            .expect("the borrowed plist remains seated in its table");
        debug_assert!(eq_value(&self.intervals.nodes[id].plist, &plist));
        self.publish_interval_plists(IntervalPlistPublication::Point(id));
    }

    /// Submit only interval IDs or runs seated in this table. Finish marking
    /// the spines and advancing the family revision before they escape to Lisp.
    fn publish_interval_plists(&self, publication: IntervalPlistPublication<'_>) {
        self.refresh_plist_observations();
        let published = match publication {
            IntervalPlistPublication::Point(id) => self.intervals.expose_plist_at(id),
            IntervalPlistPublication::Runs(runs) => self.intervals.expose_plists_at_runs(runs),
        };
        if published {
            self.plist_revisions.note_exposure();
        }
    }

    fn for_each_object_interval_plist_run(
        &self,
        len: CharLen,
        mut visit: impl FnMut(ObjectIntervalPlistRun),
    ) {
        if self.intervals.is_empty() {
            return;
        }

        let len_pos = CharPos0::ZERO.add_len(len);
        let mut cursor = CharPos0::ZERO;
        for run in self.intervals.runs() {
            let start = run.start().min(len_pos);
            let end = run.end().min(len_pos);
            if cursor < start {
                visit(ObjectIntervalPlistRun::new(cursor, start, Value::NIL));
            }
            if start < end {
                visit(ObjectIntervalPlistRun::new(start, end, run.plist));
                cursor = end;
            }
        }
        if cursor < len_pos {
            visit(ObjectIntervalPlistRun::new(cursor, len_pos, Value::NIL));
        }
    }

    pub fn first_interval_pos_with_property_eq_in_char_range(
        &self,
        range: CharRange,
        name: Value,
        value: Value,
    ) -> Option<CharPos0> {
        self.first_interval_pos_with_property_eq_raw(range, name, value)
    }

    fn first_interval_pos_with_property_eq_raw(
        &self,
        range: CharRange,
        name: Value,
        value: Value,
    ) -> Option<CharPos0> {
        if range.is_empty() {
            return None;
        }
        let (mut key, mut id) = self.first_interval_overlapping(range)?;
        loop {
            if key >= range.end() {
                return None;
            }
            let node = &self.intervals.nodes[id];
            if plist_value_get(node.plist, name).is_some_and(|found| eq_value(&found, &value)) {
                return Some(key.max(range.start()));
            }
            let next_key = self.intervals.interval_end(key, id);
            let next_id = self.intervals.next_id(id)?;
            key = next_key;
            id = next_id;
        }
    }

    #[doc(hidden)]
    pub fn try_for_each_interval_in_char_range<E>(
        &self,
        range: CharRange,
        f: impl FnMut(CharRange, &[(Value, Value)]) -> Result<(), E>,
    ) -> Result<(), E> {
        self.try_for_each_interval_in_range_raw(range, f)
    }

    /// Like [`Self::try_for_each_interval_in_char_range`] but hands the
    /// closure each interval's borrowed plist instead of materializing a
    /// `Vec<(Value, Value)>` pair slice per interval — that per-interval
    /// allocation dominated read-only verification over large ranges.
    #[doc(hidden)]
    pub fn try_for_each_interval_plist_in_char_range<E>(
        &self,
        range: CharRange,
        mut f: impl FnMut(CharRange, BorrowedIntervalPlist<'_>) -> Result<(), E>,
    ) -> Result<(), E> {
        if range.is_empty() {
            return Ok(());
        }
        self.try_for_each_interval_overlapping(range, |interval_range, node| {
            f(
                interval_range,
                BorrowedIntervalPlist::new(
                    self,
                    interval_range.start(),
                    node.plist,
                    Some(node.watched_props),
                ),
            )
        })
    }

    fn try_for_each_interval_in_range_raw<E>(
        &self,
        range: CharRange,
        mut f: impl FnMut(CharRange, &[(Value, Value)]) -> Result<(), E>,
    ) -> Result<(), E> {
        if range.is_empty() {
            return Ok(());
        }
        self.try_for_each_interval_overlapping(range, |interval_range, node| {
            let pairs = plist_pairs(node.plist);
            f(interval_range, &pairs)
        })
    }

    pub fn is_empty(&self) -> bool {
        self.intervals.is_empty()
    }

    pub(crate) fn plist_at(&self, pos: CharPos0) -> Option<Vec<(Value, Value)>> {
        let (_, node) = self.find_interval(pos)?;
        Some(plist_pairs(node.plist))
    }

    fn next_interval_boundary_after(&self, pos: CharPos0, end: CharPos0) -> CharPos0 {
        let containing_end = self
            .intervals
            .find_id(pos)
            .map(|(start, id)| self.intervals.interval_end(start, id))
            .or_else(|| self.intervals.first_start_after(pos))
            .unwrap_or(end);
        let next_start = self.intervals.first_start_after(pos).unwrap_or(end);
        containing_end.min(next_start).min(end)
    }

    /// True when `other` has the same boundaries and `eq` plist objects.
    ///
    /// `equal` property values are not enough: write-back must install a new
    /// plist spine. A missing interval on either side is a difference.
    pub(crate) fn same_eq_plist_boundaries(&self, other: &Self, len: usize) -> bool {
        if len == 0 {
            return false;
        }
        let end = CharPos0::new(len);
        let mut pos = CharPos0::ZERO;
        while pos.get() < len {
            match (
                self.interval_plist_at_char_pos(pos),
                other.interval_plist_at_char_pos(pos),
            ) {
                (None, None) => {}
                (Some(left), Some(right)) if left.eq_spine(right) => {}
                _ => return false,
            }
            let left_next = self.next_interval_boundary_after(pos, end);
            let right_next = other.next_interval_boundary_after(pos, end);
            if left_next != right_next {
                return false;
            }
            let next = left_next.max(pos.add_len(CharLen::new(1)));
            if next.get() <= pos.get() {
                return false;
            }
            pos = next;
        }
        true
    }

    /// Compare string text-property intervals the way GNU
    /// `compare_string_intervals` does for `equal-including-properties`.
    ///
    /// Missing intervals are default intervals.  Property names compare by
    /// `eq`, while property values compare by ordinary `equal`.
    pub(crate) fn equal_including_property_values(
        left: Option<&TextPropertyTable>,
        right: Option<&TextPropertyTable>,
        len: usize,
    ) -> bool {
        let end = CharPos0::new(len);
        let mut pos = CharPos0::ZERO;
        while pos.get() < len {
            let left_plist = left
                .and_then(|table| table.plist_at(pos))
                .unwrap_or_default();
            let right_plist = right
                .and_then(|table| table.plist_at(pos))
                .unwrap_or_default();
            if !plists_equal_values_equal(&left_plist, &right_plist) {
                return false;
            }

            let left_next = left
                .map(|table| table.next_interval_boundary_after(pos, end))
                .unwrap_or(end);
            let right_next = right
                .map(|table| table.next_interval_boundary_after(pos, end))
                .unwrap_or(end);
            let next = left_next.min(right_next).max(pos.add_len(CharLen::new(1)));
            pos = next;
        }
        true
    }

    pub fn slice_char_range(&self, range: CharRange) -> TextPropertyTable {
        self.slice_raw(range)
    }

    fn slice_raw(&self, range: CharRange) -> TextPropertyTable {
        if range.is_empty() {
            return TextPropertyTable::new();
        }
        let source_is_current = self.plist_facts_are_current();
        let start = range.start().get();
        let end = range.end().get();
        // GNU `copy_intervals` (src/intervals.c): one interval per source
        // interval overlapping the range, each carrying `copy_properties` -- a
        // `Fcopy_sequence` of the plist -- with the cached flags carried over
        // (they depend only on the plist).  The intervals arrive in order and
        // cover the stored prefix of the slice. The suffix past the tree is
        // implicit, so it needs no additional run.
        //
        // History: this went through plist pairs, `TextPropertyPlistRun`, a
        // second cons walk, a flag re-extraction and a name-summary walk per
        // interval (~500 Ir each; a 50-line kill slices ~170 of them twice).
        let mut runs: Vec<IntervalRun> = Vec::new();
        self.for_each_interval_overlapping(range, |interval_start, node_end, id, node| {
            let new_start = interval_start.max(start) - start;
            let new_end = node_end.min(end) - start;
            if new_start < new_end {
                // Current names cover every source spine. The independent
                // copy cannot inherit a native alias or any pending names.
                let provenance = if source_is_current {
                    PlistProvenance::Native
                } else {
                    self.intervals.plist_provenance(id)
                };
                let mut run = IntervalRun::from_node(
                    CharPos0::new(new_start),
                    node,
                    CharLen::new(new_end - new_start),
                    provenance,
                );
                let copied = copy_plist_value(node.plist);
                if source_is_current {
                    // Copying the complete pairs preserves the known syntax flag.
                    run.plist = copied;
                } else {
                    run.replace_with_copied_plist(copied);
                }
                runs.push(run);
            }
        });
        let mut slice = Self::new();
        if runs.is_empty() {
            return slice;
        }
        #[cfg(test)]
        {
            slice
                .intervals
                .test_counts
                .normalizations
                .set(runs.iter().map(|run| run.normalizations.get()).sum());
            slice
                .intervals
                .test_counts
                .syntax_refreshes
                .set(runs.iter().map(|run| run.syntax_refreshes.get()).sum());
        }
        slice.interval_tree_present = true;
        *slice.property_names.get_mut() = if source_is_current {
            // A conservative source summary also covers the slice.
            self.property_names.borrow().clone()
        } else {
            ConservativePropertyNames::from_runs(&runs)
        };
        // The clip is already contiguous. Preserve its explicit nil runs
        // unless copying cleared every plist, in which case only presence
        // is retained.
        if runs.iter().any(|run| !run.is_empty_plist()) {
            slice.intervals.build_normalized_runs(&runs);
        }
        slice
    }

    pub(crate) fn slice_copy_text_properties_char_range(
        &self,
        range: CharRange,
    ) -> TextPropertyTable {
        self.slice_copy_text_properties_raw(range)
    }

    fn slice_copy_text_properties_raw(&self, range: CharRange) -> TextPropertyTable {
        if range.is_empty() {
            return TextPropertyTable::new();
        }
        let start = range.start().get();
        let end = range.end().get();

        let mut table = TextPropertyTable::new();
        self.for_each_interval_overlapping(range, |interval_start, node_end, _, node| {
            let new_start = interval_start.max(start) - start;
            let new_end = node_end.min(end) - start;
            if new_start >= new_end {
                return;
            }
            for (name, value) in plist_pairs(node.plist) {
                table.put_property_in_char_range(
                    CharRange::new(CharPos0::new(new_start), CharPos0::new(new_end)),
                    name,
                    value,
                );
            }
        });
        table
    }

    /// Append a clipped source range with the exact interval result of
    /// `append_shifted_at_char_offset(&source.slice_char_range(range), offset)`.
    ///
    /// GNU `copy_intervals` clips a source partition, and
    /// `graft_intervals_into_buffer` copies each source plist into the covered
    /// target intervals. Here the clipped run descriptors borrow the original
    /// plists, so the existing graft makes the only spine copy. Raw boundaries,
    /// plist order and duplicate keys, nil gaps, target splits, and predecessor
    /// detachment remain those of the two-step operation.
    ///
    /// The borrow is synchronous and immutable, and the destination requires
    /// exclusive access. No borrowed descriptor or original plist spine escapes;
    /// the destination stores fresh spines with shallow-shared keys/values. There
    /// is no new shared runtime state or assumption of a single mutator.
    /// The caller must hold the source at the same capture point as the legacy
    /// slice, without running Lisp between capture and graft.
    #[inline]
    pub fn append_source_slice_at_char_offset(
        &mut self,
        source: &TextPropertyTable,
        range: CharRange,
        offset: CharLen,
    ) {
        self.append_source_slice_at_char_offset_with_roots(source, range, offset, |_| {});
    }

    /// Publish only freshly grafted plist roots through the enclosing walk's
    /// incremental root owner. The callback must not evaluate Lisp or collect.
    #[doc(hidden)]
    pub fn append_source_slice_at_char_offset_with_roots(
        &mut self,
        source: &TextPropertyTable,
        range: CharRange,
        offset: CharLen,
        new_root: impl FnMut(Value),
    ) {
        let source_is_current = source.plist_facts_are_current();
        let start = range.start().get();
        let end = range.end().get();
        let mut runs = Vec::new();
        if !range.is_empty() {
            source.for_each_interval_overlapping(range, |interval_start, node_end, id, node| {
                let new_start = interval_start.max(start) - start;
                let new_end = node_end.min(end) - start;
                if new_start < new_end {
                    // These temporary runs supply independent graft copies.
                    let provenance = if source_is_current {
                        PlistProvenance::Native
                    } else {
                        source.intervals.plist_provenance(id)
                    };
                    let mut run = IntervalRun::from_node(
                        CharPos0::new(new_start),
                        node,
                        CharLen::new(new_end - new_start),
                        provenance,
                    );
                    // `copy_plist_value` drops a dangling odd key or dotted
                    // tail. A plist with no complete pair therefore becomes
                    // nil in the legacy slice, BEFORE shape normalization.
                    // Other plists stay borrowed and are canonicalized by the
                    // graft's one copy; duplicate complete pairs stay ordered.
                    if !run.plist.is_cons() || !run.plist.cons_cdr().is_cons() {
                        run.replace_with_fresh_plist(Value::NIL);
                    }
                    if !source_is_current {
                        run.refresh_cache();
                    }
                    runs.push(run);
                }
            });
        }
        // In particular, an all-nil slice has no intervals, while nil gaps
        // surrounding a non-nil run survive. Reuse the legacy normalizer so
        // this method neither extends implicit trailing nil text nor merges
        // the source's raw interval boundaries.
        let runs = IntervalTree::normalize_runs_preserving_shape(runs);

        // Append bumps these ticks even when the normalized slice is empty.
        self.bump_mutation_tick();
        self.syntax_prop_tick += 1;
        if runs.iter().any(IntervalRun::has_syntax_prop) {
            if let Ok(mut guard) = self.syntax_prop_ranges.lock() {
                *guard = (0, Vec::new());
            }
        } else {
            self.syntax_ranges_revalidate();
        }
        for run in &runs {
            self.property_names.get_mut().observe_plist(run.plist);
        }
        self.intervals.graft_shifted_runs(&runs, offset, new_root);
        self.note_interval_tree_presence();
    }

    pub fn append_shifted_at_char_offset(&mut self, other: &TextPropertyTable, offset: CharLen) {
        self.append_shifted_raw(other, offset);
    }

    pub fn append_shifted_at_char_pos(&mut self, other: &TextPropertyTable, pos: CharPos0) {
        self.append_shifted_raw(other, CharLen::new(pos.get()));
    }

    /// Publish each newly copied plist, including the re-homed predecessor,
    /// without rewalking the destination interval tree. The callback cannot
    /// run Lisp or collect while this graft is in progress.
    #[doc(hidden)]
    pub fn append_shifted_at_char_offset_with_roots(
        &mut self,
        other: &TextPropertyTable,
        offset: CharLen,
        new_root: impl FnMut(Value),
    ) {
        self.append_shifted_raw_with_roots(other, offset, new_root);
    }

    fn append_shifted_raw(&mut self, other: &TextPropertyTable, offset: CharLen) {
        self.append_shifted_raw_with_roots(other, offset, |_| {});
    }

    fn append_shifted_raw_with_roots(
        &mut self,
        other: &TextPropertyTable,
        offset: CharLen,
        new_root: impl FnMut(Value),
    ) {
        self.bump_mutation_tick();
        self.syntax_prop_tick += 1;
        if other.has_any_syntax_prop_interval() {
            if let Ok(mut guard) = self.syntax_prop_ranges.lock() {
                *guard = (0, Vec::new());
            }
        } else {
            self.syntax_ranges_revalidate();
        }
        // GNU `graft_intervals_into_buffer` (src/intervals.c): the source's
        // intervals are walked ONCE against the target interval under the
        // insertion.  Each source run edge splits the target interval it falls
        // inside (`split_interval_left`, no rebalancing), every covered target
        // interval takes `copy_properties` -- a `Fcopy_sequence` -- of the
        // run's plist, and target boundaries that already lie inside a run
        // survive.  The tree is balanced once afterwards
        // (`buffer_balance_intervals`).
        //
        // This REPLACES the range's properties with the run's plist, preserving
        // the plist ORDER (set, not per-property put which prepends) and NOT
        // merging adjacent intervals, so the insert boundaries that
        // text-property stickiness relies on survive.
        //
        // The grafted buffer intervals never alias the source string's plist
        // cons, and the target interval split at the graft's start re-homes
        // its preceding remainder onto a fresh plist (`copy_properties (under,
        // end_unchanged)`), so a cons already returned to Lisp by
        // `text-properties-at' is detached from the buffer and never mutated
        // in place by a later `put-text-property'.
        //
        // History: this used to split, re-find and re-home PER RUN, each split
        // with a full rebalance climb -- ~3.4K Ir per face run, a third of a
        // 50-line yank in the kill/yank sim window (GNU: ~0.4K per interval).
        let mut runs = other.intervals.runs();
        let source_is_current = other.plist_facts_are_current();
        for run in &mut runs {
            self.property_names.get_mut().observe_plist(run.plist);
            if !source_is_current {
                run.refresh_cache();
            }
        }
        self.intervals.graft_shifted_runs(&runs, offset, new_root);
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn assert_tree_invariants_for_test(&self) {
        self.intervals.assert_invariants_for_test();
    }

    /// `(start, end, plist pairs)` of every interval, empty ones included.
    #[cfg(any(test, feature = "test-support"))]
    pub fn interval_plist_runs_for_test(&self) -> Vec<IntervalPlistRun> {
        self.intervals
            .runs()
            .into_iter()
            .map(|run| (run.start().get(), run.end().get(), plist_pairs(run.plist)))
            .collect()
    }

    pub fn merge_missing_shifted_at_char_offset(
        &mut self,
        other: &TextPropertyTable,
        offset: CharLen,
    ) {
        self.merge_missing_shifted_raw(other, offset);
    }

    fn merge_missing_shifted_raw(&mut self, other: &TextPropertyTable, offset: CharLen) {
        self.bump_mutation_tick();
        self.syntax_prop_tick += 1;
        if other.has_any_syntax_prop_interval() {
            if let Ok(mut guard) = self.syntax_prop_ranges.lock() {
                *guard = (0, Vec::new());
            }
        } else {
            self.syntax_ranges_revalidate();
        }
        let mut target_runs = self.intervals.runs();
        let source_is_current = other.plist_facts_are_current();
        for source in other.intervals.runs() {
            if !source_is_current {
                self.property_names.get_mut().observe_plist(source.plist);
            }
            if source.is_empty_plist() {
                continue;
            }
            let shifted_start = source.start().add_len(offset);
            let shifted_end = source.end().add_len(offset);

            Self::ensure_runs_cover(&mut target_runs, shifted_end);
            Self::split_runs_at(&mut target_runs, shifted_start);
            Self::split_runs_at(&mut target_runs, shifted_end);

            for target in &mut target_runs {
                if target.start() < shifted_end && target.end() > shifted_start {
                    for (name, value) in plist_pairs(source.plist) {
                        if plist_value_get(target.plist, name).is_none() {
                            target.plist = plist_value_prepend_pair(target.plist, name, value);
                        }
                    }
                    target.refresh_cache();
                }
            }
        }
        self.replace_runs_preserving_shape(
            target_runs,
            ReplacementPropertyNames::Include(&other.property_names.borrow()),
        );
        self.note_interval_tree_presence();
    }

    pub fn merge_adjacent_equal_properties_around_char_range(&mut self, range: CharRange) {
        self.merge_adjacent_equal_properties_around(range);
    }

    /// Fuse adjacent intervals with `eq`-equal, non-nil plists whose shared
    /// boundary lies in `[range.start, range.end]` — GNU `merge_interval_left`
    /// applied at the boundaries an edit just created.
    ///
    /// Runs after every inherited-property insert, so it is on the
    /// `self-insert-command` path.  It works on the tree in place, touching
    /// only the intervals whose boundary is inside `range`: O(k log n) for
    /// the k intervals examined.  The algorithm it replaces
    /// ([`Self::merge_adjacent_equal_properties_around_reference_for_test`])
    /// collected every run in the buffer, compared every adjacent pair with
    /// freshly allocated plist vectors, and rebuilt the balanced tree — a
    /// per-keystroke cost proportional to the number of property runs in the
    /// buffer (8% of the Lisp thread on the GUI typing profile of a 258 KB
    /// fontified file).
    fn merge_adjacent_equal_properties_around(&mut self, range: CharRange) {
        self.bump_mutation_tick();
        if range.start() > range.end() {
            return;
        }
        if self.intervals.merge_equal_neighbors_in(range) {
            self.intervals.compact_if_sparse();
        }
    }

    #[doc(hidden)]
    pub fn dump_intervals(&self) -> Vec<PropertyInterval> {
        self.intervals_snapshot()
    }

    #[doc(hidden)]
    pub fn from_dump(intervals: Vec<PropertyInterval>) -> Self {
        Self::from_interval_runs(
            intervals
                .into_iter()
                .filter(|interval| interval.start < interval.end)
                .map(|interval| {
                    IntervalRun::new_in_char_range(
                        CharRange::new(CharPos0::new(interval.start), CharPos0::new(interval.end)),
                        plist_value_from_pairs(&interval.into_plist()),
                    )
                })
                .collect(),
        )
    }

    #[doc(hidden)]
    pub fn for_each_root(&self, mut f: impl FnMut(Value)) {
        self.intervals.live_plists(self.intervals.root, &mut f);
    }
}

#[cfg(any(test, feature = "test-support"))]
impl TextPropertyTable {
    /// Inspections of the live exposed-name cache. A snapshot clone starts
    /// again at zero; readers must borrow the table that ran the scan.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn exposed_name_inspections_for_test(&self) -> usize {
        self.intervals
            .tracked_plists
            .borrow()
            .as_ref()
            .map(|tracked| tracked.names.inspections.get())
            .unwrap_or(0)
    }
}

impl Default for TextPropertyTable {
    fn default() -> Self {
        Self::new()
    }
}

impl GcTrace for TextPropertyTable {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        self.for_each_root(|value| roots.push(value));
    }
}

impl GcTrace for TextPropertyReadView {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        roots.extend(self.runs.iter().map(ObjectIntervalPlistRun::plist));
    }
}

// ---------------------------------------------------------------------------
// Casing insertion: the lower storage transaction and its policy seam
// ---------------------------------------------------------------------------

/// Scratch roots belong to this Lisp mutator and must be restored on its
/// thread, after the prepared table is published or abandoned.
#[derive(Debug)]
#[must_use = "retain casing roots until the prepared table is published or abandoned"]
pub struct CasingPropertyRoots {
    saved: usize,
    mutator: std::marker::PhantomData<*const ()>,
}

impl CasingPropertyRoots {
    pub fn new() -> Self {
        Self {
            saved: save_scratch_gc_roots(),
            mutator: std::marker::PhantomData,
        }
    }

    pub fn root(&self, value: Value) {
        push_scratch_gc_root(value);
    }
}

impl Drop for CasingPropertyRoots {
    fn drop(&mut self) {
        restore_scratch_gc_roots(self.saved);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsertionSite {
    Interior,
    Boundary,
}

#[derive(Debug)]
pub enum InsertionInheritance {
    InteriorStretch,
    Boundary(Vec<(Value, Value)>),
}

#[derive(Clone, Copy, Debug)]
enum BoundaryInheritanceTarget {
    Predecessor,
    Successor,
    Inserted,
}

/// Upper-owned inheritance policy for casing growth.
///
/// The buffer layer resolves sticky/category properties against the
/// evaluator and implements this trait; the storage transaction stays in the
/// value layer so it can mutate the interval tree's private fields after the
/// type moves to neovm-value.
pub trait CasingInsertionPolicy {
    fn same_properties(&self, left: &[(Value, Value)], right: &[(Value, Value)]) -> bool;

    fn inherited(
        &self,
        left: &[(Value, Value)],
        right: &[(Value, Value)],
        site: InsertionSite,
        roots: &CasingPropertyRoots,
    ) -> Result<InsertionInheritance, Flow>;
}

#[cold]
#[inline(never)]
fn invalid_interval_plan() -> Flow {
    signal(
        LispCondition::Error,
        vec![Value::string("Invalid casing interval plan")],
    )
}

impl TextPropertyTable {
    /// No syntax reader runs between the detached casing interval offsets
    /// (GNU intervals.c:1358-1365) and publication. Invalidate these positional
    /// caches once instead of shifting every cached range for every expansion.
    pub fn invalidate_casify_syntax_caches(&mut self) {
        let ranges = self
            .syntax_prop_ranges
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *ranges = (0, Vec::new());
        self.syntax_prop_any
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// Casing calls offset_intervals at the expanded source character, with
    /// positive net growth (insdel.c:1800; intervals.c:1358-1365). Coordinates
    /// refer to physical text, independent of the buffer's narrowed bounds.
    pub fn adjust_for_casify_insertion<P: CasingInsertionPolicy>(
        &mut self,
        pos: CharPos0,
        len: CharLen,
        old_object_len: CharLen,
        context: &P,
        roots: &CasingPropertyRoots,
    ) -> Result<(), Flow> {
        if len.is_empty() || self.is_empty() {
            return Ok(());
        }
        if pos > CharPos0::ZERO.add_len(old_object_len) {
            return Err(invalid_interval_plan());
        }
        self.intervals
            .ensure_cover(CharPos0::ZERO.add_len(old_object_len));
        let located = self.intervals.find_id(pos);
        let site = located.map_or(InsertionSite::Boundary, |(start, _interval)| {
            if pos > start {
                InsertionSite::Interior
            } else {
                InsertionSite::Boundary
            }
        });
        let left = if pos == CharPos0::ZERO {
            Vec::new()
        } else {
            self.plist_at(pos.saturating_sub_len(CharLen::new(1)))
                .unwrap_or_default()
        };
        let right = self.plist_at(pos).unwrap_or_default();
        let inherited = match context.inherited(&left, &right, site, roots)? {
            InsertionInheritance::InteriorStretch => {
                let interval = located
                    .map(|(_, interval)| interval)
                    .ok_or_else(invalid_interval_plan)?;
                // GNU intervals.c:971-978 stretches the original interval;
                // neither its plist identity nor its partition changes.
                self.bump_mutation_tick();
                if let Ok(mut guard) = self.syntax_prop_ranges.lock()
                    && guard.0 == self.syntax_prop_tick + 1
                {
                    for (start, end) in guard.1.iter_mut() {
                        if *start >= pos {
                            *start = start.add_len(len);
                            *end = end.add_len(len);
                        } else if *end > pos {
                            *end = end.add_len(len);
                        }
                    }
                }
                self.intervals.add_length_to_ancestors(
                    Some(interval),
                    isize::try_from(len.get()).map_err(|_| invalid_interval_plan())?,
                );
                return Ok(());
            }
            InsertionInheritance::Boundary(properties) => properties,
        };
        let target = if pos > CharPos0::ZERO && context.same_properties(&left, &inherited) {
            BoundaryInheritanceTarget::Predecessor
        } else if located.is_some() && context.same_properties(&right, &inherited) {
            BoundaryInheritanceTarget::Successor
        } else {
            BoundaryInheritanceTarget::Inserted
        };
        // A forced boundary must split even a property-free interval. The
        // ordinary insert helper may otherwise stretch such an interval.
        if let Some(interval) = self.intervals.split_at(pos) {
            roots.root(self.intervals.nodes[interval].plist);
        }
        self.adjust_for_insert_raw(pos, len);
        if !inherited.is_empty() {
            self.set_properties_for_object_char_len(
                CharRange::from_start_len(pos, len),
                old_object_len.add_len(len),
                inherited,
            );
        }
        let (_, inserted) = self
            .intervals
            .find_id(pos)
            .ok_or_else(invalid_interval_plan)?;
        roots.root(self.intervals.nodes[inserted].plist);
        match target {
            BoundaryInheritanceTarget::Predecessor => {
                // GNU extends the predecessor when its properties match. Do
                // not remove an already-existing equal boundary on the right.
                self.intervals
                    .merge_interval_left(inserted)
                    .ok_or_else(invalid_interval_plan)?;
            }
            BoundaryInheritanceTarget::Successor => {
                // GNU intervals.c:949-958,1380-1417 absorbs into the successor,
                // retaining its plist, including its cons identity.
                let (_, successor) = self
                    .intervals
                    .find_id(pos.add_len(len))
                    .ok_or_else(invalid_interval_plan)?;
                self.intervals.set_node_plist_from_node(inserted, successor);
                self.intervals.merge_into_predecessor(inserted, successor);
            }
            BoundaryInheritanceTarget::Inserted => {}
        }
        self.intervals.compact_if_sparse();
        Ok(())
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
#[path = "text_props/tests/text_props_test.rs"]
mod tests;

#[cfg(test)]
#[path = "text_props/tests/bounded_absent_property_test.rs"]
mod bounded_absent_property_test;

#[cfg(test)]
#[path = "text_props/tests/read_view_test.rs"]
mod read_view_test;

impl PropertyInterval {
    #[inline]
    #[doc(hidden)]
    pub fn key_order(&self) -> &Vec<Value> {
        &self.key_order
    }
}

impl PropertyInterval {
    #[doc(hidden)]
    pub fn from_parts(
        range: CharRange,
        properties: HashMap<Value, Value>,
        key_order: Vec<Value>,
    ) -> Self {
        debug_assert_eq!(
            key_order.len(),
            properties.len(),
            "key_order must cover every property key exactly once"
        );
        debug_assert!(
            key_order
                .iter()
                .all(|key| properties.keys().any(|candidate| eq_value(candidate, key))),
            "key_order must be a permutation of the property keys"
        );
        debug_assert!(
            !key_order
                .iter()
                .enumerate()
                .any(|(index, key)| key_order[..index].iter().any(|seen| eq_value(seen, key))),
            "key_order must not repeat a property key"
        );
        Self {
            start: range.start().get(),
            end: range.end().get(),
            properties,
            key_order,
        }
    }
}

/// VIS read row (lead #1052): the syntax-property cache tick, copied out so
/// the consumer cannot take the Mutex guard and write through the table.  The
/// test-support arm is private; the production arm keeps pub(crate) for this
/// file's own code.
#[cfg(any(test, feature = "test-support"))]
impl TextPropertyTable {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn syntax_prop_ranges_tick(&self) -> u64 {
        self.syntax_prop_ranges
            .lock()
            .map(|guard| guard.0)
            .unwrap_or(0)
    }
}

#[cfg(test)]
pub(crate) mod b13_test_hooks {
    use super::*;
    impl TextPropertyTable {
        pub(crate) fn set_properties_in_char_range(
            &mut self,
            range: CharRange,
            plist: Vec<(Value, Value)>,
        ) {
            self.set_properties_raw(range, plist);
        }

        pub(crate) fn set_properties_raw(&mut self, range: CharRange, plist: Vec<(Value, Value)>) {
            self.bump_mutation_tick();
            self.syntax_prop_tick += 1;
            if plist
                .iter()
                .any(|&(name, _)| Self::name_is_syntax_relevant(name))
            {
                self.syntax_ranges_note_put(range);
            } else {
                self.syntax_ranges_revalidate();
            }
            if range.is_empty() {
                return;
            }
            if plist.is_empty() && self.intervals.is_empty() {
                return;
            }
            for (name, _) in &plist {
                self.property_names.get_mut().observe(*name);
            }

            self.intervals.ensure_cover(range.end());
            self.intervals.split_at(range.start());
            self.intervals.split_at(range.end());

            let mut cursor = range.start();
            let mut first = true;
            while cursor < range.end() {
                let Some((node_start, id)) = self.intervals.find_id(cursor) else {
                    break;
                };
                let node_end = self.intervals.interval_end(node_start, id);
                self.intervals
                    .set_node_plist(id, plist_value_from_pairs(&plist));
                if first {
                    first = false;
                } else {
                    self.intervals.merge_interval_left(id);
                }
                if node_end <= cursor {
                    break;
                }
                cursor = node_end;
            }

            if !plist.is_empty() {
                self.note_interval_tree_presence();
                self.intervals.prune_trailing_empty_intervals();
            }
            self.intervals.compact_if_sparse();
            self.mark_journal_dirty();
        }

        pub(crate) fn raw_plist_at_for_test(&self, pos: CharPos0) -> Option<Value> {
            self.intervals
                .find_id(pos)
                .map(|(_, id)| self.intervals.nodes[id].plist)
        }

        pub(crate) fn append_shifted_reference_for_test(
            &mut self,
            other: &TextPropertyTable,
            offset: CharLen,
        ) {
            self.bump_mutation_tick();
            self.syntax_prop_tick += 1;
            for run in other.intervals.runs() {
                self.property_names.get_mut().observe_plist(run.plist);
                let start = run.start().add_len(offset);
                let end = run.end().add_len(offset);
                if start >= end {
                    continue;
                }
                self.intervals.ensure_cover(end);
                self.intervals.split_at(start);
                self.intervals.split_at(end);
                if !run.is_empty_plist() {
                    self.intervals.rehome_predecessor_plist(start);
                }
                let mut cursor = start;
                while cursor < end {
                    let Some((node_start, id)) = self.intervals.find_id(cursor) else {
                        break;
                    };
                    let node_end = self.intervals.interval_end(node_start, id);
                    let fresh = copy_plist_value(run.plist);
                    self.intervals.set_node_plist(id, fresh);
                    if node_end <= cursor {
                        break;
                    }
                    cursor = node_end;
                }
            }
        }

        pub(crate) fn tree_max_depth_for_test(&self) -> usize {
            self.intervals.max_depth_for_test()
        }

        pub(crate) fn merge_adjacent_equal_properties_around_reference_for_test(
            &mut self,
            range: CharRange,
        ) {
            self.bump_mutation_tick();
            let mut runs = self.intervals.runs();
            let start = range.start();
            let end = range.end();
            if start > end || runs.len() < 2 {
                return;
            }

            loop {
                let mut merged = false;
                let mut idx = 0;
                while idx + 1 < runs.len() {
                    let left_end = runs[idx].end();
                    let right_start = runs[idx + 1].start();
                    if left_end != right_start
                        || runs[idx].plist.is_nil()
                        || !plists_equal_eq(
                            &plist_pairs(runs[idx].plist),
                            &plist_pairs(runs[idx + 1].plist),
                        )
                        || left_end < start
                        || right_start > end
                    {
                        idx += 1;
                        continue;
                    }

                    let right_end = runs[idx + 1].end();
                    runs[idx].set_end(right_end);
                    runs[idx].refresh_cache();
                    runs.remove(idx + 1);
                    merged = true;
                    break;
                }

                if !merged {
                    break;
                }
            }
            let names = ConservativePropertyNames::Empty;
            self.replace_runs_preserving_shape(runs, ReplacementPropertyNames::Include(&names));
        }

        pub(crate) fn debug_interval_bounds(&self) -> Vec<(usize, usize, bool)> {
            self.intervals
                .runs()
                .into_iter()
                .map(|run| (run.start().get(), run.end().get(), run.is_empty_plist()))
                .collect()
        }
    }
    impl IntervalTree {
        pub(crate) fn max_depth_for_test(&self) -> usize {
            fn depth(tree: &IntervalTree, id: Option<IntervalId>) -> usize {
                match id {
                    None => 0,
                    Some(id) => {
                        1 + depth(tree, tree.nodes[id].left).max(depth(tree, tree.nodes[id].right))
                    }
                }
            }
            depth(self, self.root)
        }
    }
}
