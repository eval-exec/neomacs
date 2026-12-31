//! Buffer text storage.
//!
//! GNU Emacs separates per-buffer metadata from the underlying text object.
//! `BufferText` is the first local seam toward that design. It owns the
//! Lisp-visible text semantics while the concrete byte storage backend remains
//! hidden behind a private enum.

use std::cell::{Cell, OnceCell, Ref, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::{Rc, Weak};

use neovm_value::value::Value;

#[cfg(any(test, feature = "test-support"))]
use super::buffer::Buffer;
use super::buffer::{BufferId, InsertionType};

/// A prepared interval table belongs to the calling Lisp mutator. Scratch
/// roots keep new plists alive through undo allocation until publication.
#[derive(Debug)]
#[must_use = "publish the prepared properties or abandon the edit before changing storage"]
pub(in crate::buffer) struct PreparedCasingProperties {
    state: PreparedCasingPropertyState,
    mutator: std::marker::PhantomData<*const ()>,
}

/// A detached table and its calling mutator's scratch roots are owned together.
/// Publication or abandonment drops the guard only after the table is consumed.
#[derive(Debug)]
enum PreparedCasingPropertyState {
    Unneeded,
    Inherit {
        replacement: TextPropertyTable,
        roots: crate::buffer::text_props::CasingPropertyRoots,
    },
}

/// What ends a line when lines are counted (GNU `display_count_lines`,
/// src/xdisp.c).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineEnd {
    /// `\n` alone.
    Newline,
    /// `\n` or `\r`: `selective-display` is non-nil and not an integer, so a
    /// `\r` hides the rest of its line and counts as a line end.
    NewlineOrCarriageReturn,
}
use super::gap_buffer::{BUF_BYTES_MAX, GAP_BYTES_DFL, GAP_BYTES_MIN};
use super::marker_data::{
    apply_marker_data_delta, marker_data_anchor, marker_data_byte_pos, set_marker_data_anchor,
};
use super::marker_index::MarkerIndexState;
use super::position::{
    CharLen, CharPos0, CharRange, EmacsByteLen, EmacsBytePos, EmacsByteRange, LispCharPos1,
    TextPositionAnchor, TextPositionBounds,
};

/// Witness that every character in a buffer occupies exactly one Emacs byte
/// (`Z == Z_BYTE` in GNU `src/search.c`), carrying the buffer's end byte
/// position.
///
/// The fields are private so only [`BufferText::single_byte_chars_end`] can
/// mint a witness after verifying `char_len == emacs_byte_len`, and the
/// lifetime ties the witness to the shared borrow of [`BufferText`] so it
/// cannot outlive a `&mut BufferText` (or `&mut Buffer`) edit that could insert
/// multibyte characters and invalidate `Z == Z_BYTE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SingleByteBufferEnd<'a>(EmacsBytePos, std::marker::PhantomData<&'a BufferText>);

impl SingleByteBufferEnd<'_> {
    /// Convert a 0-based buffer byte position into a 0-based character
    /// position using the proven single-byte identity (`Z == Z_BYTE`),
    /// clamping to the buffer end.
    #[inline(always)]
    pub fn byte_to_char_pos(self, pos: EmacsBytePos) -> CharPos0 {
        CharPos0::new(pos.min(self.0).get())
    }

    /// Convert a 0-based buffer byte position into a 1-based Lisp character
    /// position using the proven single-byte identity (`Z == Z_BYTE`),
    /// clamping to the buffer end.
    #[inline(always)]
    pub fn byte_to_lisp_char_pos(self, pos: EmacsBytePos) -> LispCharPos1 {
        self.byte_to_char_pos(pos).to_lisp()
    }

    /// The proven end byte position of this single-byte buffer.
    #[inline(always)]
    pub const fn byte_end(self) -> EmacsBytePos {
        self.0
    }
}
use super::syntax_cache::{Invalidation, SyntaxCacheState};
use super::text::backend::TextBackend;
use super::text::{
    BufferTextBackendKind, BufferTextBytesSnapshot, GapCompatState,
    ImplementedBufferTextBackendKind, TextEditRange, TextExtent, TextExtentDelta, TextInsertion,
    TextMetrics, TextReplacement,
};
#[cfg(test)]
use super::text::{GapDebugLayout, TextBackendDebugLayout};
use super::text_index::TextLineIndex;
#[cfg(any(test, feature = "test-support"))]
use super::text_props::PropertyInterval;
use super::text_props::{
    BorrowedIntervalPlist, PointPropertyRead, SyntaxNeutralPlists, SyntaxPrivatePlists,
    SyntaxPropertyRunEnd, SyntaxScanPlists, TextPropertyTable,
};

#[cfg(not(any(test, feature = "test-support")))]
mod line_index;
#[cfg(any(test, feature = "test-support"))]
pub mod line_index;
use line_index::LineIndexRole;

#[cfg(any(test, feature = "test-support"))]
static CHAR_POS_TO_EMACS_BYTE_POS_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn reset_char_pos_to_emacs_byte_pos_call_count() {
    CHAR_POS_TO_EMACS_BYTE_POS_CALLS.store(0, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn char_pos_to_emacs_byte_pos_call_count() -> usize {
    CHAR_POS_TO_EMACS_BYTE_POS_CALLS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
thread_local! {
    /// Bytes copied out of buffer text on the current thread by
    /// [`BufferText::text_emacs_byte_range`] and
    /// [`BufferText::copy_emacs_byte_range_to`]: lets a test prove a reader
    /// scans in place instead of copying, without interference from parallel
    /// tests on other threads.
    static TEXT_BYTES_COPIED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static SYNTAX_CHAR_RUN_MEMO_KEY_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn text_bytes_copied() -> usize {
    TEXT_BYTES_COPIED.with(std::cell::Cell::get)
}

#[cfg(test)]
thread_local! {
    /// Nodes examined by explicit marker unlink walks on this test thread.
    /// Excludes edit adjustment and conversion scans; absent from release builds.
    static MARKER_UNLINK_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn marker_unlink_visit_count() -> usize {
    MARKER_UNLINK_VISITS.with(std::cell::Cell::get)
}

/// Bytes walked by byte->char position scans, in both the anchored
/// `BufferText` path and the gap backend's own anchor scan. Test-only: the
/// cost assertions in `buffer_text_test.rs` bound conversion work by it.
#[cfg(test)]
static BYTE_TO_CHAR_SCANNED_BYTES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(super) fn note_byte_to_char_scanned_bytes(bytes: usize) {
    BYTE_TO_CHAR_SCANNED_BYTES.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
fn take_byte_to_char_scanned_bytes() -> usize {
    BYTE_TO_CHAR_SCANNED_BYTES.swap(0, std::sync::atomic::Ordering::Relaxed)
}

/// Last successful char↔byte conversion. Reused on a subsequent query if the
/// buffer text has not changed since the entry was stored. Mirrors GNU
/// `marker.c:202-203` but uses a `BufferText` content epoch rather than
/// `chars_modiff`, so direct `BufferText` tests and non-buffer callers get the
/// same invalidation semantics as full `insdel.rs` edits.
/// One memoized syntax-prop-free run (see
/// `syntax_prop_free_run_end_at_char_pos`). `epoch == 0` never matches a live
/// buffer epoch, so the default entry is inert.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct VerifiedFontifiedSpan {
    content_epoch: u64,
    props_mutation_tick: u64,
    start: usize,
    end: usize,
}

#[derive(Clone, Copy, Default)]
struct SyntaxRunMemoEntry {
    epoch: u64,
    tick: u64,
    start: CharPos0,
    end: CharPos0,
}

/// Byte-coordinate twin of [`SyntaxRunMemoEntry`], carrying the RESOLVED
/// `syntax-table` value for the run so the byte-addressed scanners' refill
/// needs no byte<->char conversions and no interval lookup on a hit. Live
/// entries (matching `(epoch, tick)`) are traced as GC roots by
/// `BufferText::trace_text_prop_roots_with` and only populated when the
/// buffer resolves syntax properties directly without `category` / alias /
/// default fallbacks.
#[derive(Clone, Copy, Default)]
struct SyntaxByteRunMemoEntry {
    epoch: u64,
    tick: u64,
    start: u64,
    end: u64,
    value: Option<Value>,
}

/// Char-coordinate twin of [`SyntaxByteRunMemoEntry`], for the char-indexed
/// parse loop's `SyntaxPropRange`: a hit hands the resolved run to a fresh
/// scan with no interval descent and no coalescing walk. Same GC-rooting and
/// direct-property memoization contract as [`SyntaxByteRunMemoEntry`].
#[derive(Clone, Copy, Default)]
struct SyntaxCharRunMemoEntry {
    epoch: u64,
    tick: u64,
    start: u64,
    end: u64,
    value: Option<Value>,
    requires_neutral_exposures: bool,
}

/// Content and syntax revisions captured after pending plist copies are
/// reconciled. Reuse only within the same synchronous buffer refill.
#[derive(Clone, Copy)]
pub(super) struct SyntaxRunMemoKey {
    epoch: u64,
    tick: u64,
}

pub(super) enum SyntaxRunMemoLookup {
    Hit((usize, usize, Option<Value>)),
    Miss(SyntaxRunMemoKey),
}

/// One synchronous scan's admission, minted only by
/// [`BufferText::syntax_scan_plists`].
///
/// The `Private` variant carries the range proof whose lifetime witness is the
/// shared table borrow at the mint; the owning `DirectSyntaxScan` also borrows
/// `&'a Buffer`, so no `&mut` buffer path is reachable while it lives and the
/// token is `!Send`. A quit poll that can run Lisp ENDS the admission; the
/// scan re-admits afterwards, the same way `PropertizeFrontier` restarts a
/// match. `Ref` survives only in `NeutralSyntaxRuns`/`SyntaxNeutralPlists`,
/// where `BufferTextStorage` and its table really sit behind a `RefCell` at
/// the mint site.
pub(super) enum SyntaxScanAdmission<'a> {
    Private(SyntaxPrivatePlists<'a>),
    NeutralExposures(NeutralSyntaxRuns<'a>),
}

/// An admitted view and the storage it came from. The first refill captures
/// the memo key. The shared storage borrow keeps it stable for the scan.
pub(super) struct NeutralSyntaxRuns<'a> {
    pub(super) plists: SyntaxNeutralPlists<'a>,
    storage: Ref<'a, BufferTextStorage>,
    key: OnceCell<SyntaxRunMemoKey>,
}

impl NeutralSyntaxRuns<'_> {
    fn memo_key(&self) -> SyntaxRunMemoKey {
        *self.key.get_or_init(|| self.storage.syntax_run_memo_key())
    }

    pub(super) fn memo_lookup(&self, pos: usize) -> Option<(usize, usize, Option<Value>)> {
        self.storage
            .find_syntax_char_run(self.memo_key(), pos, true)
    }

    pub(super) fn memo_store(&self, start: CharPos0, end: CharPos0, value: Option<Value>) {
        if start < end {
            self.storage
                .store_syntax_char_run(self.memo_key(), start, end, value, true);
        }
    }
}

/// One content mutation, in the terms the char<->byte position anchors need to
/// survive it: the edited span's start (byte, and char when the span is
/// non-empty) and the old/new extents. See
/// `BufferText::finish_backend_content_mutation_with_edit`.
#[derive(Clone, Copy, Debug)]
struct PositionEdit {
    at_byte: EmacsBytePos,
    /// `None` for a pure insertion (the anchors never need the char position
    /// of an empty span: nothing ends there).
    at_char: Option<CharPos0>,
    old: TextExtent,
    new: TextExtent,
}

impl PositionEdit {
    fn insert(at_byte: EmacsBytePos, extent: TextExtent) -> Self {
        Self {
            at_byte,
            at_char: None,
            old: TextExtent::ZERO,
            new: extent,
        }
    }

    fn replace(old_range: TextEditRange, new: TextExtent) -> Self {
        Self {
            at_byte: old_range.byte_start(),
            at_char: Some(old_range.char_start()),
            old: TextExtent::new(
                old_range
                    .char_end()
                    .saturating_offset_from(old_range.char_start()),
                old_range.byte_len(),
            ),
            new,
        }
    }

    /// Where `anchor` lands after this edit; `None` if it pointed inside the
    /// replaced span (its coordinates no longer name a position).
    fn adjust(&self, anchor: TextPositionAnchor) -> Option<TextPositionAnchor> {
        let a_byte = anchor.emacs_byte_pos().get();
        let at = self.at_byte.get();
        let old_end = at + self.old.emacs_bytes().get();
        if a_byte <= at {
            // Before the span, or exactly at its start (GNU: a marker at the
            // insertion point stays before the inserted text).
            return Some(anchor);
        }
        if a_byte < old_end {
            return None;
        }
        if a_byte == old_end {
            // At the end of a non-empty replaced span: it now names the end of
            // the replacement.
            let at_char = self.at_char?;
            return Some(TextPositionAnchor::new(
                at_char.add_len(self.new.chars()),
                self.at_byte.add_len(self.new.emacs_bytes()),
            ));
        }
        // Strictly after: shift by the delta (signed).
        let chars = (anchor.char_pos().get() as i64 + self.new.chars().get() as i64
            - self.old.chars().get() as i64) as usize;
        let bytes = (a_byte as i64 + self.new.emacs_bytes().get() as i64
            - self.old.emacs_bytes().get() as i64) as usize;
        Some(TextPositionAnchor::new(
            CharPos0::new(chars),
            EmacsBytePos::new(bytes),
        ))
    }
}

const POSITION_CACHE_SLOTS: usize = 4;

#[derive(Clone, Copy, Default)]
struct PositionCache {
    /// BufferText content epoch when entries were stored. Zero = invalid.
    epoch: u64,
    len: u8,
    next: u8,
    entries: [TextPositionAnchor; POSITION_CACHE_SLOTS],
}

impl PositionCache {
    #[inline]
    fn is_valid_for(self, content_epoch: u64) -> bool {
        self.epoch != 0 && self.epoch == content_epoch && self.len > 0
    }

    #[inline]
    fn find_char(self, content_epoch: u64, target: CharPos0) -> Option<EmacsBytePos> {
        if !self.is_valid_for(content_epoch) {
            return None;
        }
        for anchor in &self.entries[..self.len as usize] {
            if anchor.char_pos() == target {
                return Some(anchor.emacs_byte_pos());
            }
        }
        None
    }

    #[inline]
    fn find_byte(self, content_epoch: u64, target: EmacsBytePos) -> Option<CharPos0> {
        if !self.is_valid_for(content_epoch) {
            return None;
        }
        for anchor in &self.entries[..self.len as usize] {
            if anchor.emacs_byte_pos() == target {
                return Some(anchor.char_pos());
            }
        }
        None
    }

    #[inline]
    fn consider_char_bounds(
        self,
        content_epoch: u64,
        target: CharPos0,
        bounds: &mut TextPositionBounds,
    ) {
        if !self.is_valid_for(content_epoch) {
            return;
        }
        for &anchor in &self.entries[..self.len as usize] {
            bounds.consider_char_anchor(target, anchor);
        }
    }

    #[inline]
    fn consider_byte_bounds(
        self,
        content_epoch: u64,
        target: EmacsBytePos,
        bounds: &mut TextPositionBounds,
    ) {
        if !self.is_valid_for(content_epoch) {
            return;
        }
        for &anchor in &self.entries[..self.len as usize] {
            bounds.consider_byte_anchor(target, anchor);
        }
    }

    #[inline]
    fn record(mut self, content_epoch: u64, anchor: TextPositionAnchor) -> Self {
        if self.epoch != content_epoch {
            self.epoch = content_epoch;
            self.entries[0] = anchor;
            self.len = 1;
            self.next = 1;
            return self;
        }
        for existing in &self.entries[..self.len as usize] {
            if existing.char_pos() == anchor.char_pos() {
                return self;
            }
        }
        let slot = self.next as usize % POSITION_CACHE_SLOTS;
        self.entries[slot] = anchor;
        if (self.len as usize) < POSITION_CACHE_SLOTS {
            self.len += 1;
        }
        self.next = ((slot + 1) % POSITION_CACHE_SLOTS) as u8;
        self
    }

    fn adjust_for_edit(self, new_epoch: u64, edit: PositionEdit) -> Self {
        if self.epoch == 0 || self.len == 0 {
            return Self::default();
        }
        let mut adjusted = Self {
            epoch: new_epoch,
            len: 0,
            next: 0,
            entries: [TextPositionAnchor::default(); POSITION_CACHE_SLOTS],
        };
        for &anchor in &self.entries[..self.len as usize] {
            if let Some(moved) = edit.adjust(anchor) {
                adjusted.entries[adjusted.len as usize] = moved;
                adjusted.len += 1;
            }
        }
        if adjusted.len == 0 {
            Self::default()
        } else {
            adjusted.next = adjusted.len % POSITION_CACHE_SLOTS as u8;
            adjusted
        }
    }
}

/// A bracket already proven to contain only single-byte characters. Reusing
/// it avoids finding the same anchors again for nearby conversions. Unlike
/// individual anchors, the proof is discarded after every content edit.
#[derive(Clone, Copy, Default)]
struct SingleBytePositionSpan {
    epoch: u64,
    start: TextPositionAnchor,
    len: EmacsByteLen,
}

impl SingleBytePositionSpan {
    fn from_bounds(epoch: u64, bounds: TextPositionBounds) -> Option<Self> {
        let start = bounds.below();
        let end = bounds.above();
        let bytes = end.emacs_byte_pos().get() - start.emacs_byte_pos().get();
        let chars = end.char_pos().get() - start.char_pos().get();
        // An exact-anchor query must not evict a useful span with one point.
        (bytes != 0 && bytes == chars).then_some(Self {
            epoch,
            start,
            len: EmacsByteLen::new(bytes),
        })
    }

    fn char_to_byte(self, epoch: u64, target: CharPos0) -> Option<EmacsBytePos> {
        if self.epoch == 0 || self.epoch != epoch {
            return None;
        }
        let offset = target.get().checked_sub(self.start.char_pos().get())?;
        (offset <= self.len.get()).then(|| {
            self.start
                .emacs_byte_pos()
                .add_len(EmacsByteLen::new(offset))
        })
    }

    fn byte_to_char(self, epoch: u64, target: EmacsBytePos) -> Option<CharPos0> {
        if self.epoch == 0 || self.epoch != epoch {
            return None;
        }
        let offset = target
            .get()
            .checked_sub(self.start.emacs_byte_pos().get())?;
        (offset <= self.len.get()).then(|| self.start.char_pos().add_len(CharLen::new(offset)))
    }

    #[inline]
    fn try_merge(self, other: Self) -> Option<Self> {
        if self.epoch == 0 || self.epoch != other.epoch {
            return None;
        }
        let a_start = self.start.emacs_byte_pos().get();
        let a_end = a_start + self.len.get();
        let b_start = other.start.emacs_byte_pos().get();
        let b_end = b_start + other.len.get();
        if a_end < b_start || b_end < a_start {
            return None;
        }
        let a_delta = a_start - self.start.char_pos().get();
        let b_delta = b_start - other.start.char_pos().get();
        if a_delta != b_delta {
            return None;
        }
        let merged_start_byte = a_start.min(b_start);
        let merged_end_byte = a_end.max(b_end);
        let start = if a_start <= b_start {
            self.start
        } else {
            other.start
        };
        Some(Self {
            epoch: self.epoch,
            start,
            len: EmacsByteLen::new(merged_end_byte - merged_start_byte),
        })
    }
}

/// 4-slot interior-mutable cache of verified all-single-byte spans for the
/// current content epoch. Eliminates `anchor_cache` borrows and binary searches
/// when jumping across multiple ASCII regions of a mostly-ASCII multibyte file
/// (e.g. `etc/ORG-NEWS` has 92% of its 329 KB in three giant ASCII spans).
#[derive(Clone, Default)]
struct SingleByteSpanRing {
    slots: [Cell<SingleBytePositionSpan>; 4],
    cursor: Cell<u8>,
}

impl SingleByteSpanRing {
    #[inline]
    fn clear(&self) {
        for slot in &self.slots {
            slot.set(SingleBytePositionSpan::default());
        }
        self.cursor.set(0);
    }

    #[inline]
    fn char_to_byte(&self, epoch: u64, target: CharPos0) -> Option<EmacsBytePos> {
        for slot in &self.slots {
            if let Some(pos) = slot.get().char_to_byte(epoch, target) {
                return Some(pos);
            }
        }
        None
    }

    #[inline]
    fn byte_to_char(&self, epoch: u64, target: EmacsBytePos) -> Option<CharPos0> {
        for slot in &self.slots {
            if let Some(pos) = slot.get().byte_to_char(epoch, target) {
                return Some(pos);
            }
        }
        None
    }

    #[inline]
    fn remember(&self, span: SingleBytePositionSpan) {
        for slot in &self.slots {
            if let Some(merged) = slot.get().try_merge(span) {
                slot.set(merged);
                return;
            }
        }
        let idx = (self.cursor.get() as usize) & 3;
        self.slots[idx].set(span);
        self.cursor.set(self.cursor.get().wrapping_add(1));
    }
}

#[cfg(not(any(test, feature = "test-support")))]
struct BufferTextStorage {
    metrics: TextMetrics,
    /// Copy-on-write text bytes, the same pattern as `text_props`. Under
    /// `NEOMACS_TEXT_SNAPSHOT=share` a layout snapshot shares them with an
    /// `Rc` bump; every mutation goes through [`backend_mut`], which copies
    /// only while a snapshot still holds the old bytes (counted by
    /// `text_snapshot::buffer_text_cow_copies`). `Rc` has no `DerefMut`, so
    /// the compiler forces every mutation site through that one function.
    backend: Rc<TextBackend>,
    content_epoch: u64,
    virtual_gap: GapCompatState,
    modified_tick: i64,
    chars_modified_tick: i64,
    /// GNU `BUF_UNCHANGED_MODIFIED` (`src/buffer.c:634`, `src/xdisp.c:18303`):
    /// initialized to 1 and snapped to `modified_tick` at each accurate
    /// redisplay ack in [`BufferText::reset_unchanged_region`].
    unchanged_modified: i64,
    /// Tracks `modified_tick` at the last text-PROPERTY change (GNU has no
    /// direct analog; mirrors `chars_modified_tick` for char edits). Lets
    /// redisplay distinguish "appearance changed" (face/display/invisible
    /// props) from "text changed" without conflating the two. Bumped only via
    /// [`BufferText::record_text_property_modification`].
    props_modified_tick: i64,
    /// GNU `BEG_UNCHANGED` analog (incremental-layout Phase 3, spec §6): the
    /// number of chars at the buffer START that are unchanged since the last
    /// redisplay ack. `i64::MAX` means "fully unchanged" (no edit since reset).
    /// Composed by `min` across edits; survives position shifts because it is a
    /// COUNT from the end, not an absolute position.
    beg_unchanged: i64,
    /// GNU `END_UNCHANGED` analog: chars at the buffer END unchanged since ack.
    end_unchanged: i64,
    /// The start of the earliest TEXT-PROPERTY change since the ack, as a
    /// char count from the buffer start (`i64::MAX` = none). GNU records a
    /// property change over `[b, e)` as starting one char EARLIER
    /// (`modify_text_properties` runs `BUF_COMPUTE_UNCHANGED (buf, b - 1, e)`,
    /// textprop.c:87), and that one char is what makes a jit-lock
    /// `fontified nil` write from the start of the line fail
    /// `text_outside_line_unchanged_p` -- i.e. what decides whether GNU's
    /// one-line optimization redraws the mode line. `beg_unchanged` above
    /// deliberately does not apply the shift (the layout engine widens by its
    /// own box-topology lookbehind); this field lets the mode-line gate
    /// reproduce GNU's accounting exactly.
    prop_beg_unchanged: i64,
    /// `text_props.mutation_tick()` snapped at the last
    /// [`BufferText::reset_unchanged_region`]. Lets incremental layout verify
    /// that no other window reset the text-property dirty accumulator in
    /// between (including after an internal raw `text_props_*` write that did
    /// not advance `modified_tick`).
    unchanged_text_props_mutation_tick: u64,
    /// Earliest 0-based char position touched by ANY `TextPropertyTable`
    /// mutation (tracked Lisp builtins OR raw internal `text_props_*` writes)
    /// since the last [`BufferText::reset_unchanged_region`]. `i64::MAX` means
    /// no property-table mutation has occurred since the ack.
    text_props_dirty_start: i64,
    save_modified_tick: i64,
    /// Copy-on-write text-property table. Shared via `Rc` so a layout snapshot
    /// (`BufferText::clone` / `Buffer::text_snapshot`, taken every redisplay)
    /// is O(1) instead of deep-copying the whole interval tree per frame.
    /// Mutations go through `Rc::make_mut`, which copies only while a snapshot
    /// still holds the old table -- and snapshots are dropped before the next
    /// mutation, so it copies ~never. Because you cannot obtain `&mut
    /// TextPropertyTable` from `&Rc<_>` except via `make_mut`, the compiler
    /// forces every mutation site to opt in; no site can silently share-mutate.
    text_props: Rc<TextPropertyTable>,
    /// Head of the intrusive per-buffer marker chain (GNU `buffer->own_text.markers`).
    /// Authoritative since T6; the parallel `Vec<MarkerEntry>` was deleted in T7.
    markers_head: *mut neovm_value::tagged::header::MarkerObj,
    /// Optional position-ordered chunked index over `markers_head` built lazily
    /// once a buffer exceeds `INDEX_BUILD_THRESHOLD` markers, turning O(M)
    /// marker-adjustment walks into O(log M + K) where K is markers at/after
    /// the edit point. Invalidated automatically on `MarkerUnchainEpoch`.
    marker_index: RefCell<MarkerIndexState>,
    /// Interior-mutable last-query cache for char↔byte conversion.
    pos_cache: Cell<PositionCache>,
    single_byte_span: SingleByteSpanRing,
    /// Internal (non-Lisp-visible) anchor positions populated on long scans.
    /// Invalidated wholesale when the content epoch advances.
    anchor_cache: RefCell<Vec<TextPositionAnchor>>,
    /// Content epoch at which the anchor_cache is valid.
    /// Mismatch triggers a wholesale clear on next read.
    anchor_cache_key: Cell<u64>,
    /// Round-robin replacement cursor for the anchor ring.
    anchor_cache_cursor: Cell<usize>,
    /// Memo ring for `syntax_prop_free_run_end_at_char_pos` (see its doc).
    syntax_run_memo: RefCell<[SyntaxRunMemoEntry; 4]>,
    syntax_run_memo_cursor: Cell<usize>,
    /// Monotonic-revision verified-fontified span cache for
    /// `first_unfontified_position_in_state`: when `content_epoch` and
    /// `text_props.fontified_span_revision()` still match, every character in
    /// `[start, end)` is already proven to carry a non-nil raw `fontified`
    /// property (immune to `restore-buffer-modified-p` tick rollbacks and
    /// shared automatically across indirect buffers).
    verified_fontified_span: Cell<VerifiedFontifiedSpan>,
    /// Byte-coordinate run memo for the byte-addressed syntax scanners.
    syntax_byte_run_memo: RefCell<[SyntaxByteRunMemoEntry; 4]>,
    syntax_byte_run_memo_cursor: Cell<usize>,
    /// Char-coordinate resolved-run memo for the parse loop's prop cache.
    syntax_char_run_memo: RefCell<[SyntaxCharRunMemoEntry; 4]>,
    syntax_char_run_memo_cursor: Cell<usize>,
    /// Safe restart positions for `back_comment`'s forward re-parse (see
    /// [`SyntaxSafePositions`]). Per storage, so indirect buffers share it
    /// and `buffer-swap-text` carries it with the text it describes.
    syntax_safe_positions: RefCell<SyntaxSafePositions>,
    /// The text line index (`NEOVM_TEXT_LINE_INDEX`, see `line_index`):
    /// `None` until a line query on large enough live text builds it.
    /// Outside the shared `backend`; a snapshot shares the `Rc`.
    text_index: RefCell<Option<Rc<TextLineIndex>>>,
    /// Set by a snapshot that would have used an index this live text did
    /// not have; the live text builds one at its next snapshot. Shared by a
    /// live text and its snapshots; created only while the knob is on.
    text_index_demand: OnceCell<Rc<Cell<bool>>>,
    line_index_role: LineIndexRole,
    /// Identity of and invalidation notes for the syntax parse cache (P3.4,
    /// stage-3 C7). Outside the copy-on-write backend: a snapshot starts with
    /// a fresh identity and no notes (P3.0 §3.9).
    syntax_cache: SyntaxCacheState,
    /// Recorded syntax-parse runs. The text crate stores its cache here and
    /// downcasts it; this crate never names that type. A snapshot starts
    /// empty, so a clone does not copy another storage's runs. Indirect
    /// buffers share this storage, so they share the slot, and
    /// `buffer-swap-text` moves it with the text.
    syntax_parse_body: RefCell<Option<Box<dyn std::any::Any>>>,
    /// Debug witness that a take of `syntax_parse_body` is in progress on this
    /// storage. Takes never span Lisp, so a nested take is a bug. Compiled out
    /// of release builds: not a thread-local, and not present in the release
    /// layout.
    #[cfg(debug_assertions)]
    syntax_parse_body_taken: Cell<bool>,
    /// Per-buffer GNU clip_changed witness. Indirect buffers share this heap
    /// allocation but retain distinct restrictions. No Buffer/JIT layout change.
    /// Kept after existing fields to avoid intentionally displacing hot fields.
    mode_line_clipped: HashSet<BufferId>,
}
#[cfg(any(test, feature = "test-support"))]
pub struct BufferTextStorage {
    metrics: TextMetrics,
    /// Copy-on-write text bytes, the same pattern as `text_props`. Under
    /// `NEOMACS_TEXT_SNAPSHOT=share` a layout snapshot shares them with an
    /// `Rc` bump; every mutation goes through [`backend_mut`], which copies
    /// only while a snapshot still holds the old bytes (counted by
    /// `text_snapshot::buffer_text_cow_copies`). `Rc` has no `DerefMut`, so
    /// the compiler forces every mutation site through that one function.
    backend: Rc<TextBackend>,
    pub(crate) content_epoch: u64,
    virtual_gap: GapCompatState,
    modified_tick: i64,
    chars_modified_tick: i64,
    /// GNU `BUF_UNCHANGED_MODIFIED` (`src/buffer.c:634`, `src/xdisp.c:18303`):
    /// initialized to 1 and snapped to `modified_tick` at each accurate
    /// redisplay ack in [`BufferText::reset_unchanged_region`].
    unchanged_modified: i64,
    /// Tracks `modified_tick` at the last text-PROPERTY change (GNU has no
    /// direct analog; mirrors `chars_modified_tick` for char edits). Lets
    /// redisplay distinguish "appearance changed" (face/display/invisible
    /// props) from "text changed" without conflating the two. Bumped only via
    /// [`BufferText::record_text_property_modification`].
    props_modified_tick: i64,
    /// GNU `BEG_UNCHANGED` analog (incremental-layout Phase 3, spec §6): the
    /// number of chars at the buffer START that are unchanged since the last
    /// redisplay ack. `i64::MAX` means "fully unchanged" (no edit since reset).
    /// Composed by `min` across edits; survives position shifts because it is a
    /// COUNT from the end, not an absolute position.
    beg_unchanged: i64,
    /// GNU `END_UNCHANGED` analog: chars at the buffer END unchanged since ack.
    end_unchanged: i64,
    /// The start of the earliest TEXT-PROPERTY change since the ack, as a
    /// char count from the buffer start (`i64::MAX` = none). GNU records a
    /// property change over `[b, e)` as starting one char EARLIER
    /// (`modify_text_properties` runs `BUF_COMPUTE_UNCHANGED (buf, b - 1, e)`,
    /// textprop.c:87), and that one char is what makes a jit-lock
    /// `fontified nil` write from the start of the line fail
    /// `text_outside_line_unchanged_p` -- i.e. what decides whether GNU's
    /// one-line optimization redraws the mode line. `beg_unchanged` above
    /// deliberately does not apply the shift (the layout engine widens by its
    /// own box-topology lookbehind); this field lets the mode-line gate
    /// reproduce GNU's accounting exactly.
    prop_beg_unchanged: i64,
    /// `text_props.mutation_tick()` snapped at the last
    /// [`BufferText::reset_unchanged_region`]. Lets incremental layout verify
    /// that no other window reset the text-property dirty accumulator in
    /// between (including after an internal raw `text_props_*` write that did
    /// not advance `modified_tick`).
    unchanged_text_props_mutation_tick: u64,
    /// Earliest 0-based char position touched by ANY `TextPropertyTable`
    /// mutation (tracked Lisp builtins OR raw internal `text_props_*` writes)
    /// since the last [`BufferText::reset_unchanged_region`]. `i64::MAX` means
    /// no property-table mutation has occurred since the ack.
    text_props_dirty_start: i64,
    save_modified_tick: i64,
    /// Copy-on-write text-property table. Shared via `Rc` so a layout snapshot
    /// (`BufferText::clone` / `Buffer::text_snapshot`, taken every redisplay)
    /// is O(1) instead of deep-copying the whole interval tree per frame.
    /// Mutations go through `Rc::make_mut`, which copies only while a snapshot
    /// still holds the old table -- and snapshots are dropped before the next
    /// mutation, so it copies ~never. Because you cannot obtain `&mut
    /// TextPropertyTable` from `&Rc<_>` except via `make_mut`, the compiler
    /// forces every mutation site to opt in; no site can silently share-mutate.
    text_props: Rc<TextPropertyTable>,
    /// Head of the intrusive per-buffer marker chain (GNU `buffer->own_text.markers`).
    /// Authoritative since T6; the parallel `Vec<MarkerEntry>` was deleted in T7.
    markers_head: *mut neovm_value::tagged::header::MarkerObj,
    /// Optional position-ordered chunked index over `markers_head` built lazily
    /// once a buffer exceeds `INDEX_BUILD_THRESHOLD` markers, turning O(M)
    /// marker-adjustment walks into O(log M + K) where K is markers at/after
    /// the edit point. Invalidated automatically on `MarkerUnchainEpoch`.
    marker_index: RefCell<MarkerIndexState>,
    /// Interior-mutable last-query cache for char↔byte conversion.
    pos_cache: Cell<PositionCache>,
    single_byte_span: SingleByteSpanRing,
    /// Internal (non-Lisp-visible) anchor positions populated on long scans.
    /// Invalidated wholesale when the content epoch advances.
    anchor_cache: RefCell<Vec<TextPositionAnchor>>,
    /// Content epoch at which the anchor_cache is valid.
    /// Mismatch triggers a wholesale clear on next read.
    anchor_cache_key: Cell<u64>,
    /// Round-robin replacement cursor for the anchor ring.
    anchor_cache_cursor: Cell<usize>,
    /// Memo ring for `syntax_prop_free_run_end_at_char_pos` (see its doc).
    syntax_run_memo: RefCell<[SyntaxRunMemoEntry; 4]>,
    syntax_run_memo_cursor: Cell<usize>,
    /// Monotonic-revision verified-fontified span cache for
    /// `first_unfontified_position_in_state`: when `content_epoch` and
    /// `text_props.fontified_span_revision()` still match, every character in
    /// `[start, end)` is already proven to carry a non-nil raw `fontified`
    /// property (immune to `restore-buffer-modified-p` tick rollbacks and
    /// shared automatically across indirect buffers).
    verified_fontified_span: Cell<VerifiedFontifiedSpan>,
    /// Byte-coordinate run memo for the byte-addressed syntax scanners.
    syntax_byte_run_memo: RefCell<[SyntaxByteRunMemoEntry; 4]>,
    syntax_byte_run_memo_cursor: Cell<usize>,
    /// Char-coordinate resolved-run memo for the parse loop's prop cache.
    syntax_char_run_memo: RefCell<[SyntaxCharRunMemoEntry; 4]>,
    syntax_char_run_memo_cursor: Cell<usize>,
    /// Safe restart positions for `back_comment`'s forward re-parse (see
    /// [`SyntaxSafePositions`]). Per storage, so indirect buffers share it
    /// and `buffer-swap-text` carries it with the text it describes.
    syntax_safe_positions: RefCell<SyntaxSafePositions>,
    /// The text line index (`NEOVM_TEXT_LINE_INDEX`, see `line_index`):
    /// `None` until a line query on large enough live text builds it.
    /// Outside the shared `backend`; a snapshot shares the `Rc`.
    text_index: RefCell<Option<Rc<TextLineIndex>>>,
    /// Set by a snapshot that would have used an index this live text did
    /// not have; the live text builds one at its next snapshot. Shared by a
    /// live text and its snapshots; created only while the knob is on.
    text_index_demand: OnceCell<Rc<Cell<bool>>>,
    line_index_role: LineIndexRole,
    /// Identity of and invalidation notes for the syntax parse cache (P3.4,
    /// stage-3 C7). Outside the copy-on-write backend: a snapshot starts with
    /// a fresh identity and no notes (P3.0 §3.9).
    syntax_cache: SyntaxCacheState,
    /// Recorded syntax-parse runs. The text crate stores its cache here and
    /// downcasts it; this crate never names that type. A snapshot starts
    /// empty, so a clone does not copy another storage's runs. Indirect
    /// buffers share this storage, so they share the slot, and
    /// `buffer-swap-text` moves it with the text.
    syntax_parse_body: RefCell<Option<Box<dyn std::any::Any>>>,
    /// Debug witness that a take of `syntax_parse_body` is in progress on this
    /// storage. Takes never span Lisp, so a nested take is a bug. Compiled out
    /// of release builds: not a thread-local, and not present in the release
    /// layout.
    #[cfg(debug_assertions)]
    syntax_parse_body_taken: Cell<bool>,
    /// Per-buffer GNU clip_changed witness. Indirect buffers share this heap
    /// allocation but retain distinct restrictions. No Buffer/JIT layout change.
    /// Kept after existing fields to avoid intentionally displacing hot fields.
    mode_line_clipped: HashSet<BufferId>,
}

/// Validity key of a [`SyntaxSafePositions`] index: everything a forward
/// syntax parse of the accessible text reads. `content_epoch` and
/// `syntax_prop_tick` are the key the syntax run memos already trust for the
/// text and its syntax-relevant properties.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SyntaxSafeKey {
    pub(crate) content_epoch: u64,
    pub(crate) syntax_prop_tick: u64,
    pub(crate) begv: usize,
    pub(crate) table_bits: usize,
    pub(crate) char_table_tick: u64,
    pub(crate) honor_props: bool,
    pub(crate) escape_quotes_ender: bool,
}

/// Char positions (ascending) where a forward parse from BEGV, with no stop
/// conditions, was about to scan a character outside every comment and
/// string. A fresh parse started at such a position computes the same
/// comment/string state at every later position as the parse from BEGV did,
/// so `back_comment`'s lossage re-parse can start at the nearest one instead
/// of at BEGV. Recorded and consumed only in `syntax::back_comment_reparse`.
#[derive(Clone, Debug, Default)]
#[doc(hidden)]
pub struct SyntaxSafePositions {
    pub(crate) key: Option<SyntaxSafeKey>,
    pub(crate) points: Vec<usize>,
}

impl BufferTextStorage {
    fn syntax_run_memo_key(&self) -> SyntaxRunMemoKey {
        #[cfg(test)]
        SYNTAX_CHAR_RUN_MEMO_KEY_READS.with(|reads| reads.set(reads.get() + 1));
        SyntaxRunMemoKey {
            epoch: self.content_epoch,
            tick: self.text_props.syntax_prop_tick(),
        }
    }

    fn find_syntax_char_run(
        &self,
        SyntaxRunMemoKey { epoch, tick }: SyntaxRunMemoKey,
        pos: usize,
        admits_exposures: bool,
    ) -> Option<(usize, usize, Option<Value>)> {
        let pos = pos as u64;
        for entry in self.syntax_char_run_memo.borrow().iter() {
            if entry.epoch == epoch
                && entry.tick == tick
                && pos >= entry.start
                && pos < entry.end
                && (!entry.requires_neutral_exposures || admits_exposures)
            {
                return Some((entry.start as usize, entry.end as usize, entry.value));
            }
        }
        None
    }

    fn store_syntax_char_run(
        &self,
        SyntaxRunMemoKey { epoch, tick }: SyntaxRunMemoKey,
        start: CharPos0,
        end: CharPos0,
        value: Option<Value>,
        requires_neutral_exposures: bool,
    ) {
        let mut memo = self.syntax_char_run_memo.borrow_mut();
        let slot = self.syntax_char_run_memo_cursor.get() % memo.len();
        memo[slot] = SyntaxCharRunMemoEntry {
            epoch,
            tick,
            start: start.get() as u64,
            end: end.get() as u64,
            value,
            requires_neutral_exposures,
        };
        self.syntax_char_run_memo_cursor.set(slot + 1);
    }

    fn gap_compat_state(&self) -> GapCompatState {
        self.backend
            .real_gap_compat_state()
            .unwrap_or(self.virtual_gap)
    }

    fn uses_virtual_gap_compat_state(&self) -> bool {
        self.backend.real_gap_compat_state().is_none()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Copied content epoch (VIS read arm, lead #1052).  The field is
    /// `pub(crate)` in every arm; this getter is the only cross-crate route.
    pub(crate) fn content_epoch_for_test(&self) -> u64 {
        self.content_epoch
    }
}

/// The live text-property table, for a mutation. Copies the interval tree first
/// when a snapshot still shares it (`Rc::strong_count > 1`).
#[inline]
fn text_props_mut(table: &mut Rc<TextPropertyTable>) -> &mut TextPropertyTable {
    if Rc::strong_count(table) != 1 {
        super::text_snapshot::note_buffer_text_props_cow_copy();
    }
    Rc::make_mut(table)
}

/// The live backend, for a mutation. Copies the bytes first when a snapshot
/// still shares them (see `BufferTextStorage::backend`).
#[inline]
fn backend_mut(backend: &mut Rc<TextBackend>) -> &mut TextBackend {
    if Rc::strong_count(backend) != 1 || Rc::weak_count(backend) != 0 {
        super::text_snapshot::note_buffer_text_cow_copy(backend.metrics().emacs_byte_len().get());
    }
    Rc::make_mut(backend)
}

fn emacs_multibyte_candidate_len(lead: u8) -> usize {
    if lead < 0x80 || (0x80..0xC0).contains(&lead) {
        1
    } else if lead < 0xE0 {
        2
    } else if lead < 0xF0 {
        3
    } else if lead < 0xF8 {
        4
    } else if lead == 0xF8 {
        neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH
    } else {
        1
    }
}

#[cfg(test)]
fn multibyte_chunk_contains_char_code(chunk: &[u8], code: u32, carry: &mut Vec<u8>) -> bool {
    let mut pos = 0;
    if !carry.is_empty() {
        let expected = emacs_multibyte_candidate_len(carry[0]);
        let take = expected.saturating_sub(carry.len()).min(chunk.len());
        carry.extend_from_slice(&chunk[..take]);
        pos += take;
        if carry.len() < expected {
            return false;
        }

        let (decoded, len) = neovm_value::emacs_char::string_char(carry);
        if decoded.code() == code {
            return true;
        }
        if len < carry.len() {
            let remaining = carry[len..].to_vec();
            carry.clear();
            if multibyte_chunk_contains_char_code(&remaining, code, carry) {
                return true;
            }
            if !carry.is_empty() {
                if multibyte_chunk_contains_char_code(&chunk[pos..], code, carry) {
                    return true;
                }
                return false;
            }
        } else {
            carry.clear();
        }
    }

    while pos < chunk.len() {
        let expected = emacs_multibyte_candidate_len(chunk[pos]);
        let available = chunk.len() - pos;
        if available < expected {
            carry.extend_from_slice(&chunk[pos..]);
            return false;
        }

        let (decoded, len) = neovm_value::emacs_char::string_char(&chunk[pos..pos + expected]);
        if decoded.code() == code {
            return true;
        }
        pos += len;
    }
    false
}

impl Clone for BufferTextStorage {
    fn clone(&self) -> Self {
        let share = super::text_snapshot::text_snapshot_mode()
            == super::text_snapshot::TextSnapshotMode::Share;
        // `copy` keeps the old snapshot exactly: its own bytes and a copy of
        // the scan-anchor ring. `share` bumps the bytes' `Rc` and starts the
        // snapshot with an empty ring (up to 4,096 anchors, rebuilt on demand
        // like `syntax_safe_positions`); `pos_cache` still seeds it.
        let (text_index, text_index_demand) = self.line_index_for_clone();
        let (backend, anchor_cache, anchor_cache_key, anchor_cache_cursor) = if share {
            (Rc::clone(&self.backend), Vec::new(), 0, 0)
        } else {
            (
                Rc::new(TextBackend::clone(&self.backend)),
                self.anchor_cache.borrow().clone(),
                self.anchor_cache_key.get(),
                self.anchor_cache_cursor.get(),
            )
        };
        Self {
            metrics: self.metrics,
            backend,
            content_epoch: self.content_epoch,
            virtual_gap: self.virtual_gap,
            modified_tick: self.modified_tick,
            chars_modified_tick: self.chars_modified_tick,
            unchanged_modified: self.unchanged_modified,
            props_modified_tick: self.props_modified_tick,
            beg_unchanged: self.beg_unchanged,
            end_unchanged: self.end_unchanged,
            prop_beg_unchanged: self.prop_beg_unchanged,
            unchanged_text_props_mutation_tick: self.unchanged_text_props_mutation_tick,
            text_props_dirty_start: self.text_props_dirty_start,
            save_modified_tick: self.save_modified_tick,
            text_props: self.text_props.clone(),
            // Chain head intentionally not cloned: chain pointers are unique
            // per TaggedHeap; a cloned buffer starts with an empty chain and
            // rebuilds it via register_marker.
            markers_head: std::ptr::null_mut(),
            marker_index: RefCell::new(MarkerIndexState::default()),
            pos_cache: self.pos_cache.clone(),
            single_byte_span: self.single_byte_span.clone(),
            anchor_cache: RefCell::new(anchor_cache),
            anchor_cache_key: Cell::new(anchor_cache_key),
            anchor_cache_cursor: Cell::new(anchor_cache_cursor),
            syntax_run_memo: self.syntax_run_memo.clone(),
            syntax_run_memo_cursor: self.syntax_run_memo_cursor.clone(),
            verified_fontified_span: Cell::new(VerifiedFontifiedSpan::default()),
            // Snapshots do not trace syntax-run memos as GC roots; start empty
            // so no snapshot can retain untraced `Value`s.
            syntax_byte_run_memo: RefCell::new([SyntaxByteRunMemoEntry::default(); 4]),
            syntax_byte_run_memo_cursor: Cell::new(0),
            syntax_char_run_memo: RefCell::new([SyntaxCharRunMemoEntry::default(); 4]),
            syntax_char_run_memo_cursor: Cell::new(0),
            // A snapshot starts without the index; it is rebuilt on demand.
            syntax_safe_positions: RefCell::new(SyntaxSafePositions::default()),
            text_index,
            text_index_demand,
            line_index_role: LineIndexRole::Snapshot,
            syntax_cache: SyntaxCacheState::fresh(),
            syntax_parse_body: RefCell::new(None),
            #[cfg(debug_assertions)]
            syntax_parse_body_taken: Cell::new(false),
            mode_line_clipped: self.mode_line_clipped.clone(),
        }
    }
}

#[cfg(not(any(test, feature = "test-support")))]
mod source_authority;
#[cfg(any(test, feature = "test-support"))]
pub mod source_authority;
pub use source_authority::{BufferSourceAuthority, BufferSourceReadLease};

#[cfg(not(any(test, feature = "test-support")))]
pub struct BufferText {
    storage: Rc<RefCell<BufferTextStorage>>,
}
#[cfg(any(test, feature = "test-support"))]
pub struct BufferText {
    storage: Rc<RefCell<BufferTextStorage>>,
}

#[cfg(any(test, feature = "test-support"))]
impl Buffer {
    /// Scoped read of the live text storage through the buffer (VIS read
    /// arm, lead #1052).  The `text` field is `pub(crate)` in every arm and
    /// the borrow cannot escape `observe`, so the storage's
    /// interior-mutability fields stay behind the existing
    /// `with_storage_observe` fence.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn with_text_storage_observe_for_test<R>(
        &self,
        observe: impl FnOnce(&BufferTextStorage) -> R,
    ) -> R {
        self.text.with_storage_observe(observe)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl BufferText {
    /// Observe the live text storage in a read-only, scoped borrow.
    ///
    /// The `RefCell` carrier and every interior-mutability field of the
    /// storage stay private in both cfg arms, so this view exposes no
    /// `borrow_mut` route: the borrow is scoped to `observe`, the reference
    /// cannot escape the call, and the only cross-crate read of the storage
    /// is the copy getter `BufferTextStorage::content_epoch_for_test`.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn with_storage_observe<R>(
        &self,
        observe: impl FnOnce(&BufferTextStorage) -> R,
    ) -> R {
        observe(&self.storage.borrow())
    }

    /// Snapshot the anchor cache's element count and allocated capacity.
    ///
    /// Observe-only: the cache is borrowed only for this call and the result
    /// is `Copy`; no reference to the cache or its elements can escape.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn anchor_storage_snapshot(&self) -> (usize, usize) {
        let storage = self.storage.borrow();
        let anchors = storage.anchor_cache.borrow();
        (anchors.len(), anchors.capacity())
    }
}

impl Clone for BufferText {
    fn clone(&self) -> Self {
        let storage = self.storage.borrow().clone();
        Self {
            storage: Rc::new(RefCell::new(storage)),
        }
    }
}

impl Default for BufferText {
    fn default() -> Self {
        Self::new()
    }
}

/// Clears the per-storage taken witness when a syntax-parse body take
/// returns or unwinds. The guard does not hold the storage borrow, so the
/// callback can re-borrow. Debug-only, same as the flag.
#[cfg(debug_assertions)]
struct SyntaxParseBodyTakenGuard<'a> {
    storage: &'a RefCell<BufferTextStorage>,
    /// Set only after this take has claimed the flag. A nested take panics
    /// before claiming, so its guard must not clear the outer take's flag.
    armed: bool,
}

#[cfg(debug_assertions)]
impl Drop for SyntaxParseBodyTakenGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.storage.borrow().syntax_parse_body_taken.set(false);
        }
    }
}

/// Typed validation failure when restoring a buffer's gap state from a pdump
/// image (`BufferText::from_snapshot_with_backend_kind_and_gap`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[doc(hidden)]
pub enum GapRestoreError {
    #[error("buffer gap char position {gap_char_pos} exceeds text char length {total_chars}")]
    PositionOutOfRange {
        gap_char_pos: usize,
        total_chars: usize,
    },
    #[error(
        "buffer text ({text_bytes} bytes) plus gap ({gap_byte_len} bytes) exceeds limit ({max_bytes} bytes)"
    )]
    GapSizeOutOfRange {
        text_bytes: usize,
        gap_byte_len: usize,
        max_bytes: usize,
    },
}

impl BufferText {
    fn gap_compat_at_text_end(metrics: TextMetrics, byte_len: EmacsByteLen) -> GapCompatState {
        GapCompatState::new(metrics.char_end(), byte_len)
    }

    fn initial_virtual_gap_for_backend(
        backend: &TextBackend,
        metrics: TextMetrics,
        non_gap_size: EmacsByteLen,
    ) -> GapCompatState {
        backend
            .real_gap_compat_state()
            .unwrap_or_else(|| Self::gap_compat_at_text_end(metrics, non_gap_size))
    }

    fn from_backend(backend: TextBackend) -> Self {
        let metrics = backend.metrics();
        let virtual_gap = Self::initial_virtual_gap_for_backend(
            &backend,
            metrics,
            EmacsByteLen::new(GAP_BYTES_MIN),
        );
        Self {
            storage: Rc::new(RefCell::new(BufferTextStorage {
                metrics,
                backend: Rc::new(backend),
                content_epoch: 1,
                virtual_gap,
                modified_tick: 1,
                chars_modified_tick: 1,
                unchanged_modified: 1,
                props_modified_tick: 1,
                beg_unchanged: i64::MAX,
                end_unchanged: i64::MAX,
                prop_beg_unchanged: i64::MAX,
                unchanged_text_props_mutation_tick: 0,
                text_props_dirty_start: i64::MAX,
                save_modified_tick: 1,
                text_props: Rc::new(TextPropertyTable::new()),
                markers_head: std::ptr::null_mut(),
                marker_index: RefCell::new(MarkerIndexState::default()),
                pos_cache: Cell::new(PositionCache::default()),
                single_byte_span: SingleByteSpanRing::default(),
                anchor_cache: RefCell::new(Vec::new()),
                anchor_cache_key: Cell::new(0),
                anchor_cache_cursor: Cell::new(0),
                syntax_run_memo: RefCell::new([SyntaxRunMemoEntry::default(); 4]),
                syntax_run_memo_cursor: Cell::new(0),
                verified_fontified_span: Cell::new(VerifiedFontifiedSpan::default()),
                syntax_byte_run_memo: RefCell::new([SyntaxByteRunMemoEntry::default(); 4]),
                syntax_byte_run_memo_cursor: Cell::new(0),
                syntax_char_run_memo: RefCell::new([SyntaxCharRunMemoEntry::default(); 4]),
                syntax_char_run_memo_cursor: Cell::new(0),
                syntax_safe_positions: RefCell::new(SyntaxSafePositions::default()),
                text_index: RefCell::new(None),
                text_index_demand: OnceCell::new(),
                line_index_role: LineIndexRole::Live,
                syntax_cache: SyntaxCacheState::fresh(),
                syntax_parse_body: RefCell::new(None),
                #[cfg(debug_assertions)]
                syntax_parse_body_taken: Cell::new(false),
                mode_line_clipped: HashSet::new(),
            })),
        }
    }

    /// Test-only: how many scan anchors the position cache currently holds.
    #[cfg(test)]
    pub(crate) fn scan_anchor_ring_len_for_test(&self) -> usize {
        self.storage.borrow().anchor_cache.borrow().len()
    }

    fn refresh_backend_metrics(storage: &mut BufferTextStorage) {
        storage.metrics = storage.backend.metrics();
    }

    fn finish_backend_content_mutation(storage: &mut BufferTextStorage) {
        Self::refresh_backend_metrics(storage);
        storage.content_epoch = storage.content_epoch.wrapping_add(1).max(1);
        Self::invalidate_position_caches(storage);
        storage.syntax_cache.clear();
    }

    /// Like [`Self::finish_backend_content_mutation`], but for a mutation whose
    /// shape is known: the position anchors (the char<->byte cache) are
    /// ADJUSTED like markers instead of dropped. Anchors before the edited
    /// span keep their coordinates, anchors after it shift by the span's
    /// char/byte delta, anchors inside the replaced span are forgotten. GNU
    /// keeps `buf_charpos_to_bytepos` cheap across edits exactly this way (its
    /// cache is the marker chain, which `adjust_markers_for_insert/delete`
    /// move); wholesale invalidation made every syntax scan after a single
    /// inserted character re-walk thousands of bytes (`scan_backward` was 2.4%
    /// of the type-sim window for 189 `char_at` calls). The syntax-run memos
    /// are content-dependent and are still invalidated.
    fn finish_backend_content_mutation_with_edit(
        storage: &mut BufferTextStorage,
        edit: PositionEdit,
    ) {
        Self::refresh_backend_metrics(storage);
        storage.content_epoch = storage.content_epoch.wrapping_add(1).max(1);
        let epoch = storage.content_epoch;
        storage.syntax_cache.note_edit(edit.at_byte.get());
        storage.single_byte_span.clear();
        *storage.syntax_run_memo.borrow_mut() = [SyntaxRunMemoEntry::default(); 4];
        *storage.syntax_byte_run_memo.borrow_mut() = [SyntaxByteRunMemoEntry::default(); 4];
        *storage.syntax_char_run_memo.borrow_mut() = [SyntaxCharRunMemoEntry::default(); 4];
        // Small ring of recent char<->byte anchors.
        let cached = storage.pos_cache.get();
        storage.pos_cache.set(cached.adjust_for_edit(epoch, edit));
        // The scan-anchor ring (valid only if it was keyed to the previous
        // epoch; otherwise it is stale for an older reason and must clear).
        let ring_was_current =
            storage.anchor_cache_key.get() == epoch.wrapping_sub(1) && epoch.wrapping_sub(1) != 0;
        let mut ring = storage.anchor_cache.borrow_mut();
        if ring_was_current {
            ring.retain_mut(|anchor| match edit.adjust(*anchor) {
                Some(moved) => {
                    *anchor = moved;
                    true
                }
                None => false,
            });
            let len = ring.len();
            if storage.anchor_cache_cursor.get() >= len {
                storage.anchor_cache_cursor.set(0);
            }
            drop(ring);
            storage.anchor_cache_key.set(epoch);
        } else {
            ring.clear();
            drop(ring);
            storage.anchor_cache_key.set(0);
        }
    }

    fn finish_backend_shape_change(storage: &mut BufferTextStorage) {
        Self::refresh_backend_metrics(storage);
        Self::invalidate_position_caches(storage);
        storage.syntax_cache.clear();
    }

    fn virtual_gap_consume_bytes(storage: &mut BufferTextStorage, bytes: EmacsByteLen) {
        let bytes = bytes.get();
        let mut size = storage.virtual_gap.byte_len().get();
        if size < bytes {
            let need = bytes - size;
            size += need.saturating_add(GAP_BYTES_DFL);
        }
        storage.virtual_gap = storage
            .virtual_gap
            .with_byte_len(EmacsByteLen::new(size.saturating_sub(bytes)));
    }

    fn note_virtual_gap_insert(
        storage: &mut BufferTextStorage,
        pos: EmacsBytePos,
        extent: TextExtent,
    ) {
        if !storage.uses_virtual_gap_compat_state() {
            return;
        }
        let start_char = storage.backend.emacs_byte_pos_to_char_pos(pos);
        storage.virtual_gap = storage
            .virtual_gap
            .with_pos(start_char.add_len(extent.chars()));
        Self::virtual_gap_consume_bytes(storage, extent.emacs_bytes());
    }

    fn note_virtual_gap_delete(storage: &mut BufferTextStorage, range: TextEditRange) {
        if !storage.uses_virtual_gap_compat_state() {
            return;
        }
        storage.virtual_gap = GapCompatState::new(
            range.char_start(),
            storage.virtual_gap.byte_len().add_len(range.byte_len()),
        );
    }

    pub(crate) fn note_virtual_gap_identity_replace(&self, replacement: TextReplacement) {
        let mut storage = self.storage.borrow_mut();
        Self::note_virtual_gap_replace(&mut storage, replacement);
    }

    fn note_virtual_gap_replace(storage: &mut BufferTextStorage, replacement: TextReplacement) {
        if !storage.uses_virtual_gap_compat_state() {
            return;
        }
        let char_start = replacement.old_range().char_start();
        storage.virtual_gap = GapCompatState::new(
            char_start.add_len(replacement.new_extent().chars()),
            storage
                .virtual_gap
                .byte_len()
                .add_len(replacement.old_range().byte_len()),
        );
        Self::virtual_gap_consume_bytes(storage, replacement.new_extent().emacs_bytes());
    }

    fn note_virtual_gap_same_len_replace(
        storage: &mut BufferTextStorage,
        replacement: TextReplacement,
        bytes: &[u8],
    ) {
        if !storage.uses_virtual_gap_compat_state() {
            return;
        }
        let old_range = replacement.old_range();
        let gap_byte = storage
            .backend
            .char_pos_to_emacs_byte_pos(storage.virtual_gap.pos());
        let before_gap_len = if old_range.byte_start() < gap_byte {
            old_range
                .byte_end()
                .min(gap_byte)
                .saturating_offset_from(old_range.byte_start())
        } else {
            EmacsByteLen::ZERO
        };
        if before_gap_len.is_empty() {
            return;
        }

        let split_char = if before_gap_len == old_range.byte_len() {
            old_range.char_end()
        } else {
            storage
                .backend
                .emacs_byte_pos_to_char_pos(old_range.byte_start().add_len(before_gap_len))
        };
        let old_before_chars = split_char.saturating_offset_from(old_range.char_start());
        let new_before_chars = TextExtent::from_emacs_bytes(
            &bytes[..before_gap_len.get()],
            storage.backend.is_multibyte(),
        )
        .chars();
        if old_before_chars != new_before_chars {
            let delta = new_before_chars.get() as isize - old_before_chars.get() as isize;
            let pos = storage.virtual_gap.pos().get().saturating_add_signed(delta);
            storage.virtual_gap = storage.virtual_gap.with_pos(CharPos0::new(pos));
        }
    }

    fn invalidate_position_caches(storage: &mut BufferTextStorage) {
        storage.pos_cache.set(PositionCache::default());
        storage.single_byte_span.clear();
        storage.anchor_cache.borrow_mut().clear();
        storage.anchor_cache_key.set(0);
        // Default entries have epoch 0, which never matches a live epoch.
        *storage.syntax_run_memo.borrow_mut() = [SyntaxRunMemoEntry::default(); 4];
        *storage.syntax_byte_run_memo.borrow_mut() = [SyntaxByteRunMemoEntry::default(); 4];
        *storage.syntax_char_run_memo.borrow_mut() = [SyntaxCharRunMemoEntry::default(); 4];
    }

    pub(crate) fn byte_range_to_char_range(&self, range: EmacsByteRange) -> CharRange {
        // Route through the anchored conversion (pos cache + stride anchors +
        // marker chain + CONSIDER interpolation), NOT the raw backend: the
        // backend path re-scans from its own sparse {0, gap, end} anchors,
        // and this helper sits under every byte-addressed text-property
        // query and the text-property writers.
        CharRange::new(
            self.emacs_byte_pos_to_char_pos(range.start()),
            self.emacs_byte_pos_to_char_pos(range.end()),
        )
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn edit_range_for_emacs_byte_range(
        &self,
        byte_range: EmacsByteRange,
    ) -> TextEditRange {
        let char_range = self.byte_range_to_char_range(byte_range);
        TextEditRange::from_start_end(
            TextPositionAnchor::new(char_range.start(), byte_range.start()),
            TextPositionAnchor::new(char_range.end(), byte_range.end()),
        )
    }

    pub(crate) fn edit_range_for_char_range(&self, char_range: CharRange) -> TextEditRange {
        let byte_range = EmacsByteRange::new(
            self.char_pos_to_emacs_byte_pos(char_range.start()),
            self.char_pos_to_emacs_byte_pos(char_range.end()),
        );
        TextEditRange::from_start_end(
            TextPositionAnchor::new(char_range.start(), byte_range.start()),
            TextPositionAnchor::new(char_range.end(), byte_range.end()),
        )
    }

    pub(crate) fn edit_range_at_emacs_byte_pos(&self, byte_pos: EmacsBytePos) -> TextEditRange {
        let char_pos = self.emacs_byte_pos_to_char_pos(byte_pos);
        TextEditRange::empty_at(byte_pos, char_pos)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(crate) fn insertion_at_emacs_byte_pos(
        &self,
        byte_pos: EmacsBytePos,
        extent: TextExtent,
    ) -> TextInsertion {
        TextInsertion::at_anchor(
            TextPositionAnchor::new(self.emacs_byte_pos_to_char_pos(byte_pos), byte_pos),
            extent,
        )
    }

    pub fn new() -> Self {
        Self::from_backend(TextBackend::new(
            ImplementedBufferTextBackendKind::GAP_BUFFER,
        ))
    }

    #[cfg(test)]
    pub(crate) fn try_new_with_backend_kind(
        kind: BufferTextBackendKind,
    ) -> Result<Self, BufferTextBackendKind> {
        Ok(Self::new_with_backend_kind(kind.try_into()?))
    }

    pub(crate) fn new_with_backend_kind(kind: ImplementedBufferTextBackendKind) -> Self {
        Self::from_backend(TextBackend::new(kind))
    }

    pub fn from_str(text: &str) -> Self {
        Self::from_backend(TextBackend::from_str(
            text,
            ImplementedBufferTextBackendKind::GAP_BUFFER,
        ))
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn try_from_str_with_backend_kind(
        text: &str,
        kind: BufferTextBackendKind,
    ) -> Result<Self, BufferTextBackendKind> {
        Ok(Self::from_str_with_backend_kind(text, kind.try_into()?))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn from_str_with_backend_kind(
        text: &str,
        kind: ImplementedBufferTextBackendKind,
    ) -> Self {
        Self::from_backend(TextBackend::from_str(text, kind))
    }

    pub fn from_lisp_string(text: &neovm_value::heap_types::LispString) -> Self {
        Self::from_lisp_string_with_backend_kind(text, ImplementedBufferTextBackendKind::GAP_BUFFER)
    }

    pub(crate) fn from_lisp_string_with_backend_kind(
        text: &neovm_value::heap_types::LispString,
        kind: ImplementedBufferTextBackendKind,
    ) -> Self {
        Self::from_backend(TextBackend::from_emacs_bytes(
            text.as_bytes(),
            text.is_multibyte(),
            kind,
        ))
    }

    pub fn backend_kind(&self) -> BufferTextBackendKind {
        self.storage.borrow().backend.kind().public_kind()
    }

    pub(crate) fn implemented_backend_kind(&self) -> ImplementedBufferTextBackendKind {
        self.storage.borrow().backend.kind()
    }

    #[cfg(test)]
    pub(crate) fn try_convert_backend_kind(
        &self,
        kind: BufferTextBackendKind,
    ) -> Result<(), BufferTextBackendKind> {
        self.convert_backend_kind(kind.try_into()?);
        Ok(())
    }

    pub(crate) fn convert_backend_kind(&self, kind: ImplementedBufferTextBackendKind) {
        let mut storage = self.storage.borrow_mut();
        if storage.backend.kind() == kind {
            return;
        }
        let gap_compat = storage.gap_compat_state();
        let snapshot = storage.backend.snapshot();
        storage.backend = Rc::new(TextBackend::from_snapshot_with_gap_compat_state(
            snapshot, kind, gap_compat,
        ));
        storage.virtual_gap = gap_compat;
        Self::finish_backend_shape_change(&mut storage);
        storage.drop_line_index();
    }

    pub fn is_multibyte(&self) -> bool {
        self.storage.borrow().backend.is_multibyte()
    }

    pub(crate) fn set_multibyte(&self, multibyte: bool) {
        let mut storage = self.storage.borrow_mut();
        if storage.backend.is_multibyte() == multibyte {
            return;
        }
        backend_mut(&mut storage.backend).set_multibyte(multibyte);
        Self::finish_backend_content_mutation(&mut storage);
        storage.drop_line_index();
    }

    pub fn is_empty(&self) -> bool {
        self.storage.borrow().metrics.is_empty()
    }

    pub fn char_count(&self) -> CharLen {
        self.storage.borrow().metrics.char_len()
    }

    pub fn emacs_byte_len(&self) -> EmacsByteLen {
        self.storage.borrow().metrics.emacs_byte_len()
    }

    pub fn metrics(&self) -> TextMetrics {
        self.storage.borrow().metrics
    }

    pub(crate) fn gap_position_lisp(&self) -> i64 {
        self.storage.borrow().gap_compat_state().lisp_position()
    }

    pub(crate) fn gap_size_lisp(&self) -> i64 {
        self.storage.borrow().gap_compat_state().lisp_size()
    }

    pub(crate) fn dump_gap_state(&self) -> (usize, usize) {
        let gap = self.storage.borrow().gap_compat_state();
        (gap.pos().get(), gap.byte_len().get())
    }

    #[cfg(test)]
    pub(in crate::buffer) fn backend_debug_layout(&self) -> TextBackendDebugLayout {
        self.storage.borrow().backend.debug_layout()
    }

    #[cfg(test)]
    pub(in crate::buffer) fn gap_debug_layout(&self) -> Option<GapDebugLayout> {
        self.storage.borrow().backend.debug_layout().gap()
    }

    pub fn modified_tick(&self) -> i64 {
        self.storage.borrow().modified_tick
    }

    pub fn chars_modified_tick(&self) -> i64 {
        self.storage.borrow().chars_modified_tick
    }

    pub fn unchanged_modified_tick(&self) -> i64 {
        self.storage.borrow().unchanged_modified
    }

    pub fn props_modified_tick(&self) -> i64 {
        self.storage.borrow().props_modified_tick
    }

    pub fn text_props_mutation_tick(&self) -> u64 {
        self.storage.borrow().text_props.mutation_tick()
    }

    pub fn unchanged_text_props_mutation_tick(&self) -> u64 {
        self.storage.borrow().unchanged_text_props_mutation_tick
    }

    pub fn save_modified_tick(&self) -> i64 {
        self.storage.borrow().save_modified_tick
    }

    pub(crate) fn byte_at_emacs_byte_pos(&self, pos: EmacsBytePos) -> u8 {
        self.storage.borrow().backend.byte_at_emacs_byte_pos(pos)
    }

    pub fn emacs_byte_at_pos(&self, pos: EmacsBytePos) -> Option<u8> {
        self.storage.borrow().backend.emacs_byte_at_pos(pos)
    }

    pub(crate) fn char_at_emacs_byte_pos(&self, pos: EmacsBytePos) -> Option<char> {
        self.storage.borrow().backend.char_at_emacs_byte_pos(pos)
    }

    pub(crate) fn char_code_at_emacs_byte_pos(&self, pos: EmacsBytePos) -> Option<u32> {
        self.storage
            .borrow()
            .backend
            .char_code_at_emacs_byte_pos(pos)
    }

    /// Single-borrow decode of the character ending at `pos` (`pos > 0`).
    pub(crate) fn char_code_before_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        multibyte: bool,
    ) -> Option<u32> {
        let storage = self.storage.borrow();
        let total = storage.metrics.emacs_byte_len().get();
        if pos.get() == 0 || pos.get() > total {
            return None;
        }
        let mut prior = pos.get() - 1;
        if multibyte {
            let mut steps = 0usize;
            while prior > 0
                && steps < 4
                && (storage
                    .backend
                    .byte_at_emacs_byte_pos(EmacsBytePos::new(prior))
                    & 0xC0)
                    == 0x80
            {
                prior -= 1;
                steps += 1;
            }
            storage
                .backend
                .char_code_at_emacs_byte_pos(EmacsBytePos::new(prior))
        } else {
            Some(u32::from(
                storage
                    .backend
                    .byte_at_emacs_byte_pos(EmacsBytePos::new(prior)),
            ))
        }
    }

    /// Single-borrow decode of the character at 0-based `char_pos` when within
    /// total buffer bounds.
    pub(crate) fn char_code_at_char_pos(&self, char_pos: CharPos0, multibyte: bool) -> Option<u32> {
        {
            let storage = self.storage.borrow();
            let char_len = storage.metrics.char_len().get();
            if char_pos.get() >= char_len {
                return None;
            }
            if char_len == storage.metrics.emacs_byte_len().get() {
                let byte_pos = EmacsBytePos::new(char_pos.get());
                return if multibyte {
                    storage.backend.char_code_at_emacs_byte_pos(byte_pos)
                } else {
                    Some(u32::from(storage.backend.byte_at_emacs_byte_pos(byte_pos)))
                };
            }
        }
        let byte_pos = self.char_pos_to_emacs_byte_pos(char_pos);
        if multibyte {
            self.char_code_at_emacs_byte_pos(byte_pos)
        } else {
            Some(u32::from(self.byte_at_emacs_byte_pos(byte_pos)))
        }
    }

    /// Advance `anchor` by `displacement` characters in a single storage borrow
    /// when no text-property interval tree is present. Caller guarantees
    /// `anchor.char_pos() + displacement` is within `[BEGV, ZV]`.
    pub(crate) fn step_anchor_if_no_text_props(
        &self,
        anchor: TextPositionAnchor,
        displacement: i64,
        multibyte: bool,
    ) -> Option<TextPositionAnchor> {
        let target_char = CharPos0::new((anchor.char_pos().get() as i64 + displacement) as usize);
        {
            let storage = self.storage.borrow();
            if storage.text_props.interval_tree_present() {
                return None;
            }
            if displacement == 0 {
                return Some(anchor);
            }
            let total_chars = storage.metrics.char_len().get();
            let total_bytes = storage.metrics.emacs_byte_len().get();
            if total_chars == total_bytes {
                let target_byte = EmacsBytePos::new(
                    (anchor.emacs_byte_pos().get() as i64 + displacement) as usize,
                );
                return Some(TextPositionAnchor::new(target_char, target_byte));
            }
            if displacement == 1 {
                let pt_byte = anchor.emacs_byte_pos();
                let lead = storage.backend.byte_at_emacs_byte_pos(pt_byte);
                let len = if !multibyte || lead < 0x80 {
                    1
                } else {
                    neovm_value::emacs_char::bytes_by_char_head(lead).max(1)
                };
                let next_byte = EmacsBytePos::new((pt_byte.get() + len).min(total_bytes));
                return Some(TextPositionAnchor::new(target_char, next_byte));
            }
            if displacement == -1 {
                let mut prior = anchor.emacs_byte_pos().get().saturating_sub(1);
                if multibyte {
                    let mut steps = 0usize;
                    while prior > 0
                        && steps < 4
                        && (storage
                            .backend
                            .byte_at_emacs_byte_pos(EmacsBytePos::new(prior))
                            & 0xC0)
                            == 0x80
                    {
                        prior -= 1;
                        steps += 1;
                    }
                }
                return Some(TextPositionAnchor::new(
                    target_char,
                    EmacsBytePos::new(prior),
                ));
            }
        }
        // Multi-character jump in a multibyte buffer with non-ASCII text:
        // still avoids the second `byte->char` round trip.
        let target_byte = self.char_pos_to_emacs_byte_pos(target_char);
        Some(TextPositionAnchor::new(target_char, target_byte))
    }

    /// Resolve `target_char` to a paired `TextPositionAnchor` when no
    /// text-property interval tree is present.
    pub(crate) fn anchor_for_char_pos_if_no_text_props(
        &self,
        target_char: CharPos0,
    ) -> Option<TextPositionAnchor> {
        {
            let storage = self.storage.borrow();
            if storage.text_props.interval_tree_present() {
                return None;
            }
            if storage.metrics.char_len().get() == storage.metrics.emacs_byte_len().get() {
                return Some(TextPositionAnchor::new(
                    target_char,
                    EmacsBytePos::new(target_char.get()),
                ));
            }
        }
        let target_byte = self.char_pos_to_emacs_byte_pos(target_char);
        Some(TextPositionAnchor::new(target_char, target_byte))
    }

    /// Resolve `target_char` to a paired `TextPositionAnchor` regardless of
    /// whether a text-property interval tree is present (caller has already
    /// proven no point-motion hooks or intangible properties can fire).
    pub(crate) fn anchor_for_char_pos(&self, target_char: CharPos0) -> TextPositionAnchor {
        {
            let storage = self.storage.borrow();
            if storage.metrics.char_len().get() == storage.metrics.emacs_byte_len().get() {
                return TextPositionAnchor::new(target_char, EmacsBytePos::new(target_char.get()));
            }
        }
        let target_byte = self.char_pos_to_emacs_byte_pos(target_char);
        TextPositionAnchor::new(target_char, target_byte)
    }

    /// Advance `anchor` by `displacement` characters without checking
    /// text-property presence (caller has already proven no point-motion hooks
    /// or intangible properties can fire, and that `anchor.char_pos() + displacement`
    /// lies within `[BEGV, ZV]`).
    pub(crate) fn step_anchor_without_motion_hooks(
        &self,
        anchor: TextPositionAnchor,
        displacement: i64,
        multibyte: bool,
    ) -> TextPositionAnchor {
        let target_char = CharPos0::new((anchor.char_pos().get() as i64 + displacement) as usize);
        {
            let storage = self.storage.borrow();
            let total_chars = storage.metrics.char_len().get();
            let total_bytes = storage.metrics.emacs_byte_len().get();
            if total_chars == total_bytes {
                let target_byte = EmacsBytePos::new(
                    (anchor.emacs_byte_pos().get() as i64 + displacement) as usize,
                );
                return TextPositionAnchor::new(target_char, target_byte);
            }
            if displacement == 1 {
                let pt_byte = anchor.emacs_byte_pos();
                let lead = storage.backend.byte_at_emacs_byte_pos(pt_byte);
                let len = if !multibyte || lead < 0x80 {
                    1
                } else {
                    neovm_value::emacs_char::bytes_by_char_head(lead).max(1)
                };
                let next_byte = EmacsBytePos::new((pt_byte.get() + len).min(total_bytes));
                return TextPositionAnchor::new(target_char, next_byte);
            }
            if displacement == -1 {
                let mut prior = anchor.emacs_byte_pos().get().saturating_sub(1);
                if multibyte {
                    let mut steps = 0usize;
                    while prior > 0
                        && steps < 4
                        && (storage
                            .backend
                            .byte_at_emacs_byte_pos(EmacsBytePos::new(prior))
                            & 0xC0)
                            == 0x80
                    {
                        prior -= 1;
                        steps += 1;
                    }
                }
                return TextPositionAnchor::new(target_char, EmacsBytePos::new(prior));
            }
        }
        let target_byte = self.char_pos_to_emacs_byte_pos(target_char);
        TextPositionAnchor::new(target_char, target_byte)
    }

    /// See `PhysicalTextBackend::contiguous_window_at`. The returned pointer
    /// outlives the internal borrow taken here and is valid only until the
    /// next text mutation; callers must confine it to a pure-read scan.
    pub(crate) fn contiguous_window_at(&self, pos: usize) -> Option<(usize, *const u8, usize)> {
        self.storage.borrow().backend.contiguous_window_at(pos)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn text_emacs_byte_range(&self, range: EmacsByteRange) -> String {
        #[cfg(test)]
        TEXT_BYTES_COPIED.with(|count| count.set(count.get() + range.len().get()));
        self.storage.borrow().backend.text_emacs_byte_range(range)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn full_text_string(&self) -> String {
        self.text_emacs_byte_range(EmacsByteRange::from_start_len(
            EmacsBytePos::ZERO,
            self.emacs_byte_len(),
        ))
    }

    pub fn copy_emacs_byte_range_to(&self, range: EmacsByteRange, out: &mut Vec<u8>) {
        #[cfg(test)]
        TEXT_BYTES_COPIED.with(|count| count.set(count.get() + range.len().get()));
        self.storage
            .borrow()
            .backend
            .copy_emacs_byte_range_to(range, out);
    }

    pub(crate) fn for_each_emacs_byte_range_chunk<E>(
        &self,
        range: EmacsByteRange,
        f: impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        self.storage
            .borrow()
            .backend
            .for_each_emacs_byte_range_chunk(range, f)
    }

    /// Whether every byte of RANGE is below 0x80, read in place.
    pub(crate) fn emacs_byte_range_is_ascii(&self, range: EmacsByteRange) -> bool {
        self.for_each_emacs_byte_range_chunk(
            range,
            |chunk| {
                if chunk.is_ascii() { Ok(()) } else { Err(()) }
            },
        )
        .is_ok()
    }

    #[doc(hidden)]
    pub fn has_contiguous_emacs_byte_range(&self, range: EmacsByteRange) -> bool {
        self.storage
            .borrow()
            .backend
            .has_contiguous_emacs_byte_range(range)
    }

    /// See [`TextBackend::try_make_emacs_byte_range_contiguous`].
    /// Logically const — text content and every logical position are
    /// unchanged; only the gap backend's physical gap placement moves
    /// (like GNU `move_gap`, which runs freely during "read-only"
    /// searches).
    #[doc(hidden)]
    pub fn try_make_emacs_byte_range_contiguous(&self, range: EmacsByteRange) -> bool {
        let mut storage = self.storage.borrow_mut();
        // Already one piece (or a chunked backend, which never moves
        // anything): no mutation, so a shared snapshot is not copied.
        if storage.backend.has_contiguous_emacs_byte_range(range)
            || storage.backend.real_gap_compat_state().is_none()
        {
            return storage.backend.has_contiguous_emacs_byte_range(range);
        }
        backend_mut(&mut storage.backend).try_make_emacs_byte_range_contiguous(range)
    }

    #[doc(hidden)]
    pub fn with_contiguous_emacs_byte_range<R>(
        &self,
        range: EmacsByteRange,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Option<R> {
        self.storage
            .borrow()
            .backend
            .with_contiguous_emacs_byte_range(range, f)
    }

    fn emacs_byte_end_pos(&self) -> EmacsBytePos {
        EmacsBytePos::ZERO.add_len(self.storage.borrow().metrics.emacs_byte_len())
    }

    /// First `\n` in the logical emacs-byte range `[from, limit)`, or `None`.
    /// Scans the backend's contiguous chunks (gap segments) in place with no
    /// copy and stops at the first match, mirroring GNU `find_newline`
    /// (search.c) scanning forward between `BUFFER_CEILING_OF` boundaries.
    pub(crate) fn next_newline_emacs_byte(
        &self,
        from: EmacsBytePos,
        limit: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        let total = self.emacs_byte_end_pos();
        let from = from.min(total);
        let limit = limit.min(total);
        if from >= limit {
            return None;
        }
        let mut base = from;
        let mut found = None;
        let _ =
            self.for_each_emacs_byte_range_chunk::<()>(EmacsByteRange::new(from, limit), |chunk| {
                // A plain scan, deliberately. `memchr` was tried here and cost
                // indentation +0.61% instructions: this call stops at the first
                // newline, so it reads about one line, and the SIMD prologue is
                // more than the handful of bytes it saves. `memchr` earns its
                // setup in `nth_newline_emacs_byte`, which scans across many
                // lines in one go.
                match chunk.iter().position(|&b| b == b'\n') {
                    Some(off) => {
                        found = Some(base.add_len(EmacsByteLen::new(off)));
                        Err(())
                    }
                    None => {
                        base = base.add_len(EmacsByteLen::new(chunk.len()));
                        Ok(())
                    }
                }
            });
        found
    }

    /// Position just past the `n`th `\n` at or after `from` and before `limit`,
    /// with how many were actually crossed -- in ONE traversal.
    ///
    /// `forward-line N` used to call [`Self::next_newline_emacs_byte`] N times,
    /// and each call re-entered the rope to locate its starting chunk. On an
    /// LSP session with 150 diagnostics that was 25,860,294 newline scans, 228
    /// instructions each, 16.8% of the whole workload -- because the Lisp side
    /// moves to a diagnostic's line by asking for a large N, repeatedly. GNU
    /// answers the same question with a single `scan_buffer` pass, which is
    /// what this is.
    ///
    /// Stops early at `limit`, reporting the count reached; the caller decides
    /// what a short move means.
    #[doc(hidden)]
    pub fn nth_newline_emacs_byte(
        &self,
        from: EmacsBytePos,
        limit: EmacsBytePos,
        n: usize,
    ) -> (EmacsBytePos, usize) {
        let total = self.emacs_byte_end_pos();
        let from = from.min(total);
        let limit = limit.min(total);
        if n == 0 || from >= limit {
            return (from, 0);
        }
        if let Some(found) = self.line_index_nth_newline(from, limit, n) {
            return found;
        }
        self.scan_nth_newline_emacs_byte(from, limit, n)
    }

    /// [`Self::nth_newline_emacs_byte`] by scanning, for a clamped, non-empty
    /// range and `n >= 1`.
    fn scan_nth_newline_emacs_byte(
        &self,
        from: EmacsBytePos,
        limit: EmacsBytePos,
        n: usize,
    ) -> (EmacsBytePos, usize) {
        let mut base = from;
        let mut crossed = 0usize;
        let mut past_last = from;
        let _ =
            self.for_each_emacs_byte_range_chunk::<()>(EmacsByteRange::new(from, limit), |chunk| {
                let mut off = 0usize;
                while let Some(hit) = memchr::memchr(b'\n', &chunk[off..]) {
                    let at = off + hit;
                    crossed += 1;
                    past_last = base.add_len(EmacsByteLen::new(at + 1));
                    if crossed == n {
                        return Err(());
                    }
                    off = at + 1;
                    if off >= chunk.len() {
                        break;
                    }
                }
                base = base.add_len(EmacsByteLen::new(chunk.len()));
                Ok(())
            });
        (past_last, crossed)
    }

    /// Byte position of the last line terminator strictly before `from` at or
    /// after `floor`, honoring `line_end` (`\n` only, or `\n` / `\r` under
    /// `selective-display`).  Uses a backward galloping window so work is
    /// O(distance to line end), not O(from) -- the in-place analog of GNU
    /// `find_newline` scanning backward with `memrchr` / `memrchr2`.
    pub(crate) fn prev_line_end_emacs_byte(
        &self,
        from: EmacsBytePos,
        floor: EmacsBytePos,
        line_end: LineEnd,
    ) -> Option<EmacsBytePos> {
        let total = self.emacs_byte_end_pos();
        let from = from.min(total);
        let floor = floor.min(total);
        if from <= floor {
            return None;
        }
        let mut hi = from;
        let mut window = EmacsByteLen::new(256);
        while hi > floor {
            let lo = hi.saturating_sub_len(window).max(floor);
            let mut base = lo;
            let mut last = None;
            let _ =
                self.for_each_emacs_byte_range_chunk::<()>(EmacsByteRange::new(lo, hi), |chunk| {
                    let hit = match line_end {
                        LineEnd::Newline => memchr::memrchr(b'\n', chunk),
                        LineEnd::NewlineOrCarriageReturn => memchr::memrchr2(b'\n', b'\r', chunk),
                    };
                    if let Some(off) = hit {
                        last = Some(base.add_len(EmacsByteLen::new(off)));
                    }
                    base = base.add_len(EmacsByteLen::new(chunk.len()));
                    Ok::<(), ()>(())
                });
            if last.is_some() {
                return last;
            }
            if lo == floor {
                return None;
            }
            hi = lo;
            window = window.add_len(window);
        }
        None
    }

    /// Byte position of the last `\n` strictly before `from` at or after
    /// `floor`.  Work is O(distance to newline), not O(from).
    #[doc(hidden)]
    pub fn prev_newline_emacs_byte(
        &self,
        from: EmacsBytePos,
        floor: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.prev_line_end_emacs_byte(from, floor, LineEnd::Newline)
    }

    /// Number of `\n` in the logical emacs-byte range `[from, limit)`, counted
    /// over the backend's contiguous chunks with no copy (or taken from the
    /// text line index).
    #[doc(hidden)]
    pub fn count_newlines_emacs_byte(&self, from: EmacsBytePos, limit: EmacsBytePos) -> usize {
        self.count_line_ends_emacs_byte(from, limit, LineEnd::Newline)
    }

    /// Number of line ends in the logical emacs-byte range `[from, limit)`:
    /// `\n`, and with [`LineEnd::NewlineOrCarriageReturn`] `\r` too -- GNU
    /// `display_count_lines` (src/xdisp.c) under `selective-display` t.
    pub(crate) fn count_line_ends_emacs_byte(
        &self,
        from: EmacsBytePos,
        limit: EmacsBytePos,
        line_end: LineEnd,
    ) -> usize {
        let total = self.emacs_byte_end_pos();
        let from = from.min(total);
        let limit = limit.min(total);
        if from >= limit {
            return 0;
        }
        if let Some(count) = self.line_index_count(
            from,
            limit,
            line_end,
            crate::buffer::LineIndexBuild::IfLarge,
        ) {
            return count;
        }
        self.scan_line_ends_emacs_byte(from, limit, line_end)
    }

    /// [`Self::count_line_ends_emacs_byte`] by scanning, for a clamped range.
    fn scan_line_ends_emacs_byte(
        &self,
        from: EmacsBytePos,
        limit: EmacsBytePos,
        line_end: LineEnd,
    ) -> usize {
        let mut count = 0usize;
        let _ =
            self.for_each_emacs_byte_range_chunk::<()>(EmacsByteRange::new(from, limit), |chunk| {
                count += match line_end {
                    LineEnd::Newline => memchr::memchr_iter(b'\n', chunk).count(),
                    LineEnd::NewlineOrCarriageReturn => {
                        memchr::memchr2_iter(b'\n', b'\r', chunk).count()
                    }
                };
                Ok::<(), ()>(())
            });
        count
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn insert_measured_emacs_bytes(
        &mut self,
        pos: EmacsBytePos,
        bytes: &[u8],
        extent: TextExtent,
    ) {
        if bytes.is_empty() {
            return;
        }
        let mut storage = self.storage.borrow_mut();
        Self::note_virtual_gap_insert(&mut storage, pos, extent);
        backend_mut(&mut storage.backend).insert_measured_emacs_bytes(pos, bytes, extent);
        Self::finish_backend_content_mutation_with_edit(
            &mut storage,
            PositionEdit::insert(pos, extent),
        );
        if storage.text_index.get_mut().is_some() {
            Self::line_index_after_insert(&mut storage, pos, bytes);
        }
    }

    pub(crate) fn insert_measured_raw_unibyte_bytes(
        &mut self,
        pos: EmacsBytePos,
        bytes: &[u8],
        extent: TextExtent,
    ) {
        if bytes.is_empty() {
            return;
        }
        let mut storage = self.storage.borrow_mut();
        Self::note_virtual_gap_insert(&mut storage, pos, extent);
        backend_mut(&mut storage.backend).insert_measured_raw_unibyte_bytes(pos, bytes, extent);
        Self::finish_backend_content_mutation_with_edit(
            &mut storage,
            PositionEdit::insert(pos, extent),
        );
        if storage.text_index.get_mut().is_some() {
            Self::line_index_after_insert(&mut storage, pos, bytes);
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn delete_measured_range(&mut self, range: TextEditRange) {
        if range.is_empty() {
            return;
        }
        let mut storage = self.storage.borrow_mut();
        if storage.text_index.get_mut().is_some() {
            Self::line_index_before_delete(&mut storage, range.byte_range());
        }
        Self::note_virtual_gap_delete(&mut storage, range);
        backend_mut(&mut storage.backend).delete_measured_range(range);
        Self::finish_backend_content_mutation_with_edit(
            &mut storage,
            PositionEdit::replace(range, TextExtent::ZERO),
        );
        if storage.text_index.get_mut().is_some() {
            Self::line_index_after_delete(&mut storage, range.byte_start());
        }
    }

    pub(crate) fn replace_measured_range(&mut self, replacement: TextReplacement, bytes: &[u8]) {
        if replacement.old_range().is_empty() && bytes.is_empty() {
            return;
        }
        let mut storage = self.storage.borrow_mut();
        if storage.text_index.get_mut().is_some() {
            Self::line_index_before_delete(&mut storage, replacement.old_range().byte_range());
        }
        Self::note_virtual_gap_replace(&mut storage, replacement);
        backend_mut(&mut storage.backend).replace_measured_range(replacement, bytes);
        Self::finish_backend_content_mutation_with_edit(
            &mut storage,
            PositionEdit::replace(replacement.old_range(), replacement.new_extent()),
        );
        if storage.text_index.get_mut().is_some() {
            Self::line_index_after_insert(&mut storage, replacement.byte_start(), bytes);
        }
    }

    pub(crate) fn replace_same_len_measured_range(
        &mut self,
        replacement: TextReplacement,
        bytes: &[u8],
    ) {
        if replacement.old_range().is_empty() {
            return;
        }
        assert_eq!(
            replacement.old_byte_len(),
            replacement.new_byte_len(),
            "replace_same_len_range: measured old and new byte lengths must match"
        );
        let mut storage = self.storage.borrow_mut();
        if storage.text_index.get_mut().is_some() {
            Self::line_index_before_delete(&mut storage, replacement.old_range().byte_range());
        }
        Self::note_virtual_gap_same_len_replace(&mut storage, replacement, bytes);
        backend_mut(&mut storage.backend).replace_same_len_measured_range(replacement, bytes);
        Self::finish_backend_content_mutation_with_edit(
            &mut storage,
            PositionEdit::replace(replacement.old_range(), replacement.new_extent()),
        );
        if storage.text_index.get_mut().is_some() {
            Self::line_index_after_insert(&mut storage, replacement.byte_start(), bytes);
        }
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(crate) fn replace_same_len_emacs_byte_range(
        &mut self,
        range: EmacsByteRange,
        replacement: &[u8],
    ) {
        if range.is_empty() {
            return;
        }
        let edit_range = self.edit_range_for_emacs_byte_range(range);
        let new_extent = TextExtent::from_emacs_bytes(replacement, self.is_multibyte());
        self.replace_same_len_measured_range(
            TextReplacement::new(edit_range, new_extent),
            replacement,
        );
    }

    pub(crate) fn shared_clone(&self) -> Self {
        Self {
            storage: Rc::clone(&self.storage),
        }
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(crate) fn shares_storage_with(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.storage, &other.storage)
    }

    pub(crate) fn dump_text(&self) -> Vec<u8> {
        self.storage.borrow().backend.dump_text()
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(in crate::buffer) fn from_snapshot(snapshot: BufferTextBytesSnapshot) -> Self {
        Self::from_backend(TextBackend::from_snapshot(
            snapshot,
            ImplementedBufferTextBackendKind::GAP_BUFFER,
        ))
    }

    #[doc(hidden)]
    pub fn from_snapshot_with_backend_kind(
        snapshot: BufferTextBytesSnapshot,
        kind: ImplementedBufferTextBackendKind,
    ) -> Self {
        Self::from_backend(TextBackend::from_snapshot(snapshot, kind))
    }

    /// Reconstruct buffer text from a pdump snapshot and its recorded gap
    /// position (0-based char offset) and gap size in bytes, matching GNU
    /// `src/pdumper.c:2803-2807` (`own_text.gpt` / `own_text.gap_size`).
    #[doc(hidden)]
    pub fn from_snapshot_with_backend_kind_and_gap(
        snapshot: BufferTextBytesSnapshot,
        kind: ImplementedBufferTextBackendKind,
        gap_char_pos: usize,
        gap_byte_len: usize,
    ) -> Result<Self, GapRestoreError> {
        let text_bytes = snapshot.bytes().len();
        if text_bytes
            .checked_add(gap_byte_len)
            .is_none_or(|total| total > BUF_BYTES_MAX)
        {
            return Err(GapRestoreError::GapSizeOutOfRange {
                text_bytes,
                gap_byte_len,
                max_bytes: BUF_BYTES_MAX,
            });
        }
        let total_chars =
            super::text::emacs_char_count_bytes(snapshot.bytes(), snapshot.is_multibyte()).get();
        if gap_char_pos > total_chars {
            return Err(GapRestoreError::PositionOutOfRange {
                gap_char_pos,
                total_chars,
            });
        }
        let gap_state =
            GapCompatState::new(CharPos0::new(gap_char_pos), EmacsByteLen::new(gap_byte_len));
        let backend = TextBackend::from_snapshot_with_gap_compat_state(snapshot, kind, gap_state);
        let text = Self::from_backend(backend);
        {
            let mut storage = text.storage.borrow_mut();
            storage.virtual_gap = gap_state;
        }
        Ok(text)
    }

    /// Install the decoded property table on fresh, unpublished buffer text.
    #[doc(hidden)]
    pub fn with_restored_text_properties(mut self, table: TextPropertyTable) -> Self {
        let storage = Rc::get_mut(&mut self.storage)
            .expect("restoring text properties requires unique buffer storage");
        Self::install_text_properties(storage.get_mut(), table);
        self
    }

    pub fn set_modification_state(
        &self,
        modified_tick: i64,
        chars_modified_tick: i64,
        save_modified_tick: i64,
    ) {
        let mut storage = self.storage.borrow_mut();
        storage.modified_tick = modified_tick;
        storage.chars_modified_tick = chars_modified_tick;
        storage.save_modified_tick = save_modified_tick;
    }

    pub(crate) fn set_modified_tick(&self, tick: i64) {
        self.storage.borrow_mut().modified_tick = tick;
    }

    pub(crate) fn set_save_modified_tick(&self, tick: i64) {
        self.storage.borrow_mut().save_modified_tick = tick;
    }

    pub(crate) fn increment_modified_tick(&self, delta: i64) {
        self.storage.borrow_mut().modified_tick += delta;
    }

    pub(crate) fn record_char_modification(&self, delta: i64) {
        let mut storage = self.storage.borrow_mut();
        storage.modified_tick += delta;
        storage.chars_modified_tick = storage.modified_tick;
    }

    /// Record a text-PROPERTY modification: advances `modified_tick` and
    /// rejoins `props_modified_tick` to it, leaving `chars_modified_tick`
    /// untouched. The single choke point for the props tick; mirrors
    /// [`Self::record_char_modification`] for char edits.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn record_text_property_modification(&self) {
        let mut storage = self.storage.borrow_mut();
        storage.modified_tick += 1;
        storage.props_modified_tick = storage.modified_tick;
    }

    /// Compose a changed char region `[start, end)` (OLD positions, before the
    /// edit) into the unchanged-region accumulator (GNU `BUF_COMPUTE_UNCHANGED`,
    /// incremental-layout Phase 3 / spec §6). `old_z` is the buffer's char count
    /// before the edit. The prefix `[0, start)` and suffix `[end, old_z)` remain
    /// unchanged; their lengths compose by `min` across multiple edits, so the
    /// accumulated dirty span is the union of every edit since the last ack.
    pub(crate) fn note_changed_char_region(&self, start: i64, end: i64, old_z: i64) {
        let mut storage = self.storage.borrow_mut();
        storage.beg_unchanged = storage.beg_unchanged.min(start.max(0));
        storage.end_unchanged = storage.end_unchanged.min((old_z - end).max(0));
    }

    /// Record the start of a non-empty text-PROPERTY change for the GNU
    /// `BEG_UNCHANGED` accounting (see `prop_beg_unchanged`). The caller also
    /// folds the change into the ordinary accumulator.
    pub(crate) fn note_changed_property_start(&self, start: i64) {
        let mut storage = self.storage.borrow_mut();
        storage.prop_beg_unchanged = storage.prop_beg_unchanged.min(start.max(0));
    }

    /// Reset the unchanged-region accumulator to "fully unchanged" — the
    /// redisplay ack, performed at the committed (accepted) layout break, NOT on
    /// a retry/`continue` (which would under-invalidate, spec §6).
    /// Also snaps `unchanged_modified` to `modified_tick`, matching GNU
    /// `mark_window_display_accurate_1` (`src/xdisp.c:18303`).
    pub fn reset_unchanged_region(&self) {
        let mut storage = self.storage.borrow_mut();
        storage.unchanged_modified = storage.modified_tick;
        storage.unchanged_text_props_mutation_tick = storage.text_props.mutation_tick();
        storage.beg_unchanged = i64::MAX;
        storage.end_unchanged = i64::MAX;
        storage.prop_beg_unchanged = i64::MAX;
        storage.text_props_dirty_start = i64::MAX;
    }

    pub(crate) fn note_mode_line_clipped(&self, buffer: BufferId) {
        self.storage.borrow_mut().mode_line_clipped.insert(buffer);
    }

    pub(crate) fn mode_line_clipped(&self, buffer: BufferId) -> bool {
        self.storage.borrow().mode_line_clipped.contains(&buffer)
    }

    pub(crate) fn acknowledge_mode_line_clip(&self, buffer: BufferId) {
        self.storage.borrow_mut().mode_line_clipped.remove(&buffer);
    }

    /// GNU's `BEG_UNCHANGED` as a char count, with property changes counted
    /// from one char before their start exactly as `modify_text_properties`
    /// does (textprop.c:87). `None` when nothing changed since the ack.
    pub fn gnu_beg_unchanged(&self) -> Option<i64> {
        let storage = self.storage.borrow();
        if storage.beg_unchanged == i64::MAX && storage.end_unchanged == i64::MAX {
            return None;
        }
        let props = if storage.prop_beg_unchanged == i64::MAX {
            i64::MAX
        } else {
            (storage.prop_beg_unchanged - 1).max(0)
        };
        Some(storage.beg_unchanged.min(props))
    }

    /// The accumulated dirty char range `[beg, end)` since the last ack, or
    /// `None` when nothing changed. `current_z` is the buffer's CURRENT char
    /// count — the suffix length is measured from the end, so this stays correct
    /// after the edits' position shifts (insertions/deletions).
    pub fn changed_char_range(&self, current_z: i64) -> Option<(i64, i64)> {
        let storage = self.storage.borrow();
        if storage.beg_unchanged == i64::MAX && storage.end_unchanged == i64::MAX {
            return None;
        }
        let start = storage.beg_unchanged.min(current_z).max(0);
        let end = (current_z - storage.end_unchanged.min(current_z)).max(start);
        Some((start, end))
    }

    /// Lower bound on the earliest 0-based character position whose text OR
    /// text properties mutated since the last [`Self::reset_unchanged_region`].
    ///
    /// Covers both tracked edits/property builtins (`beg_unchanged`) and
    /// direct interval-tree mutations (`text_props_dirty_start`). Returns
    /// `None` when neither changed since the ack.
    pub fn effective_dirty_char_start(&self, current_z: i64) -> Option<i64> {
        let storage = self.storage.borrow();
        let tracked = if storage.beg_unchanged == i64::MAX && storage.end_unchanged == i64::MAX {
            None
        } else {
            Some(storage.beg_unchanged.min(current_z).max(0))
        };
        let raw_props = if storage.text_props_dirty_start == i64::MAX {
            None
        } else {
            Some(storage.text_props_dirty_start.min(current_z).max(0))
        };
        match (tracked, raw_props) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn emacs_byte_range_contains_char_code(
        &self,
        range: EmacsByteRange,
        code: u32,
    ) -> bool {
        if range.is_empty() {
            return false;
        }
        // Walk backend chunks directly, matching GNU's split-around-gap scan
        // shape without forcing piece-tree/rope ranges into one temporary
        // byte vector.
        let storage = self.storage.borrow();
        if !storage.backend.is_multibyte() {
            if code > 0xFF {
                return false;
            }
            return storage
                .backend
                .for_each_emacs_byte_range_chunk(range, |chunk| {
                    if chunk.iter().any(|&b| b as u32 == code) {
                        Err(())
                    } else {
                        Ok(())
                    }
                })
                .is_err();
        }

        let mut carry = Vec::with_capacity(neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH);
        if storage
            .backend
            .for_each_emacs_byte_range_chunk(range, |chunk| {
                if multibyte_chunk_contains_char_code(chunk, code, &mut carry) {
                    Err(())
                } else {
                    Ok(())
                }
            })
            .is_err()
        {
            return true;
        }
        !carry.is_empty() && neovm_value::emacs_char::string_char(&carry).0.code() == code
    }

    pub fn text_props_is_empty(&self) -> bool {
        self.storage.borrow().text_props.is_empty()
    }

    pub(crate) fn text_props_plist_facts_are_current(&self) -> bool {
        self.storage.borrow().text_props.plist_facts_are_current()
    }

    pub(crate) fn text_props_plist_facts_are_current_in_range(&self, range: CharRange) -> bool {
        self.storage
            .borrow()
            .text_props
            .plist_facts_are_current_in_range(range)
    }

    pub(crate) fn text_props_syntax_facts_are_current_in_range(&self, range: CharRange) -> bool {
        self.storage
            .borrow()
            .text_props
            .syntax_plist_facts_are_current_in_range(range)
    }

    pub(crate) fn can_ignore_syntax_properties_with_exposed_plists(&self) -> bool {
        self.storage
            .borrow()
            .text_props
            .can_ignore_syntax_properties_with_exposed_plists()
    }

    /// GNU `buffer_intervals (buffer) != NULL`: the interval tree exists,
    /// even when it currently carries no properties. Sticky across property
    /// removal; cleared only where GNU sets the tree to NULL.
    pub fn text_props_tree_present(&self) -> bool {
        self.storage.borrow().text_props.interval_tree_present()
    }

    /// Return true when every character in `range` is already proven to have a
    /// non-nil raw `fontified` text property at the current monotonic
    /// `(content_epoch, text_props.fontified_span_revision())` revision.
    pub fn is_verified_fontified_in_char_range(&self, range: CharRange) -> bool {
        let start = range.start().get();
        let end = range.end().get();
        if start >= end {
            return true;
        }
        let storage = self.storage.borrow();
        if !storage.text_props.plist_facts_are_current_in_range(range) {
            return false;
        }
        let span = storage.verified_fontified_span.get();
        span.start < span.end
            && span.content_epoch == storage.content_epoch
            && span.props_mutation_tick == storage.text_props.fontified_span_revision()
            && span.start <= start
            && end <= span.end
    }

    /// Record that every character in `range` was verified to have a non-nil
    /// raw `fontified` text property at the current monotonic revision, merging
    /// adjacent or overlapping spans at the same revision.
    pub fn record_verified_fontified_char_range(&self, range: CharRange) {
        let start = range.start().get();
        let end = range.end().get();
        if start >= end {
            return;
        }
        let storage = self.storage.borrow();
        if !storage.text_props.plist_facts_are_current_in_range(range) {
            return;
        }
        let content_epoch = storage.content_epoch;
        let props_mutation_tick = storage.text_props.fontified_span_revision();
        let prev = storage.verified_fontified_span.get();
        let next = if prev.start < prev.end
            && prev.content_epoch == content_epoch
            && prev.props_mutation_tick == props_mutation_tick
            && start <= prev.end
            && prev.start <= end
        {
            VerifiedFontifiedSpan {
                content_epoch,
                props_mutation_tick,
                start: prev.start.min(start),
                end: prev.end.max(end),
            }
        } else {
            VerifiedFontifiedSpan {
                content_epoch,
                props_mutation_tick,
                start,
                end,
            }
        };
        storage.verified_fontified_span.set(next);
    }

    /// GNU `set_buffer_intervals (buffer, NULL)` for the whole-text-delete
    /// site (`src/intervals.c:1324-1328`).
    pub(crate) fn clear_text_prop_tree_presence(&self) {
        text_props_mut(&mut self.storage.borrow_mut().text_props).clear_interval_tree_presence();
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn text_props_exposed_name_inspections_for_test(&self) -> usize {
        self.storage
            .borrow()
            .text_props
            .exposed_name_inspections_for_test()
    }

    pub fn text_props_snapshot(&self) -> TextPropertyTable {
        // Callers here (transpose-regions, pdump, buffer-copy) want an owned,
        // independent table, so deep-clone the shared inner table -- not the Rc.
        self.storage.borrow().text_props.as_ref().clone()
    }

    /// Install a prepared table after a byte-content mutation. Table-local
    /// mutation numbers can collide, so live callers must pair this operation
    /// with the content epoch. The test fixture can replace a table directly.
    pub(in crate::buffer) fn text_props_replace(&self, table: TextPropertyTable) {
        Self::install_text_properties(&mut self.storage.borrow_mut(), table);
    }

    fn install_text_properties(storage: &mut BufferTextStorage, mut table: TextPropertyTable) {
        // GNU's interval tree is persistent across edits; a table rebuilt
        // from runs must not drop the presence bit.  The explicit
        // whole-text-delete clear runs after the replacement.
        table.inherit_interval_tree_presence(&storage.text_props);
        storage.text_props = Rc::new(table);
        // Wholesale property-table replacement can alter any interval and
        // resets mutation-tick lineage; mark the full buffer dirty from 0.
        storage.text_props_dirty_start = 0;
        // A swapped-in table carries its own mutation-tick lineage, which can
        // collide with the memo's stored ticks — drop the memo outright.
        *storage.syntax_run_memo.borrow_mut() = [SyntaxRunMemoEntry::default(); 4];
        *storage.syntax_byte_run_memo.borrow_mut() = [SyntaxByteRunMemoEntry::default(); 4];
        *storage.syntax_char_run_memo.borrow_mut() = [SyntaxCharRunMemoEntry::default(); 4];
        // Same reason: the new table's syntax tick is not comparable.
        *storage.syntax_safe_positions.borrow_mut() = SyntaxSafePositions::default();
        storage.syntax_cache.clear();
        storage
            .verified_fontified_span
            .set(VerifiedFontifiedSpan::default());
    }

    /// Mutate the text-property table. When the mutation moves the table's
    /// mutation tick, records `dirty_from` into `text_props_dirty_start` so
    /// damage-bounded layout queries never miss direct interval writes. When
    /// the mutation also moves the syntax tick, the syntax parse cache notes
    /// that syntax-relevant properties may have changed at or after
    /// `syntax_from` (the first character the mutation can touch).
    #[inline]
    fn mutate_text_props<R>(
        &self,
        syntax_from: CharPos0,
        dirty_from: CharPos0,
        f: impl FnOnce(&mut TextPropertyTable) -> R,
    ) -> R {
        let mut storage = self.storage.borrow_mut();
        if Rc::strong_count(&storage.text_props) != 1 {
            super::text_snapshot::note_buffer_text_props_cow_copy();
        }
        let before_tick = storage.text_props.mutation_tick();
        let (out, delta) = TextPropertyTable::mutate_with_syntax_delta(&mut storage.text_props, f);
        if storage.text_props.mutation_tick() != before_tick {
            storage.text_props_dirty_start =
                storage.text_props_dirty_start.min(dirty_from.get() as i64);
        }
        if let Some(delta) = delta {
            storage
                .syntax_cache
                .note_prop_change(syntax_from.get(), delta.get());
        }
        out
    }

    /// The identity of this storage's syntax parse cache (stage-3 C7).
    #[inline]
    #[doc(hidden)]
    pub fn syntax_cache_id(&self) -> super::syntax_cache::SyntaxCacheId {
        self.storage.borrow().syntax_cache.id()
    }

    /// What changed since the syntax parse cache last consumed the notes.
    ///
    /// The text layer applies this to the runs stored on this text before
    /// answering from them. This crate never names that cache type.
    #[doc(hidden)]
    pub fn take_syntax_invalidation(&self) -> Invalidation {
        let storage = self.storage.borrow();
        storage
            .syntax_cache
            .take_invalidation(storage.content_epoch, storage.text_props.syntax_prop_tick())
    }

    /// Hand the text crate its syntax-parse cache and the notes since the last
    /// use.
    ///
    /// The body is taken out for the callback and stored back when it returns.
    /// Takes never span Lisp, so a nested take cannot happen: a debug build
    /// asserts that. A panic drops the body: the next lookup misses, and does
    /// not answer from a cache that never saw this invalidation. Moving the
    /// box does not copy the runs.
    #[doc(hidden)]
    pub fn with_syntax_parse_body<R>(
        &self,
        f: impl FnOnce(&mut Option<Box<dyn std::any::Any>>, Invalidation) -> R,
    ) -> R {
        #[cfg(debug_assertions)]
        let mut taken = SyntaxParseBodyTakenGuard {
            storage: &self.storage,
            armed: false,
        };
        let (mut body, invalidation) = {
            let storage = self.storage.borrow();
            #[cfg(debug_assertions)]
            {
                debug_assert!(
                    !storage.syntax_parse_body_taken.get(),
                    "syntax parse body take must not nest; takes never span Lisp"
                );
                storage.syntax_parse_body_taken.set(true);
                taken.armed = true;
            }
            let invalidation = storage
                .syntax_cache
                .take_invalidation(storage.content_epoch, storage.text_props.syntax_prop_tick());
            let body = storage.syntax_parse_body.borrow_mut().take();
            (body, invalidation)
        };
        let out = f(&mut body, invalidation);
        *self.storage.borrow().syntax_parse_body.borrow_mut() = body;
        out
    }

    /// Read the syntax-parse cache without draining invalidation notes.
    ///
    /// Invalidation removes runs and never creates a FROM, so a pending clear
    /// can still report a stale hit. A real lookup has to drain the notes.
    #[doc(hidden)]
    pub fn with_syntax_parse_body_ref<R>(
        &self,
        f: impl FnOnce(Option<&dyn std::any::Any>) -> R,
    ) -> R {
        let storage = self.storage.borrow();
        let body = storage.syntax_parse_body.borrow();
        f(body.as_deref())
    }

    #[cfg(test)]
    pub(crate) fn syntax_parse_body_is_empty(&self) -> bool {
        self.storage.borrow().syntax_parse_body.borrow().is_none()
    }

    /// The content epoch and the text-property table's syntax tick: the
    /// text-side half of a [`SyntaxSafeKey`].
    #[doc(hidden)]
    pub fn syntax_content_key(&self) -> (u64, u64) {
        let storage = self.storage.borrow();
        (storage.content_epoch, storage.text_props.syntax_prop_tick())
    }

    /// Move the safe-position index out (no borrow is held while the caller
    /// parses); hand it back with [`Self::put_syntax_safe_positions`].
    #[doc(hidden)]
    pub fn take_syntax_safe_positions(&self) -> SyntaxSafePositions {
        std::mem::take(&mut *self.storage.borrow().syntax_safe_positions.borrow_mut())
    }

    #[doc(hidden)]
    pub fn put_syntax_safe_positions(&self, index: SyntaxSafePositions) {
        *self.storage.borrow().syntax_safe_positions.borrow_mut() = index;
    }

    #[cfg(test)]
    pub(crate) fn replace_storage(
        &self,
        text: &str,
        multibyte: bool,
        text_props: TextPropertyTable,
    ) {
        let bytes = crate::buffer::storage_string::storage_string_to_buffer_bytes(text, multibyte);
        let string = if multibyte {
            neovm_value::heap_types::LispString::from_emacs_bytes(bytes)
        } else {
            neovm_value::heap_types::LispString::from_unibyte(bytes)
        };
        self.replace_lisp_string(&string, text_props);
    }
    pub(crate) fn replace_lisp_string(
        &self,
        text: &neovm_value::heap_types::LispString,
        text_props: TextPropertyTable,
    ) {
        let mut storage = self.storage.borrow_mut();
        let kind = storage.backend.kind();
        storage.backend = Rc::new(TextBackend::from_emacs_bytes(
            text.as_bytes(),
            text.is_multibyte(),
            kind,
        ));
        Self::finish_backend_content_mutation(&mut storage);
        storage.drop_line_index();
        storage.virtual_gap = Self::initial_virtual_gap_for_backend(
            &storage.backend,
            storage.metrics,
            EmacsByteLen::new(GAP_BYTES_DFL),
        );
        storage.text_props = Rc::new(text_props);
        storage.text_props_dirty_start = 0;
        storage
            .verified_fontified_span
            .set(VerifiedFontifiedSpan::default());
    }

    /// Move the physical or compatibility gap out of a transposition span.
    /// GNU editfns.c:4631-4641 excludes the gap before permuting byte lengths.
    /// The measured range carries character-boundary endpoints. No marker or
    /// position cache is used while byte boundaries inside the span are stale.
    pub(in crate::buffer) fn prepare_transposition_storage(&self, span: TextEditRange) {
        let mut storage = self.storage.borrow_mut();
        let gap = storage.gap_compat_state().pos();
        if gap <= span.char_start() || gap >= span.char_end() {
            return;
        }
        // GNU compares CHARACTER distances and sends ties to the end.
        // Byte-distance selection can disagree for multibyte text and is
        // observable through gap-position, even though either end is safe.
        let destination = if gap.saturating_offset_from(span.char_start())
            < span.char_end().saturating_offset_from(gap)
        {
            span.start_anchor()
        } else {
            span.end_anchor()
        };
        if storage.uses_virtual_gap_compat_state() {
            storage.virtual_gap = storage.virtual_gap.with_pos(destination.char_pos());
        } else {
            backend_mut(&mut storage.backend).move_physical_gap_to_anchor(destination);
        }
    }

    /// Resolve a character position from storage alone while marker byte
    /// coordinates are stale (GNU insdel.c:413-455, count_bytes).
    pub(in crate::buffer) fn storage_anchor_for_char_pos(
        &self,
        pos: CharPos0,
    ) -> TextPositionAnchor {
        let storage = self.storage.borrow();
        TextPositionAnchor::new(pos, storage.backend.char_pos_to_emacs_byte_pos(pos))
    }

    /// Walk the intrusive marker chain and remap each marker's cached
    /// `(charpos, bytepos)` pair through the caller-supplied closure. GNU
    /// keeps those two coordinates together on `struct Lisp_Marker`; Neomacs
    /// uses `TextPositionAnchor` at this semantic boundary so callers cannot
    /// accidentally update one coordinate without the other.
    ///
    /// The closure must not run Lisp or collect. The next link is copied out
    /// before the call, and a collection could free that node.
    pub(crate) fn remap_marker_anchors<F>(&self, mut remap: F)
    where
        F: FnMut(TextPositionAnchor) -> TextPositionAnchor,
    {
        let storage = self.storage.borrow();
        let mut curr = storage.markers_head;
        // SAFETY: `curr` walks live chain-owned MarkerObj pointers from
        // `markers_head` until null. Each non-null node was spliced in via
        // `chain_splice_at_head`, so its `data.next_marker` is a valid
        // chain link or null.
        unsafe {
            while !curr.is_null() {
                // Copy the anchor and the next link out before the closure.
                // The closure may read this marker through another `MarkerRef`,
                // and that read must not alias a live `&mut` of the same node.
                let old_position = marker_data_anchor(&(*curr).data);
                let next = (*curr).data.next_marker_ptr();
                let new_position = remap(old_position);
                set_marker_data_anchor(&mut (*curr).data, new_position);
                curr = next;
            }
        }
        storage.marker_index.borrow_mut().invalidate();
    }

    pub fn text_props_put_property_in_emacs_byte_range(
        &self,
        byte_range: EmacsByteRange,
        name: Value,
        value: Value,
    ) -> bool {
        // GNU intervals are character-indexed; BufferText owns the conversion
        // from buffer byte offsets into interval positions.
        let range = self.byte_range_to_char_range(byte_range);
        let object_len = self.storage.borrow().metrics.char_len();
        self.mutate_text_props(range.start(), range.start(), |props| {
            props.put_property_for_object_char_len(range, object_len, name, value)
        })
    }

    pub fn text_props_apply_property_plist_in_emacs_byte_range(
        &self,
        byte_range: EmacsByteRange,
        properties: &[(Value, Value)],
        application: crate::buffer::text_props::PropertyPlistApplication,
    ) -> bool {
        let range = self.byte_range_to_char_range(byte_range);
        let object_len = self.storage.borrow().metrics.char_len();
        self.mutate_text_props(range.start(), range.start(), |props| {
            props.apply_property_plist_for_object_char_len(
                range,
                object_len,
                properties,
                application,
            )
        })
    }

    pub fn text_props_get_property_at_char_pos(&self, pos: CharPos0, name: Value) -> Option<Value> {
        self.storage
            .borrow()
            .text_props
            .get_property_at_char_pos(pos, name)
    }

    pub fn text_props_get_property_at_char_pos_known_possible(
        &self,
        pos: CharPos0,
        name: Value,
    ) -> Option<Value> {
        self.storage
            .borrow()
            .text_props
            .get_property_at_char_pos_known_possible(pos, name)
    }

    #[inline]
    pub(crate) fn with_point_text_property_read<R>(
        &self,
        pos: CharPos0,
        read: impl FnOnce(PointPropertyRead<'_>) -> R,
    ) -> R {
        let storage = self.storage.borrow();
        let end = CharPos0::ZERO.add_len(storage.metrics.char_len());
        read(storage.text_props.point_property_read(pos.min(end)))
    }

    pub(crate) fn text_props_can_prove_name_absent_without_plist_read(&self, name: Value) -> bool {
        self.storage
            .borrow()
            .text_props
            .can_prove_name_absent_without_plist_read(name)
    }

    /// Conservative whole-table presence of property `name` (see
    /// [`TextProps::property_name_presence`]).
    pub fn text_props_property_name_presence(
        &self,
        name: Value,
    ) -> super::text_props::PropertyNamePresence {
        self.storage
            .borrow()
            .text_props
            .property_name_presence(name)
    }

    #[inline]
    pub(crate) fn text_props_property_names_are_absent(&self, names: &[Value]) -> bool {
        self.storage
            .borrow()
            .text_props
            .property_names_are_absent(names)
    }

    /// See [`text_props::TextPropertyTable::interval_plist_at_char_pos`].
    pub fn with_interval_plist_at_char_pos<R>(
        &self,
        pos: CharPos0,
        f: impl FnOnce(Option<BorrowedIntervalPlist<'_>>) -> R,
    ) -> R {
        let storage = self.storage.borrow();
        f(storage.text_props.interval_plist_at_char_pos(pos))
    }

    /// See [`text_props::TextPropertyTable::interval_plist_at_char_pos`].
    pub fn with_interval_plist_at_emacs_byte_pos<R>(
        &self,
        pos: EmacsBytePos,
        f: impl FnOnce(Option<BorrowedIntervalPlist<'_>>) -> R,
    ) -> R {
        let char_pos = self.emacs_byte_pos_to_char_pos(pos);
        self.with_interval_plist_at_char_pos(char_pos, f)
    }

    pub fn text_props_get_property_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        name: Value,
    ) -> Option<Value> {
        let char_pos = self.emacs_byte_pos_to_char_pos(pos);
        self.storage
            .borrow()
            .text_props
            .get_property_at_char_pos(char_pos, name)
    }

    /// Returns property `name` at char `pos` plus the `[start, end)` char run
    /// over which it is constant.  Lets a per-char scanner cache the run (GNU
    /// `gl_state.b_property` / `e_property`) and avoid an interval lookup on
    /// every char; the bounds come straight from the interval containing
    /// `pos`, so a char-indexed scan range-checks without any conversion.
    pub fn get_property_run_at_char_pos(
        &self,
        pos: CharPos0,
        name: Value,
    ) -> (Option<Value>, CharPos0, CharPos0) {
        let storage = self.storage.borrow();
        let total = storage.metrics.char_len().get();
        storage
            .text_props
            .get_property_run_at_char_pos(pos, name, total)
    }

    /// See [`text_props::TextPropertyTable::interval_plist_run_at_char_pos`].
    pub fn with_interval_plist_run_at_char_pos<R>(
        &self,
        pos: CharPos0,
        f: impl FnOnce(Option<BorrowedIntervalPlist<'_>>, CharPos0, CharPos0) -> R,
    ) -> R {
        let storage = self.storage.borrow();
        let total = storage.metrics.char_len().get();
        let (plist, start, end) = storage
            .text_props
            .interval_plist_run_at_char_pos(pos, total);
        f(plist, start, end)
    }

    /// Single-descent display-stop probe at `pos` on the buffer's text-property
    /// interval tree.
    #[inline]
    pub fn display_stop_probe_at_char_pos(
        &self,
        pos: CharPos0,
    ) -> neovm_value::value::text_props::DirectDisplayStop {
        self.storage
            .borrow()
            .text_props
            .display_stop_probe_at_char_pos(pos)
    }

    /// See [`text_props::TextPropertyTable::run_end_while_property_char_pos`].
    pub fn run_end_while_property_char_pos(
        &self,
        start: CharPos0,
        limit: CharPos0,
        name: Value,
        category_sym: Value,
        resolve_category: impl FnMut(Value) -> Option<Value>,
        predicate: impl FnMut(Value) -> bool,
    ) -> Option<CharPos0> {
        let storage = self.storage.borrow();
        storage.text_props.run_end_while_property_char_pos(
            start,
            limit,
            name,
            category_sym,
            resolve_category,
            predicate,
        )
    }

    /// Next char position in `(pos, cap)` where any of `keys` changes value.
    /// See [`text_props::TextPropertyTable::next_watched_property_change`].
    pub fn next_watched_property_change_at_char_pos(
        &self,
        pos: CharPos0,
        cap: CharPos0,
        keys: &[Value],
    ) -> CharPos0 {
        self.storage
            .borrow()
            .text_props
            .next_watched_property_change(pos, cap, keys)
    }

    /// True when `name` may occur in any interval of this text.
    pub fn text_props_has_property_anywhere(&self, name: Value) -> bool {
        self.storage.borrow().text_props.has_property_anywhere(name)
    }

    /// Presence-aware display query: the next position after `pos` where any
    /// of `keys` changes presence or value. Returns `None` at the buffer end.
    pub fn next_watched_property_state_change_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        keys: &[Value],
    ) -> Option<EmacsBytePos> {
        let cap = self.emacs_byte_end_pos();
        self.next_watched_property_state_change_after_emacs_byte_pos_bounded(pos, cap, keys)
    }

    /// Bounded variant of
    /// [`Self::next_watched_property_state_change_after_emacs_byte_pos`] that
    /// stops at `limit` (returning `None` when none of `keys` changes strictly
    /// before `limit`).
    pub fn next_watched_property_state_change_after_emacs_byte_pos_bounded(
        &self,
        pos: EmacsBytePos,
        limit: EmacsBytePos,
        keys: &[Value],
    ) -> Option<EmacsBytePos> {
        if pos >= limit || self.text_props_property_names_are_absent(keys) {
            return None;
        }
        let clamped_limit = limit.min(self.emacs_byte_end_pos());
        if pos >= clamped_limit {
            return None;
        }
        let char_pos = self
            .byte_range_to_char_range(EmacsByteRange::new(pos, pos))
            .start();
        let cap = self
            .byte_range_to_char_range(EmacsByteRange::new(clamped_limit, clamped_limit))
            .start();
        let next = self
            .storage
            .borrow()
            .text_props
            .next_watched_property_state_change(char_pos, cap, keys);
        (next < cap).then(|| self.char_pos_to_emacs_byte_pos(next))
    }

    /// Presence-aware mirror of the next-state query above.
    pub fn previous_watched_property_state_change_before_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        keys: &[Value],
    ) -> Option<EmacsBytePos> {
        self.previous_watched_property_state_change_before_emacs_byte_pos_bounded(
            pos,
            EmacsBytePos::ZERO,
            keys,
        )
    }

    /// Bounded variant of
    /// [`Self::previous_watched_property_state_change_before_emacs_byte_pos`]
    /// that stops once the scan reaches or passes `limit`.
    pub fn previous_watched_property_state_change_before_emacs_byte_pos_bounded(
        &self,
        pos: EmacsBytePos,
        limit: EmacsBytePos,
        keys: &[Value],
    ) -> Option<EmacsBytePos> {
        if self.text_props_property_names_are_absent(keys) {
            return None;
        }
        let char_pos = self
            .byte_range_to_char_range(EmacsByteRange::new(pos, pos))
            .start();
        let floor = self
            .byte_range_to_char_range(EmacsByteRange::new(limit, limit))
            .start();
        self.storage
            .borrow()
            .text_props
            .previous_watched_property_state_change_before_char_pos_bounded(char_pos, floor, keys)
            .map(|previous| self.char_pos_to_emacs_byte_pos(previous))
    }

    /// Test hook: see `TextPropertyTable::debug_syntax_caches_consistent`.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn debug_syntax_caches_consistent(&self) -> Result<(), String> {
        self.storage
            .borrow()
            .text_props
            .debug_syntax_caches_consistent()
    }

    /// See [`crate::buffer::text_props::TextPropertyTable::syntax_prop_free_run_end`].
    ///
    /// Memoized in a small ring keyed by (content epoch, property mutation
    /// tick): a fontification pass runs thousands of scans between edits, and
    /// each scan's per-scan run cache starts cold — without this memo every
    /// scan re-walked the same face-interval chain. A hit may return an end
    /// short of `cap` (the stored walk's own lookahead); that is a valid,
    /// merely conservative answer — the caller just refills again there.
    /// See [`text_props::TextPropertyTable::previous_syntax_prop_state_run_start_at_char_pos`].
    pub fn previous_syntax_prop_state_run_start_at_char_pos(&self, pos: CharPos0) -> CharPos0 {
        self.storage
            .borrow()
            .text_props
            .previous_syntax_prop_state_run_start_at_char_pos(pos)
    }

    pub fn syntax_prop_free_run_end_at_char_pos(&self, pos: CharPos0, cap: CharPos0) -> CharPos0 {
        self.syntax_prop_run_end_at_char_pos(pos, cap, None, None)
            .position()
    }

    /// `private` is a scan-scoped admission for `[pos, cap)`. It has already
    /// proved the revisions current and the range free of exposed spines, so
    /// the stored run needs no revalidation and the table can answer from the
    /// native index directly. An unadmitted refill keeps every check.
    pub(super) fn syntax_prop_run_end_at_char_pos(
        &self,
        pos: CharPos0,
        cap: CharPos0,
        key: Option<SyntaxRunMemoKey>,
        private: Option<SyntaxPrivatePlists<'_>>,
    ) -> SyntaxPropertyRunEnd {
        // The range proof bounds the whole refill, including a memo-ring hit
        // that was stored by an earlier, wider scan.
        let cap = private.map_or(cap, |proof| cap.min(proof.range().end()));
        if cap <= pos {
            return SyntaxPropertyRunEnd::Private(cap);
        }
        let storage = self.storage.borrow();
        let SyntaxRunMemoKey { epoch, tick } = key.unwrap_or_else(|| storage.syntax_run_memo_key());
        for entry in storage.syntax_run_memo.borrow().iter() {
            if entry.epoch == epoch && entry.tick == tick && pos >= entry.start && pos < entry.end {
                let end = entry.end.min(cap);
                if private.is_some()
                    || storage
                        .text_props
                        .plist_facts_are_current_in_range(CharRange::new(pos, end))
                {
                    return SyntaxPropertyRunEnd::Private(end);
                }
            }
        }
        let run = match private {
            Some(private) => storage.text_props.syntax_prop_run_end_admitted(
                pos,
                cap,
                &SyntaxScanPlists::Private(private),
            ),
            None => storage.text_props.syntax_prop_run_end(pos, cap),
        };
        if let SyntaxPropertyRunEnd::Private(end) = run
            && end > pos
        {
            let mut memo = storage.syntax_run_memo.borrow_mut();
            let slot = storage.syntax_run_memo_cursor.get() % memo.len();
            memo[slot] = SyntaxRunMemoEntry {
                epoch,
                tick,
                start: pos,
                end,
            };
            storage.syntax_run_memo_cursor.set(slot + 1);
        }
        run
    }

    pub(super) fn syntax_scan_plists(&self, range: CharRange) -> Option<SyntaxScanAdmission<'_>> {
        let storage = self.storage.borrow();
        let table = Ref::map(Ref::clone(&storage), |storage| storage.text_props.as_ref());
        match TextPropertyTable::syntax_scan_plists(table, range)? {
            SyntaxScanPlists::Private(private) => Some(SyntaxScanAdmission::Private(private)),
            SyntaxScanPlists::NeutralExposures(plists) => {
                debug_assert!(plists.describes_table(&storage.text_props));
                Some(SyntaxScanAdmission::NeutralExposures(NeutralSyntaxRuns {
                    plists,
                    storage,
                    key: OnceCell::new(),
                }))
            }
        }
    }

    /// A byte-run hit needs no conversion and no interval lookup. A miss
    /// carries the key for the remaining work in this refill.
    pub(super) fn syntax_byte_run_memo_lookup(
        &self,
        byte_pos: EmacsBytePos,
    ) -> SyntaxRunMemoLookup {
        let storage = self.storage.borrow();
        let key @ SyntaxRunMemoKey { epoch, tick } = storage.syntax_run_memo_key();
        let pos = byte_pos.get() as u64;
        for entry in storage.syntax_byte_run_memo.borrow().iter() {
            if entry.epoch == epoch && entry.tick == tick && pos >= entry.start && pos < entry.end {
                return SyntaxRunMemoLookup::Hit((
                    entry.start as usize,
                    entry.end as usize,
                    entry.value,
                ));
            }
        }
        SyntaxRunMemoLookup::Miss(key)
    }

    /// Store a computed byte run (see `syntax_byte_run_memo_lookup`).
    /// Crate-private: external callers must go through
    /// `Buffer::resolve_syntax_byte_run`, which enforces direct-property
    /// memoization preconditions.
    pub(super) fn syntax_byte_run_memo_store(
        &self,
        SyntaxRunMemoKey { epoch, tick }: SyntaxRunMemoKey,
        start: u64,
        end: u64,
        value: Option<Value>,
    ) {
        if end <= start {
            return;
        }
        let storage = self.storage.borrow();
        let mut memo = storage.syntax_byte_run_memo.borrow_mut();
        let slot = storage.syntax_byte_run_memo_cursor.get() % memo.len();
        memo[slot] = SyntaxByteRunMemoEntry {
            epoch,
            tick,
            start,
            end,
            value,
        };
        storage.syntax_byte_run_memo_cursor.set(slot + 1);
    }

    /// Char-coordinate counterpart of [`Self::syntax_byte_run_memo_lookup`].
    /// `bound` is the admitted scan's range end in char coordinates.
    pub(super) fn syntax_char_run_memo_lookup(
        &self,
        pos: usize,
        bound: Option<usize>,
    ) -> SyntaxRunMemoLookup {
        let storage = self.storage.borrow();
        let key = storage.syntax_run_memo_key();
        match storage.find_syntax_char_run(key, pos, false) {
            Some((start, end, value)) => {
                SyntaxRunMemoLookup::Hit((start, bound.map_or(end, |bound| end.min(bound)), value))
            }
            None => SyntaxRunMemoLookup::Miss(key),
        }
    }

    /// Store a computed char run (see [`Self::syntax_char_run_memo_lookup`]).
    /// Ordinary scans can only publish private runs. Exposed runs can only
    /// be published through the admitted view carrying their neutrality proof.
    pub(super) fn syntax_char_run_memo_store(
        &self,
        key: SyntaxRunMemoKey,
        start: CharPos0,
        end: CharPos0,
        value: Option<Value>,
    ) {
        if start < end {
            let storage = self.storage.borrow();
            storage.store_syntax_char_run(key, start, end, value, false);
        }
    }

    /// See [`text_props::TextPropertyTable::has_any_non_nil_property_in_char_range`].
    pub fn has_any_non_nil_property_in_char_range(&self, range: CharRange, keys: &[Value]) -> bool {
        self.storage
            .borrow()
            .text_props
            .has_any_non_nil_property_in_char_range(range, keys)
    }

    pub fn text_props_get_properties_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> HashMap<Value, Value> {
        let pos = self.byte_range_to_char_range(EmacsByteRange::new(pos, pos));
        self.storage
            .borrow()
            .text_props
            .get_properties_at_char_pos(pos.start())
    }

    pub(crate) fn text_props_get_properties_ordered_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Vec<(Value, Value)> {
        let pos = self.byte_range_to_char_range(EmacsByteRange::new(pos, pos));
        self.storage
            .borrow()
            .text_props
            .get_properties_ordered_at_char_pos(pos.start())
    }

    pub(crate) fn expose_text_properties_plist_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Value {
        let pos = self.byte_range_to_char_range(EmacsByteRange::new(pos, pos));
        self.storage
            .borrow()
            .text_props
            .expose_properties_plist_at_char_pos(pos.start())
    }

    pub(crate) fn text_props_range_has_all_properties_in_emacs_byte_range(
        &self,
        byte_range: EmacsByteRange,
        properties: &[(Value, Value)],
    ) -> bool {
        let range = self.byte_range_to_char_range(byte_range);
        self.storage
            .borrow()
            .text_props
            .range_has_all_properties_in_char_range(range, properties)
    }

    pub(crate) fn text_props_range_has_any_property_named_in_emacs_byte_range(
        &self,
        byte_range: EmacsByteRange,
        names: &[Value],
    ) -> bool {
        let range = self.byte_range_to_char_range(byte_range);
        self.storage
            .borrow()
            .text_props
            .range_has_any_property_named_in_char_range(range, names)
    }

    #[cfg(feature = "test-support")]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn text_props_remove_property_in_emacs_byte_range(
        &self,
        byte_range: EmacsByteRange,
        name: Value,
    ) -> bool {
        let range = self.byte_range_to_char_range(byte_range);
        self.mutate_text_props(range.start(), range.start(), |props| {
            props.remove_property_in_char_range(range, name)
        })
    }

    pub(crate) fn text_props_remove_properties_in_emacs_byte_range(
        &self,
        byte_range: EmacsByteRange,
        names: &[Value],
    ) -> bool {
        let range = self.byte_range_to_char_range(byte_range);
        self.mutate_text_props(range.start(), range.start(), |props| {
            props.remove_properties_in_char_range(range, names)
        })
    }

    pub(crate) fn text_props_set_properties_in_emacs_byte_range(
        &self,
        byte_range: EmacsByteRange,
        plist: Vec<(Value, Value)>,
    ) {
        let range = self.byte_range_to_char_range(byte_range);
        let object_len = self.storage.borrow().metrics.char_len();
        self.mutate_text_props(range.start(), range.start(), |props| {
            props.set_properties_for_object_char_len(range, object_len, plist)
        });
    }

    /// Like `text_props_set_properties_in_emacs_byte_range` but takes the char
    /// range directly, skipping the byte->char conversion.  Callers that
    /// already know the char range -- e.g. `insert`, which knows point and the
    /// inserted char length -- should use this to avoid re-deriving it (a
    /// per-insert cost that shows up heavily during byte-compilation).
    pub(crate) fn text_props_set_properties_in_char_range(
        &self,
        range: CharRange,
        plist: Vec<(Value, Value)>,
    ) {
        if plist.is_empty() && self.text_props_is_empty() {
            return;
        }
        let object_len = self.storage.borrow().metrics.char_len();
        self.mutate_text_props(range.start(), range.start(), |props| {
            props.set_properties_for_object_char_len(range, object_len, plist)
        });
    }

    /// [`TextPropertyTable::first_char_pos_where`] over `range`.
    pub(crate) fn text_props_first_char_pos_where(
        &self,
        range: CharRange,
        differs: impl FnMut(Value) -> bool,
    ) -> Option<CharPos0> {
        self.storage
            .borrow()
            .text_props
            .first_char_pos_where(range, differs)
    }

    pub fn text_props_next_change_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        let char_pos = self
            .byte_range_to_char_range(EmacsByteRange::new(pos, pos))
            .start();
        let next = {
            self.storage
                .borrow()
                .text_props
                .next_property_change_after_char_pos(char_pos)
        };
        next.map(|next| self.char_pos_to_emacs_byte_pos(next))
    }

    /// [`Self::text_props_next_change_after_emacs_byte_pos`] bounded by the
    /// character position `bound` (see
    /// `TextPropertyTable::next_property_change_after_char_pos_before`).
    pub(crate) fn text_props_next_change_after_emacs_byte_pos_before(
        &self,
        pos: EmacsBytePos,
        bound: CharPos0,
    ) -> Option<EmacsBytePos> {
        let char_pos = self
            .byte_range_to_char_range(EmacsByteRange::new(pos, pos))
            .start();
        let next = {
            self.storage
                .borrow()
                .text_props
                .next_property_change_after_char_pos_before(char_pos, bound)
        };
        next.map(|next| self.char_pos_to_emacs_byte_pos(next))
    }

    /// Like `text_props_next_change_after_emacs_byte_pos`, but reports only a
    /// change of the single text property `name` (compared by `eq`), matching
    /// the text-property half of GNU `next_single_char_property_change`.
    pub fn text_props_next_single_change_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        name: Value,
    ) -> Option<EmacsBytePos> {
        let char_pos = self
            .byte_range_to_char_range(EmacsByteRange::new(pos, pos))
            .start();
        let next = {
            self.storage
                .borrow()
                .text_props
                .next_single_property_change_after_char_pos(char_pos, name)
        };
        next.map(|next| self.char_pos_to_emacs_byte_pos(next))
    }

    /// Char-native bounded query for native fontification admission. This
    /// borrows the existing property tree without converting or caching positions.
    pub(crate) fn text_props_next_single_change_after_char_pos_bounded(
        &self,
        pos: CharPos0,
        name: Value,
        limit: CharPos0,
    ) -> Option<CharPos0> {
        self.storage
            .borrow()
            .text_props
            .next_single_property_change_after_char_pos_bounded(pos, name, limit)
    }

    /// Direct GNU `get_property_and_range` (`src/intervals.c:2135-2168`) for a
    /// single text property at `pos`, unclipped by buffer narrowing (`BEGV`/`ZV`).
    ///
    /// Returns `(value, start, end)` when `name` is non-nil at `pos`. When
    /// `max_len` is `Some(len)`, the forward scan stops once the run extends
    /// past `start + len`, allowing exact-length validation (`end - start == len`)
    /// in `O(len)` time even when the property covers the rest of the buffer.
    pub fn text_props_single_property_unclipped_char_range(
        &self,
        pos: CharPos0,
        name: Value,
        max_len: Option<usize>,
    ) -> Option<(Value, CharPos0, CharPos0)> {
        let storage = self.storage.borrow();
        let props = &storage.text_props;
        let value = props.get_property_at_char_pos(pos, name)?;
        if value.is_nil() {
            return None;
        }
        let start = props
            .previous_single_property_change_before_char_pos(pos, name)
            .unwrap_or(CharPos0::ZERO);
        let end = match max_len {
            Some(len) => {
                let limit = start
                    .add_len(CharLen::new(len.saturating_add(1)))
                    .max(pos.add_len(CharLen::new(1)));
                props.next_single_property_change_after_char_pos_bounded(pos, name, limit)
            }
            None => props.next_single_property_change_after_char_pos(pos, name),
        }
        .unwrap_or_else(|| CharPos0::ZERO.add_len(self.char_count()));
        Some((value, start, end))
    }

    /// Display-engine bounded variant: like
    /// [`Self::text_props_next_single_change_after_emacs_byte_pos`] but stops
    /// scanning at `limit` (an emacs byte position), returning it as a soft
    /// boundary if `name` has not changed by then. Used only by the layout
    /// invisible/display scans; see
    /// `TextPropertyTable::next_single_property_change_after_char_pos_bounded`.
    pub fn text_props_next_single_change_after_emacs_byte_pos_bounded(
        &self,
        pos: EmacsBytePos,
        name: Value,
        limit: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        // Callers derive `limit` as `pos + distance`, which can run past the
        // buffer end; clamp before converting so byte->char never overflows.
        // A limit at the buffer end means "no cap in range", and the scan then
        // reduces to the exact unbounded answer.
        let mut limit = limit.min(self.emacs_byte_end_pos());
        // The same byte arithmetic can land INSIDE a multibyte character
        // (trailing bytes are 10xxxxxx, GNU CHAR_HEAD_P); converting an
        // unaligned byte position to a char position panics. Snap the soft
        // cap UP to the next character head — up, not down, so the cap never
        // collapses onto `pos` and the caller's re-scan always progresses.
        // The buffer end is always a boundary, so this loop terminates at
        // the clamp above at worst.
        let end = self.emacs_byte_end_pos();
        while limit < end && (self.byte_at_emacs_byte_pos(limit) & 0xC0) == 0x80 {
            limit = EmacsBytePos::new(limit.get() + 1);
        }
        let char_pos = self
            .byte_range_to_char_range(EmacsByteRange::new(pos, pos))
            .start();
        let limit_char = self
            .byte_range_to_char_range(EmacsByteRange::new(limit, limit))
            .start();
        let next = {
            self.storage
                .borrow()
                .text_props
                .next_single_property_change_after_char_pos_bounded(char_pos, name, limit_char)
        };
        next.map(|next| self.char_pos_to_emacs_byte_pos(next))
    }

    pub fn text_props_previous_change_before_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        let char_pos = self
            .byte_range_to_char_range(EmacsByteRange::new(pos, pos))
            .start();
        let prev = {
            self.storage
                .borrow()
                .text_props
                .previous_property_change_before_char_pos(char_pos)
        };
        prev.map(|prev| self.char_pos_to_emacs_byte_pos(prev))
    }

    pub fn text_props_previous_single_change_before_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        name: Value,
    ) -> Option<EmacsBytePos> {
        let char_pos = self
            .byte_range_to_char_range(EmacsByteRange::new(pos, pos))
            .start();
        let previous = self
            .storage
            .borrow()
            .text_props
            .previous_single_property_change_before_char_pos(char_pos, name);
        previous.map(|previous| self.char_pos_to_emacs_byte_pos(previous))
    }

    /// See `TextPropertyTable::for_each_interval_from_char_pos`.  The callback
    /// runs under the storage borrow, so it must not touch this buffer's text.
    pub fn text_props_for_each_interval_from_char_pos<F>(&self, pos: CharPos0, f: F)
    where
        F: FnMut(CharPos0, CharPos0, BorrowedIntervalPlist<'_>) -> bool,
    {
        self.storage
            .borrow()
            .text_props
            .for_each_interval_from_char_pos(pos, f)
    }

    pub(crate) fn text_props_next_interval_boundary_after_char_pos(
        &self,
        char_pos: CharPos0,
    ) -> Option<CharPos0> {
        self.storage
            .borrow()
            .text_props
            .next_interval_boundary_after_char_pos(char_pos)
    }

    pub(crate) fn text_props_next_interval_boundary_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        let char_pos = self.emacs_byte_pos_to_char_pos(pos);
        let next = self.text_props_next_interval_boundary_after_char_pos(char_pos);
        next.map(|next| self.char_pos_to_emacs_byte_pos(next))
    }

    pub(crate) fn text_props_previous_interval_boundary_before_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        let char_pos = self.emacs_byte_pos_to_char_pos(pos);
        let prev = {
            self.storage
                .borrow()
                .text_props
                .previous_interval_boundary_before_char_pos(char_pos)
        };
        prev.map(|prev| self.char_pos_to_emacs_byte_pos(prev))
    }

    pub(crate) fn text_props_append_shifted_at_emacs_byte_pos(
        &self,
        other: &TextPropertyTable,
        byte_pos: EmacsBytePos,
    ) {
        let char_pos = self
            .byte_range_to_char_range(EmacsByteRange::new(byte_pos, byte_pos))
            .start();
        self.mutate_text_props(char_pos, char_pos, |props| {
            props.append_shifted_at_char_pos(other, char_pos)
        });
    }

    pub(crate) fn text_props_merge_missing_shifted_at_emacs_byte_pos(
        &self,
        other: &TextPropertyTable,
        byte_pos: EmacsBytePos,
    ) {
        let char_offset = self
            .byte_range_to_char_range(EmacsByteRange::new(byte_pos, byte_pos))
            .start()
            .get();
        let start = CharPos0::new(char_offset);
        self.mutate_text_props(start, start, |props| {
            props.merge_missing_shifted_at_char_offset(other, CharLen::new(char_offset))
        });
    }

    pub(crate) fn text_props_merge_adjacent_equal_around_emacs_byte_range(
        &self,
        byte_range: EmacsByteRange,
    ) {
        if self.text_props_is_empty() {
            return;
        }
        let range = self.byte_range_to_char_range(byte_range);
        // Merging `eq`-equal neighbours changes no value; were it ever to move
        // the syntax tick, "around" can reach before the range, whereas the
        // fused boundary itself lies inside `[range.start(), range.end()]`.
        self.mutate_text_props(CharPos0::ZERO, range.start(), |props| {
            props.merge_adjacent_equal_properties_around_char_range(range)
        });
    }

    pub(crate) fn text_props_slice_emacs_byte_range(
        &self,
        byte_range: EmacsByteRange,
    ) -> TextPropertyTable {
        let range = self.byte_range_to_char_range(byte_range);
        self.storage.borrow().text_props.slice_char_range(range)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn text_props_intervals_snapshot(&self) -> Vec<PropertyInterval> {
        self.storage.borrow().text_props.intervals_snapshot()
    }

    pub(crate) fn expose_text_props_object_interval_plist_runs(
        &self,
        len: CharLen,
    ) -> Vec<(CharPos0, CharPos0, Value)> {
        self.storage
            .borrow()
            .text_props
            .expose_object_interval_plist_runs_for_char_len(len)
    }

    pub(crate) fn text_props_try_for_each_interval_in_emacs_byte_range<E>(
        &self,
        byte_range: EmacsByteRange,
        f: impl FnMut(CharRange, &[(Value, Value)]) -> Result<(), E>,
    ) -> Result<(), E> {
        let range = self.byte_range_to_char_range(byte_range);
        self.storage
            .borrow()
            .text_props
            .try_for_each_interval_in_char_range(range, f)
    }

    /// Borrowed plist twin of the above — no per-interval pair-slice
    /// materialization (see `try_for_each_interval_plist_in_char_range`).
    pub(crate) fn text_props_try_for_each_interval_plist_in_emacs_byte_range<E>(
        &self,
        byte_range: EmacsByteRange,
        f: impl FnMut(CharRange, BorrowedIntervalPlist<'_>) -> Result<(), E>,
    ) -> Result<(), E> {
        let range = self.byte_range_to_char_range(byte_range);
        self.storage
            .borrow()
            .text_props
            .try_for_each_interval_plist_in_char_range(range, f)
    }

    /// GNU's `offset_intervals' answers a buffer with no interval tree by
    /// returning before it does anything: `if (!buffer_intervals (buffer) ||
    /// length == 0) return;' (src/intervals.c:1358-1361). A buffer with no
    /// text properties is the ordinary case -- every keystroke in one runs
    /// this twice -- and asking first also keeps `Rc::make_mut', a refcount
    /// check and possibly a clone of the whole table, off that path.
    ///
    /// Nothing is skipped by doing so. The two things `adjust_for_insert_raw'
    /// does ahead of its own emptiness test are a `mutation_tick' bump, read
    /// only by the STRING property caches (overlay.rs, string_property_input)
    /// and never for buffer text, and a shift of the cached `syntax-table'
    /// property ranges, which an empty interval set cannot have produced and
    /// whose own tick guard already refuses a stale one.
    pub(crate) fn adjust_text_props_for_insert_at(&self, pos: CharPos0, len: CharLen) {
        let mut storage = self.storage.borrow_mut();
        if storage.text_props.is_empty() {
            return;
        }
        text_props_mut(&mut storage.text_props).adjust_for_insert_at_char_pos(pos, len);
    }

    /// Prepare detached interval edits before storage, undo or anchors change.
    /// Malformed policy values can signal without publishing a partial edit.
    pub(in crate::buffer) fn prepare_casify_properties(
        &self,
        start: CharPos0,
        expansions: &[crate::buffer::edit_transaction::CasifyExpansion],
        properties: &crate::buffer::text_props::CasingPropertyMode<'_>,
    ) -> Result<PreparedCasingProperties, neovm_value::error::Flow> {
        let crate::buffer::text_props::CasingPropertyMode::Inherit(context) = properties else {
            if !expansions.is_empty() && !self.text_props_is_empty() {
                return Err(neovm_value::error::signal(
                    neovm_value::error::LispCondition::Error,
                    vec![Value::string("Missing casing property context")],
                ));
            }
            return Ok(PreparedCasingProperties {
                state: PreparedCasingPropertyState::Unneeded,
                mutator: std::marker::PhantomData,
            });
        };
        let roots = crate::buffer::text_props::CasingPropertyRoots::new();
        let mut table = self.storage.borrow().text_props.as_ref().clone();
        table.invalidate_casify_syntax_caches();
        let mut object_len = self.char_count();
        let mut added = CharLen::new(0);
        for expansion in expansions {
            let pos = start
                .add_len(CharLen::new(expansion.source_pos().get()))
                .add_len(added);
            let growth = expansion.growth();
            table.adjust_for_casify_insertion(pos, growth, object_len, context, &roots)?;
            object_len = object_len.add_len(growth);
            added = added.add_len(growth);
        }
        // Preparation has no Lisp callbacks or evaluator GC safepoints. The
        // helper roots each newly allocated plist; collect the final table's
        // roots once before undo allocation, avoiding O(expansions * intervals).
        table.for_each_root(|value| roots.root(value));
        Ok(PreparedCasingProperties {
            state: PreparedCasingPropertyState::Inherit {
                replacement: table,
                roots,
            },
            mutator: std::marker::PhantomData,
        })
    }

    pub(in crate::buffer) fn install_casify_properties(&self, prepared: PreparedCasingProperties) {
        match prepared.state {
            PreparedCasingPropertyState::Unneeded => {}
            PreparedCasingPropertyState::Inherit {
                replacement,
                roots: _roots,
            } => {
                self.text_props_replace(replacement);
                // Keep the guard through publication of every prepared plist.
            }
        }
        // No evaluator callback runs between preparation and publication.
    }

    /// See [`Self::adjust_text_props_for_insert_at`] for why the empty table
    /// can be answered without touching it.
    pub(crate) fn adjust_text_props_for_delete_range(&self, range: CharRange) {
        let mut storage = self.storage.borrow_mut();
        if storage.text_props.is_empty() {
            return;
        }
        text_props_mut(&mut storage.text_props).adjust_for_delete_char_range(range);
    }

    pub(crate) fn adjust_text_props_for_replace_at(
        &self,
        start: CharPos0,
        old_len: CharLen,
        new_len: CharLen,
    ) {
        text_props_mut(&mut self.storage.borrow_mut().text_props)
            .adjust_for_replace_at_char_pos(start, old_len, new_len);
    }

    pub(crate) fn weak_text_property_table(&self) -> Weak<TextPropertyTable> {
        Rc::downgrade(&self.storage.borrow().text_props)
    }

    pub(crate) fn text_property_table_identity(&self) -> usize {
        Rc::as_ptr(&self.storage.borrow().text_props) as usize
    }

    pub(crate) fn trace_text_prop_roots_with(&self, visit: &mut dyn FnMut(Value)) {
        let storage = self.storage.borrow();
        storage.text_props.for_each_root(&mut *visit);
        let epoch = storage.content_epoch;
        let tick = storage.text_props.syntax_prop_tick();
        for entry in storage.syntax_byte_run_memo.borrow_mut().iter_mut() {
            if entry.epoch == epoch && entry.tick == tick {
                if let Some(value) = entry.value {
                    visit(value);
                }
            } else {
                *entry = SyntaxByteRunMemoEntry::default();
            }
        }
        for entry in storage.syntax_char_run_memo.borrow_mut().iter_mut() {
            if entry.epoch == epoch && entry.tick == tick {
                if let Some(value) = entry.value {
                    visit(value);
                }
            } else {
                *entry = SyntaxCharRunMemoEntry::default();
            }
        }
    }

    /// Register a marker in this buffer. Updates `LispMarker` fields
    /// authoritatively (buffer/bytepos/charpos/insertion_type) and splices
    /// the marker into this buffer's intrusive chain at head.
    ///
    /// **Precondition:** `marker_ptr.data.next_marker_ptr()` is null, i.e.
    /// the marker is not currently on any chain. Callers re-binding a marker
    /// must `chain_unlink` from the old buffer first; the `debug_assert!` in
    /// `chain_splice_at_head` catches violations.
    ///
    /// # Safety
    /// `marker_ptr` must be a live `MarkerObj` allocated via
    /// `TaggedHeap::alloc_marker`, and must not currently be on any chain
    /// (`chain_unlink` first when re-binding). The body dereferences it.
    #[doc(hidden)]
    pub unsafe fn register_marker(
        &self,
        marker_ptr: *mut neovm_value::tagged::header::MarkerObj,
        buffer_id: BufferId,
        position: TextPositionAnchor,
        insertion_type: InsertionType,
    ) {
        // Update LispMarker so its fields are authoritative before the
        // chain ever exposes this marker.
        //
        // SAFETY: `marker_ptr` is a live MarkerObj allocated via
        // `TaggedHeap::alloc_marker`; writes through a raw pointer are
        // sound for the heap's lifetime. The chain precondition is
        // enforced by `chain_splice_at_head`'s debug_assert below.
        unsafe {
            (*marker_ptr).data.attach_to(buffer_id);
            set_marker_data_anchor(&mut (*marker_ptr).data, position);
            (*marker_ptr).data.set_last_position_valid(true);
            (*marker_ptr)
                .data
                .set_insertion_type(insertion_type == InsertionType::After);
        }
        // SAFETY: `register_marker`'s contract is this splice's contract.
        unsafe { self.chain_splice_at_head(marker_ptr) };
    }

    /// Walk the chain and invoke `f` with each node's raw pointer. The pdump
    /// needs the node identity, not only the payload, to assign dump-local
    /// marker ids from one table shared with Lisp marker Values.
    ///
    /// SAFETY: walks live chain-owned MarkerObj pointers from
    /// `storage.markers_head` until null; each `(*curr).data` reference
    /// stays valid for the duration of the call because the GC sweep
    /// runs `unchain_dead_markers` between mark and free.
    pub(crate) fn chain_walk_nodes<F: FnMut(*mut neovm_value::tagged::header::MarkerObj)>(
        &self,
        mut f: F,
    ) {
        let storage = self.storage.borrow();
        let mut curr = storage.markers_head;
        unsafe {
            while !curr.is_null() {
                f(curr);
                curr = (*curr).data.next_marker_ptr();
            }
        }
    }

    /// Return GNU `record_marker_adjustments` entries for markers whose
    /// Lisp character positions are in the deleted range `[from, to]`.
    pub(crate) fn marker_adjustments_for_delete(
        &self,
        range: TextEditRange,
    ) -> Vec<(neovm_value::value::Value, i64)> {
        let storage = self.storage.borrow();
        let mut marker_index = storage.marker_index.borrow_mut();
        // SAFETY: every reachable node on `storage.markers_head` is a live
        // `MarkerObj`; `prepare_for_edit` rebuilds on any GC unchain epoch bump.
        if let Some(index) = unsafe { marker_index.prepare_for_edit(storage.markers_head) } {
            return unsafe { index.collect_delete_adjustments(range) };
        }
        drop(marker_index);
        let from1 = range.char_start().to_lisp().as_i64();
        let to1 = range.char_end().to_lisp().as_i64();
        let mut curr = storage.markers_head;
        let mut adjustments = Vec::new();
        unsafe {
            while !curr.is_null() {
                let data = &(*curr).data;
                let charpos1 = marker_data_anchor(data).char_pos().to_lisp().as_i64();
                if from1 <= charpos1 && charpos1 <= to1 {
                    let target = if data.insertion_type() { to1 } else { from1 };
                    let adjustment = target - charpos1;
                    if adjustment != 0 {
                        adjustments.push((
                            neovm_value::value::Value::from_veclike_ptr(
                                curr as *const neovm_value::tagged::header::VecLikeHeader,
                            ),
                            adjustment,
                        ));
                    }
                }
                curr = data.next_marker_ptr();
            }
        }
        adjustments
    }

    /// GNU `attach_marker's position write (src/marker.c): `m->charpos' and
    /// `m->bytepos', and nothing else.
    /// # Safety
    /// `marker` is a live `MarkerObj` on this buffer's chain. The caller
    /// roots it for the duration of the write.
    pub(crate) unsafe fn move_marker_ptr_to_anchor(
        &self,
        marker: *mut neovm_value::tagged::header::MarkerObj,
        position: TextPositionAnchor,
    ) {
        // SAFETY: `marker` is a live GC-owned MarkerObj that the caller has
        // established is on THIS buffer's chain, so the heap still owns the
        // allocation and the write targets chain-owned fields only.
        let old_bytepos = unsafe {
            let old = marker_data_byte_pos(&(*marker).data);
            set_marker_data_anchor(&mut (*marker).data, position);
            (*marker).data.set_last_position_valid(true);
            old
        };
        let storage = self.storage.borrow();
        storage
            .marker_index
            .borrow_mut()
            .on_move(old_bytepos, position.emacs_byte_pos(), marker);
    }

    /// Read a chained marker's position anchor and insertion type directly
    /// from its payload. `None` when the marker is detached from every chain
    /// (GNU `marker_position` reports nil for an unchained marker).
    /// # Safety
    /// `marker` is null, or it is a live `MarkerObj` the caller roots for
    /// the duration of the read.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) unsafe fn marker_chain_anchor_of(
        &self,
        marker: *mut neovm_value::tagged::header::MarkerObj,
    ) -> Option<(TextPositionAnchor, InsertionType)> {
        if marker.is_null() {
            return None;
        }
        // SAFETY: the caller obtained `marker` from a live buffer-chain node
        // (or from a Lisp marker Value the chain keeps alive); only the
        // payload's own fields are read.
        unsafe {
            let data = &(*marker).data;
            if !data.chained() {
                return None;
            }
            let ins = if data.insertion_type() {
                InsertionType::After
            } else {
                InsertionType::Before
            };
            Some((marker_data_anchor(data), ins))
        }
    }

    /// Unlink `marker` from this buffer's chain by object identity: one walk
    /// that finds and splices it (GNU `unchain_marker` keeps the predecessor
    /// as it goes). Between GC cycles every chain node is live:
    /// `unchain_dead_markers` splices unmarked MarkerObjs out between the
    /// mark and sweep phases.
    ///
    /// Returns whether the marker was found.
    pub(crate) fn remove_marker_ptr(
        &self,
        marker: *mut neovm_value::tagged::header::MarkerObj,
    ) -> bool {
        let mut storage = self.storage.borrow_mut();
        let mut prev: *mut neovm_value::tagged::header::MarkerObj = std::ptr::null_mut();
        let mut curr = storage.markers_head;
        // SAFETY: `curr` walks live chain-owned MarkerObj pointers from
        // `storage.markers_head`; `prev` is the previous node (null at the
        // head). Writes go to chain-owned links and the leaving marker's
        // own fields.
        unsafe {
            while !curr.is_null() {
                #[cfg(test)]
                MARKER_UNLINK_VISITS.with(|visits| visits.set(visits.get() + 1));
                let next = (*curr).data.next_marker_ptr();
                if curr == marker {
                    let old_bytepos = marker_data_byte_pos(&(*curr).data);
                    if prev.is_null() {
                        storage.markers_head = next;
                    } else {
                        (*prev).data.set_next_marker(next);
                    }
                    (*curr).data.set_next_marker(std::ptr::null_mut());
                    (*curr).data.set_chained(false);
                    (*curr).data.detach();
                    storage
                        .marker_index
                        .borrow_mut()
                        .on_remove(old_bytepos, curr);
                    return true;
                }
                prev = curr;
                curr = next;
            }
        }
        false
    }

    #[cfg(feature = "test-support")]
    /// Return true iff `marker` is currently spliced into this buffer's chain.
    /// Used by BufferManager to pick the correct buffer when updating
    /// insertion type across buffers.
    pub(crate) fn has_marker_ptr(
        &self,
        marker: *mut neovm_value::tagged::header::MarkerObj,
    ) -> bool {
        let storage = self.storage.borrow();
        let mut curr = storage.markers_head;
        // SAFETY: chain walks live chain-owned MarkerObj pointers until null.
        unsafe {
            while !curr.is_null() {
                if curr == marker {
                    return true;
                }
                curr = (*curr).data.next_marker_ptr();
            }
        }
        false
    }

    /// GNU insdel.c:1793: retain marker character positions after casing.
    /// Read the backend directly: stale marker byte anchors must never seed a
    /// character-to-byte conversion while this resynchronization is in flight.
    /// The caller exclusively owns this buffer's mutation, as for other edits.
    pub(crate) fn resync_marker_byte_positions(&self) {
        let storage = self.storage.borrow();
        let mut markers = Vec::new();
        let mut curr = storage.markers_head;
        // SAFETY: every non-null chain node is a live chain-owned MarkerObj;
        // the exclusive buffer edit keeps the chain and allocations alive.
        unsafe {
            while !curr.is_null() {
                markers.push(curr);
                curr = (*curr).data.next_marker_ptr();
            }
            markers.sort_unstable_by_key(|marker| (**marker).data.charpos);
            let mut anchor = TextPositionAnchor::new(CharPos0::ZERO, EmacsBytePos::ZERO);
            for marker in markers {
                let position = (*marker).data.charpos;
                let byte = scan_forward(&storage.backend, anchor, position);
                anchor = TextPositionAnchor::new(position, byte);
                set_marker_data_anchor(&mut (*marker).data, anchor);
            }
        }
        storage.marker_index.borrow_mut().invalidate();
    }

    pub(crate) fn adjust_markers_for_insert_extent(
        &self,
        insert_pos: EmacsBytePos,
        extent: TextExtent,
    ) {
        if extent.emacs_bytes().is_empty() {
            return;
        }
        let storage = self.storage.borrow();
        let mut marker_index = storage.marker_index.borrow_mut();
        // SAFETY: every reachable node on `storage.markers_head` is a live
        // `MarkerObj`; `prepare_for_edit` rebuilds on any GC unchain epoch bump.
        if let Some(index) = unsafe { marker_index.prepare_for_edit(storage.markers_head) } {
            unsafe { index.adjust_for_insert(insert_pos, extent) };
            return;
        }
        drop(marker_index);
        let insert_delta = TextExtentDelta::insertion(extent);
        let mut curr = storage.markers_head;
        // SAFETY: `curr` walks live chain-owned MarkerObj pointers from
        // `markers_head` until null. Each non-null node was spliced in via
        // `chain_splice_at_head`, so its `data.next_marker` is a valid
        // chain link or null.
        unsafe {
            while !curr.is_null() {
                let data = &mut (*curr).data;
                let marker_byte_pos = marker_data_byte_pos(data);
                if marker_byte_pos > insert_pos {
                    apply_marker_data_delta(data, insert_delta);
                } else if marker_byte_pos == insert_pos && data.insertion_type() {
                    // insertion_type == true means "after" in GNU terms.
                    apply_marker_data_delta(data, insert_delta);
                }
                curr = data.next_marker_ptr();
            }
        }
    }

    /// Like normal insert marker adjustment, but ignores `insertion_type` for
    /// markers AT `insert_pos`. Used by the GNU-equivalent replace path, where
    /// markers that ended up at `from_byte` (after the prior delete collapsed
    /// inside-region markers there) must NOT advance past the inserted text —
    /// matching GNU `adjust_markers_for_replace` (insdel.c:341).
    pub(crate) fn adjust_markers_for_insert_extent_strict_after(
        &self,
        insert_pos: EmacsBytePos,
        extent: TextExtent,
    ) {
        if extent.emacs_bytes().is_empty() {
            return;
        }
        let storage = self.storage.borrow();
        let mut marker_index = storage.marker_index.borrow_mut();
        // SAFETY: same invariant as `adjust_markers_for_insert_extent`.
        if let Some(index) = unsafe { marker_index.prepare_for_edit(storage.markers_head) } {
            unsafe { index.adjust_for_insert_strict_after(insert_pos, extent) };
            return;
        }
        drop(marker_index);
        let insert_delta = TextExtentDelta::insertion(extent);
        let mut curr = storage.markers_head;
        // SAFETY: same invariant as adjust_markers_for_insert.
        unsafe {
            while !curr.is_null() {
                let data = &mut (*curr).data;
                if marker_data_byte_pos(data) > insert_pos {
                    apply_marker_data_delta(data, insert_delta);
                }
                curr = data.next_marker_ptr();
            }
        }
    }

    pub(crate) fn adjust_markers_for_delete_range(&self, range: TextEditRange) {
        if range.is_empty() {
            return;
        }
        let storage = self.storage.borrow();
        let mut marker_index = storage.marker_index.borrow_mut();
        // SAFETY: same invariant as `adjust_markers_for_insert_extent`.
        if let Some(index) = unsafe { marker_index.prepare_for_edit(storage.markers_head) } {
            unsafe { index.adjust_for_delete(range) };
            return;
        }
        drop(marker_index);
        let delete_delta = TextExtentDelta::deletion(range.extent());
        let mut curr = storage.markers_head;
        // SAFETY: same invariant as adjust_markers_for_insert.
        unsafe {
            while !curr.is_null() {
                let data = &mut (*curr).data;
                let marker_byte_pos = marker_data_byte_pos(data);
                // GNU-equivalent for coherent anchors (GNU `insdel.c:262-273`
                // compares charpos `> to`, collapsing `(from, to]` to `from`);
                // for incoherent anchors at `end`, comparing bytepos collapses
                // directly to `start_anchor` so checked delta arithmetic does
                // not underflow.
                if marker_byte_pos > range.byte_end() {
                    apply_marker_data_delta(data, delete_delta);
                } else if marker_byte_pos > range.byte_start() {
                    set_marker_data_anchor(data, range.start_anchor());
                }
                curr = data.next_marker_ptr();
            }
        }
    }

    pub(crate) fn adjust_markers_for_replace_range(
        &self,
        old_range: TextEditRange,
        new_extent: TextExtent,
    ) {
        if old_range.is_empty() {
            self.adjust_markers_for_insert_extent(old_range.byte_start(), new_extent);
            return;
        }

        let storage = self.storage.borrow();
        let mut marker_index = storage.marker_index.borrow_mut();
        // SAFETY: same invariant as `adjust_markers_for_insert_extent`.
        if let Some(index) = unsafe { marker_index.prepare_for_edit(storage.markers_head) } {
            unsafe { index.adjust_for_replace(old_range, new_extent) };
            return;
        }
        drop(marker_index);
        let replace_delta = TextExtentDelta::replacement(old_range.extent(), new_extent);
        let mut curr = storage.markers_head;
        // SAFETY: same invariant as adjust_markers_for_insert.
        unsafe {
            while !curr.is_null() {
                let data = &mut (*curr).data;
                let marker_byte_pos = marker_data_byte_pos(data);
                // Match GNU `insdel.c:367-376` (`adjust_markers_for_replace`):
                // markers with `bytepos >= prev_to_byte` shift by
                // `(diff_chars, diff_bytes)`, and markers strictly inside
                // `(from_byte, prev_to_byte)` collapse to `(from, from_byte)`.
                if marker_byte_pos >= old_range.byte_end() {
                    apply_marker_data_delta(data, replace_delta);
                } else if marker_byte_pos > old_range.byte_start() {
                    set_marker_data_anchor(data, old_range.start_anchor());
                }
                curr = data.next_marker_ptr();
            }
        }
    }

    pub(crate) fn advance_markers_at_position(&self, pos: EmacsBytePos, extent: TextExtent) {
        if extent.emacs_bytes().is_empty() {
            return;
        }
        let storage = self.storage.borrow();
        let mut marker_index = storage.marker_index.borrow_mut();
        // SAFETY: same invariant as `adjust_markers_for_insert_extent`.
        if let Some(index) = unsafe { marker_index.prepare_for_edit(storage.markers_head) } {
            unsafe { index.advance_at_position(pos, extent) };
            return;
        }
        drop(marker_index);
        let insert_delta = TextExtentDelta::insertion(extent);
        let mut curr = storage.markers_head;
        // SAFETY: same invariant as adjust_markers_for_insert.
        unsafe {
            while !curr.is_null() {
                let data = &mut (*curr).data;
                if marker_data_byte_pos(data) == pos {
                    apply_marker_data_delta(data, insert_delta);
                }
                curr = data.next_marker_ptr();
            }
        }
    }

    /// Unlink every chain node whose `LispMarker.buffer` is in `killed`.
    /// Sole entry point for kill-buffer marker cleanup: covers both the
    /// kill-root case (killed_set contains the root and all its
    /// indirects, so every marker on the shared chain matches) and the
    /// kill-indirect case (killed_set is just the dying indirect; root
    /// and sibling-indirect markers stay attached).
    pub(crate) fn remove_markers_for_buffers(&self, killed: &std::collections::HashSet<BufferId>) {
        let mut storage = self.storage.borrow_mut();
        storage.mode_line_clipped.retain(|id| !killed.contains(id));
        let mut prev: *mut neovm_value::tagged::header::MarkerObj = std::ptr::null_mut();
        let mut curr = storage.markers_head;
        // SAFETY: `curr` walks live chain-owned MarkerObj pointers installed
        // via `chain_splice_at_head`; `prev` is the previous node (null at the
        // head). Writes go to chain links and the leaving marker's fields.
        unsafe {
            while !curr.is_null() {
                let next = (*curr).data.next_marker_ptr();
                let data = &mut (*curr).data;
                let belongs_to_killed = data
                    .buffer_id()
                    .map(|id| killed.contains(&id))
                    .unwrap_or(false);
                if belongs_to_killed {
                    if prev.is_null() {
                        storage.markers_head = next;
                    } else {
                        (*prev).data.set_next_marker(next);
                    }
                    data.set_next_marker(std::ptr::null_mut());
                    data.set_chained(false);
                    data.detach();
                    // Preserve charpos/bytepos and last_position_valid so
                    // `marker-last-position` keeps GNU semantics across
                    // kill-buffer (cf. unchain_marker, marker.c:684).
                } else {
                    prev = curr;
                }
                curr = next;
            }
        }
        storage.marker_index.borrow_mut().invalidate();
    }

    /// Retarget marker owners after `buffer-swap-text` moves this whole
    /// text object to another buffer. GNU swaps the marker chains with
    /// `struct buffer_text`, then rewrites each marker's `buffer` slot to
    /// the new owning buffer.
    pub(crate) fn retarget_markers_for_buffer_swap(&self, from: BufferId, to: BufferId) {
        let storage = self.storage.borrow();
        let mut curr = storage.markers_head;
        // SAFETY: same intrusive-chain invariant as `chain_unlink`; each node
        // was linked through this BufferText and remains live while present.
        unsafe {
            while !curr.is_null() {
                let data = &mut (*curr).data;
                if data.buffer_id() == Some(from) {
                    data.attach_to(to);
                }
                curr = data.next_marker_ptr();
            }
        }
    }

    /// Raw pointer to the `markers_head` slot inside this buffer's
    /// storage. ONLY for GC use — bypasses RefCell's runtime borrow
    /// checks. Callers must hold exclusive access to the tagged heap and
    /// have no outstanding storage borrows (GC is stop-the-world).
    ///
    /// Used by `TaggedHeap::unchain_dead_markers` to splice unmarked
    /// MarkerObj nodes out of the intrusive per-buffer chain before
    /// `sweep_objects` frees them.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) unsafe fn markers_head_slot_raw(
        &self,
    ) -> *mut *mut neovm_value::tagged::header::MarkerObj {
        let storage_ptr: *mut BufferTextStorage = self.storage.as_ptr();
        unsafe { &mut (*storage_ptr).markers_head as *mut _ }
    }

    /// Splice `marker` at the head of this buffer's marker chain.
    /// Overwrites `marker.next_marker` with the old head.
    /// Caller sets `marker.buffer` / `marker.bytepos` / `marker.charpos` —
    /// this helper only manipulates chain topology.
    ///
    /// **Precondition:** `marker.next_marker` must be null (marker is not
    /// currently on any chain). Violating this silently truncates the
    /// other chain. `debug_assert!` enforces it in debug builds.
    /// # Safety
    /// `marker` is a live `MarkerObj` allocated by `TaggedHeap::alloc_marker`,
    /// not currently on any chain, and not collected during this call.
    /// `next_marker` is null; a non-null link truncates the other chain.
    pub(crate) unsafe fn chain_splice_at_head(
        &self,
        marker: *mut neovm_value::tagged::header::MarkerObj,
    ) {
        let mut storage = self.storage.borrow_mut();
        let old_head = storage.markers_head;
        unsafe {
            // SAFETY: `marker` must be a live MarkerObj allocated via
            // TaggedHeap::alloc_marker and not currently on any other chain
            // (see precondition above). Writing through the pointer is sound
            // because the heap retains ownership for the lifetime of the
            // MarkerObj.
            debug_assert!(
                (*marker).data.next_marker_ptr().is_null(),
                "chain_splice_at_head: marker is already on a chain"
            );
            // `chained` must agree with the link state it summarises, or the
            // O(1) "is this marker chained?" test that replaced a chain walk
            // would answer wrongly. Checked here so the whole debug suite
            // proves the bit rather than assuming it.
            debug_assert!(
                !(*marker).data.chained(),
                "chain_splice_at_head: marker is already flagged chained"
            );
            (*marker).data.set_next_marker(old_head);
            (*marker).data.set_chained(true);
            let bytepos = marker_data_byte_pos(&(*marker).data);
            storage
                .marker_index
                .borrow_mut()
                .on_register(bytepos, marker);
        }
        storage.markers_head = marker;
    }

    /// Unlink `marker` from this buffer's chain. Silent no-op if not present.
    /// Does NOT clear `marker.buffer` / positions — caller owns semantic cleanup.
    ///
    /// Unlike GNU `unchain_marker` (marker.c:684), which hard-asserts that
    /// the marker is in the chain, we tolerate absent markers. This is
    /// defensive: callers currently include code paths that may be
    /// double-invoked during GC sweep and kill-buffer cleanup in T8/T9.
    #[doc(hidden)]
    pub fn chain_unlink(&self, marker: *mut neovm_value::tagged::header::MarkerObj) {
        let mut storage = self.storage.borrow_mut();
        let mut prev: *mut neovm_value::tagged::header::MarkerObj = std::ptr::null_mut();
        let mut curr = storage.markers_head;
        // SAFETY: `curr` walks live chain-owned MarkerObj pointers installed
        // via `chain_splice_at_head`; `prev` is the previous node (null at the
        // head). No read goes past a null terminator; mutations rewrite only
        // chain-owned links.
        unsafe {
            while !curr.is_null() {
                #[cfg(test)]
                MARKER_UNLINK_VISITS.with(|visits| visits.set(visits.get() + 1));
                let next = (*curr).data.next_marker_ptr();
                if curr == marker {
                    let old_bytepos = marker_data_byte_pos(&(*curr).data);
                    if prev.is_null() {
                        storage.markers_head = next;
                    } else {
                        (*prev).data.set_next_marker(next);
                    }
                    (*curr).data.set_next_marker(std::ptr::null_mut());
                    (*curr).data.set_chained(false);
                    storage
                        .marker_index
                        .borrow_mut()
                        .on_remove(old_bytepos, curr);
                    return;
                }
                prev = curr;
                curr = next;
            }
        }
        storage.marker_index.borrow_mut().invalidate();
    }

    /// Walk the chain from head to tail, collecting raw pointers in order.
    /// Test-only helper.
    #[cfg(any(test, feature = "test-support"))]
    pub fn chain_walk_collect(&self) -> Vec<*mut neovm_value::tagged::header::MarkerObj> {
        let storage = self.storage.borrow();
        let mut out = Vec::new();
        let mut curr = storage.markers_head;
        // SAFETY: Same invariant as `chain_unlink` — `curr` walks live
        // chain-owned MarkerObj pointers from `storage.markers_head`
        // until a null terminator.
        unsafe {
            while !curr.is_null() {
                out.push(curr);
                curr = (*curr).data.next_marker_ptr();
            }
        }
        out
    }

    /// Remember a completed scan's endpoint as a reusable anchor, replacing
    /// round-robin once the ring is full.
    fn remember_scan_anchor(storage: &BufferTextStorage, anchor: TextPositionAnchor) {
        // A SORTED anchor table (by byte, hence by char) with binary-search
        // neighbours (see `char_position_bounds`): the 16-slot ring it
        // replaced covered ~8 KB of a buffer, so on a large file every jump
        // beyond it walked from a distant hint. Near-duplicates are skipped;
        // a full table halves its density.
        let mut cache = storage.anchor_cache.borrow_mut();
        let byte = anchor.emacs_byte_pos().get();
        let idx = cache.partition_point(|a| a.emacs_byte_pos().get() < byte);
        let anchor_delta = byte - anchor.char_pos().get();
        let same_prev = idx > 0
            && cache[idx - 1].emacs_byte_pos().get() - cache[idx - 1].char_pos().get()
                == anchor_delta;
        let same_next = idx < cache.len()
            && cache[idx].emacs_byte_pos().get() - cache[idx].char_pos().get() == anchor_delta;
        // Redundant interior anchor inside an already-proven pure-ASCII run:
        // keeping only the two endpoints keeps `anchor_cache` tiny and widens
        // `SingleByteSpanRing` coverage from 512 B to tens/hundreds of KB.
        if same_prev && same_next {
            return;
        }
        if same_prev
            && idx >= 2
            && cache[idx - 2].emacs_byte_pos().get() - cache[idx - 2].char_pos().get()
                == anchor_delta
        {
            cache[idx - 1] = anchor;
            return;
        }
        if same_next
            && idx + 1 < cache.len()
            && cache[idx + 1].emacs_byte_pos().get() - cache[idx + 1].char_pos().get()
                == anchor_delta
        {
            cache[idx] = anchor;
            return;
        }
        let near = POSITION_ANCHOR_STRIDE / 2;
        if idx < cache.len() && cache[idx].emacs_byte_pos().get() - byte < near {
            return;
        }
        if idx > 0 && byte - cache[idx - 1].emacs_byte_pos().get() < near {
            return;
        }
        if cache.len() >= POSITION_ANCHOR_TABLE_CAP {
            let mut i = 0usize;
            cache.retain(|_| {
                i += 1;
                i.is_multiple_of(2)
            });
            let idx = cache.partition_point(|a| a.emacs_byte_pos().get() < byte);
            cache.insert(idx, anchor);
            return;
        }
        cache.insert(idx, anchor);
    }

    fn ensure_position_anchor_cache_current(storage: &BufferTextStorage, content_epoch: u64) {
        if storage.anchor_cache_key.get() != content_epoch {
            storage.anchor_cache.borrow_mut().clear();
            storage.anchor_cache_key.set(content_epoch);
        }
    }

    fn refine_char_position_bounds(
        storage: &BufferTextStorage,
        target: CharPos0,
        bounds: &mut TextPositionBounds,
    ) {
        {
            let cache = storage.anchor_cache.borrow();
            let idx = cache.partition_point(|a| a.char_pos() < target);
            if idx < cache.len() {
                bounds.consider_char_anchor(target, cache[idx]);
            }
            if idx > 0 {
                bounds.consider_char_anchor(target, cache[idx - 1]);
            }
        }
        if bounds.interpolate_char(target).is_some() {
            return;
        }

        let mut distance = CharLen::new(POSITION_DISTANCE_BASE);
        // T7: marker chain walk. The chain carries the same (char, byte)
        // pairs that the deleted Vec<MarkerEntry> used to.
        //
        // SAFETY: `curr` walks live chain-owned MarkerObj pointers from
        // `storage.markers_head` until null. Each non-null node was spliced in
        // via `chain_splice_at_head`, so its `data.next_marker` is a valid
        // chain link or null.
        let mut curr = storage.markers_head;
        unsafe {
            while !curr.is_null() {
                let data = &(*curr).data;
                bounds.consider_char_anchor(target, marker_data_anchor(data));
                if bounds.char_target_is_near(target, distance) {
                    break;
                }
                distance = distance.add_len(CharLen::new(POSITION_DISTANCE_INCR));
                curr = data.next_marker_ptr();
            }
        }
    }

    fn refine_byte_position_bounds(
        storage: &BufferTextStorage,
        target: EmacsBytePos,
        bounds: &mut TextPositionBounds,
    ) {
        {
            let cache = storage.anchor_cache.borrow();
            let idx = cache.partition_point(|a| a.emacs_byte_pos() < target);
            if idx < cache.len() {
                bounds.consider_byte_anchor(target, cache[idx]);
            }
            if idx > 0 {
                bounds.consider_byte_anchor(target, cache[idx - 1]);
            }
        }
        if bounds.interpolate_byte(target).is_some() {
            return;
        }

        let mut distance = EmacsByteLen::new(POSITION_DISTANCE_BASE);
        // T7: marker chain walk. See sibling comment in
        // `refine_char_position_bounds` for the SAFETY rationale.
        let mut curr = storage.markers_head;
        unsafe {
            while !curr.is_null() {
                let data = &(*curr).data;
                bounds.consider_byte_anchor(target, marker_data_anchor(data));
                if bounds.byte_target_is_near(target, distance) {
                    break;
                }
                distance = distance.add_len(EmacsByteLen::new(POSITION_DISTANCE_INCR));
                curr = data.next_marker_ptr();
            }
        }
    }

    /// Convert a character position to a logical Emacs byte offset using an
    /// anchor-bracketed cached search. Mirrors GNU `buf_charpos_to_bytepos`
    /// (`src/marker.c:167`).
    /// Chars==bytes identity head inline; anchor machinery out-of-line (see
    /// `emacs_byte_pos_to_char_pos`).
    #[inline]
    pub fn char_pos_to_emacs_byte_pos(&self, target: CharPos0) -> EmacsBytePos {
        #[cfg(test)]
        CHAR_POS_TO_EMACS_BYTE_POS_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        {
            let storage = self.storage.borrow();
            let metrics = storage.metrics;
            if metrics.char_len().get() == metrics.emacs_byte_len().get() {
                return if target >= metrics.char_end() {
                    metrics.emacs_byte_end()
                } else {
                    EmacsBytePos::new(target.get())
                };
            }
        }
        self.char_pos_to_emacs_byte_pos_multibyte(target)
    }

    fn char_pos_to_emacs_byte_pos_multibyte(&self, target: CharPos0) -> EmacsBytePos {
        let storage = self.storage.borrow();
        let metrics = storage.metrics;
        let content_epoch = storage.content_epoch;
        let total_chars = storage.metrics.char_len();
        let total_bytes = storage.metrics.emacs_byte_len();

        if target >= metrics.char_end() {
            return metrics.emacs_byte_end();
        }

        // Unibyte fast path: char == byte, no scan needed.
        if total_chars.get() == total_bytes.get() {
            return EmacsBytePos::new(target.get());
        }

        // Exact cache hit first: O(1) for every backend (including Rope/PieceTree)
        // without touching `anchor_cache` or descending a backend index.
        let cached = storage.pos_cache.get();
        if let Some(hit) = cached.find_char(content_epoch, target) {
            return hit;
        }

        if storage.backend.position_lookup().uses_backend_index() {
            let result = storage.backend.char_pos_to_emacs_byte_pos(target);
            storage
                .pos_cache
                .set(cached.record(content_epoch, TextPositionAnchor::new(target, result)));
            return result;
        }

        if let Some(result) = storage.single_byte_span.char_to_byte(content_epoch, target) {
            storage
                .pos_cache
                .set(cached.record(content_epoch, TextPositionAnchor::new(target, result)));
            return result;
        }

        Self::ensure_position_anchor_cache_current(&storage, content_epoch);

        // Single-pass progressive bracketing: structural anchors + `pos_cache`
        // first, then refine the SAME `TextPositionBounds` with `anchor_cache`,
        // and only walk `markers_head` if neither proves a single-byte span.
        let mut bounds = TextPositionBounds::new(TextPositionAnchor::new(
            metrics.char_end(),
            metrics.emacs_byte_end(),
        ));
        storage
            .backend
            .storage_position_hint()
            .consider_char_anchor(&mut bounds, target);
        cached.consider_char_bounds(content_epoch, target, &mut bounds);
        if let Some(result) = bounds.interpolate_char(target) {
            Self::remember_single_byte_span(&storage, bounds);
            storage
                .pos_cache
                .set(cached.record(content_epoch, TextPositionAnchor::new(target, result)));
            return result;
        }

        if !bounds.char_target_is_near(target, CharLen::new(POSITION_DISTANCE_BASE)) {
            Self::refine_char_position_bounds(&storage, target, &mut bounds);

            // GNU marker.c CONSIDER: an all-single-byte bracket converts by
            // arithmetic. Worth checking before every scan -- a source file is
            // multibyte for a handful of curly quotes, so the whole-buffer fast
            // path above misses while nearly every local span still qualifies.
            if let Some(result) = bounds.interpolate_char(target) {
                Self::remember_single_byte_span(&storage, bounds);
                storage
                    .pos_cache
                    .set(cached.record(content_epoch, TextPositionAnchor::new(target, result)));
                return result;
            }
        }

        let nearest_anchor = bounds.nearest_char_anchor(target);
        let result = if nearest_anchor.char_pos() <= target {
            scan_forward(&storage.backend, nearest_anchor, target)
        } else {
            scan_backward(&storage.backend, nearest_anchor, target)
        };

        // Mirror GNU marker.c:238-241: insert an anchor when the scan actually
        // walked more than POSITION_ANCHOR_STRIDE positions.
        let walked = bounds.min_char_walk(target);
        if walked.get() > POSITION_ANCHOR_STRIDE {
            Self::remember_scan_anchor(&storage, TextPositionAnchor::new(target, result));
        }

        storage
            .pos_cache
            .set(cached.record(content_epoch, TextPositionAnchor::new(target, result)));
        result
    }

    /// GNU `Z == Z_BYTE`: when every character of the text is one byte, returns
    /// a sealed [`SingleByteBufferEnd`] witness carrying the text's end byte
    /// position; `None` once any character is multibyte. One borrow, for a
    /// caller converting many positions at once.
    #[inline]
    pub fn single_byte_chars_end(&self) -> Option<SingleByteBufferEnd<'_>> {
        let metrics = self.storage.borrow().metrics;
        (metrics.char_len().get() == metrics.emacs_byte_len().get())
            .then(|| SingleByteBufferEnd(metrics.emacs_byte_end(), std::marker::PhantomData))
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Convert a valid character position without growing the position-anchor
    /// vector. Backend lookups only read existing nodes or update the gap
    /// backend's fixed-size anchor ring; no heap storage is published.
    pub(crate) fn char_pos_to_emacs_byte_pos_no_alloc(&self, target: CharPos0) -> EmacsBytePos {
        self.storage
            .borrow()
            .backend
            .char_pos_to_emacs_byte_pos(target)
    }

    /// Convert a valid character-boundary byte position without growing the
    /// position-anchor vector. The caller owns byte-boundary validation.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn emacs_byte_pos_to_char_pos_no_alloc(&self, target: EmacsBytePos) -> CharPos0 {
        self.storage
            .borrow()
            .backend
            .emacs_byte_pos_to_char_pos(target)
    }

    /// Convert a logical Emacs byte position to a character position. Symmetric
    /// to `buf_charpos_to_bytepos` — shares the same anchor + cache machinery.
    ///
    /// The chars==bytes identity head is split out inline: match-data
    /// publication converts two positions per match, and for ASCII-content
    /// buffers the whole conversion is a borrow + two compares — the
    /// out-of-line anchor machinery below kept it at ~110 Ir per call.
    #[inline]
    pub fn emacs_byte_pos_to_char_pos(&self, target: EmacsBytePos) -> CharPos0 {
        {
            let storage = self.storage.borrow();
            let metrics = storage.metrics;
            if metrics.char_len().get() == metrics.emacs_byte_len().get() {
                return if target >= metrics.emacs_byte_end() {
                    metrics.char_end()
                } else {
                    CharPos0::new(target.get())
                };
            }
        }
        self.emacs_byte_pos_to_char_pos_multibyte(target)
    }

    fn emacs_byte_pos_to_char_pos_multibyte(&self, target: EmacsBytePos) -> CharPos0 {
        #[cfg(test)]
        MULTIBYTE_BYTE_TO_CHAR_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let storage = self.storage.borrow();
        let metrics = storage.metrics;
        let content_epoch = storage.content_epoch;
        let total_chars = storage.metrics.char_len();
        let total_bytes = storage.metrics.emacs_byte_len();

        if target >= metrics.emacs_byte_end() {
            return metrics.char_end();
        }

        // Unibyte fast path: char == byte, no scan needed.
        if total_chars.get() == total_bytes.get() {
            return CharPos0::new(target.get());
        }

        // Exact cache hit first: O(1) for every backend without touching
        // `anchor_cache` or descending a backend index. `pos_cache` only ever
        // stores valid character-boundary anchors.
        let cached = storage.pos_cache.get();
        if let Some(hit) = cached.find_byte(content_epoch, target) {
            return hit;
        }

        if storage.backend.position_lookup().uses_backend_index()
            && storage
                .backend
                .emacs_byte_at_pos(target)
                .is_none_or(|byte| (byte & 0xC0) != 0x80)
        {
            let result = storage.backend.emacs_byte_pos_to_char_pos(target);
            storage
                .pos_cache
                .set(cached.record(content_epoch, TextPositionAnchor::new(result, target)));
            return result;
        }

        if let Some(result) = storage.single_byte_span.byte_to_char(content_epoch, target) {
            storage
                .pos_cache
                .set(cached.record(content_epoch, TextPositionAnchor::new(result, target)));
            return result;
        }

        Self::ensure_position_anchor_cache_current(&storage, content_epoch);

        // Single-pass progressive bracketing: structural anchors + `pos_cache`
        // first, then refine the SAME `TextPositionBounds` with `anchor_cache`,
        // and only walk `markers_head` if neither proves a single-byte span.
        let mut bounds = TextPositionBounds::new(TextPositionAnchor::new(
            metrics.char_end(),
            metrics.emacs_byte_end(),
        ));
        storage
            .backend
            .storage_position_hint()
            .consider_byte_anchor(&mut bounds, target);
        cached.consider_byte_bounds(content_epoch, target, &mut bounds);
        if let Some(result) = bounds.interpolate_byte(target) {
            Self::remember_single_byte_span(&storage, bounds);
            storage
                .pos_cache
                .set(cached.record(content_epoch, TextPositionAnchor::new(result, target)));
            return result;
        }

        if !bounds.byte_target_is_near(target, EmacsByteLen::new(POSITION_DISTANCE_BASE)) {
            Self::refine_byte_position_bounds(&storage, target, &mut bounds);

            // GNU marker.c CONSIDER, mirrored from the char->byte direction: an
            // all-single-byte bracket converts by arithmetic, no scan. The target
            // is necessarily a character boundary inside such a span, so this
            // cannot seed the bogus mid-character anchor guarded against below.
            if let Some(result) = bounds.interpolate_byte(target) {
                Self::remember_single_byte_span(&storage, bounds);
                storage
                    .pos_cache
                    .set(cached.record(content_epoch, TextPositionAnchor::new(result, target)));
                return result;
            }
        }

        let nearest_anchor = bounds.nearest_byte_anchor(target);
        let result = if nearest_anchor.emacs_byte_pos() <= target {
            scan_forward_bytes(&storage.backend, nearest_anchor, target)
        } else {
            scan_backward_bytes(&storage.backend, nearest_anchor, target)
        };

        // Only cache `(char, byte)` pairs whose byte is a character boundary.
        // A byte in the middle of a multibyte character (a continuation byte,
        // `(b & 0xC0) == 0x80`) does not begin `result`, so caching it would
        // seed a bogus anchor: a later forward scan from `(result, mid_byte)`
        // would over-count, since `mid_byte < real_char_start`. GNU's
        // charpos<->bytepos cache (marker.c) only ever holds boundary pairs.
        let target_is_char_boundary = storage
            .backend
            .emacs_byte_at_pos(target)
            .is_none_or(|byte| (byte & 0xC0) != 0x80);

        if target_is_char_boundary {
            // Mirror GNU marker.c:238-241: insert an anchor when the scan
            // actually walked more than POSITION_ANCHOR_STRIDE positions.
            let walked = bounds.min_byte_walk(target);
            if walked.get() > POSITION_ANCHOR_STRIDE {
                Self::remember_scan_anchor(&storage, TextPositionAnchor::new(result, target));
            }

            storage
                .pos_cache
                .set(cached.record(content_epoch, TextPositionAnchor::new(result, target)));
        }
        result
    }

    fn remember_single_byte_span(storage: &BufferTextStorage, bounds: TextPositionBounds) {
        if let Some(span) = SingleBytePositionSpan::from_bounds(storage.content_epoch, bounds) {
            storage.single_byte_span.remember(span);
        }
    }

    #[cfg(test)]
    pub(crate) fn multibyte_byte_to_char_calls_for_test() -> usize {
        MULTIBYTE_BYTE_TO_CHAR_CALLS.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn anchor_cache_len(&self) -> usize {
        self.storage.borrow().anchor_cache.borrow().len()
    }

    /// Test-only: the remembered anchors' Emacs byte positions, in table order.
    #[cfg(test)]
    pub fn scan_anchor_bytes_for_test(&self) -> Vec<usize> {
        self.storage
            .borrow()
            .anchor_cache
            .borrow()
            .iter()
            .map(|anchor| anchor.emacs_byte_pos().get())
            .collect()
    }
}

impl fmt::Display for BufferText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.storage.borrow().backend.fmt(f)
    }
}

impl fmt::Debug for BufferText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BufferText")
            .field("emacs_byte_len", &self.emacs_byte_len().get())
            .field("chars", &self.char_count().get())
            .finish()
    }
}

// ---------------------------------------------------------------------------
// Position conversion helpers
// ---------------------------------------------------------------------------

/// GNU `marker.c:162` — initial bracket-bail distance.
const POSITION_DISTANCE_BASE: usize = 50;
/// GNU `marker.c:162` — bracket-bail distance grows by this per marker checked.
const POSITION_DISTANCE_INCR: usize = 50;
/// Auto-insert an anchor when a scan walks more than this many positions.
/// GNU `marker.c:238-241` uses 5000, but GNU also gains a fresh anchor from
/// every marker the session creates; without that ambient supply, repeated
/// ~3KB scans between two hot regions (kill at line N / yank at EOB) never
/// earned an anchor and re-walked the same span forever. The ring below is
/// capped, so a lower threshold costs at most RING_CAP compares per lookup.
const POSITION_ANCHOR_STRIDE: usize = 512;
/// Bound on remembered scan anchors per epoch (round-robin replacement):
/// keeps the per-conversion consider loop O(1) while covering several hot
/// regions at once.
/// Sorted anchor table capacity (16 bytes each; only buffers whose
/// conversions walked past a stride fill it).
const POSITION_ANCHOR_TABLE_CAP: usize = 4096;

struct ForwardMultibytePositionScan {
    byte_pos: EmacsBytePos,
    char_pos: CharPos0,
    pending: [u8; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH],
    pending_len: usize,
}

impl ForwardMultibytePositionScan {
    fn new(anchor: TextPositionAnchor) -> Self {
        Self {
            byte_pos: anchor.emacs_byte_pos(),
            char_pos: anchor.char_pos(),
            pending: [0; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH],
            pending_len: 0,
        }
    }

    fn finish_pending_char(&mut self, chunk: &[u8], offset: &mut usize) -> bool {
        if self.pending_len == 0 {
            return true;
        }

        let expected = emacs_multibyte_candidate_len(self.pending[0]);
        let take = expected.saturating_sub(self.pending_len).min(chunk.len());
        self.pending[self.pending_len..self.pending_len + take].copy_from_slice(&chunk[..take]);
        self.pending_len += take;
        self.byte_pos = self.byte_pos.add_len(EmacsByteLen::new(take));
        *offset += take;

        if self.pending_len < expected {
            return false;
        }

        let (_, len) = neovm_value::emacs_char::string_char(&self.pending[..expected]);
        debug_assert_eq!(
            len, expected,
            "forward position scan should only complete valid Emacs characters"
        );
        self.pending_len = 0;
        self.char_pos = self.char_pos.add_len(CharLen::new(1));
        true
    }

    fn consume_chunk_until_char(&mut self, chunk: &[u8], target: CharPos0) -> Option<EmacsBytePos> {
        let mut offset = 0;
        if !self.finish_pending_char(chunk, &mut offset) {
            return None;
        }
        if self.char_pos >= target {
            return Some(self.byte_pos);
        }

        while offset < chunk.len() {
            // ASCII fast path: a maximal run of ASCII bytes is one char per byte,
            // so cross it in bulk (bounded by the chars still needed) instead of
            // decoding each char. The `position` scan over `b >= 0x80`
            // auto-vectorizes; GNU's marker charpos<->bytepos scan walks
            // char-by-char, so this beats it on the dominant ASCII code path.
            if chunk[offset] < 0x80 {
                // Scan only as far as we could possibly advance (the chars still
                // needed), NOT to the next non-ASCII byte in the whole chunk --
                // otherwise a short conversion over all-ASCII text scans the
                // entire remaining segment.
                let window = (target.get() - self.char_pos.get()).min(chunk.len() - offset);
                let ascii_run = chunk[offset..offset + window]
                    .iter()
                    .position(|&b| b >= 0x80)
                    .unwrap_or(window);
                offset += ascii_run;
                self.byte_pos = self.byte_pos.add_len(EmacsByteLen::new(ascii_run));
                self.char_pos = self.char_pos.add_len(CharLen::new(ascii_run));
                if self.char_pos >= target {
                    return Some(self.byte_pos);
                }
                continue;
            }
            let expected = emacs_multibyte_candidate_len(chunk[offset]);
            let available = chunk.len() - offset;
            if available < expected {
                self.pending[..available].copy_from_slice(&chunk[offset..]);
                self.pending_len = available;
                self.byte_pos = self.byte_pos.add_len(EmacsByteLen::new(available));
                return None;
            }

            let (_, len) = neovm_value::emacs_char::string_char(&chunk[offset..offset + expected]);
            offset += len;
            self.byte_pos = self.byte_pos.add_len(EmacsByteLen::new(len));
            self.char_pos = self.char_pos.add_len(CharLen::new(1));
            if self.char_pos >= target {
                return Some(self.byte_pos);
            }
        }
        None
    }
}

/// Walk forward from `anchor` to reach `target` chars.
/// Returns the byte position.
fn scan_forward(
    backend: &TextBackend,
    anchor: TextPositionAnchor,
    target: CharPos0,
) -> EmacsBytePos {
    let cp = anchor.char_pos();
    let bp = anchor.emacs_byte_pos();
    if cp >= target {
        return bp;
    }
    if !backend.is_multibyte() {
        return bp.add_len(EmacsByteLen::new(target.saturating_offset_from(cp).get()));
    }

    let range = EmacsByteRange::new(bp, backend.metrics().emacs_byte_end());
    let mut scan = ForwardMultibytePositionScan::new(anchor);
    match backend.for_each_emacs_byte_range_chunk(range, |chunk| {
        scan.consume_chunk_until_char(chunk, target)
            .map_or(Ok(()), Err)
    }) {
        Ok(()) => scan.byte_pos,
        Err(result) => result,
    }
}

#[cfg(test)]
thread_local! {
    static BACKWARD_SCAN_BYTE_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Walk backward from `anchor` to reach `target` chars.
/// Returns the byte position.
fn scan_backward(
    backend: &TextBackend,
    anchor: TextPositionAnchor,
    target: CharPos0,
) -> EmacsBytePos {
    let cp = anchor.char_pos();
    let mut bp = anchor.emacs_byte_pos();
    if cp <= target {
        return bp;
    }
    if !backend.is_multibyte() {
        return bp.saturating_sub_len(EmacsByteLen::new(cp.saturating_offset_from(target).get()));
    }
    // Borrow each physical span and stop at the requested character boundary.
    // This crosses the gap without copying, per-byte backend lookups, or an
    // oversized forward scan to count and then locate the same character.
    const WINDOW: usize = 4096;
    let mut remaining = cp.saturating_offset_from(target).get();
    while remaining > 0 {
        if let Some((start, chunk)) = backend.contiguous_window_before(bp) {
            for (offset, &byte) in chunk.iter().enumerate().rev() {
                #[cfg(test)]
                BACKWARD_SCAN_BYTE_VISITS.with(|visits| visits.set(visits.get() + 1));
                if (byte & 0xC0) != 0x80 {
                    remaining -= 1;
                    if remaining == 0 {
                        return EmacsBytePos::new(start.get() + offset);
                    }
                }
            }
            bp = start;
            continue;
        }
        // Retain the chunked fallback for storage without a borrowed span.
        // Normal tree-backed conversions use the backend index before here.
        let span = remaining
            .saturating_mul(neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH)
            .min(WINDOW);
        let win_start = EmacsBytePos::new(bp.get().saturating_sub(span));
        let range = EmacsByteRange::new(win_start, bp);
        let mut count = 0usize;
        let _ = backend.for_each_emacs_byte_range_chunk(range, |chunk| {
            #[cfg(test)]
            BACKWARD_SCAN_BYTE_VISITS.with(|visits| visits.set(visits.get() + chunk.len()));
            count += chunk.iter().filter(|&&b| (b & 0xC0) != 0x80).count();
            Ok::<(), ()>(())
        });
        if count >= remaining {
            // The answer is the (count - remaining)-th character start of
            // this window, counting from its beginning.
            let wanted = count - remaining;
            let mut seen = 0usize;
            let mut pos = win_start.get();
            let found = backend.for_each_emacs_byte_range_chunk(range, |chunk| {
                for &b in chunk {
                    #[cfg(test)]
                    BACKWARD_SCAN_BYTE_VISITS.with(|visits| visits.set(visits.get() + 1));
                    if (b & 0xC0) != 0x80 {
                        if seen == wanted {
                            return Err(pos);
                        }
                        seen += 1;
                    }
                    pos += 1;
                }
                Ok(())
            });
            return match found {
                Err(pos) => EmacsBytePos::new(pos),
                Ok(()) => win_start,
            };
        }
        remaining -= count;
        bp = win_start;
        if bp == EmacsBytePos::ZERO {
            break;
        }
    }
    bp
}
fn scan_forward_bytes(
    backend: &TextBackend,
    anchor: TextPositionAnchor,
    target: EmacsBytePos,
) -> CharPos0 {
    let bp = anchor.emacs_byte_pos();
    let cp = anchor.char_pos();
    if bp >= target {
        return cp;
    }
    if !backend.is_multibyte() {
        return cp.add_len(CharLen::new(target.saturating_offset_from(bp).get()));
    }

    // The characters crossed are the character starts in [anchor, target):
    // a character holding `target` starts before it and is counted, exactly
    // as the per-character walk this replaces stepped past it.  Counting
    // lead bytes is chunk-wise and vectorizes; decoding each character did
    // not (the backward twin below already counts).
    let end = target.min(backend.metrics().emacs_byte_end());
    #[cfg(test)]
    note_byte_to_char_scanned_bytes(end.saturating_offset_from(bp).get());
    let mut starts = 0usize;
    let _ = backend.for_each_emacs_byte_range_chunk(EmacsByteRange::new(bp, end), |chunk| {
        starts += chunk.iter().filter(|&&b| (b & 0xC0) != 0x80).count();
        Ok::<(), ()>(())
    });
    cp.add_len(CharLen::new(starts))
}

/// Walk backward from `anchor` to reach `target` bytepos.
/// Returns the char position.
fn scan_backward_bytes(
    backend: &TextBackend,
    anchor: TextPositionAnchor,
    target: EmacsBytePos,
) -> CharPos0 {
    let bp = anchor.emacs_byte_pos();
    let cp = anchor.char_pos();
    if bp <= target {
        return cp;
    }
    if !backend.is_multibyte() {
        return cp.saturating_sub_len(CharLen::new(bp.saturating_offset_from(target).get()));
    }
    // The per-byte walk this replaces stepped to the previous character
    // start until it reached `target`, once per character; the profile of a
    // large-file scenario showed it at ~36% of the run (a rope lookup per
    // byte). The count of character-start bytes in `[target, anchor)` is
    // the same number of steps, plus one when `target` sits inside a
    // character (the walk then stops at that character's start).
    #[cfg(test)]
    note_byte_to_char_scanned_bytes(bp.saturating_offset_from(target).get());
    let mut starts = 0usize;
    let _ = backend.for_each_emacs_byte_range_chunk(EmacsByteRange::new(target, bp), |chunk| {
        starts += chunk.iter().filter(|&&b| (b & 0xC0) != 0x80).count();
        Ok::<(), ()>(())
    });
    let inside_char = backend
        .emacs_byte_at_pos(target)
        .is_some_and(|b| (b & 0xC0) == 0x80);
    cp.saturating_sub_len(CharLen::new(starts + usize::from(inside_char)))
}

#[cfg(test)]
static MULTIBYTE_BYTE_TO_CHAR_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
#[path = "buffer_text/tests/buffer_text_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/buffer_text_chain_test.rs"]
mod chain_test;

#[doc(hidden)]
impl SyntaxSafePositions {
    #[inline]
    pub fn key(&self) -> Option<SyntaxSafeKey> {
        self.key
    }
    #[inline]
    pub fn set_key(&mut self, value: Option<SyntaxSafeKey>) {
        self.key = value;
    }
    #[inline]
    pub fn points(&self) -> &Vec<usize> {
        &self.points
    }
    #[inline]
    pub fn points_mut(&mut self) -> &mut Vec<usize> {
        &mut self.points
    }
}

#[doc(hidden)]
impl SyntaxSafeKey {
    #[inline]
    pub const fn new(
        content_epoch: u64,
        syntax_prop_tick: u64,
        begv: usize,
        table_bits: usize,
        char_table_tick: u64,
        honor_props: bool,
        escape_quotes_ender: bool,
    ) -> Self {
        Self {
            content_epoch,
            syntax_prop_tick,
            begv,
            table_bits,
            char_table_tick,
            honor_props,
            escape_quotes_ender,
        }
    }
}
