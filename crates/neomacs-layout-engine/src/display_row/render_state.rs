use crate::display_item::{DisplayLineHeightPolicy, DisplayRowBreak};
use crate::display_row::builder::DisplayRowVerticalMetrics;
use crate::display_row::builder::{
    DisplayRowAppendProgress, DisplayRowAppendStatus, DisplayRowGlyphSlot, DisplayRowPosition,
    DisplayTabCoordinates, apply_display_row_source_slot_bounds,
    merge_display_row_source_slot_bounds,
};
use crate::display_row::finalizer::{RowTrailingFaceFill, RowTrailingFaceFillResult};
use crate::display_row::geometry::{
    DisplayRowGeometryState, DisplayRowMaxX, DisplayRowTextAreaOrigin,
};
use crate::display_row::hscroll_clip::DisplayRowGlyphlessAdvance;
use crate::display_source::PushedLispString;
use crate::frame_face_arena::RealizedFrameFace;
use crate::glyph_row_writer;
use neomacs_display_protocol::face::{BoxRunMembership, BoxVerticalEdges};
#[cfg(test)]
use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
use neomacs_display_protocol::glyph_matrix::{
    Glyph, GlyphArea, GlyphProvenance, GlyphRow, GlyphStringId, GlyphStringSource,
    GlyphStringSourceId,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DisplayRowOutputProgress {
    end_x: f32,
    end_col: i64,
    y: f32,
    height: f32,
    tab_coordinates: DisplayTabCoordinates,
}

impl DisplayRowOutputProgress {
    #[cfg(test)]
    pub(crate) fn new(end_x: f32, end_col: i64, y: f32, height: f32) -> Self {
        Self {
            end_x,
            end_col,
            y,
            height,
            tab_coordinates: DisplayTabCoordinates::ScreenLine,
        }
    }

    pub(crate) fn end_x(self) -> f32 {
        self.end_x
    }

    pub(crate) fn end_col(self) -> i64 {
        self.end_col
    }

    pub(crate) fn y(self) -> f32 {
        self.y
    }

    pub(crate) fn height(self) -> f32 {
        self.height
    }

    pub(crate) fn with_y(self, y: f32) -> Self {
        Self { y, ..self }
    }

    pub(crate) fn with_height(self, height: f32) -> Self {
        Self { height, ..self }
    }
}

pub(crate) struct RenderedDisplayRow {
    row: GlyphRow,
    progress: DisplayRowOutputProgress,
    source_slots: Vec<DisplayRowGlyphSlot>,
    faces: Vec<RealizedFrameFace>,
    /// Strings that the row shows for `display` properties of its source.
    pushed_strings: Vec<PushedLispString>,
}

impl RenderedDisplayRow {
    pub(crate) fn new(
        row: GlyphRow,
        progress: DisplayRowOutputProgress,
        source_slots: Vec<DisplayRowGlyphSlot>,
        faces: Vec<RealizedFrameFace>,
    ) -> Self {
        Self {
            row,
            progress,
            source_slots,
            faces,
            pushed_strings: Vec::new(),
        }
    }

    pub(crate) fn set_pushed_strings(&mut self, pushed: Vec<PushedLispString>) {
        self.pushed_strings = pushed;
    }

    pub(crate) fn take_pushed_strings(&mut self) -> Vec<PushedLispString> {
        std::mem::take(&mut self.pushed_strings)
    }

    pub(crate) fn row(&self) -> &GlyphRow {
        &self.row
    }

    /// Restore GNU's `(glyph->object, glyph->charpos)` identity after chrome
    /// formatting flattened several Lisp strings into one layout source.
    ///
    /// RESOLVE turns a string of this row and a character of it into the string
    /// and character that GNU's glyph has. A glyph it does not resolve keeps
    /// the row's own string.
    pub(crate) fn remap_string_provenance(
        &mut self,
        mut resolve: impl FnMut(GlyphStringId, usize) -> Option<(GlyphStringId, usize)>,
    ) {
        let mappings: [Vec<Option<(GlyphStringId, usize)>>; GlyphArea::COUNT] =
            std::array::from_fn(|area| {
                self.row.glyphs[area]
                    .iter()
                    .map(|glyph| {
                        let GlyphProvenance::Str { source, index } = glyph.provenance else {
                            return None;
                        };
                        resolve(self.row.string_source(source)?.string(), index)
                    })
                    .collect()
            });

        let mut tokens = rustc_hash::FxHashMap::<GlyphStringId, GlyphStringSourceId>::default();
        for area in GlyphArea::ALL {
            for (index, mapping) in mappings[area.index()].iter().enumerate() {
                let Some((string, char_index)) = *mapping else {
                    continue;
                };
                let token = match tokens.get(&string).copied() {
                    Some(token) => token,
                    None => {
                        let Some(token) =
                            self.row.push_string_source(GlyphStringSource::new(string))
                        else {
                            continue;
                        };
                        tokens.insert(string, token);
                        token
                    }
                };
                self.row.glyphs[area.index()][index].provenance =
                    GlyphProvenance::string(token, char_index);
            }
        }
    }

    pub(crate) fn progress(&self) -> DisplayRowOutputProgress {
        self.progress
    }

    pub(crate) fn source_slots(&self) -> &[DisplayRowGlyphSlot] {
        &self.source_slots
    }

    pub(crate) fn apply_source_slot_bounds_to(&self, row: &mut GlyphRow) {
        apply_display_row_source_slot_bounds(row, &self.source_slots);
    }

    pub(crate) fn materialize_output_row(
        &self,
        pixel_y: f32,
        height_px: f32,
        ascent_px: f32,
    ) -> GlyphRow {
        let mut row = self.row.clone();
        self.apply_source_slot_bounds_to(&mut row);
        // Normalize only; the bidi reorder happens once at row install
        // (window chrome via the `Complete` lifecycle, frame chrome via the
        // finalizer in `frame_chrome_display_row`).
        glyph_row_writer::normalize_external_row(&mut row);
        row.pixel_y = pixel_y;
        row.height_px = height_px;
        row.ascent_px = ascent_px;
        row
    }

    /// Consume a fresh, unpublished row at its terminal output handoff.
    ///
    /// Glyph storage and every row-local dependency table move together.
    /// Unlike retained MatrixRows this row has no presentation owner; its
    /// original fresh appearance remains unique. Face publication must finish
    /// before the caller consumes the rendered output.
    pub(crate) fn into_materialized_output_row(
        self,
        pixel_y: f32,
        height_px: f32,
        ascent_px: f32,
    ) -> GlyphRow {
        let Self {
            mut row,
            source_slots,
            faces: _faces,
            ..
        } = self;
        apply_display_row_source_slot_bounds(&mut row, &source_slots);
        glyph_row_writer::normalize_external_row(&mut row);
        row.pixel_y = pixel_y;
        row.height_px = height_px;
        row.ascent_px = ascent_px;
        row
    }

    #[cfg(test)]
    pub(crate) fn append_fragment_to_current_row(&self, row: &mut GlyphRow) -> DisplayRowPosition {
        let rendered_row = self.row();
        row.enabled = true;
        row.role = rendered_row.role;
        row.mode_line = matches!(rendered_row.role, GlyphRowRole::ModeLine);
        row.displays_text |=
            rendered_row.displays_text || !rendered_row.glyphs[GlyphArea::Text.index()].is_empty();
        row.glyphs[GlyphArea::Text.index()]
            .extend(rendered_row.glyphs[GlyphArea::Text.index()].iter().cloned());
        // Carry a fringe bitmap recorded on the fragment (e.g. an overlay
        // before-string with a `(left-fringe …)` display spec) onto the output
        // row. The first fragment to set a given side wins (GNU shows one bitmap
        // per fringe per row).
        if row.left_fringe_bitmap.is_none() {
            row.left_fringe_bitmap = rendered_row.left_fringe_bitmap;
        }
        if row.right_fringe_bitmap.is_none() {
            row.right_fringe_bitmap = rendered_row.right_fringe_bitmap;
        }
        DisplayRowVerticalMetrics::from_row(rendered_row).include_in_row(row);
        merge_display_row_source_slot_bounds(row, &self.source_slots);
        display_row_output_end_position(self.progress())
    }

    pub(crate) fn faces(&self) -> &[RealizedFrameFace] {
        &self.faces
    }

    fn last_text_glyph(&self) -> Option<&Glyph> {
        self.row.glyphs[GlyphArea::Text.index()]
            .iter()
            .rev()
            .find(|glyph| !glyph.padding)
    }

    /// The vertical box lines of a fill behind the text of this row: always
    /// the right one, and the left one unless the box of the text goes on
    /// into the fill.
    pub(crate) fn trailing_fill_box_edges(
        &self,
        fill_membership: BoxRunMembership,
    ) -> BoxVerticalEdges {
        let text_runs_on = self.last_text_glyph().is_some_and(|glyph| {
            glyph.box_vertical_edges.membership().is_boxed()
                && !glyph.box_vertical_edges.owns_right()
        });
        BoxVerticalEdges::from_ownership(!text_runs_on, true).with_membership(fill_membership)
    }

    /// GNU `display_mode_line` (src/xdisp.c:28299-28318) sets
    /// `right_box_line_p` on the last glyph of the row, whatever it shows, and
    /// widens it by the room that is left for the line.
    pub(crate) fn end_box_run_at_last_glyph(&mut self, room_px: f32) {
        if let Some(glyph) = self.row.glyphs[GlyphArea::Text.index()]
            .iter_mut()
            .rev()
            .find(|glyph| !glyph.padding)
        {
            glyph.box_vertical_edges =
                BoxVerticalEdges::from_ownership(glyph.box_vertical_edges.owns_left(), true);
            glyph.pixel_width += room_px;
            self.progress.end_x += room_px;
        }
    }

    /// Complete a rendered row with an exact synthetic trailing fill and keep
    /// its output progress consistent with the new glyph.  Source slots are
    /// deliberately unchanged: the fill has no Lisp-string or buffer source.
    pub(crate) fn apply_trailing_face_fill(
        &mut self,
        fill: RowTrailingFaceFill,
    ) -> RowTrailingFaceFillResult {
        let result = fill.apply_to(&mut self.row);
        if result == RowTrailingFaceFillResult::Appended {
            self.progress.end_x += fill.width_px();
            self.progress.end_col = self
                .progress
                .end_col
                .saturating_add(i64::from(fill.width_cols()));
        }
        result
    }

    #[cfg(test)]
    pub(crate) fn into_row(self) -> GlyphRow {
        self.row
    }

    pub(crate) fn normalize_external_row(&mut self) {
        // Normalize the freshly built logical-order row; the single bidi
        // reorder happens at install (see `RenderedDisplayRow::materialize_output_row`).
        glyph_row_writer::normalize_external_row(&mut self.row);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DisplayRowRenderStop {
    SourceExhausted,
    Clipped,
    RowBreak(DisplayRowBreak),
}

pub(crate) struct DisplayRowRenderIntoRowResult {
    resolved_row_metrics: Option<DisplayRowVerticalMetrics>,
    glyphless_advances: Vec<DisplayRowGlyphlessAdvance>,
    progress: DisplayRowOutputProgress,
    source_slots: Vec<DisplayRowGlyphSlot>,
    faces: Vec<RealizedFrameFace>,
    stop: DisplayRowRenderStop,
}

impl DisplayRowRenderIntoRowResult {
    pub(crate) fn new(
        progress: DisplayRowOutputProgress,
        source_slots: Vec<DisplayRowGlyphSlot>,
        faces: Vec<RealizedFrameFace>,
        stop: DisplayRowRenderStop,
    ) -> Self {
        Self {
            resolved_row_metrics: None,
            glyphless_advances: Vec::new(),
            progress,
            source_slots,
            faces,
            stop,
        }
    }

    /// Carry authoritative newline extents across the source-render boundary.
    pub(crate) fn with_resolved_row_metrics(
        mut self,
        metrics: Option<DisplayRowVerticalMetrics>,
    ) -> Self {
        self.resolved_row_metrics = metrics;
        self
    }

    pub(crate) fn resolved_row_metrics(&self) -> Option<DisplayRowVerticalMetrics> {
        self.resolved_row_metrics
    }

    pub(crate) fn with_glyphless_advances(
        mut self,
        advances: Vec<DisplayRowGlyphlessAdvance>,
    ) -> Self {
        self.glyphless_advances = advances;
        self
    }

    pub(crate) fn glyphless_advances(&self) -> &[DisplayRowGlyphlessAdvance] {
        &self.glyphless_advances
    }

    pub(crate) fn faces(&self) -> &[RealizedFrameFace] {
        &self.faces
    }

    #[cfg(test)]
    pub(crate) fn progress(&self) -> DisplayRowOutputProgress {
        self.progress
    }

    #[cfg(test)]
    pub(crate) fn stop(&self) -> DisplayRowRenderStop {
        self.stop
    }

    fn merge_source_slot_bounds_into(&self, row: &mut GlyphRow) {
        merge_display_row_source_slot_bounds(row, &self.source_slots);
    }

    pub(crate) fn apply_current_row_effects_to(&self, row: &mut GlyphRow) {
        self.merge_source_slot_bounds_into(row);
    }

    pub(crate) fn into_current_row_parts(
        self,
    ) -> (
        DisplayRowOutputProgress,
        Vec<DisplayRowGlyphSlot>,
        Vec<RealizedFrameFace>,
        DisplayRowRenderStop,
    ) {
        (self.progress, self.source_slots, self.faces, self.stop)
    }

    pub(crate) fn with_row(self, row: GlyphRow) -> RenderedDisplayRow {
        RenderedDisplayRow::new(row, self.progress, self.source_slots, self.faces)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayRowRenderBounds {
    start: DisplayRowPosition,
    max_x: DisplayRowMaxX,
    text_area_origin: DisplayRowTextAreaOrigin,
}

impl DisplayRowRenderBounds {
    /// Bounds for a row laid out in its own coordinates (the text area
    /// starts at 0): chrome rows, mock frames and unit tests.
    pub(crate) fn new(start: DisplayRowPosition, max_x: DisplayRowMaxX) -> Self {
        Self {
            start,
            max_x,
            text_area_origin: DisplayRowTextAreaOrigin::row_local(),
        }
    }

    /// Bounds for a row of a window whose text area starts at a
    /// frame-absolute x; the buffer text path uses this so window-local GNU
    /// rules see window-local coordinates.
    pub(crate) fn in_window_text_area(
        start: DisplayRowPosition,
        max_x: DisplayRowMaxX,
        text_area_origin: DisplayRowTextAreaOrigin,
    ) -> Self {
        Self {
            start,
            max_x,
            text_area_origin,
        }
    }

    pub(crate) fn whole_row(width_px: f32) -> Self {
        Self::new(
            DisplayRowPosition::new(0.0, 0),
            DisplayRowMaxX::Bounded(width_px.max(0.0)),
        )
    }

    pub(crate) fn unbounded_from(start: DisplayRowPosition) -> Self {
        Self::new(start, DisplayRowMaxX::Unbounded)
    }

    pub(crate) fn start(self) -> DisplayRowPosition {
        self.start
    }

    pub(crate) fn max_x(self) -> DisplayRowMaxX {
        self.max_x
    }

    pub(crate) fn text_area_origin(self) -> DisplayRowTextAreaOrigin {
        self.text_area_origin
    }
}

pub(crate) struct CurrentTextRowRenderOutcome {
    resolved_row_metrics: Option<DisplayRowVerticalMetrics>,
    stop: DisplayRowRenderStop,
    source_slots: Vec<DisplayRowGlyphSlot>,
    end: DisplayRowPosition,
    row_height_px: f32,
    row_ascent_px: f32,
}

impl CurrentTextRowRenderOutcome {
    pub(crate) fn new(
        stop: DisplayRowRenderStop,
        source_slots: Vec<DisplayRowGlyphSlot>,
        end: DisplayRowPosition,
        row_height_px: f32,
        row_ascent_px: f32,
    ) -> Self {
        Self {
            resolved_row_metrics: None,
            stop,
            source_slots,
            end,
            row_height_px,
            row_ascent_px,
        }
    }

    /// Preserve whether row extents replace, rather than only enlarge, geometry.
    pub(crate) fn with_resolved_row_metrics(
        mut self,
        metrics: Option<DisplayRowVerticalMetrics>,
    ) -> Self {
        self.resolved_row_metrics = metrics;
        self
    }

    pub(crate) fn stop(&self) -> DisplayRowRenderStop {
        self.stop
    }

    pub(crate) fn source_slots(&self) -> &[DisplayRowGlyphSlot] {
        &self.source_slots
    }

    pub(crate) fn end_position(&self) -> DisplayRowPosition {
        self.end
    }

    /// Apply authoritative newline metrics even for the default height policy.
    pub(crate) fn include_vertical_metrics(&self, geometry: &mut DisplayRowGeometryState) {
        if let Some(metrics) = self.resolved_row_metrics {
            geometry.replace_current_row_metrics(metrics.height_px(), metrics.ascent_px());
        } else if matches!(
            self.stop,
            DisplayRowRenderStop::RowBreak(row_break)
                if row_break.line_height != DisplayLineHeightPolicy::Default
        ) {
            geometry.replace_current_row_metrics(self.row_height_px, self.row_ascent_px);
        } else {
            geometry.include_glyph_vertical_metrics(self.row_height_px, self.row_ascent_px);
        }
    }

    pub(crate) fn into_append_progress(
        self,
        start: DisplayRowPosition,
    ) -> DisplayRowAppendProgress {
        display_row_append_progress_from_render_result(
            start,
            self.end,
            self.stop,
            self.source_slots,
        )
    }
}

fn display_row_append_progress_from_render_result(
    start: DisplayRowPosition,
    end: DisplayRowPosition,
    stop: DisplayRowRenderStop,
    slots: Vec<DisplayRowGlyphSlot>,
) -> DisplayRowAppendProgress {
    DisplayRowAppendProgress::from_positions(
        start,
        end,
        match stop {
            DisplayRowRenderStop::SourceExhausted => DisplayRowAppendStatus::Complete,
            DisplayRowRenderStop::Clipped => DisplayRowAppendStatus::Clipped,
            DisplayRowRenderStop::RowBreak(_) => DisplayRowAppendStatus::RowBreak,
        },
        slots,
    )
}

pub(crate) fn display_row_output_end_position(
    progress: DisplayRowOutputProgress,
) -> DisplayRowPosition {
    DisplayRowPosition::new(
        if matches!(
            progress.tab_coordinates,
            DisplayTabCoordinates::HscrolledPhysicalLine { .. }
        ) {
            progress.end_x()
        } else {
            progress.end_x().max(0.0)
        },
        usize::try_from(progress.end_col().max(0)).unwrap_or(usize::MAX),
    )
    .with_tab_coordinates(progress.tab_coordinates)
}

pub(crate) fn display_row_progress(
    end: DisplayRowPosition,
    y: f32,
    height: f32,
) -> DisplayRowOutputProgress {
    DisplayRowOutputProgress {
        end_x: if end.is_hscrolled_source() {
            end.x_px()
        } else {
            end.x_px().max(0.0)
        },
        end_col: end.col().min(i64::MAX as usize) as i64,
        y,
        height,
        tab_coordinates: end.tab_coordinates(),
    }
}

#[cfg(test)]
mod progress_tests {
    use super::*;
    use crate::display_row::builder::{DisplayPhysicalLineTabState, DisplayTabPolicy};

    #[test]
    fn hscroll_progress_round_trip_preserves_signed_pen_and_tab_domain() {
        let mut physical_line = DisplayPhysicalLineTabState::default();
        physical_line.set_hscroll_offset(24.0);
        let end =
            DisplayRowPosition::new(-24.0, 0).with_tab_coordinates(physical_line.coordinates());
        let progress = display_row_progress(end, 0.0, 16.0)
            .with_y(7.0)
            .with_height(18.0);
        assert_eq!(progress.end_x(), -24.0);
        assert_eq!(progress.y(), 7.0);
        assert_eq!(progress.height(), 18.0);
        let restored = display_row_output_end_position(progress);
        assert_eq!(restored, end);
        let advance = DisplayTabPolicy::every(8).advance_from(restored, 8.0);
        assert_eq!(advance.pixel_width, 64.0);
        assert_eq!(advance.width_cols, 8);
    }

    #[test]
    fn hscroll_progress_preserves_the_existing_screen_line_clamp() {
        let end = DisplayRowPosition::new(-24.0, 0);
        assert_eq!(display_row_progress(end, 0.0, 16.0).end_x(), 0.0);
        assert_eq!(
            display_row_output_end_position(DisplayRowOutputProgress::new(-24.0, 0, 0.0, 16.0)),
            DisplayRowPosition::new(0.0, 0),
        );
    }
}
