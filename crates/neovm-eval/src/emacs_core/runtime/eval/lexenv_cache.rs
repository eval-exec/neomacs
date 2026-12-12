//! The per-Context lexical-environment assq cache.
//!
//! GNU `eval_sub` walks `Vinternal_interpreter_environment` with `Fassq` on
//! every symbol reference; interpreted code pays that walk repeatedly for the
//! same (environment, symbol) pair.  This cache stores the binding cell, or a
//! negative answer, in a direct-mapped table.
//!
//! The two constants `nil` and `t` are a large share of interpreted reads.
//! GNU consults the environment for them too -- a crafted environment binds
//! them, as in `(eval 'nil '((nil . 42)))` -> 42 -- so they are cached like
//! any other symbol, but in slots no dynamic symbol can evict: the last two
//! entries are theirs and a dynamic bucket that hashes onto them folds back
//! into the dynamic range.  The DEFSYM const prefix gives fixed ids to the
//! most common dynamic names, so the old low-bit index could put a hot loop
//! variable in nil's slot: the regex-search row regressed 0.8% when
//! `matches` did exactly that.
//!
//! One slot computation per lookup.  The old shape classified the symbol
//! (constant vs dynamic) inside `find`, then classified it again inside
//! `push`, and remapped the dynamic bucket with a compare+cmov; on the
//! magit-status row that cost +14 instructions on every one of the cache's
//! ~36K calls.  Both call sites now share a single index: one constant range
//! check, one masked hash, one fold, and the fill reuses the result instead
//! of recomputing it.  The interpreter's lookup is out of line so
//! `eval_symbol_by_id` does not carry either half in its own body, and the
//! table keeps its 16-entry shape so `Context`'s pinned layout does not
//! move.

use std::cell::Cell;

use super::{Context, lexical_symbols};
use neovm_value::intern::{NIL_SYM_ID, SymId, T_SYM_ID};
use neovm_value::value::{Value, lexenv_assq, lexenv_assq_indexed};

/// Fourteen dynamic slots followed by the two constant slots.  The table is
/// still sixteen entries, so the field keeps its place in `Context`; a
/// dynamic bucket that hashes onto the constants folds back into 0..14.
const LEXENV_ASSQ_CACHE_CAPACITY: usize = 16;
const LEXENV_ASSQ_CACHE_DYNAMIC_SLOTS: usize = LEXENV_ASSQ_CACHE_CAPACITY - LexenvConstant::COUNT;

#[derive(Clone, Copy, Debug)]
struct LexenvAssqCacheEntry {
    lexenv_bits: usize,
    symbol: SymId,
    /// How many `maybe_quit` calls GNU `Fassq`'s `FOR_EACH_TAIL` stepper
    /// makes before answering this lookup (src/lisp.h:5886-5889).
    /// `gnu_assq_quit_polls` derives it from the walk the fill performed, so
    /// a cache hit replays the same quit cadence without walking.
    quit_polls: u8,
    /// The `(symbol . value)` cell this environment binds the symbol to, or
    /// `nil` for "this environment binds it nowhere".  A binding cell is
    /// always a cons, so `nil` cannot be confused for one.
    cell: Value,
}

/// The two Lisp constants whose `SymId` is a fixed seed.  A crafted lexical
/// environment can bind them, so they cannot bypass the assq cache; they do
/// get dedicated cache slots, out of reach of the dynamic symbol population.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LexenvConstant {
    Nil,
    T,
}

impl LexenvConstant {
    /// Number of leading cache entries owned by constants.
    #[doc(hidden)]
    pub const COUNT: usize = 2;

    #[inline]
    #[doc(hidden)]
    pub fn from_sym_id(sym_id: SymId) -> Option<Self> {
        // The constant ids are the first seeds.  One unsigned range check is
        // the whole dynamic-symbol rejection: the fast path runs once per
        // interpreted symbol read, so classification stays one compare.
        if sym_id.to_raw() >= Self::COUNT as u32 {
            return None;
        }
        if sym_id == NIL_SYM_ID {
            Some(Self::Nil)
        } else if sym_id == T_SYM_ID {
            Some(Self::T)
        } else {
            None
        }
    }

    #[inline]
    #[doc(hidden)]
    pub const fn slot(self) -> usize {
        match self {
            Self::Nil => LEXENV_ASSQ_CACHE_DYNAMIC_SLOTS,
            Self::T => LEXENV_ASSQ_CACHE_DYNAMIC_SLOTS + 1,
        }
    }

    #[cfg(test)]
    #[inline]
    #[doc(hidden)]
    pub const fn symbol(self) -> SymId {
        match self {
            Self::Nil => NIL_SYM_ID,
            Self::T => T_SYM_ID,
        }
    }
}

// The constant slots are the table's last two entries, the dynamic slots are
// the range below them, and the seed ids the range check assumes are the two
// constants.
const _: () = {
    assert!(LexenvConstant::COUNT == 2);
    assert!(LexenvConstant::Nil.slot() >= LEXENV_ASSQ_CACHE_DYNAMIC_SLOTS);
    assert!(LexenvConstant::T.slot() >= LEXENV_ASSQ_CACHE_DYNAMIC_SLOTS);
    assert!(LexenvConstant::Nil.slot() < LEXENV_ASSQ_CACHE_CAPACITY);
    assert!(LexenvConstant::T.slot() < LEXENV_ASSQ_CACHE_CAPACITY);
    assert!(LexenvConstant::Nil.slot() != LexenvConstant::T.slot());
    assert!(LexenvConstant::T.slot() + 1 == LEXENV_ASSQ_CACHE_CAPACITY);
    assert!(NIL_SYM_ID.to_raw() < LexenvConstant::COUNT as u32);
    assert!(T_SYM_ID.to_raw() < LexenvConstant::COUNT as u32);
    assert!(LEXENV_ASSQ_CACHE_CAPACITY & (LEXENV_ASSQ_CACHE_CAPACITY - 1) == 0);
    assert!(LEXENV_ASSQ_CACHE_CAPACITY == LexenvConstant::COUNT + LEXENV_ASSQ_CACHE_DYNAMIC_SLOTS);
};

/// Cache index for one (environment, symbol) pair, computed once per lookup.
///
/// A constant owns one of the table's last two cells; a dynamic symbol's hash
/// bucket folds onto the fourteen cells below them, so no dynamic symbol can
/// evict a constant's cached answer.  Same rotate/xor/multiply mix as before:
/// one mask, one fold, no second classification and no recomputation in the
/// fill.
#[inline]
fn lexenv_assq_slot(lexenv_bits: usize, sym_id: SymId) -> usize {
    if let Some(constant) = LexenvConstant::from_sym_id(sym_id) {
        return constant.slot();
    }
    let mixed = lexenv_bits.rotate_left(7) ^ (sym_id.to_raw() as usize).wrapping_mul(0x9E37_79B1);
    let bucket = mixed & (LEXENV_ASSQ_CACHE_CAPACITY - 1);
    if bucket < LEXENV_ASSQ_CACHE_DYNAMIC_SLOTS {
        bucket
    } else {
        bucket - LEXENV_ASSQ_CACHE_DYNAMIC_SLOTS
    }
}

pub(crate) struct LexenvAssqCache {
    entries: [Cell<Option<LexenvAssqCacheEntry>>; LEXENV_ASSQ_CACHE_CAPACITY],
}

impl Default for LexenvAssqCache {
    fn default() -> Self {
        Self {
            entries: std::array::from_fn(|_| Cell::new(None)),
        }
    }
}

impl LexenvAssqCache {
    #[inline]
    #[doc(hidden)]
    pub fn find_at(&self, index: usize, lexenv_bits: usize, sym_id: SymId) -> Option<(Value, u8)> {
        let entry = self.entries[index].get()?;
        (entry.lexenv_bits == lexenv_bits && entry.symbol == sym_id)
            .then_some((entry.cell, entry.quit_polls))
    }

    #[inline]
    #[doc(hidden)]
    fn push_at(&self, index: usize, entry: LexenvAssqCacheEntry) {
        self.entries[index].set(Some(entry));
    }

    #[inline]
    #[doc(hidden)]
    pub fn clear(&self) {
        for entry in &self.entries {
            entry.set(None);
        }
    }
}

impl Context {
    #[doc(hidden)]
    pub fn lexenv_assq_cached_in(&self, lexenv: Value, sym_id: SymId) -> Option<Value> {
        self.lexenv_assq_cached_with_polls(lexenv, sym_id).0
    }

    /// [`Self::lexenv_assq_cached_in`] with the binding cell and GNU
    /// `FOR_EACH_TAIL`'s poll count for this lookup.
    #[doc(hidden)]
    pub fn lexenv_assq_cached_with_polls(
        &self,
        lexenv: Value,
        sym_id: SymId,
    ) -> (Option<Value>, u8) {
        let lexenv_bits = lexenv.bits();
        let index = lexenv_assq_slot(lexenv_bits, sym_id);
        if let Some((cell, polls)) = self.lexenv_assq_cache.find_at(index, lexenv_bits, sym_id) {
            // `nil` is not a binding cell -- `lexenv_assq` only ever returns a
            // cons -- so it is free to record the other answer: this
            // environment has no binding for this symbol.  Absence is the
            // common answer and used to be the one nobody remembered.  Every
            // reference to a dynamically-bound variable in interpreted code
            // walks the environment to its end and finds nothing, and then
            // the next reference to the same variable walks it again; that
            // walk was 130M of the 208M a magit-status run spent resolving
            // symbols.
            return ((!cell.is_nil()).then_some(cell), polls);
        }
        self.lexenv_assq_cached_fill(lexenv, lexenv_bits, sym_id, index)
    }

    /// Walk the environment once and record the answer in the slot the caller
    /// already computed.  Kept out of line: the walk is the long tail, and
    /// neither lookup entry point should carry it. The walk also records the
    /// GNU quit-poll count, so a later hit replays the cadence without it.
    #[inline(never)]
    #[doc(hidden)]
    pub fn lexenv_assq_cached_fill(
        &self,
        lexenv: Value,
        lexenv_bits: usize,
        sym_id: SymId,
        index: usize,
    ) -> (Option<Value>, u8) {
        let (cell, examined) = if self.symbols_with_pos_enabled {
            lexical_symbols::assq_indexed(lexenv, sym_id)
        } else {
            lexenv_assq_indexed(lexenv, sym_id)
        };
        let matched = if cell.is_some() { examined } else { 0 };
        let polls = u8::try_from(neovm_value::value::gnu_assq_quit_polls(matched, examined))
            .unwrap_or(u8::MAX);
        self.lexenv_assq_cache.push_at(
            index,
            LexenvAssqCacheEntry {
                lexenv_bits,
                symbol: sym_id,
                quit_polls: polls,
                cell: cell.unwrap_or(Value::NIL),
            },
        );
        (cell, polls)
    }

    /// Fast evaluation of the bare `nil` atom (GNU `eval_sub(Qnil)`).
    ///
    /// - When `self.lexical_binding()`, probes `LexenvConstant::Nil`'s
    ///   dedicated unevictable cache slot (`slot 14`, asserted disjoint from
    ///   dynamic slots `0..14` above): a lexical binding cons (e.g. a crafted
    ///   `(eval form '((nil . val)))`) returns its current `cdr` inline; a
    ///   negative hit (`cell == nil`) falls through directly to the dynamic
    ///   value; a miss populates slot 14 out of line.
    /// - For the dynamic value, `NIL_SYM_ID` is `SymId(0)` (page 0, slot 0), so
    ///   reading its plain cell directly answers `Value::NIL` (or any dynamic
    ///   specbinding such as `(lambda (nil) nil)`) with zero `eval_symbol_by_id`
    ///   or `find_symbol_value_by_id` calls, falling back out of line only if
    ///   the cell is non-plain or unbound.
    #[inline(always)]
    pub(crate) fn eval_nil_constant_fast(&self) -> Value {
        self.eval_nil_constant_fast_with_polls().0
    }

    /// [`Self::eval_nil_constant_fast`] with GNU `eval_sub(Qnil)`'s
    /// `FOR_EACH_TAIL` poll count. `nil` is a symbol, so GNU walks the lexical
    /// environment for it exactly as for any other symbol.
    #[inline(always)]
    pub(crate) fn eval_nil_constant_fast_with_polls(&self) -> (Value, u8) {
        if self.lexical_binding() {
            let lexenv_bits = self.lexenv.bits();
            const NIL_SLOT: usize = LexenvConstant::Nil.slot();
            if let Some((cell, polls)) =
                self.lexenv_assq_cache
                    .find_at(NIL_SLOT, lexenv_bits, NIL_SYM_ID)
            {
                let value = if cell.is_nil() {
                    self.eval_nil_constant_without_lexenv()
                } else {
                    // SAFETY: `LexenvAssqCache` stores `Value::NIL` on miss or
                    // a binding cons returned by `lexenv_assq` /
                    // `lexical_symbols::assq`.
                    unsafe { cell.cons_cdr_unchecked() }
                };
                return (value, polls);
            }
            let (cell, polls) = self.eval_nil_constant_lexenv_miss(lexenv_bits);
            let value = match cell {
                // SAFETY: the fill's `Some` is that same binding cons.
                Some(cell) => unsafe { cell.cons_cdr_unchecked() },
                None => self.eval_nil_constant_without_lexenv(),
            };
            return (value, polls);
        }
        (self.eval_nil_constant_without_lexenv(), 0)
    }

    #[inline(always)]
    fn eval_nil_constant_without_lexenv(&self) -> Value {
        if let Some(sym) = self.obarray.get_by_id(NIL_SYM_ID)
            && let Some(val) = sym.plain_value()
            && !val.is_unbound()
        {
            return val;
        }
        self.eval_nil_constant_dynamic_slow()
    }

    #[cold]
    #[inline(never)]
    fn eval_nil_constant_lexenv_miss(&self, lexenv_bits: usize) -> (Option<Value>, u8) {
        const NIL_SLOT: usize = LexenvConstant::Nil.slot();
        self.lexenv_assq_cached_fill(self.lexenv, lexenv_bits, NIL_SYM_ID, NIL_SLOT)
    }

    #[cold]
    #[inline(never)]
    fn eval_nil_constant_dynamic_slow(&self) -> Value {
        match self.find_symbol_value_by_id(NIL_SYM_ID) {
            Ok(super::SymbolValueLookup::Bound(val)) => val,
            _ => Value::NIL,
        }
    }

    /// The interpreter's symbol read path.
    ///
    /// Out of line: `eval_symbol_by_id` is instruction-size gated, and the
    /// constant-slot handling that used to sit in its body is one range check
    /// here instead of an inline branch plus a second classification in the
    /// generic cache.
    #[inline(never)]
    #[doc(hidden)]
    pub fn lexenv_lookup_cached_in(&self, lexenv: Value, sym_id: SymId) -> Option<Value> {
        self.lexenv_lookup_cached_with_polls(lexenv, sym_id).0
    }

    /// [`Self::lexenv_lookup_cached_in`] with GNU `FOR_EACH_TAIL`'s poll
    /// count for this lookup.
    #[inline(never)]
    #[doc(hidden)]
    pub fn lexenv_lookup_cached_with_polls(
        &self,
        lexenv: Value,
        sym_id: SymId,
    ) -> (Option<Value>, u8) {
        let lexenv_bits = lexenv.bits();
        let index = lexenv_assq_slot(lexenv_bits, sym_id);
        if let Some((cell, polls)) = self.lexenv_assq_cache.find_at(index, lexenv_bits, sym_id) {
            let value = if cell.is_nil() {
                None
            } else {
                // SAFETY: the slot stores NIL or a binding cons. `lexenv_assq`
                // and `lexical_symbols::assq` return only a cons, and a miss
                // is stored as NIL. This arm is the non-nil case.
                Some(unsafe { cell.cons_cdr_unchecked() })
            };
            return (value, polls);
        }
        let (cell, polls) = self.lexenv_assq_cached_fill(lexenv, lexenv_bits, sym_id, index);
        let value = cell.map(|cell| {
            // SAFETY: `Some` from the fill is that same binding cons.
            unsafe { cell.cons_cdr_unchecked() }
        });
        (value, polls)
    }
}

#[cfg(test)]
#[path = "tests/lexenv_cache_partition_test.rs"]
mod tests;
