//! `Context`-owned side-table cache and Option A live cons-mutation guard for ITU.
//!
//! Stores compiled hidden `ByteCodeFunction`s and their [`ItuFrameMap`]s keyed by
//! `(body_bits, arglist_bits, binding_mode)` without modifying `LambdaObj` or
//! cons-cell layout.
//!
//! - Heat table: unrooted, capped at [`MAX_HEAT_ENTRIES`] (65,536).
//! - Refused table: unrooted, capped at [`MAX_REFUSED_ENTRIES`] (16,384) and
//!   validated against GC cycle + function/special-var epochs to prevent ABA.
//! - Compiled table: GC-rooted (`hidden_bc_value`, `body_root`, `arglist_root`),
//!   capped at [`MAX_COMPILED_ENTRIES`] (4,096) with LRU eviction.
//! - Live mutation guard (Option A, R3): 64-bit bloom filter + exact
//!   `code_cons_map` so `setcar`/`setcdr` on any source cons cell immediately
//!   invalidates owning entries with zero false negatives and negligible cost.

use super::eligibility::{ItuBindingMode, ItuRefusalReason};
use super::frame_map::ItuFrameMap;
use neovm_value::value::Value;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use std::sync::Arc;

pub(crate) const MAX_COMPILED_ENTRIES: usize = 4_096;
pub(crate) const MAX_HEAT_ENTRIES: usize = 65_536;
pub(crate) const MAX_REFUSED_ENTRIES: usize = 16_384;

/// Cache key identifying one interpreted function body + arglist + binding mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ItuKey {
    pub(crate) body_bits: usize,
    pub(crate) arglist_bits: usize,
    pub(crate) mode: ItuBindingMode,
}

/// Cached refused compilation result (avoids rescanning until an epoch or GC moves).
#[derive(Clone, Copy, Debug)]
pub(crate) struct RefusedEntry {
    pub(crate) reason: ItuRefusalReason,
    pub(crate) function_epoch: u64,
    pub(crate) special_var_epoch: u64,
    pub(crate) gc_collections: u64,
}

/// Cached compiled hidden bytecode entry.
#[derive(Clone, Debug)]
pub(crate) struct CompiledEntry {
    /// GC-rooted hidden `ByteCodeFunction` heap object. Never exposed to Lisp!
    pub(crate) hidden_bc_value: Value,
    /// GC-rooted original body cons (prevents address recycling / ABA and keeps
    /// `ItuFrameMap`'s `raw_args_bits` alive while cached).
    pub(crate) body_root: Value,
    /// GC-rooted original arglist.
    pub(crate) arglist_root: Value,
    /// Expected arity bounds for pre-dispatch checking with original function datum.
    pub(crate) min_args: usize,
    pub(crate) max_args: Option<usize>,
    /// True if body contains non-empty `unwind-protect`.
    pub(crate) uses_unwind_protect: bool,
    /// True if body inlines built-in primitives (invalidated by `function_epoch`).
    pub(crate) uses_inlined_primitives: bool,
    /// Epochs captured at compile time.
    pub(crate) function_epoch: u64,
    pub(crate) special_var_epoch: u64,
    /// Immutable frame reconstruction side table.
    pub(crate) frame_map: Arc<ItuFrameMap>,
    /// Source cons cell addresses registered in `code_cons_map` for O(1) cleanup.
    pub(crate) source_conses: Vec<usize>,
    /// Set to true if any callee ever inspected a backtrace while this entry was
    /// active, pinning future calls to Tier-0 VM so exact PC/locals stay available.
    pub(crate) pin_vm: bool,
    /// Monotonic LRU access tick.
    pub(crate) last_used: u64,
}

#[inline]
fn bloom_mask(cons_bits: usize) -> u64 {
    // Mix address bits (cons cells are 16-byte aligned, so low 4 bits are tag/zero)
    // into 2 bit positions in a 64-bit bloom word.
    let h = (cons_bits as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let b1 = (h >> 58) & 63;
    let b2 = (h >> 52) & 63;
    (1u64 << b1) | (1u64 << b2)
}

/// `Context`-owned ITU side-table cache.
#[derive(Default)]
pub(crate) struct ItuCache {
    heat: FxHashMap<ItuKey, u32>,
    refused: FxHashMap<ItuKey, RefusedEntry>,
    compiled: FxHashMap<ItuKey, CompiledEntry>,
    /// 64-bit bloom filter over all `source_conses` currently in `compiled`.
    /// Zero when `compiled.is_empty()`.
    cons_bloom: u64,
    /// Exact reverse map from cons cell tagged bits -> owning compiled `ItuKey`s.
    code_cons_map: FxHashMap<usize, SmallVec<[ItuKey; 2]>>,
    /// Monotonic LRU clock.
    lru_clock: u64,
}

impl ItuCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub(crate) fn compiled_count(&self) -> usize {
        self.compiled.len()
    }

    #[inline]
    pub(crate) fn has_compiled(&self) -> bool {
        !self.compiled.is_empty()
    }

    /// Bump heat counter for `key` and return the new call count (1 on first call).
    pub(crate) fn bump_heat(&mut self, key: ItuKey) -> u32 {
        if self.heat.len() >= MAX_HEAT_ENTRIES && !self.heat.contains_key(&key) {
            self.heat.clear();
        }
        let count = self.heat.entry(key).or_insert(0);
        *count = count.saturating_add(1);
        *count
    }

    /// Look up a cached refusal if still valid for current epochs and GC cycle.
    pub(crate) fn get_refused(
        &self,
        key: &ItuKey,
        function_epoch: u64,
        special_var_epoch: u64,
        gc_collections: u64,
    ) -> Option<ItuRefusalReason> {
        let entry = self.refused.get(key)?;
        if entry.function_epoch == function_epoch
            && entry.special_var_epoch == special_var_epoch
            && entry.gc_collections == gc_collections
        {
            Some(entry.reason)
        } else {
            None
        }
    }

    pub(crate) fn insert_refused(
        &mut self,
        key: ItuKey,
        reason: ItuRefusalReason,
        function_epoch: u64,
        special_var_epoch: u64,
        gc_collections: u64,
    ) {
        if self.refused.len() >= MAX_REFUSED_ENTRIES && !self.refused.contains_key(&key) {
            self.refused.clear();
        }
        self.heat.remove(&key);
        self.refused.insert(
            key,
            RefusedEntry {
                reason,
                function_epoch,
                special_var_epoch,
                gc_collections,
            },
        );
    }

    /// Look up a compiled entry; returns `Some` if present and epochs match.
    /// Returns `Err(true)` if an entry existed but was invalidated by an epoch move.
    pub(crate) fn get_compiled_mut(
        &mut self,
        key: &ItuKey,
        function_epoch: u64,
        special_var_epoch: u64,
    ) -> Result<Option<&mut CompiledEntry>, ()> {
        let stale = match self.compiled.get(key) {
            None => return Ok(None),
            Some(entry) => {
                entry.special_var_epoch != special_var_epoch
                    || entry.function_epoch != function_epoch
            }
        };
        if stale {
            self.remove_compiled(key);
            return Err(());
        }
        self.lru_clock = self.lru_clock.wrapping_add(1);
        let tick = self.lru_clock;
        let entry = self.compiled.get_mut(key).unwrap();
        entry.last_used = tick;
        Ok(Some(entry))
    }

    /// Mark an already-compiled entry to stay on Tier-0 VM (called when a
    /// backtrace walker observes it active).
    pub(crate) fn pin_vm(&mut self, key: &ItuKey) {
        if let Some(entry) = self.compiled.get_mut(key) {
            entry.pin_vm = true;
        }
    }

    /// Insert a compiled entry, evicting the LRU entry if at capacity.
    /// Returns `true` if an eviction occurred.
    pub(crate) fn insert_compiled(&mut self, key: ItuKey, mut entry: CompiledEntry) -> bool {
        let mut evicted = false;
        if self.compiled.contains_key(&key) {
            self.remove_compiled(&key);
        } else if self.compiled.len() >= MAX_COMPILED_ENTRIES {
            if let Some(lru_key) = self
                .compiled
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(&k, _)| k)
            {
                self.remove_compiled(&lru_key);
                evicted = true;
            }
        }
        self.heat.remove(&key);
        self.refused.remove(&key);
        self.lru_clock = self.lru_clock.wrapping_add(1);
        entry.last_used = self.lru_clock;
        for &cons_bits in &entry.source_conses {
            self.cons_bloom |= bloom_mask(cons_bits);
            let owners = self.code_cons_map.entry(cons_bits).or_default();
            if !owners.contains(&key) {
                owners.push(key);
            }
        }
        self.compiled.insert(key, entry);
        evicted
    }

    pub(crate) fn remove_compiled(&mut self, key: &ItuKey) -> bool {
        let Some(entry) = self.compiled.remove(key) else {
            return false;
        };
        for cons_bits in entry.source_conses {
            if let Some(owners) = self.code_cons_map.get_mut(&cons_bits) {
                owners.retain(|k| k != key);
                if owners.is_empty() {
                    self.code_cons_map.remove(&cons_bits);
                }
            }
        }
        if self.compiled.is_empty() {
            self.cons_bloom = 0;
        }
        true
    }

    /// Option A live mutation guard hook called by `setcar`/`setcdr`.
    /// Fast path: one bloom-filter bitmask test (zero false negatives).
    /// Returns the number of compiled entries invalidated.
    #[inline]
    pub(crate) fn on_cons_mutated(&mut self, cons_bits: usize) -> usize {
        if self.cons_bloom == 0 {
            return 0;
        }
        let mask = bloom_mask(cons_bits);
        if (self.cons_bloom & mask) != mask {
            return 0;
        }
        self.on_cons_mutated_slow(cons_bits)
    }

    #[cold]
    #[inline(never)]
    fn on_cons_mutated_slow(&mut self, cons_bits: usize) -> usize {
        let Some(keys) = self.code_cons_map.remove(&cons_bits) else {
            return 0;
        };
        let mut removed = 0usize;
        for key in keys {
            if self.remove_compiled(&key) {
                removed += 1;
            }
        }
        // Rebuild bloom filter if needed when the map shrinks to keep FP rate low.
        if removed > 0 && !self.compiled.is_empty() {
            let mut bloom = 0u64;
            for &bits in self.code_cons_map.keys() {
                bloom |= bloom_mask(bits);
            }
            self.cons_bloom = bloom;
        }
        removed
    }

    /// Clear all cached entries (used by tests and reset paths).
    pub(crate) fn clear(&mut self) {
        self.heat.clear();
        self.refused.clear();
        self.compiled.clear();
        self.code_cons_map.clear();
        self.cons_bloom = 0;
    }

    /// Trace all GC roots owned by compiled entries in the cache.
    pub(crate) fn trace_roots(&self, visit: &mut dyn FnMut(Value)) {
        for entry in self.compiled.values() {
            visit(entry.hidden_bc_value);
            visit(entry.body_root);
            visit(entry.arglist_root);
        }
    }
}
