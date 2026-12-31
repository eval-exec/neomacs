//! The only mutator of the canonical name map and of `SymbolSlot::canonical`.
//!
//! `insert_published` and `remove_published` open a [`canonical_flag::PublicationSection`],
//! edit the map and the slot, store the collector bit, and finish the section.
//! Dropping the section still closes the counter, so a missing finish cannot
//! leave it odd. Test-local registries carry [`CanonicalPublication::Local`]
//! and do not write the process-global table.

#[path = "canonical_flag.rs"]
mod canonical_flag;

use super::symbol_slots::SymbolSlots;
use super::{FxHashMap, NameId, SymId, SymbolSlotState};
use canonical_flag::CanonicalPublication;

pub(crate) use canonical_flag::CanonicalBatchSnapshot;
pub(in crate::intern) use canonical_flag::published;

#[cfg(test)]
pub(in crate::intern) use canonical_flag::publication_sections_opened_for_test;

/// Slot bit for [`super::SymbolSlot`].
///
/// The field is private. Outside this module the only value that can be
/// built is [`Self::UNPUBLISHED`], so a store cannot publish `true` without
/// going through [`CanonicalIndex::insert_published`].
/// Deliberately neither `Copy` nor `Clone`: a whole-slot copy would move a
/// published `true` bit to another id with no name-map entry and no section.
/// The type rejects the copy class; the guard below covers move-based
/// relocation only.
#[derive(Debug)]
pub(in crate::intern) struct SlotCanonical(bool);

impl SlotCanonical {
    pub(in crate::intern) const UNPUBLISHED: Self = Self(false);

    #[inline]
    pub(in crate::intern) const fn get(&self) -> bool {
        self.0
    }

    fn from_bool(canonical: bool) -> Self {
        Self(canonical)
    }
}

pub(in crate::intern) struct CanonicalIndex {
    canonical_by_name: FxHashMap<NameId, SymId>,
    publication: CanonicalPublication,
}

/// A dump restore in progress.
///
/// Restore allocates its symbols while the registry write guard is held and
/// before any collector can observe the name map. Opening one publication
/// section per symbol made restore pay two atomic RMWs and a fence per symbol
/// (`pdump_load` +3.05%). This batch owns the ONE section for the whole
/// restore: the counter stays odd while the restore runs, so a collector that
/// reads the bit table falls back to the registry answer, which blocks on the
/// registry write guard the restore holds.
///
/// [`CanonicalIndex::insert_restored`] writes the slot bit and the name-map
/// entry as each id is registered. [`CanonicalIndex::publish_restored`] then
/// publishes the whole appended span plus any reused free-list ids from the
/// slots themselves, with the current chunk cached, and finishes the section.
/// The restore's `Err` path publishes too (the collect result is bound, the
/// bits are published, and only then is the error returned), so a partially
/// failed restore cannot leave a registered id answering `false`. If any exit
/// still skips publication, [`Drop`] POISONS the table: every later read
/// falls back to the registry, which is correct (slower). No path can leave a
/// wrong `Some(false)`.
///
/// The fields are private and [`CanonicalIndex::begin_restore`] is the only
/// constructor, so a per-symbol [`CanonicalIndex::insert_published`] cannot be
/// expressed through this type.
#[must_use = "publish the restored canonical bits"]
pub(in crate::intern) struct RestoreBatch {
    /// Spine length when the restore began: every appended id is at or above
    /// it.
    start: usize,
    /// Restored ids reused from the free list, below `start`. Normally empty.
    reused: Vec<SymId>,
    section: Option<canonical_flag::PublicationSection>,
}

impl Drop for RestoreBatch {
    fn drop(&mut self) {
        if let Some(section) = self.section.take() {
            section.abandon_and_poison();
        }
    }
}

impl CanonicalIndex {
    pub(in crate::intern) fn local() -> Self {
        Self {
            canonical_by_name: FxHashMap::default(),
            publication: CanonicalPublication::Local,
        }
    }

    pub(in crate::intern) fn get(&self, name: NameId) -> Option<SymId> {
        self.canonical_by_name.get(&name).copied()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::intern) fn len(&self) -> usize {
        self.canonical_by_name.len()
    }

    pub(in crate::intern) fn entry_capacity(&self) -> usize {
        self.canonical_by_name.capacity()
    }

    pub(in crate::intern) fn reserve(&mut self, additional: usize) {
        self.canonical_by_name.reserve(additional);
    }

    pub(in crate::intern) fn try_reserve(
        &mut self,
        additional: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        self.canonical_by_name.try_reserve(additional)
    }

    /// Publish every already-seeded slot in one section, then accept later
    /// global publication.
    ///
    /// Seeding runs before the registry is installed in the process `OnceLock`.
    /// Writing each seed as its own even section would let a collector observe
    /// `Some(false)` for a well-known id whose byte was still zero. One section
    /// keeps the counter odd until every seed bit is stored.
    pub(in crate::intern) fn publish_seeded(
        &mut self,
        _seed: super::global_publication::SeedPublication,
        symbols: &SymbolSlots,
    ) {
        // The capability, not a debug assert, restricts this transition to the
        // process-global registry constructor.
        self.publication = CanonicalPublication::Global;
        let section = canonical_flag::begin(CanonicalPublication::Global);
        for (index, slot) in symbols.as_slice().iter().enumerate() {
            if slot.state == SymbolSlotState::Live {
                section.store(SymId(index as u32), slot.canonical.get());
            }
        }
        section.finish();
    }

    /// Start a dump restore at the current spine length: every appended id is
    /// at or above it, and only reused free-list ids are tracked separately.
    pub(in crate::intern) fn begin_restore(&self, start: usize) -> RestoreBatch {
        RestoreBatch {
            start,
            reused: Vec::new(),
            section: Some(canonical_flag::begin(self.publication)),
        }
    }

    /// Register one restored symbol: the slot bit and the name map. The
    /// collector bit is published from these slots by
    /// [`Self::publish_restored`]. The caller holds the registry write guard
    /// and runs before any collector can observe the registry (pdump restore;
    /// the OnceLock install is the publication point).
    #[inline]
    pub(in crate::intern) fn insert_restored(
        &mut self,
        batch: &mut RestoreBatch,
        name: NameId,
        id: SymId,
        canonical: bool,
        symbols: &mut SymbolSlots,
    ) {
        symbols.set_canonical(id, SlotCanonical::from_bool(canonical));
        if canonical {
            self.canonical_by_name.insert(name, id);
        }
        if (id.0 as usize) < batch.start {
            // Reused from the free list, below the appended span.
            batch.reused.push(id);
        }
    }

    /// Publish the restored span and the reused ids from the slots in ONE
    /// section, then finish it. Must be called on both the success and the
    /// `Err` path; an exit that skips it poisons the table in [`RestoreBatch`]'s
    /// `Drop` instead of leaving a wrong `false`.
    #[inline]
    pub(in crate::intern) fn publish_restored(
        &mut self,
        mut batch: RestoreBatch,
        symbols: &SymbolSlots,
    ) {
        if let Some(section) = batch.section.as_ref() {
            section.store_restored(symbols.as_slice(), batch.start, &batch.reused);
        }
        if let Some(section) = batch.section.take() {
            section.finish();
        }
    }

    /// Record `id` as the canonical symbol for `name`, or as an uninterned id
    /// when `canonical` is false. The slot flag is written inside the section.
    pub(in crate::intern) fn insert_published(
        &mut self,
        name: NameId,
        id: SymId,
        canonical: bool,
        symbols: &mut SymbolSlots,
    ) {
        let section = canonical_flag::begin(self.publication);
        symbols.set_canonical(id, SlotCanonical::from_bool(canonical));
        if canonical {
            self.canonical_by_name.insert(name, id);
        }
        section.store(id, canonical);
        section.finish();
    }

    /// Drop `name`'s canonical mapping and clear the slot flag, inside one section.
    pub(in crate::intern) fn remove_published(
        &mut self,
        name: NameId,
        id: SymId,
        symbols: &mut SymbolSlots,
    ) {
        let section = canonical_flag::begin(self.publication);
        self.canonical_by_name.remove(&name);
        symbols.set_canonical(id, SlotCanonical::UNPUBLISHED);
        section.store(id, false);
        section.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::super::{NIL_SYM_ID, global_symbol_registry};
    use super::canonical_flag::{self, CanonicalPublication};

    #[test]
    fn canonical_publication_section_drop_closes_the_counter() {
        crate::test_utils::init_test_tracing();
        let _guard = global_symbol_registry().write();
        let section = canonical_flag::begin(CanonicalPublication::Global);
        drop(section);
        assert_eq!(
            canonical_flag::published(NIL_SYM_ID),
            Some(true),
            "dropping an open section must close the counter"
        );
    }

    #[test]
    fn publication_unwind_poisons_the_read() {
        if std::env::var_os("NEOVM_CANONICAL_POISON_CHILD").is_some() {
            poison_and_assert();
            return;
        }
        let exe = std::env::current_exe().expect("test executable");
        let mut command = std::process::Command::new(exe);
        command.env("NEOVM_CANONICAL_POISON_CHILD", "1").args([
            "--exact",
            "intern::canonical_index::tests::publication_unwind_poisons_the_read",
            "--nocapture",
        ]);
        for (key, _) in std::env::vars_os() {
            if key.as_encoded_bytes().starts_with(b"NEXTEST_") {
                command.env_remove(key);
            }
        }
        let output = command.output().expect("spawn poison child");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "unwind must poison published reads\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            stdout.contains("1 passed"),
            "poison child was not the selected test\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }

    fn poison_and_assert() {
        crate::test_utils::init_test_tracing();
        let _guard = global_symbol_registry().write();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let section = canonical_flag::begin(CanonicalPublication::Global);
            let _keep = section;
            panic!("unwind inside canonical publication");
        }));
        assert!(panicked.is_err(), "the section must unwind");
        assert_eq!(
            canonical_flag::published(NIL_SYM_ID),
            None,
            "an unwinding section must not publish a consistent bit"
        );
        let section = canonical_flag::begin(CanonicalPublication::Global);
        section.finish();
        assert_eq!(
            canonical_flag::published(NIL_SYM_ID),
            None,
            "a later section must not clear the poison flag"
        );
    }
}
