//! Position-ordered chunked index over a buffer's live marker chain.
//!
//! GNU Emacs stores buffer markers on a single unordered intrusive linked list
//! (`BUF_MARKERS`), so every `insert` and `delete` scans all `M` markers in
//! `O(M)` time even when almost all markers lie strictly before the edit point
//! (e.g. Magit building/washing a status buffer with thousands of section
//! markers).
//!
//! `BufferTextStorage` retains the authoritative weak GC chain `markers_head`
//! (keeping `LispMarker` at 32 bytes and GC `unchain_dead_markers` unchanged)
//! and lazily builds a [`MarkerPositionIndex`] once a buffer crosses
//! [`INDEX_BUILD_THRESHOLD`] markers and experiences an edit.
//!
//! # Soundness against GC
//!
//! Whenever `TaggedHeap::unchain_dead_markers` splices out at least one dead
//! `MarkerObj`, it bumps [`MarkerUnchainEpoch`]. Before any edit reads the
//! index, [`MarkerIndexState`] verifies that its `observed_epoch` matches
//! [`current_marker_unchain_epoch`]; on any mismatch the cached index is
//! discarded and rebuilt strictly from the live `markers_head` chain before
//! any cached pointer is dereferenced.

use neovm_value::tagged::gc::{MarkerUnchainEpoch, current_marker_unchain_epoch};
use neovm_value::tagged::header::{MarkerObj, VecLikeHeader};
use neovm_value::value::Value;

use super::marker_data::{
    apply_marker_data_delta, marker_data_anchor, marker_data_byte_pos, set_marker_data_anchor,
};
use super::position::EmacsBytePos;
use super::text::{TextEditRange, TextExtent, TextExtentDelta};

/// Minimum marker count before building a position index on edit.
/// Ordinary buffers with fewer markers pay zero heap allocation and scan
/// the short intrusive chain directly.
pub(super) const INDEX_BUILD_THRESHOLD: usize = 24;

const CHUNK_TARGET: usize = 64;
const CHUNK_SPLIT_LEN: usize = 128;

#[derive(Clone, Copy, Debug)]
struct MarkerEntry {
    bytepos: EmacsBytePos,
    ptr: *mut MarkerObj,
}

#[derive(Debug)]
struct MarkerChunk {
    min_pos: EmacsBytePos,
    max_pos: EmacsBytePos,
    entries: Vec<MarkerEntry>,
}

impl MarkerChunk {
    fn from_entries(entries: Vec<MarkerEntry>) -> Self {
        debug_assert!(!entries.is_empty());
        let min_pos = entries[0].bytepos;
        let max_pos = entries[entries.len() - 1].bytepos;
        Self {
            min_pos,
            max_pos,
            entries,
        }
    }

    #[inline]
    fn refresh_bounds(&mut self) {
        debug_assert!(!self.entries.is_empty());
        self.min_pos = self.entries[0].bytepos;
        self.max_pos = self.entries[self.entries.len() - 1].bytepos;
    }
}

/// Two-level sorted chunked array of `(EmacsBytePos, *mut MarkerObj)` ordered
/// non-decreasingly by `bytepos`.
///
/// Invariants:
/// - Every chunk is non-empty and `chunk.min_pos == chunk.entries[0].bytepos`,
///   `chunk.max_pos == chunk.entries.last().bytepos`.
/// - Within every chunk, `entries` is sorted non-decreasingly by `bytepos`.
/// - Across adjacent chunks, `chunks[i].max_pos <= chunks[i + 1].min_pos`.
/// - Every live `MarkerObj` on the owning buffer's `markers_head` chain
///   appears exactly once with `entry.bytepos == (*entry.ptr).data.bytepos`.
#[derive(Debug, Default)]
pub(super) struct MarkerPositionIndex {
    chunks: Vec<MarkerChunk>,
    len: usize,
}

impl MarkerPositionIndex {
    /// Build a fresh index from the live intrusive marker chain.
    ///
    /// # Safety
    /// Every non-null node reachable from `head` must be a live `MarkerObj`.
    pub(super) unsafe fn from_live_chain(head: *mut MarkerObj) -> Self {
        let mut entries = Vec::new();
        let mut curr = head;
        while !curr.is_null() {
            // SAFETY: caller guarantees every reachable chain node is live.
            let data = unsafe { &(*curr).data };
            entries.push(MarkerEntry {
                bytepos: marker_data_byte_pos(data),
                ptr: curr,
            });
            curr = data.next_marker_ptr();
        }
        Self::from_entries_unsorted(entries)
    }

    fn from_entries_unsorted(mut entries: Vec<MarkerEntry>) -> Self {
        let len = entries.len();
        if len == 0 {
            return Self::default();
        }
        // `chain_splice_at_head` prepends markers, so buffers that create
        // markers in ascending position order (e.g. Magit washing a buffer
        // top-to-bottom) yield a descending chain. Reversing first makes the
        // common case already sorted in O(M).
        entries.reverse();
        if !entries.windows(2).all(|w| w[0].bytepos <= w[1].bytepos) {
            entries.sort_unstable_by_key(|e| e.bytepos);
        }
        let mut chunks = Vec::with_capacity(len.div_ceil(CHUNK_TARGET));
        let mut iter = entries.into_iter();
        while iter.len() > 0 {
            let take = iter.len().min(CHUNK_TARGET);
            let mut chunk_entries = Vec::with_capacity(CHUNK_SPLIT_LEN);
            chunk_entries.extend(iter.by_ref().take(take));
            chunks.push(MarkerChunk::from_entries(chunk_entries));
        }
        let index = Self { chunks, len };
        index.debug_assert_invariants();
        index
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn insert(&mut self, bytepos: EmacsBytePos, ptr: *mut MarkerObj) {
        let entry = MarkerEntry { bytepos, ptr };
        if self.chunks.is_empty() {
            let mut entries = Vec::with_capacity(CHUNK_SPLIT_LEN);
            entries.push(entry);
            self.chunks.push(MarkerChunk::from_entries(entries));
            self.len = 1;
            return;
        }
        // O(1) fast path for appending at or after the last marker (typical
        // when building a buffer sequentially at EOB).
        let last_idx = self.chunks.len() - 1;
        let chunk_idx = if bytepos >= self.chunks[last_idx].max_pos {
            last_idx
        } else {
            let idx = self.chunks.partition_point(|c| c.max_pos < bytepos);
            idx.min(last_idx)
        };
        let chunk = &mut self.chunks[chunk_idx];
        if bytepos >= chunk.max_pos {
            chunk.entries.push(entry);
            chunk.max_pos = bytepos;
        } else {
            let pos = chunk.entries.partition_point(|e| e.bytepos <= bytepos);
            chunk.entries.insert(pos, entry);
            if pos == 0 {
                chunk.min_pos = bytepos;
            }
        }
        self.len += 1;
        if self.chunks[chunk_idx].entries.len() > CHUNK_SPLIT_LEN {
            self.split_chunk(chunk_idx);
        }
        self.debug_assert_invariants();
    }

    fn split_chunk(&mut self, chunk_idx: usize) {
        let chunk = &mut self.chunks[chunk_idx];
        let mid = chunk.entries.len() / 2;
        let mut right_entries = Vec::with_capacity(CHUNK_SPLIT_LEN);
        right_entries.extend(chunk.entries.drain(mid..));
        chunk.refresh_bounds();
        let right = MarkerChunk::from_entries(right_entries);
        self.chunks.insert(chunk_idx + 1, right);
    }

    pub(super) fn remove(&mut self, bytepos: EmacsBytePos, ptr: *mut MarkerObj) -> bool {
        if self.chunks.is_empty() {
            return false;
        }
        let first_chunk = self.chunks.partition_point(|c| c.max_pos < bytepos);
        for chunk_idx in first_chunk..self.chunks.len() {
            if self.chunks[chunk_idx].min_pos > bytepos {
                break;
            }
            let entries = &mut self.chunks[chunk_idx].entries;
            let start = entries.partition_point(|e| e.bytepos < bytepos);
            for idx in start..entries.len() {
                if entries[idx].bytepos > bytepos {
                    break;
                }
                if entries[idx].ptr == ptr {
                    entries.remove(idx);
                    self.len -= 1;
                    if entries.is_empty() {
                        self.chunks.remove(chunk_idx);
                    } else {
                        self.chunks[chunk_idx].refresh_bounds();
                    }
                    self.debug_assert_invariants();
                    return true;
                }
            }
        }
        // Fallback linear scan by pointer in case a caller ever bypassed the
        // buffer seam; debug builds assert this never happens.
        debug_assert!(
            false,
            "MarkerPositionIndex::remove missed ptr {:?} at bytepos {}",
            ptr,
            bytepos.get()
        );
        self.remove_by_ptr_linear(ptr)
    }

    fn remove_by_ptr_linear(&mut self, ptr: *mut MarkerObj) -> bool {
        for chunk_idx in 0..self.chunks.len() {
            if let Some(pos) = self.chunks[chunk_idx]
                .entries
                .iter()
                .position(|e| e.ptr == ptr)
            {
                self.chunks[chunk_idx].entries.remove(pos);
                self.len -= 1;
                if self.chunks[chunk_idx].entries.is_empty() {
                    self.chunks.remove(chunk_idx);
                } else {
                    self.chunks[chunk_idx].refresh_bounds();
                }
                self.debug_assert_invariants();
                return true;
            }
        }
        false
    }

    pub(super) fn move_entry(
        &mut self,
        old_bytepos: EmacsBytePos,
        new_bytepos: EmacsBytePos,
        ptr: *mut MarkerObj,
    ) {
        if old_bytepos == new_bytepos {
            return;
        }
        let removed = self.remove(old_bytepos, ptr);
        if removed {
            self.insert(new_bytepos, ptr);
        }
    }

    /// Adjust markers for an insertion of `extent` at `insert_pos`.
    ///
    /// - Markers with `bytepos > insert_pos` shift by `+extent`.
    /// - Markers with `bytepos == insert_pos && insertion_type() == true`
    ///   (`After`) shift by `+extent`.
    /// - Markers strictly before `insert_pos` are skipped in `O(log(M / 64))`.
    ///
    /// # Safety
    /// Every `MarkerObj` pointer in this index must be live and exclusively
    /// mutable for the buffer edit.
    pub(super) unsafe fn adjust_for_insert(
        &mut self,
        insert_pos: EmacsBytePos,
        extent: TextExtent,
    ) {
        let first_chunk = self.chunks.partition_point(|c| c.max_pos < insert_pos);
        if first_chunk == self.chunks.len() {
            return;
        }
        let insert_delta = TextExtentDelta::insertion(extent);
        let mut moved_after: Vec<MarkerEntry> = Vec::new();
        let mut has_empty_chunk = false;

        for chunk_idx in first_chunk..self.chunks.len() {
            let chunk = &mut self.chunks[chunk_idx];
            let start_idx = if chunk.min_pos >= insert_pos {
                0
            } else {
                chunk.entries.partition_point(|e| e.bytepos < insert_pos)
            };

            if chunk.entries[start_idx].bytepos > insert_pos {
                // Fast path: every entry from `start_idx` onward is strictly
                // after `insert_pos`, so shifting in place preserves order.
                for entry in &mut chunk.entries[start_idx..] {
                    // SAFETY: caller guarantees every indexed MarkerObj is live.
                    let data = unsafe { &mut (*entry.ptr).data };
                    apply_marker_data_delta(data, insert_delta);
                    entry.bytepos = marker_data_byte_pos(data);
                }
                chunk.refresh_bounds();
                continue;
            }

            // Equal-`insert_pos` run (possibly followed by `> insert_pos` in
            // the same chunk). Pull `After` markers at `insert_pos` out into
            // `moved_after` so any `Before` markers at `insert_pos` (including
            // in later chunks) stay strictly ordered before shifted markers.
            let mut write_idx = start_idx;
            let len = chunk.entries.len();
            for read_idx in start_idx..len {
                let mut entry = chunk.entries[read_idx];
                // SAFETY: caller guarantees every indexed MarkerObj is live.
                let data = unsafe { &mut (*entry.ptr).data };
                if entry.bytepos == insert_pos {
                    if data.insertion_type() {
                        apply_marker_data_delta(data, insert_delta);
                        entry.bytepos = marker_data_byte_pos(data);
                        moved_after.push(entry);
                    } else {
                        chunk.entries[write_idx] = entry;
                        write_idx += 1;
                    }
                } else {
                    apply_marker_data_delta(data, insert_delta);
                    entry.bytepos = marker_data_byte_pos(data);
                    chunk.entries[write_idx] = entry;
                    write_idx += 1;
                }
            }
            chunk.entries.truncate(write_idx);
            if chunk.entries.is_empty() {
                has_empty_chunk = true;
            } else {
                chunk.refresh_bounds();
            }
        }

        if has_empty_chunk {
            self.chunks.retain(|c| !c.entries.is_empty());
        }
        if !moved_after.is_empty() {
            self.len -= moved_after.len();
            for entry in moved_after {
                self.insert(entry.bytepos, entry.ptr);
            }
        }
        self.debug_assert_invariants();
    }

    /// Adjust markers strictly after `insert_pos` (ignoring `insertion_type`
    /// at `insert_pos`), matching GNU `adjust_markers_for_replace`'s insert half.
    ///
    /// # Safety
    /// Every `MarkerObj` pointer in this index must be live and exclusively
    /// mutable for the buffer edit.
    pub(super) unsafe fn adjust_for_insert_strict_after(
        &mut self,
        insert_pos: EmacsBytePos,
        extent: TextExtent,
    ) {
        let first_chunk = self.chunks.partition_point(|c| c.max_pos <= insert_pos);
        if first_chunk == self.chunks.len() {
            return;
        }
        let insert_delta = TextExtentDelta::insertion(extent);
        for chunk in &mut self.chunks[first_chunk..] {
            let start_idx = if chunk.min_pos > insert_pos {
                0
            } else {
                chunk.entries.partition_point(|e| e.bytepos <= insert_pos)
            };
            for entry in &mut chunk.entries[start_idx..] {
                // SAFETY: caller guarantees every indexed MarkerObj is live.
                let data = unsafe { &mut (*entry.ptr).data };
                apply_marker_data_delta(data, insert_delta);
                entry.bytepos = marker_data_byte_pos(data);
            }
            chunk.refresh_bounds();
        }
        self.debug_assert_invariants();
    }

    /// Adjust markers for deleting `range`:
    /// - `bytepos <= byte_start`: untouched (skipped in `O(log(M / 64))`).
    /// - `byte_start < bytepos <= byte_end`: collapse to `range.start_anchor()`.
    /// - `bytepos > byte_end`: shift by `-range.extent()`.
    ///
    /// # Safety
    /// Every `MarkerObj` pointer in this index must be live and exclusively
    /// mutable for the buffer edit.
    pub(super) unsafe fn adjust_for_delete(&mut self, range: TextEditRange) {
        let byte_start = range.byte_start();
        let byte_end = range.byte_end();
        let first_chunk = self.chunks.partition_point(|c| c.max_pos <= byte_start);
        if first_chunk == self.chunks.len() {
            return;
        }
        let delete_delta = TextExtentDelta::deletion(range.extent());
        let start_anchor = range.start_anchor();
        for chunk in &mut self.chunks[first_chunk..] {
            let start_idx = if chunk.min_pos > byte_start {
                0
            } else {
                chunk.entries.partition_point(|e| e.bytepos <= byte_start)
            };
            for entry in &mut chunk.entries[start_idx..] {
                // SAFETY: caller guarantees every indexed MarkerObj is live.
                let data = unsafe { &mut (*entry.ptr).data };
                if entry.bytepos > byte_end {
                    apply_marker_data_delta(data, delete_delta);
                    entry.bytepos = marker_data_byte_pos(data);
                } else {
                    set_marker_data_anchor(data, start_anchor);
                    entry.bytepos = byte_start;
                }
            }
            chunk.refresh_bounds();
        }
        self.debug_assert_invariants();
    }

    /// Adjust markers for replacing non-empty `old_range` with `new_extent`:
    /// - `bytepos <= byte_start`: untouched (skipped in `O(log(M / 64))`).
    /// - `byte_start < bytepos < byte_end`: collapse to `old_range.start_anchor()`.
    /// - `bytepos >= byte_end`: shift by `new_extent - old_range.extent()`.
    ///
    /// # Safety
    /// Every `MarkerObj` pointer in this index must be live and exclusively
    /// mutable for the buffer edit.
    pub(super) unsafe fn adjust_for_replace(
        &mut self,
        old_range: TextEditRange,
        new_extent: TextExtent,
    ) {
        debug_assert!(!old_range.is_empty());
        let byte_start = old_range.byte_start();
        let byte_end = old_range.byte_end();
        let first_chunk = self.chunks.partition_point(|c| c.max_pos <= byte_start);
        if first_chunk == self.chunks.len() {
            return;
        }
        let replace_delta = TextExtentDelta::replacement(old_range.extent(), new_extent);
        let start_anchor = old_range.start_anchor();
        for chunk in &mut self.chunks[first_chunk..] {
            let start_idx = if chunk.min_pos > byte_start {
                0
            } else {
                chunk.entries.partition_point(|e| e.bytepos <= byte_start)
            };
            for entry in &mut chunk.entries[start_idx..] {
                // SAFETY: caller guarantees every indexed MarkerObj is live.
                let data = unsafe { &mut (*entry.ptr).data };
                if entry.bytepos >= byte_end {
                    apply_marker_data_delta(data, replace_delta);
                    entry.bytepos = marker_data_byte_pos(data);
                } else {
                    set_marker_data_anchor(data, start_anchor);
                    entry.bytepos = byte_start;
                }
            }
            chunk.refresh_bounds();
        }
        self.debug_assert_invariants();
    }

    /// Advance every marker sitting exactly at `pos` by `extent`.
    ///
    /// # Safety
    /// Every `MarkerObj` pointer in this index must be live and exclusively
    /// mutable for the buffer edit.
    pub(super) unsafe fn advance_at_position(&mut self, pos: EmacsBytePos, extent: TextExtent) {
        let first_chunk = self.chunks.partition_point(|c| c.max_pos < pos);
        if first_chunk == self.chunks.len() {
            return;
        }
        let insert_delta = TextExtentDelta::insertion(extent);
        let mut moved = Vec::new();
        let mut has_empty_chunk = false;

        for chunk_idx in first_chunk..self.chunks.len() {
            let chunk = &mut self.chunks[chunk_idx];
            if chunk.min_pos > pos {
                break;
            }
            let start_idx = chunk.entries.partition_point(|e| e.bytepos < pos);
            let mut write_idx = start_idx;
            let len = chunk.entries.len();
            for read_idx in start_idx..len {
                let mut entry = chunk.entries[read_idx];
                if entry.bytepos == pos {
                    // SAFETY: caller guarantees every indexed MarkerObj is live.
                    let data = unsafe { &mut (*entry.ptr).data };
                    apply_marker_data_delta(data, insert_delta);
                    entry.bytepos = marker_data_byte_pos(data);
                    moved.push(entry);
                } else {
                    chunk.entries[write_idx] = entry;
                    write_idx += 1;
                }
            }
            chunk.entries.truncate(write_idx);
            if chunk.entries.is_empty() {
                has_empty_chunk = true;
            } else {
                chunk.refresh_bounds();
            }
        }

        if has_empty_chunk {
            self.chunks.retain(|c| !c.entries.is_empty());
        }
        if !moved.is_empty() {
            self.len -= moved.len();
            for entry in moved {
                self.insert(entry.bytepos, entry.ptr);
            }
        }
        self.debug_assert_invariants();
    }

    /// Collect GNU `record_marker_adjustments` undo records for markers inside
    /// `range` without scanning markers outside `[byte_start, byte_end]`.
    ///
    /// # Safety
    /// Every `MarkerObj` pointer in this index must be live.
    pub(super) unsafe fn collect_delete_adjustments(
        &self,
        range: TextEditRange,
    ) -> Vec<(Value, i64)> {
        let byte_start = range.byte_start();
        let byte_end = range.byte_end();
        let from1 = range.char_start().to_lisp().as_i64();
        let to1 = range.char_end().to_lisp().as_i64();
        let mut adjustments = Vec::new();
        let first_chunk = self.chunks.partition_point(|c| c.max_pos < byte_start);
        for chunk in &self.chunks[first_chunk..] {
            if chunk.min_pos > byte_end {
                break;
            }
            let start_idx = if chunk.min_pos >= byte_start {
                0
            } else {
                chunk.entries.partition_point(|e| e.bytepos < byte_start)
            };
            for entry in &chunk.entries[start_idx..] {
                if entry.bytepos > byte_end {
                    break;
                }
                // SAFETY: caller guarantees every indexed MarkerObj is live.
                let data = unsafe { &(*entry.ptr).data };
                let charpos1 = marker_data_anchor(data).char_pos().to_lisp().as_i64();
                if from1 <= charpos1 && charpos1 <= to1 {
                    let target = if data.insertion_type() { to1 } else { from1 };
                    let adjustment = target - charpos1;
                    if adjustment != 0 {
                        // SAFETY: `entry.ptr` is a live `MarkerObj` whose
                        // first field is `VecLikeHeader`.
                        let value =
                            unsafe { Value::from_veclike_ptr(entry.ptr as *const VecLikeHeader) };
                        adjustments.push((value, adjustment));
                    }
                }
            }
        }
        adjustments
    }

    #[cfg(debug_assertions)]
    fn debug_assert_invariants(&self) {
        let mut total = 0usize;
        let mut prev_max: Option<EmacsBytePos> = None;
        for chunk in &self.chunks {
            debug_assert!(!chunk.entries.is_empty(), "empty MarkerChunk");
            debug_assert_eq!(chunk.min_pos, chunk.entries[0].bytepos);
            debug_assert_eq!(
                chunk.max_pos,
                chunk.entries[chunk.entries.len() - 1].bytepos
            );
            if let Some(pm) = prev_max {
                debug_assert!(pm <= chunk.min_pos, "MarkerChunk ordering violated");
            }
            for w in chunk.entries.windows(2) {
                debug_assert!(
                    w[0].bytepos <= w[1].bytepos,
                    "MarkerChunk internal ordering violated"
                );
            }
            prev_max = Some(chunk.max_pos);
            total += chunk.entries.len();
        }
        debug_assert_eq!(total, self.len, "MarkerPositionIndex len mismatch");
    }

    #[cfg(not(debug_assertions))]
    #[inline]
    fn debug_assert_invariants(&self) {}
}

/// Lifecycle state of a buffer's optional marker position index.
#[derive(Debug)]
pub(super) enum MarkerIndexState {
    /// Below threshold or invalidated; edits scan the short chain directly
    /// until `approx_len >= INDEX_BUILD_THRESHOLD` (or GC epoch mismatch).
    Unindexed {
        approx_len: usize,
        observed_epoch: MarkerUnchainEpoch,
    },
    /// Active position-ordered index synchronized with `markers_head` at
    /// `observed_epoch`.
    Indexed {
        index: MarkerPositionIndex,
        observed_epoch: MarkerUnchainEpoch,
    },
}

impl Default for MarkerIndexState {
    fn default() -> Self {
        Self::Unindexed {
            approx_len: 0,
            observed_epoch: current_marker_unchain_epoch(),
        }
    }
}

impl MarkerIndexState {
    pub(super) fn invalidate(&mut self) {
        *self = Self::Unindexed {
            approx_len: 0,
            observed_epoch: current_marker_unchain_epoch(),
        };
    }

    /// Record a newly spliced marker on `markers_head`.
    pub(super) fn on_register(&mut self, bytepos: EmacsBytePos, ptr: *mut MarkerObj) {
        let now = current_marker_unchain_epoch();
        match self {
            Self::Unindexed {
                approx_len,
                observed_epoch,
            } => {
                if *observed_epoch == now {
                    *approx_len += 1;
                } else {
                    // GC unchained at least one marker since our last count;
                    // mark unknown-high so the next edit recounts/rebuilds.
                    *approx_len = INDEX_BUILD_THRESHOLD;
                    *observed_epoch = now;
                }
            }
            Self::Indexed {
                index,
                observed_epoch,
            } => {
                if *observed_epoch == now {
                    index.insert(bytepos, ptr);
                } else {
                    // GC unchained dead markers; defer rebuild until next edit.
                    *self = Self::Unindexed {
                        approx_len: INDEX_BUILD_THRESHOLD,
                        observed_epoch: now,
                    };
                }
            }
        }
    }

    /// Record a removed marker from `markers_head`.
    pub(super) fn on_remove(&mut self, old_bytepos: EmacsBytePos, ptr: *mut MarkerObj) {
        let now = current_marker_unchain_epoch();
        match self {
            Self::Unindexed {
                approx_len,
                observed_epoch,
            } => {
                if *observed_epoch == now {
                    *approx_len = approx_len.saturating_sub(1);
                } else {
                    *approx_len = INDEX_BUILD_THRESHOLD;
                    *observed_epoch = now;
                }
            }
            Self::Indexed {
                index,
                observed_epoch,
            } => {
                if *observed_epoch == now {
                    let _ = index.remove(old_bytepos, ptr);
                } else {
                    *self = Self::Unindexed {
                        approx_len: INDEX_BUILD_THRESHOLD,
                        observed_epoch: now,
                    };
                }
            }
        }
    }

    /// Record an in-place move of an already-chained marker.
    pub(super) fn on_move(
        &mut self,
        old_bytepos: EmacsBytePos,
        new_bytepos: EmacsBytePos,
        ptr: *mut MarkerObj,
    ) {
        if old_bytepos == new_bytepos {
            return;
        }
        let now = current_marker_unchain_epoch();
        if let Self::Indexed {
            index,
            observed_epoch,
        } = self
        {
            if *observed_epoch == now {
                index.move_entry(old_bytepos, new_bytepos, ptr);
            } else {
                *self = Self::Unindexed {
                    approx_len: INDEX_BUILD_THRESHOLD,
                    observed_epoch: now,
                };
            }
        }
    }

    /// Ensure the index is synchronized with `markers_head` if this buffer is
    /// large enough to benefit from indexed edits; returns `Some(&mut index)`
    /// when indexed, or `None` when the buffer is small enough for a direct
    /// chain walk.
    ///
    /// # Safety
    /// Every non-null node reachable from `markers_head` must be a live
    /// `MarkerObj`.
    pub(super) unsafe fn prepare_for_edit(
        &mut self,
        markers_head: *mut MarkerObj,
    ) -> Option<&mut MarkerPositionIndex> {
        if markers_head.is_null() {
            let now = current_marker_unchain_epoch();
            *self = Self::Unindexed {
                approx_len: 0,
                observed_epoch: now,
            };
            return None;
        }
        let now = current_marker_unchain_epoch();
        let needs_rebuild = match self {
            Self::Indexed { observed_epoch, .. } => *observed_epoch != now,
            Self::Unindexed {
                approx_len,
                observed_epoch,
            } => *observed_epoch != now || *approx_len >= INDEX_BUILD_THRESHOLD,
        };
        if needs_rebuild {
            // SAFETY: caller guarantees every reachable chain node is live.
            let built = unsafe { MarkerPositionIndex::from_live_chain(markers_head) };
            if built.len() >= INDEX_BUILD_THRESHOLD {
                *self = Self::Indexed {
                    index: built,
                    observed_epoch: now,
                };
            } else {
                *self = Self::Unindexed {
                    approx_len: built.len(),
                    observed_epoch: now,
                };
            }
        }
        match self {
            Self::Indexed { index, .. } => Some(index),
            Self::Unindexed { .. } => None,
        }
    }
}

#[cfg(test)]
#[path = "marker_index/tests/marker_index_test.rs"]
mod tests;
