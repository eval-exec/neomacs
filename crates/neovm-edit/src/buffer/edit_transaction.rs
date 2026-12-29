//! GNU-shaped buffer edit transaction policy.
//!
//! This module owns the semantic side-effect policy and current-buffer
//! transaction executors used by the structural edit pipeline.  Public edit
//! entry points still live in `insdel.rs`, while this module keeps the
//! GNU-shaped insert/delete/replace ordering in one place.

use super::{Buffer, BufferManager};
use crate::buffer::text::TextExtentDelta;
use crate::buffer::undo;
use crate::buffer::{
    BufferId, BufferText, CharLen, CharPos0, EmacsByteLen, EmacsBytePos, EmacsByteRange,
    TextEditRange, TextExtent, TextInsertion, TextPositionAnchor, TextPropertyTable,
    TextReplacement, TextTransposition,
};
use neovm_value::heap_types::LispString;
use neovm_value::value::Value;

/// Native buffer-edit failure; this immutable data contains no Lisp handles or mutation
/// authority and may cross threads. Every mutating lease remains !Send/!Sync.
/// Lisp callers map these causes to their existing GNU-visible conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub(crate) enum BufferEditError {
    #[error("buffer is unavailable")]
    BufferUnavailable,
}
static_assertions::assert_impl_all!(BufferEditError: Send, Sync);
const _: () = assert!(
    std::mem::size_of::<Result<(), BufferEditError>>() == std::mem::size_of::<Option<()>>()
);

/// The text state a range was measured in: its buffer and that buffer's
/// character-modification tick. A range measured at a tick stays coherent
/// for as long as the tick is unchanged. Plain data; it grants nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct TextMeasurement {
    buffer: BufferId,
    chars_tick: i64,
}

impl TextMeasurement {
    /// The current text state of BUFFER, or None for a dead buffer.
    #[inline]
    #[doc(hidden)]
    pub fn of(buffers: &BufferManager, buffer: BufferId) -> Option<Self> {
        buffers.get(buffer).map(|live| Self {
            buffer,
            chars_tick: live.chars_modified_tick(),
        })
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    #[inline]
    pub(crate) fn buffer(self) -> BufferId {
        self.buffer
    }
}

/// A measured physical buffer range leased to one mutator until mutation.
///
/// Construction validates character bounds against the live buffer text and
/// derives its character/Emacs-byte coordinate pair together. The exclusive
/// BufferManager borrow excludes edits and Lisp callbacks through this manager,
/// including its managed indirect buffers. Cloned managers own distinct mutable
/// text storage. Buffer-module code must keep shared_clone aliases attached to
/// their owning manager and must not mutate a detached alias while a lease lives.
/// This lease introduces no process-global or thread-local state.
#[must_use = "consume the prepared lease to mutate, or drop it to cancel"]
#[doc(hidden)]
pub struct PreparedBufferEdit<'a> {
    buffers: &'a mut BufferManager,
    buffer: BufferId,
    range: TextEditRange,
    _mutator: std::marker::PhantomData<*const ()>,
}

static_assertions::assert_not_impl_any!(PreparedBufferEdit<'static>: Send, Sync);

impl std::fmt::Debug for PreparedBufferEdit<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedBufferEdit")
            .field("buffer", &self.buffer)
            .field("range", &self.range)
            .finish_non_exhaustive()
    }
}

impl<'a> PreparedBufferEdit<'a> {
    /// No narrowing policy is imposed here: GNU's edit commands determine
    /// their accessible range after hooks, while this boundary proves that
    /// the final physical range is still live and coordinate-coherent.
    #[inline]
    pub(in crate::buffer) fn new(
        buffers: &'a mut BufferManager,
        buffer: BufferId,
        chars: crate::buffer::CharRange,
    ) -> Option<Self> {
        let range = {
            let live = buffers.get(buffer)?;
            if chars.start() > chars.end() || chars.end() > live.total_char_end_pos() {
                return None;
            }
            live.edit_range_for_char_range(chars)
        };
        Some(Self {
            buffers,
            buffer,
            range,
            _mutator: std::marker::PhantomData,
        })
    }

    /// Lease a range measured while the buffer's text had `measured_at`.
    /// Unchanged text keeps a measured character/byte pair coherent, so it is
    /// reused without a text walk; changed text is measured again from the
    /// range's characters, with the same validation as [`Self::new`].
    #[inline]
    pub(in crate::buffer) fn measured(
        buffers: &'a mut BufferManager,
        buffer: BufferId,
        range: TextEditRange,
        measured_at: TextMeasurement,
    ) -> Option<Self> {
        let live = buffers.get(buffer)?;
        if measured_at.buffer != buffer || measured_at.chars_tick != live.chars_modified_tick() {
            return Self::new(buffers, buffer, range.char_range());
        }
        if range.char_end() > live.total_char_end_pos() {
            return None;
        }
        Some(Self {
            buffers,
            buffer,
            range,
            _mutator: std::marker::PhantomData,
        })
    }

    /// Read-only measured geometry for notifications; this value alone
    /// cannot authorize mutation outside the buffer implementation.
    #[inline]
    #[doc(hidden)]
    pub fn range(&self) -> TextEditRange {
        self.range
    }

    #[cfg(test)]
    pub(crate) fn buffer_id(&self) -> BufferId {
        self.buffer
    }

    /// Delete the leased range. An empty range is a successful no-op.
    ///
    /// # Errors
    /// Returns BufferUnavailable if the manager cannot find the leased buffer.
    #[inline]
    pub(crate) fn delete(self) -> Result<(), BufferEditError> {
        self.buffers
            .delete_buffer_measured_region_raw(self.buffer, self.range)
            .ok_or(BufferEditError::BufferUnavailable)
    }

    #[inline]
    pub(crate) fn delete_and_extract(self) -> Option<LispString> {
        self.buffers
            .delete_and_extract_buffer_measured_region(self.buffer, self.range)
    }

    #[inline]
    #[doc(hidden)]
    pub fn replace(
        self,
        text: &LispString,
        properties: ReplacementProperties,
    ) -> Option<TextExtent> {
        self.buffers.replace_buffer_measured_region_lisp_string_raw(
            self.buffer,
            self.range,
            text,
            properties,
        )
    }

    /// Replace the leased range with its own existing bytes (zero-copy identity
    /// conversion): preserves undo recording, marker collapse, overlay
    /// adjustment, modiff ticks, and text-property clearing without rewriting
    /// the gap buffer.
    #[inline]
    #[doc(hidden)]
    pub fn replace_identity(self) -> Option<TextExtent> {
        self.buffers
            .replace_buffer_measured_region_identity_raw(self.buffer, self.range)
    }
}

#[inline]
#[doc(hidden)]
pub fn lisp_string_from_buffer_bytes(bytes: Vec<u8>, multibyte: bool) -> LispString {
    if multibyte {
        LispString::from_emacs_bytes(bytes)
    } else {
        LispString::from_unibyte(bytes)
    }
}

#[inline]
pub(in crate::buffer) fn char_pos_for_emacs_byte(
    text: &BufferText,
    byte_pos: EmacsBytePos,
) -> CharPos0 {
    text.emacs_byte_pos_to_char_pos(byte_pos)
}

#[inline]
pub(in crate::buffer) fn encode_char_code_for_buffer_bytes(code: u32, multibyte: bool) -> Vec<u8> {
    if multibyte {
        let mut buf = [0u8; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH];
        let len = neovm_value::emacs_char::char_string(code, &mut buf);
        buf[..len].to_vec()
    } else {
        assert!(
            code <= 0xFF,
            "unibyte insertion produced non-byte character code {code:#X}"
        );
        vec![code as u8]
    }
}

pub(in crate::buffer) fn convert_lisp_string_for_buffer_mode(
    text: &LispString,
    target_multibyte: bool,
) -> LispString {
    if text.is_multibyte() == target_multibyte {
        return text.clone();
    }

    let mut codes = neovm_value::strings_core::lisp_string_char_codes(text);
    if target_multibyte {
        for code in &mut codes {
            if *code > 0x7F {
                *code = neovm_value::emacs_char::unibyte_to_char(*code as u8);
            }
        }
    } else {
        for code in &mut codes {
            *code &= 0xFF;
        }
    }

    let mut bytes = Vec::new();
    for code in codes {
        bytes.extend_from_slice(&encode_char_code_for_buffer_bytes(code, target_multibyte));
    }
    let converted = lisp_string_from_buffer_bytes(bytes, target_multibyte);
    if text.has_intervals() {
        let intervals = text.intervals().to_owned_table();
        if !intervals.is_empty() {
            return converted.with_text_properties(intervals);
        }
    }
    converted
}

/// One source character whose case mapping grows in character count.
/// Positions are relative to the original region, never byte offsets. The
/// validating constructor excludes unchanged extents. This value contains no
/// Lisp state and may be shared between mutators; edits retain buffer ownership.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct CasifyExpansion {
    source: CharPos0,
    replacement_len: CharLen,
}

/// Whether each source character preserves both coordinate extents. Aggregate
/// equality alone cannot prove that interior marker byte anchors remain valid.
/// A call-local value projection, with no shared mutable or Lisp state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum CasifyStorageShape {
    PerCharacterExtentPreserved,
    Changed,
}

static_assertions::assert_impl_all!(CasifyExpansion: Send, Sync);
static_assertions::assert_impl_all!(CasifyStorageShape: Send, Sync);

impl CasifyExpansion {
    #[doc(hidden)]
    pub fn new(source: CharPos0, replacement_len: CharLen) -> Option<Self> {
        (replacement_len.get() > 1).then_some(Self {
            source,
            replacement_len,
        })
    }

    #[doc(hidden)]
    pub fn source_pos(self) -> CharPos0 {
        self.source
    }

    #[doc(hidden)]
    pub fn growth(self) -> CharLen {
        // Construction proves that the replacement contains at least two
        // characters for the single source character.
        CharLen::new(self.replacement_len.get() - 1)
    }
}

impl Buffer {
    fn edit_state(&self) -> BufferEditState {
        BufferEditState::new(
            self.point_anchor(),
            self.point_min_anchor(),
            self.point_max_anchor(),
        )
    }

    fn set_edit_state(&mut self, state: BufferEditState) {
        self.set_accessible_region_anchors_unchecked(state.begv(), state.zv());
        self.set_point_anchor_unchecked(state.point());
    }

    pub(in crate::buffer) fn buffer_region_lisp_string(&self, range: EmacsByteRange) -> LispString {
        let mut bytes = Vec::new();
        self.text.copy_emacs_byte_range_to(range, &mut bytes);
        let string = lisp_string_from_buffer_bytes(bytes, self.get_multibyte());
        let props = self.text.text_props_slice_emacs_byte_range(range);
        if props.is_empty() {
            string
        } else {
            string.with_text_properties(props)
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(in crate::buffer) fn delete_text_plan_for_range(
        &self,
        range: TextEditRange,
    ) -> DeleteTextPlan {
        self.delete_text_plan_for_range_extracting(range, DeletionString::IfRecorded)
    }

    /// GNU `del_range_2` (src/insdel.c:2023): the deleted text becomes a
    /// string only `if (ret_string || ! EQ (BVAR (current_buffer, undo_list),
    /// Qt))` -- a caller that wants it back, or an undo list that will record
    /// it.  A buffer with undo disabled (`with-temp-buffer`, kill-ring
    /// staging) otherwise paid a full text-property slice per delete for a
    /// string nothing read.
    pub(in crate::buffer) fn delete_text_plan_for_range_extracting(
        &self,
        range: TextEditRange,
        want: DeletionString,
    ) -> DeleteTextPlan {
        let build = matches!(want, DeletionString::Wanted)
            || !undo::undo_list_is_disabled(&self.get_undo_list());
        DeleteTextPlan::new(
            range,
            build.then(|| self.buffer_region_lisp_string(range.byte_range())),
        )
    }

    /// Execute a fully measured insertion plan.  The replacement path uses
    /// [`InsertMarkerAdjustment::StrictAfter`] so markers collapsed to the
    /// replacement start are not pushed past the inserted text, matching GNU
    /// `adjust_markers_for_replace` (insdel.c:341).
    pub(in crate::buffer) fn execute_insert_text_plan(
        &mut self,
        payload: &[u8],
        plan: InsertTextPlan,
    ) -> TextInsertion {
        let edit = plan.edit();
        if edit.is_empty() {
            return edit.insertion();
        }
        // GNU `record_insert` always calls `record_point`, and that path
        // records the first-change sentinel when the buffer was unmodified.
        self.undo_prepare_change(edit.char_pos());
        let mut ul = self.get_undo_list();
        if !undo::undo_list_is_disabled(&ul) {
            undo::undo_list_record_insert(&mut ul, edit.char_pos(), edit.char_len());
            self.set_undo_list(ul);
        }
        self.apply_insert_text_plan(payload, plan)
    }

    /// Mutate storage for a fully measured insertion plan *without* recording
    /// undo.
    ///
    /// Split out from [`Self::execute_insert_text_plan`] so that recording and
    /// mutation are separate layers: an insertion records
    /// `record_insert`, whereas a replacement whose old range is empty is
    /// still storage-wise an insertion but records GNU `replace_range`'s
    /// delete-and-insert pair. The caller owns the recording; this owns the
    /// text.
    fn apply_insert_text_plan(&mut self, payload: &[u8], plan: InsertTextPlan) -> TextInsertion {
        let edit = plan.edit();
        if edit.is_empty() {
            return edit.insertion();
        }
        if self.is_raw_unibyte_probe_active() && !self.get_multibyte() && self.text.is_multibyte() {
            self.text
                .insert_measured_raw_unibyte_bytes(edit.byte_pos(), payload, edit.extent());
        } else {
            self.text
                .insert_measured_emacs_bytes(edit.byte_pos(), payload, edit.extent());
        }
        self.apply_byte_insert_side_effects(edit, InsertSideEffectPolicy::current_buffer());
        if edit.before_markers() {
            self.text
                .advance_markers_at_position(edit.byte_pos(), edit.extent());
        }
        if let Some(text_properties) = plan.text_properties() {
            self.text
                .text_props_append_shifted_at_emacs_byte_pos(text_properties, edit.byte_pos());
        }
        edit.insertion()
    }

    /// Execute a fully measured deletion plan.
    ///
    /// GNU `del_range_2` records deletion undo before marker adjustment and
    /// storage mutation. The plan owns the measured range and optional deleted
    /// text; undo-only marker metadata is read from the live chain at commit.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(in crate::buffer) fn execute_delete_text_plan(
        &mut self,
        mut plan: DeleteTextPlan,
    ) -> TextEditRange {
        self.commit_delete_text_plan(&mut plan, DeletionString::IfRecorded)
    }

    /// Execute a delete plan and hand back its deleted text (present when
    /// the plan was built with [`DeletionString::Wanted`] or undo recorded
    /// it) -- GNU `del_range_2`'s `deletion`, which is both recorded and
    /// returned from one `make_buffer_string_both`.
    pub(in crate::buffer) fn execute_delete_text_plan_extracting(
        &mut self,
        mut plan: DeleteTextPlan,
    ) -> (TextEditRange, Option<LispString>) {
        let range = self.commit_delete_text_plan(&mut plan, DeletionString::Wanted);
        (range, plan.take_deleted_text())
    }

    fn commit_delete_text_plan(
        &mut self,
        plan: &mut DeleteTextPlan,
        deletion_string: DeletionString,
    ) -> TextEditRange {
        let edit = plan.edit();
        if edit.is_empty() {
            return edit.range();
        }

        // GNU `record_delete` (undo.c) runs `record_point` FIRST, then the
        // marker adjustments, then conses the deletion, so the point entry
        // precedes the `(MARKER . ADJ)` entries (GNU bug 16818 ordering).
        self.undo_prepare_change(plan.range().char_start());
        let mut ul = self.get_undo_list();
        if !undo::undo_list_is_disabled(&ul) {
            // GNU record_delete (undo.c:163-186) gates the marker walk on the
            // live undo list, after record_point and before recording deletion.
            // Markers may move, attach or detach after preparation. Required
            // relocation remains in apply_byte_delete_side_effects below.
            for (marker, adjustment) in self.text.marker_adjustments_for_delete(plan.range()) {
                undo::undo_list_record_marker_adjustment(&mut ul, marker, adjustment);
            }
            // If undo became enabled after preparation, capture the text now.
            let deleted = match deletion_string {
                DeletionString::IfRecorded => plan.take_deleted_text(),
                DeletionString::Wanted => plan.deleted_text().cloned(),
            }
            .unwrap_or_else(|| self.buffer_region_lisp_string(plan.range().byte_range()));
            undo::undo_list_record_delete(
                &mut ul,
                plan.range().char_start(),
                deleted,
                self.point_char_pos(),
            );
            self.set_undo_list(ul);
        }

        self.text.delete_measured_range(plan.range());
        self.apply_byte_delete_side_effects(edit, DeleteSideEffectPolicy::current_buffer());
        plan.range()
    }

    /// Execute a fully measured replacement plan.
    ///
    /// This is the single entry point for GNU `replace_range` (insdel.c:1463).
    /// Recording happens once, unconditionally, before any dispatch on the
    /// plan's shape, because GNU records once unconditionally: `deletion` is
    /// `make_buffer_string_both (from, ..., to, ...)`, a *string* that is
    /// merely empty when `from == to`, so `!NILP (deletion)` always holds and
    /// `record_insert` / `record_delete` always both run (insdel.c:1614-1618).
    /// Only the storage mutation varies with the shape.
    ///
    /// Keeping the recording ahead of the dispatch is deliberate: it is what
    /// makes an insert-only replacement — the class of bug behind
    /// DIVERGENCES.md 47, where a pure-insertion change run recorded no
    /// deletion and two adjacent runs then coalesced into one undo record —
    /// unrepresentable here rather than merely fixed.
    pub(in crate::buffer) fn execute_replace_text_plan(
        &mut self,
        plan: ReplaceTextPlan,
    ) -> TextReplacement {
        let old_range = plan.old_range();

        if old_range.is_empty() && plan.new_extent().chars().is_empty() {
            // GNU: `if (nbytes_del <= 0 && inschars == 0) return;`
            // (insdel.c:1521) — returns before recording anything.
            return TextReplacement::new(old_range, plan.new_extent());
        }

        self.record_replace_range_undo(&plan);

        if old_range.is_empty() {
            // GNU `adjust_markers_for_replace` delegates `old_chars == 0`
            // straight to `adjust_markers_for_insert` (insdel.c:351), so the
            // storage mutation, markers, overlays and point all behave exactly
            // as for `insert`.  Only the recording above differs, and it has
            // already happened.
            let insertion_plan = plan.as_insert_plan(
                old_range.start_anchor(),
                InsertMarkerPlacement::AfterMarkers,
                InsertMarkerAdjustment::ByInsertionType,
            );
            let insertion = self.apply_insert_text_plan(plan.bytes(), insertion_plan);
            debug_assert_eq!(old_range.byte_start(), insertion.byte_pos());
            debug_assert_eq!(old_range.char_start(), insertion.char_pos());
            return TextReplacement::new(old_range, insertion.extent());
        }

        let replacement = plan.replacement();
        if self.is_raw_unibyte_probe_active() && !self.get_multibyte() && self.text.is_multibyte() {
            self.text.delete_measured_range(replacement.old_range());
            self.text.insert_measured_raw_unibyte_bytes(
                replacement.byte_start(),
                plan.bytes(),
                replacement.new_extent(),
            );
        } else {
            self.text.replace_measured_range(replacement, plan.bytes());
        }
        self.apply_replace_side_effects(
            MeasuredReplaceEdit::new(replacement),
            ReplaceSideEffectPolicy::current_buffer(),
        );
        if let Some(text_properties) = plan.text_properties() {
            self.text.text_props_append_shifted_at_emacs_byte_pos(
                text_properties,
                replacement.byte_start(),
            );
        } else if plan.properties == ReplacementProperties::FromText
            && !plan.new_extent().chars().is_empty()
        {
            self.text.text_props_set_properties_in_emacs_byte_range(
                EmacsByteRange::from_start_len(
                    replacement.byte_start(),
                    plan.new_extent().emacs_bytes(),
                ),
                Vec::new(),
            );
        }
        replacement
    }

    /// In-place identity replacement: the replacement bytes are identical to
    /// the buffer's existing bytes in `old_range` and carry no text properties.
    /// Runs the exact same undo recording, marker/overlay/tick side effects,
    /// and text-property clearing as [`Self::execute_replace_text_plan`] while
    /// avoiding copying or rewriting the gap buffer.
    pub(in crate::buffer) fn execute_identity_replace_text_range(
        &mut self,
        old_range: TextEditRange,
    ) -> TextReplacement {
        let extent = old_range.extent();
        let replacement = TextReplacement::new(old_range, extent);
        if old_range.is_empty() {
            return replacement;
        }
        self.record_replace_range_undo_span(old_range, old_range.char_len());
        self.text.note_virtual_gap_identity_replace(replacement);
        self.apply_replace_side_effects(
            MeasuredReplaceEdit::new(replacement),
            ReplaceSideEffectPolicy::current_buffer(),
        );
        if self.text.text_props_tree_present() {
            self.text
                .text_props_set_properties_in_emacs_byte_range(old_range.byte_range(), Vec::new());
        }
        replacement
    }

    /// Record GNU `replace_range`'s undo pair for `plan`, whatever its shape.
    ///
    /// GNU records the insertion first and the deletion second
    /// (insdel.c:1610-1618): "Record the insertion first, so that when we
    /// undo, the deletion will be undone first.  Thus, undo will insert
    /// before deleting, and thus will keep the markers before and after this
    /// text separate."  Because entries cons onto the front, the deletion
    /// ends up newest.
    ///
    /// Nothing here inspects a length.  A pure-insertion run records a
    /// zero-length deletion `("" . POS)` and a pure-deletion run records a
    /// zero-length insertion `(POS . POS)`, exactly as GNU does, because
    /// `record_delete` and `record_insert` (undo.c) return early only for a
    /// disabled undo list.  Those zero-length entries are load-bearing:
    /// `record_insert` coalesces into the newest record only when that record
    /// is a `(FIXNUM . FIXNUM)` cons whose CDR equals the new start
    /// (undo.c:100-112), so a record of the other shape between two adjacent
    /// runs is what keeps them from merging into one span.
    fn record_replace_range_undo(&mut self, plan: &ReplaceTextPlan) {
        self.record_replace_range_undo_span(plan.old_range(), plan.new_char_len());
    }

    fn record_replace_range_undo_span(&mut self, old_range: TextEditRange, new_char_len: CharLen) {
        if undo::undo_list_is_disabled(&self.get_undo_list()) {
            return;
        }
        // GNU reads `deletion` and tests point before it touches the gap, so
        // both see the pre-edit buffer.
        let old_point = self.point_anchor();
        let deleted_text = self.buffer_region_lisp_string(old_range.byte_range());

        // GNU `replace_range` (insdel.c:1638-1639) records the insertion
        // first, so the `record_point` prologue runs for the *insertion's*
        // beg -- `from + SCHARS (deletion)`, i.e. the old range's end.
        // The deletion runs its own prologue below: being off a boundary
        // suppresses a second point entry, but not a first-change sentinel
        // while the buffer is still clean (MODIFF increments after recording).
        self.undo_prepare_change(old_range.char_end());
        let mut ul = self.get_undo_list();
        if undo::undo_list_is_disabled(&ul) {
            return;
        }
        undo::undo_list_record_insert(&mut ul, old_range.char_end(), new_char_len);
        self.set_undo_list(ul);
        self.undo_prepare_change(old_range.char_start());
        let mut ul = self.get_undo_list();
        undo::undo_list_record_delete(
            &mut ul,
            old_range.char_start(),
            deleted_text,
            old_point.char_pos(),
        );
        self.set_undo_list(ul);
    }

    /// Execute a case-region replacement using GNU `casify_region`'s undo
    /// shape (casefiddle.c:529): `record_delete (start, ORIGINAL_TEXT, false)`
    /// followed by `record_insert (start, NEW_LEN)`.
    ///
    /// Unlike [`Self::execute_replace_text_plan`] this records the deletion of
    /// the original text *before* the insertion (so the final undo list is
    /// `((START . START+NEWLEN) (ORIGINAL . START) POINT ...)`), records the
    /// insert at `start` rather than at the old end, and records undo even when
    /// the replacement is identical to the original (GNU always runs
    /// `record_delete`/`record_insert` because the case op `modify_text`s the
    /// range first).  Marker adjustments are *not* recorded — GNU passes
    /// `record_markers = false` because the case operation preserves marker
    /// positions for a same-length change.
    pub(in crate::buffer) fn execute_casify_replace_text_plan(
        &mut self,
        plan: ReplaceTextPlan,
        expansions: &[CasifyExpansion],
        storage_shape: CasifyStorageShape,
        properties: &crate::buffer::text_props::CasingPropertyMode<'_>,
    ) -> Result<TextReplacement, neovm_value::error::Flow> {
        let old_range = plan.old_range();
        debug_assert!(
            !old_range.is_empty(),
            "casify replace requires a non-empty range"
        );

        let prepared =
            self.text
                .prepare_casify_properties(old_range.char_start(), expansions, properties)?;
        let old_point = self.point_anchor();
        let deleted_text = self.buffer_region_lisp_string(old_range.byte_range());

        self.undo_prepare_change(old_range.char_start());
        let mut ul = self.get_undo_list();
        if !undo::undo_list_is_disabled(&ul) {
            // GNU `casify_region` records `record_delete` first, then
            // `record_insert`, so `primitive-undo` reinserts the original text
            // after deleting the recased text.
            undo::undo_list_record_delete(
                &mut ul,
                old_range.char_start(),
                deleted_text,
                old_point.char_pos(),
            );
            undo::undo_list_record_insert(&mut ul, old_range.char_start(), plan.new_char_len());
            self.set_undo_list(ul);
        }

        let replacement = plan.replacement();
        if matches!(
            storage_shape,
            CasifyStorageShape::PerCharacterExtentPreserved
        ) {
            self.text
                .replace_same_len_measured_range(replacement, plan.bytes());
            self.apply_same_len_edit_side_effects(
                MeasuredSameLenEdit::covering(old_range),
                SameLenModifiedStatePolicy::RecordChange,
            );
            return Ok(replacement);
        }
        let snapshot = self.casify_state_snapshot();
        self.text.replace_measured_range(replacement, plan.bytes());
        self.text.resync_marker_byte_positions();
        self.text.install_casify_properties(prepared);
        self.finish_casify_edit(
            replacement,
            expansions,
            snapshot,
            BufferStateFieldUpdatePolicy::Update,
        );

        Ok(replacement)
    }

    fn casify_state_snapshot(&self) -> CasifyBufferSnapshot {
        let overlays = self
            .overlays
            .overlays_in_gnu_lists_order()
            .into_iter()
            .filter_map(|overlay| {
                let start = self.overlays.overlay_start_emacs_byte_pos(overlay)?;
                let end = self.overlays.overlay_end_emacs_byte_pos(overlay)?;
                Some((
                    overlay,
                    self.text.emacs_byte_pos_to_char_pos(start),
                    self.text.emacs_byte_pos_to_char_pos(end),
                ))
            })
            .collect();
        CasifyBufferSnapshot {
            state: self.edit_state(),
            overlays,
            mutator: std::marker::PhantomData,
        }
    }

    fn finish_casify_edit(
        &mut self,
        replacement: TextReplacement,
        expansions: &[CasifyExpansion],
        snapshot: CasifyBufferSnapshot,
        state_fields: BufferStateFieldUpdatePolicy,
    ) {
        // GNU insdel.c:1786-1803 keeps overlay and marker character positions.
        for (overlay, start, end) in snapshot.overlays {
            self.overlays.move_overlay_to_emacs_byte_range(
                overlay,
                EmacsByteRange::new(
                    self.text.char_pos_to_emacs_byte_pos(start),
                    self.text.char_pos_to_emacs_byte_pos(end),
                ),
            );
        }
        if state_fields.update_state_fields() {
            let shifted = |position: CharPos0| {
                let mut result = position;
                for expansion in expansions {
                    let source = replacement
                        .old_range()
                        .char_start()
                        .add_len(CharLen::new(expansion.source.get()));
                    if position > source {
                        result = result.add_len(expansion.growth());
                    }
                }
                result
            };
            let anchor = |position| {
                TextPositionAnchor::new(position, self.text.char_pos_to_emacs_byte_pos(position))
            };
            let state = snapshot.state;
            // GNU replace_range_2 always grows ZV by the replacement's
            // character delta (insdel.c:1738-1745,1764-1776). A before hook
            // can narrow ZV before a later expansion in the physical range.
            // Re-derive its byte position so the paired anchor stays coherent.
            let growth = expansions.iter().fold(CharLen::ZERO, |growth, expansion| {
                growth.add_len(expansion.growth())
            });
            self.set_edit_state(BufferEditState::new(
                anchor(shifted(state.point().char_pos())),
                anchor(state.begv().char_pos()),
                anchor(state.zv().char_pos().add_len(growth)),
            ));
        }
        let old_range = replacement.old_range();
        self.record_char_modification(old_range.char_len());
        // GNU modify_text (insdel.c:2084-2093) records the unchanged suffix
        // before casing expands it. Preserve that suffix length after the
        // replacement, so redisplay includes every added character.
        let old_z = self.text.char_count().get() as i64
            - replacement.new_extent().chars().get() as i64
            + old_range.char_len().get() as i64;
        self.text.note_changed_char_region(
            old_range.char_start().get() as i64,
            old_range.char_end().get() as i64,
            old_z,
        );
    }

    fn apply_byte_insert_side_effects(
        &mut self,
        edit: MeasuredInsertEdit,
        policy: InsertSideEffectPolicy,
    ) {
        if edit.is_empty() {
            return;
        }
        let insertion = edit.insertion();
        let char_len = edit.char_len();

        self.set_edit_state(edit.state_after(self.edit_state(), policy));
        if policy.shared_side_data.adjust_in_this_buffer() {
            if edit.marker_adjustment() == InsertMarkerAdjustment::StrictAfter {
                self.text
                    .adjust_markers_for_insert_extent_strict_after(edit.byte_pos(), edit.extent());
            } else {
                self.text
                    .adjust_markers_for_insert_extent(edit.byte_pos(), edit.extent());
            }
        }
        debug_assert_eq!(
            char_pos_for_emacs_byte(&self.text, edit.byte_pos()),
            edit.char_pos(),
            "insert-side-effect char position drifted from the source edit site"
        );
        if policy.shared_side_data.adjust_in_this_buffer() {
            self.text
                .adjust_text_props_for_insert_at(insertion.char_pos(), insertion.extent().chars());
        }
        self.overlays
            .adjust_for_inserted_text(insertion, edit.marker_placement().before_markers());
        let insert_char_pos = insertion.char_pos().get() as i64;
        self.record_char_modification(char_len);
        // Phase 3 unchanged-region accumulator: an insert is a zero-width change
        // at `pos` (everything from `pos` shifts right). `old_z` is the char
        // count before this insert.
        let new_z = self.text.char_count().get() as i64;
        let inserted = char_len.get() as i64;
        self.text
            .note_changed_char_region(insert_char_pos, insert_char_pos, new_z - inserted);
    }

    fn apply_byte_delete_side_effects(
        &mut self,
        edit: MeasuredDeleteEdit,
        policy: DeleteSideEffectPolicy,
    ) {
        let range = edit.range();
        if edit.is_empty() {
            return;
        }
        let char_len = edit.char_len();

        self.set_edit_state(edit.state_after(self.edit_state(), policy));

        if policy.shared_side_data.adjust_in_this_buffer() {
            self.text.adjust_markers_for_delete_range(range);
        }

        if policy.shared_side_data.adjust_in_this_buffer() {
            self.text
                .adjust_text_props_for_delete_range(range.char_range());
        }
        // GNU `set_buffer_intervals (buffer, NULL)` when the whole text is
        // deleted (`src/intervals.c:1324-1328` / `:1346`): the tree is
        // discarded, so a later property store starts a fresh one.
        if self.text.char_count().get() == 0 {
            self.text.clear_text_prop_tree_presence();
        }
        self.overlays.adjust_for_deleted_text(range);
        let delete_char_start = range.char_range().start().get() as i64;
        self.record_char_modification(char_len);
        // Phase 3 unchanged-region accumulator: a delete of [a, a+M) leaves a
        // change at `a` (the deleted span is gone). old_z = new_z + M.
        let new_z = self.text.char_count().get() as i64;
        let deleted = char_len.get() as i64;
        self.text.note_changed_char_region(
            delete_char_start,
            delete_char_start + deleted,
            new_z + deleted,
        );
    }

    pub(in crate::buffer) fn apply_same_len_edit_side_effects(
        &mut self,
        edit: MeasuredSameLenEdit,
        modified_state: SameLenModifiedStatePolicy,
    ) {
        if edit.is_empty() {
            return;
        }
        let old_state = self.modified_state_value();
        let modified = edit.modified_range();
        let changed_start = modified.char_start().get() as i64;
        let changed_end = modified.char_end().get() as i64;
        self.record_char_modification(edit.changed_chars());
        // Phase 3 unchanged-region accumulator: a same-length substitution
        // changes chars [start, end) IN PLACE — nothing shifts, so old_z == the
        // current (unchanged) char count. Lets overwrite-mode / subst-char edits
        // take the localized-edit fast path instead of a full rebuild.
        let new_z = self.text.char_count().get() as i64;
        self.text
            .note_changed_char_region(changed_start, changed_end, new_z);
        if modified_state.preserve_unmodified_if_clean() && old_state.is_nil() {
            self.text.set_save_modified_tick(self.text.modified_tick());
        }
    }

    /// Execute a same-length substitution over an already scanned range.
    ///
    /// GNU `subst-char-in-region` records each changed character as a
    /// delete+insert pair before overwriting the bytes in place.  `noundo`
    /// suppresses that undo recording but still applies the same storage
    /// change through the normal same-length side-effect path.
    pub(in crate::buffer) fn execute_same_len_substitution_plan(
        &mut self,
        range: TextEditRange,
        modified_range: TextEditRange,
        region_bytes: &[u8],
        plan: SameLenSubstitutionPlan,
        noundo: bool,
    ) {
        let edit = MeasuredSameLenEdit::new(range, modified_range);
        if !noundo {
            self.undo_prepare_change(modified_range.char_start());
            let mut ul = self.get_undo_list();
            if !undo::undo_list_is_disabled(&ul) {
                for changed_range in plan.changed_ranges().iter().copied() {
                    let deleted = lisp_string_from_buffer_bytes(
                        region_bytes[changed_range.byte_index_range_relative_to(range)].to_vec(),
                        self.get_multibyte(),
                    );
                    let props = self
                        .text
                        .text_props_slice_emacs_byte_range(changed_range.byte_range());
                    let deleted = if props.is_empty() {
                        deleted
                    } else {
                        deleted.with_text_properties(props)
                    };
                    undo::undo_list_record_delete(
                        &mut ul,
                        changed_range.char_start(),
                        deleted,
                        self.point_char_pos(),
                    );
                    undo::undo_list_record_insert(
                        &mut ul,
                        changed_range.char_start(),
                        changed_range.char_len(),
                    );
                }
                self.set_undo_list(ul);
            }
        }

        self.text.replace_same_len_measured_range(
            plan.replacement_for_range(range, self.get_multibyte()),
            plan.replacement_bytes(),
        );
        self.apply_same_len_edit_side_effects(edit, SameLenModifiedStatePolicy::RecordChange);
    }

    /// Record GNU-style undo entries for `transpose-regions`.
    ///
    /// GNU records a same-length adjacent transposition as one changed span,
    /// non-adjacent equal-length transpositions as two independent changed
    /// regions, and unequal-length transpositions as one full span.
    pub(in crate::buffer) fn record_transposition_undo(
        &mut self,
        transposition: TextTransposition,
    ) {
        let first = transposition.first();
        let second = transposition.second();
        let old_span = self.buffer_region_lisp_string(transposition.byte_span());

        self.undo_prepare_change(first.char_start());
        let mut undo_list = self.get_undo_list();
        if undo::undo_list_is_disabled(&undo_list) {
            return;
        }

        let record_change =
            |undo_list: &mut Value, start_char: CharPos0, deleted: LispString, pt: CharPos0| {
                let len_chars = CharLen::new(deleted.schars());
                undo::undo_list_record_delete(undo_list, start_char, deleted, pt);
                undo::undo_list_record_insert(undo_list, start_char, len_chars);
            };

        if transposition.same_char_len() {
            if transposition.adjacent() {
                record_change(
                    &mut undo_list,
                    first.char_start(),
                    old_span,
                    self.point_char_pos(),
                );
            } else {
                record_change(
                    &mut undo_list,
                    first.char_start(),
                    self.buffer_region_lisp_string(first.byte_range()),
                    self.point_char_pos(),
                );
                record_change(
                    &mut undo_list,
                    second.char_start(),
                    self.buffer_region_lisp_string(second.byte_range()),
                    self.point_char_pos(),
                );
            }
        } else {
            record_change(
                &mut undo_list,
                first.char_start(),
                old_span,
                self.point_char_pos(),
            );
        }
        self.set_undo_list(undo_list);
    }

    fn transpose_region_properties(&self, transposition: TextTransposition) -> TextPropertyTable {
        let first = transposition.first();
        let second = transposition.second();
        let props1 = self
            .text
            .text_props_snapshot()
            .slice_char_range(first.char_range());
        let props2 = self
            .text
            .text_props_snapshot()
            .slice_char_range(second.char_range());
        let props_mid = if transposition.same_char_len() {
            TextPropertyTable::new()
        } else {
            self.text
                .text_props_snapshot()
                .slice_char_range(transposition.middle_char_range())
        };

        let mut props = self.text.text_props_snapshot();
        if transposition.same_char_len() {
            props.remove_all_properties_in_char_range(first.char_range());
            props.remove_all_properties_in_char_range(second.char_range());
        } else {
            props.remove_all_properties_in_char_range(transposition.char_span());
            props.append_shifted_at_char_pos(
                &props_mid,
                transposition.middle_destination_char_start(),
            );
        }
        props.append_shifted_at_char_pos(&props1, transposition.first_destination_char_start());
        props.append_shifted_at_char_pos(&props2, transposition.second_destination_char_start());
        props
    }

    /// Execute the current-buffer storage, property, marker, and point portion
    /// of GNU `transpose-regions` after the byte movement plan has been built.
    pub(in crate::buffer) fn execute_transposition_storage_plan(
        &mut self,
        plan: TranspositionStoragePlan,
        anchor_policy: TranspositionAnchorPolicy,
    ) {
        let transposition = plan.transposition();
        let first = transposition.first();
        let second = transposition.second();

        self.record_transposition_undo(transposition);

        let replacement_props = self.transpose_region_properties(transposition);
        if transposition.same_char_len() {
            self.set_text_properties_with_undo_range(first.byte_range(), Vec::new());
            self.set_text_properties_with_undo_range(second.byte_range(), Vec::new());
        } else {
            self.set_text_properties_with_undo_range(transposition.byte_span(), Vec::new());
        }
        let old_point = self.point_anchor();
        self.text
            .prepare_transposition_storage(transposition.span_edit_range());
        self.text
            .replace_same_len_measured_range(plan.replacement(), plan.replacement_bytes());
        self.text.text_props_replace(replacement_props);
        match anchor_policy {
            TranspositionAnchorPolicy::PreserveCharacterPositions => {
                self.text.remap_marker_anchors(|old_position| {
                    let old_byte = old_position.emacs_byte_pos();
                    if old_byte > first.byte_start() && old_byte <= second.byte_end() {
                        self.text
                            .storage_anchor_for_char_pos(old_position.char_pos())
                    } else {
                        old_position
                    }
                });
            }
            TranspositionAnchorPolicy::FollowText => {
                self.text.remap_marker_anchors(|old_position| {
                    transposition.transpose_anchor(old_position)
                });
            }
        }
        self.set_point_anchor_unchecked(anchor_policy.map_point(
            transposition,
            &self.text,
            old_point,
        ));
        self.apply_same_len_edit_side_effects(
            plan.edit(),
            SameLenModifiedStatePolicy::RecordChange,
        );
    }

    fn apply_replace_side_effects(
        &mut self,
        edit: MeasuredReplaceEdit,
        policy: ReplaceSideEffectPolicy,
    ) {
        if edit.is_empty() {
            return;
        }

        let replacement = edit.replacement();
        let old_range = replacement.old_range();

        self.set_edit_state(edit.state_after(self.edit_state(), policy));
        if policy.shared_side_data.adjust_in_this_buffer() {
            self.text
                .adjust_markers_for_replace_range(old_range, edit.new_extent());
        }
        if policy.shared_side_data.adjust_in_this_buffer() {
            self.text.adjust_text_props_for_replace_at(
                edit.old_char_start(),
                edit.old_char_len(),
                edit.new_char_len(),
            );
        }
        self.overlays.adjust_for_replaced_text(replacement);
        self.record_char_modification(edit.changed_chars());
        // Phase 3 unchanged-region accumulator, as the insert, delete and
        // same-length paths do: a replace of [start, start + old) by `new`
        // chars changes that span, and everything after it shifts by
        // new - old. Without this a replace-shaped edit (`replace-match`,
        // `translate-region`, `replace-region-contents`, ...) left the
        // accumulator unchanged: the mode line's line-number anchor survived
        // a replacement before it, and a redisplay that also saw a genuine
        // insert elsewhere took that insert's span as the frame's whole damage.
        let start = edit.old_char_start().get() as i64;
        let old_len = edit.old_char_len().get() as i64;
        let new_len = edit.new_char_len().get() as i64;
        let new_z = self.text.char_count().get() as i64;
        self.text
            .note_changed_char_region(start, start + old_len, new_z - new_len + old_len);
    }

    pub(in crate::buffer) fn apply_shared_text_edit_side_effects(
        &mut self,
        edit: SharedTextEditMetadata,
        state_policy: SharedTextEditStatePolicy,
    ) {
        match edit {
            SharedTextEditMetadata::Insert(edit) => self.apply_byte_insert_side_effects(
                edit,
                InsertSideEffectPolicy::shared_buffer(state_policy.structural_state_update()),
            ),
            SharedTextEditMetadata::Delete(edit) => self.apply_byte_delete_side_effects(
                edit,
                DeleteSideEffectPolicy::shared_buffer(state_policy.structural_state_update()),
            ),
            SharedTextEditMetadata::Replace(edit) => self.apply_replace_side_effects(
                edit,
                ReplaceSideEffectPolicy::shared_buffer(state_policy.structural_state_update()),
            ),
            SharedTextEditMetadata::SameLen {
                edit,
                modified_state,
            } => self.apply_same_len_edit_side_effects(edit, modified_state),
            SharedTextEditMetadata::Transposition {
                edit,
                transposition,
                anchor_policy,
                modified_state,
            } => {
                if state_policy.structural_state_update().update_state_fields() {
                    let point =
                        anchor_policy.map_point(transposition, &self.text, self.point_anchor());
                    self.set_point_anchor_unchecked(point);
                }
                self.apply_same_len_edit_side_effects(edit, modified_state);
            }
        }
    }

    fn record_char_modification(&mut self, changed_chars: CharLen) {
        self.text
            .record_char_modification(modification_tick_delta(changed_chars));
    }

    /// GNU coding.c:7364-7373 records first-change before retaining the
    /// undo list and disabling it for incremental decoder writes. Point is
    /// recorded only by the final grouped insertion, against that list.
    pub(in crate::buffer) fn undo_prepare_coding_insert(&mut self) {
        let mut ul = self.get_undo_list();
        if undo::undo_list_is_disabled(&ul) {
            return;
        }
        if self.modified_tick() <= self.save_modified_tick() {
            undo::undo_list_record_first_change(&mut ul, self.first_change_modtime());
            self.undo_state.set_recorded_first_change(true);
        }
        self.set_undo_list(ul);
    }

    /// GNU `record_point` (undo.c:47-78), the prologue every recorder runs
    /// exactly once before it conses anything for a change starting at `beg`.
    ///
    /// GNU's body is three steps *in this order*, and the order is the whole
    /// point:
    ///
    /// ```c
    ///   at_boundary = ! CONSP (undo_list) || NILP (XCAR (undo_list));
    ///   if (MODIFF <= SAVE_MODIFF) record_first_change ();
    ///   if (at_boundary && point_before_last_command_or_undo != beg && ...)
    ///     push point_before_last_command_or_undo;
    /// ```
    ///
    /// `at_boundary` is read from the list as the command found it — *before*
    /// `record_first_change` may cons `(t . TIME)` onto it.  Deriving it after
    /// that push answers `false` for exactly the case it exists to catch (the
    /// first change to a clean buffer), so the point entry is dropped and
    /// `primitive-undo` has nothing to restore point from: `undo` leaves point
    /// at the change instead of where the command started.  GNU's own comment
    /// on the check ("currently dependent on being called before
    /// record_first_change") names the hazard.
    ///
    /// Keeping all three steps here, instead of leaving each recorder to redo
    /// the boundary test, is why the ordering cannot be got wrong per call
    /// site: `undo_list_record_insert` / `undo_list_record_delete` no longer
    /// take the saved point at all, so there is nothing for them to record
    /// late.  It also puts the point entry ahead of any `(MARKER . ADJUSTMENT)`
    /// entries a deletion conses (GNU bug 16818 ordering) for free.
    ///
    /// The first-change step gates purely on the modified-tick comparison (no
    /// sticky "already recorded" flag), like GNU's `MODIFF <= SAVE_MODIFF`:
    /// `(set-buffer-modified-p nil)` resets `SAVE_MODIFF = MODIFF`, so the
    /// buffer becomes clean again and the next modification must re-emit
    /// `(t . MODTIME)`.
    pub(in crate::buffer) fn undo_prepare_change(&mut self, beg: CharPos0) {
        let mut ul = self.get_undo_list();
        if undo::undo_list_is_disabled(&ul) {
            return;
        }
        let at_boundary = undo::undo_list_at_boundary(&ul);
        if self.modified_tick() <= self.save_modified_tick() {
            undo::undo_list_record_first_change(&mut ul, self.first_change_modtime());
            self.undo_state.set_recorded_first_change(true);
        }
        // GNU `record_point` (src/undo.c:73-78) takes the saved point only when
        // it is still the SAME buffer: `buffer_before_last_command_or_undo ==
        // current_buffer`.  There is one saved point for the whole editor, so
        // this asks a real question -- the last command may have run in the
        // minibuffer, in a base buffer, or in an indirect buffer over the same
        // text -- and `point_saved_in` answers it without ever handing out a
        // point that is not ours.
        if let Some(saved_point) = self.saved_point_before_command.point_saved_in(self.id)
            && at_boundary
            && saved_point != beg
        {
            undo::undo_list_record_point(&mut ul, saved_point);
        }
        self.set_undo_list(ul);
    }
}

impl BufferManager {
    pub(in crate::buffer) fn execute_shared_casify_edit(
        &mut self,
        id: BufferId,
        plan: ReplaceTextPlan,
        expansions: &[CasifyExpansion],
        storage_shape: CasifyStorageShape,
        properties: &crate::buffer::text_props::CasingPropertyMode<'_>,
    ) -> Result<(), neovm_value::error::Flow> {
        let missing = || {
            neovm_value::error::signal(
                neovm_value::error::LispCondition::Error,
                vec![Value::string("No current buffer")],
            )
        };
        let scope = self.shared_text_edit_scope(id).ok_or_else(missing)?;
        let siblings = scope
            .siblings()
            .map(|id| {
                let update = self.shared_sibling_state_update(id);
                self.get(id)
                    .map(|buffer| (id, update, buffer.casify_state_snapshot()))
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(missing)?;
        let replacement = self
            .buffer_mut(id)
            .ok_or_else(missing)?
            .execute_casify_replace_text_plan(plan, expansions, storage_shape, properties)?;
        for (id, update, snapshot) in siblings {
            let fields = BufferStateFieldUpdatePolicy::from_shared_update(update);
            self.buffer_mut(id).ok_or_else(missing)?.finish_casify_edit(
                replacement,
                expansions,
                snapshot,
                fields,
            );
            self.refresh_shared_buffer_state_cache(id, update)
                .ok_or_else(missing)?;
        }
        Ok(())
    }

    pub(in crate::buffer) fn execute_shared_text_edit<T>(
        &mut self,
        edited_id: BufferId,
        edit_current_buffer: impl FnOnce(&mut Buffer) -> Option<SharedTextEditOutcome<T>>,
    ) -> Option<T> {
        let scope = self.shared_text_edit_scope(edited_id)?;
        let outcome = {
            let edited_buffer = self.buffer_mut(edited_id)?;
            edit_current_buffer(edited_buffer)?
        };
        if let Some(edit) = outcome.edit {
            self.apply_shared_text_edit_to_siblings(scope, edit)?;
        }
        Some(outcome.result)
    }

    pub(in crate::buffer) fn shared_text_edit_scope(
        &self,
        edited_id: BufferId,
    ) -> Option<SharedTextEditScope> {
        // Liveness first, and unconditionally: a dead buffer still has no edit
        // scope, which is what `?` says here and what callers rely on.
        let root_id = self.shared_text_root_id(edited_id)?;
        if !self.any_indirect_buffer() {
            return Some(SharedTextEditScope::Solo);
        }
        Some(SharedTextEditScope::Shared {
            edited_id,
            buffer_ids: self.buffers_sharing_root_ids(root_id),
        })
    }

    fn shared_sibling_state_update(&self, sibling_id: BufferId) -> SharedBufferStateUpdate {
        if self.current_buffer_id() == Some(sibling_id)
            || !self.buffer_has_state_markers(sibling_id)
        {
            SharedBufferStateUpdate::UpdateFields
        } else {
            SharedBufferStateUpdate::RefreshFromStateMarkers
        }
    }

    pub(in crate::buffer) fn apply_shared_text_edit_to_siblings(
        &mut self,
        scope: SharedTextEditScope,
        edit: SharedTextEditMetadata,
    ) -> Option<()> {
        for sibling_id in scope.siblings() {
            let state_policy = edit
                .state_policy_for_shared_sibling(|| self.shared_sibling_state_update(sibling_id));
            {
                let sibling = self.buffer_mut(sibling_id)?;
                sibling.apply_shared_text_edit_side_effects(edit, state_policy);
            }
            if let Some(state_update) = state_policy.state_update() {
                self.refresh_shared_buffer_state_cache(sibling_id, state_update)?;
            }
        }
        Some(())
    }

    fn refresh_shared_buffer_state_cache(
        &mut self,
        buffer_id: BufferId,
        state_update: SharedBufferStateUpdate,
    ) -> Option<()> {
        if state_update.needs_state_marker_refresh() {
            self.fetch_buffer_state_markers(buffer_id)?;
        }
        Some(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) struct BufferEditState {
    point: TextPositionAnchor,
    begv: TextPositionAnchor,
    zv: TextPositionAnchor,
}

impl BufferEditState {
    pub(in crate::buffer) const fn new(
        point: TextPositionAnchor,
        begv: TextPositionAnchor,
        zv: TextPositionAnchor,
    ) -> Self {
        Self { point, begv, zv }
    }

    pub(in crate::buffer) const fn point(self) -> TextPositionAnchor {
        self.point
    }

    pub(in crate::buffer) const fn begv(self) -> TextPositionAnchor {
        self.begv
    }

    pub(in crate::buffer) const fn zv(self) -> TextPositionAnchor {
        self.zv
    }

    fn set_point(&mut self, point: TextPositionAnchor) {
        self.point = point;
    }

    fn set_begv(&mut self, begv: TextPositionAnchor) {
        self.begv = begv;
    }

    fn set_zv(&mut self, zv: TextPositionAnchor) {
        self.zv = zv;
    }
}

fn anchor_byte_gt(anchor: TextPositionAnchor, other: TextPositionAnchor) -> bool {
    anchor.emacs_byte_pos() > other.emacs_byte_pos()
}

fn anchor_byte_ge(anchor: TextPositionAnchor, other: TextPositionAnchor) -> bool {
    anchor.emacs_byte_pos() >= other.emacs_byte_pos()
}

fn anchor_byte_eq(anchor: TextPositionAnchor, other: TextPositionAnchor) -> bool {
    anchor.emacs_byte_pos() == other.emacs_byte_pos()
}

fn move_after_insert(
    position: TextPositionAnchor,
    insertion: TextInsertion,
    move_at_insertion: bool,
) -> TextPositionAnchor {
    let start = insertion.start_anchor();
    if anchor_byte_gt(position, start) || (move_at_insertion && anchor_byte_eq(position, start)) {
        TextExtentDelta::insertion(insertion.extent()).apply_to_anchor(position)
    } else {
        position
    }
}

fn move_after_delete(position: TextPositionAnchor, range: TextEditRange) -> TextPositionAnchor {
    let start = range.start_anchor();
    let end = range.end_anchor();
    // GNU-equivalent for coherent anchors (GNU `insdel.c:2040-2042` /
    // `adjust_markers_for_delete` `:262-273` collapse `(from, to]` to `from`);
    // for incoherent anchors at `end`, collapsing directly to `start` resolves
    // to a coherent pair without checked-delta underflow.
    if anchor_byte_gt(position, end) {
        TextExtentDelta::deletion(range.extent()).apply_to_anchor(position)
    } else if anchor_byte_gt(position, start) {
        start
    } else {
        position
    }
}

fn move_after_replace_for_point(
    position: TextPositionAnchor,
    replacement: TextReplacement,
) -> TextPositionAnchor {
    let old_range = replacement.old_range();
    let start = replacement.old_start_anchor();
    let end = replacement.old_end_anchor();

    if anchor_byte_gt(position, start) && position.emacs_byte_pos() < end.emacs_byte_pos()
        || anchor_byte_eq(position, end)
    {
        TextExtentDelta::insertion(replacement.new_extent()).apply_to_anchor(start)
    } else if anchor_byte_gt(position, end) {
        TextExtentDelta::replacement(old_range.extent(), replacement.new_extent())
            .apply_to_anchor(position)
    } else {
        position
    }
}

fn move_after_replace_for_begv(
    position: TextPositionAnchor,
    replacement: TextReplacement,
) -> TextPositionAnchor {
    let old_range = replacement.old_range();
    let start = replacement.old_start_anchor();
    let end = replacement.old_end_anchor();

    if anchor_byte_gt(position, end) {
        TextExtentDelta::replacement(old_range.extent(), replacement.new_extent())
            .apply_to_anchor(position)
    } else if anchor_byte_gt(position, start) {
        start
    } else {
        position
    }
}

fn move_after_replace_for_zv(
    position: TextPositionAnchor,
    replacement: TextReplacement,
) -> TextPositionAnchor {
    let old_range = replacement.old_range();
    let start = replacement.old_start_anchor();
    let end = replacement.old_end_anchor();

    // Match GNU `replace_range` (`insdel.c:1674`): `ZV` at or beyond `end`
    // shifts by `(new - old)`; `ZV` strictly inside `(start, end)` lands at
    // `start + new_extent`.
    if anchor_byte_ge(position, end) {
        TextExtentDelta::replacement(old_range.extent(), replacement.new_extent())
            .apply_to_anchor(position)
    } else if anchor_byte_gt(position, start) {
        TextExtentDelta::insertion(replacement.new_extent()).apply_to_anchor(start)
    } else {
        position
    }
}

pub(in crate::buffer) fn replace_state_after_edit(
    mut state: BufferEditState,
    replacement: TextReplacement,
) -> BufferEditState {
    state.set_point(move_after_replace_for_point(state.point(), replacement));
    state.set_begv(move_after_replace_for_begv(state.begv(), replacement));
    state.set_zv(move_after_replace_for_zv(state.zv(), replacement));

    state
}

pub(in crate::buffer) fn insert_state_after_edit(
    mut state: BufferEditState,
    insertion: TextInsertion,
    policy: InsertSideEffectPolicy,
) -> BufferEditState {
    if !policy.state_fields.update_state_fields() {
        return state;
    }

    state.set_point(move_after_insert(
        state.point(),
        insertion,
        policy.point_at_insertion.advance_point_at_insertion(),
    ));
    if policy.accessible_start.shift_after_edit() {
        state.set_begv(move_after_insert(state.begv(), insertion, false));
    }
    state.set_zv(move_after_insert(state.zv(), insertion, true));

    state
}

pub(in crate::buffer) fn delete_state_after_edit(
    mut state: BufferEditState,
    range: TextEditRange,
    policy: DeleteSideEffectPolicy,
) -> BufferEditState {
    if !policy.state_fields.update_state_fields() {
        return state;
    }

    state.set_point(move_after_delete(state.point(), range));

    if policy.accessible_start.shift_after_edit() {
        state.set_begv(move_after_delete(state.begv(), range));
    }
    state.set_zv(move_after_delete(state.zv(), range));

    state
}

/// GNU `modiff` increments logarithmically with edit size, and
/// `chars_modiff` is reset to the new `modiff` on each character change.
pub(in crate::buffer) fn modification_tick_delta(changed_chars: CharLen) -> i64 {
    let changed_chars = changed_chars.get();
    if changed_chars == 0 {
        1
    } else {
        changed_chars.ilog2() as i64 + 1
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) enum InsertMarkerAdjustment {
    ByInsertionType,
    StrictAfter,
}

/// GNU insert marker placement mode.
///
/// GNU passes this as a `before_markers` boolean to `insert_1_both` and
/// `adjust_markers_for_insert`.  Keeping it as an enum at the Rust edit
/// boundary prevents callers from mixing up the marker-placement decision with
/// unrelated boolean side-effect toggles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) enum InsertMarkerPlacement {
    AfterMarkers,
    BeforeMarkers,
}

impl InsertMarkerPlacement {
    pub(in crate::buffer) const fn before_markers(self) -> bool {
        matches!(self, Self::BeforeMarkers)
    }
}

/// A fully measured GNU-style insert operation.
///
/// GNU `insert_1_both` receives the insertion point plus both `nchars` and
/// `nbytes` before touching the gap.  Marker placement is part of the edit
/// operation, not part of a later buffer-state policy, so keep it attached to
/// the measured insertion as it flows through current and indirect buffers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) struct MeasuredInsertEdit {
    insertion: TextInsertion,
    marker_placement: InsertMarkerPlacement,
    marker_adjustment: InsertMarkerAdjustment,
}

impl MeasuredInsertEdit {
    pub(in crate::buffer) const fn new(
        insertion: TextInsertion,
        marker_placement: InsertMarkerPlacement,
        marker_adjustment: InsertMarkerAdjustment,
    ) -> Self {
        Self {
            insertion,
            marker_placement,
            marker_adjustment,
        }
    }

    pub(in crate::buffer) const fn by_insertion_type(
        insertion: TextInsertion,
        marker_placement: InsertMarkerPlacement,
    ) -> Self {
        Self::new(
            insertion,
            marker_placement,
            InsertMarkerAdjustment::ByInsertionType,
        )
    }

    pub(in crate::buffer) const fn insertion(self) -> TextInsertion {
        self.insertion
    }

    pub(in crate::buffer) const fn is_empty(self) -> bool {
        self.insertion.extent().is_empty()
    }

    pub(in crate::buffer) const fn byte_pos(self) -> EmacsBytePos {
        self.insertion.byte_pos()
    }

    pub(in crate::buffer) const fn char_pos(self) -> CharPos0 {
        self.insertion.char_pos()
    }

    pub(in crate::buffer) const fn extent(self) -> TextExtent {
        self.insertion.extent()
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(in crate::buffer) const fn byte_len(self) -> EmacsByteLen {
        self.insertion.extent().emacs_bytes()
    }

    pub(in crate::buffer) const fn char_len(self) -> CharLen {
        self.insertion.extent().chars()
    }

    pub(in crate::buffer) const fn marker_placement(self) -> InsertMarkerPlacement {
        self.marker_placement
    }

    pub(in crate::buffer) const fn marker_adjustment(self) -> InsertMarkerAdjustment {
        self.marker_adjustment
    }

    pub(in crate::buffer) const fn before_markers(self) -> bool {
        self.marker_placement.before_markers()
    }

    pub(in crate::buffer) fn state_after(
        self,
        state: BufferEditState,
        policy: InsertSideEffectPolicy,
    ) -> BufferEditState {
        insert_state_after_edit(state, self.insertion, policy)
    }
}

/// Backend-neutral measurement of an insertion at a buffer point.
///
/// This keeps GNU's insert inputs together before the storage mutation: the
/// measured character/byte extent, marker placement, and any source text
/// properties that must be grafted onto the inserted range after the
/// structural side effects run.
///
/// The bytes themselves are NOT held here. GNU's `insert_from_string_1`
/// reaches the gap with `copy_text (SDATA (string) + pos_byte, ...)`
/// (src/insdel.c:1053) -- straight off the source string's own payload, with
/// nothing owning a second copy in between. Passing the payload to
/// [`Buffer::execute_insert_text_plan`] as its own argument is that shape:
/// the caller keeps whatever already owns the bytes alive across the call,
/// and neither this type nor anything it flows through has to borrow.
#[derive(Clone, Debug)]
pub(in crate::buffer) struct InsertTextPlan {
    text_properties: TextPropertyTable,
    edit: MeasuredInsertEdit,
}

impl InsertTextPlan {
    /// Measure an insertion of `bytes`, which the caller hands separately to
    /// [`Buffer::execute_insert_text_plan`].
    pub(in crate::buffer) fn for_bytes(
        bytes: &[u8],
        multibyte: bool,
        anchor: TextPositionAnchor,
        marker_placement: InsertMarkerPlacement,
        marker_adjustment: InsertMarkerAdjustment,
    ) -> Self {
        Self::for_extent(
            TextExtent::from_emacs_bytes(bytes, multibyte),
            TextPropertyTable::new(),
            anchor,
            marker_placement,
            marker_adjustment,
        )
    }

    /// Build a plan for plain `bytes` whose character length `char_len` is
    /// already known in the target buffer's multibyte mode, avoiding both a
    /// temporary `LispString` allocation and a redundant character recount.
    pub(in crate::buffer) fn for_measured_bytes(
        bytes: &[u8],
        char_len: CharLen,
        multibyte: bool,
        anchor: TextPositionAnchor,
        marker_placement: InsertMarkerPlacement,
        marker_adjustment: InsertMarkerAdjustment,
    ) -> Self {
        let extent = TextExtent::new(char_len, EmacsByteLen::new(bytes.len()));
        debug_assert_eq!(
            extent,
            TextExtent::from_emacs_bytes(bytes, multibyte),
            "caller-supplied char_len must describe bytes in target buffer mode"
        );
        Self::for_extent(
            extent,
            TextPropertyTable::new(),
            anchor,
            marker_placement,
            marker_adjustment,
        )
    }

    /// Measure an insertion of `text`'s own payload, which the caller hands
    /// separately to [`Buffer::execute_insert_text_plan`].
    ///
    /// GNU takes `nchars`/`nbytes` from `SCHARS`/`SBYTES` (src/insdel.c:986):
    /// the string header already carries both, so the payload is never walked
    /// to recount characters. Reading the header instead of rescanning
    /// removes a full pass over the text on every string insertion.
    ///
    /// `text` must already have the target buffer's multibyteness -- convert
    /// first (`convert_lisp_string_for_buffer_mode`) and measure the
    /// conversion, since its character count is not the source's.
    pub(in crate::buffer) fn for_lisp_string(
        text: &LispString,
        anchor: TextPositionAnchor,
        marker_placement: InsertMarkerPlacement,
        marker_adjustment: InsertMarkerAdjustment,
    ) -> Self {
        let text_properties = if text.has_intervals() {
            text.intervals().to_owned_table()
        } else {
            TextPropertyTable::new()
        };
        let extent = TextExtent::new(
            CharLen::new(text.schars()),
            EmacsByteLen::new(text.sbytes()),
        );
        debug_assert_eq!(
            extent,
            TextExtent::from_emacs_bytes(text.as_bytes(), text.is_multibyte()),
            "a Lisp string's header lengths must describe its own payload"
        );
        Self::for_extent(
            extent,
            text_properties,
            anchor,
            marker_placement,
            marker_adjustment,
        )
    }

    fn for_extent(
        extent: TextExtent,
        text_properties: TextPropertyTable,
        anchor: TextPositionAnchor,
        marker_placement: InsertMarkerPlacement,
        marker_adjustment: InsertMarkerAdjustment,
    ) -> Self {
        let insertion = TextInsertion::at_anchor(anchor, extent);
        Self {
            text_properties,
            edit: MeasuredInsertEdit::new(insertion, marker_placement, marker_adjustment),
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(in crate::buffer) const fn edit(&self) -> MeasuredInsertEdit {
        self.edit
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(in crate::buffer) const fn insertion(&self) -> TextInsertion {
        self.edit.insertion()
    }

    pub(in crate::buffer) fn text_properties(&self) -> Option<&TextPropertyTable> {
        if self.text_properties.is_empty() {
            None
        } else {
            Some(&self.text_properties)
        }
    }
}

/// Where a replacement gets its text properties, GNU `replace_range`'s INHERIT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ReplacementProperties {
    /// Only the properties that the new text carries.
    FromText,
    /// The intervals of the old text stay and are resized at its start (GNU
    /// `offset_intervals`). Text beyond the old length has no properties until
    /// the caller applies the sticky ones.
    KeepIntervals,
}

#[derive(Clone, Debug)]
pub(in crate::buffer) struct ReplaceTextPlan {
    bytes: Vec<u8>,
    text_properties: TextPropertyTable,
    properties: ReplacementProperties,
    replacement: TextReplacement,
}

impl ReplaceTextPlan {
    pub(in crate::buffer) fn from_lisp_string(
        old_range: TextEditRange,
        text: &LispString,
        multibyte: bool,
        properties: ReplacementProperties,
    ) -> Self {
        // `convert_lisp_string_for_buffer_mode` clones when it has nothing to
        // convert, so asking it unconditionally copies the payload twice: once
        // into the clone and once into `bytes`. Only convert when the
        // multibyteness actually differs -- GNU's `copy_text` is likewise a
        // straight copy in the matching case (src/insdel.c:1053).
        let converted = (text.is_multibyte() != multibyte)
            .then(|| convert_lisp_string_for_buffer_mode(text, multibyte));
        let text = converted.as_ref().unwrap_or(text);
        let text_properties = if text.has_intervals() {
            text.intervals().to_owned_table()
        } else {
            TextPropertyTable::new()
        };
        let bytes = text.as_bytes().to_vec();
        let new_extent =
            TextExtent::new(CharLen::new(text.schars()), EmacsByteLen::new(bytes.len()));
        Self {
            bytes,
            text_properties,
            properties,
            replacement: TextReplacement::new(old_range, new_extent),
        }
    }

    pub(in crate::buffer) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(in crate::buffer) const fn replacement(&self) -> TextReplacement {
        self.replacement
    }

    pub(in crate::buffer) const fn old_range(&self) -> TextEditRange {
        self.replacement.old_range()
    }

    pub(in crate::buffer) const fn new_extent(&self) -> TextExtent {
        self.replacement.new_extent()
    }

    pub(in crate::buffer) const fn new_char_len(&self) -> CharLen {
        self.replacement.new_char_len()
    }

    pub(in crate::buffer) fn text_properties(&self) -> Option<&TextPropertyTable> {
        if self.text_properties.is_empty() {
            None
        } else {
            Some(&self.text_properties)
        }
    }

    /// Re-measure this replacement as the insertion it is when the old range
    /// is empty. The bytes stay with this plan; the caller passes
    /// [`Self::bytes`] alongside the result.
    pub(in crate::buffer) fn as_insert_plan(
        &self,
        anchor: TextPositionAnchor,
        marker_placement: InsertMarkerPlacement,
        marker_adjustment: InsertMarkerAdjustment,
    ) -> InsertTextPlan {
        InsertTextPlan::for_extent(
            self.new_extent(),
            self.text_properties.clone(),
            anchor,
            marker_placement,
            marker_adjustment,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) struct MeasuredDeleteEdit {
    range: TextEditRange,
}

impl MeasuredDeleteEdit {
    pub(in crate::buffer) const fn new(range: TextEditRange) -> Self {
        Self { range }
    }

    pub(in crate::buffer) const fn range(self) -> TextEditRange {
        self.range
    }

    pub(in crate::buffer) const fn is_empty(self) -> bool {
        self.range.is_empty()
    }

    pub(in crate::buffer) const fn char_len(self) -> CharLen {
        self.range.char_len()
    }

    pub(in crate::buffer) fn state_after(
        self,
        state: BufferEditState,
        policy: DeleteSideEffectPolicy,
    ) -> BufferEditState {
        delete_state_after_edit(state, self.range, policy)
    }
}

/// Backend-neutral storage plan for deleting a measured range.
///
/// GNU deletion records deleted text and live per-marker undo adjustments
/// before storage mutation. Only range and optional text belong to this plan:
/// undo eligibility and marker-chain state remain live commit-time inputs.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(in crate::buffer) struct DeleteTextPlan {
    edit: MeasuredDeleteEdit,
    /// The deleted text with its properties, built only when a caller wants
    /// it or undo will record it (see [`DeletionString`]).
    deleted_text: Option<LispString>,
}

/// Whether a delete must produce its deleted text as a string: GNU
/// `del_range_2`'s `ret_string`.  `IfRecorded` builds it only for the undo
/// record (when undo is enabled); `Wanted` always, for the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) enum DeletionString {
    IfRecorded,
    Wanted,
}

impl DeleteTextPlan {
    pub(in crate::buffer) fn new(range: TextEditRange, deleted_text: Option<LispString>) -> Self {
        Self {
            edit: MeasuredDeleteEdit::new(range),
            deleted_text,
        }
    }

    pub(in crate::buffer) const fn edit(&self) -> MeasuredDeleteEdit {
        self.edit
    }

    pub(in crate::buffer) const fn range(&self) -> TextEditRange {
        self.edit.range()
    }

    pub(in crate::buffer) fn deleted_text(&self) -> Option<&LispString> {
        self.deleted_text.as_ref()
    }

    pub(in crate::buffer) fn take_deleted_text(&mut self) -> Option<LispString> {
        self.deleted_text.take()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) struct MeasuredReplaceEdit {
    replacement: TextReplacement,
}

impl MeasuredReplaceEdit {
    pub(in crate::buffer) const fn new(replacement: TextReplacement) -> Self {
        Self { replacement }
    }

    pub(in crate::buffer) const fn replacement(self) -> TextReplacement {
        self.replacement
    }

    pub(in crate::buffer) const fn is_empty(self) -> bool {
        self.replacement.old_range().is_empty() && self.replacement.new_extent().is_empty()
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(in crate::buffer) const fn old_range(self) -> TextEditRange {
        self.replacement.old_range()
    }

    pub(in crate::buffer) const fn old_char_start(self) -> CharPos0 {
        self.replacement.old_range().char_start()
    }

    pub(in crate::buffer) const fn old_char_len(self) -> CharLen {
        self.replacement.old_char_len()
    }

    pub(in crate::buffer) const fn new_extent(self) -> TextExtent {
        self.replacement.new_extent()
    }

    pub(in crate::buffer) const fn new_char_len(self) -> CharLen {
        self.replacement.new_char_len()
    }

    pub(in crate::buffer) const fn changed_chars(self) -> CharLen {
        self.replacement.changed_chars()
    }

    pub(in crate::buffer) fn state_after(
        self,
        state: BufferEditState,
        policy: ReplaceSideEffectPolicy,
    ) -> BufferEditState {
        if policy.state_fields.update_state_fields() {
            replace_state_after_edit(state, self.replacement)
        } else {
            state
        }
    }
}

/// A same-byte-length text edit whose storage mutation span can differ from
/// the GNU-visible modified span.
///
/// GNU `subst-char-in-region` is the important case: it rewrites bytes across
/// the requested storage range, but `modify_text` starts at the first changed
/// character and runs through the original end.  `transpose-regions` uses the
/// same range for both.  Keeping both ranges typed avoids leaking raw
/// `changed_chars` counters through the edit pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) struct MeasuredSameLenEdit {
    storage_range: TextEditRange,
    modified_range: TextEditRange,
}

impl MeasuredSameLenEdit {
    pub(in crate::buffer) const fn new(
        storage_range: TextEditRange,
        modified_range: TextEditRange,
    ) -> Self {
        Self {
            storage_range,
            modified_range,
        }
    }

    pub(in crate::buffer) const fn covering(range: TextEditRange) -> Self {
        Self::new(range, range)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(in crate::buffer) const fn storage_range(self) -> TextEditRange {
        self.storage_range
    }

    pub(in crate::buffer) const fn modified_range(self) -> TextEditRange {
        self.modified_range
    }

    pub(in crate::buffer) const fn is_empty(self) -> bool {
        self.storage_range.is_empty() || self.modified_range.is_empty()
    }

    pub(in crate::buffer) const fn changed_chars(self) -> CharLen {
        self.modified_range.char_len()
    }
}

/// GNU's LEAVE-MARKERS policy includes point (editfns.c:4467-4479,
/// 4782-4797). This immutable policy carries no mutator-local Lisp state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranspositionAnchorPolicy {
    FollowText,
    PreserveCharacterPositions,
}

static_assertions::assert_impl_all!(TranspositionAnchorPolicy: Send, Sync);

impl From<bool> for TranspositionAnchorPolicy {
    fn from(leave_markers: bool) -> Self {
        if leave_markers {
            Self::PreserveCharacterPositions
        } else {
            Self::FollowText
        }
    }
}

impl TranspositionAnchorPolicy {
    fn map_point(
        self,
        transposition: TextTransposition,
        text: &BufferText,
        point: TextPositionAnchor,
    ) -> TextPositionAnchor {
        match self {
            Self::FollowText => transposition.transpose_anchor(point),
            Self::PreserveCharacterPositions => text.storage_anchor_for_char_pos(point.char_pos()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) enum SharedTextEditMetadata {
    Insert(MeasuredInsertEdit),
    Delete(MeasuredDeleteEdit),
    Replace(MeasuredReplaceEdit),
    SameLen {
        edit: MeasuredSameLenEdit,
        modified_state: SameLenModifiedStatePolicy,
    },
    Transposition {
        edit: MeasuredSameLenEdit,
        transposition: TextTransposition,
        anchor_policy: TranspositionAnchorPolicy,
        modified_state: SameLenModifiedStatePolicy,
    },
}

impl SharedTextEditMetadata {
    pub(in crate::buffer) fn state_policy_for_shared_sibling(
        self,
        state_update: impl FnOnce() -> SharedBufferStateUpdate,
    ) -> SharedTextEditStatePolicy {
        match self {
            Self::Insert(_) | Self::Delete(_) | Self::Replace(_) | Self::Transposition { .. } => {
                SharedTextEditStatePolicy::StateFields(state_update())
            }
            Self::SameLen { .. } => SharedTextEditStatePolicy::NoStateFields,
        }
    }
}

#[derive(Clone, Debug)]
pub(in crate::buffer) enum SharedTextEditScope {
    /// No indirect buffer is alive, so the edited buffer shares its text with
    /// nobody and every edit propagates to exactly zero siblings.
    ///
    /// This is the shape of nearly every session, and it used to cost a heap
    /// allocation per edit: the scope held a one-element `Vec` containing the
    /// edited buffer itself, which `siblings()` then filtered back out. GNU
    /// pays nothing here at all -- its indirect buffers share one
    /// `struct buffer_text` by pointer, so `insdel` has no propagation step.
    Solo,
    Shared {
        edited_id: BufferId,
        buffer_ids: Vec<BufferId>,
    },
}

impl SharedTextEditScope {
    pub(in crate::buffer) fn siblings(&self) -> impl Iterator<Item = BufferId> + '_ {
        let (edited_id, buffer_ids) = match self {
            Self::Solo => (None, [].as_slice()),
            Self::Shared {
                edited_id,
                buffer_ids,
            } => (Some(*edited_id), buffer_ids.as_slice()),
        };
        buffer_ids
            .iter()
            .copied()
            .filter(move |buffer_id| Some(*buffer_id) != edited_id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) enum SharedBufferStateUpdate {
    UpdateFields,
    RefreshFromStateMarkers,
}

impl SharedBufferStateUpdate {
    pub(in crate::buffer) const fn update_state_fields(self) -> bool {
        matches!(self, Self::UpdateFields)
    }

    pub(in crate::buffer) const fn needs_state_marker_refresh(self) -> bool {
        matches!(self, Self::RefreshFromStateMarkers)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) enum SharedTextEditStatePolicy {
    NoStateFields,
    StateFields(SharedBufferStateUpdate),
}

impl SharedTextEditStatePolicy {
    pub(in crate::buffer) const fn state_update(self) -> Option<SharedBufferStateUpdate> {
        match self {
            Self::NoStateFields => None,
            Self::StateFields(state_update) => Some(state_update),
        }
    }

    pub(in crate::buffer) const fn structural_state_update(self) -> SharedBufferStateUpdate {
        match self {
            Self::StateFields(state_update) => state_update,
            Self::NoStateFields => {
                panic!("shared structural edit requires state update policy")
            }
        }
    }
}

/// Backend-neutral plan for GNU `subst-char-in-region`.
///
/// GNU scans the buffer once to find each single-character replacement, records
/// undo per changed character, then rewrites the original storage range in
/// place because FROM and TO have the same Emacs-byte length.  Keeping the
/// replacement bytes together with the per-character changed ranges prevents
/// callers from recomputing those paired byte/char spans independently.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::buffer) struct SameLenSubstitutionPlan {
    replacement_bytes: Vec<u8>,
    changed_ranges: Vec<TextEditRange>,
}

impl SameLenSubstitutionPlan {
    pub(in crate::buffer) fn new(
        range: TextEditRange,
        region_bytes: &[u8],
        multibyte: bool,
        from_code: u32,
        to_bytes: &[u8],
    ) -> Option<Self> {
        let mut replacement_bytes = Vec::with_capacity(region_bytes.len());
        let mut changed_ranges = Vec::new();
        if multibyte {
            Self::append_multibyte_substitutions(
                range,
                region_bytes,
                from_code,
                to_bytes,
                &mut replacement_bytes,
                &mut changed_ranges,
            );
        } else {
            Self::append_unibyte_substitutions(
                range,
                region_bytes,
                from_code,
                to_bytes,
                &mut replacement_bytes,
                &mut changed_ranges,
            )?;
        }

        if changed_ranges.is_empty() {
            None
        } else {
            Some(Self {
                replacement_bytes,
                changed_ranges,
            })
        }
    }

    fn append_multibyte_substitutions(
        range: TextEditRange,
        region_bytes: &[u8],
        from_code: u32,
        to_bytes: &[u8],
        replacement_bytes: &mut Vec<u8>,
        changed_ranges: &mut Vec<TextEditRange>,
    ) {
        let mut byte_offset = 0;
        let mut char_offset = 0;
        while byte_offset < region_bytes.len() {
            let (code, len) = neovm_value::emacs_char::string_char(&region_bytes[byte_offset..]);
            let clen = len.max(1);
            if code.code() == from_code {
                debug_assert_eq!(
                    clen,
                    to_bytes.len(),
                    "subst-char-in-region: matched char byte length ({}) must equal replacement length ({})",
                    clen,
                    to_bytes.len()
                );
                replacement_bytes.extend_from_slice(to_bytes);
                changed_ranges.push(range.subrange_from_start_offsets(
                    EmacsByteLen::new(byte_offset),
                    CharLen::new(char_offset),
                    TextExtent::new(CharLen::new(1), EmacsByteLen::new(clen)),
                ));
            } else {
                replacement_bytes.extend_from_slice(&region_bytes[byte_offset..byte_offset + clen]);
            }
            byte_offset += clen;
            char_offset += 1;
        }
    }

    fn append_unibyte_substitutions(
        range: TextEditRange,
        region_bytes: &[u8],
        from_code: u32,
        to_bytes: &[u8],
        replacement_bytes: &mut Vec<u8>,
        changed_ranges: &mut Vec<TextEditRange>,
    ) -> Option<()> {
        if from_code > 0xFF || to_bytes.len() != 1 {
            return None;
        }
        let from_byte = from_code as u8;
        for (index, &byte) in region_bytes.iter().enumerate() {
            if byte == from_byte {
                replacement_bytes.push(to_bytes[0]);
                changed_ranges.push(range.subrange_from_start_offsets(
                    EmacsByteLen::new(index),
                    CharLen::new(index),
                    TextExtent::new(CharLen::new(1), EmacsByteLen::new(1)),
                ));
            } else {
                replacement_bytes.push(byte);
            }
        }
        Some(())
    }

    pub(in crate::buffer) fn replacement_bytes(&self) -> &[u8] {
        &self.replacement_bytes
    }

    pub(in crate::buffer) fn changed_ranges(&self) -> &[TextEditRange] {
        &self.changed_ranges
    }

    pub(in crate::buffer) fn first_to_last_changed_range(&self) -> TextEditRange {
        let first = self
            .changed_ranges
            .first()
            .expect("substitution plan should contain at least one changed range");
        let last = self
            .changed_ranges
            .last()
            .expect("substitution plan should contain at least one changed range");
        TextEditRange::from_start_end(first.start_anchor(), last.end_anchor())
    }

    pub(in crate::buffer) fn replacement_for_range(
        &self,
        range: TextEditRange,
        multibyte: bool,
    ) -> TextReplacement {
        TextReplacement::new(
            range,
            TextExtent::from_emacs_bytes(&self.replacement_bytes, multibyte),
        )
    }
}

/// Backend-neutral storage plan for GNU `transpose-regions`.
///
/// GNU transposes bytes over the full `[start1, end2)` span without changing
/// the span's total size.  Undo records and text properties still have special
/// character-length cases, so this plan only owns the storage replacement and
/// the measured same-size edit descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::buffer) struct TranspositionStoragePlan {
    transposition: TextTransposition,
    replacement_bytes: Vec<u8>,
    replacement: TextReplacement,
    edit: MeasuredSameLenEdit,
}

impl TranspositionStoragePlan {
    pub(in crate::buffer) fn new(
        transposition: TextTransposition,
        first: &[u8],
        middle: &[u8],
        second: &[u8],
    ) -> Self {
        let span = transposition.span_edit_range();
        let mut replacement_bytes = Vec::with_capacity(span.byte_len().get());
        replacement_bytes.extend_from_slice(second);
        replacement_bytes.extend_from_slice(middle);
        replacement_bytes.extend_from_slice(first);
        debug_assert_eq!(
            replacement_bytes.len(),
            span.byte_len().get(),
            "transpose-regions storage replacement must preserve byte length"
        );
        let replacement = TextReplacement::new(span, span.extent());
        Self {
            transposition,
            replacement_bytes,
            replacement,
            edit: MeasuredSameLenEdit::covering(span),
        }
    }

    pub(in crate::buffer) const fn transposition(&self) -> TextTransposition {
        self.transposition
    }

    pub(in crate::buffer) fn replacement_bytes(&self) -> &[u8] {
        &self.replacement_bytes
    }

    pub(in crate::buffer) const fn replacement(&self) -> TextReplacement {
        self.replacement
    }

    pub(in crate::buffer) const fn edit(&self) -> MeasuredSameLenEdit {
        self.edit
    }
}

pub(in crate::buffer) struct SharedTextEditOutcome<T> {
    result: T,
    edit: Option<SharedTextEditMetadata>,
}

impl<T> SharedTextEditOutcome<T> {
    pub(in crate::buffer) const fn no_edit(result: T) -> Self {
        Self { result, edit: None }
    }

    pub(in crate::buffer) const fn edited(result: T, edit: SharedTextEditMetadata) -> Self {
        Self {
            result,
            edit: Some(edit),
        }
    }
}

/// A per-buffer view saved before a shared text edit; no global/TLS state.
/// Values remain owned by the live overlay index throughout the buffer edit.
#[derive(Debug)]
struct CasifyBufferSnapshot {
    state: BufferEditState,
    overlays: Vec<(Value, CharPos0, CharPos0)>,
    mutator: std::marker::PhantomData<*const ()>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) enum BufferStateFieldUpdatePolicy {
    Update,
    Skip,
}

impl BufferStateFieldUpdatePolicy {
    pub(in crate::buffer) const fn from_shared_update(
        state_update: SharedBufferStateUpdate,
    ) -> Self {
        if state_update.update_state_fields() {
            Self::Update
        } else {
            Self::Skip
        }
    }

    pub(in crate::buffer) const fn update_state_fields(self) -> bool {
        matches!(self, Self::Update)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) enum AccessibleStartUpdatePolicy {
    Preserve,
    ShiftAfterEdit,
}

impl AccessibleStartUpdatePolicy {
    pub(in crate::buffer) const fn shift_after_edit(self) -> bool {
        matches!(self, Self::ShiftAfterEdit)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) enum InsertPointUpdatePolicy {
    AdvanceAtInsertion,
    StayBeforeInsertion,
}

impl InsertPointUpdatePolicy {
    pub(in crate::buffer) const fn advance_point_at_insertion(self) -> bool {
        matches!(self, Self::AdvanceAtInsertion)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) enum SharedTextSideDataPolicy {
    AdjustInThisBuffer,
    AlreadyAdjustedInSharedText,
}

impl SharedTextSideDataPolicy {
    pub(in crate::buffer) const fn adjust_in_this_buffer(self) -> bool {
        matches!(self, Self::AdjustInThisBuffer)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) enum SameLenModifiedStatePolicy {
    RecordChange,
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    PreserveUnmodifiedIfClean,
}

impl SameLenModifiedStatePolicy {
    pub(in crate::buffer) const fn preserve_unmodified_if_clean(self) -> bool {
        matches!(self, Self::PreserveUnmodifiedIfClean)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) struct InsertSideEffectPolicy {
    pub(in crate::buffer) state_fields: BufferStateFieldUpdatePolicy,
    pub(in crate::buffer) accessible_start: AccessibleStartUpdatePolicy,
    pub(in crate::buffer) point_at_insertion: InsertPointUpdatePolicy,
    pub(in crate::buffer) shared_side_data: SharedTextSideDataPolicy,
}

impl InsertSideEffectPolicy {
    pub(in crate::buffer) fn current_buffer() -> Self {
        Self {
            state_fields: BufferStateFieldUpdatePolicy::Update,
            accessible_start: AccessibleStartUpdatePolicy::Preserve,
            point_at_insertion: InsertPointUpdatePolicy::AdvanceAtInsertion,
            shared_side_data: SharedTextSideDataPolicy::AdjustInThisBuffer,
        }
    }

    pub(in crate::buffer) fn shared_buffer(state_update: SharedBufferStateUpdate) -> Self {
        Self {
            state_fields: BufferStateFieldUpdatePolicy::from_shared_update(state_update),
            accessible_start: AccessibleStartUpdatePolicy::ShiftAfterEdit,
            point_at_insertion: InsertPointUpdatePolicy::StayBeforeInsertion,
            shared_side_data: SharedTextSideDataPolicy::AlreadyAdjustedInSharedText,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) struct DeleteSideEffectPolicy {
    pub(in crate::buffer) state_fields: BufferStateFieldUpdatePolicy,
    pub(in crate::buffer) accessible_start: AccessibleStartUpdatePolicy,
    pub(in crate::buffer) shared_side_data: SharedTextSideDataPolicy,
}

impl DeleteSideEffectPolicy {
    pub(in crate::buffer) fn current_buffer() -> Self {
        Self {
            state_fields: BufferStateFieldUpdatePolicy::Update,
            accessible_start: AccessibleStartUpdatePolicy::Preserve,
            shared_side_data: SharedTextSideDataPolicy::AdjustInThisBuffer,
        }
    }

    pub(in crate::buffer) fn shared_buffer(state_update: SharedBufferStateUpdate) -> Self {
        Self {
            state_fields: BufferStateFieldUpdatePolicy::from_shared_update(state_update),
            accessible_start: AccessibleStartUpdatePolicy::ShiftAfterEdit,
            shared_side_data: SharedTextSideDataPolicy::AlreadyAdjustedInSharedText,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::buffer) struct ReplaceSideEffectPolicy {
    pub(in crate::buffer) state_fields: BufferStateFieldUpdatePolicy,
    pub(in crate::buffer) shared_side_data: SharedTextSideDataPolicy,
}

impl ReplaceSideEffectPolicy {
    pub(in crate::buffer) fn current_buffer() -> Self {
        Self {
            state_fields: BufferStateFieldUpdatePolicy::Update,
            shared_side_data: SharedTextSideDataPolicy::AdjustInThisBuffer,
        }
    }

    pub(in crate::buffer) fn shared_buffer(state_update: SharedBufferStateUpdate) -> Self {
        Self {
            state_fields: BufferStateFieldUpdatePolicy::from_shared_update(state_update),
            shared_side_data: SharedTextSideDataPolicy::AlreadyAdjustedInSharedText,
        }
    }
}

#[cfg(test)]
#[path = "edit_transaction/tests/edit_transaction_test.rs"]
mod tests;

#[cfg(test)]
#[path = "edit_transaction/tests/casify_extent.rs"]
mod casify_extent_tests;
