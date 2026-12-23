//! Structural buffer edit pipeline.
//!
//! This module is the first source-ownership extraction toward a GNU
//! `insdel.c`-style boundary. It rehomes the existing `Buffer` edit core
//! without changing behavior.

use super::{Buffer, BufferId, BufferManager, BufferText};
use crate::buffer::edit_transaction::{
    DeletionString, InsertMarkerAdjustment, InsertMarkerPlacement, InsertTextPlan,
    MeasuredDeleteEdit, MeasuredInsertEdit, MeasuredReplaceEdit, MeasuredSameLenEdit,
    ReplaceTextPlan, SameLenModifiedStatePolicy, SameLenSubstitutionPlan, SharedTextEditMetadata,
    SharedTextEditOutcome, TranspositionAnchorPolicy, TranspositionStoragePlan,
    convert_lisp_string_for_buffer_mode,
};
#[cfg(any(test, feature = "test-support"))]
use crate::buffer::position::EmacsByteLen;
use crate::buffer::{
    CharLen, CharRange, EmacsBytePos, EmacsByteRange, TextEditRange, TextExtent, TextInsertion,
    TextReplacement, TextTransposition,
};
use neovm_value::heap_types::LispString;

/// Preserve only GNU's MODIFF, CHARS_MODIFF and SAVE_MODIFF. Actual content,
/// property and cache revisions continue to advance during physical edits.
struct PreservedModificationState<'a> {
    buffers: &'a mut BufferManager,
    text: BufferText,
    modified: i64,
    chars_modified: i64,
    saved: i64,
}

impl Drop for PreservedModificationState<'_> {
    fn drop(&mut self) {
        self.text
            .set_modification_state(self.modified, self.chars_modified, self.saved);
    }
}

impl Buffer {
    fn edit_range_at_emacs_byte_pos(&self, byte_pos: EmacsBytePos) -> TextEditRange {
        self.text.edit_range_at_emacs_byte_pos(byte_pos)
    }

    pub fn edit_range_for_emacs_byte_range(&self, byte_range: EmacsByteRange) -> TextEditRange {
        if byte_range.is_empty() {
            return self.edit_range_at_emacs_byte_pos(byte_range.start());
        }
        self.text.edit_range_for_emacs_byte_range(byte_range)
    }

    pub fn edit_range_for_char_range(&self, char_range: CharRange) -> TextEditRange {
        if char_range.is_empty() {
            let byte_pos = self.text.char_pos_to_emacs_byte_pos(char_range.start());
            return TextEditRange::empty_at(byte_pos, char_range.start());
        }
        self.text.edit_range_for_char_range(char_range)
    }

    pub fn text_transposition_for_char_ranges(
        &self,
        first: CharRange,
        second: CharRange,
    ) -> TextTransposition {
        TextTransposition::new(
            self.edit_range_for_char_range(first),
            self.edit_range_for_char_range(second),
        )
    }

    /// Insert `text` at point, advancing point past the inserted text.
    ///
    /// Markers at the insertion site move according to their `InsertionType`.
    /// Returns the measured insertion so callers can update sibling-buffer
    /// bookkeeping without re-measuring the storage-form input.
    fn insert_internal(
        &mut self,
        text: &str,
        marker_placement: InsertMarkerPlacement,
    ) -> TextInsertion {
        if text.is_empty() {
            return TextInsertion::at_anchor(self.point_anchor(), TextExtent::ZERO);
        }
        let multibyte = self.get_multibyte();
        let bytes = crate::buffer::storage_string::storage_string_to_buffer_bytes(text, multibyte);
        let plan = InsertTextPlan::for_bytes(
            &bytes,
            multibyte,
            self.point_anchor(),
            marker_placement,
            InsertMarkerAdjustment::ByInsertionType,
        );
        self.execute_insert_text_plan(&bytes, plan)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn insert(&mut self, text: &str) -> TextInsertion {
        self.insert_internal(text, InsertMarkerPlacement::AfterMarkers)
    }

    #[cfg(not(any(test, feature = "test-support")))]
    pub(in crate::buffer) fn insert(&mut self, text: &str) -> TextInsertion {
        self.insert_internal(text, InsertMarkerPlacement::AfterMarkers)
    }

    pub(crate) fn insert_before_markers(&mut self, text: &str) -> TextInsertion {
        self.insert_internal(text, InsertMarkerPlacement::BeforeMarkers)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn insert_lisp_string(&mut self, text: &LispString) -> TextInsertion {
        self.insert_lisp_string_storage(text)
    }

    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) fn insert_lisp_string(&mut self, text: &LispString) -> TextInsertion {
        self.insert_lisp_string_storage(text)
    }

    fn insert_lisp_string_storage(&mut self, text: &LispString) -> TextInsertion {
        self.insert_lisp_string_full(
            text,
            InsertMarkerPlacement::AfterMarkers,
            InsertMarkerAdjustment::ByInsertionType,
        )
    }

    pub(crate) fn insert_lisp_string_before_markers(&mut self, text: &LispString) -> TextInsertion {
        self.insert_lisp_string_full(
            text,
            InsertMarkerPlacement::BeforeMarkers,
            InsertMarkerAdjustment::ByInsertionType,
        )
    }

    /// GNU-equivalent replace path: insert `text` at point but do NOT
    /// advance markers exactly at the insertion site even if their
    /// `insertion_type` is true. This matches GNU
    /// `adjust_markers_for_replace` (insdel.c:341), where markers at
    /// `from_byte` stay put regardless of insertion_type.
    pub(crate) fn insert_lisp_string_for_replace(&mut self, text: &LispString) -> TextInsertion {
        self.insert_lisp_string_full(
            text,
            InsertMarkerPlacement::AfterMarkers,
            InsertMarkerAdjustment::StrictAfter,
        )
    }

    /// Insert pre-measured Emacs bytes (already in this buffer's multibyte
    /// encoding) at point without allocating a temporary `LispString` or
    /// rescanning character boundaries.
    pub(in crate::buffer) fn insert_measured_emacs_bytes_full(
        &mut self,
        bytes: &[u8],
        char_len: CharLen,
        marker_placement: InsertMarkerPlacement,
        marker_adjustment: InsertMarkerAdjustment,
    ) -> TextInsertion {
        if bytes.is_empty() {
            return TextInsertion::at_anchor(self.point_anchor(), TextExtent::ZERO);
        }
        let multibyte = self.get_multibyte();
        let plan = InsertTextPlan::for_measured_bytes(
            bytes,
            char_len,
            multibyte,
            self.point_anchor(),
            marker_placement,
            marker_adjustment,
        );
        self.execute_insert_text_plan(bytes, plan)
    }

    fn insert_lisp_string_full(
        &mut self,
        text: &LispString,
        marker_placement: InsertMarkerPlacement,
        marker_adjustment: InsertMarkerAdjustment,
    ) -> TextInsertion {
        // GNU `insert_from_string_1` (src/insdel.c:1053) copies from the
        // string's own payload when no conversion is owed, so take that shape:
        // measure from the header and hand storage the source bytes. Only a
        // real unibyte/multibyte conversion mints bytes, and the local that
        // owns them lives across the call.
        let multibyte = self.get_multibyte();
        if text.is_multibyte() == multibyte {
            let plan = InsertTextPlan::for_lisp_string(
                text,
                self.point_anchor(),
                marker_placement,
                marker_adjustment,
            );
            return self.execute_insert_text_plan(text.as_bytes(), plan);
        }
        let converted = convert_lisp_string_for_buffer_mode(text, multibyte);
        let plan = InsertTextPlan::for_lisp_string(
            &converted,
            self.point_anchor(),
            marker_placement,
            marker_adjustment,
        );
        self.execute_insert_text_plan(converted.as_bytes(), plan)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn replace_emacs_byte_range_lisp_string(
        &mut self,
        byte_range: EmacsByteRange,
        text: &LispString,
    ) -> TextReplacement {
        self.replace_emacs_byte_range_lisp_string_storage(byte_range, text)
    }

    #[cfg(not(any(test, feature = "test-support")))]
    pub(in crate::buffer) fn replace_emacs_byte_range_lisp_string(
        &mut self,
        byte_range: EmacsByteRange,
        text: &LispString,
    ) -> TextReplacement {
        self.replace_emacs_byte_range_lisp_string_storage(byte_range, text)
    }

    fn replace_emacs_byte_range_lisp_string_storage(
        &mut self,
        byte_range: EmacsByteRange,
        text: &LispString,
    ) -> TextReplacement {
        if byte_range.start() > byte_range.end() {
            return TextReplacement::default();
        }
        let old_range = self.edit_range_for_emacs_byte_range(byte_range);
        self.replace_measured_region_lisp_string(old_range, text)
    }

    pub(crate) fn replace_measured_region_lisp_string(
        &mut self,
        old_range: TextEditRange,
        text: &LispString,
    ) -> TextReplacement {
        let plan = ReplaceTextPlan::from_lisp_string(old_range, text, self.get_multibyte());
        self.execute_replace_text_plan(plan)
    }

    fn replace_measured_region_lisp_string_edit(
        &mut self,
        old_range: TextEditRange,
        text: &LispString,
    ) -> MeasuredReplaceEdit {
        MeasuredReplaceEdit::new(self.replace_measured_region_lisp_string(old_range, text))
    }

    fn replace_measured_region_identity_edit(
        &mut self,
        old_range: TextEditRange,
    ) -> MeasuredReplaceEdit {
        MeasuredReplaceEdit::new(self.execute_identity_replace_text_range(old_range))
    }

    /// Delete an Emacs-byte range.
    ///
    /// Adjusts point, mark, markers, and the narrowing boundary.
    #[cfg(any(test, feature = "test-support"))]
    pub fn delete_emacs_byte_range(&mut self, byte_range: EmacsByteRange) -> TextEditRange {
        self.delete_emacs_byte_range_storage(byte_range)
    }

    #[cfg(not(any(test, feature = "test-support")))]
    pub(in crate::buffer) fn delete_emacs_byte_range(
        &mut self,
        byte_range: EmacsByteRange,
    ) -> TextEditRange {
        self.delete_emacs_byte_range_storage(byte_range)
    }

    fn delete_emacs_byte_range_storage(&mut self, byte_range: EmacsByteRange) -> TextEditRange {
        if byte_range.is_empty() {
            return TextEditRange::default();
        }
        let range = self.edit_range_for_emacs_byte_range(byte_range);
        self.delete_measured_region(range)
    }

    pub(crate) fn delete_measured_region(&mut self, range: TextEditRange) -> TextEditRange {
        if range.is_empty() {
            return TextEditRange::default();
        }
        let plan = self.delete_text_plan_for_range(range);
        self.execute_delete_text_plan(plan)
    }

    fn delete_measured_region_edit(&mut self, range: TextEditRange) -> MeasuredDeleteEdit {
        MeasuredDeleteEdit::new(self.delete_measured_region(range))
    }

    /// Delete a measured range and return the deleted text with its
    /// properties -- GNU `del_range_1 (..., ret_string = true)`: the one
    /// string that is recorded for undo (when enabled) and handed back.
    pub(in crate::buffer) fn delete_and_extract_measured_region(
        &mut self,
        range: TextEditRange,
    ) -> (MeasuredDeleteEdit, LispString) {
        let plan = self.delete_text_plan_for_range_extracting(range, DeletionString::Wanted);
        let (edit_range, text) = self.execute_delete_text_plan_extracting(plan);
        (
            MeasuredDeleteEdit::new(edit_range),
            text.expect("DeletionString::Wanted always builds the deleted text"),
        )
    }

    /// Replace every occurrence of `from_code` with the Emacs-encoded
    /// bytes in `to_bytes` in the measured range.
    ///
    /// The replacement is performed in place, so callers must ensure the
    /// matched character's Emacs-byte length equals `to_bytes.len()`.
    pub(crate) fn subst_char_in_region(
        &mut self,
        range: TextEditRange,
        modified_range: TextEditRange,
        from_code: u32,
        to_bytes: &[u8],
        noundo: bool,
    ) -> bool {
        let edit = MeasuredSameLenEdit::new(range, modified_range);
        if edit.is_empty() {
            return false;
        }

        let mut region_bytes = Vec::with_capacity(range.byte_len().get());
        self.text
            .copy_emacs_byte_range_to(range.byte_range(), &mut region_bytes);
        let Some(plan) = SameLenSubstitutionPlan::new(
            range,
            &region_bytes,
            self.get_multibyte(),
            from_code,
            to_bytes,
        ) else {
            return false;
        };

        self.execute_same_len_substitution_plan(range, modified_range, &region_bytes, plan, noundo);
        true
    }

    pub(crate) fn subst_char_changed_range(
        &self,
        range: TextEditRange,
        from_code: u32,
        to_bytes: &[u8],
    ) -> Option<TextEditRange> {
        if range.byte_range().is_empty() {
            return None;
        }

        let mut region_bytes = Vec::with_capacity(range.byte_len().get());
        self.text
            .copy_emacs_byte_range_to(range.byte_range(), &mut region_bytes);

        SameLenSubstitutionPlan::new(
            range,
            &region_bytes,
            self.get_multibyte(),
            from_code,
            to_bytes,
        )
        .map(|plan| plan.first_to_last_changed_range())
    }

    /// GNU `Ftranspose_regions` core: swap two non-overlapping current-buffer
    /// regions without changing buffer size.  Text movement is byte-based,
    /// while property and marker movement follows GNU's character positions.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn transpose_regions(
        &mut self,
        transposition: TextTransposition,
        anchor_policy: TranspositionAnchorPolicy,
    ) {
        let first = transposition.first();
        let second = transposition.second();
        let mut region1 = Vec::with_capacity(first.byte_len().get());
        let mut mid = Vec::with_capacity(transposition.middle_byte_range().len().get());
        let mut region2 = Vec::with_capacity(second.byte_len().get());
        self.text
            .copy_emacs_byte_range_to(first.byte_range(), &mut region1);
        self.text
            .copy_emacs_byte_range_to(transposition.middle_byte_range(), &mut mid);
        self.text
            .copy_emacs_byte_range_to(second.byte_range(), &mut region2);

        let plan = TranspositionStoragePlan::new(transposition, &region1, &mid, &region2);
        self.execute_transposition_storage_plan(plan, anchor_policy);
    }
}

/// Structural text mutation entry points for buffers and indirect-buffer
/// siblings. This is the closest Rust ownership boundary to GNU `insdel.c`.
impl BufferManager {
    /// GNU `insert_from_gap_1`: temporarily expose raw bytes in an empty,
    /// unibyte buffer without recording an edit or moving markers/overlays.
    /// Only this view's accessible end grows; the physical text and its cache
    /// revisions are shared, while sibling views retain their restrictions.
    pub fn expose_empty_unibyte_buffer_bytes(&mut self, id: BufferId, bytes: &[u8]) -> Option<()> {
        let buffer = self.get_mut(id)?;
        if buffer.get_multibyte() || !buffer.is_text_empty() {
            return None;
        }
        let extent = TextExtent::from_emacs_bytes(bytes, false);
        buffer
            .text
            .insert_measured_emacs_bytes(EmacsBytePos::ZERO, bytes, extent);
        buffer.widen();
        Some(())
    }

    /// Perform native bookkeeping without changing GNU's MODIFF, CHARS_MODIFF
    /// or SAVE_MODIFF. The mutable manager borrow keeps evaluator callbacks outside
    /// this scope. A private guard restores the same text owner even on panic;
    /// this never rewinds the independent content/property cache revisions.
    pub fn with_preserved_modification_state<R>(
        &mut self,
        id: BufferId,
        operation: impl FnOnce(&mut Self) -> R,
    ) -> Option<R> {
        let buffer = self.get(id)?;
        let text = buffer.text.shared_clone();
        let modified = buffer.modified_tick();
        let chars_modified = buffer.chars_modified_tick();
        let saved = buffer.save_modified_tick();
        let guard = PreservedModificationState {
            buffers: self,
            text,
            modified,
            chars_modified,
            saved,
        };
        Some(operation(&mut *guard.buffers))
    }

    /// Acquire an exclusive live physical edit lease. Numeric character
    /// bounds may lie outside narrowing, but must fit the actual text.
    /// Returns None for a missing buffer, inverted range, or end beyond text.
    /// No Lisp callback runs here or while the lease is held. Production
    /// edits lease a range their preparation measured
    /// ([`Self::prepare_measured_buffer_edit`]).
    #[cfg(test)]
    pub(crate) fn prepare_buffer_edit(
        &mut self,
        id: BufferId,
        chars: CharRange,
    ) -> Option<crate::buffer::edit_transaction::PreparedBufferEdit<'_>> {
        crate::buffer::edit_transaction::PreparedBufferEdit::new(self, id, chars)
    }

    /// Lease a range measured at `measured_at`, reusing the measurement
    /// while the text is unchanged (see `PreparedBufferEdit::measured`).
    #[inline]
    pub(crate) fn prepare_measured_buffer_edit(
        &mut self,
        range: TextEditRange,
        measured_at: crate::buffer::edit_transaction::TextMeasurement,
    ) -> Option<crate::buffer::edit_transaction::PreparedBufferEdit<'_>> {
        crate::buffer::edit_transaction::PreparedBufferEdit::measured(
            self,
            measured_at.buffer(),
            range,
            measured_at,
        )
    }

    pub fn edit_range_for_buffer_emacs_byte_range(
        &self,
        id: BufferId,
        byte_range: EmacsByteRange,
    ) -> Option<TextEditRange> {
        self.buffers
            .get(&id)
            .map(|buf| buf.edit_range_for_emacs_byte_range(byte_range))
    }

    #[cfg(test)]
    pub(crate) fn edit_range_for_buffer_char_range(
        &self,
        id: BufferId,
        char_range: CharRange,
    ) -> Option<TextEditRange> {
        self.buffers
            .get(&id)
            .map(|buf| buf.edit_range_for_char_range(char_range))
    }

    pub(in crate::buffer) fn insert_into_buffer_raw(
        &mut self,
        id: BufferId,
        text: &str,
    ) -> Option<()> {
        if text.is_empty() {
            return Some(());
        }
        self.execute_shared_text_edit(id, |buffer| {
            let insertion = buffer.insert(text);
            let edit = MeasuredInsertEdit::by_insertion_type(
                insertion,
                InsertMarkerPlacement::AfterMarkers,
            );
            Some(SharedTextEditOutcome::edited(
                (),
                SharedTextEditMetadata::Insert(edit),
            ))
        })
    }

    /// Storage insert for `permit.buffer_id()`. The permit names the buffer
    /// current after before-change, or the destination a named edit re-selected.
    /// Callers outside this crate reach it through `ModificationLease`.
    pub(crate) fn insert_lisp_string_into_buffer(
        &mut self,
        permit: &crate::buffer::ModificationPermit,
        text: &LispString,
    ) -> Option<()> {
        self.insert_lisp_string_into_buffer_raw(permit.buffer_id(), text)
    }

    pub(in crate::buffer) fn insert_lisp_string_into_buffer_raw(
        &mut self,
        id: BufferId,
        text: &LispString,
    ) -> Option<()> {
        self.insert_lisp_string_into_buffer_full(id, text, InsertMarkerAdjustment::ByInsertionType)
    }

    fn insert_lisp_string_into_buffer_full(
        &mut self,
        id: BufferId,
        text: &LispString,
        marker_adjustment: InsertMarkerAdjustment,
    ) -> Option<()> {
        if text.is_empty() {
            return Some(());
        }
        self.execute_shared_text_edit(id, |buffer| {
            let insertion = if marker_adjustment == InsertMarkerAdjustment::StrictAfter {
                buffer.insert_lisp_string_for_replace(text)
            } else {
                buffer.insert_lisp_string(text)
            };
            let edit = MeasuredInsertEdit::new(
                insertion,
                InsertMarkerPlacement::AfterMarkers,
                marker_adjustment,
            );
            Some(SharedTextEditOutcome::edited(
                (),
                SharedTextEditMetadata::Insert(edit),
            ))
        })
    }

    pub(in crate::buffer) fn insert_into_buffer_before_markers_raw(
        &mut self,
        id: BufferId,
        text: &str,
    ) -> Option<()> {
        if text.is_empty() {
            return Some(());
        }
        self.execute_shared_text_edit(id, |buffer| {
            let insertion = buffer.insert_before_markers(text);
            let edit = MeasuredInsertEdit::by_insertion_type(
                insertion,
                InsertMarkerPlacement::BeforeMarkers,
            );
            Some(SharedTextEditOutcome::edited(
                (),
                SharedTextEditMetadata::Insert(edit),
            ))
        })
    }

    /// Storage insert of pre-measured Emacs bytes (already in the permit
    /// buffer's multibyte encoding) for `permit.buffer_id()`.
    ///
    /// Mirrors GNU `insert` taking raw `(const char *, ptrdiff_t)` bytes
    /// directly without cloning into a temporary `LispString`.
    pub(crate) fn insert_measured_emacs_bytes_into_buffer(
        &mut self,
        permit: &crate::buffer::ModificationPermit,
        bytes: &[u8],
        char_len: CharLen,
    ) -> Option<()> {
        self.insert_measured_emacs_bytes_into_buffer_with_placement(
            permit,
            bytes,
            char_len,
            InsertMarkerPlacement::AfterMarkers,
        )
    }

    /// Storage insert of pre-measured Emacs bytes before markers at point for
    /// `permit.buffer_id()`, mirroring GNU `insert_before_markers`.
    pub(crate) fn insert_measured_emacs_bytes_into_buffer_before_markers(
        &mut self,
        permit: &crate::buffer::ModificationPermit,
        bytes: &[u8],
        char_len: CharLen,
    ) -> Option<()> {
        self.insert_measured_emacs_bytes_into_buffer_with_placement(
            permit,
            bytes,
            char_len,
            InsertMarkerPlacement::BeforeMarkers,
        )
    }

    fn insert_measured_emacs_bytes_into_buffer_with_placement(
        &mut self,
        permit: &crate::buffer::ModificationPermit,
        bytes: &[u8],
        char_len: CharLen,
        marker_placement: InsertMarkerPlacement,
    ) -> Option<()> {
        if bytes.is_empty() {
            return Some(());
        }
        self.execute_shared_text_edit(permit.buffer_id(), |buffer| {
            let insertion = buffer.insert_measured_emacs_bytes_full(
                bytes,
                char_len,
                marker_placement,
                InsertMarkerAdjustment::ByInsertionType,
            );
            let edit = MeasuredInsertEdit::by_insertion_type(insertion, marker_placement);
            Some(SharedTextEditOutcome::edited(
                (),
                SharedTextEditMetadata::Insert(edit),
            ))
        })
    }

    pub(crate) fn insert_lisp_string_into_buffer_before_markers(
        &mut self,
        permit: &crate::buffer::ModificationPermit,
        text: &LispString,
    ) -> Option<()> {
        self.insert_lisp_string_into_buffer_before_markers_raw(permit.buffer_id(), text)
    }

    pub(in crate::buffer) fn insert_lisp_string_into_buffer_before_markers_raw(
        &mut self,
        id: BufferId,
        text: &LispString,
    ) -> Option<()> {
        if text.is_empty() {
            return Some(());
        }
        self.execute_shared_text_edit(id, |buffer| {
            let insertion = buffer.insert_lisp_string_before_markers(text);
            let edit = MeasuredInsertEdit::by_insertion_type(
                insertion,
                InsertMarkerPlacement::BeforeMarkers,
            );
            Some(SharedTextEditOutcome::edited(
                (),
                SharedTextEditMetadata::Insert(edit),
            ))
        })
    }

    pub(in crate::buffer) fn delete_buffer_emacs_byte_range_raw(
        &mut self,
        id: BufferId,
        byte_range: EmacsByteRange,
    ) -> Option<()> {
        if byte_range.is_empty() {
            return Some(());
        }
        let range = self.edit_range_for_buffer_emacs_byte_range(id, byte_range)?;
        self.delete_buffer_measured_region_raw(id, range)
    }

    #[cfg(test)]
    pub(crate) fn delete_buffer_char_range(
        &mut self,
        id: BufferId,
        char_range: CharRange,
    ) -> Option<()> {
        if char_range.is_empty() {
            return Some(());
        }
        let range = self.edit_range_for_buffer_char_range(id, char_range)?;
        self.delete_buffer_measured_region_raw(id, range)
    }

    pub(in crate::buffer) fn delete_buffer_measured_region_raw(
        &mut self,
        id: BufferId,
        range: TextEditRange,
    ) -> Option<()> {
        if range.is_empty() {
            return Some(());
        }

        self.execute_shared_text_edit(id, |buffer| {
            let edit = buffer.delete_measured_region_edit(range);
            Some(SharedTextEditOutcome::edited(
                (),
                SharedTextEditMetadata::Delete(edit),
            ))
        })
    }

    /// `delete-and-extract-region`'s core: delete `range` from buffer `id`
    /// and return the deleted text (GNU `del_range_1` with `ret_string`);
    /// `None` for an empty range or a missing buffer.
    pub(crate) fn delete_and_extract_buffer_measured_region(
        &mut self,
        id: BufferId,
        range: TextEditRange,
    ) -> Option<LispString> {
        if range.is_empty() {
            return None;
        }

        self.execute_shared_text_edit(id, |buffer| {
            let (edit, text) = buffer.delete_and_extract_measured_region(range);
            Some(SharedTextEditOutcome::edited(
                text,
                SharedTextEditMetadata::Delete(edit),
            ))
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn replace_buffer_region_lisp_string(
        &mut self,
        id: BufferId,
        start: usize,
        end: usize,
        text: &LispString,
    ) -> Option<()> {
        if start > end {
            return None;
        }
        self.replace_buffer_emacs_byte_range_lisp_string_raw(
            id,
            EmacsByteRange::from_start_len(
                EmacsBytePos::new(start),
                EmacsByteLen::new(end - start),
            ),
            text,
        )
    }

    pub(in crate::buffer) fn replace_buffer_emacs_byte_range_lisp_string_raw(
        &mut self,
        id: BufferId,
        byte_range: EmacsByteRange,
        text: &LispString,
    ) -> Option<()> {
        if byte_range.start() > byte_range.end() {
            return None;
        }
        let range = self.edit_range_for_buffer_emacs_byte_range(id, byte_range)?;
        self.replace_buffer_measured_region_lisp_string_raw(id, range, text)
            .map(|_| ())
    }

    pub(in crate::buffer) fn replace_buffer_measured_region_lisp_string_raw(
        &mut self,
        id: BufferId,
        range: TextEditRange,
        text: &LispString,
    ) -> Option<TextExtent> {
        // GNU: `if (nbytes_del <= 0 && inschars == 0) return;` (insdel.c:1521).
        if range.is_empty() && text.is_empty() {
            return Some(TextExtent::ZERO);
        }

        // Every other shape, including an empty old range, is one
        // `replace_range`.  There is deliberately no insert-only branch here:
        // the sibling metadata for a replacement already delegates an empty
        // old range to the insertion behaviour it shares with GNU
        // (`adjust_markers_for_replace_range` and
        // `adjust_for_replace_at_emacs_byte_pos` both dispatch on
        // `old_len.is_empty()`), so a separate insert path would buy nothing
        // and could only reintroduce the missing-deletion bug of
        // DIVERGENCES.md 47.
        self.execute_shared_text_edit(id, |buffer| {
            let edit = buffer.replace_measured_region_lisp_string_edit(range, text);
            Some(SharedTextEditOutcome::edited(
                edit.new_extent(),
                SharedTextEditMetadata::Replace(edit),
            ))
        })
    }

    pub(in crate::buffer) fn replace_buffer_measured_region_identity_raw(
        &mut self,
        id: BufferId,
        range: TextEditRange,
    ) -> Option<TextExtent> {
        if range.is_empty() {
            return Some(TextExtent::ZERO);
        }
        self.execute_shared_text_edit(id, |buffer| {
            let edit = buffer.replace_measured_region_identity_edit(range);
            Some(SharedTextEditOutcome::edited(
                edit.new_extent(),
                SharedTextEditMetadata::Replace(edit),
            ))
        })
    }

    /// Insert `text` into the buffer the permit names.
    pub fn insert_text(
        &mut self,
        permit: &crate::buffer::ModificationPermit,
        text: &str,
    ) -> Option<()> {
        self.insert_into_buffer_raw(permit.buffer_id(), text)
    }

    /// Insert `text` before markers in the buffer the permit names.
    pub fn insert_text_before_markers(
        &mut self,
        permit: &crate::buffer::ModificationPermit,
        text: &str,
    ) -> Option<()> {
        self.insert_into_buffer_before_markers_raw(permit.buffer_id(), text)
    }

    /// Delete an Emacs byte range in the buffer the permit names.
    pub fn delete_emacs_bytes(
        &mut self,
        permit: &crate::buffer::ModificationPermit,
        byte_range: EmacsByteRange,
    ) -> Option<()> {
        self.delete_buffer_emacs_byte_range_raw(permit.buffer_id(), byte_range)
    }

    /// Delete a measured range in the buffer the permit names.
    pub fn delete_measured(
        &mut self,
        permit: &crate::buffer::ModificationPermit,
        range: TextEditRange,
    ) -> Option<()> {
        self.delete_buffer_measured_region_raw(permit.buffer_id(), range)
    }

    /// Replace an Emacs byte range in the buffer the permit names.
    pub fn replace_emacs_bytes(
        &mut self,
        permit: &crate::buffer::ModificationPermit,
        byte_range: EmacsByteRange,
        text: &LispString,
    ) -> Option<()> {
        self.replace_buffer_emacs_byte_range_lisp_string_raw(permit.buffer_id(), byte_range, text)
    }

    /// Replace a measured range in the buffer the permit names.
    pub fn replace_measured(
        &mut self,
        permit: &crate::buffer::ModificationPermit,
        range: TextEditRange,
        text: &LispString,
    ) -> Option<TextExtent> {
        self.replace_buffer_measured_region_lisp_string_raw(permit.buffer_id(), range, text)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn insert_into_buffer(&mut self, id: BufferId, text: &str) -> Option<()> {
        let permit = crate::buffer::ModificationPermit::fixture(id);
        self.insert_text(&permit, text)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn insert_lisp_string_into_buffer_for_fixture(
        &mut self,
        id: BufferId,
        text: &LispString,
    ) -> Option<()> {
        let permit = crate::buffer::ModificationPermit::fixture(id);
        self.insert_lisp_string_into_buffer(&permit, text)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn insert_into_buffer_before_markers(&mut self, id: BufferId, text: &str) -> Option<()> {
        let permit = crate::buffer::ModificationPermit::fixture(id);
        self.insert_text_before_markers(&permit, text)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn insert_lisp_string_into_buffer_before_markers_for_fixture(
        &mut self,
        id: BufferId,
        text: &LispString,
    ) -> Option<()> {
        let permit = crate::buffer::ModificationPermit::fixture(id);
        self.insert_lisp_string_into_buffer_before_markers(&permit, text)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn delete_buffer_emacs_byte_range(
        &mut self,
        id: BufferId,
        byte_range: EmacsByteRange,
    ) -> Option<()> {
        let permit = crate::buffer::ModificationPermit::fixture(id);
        self.delete_emacs_bytes(&permit, byte_range)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn delete_buffer_measured_region(
        &mut self,
        id: BufferId,
        range: TextEditRange,
    ) -> Option<()> {
        let permit = crate::buffer::ModificationPermit::fixture(id);
        self.delete_measured(&permit, range)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn replace_buffer_emacs_byte_range_lisp_string(
        &mut self,
        id: BufferId,
        byte_range: EmacsByteRange,
        text: &LispString,
    ) -> Option<()> {
        let permit = crate::buffer::ModificationPermit::fixture(id);
        self.replace_emacs_bytes(&permit, byte_range, text)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn replace_buffer_measured_region_lisp_string(
        &mut self,
        id: BufferId,
        range: TextEditRange,
        text: &LispString,
    ) -> Option<TextExtent> {
        let permit = crate::buffer::ModificationPermit::fixture(id);
        self.replace_measured(&permit, range, text)
    }

    /// Case replacement with the per-character growth retained by the casing
    /// transducer. Expansion offsets are in the original region's characters.
    #[doc(hidden)]
    pub fn casify_replace_buffer_region_with_expansions(
        &mut self,
        permit: &crate::buffer::ModificationPermit,
        byte_range: EmacsByteRange,
        text: &LispString,
        expansions: &[crate::buffer::CasifyExpansion],
        storage_shape: crate::buffer::CasifyStorageShape,
        properties: &crate::buffer::text_props::CasingPropertyMode<'_>,
    ) -> Result<(), neovm_value::error::Flow> {
        let missing = || {
            neovm_value::error::signal(
                neovm_value::error::LispCondition::Error,
                vec![neovm_value::value::Value::string("No current buffer")],
            )
        };
        let id = permit.buffer_id();
        if byte_range.start() >= byte_range.end() {
            return Err(missing());
        }
        let range = self
            .edit_range_for_buffer_emacs_byte_range(id, byte_range)
            .ok_or_else(missing)?;
        if range.is_empty() {
            return Err(missing());
        }
        let multibyte = self.get(id).ok_or_else(missing)?.get_multibyte();
        let plan = ReplaceTextPlan::from_lisp_string(range, text, multibyte);
        self.execute_shared_casify_edit(id, plan, expansions, storage_shape, properties)
    }

    pub(crate) fn subst_char_in_buffer_region(
        &mut self,
        id: BufferId,
        range: TextEditRange,
        modified_range: TextEditRange,
        from_code: u32,
        to_bytes: &[u8],
        noundo: bool,
    ) -> Option<bool> {
        if range.byte_range().is_empty() {
            return Some(false);
        }

        let edit = MeasuredSameLenEdit::new(range, modified_range);
        self.execute_shared_text_edit(id, |buffer| {
            let changed =
                buffer.subst_char_in_region(range, modified_range, from_code, to_bytes, noundo);
            if !changed {
                return Some(SharedTextEditOutcome::no_edit(false));
            }
            Some(SharedTextEditOutcome::edited(
                true,
                SharedTextEditMetadata::SameLen {
                    edit,
                    modified_state: SameLenModifiedStatePolicy::RecordChange,
                },
            ))
        })
    }

    pub fn transpose_buffer_regions(
        &mut self,
        permit: &crate::buffer::ModificationPermit,
        transposition: TextTransposition,
        anchor_policy: TranspositionAnchorPolicy,
    ) -> Option<()> {
        let id = permit.buffer_id();
        self.execute_shared_text_edit(id, |buffer| {
            buffer.transpose_regions(transposition, anchor_policy);
            let edit = MeasuredSameLenEdit::covering(transposition.span_edit_range());
            Some(SharedTextEditOutcome::edited(
                (),
                SharedTextEditMetadata::Transposition {
                    edit,
                    transposition,
                    anchor_policy,
                    modified_state: SameLenModifiedStatePolicy::RecordChange,
                },
            ))
        })
    }
}
