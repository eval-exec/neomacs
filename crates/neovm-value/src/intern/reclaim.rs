//! Reclamation of unreachable uninterned symbols.
//!
//! GNU frees every unmarked symbol outside the obarray in `sweep_symbols`
//! (alloc.c), and with it the symbol's name string. Neomacs keeps symbol
//! identity in this process-global registry and symbol cells in each World's
//! obarray, so reclaiming takes three steps:
//!
//! 1. Birth: a [`SymbolLifetime::Collectable`] symbol is recorded with the
//!    heap that created it and a birth sequence number.
//! 2. Condemnation: at the end of a full collection's mark, that heap hands
//!    over every collectable symbol of its own that was born before the cycle
//!    started and is unmarked ([`condemn_unmarked_symbols`]). A condemned
//!    symbol leaves the collectable set, so no later cycle condemns it again.
//! 3. Release: the World resets the obarray cells of the condemned symbols it
//!    can release and returns them here ([`release_unreached_symbols`]). The
//!    registry drops their name objects and puts their ids on the free list.
//!
//! Name atoms stay: callers hold them as `&'static LispString`. Atoms are
//! deduplicated by spelling, so repeated names cost nothing per symbol.

use super::*;

/// Position of a collectable symbol's birth in the process-wide sequence.
///
/// A cycle records the sequence at its start. Symbols born later were never
/// part of its start-of-cycle snapshot, so the cycle keeps them whatever its
/// marks say, as a concurrent mark allocates black.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[doc(hidden)]
pub struct SymbolBirth(u64);

/// The heap and birth of one collectable symbol.
#[derive(Clone, Copy, Debug)]
struct CollectableBirth {
    heap: SymbolNameHeapId,
    birth: SymbolBirth,
}

/// Registry side of reclamation: the collectable set and the free list.
#[derive(Debug, Default)]
pub(super) struct CollectableSymbols {
    births: FxHashMap<SymId, CollectableBirth>,
    next_birth: SymbolBirth,
    free_ids: Vec<SymId>,
}

impl CollectableSymbols {
    pub(super) fn note_birth(&mut self, id: SymId, heap: SymbolNameHeapId) {
        let birth = self.next_birth;
        self.next_birth = SymbolBirth(birth.0 + 1);
        let old = self.births.insert(id, CollectableBirth { heap, birth });
        debug_assert!(old.is_none(), "a new symbol id was already collectable");
    }

    /// Make ID permanent when a heap other than its birth heap uses it.
    pub(super) fn pin_if_foreign(&mut self, id: SymId, heap: SymbolNameHeapId) {
        if self
            .births
            .get(&id)
            .is_some_and(|collectable| collectable.heap != heap)
        {
            self.births.remove(&id);
        }
    }

    /// A reclaimed id to reuse, if one is free and reuse is safe here.
    ///
    /// While this thread's heap runs a concurrent mark, new symbols take
    /// fresh ids: the termination re-traces the obarray cells created during
    /// the mark by slot range (`trace_new_symbol_cells`), which a reused low
    /// slot would escape.
    pub(super) fn take_free_id(&mut self) -> Option<SymId> {
        if crate::tagged::gc::current_heap_concurrent_mark_active() {
            return None;
        }
        self.free_ids.pop()
    }
}

impl SymbolRegistry {
    fn condemn_unmarked(
        &mut self,
        heap: SymbolNameHeapId,
        cycle_start: SymbolBirth,
        mut is_marked: impl FnMut(SymId) -> bool,
    ) -> Vec<SymId> {
        let mut condemned = Vec::new();
        self.collectable.births.retain(|&id, collectable| {
            let unreached =
                collectable.heap == heap && collectable.birth < cycle_start && !is_marked(id);
            if unreached {
                condemned.push(id);
            }
            !unreached
        });
        condemned
    }

    fn release_unreached_slots_only(
        &mut self,
        heap: SymbolNameHeapId,
        ids: &[SymId],
    ) -> Vec<SymId> {
        let mut released = Vec::with_capacity(ids.len());
        for &id in ids {
            let Some(slot) = self.symbols.get_mut(id.0 as usize) else {
                debug_assert!(false, "released an unknown symbol id {id:?}");
                continue;
            };
            // Only an uninterned symbol is ever condemned, and nothing interns
            // an existing symbol object. Keep a symbol that somehow became
            // canonical rather than free an obarray member.
            if slot.state != SymbolSlotState::Live || slot.canonical {
                debug_assert!(false, "released a canonical or free symbol {id:?}");
                continue;
            }
            debug_assert_eq!(
                slot.lifetime,
                SymbolLifetime::Collectable,
                "only collectable symbols may be released"
            );
            slot.state = SymbolSlotState::Released;
            match slot.name_origin {
                SymbolNameOrigin::LispObject => {
                    if let Some(name) = self.name_values.remove(&id) {
                        self.name_value_roots.release(name);
                    }
                }
                SymbolNameOrigin::ReaderAtom => {
                    self.reader_name_atoms.remove(&id);
                }
                SymbolNameOrigin::AtomOnly => {}
            }
            // A foreign heap materializing the name pinned the symbol, so
            // only its birth heap can hold a materialized name.
            let key = MaterializedSymbolNameKey {
                heap_id: heap,
                symbol: id,
            };
            if let Some(word) = self.materialized_name_values.remove(&key) {
                self.name_value_roots.release(SymbolNameValue {
                    word,
                    heap_id: heap,
                });
            }
            released.push(id);
        }
        released
    }

    fn return_released_ids_to_free_list(&mut self, ids: &[SymId]) {
        self.collectable.free_ids.reserve(ids.len());
        for &id in ids {
            debug_assert!(
                self.symbols
                    .get(id.0 as usize)
                    .is_some_and(|slot| slot.state == SymbolSlotState::Released),
                "returning a non-released symbol id {id:?} to the free list"
            );
            self.collectable.free_ids.push(id);
        }
    }
}

/// The birth sequence a collection starting now records: every collectable
/// symbol born before this point belongs to the cycle's snapshot.
pub(crate) fn symbol_birth_watermark() -> SymbolBirth {
    global_symbol_registry().read().collectable.next_birth
}

/// Take from the collectable set every symbol HEAP created before
/// CYCLE_START that IS_MARKED rejects, and return their ids.
///
/// Called at the end of a full collection's mark with the world stopped.
/// Returns nothing when another thread holds the registry: a stopped mutator
/// may hold a registry guard, and these symbols wait for a later cycle.
pub(crate) fn condemn_unmarked_symbols(
    heap: usize,
    cycle_start: SymbolBirth,
    is_marked: impl FnMut(SymId) -> bool,
) -> Vec<SymId> {
    let Some(mut registry) = global_symbol_registry().try_write() else {
        return Vec::new();
    };
    registry.condemn_unmarked(SymbolNameHeapId(heap), cycle_start, is_marked)
}

/// Release the registry slots and name roots of symbols HEAP condemned and its
/// World reset, WITHOUT pushing their ids onto the free list yet.
///
/// The caller gates free-list reuse via G6 QSBR (`ReclaimRegistry`), calling
/// [`return_released_ids_to_free_list`] once all registered participants have
/// passed a quiescent epoch (or inline on the single-owner R1a fast path).
///
/// Because `Collectable` symbols are never cached in thread-local `SymId`
/// caches (`SYMBOL_CACHE`, `VISIBLE_SYMBOL_NAME_CACHE`), releasing them needs
/// no process-wide epoch bump and leaves warm canonical caches untouched.
pub(crate) fn release_unreached_slots(heap: usize, ids: &[SymId]) -> Vec<SymId> {
    if ids.is_empty() {
        return Vec::new();
    }
    let mut registry = global_symbol_registry().write();
    registry.release_unreached_slots_only(SymbolNameHeapId(heap), ids)
}

/// Return previously released symbol ids to the registry free list once the
/// G6 QSBR grace period has elapsed.
pub(crate) fn return_released_ids_to_free_list(ids: &[SymId]) {
    if ids.is_empty() {
        return;
    }
    let mut registry = global_symbol_registry().write();
    registry.return_released_ids_to_free_list(ids);
}

#[cfg(test)]
pub(crate) fn release_unreached_symbols(heap: usize, ids: &[SymId]) {
    let released = release_unreached_slots(heap, ids);
    return_released_ids_to_free_list(&released);
}

/// Whether ID is still on the collectable set (born, not yet condemned).
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn is_collectable_for_test(id: SymId) -> bool {
    global_symbol_registry()
        .read()
        .collectable
        .births
        .contains_key(&id)
}

#[cfg(test)]
#[path = "tests/reclaim_test.rs"]
mod tests;
