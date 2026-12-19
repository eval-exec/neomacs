use crate::coords::layout_i64_char_pos_to_lisp_char_pos;
use crate::display_item::DisplaySourcePosition;
use crate::display_row::builder::{
    DisplayRowGlyphSlot, DisplayRowGlyphSlotGrouping, DisplayRowPosition,
};
use neovm_core::buffer::LispCharPos1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TextRowOutput {
    row: usize,
    row_y: f32,
    glyph_y: f32,
    height: f32,
    default_height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TextOutputSpan {
    buffer_pos: LispCharPos1,
    row: usize,
    row_y: f32,
    glyph_y: f32,
    height: f32,
    start: DisplayRowPosition,
    end: DisplayRowPosition,
    grouping: DisplayRowGlyphSlotGrouping,
    display_string_charpos: Option<u32>,
}

impl TextRowOutput {
    pub(crate) fn new(row: usize, row_y: f32, glyph_y: f32, height: f32) -> Self {
        Self {
            row,
            row_y,
            glyph_y,
            height,
            default_height: height,
        }
    }

    pub(crate) fn with_default_height(mut self, default_height: f32) -> Self {
        self.default_height = default_height;
        self
    }

    pub(crate) fn row(self) -> usize {
        self.row
    }

    pub(crate) fn row_y(self) -> f32 {
        self.row_y
    }

    pub(crate) fn glyph_y(self) -> f32 {
        self.glyph_y
    }

    pub(crate) fn height(self) -> f32 {
        self.height
    }

    pub(crate) fn default_height(self) -> f32 {
        self.default_height
    }

    fn span_for_buffer_slot(self, slot: &DisplayRowGlyphSlot) -> Option<TextOutputSpan> {
        if slot.is_left_hscroll_hidden() {
            return None;
        }
        let DisplaySourcePosition::Buffer { char_pos, .. } = slot.source() else {
            return None;
        };
        Some(TextOutputSpan::with_grouping(
            layout_i64_char_pos_to_lisp_char_pos(char_pos.get() as i64),
            self.row,
            self.row_y,
            self.glyph_y,
            slot.cell_height(self.height, self.default_height),
            slot.start_position(),
            slot.end_position(),
            slot.grouping(),
            slot.display_string_charpos(),
        ))
    }

    /// Stream merged [`TextOutputSpan`]s for `slots` into `emit` without
    /// allocating an intermediate `Vec`, returning `true` if at least one span
    /// was emitted.
    pub(crate) fn for_each_source_slot_span(
        self,
        slots: &[DisplayRowGlyphSlot],
        mut emit: impl FnMut(TextOutputSpan),
    ) -> bool {
        let mut pending: Option<TextOutputSpan> = None;
        let mut emitted_any = false;
        for slot in slots {
            let Some(span) = self.span_for_buffer_slot(slot) else {
                continue;
            };
            if let Some(ref mut current) = pending {
                if current.can_merge(span) {
                    current.merge(span);
                    continue;
                }
                emit(std::mem::replace(current, span));
                emitted_any = true;
            } else {
                pending = Some(span);
            }
        }
        if let Some(last) = pending {
            emit(last);
            emitted_any = true;
        }
        emitted_any
    }

    #[cfg(test)]
    pub(crate) fn spans_for_source_slots(
        self,
        slots: &[DisplayRowGlyphSlot],
    ) -> Vec<TextOutputSpan> {
        let mut spans: Vec<TextOutputSpan> = Vec::with_capacity(slots.len());
        self.for_each_source_slot_span(slots, |span| spans.push(span));
        spans
    }
}

impl TextOutputSpan {
    #[allow(clippy::too_many_arguments)]
    fn with_grouping(
        buffer_pos: LispCharPos1,
        row: usize,
        row_y: f32,
        glyph_y: f32,
        height: f32,
        start: DisplayRowPosition,
        end: DisplayRowPosition,
        grouping: DisplayRowGlyphSlotGrouping,
        display_string_charpos: Option<u32>,
    ) -> Self {
        Self {
            buffer_pos,
            row,
            row_y,
            glyph_y,
            height,
            start,
            end,
            grouping,
            display_string_charpos,
        }
    }

    pub(crate) fn display_string_charpos(self) -> Option<u32> {
        self.display_string_charpos
    }

    pub(crate) fn buffer_pos(self) -> LispCharPos1 {
        self.buffer_pos
    }

    pub(crate) fn row(self) -> usize {
        self.row
    }

    pub(crate) fn row_y(self) -> f32 {
        self.row_y
    }

    pub(crate) fn glyph_y(self) -> f32 {
        self.glyph_y
    }

    pub(crate) fn height(self) -> f32 {
        self.height
    }

    pub(crate) fn start(self) -> DisplayRowPosition {
        self.start
    }

    pub(crate) fn end(self) -> DisplayRowPosition {
        self.end
    }

    fn can_merge(self, next: Self) -> bool {
        self.grouping == DisplayRowGlyphSlotGrouping::MergeContiguous
            && next.grouping == DisplayRowGlyphSlotGrouping::MergeContiguous
            && self.buffer_pos() == next.buffer_pos()
            && self.row() == next.row()
            && self.row_y() == next.row_y()
            && self.glyph_y() == next.glyph_y()
            && self.height() == next.height()
            && self.end() == next.start()
    }

    fn merge(&mut self, next: Self) {
        self.end = next.end();
    }
}
