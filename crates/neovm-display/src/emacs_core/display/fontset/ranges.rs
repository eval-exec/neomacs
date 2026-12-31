//! A fontset's character-specific font chains, by character range.
//!
//! GNU keeps them in the fontset's char-table, and `fontset_add`
//! (`src/fontset.c`) rewrites the value of every character a target covers:
//! `overwrite` replaces it, `append` and `prepend` extend it. Here the table
//! is a sorted list of maximal ranges, so an update costs the ranges it
//! touches: untouched runs are moved, never compared, and every piece one
//! update rewrites from the same chain shares one new chain.

use std::collections::HashMap;

use super::native_policy::{ChainIdentity, SharedFontsetEntries, StoredFontsetEntry};
use super::{FontsetAddMode, apply_fontset_add};

#[derive(Clone, Debug)]
pub(super) struct RangeEntry {
    pub(super) from: u32,
    pub(super) to: u32,
    pub(super) entries: SharedFontsetEntries,
}

/// Ascending, disjoint, non-empty ranges, where two ranges that touch never
/// hold equal chains. The bounds of the range covering a character are
/// observable (`specific_range_bounds`), so this maximal form is the one
/// canonical form.
#[derive(Clone, Debug, Default)]
pub(super) struct FontsetRanges(Vec<RangeEntry>);

impl FontsetRanges {
    pub(super) fn find(&self, code: u32) -> Option<&RangeEntry> {
        let index = self.0.partition_point(|range| range.to < code);
        self.0.get(index).filter(|range| range.from <= code)
    }

    pub(super) fn as_slice(&self) -> &[RangeEntry] {
        &self.0
    }

    /// GNU `fontset_add` once per target in TARGETS, in any order.
    pub(super) fn add(
        &mut self,
        mut targets: Vec<(u32, u32)>,
        entry: StoredFontsetEntry,
        add: FontsetAddMode,
    ) {
        targets.retain(|&(from, to)| from <= to);
        if targets.is_empty() {
            return;
        }
        targets.sort_unstable_by_key(|&(from, _)| from);
        let mut edit = ChainEdit::new(entry, add);
        // A character that two targets cover gets an `append`ed or
        // `prepend`ed entry twice. Only `overwrite` is idempotent, so only it
        // may merge overlapping targets. Merging targets that merely touch is
        // exact in every mode. Sorted by start, any overlap shows up between
        // neighbours.
        let overlapping = targets.windows(2).any(|pair| pair[1].0 <= pair[0].1);
        match add {
            FontsetAddMode::Append | FontsetAddMode::Prepend if overlapping => {
                // Every pass rewrites with the same entry, so the order of
                // the per-target passes does not change the result.
                for target in targets {
                    self.rewrite(&[target], &mut edit);
                }
            }
            FontsetAddMode::Overwrite | FontsetAddMode::Append | FontsetAddMode::Prepend => {
                self.rewrite(&coalesce(targets), &mut edit);
            }
        }
    }

    /// Rewrite every character in TARGETS (ascending, disjoint, not
    /// touching) through EDIT, in one pass over the ranges.
    fn rewrite(&mut self, targets: &[(u32, u32)], edit: &mut ChainEdit) {
        let mut next = Vec::with_capacity(self.0.len() + targets.len() * 2);
        let mut old = std::mem::take(&mut self.0).into_iter();
        for &(from, to) in targets {
            // The ranges that end before this target are untouched.
            let untouched = old.as_slice().partition_point(|range| range.to < from);
            move_canonical_run(&mut next, old.by_ref().take(untouched));

            // The next uncovered character, `None` past `u32::MAX`.
            let mut cursor = Some(from);
            while let Some(range) = old.as_mut_slice().first_mut()
                && range.from <= to
            {
                if range.from < from {
                    push(
                        &mut next,
                        RangeEntry {
                            from: range.from,
                            to: from - 1,
                            entries: range.entries.clone(),
                        },
                    );
                    range.from = from;
                }
                if let Some(start) = cursor
                    && start < range.from
                {
                    push(
                        &mut next,
                        RangeEntry {
                            from: start,
                            to: range.from - 1,
                            entries: edit.fresh(),
                        },
                    );
                }
                let covered_to = range.to.min(to);
                push(
                    &mut next,
                    RangeEntry {
                        from: range.from,
                        to: covered_to,
                        entries: edit.rewritten(&range.entries),
                    },
                );
                cursor = covered_to.checked_add(1);
                if range.to > to {
                    // The rest lies past this target and stays first in OLD
                    // for the next target or the final move.
                    range.from = to + 1;
                    break;
                }
                old.next();
            }
            if let Some(start) = cursor
                && start <= to
            {
                push(
                    &mut next,
                    RangeEntry {
                        from: start,
                        to,
                        entries: edit.fresh(),
                    },
                );
            }
        }
        move_canonical_run(&mut next, old);
        self.0 = next;
    }
}

impl FromIterator<RangeEntry> for FontsetRanges {
    /// Ranges in ascending, disjoint order, such as a dumped fontset's;
    /// touching ranges with equal chains are merged.
    fn from_iter<I: IntoIterator<Item = RangeEntry>>(ranges: I) -> Self {
        let mut canonical = Vec::new();
        for range in ranges {
            push(&mut canonical, range);
        }
        Self(canonical)
    }
}

/// Merge overlapping and touching targets, ascending by start.
pub(super) fn coalesce(targets: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    let mut coalesced: Vec<(u32, u32)> = Vec::with_capacity(targets.len());
    for (from, to) in targets {
        match coalesced.last_mut() {
            Some(last) if from <= last.1.saturating_add(1) => last.1 = last.1.max(to),
            Some(_) | None => coalesced.push((from, to)),
        }
    }
    coalesced
}

/// Append RANGE, merging it into the last range when they touch and hold
/// equal chains.
fn push(ranges: &mut Vec<RangeEntry>, range: RangeEntry) {
    if range.from > range.to {
        return;
    }
    if let Some(last) = ranges.last_mut()
        && last.to.checked_add(1) == Some(range.from)
        && last.entries == range.entries
    {
        last.to = range.to;
        return;
    }
    ranges.push(range);
}

/// Append consecutive ranges of a canonical list. Only the first can merge
/// with what precedes it: the rest already are maximal among themselves.
fn move_canonical_run(ranges: &mut Vec<RangeEntry>, mut run: impl Iterator<Item = RangeEntry>) {
    if let Some(first) = run.next() {
        push(ranges, first);
        ranges.extend(run);
    }
}

/// One `fontset_add`'s rewrite of the chains it touches. The rewrite of a
/// chain depends only on that chain, so each distinct old chain is rewritten
/// once and every piece split from it shares the result: the pieces merge by
/// identity, and share one charset-order cache.
struct ChainEdit {
    entry: StoredFontsetEntry,
    add: FontsetAddMode,
    /// The chain for characters no rule covered yet.
    fresh: Option<SharedFontsetEntries>,
    /// Old chain identity → (that old chain, its rewrite). Holding the old
    /// chain keeps its identity from being reused by a new allocation while
    /// this edit can still look it up.
    rewritten: HashMap<ChainIdentity, (SharedFontsetEntries, SharedFontsetEntries)>,
}

impl ChainEdit {
    fn new(entry: StoredFontsetEntry, add: FontsetAddMode) -> Self {
        Self {
            entry,
            add,
            fresh: None,
            rewritten: HashMap::new(),
        }
    }

    fn fresh(&mut self) -> SharedFontsetEntries {
        self.fresh
            .get_or_insert_with(|| apply_fontset_add(None, self.entry.clone(), self.add))
            .clone()
    }

    fn rewritten(&mut self, old: &SharedFontsetEntries) -> SharedFontsetEntries {
        match self.add {
            // Overwrite ignores the old chain.
            FontsetAddMode::Overwrite => self.fresh(),
            FontsetAddMode::Append | FontsetAddMode::Prepend => {
                let (entry, add) = (&self.entry, self.add);
                self.rewritten
                    .entry(old.identity())
                    .or_insert_with(|| {
                        (
                            old.clone(),
                            apply_fontset_add(Some(old), entry.clone(), add),
                        )
                    })
                    .1
                    .clone()
            }
        }
    }
}

#[cfg(test)]
#[path = "tests/ranges_test.rs"]
mod tests;
