//! Window-output recording and evaluator publication for Rust redisplay.
//!
//! Owned row geometry accumulates independently of evaluator state. This outer
//! layer attaches cursor state, rooted chrome strings and freshness when it
//! prepares a snapshot. Production recording is speculative; focused lifecycle
//! tests can also mirror output-cursor moves into a live window.

use neovm_core::window::display::WindowDisplayContextExt;
pub(crate) mod prepared_body;
mod restart_sync;
mod row_geometry;
pub(crate) use restart_sync::{RestartSyncDecision, RestartSyncState, SyncStateError};
mod snapshot_rows;
use neovm_core::window::DisplayFrameExt;
#[cfg(test)]
use neovm_core::window::DisplayFrameManagerExt;
use row_geometry::WindowRowGeometry;

use super::display_status_line::{
    ChromeRowRenderServices, DisplayRowOutputProgress, WindowChromeRowsRenderOutcome,
    WindowChromeRowsRenderRequest, WindowChromeRowsRenderState,
};
use crate::coords::layout_i64_char_pos_to_lisp_char_pos;
use crate::display_current_row_output::DisplayRowCurrentRowOutput;
use crate::display_cursor::{
    CursorSlotResolutionState, CursorVisualColumnResolutionRequest, ResolvedCursorCoordinatePair,
};
use crate::display_item::DisplaySourcePosition;
use crate::display_rendered_row_output_install::{
    install_measured_window_display_row, install_rendered_display_row_fragment_assets,
};
#[cfg(test)]
use crate::display_row::builder::DisplayRowAppendProgress;
use crate::display_row::builder::{
    DisplayRowGlyphCheckpoint, DisplayRowGlyphSlot, DisplayRowPosition,
};
use crate::display_row::geometry::{
    DisplayRowGeometryState, DisplayRowLimit, DisplayRowYPositions,
};
use crate::display_row::hscroll_clip::{DisplayRowGlyphlessAdvance, GraphicalHscrollRowClip};
use crate::display_row::measured_state::MeasuredDisplayRow;
use crate::display_row::special_glyphs::{
    TextWindowRightEdgeMarkers, install_text_window_right_edge_markers,
};
use crate::display_row::text_output::{TextOutputSpan, TextRowOutput};
use crate::display_row::walk_state::DisplayRowSourceStart;
use crate::display_text_output_install::{
    DisplayOutputRowStoredMetrics, DisplayOutputTextRowMetricsInstallRequest,
    DisplayOutputTextWindowBeginInstallRequest, install_output_resolved_face,
};
use crate::output::builder::DisplayOutputBuilder;
use crate::output::install_request::{
    OutputCursorInstallRequest, OutputFrameArtifactInstallRequest, OutputFrameStateInstallRequest,
    OutputRetryCheckpointRestoreRequest, OutputTextWindowDisplayRangeInstallRequest,
};
use crate::output::row_request::OutputRowLifecycleRequest;
use crate::output::window_request::OutputWindowLifecycleRequest;
use crate::types::LayoutCharPos0;
use crate::window_layout::WindowChromeMetrics;
use neomacs_display_protocol::effect_config::EffectsConfig;
use neomacs_display_protocol::frame_glyphs::{CursorStyle, DisplaySlotId, PhysCursor};
use neomacs_display_protocol::glyph_matrix::{
    CursorAnchor, CursorItemRole, Glyph, GlyphArea, GlyphRow, GlyphStringSourceId, GlyphType,
    TextGeometryUnits,
};
use neomacs_display_protocol::types::{Color, DisplayWindowId, Rect};
use neovm_core::buffer::{CharPos0, EmacsBytePos, LispCharPos1, TextPositionAnchor};
use neovm_core::emacs_core::Context;
use neovm_core::window::geometry::CellOrigin;
use neovm_core::window::{
    DisplayPointSnapshot, DisplayRowSnapshot, MatrixRow0, PresentedDisplayStringGlyph,
    PresentedMarginString, PresentedWindowChromeArea, PresentedWindowChromeString,
    PresentedWindowChromeStrings, PresentedWindowDisplayStrings, PresentedWindowRegions,
    WindowCursorKind, WindowCursorPos, WindowCursorSnapshot, WindowDisplaySnapshot,
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct RowMetricsSnapshot {
    display_row_index: usize,
    row: usize,
    pixel_y: f32,
    height: f32,
    ascent: f32,
}

impl RowMetricsSnapshot {
    pub(crate) fn new(
        display_row_index: usize,
        row: usize,
        pixel_y: f32,
        height: f32,
        ascent: f32,
    ) -> Self {
        Self {
            display_row_index,
            row,
            pixel_y,
            height,
            ascent,
        }
    }

    pub(crate) fn row(self) -> usize {
        self.row
    }

    pub(crate) fn pixel_y(self) -> f32 {
        self.pixel_y
    }

    pub(crate) fn height(self) -> f32 {
        self.height
    }

    pub(crate) fn ascent(self) -> f32 {
        self.ascent
    }
}

/// The cell a row's terminator slot is measured with.
///
/// The terminator draws no glyph of its own, so the width and height of the
/// posn it answers come from the face active at the line end -- GNU's
/// `append_space_for_newline` (src/xdisp.c:24122) appends a space in exactly
/// that face for exactly this reason, "so that there is always one glyph at
/// the end of a glyph row that the cursor can be set on".
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayRowTerminatorCell {
    width: f32,
    height: f32,
    ascent: f32,
}

impl DisplayRowTerminatorCell {
    pub(crate) fn new(width: f32, height: f32) -> Self {
        Self {
            width,
            height,
            ascent: 0.0,
        }
    }

    pub(crate) fn with_ascent(mut self, ascent: f32) -> Self {
        self.ascent = ascent;
        self
    }
}

/// A row's own end: the buffer position that owns every screen column past the
/// row's last glyph, and the cell its slot is measured with.
///
/// GNU records this inside `display_line` as `it->eol_pos = it->current.pos`
/// (src/xdisp.c:26541) at the moment `ITERATOR_AT_END_OF_LINE_P` becomes true,
/// and `find_row_edges` turns it into the row's `maxpos`
/// (src/xdisp.c:25342-25344). Measured against GNU Emacs 31.0.90, an
/// 80-column pty and the buffer "abcdef\nghijkl\n": every column from 6 to 79
/// of row 0 answers buffer position 7, the newline ending line 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayRowTerminator {
    pos: LispCharPos1,
    cell: DisplayRowTerminatorCell,
}

impl DisplayRowTerminator {
    pub(crate) fn new(pos: LispCharPos1, cell: DisplayRowTerminatorCell) -> Self {
        Self { pos, cell }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ChromeRowOutput {
    row: i64,
    y: f32,
}

impl ChromeRowOutput {
    pub(crate) fn new(row: i64, y: f32) -> Self {
        Self { row, y }
    }

    pub(crate) fn row(self) -> i64 {
        self.row
    }

    pub(crate) fn y(self) -> f32 {
        self.y
    }

    /// Re-anchor this chrome row's Y once its measured height is known (the
    /// bottom-anchored mode line moves up when it measures taller than the
    /// reserved estimate).
    pub(crate) fn with_y(self, y: f32) -> Self {
        Self { y, ..self }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ChromeRowProgress {
    output: ChromeRowOutput,
    progress: DisplayRowOutputProgress,
}

impl ChromeRowProgress {
    pub(crate) fn new(output: ChromeRowOutput, progress: DisplayRowOutputProgress) -> Self {
        Self { output, progress }
    }

    pub(crate) fn output(self) -> ChromeRowOutput {
        self.output
    }

    pub(crate) fn progress(self) -> DisplayRowOutputProgress {
        self.progress
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayTextRowMetrics {
    pub(crate) line_spacing: f32,
    pub(crate) y: f32,
    pub(crate) height: f32,
    pub(crate) ascent: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayTextRowBegin {
    pub(crate) display_row_index: usize,
    pub(crate) row: usize,
    pub(crate) col: usize,
    pub(crate) y: f32,
    pub(crate) x: f32,
    /// Buffer position where this row's walk begins; stamped onto the row's
    /// start/end charpos at BEGIN so every buffer-text row carries real
    /// bounds from birth (GNU MATRIX_ROW_START_CHARPOS comes from the
    /// iterator at display_line entry). Empty lines and the EOB placeholder
    /// therefore never expose a (0, 0) sentinel.
    pub(crate) start_charpos: LayoutCharPos0,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TextWindowBegin {
    pub(crate) window_id: u64,
    pub(crate) rows: usize,
    pub(crate) cols: usize,
    pub(crate) bounds: Rect,
    pub(crate) text_bounds: Rect,
    pub(crate) text_clip_bounds: Rect,
    pub(crate) selected: bool,
    pub(crate) first_row: DisplayTextRowBegin,
    pub(crate) row_capacity: crate::output::window_request::OutputWindowRowCapacity,
    /// The displayed buffer's paragraph direction (GNU
    /// `it->paragraph_embedding`, `src/xdisp.c:3600-3611`).
    pub(crate) bidi_paragraph_directions: crate::bidi::ParagraphDirections,
    /// Whether this window's advances are terminal cells or graphical pixels
    /// (cursor geometry inside an RTL run differs between them).
    pub(crate) text_geometry_units: TextGeometryUnits,
    pub(crate) terminal_border: crate::output::window_request::TerminalBorderColumn,
    /// Output detail level (`FullPresentation` vs monospace TTY geometry-only).
    pub(crate) content_kind: neovm_core::window::SnapshotContentKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TextWindowOutputBegin {
    pub(crate) window_id: u64,
    pub(crate) rows: usize,
    pub(crate) cols: usize,
    pub(crate) bounds: Rect,
    pub(crate) text_bounds: Rect,
    pub(crate) text_clip_bounds: Rect,
    pub(crate) selected: bool,
    pub(crate) row_capacity: crate::output::window_request::OutputWindowRowCapacity,
    /// The displayed buffer's paragraph direction (GNU
    /// `it->paragraph_embedding`, `src/xdisp.c:3600-3611`).
    pub(crate) bidi_paragraph_directions: crate::bidi::ParagraphDirections,
    /// Whether this window's advances are terminal cells or graphical pixels.
    pub(crate) text_geometry_units: TextGeometryUnits,
    pub(crate) terminal_border: crate::output::window_request::TerminalBorderColumn,
    /// Output detail level (`FullPresentation` vs monospace TTY geometry-only).
    pub(crate) content_kind: neovm_core::window::SnapshotContentKind,
}

impl From<TextWindowBegin> for TextWindowOutputBegin {
    fn from(request: TextWindowBegin) -> Self {
        Self {
            window_id: request.window_id,
            rows: request.rows,
            cols: request.cols,
            bounds: request.bounds,
            text_bounds: request.text_bounds,
            text_clip_bounds: request.text_clip_bounds,
            selected: request.selected,
            row_capacity: request.row_capacity,
            bidi_paragraph_directions: request.bidi_paragraph_directions,
            text_geometry_units: request.text_geometry_units,
            terminal_border: request.terminal_border,
            content_kind: request.content_kind,
        }
    }
}

impl TextWindowOutputBegin {
    fn into_output_install_request(self) -> DisplayOutputTextWindowBeginInstallRequest {
        DisplayOutputTextWindowBeginInstallRequest::new(
            self.window_id,
            self.rows,
            self.cols,
            self.bounds,
            self.text_bounds,
            self.text_clip_bounds,
            self.selected,
        )
        .with_row_capacity(self.row_capacity)
        .with_content_kind(self.content_kind)
        .with_bidi_paragraph_directions(self.bidi_paragraph_directions)
        .with_text_geometry_units(self.text_geometry_units)
        .with_terminal_border(self.terminal_border)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextWindowDisplayRange {
    pub(crate) window_id: u64,
    pub(crate) window_start: LispCharPos1,
    pub(crate) window_end: LispCharPos1,
}

pub(crate) struct TextWindowPendingRowFinish<'a> {
    pub(crate) row_geometry: &'a DisplayRowGeometryState,
    /// True when the walk stopped because the buffer source is exhausted
    /// (charpos reached ZV) rather than because the window filled. The row
    /// that reached ZV gets `ends_at_zv` (GNU row->ends_at_zv_p), whether it
    /// displays trailing text or is the empty EOB placeholder.
    pub(crate) source_exhausted: bool,
    pub(crate) row_limit: DisplayRowLimit,
    pub(crate) row_y_positions: &'a DisplayRowYPositions,
    pub(crate) text_y: f32,
    pub(crate) char_height: f32,
    pub(crate) charpos: i64,
    /// Buffer `line-spacing` in pixels. Applied when this finish closes a row
    /// that produced glyphs and never took a line-break transition.
    pub(crate) extra_line_spacing: f32,
    pub(crate) row_source_start: &'a mut DisplayRowSourceStart,
}

pub(crate) struct TextWindowOutputTarget<'a> {
    output_builder: &'a mut DisplayOutputBuilder,
}

impl<'a> TextWindowOutputTarget<'a> {
    pub(crate) fn from_builder(output_builder: &'a mut DisplayOutputBuilder) -> Self {
        Self { output_builder }
    }

    pub(crate) fn reborrow(&mut self) -> TextWindowOutputTarget<'_> {
        TextWindowOutputTarget {
            output_builder: self.output_builder,
        }
    }

    pub(crate) fn builder(&mut self) -> &mut DisplayOutputBuilder {
        self.output_builder
    }

    pub(crate) fn current_row_output(&mut self) -> DisplayRowCurrentRowOutput<'_> {
        DisplayRowCurrentRowOutput::from_output_builder(self.builder())
    }

    /// Capture the current output row's glyph counts so a later word-wrap break
    /// can truncate the row back to a word boundary. Returns the default
    /// (zero-length) checkpoint when no row is open; such a checkpoint is never
    /// applied (it belongs to an unavailable word-wrap candidate).
    pub(crate) fn capture_current_row_glyph_checkpoint(&self) -> DisplayRowGlyphCheckpoint {
        self.output_builder
            .current_row_for_render()
            .map(DisplayRowGlyphCheckpoint::capture)
            .unwrap_or_default()
    }

    pub(crate) fn install_resolved_face(
        &mut self,
        face: &crate::frame_face_arena::ResolvedFrameFace,
        metrics: Option<crate::font::metrics::FontMetrics>,
    ) {
        install_output_resolved_face(self.builder(), face, metrics);
    }

    pub(crate) fn install_rendered_fragment_assets(
        &mut self,
        faces: &[crate::frame_face_arena::RealizedFrameFace],
    ) {
        install_rendered_display_row_fragment_assets(self.builder(), faces);
    }

    pub(crate) fn install_measured_window_display_row(&mut self, measured: MeasuredDisplayRow) {
        install_measured_window_display_row(self.builder(), measured);
    }
}

pub(crate) fn begin_text_window_output(
    mut output: TextWindowOutputTarget<'_>,
    request: TextWindowOutputBegin,
) {
    request
        .into_output_install_request()
        .install(output.builder());
}

pub(crate) fn record_text_window_display_range(
    mut output: TextWindowOutputTarget<'_>,
    range: TextWindowDisplayRange,
) {
    output
        .builder()
        .install_window_metadata(OutputTextWindowDisplayRangeInstallRequest::new(
            DisplayWindowId::new(range.window_id as i64),
            range.window_start.as_i64(),
            range.window_end.as_i64(),
        ));
}

fn record_text_window_redisplay_positions(
    output: TextWindowOutputTarget<'_>,
    window_id: u64,
    positions: TextWindowRedisplayPositions,
) {
    record_text_window_display_range(output, positions.display_range(window_id));
}

fn begin_display_text_row(
    output_builder: &mut DisplayOutputBuilder,
    begin: DisplayTextRowBegin,
) -> usize {
    output_builder.install_output_row_lifecycle(OutputRowLifecycleRequest::begin_text_at(
        begin.display_row_index,
        begin.start_charpos,
    ));
    // BEGIN already owns the row's position, even if EOB leaves it without
    // a finished source-row snapshot. A structural prefix can publish its
    // minimum height before FINISH; keep that height at this row's real Y.
    DisplayOutputTextRowMetricsInstallRequest::new(begin.display_row_index, begin.y, 0.0, 0.0)
        .install(output_builder);
    begin.display_row_index
}

#[cfg(test)]
fn finish_display_text_row(
    output_builder: &mut DisplayOutputBuilder,
    display_row_index: usize,
    metrics: DisplayTextRowMetrics,
) -> DisplayTextRowFinish {
    let matrix_metrics =
        display_text_row_metrics_request(display_row_index, metrics).install(output_builder);
    DisplayTextRowFinish {
        display_row_index,
        metrics: matrix_metrics,
    }
}

fn finalize_display_text_row(output_builder: &mut DisplayOutputBuilder, display_row_index: usize) {
    output_builder
        .install_output_row_lifecycle(OutputRowLifecycleRequest::finalize(display_row_index));
}

pub(crate) fn begin_text_window_row(
    mut output: TextWindowOutputTarget<'_>,
    output_emitter: &mut WindowOutputEmitter,
    evaluator: &mut Context,
    begin: DisplayTextRowBegin,
) -> usize {
    let display_row_index = begin_display_text_row(output.builder(), begin);
    if let Some(directions) = &mut output_emitter.row_directions {
        let direction = directions.of_row(
            evaluator,
            neovm_core::buffer::CharPos0::new(
                usize::try_from(begin.start_charpos.get()).unwrap_or(0),
            ),
        );
        output
            .builder()
            .set_current_row_paragraph_direction(direction);
    }
    output_emitter.begin_display_text_row_with_walk_start(
        evaluator,
        begin.display_row_index,
        begin.row,
        begin.col,
        begin.y,
        begin.x,
        Some(LispCharPos1::new(begin.start_charpos.get() + 1)),
    );
    display_row_index
}

#[cfg(test)]
pub(crate) fn finish_text_window_row(
    mut output: TextWindowOutputTarget<'_>,
    output_emitter: &mut WindowOutputEmitter,
    metrics: DisplayTextRowMetrics,
) -> DisplayTextRowFinish {
    let display_row_index = output_emitter.current_display_text_row_index();
    let finish = finish_display_text_row(output.builder(), display_row_index, metrics);
    output_emitter.push_text_row(metrics);
    finish
}

pub(crate) fn finish_and_end_text_window_row(
    mut output: TextWindowOutputTarget<'_>,
    output_emitter: &mut WindowOutputEmitter,
    metrics: DisplayTextRowMetrics,
    walk_end: RowWalkEnd,
) -> DisplayTextRowFinish {
    let display_row_index = output_emitter.current_display_text_row_index();
    let request = display_text_row_metrics_request(display_row_index, metrics);
    let output_builder = output.builder();
    let matrix_metrics = request.install(output_builder);
    output_emitter.crop_canonical_graphical_hscroll(output_builder, walk_end);
    output_builder.install_output_row_lifecycle(OutputRowLifecycleRequest::finalize(
        request.display_row_index(),
    ));
    output_emitter.push_text_row(metrics);
    DisplayTextRowFinish {
        display_row_index,
        metrics: matrix_metrics,
    }
}

pub(crate) fn transition_text_window_row(
    mut output: TextWindowOutputTarget<'_>,
    output_emitter: &mut WindowOutputEmitter,
    evaluator: &mut Context,
    transition: DisplayTextRowGeometryTransition,
) -> DisplayTextRowTransition {
    finish_and_end_text_window_row(
        output.reborrow(),
        output_emitter,
        transition.finished_row,
        RowWalkEnd::NextRow(transition.begin_row.start_charpos),
    );
    begin_text_window_row(
        output.reborrow(),
        output_emitter,
        evaluator,
        transition.begin_row,
    );
    DisplayTextRowTransition::BeganNextRow
}

pub(crate) fn transition_text_window_row_with_limit(
    mut output: TextWindowOutputTarget<'_>,
    output_emitter: &mut WindowOutputEmitter,
    evaluator: &mut Context,
    transition: DisplayTextRowGeometryTransition,
    max_rows: usize,
) -> DisplayTextRowTransition {
    let stop_after_reached = output_emitter
        .measurement_stop_after_charpos
        .is_some_and(|stop| {
            transition.begin_row.start_charpos > stop && output_emitter.has_covered_target(stop)
        });
    let stop_for_limit = transition.begin_row.row >= max_rows
        // Equality can be a continuation marker followed by the target's
        // real glyph, or another inserted-string row at the same anchor.
        // If `target` was a zero-glyph character skipped at a wrap boundary,
        // allow the following continuation row so `point_for_buffer_pos` and
        // backward `RowsUntil`/`PixelsUntil` motion can assign `target` to it.
        || output_emitter.query_target.is_some_and(|target| {
            transition.begin_row.start_charpos > target && output_emitter.has_covered_target(target)
        })
        || stop_after_reached;
    // Preserve short-circuiting: only probe/advance edit-sync when none of the
    // row-limit, query-target, or measurement-stop clauses already stopped the walk.
    let edit_sync_stopped = !stop_for_limit
        && match output.builder().check_edit_sync_before(
            transition.begin_row.start_charpos,
            transition.begin_row.y,
            transition.begin_row.display_row_index,
        ) {
            crate::output::builder::EditSyncStopCheck::Inactive
            | crate::output::builder::EditSyncStopCheck::Pending => false,
            crate::output::builder::EditSyncStopCheck::Reached => true,
            crate::output::builder::EditSyncStopCheck::Overshot { window_y } => {
                let clean_line_boundary = output
                    .builder()
                    .current_window_row(output_emitter.current_display_text_row_index())
                    .is_some_and(|row| !row.continued && !row.ends_in_newline_from_string);
                if clean_line_boundary {
                    match output_emitter.advance_backward_scroll_stop(
                        transition.begin_row.start_charpos,
                        window_y,
                        transition.begin_row.display_row_index,
                    ) {
                        crate::incremental_layout::edit_sync::BackwardScrollSyncCheck::KeepCurrent => {
                            false
                        }
                        crate::incremental_layout::edit_sync::BackwardScrollSyncCheck::ArmNext(
                            next_stop,
                        ) => {
                            output.builder().update_edit_sync_stop(next_stop);
                            false
                        }
                        crate::incremental_layout::edit_sync::BackwardScrollSyncCheck::Reached(
                            reached,
                        ) => {
                            output.builder().record_edit_sync_reached(reached);
                            true
                        }
                        crate::incremental_layout::edit_sync::BackwardScrollSyncCheck::Exhausted => {
                            output.builder().clear_edit_sync_stop();
                            false
                        }
                    }
                } else {
                    false
                }
            }
        };
    if stop_for_limit || edit_sync_stopped {
        if stop_after_reached {
            output_emitter.mark_measurement_stop_reached();
        }
        finish_and_end_text_window_row(
            output.reborrow(),
            output_emitter,
            transition.finished_row,
            RowWalkEnd::NextRow(transition.begin_row.start_charpos),
        );
        return DisplayTextRowTransition::ExhaustedRows;
    }
    transition_text_window_row(output.reborrow(), output_emitter, evaluator, transition)
}

pub(crate) fn begin_text_window_output_and_row(
    mut output: TextWindowOutputTarget<'_>,
    output_emitter: &mut WindowOutputEmitter,
    evaluator: &mut Context,
    request: TextWindowBegin,
) {
    let first_row = request.first_row;
    begin_text_window_output(output.reborrow(), request.into());
    begin_text_window_row(output.reborrow(), output_emitter, evaluator, first_row);
}

pub(crate) fn finish_pending_text_window_row(
    mut output: TextWindowOutputTarget<'_>,
    output_emitter: &mut WindowOutputEmitter,
    request: TextWindowPendingRowFinish<'_>,
) -> bool {
    // The current row is the one whose walk hit the end of the source. When
    // the source is exhausted (ZV reached), GNU sets row->ends_at_zv_p on it —
    // both on a final text row and on the empty EOB placeholder, which the
    // guard below leaves unfinished yet enabled. Mark it before the guard.
    //
    // Only within the row limit: a row-BOUNDED walk (the below-reuse edit
    // replay relaying just the edited line) can consume the final newline and
    // reach ZV while the limit suppressed beginning the placeholder row — the
    // grid's current row is then the finalized CONTENT row, which a full
    // rebuild does not tag (the reused placeholder below it already carries
    // the flag). Same for a full walk whose window is exactly filled: the
    // ZV row was never begun, so no visible row reports it.
    if request.source_exhausted && request.row_geometry.is_within_row_limit(request.row_limit) {
        output.current_row_output().mark_text_row_ends_at_zv();
    }

    let charpos = LayoutCharPos0::new(request.charpos);
    let walk_end = if request.source_exhausted {
        RowWalkEnd::AccessibleEnd(charpos)
    } else {
        RowWalkEnd::NextRow(charpos)
    };
    let has_pending_row_output = output_emitter.current_row_has_output();
    let within_row_limit = request.row_geometry.is_within_row_limit(request.row_limit);
    let should_finish = request
        .row_source_start
        .should_finish_current_row(request.charpos, has_pending_row_output);
    if !within_row_limit || !should_finish {
        // Row begin precedes the visible-loop guard so a changed concrete font
        // height can leave one speculative row just below the pixel limit.
        // GNU never publishes that iterator scratch row. Preserve the special
        // enabled EOB placeholder, but roll back an ordinary empty begin. The
        // typed lifecycle request itself refuses to erase committed content.
        if within_row_limit && !request.source_exhausted && !has_pending_row_output {
            output.builder().install_output_row_lifecycle(
                OutputRowLifecycleRequest::abandon_empty_begin(
                    output_emitter.current_display_text_row_index(),
                ),
            );
        } else if within_row_limit {
            // The row stays on the screen without a finished source row: crop
            // it and put it into display order here, before a cursor is placed
            // on it.
            output_emitter.crop_canonical_graphical_hscroll(output.builder(), walk_end);
            finalize_display_text_row(
                output.builder(),
                output_emitter.current_display_text_row_index(),
            );
        }
        return false;
    }

    let row_y_start = request.row_geometry.current_row_y(
        request.row_y_positions,
        request.text_y,
        request.char_height,
    );
    let row_cursor = request.row_geometry.with_row_y(row_y_start).cursor();
    finish_and_end_text_window_row(
        output,
        output_emitter,
        row_cursor.finish_open_row_with_line_spacing(request.extra_line_spacing),
        walk_end,
    );
    true
}

pub(crate) fn render_window_chrome_rows(
    output: TextWindowOutputTarget<'_>,
    output_emitter: &mut WindowOutputEmitter,
    evaluator: &mut Context,
    request: WindowChromeRowsRenderRequest<'_, '_>,
    render_services: ChromeRowRenderServices<'_, '_>,
    memo: Option<&crate::incremental_layout::chrome_memo::ChromeMemo>,
    eval_mode: crate::display_status_line::WindowChromeEvalMode<'_>,
    pass_records: &mut crate::pass_records::PassRecords,
) -> WindowChromeRowsRenderOutcome {
    request.render(&mut WindowChromeRowsRenderState::new(
        output,
        output_emitter,
        evaluator,
        render_services,
        memo,
        eval_mode,
        pass_records,
    ))
}

/// Re-install a window's RETAINED chrome instead of walking it — the chrome
/// half of GNU's one-line optimization (xdisp.c:17572-17726, which reaches the
/// update phase without ever entering `redisplay_window` and so never calls
/// `display_mode_lines`).
///
/// GNU has nothing to re-install because its current matrix simply keeps the
/// mode line it already had; neomacs re-emits every row into a fresh frame, so
/// "not regenerated" has to be spelled as "installed from the retained
/// matrix". The output is the previous accepted frame's own chrome rows, which
/// is what makes this a skip rather than a cache: no key, no comparison, and
/// the miss path (walking) is untouched.
///
/// Mirrors the three effects of the chrome walk. The glyph rows go into the
/// grid already finalized; the row snapshots go back into the emitter, because
/// they are what populates `WindowDisplaySnapshot.rows`; and the retained
/// MEASURED heights are returned, so `window-mode-line-height` keeps reporting
/// the real height rather than the face-only estimate. Face publication is the
/// fourth effect and is handled upstream, by Phase A admitting the chrome rows'
/// face IDs alongside the body's (`CursorOnlyReplay::retained_face_ids`).
pub(crate) fn install_retained_window_chrome(
    mut output: TextWindowOutputTarget<'_>,
    output_emitter: &mut WindowOutputEmitter,
    chrome: &crate::incremental_layout::RetainedChrome,
) -> WindowChromeMetrics {
    for (row_index, row) in &chrome.rows {
        // Verbatim install is a refcount bump, not a per-glyph deep copy.
        output.builder().install_finalized_output_row(
            *row_index,
            neomacs_display_protocol::glyph_matrix::MatrixRow::clone(row),
        );
    }
    output_emitter.push_reused_chrome(chrome.row_snapshots.clone());
    output_emitter.reuse_chrome_strings(chrome.chrome_strings.clone());
    chrome.metrics
}

pub(crate) fn close_text_window_output(mut output: TextWindowOutputTarget<'_>) {
    output
        .builder()
        .install_output_window_lifecycle(OutputWindowLifecycleRequest::end());
}

pub(crate) fn install_text_window_finished_rows(
    mut output: TextWindowOutputTarget<'_>,
    output_emitter: &WindowOutputEmitter,
) {
    finish_output_rows(output.builder(), output_emitter);
}

pub(crate) fn capture_text_window_retry_checkpoint(
    mut output: TextWindowOutputTarget<'_>,
) -> TextWindowOutputRetryCheckpoint {
    let output_builder = output.builder();
    TextWindowOutputRetryCheckpoint {
        transition_hints_len: output_builder.transition_hints().len(),
        face_fills_len: output_builder.face_fills_len(),
    }
}

pub(crate) fn restore_text_window_retry_checkpoint(
    mut output: TextWindowOutputTarget<'_>,
    checkpoint: TextWindowOutputRetryCheckpoint,
) {
    output
        .builder()
        .install_window_metadata(OutputRetryCheckpointRestoreRequest::new(
            checkpoint.transition_hints_len,
            checkpoint.face_fills_len,
        ));
}

fn display_text_row_metrics_request(
    display_row_index: usize,
    metrics: DisplayTextRowMetrics,
) -> DisplayOutputTextRowMetricsInstallRequest {
    DisplayOutputTextRowMetricsInstallRequest::new(
        display_row_index,
        metrics.y,
        metrics.height,
        metrics.ascent,
    )
    .with_line_spacing(metrics.line_spacing)
}

fn finish_output_rows(
    output_builder: &mut DisplayOutputBuilder,
    output_emitter: &WindowOutputEmitter,
) {
    if let Some(metric) = output_emitter.row_metrics().last() {
        finalize_display_text_row(output_builder, metric.display_row_index);
    }
}

/// Emitter-side progress snapshot for an in-flight text row, bundled so word
/// wrap, routed-row speculation, and ellipsis rollback restore display points,
/// row buffer bounds, and pen together.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RowOutputProgressCheckpoint {
    display_point_len: usize,
    row_display_positions: (Option<LispCharPos1>, Option<LispCharPos1>),
    row_position: crate::display_row::builder::DisplayRowPosition,
    hscroll_projection: Option<CanonicalHscrollProjection>,
    hscroll_glyphless_advance_len: usize,
    display_string_lengths: Option<CurrentRowStringLengths>,
}

impl RowOutputProgressCheckpoint {
    pub(crate) const fn from_parts(
        display_point_len: usize,
        row_display_positions: (Option<LispCharPos1>, Option<LispCharPos1>),
        row_position: crate::display_row::builder::DisplayRowPosition,
    ) -> Self {
        Self {
            display_point_len,
            row_display_positions,
            row_position,
            hscroll_projection: None,
            hscroll_glyphless_advance_len: 0,
            display_string_lengths: None,
        }
    }

    pub(crate) const fn row_position(self) -> crate::display_row::builder::DisplayRowPosition {
        self.row_position
    }
}

pub(crate) struct TextWindowBodyOutputInstall<'a> {
    pub(crate) window_id: u64,
    pub(crate) window_start: i64,
    /// The walk's stop limit (`walk_end`, layout 0-based: `TO` for `TextExtent`,
    /// otherwise `ZV`), see [`TextWindowRedisplayPositions::from_output_rows`].
    pub(crate) accessible_end: i64,
    pub(crate) right_edge_markers: Option<TextWindowRightEdgeMarkers<'a>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextWindowRedisplayPositions {
    window_start: LispCharPos1,
    window_end: TextWindowEndPosition,
    /// ZV as a Lisp position. `window-end` never reports past it; the
    /// published Lisp value is clamped the same way (to Z, in
    /// `WindowEndRecord::from_anchors`).
    accessible_end: LispCharPos1,
}

/// The char/byte/matrix-row identity of one row walk's terminal position.
///
/// Fast paths may replace this value only as a whole, preventing a corrected
/// character coordinate from retaining the byte companion of another walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextWindowEndPosition {
    anchor: TextPositionAnchor,
    matrix_row: MatrixRow0,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TextWindowCursor {
    pub(crate) role: TextWindowCursorRole,
    pub(crate) window_id: i64,
    pub(crate) charpos: usize,
    pub(crate) slots: TextWindowCursorSlots,
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) ascent: f32,
    pub(crate) style: CursorStyle,
    pub(crate) color: Color,
    pub(crate) cursor_fg: Color,
    pub(crate) text_area_left: f32,
    pub(crate) window_top: f32,
    /// Integer/grid x (relative to the text area) to publish instead of rounding
    /// the sub-pixel `x`. Set for a cursor at a `display`-replacement slot so the
    /// snapshot x is derived from the preceding glyph's already-rounded display
    /// point (`x + width`), staying byte-identical to the glyph edge across font
    /// sizes. `None` rounds `x` as before. Affects only the integer snapshot, not
    /// the sub-pixel `x` the GUI renderer draws the caret at.
    pub(crate) grid_x_override: Option<i64>,
}

pub(crate) enum TextWindowCursorGeometry {
    Row,
    Glyph,
    /// An accepted cursor already owns distinct paint and window geometry.
    Retained(WindowCursorSnapshot),
}

/// The cursor's two column identities at the window-output boundary.
///
/// `output` is GNU's live-window/output coordinate. `display` is the
/// materialized glyph-matrix slot consumed by renderer artifacts.  Keeping a
/// resolved pair in one enum variant prevents a fast path from overwriting the
/// output identity while it maps through a line-number gutter or truncation
/// marker. An unresolved full-walk capture cannot pretend to have a display
/// slot until [`TextWindowCursor::resolve`] consults the completed row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TextWindowCursorSlots {
    Unresolved {
        output: DisplaySlotId,
        char_width: f32,
        state: CursorSlotResolutionState,
    },
    Resolved(ResolvedCursorCoordinatePair),
}

impl TextWindowCursorSlots {
    pub(crate) const fn from_capture(
        slot: DisplaySlotId,
        state: CursorSlotResolutionState,
        char_width: f32,
    ) -> Self {
        match state {
            CursorSlotResolutionState::Unresolved
            | CursorSlotResolutionState::DisplayStringGlyph { .. } => Self::Unresolved {
                output: slot,
                char_width,
                state,
            },
            CursorSlotResolutionState::Resolved => {
                Self::Resolved(ResolvedCursorCoordinatePair::same(slot))
            }
        }
    }

    pub(crate) const fn resolved(coordinates: ResolvedCursorCoordinatePair) -> Self {
        Self::Resolved(coordinates)
    }
}

/// Whether a text-window cursor is the frame's active cursor or an inactive
/// window's cursor.
///
/// This role may choose presentation and storage, but never placement. GNU
/// redisplay first installs one `phys_cursor` position for every window in
/// `set_cursor_from_row`; `get_window_cursor_type` changes only how that
/// position is drawn for the selected or non-selected window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextWindowCursorRole {
    Active,
    Inactive,
}

impl TextWindowCursorRole {
    pub(crate) const fn from_window_role(role: crate::types::WindowCursorRole) -> Self {
        match role {
            crate::types::WindowCursorRole::Active => Self::Active,
            crate::types::WindowCursorRole::Inactive => Self::Inactive,
        }
    }
}

/// A cursor whose semantic position has been mapped to the one materialized
/// glyph slot used by every renderer-facing artifact.
///
/// The evaluator's physical snapshot uses text-relative coordinates whereas
/// renderer artifacts use frame coordinates and materialized slots. Logical
/// iterator coordinates are published separately by the full walk. Captured
/// paint, dimensions and integer-grid rounding remain alongside the finalized
/// placement; an earlier logical x must not become a physical x after bidi.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ResolvedTextWindowCursor {
    captured: TextWindowCursor,
    coordinates: ResolvedCursorCoordinatePair,
    display_x: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TextWindowDecorativeCursor {
    pub(crate) window_id: i64,
    pub(crate) clip_window_id: Option<DisplayWindowId>,
    pub(crate) slot_id: DisplaySlotId,
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) style: CursorStyle,
    pub(crate) color: Color,
    pub(crate) cursor_fg: Color,
    pub(crate) effects: Option<EffectsConfig>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TextWindowCursorEffects {
    pub(crate) window_id: i64,
    pub(crate) effects: EffectsConfig,
}

impl TextWindowCursor {
    fn resolve(self, output_builder: &DisplayOutputBuilder) -> ResolvedTextWindowCursor {
        let mut display_x = self.x;
        let coordinates = match self.slots {
            TextWindowCursorSlots::Resolved(coordinates) => coordinates,
            TextWindowCursorSlots::Unresolved {
                output,
                char_width,
                state,
            } => {
                let request = CursorVisualColumnResolutionRequest::new(
                    self.window_id,
                    output.row as usize,
                    self.charpos,
                )
                .with_slot_state(state);
                if let Some(placement) =
                    output_builder.resolve_finalized_cursor_placement(request, char_width)
                {
                    display_x = placement.x();
                    placement.coordinates()
                } else {
                    let display = request
                        .resolve_cursor_coordinates(output_builder.cursor_visual_column_context())
                        .map_or(output, ResolvedCursorCoordinatePair::display_slot_id);
                    ResolvedCursorCoordinatePair::from_slots(output, display)
                        .unwrap_or_else(|| ResolvedCursorCoordinatePair::same(output))
                }
            }
        };

        ResolvedTextWindowCursor {
            captured: self,
            coordinates,
            display_x,
        }
    }
}

/// Share integer-grid rounding between logical anchors and physical snapshots.
/// A replacement boundary override is valid only if final slot placement stayed
/// at the captured x; bidi-selected glyphs otherwise use their measured x.
pub(crate) fn cursor_snapshot_x(
    captured_x: f32,
    display_x: f32,
    text_area_left: f32,
    grid_x_override: Option<i64>,
) -> i64 {
    grid_x_override
        .filter(|_| (display_x - captured_x).abs() <= f32::EPSILON)
        .unwrap_or_else(|| (display_x - text_area_left).round() as i64)
}

impl ResolvedTextWindowCursor {
    fn row(self) -> usize {
        self.coordinates.display_slot_id().row as usize
    }

    fn col(self) -> u16 {
        self.coordinates.display_col()
    }

    fn window_snapshot(self) -> WindowCursorSnapshot {
        WindowCursorSnapshot {
            kind: window_cursor_kind(self.captured.style),
            x: cursor_snapshot_x(
                self.captured.x,
                self.display_x,
                self.captured.text_area_left,
                self.captured.grid_x_override,
            ),
            y: (self.captured.y - self.captured.window_top).round() as i64,
            width: self.captured.width.round() as i64,
            height: self.captured.height.round() as i64,
            ascent: self.captured.ascent.round() as i64,
            row: self.coordinates.output_slot_id().row as i64,
            col: i64::from(self.coordinates.output_col()),
        }
    }

    fn phys_cursor(self) -> PhysCursor {
        PhysCursor {
            window_id: DisplayWindowId::new(self.captured.window_id),
            charpos: self.captured.charpos,
            row: self.row(),
            col: self.col(),
            slot_id: self.coordinates.display_slot_id(),
            x: self.display_x,
            y: self.captured.y,
            width: self.captured.width,
            height: self.captured.height,
            ascent: self.captured.ascent,
            style: self.captured.style,
            color: self.captured.color,
            cursor_fg: self.captured.cursor_fg,
            anchor: self.coordinates.anchor(),
        }
    }

    fn artifact(self) -> TextWindowCursorArtifact {
        TextWindowCursorArtifact {
            window_id: self.captured.window_id,
            role: CursorItemRole::WindowCaret {
                charpos: self.captured.charpos,
            },
            slot_id: self.coordinates.display_slot_id(),
            x: self.display_x,
            y: self.captured.y,
            width: self.captured.width,
            height: self.captured.height,
            ascent: self.captured.ascent,
            style: self.captured.style,
            color: self.captured.color,
            cursor_fg: self.captured.cursor_fg,
            clip_window_id: None,
            anchor: self.coordinates.anchor(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayTextRowGeometryTransition {
    pub(crate) finished_row: DisplayTextRowMetrics,
    pub(crate) begin_row: DisplayTextRowBegin,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DisplayTextRowTransition {
    BeganNextRow,
    ExhaustedRows,
}

impl DisplayTextRowTransition {
    pub(crate) fn is_exhausted(self) -> bool {
        matches!(self, Self::ExhaustedRows)
    }
}

fn window_cursor_kind(style: CursorStyle) -> WindowCursorKind {
    match style {
        CursorStyle::FilledBox => WindowCursorKind::FilledBox,
        CursorStyle::Hollow => WindowCursorKind::HollowBox,
        CursorStyle::Bar(_) => WindowCursorKind::Bar,
        CursorStyle::Hbar(_) => WindowCursorKind::Hbar,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayTextRowFinish {
    pub(crate) display_row_index: usize,
    pub(crate) metrics: DisplayTextRowStoredMetrics,
}

pub(crate) type DisplayTextRowStoredMetrics = DisplayOutputRowStoredMetrics;

impl TextWindowRedisplayPositions {
    /// `walk_end` is the walk's stop limit as a layout (0-based) position (`TO`
    /// for a bounded `TextExtent` query, otherwise `ZV`): both a right-truncated
    /// last row and an artificial insertion boundary emitted at `walk_end` are
    /// clamped to it so the exclusive end never leaks `walk_end + 1`.
    ///
    /// Derives the published byte companion directly from the chosen
    /// `window_end_char` via `char_to_byte` (matching GNU `adjust_window_ends`,
    /// `xdisp.c:3066-3067`), so skipping an invisible span or stopping a
    /// bounded walk cannot leave a mismatched `(char_pos, byte_pos)` anchor.
    pub(crate) fn from_output_rows(
        output_emitter: &WindowOutputEmitter,
        window_start: i64,
        walk_end: i64,
        char_to_byte: impl FnOnce(CharPos0) -> EmacsBytePos,
    ) -> Self {
        let window_start = layout_i64_char_pos_to_lisp_char_pos(window_start);
        // GNU's `row->end` is `it->current` when `display_line` is done with
        // the row (src/xdisp.c:26736).  A row that ended by right truncation
        // first reseated past the rest of its line
        // (`reseat_at_next_visible_line_start`, xdisp.c:26695), so its end --
        // and `window-end`, which is `Z - w->window_end_pos` from the last
        // row -- is the following line's first position, or ZV when the
        // truncated line ends the buffer; not the position after its last
        // drawn glyph.  The skipped tail is on the row as
        // `truncated_end_buffer_pos` (its last position, the terminator or
        // ZV), so one position past it, clamped to `walk_end`, is GNU's end.
        // Likewise, a row that reached `walk_end` records an insertion boundary
        // at 1-based `walk_end + 1` in `end_buffer_pos`; clamping to `walk_end`
        // before converting back to 1-based keeps the exclusive end at
        // `walk_end` (`TO` for `TextExtent`, `ZV` for full walks).
        let window_end_char = output_emitter
            .rows()
            .iter()
            .rev()
            .find_map(|row| {
                row.truncated_end_buffer_pos
                    .map(|tail| tail.as_i64().min(walk_end))
                    .or_else(|| row.end_buffer_pos.map(|pos| pos.as_i64().min(walk_end)))
            })
            .map(layout_i64_char_pos_to_lisp_char_pos)
            .unwrap_or_else(|| LispCharPos1::from_one_based_usize(1));
        let window_end_row = output_emitter
            .rows()
            .last()
            .map(|row| row.row.max(0) as usize)
            .unwrap_or(0);
        let end_char = CharPos0::from_lisp(window_end_char);

        Self {
            window_start,
            window_end: TextWindowEndPosition {
                anchor: TextPositionAnchor::new(end_char, char_to_byte(end_char)),
                matrix_row: MatrixRow0::new(window_end_row),
            },
            accessible_end: layout_i64_char_pos_to_lisp_char_pos(walk_end),
        }
    }

    pub(crate) const fn window_start(self) -> LispCharPos1 {
        self.window_start
    }

    pub(crate) fn window_end_lisp(self) -> LispCharPos1 {
        self.window_end.anchor.char_pos().to_lisp()
    }

    pub(crate) const fn window_end_position(self) -> TextWindowEndPosition {
        self.window_end
    }

    /// The presented range: `window-start` and `window-end` as Lisp sees
    /// them. A walk that reached the end of the buffer reports an end-of-
    /// buffer row one position past ZV; `window-end` stops at ZV.
    pub(crate) fn display_range(self, window_id: u64) -> TextWindowDisplayRange {
        TextWindowDisplayRange {
            window_id,
            window_start: self.window_start,
            window_end: self.window_end_lisp().min(self.accessible_end),
        }
    }
}

impl TextWindowEndPosition {
    pub(crate) const fn anchor(self) -> TextPositionAnchor {
        self.anchor
    }

    pub(crate) const fn matrix_row(self) -> MatrixRow0 {
        self.matrix_row
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextWindowOutputRetryCheckpoint {
    pub(crate) transition_hints_len: usize,
    pub(crate) face_fills_len: usize,
}

pub(crate) fn install_text_window_cursor_effects(
    mut output: TextWindowOutputTarget<'_>,
    request: TextWindowCursorEffects,
) {
    output
        .builder()
        .install_output_frame_state(OutputFrameStateInstallRequest::cursor_effects(
            DisplayWindowId::new(request.window_id),
            request.effects,
        ));
}

pub(crate) fn publish_text_window_decorative_cursor(
    mut output: TextWindowOutputTarget<'_>,
    cursor: TextWindowDecorativeCursor,
) {
    if let Some(effects) = cursor.effects {
        install_text_window_cursor_effects(
            output.reborrow(),
            TextWindowCursorEffects {
                window_id: cursor.window_id,
                effects,
            },
        );
    }
    install_text_window_cursor_artifact(
        output.builder(),
        TextWindowCursorArtifact {
            window_id: cursor.window_id,
            role: CursorItemRole::Decorative,
            slot_id: cursor.slot_id,
            x: cursor.x,
            y: cursor.y,
            width: cursor.width,
            height: cursor.height,
            // Decorative cursors are positioned directly by `y` (no text
            // baseline), so they keep ascent 0.
            ascent: 0.0,
            style: cursor.style,
            color: cursor.color,
            cursor_fg: cursor.cursor_fg,
            clip_window_id: cursor.clip_window_id,
            anchor: None,
        },
    );
}

fn install_text_window_cursor_artifact(
    output_builder: &mut DisplayOutputBuilder,
    cursor: TextWindowCursorArtifact,
) {
    output_builder.install_output_cursor(
        OutputCursorInstallRequest::new(
            DisplayWindowId::new(cursor.window_id),
            cursor.role,
            cursor.slot_id,
            cursor.x,
            cursor.y,
            cursor.width,
            cursor.height,
            cursor.ascent,
            cursor.style,
            cursor.color,
            cursor.cursor_fg,
        )
        .with_clip_window_id(cursor.clip_window_id)
        .with_anchor(cursor.anchor),
    );
}

fn store_text_window_phys_cursor(output_builder: &mut DisplayOutputBuilder, cursor: PhysCursor) {
    output_builder
        .install_output_frame_artifact(OutputFrameArtifactInstallRequest::phys_cursor(cursor));
}

fn install_text_window_row_cursor(
    output_builder: &mut DisplayOutputBuilder,
    row: usize,
    row_col: u16,
    style: CursorStyle,
) {
    output_builder
        .install_output_row_lifecycle(OutputRowLifecycleRequest::cursor(row, row_col, style));
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TextWindowCursorPublication {
    presentation: TextWindowCursorPresentation,
    row: usize,
    row_col: u16,
    style: CursorStyle,
    live_cursor: WindowCursorSnapshot,
}

#[derive(Clone, Debug, PartialEq)]
enum TextWindowCursorPresentation {
    Active(PhysCursor),
    Inactive(TextWindowCursorArtifact),
}

#[derive(Clone, Debug, PartialEq)]
struct TextWindowCursorArtifact {
    window_id: i64,
    role: CursorItemRole,
    slot_id: DisplaySlotId,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    ascent: f32,
    style: CursorStyle,
    color: Color,
    cursor_fg: Color,
    clip_window_id: Option<DisplayWindowId>,
    anchor: Option<CursorAnchor>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TextWindowCursorPublicationOutcome {
    pub(crate) installed_cursor_artifact: bool,
    pub(crate) stored_phys_cursor: bool,
    pub(crate) row: usize,
    pub(crate) row_col: u16,
    pub(crate) live_cursor: WindowCursorSnapshot,
}

impl TextWindowCursorPublication {
    fn resolve(
        output_builder: &DisplayOutputBuilder,
        cursor: TextWindowCursor,
        geometry: TextWindowCursorGeometry,
    ) -> Self {
        let mut cursor = cursor.resolve(output_builder);
        // Lisp reads row geometry. The graphical presentation may use a
        // smaller font box from the same finalized slot.
        let live_cursor = match geometry {
            TextWindowCursorGeometry::Retained(snapshot) => snapshot,
            TextWindowCursorGeometry::Row | TextWindowCursorGeometry::Glyph => {
                let snapshot = cursor.window_snapshot();
                if matches!(geometry, TextWindowCursorGeometry::Glyph)
                    && let Some(row) = output_builder.current_window_row(cursor.row())
                    && let Some((top, height, ascent)) =
                        CursorVisualColumnResolutionRequest::point_glyph_font_box(
                            row,
                            cursor.captured.charpos,
                            cursor.col(),
                            cursor.captured.style,
                        )
                {
                    cursor.captured.y = cursor.captured.window_top + row.pixel_y + top;
                    cursor.captured.height = height;
                    cursor.captured.ascent = ascent;
                }
                snapshot
            }
        };
        let presentation = match cursor.captured.role {
            TextWindowCursorRole::Active => {
                TextWindowCursorPresentation::Active(cursor.phys_cursor())
            }
            TextWindowCursorRole::Inactive => {
                TextWindowCursorPresentation::Inactive(cursor.artifact())
            }
        };

        Self {
            presentation,
            row: cursor.row(),
            row_col: cursor.col(),
            style: cursor.captured.style,
            live_cursor,
        }
    }

    fn publish(
        self,
        mut output: TextWindowOutputTarget<'_>,
        output_emitter: &mut WindowOutputEmitter,
    ) -> TextWindowCursorPublicationOutcome {
        let (installed_cursor_artifact, stored_phys_cursor) = match self.presentation {
            TextWindowCursorPresentation::Active(cursor) => {
                store_text_window_phys_cursor(output.builder(), cursor);
                (false, true)
            }
            TextWindowCursorPresentation::Inactive(cursor) => {
                install_text_window_cursor_artifact(output.builder(), cursor);
                (true, false)
            }
        };
        install_text_window_row_cursor(output.builder(), self.row, self.row_col, self.style);
        // GNU `display_and_set_cursor` (`src/xdisp.c:35192-35193`) records
        // `w->phys_cursor_height = glyph_row->height` for `window-cursor-info`,
        // even on mixed-height rows where the glyph under point is shorter
        // than the row's full height.
        let mut live_cursor = self.live_cursor;
        if let Some(row) = output_emitter
            .rows()
            .iter()
            .find(|row| row.row == live_cursor.row)
            && row.height > live_cursor.height
        {
            live_cursor.height = row.height;
        }
        output_emitter.set_phys_cursor(live_cursor.clone());
        TextWindowCursorPublicationOutcome {
            installed_cursor_artifact,
            stored_phys_cursor,
            row: self.row,
            row_col: self.row_col,
            live_cursor,
        }
    }
}

pub(crate) fn publish_text_window_cursor(
    mut output: TextWindowOutputTarget<'_>,
    output_emitter: &mut WindowOutputEmitter,
    cursor: TextWindowCursor,
    geometry: TextWindowCursorGeometry,
) -> TextWindowCursorPublicationOutcome {
    let publication = TextWindowCursorPublication::resolve(output.builder(), cursor, geometry);
    publication.publish(output, output_emitter)
}

/// Re-install a GNU-skipped window's previously accepted presented cursor
/// verbatim into the current frame's output builder (`GnuNoRedisplaySkip`).
pub(crate) fn install_retained_window_cursor(
    mut output: TextWindowOutputTarget<'_>,
    cursor: PhysCursor,
    role: crate::types::WindowCursorRole,
) {
    match TextWindowCursorRole::from_window_role(role) {
        TextWindowCursorRole::Active => {
            store_text_window_phys_cursor(output.builder(), cursor);
        }
        TextWindowCursorRole::Inactive => {
            install_text_window_cursor_artifact(
                output.builder(),
                TextWindowCursorArtifact {
                    window_id: cursor.window_id.get(),
                    role: CursorItemRole::WindowCaret {
                        charpos: cursor.charpos,
                    },
                    slot_id: cursor.slot_id,
                    x: cursor.x,
                    y: cursor.y,
                    width: cursor.width,
                    height: cursor.height,
                    ascent: cursor.ascent,
                    style: cursor.style,
                    color: cursor.color,
                    cursor_fg: cursor.cursor_fg,
                    clip_window_id: None,
                    anchor: cursor.anchor,
                },
            );
        }
    }
}

pub(crate) fn install_text_window_body_output(
    mut output: TextWindowOutputTarget<'_>,
    output_emitter: &WindowOutputEmitter,
    request: TextWindowBodyOutputInstall<'_>,
    render_services: Option<ChromeRowRenderServices<'_, '_>>,
    char_to_byte: impl FnOnce(CharPos0) -> EmacsBytePos,
) -> TextWindowRedisplayPositions {
    let redisplay_positions = TextWindowRedisplayPositions::from_output_rows(
        output_emitter,
        request.window_start,
        request.accessible_end,
        char_to_byte,
    );
    record_text_window_redisplay_positions(
        output.reborrow(),
        request.window_id,
        redisplay_positions,
    );
    install_text_window_finished_rows(output.reborrow(), output_emitter);
    if let Some(markers) = request.right_edge_markers {
        let render_services =
            render_services.expect("right-edge markers require chrome render services");
        install_text_window_right_edge_markers(output.builder(), render_services, markers);
    }
    redisplay_positions
}

pub(crate) trait DisplayProgressSink {
    #[cfg(test)]
    fn emit_text_progress(
        &mut self,
        evaluator: &mut Context,
        output: TextRowOutput,
        progress: &DisplayRowAppendProgress,
    );

    fn emit_chrome_progress(&mut self, evaluator: &mut Context, progress: ChromeRowProgress);
}

/// Only a changed area turns retained immutable sources back into a builder.
/// Whole-window reuse preserves the existing collection and root admission.
#[derive(Debug)]
enum WindowChromeStringState {
    Building(Vec<PresentedWindowChromeString>),
    ReusedFrozen(PresentedWindowChromeStrings),
}

static_assertions::assert_impl_all!(WindowChromeStringState: Send, Sync, std::fmt::Debug);
static_assertions::assert_not_impl_any!(WindowChromeStringState: Copy);

impl WindowChromeStringState {
    fn replace_area(
        &mut self,
        area: PresentedWindowChromeArea,
        sources: Vec<PresentedWindowChromeString>,
    ) {
        match self {
            Self::Building(current) => {
                current.retain(|source| source.area() != area);
                current.extend(sources);
            }
            Self::ReusedFrozen(previous) => {
                let mut current: Vec<_> = previous
                    .iter()
                    .filter(|source| source.area() != area)
                    .cloned()
                    .collect();
                current.extend(sources);
                *self = Self::Building(current);
            }
        }
    }

    fn finish(self, evaluator: &Context) -> PresentedWindowChromeStrings {
        match self {
            Self::Building(mut sources) => {
                // Original leases keep all children alive during validation
                // and coalescing. Admission checks the evaluator's heap before
                // any replacement root is installed.
                if let Err(error) =
                    PresentedWindowChromeString::coalesce_roots(&mut sources, evaluator)
                {
                    // Preserve rooted originals on a heap mismatch. Opaque
                    // consumers remain safe; materialization still rejects
                    // the foreign heap rather than exposing its values.
                    tracing::error!(?error, "failed to coalesce window chrome roots");
                }
                sources.into()
            }
            Self::ReusedFrozen(sources) => sources,
        }
    }
}

/// Typed `(string_index, charpos)` coordinate inside a window's
/// `PresentedWindowDisplayStrings` table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DisplayStringGlyphPos {
    pub(crate) string_index: u32,
    pub(crate) charpos: u32,
}

impl DisplayStringGlyphPos {
    pub(crate) const fn new(string_index: u32, charpos: u32) -> Self {
        Self {
            string_index,
            charpos,
        }
    }
}

/// The strings and string glyphs of the window rows laid out so far.
#[derive(Debug, Default)]
struct DisplayStringBuilder {
    strings: Vec<neovm_core::tagged::transport::SharedRoot>,
    /// Lisp `eq` identity (`Value::bits`) of each entry in `strings`, so
    /// registration dedupes by object in O(1) instead of scanning.
    string_index: rustc_hash::FxHashMap<usize, u32>,
    committed_glyphs: Vec<PresentedDisplayStringGlyph>,
    committed_margins: Vec<PresentedMarginString>,
    current_row_glyphs: Vec<(usize, PresentedDisplayStringGlyph)>,
    current_row_margins: Vec<CurrentRowMarginString>,
}

/// A string that the margins of the row being laid out show. The row gets its
/// output number when it is finished.
#[derive(Clone, Copy, Debug)]
struct CurrentRowMarginString {
    source: GlyphStringSourceId,
    string_index: u32,
}

/// How much of the current row's string bookkeeping a checkpoint keeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CurrentRowStringLengths {
    glyphs: usize,
    margins: usize,
}

impl DisplayStringBuilder {
    fn continuing(previous: &PresentedWindowDisplayStrings) -> Self {
        let strings = previous.strings().to_vec();
        let mut string_index = rustc_hash::FxHashMap::default();
        for (index, root) in strings.iter().enumerate() {
            if let (Some(value), Ok(index)) =
                (root.value_on_current_mutator(), u32::try_from(index))
            {
                string_index.entry(value.bits()).or_insert(index);
            }
        }
        Self {
            strings,
            string_index,
            committed_glyphs: previous.glyphs().to_vec(),
            committed_margins: previous.margins().to_vec(),
            current_row_glyphs: Vec::new(),
            current_row_margins: Vec::new(),
        }
    }
}

/// Per-window accumulator for `'display` replacement string objects and their
/// emitted glyph coordinates, mirroring [`WindowChromeStringState`].
#[derive(Debug)]
enum WindowDisplayStringState {
    Building(DisplayStringBuilder),
    ReusedFrozen(PresentedWindowDisplayStrings),
}

static_assertions::assert_impl_all!(WindowDisplayStringState: Send, Sync, std::fmt::Debug);
static_assertions::assert_not_impl_any!(WindowDisplayStringState: Copy);

impl WindowDisplayStringState {
    fn empty() -> Self {
        Self::Building(DisplayStringBuilder::default())
    }

    fn ensure_building(&mut self) -> &mut DisplayStringBuilder {
        if let Self::ReusedFrozen(previous) = self {
            *self = Self::Building(DisplayStringBuilder::continuing(previous));
        }
        match self {
            Self::Building(builder) => builder,
            Self::ReusedFrozen(_) => unreachable!(),
        }
    }

    fn register_string(&mut self, evaluator: &Context, value: neovm_core::Value) -> Option<u32> {
        let builder = self.ensure_building();
        // Dedupe by Lisp `eq` (GNU stores `glyph->object = it->object`,
        // `src/xdisp.c:32224`), never by `equal`: two same-text strings with
        // different properties are distinct objects.
        if let Some(&index) = builder.string_index.get(&value.bits()) {
            return Some(index);
        }
        // SAFETY: `value` belongs to `evaluator`'s installed mutator and is
        // rooted by the buffer/overlay display property during layout.
        let mut roots = unsafe { evaluator.share_values(&[value]) }.ok()?;
        let root = roots.pop()?;
        let index = u32::try_from(builder.strings.len()).ok()?;
        builder.strings.push(root);
        builder.string_index.insert(value.bits(), index);
        Some(index)
    }

    fn push_current_row_glyph(&mut self, point_idx: usize, glyph: PresentedDisplayStringGlyph) {
        self.ensure_building()
            .current_row_glyphs
            .push((point_idx, glyph));
    }

    fn push_current_row_margin(&mut self, margin: CurrentRowMarginString) {
        self.ensure_building().current_row_margins.push(margin);
    }

    fn push_committed_glyph(&mut self, glyph: PresentedDisplayStringGlyph) {
        self.ensure_building().committed_glyphs.push(glyph);
    }

    fn current_row_lengths(&self) -> CurrentRowStringLengths {
        match self {
            Self::Building(builder) => CurrentRowStringLengths {
                glyphs: builder.current_row_glyphs.len(),
                margins: builder.current_row_margins.len(),
            },
            Self::ReusedFrozen(_) => CurrentRowStringLengths::default(),
        }
    }

    fn truncate_current_row(&mut self, lengths: CurrentRowStringLengths) {
        if let Self::Building(builder) = self {
            builder.current_row_glyphs.truncate(lengths.glyphs);
            builder.current_row_margins.truncate(lengths.margins);
        }
    }

    /// Finish the current row, which is OUTPUT_ROW of the window.
    fn commit_current_row(&mut self, output_row: i64) {
        if let Self::Building(builder) = self {
            builder
                .committed_glyphs
                .extend(builder.current_row_glyphs.drain(..).map(|(_, glyph)| glyph));
            builder
                .committed_margins
                .extend(builder.current_row_margins.drain(..).map(|margin| {
                    PresentedMarginString {
                        row: output_row,
                        source: margin.source,
                        string_index: margin.string_index,
                    }
                }));
        }
    }

    fn truncate_current_row_points(&mut self, len: usize) {
        if let Self::Building(builder) = self {
            builder
                .current_row_glyphs
                .retain(|(point_idx, _)| *point_idx < len);
        }
    }

    fn push_reused(&mut self, sources: PresentedWindowDisplayStrings) {
        if sources.is_empty() {
            return;
        }
        let builder = self.ensure_building();
        let Ok(base) = u32::try_from(builder.strings.len()) else {
            return;
        };
        for (offset, root) in sources.strings().iter().enumerate() {
            if let (Some(value), Some(index)) = (
                root.value_on_current_mutator(),
                u32::try_from(offset)
                    .ok()
                    .and_then(|offset| base.checked_add(offset)),
            ) {
                builder.string_index.entry(value.bits()).or_insert(index);
            }
        }
        builder.strings.extend(sources.strings().iter().cloned());
        builder
            .committed_glyphs
            .extend(sources.glyphs().iter().copied().map(|mut glyph| {
                glyph.string_index = glyph.string_index.saturating_add(base);
                glyph
            }));
        builder
            .committed_margins
            .extend(sources.margins().iter().copied().map(|mut margin| {
                margin.string_index = margin.string_index.saturating_add(base);
                margin
            }));
    }

    fn finish(self, evaluator: &Context) -> PresentedWindowDisplayStrings {
        match self {
            Self::Building(builder) => {
                let DisplayStringBuilder {
                    mut strings,
                    string_index: _,
                    mut committed_glyphs,
                    committed_margins,
                    current_row_glyphs,
                    // Only a finished row has a place in the window.
                    current_row_margins: _,
                } = builder;
                committed_glyphs.extend(current_row_glyphs.into_iter().map(|(_, glyph)| glyph));
                if strings.is_empty()
                    || (committed_glyphs.is_empty() && committed_margins.is_empty())
                {
                    return PresentedWindowDisplayStrings::default();
                }
                if let Err(error) =
                    PresentedWindowDisplayStrings::coalesce_roots(&mut strings, evaluator)
                {
                    tracing::error!(?error, "failed to coalesce window display-string roots");
                }
                PresentedWindowDisplayStrings::with_margins(
                    strings,
                    committed_glyphs,
                    committed_margins,
                )
            }
            Self::ReusedFrozen(sources) => sources,
        }
    }
}

/// Native source-byte observation; Unknown never authorizes an EOB shortcut.
#[derive(Clone, Copy, Debug)]
pub(crate) enum MiniPrecedingZvByte {
    AtBufferStart,
    LineFeed,
    OtherByte,
    Unknown,
}

static_assertions::assert_impl_all!(MiniPrecedingZvByte: Copy, Send, Sync);
const _: () = assert!(std::mem::size_of::<MiniPrecedingZvByte>() == 1);

impl From<u8> for MiniPrecedingZvByte {
    fn from(byte: u8) -> Self {
        match byte {
            b'\n' => Self::LineFeed,
            _ => Self::OtherByte,
        }
    }
}

/// The current row pen's relation to its first visible text-area origin.
/// An absent current row carries no permission to use the empty-row shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowVisibleStartPosition {
    Unavailable,
    AtOrBefore,
    After,
}

static_assertions::assert_impl_all!(RowVisibleStartPosition: Copy, Send, Sync);
const _: () = assert!(std::mem::size_of::<RowVisibleStartPosition>() == 1);

/// Numeric facts of one exclusive speculative emitter. They are discarded
/// with that emitter on retry/completion, never published in the glyph matrix
/// or shared with a mutator/retained cache.
#[derive(Clone, Copy, Debug)]
pub(crate) enum AutomaticMiniRowEnd {
    Ordinary,
    Truncated,
}

static_assertions::assert_impl_all!(AutomaticMiniRowEnd: Copy, Send, Sync);
const _: () = assert!(std::mem::size_of::<AutomaticMiniRowEnd>() == 1);

impl MiniPrecedingZvByte {
    /// Called only for a completed empty current row at/before first-visible X
    /// in TRUNCATE mode. Keep GNU's mover and final-height guards distinct.
    pub(crate) fn automatic_tail_height(
        self,
        previous_row: AutomaticMiniRowEnd,
        height_px: neomacs_display_protocol::types::Px,
    ) -> crate::output::window_state::AutomaticMiniTailHeight {
        use crate::output::window_state::AutomaticMiniTailHeight;
        match previous_row {
            AutomaticMiniRowEnd::Truncated => match self {
                // move_it_to:11122–11145 exits before Y advance/metrics reset
                // after a clipped final string line, including true ZV_BYTE==1.
                Self::AtBufferStart | Self::OtherByte => {
                    AutomaticMiniTailHeight::TruncatedLineStop { height_px }
                }
                Self::LineFeed | Self::Unknown => AutomaticMiniTailHeight::CurrentRow,
            },
            AutomaticMiniRowEnd::Ordinary => match self {
                // resize_mini_window:13355–13368 suppresses last_height only
                // for a real preceding non-LF byte, never merely empty BEGV..ZV.
                Self::OtherByte => AutomaticMiniTailHeight::ZeroMetricsTruncatedEnd { height_px },
                Self::AtBufferStart | Self::LineFeed | Self::Unknown => {
                    AutomaticMiniTailHeight::CurrentRow
                }
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CanonicalHscrollHiddenAnchor {
    buffer_pos: LispCharPos1,
    string_charpos: Option<u32>,
    x: f32,
    col: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct CanonicalHscrollProjection {
    source_col_origin: Option<usize>,
    paint_shift_px: f32,
    partial_tab_px: f32,
    hidden_anchor: Option<CanonicalHscrollHiddenAnchor>,
    hidden_query_point: Option<usize>,
    line_number_query_marker_published: bool,
    scrolled_start: Option<neovm_core::window::ScrolledLineStart>,
}

struct CanonicalGraphicalHscrollTemplate {
    scroll_px: f32,
    configured_columns: usize,
    char_width: f32,
    marker: Option<Glyph>,
}

struct CanonicalGraphicalHscroll {
    row: usize,
    body_x: f32,
    text_area_left: f32,
    row_y: f32,
    scroll_px: f32,
    configured_columns: usize,
    char_width: f32,
    protected_text_glyphs: usize,
    marker: Option<Glyph>,
    left_fringe_width: f32,
    right_fringe_width: f32,
    units: TextGeometryUnits,
    projection: CanonicalHscrollProjection,
    glyphless_advances: Vec<DisplayRowGlyphlessAdvance>,
    cropped: bool,
}

/// Where the walk over the buffer stood when it finished a row, GNU's
/// `IT_CHARPOS (*it)` at the end of `display_line`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowWalkEnd {
    /// The text goes on from here in the next row.
    NextRow(LayoutCharPos0),
    /// The accessible text ended in the row.
    AccessibleEnd(LayoutCharPos0),
}

impl RowWalkEnd {
    fn charpos(self) -> LayoutCharPos0 {
        match self {
            Self::NextRow(charpos) | Self::AccessibleEnd(charpos) => charpos,
        }
    }
}

struct CropCanonicalGraphicalHscroll<'a> {
    clip: &'a mut CanonicalGraphicalHscroll,
    /// Whether the walk moved on in the buffer from the row's start.
    walk_moved: bool,
    walk_end: RowWalkEnd,
}

impl crate::output::row_request::DisplayCurrentRowMutation for CropCanonicalGraphicalHscroll<'_> {
    type Output = ();

    fn apply(self, row: &mut GlyphRow) {
        let clip = self.clip;
        let crop = GraphicalHscrollRowClip::new(
            clip.scroll_px,
            clip.protected_text_glyphs,
            clip.char_width,
        )
        .apply(row, &clip.glyphless_advances);
        row.hidden_line_end = crop.hidden_line_end;
        let text = &mut row.glyphs[GlyphArea::Text.index()];
        if clip.projection.partial_tab_px > 0.0 {
            if let Some(first) = text.get_mut(clip.protected_text_glyphs) {
                if let GlyphType::Stretch { width_cols } = &mut first.glyph_type {
                    let original_width = first.pixel_width;
                    let hidden = clip.projection.partial_tab_px.min(original_width);
                    let removed_cols = if original_width > 0.0 {
                        (hidden / original_width * f32::from(*width_cols)).floor() as u16
                    } else {
                        0
                    };
                    first.pixel_width = (original_width - hidden).max(0.0);
                    *width_cols = width_cols.saturating_sub(removed_cols).max(1);
                    if clip.protected_text_glyphs == 0 {
                        // The proven TAB's hidden blank advance is now removed
                        // from its primitive, rather than a negative row origin
                        // that finalized physical geometry clamps to zero.
                        row.pixel_x = 0.0;
                    }
                }
            }
        }
        // `IT_CHARPOS (*it) != CHARPOS (row->start.pos)` (src/xdisp.c:26718):
        // a newline alone moves the walk, a string from Lisp does not.
        row.truncated_left = self.walk_moved;
        if matches!(self.walk_end, RowWalkEnd::AccessibleEnd(_))
            && row.glyphs[GlyphArea::Text.index()].len() <= clip.protected_text_glyphs
        {
            // The iterator is at the end of the text when it comes to the
            // line number, which leaves blanks there
            // (`maybe_produce_line_number`).
            for glyph in &mut row.glyphs[GlyphArea::Text.index()] {
                if let GlyphType::Char { ch } = &mut glyph.glyph_type {
                    *ch = ' ';
                }
            }
        }
        row.hash = 0;
        clip.cropped = true;
    }
}

/// GNU `insert_left_trunc_glyphs` on a terminal, where a glyph is one cell:
/// the marker takes the first cell, and all cells of a wide character.
///
/// Whatever it covers stays where it is. GNU's matrix has all cells of a wide
/// character or a `space` that starts left of the window, while its iterator
/// counts from the true start, which is the row's `pixel_x`.
fn overlay_marker_on_cells(text: &mut Vec<Glyph>, marker: Glyph) {
    if let Some(first) = text.first_mut()
        && let GlyphType::Stretch { width_cols } = &mut first.glyph_type
        && *width_cols > 1
    {
        first.pixel_width -= first.pixel_width / f32::from(*width_cols);
        *width_cols -= 1;
        text.insert(0, marker);
        return;
    }
    let padding = text
        .iter()
        .skip(1)
        .take_while(|glyph| glyph.padding)
        .count();
    let covered = text.len().min(1 + padding);
    text.splice(0..covered, std::iter::repeat_n(marker, covered.max(1)));
}

struct InstallCanonicalGraphicalHscrollMarker<'a> {
    clip: &'a mut CanonicalGraphicalHscroll,
}

impl crate::output::row_request::DisplayCurrentRowMutation
    for InstallCanonicalGraphicalHscrollMarker<'_>
{
    type Output = ();

    fn apply(self, row: &mut GlyphRow) {
        let clip = self.clip;
        let text = &mut row.glyphs[GlyphArea::Text.index()];
        if let Some(mut marker) = clip.marker.take().filter(|_| row.truncated_left) {
            if clip.protected_text_glyphs > 0 {
                if let Some(first) = text.first_mut() {
                    marker.provenance = first.provenance;
                    *first = marker;
                }
            } else if clip.units == TextGeometryUnits::TerminalCells {
                overlay_marker_on_cells(text, marker);
            } else if !text
                .first()
                .is_some_and(|glyph| matches!(glyph.glyph_type, GlyphType::Image { .. }))
            {
                // GNU display_line keeps an image at the actual first TEXT
                // glyph instead of overwriting it with a truncation marker
                // (xdisp.c:26717). A protected line-number prefix is handled
                // above because it, rather than the image, owns that glyph.
                // GNU insert_left_trunc_glyphs aligns the marker at the window
                // edge, overwriting enough complete glyphs to fit its width.
                let marker_width = marker.materialized_pixel_advance(clip.char_width);
                let mut overwritten = 0;
                let mut width = 0.0;
                while overwritten < text.len() && width < marker_width {
                    width += text[overwritten].materialized_pixel_advance(clip.char_width);
                    overwritten += 1;
                }
                while overwritten < text.len() && text[overwritten].padding {
                    overwritten += 1;
                }
                text.splice(0..overwritten, std::iter::once(marker));
                row.pixel_x = 0.0;
            }
        }
        row.hash = 0;
    }
}

pub(crate) struct WindowOutputEmitter {
    sync_attempt: restart_sync::SyncAttempt,
    canonical_graphical_hscroll: Option<CanonicalGraphicalHscroll>,
    canonical_graphical_hscroll_template: Option<CanonicalGraphicalHscrollTemplate>,
    query_target: Option<LayoutCharPos0>,
    // A stable buffer glyph completed a position query inside this row.
    // This is a prefix observation, never proof of a complete final row.
    query_target_reached: bool,
    measurement_stop_after_charpos: Option<LayoutCharPos0>,
    measurement_stop_reached: bool,
    collect_query_restarts: bool,
    query_restart_rows: Vec<(LispCharPos1, i64)>,
    /// Whether output-cursor updates are mirrored into the live evaluator
    /// window while this emitter is being built. Production frame layout is
    /// speculative and keeps this false; focused lifecycle tests can use the
    /// live mode to exercise GNU-shaped output-cursor operations directly.
    publish_live: bool,
    frame_id: neovm_core::window::FrameId,
    window_id: neovm_core::window::WindowId,
    /// The base directions of this window's text rows. `None` for a producer
    /// of chrome rows, which have no paragraphs.
    row_directions: Option<crate::row_directions::RowDirections>,
    geometry: WindowRowGeometry,
    margin_blanks: neovm_core::window::MarginBlanks,
    eob_overlay_motion: neovm_core::window::EobOverlayMotionCoverage,
    current_automatic_mini_row_end: AutomaticMiniRowEnd,
    previous_automatic_mini_row_end: AutomaticMiniRowEnd,
    // Extent cannot outlive its position within the producer.
    logical_cursor: Option<(
        WindowCursorPos,
        Option<neovm_core::window::LogicalCursorDimensions>,
    )>,
    phys_cursor: Option<WindowCursorSnapshot>,
    chrome_strings: WindowChromeStringState,
    display_strings: WindowDisplayStringState,
    active_display_string_index: Option<u32>,
    pending_display_string_row_end: Option<DisplayStringGlyphPos>,
}

/// One exclusive observation of every ordered string at an EOB anchor.
/// Construction stays with the emitter and completion consumes the token.
pub(crate) struct EobOverlayMotionStart {
    window: neovm_core::window::WindowId,
    anchor: LispCharPos1,
    first_row: usize,
}

impl DisplayProgressSink for WindowOutputEmitter {
    #[cfg(test)]
    fn emit_text_progress(
        &mut self,
        evaluator: &mut Context,
        output: TextRowOutput,
        progress: &DisplayRowAppendProgress,
    ) {
        self.emit_source_slot_spans(evaluator, output, &progress.slots(), progress.end());
    }

    fn emit_chrome_progress(&mut self, evaluator: &mut Context, progress: ChromeRowProgress) {
        let output = progress.output();
        self.begin_chrome_row(evaluator, output.row(), output.y());
        self.move_chrome_output_to(evaluator, output.row(), progress.progress());
        self.push_chrome_row_progress(progress.progress());
    }
}

impl WindowOutputEmitter {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_canonical_graphical_hscroll(
        &mut self,
        row: usize,
        body_x: f32,
        text_area_left: f32,
        row_y: f32,
        scroll_px: f32,
        configured_columns: usize,
        char_width: f32,
        protected_text_glyphs: usize,
        marker: Option<Glyph>,
        left_fringe_width: f32,
        right_fringe_width: f32,
        units: TextGeometryUnits,
    ) {
        if self
            .canonical_graphical_hscroll
            .as_ref()
            .is_some_and(|clip| clip.row == row)
        {
            return;
        }
        self.canonical_graphical_hscroll_template = Some(CanonicalGraphicalHscrollTemplate {
            scroll_px,
            configured_columns,
            char_width,
            marker: marker.clone(),
        });
        self.canonical_graphical_hscroll = Some(CanonicalGraphicalHscroll {
            row,
            body_x,
            text_area_left,
            row_y,
            scroll_px,
            configured_columns,
            char_width,
            protected_text_glyphs,
            marker,
            left_fringe_width,
            right_fringe_width,
            units,
            projection: CanonicalHscrollProjection::default(),
            glyphless_advances: Vec::new(),
            cropped: false,
        });
    }

    /// Window settings survive an explicit newline inside a pushed string;
    /// active row projection starts only after that row's protected prefix.
    pub(crate) fn canonical_graphical_hscroll_settings(
        &self,
    ) -> Option<(f32, usize, f32, Option<Glyph>)> {
        self.canonical_graphical_hscroll_template
            .as_ref()
            .map(|settings| {
                (
                    settings.scroll_px,
                    settings.configured_columns,
                    settings.char_width,
                    settings.marker.clone(),
                )
            })
    }

    pub(crate) fn has_canonical_graphical_hscroll(&self, row: usize) -> bool {
        self.canonical_graphical_hscroll
            .as_ref()
            .is_some_and(|clip| clip.row == row)
    }

    /// Preserve admitted source motion that has no corresponding primitive.
    /// The absolute working-row boundary remains valid through shaping and is
    /// consumed only by the final publication crop.
    pub(crate) fn note_hscroll_glyphless_advances(
        &mut self,
        row: usize,
        advances: &[DisplayRowGlyphlessAdvance],
    ) {
        if let Some(clip) = self
            .canonical_graphical_hscroll
            .as_mut()
            .filter(|clip| clip.row == row && !clip.cropped)
        {
            clip.glyphless_advances.extend_from_slice(advances);
        }
    }

    /// Source iteration and shaping retain their original pen and column grid.
    /// Publish only visible source slots, at their row-local display columns.
    pub(crate) fn project_hscrolled_source_slots(
        &mut self,
        output: TextRowOutput,
        slots: &mut Vec<DisplayRowGlyphSlot>,
    ) {
        let Some(clip) = self
            .canonical_graphical_hscroll
            .as_mut()
            .filter(|clip| clip.row == output.row())
        else {
            return;
        };
        let mut hidden_query = None;
        let mut owned_head_query_width = None;
        // An element can own a hidden head and a visible suffix (^M). Keep
        // its query start independently of the suffix's paint/hit position.
        let mut hidden_owned_head: Option<(LispCharPos1, f32, i64, f32, f32)> = None;
        let mut first_buffer_pos = None;
        let target = self.query_target.map(LayoutCharPos0::get);
        for slot in slots {
            let x = slot.x_px(); // The canonical source pen is already shifted.
            let width = slot.width_px().max(0.0);
            let source_pos = match slot.source() {
                DisplaySourcePosition::Buffer { char_pos, .. } => {
                    let pos = LispCharPos1::new(char_pos.get() as i64 + 1);
                    first_buffer_pos.get_or_insert(pos);
                    Some((char_pos.get() as i64, pos))
                }
                _ => None,
            };
            if x < clip.body_x {
                if let Some((source, pos)) = source_pos {
                    if target == Some(source)
                        && clip.projection.hidden_query_point.is_none()
                        && hidden_query.is_none()
                    {
                        hidden_query = Some((
                            pos,
                            x - clip.body_x,
                            slot.col() as i64 - clip.configured_columns as i64,
                            slot.cell_height(output.height(), output.default_height()),
                        ));
                    }
                }
            }
            if x + width <= clip.body_x && (width > 0.0 || x < clip.body_x) {
                if clip.projection.source_col_origin.is_none()
                    && slot.display_string_origin().is_none()
                    && matches!(
                        slot.cursor_primitive_admission(),
                        Some(crate::display_row::builder::DisplayRowCursorAdmission::Emitted(_))
                    )
                    && let Some((_, pos)) = source_pos
                    && hidden_owned_head.is_none_or(|(owner, _, _, _, _)| owner != pos)
                {
                    hidden_owned_head = Some((
                        pos,
                        x - clip.body_x,
                        slot.col() as i64 - clip.configured_columns as i64,
                        slot.cell_height(output.height(), output.default_height()),
                        width,
                    ));
                }
                slot.mark_left_hscroll_hidden();
                continue;
            }
            if width > 0.0 && clip.projection.scrolled_start.is_none() {
                let start = (x - clip.body_x).min(0.0);
                let visible = width + start;
                // Beside a number the row shows the hidden part of any glyph
                // but a tab.
                let is_numbered = clip.protected_text_glyphs > 0;
                let shown = if is_numbered && !slot.is_tab() {
                    width
                } else {
                    visible
                };
                let counted = match clip.units {
                    TextGeometryUnits::TerminalCells if is_numbered => clip.char_width,
                    TextGeometryUnits::TerminalCells | TextGeometryUnits::Pixels => visible,
                };
                let px = |x: f32| x.round() as i64;
                let scrolled_start = neovm_core::window::ScrolledLineStart {
                    first_pos: source_pos.map(|(_, pos)| pos),
                    first_x: px(start),
                    first_end: px(visible),
                    rest_shown_x: px(clip.body_x - clip.text_area_left + shown),
                    lag: px(shown - counted),
                };
                clip.projection.scrolled_start = Some(scrolled_start);
                self.geometry.note_row_scrolled_start(scrolled_start);
            }
            let first_retained = clip.projection.source_col_origin.is_none();
            if first_retained {
                if target.is_none()
                    && hidden_query.is_none()
                    && clip.projection.hidden_query_point.is_none()
                    && slot.display_string_origin().is_none()
                    && matches!(
                        slot.cursor_primitive_admission(),
                        Some(crate::display_row::builder::DisplayRowCursorAdmission::Emitted(_))
                    )
                    && let Some((_, pos)) = source_pos
                    && hidden_owned_head.is_some_and(|(owner, _, _, _, _)| owner == pos)
                {
                    // Reuse the requested-target numeric publication path.
                    // Preserve the suffix's visible span and cursor candidate.
                    if let Some((owner, x, col, height, width)) = hidden_owned_head {
                        hidden_query = Some((owner, x, col, height));
                        owned_head_query_width = Some(width);
                    }
                }
                let hidden_px = (clip.body_x - x).max(0.0).min(width);
                let hidden_cols = if slot.is_tab() && width > 0.0 {
                    (hidden_px / width * slot.width_cols() as f32).floor() as usize
                } else {
                    0
                };
                clip.projection.source_col_origin = Some(slot.col().saturating_add(hidden_cols));
                if hidden_px > 0.0 {
                    if slot.is_tab() {
                        clip.projection.partial_tab_px = hidden_px;
                    } else if clip.protected_text_glyphs > 0 {
                        clip.projection.paint_shift_px = hidden_px;
                    }
                }
            }
            let origin = clip.projection.source_col_origin.unwrap_or(0);
            let projected_x = if first_retained && clip.protected_text_glyphs > 0 && slot.is_tab() {
                x.max(clip.body_x)
            } else {
                x + clip.projection.paint_shift_px
            };
            slot.project_horizontal(projected_x, slot.col().saturating_sub(origin));
            if x < clip.body_x {
                clip.projection.hidden_anchor =
                    source_pos.map(|(_, pos)| CanonicalHscrollHiddenAnchor {
                        buffer_pos: pos,
                        string_charpos: slot.display_string_charpos(),
                        x: projected_x,
                        col: slot.col(),
                    });
            }
        }
        if let Some(pos) = first_buffer_pos {
            self.geometry.note_row_hscroll_start(pos);
        }
        if let Some((pos, x, col, height)) = hidden_query {
            if let Some(clip) = self.canonical_graphical_hscroll.as_mut() {
                clip.projection.hidden_query_point = Some(self.geometry.display_point_len());
            }
            self.geometry.push_text_hidden_display_point(
                pos,
                x,
                output.glyph_y(),
                owned_head_query_width.unwrap_or_else(|| {
                    self.canonical_graphical_hscroll
                        .as_ref()
                        .map_or(1.0, |clip| clip.char_width)
                }),
                height,
                output.row(),
                col,
                match owned_head_query_width {
                    Some(_) => neovm_core::window::DisplayPointRole::QueryAnchor,
                    None => neovm_core::window::DisplayPointRole::Glyph,
                },
            );
        }
    }

    /// GNU's coordinate walk tests the first visible primitive before
    /// inserting line numbers. Preserve that iterator origin independently
    /// of whether a fringe or a TEXT glyph paints the truncation indication.
    /// The owned source span supplies the first retained position; its normal
    /// display point keeps its gutter-inclusive coordinates and string owner.
    fn publish_hscroll_line_number_query_marker(
        &mut self,
        buffer_pos: LispCharPos1,
        row: usize,
        height: f32,
    ) {
        let Some(clip) = self.canonical_graphical_hscroll.as_mut().filter(|clip| {
            clip.row == row
                && clip.protected_text_glyphs > 0
                && !clip.projection.line_number_query_marker_published
        }) else {
            return;
        };
        clip.projection.line_number_query_marker_published = true;
        self.geometry.push_text_overlaid_marker_point(
            buffer_pos,
            clip.text_area_left,
            clip.row_y,
            clip.char_width,
            height,
            row,
            0,
        );
    }

    fn project_source_end(&self, row: usize, x: f32, col: usize) -> (f32, usize) {
        let Some(clip) = self
            .canonical_graphical_hscroll
            .as_ref()
            .filter(|clip| clip.row == row)
        else {
            return (x, col);
        };
        let origin = clip
            .projection
            .source_col_origin
            .unwrap_or(clip.configured_columns);
        (
            (x + clip.projection.paint_shift_px).max(clip.body_x),
            col.saturating_sub(origin),
        )
    }

    fn crop_canonical_graphical_hscroll(
        &mut self,
        builder: &mut DisplayOutputBuilder,
        walk_end: RowWalkEnd,
    ) {
        let walk_moved = self.geometry.current_row_walk_start()
            != Some(LispCharPos1::new(walk_end.charpos().get() + 1));
        if let Some(clip) = self
            .canonical_graphical_hscroll
            .as_mut()
            .filter(|clip| !clip.cropped)
        {
            builder.apply_current_output_row_mutation(CropCanonicalGraphicalHscroll {
                clip,
                walk_moved,
                walk_end,
            });
            // Use the retained logical source context, as the old skipper did.
            // Freeze its direction before a neutral marker can replace a strong
            // source glyph; finalization consumes this same decision once.
            let Some(direction) = builder.resolve_current_row_paragraph_direction() else {
                return;
            };
            let corresponding_fringe = if direction.is_reversed() {
                clip.right_fringe_width
            } else {
                clip.left_fringe_width
            };
            if corresponding_fringe <= 0.0 {
                builder.apply_current_output_row_mutation(InstallCanonicalGraphicalHscrollMarker {
                    clip,
                });
            }
        }
    }

    /// Fast path for emitting a contiguous uniform-advance terminal ASCII buffer
    /// run when no canonical graphical hscroll or active display string is in
    /// effect: avoids per-character `for_each_source_slot_span` closure overhead
    /// and updates the output cursor once at the end of the run.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_emit_contiguous_ascii_buffer_run(
        &mut self,
        evaluator: &mut Context,
        output: TextRowOutput,
        start_char_pos: neovm_core::buffer::CharPos0,
        start: DisplayRowPosition,
        end: DisplayRowPosition,
        char_width: f32,
        count: usize,
    ) -> bool {
        if self.canonical_graphical_hscroll.is_some() || self.active_display_string_index.is_some()
        {
            return false;
        }
        if count == 0 {
            self.move_text_output_to(
                evaluator,
                output.row(),
                end.col(),
                output.row_y(),
                end.x_px(),
            );
            return true;
        }
        let start_buffer_pos = LispCharPos1::new(start_char_pos.get().saturating_add(1) as i64);
        self.geometry.push_contiguous_text_display_points(
            start_buffer_pos,
            start.x_px(),
            output.glyph_y(),
            char_width,
            output.height(),
            output.row(),
            start.col(),
            count,
        );
        self.move_text_output_to(
            evaluator,
            output.row(),
            end.col(),
            output.row_y(),
            end.x_px(),
        );
        true
    }

    pub(crate) fn emit_source_slot_spans(
        &mut self,
        evaluator: &mut Context,
        output: TextRowOutput,
        slots: &[crate::display_row::builder::DisplayRowGlyphSlot],
        end: DisplayRowPosition,
    ) {
        if !slots.is_empty() {
            self.geometry.reserve_points(slots.len());
        }
        let emitted_any = output.for_each_source_slot_span(slots, |span| {
            self.emit_text_output_span(evaluator, span);
        });
        if !emitted_any {
            self.move_text_output_to(
                evaluator,
                output.row(),
                end.col(),
                output.row_y(),
                end.x_px(),
            );
        }
    }

    #[cfg(test)]
    pub(crate) fn emit_text_output_spans(
        &mut self,
        evaluator: &mut Context,
        output: TextRowOutput,
        spans: Vec<TextOutputSpan>,
        end: DisplayRowPosition,
    ) {
        if spans.is_empty() {
            self.move_text_output_to(
                evaluator,
                output.row(),
                end.col(),
                output.row_y(),
                end.x_px(),
            );
            return;
        }
        self.geometry.reserve_points(spans.len());
        for span in spans {
            self.emit_text_output_span(evaluator, span);
        }
    }

    #[cfg(test)]
    pub(crate) fn new(
        frame_id: neovm_core::window::FrameId,
        window_id: neovm_core::window::WindowId,
        text_row_base: usize,
        text_x: f32,
        window_top: f32,
    ) -> Self {
        Self::new_with_publication_mode(
            frame_id,
            window_id,
            text_row_base,
            text_x,
            window_top,
            true,
        )
    }

    pub(crate) fn new_speculative(
        frame_id: neovm_core::window::FrameId,
        window_id: neovm_core::window::WindowId,
        text_row_base: usize,
        text_x: f32,
        window_top: f32,
    ) -> Self {
        Self::new_with_publication_mode(
            frame_id,
            window_id,
            text_row_base,
            text_x,
            window_top,
            false,
        )
    }

    fn new_with_publication_mode(
        frame_id: neovm_core::window::FrameId,
        window_id: neovm_core::window::WindowId,
        text_row_base: usize,
        text_x: f32,
        window_top: f32,
        publish_live: bool,
    ) -> Self {
        Self {
            sync_attempt: restart_sync::SyncAttempt::Inactive,
            canonical_graphical_hscroll: None,
            canonical_graphical_hscroll_template: None,
            publish_live,
            query_target: None,
            query_target_reached: false,
            measurement_stop_after_charpos: None,
            measurement_stop_reached: false,
            collect_query_restarts: false,
            query_restart_rows: Vec::new(),
            frame_id,
            window_id,
            row_directions: None,
            geometry: WindowRowGeometry::new(text_row_base, text_x, window_top),
            margin_blanks: neovm_core::window::MarginBlanks::Empty,
            eob_overlay_motion: neovm_core::window::EobOverlayMotionCoverage::NotObserved,
            current_automatic_mini_row_end: AutomaticMiniRowEnd::Ordinary,
            previous_automatic_mini_row_end: AutomaticMiniRowEnd::Ordinary,
            logical_cursor: None,
            phys_cursor: None,
            chrome_strings: WindowChromeStringState::Building(Vec::new()),
            display_strings: WindowDisplayStringState::empty(),
            active_display_string_index: None,
            pending_display_string_row_end: None,
        }
    }

    pub(crate) fn set_margin_blanks(&mut self, blanks: neovm_core::window::MarginBlanks) {
        self.margin_blanks = blanks;
    }

    pub(crate) fn set_row_directions(&mut self, directions: crate::row_directions::RowDirections) {
        self.row_directions = Some(directions);
    }

    pub(crate) fn set_query_target(&mut self, target: Option<LayoutCharPos0>) {
        self.query_target = target;
    }

    pub(crate) fn mark_query_target_reached(&mut self) {
        self.query_target_reached = true;
    }

    pub(crate) fn query_target_reached(&self) -> bool {
        self.query_target_reached
    }

    pub(crate) fn set_measurement_stop_after_charpos(&mut self, stop: Option<LayoutCharPos0>) {
        self.measurement_stop_after_charpos = stop;
    }

    pub(crate) fn mark_measurement_stop_reached(&mut self) {
        self.measurement_stop_reached = true;
    }

    pub(crate) fn measurement_stop_reached(&self) -> bool {
        self.measurement_stop_reached
    }

    pub(crate) fn set_collect_query_restarts(
        &mut self,
        enabled: bool,
        defaults: crate::display_row::geometry::DisplayRowGeometryDefaults,
    ) {
        self.collect_query_restarts = enabled;
        self.geometry.set_query_translation_tracking(
            enabled,
            defaults.text_y,
            defaults.height,
            defaults.ascent,
        );
    }

    pub(crate) fn note_query_row_advance(&mut self, height: f32, line_spacing: f32) {
        // Observe height before spacing is added, so fractional inputs cannot
        // cancel or disappear in the finished row's rounded metric.
        self.geometry.note_query_metrics(height, line_spacing);
    }

    pub(crate) fn collects_query_restarts(&self) -> bool {
        self.collect_query_restarts
    }

    pub(crate) fn note_query_restart(&mut self, source_start: LispCharPos1) {
        // Larger queries are ineligible for the bounded query cache. Avoid
        // growing their transient restart metadata without a bound as well.
        if self.collect_query_restarts
            && self.query_restart_rows.len() < 256
            && let Some(row) = self.geometry.current_output_row()
        {
            self.query_restart_rows.push((source_start, row));
        }
    }

    pub(crate) fn take_query_translation_proof(
        &mut self,
    ) -> crate::buffer_source::render_attempt::QueryTranslationProof {
        if !self.geometry.query_translation_is_exact() {
            self.query_restart_rows.clear();
            return crate::buffer_source::render_attempt::QueryTranslationProof::Inexact;
        }
        crate::buffer_source::render_attempt::QueryTranslationProof::Exact {
            restart_rows: std::mem::take(&mut self.query_restart_rows),
        }
    }

    pub(crate) fn seed_cursor_only_body(
        &mut self,
        rows: Vec<DisplayRowSnapshot>,
        points: Vec<DisplayPointSnapshot>,
        point_rows: Option<neovm_core::window::DisplayPointRows>,
    ) {
        self.geometry
            .seed_cursor_only_body(rows, points, point_rows)
    }

    pub(crate) fn push_reused_body(
        &mut self,
        rows: Vec<DisplayRowSnapshot>,
        points: Vec<DisplayPointSnapshot>,
        point_rows: Option<neovm_core::window::DisplayPointRows>,
    ) {
        self.geometry.push_reused_body(rows, points, point_rows)
    }

    pub(crate) fn set_body_row_base(&mut self, base: usize) {
        self.geometry.set_body_row_base(base)
    }

    pub(crate) fn normalize_body_start_cols(&mut self) {
        self.geometry.normalize_body_start_cols()
    }

    pub(crate) fn display_point_len(&self) -> usize {
        self.geometry.display_point_len()
    }

    pub(crate) fn truncate_display_points(&mut self, len: usize) {
        self.display_strings.truncate_current_row_points(len);
        self.geometry.truncate_display_points(len)
    }

    pub(crate) fn register_display_string(
        &mut self,
        evaluator: &Context,
        value: neovm_core::Value,
    ) -> Option<u32> {
        self.display_strings.register_string(evaluator, value)
    }

    /// The glyphs of SOURCE in a margin of the current row show the string
    /// registered as STRING_INDEX.
    pub(crate) fn note_margin_string(&mut self, source: GlyphStringSourceId, string_index: u32) {
        self.display_strings
            .push_current_row_margin(CurrentRowMarginString {
                source,
                string_index,
            });
    }

    pub(crate) fn set_active_display_string_index(&mut self, index: Option<u32>) -> Option<u32> {
        std::mem::replace(&mut self.active_display_string_index, index)
    }

    pub(crate) fn reuse_display_strings(&mut self, sources: PresentedWindowDisplayStrings) {
        self.display_strings = WindowDisplayStringState::ReusedFrozen(sources);
    }

    pub(crate) fn push_reused_display_strings(&mut self, sources: PresentedWindowDisplayStrings) {
        self.display_strings.push_reused(sources);
    }

    pub(crate) fn rows(&self) -> &[DisplayRowSnapshot] {
        self.geometry.rows()
    }

    #[cfg(test)]
    pub(crate) fn point_for_buffer_pos(&self, pos: LispCharPos1) -> Option<DisplayPointSnapshot> {
        self.geometry.point_for_buffer_pos(pos)
    }

    pub(crate) fn point_for_lisp_buffer_pos(
        &self,
        pos: LispCharPos1,
    ) -> Option<DisplayPointSnapshot> {
        self.geometry.point_for_lisp_buffer_pos(pos)
    }

    pub(crate) fn last_point_right_edge_for_lisp_buffer_pos_on_row(
        &self,
        row: i64,
        pos: LispCharPos1,
    ) -> Option<i64> {
        self.geometry
            .last_point_right_edge_for_lisp_buffer_pos_on_row(row, pos)
    }

    pub(crate) fn max_glyph_height_on_row_before_pos(
        &self,
        row: i64,
        pos: LispCharPos1,
    ) -> Option<i64> {
        self.geometry.max_glyph_height_on_row_before_pos(row, pos)
    }

    pub(crate) fn row_metrics(&self) -> &[RowMetricsSnapshot] {
        self.geometry.row_metrics()
    }

    pub(crate) fn current_row_display_positions(
        &self,
    ) -> (Option<LispCharPos1>, Option<LispCharPos1>) {
        self.geometry.current_row_display_positions()
    }

    pub(crate) fn restore_current_row_display_positions(
        &mut self,
        first: Option<LispCharPos1>,
        last: Option<LispCharPos1>,
    ) {
        self.geometry
            .restore_current_row_display_positions(first, last)
    }

    pub(crate) fn restore_current_row_pen(
        &mut self,
        position: crate::display_row::builder::DisplayRowPosition,
    ) {
        let row = self
            .canonical_graphical_hscroll
            .as_ref()
            .map_or(0, |clip| clip.row);
        let (x, col) = self.project_source_end(row, position.x_px(), position.col());
        self.geometry.restore_current_row_pen(x, col);
    }

    /// Capture the emitter's current-row progress (display points, row buffer
    /// bounds, and pen) so a rolled-back row attempt restores all three
    /// atomically instead of leaving stale `DisplayRowSnapshot` geometry.
    pub(crate) fn capture_row_progress(
        &self,
        row_position: crate::display_row::builder::DisplayRowPosition,
    ) -> RowOutputProgressCheckpoint {
        RowOutputProgressCheckpoint {
            display_point_len: self.display_point_len(),
            row_display_positions: self.current_row_display_positions(),
            row_position,
            hscroll_projection: self
                .canonical_graphical_hscroll
                .as_ref()
                .map(|clip| clip.projection),
            hscroll_glyphless_advance_len: self
                .canonical_graphical_hscroll
                .as_ref()
                .map_or(0, |clip| clip.glyphless_advances.len()),
            display_string_lengths: Some(self.display_strings.current_row_lengths()),
        }
    }

    /// Restore the emitter's current-row display points, buffer bounds, and
    /// pen to `checkpoint` atomically.
    pub(crate) fn restore_row_progress(&mut self, checkpoint: RowOutputProgressCheckpoint) {
        if let Some(clip) = self.canonical_graphical_hscroll.as_mut() {
            clip.projection = checkpoint.hscroll_projection.unwrap_or_default();
            clip.glyphless_advances
                .truncate(checkpoint.hscroll_glyphless_advance_len);
        }
        if let Some(lengths) = checkpoint.display_string_lengths {
            self.geometry
                .truncate_display_points(checkpoint.display_point_len);
            self.display_strings.truncate_current_row(lengths);
        } else {
            self.truncate_display_points(checkpoint.display_point_len);
        }
        self.restore_current_row_display_positions(
            checkpoint.row_display_positions.0,
            checkpoint.row_display_positions.1,
        );
        self.restore_current_row_pen(checkpoint.row_position);
    }

    pub(crate) fn note_automatic_mini_row_truncation(&mut self) {
        self.current_automatic_mini_row_end = AutomaticMiniRowEnd::Truncated;
    }

    pub(crate) fn previous_automatic_mini_row_end(&self) -> AutomaticMiniRowEnd {
        self.previous_automatic_mini_row_end
    }

    pub(crate) fn current_row_visible_start_position(&self) -> RowVisibleStartPosition {
        self.geometry.current_row_visible_start_position()
    }

    pub(crate) fn current_row_has_output(&self) -> bool {
        self.geometry.current_row_has_output()
    }

    fn begin_current_row_progress(
        &mut self,
        display_row_index: Option<usize>,
        row: i64,
        col: i64,
        y: i64,
        x: i64,
    ) {
        self.geometry
            .begin_current_row_progress(display_row_index, row, col, y, x)
    }

    fn update_current_row_progress(&mut self, row: i64, col: i64, y: i64, x: i64) {
        self.geometry.update_current_row_progress(row, col, y, x)
    }

    fn with_live_update<T>(
        &self,
        evaluator: &mut Context,
        f: impl FnOnce(&mut neovm_core::window::WindowOutputUpdate<'_>) -> T,
    ) -> Option<T> {
        if !self.publish_live {
            return None;
        }
        let frame = evaluator.frame_manager_mut().get_mut(self.frame_id)?;
        let mut update = frame.window_output_update(self.window_id)?;
        Some(f(&mut update))
    }

    pub(crate) fn note_display_buffer_pos(&mut self, buffer_pos: LispCharPos1) {
        self.geometry.note_display_buffer_pos(buffer_pos)
    }

    pub(crate) fn note_display_string_row_end(
        &mut self,
        buffer_pos: LispCharPos1,
        cell: Option<DisplayRowTerminatorCell>,
        string_pos: Option<DisplayStringGlyphPos>,
    ) {
        self.pending_display_string_row_end = string_pos;
        self.geometry.note_display_string_row_end(buffer_pos, cell)
    }

    pub(crate) fn note_display_string_wrap(&mut self, buffer_pos: LispCharPos1) {
        self.geometry.note_display_string_wrap(buffer_pos)
    }

    pub(crate) fn note_overlay_string_row_end(
        &mut self,
        buffer_pos: LispCharPos1,
        kind: crate::display_origin::OverlayStringKind,
        cell: Option<DisplayRowTerminatorCell>,
        string_pos: Option<DisplayStringGlyphPos>,
        continues_replacement: bool,
    ) {
        self.pending_display_string_row_end = string_pos;
        self.geometry
            .note_overlay_string_row_end(buffer_pos, kind, cell, continues_replacement)
    }

    pub(crate) fn mark_eob_overlay_motion_incomplete(&mut self, anchor: LispCharPos1) {
        self.eob_overlay_motion =
            neovm_core::window::EobOverlayMotionCoverage::Incomplete { anchor };
    }

    pub(crate) fn begin_eob_overlay_motion(
        &mut self,
        anchor: LispCharPos1,
        first_row: usize,
    ) -> EobOverlayMotionStart {
        self.mark_eob_overlay_motion_incomplete(anchor);
        EobOverlayMotionStart {
            window: self.window_id,
            anchor,
            first_row,
        }
    }

    pub(crate) fn complete_eob_overlay_motion(
        &mut self,
        start: EobOverlayMotionStart,
        completion_row: usize,
    ) {
        use neovm_core::window::{CompletedEobOverlayMotionExtent, EobOverlayMotionCoverage};
        if start.window != self.window_id
            || self.eob_overlay_motion
                != (EobOverlayMotionCoverage::Incomplete {
                    anchor: start.anchor,
                })
        {
            return;
        }
        if let Some(extent) = CompletedEobOverlayMotionExtent::from_physical_rows(
            start.anchor,
            start.first_row,
            completion_row,
        ) {
            self.eob_overlay_motion = EobOverlayMotionCoverage::Complete(extent);
        }
    }

    pub(crate) fn note_row_hscroll_start(&mut self, buffer_pos: LispCharPos1) {
        self.geometry.note_row_hscroll_start(buffer_pos)
    }

    pub(crate) fn note_row_invisible_prefix_start(&mut self, buffer_pos: LispCharPos1) {
        self.geometry.note_row_invisible_prefix_start(buffer_pos)
    }

    pub(crate) fn note_invisible_fontification_stop(
        &mut self,
        start: LispCharPos1,
        end: LispCharPos1,
    ) {
        self.geometry.note_invisible_fontification_stop(start, end)
    }

    pub(crate) fn note_row_terminator(&mut self, terminator: DisplayRowTerminator) {
        // A fully hidden prefix can leave only the newline's deferred slot.
        // Publish its query origin before row geometry closes that slot.
        if let Some(row) = self
            .canonical_graphical_hscroll
            .as_ref()
            .map(|clip| clip.row)
        {
            self.publish_hscroll_line_number_query_marker(
                terminator.pos,
                row,
                terminator.cell.height,
            );
        }
        self.geometry.note_row_terminator(terminator)
    }

    pub(crate) fn note_current_row_line_number_cols(&mut self, cols: usize) {
        self.geometry.note_current_row_line_number_cols(cols)
    }

    pub(crate) fn note_window_line_number_cols(&mut self, cols: i64) {
        self.geometry.note_window_line_number_cols(cols)
    }

    pub(crate) fn note_window_line_number_pixels(&mut self, pixels: f32) {
        self.geometry.note_window_line_number_pixels(pixels)
    }

    pub(crate) fn note_window_line_number_row_capacity(&mut self, rows: i64) {
        self.geometry.note_window_line_number_row_capacity(rows)
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_display_point(
        &mut self,
        buffer_pos: LispCharPos1,
        glyph_x: f32,
        glyph_y: f32,
        width: f32,
        height: f32,
        row: i64,
        col: usize,
    ) {
        self.geometry
            .push_display_point(buffer_pos, glyph_x, glyph_y, width, height, row, col)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_text_display_point(
        &mut self,
        buffer_pos: LispCharPos1,
        glyph_x: f32,
        glyph_y: f32,
        width: f32,
        height: f32,
        row: usize,
        col: usize,
    ) {
        if let Some(clip) = self
            .canonical_graphical_hscroll
            .as_ref()
            .filter(|clip| clip.row == row)
        {
            if glyph_x < clip.body_x {
                if self
                    .query_target
                    .is_some_and(|target| target.get() + 1 == buffer_pos.as_i64())
                {
                    self.geometry.push_text_hidden_display_point(
                        buffer_pos,
                        glyph_x - clip.body_x,
                        glyph_y,
                        width,
                        height,
                        row,
                        col as i64 - clip.configured_columns as i64,
                        neovm_core::window::DisplayPointRole::Glyph,
                    );
                }
                return;
            }
        }
        self.publish_hscroll_line_number_query_marker(buffer_pos, row, height);
        let (glyph_x, col) = self.project_source_end(row, glyph_x, col);
        self.geometry
            .push_text_display_point(buffer_pos, glyph_x, glyph_y, width, height, row, col)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_text_overlaid_marker_point(
        &mut self,
        buffer_pos: LispCharPos1,
        glyph_x: f32,
        glyph_y: f32,
        width: f32,
        height: f32,
        row: usize,
        col: usize,
    ) {
        self.geometry
            .push_text_overlaid_marker_point(buffer_pos, glyph_x, glyph_y, width, height, row, col)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_text_overlay_string_point(
        &mut self,
        buffer_pos: LispCharPos1,
        glyph_x: f32,
        glyph_y: f32,
        width: f32,
        height: f32,
        row: usize,
        col: usize,
        string_pos: Option<DisplayStringGlyphPos>,
    ) {
        let point_idx = self.geometry.display_point_len();
        if let Some(glyph) = self.geometry.push_text_overlay_string_point(
            buffer_pos, glyph_x, glyph_y, width, height, row, col, string_pos,
        ) {
            self.display_strings
                .push_current_row_glyph(point_idx, glyph);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_text_insertion_boundary(
        &mut self,
        buffer_pos: LispCharPos1,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        row: usize,
        col: usize,
    ) {
        self.publish_hscroll_line_number_query_marker(buffer_pos, row, height);
        let (x, col) = self.project_source_end(row, x, col);
        self.geometry
            .push_text_insertion_boundary(buffer_pos, x, y, width, height, row, col)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_sourceless_text_insertion_boundary(
        &mut self,
        buffer_pos: LispCharPos1,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        row: usize,
        col: usize,
    ) {
        let (x, col) = self.project_source_end(row, x, col);
        self.geometry
            .push_sourceless_text_insertion_boundary(buffer_pos, x, y, width, height, row, col)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn emit_text_span(
        &mut self,
        evaluator: &mut Context,
        buffer_pos: LispCharPos1,
        row: usize,
        row_y: f32,
        glyph_x: f32,
        glyph_y: f32,
        width: f32,
        height: f32,
        start_col: usize,
        end_col: usize,
    ) {
        self.geometry
            .push_text_display_point(buffer_pos, glyph_x, glyph_y, width, height, row, start_col);
        // A zero-advance span keeps its display point but must not move the
        // output cursor.  Composition members are published at the composite
        // glyph's start so their buffer positions stay addressable; moving the
        // pen back there would shrink the finished row's end_x below the
        // composite's own advance (issue #785: string-pixel-width "جا" = 0).
        if width > 0.0 || end_col > start_col {
            self.move_projected_text_output_to(
                evaluator,
                row,
                end_col,
                row_y,
                glyph_x + width.max(0.0),
            );
        }
    }

    fn emit_text_output_span(&mut self, evaluator: &mut Context, span: TextOutputSpan) {
        let start = span.start();
        let end = span.end();
        self.publish_hscroll_line_number_query_marker(span.buffer_pos(), span.row(), span.height());
        let hidden = self.canonical_graphical_hscroll.as_ref().filter(|clip| {
            clip.row == span.row()
                && clip.projection.hidden_anchor
                    == Some(CanonicalHscrollHiddenAnchor {
                        buffer_pos: span.buffer_pos(),
                        string_charpos: span.display_string_charpos(),
                        x: start.x_px(),
                        col: start.col(),
                    })
        });
        // On a terminal the mark covers the first shown cell of an element that
        // starts left of the window. A click on the mark is one on the element.
        let edge = hidden
            .filter(|clip| {
                clip.units == TextGeometryUnits::TerminalCells && clip.protected_text_glyphs == 0
            })
            .map(|clip| (clip.body_x, clip.char_width));
        let point_idx = hidden
            .and_then(|clip| clip.projection.hidden_query_point)
            .unwrap_or_else(|| self.geometry.display_point_len());
        if hidden.is_some() {
            if let Some((x, width)) = edge {
                self.geometry.push_text_overlaid_marker_point(
                    span.buffer_pos(),
                    x,
                    span.glyph_y(),
                    width,
                    span.height(),
                    span.row(),
                    0,
                );
            }
            self.move_projected_text_output_to(
                evaluator,
                span.row(),
                end.col(),
                span.row_y(),
                end.x_px(),
            );
        } else {
            self.emit_text_span(
                evaluator,
                span.buffer_pos(),
                span.row(),
                span.row_y(),
                start.x_px(),
                span.glyph_y(),
                end.x_px() - start.x_px(),
                span.height(),
                start.col(),
                end.col(),
            );
        }
        if let (Some(string_index), Some(charpos)) = (
            self.active_display_string_index,
            span.display_string_charpos(),
        ) {
            let output_row = self.geometry.text_row_base + span.row() as i64;
            let rel_x =
                crate::glyph_advance::round_signed_px_i64(start.x_px() - self.geometry.text_x);
            let output_col = start
                .col()
                .saturating_add(self.geometry.current_row_line_number_cols())
                as i64;
            self.display_strings.push_current_row_glyph(
                point_idx,
                PresentedDisplayStringGlyph {
                    row: output_row,
                    x: rel_x,
                    col: output_col,
                    buffer_pos: span.buffer_pos(),
                    string_index,
                    charpos,
                },
            );
        }
    }

    pub(crate) fn begin_row_output(
        &mut self,
        evaluator: &mut Context,
        row: i64,
        col: i64,
        y: i64,
        x: i64,
    ) {
        self.begin_current_row_progress(None, row, col, y, x);
        let _ = self.with_live_update(evaluator, |update| {
            update.output_cursor_to_coords(row, col, y, x)
        });
    }

    #[cfg(test)]
    pub(crate) fn begin_display_text_row(
        &mut self,
        evaluator: &mut Context,
        display_row_index: usize,
        row: usize,
        col: usize,
        y: f32,
        x: f32,
    ) {
        self.begin_display_text_row_with_walk_start(
            evaluator,
            display_row_index,
            row,
            col,
            y,
            x,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_display_text_row_with_walk_start(
        &mut self,
        evaluator: &mut Context,
        display_row_index: usize,
        row: usize,
        col: usize,
        y: f32,
        x: f32,
        walk_start: Option<LispCharPos1>,
    ) {
        self.current_automatic_mini_row_end = AutomaticMiniRowEnd::Ordinary;
        self.canonical_graphical_hscroll = None;
        self.geometry.note_query_y(y);
        let output_row = self.geometry.text_row_base + row as i64;
        let output_col = col as i64;
        let output_y = (y - self.geometry.window_top).round() as i64;
        let output_x = (x - self.geometry.text_x).round() as i64;
        self.geometry.begin_current_row_progress_with_walk_start(
            Some(display_row_index),
            output_row,
            output_col,
            output_y,
            output_x,
            walk_start,
        );
        let _ = self.with_live_update(evaluator, |update| {
            update.output_cursor_to_coords(output_row, output_col, output_y, output_x)
        });
    }

    pub(crate) fn current_display_text_row_index(&self) -> usize {
        self.geometry.current_display_text_row_index()
    }

    #[cfg(test)]
    pub(crate) fn begin_text_row(
        &mut self,
        evaluator: &mut Context,
        row: usize,
        col: usize,
        y: f32,
        x: f32,
    ) {
        self.begin_display_text_row(
            evaluator,
            self.geometry.text_row_base as usize + row,
            row,
            col,
            y,
            x,
        );
    }

    fn begin_chrome_row(&mut self, evaluator: &mut Context, row: i64, y: f32) {
        self.begin_row_output(
            evaluator,
            row,
            0,
            (y - self.geometry.window_top).round() as i64,
            0,
        );
    }

    pub(crate) fn set_source_extent(&mut self, extent: crate::types::WindowSourceExtent) {
        self.geometry.source_extent = extent;
    }

    pub(crate) fn set_content_kind(&mut self, kind: neovm_core::window::SnapshotContentKind) {
        self.geometry.set_content_kind(kind);
    }

    pub(crate) fn begin_update(&self, evaluator: &mut Context) {
        let _ = self.with_live_update(evaluator, |update| update.begin_update());
    }

    pub(crate) fn move_output_to(
        &mut self,
        evaluator: &mut Context,
        row: i64,
        col: i64,
        y: i64,
        x: i64,
    ) {
        self.update_current_row_progress(row, col, y, x);
        let _ = self.with_live_update(evaluator, |update| {
            update.output_cursor_to_coords(row, col, y, x)
        });
    }

    pub(crate) fn move_text_output_to(
        &mut self,
        evaluator: &mut Context,
        row: usize,
        col: usize,
        y: f32,
        x: f32,
    ) {
        let (x, col) = self.project_source_end(row, x, col);
        self.move_projected_text_output_to(evaluator, row, col, y, x);
    }

    fn move_projected_text_output_to(
        &mut self,
        evaluator: &mut Context,
        row: usize,
        col: usize,
        y: f32,
        x: f32,
    ) {
        let output_col = col.saturating_add(self.geometry.current_row_line_number_cols());
        self.move_output_to(
            evaluator,
            self.geometry.text_row_base + row as i64,
            output_col as i64,
            (y - self.geometry.window_top).round() as i64,
            (x - self.geometry.text_x).round() as i64,
        );
    }

    fn move_chrome_output_to(
        &mut self,
        evaluator: &mut Context,
        row: i64,
        progress: DisplayRowOutputProgress,
    ) {
        self.move_output_to(
            evaluator,
            row,
            progress.end_col(),
            (progress.y() - self.geometry.window_top).round() as i64,
            progress.end_x().round() as i64,
        );
    }

    pub(crate) fn note_truncated_end(&mut self, end: LispCharPos1) {
        self.geometry.note_truncated_end(end);
    }

    pub(crate) fn has_covered_target(&self, target: LayoutCharPos0) -> bool {
        self.geometry
            .has_covered_target(LispCharPos1::new(target.get() + 1))
    }

    pub(crate) fn push_text_row(&mut self, metrics: DisplayTextRowMetrics) {
        self.previous_automatic_mini_row_end = self.current_automatic_mini_row_end;
        self.current_automatic_mini_row_end = AutomaticMiniRowEnd::Ordinary;
        let emitted_display_string_end = self.geometry.push_text_row(metrics);
        let output_row = self
            .geometry
            .rows()
            .last()
            .expect("the row was pushed just now")
            .row;
        self.display_strings.commit_current_row(output_row);
        if let (Some((row, x, col, buffer_pos)), Some(string_pos)) = (
            emitted_display_string_end,
            self.pending_display_string_row_end.take(),
        ) {
            self.display_strings
                .push_committed_glyph(PresentedDisplayStringGlyph {
                    row,
                    x,
                    col,
                    buffer_pos,
                    string_index: string_pos.string_index,
                    charpos: string_pos.charpos,
                });
        } else {
            self.pending_display_string_row_end = None;
        }
    }

    pub(crate) fn push_reused_chrome(&mut self, rows: Vec<DisplayRowSnapshot>) {
        self.geometry.push_reused_chrome(rows)
    }

    pub(crate) fn replace_chrome_area_strings(
        &mut self,
        area: PresentedWindowChromeArea,
        sources: Vec<PresentedWindowChromeString>,
    ) {
        debug_assert!(sources.iter().all(|source| source.area() == area));
        self.chrome_strings.replace_area(area, sources);
    }

    pub(crate) fn reuse_chrome_strings(&mut self, sources: PresentedWindowChromeStrings) {
        self.chrome_strings = WindowChromeStringState::ReusedFrozen(sources);
    }

    fn push_chrome_row_progress(&mut self, progress: DisplayRowOutputProgress) {
        self.geometry.push_chrome_row_progress(progress)
    }

    /// Whether this pass has established semantic selection, regardless of paint.
    pub(crate) fn has_logical_cursor(&self) -> bool {
        self.logical_cursor.is_some()
    }

    /// Publish a position and its selected extent atomically, independently of paint.
    pub(crate) fn set_logical_cursor(
        &mut self,
        cursor: WindowCursorPos,
        dimensions: Option<neovm_core::window::LogicalCursorDimensions>,
    ) {
        self.logical_cursor = Some((cursor, dimensions));
    }

    pub(crate) fn set_phys_cursor(&mut self, cursor: WindowCursorSnapshot) {
        self.phys_cursor = Some(cursor);
    }

    /// Discard any pre-clamp cursor captured for this window before
    /// installing a relocated cursor in place.
    pub(crate) fn clear_cursors(&mut self) {
        self.logical_cursor = None;
        self.phys_cursor = None;
    }

    /// The physical cursor published for this window so far, if any.
    pub(crate) fn phys_cursor(&self) -> Option<&WindowCursorSnapshot> {
        self.phys_cursor.as_ref()
    }

    /// Freeze row geometry and cursor facts into one snapshot. Logical extent
    /// travels with its position even when no physical cursor is painted.
    pub(crate) fn finish_snapshot_with_geometry(
        mut self,
        evaluator: &mut Context,
        cell_origin: CellOrigin,
        regions: PresentedWindowRegions,
        mode_line_height: i64,
        header_line_height: i64,
        tab_line_height: i64,
    ) -> WindowDisplaySnapshot {
        let frame_id = self.frame_id;
        let window_id = self.window_id;
        let (logical_cursor, logical_cursor_dimensions) = self
            .logical_cursor
            .take()
            .map(|(position, dimensions)| (Some(position), dimensions))
            .unwrap_or_default();
        let phys_cursor = self.phys_cursor.take();
        let mut eob_overlay_motion = self.eob_overlay_motion;
        let content_kind = self.geometry.content_kind();
        let prepared_rows = self
            .geometry
            .finish((regions.text_body.y - regions.outer.y).round() as i64);
        // Record the displayed buffer's modification tick so display primitives
        // that consult this snapshot (notably `vertical-motion` with a column
        // target) can reject it once the buffer is mutated without a fresh
        // redisplay — otherwise a stale snapshot returns positions that never
        // advance (e.g. `shr-fill-line` inserting text while rendering hangs at
        // 100% CPU).
        let buffer_id = evaluator
            .frame_manager()
            .get(frame_id)
            .and_then(|frame| frame.find_window(window_id))
            .and_then(|window| window.buffer_id());
        // Cursor/scroll replay can retain a source-anchored overlay row without
        // replaying its stream-completion proof. Preserve that uncertainty:
        // the EOB anchor is measured, but its entire virtual tail is not.
        if eob_overlay_motion == neovm_core::window::EobOverlayMotionCoverage::NotObserved
            && let Some(anchor) = buffer_id
                .and_then(|buffer| evaluator.buffer_manager().get(buffer))
                .map(|buffer| buffer.accessible_char_region().end_lisp())
            && prepared_rows
                .rows
                .iter()
                .any(|row| row.end_source.is_overlay_string() && row.end_buffer_pos == Some(anchor))
        {
            eob_overlay_motion =
                neovm_core::window::EobOverlayMotionCoverage::Incomplete { anchor };
        }
        let buffer_modiff = buffer_id
            .and_then(|buffer_id| evaluator.buffer_manager().get(buffer_id))
            .map(|buffer| buffer.modified_tick());
        let layout_freshness = buffer_id.and_then(|buffer_id| {
            evaluator.window_display_snapshot_freshness(frame_id, window_id, buffer_id)
        });
        // Changed areas validate/coalesce before freezing. Unchanged whole
        // windows keep their already rooted immutable collection directly.
        let chrome_strings = self.chrome_strings.finish(evaluator);
        let display_strings = self.display_strings.finish(evaluator);
        let snapshot = WindowDisplaySnapshot {
            posn_matrix: None,
            shown_rows: None,
            window_id,
            content_kind,
            cell_origin,
            regions,
            margin_blanks: self.margin_blanks,
            regions_materialized: true,
            body_rows: prepared_rows.body_rows,
            text_area_left_offset: (regions.text_body.x - regions.outer.x).round() as i64,
            mode_line_height,
            header_line_height,
            tab_line_height,
            chrome_strings,
            display_strings,
            logical_cursor,
            logical_cursor_dimensions,
            phys_cursor: phys_cursor.clone(),
            points: prepared_rows.points,
            point_rows: prepared_rows.point_rows,
            rows: prepared_rows.rows,
            eob_overlay_motion,
            trailing_newline_ascent: prepared_rows.trailing_newline_ascent,
            line_number_cols: prepared_rows.line_number_cols,
            line_number_pixel_width: prepared_rows.line_number_pixel_width,
            line_number_row_capacity: prepared_rows.line_number_row_capacity,
            buffer_modiff,
            layout_freshness,
            invisible_entry_starts: prepared_rows.invisible_entry_starts,
            window_end_record: None,
            ..Default::default()
        };
        if self.publish_live
            && let Some(frame) = evaluator.frame_manager_mut().get_mut(frame_id)
            && let Some(mut update) = frame.window_output_update(window_id)
        {
            update.finalize_live_update(logical_cursor, phys_cursor);
        }
        snapshot
    }
}

#[cfg(test)]
#[path = "window_output/tests/window_output_test.rs"]
mod tests;

#[cfg(test)]
#[path = "window_output/tests/chrome_strings_test.rs"]
mod chrome_strings_tests;

#[cfg(test)]
#[path = "window_output/tests/eob_overlay_motion_test.rs"]
mod eob_overlay_motion_tests;
