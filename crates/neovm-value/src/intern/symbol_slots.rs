//! The one owner of the symbol-slot spine.
//!
//! Every slot is addressed by its [`SymId`] index. The mutators take the id
//! and the new value, so an id/slot mismatch cannot be expressed: there is no
//! `&mut SymbolSlot`, no `&mut [SymbolSlot]`, and no by-value slot to re-base
//! or relocate. Read-only views (`get`, `as_slice`) hand out `&SymbolSlot`
//! only, and the slot types are neither `Copy` nor `Clone`, so a published
//! `SlotCanonical` bit cannot be moved to another id.
//!
//! The canonical bit is the exception to the setter rule: it can only be
//! *set* through `canonical_index`, because [`SlotCanonical::from_bool`] has
//! private visibility there. Outside that module a caller can only pass
//! [`SlotCanonical::UNPUBLISHED`]. Publication itself still goes through the
//! `canonical_index` writers and their `PublicationSection`.

use super::canonical_index::SlotCanonical;
use super::{NameId, SymId, SymbolLifetime, SymbolNameOrigin};

/// One process-global symbol. Exactly 8 bytes; the two byte-sized trailing
/// fields live in alignment padding.
#[derive(Debug)]
pub(in crate::intern) struct SymbolSlot {
    pub(in crate::intern) name: NameId,
    pub(in crate::intern) canonical: SlotCanonical,
    pub(in crate::intern) name_origin: SymbolNameOrigin,
    /// Lives in padding already present in the slot.
    pub(in crate::intern) state: SymbolSlotState,
    /// Lives in the final byte of 8-byte alignment padding.
    /// `Collectable` symbols are never cached in thread-local `SymId` caches
    /// (`SYMBOL_CACHE`, `VISIBLE_SYMBOL_NAME_CACHE`), so releasing and reusing
    /// them never requires a process-wide epoch bump or canonical cache wipe.
    pub(in crate::intern) lifetime: SymbolLifetime,
}

static_assertions::assert_eq_size!(SymbolSlot, [u8; 8]);

/// Whether a registry slot currently holds a symbol.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub(in crate::intern) enum SymbolSlotState {
    Live,
    /// Condemned at STW mark finish (for `HeapOnly` symbols whose name object
    /// is detached before sweep can free it), waiting for World cell reset.
    Condemned,
    /// The collector reclaimed the symbol; the id waits on the free list (or
    /// G6 QSBR grace period before entering the free list).
    Released,
}

/// Dense symbol-id space: slot `n` is the symbol whose id is `SymId(n)`.
#[derive(Debug, Default)]
pub(in crate::intern) struct SymbolSlots(Vec<SymbolSlot>);

impl SymbolSlots {
    pub(in crate::intern) fn new() -> Self {
        Self(Vec::new())
    }

    #[inline]
    pub(in crate::intern) fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    pub(in crate::intern) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Read-only view of the whole spine. Moving a slot out of this slice is
    /// impossible: `SymbolSlot` is not `Copy` and the slice is immutable.
    #[inline]
    pub(in crate::intern) fn as_slice(&self) -> &[SymbolSlot] {
        &self.0
    }

    /// The slot at `id`, or `None` when the id was never allocated.
    #[inline]
    pub(in crate::intern) fn get(&self, id: SymId) -> Option<&SymbolSlot> {
        self.0.get(id.0 as usize)
    }

    #[inline]
    pub(in crate::intern) fn try_reserve(
        &mut self,
        additional: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        self.0.try_reserve(additional)
    }

    #[inline]
    pub(in crate::intern) fn reserve(&mut self, additional: usize) {
        self.0.reserve(additional);
    }

    #[inline]
    pub(in crate::intern) fn capacity(&self) -> usize {
        self.0.capacity()
    }

    /// Append a fresh id. The slot always starts UNPUBLISHED; only the
    /// `canonical_index` writers may publish it.
    #[inline]
    pub(in crate::intern) fn push_unpublished(
        &mut self,
        name: NameId,
        name_origin: SymbolNameOrigin,
        state: SymbolSlotState,
        lifetime: SymbolLifetime,
    ) -> SymId {
        let id = SymId(self.0.len() as u32);
        self.0.push(SymbolSlot {
            name,
            canonical: SlotCanonical::UNPUBLISHED,
            name_origin,
            state,
            lifetime,
        });
        id
    }

    /// Re-initialize a released id for reuse. The slot always starts
    /// UNPUBLISHED.
    #[inline]
    pub(in crate::intern) fn reuse_unpublished(
        &mut self,
        id: SymId,
        name: NameId,
        name_origin: SymbolNameOrigin,
        state: SymbolSlotState,
        lifetime: SymbolLifetime,
    ) {
        let slot = self
            .0
            .get_mut(id.0 as usize)
            .expect("a reused symbol id is inside the slot spine");
        debug_assert_eq!(
            slot.state,
            SymbolSlotState::Released,
            "only a released symbol id is reused"
        );
        *slot = SymbolSlot {
            name,
            canonical: SlotCanonical::UNPUBLISHED,
            name_origin,
            state,
            lifetime,
        };
    }

    #[inline]
    pub(in crate::intern) fn set_name(&mut self, id: SymId, name: NameId) {
        self.0[id.0 as usize].name = name;
    }

    #[inline]
    pub(in crate::intern) fn set_name_origin(&mut self, id: SymId, origin: SymbolNameOrigin) {
        self.0[id.0 as usize].name_origin = origin;
    }

    #[inline]
    pub(in crate::intern) fn set_state(&mut self, id: SymId, state: SymbolSlotState) {
        self.0[id.0 as usize].state = state;
    }

    #[inline]
    pub(in crate::intern) fn set_lifetime(&mut self, id: SymId, lifetime: SymbolLifetime) {
        self.0[id.0 as usize].lifetime = lifetime;
    }

    /// Write the slot copy of the canonical bit.
    ///
    /// A caller outside `canonical_index` can only pass
    /// [`SlotCanonical::UNPUBLISHED`]: [`SlotCanonical::from_bool`] is private
    /// to that module. The publishing writers store the collector bit in the
    /// same section, so the slot copy and the table cannot diverge on an
    /// early return.
    #[inline]
    pub(in crate::intern) fn set_canonical(&mut self, id: SymId, canonical: SlotCanonical) {
        self.0[id.0 as usize].canonical = canonical;
    }
}
