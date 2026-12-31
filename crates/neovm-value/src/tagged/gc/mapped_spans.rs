//! Exact sorted, disjoint, coalesced address intervals `[lo, hi)` covering
//! registered mapped (pdump) objects and image backings.
//!
//! `TaggedHeap::{dump_addr_lo, dump_addr_hi}` is ONLY the convex-hull bounding
//! box for 2-compare fast rejection outside all mapped regions. Whenever
//! `spans.len() == 1`, that bounding box has zero holes (the production
//! single-`MappedHeapView` pdump case), so checking `contains_in_bounds`
//! answers exact membership in O(1) with zero hash lookups and zero binary
//! searches. When `spans.len() > 1` (non-contiguous `register_mapped_*` calls
//! with gaps where ordinary heap objects may live), `contains_in_bounds`
//! binary-searches the disjoint intervals.

use std::sync::Arc;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct MappedAddressRanges {
    /// Sorted, non-overlapping, non-adjacent `[lo, hi)` intervals (`lo < hi`).
    spans: Vec<(usize, usize)>,
}

/// Outcome of inserting a mapped address range into [`MappedAddressRanges`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SpanInsertOutcome {
    /// `[start, start + len_bytes)` was empty or already covered by an existing
    /// registered span, so neither `spans` nor the convex hull changed.
    AlreadyCovered,
    /// `spans` changed (added or coalesced a range).
    Extended,
}

impl MappedAddressRanges {
    pub(super) fn new() -> Self {
        Self { spans: Vec::new() }
    }

    /// Return the sole contiguous mapped backing `[lo, hi)` when the map
    /// consists of exactly one span (the production pdump case), allowing
    /// hot-loop callers to hoist the two-compare check into registers.
    #[inline(always)]
    pub(super) fn single_span(&self) -> Option<(usize, usize)> {
        match self.spans.as_slice() {
            &[(lo, hi)] => Some((lo, hi)),
            _ => None,
        }
    }

    /// Insert `[start, start + len_bytes)` and coalesce any overlapping or
    /// adjacent intervals.
    pub(super) fn insert(&mut self, start: usize, len_bytes: usize) -> SpanInsertOutcome {
        if len_bytes == 0 {
            return SpanInsertOutcome::AlreadyCovered;
        }
        let end = start.saturating_add(len_bytes);
        if end <= start {
            return SpanInsertOutcome::AlreadyCovered;
        }
        // Fast path: already contained in the single contiguous backing span
        // (every object registered inside a production pdump `MappedHeapView`).
        if let &[(lo, hi)] = self.spans.as_slice()
            && start >= lo
            && end <= hi
        {
            return SpanInsertOutcome::AlreadyCovered;
        }
        // Fast path: appending strictly after or adjacent to the last span.
        if let Some(&mut (_, ref mut last_hi)) = self.spans.last_mut() {
            if start == *last_hi {
                *last_hi = end;
                return SpanInsertOutcome::Extended;
            }
            if start > *last_hi {
                self.spans.push((start, end));
                return SpanInsertOutcome::Extended;
            }
        }
        // General case: binary-search first interval that could touch `[start, end)`
        // and coalesce all overlapping or adjacent intervals.
        let pos = self.spans.partition_point(|&(_, hi)| hi < start);
        if let Some(&(lo, hi)) = self.spans.get(pos)
            && start >= lo
            && end <= hi
        {
            return SpanInsertOutcome::AlreadyCovered;
        }
        let mut merged_lo = start;
        let mut merged_hi = end;
        let mut remove_end = pos;
        while remove_end < self.spans.len() && self.spans[remove_end].0 <= merged_hi {
            merged_lo = merged_lo.min(self.spans[remove_end].0);
            merged_hi = merged_hi.max(self.spans[remove_end].1);
            remove_end += 1;
        }
        self.spans
            .splice(pos..remove_end, std::iter::once((merged_lo, merged_hi)));
        SpanInsertOutcome::Extended
    }

    /// Exact membership test for an address ALREADY known to lie inside
    /// `[dump_addr_lo, dump_addr_hi)`.
    #[inline(always)]
    pub(super) fn contains_in_bounds(&self, addr: usize) -> bool {
        if self.spans.len() == 1 {
            return true;
        }
        Self::contains_in_slice(&self.spans, addr)
    }

    /// Exact membership test for an arbitrary address against a sorted,
    /// disjoint slice of `[lo, hi)` intervals.
    #[inline]
    pub(super) fn contains_in_slice(spans: &[(usize, usize)], addr: usize) -> bool {
        let idx = spans.partition_point(|&(_, hi)| hi <= addr);
        idx < spans.len() && addr >= spans[idx].0
    }

    /// Snapshot for the concurrent mark worker (`ConcurrentClaimJob`).
    /// Returns `None` when `[dump_addr_lo, dump_addr_hi)` has zero holes
    /// (zero allocation in production pdump). Uses a thin `Arc<Vec<_>>` so the
    /// `Option` stays one pointer wide (8 bytes).
    pub(super) fn concurrent_snapshot(&self) -> Option<Arc<Vec<(usize, usize)>>> {
        if self.spans.len() <= 1 {
            None
        } else {
            Some(Arc::new(self.spans.clone()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MappedAddressRanges, SpanInsertOutcome};

    #[test]
    fn insert_reports_already_covered_vs_extended_and_tracks_single_span() {
        let mut ranges = MappedAddressRanges::new();
        assert_eq!(ranges.single_span(), None);
        assert_eq!(ranges.insert(0x1000, 0), SpanInsertOutcome::AlreadyCovered);

        assert_eq!(ranges.insert(0x1000, 0x2000), SpanInsertOutcome::Extended);
        assert_eq!(ranges.single_span(), Some((0x1000, 0x3000)));
        assert_eq!(
            ranges.insert(0x1200, 0x100),
            SpanInsertOutcome::AlreadyCovered
        );
        assert_eq!(
            ranges.insert(0x1000, 0x2000),
            SpanInsertOutcome::AlreadyCovered
        );

        // Adjacent extension coalesces into a single span.
        assert_eq!(ranges.insert(0x3000, 0x500), SpanInsertOutcome::Extended);
        assert_eq!(ranges.single_span(), Some((0x1000, 0x3500)));

        // Disjoint span breaks single_span until bridged.
        assert_eq!(ranges.insert(0x4000, 0x500), SpanInsertOutcome::Extended);
        assert_eq!(ranges.single_span(), None);
        assert_eq!(
            ranges.insert(0x4100, 0x100),
            SpanInsertOutcome::AlreadyCovered
        );

        assert_eq!(ranges.insert(0x3500, 0xb00), SpanInsertOutcome::Extended);
        assert_eq!(ranges.single_span(), Some((0x1000, 0x4500)));
    }
}
