//! Buffer source row prelude requests.
//!
//! Converts local display policy into the line-number and prefix requests
//! emitted before ordinary buffer source items.

use crate::display_row::append_context::DisplayRowAppendSurface;
use crate::display_row::builder::DisplayRowPosition;
use crate::display_row::face_state::DisplayRowActiveFaceState;
use crate::display_row::geometry::DisplayRowGeometryState;
use crate::display_row::line_number_prefix::BufferLineNumberTextPrefixRenderRequest;
use crate::display_row::lisp_string::{BufferLinePrefixRenderRequest, DisplayRowPrefixValues};
use crate::display_row::metrics::DisplayRowFallbackMetrics;
use crate::display_row::source_render::TextRowSourceRenderState;
use crate::display_row::walk_state::{
    FaceScanCheckpoint, LineNumberFieldLayout, LineNumberRenderState,
};
use crate::display_source_progress::DisplaySourceVisualRowProgress;
use crate::frame_face_arena::FrameFaceAttempt;
use crate::types::{DisplayLineNumbersMode, WindowParams};
use neomacs_display_protocol::glyph_matrix::TextGeometryUnits;
use std::num::NonZeroU32;

/// The buffer-owned decoration emitted when a display-only source starts a
/// continuation row without advancing the logical buffer line.
///
/// GNU's display iterator runs `maybe_produce_line_number` for every glyph
/// row, including rows created by an overlay-string newline.  Keeping that
/// policy in a row-prelude request means overlay rendering does not need to
/// understand line-number modes, faces, widths, or margin glyph construction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BufferSourceContinuationRowPreludeRequest {
    line_number_prefix: BufferLineNumberTextPrefixRenderRequest,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BufferSourceRowPreludeRequestContext {
    line_number_mode: DisplayLineNumbersMode,
    line_number_current_absolute: bool,
    line_number_offset: i64,
    line_number_major_tick: i32,
    line_number_field: LineNumberFieldLayout,
    prefix_values: DisplayRowPrefixValues,
    fallback_metrics: DisplayRowFallbackMetrics,
}

impl BufferSourceContinuationRowPreludeRequest {
    pub(crate) fn render_with_source_state<FS: crate::neovm_bridge::FaceServices>(
        self,
        line_numbers: &mut LineNumberRenderState,
        source_render: &mut TextRowSourceRenderState<'_, FS>,
        face_ids: &mut FrameFaceAttempt,
        row_geometry: &mut DisplayRowGeometryState,
        face_scan: &mut FaceScanCheckpoint,
    ) {
        line_numbers.mark_continuation_row();
        self.line_number_prefix.render_pending_with_source_state(
            line_numbers,
            source_render,
            face_ids,
            row_geometry,
            face_scan,
        );
    }
}

impl BufferSourceRowPreludeRequestContext {
    /// Re-seat an ordinary or pushed source row after its structural line
    /// number has been produced and before its line-/wrap-prefix is consumed.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_canonical_graphical_hscroll<FS: crate::neovm_bridge::FaceServices>(
        self,
        source_render: &mut TextRowSourceRenderState<'_, FS>,
        progress: &mut DisplaySourceVisualRowProgress<'_>,
        row_geometry: &DisplayRowGeometryState,
        append_surface: &DisplayRowAppendSurface,
        active_face: &DisplayRowActiveFaceState,
        face_ids: &FrameFaceAttempt,
        params: &WindowParams,
        columns: NonZeroU32,
    ) {
        if source_render
            .output_emitter()
            .has_canonical_graphical_hscroll(row_geometry.row())
        {
            return;
        }
        let settings = source_render
            .output_emitter()
            .canonical_graphical_hscroll_settings();
        let (scroll_px, columns, char_width, marker) = settings.unwrap_or_else(|| {
            // Auto is resolved from canonical retained glyphs at row finish.
            // Preserve a candidate for either possible hscroll-side fringe.
            let marker = (params.left_fringe_width <= 0.0 || params.right_fringe_width <= 0.0)
                .then(|| {
                    crate::display_row::source_append::BufferSyntheticTextRenderContext::with_face_attempt(
                        append_surface,
                        active_face,
                        0.0,
                        self.fallback_metrics,
                        face_ids.clone(),
                    )
                    .hscroll_truncation_glyph(source_render, row_geometry)
                })
                .flatten();
            (
                columns.get() as f32 * params.char_width.max(1.0),
                columns.get() as usize,
                params.char_width.max(1.0),
                marker,
            )
        });
        let units = if source_render
            .measurement_mode()
            .uses_concrete_font_geometry()
        {
            TextGeometryUnits::Pixels
        } else {
            TextGeometryUnits::TerminalCells
        };
        let protected = source_render.capture_glyph_checkpoint().text_glyph_count();
        source_render
            .output_emitter()
            .begin_canonical_graphical_hscroll(
                row_geometry.row(),
                append_surface.content_x(),
                append_surface.text_area_left(),
                row_geometry.y(),
                scroll_px,
                columns,
                char_width,
                protected,
                marker,
                params.left_fringe_width,
                params.right_fringe_width,
                units,
            );
        progress.begin_canonical_hscroll(scroll_px);
    }

    pub(crate) fn new(
        line_number_mode: DisplayLineNumbersMode,
        line_number_current_absolute: bool,
        line_number_offset: i64,
        line_number_major_tick: i32,
        line_number_field: LineNumberFieldLayout,
        prefix_values: DisplayRowPrefixValues,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) -> Self {
        Self {
            line_number_mode,
            line_number_current_absolute,
            line_number_offset,
            line_number_major_tick,
            line_number_field,
            prefix_values,
            fallback_metrics,
        }
    }

    pub(crate) fn line_number_field(&self) -> LineNumberFieldLayout {
        self.line_number_field
    }

    pub(crate) fn line_number_prefix_request(self) -> BufferLineNumberTextPrefixRenderRequest {
        BufferLineNumberTextPrefixRenderRequest::new(
            self.line_number_mode,
            self.line_number_current_absolute,
            self.line_number_offset,
            self.line_number_major_tick,
            self.line_number_field,
        )
    }

    pub(crate) fn line_prefix_request<'a>(
        self,
        append_surface: &'a DisplayRowAppendSurface,
        row_geometry: &'a DisplayRowGeometryState,
        active_face_state: &'a DisplayRowActiveFaceState,
        glyph_y_offset: f32,
        position: DisplayRowPosition,
        params: &'a WindowParams,
    ) -> BufferLinePrefixRenderRequest<'a> {
        BufferLinePrefixRenderRequest::new(
            self.prefix_values,
            append_surface,
            row_geometry,
            active_face_state,
            glyph_y_offset,
            self.fallback_metrics,
            position,
            params,
        )
    }

    pub(crate) fn continuation_row_prelude(self) -> BufferSourceContinuationRowPreludeRequest {
        BufferSourceContinuationRowPreludeRequest {
            line_number_prefix: self.line_number_prefix_request(),
        }
    }

    #[cfg(test)]
    pub(crate) fn char_width(self) -> f32 {
        self.fallback_metrics.char_width()
    }

    #[cfg(test)]
    pub(crate) fn line_number_mode(self) -> DisplayLineNumbersMode {
        self.line_number_mode
    }

    #[cfg(test)]
    pub(crate) fn prefix_values(self) -> DisplayRowPrefixValues {
        self.prefix_values
    }
}
