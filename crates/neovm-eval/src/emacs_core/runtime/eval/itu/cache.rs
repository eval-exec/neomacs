//! `Context`-owned ITU side-table cache backed by World-owned cons watches.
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
//! - Live cons-mutation guard: World-owned watch tables and per-prototype
//!   `Pending` words in [`WorldItuWriteState`], triggered via the per-heap
//!   sealed `ConsWriteSink` on every live cons store.

use super::eligibility::{ItuBindingMode, ItuRefusalReason};
use super::frame_map::ItuFrameMap;
use super::write_state::{ProtoGenId, ProtoHandle, WorldItuWriteState};
use neovm_value::value::Value;
use rustc_hash::FxHashMap;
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
    /// World-owned prototype watch handle (`Pending` word + overflow gen + watched addrs).
    pub(crate) proto: ProtoHandle,
    /// Set to true if any callee ever inspected a backtrace while this entry was
    /// active, pinning future calls to Tier-0 VM so exact PC/locals stay available.
    pub(crate) pin_vm: bool,
    /// Monotonic LRU access tick.
    pub(crate) last_used: u64,
}

/// Reason a previously compiled cache entry was evicted on lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompiledInvalidation {
    Epoch,
    Cons,
}

/// `Context`-owned ITU side-table cache (watch tables live in `WorldItuWriteState`).
#[derive(Default)]
pub(crate) struct ItuCache {
    heat: FxHashMap<ItuKey, u32>,
    refused: FxHashMap<ItuKey, RefusedEntry>,
    compiled: FxHashMap<ItuKey, CompiledEntry>,
    /// Monotonic LRU clock.
    lru_clock: u64,
}

impl ItuCache {
    /// An activation cannot use a replacement entry under the same key.
    pub(crate) fn active_proto_invalidated(
        &self,
        world: &WorldItuWriteState,
        key: &ItuKey,
        id: ProtoGenId,
        function_epoch: u64,
        special_var_epoch: u64,
    ) -> bool {
        self.compiled.get(key).is_none_or(|entry| {
            entry.proto.id != id
                || world.is_proto_invalidated(&entry.proto)
                || (entry.uses_inlined_primitives && entry.function_epoch != function_epoch)
                || entry.special_var_epoch != special_var_epoch
        })
    }

    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub(crate) fn compiled_count(&self) -> usize {
        self.compiled.len()
    }

    #[inline]
    pub(crate) fn live_compiled_count(&self, world: &WorldItuWriteState) -> usize {
        self.compiled
            .values()
            .filter(|entry| !world.is_proto_invalidated(&entry.proto))
            .count()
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

    /// Look up a compiled entry; returns `Ok(Some(_))` if present, epochs match,
    /// and its World-owned `Pending`/overflow state is clean.
    pub(crate) fn get_compiled_mut(
        &mut self,
        world: &WorldItuWriteState,
        key: &ItuKey,
        function_epoch: u64,
        special_var_epoch: u64,
    ) -> Result<Option<&mut CompiledEntry>, CompiledInvalidation> {
        let invalidation = match self.compiled.get(key) {
            None => return Ok(None),
            Some(entry) => {
                if world.is_proto_invalidated(&entry.proto) {
                    Some(CompiledInvalidation::Cons)
                } else if entry.special_var_epoch != special_var_epoch
                    || entry.function_epoch != function_epoch
                {
                    Some(CompiledInvalidation::Epoch)
                } else {
                    None
                }
            }
        };
        if let Some(kind) = invalidation {
            self.remove_compiled(world, key);
            return Err(kind);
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
    pub(crate) fn insert_compiled(
        &mut self,
        world: &WorldItuWriteState,
        key: ItuKey,
        mut entry: CompiledEntry,
    ) -> bool {
        let mut evicted = false;
        if self.compiled.contains_key(&key) {
            self.remove_compiled(world, &key);
        } else if self.compiled.len() >= MAX_COMPILED_ENTRIES {
            if let Some(lru_key) = self
                .compiled
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(&k, _)| k)
            {
                self.remove_compiled(world, &lru_key);
                evicted = true;
            }
        }
        self.heat.remove(&key);
        self.refused.remove(&key);
        self.lru_clock = self.lru_clock.wrapping_add(1);
        entry.last_used = self.lru_clock;
        self.compiled.insert(key, entry);
        evicted
    }

    pub(crate) fn remove_compiled(&mut self, world: &WorldItuWriteState, key: &ItuKey) -> bool {
        let Some(entry) = self.compiled.remove(key) else {
            return false;
        };
        world.unregister_proto(entry.proto.id);
        true
    }

    /// Clear all cached entries and unregister their World-owned watches.
    pub(crate) fn clear(&mut self, world: &WorldItuWriteState) {
        self.heat.clear();
        self.refused.clear();
        self.compiled.clear();
        world.clear_all_watches();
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
