//! Buffer text loop request builders.

use crate::buffer_source::row_lifecycle::{
    BufferSourceEndOfBufferTailRenderContext, BufferSourceHscrollSkipRenderContext,
    BufferSourceInvisibleTextRenderContext, BufferSourceLineBreakRenderContext,
    BufferSourceLineBreakRenderRequest, BufferSourceSelectiveDisplayTailRenderContext,
    BufferSourceSelectiveDisplayTailRenderRequest,
};
use crate::display_row::append_context::DisplayRowAppendSurface;
use crate::display_row::face_state::DisplayRowActiveFaceState;
use crate::display_row::geometry::{
    DisplayRowGeometryDefaults, DisplayRowLimit, DisplayRowVisibilityLimit,
};
use crate::display_row::metrics::DisplayRowFallbackMetrics;
use crate::display_row::overlay_string::BufferOverlayStringTextRowRenderContext;
use crate::display_source::DisplaySourceStepChar;
use crate::types::WindowParams;
use neomacs_display_protocol::types::Color;
use neovm_core::buffer::BufferId;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BufferSourceLoopRequestContext {
    buffer_id: BufferId,
    text_start_byte: usize,
    accessible_end: i64,
    walk_end: i64,
    read_boundary: crate::buffer_source::window_source::BufferWindowReadBoundary,
    point_charpos: i64,
    /// The position a synchronous `Position` query asks about (layout
    /// 0-based), so a walk that skips it under the hscroll can still publish
    /// where GNU's iterator would have reported it.  `None` for redisplay.
    query_target: Option<i64>,
    selective_display: i32,
    tab_width: i32,
    extra_line_spacing: f32,
    content_x: f32,
    has_prefix: bool,
    metrics: DisplayRowFallbackMetrics,
    row_visibility_limit: DisplayRowVisibilityLimit,
    row_geometry_defaults: DisplayRowGeometryDefaults,
    display_text_row_base: usize,
    max_rows: usize,
    row_limit: DisplayRowLimit,
    desired_matrix_rows: Option<usize>,
    frame_background: Color,
    /// `display-fill-column-indicator` column (buffer columns), or negative when
    /// the indicator is disabled. GNU `fill_column_indicator_column`.
    fill_column_indicator: i32,
    fill_column_indicator_char: char,
}

impl BufferSourceLoopRequestContext {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        buffer_id: BufferId,
        text_start_byte: usize,
        accessible_end: i64,
        point_charpos: i64,
        params: &WindowParams,
        content_x: f32,
        has_prefix: bool,
        metrics: DisplayRowFallbackMetrics,
        row_visibility_limit: DisplayRowVisibilityLimit,
        row_geometry_defaults: DisplayRowGeometryDefaults,
        display_text_row_base: usize,
        max_rows: usize,
        row_limit: DisplayRowLimit,
        frame_background: Color,
    ) -> Self {
        Self {
            buffer_id,
            text_start_byte,
            accessible_end,
            walk_end: accessible_end,
            read_boundary:
                crate::buffer_source::window_source::BufferWindowReadBoundary::WindowRows,
            point_charpos,
            query_target: params.query_target.map(|target| target.get()),
            selective_display: params.selective_display,
            tab_width: params.tab_width,
            extra_line_spacing: params.extra_line_spacing,
            content_x,
            has_prefix,
            metrics,
            row_visibility_limit,
            row_geometry_defaults,
            display_text_row_base,
            max_rows,
            row_limit,
            desired_matrix_rows: None,
            frame_background,
            fill_column_indicator: params.fill_column_indicator,
            fill_column_indicator_char: params.fill_column_indicator_char,
        }
    }

    pub(crate) fn with_desired_matrix_rows(mut self, rows: Option<usize>) -> Self {
        self.desired_matrix_rows = rows;
        self
    }

    pub(crate) fn glyph_matrix_capacity_exhausted(
        self,
        row: &crate::display_row::geometry::DisplayRowGeometryState,
    ) -> bool {
        self.desired_matrix_rows.is_some_and(|rows| {
            row.row().saturating_add(self.display_text_row_base) >= rows
                && row.current_row_is_visible(DisplayRowVisibilityLimit {
                    max_rows: usize::MAX,
                    ..self.row_visibility_limit
                })
        })
    }

    pub(crate) fn with_read_boundary(
        mut self,
        boundary: crate::buffer_source::window_source::BufferWindowReadBoundary,
    ) -> Self {
        self.read_boundary = boundary;
        self
    }

    pub(crate) fn with_walk_end(mut self, walk_end: i64) -> Self {
        self.walk_end = walk_end;
        self
    }

    #[inline]
    pub(crate) fn exhausted_sync_horizon(
        self,
        byte_idx: usize,
        bytes_read: usize,
        charpos: i64,
    ) -> bool {
        self.read_boundary
            .exhausts_sync_horizon(byte_idx, bytes_read, charpos, self.accessible_end)
    }

    pub(crate) fn source_acquisition_end(self) -> Option<neovm_core::buffer::CharPos0> {
        self.read_boundary.acquisition_end()
    }

    /// Whether the visible text slice can end INSIDE a physical line, i.e.
    /// whether its end is a character horizon rather than a real line end.
    /// The row and sync bounds always cut after a preserved newline, so only
    /// a character horizon makes `text.len()` an unreliable line end.
    pub(crate) fn source_is_character_horizon(self) -> bool {
        self.read_boundary.is_character_horizon()
    }

    pub(crate) fn exhausted_window_horizon(
        self,
        byte_idx: usize,
        bytes_read: usize,
        charpos: i64,
    ) -> bool {
        self.read_boundary.exhausts_window_horizon(
            byte_idx,
            bytes_read,
            charpos,
            self.accessible_end,
        )
    }

    pub(crate) fn exhausted_row_horizon(
        self,
        byte_idx: usize,
        bytes_read: usize,
        charpos: i64,
    ) -> bool {
        self.read_boundary
            .exhausts_row_horizon(byte_idx, bytes_read, charpos, self.accessible_end)
    }

    pub(crate) fn invisible_text_request<'a>(
        self,
        text: &'a [u8],
        append_surface: &'a DisplayRowAppendSurface,
        active_face_state: &'a DisplayRowActiveFaceState,
        glyph_y_offset: f32,
    ) -> BufferSourceInvisibleTextRenderContext<'a> {
        BufferSourceInvisibleTextRenderContext::new(
            text,
            self.walk_end,
            self.point_charpos,
            append_surface,
            active_face_state,
            glyph_y_offset,
            self.metrics,
        )
    }

    pub(crate) fn hscroll_skip_request<'a>(
        self,
        text: &'a [u8],
        append_surface: &'a DisplayRowAppendSurface,
        active_face_state: &'a DisplayRowActiveFaceState,
    ) -> BufferSourceHscrollSkipRenderContext<'a> {
        BufferSourceHscrollSkipRenderContext::new(
            text,
            self.tab_width,
            self.content_x,
            append_surface,
            active_face_state,
            self.metrics,
            self.point_charpos,
            self.query_target,
            self.has_prefix,
            self.row_geometry_defaults,
            self.display_text_row_base,
            self.max_rows,
            self.row_limit,
        )
    }

    pub(crate) fn selective_display_tail_request<'a>(
        self,
        source_step_char: DisplaySourceStepChar,
        text: &'a [u8],
        append_surface: &'a DisplayRowAppendSurface,
        active_face_state: &'a DisplayRowActiveFaceState,
        glyph_y_offset: f32,
    ) -> BufferSourceSelectiveDisplayTailRenderRequest<'a> {
        BufferSourceSelectiveDisplayTailRenderRequest::new(
            source_step_char,
            BufferSourceSelectiveDisplayTailRenderContext::new(
                text,
                self.text_start_byte,
                self.selective_display,
                self.tab_width,
                append_surface,
                active_face_state,
                glyph_y_offset,
                self.metrics,
                self.content_x,
                self.has_prefix,
                self.row_geometry_defaults,
                self.display_text_row_base,
                self.max_rows,
                self.row_limit,
            ),
        )
    }

    pub(crate) fn line_break_request<'a>(
        self,
        source_char: DisplaySourceStepChar,
        text: &'a [u8],
        append_surface: &'a DisplayRowAppendSurface,
        active_face_state: &'a DisplayRowActiveFaceState,
    ) -> BufferSourceLineBreakRenderRequest<'a> {
        BufferSourceLineBreakRenderRequest::new(
            source_char,
            BufferSourceLineBreakRenderContext::new(
                text,
                self.text_start_byte,
                self.selective_display,
                self.tab_width,
                active_face_state,
                self.point_charpos,
                self.metrics.row_height(),
                self.extra_line_spacing,
                self.content_x,
                self.has_prefix,
                self.row_geometry_defaults,
                self.display_text_row_base,
                self.max_rows,
                self.row_limit,
                append_surface,
                self.frame_background,
                self.fill_column_indicator,
                self.fill_column_indicator_char,
                self.metrics.char_width(),
            ),
        )
    }

    pub(crate) fn end_of_buffer_tail_request<'a>(
        self,
        byte_idx: usize,
        charpos: i64,
        overlay_context: BufferOverlayStringTextRowRenderContext<'a>,
        active_face_state: &'a DisplayRowActiveFaceState,
    ) -> BufferSourceEndOfBufferTailRenderContext<'a> {
        BufferSourceEndOfBufferTailRenderContext::new(
            byte_idx,
            charpos,
            self.accessible_end,
            self.point_charpos,
            overlay_context,
            active_face_state,
        )
        .with_walk_end(self.walk_end)
    }

    pub(crate) fn buffer_id(self) -> BufferId {
        self.buffer_id
    }

    pub(crate) fn text_start_byte(self) -> usize {
        self.text_start_byte
    }

    pub(crate) fn content_x(self) -> f32 {
        self.content_x
    }

    pub(crate) fn frame_background(self) -> Color {
        self.frame_background
    }

    pub(crate) fn char_height(self) -> f32 {
        self.metrics.row_height()
    }

    pub(crate) fn point_charpos(self) -> i64 {
        self.point_charpos
    }

    pub(crate) fn row_visibility_limit(self) -> DisplayRowVisibilityLimit {
        self.row_visibility_limit
    }

    pub(crate) fn has_prefix(self) -> bool {
        self.has_prefix
    }

    pub(crate) fn row_geometry_defaults(self) -> DisplayRowGeometryDefaults {
        self.row_geometry_defaults
    }

    pub(crate) fn display_text_row_base(self) -> usize {
        self.display_text_row_base
    }

    pub(crate) fn max_rows(self) -> usize {
        self.max_rows
    }

    pub(crate) fn row_limit(self) -> DisplayRowLimit {
        self.row_limit
    }

    pub(crate) fn selective_display(self) -> i32 {
        self.selective_display
    }

    #[cfg(test)]
    pub(crate) fn tab_width(self) -> i32 {
        self.tab_width
    }

    #[inline]
    pub(crate) fn accessible_end(self) -> i64 {
        self.accessible_end
    }
}
