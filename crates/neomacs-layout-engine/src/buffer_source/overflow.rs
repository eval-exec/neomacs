//! Buffer source overflow rendering.
//!
//! This module owns the buffer source overflow lifecycle for main text and
//! special display items while delegating actual item appends to the shared row
//! source append pipeline.

use crate::buffer_source::item_append::BufferSourceRowAppendContext;
use crate::buffer_source::loop_state::BufferSourceLoopMutableState;
use crate::buffer_source::walk::{BufferSourceRewind, BufferSourceWalk};
use crate::display_row::append_context::RightEdgeMarkerColumn;
#[cfg(test)]
use crate::display_row::builder::DisplayRowGlyphCheckpoint;
use crate::display_row::builder::DisplayRowPosition;
use crate::display_row::geometry::{
    DisplayRowExtendState, DisplayRowGeometryDefaults, DisplayRowGeometryState, DisplayRowLimit,
    DisplayRowVisibilityLimit,
};
use crate::display_row::metrics::DisplayRowMeasuredFaceMetrics;
use crate::display_row::source_render::TextRowSourceRenderState;
use crate::display_row::transition::{
    DisplayRowOverflowTransitionPlan, DisplayRowTextWindowEmitContext,
    DisplayRowTransitionContinuation, DisplayRowTransitionRenderState,
};
use crate::display_row::walk_state::{
    DisplayRowSourceStart, FaceScanCheckpoint, LineNumberRenderState, WordWrapBreakCandidate,
    sync_position_after_row_transition,
};
use crate::display_source::{DisplaySourceStepChar, DisplaySourceTextPosition};
use crate::display_source_item_append::{
    DisplaySourceSpecialCharPreparedAppend, DisplaySourceTextCharPreparedAppend,
};
use crate::display_source_overflow::{
    DisplaySourceSpecialCharOverflowAction, DisplaySourceTextCharOverflowAction,
};
use crate::neovm_bridge::LayoutBufferView;
use crate::types::{LayoutCharPos0, LineWrapMode};
use crate::window_output::{DisplayTextRowTransition, WindowOutputEmitter};
use neomacs_display_protocol::types::Color;
use neovm_core::buffer::EmacsBytePos;
use neovm_core::buffer::LispCharPos1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BufferSourceOverflowRenderRequest<'a> {
    prepared_append: &'a DisplaySourceTextCharPreparedAppend,
    source_step_char: DisplaySourceStepChar,
    context: BufferSourceOverflowRenderContext,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BufferSourceOverflowRenderContext {
    ch: char,
    right_edge_px: f32,
    right_edge_marker_column: RightEdgeMarkerColumn,
    wrap_mode: LineWrapMode,
    word_wrap: Option<crate::display_row::walk_state::WordWrapBreakCandidate>,
    row_visibility_limit: DisplayRowVisibilityLimit,
    content_x: f32,
    has_prefix: bool,
    row_geometry_defaults: DisplayRowGeometryDefaults,
    display_text_row_base: usize,
    max_rows: usize,
    row_limit: DisplayRowLimit,
    active_face_metrics: DisplayRowMeasuredFaceMetrics,
    frame_background: Color,
    point_charpos: i64,
}

impl BufferSourceOverflowRenderContext {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        ch: char,
        right_edge_px: f32,
        right_edge_marker_column: RightEdgeMarkerColumn,
        wrap_mode: LineWrapMode,
        word_wrap: Option<crate::display_row::walk_state::WordWrapBreakCandidate>,
        row_visibility_limit: DisplayRowVisibilityLimit,
        content_x: f32,
        has_prefix: bool,
        row_geometry_defaults: DisplayRowGeometryDefaults,
        display_text_row_base: usize,
        max_rows: usize,
        row_limit: DisplayRowLimit,
        active_face_metrics: DisplayRowMeasuredFaceMetrics,
        frame_background: Color,
        point_charpos: i64,
    ) -> Self {
        Self {
            ch,
            right_edge_px,
            right_edge_marker_column,
            wrap_mode,
            word_wrap,
            row_visibility_limit,
            content_x,
            has_prefix,
            row_geometry_defaults,
            display_text_row_base,
            max_rows,
            row_limit,
            active_face_metrics,
            frame_background,
            point_charpos,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BufferSourceOverflowRenderOutcome {
    Fits,
    Transition(DisplayRowTransitionContinuation),
}

impl BufferSourceOverflowRenderOutcome {
    pub(crate) fn should_break(self) -> bool {
        matches!(
            self,
            Self::Transition(
                DisplayRowTransitionContinuation::Exhausted
                    | DisplayRowTransitionContinuation::Hidden
            )
        )
    }

    pub(crate) fn should_continue_buffer_walk(self) -> bool {
        matches!(
            self,
            Self::Transition(DisplayRowTransitionContinuation::Continue)
        )
    }
}

impl<'a> BufferSourceOverflowRenderRequest<'a> {
    /// Publish the slot of the right-edge truncation `$` / continuation `\\`
    /// this transition is about to hand to the marker installer.
    ///
    /// GNU's marker OVERWRITES the last glyph the row produced and reports
    /// nothing of its own (`produce_special_glyphs` zeroes `temp_it.current`
    /// and nils `temp_it.object`, src/xdisp.c:32989-32991); the column is
    /// answered by the WALK, which `buffer_posn_from_coords` re-runs
    /// (src/dispnew.c:6327).  Measured, GNU Emacs 31.0.90, 80x24 pty: a
    /// truncating row and a continuing row BOTH answer 80 for a click on their
    /// column 79, which is the character this port stopped before and GNU drew
    /// and then covered.
    ///
    /// Only when a column was RESERVED for the marker: without a reservation
    /// the last column holds a real glyph that already answers for itself, and
    /// a slot here would sit one column past the window.
    fn publish_right_edge_marker_slot<FS: crate::neovm_bridge::FaceServices>(
        &self,
        source_render: &mut TextRowSourceRenderState<'_, FS>,
        row_geometry: &DisplayRowGeometryState,
        marker_position: DisplayRowPosition,
    ) {
        if !self.context.right_edge_marker_column.is_reserved() {
            return;
        }
        let metrics = self.context.active_face_metrics;
        source_render
            .output_emitter()
            .push_text_overlaid_marker_point(
                LispCharPos1::new(self.source_step_char.start_charpos() + 1),
                marker_position.x_px(),
                row_geometry.y(),
                metrics.char_width(),
                row_geometry.height(),
                row_geometry.row(),
                marker_position.col(),
            );
    }
}

impl<'a> BufferSourceOverflowRenderRequest<'a> {
    pub(crate) fn new(
        prepared_append: &'a DisplaySourceTextCharPreparedAppend,
        source_step_char: DisplaySourceStepChar,
        context: BufferSourceOverflowRenderContext,
    ) -> Self {
        Self {
            prepared_append,
            source_step_char,
            context,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_if_needed_and_apply<
        B: LayoutBufferView,
        FS: crate::neovm_bridge::FaceServices,
    >(
        self,
        _append_context: &BufferSourceRowAppendContext<'_, '_, B>,
        source_walk: &mut BufferSourceWalk<'_, B>,
        text: &[u8],
        state: BufferSourceLoopMutableState<'_, '_, '_, FS>,
    ) -> BufferSourceOverflowRenderOutcome {
        let BufferSourceLoopMutableState {
            invisible_text_checkpoint,
            mut progress,
            source_render,
            row_build,
            mut row_carryover,
            row_source_start,
            face_scan,
            row_y_positions,
            cursor_info,
            ..
        } = state;
        let mut source_render = source_render;
        let context = self.context;

        match self.prepared_append.overflow_action(
            context.ch,
            context.right_edge_px,
            context.wrap_mode,
            context.word_wrap,
        ) {
            DisplaySourceTextCharOverflowAction::Fits => BufferSourceOverflowRenderOutcome::Fits,
            DisplaySourceTextCharOverflowAction::Truncate { transition } => {
                // A wide character cut at the edge leaves its cells to the
                // truncation pass: record the cut so the marker installer
                // overwrites the padding cells with the truncation glyph
                // instead of blanks (GNU xdisp.c:26611-26641 — the back-scan
                // to the last non-padding glyph, then one
                // produce_special_glyphs per cell to the row's end).
                let cut_start_inside = progress.row_position().x_px() < context.right_edge_px;
                if crate::unicode::is_wide_char(context.ch) && cut_start_inside {
                    row_build.row_geometry.mark_current_row_flag_kind(
                        row_build.row_flags,
                        crate::display_row::geometry::DisplayRowFlagKind::WideCut,
                        context.row_limit,
                    );
                }
                self.publish_right_edge_marker_slot(
                    &mut source_render,
                    row_build.row_geometry,
                    progress.row_position(),
                );
                progress.reset_physical_line_tabs();
                let truncation_skip = source_walk
                    .consume_truncation_skip(text, progress.source_position())
                    .apply_to_progress(&mut progress);
                source_render
                    .output_emitter()
                    .note_truncated_end(LispCharPos1::new(
                        truncation_skip.charpos
                            + i64::from(
                                !truncation_skip.reached_line_break
                                    || truncation_skip.source_position.dpvec_index() > 0,
                            ),
                    ));
                truncation_skip.apply_before_row_transition(
                    row_carryover.line_numbers,
                    row_build.row_extend,
                    progress.row_progress_mut().x_mut(),
                    context.content_x,
                );
                let row_position = progress.row_position();
                let row_transition = DisplayRowTextWindowEmitContext::from_source_render(
                    context.row_geometry_defaults,
                    context.display_text_row_base,
                    row_y_positions,
                    context.max_rows,
                    row_build.row_geometry,
                    row_build.row_flags,
                    context.row_limit,
                    &mut source_render,
                )
                .emit_overflow_then_row_start(
                    transition,
                    LayoutCharPos0::new(progress.charpos()),
                    row_position,
                    row_carryover.render_state(context.has_prefix),
                    progress.row_progress_mut().col_mut(),
                );
                let continuation = truncation_skip.transition_continuation(row_transition);
                if matches!(continuation, DisplayRowTransitionContinuation::Continue)
                    && source_render.output_emitter().collects_query_restarts()
                    && truncation_skip.reached_line_break
                    && truncation_skip.source_position.dpvec_index() == 0
                    && !context.has_prefix
                    && !row_carryover.line_numbers.is_enabled()
                    && !row_build.box_face.is_active()
                    && !row_build.min_width.is_active()
                    && source_walk.can_restart_after_truncation_newline(progress.charpos())
                {
                    source_render.output_emitter().note_query_restart(
                        crate::coords::layout_i64_char_pos_to_lisp_char_pos(progress.charpos()),
                    );
                }
                BufferSourceOverflowRenderOutcome::Transition(continuation)
            }
            DisplaySourceTextCharOverflowAction::WordWrap {
                break_candidate: wrap_break,
                transition,
            } => {
                let word_wrap_action = BufferSourceWordWrapAction::new(wrap_break);
                progress.continue_physical_line_after_visual_row(
                    word_wrap_action.row_position().x_px(),
                    context.content_x,
                );
                let mut source_position = progress.source_position();
                // Roll the current row's drawn glyphs back to the word-wrap
                // candidate (the word boundary) before extending the trailing
                // background and finishing the row. The chars between the
                // candidate and the overflow point already fit and were pushed to
                // the row; without this they would remain drawn, splitting the
                // word. GNU keeps whole words by rewinding its iterator to the
                // boundary; this is the glyph-side of that rewind. (The
                // display-point metadata is rewound to the same boundary by
                // `apply_before_row_transition` below.)
                source_render.restore_word_wrap_checkpoint(wrap_break);
                cursor_info.rewind_word_wrap(
                    row_build.row_geometry.row(),
                    wrap_break,
                    context.point_charpos,
                );
                word_wrap_action.restore_row_extend(row_build.row_extend, row_build.row_geometry);
                {
                    let box_vertical_edges = source_render.trailing_box_run_terminal();
                    // R2L (reversed_p) handled inside the mutation; pass `false`.
                    source_render.extend_face_to_end_of_line(
                        row_build.row_extend,
                        row_build.row_geometry,
                        word_wrap_action.row_position().x_px(),
                        context.right_edge_px,
                        context.frame_background,
                        box_vertical_edges,
                    );
                }
                let (x, col) = progress.row_progress_mut().coordinates_mut();
                word_wrap_action.apply_before_row_transition(
                    source_render.output_emitter(),
                    &mut source_position,
                    col,
                    row_build.row_extend,
                    x,
                    context.content_x,
                );
                // `apply_before_row_transition` rewound `source_position` (and,
                // above, the row's drawn glyphs + display points) back to the word
                // boundary; reseat the producer at the SAME boundary so the
                // candidate char is RE-produced on the continuation row. The
                // checkpoint also retains whether overlay strings at that
                // boundary were already drawn. Restoring a bare position would
                // replay those strings while retaining their glyphs.
                source_walk.rewind_source_consumption(
                    BufferSourceRewind::WordWrap(wrap_break.source_cursor()),
                    invisible_text_checkpoint,
                );
                source_walk
                    .source_position_update(source_position)
                    .apply_to_progress(&mut progress);
                let row_transition = DisplayRowTextWindowEmitContext::from_source_render(
                    context.row_geometry_defaults,
                    context.display_text_row_base,
                    row_y_positions,
                    context.max_rows,
                    row_build.row_geometry,
                    row_build.row_flags,
                    context.row_limit,
                    &mut source_render,
                )
                .emit_overflow(
                    transition,
                    LayoutCharPos0::new(progress.charpos()),
                    progress.row_position(),
                );
                let continuation = word_wrap_action.apply_after_row_transition_and_prefix(
                    row_transition,
                    transition,
                    &mut source_position,
                    row_source_start,
                    face_scan,
                    row_build.row_geometry,
                    context.row_visibility_limit,
                    row_carryover.render_state(context.has_prefix),
                );
                // GNU `maybe_produce_line_number`: each wrapped continuation row
                // reserves a blank (no-number) line-number gutter so its text
                // aligns with the first row's text column. Re-arm the loop's
                // `row_carryover.line_numbers` so the next `render_row_prelude` emits it.
                row_carryover.line_numbers.mark_continuation_row();
                source_walk
                    .source_position_update(source_position)
                    .apply_to_progress(&mut progress);
                BufferSourceOverflowRenderOutcome::Transition(continuation)
            }
            DisplaySourceTextCharOverflowAction::CharacterWrap { transition } => {
                self.publish_right_edge_marker_slot(
                    &mut source_render,
                    row_build.row_geometry,
                    progress.row_position(),
                );
                let character_wrap_action =
                    BufferSourceCharacterWrapAction::from_source_step_char(self.source_step_char);
                let row_end_x = if context.ch == '\t' {
                    context.right_edge_px
                } else {
                    progress.row_progress().x()
                };
                progress.continue_physical_line_after_visual_row(row_end_x, context.content_x);
                {
                    let box_vertical_edges = source_render.trailing_box_run_terminal();
                    // R2L (reversed_p) handled inside the mutation; pass `false`.
                    source_render.extend_face_to_end_of_line(
                        row_build.row_extend,
                        row_build.row_geometry,
                        progress.row_progress().x(),
                        context.right_edge_px,
                        context.frame_background,
                        box_vertical_edges,
                    );
                }
                character_wrap_action.apply_before_row_transition(
                    row_build.row_extend,
                    progress.row_progress_mut().x_mut(),
                    context.content_x,
                );
                let mut source_position = progress.source_position();
                let row_position = progress.row_position();
                let row_transition = DisplayRowTextWindowEmitContext::from_source_render(
                    context.row_geometry_defaults,
                    context.display_text_row_base,
                    row_y_positions,
                    context.max_rows,
                    row_build.row_geometry,
                    row_build.row_flags,
                    context.row_limit,
                    &mut source_render,
                )
                .emit_overflow_then_row_start(
                    transition,
                    LayoutCharPos0::new(progress.charpos()),
                    row_position,
                    row_carryover.render_state(context.has_prefix),
                    progress.row_progress_mut().col_mut(),
                );
                let continuation = character_wrap_action.apply_after_visible_row_transition(
                    row_transition,
                    &mut source_position,
                    row_source_start,
                    face_scan,
                    row_build.row_geometry,
                    context.row_visibility_limit,
                );
                if !matches!(continuation, DisplayRowTransitionContinuation::Exhausted) {
                    // `source_position` was just rewound to the overflowing
                    // char's start by the transition; reseat the producer to the
                    // same position so that char opens the continuation row.
                    source_walk.rewind_source_consumption(
                        BufferSourceRewind::CharacterWrap(source_position),
                        invisible_text_checkpoint,
                    );
                }
                // GNU `maybe_produce_line_number`: each wrapped continuation row
                // reserves a blank (no-number) line-number gutter so its text
                // aligns with the first row's text column. Re-arm the loop's
                // `row_carryover.line_numbers` so the next `render_row_prelude` emits it.
                row_carryover.line_numbers.mark_continuation_row();
                source_walk
                    .source_position_update(source_position)
                    .apply_to_progress(&mut progress);
                BufferSourceOverflowRenderOutcome::Transition(continuation)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferSourceTruncationSkipAction {
    pub(crate) charpos: i64,
    pub(crate) reached_line_break: bool,
    pub(crate) crossed_buffer_newline: bool,
    pub(crate) source_position: DisplaySourceTextPosition,
}

impl BufferSourceTruncationSkipAction {
    pub(crate) fn consume_source_step_char_and_rest_of_line(
        text: crate::unicode::EmacsTextSlice<'_>,
        position: &mut DisplaySourceTextPosition,
    ) -> Self {
        let reached_line_break = position.consume_one_then_until_line_break(text);
        Self {
            charpos: position.charpos(),
            reached_line_break,
            crossed_buffer_newline: reached_line_break,
            source_position: *position,
        }
    }

    /// Skip past the truncated row's remainder to the next row-breaking
    /// newline, matching GNU Emacs 31.1 `forward_to_next_line_start`
    /// (`src/xdisp.c:7661-7799`):
    /// - Fast path when `!buffer_may_collapse_newlines(buffer)`: O(1) `memchr`
    ///   for raw `'\n'`.
    /// - General path: consume the overflowing display element, then step
    ///   display elements up to `MAX_NEWLINE_DISTANCE = 500`, consulting
    ///   `buffer-display-table` (including embedded non-trailing `?\n` that
    ///   leaves `dpvec_index` pointing at suffix glyphs), valid static
    ///   `composition`, automatic composition spans, `invisible`, and replacing
    ///   `display` properties / overlays. After `500` display elements without
    ///   a displayed newline, take GNU's raw-newline shortcut when no `display`
    ///   property or overlay can supply an embedded newline before the next raw
    ///   `'\n'`.
    pub(crate) fn consume_source_step_char_and_rest_of_line_in_buffer<
        B: LayoutBufferView + ?Sized,
    >(
        buffer: &B,
        text: &[u8],
        text_start_byte: usize,
        window_id: Option<u64>,
        point_char: Option<neovm_core::buffer::CharPos0>,
        position: &mut DisplaySourceTextPosition,
    ) -> Self {
        let typed_text = crate::unicode::EmacsTextSlice::new(text, buffer.layout_text_storage());
        if !crate::neovm_bridge::buffer_may_collapse_newlines(buffer) {
            return Self::consume_source_step_char_and_rest_of_line(typed_text, position);
        }

        const MAX_NEWLINE_DISTANCE: usize = 500;
        let has_display_table = crate::neovm_bridge::buffer_has_active_display_table(buffer);
        let prop_access =
            crate::neovm_bridge::RustTextPropAccess::new_for_optional_window(buffer, window_id);
        let auto_spans = buffer.layout_automatic_composition_spans();

        let advance_to_byte = |pos: &mut DisplaySourceTextPosition, target_byte_rel: usize| {
            let limit = target_byte_rel.min(typed_text.len());
            while pos.byte_idx() < limit {
                if pos.consume_step_char(typed_text).is_none() {
                    break;
                }
            }
        };

        let advance_chars = |pos: &mut DisplaySourceTextPosition, count: usize| {
            for _ in 0..count {
                if pos.consume_step_char(typed_text).is_none() {
                    break;
                }
            }
        };

        // Step one display element starting at `pos`. Returns
        // `Some((broke_row, crossed_buffer_newline, elements_counted))`, or
        // `None` when the slice ends.
        let step_element = |pos: &mut DisplaySourceTextPosition| -> Option<(bool, bool, usize)> {
            if pos.byte_idx() >= text.len() {
                return None;
            }
            let cur_charpos_i64 = pos.charpos();
            let cur_charpos = neovm_core::buffer::CharPos0::new(cur_charpos_i64.max(0) as usize);
            let cur_byte = EmacsBytePos::new(text_start_byte.saturating_add(pos.byte_idx()));

            if pos.dpvec_index() == 0 {
                // 1. Invisible text/overlay run (GNU `handle_invisible_prop`).
                let (invis, next_vis_charpos) = prop_access.check_invisible(cur_charpos_i64);
                if invis.hidden() && next_vis_charpos > cur_charpos_i64 {
                    let target_char = neovm_core::buffer::CharPos0::new(next_vis_charpos as usize);
                    let target_byte = buffer.layout_char_pos_to_emacs_byte_pos(target_char);
                    let rel = target_byte.get().saturating_sub(text_start_byte);
                    advance_to_byte(pos, rel.max(pos.byte_idx().saturating_add(1)));
                    let elems = usize::from(matches!(
                        invis,
                        crate::neovm_bridge::InvisibleStatus::Hidden { ellipsis: true, .. }
                    ));
                    return Some((false, false, elems));
                }

                // 2. Replacing `display` property/overlay (GNU `handle_display_prop`).
                if let Some(repl) =
                    crate::neovm_bridge::display_replacement_span_at(buffer, cur_byte, window_id)
                {
                    let rel = repl.end_byte.get().saturating_sub(text_start_byte);
                    advance_to_byte(pos, rel.max(pos.byte_idx().saturating_add(1)));
                    return Some((repl.breaks_row, false, 1));
                }

                // 3. Valid static `composition` property (GNU `handle_composition_prop`).
                if let Some(comp) = crate::neovm_bridge::valid_static_composition_at(
                    buffer,
                    cur_charpos,
                    point_char,
                    true,
                ) {
                    advance_chars(pos, comp.display.char_len().max(1));
                    return Some((false, false, 1));
                }

                // 4. Automatic composition span starting at or covering `cur_charpos`.
                if !auto_spans.is_empty() {
                    let idx = auto_spans.partition_point(|span| span.end() <= cur_charpos);
                    if let Some(span) = auto_spans.get(idx)
                        && span.start() <= cur_charpos
                        && cur_charpos < span.end()
                    {
                        let remain = span.end().get().saturating_sub(cur_charpos.get()).max(1);
                        advance_chars(pos, remain);
                        return Some((false, false, 1));
                    }
                }
            }

            // 5. Ordinary character / display-table mapping (GNU
            // `DISP_CHAR_VECTOR` + `next_element_from_display_vector`).
            if has_display_table {
                let peek = pos.peek_step_char(typed_text)?;
                let ch = peek.ch();
                if let Some(glyphs) =
                    crate::neovm_bridge::buffer_display_table_glyphs(buffer, peek.character())
                {
                    let start_idx = pos.dpvec_index();
                    let total_chars = glyphs.text.chars().count();
                    let mut elems = 0usize;
                    for (rel, g) in glyphs.text.chars().skip(start_idx).enumerate() {
                        elems = rel + 1;
                        if g == '\n' {
                            let next_idx = start_idx + rel + 1;
                            if next_idx < total_chars {
                                // Embedded non-trailing `?\n`: end the row and
                                // leave `dpvec_index` pointing at the suffix
                                // glyphs at the same buffer charpos.
                                pos.set_dpvec_index(next_idx);
                                return Some((true, false, elems));
                            }
                            let _ = pos.consume_step_char(typed_text);
                            return Some((true, ch == '\n', elems));
                        }
                    }
                    let _ = pos.consume_step_char(typed_text);
                    return Some((false, ch == '\n', elems));
                }
            }

            let step = pos.consume_step_char(typed_text)?;
            let ch = step.ch();
            if ch == '\n' {
                return Some((true, true, 1));
            }
            Some((false, false, 1))
        };

        let mut crossed_any_buffer_newline = false;
        // First consume the overflowing element that triggered truncation
        // (matching GNU having produced & overwritten the right-edge column
        // before calling `forward_to_next_line_start`).
        match step_element(position) {
            None => {
                return Self {
                    charpos: position.charpos(),
                    reached_line_break: false,
                    crossed_buffer_newline: false,
                    source_position: *position,
                };
            }
            Some((true, crossed_nl, _)) => {
                return Self {
                    charpos: position.charpos(),
                    reached_line_break: true,
                    crossed_buffer_newline: crossed_nl,
                    source_position: *position,
                };
            }
            Some((false, crossed_nl, _)) => {
                crossed_any_buffer_newline |= crossed_nl;
            }
        }

        let mut display_elements = 0usize;
        let mut reached = false;
        while display_elements < MAX_NEWLINE_DISTANCE {
            let Some((broke, crossed_nl, elems)) = step_element(position) else {
                return Self {
                    charpos: position.charpos(),
                    reached_line_break: false,
                    crossed_buffer_newline: crossed_any_buffer_newline,
                    source_position: *position,
                };
            };
            crossed_any_buffer_newline |= crossed_nl;
            if broke {
                reached = true;
                break;
            }
            display_elements = display_elements.saturating_add(elems);
        }

        if !reached && position.byte_idx() < text.len() {
            // GNU `src/xdisp.c:7707-7781`: if no `display` property and no
            // overlays exist up to the next raw newline, jump to that raw `\n`.
            let cur_byte = EmacsBytePos::new(text_start_byte.saturating_add(position.byte_idx()));
            let next_raw_nl = memchr::memchr(b'\n', &text[position.byte_idx()..])
                .map(|off| EmacsBytePos::new(cur_byte.get().saturating_add(off)))
                .unwrap_or_else(|| EmacsBytePos::new(text_start_byte.saturating_add(text.len())));
            let disp_sym = neovm_core::emacs_core::Value::symbol(&crate::fixed_symbols::DISPLAY);
            let has_display_in_span = buffer
                .layout_text_prop_at_emacs_byte_pos(cur_byte, disp_sym)
                .is_some_and(|v| !v.is_nil())
                || buffer
                    .layout_next_single_text_prop_change_after_emacs_byte_pos_bounded(
                        cur_byte,
                        disp_sym,
                        next_raw_nl,
                    )
                    .is_some_and(|p| p < next_raw_nl);
            let has_overlays = !buffer.layout_overlays().is_empty();
            if !has_display_in_span && !has_overlays {
                reached = position.consume_until_line_break(typed_text);
                crossed_any_buffer_newline |= reached;
            } else {
                // Slow path (`src/xdisp.c:7784-7794`): keep stepping elements.
                while let Some((broke, crossed_nl, _)) = step_element(position) {
                    crossed_any_buffer_newline |= crossed_nl;
                    if broke {
                        reached = true;
                        break;
                    }
                }
            }
        }

        Self {
            charpos: position.charpos(),
            reached_line_break: reached,
            crossed_buffer_newline: crossed_any_buffer_newline,
            source_position: *position,
        }
    }

    #[cfg(test)]
    pub(crate) fn charpos(self) -> i64 {
        self.charpos
    }

    pub(crate) fn source_position(self) -> DisplaySourceTextPosition {
        self.source_position
    }

    pub(crate) fn reached_line_break(self) -> bool {
        self.reached_line_break
    }

    pub(crate) fn apply_before_row_transition(
        self,
        line_numbers: &mut LineNumberRenderState,
        row_extend: &mut DisplayRowExtendState,
        x: &mut f32,
        content_x: f32,
    ) {
        if self.crossed_buffer_newline {
            line_numbers.advance_line();
        } else if self.reached_line_break() {
            line_numbers.mark_display_string_break();
        }
        *x = content_x;
        row_extend.clear();
    }

    pub(crate) fn transition_continuation(
        self,
        row_transition: DisplayTextRowTransition,
    ) -> DisplayRowTransitionContinuation {
        if row_transition.is_exhausted() {
            DisplayRowTransitionContinuation::Exhausted
        } else {
            DisplayRowTransitionContinuation::Continue
        }
    }

    pub(crate) fn sync_after_row_transition_if_visible(
        self,
        row_transition: DisplayTextRowTransition,
        synced_charpos: i64,
        position: &mut DisplaySourceTextPosition,
        row_source_start: &mut DisplayRowSourceStart,
    ) -> DisplayRowTransitionContinuation {
        if row_transition.is_exhausted() {
            return DisplayRowTransitionContinuation::Exhausted;
        }
        sync_position_after_row_transition(synced_charpos, position, row_source_start);
        DisplayRowTransitionContinuation::Continue
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BufferSourceWordWrapAction {
    break_candidate: WordWrapBreakCandidate,
}

impl BufferSourceWordWrapAction {
    pub(crate) fn new(break_candidate: WordWrapBreakCandidate) -> Self {
        Self { break_candidate }
    }

    #[cfg(test)]
    pub(crate) fn glyph_checkpoint(self) -> DisplayRowGlyphCheckpoint {
        self.break_candidate.glyph_checkpoint()
    }

    pub(crate) fn row_position(self) -> crate::display_row::builder::DisplayRowPosition {
        self.break_candidate.row_position()
    }

    pub(crate) fn restore_row_extend(
        self,
        row_extend: &mut DisplayRowExtendState,
        row_geometry: &DisplayRowGeometryState,
    ) {
        if let Some(extend) = self.break_candidate.row_extend() {
            row_extend.activate(row_geometry.current_row_marker(), extend);
        } else {
            row_extend.clear();
        }
    }

    pub(crate) fn restore_row_output_progress(self, output_emitter: &mut WindowOutputEmitter) {
        output_emitter.restore_row_progress(
            crate::window_output::RowOutputProgressCheckpoint::from_parts(
                self.break_candidate.display_point_count(),
                self.break_candidate.row_display_positions(),
                self.break_candidate.row_position(),
            ),
        );
    }

    pub(crate) fn source_position(self) -> DisplaySourceTextPosition {
        self.break_candidate.source_position()
    }

    pub(crate) fn rewind_source_state(
        self,
        position: &mut DisplaySourceTextPosition,
        col: &mut usize,
    ) {
        *position = self.source_position();
        *col = 0;
    }

    pub(crate) fn apply_before_row_transition(
        self,
        output_emitter: &mut WindowOutputEmitter,
        position: &mut DisplaySourceTextPosition,
        col: &mut usize,
        row_extend: &mut DisplayRowExtendState,
        x: &mut f32,
        content_x: f32,
    ) {
        self.restore_row_output_progress(output_emitter);
        self.rewind_source_state(position, col);
        *x = content_x;
        row_extend.clear();
    }

    pub(crate) fn apply_after_row_transition(
        self,
        position: &mut DisplaySourceTextPosition,
        row_source_start: &mut DisplayRowSourceStart,
        face_scan: &mut FaceScanCheckpoint,
    ) {
        *position = self.source_position();
        row_source_start.advance_to(position.charpos());
        face_scan.invalidate();
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_after_row_transition_and_prefix(
        self,
        row_transition: DisplayTextRowTransition,
        transition: DisplayRowOverflowTransitionPlan,
        position: &mut DisplaySourceTextPosition,
        row_source_start: &mut DisplayRowSourceStart,
        face_scan: &mut FaceScanCheckpoint,
        row_geometry: &DisplayRowGeometryState,
        row_visibility_limit: DisplayRowVisibilityLimit,
        render_state: DisplayRowTransitionRenderState<'_>,
    ) -> DisplayRowTransitionContinuation {
        if row_transition.is_exhausted() {
            return DisplayRowTransitionContinuation::Exhausted;
        }
        self.apply_after_row_transition(position, row_source_start, face_scan);
        render_state.apply_overflow_prefix(transition);
        DisplayRowTransitionContinuation::after_visible_row_transition(
            row_transition,
            row_geometry,
            row_visibility_limit,
        )
    }

    #[cfg(test)]
    pub(crate) fn byte_idx(self) -> usize {
        self.break_candidate.byte_idx()
    }

    #[cfg(test)]
    pub(crate) fn charpos(self) -> i64 {
        self.break_candidate.charpos()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferSourceSpecialWrapAction {
    charpos: i64,
}

impl BufferSourceSpecialWrapAction {
    pub(crate) fn new(charpos: i64) -> Self {
        Self { charpos }
    }

    pub(crate) fn apply_before_row_transition(
        self,
        row_extend: &mut DisplayRowExtendState,
        x: &mut f32,
        content_x: f32,
    ) {
        *x = content_x;
        row_extend.clear();
    }

    /// The charpos the continuation row starts at, taken before the tracker
    /// is advanced onto it so the two can never disagree.
    pub(crate) fn next_row_start_and_advance(
        self,
        row_source_start: &mut DisplayRowSourceStart,
    ) -> LayoutCharPos0 {
        row_source_start.advance_to(self.charpos);
        LayoutCharPos0::new(self.charpos)
    }

    pub(crate) fn transition_continuation(
        self,
        row_transition: DisplayTextRowTransition,
        row_geometry: &DisplayRowGeometryState,
        row_visibility_limit: DisplayRowVisibilityLimit,
    ) -> DisplayRowTransitionContinuation {
        DisplayRowTransitionContinuation::after_visible_row_transition(
            row_transition,
            row_geometry,
            row_visibility_limit,
        )
    }

    #[cfg(test)]
    pub(crate) fn charpos(self) -> i64 {
        self.charpos
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferSourceCharacterWrapAction {
    ch_start_byte_idx: usize,
    ch_start_charpos: i64,
}

impl BufferSourceCharacterWrapAction {
    pub(crate) fn new(ch_start_byte_idx: usize, ch_start_charpos: i64) -> Self {
        Self {
            ch_start_byte_idx,
            ch_start_charpos,
        }
    }

    pub(crate) fn from_source_step_char(source_char: DisplaySourceStepChar) -> Self {
        Self::new(source_char.start_byte_idx(), source_char.start_charpos())
    }

    pub(crate) fn source_position(self) -> DisplaySourceTextPosition {
        DisplaySourceTextPosition::new(self.ch_start_byte_idx, self.ch_start_charpos)
    }

    pub(crate) fn rewind_source_state(self, position: &mut DisplaySourceTextPosition) {
        *position = self.source_position();
    }

    pub(crate) fn apply_before_row_transition(
        self,
        row_extend: &mut DisplayRowExtendState,
        x: &mut f32,
        content_x: f32,
    ) {
        *x = content_x;
        row_extend.clear();
    }

    pub(crate) fn apply_after_row_transition(
        self,
        position: &mut DisplaySourceTextPosition,
        row_source_start: &mut DisplayRowSourceStart,
        face_scan: &mut FaceScanCheckpoint,
    ) {
        self.rewind_source_state(position);
        row_source_start.advance_to(position.charpos());
        face_scan.invalidate();
    }

    pub(crate) fn apply_after_visible_row_transition(
        self,
        row_transition: DisplayTextRowTransition,
        position: &mut DisplaySourceTextPosition,
        row_source_start: &mut DisplayRowSourceStart,
        face_scan: &mut FaceScanCheckpoint,
        row_geometry: &DisplayRowGeometryState,
        row_visibility_limit: DisplayRowVisibilityLimit,
    ) -> DisplayRowTransitionContinuation {
        if row_transition.is_exhausted() {
            return DisplayRowTransitionContinuation::Exhausted;
        }
        self.apply_after_row_transition(position, row_source_start, face_scan);
        DisplayRowTransitionContinuation::after_visible_row_transition(
            row_transition,
            row_geometry,
            row_visibility_limit,
        )
    }
}

pub(crate) struct BufferSourceSpecialOverflowRenderRequest<'a> {
    prepared_append: &'a DisplaySourceSpecialCharPreparedAppend,
    context: BufferSourceSpecialOverflowRenderContext<'a>,
}

#[derive(Clone, Copy)]
pub(crate) struct BufferSourceSpecialOverflowRenderContext<'a> {
    text: &'a [u8],
    text_start_byte: usize,
    x_px: f32,
    right_edge_px: f32,
    wrap_mode: LineWrapMode,
    row_visibility_limit: DisplayRowVisibilityLimit,
    content_x: f32,
    has_prefix: bool,
    row_geometry_defaults: DisplayRowGeometryDefaults,
    display_text_row_base: usize,
    max_rows: usize,
    row_limit: DisplayRowLimit,
}

impl<'a> BufferSourceSpecialOverflowRenderContext<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        text: &'a [u8],
        text_start_byte: usize,
        x_px: f32,
        right_edge_px: f32,
        wrap_mode: LineWrapMode,
        row_visibility_limit: DisplayRowVisibilityLimit,
        content_x: f32,
        has_prefix: bool,
        row_geometry_defaults: DisplayRowGeometryDefaults,
        display_text_row_base: usize,
        max_rows: usize,
        row_limit: DisplayRowLimit,
    ) -> Self {
        Self {
            text,
            text_start_byte,
            x_px,
            right_edge_px,
            wrap_mode,
            row_visibility_limit,
            content_x,
            has_prefix,
            row_geometry_defaults,
            display_text_row_base,
            max_rows,
            row_limit,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BufferSourceSpecialOverflowRenderOutcome {
    Fits,
    AppendPrepared(DisplayRowTransitionContinuation),
    ContinueBufferWalk(DisplayRowTransitionContinuation),
}

impl BufferSourceSpecialOverflowRenderOutcome {
    pub(crate) fn should_break(self) -> bool {
        matches!(
            self,
            Self::AppendPrepared(
                DisplayRowTransitionContinuation::Exhausted
                    | DisplayRowTransitionContinuation::Hidden
            ) | Self::ContinueBufferWalk(
                DisplayRowTransitionContinuation::Exhausted
                    | DisplayRowTransitionContinuation::Hidden
            )
        )
    }

    pub(crate) fn should_continue_buffer_walk(self) -> bool {
        matches!(
            self,
            Self::ContinueBufferWalk(DisplayRowTransitionContinuation::Continue)
        )
    }
}

impl<'a> BufferSourceSpecialOverflowRenderRequest<'a> {
    pub(crate) fn new(
        prepared_append: &'a DisplaySourceSpecialCharPreparedAppend,
        context: BufferSourceSpecialOverflowRenderContext<'a>,
    ) -> Self {
        Self {
            prepared_append,
            context,
        }
    }

    pub(crate) fn render_if_needed_and_apply<
        B: LayoutBufferView,
        FS: crate::neovm_bridge::FaceServices,
    >(
        self,
        source_walk: &mut BufferSourceWalk<'_, B>,
        buffer: &B,
        state: BufferSourceLoopMutableState<'_, '_, '_, FS>,
    ) -> BufferSourceSpecialOverflowRenderOutcome {
        let BufferSourceLoopMutableState {
            mut progress,
            source_render,
            row_build,
            mut row_carryover,
            row_source_start,
            row_y_positions,
            ..
        } = state;
        let mut source_render = source_render;
        let context = self.context;

        match self.prepared_append.overflow_action(
            context.x_px,
            context.right_edge_px,
            context.wrap_mode,
        ) {
            None | Some(DisplaySourceSpecialCharOverflowAction::Fits) => {
                BufferSourceSpecialOverflowRenderOutcome::Fits
            }
            Some(DisplaySourceSpecialCharOverflowAction::Truncate { transition }) => {
                progress.reset_physical_line_tabs();
                let truncation_skip = source_walk
                    .consume_truncation_skip(context.text, progress.source_position())
                    .apply_to_progress(&mut progress);
                source_render
                    .output_emitter()
                    .note_truncated_end(LispCharPos1::new(
                        truncation_skip.charpos
                            + i64::from(
                                !truncation_skip.reached_line_break
                                    || truncation_skip.source_position.dpvec_index() > 0,
                            ),
                    ));
                let mut source_position = truncation_skip.source_position();
                truncation_skip.apply_before_row_transition(
                    row_carryover.line_numbers,
                    row_build.row_extend,
                    progress.row_progress_mut().x_mut(),
                    context.content_x,
                );
                let row_position = progress.row_position();
                let row_transition = DisplayRowTextWindowEmitContext::from_source_render(
                    context.row_geometry_defaults,
                    context.display_text_row_base,
                    row_y_positions,
                    context.max_rows,
                    row_build.row_geometry,
                    row_build.row_flags,
                    context.row_limit,
                    &mut source_render,
                )
                .emit_overflow_then_row_start(
                    transition,
                    LayoutCharPos0::new(progress.charpos()),
                    row_position,
                    row_carryover.render_state(context.has_prefix),
                    progress.row_progress_mut().col_mut(),
                );
                let synced_charpos = buffer
                    .layout_emacs_byte_pos_to_char_pos(EmacsBytePos::new(
                        context.text_start_byte + source_position.byte_idx(),
                    ))
                    .get() as i64;
                let continuation = truncation_skip.sync_after_row_transition_if_visible(
                    row_transition,
                    synced_charpos,
                    &mut source_position,
                    row_source_start,
                );
                source_walk
                    .source_position_update(source_position)
                    .apply_to_progress(&mut progress);
                if matches!(continuation, DisplayRowTransitionContinuation::Continue)
                    && source_render.output_emitter().collects_query_restarts()
                    && truncation_skip.reached_line_break
                    && truncation_skip.source_position.dpvec_index() == 0
                    && !context.has_prefix
                    && !row_carryover.line_numbers.is_enabled()
                    && !row_build.box_face.is_active()
                    && !row_build.min_width.is_active()
                    && source_walk.can_restart_after_truncation_newline(progress.charpos())
                {
                    source_render.output_emitter().note_query_restart(
                        crate::coords::layout_i64_char_pos_to_lisp_char_pos(progress.charpos()),
                    );
                }
                BufferSourceSpecialOverflowRenderOutcome::ContinueBufferWalk(continuation)
            }
            Some(DisplaySourceSpecialCharOverflowAction::Wrap { transition }) => {
                let special_wrap_action = BufferSourceSpecialWrapAction::new(progress.charpos());
                progress.continue_physical_line_after_visual_row(
                    progress.row_progress().x(),
                    context.content_x,
                );
                special_wrap_action.apply_before_row_transition(
                    row_build.row_extend,
                    progress.row_progress_mut().x_mut(),
                    context.content_x,
                );
                let next_row_start =
                    special_wrap_action.next_row_start_and_advance(row_source_start);
                let row_position = progress.row_position();
                let row_transition = DisplayRowTextWindowEmitContext::from_source_render(
                    context.row_geometry_defaults,
                    context.display_text_row_base,
                    row_y_positions,
                    context.max_rows,
                    row_build.row_geometry,
                    row_build.row_flags,
                    context.row_limit,
                    &mut source_render,
                )
                .emit_overflow_then_row_start(
                    transition,
                    next_row_start,
                    row_position,
                    row_carryover.render_state(context.has_prefix),
                    progress.row_progress_mut().col_mut(),
                );
                BufferSourceSpecialOverflowRenderOutcome::AppendPrepared(
                    special_wrap_action.transition_continuation(
                        row_transition,
                        row_build.row_geometry,
                        context.row_visibility_limit,
                    ),
                )
            }
        }
    }
}
