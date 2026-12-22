//! Plist primitives owned by the moving symbol layer.
//!
//! The `Obarray` property accessors and the cons-list walks they need travel
//! with the symbol module into neovm-value. The Lisp-command layer in
//! `plist` (moved next to this module with the stage-3 split, C10) keeps the
//! public `plist-get`/`plist-put`/`plist-member` surface and re-exports
//! these primitives. Bodies and inline hints are unchanged.
//!
//! Scratch GC roots stay in the evaluator: the value layer's typed
//! `scratch_bridge` hooks are the only route used here, so this module names
//! no evaluator item.

use crate::error::LispCondition;
use crate::error::{Flow, signal};
use crate::intern::{SymId, intern};
use crate::value::scratch_bridge::{
    push_scratch_gc_root, restore_scratch_gc_roots, save_scratch_gc_roots,
};
use crate::value::{Value, eq_value, eq_value_swp};

use super::{Obarray, SymbolPlistSnapshot, SymbolPropertyRevision, store_runtime_plist_head};

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static SYMBOL_WITH_POS_PLIST_COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PLIST_GET_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-support"))]
fn note_symbol_with_pos_plist_comparison() {
    SYMBOL_WITH_POS_PLIST_COMPARISONS.with(|count| count.set(count.get() + 1));
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub(crate) fn reset_symbol_with_pos_plist_comparisons() {
    SYMBOL_WITH_POS_PLIST_COMPARISONS.with(|count| count.set(0));
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn symbol_with_pos_plist_comparisons() -> usize {
    SYMBOL_WITH_POS_PLIST_COMPARISONS.with(std::cell::Cell::get)
}

#[cfg(any(test, feature = "test-support"))]
fn note_plist_get_walk() {
    PLIST_GET_WALKS.with(|count| count.set(count.get() + 1));
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub(crate) fn reset_plist_get_walks() {
    PLIST_GET_WALKS.with(|count| count.set(0));
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn plist_get_walks() -> usize {
    PLIST_GET_WALKS.with(std::cell::Cell::get)
}

/// Compile-time key-comparison policy for a plist walk.
///
/// GNU's ordinary `plist_get` is an identity-only loop. Position-symbol
/// transparency is a separate runtime mode; selecting a monomorphized policy
/// before walking keeps that mode check out of every plist entry comparison.
trait PlistKeyComparison {
    fn matches<const OBSERVE: bool>(left: &Value, right: &Value) -> bool;
}

struct ExactIdentity;

impl PlistKeyComparison for ExactIdentity {
    #[inline]
    fn matches<const OBSERVE: bool>(left: &Value, right: &Value) -> bool {
        eq_value(left, right)
    }
}

struct SymbolWithPositionTransparent;

impl PlistKeyComparison for SymbolWithPositionTransparent {
    #[inline]
    fn matches<const OBSERVE: bool>(left: &Value, right: &Value) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        note_symbol_with_pos_plist_comparison();
        compare_swp::<OBSERVE>(left, right, true)
    }
}

/// Plist walks make no Lisp callbacks, so an inactive scope stays inactive
/// through both the cons traversal and its comparisons. Other mutators'
/// captures do not include this thread's reads. Preserve the existing
/// observing comparator whenever this mutator's capture is active.
#[inline(always)]
fn compare_swp<const OBSERVE: bool>(
    left: &Value,
    right: &Value,
    symbols_with_pos_enabled: bool,
) -> bool {
    if OBSERVE {
        return eq_value_swp(left, right, symbols_with_pos_enabled);
    }
    if left.bits() == right.bits() {
        return true;
    }
    if !symbols_with_pos_enabled {
        return false;
    }
    let left = left.as_symbol_with_pos_sym_unobserved().unwrap_or(*left);
    let right = right.as_symbol_with_pos_sym_unobserved().unwrap_or(*right);
    left.bits() == right.bits()
}

fn plist_entry(prop: Value, value: Value, tail: Value) -> Value {
    let saved = save_scratch_gc_roots();
    push_scratch_gc_root(prop);
    push_scratch_gc_root(value);
    push_scratch_gc_root(tail);

    let value_cell = Value::cons(value, tail);
    push_scratch_gc_root(value_cell);
    let entry = Value::cons(prop, value_cell);

    restore_scratch_gc_roots(saved);
    entry
}

/// GNU `FOR_EACH_TAIL_INTERNAL`'s Brent cycle state (lisp.h), for plist
/// walks that must signal `circular-list` like GNU's `FOR_EACH_TAIL`: the
/// same tail after the same number of steps. `q` is GNU's `unsigned short`
/// (it keeps the low 16 bits of `max` and wraps); a wider counter stops the
/// tortoise once `max` reaches 2^17 and never finds a late cycle.
#[doc(hidden)]
pub struct TailCycleCheck {
    tortoise: Value,
    max: i64,
    n: i64,
    q: u16,
}

impl TailCycleCheck {
    #[inline]
    #[doc(hidden)]
    pub fn new(list: Value) -> Self {
        Self {
            tortoise: list,
            max: 2,
            n: 0,
            q: 2,
        }
    }

    /// The current tortoise, for walks that call Lisp between steps and must
    /// keep it rooted (it is compared by identity).
    #[inline]
    #[doc(hidden)]
    pub fn tortoise(&self) -> Value {
        self.tortoise
    }

    /// The macro's step after the walk advanced to `tail`: returns `tail`
    /// when it closes a cycle (the object GNU signals with).
    #[inline]
    #[doc(hidden)]
    pub fn step(&mut self, tail: Value) -> Option<Value> {
        if !tail.is_cons() {
            return None;
        }
        self.q = self.q.wrapping_sub(1);
        if self.q == 0 {
            self.n -= 1;
            if self.n <= 0 {
                self.max = self.max.saturating_mul(2);
                self.q = self.max as u16;
                self.n = self.max >> u16::BITS;
                self.tortoise = tail;
                return None;
            }
        }
        (tail.bits() == self.tortoise.bits()).then_some(tail)
    }
}

#[doc(hidden)]
pub struct SafeTailGuard {
    tortoise: Value,
    power: usize,
    distance: usize,
}

impl SafeTailGuard {
    #[doc(hidden)]
    pub fn new(tail: Value) -> Self {
        Self {
            tortoise: tail,
            power: 1,
            distance: 0,
        }
    }

    /// Mirrors GNU's `FOR_EACH_TAIL_SAFE` cycle arm: after the caller
    /// advances to the next tail, return true if a cycle was found.
    #[doc(hidden)]
    pub fn found_cycle_after_advance(&mut self, tail: Value) -> bool {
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

/// Walk `plist` looking for `prop`. Returns the associated value or None.
/// Matches GNU `Fplist_get` when keys compare by eq.
pub fn plist_get(plist: Value, prop: &Value) -> Option<Value> {
    #[cfg(any(test, feature = "test-support"))]
    note_plist_get_walk();
    plist_get_select::<ExactIdentity>(plist, prop)
}

/// Maximum key-value pairs walked on the fast plain `plist-get` path before
/// delegating to the tortoise-and-hare slow path. Short acyclic plists (e.g.
/// symbol plists and Org element property lists) avoid all cycle-guard
/// bookkeeping per pair while long or cyclic plists preserve exact GNU
/// semantics.
const PLIST_SCAN_BUDGET: usize = 64;

/// Walk `plist` looking for `prop`, using GNU's symbol-with-position aware
/// `EQ` semantics when `symbols_with_pos_enabled` is true.
#[inline(never)]
pub fn plist_get_swp(plist: Value, prop: &Value, symbols_with_pos_enabled: bool) -> Option<Value> {
    if !symbols_with_pos_enabled && !crate::tagged::collection_reads::reads_need_observation() {
        #[cfg(any(test, feature = "test-support"))]
        note_plist_get_walk();
        let prop_bits = prop.bits();
        let mut tail = plist;
        let mut budget = PLIST_SCAN_BUDGET;
        while budget != 0 {
            if !tail.is_cons() {
                return None;
            }
            // SAFETY: `tail.is_cons()` just succeeded and this walk is unobserved.
            let key = unsafe { tail.cons_car_unobserved_unchecked() };
            // SAFETY: `tail` is still that cons.
            let rest = unsafe { tail.cons_cdr_unobserved_unchecked() };
            if !rest.is_cons() {
                return None;
            }
            if key.bits() == prop_bits {
                // SAFETY: `rest.is_cons()` just succeeded.
                return Some(unsafe { rest.cons_car_unobserved_unchecked() });
            }
            // SAFETY: `rest` is still that cons.
            tail = unsafe { rest.cons_cdr_unobserved_unchecked() };
            budget -= 1;
        }
        return plist_get_swp_slow(tail, prop, false, false);
    }
    plist_get_swp_slow(plist, prop, symbols_with_pos_enabled, true)
}

#[cold]
#[inline(never)]
fn plist_get_swp_slow(
    plist: Value,
    prop: &Value,
    symbols_with_pos_enabled: bool,
    record_walk: bool,
) -> Option<Value> {
    #[cfg(not(any(test, feature = "test-support")))]
    let _ = record_walk;
    #[cfg(any(test, feature = "test-support"))]
    if record_walk {
        note_plist_get_walk();
    }
    if symbols_with_pos_enabled {
        plist_get_select::<SymbolWithPositionTransparent>(plist, prop)
    } else {
        plist_get_select::<ExactIdentity>(plist, prop)
    }
}

#[inline]
fn plist_get_select<Comparison: PlistKeyComparison>(plist: Value, prop: &Value) -> Option<Value> {
    if !crate::tagged::collection_reads::reads_need_observation() {
        plist_get_with::<Comparison, false>(plist, prop)
    } else {
        plist_get_with::<Comparison, true>(plist, prop)
    }
}

/// Car of a plist cell the caller has proved is a cons.
///
/// # Safety
///
/// `cell.is_cons()` is true. When `OBSERVE` is false the caller is also in
/// an unobserved walk, same as [`Value::cons_car_unobserved`].
#[inline(always)]
unsafe fn read_car<const OBSERVE: bool>(cell: Value) -> Value {
    if OBSERVE {
        // SAFETY: caller proved `cell.is_cons()`.
        unsafe { cell.cons_car_unchecked() }
    } else {
        // SAFETY: caller proved `cell.is_cons()`, and this walk is unobserved.
        unsafe { cell.cons_car_unobserved_unchecked() }
    }
}

/// Cdr of a plist cell the caller has proved is a cons.
///
/// # Safety
///
/// Same as [`read_car`].
#[inline(always)]
unsafe fn read_cdr<const OBSERVE: bool>(cell: Value) -> Value {
    if OBSERVE {
        // SAFETY: caller proved `cell.is_cons()`.
        unsafe { cell.cons_cdr_unchecked() }
    } else {
        // SAFETY: caller proved `cell.is_cons()`, and this walk is unobserved.
        unsafe { cell.cons_cdr_unobserved_unchecked() }
    }
}

#[inline]
fn plist_get_with<Comparison: PlistKeyComparison, const OBSERVE: bool>(
    plist: Value,
    prop: &Value,
) -> Option<Value> {
    let mut tail = plist;
    let mut safe_tail = SafeTailGuard::new(tail);
    while tail.is_cons() {
        // SAFETY: `tail.is_cons()` just succeeded.
        let key = unsafe { read_car::<OBSERVE>(tail) };
        // SAFETY: `tail` is still that cons.
        let rest = unsafe { read_cdr::<OBSERVE>(tail) };
        if !rest.is_cons() {
            return None;
        }
        if Comparison::matches::<OBSERVE>(&key, prop) {
            // SAFETY: `rest.is_cons()` just succeeded.
            return Some(unsafe { read_car::<OBSERVE>(rest) });
        }
        // SAFETY: `rest` is still that cons.
        tail = unsafe { read_cdr::<OBSERVE>(rest) };
        if safe_tail.found_cycle_after_advance(tail) {
            return None;
        }
    }
    None
}

/// Put `value` under `prop` in `plist`. If `prop` is already in the list,
/// mutate the existing value cell in place (matching GNU `Fplist_put`).
/// Otherwise append `(prop value)` to the end of the list (also matching
/// GNU, which walks to the tail and splices). Returns `(new_plist, changed)`
/// where `changed` indicates whether the effective binding changed (for
/// modification-tick bookkeeping).
///
/// On a malformed plist (walk runs off a non-cons non-nil tail), signals
/// `wrong-type-argument plistp plist`. Matches GNU `Fplist_put`
/// (`fns.c:2703-2727`).
pub fn plist_put(plist: Value, prop: Value, value: Value) -> Result<(Value, bool), Flow> {
    plist_put_swp(plist, prop, value, false)
}

/// `plist_put` variant whose key comparison mirrors GNU `EQ` while
/// `symbols-with-pos-enabled` is non-nil.
pub fn plist_put_swp(
    plist: Value,
    prop: Value,
    value: Value,
    symbols_with_pos_enabled: bool,
) -> Result<(Value, bool), Flow> {
    if !crate::tagged::collection_reads::reads_need_observation() {
        plist_put_walk::<false>(plist, prop, value, symbols_with_pos_enabled)
    } else {
        plist_put_walk::<true>(plist, prop, value, symbols_with_pos_enabled)
    }
}

#[inline]
fn plist_put_walk<const OBSERVE: bool>(
    plist: Value,
    prop: Value,
    value: Value,
    symbols_with_pos_enabled: bool,
) -> Result<(Value, bool), Flow> {
    // Empty plist: create a fresh two-element list.
    if !plist.is_cons() {
        if !plist.is_nil() {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("plistp"), plist],
            ));
        }
        let changed = !value.is_nil();
        return Ok((plist_entry(prop, value, Value::NIL), changed));
    }
    let mut tail = plist;
    let mut last_value_cell: Option<Value> = None;
    let mut cycle = TailCycleCheck::new(plist);
    loop {
        if !tail.is_cons() {
            // End of walk. If it's nil, append. If not, malformed plist.
            if !tail.is_nil() {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("plistp"), plist],
                ));
            }
            // Append (prop value) to the tail of `plist`.
            let new_tail = plist_entry(prop, value, Value::NIL);
            if let Some(lvc) = last_value_cell {
                lvc.set_cdr(new_tail);
            }
            return Ok((plist, !value.is_nil()));
        }
        // SAFETY: the `!tail.is_cons()` arm returned above.
        let key = unsafe { read_car::<OBSERVE>(tail) };
        // SAFETY: `tail` is still that cons.
        let rest = unsafe { read_cdr::<OBSERVE>(tail) };
        if !rest.is_cons() {
            // Odd-length plist (non-cons tail after key). Signal as malformed.
            if !rest.is_nil() {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("plistp"), plist],
                ));
            }
            // rest is nil — odd-length plist. GNU treats as malformed too — signal.
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("plistp"), plist],
            ));
        }
        if compare_swp::<OBSERVE>(&key, &prop, symbols_with_pos_enabled) {
            let changed = !compare_swp::<OBSERVE>(
                // SAFETY: `rest.is_cons()` just succeeded.
                &unsafe { read_car::<OBSERVE>(rest) },
                &value,
                symbols_with_pos_enabled,
            );
            rest.set_car(value);
            return Ok((plist, changed));
        }
        last_value_cell = Some(rest);
        // SAFETY: `rest` is still that cons.
        tail = unsafe { read_cdr::<OBSERVE>(rest) };
        // GNU plist_put walks with FOR_EACH_TAIL: a circular plist signals.
        if let Some(cycle_tail) = cycle.step(tail) {
            return Err(signal(LispCondition::CircularList, vec![cycle_tail]));
        }
    }
}

impl Obarray {
    /// Get a property from the symbol's plist by identity.
    pub fn get_property_id(&self, symbol: SymId, prop: SymId) -> Option<Value> {
        match self.symbol_plist_snapshot_id(symbol) {
            SymbolPlistSnapshot::NoEntries => None,
            SymbolPlistSnapshot::Entries(plist) => plist_get(plist, &Value::from_sym_id(prop)),
        }
    }

    /// Set a property on the symbol's plist.
    ///
    /// Returns `Err(Flow)` if the existing plist is malformed (non-cons non-nil),
    /// matching GNU `Fput` / `Fplist_put` semantics.
    pub fn put_property(&mut self, name: &str, prop: &str, value: Value) -> Result<(), Flow> {
        let symbol = intern(name);
        self.mark_global_member(symbol);
        let sym = self.ensure_slot(symbol);
        let (new_plist, _changed) =
            plist_put(sym.plist.get(), Value::from_sym_id(intern(prop)), value)?;
        store_runtime_plist_head(sym, new_plist);
        SymbolPropertyRevision::changed(symbol);
        Ok(())
    }

    /// Set a property on the symbol's plist by identity.
    ///
    /// Returns `Err(Flow)` if the existing plist is malformed (non-cons non-nil),
    /// matching GNU `Fput` / `Fplist_put` semantics.
    pub fn put_property_id(
        &mut self,
        symbol: SymId,
        prop: SymId,
        value: Value,
    ) -> Result<(), Flow> {
        self.ensure_global_member_if_canonical(symbol);
        let sym = self.ensure_slot(symbol);
        let (new_plist, _changed) = plist_put(sym.plist.get(), Value::from_sym_id(prop), value)?;
        store_runtime_plist_head(sym, new_plist);
        SymbolPropertyRevision::changed(symbol);
        Ok(())
    }
}

#[cfg(test)]
mod plist_fast_path_tests {
    use super::*;

    #[test]
    fn plist_get_swp_short_long_cyclic_improper_and_swp() {
        // Short plist hit and miss.
        let k1 = Value::symbol("plist-fp-k1");
        let k2 = Value::symbol("plist-fp-k2");
        let missing = Value::symbol("plist-fp-missing");
        let short = Value::list(vec![k1, Value::fixnum(10), k2, Value::fixnum(20)]);
        assert_eq!(plist_get_swp(short, &k1, false), Some(Value::fixnum(10)));
        assert_eq!(plist_get_swp(short, &k2, false), Some(Value::fixnum(20)));
        assert_eq!(plist_get_swp(short, &missing, false), None);

        // Long plist exceeding `PLIST_SCAN_BUDGET` (64 pairs -> 80 pairs).
        let mut items = Vec::with_capacity(160);
        let mut target_key = Value::NIL;
        for i in 0..80usize {
            let sym = Value::from_sym_id(intern(&format!("plist-fp-long-{i}")));
            if i == 75 {
                target_key = sym;
            }
            items.push(sym);
            items.push(Value::fixnum(i as i64));
        }
        let long = Value::list(items);
        assert_eq!(
            plist_get_swp(long, &target_key, false),
            Some(Value::fixnum(75))
        );
        assert_eq!(plist_get_swp(long, &missing, false), None);

        // Short cyclic plist terminates and returns None for missing keys.
        let c_val = Value::cons(Value::fixnum(1), Value::NIL);
        let c_head = Value::cons(k1, c_val);
        c_val.set_cdr(c_head);
        assert_eq!(plist_get_swp(c_head, &k1, false), Some(Value::fixnum(1)));
        assert_eq!(plist_get_swp(c_head, &missing, false), None);

        // Odd-length / improper plist returns None without panicking.
        let odd = Value::list(vec![k1, Value::fixnum(1), k2]);
        assert_eq!(plist_get_swp(odd, &k2, false), None);
        let improper = Value::cons(k1, Value::fixnum(7));
        assert_eq!(plist_get_swp(improper, &k1, false), None);

        // `symbols-with-pos-enabled` transparent matching.
        let swp_sym = unsafe {
            crate::tagged::gc::with_tagged_heap(|heap| {
                heap.alloc_symbol_with_pos(k1, Value::fixnum(42))
            })
        };
        let swp_plist = Value::list(vec![swp_sym, Value::fixnum(99)]);
        assert_eq!(plist_get_swp(swp_plist, &k1, false), None);
        assert_eq!(plist_get_swp(swp_plist, &k1, true), Some(Value::fixnum(99)));
    }
}
