//! Buffer text visible-loop rendering.

use crate::buffer_source::face_resolution::*;
use crate::buffer_source::loop_context::BufferSourceLoopRequestContext;
use crate::buffer_source::loop_state::BufferSourceLoopMutableState;
use crate::buffer_source::render::{
    BufferSourceRenderRequest, emit_nested_source_visual_wrap_with_break, emit_word_wrap_rewind,
};
use crate::buffer_source::row_lifecycle::{
    BufferSourceInvisibleTextRenderContext, BufferSourceInvisibleTextRenderOutcome,
    LongLineHscrollJump,
};
use crate::buffer_source::row_prelude::BufferSourceRowPreludeRequestContext;
use crate::buffer_source::walk::*;
use crate::display_cursor::{
    CapturedCursorInfo, CapturedCursorPlacement, CapturedCursorSlotWidth,
    capture_cursor_approximation,
};
use crate::display_row::face_state::DisplayRowActiveFaceState;
use crate::display_row::hscroll_clip::DisplayRowGlyphlessAdvance;
use crate::display_row::lisp_string::DisplayRowPrefixRequest;
use crate::neovm_bridge::LayoutBufferView;
use crate::types::WindowParams;

/// What the row that starts a line does about the text left of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineHscrollStart {
    /// The row takes its text from where the walk stands.
    Ready,
    /// The walk jumped over hidden text and stands somewhere else now.
    Jumped,
    /// The jump ends beyond the text that was read.
    NeedsMoreText,
}

/// Numeric result owned by one exclusive source walk; it carries no buffer or
/// Lisp references and introduces no shared mutable state between mutators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BufferSourceVisibleLoopOutcome {
    Complete,
    /// GNU move_it_to(ZV) reached a fresh buffer row before EOB strings.
    MiniSourcePositionReached,
    SyncHorizonExhausted,
    QueryHorizonExhausted,
    GlyphMatrixCapacityExhausted,
    /// A stable ordinary buffer glyph answered the query inside its row.
    QueryTargetReached,
    /// The live source proof selected the matching earlier retained frontier.
    EarlyBoundaryReached,
    /// An inconsistent selected/builder frontier requires ordinary replay fallback.
    SyncStateInvalid,
}

impl<'rows, 'emit, 'surface, FS: crate::neovm_bridge::FaceServices>
    BufferSourceLoopMutableState<'rows, 'emit, 'surface, FS>
{
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_visible_steps<'request, B: LayoutBufferView>(
        &mut self,
        loop_context: BufferSourceLoopRequestContext,
        source_walk: &mut BufferSourceWalk<'request, B>,
        row_prelude_context: BufferSourceRowPreludeRequestContext,
        face_resolution_context: BufferSourceFaceResolutionContext<'request, B>,
        text: &'request [u8],
        params: &'request WindowParams,
        active_face_state: &mut DisplayRowActiveFaceState,
        buffer: &B,
    ) -> BufferSourceVisibleLoopOutcome
    where
        'surface: 'request,
    {
        // P4.8(b): walk-scoped, because a refusal window is a claim about
        // absolute buffer positions this walk has already classified. It
        // needs no invalidation — point does not move during a walk, and a
        // window the walk has passed can never cover a later position.
        let mut route_refusals = crate::buffer_source::row_route::RouteRefusalWindow::default();
        let tty_glyphless = crate::neovm_bridge::TtyGlyphlessCharDisplay::capture(buffer);
        let mut walk_caches = BufferWalkCaches::capture(
            buffer,
            face_resolution_context.face_resolver(),
            neovm_core::buffer::EmacsByteRange::new(
                neovm_core::buffer::EmacsBytePos::new(loop_context.text_start_byte()),
                neovm_core::buffer::EmacsBytePos::new(
                    loop_context.text_start_byte().saturating_add(text.len()),
                ),
            ),
        );
        while self.progress.byte_idx() < text.len()
            && self
                .row_build
                .row_geometry
                .current_row_is_visible(loop_context.row_visibility_limit())
        {
            if loop_context.glyph_matrix_capacity_exhausted(&self.row_build.row_geometry) {
                return BufferSourceVisibleLoopOutcome::GlyphMatrixCapacityExhausted;
            }
            match self.begin_line_hscroll(
                source_walk,
                loop_context,
                row_prelude_context,
                text,
                params,
                active_face_state,
            ) {
                LineHscrollStart::Ready => {}
                LineHscrollStart::Jumped => continue,
                LineHscrollStart::NeedsMoreText => break,
            }
            self.render_row_prelude(row_prelude_context, params, active_face_state, buffer);
            if let Some(deferred) = self.invisible_text_checkpoint.take_deferred_ellipsis() {
                if let BufferSourceInvisibleTextRenderOutcome::EllipsisContinuesOnNextRow(
                    wrap_break,
                ) = loop_context
                    .invisible_text_request(
                        text,
                        self.surface.append_surface,
                        active_face_state,
                        0.0,
                    )
                    .place_deferred_ellipsis(buffer, deferred, self.reborrow())
                {
                    self.row_carryover.line_numbers.mark_continuation_row();
                    if emit_nested_source_visual_wrap_with_break(
                        loop_context,
                        self.reborrow(),
                        wrap_break,
                    )
                    .should_break()
                    {
                        break;
                    }
                    continue;
                }
            }

            let mid_display_vector = self.progress.dpvec_index() > 0;
            if !mid_display_vector {
                let invisible_text_outcome = self.render_invisible_text_for_context(
                    loop_context,
                    source_walk,
                    text,
                    active_face_state,
                    buffer,
                );
                match invisible_text_outcome {
                    BufferSourceInvisibleTextRenderOutcome::Visible => {}
                    BufferSourceInvisibleTextRenderOutcome::RenderBoundaryOverlayStrings => {
                        if !self.render_next_source_item_for_context(
                            &loop_context,
                            source_walk,
                            &row_prelude_context,
                            face_resolution_context,
                            text,
                            params,
                            active_face_state,
                            buffer,
                        ) {
                            break;
                        }
                        continue;
                    }
                    BufferSourceInvisibleTextRenderOutcome::HiddenSpanApplied => continue,
                    BufferSourceInvisibleTextRenderOutcome::EllipsisContinuesOnNextRow(
                        wrap_break,
                    ) => {
                        self.row_carryover.line_numbers.mark_continuation_row();
                        if emit_nested_source_visual_wrap_with_break(
                            loop_context,
                            self.reborrow(),
                            wrap_break,
                        )
                        .should_break()
                        {
                            break;
                        }
                        continue;
                    }
                    BufferSourceInvisibleTextRenderOutcome::RewindToWordWrap(break_candidate) => {
                        if emit_word_wrap_rewind(
                            loop_context,
                            self.reborrow(),
                            source_walk,
                            break_candidate,
                        )
                        .should_break()
                        {
                            break;
                        }
                        continue;
                    }
                }
            }

            self.render_face_checkpoint_for_context(
                face_resolution_context,
                active_face_state,
                loop_context.text_start_byte(),
                &mut walk_caches,
            );

            // The two cooperating render paths, tried in order. The route is
            // the WHOLE-ROW fast path: when the classifier can prove a row
            // plain, it plans and commits the row body in one pass through
            // render_plan.rs, and hands the newline back to the line-break
            // lifecycle below. It does NOT go through the element arm — the
            // two paths share the row lifecycle, not the renderer.
            //
            // Coverage is capability-bounded, not total (~44% of attempts;
            // display tables, point rows, box faces and word wrap genuinely
            // cannot route), so the element arm below is the GENERAL path and
            // renders everything the route refuses.
            if !mid_display_vector {
                use crate::buffer_source::row_route::PlainRowRouteOutcome;
                match self.try_render_plain_row_via_item_renderer(
                    crate::buffer_source::row_route::PlainRowRouteRequest::new(
                        loop_context,
                        face_resolution_context,
                        text,
                        params,
                        tty_glyphless,
                    ),
                    source_walk,
                    active_face_state,
                    &mut route_refusals,
                    &mut walk_caches,
                ) {
                    PlainRowRouteOutcome::Rendered => continue,
                    PlainRowRouteOutcome::RenderedAndStop => break,
                    PlainRowRouteOutcome::NotRouted => {}
                }
            }

            if !self.render_next_source_item_for_context(
                &loop_context,
                source_walk,
                &row_prelude_context,
                face_resolution_context,
                text,
                params,
                active_face_state,
                buffer,
            ) {
                break;
            }
        }

        match self.source_render.output_emitter().restart_sync_state() {
            crate::window_output::RestartSyncState::Selected => {
                return BufferSourceVisibleLoopOutcome::EarlyBoundaryReached;
            }
            crate::window_output::RestartSyncState::Invalid => {
                return BufferSourceVisibleLoopOutcome::SyncStateInvalid;
            }
            crate::window_output::RestartSyncState::Continuing => {}
        }

        // Completion wins over an acquisition boundary even when the target
        // was the last copied character. Neither boundary is semantic EOB.
        if self.source_render.output_emitter().query_target_reached() {
            return BufferSourceVisibleLoopOutcome::QueryTargetReached;
        }

        // Edit-sync and backward-scroll walks stop at the synchronized row
        // boundary via `exhaust_rows(max_rows)`. That intentional stop is not
        // a glyph-matrix capacity overflow and must not grow
        // `glyph_matrix_row_scale` or fail an artificial sync horizon check.
        if self
            .source_render
            .output_emitter()
            .measurement_stop_reached()
            || self
                .source_render
                .output_render()
                .with_output_target_parts(|mut output, _, _| {
                    output.builder().has_edit_sync_reached()
                })
        {
            return BufferSourceVisibleLoopOutcome::Complete;
        }

        // A row-count limit can stop the loop exactly before the next desired
        // matrix row. Only a still-visible row with actual source/EOB work is
        // a capacity overflow; an acquisition horizon is a separate outcome.
        let has_row_work = self.progress.byte_idx() < text.len()
            || (self.progress.byte_idx() == text.len()
                && self.progress.charpos() == loop_context.accessible_end()
                && text.last() == Some(&b'\n'));
        if has_row_work
            && loop_context.glyph_matrix_capacity_exhausted(&self.row_build.row_geometry)
        {
            return BufferSourceVisibleLoopOutcome::GlyphMatrixCapacityExhausted;
        }

        if loop_context.exhausted_sync_horizon(
            self.progress.byte_idx(),
            text.len(),
            self.progress.charpos(),
        ) {
            return BufferSourceVisibleLoopOutcome::SyncHorizonExhausted;
        }

        // A query's acquisition limit is not ZV. Do not emit the EOB
        // prelude or tail while another visible row still needs source.
        let current_row_visible = self
            .row_build
            .row_geometry
            .current_row_is_visible(loop_context.row_visibility_limit());
        if (loop_context.exhausted_window_horizon(
            self.progress.byte_idx(),
            text.len(),
            self.progress.charpos(),
        ) && (self.progress.byte_idx() == text.len() || current_row_visible))
            || (loop_context.exhausted_row_horizon(
                self.progress.byte_idx(),
                text.len(),
                self.progress.charpos(),
            ) && current_row_visible)
        {
            tracing::debug!(
                "layout_window_rust: window horizon exhausted byte_idx={} text_len={} charpos={} accessible_end={} row_visible={}",
                self.progress.byte_idx(),
                text.len(),
                self.progress.charpos(),
                loop_context.accessible_end(),
                current_row_visible,
            );
            // A physical-line scan that ends exactly at the copied boundary
            // cannot certify the last row, even if its transition filled the
            // viewport. Complete display elements may jump beyond that slice;
            // they need more acquisition only while another row is visible.
            return BufferSourceVisibleLoopOutcome::QueryHorizonExhausted;
        }

        // GNU move_it_to(ZV) tests Buffer/GET_FROM_BUFFER before fetching
        // the next display element on a new row (xdisp.c:11096). A completed
        // hard newline at ZV therefore stops before its empty-row prefix or
        // EOB overlay strings. Presentation keeps both tails.
        if params.source_extent == crate::types::WindowSourceExtent::AccessibleEnd
            && self.progress.byte_idx() == text.len()
            && self.progress.charpos() == loop_context.accessible_end()
            && text.last() == Some(&b'\n')
            && self.row_source_start.covers(self.progress.charpos())
            && !self
                .row_source_start
                .covers(self.progress.charpos().saturating_sub(1))
            && self.source_render.output_rows().last().is_some_and(|row| {
                row.end_source.is_buffer()
                    && row.end_buffer_pos
                        == Some(neovm_core::buffer::LispCharPos1::new(
                            self.progress.charpos(),
                        ))
            })
        {
            return BufferSourceVisibleLoopOutcome::MiniSourcePositionReached;
        }

        // A trailing newline begins the next visual row at the same moment it
        // consumes the final source byte.  That row is still a real, visible
        // EOB row, but the byte-driven loop above cannot enter once more to
        // render its prelude.  Complete the WHOLE pending prelude before the
        // tail captures point; line numbers reserve a blank prefix beyond ZV,
        // while line-prefix keeps the same row-begin lifecycle as every other
        // visual row.
        if self.progress.byte_idx() >= text.len()
            && self
                .row_build
                .row_geometry
                .current_row_is_visible(loop_context.row_visibility_limit())
        {
            self.row_carryover.line_numbers.mark_beyond_accessible_end();
            // No text is left here, so there is nothing to jump over.
            self.begin_line_hscroll(
                source_walk,
                loop_context,
                row_prelude_context,
                text,
                params,
                active_face_state,
            );
            self.render_row_prelude(row_prelude_context, params, active_face_state, buffer);
        }
        BufferSourceVisibleLoopOutcome::Complete
    }

    /// Lay the row that starts a line out from the line's start, left of the
    /// window by the columns it is scrolled. The complete working row survives
    /// until final shaping and newline resolution; publication crops it.
    fn begin_line_hscroll<'request, B: LayoutBufferView>(
        &mut self,
        source_walk: &BufferSourceWalk<'request, B>,
        loop_context: BufferSourceLoopRequestContext,
        row_prelude_context: BufferSourceRowPreludeRequestContext,
        text: &'request [u8],
        params: &WindowParams,
        active_face_state: &DisplayRowActiveFaceState,
    ) -> LineHscrollStart {
        let Some(columns) = self.row_carryover.hscroll.pending() else {
            return LineHscrollStart::Ready;
        };
        let line_start = self.progress.source_position();
        let jump = source_walk.long_line_hscroll_jump(
            text,
            line_start,
            columns,
            params.query_target.map(|target| target.get()),
        );
        if let LongLineHscrollJump::NeedsMoreText(slice_end) = jump {
            self.progress.apply_source_position(slice_end);
            return LineHscrollStart::NeedsMoreText;
        }
        self.row_carryover.hscroll.take_pending();

        // Line numbers are structural TEXT_AREA content. GNU produces them
        // after the hidden-source walk; protect their already-owned glyphs.
        // Line-/wrap-prefix strings, on the other hand, use the shifted pen.
        self.render_pending_line_number_prefix(row_prelude_context);
        row_prelude_context.begin_canonical_graphical_hscroll(
            &mut self.source_render,
            &mut self.progress.visual_row_progress(),
            self.row_build.row_geometry,
            self.surface.append_surface,
            active_face_state,
            self.face_ids,
            params,
            columns,
        );
        // GNU records `row->start` before it moves over the hidden columns
        // (src/xdisp.c:25857), so the row starts where the line does.
        self.source_render.output_emitter().note_row_hscroll_start(
            neovm_core::buffer::LispCharPos1::new(line_start.charpos().saturating_add(1)),
        );

        // `fast_move_it_horizontally` counts one column for each character it
        // passes. For a line that ends left of the window GNU takes "arbitrary
        // value < first_visible_x" as the end, one column short of it
        // (src/xdisp.c:25906-25922).
        let (landing, passed_columns) = match jump {
            LongLineHscrollJump::WindowEdge(landing) => (landing, columns.get()),
            LongLineHscrollJump::LineEnd(landing) => (landing, columns.get() - 1),
            LongLineHscrollJump::NotApplicable | LongLineHscrollJump::NeedsMoreText(_) => {
                return LineHscrollStart::Ready;
            }
        };
        self.pass_hidden_columns(passed_columns, params.char_width.max(1.0));
        // The jump also passes the line prefix by: GNU calls
        // `handle_line_prefix` only when it does not move over hidden text.
        *self.row_carryover.prefix_request = DisplayRowPrefixRequest::None;
        self.progress.apply_source_position(landing);
        let point = loop_context.point_charpos();
        if self.row_source_start.covers(point)
            && point < landing.charpos()
            && self.cursor_info.is_missing()
        {
            // GNU keeps the cursor of a line whose point is hidden on the
            // line's first visible cell.
            let edge = self.progress.row_position();
            capture_cursor_approximation(
                self.cursor_info,
                CapturedCursorInfo::from_active_face_state(
                    active_face_state,
                    CapturedCursorPlacement::from_row_text_position(
                        self.row_build.row_geometry.text_position(edge.x_px(), 0, 0),
                        CapturedCursorSlotWidth::FaceChar,
                        false,
                    ),
                ),
            );
        }
        LineHscrollStart::Jumped
    }

    /// Move the pen over columns that no glyph stands for.
    fn pass_hidden_columns(&mut self, columns: u32, char_width: f32) {
        let width_px = columns as f32 * char_width;
        let (x, col) = self.progress.row_progress_mut().coordinates_mut();
        *x += width_px;
        *col += columns as usize;
        let before_text_glyph = self
            .source_render
            .capture_glyph_checkpoint()
            .text_glyph_count();
        self.source_render
            .output_emitter()
            .note_hscroll_glyphless_advances(
                self.row_build.row_geometry.row(),
                &[DisplayRowGlyphlessAdvance {
                    before_text_glyph,
                    width_px,
                }],
            );
    }

    /// An owned pushed-string session can start another row without returning
    /// to the outer buffer loop. Re-arm its clipping between the two preludes.
    pub(crate) fn render_nested_row_prelude<B: LayoutBufferView>(
        &mut self,
        context: BufferSourceRowPreludeRequestContext,
        params: &WindowParams,
        active_face_state: &DisplayRowActiveFaceState,
        buffer: &B,
    ) {
        self.render_pending_line_number_prefix(context);
        if let Some(columns) = self.row_carryover.hscroll.take_pending() {
            context.begin_canonical_graphical_hscroll(
                &mut self.source_render,
                &mut self.progress.visual_row_progress(),
                self.row_build.row_geometry,
                self.surface.append_surface,
                active_face_state,
                self.face_ids,
                params,
                columns,
            );
        }
        self.render_row_prelude(context, params, active_face_state, buffer);
    }

    pub(crate) fn render_row_prelude<B: LayoutBufferView>(
        &mut self,
        context: BufferSourceRowPreludeRequestContext,
        params: &WindowParams,
        active_face_state: &DisplayRowActiveFaceState,
        buffer: &B,
    ) {
        self.render_pending_line_number_prefix(context);

        let prefix_requested = self.row_carryover.prefix_request.is_requested();
        if !prefix_requested {
            // This prelude runs before every source item. With no pending
            // prefix, the old checkpoint/snapshot path retained zero added
            // glyphs and cleared the saved fragment. Preserve that transition
            // without cloning the growing row on every character.
            self.beyond_accessible_end_line_prefix.replace(None);
            return;
        }
        let wrap_prefix = self.row_carryover.prefix_request.is_wrap();
        let line_prefix_checkpoint =
            (!wrap_prefix).then(|| self.source_render.capture_glyph_checkpoint());
        let row_position = if wrap_prefix {
            // GNU computes TABs inside a wrap-prefix from the current screen
            // row, not from the continued physical line.
            self.progress.row_position().on_screen_line_tab_grid()
        } else {
            self.progress.row_position()
        };
        let prefix_start_x = row_position.x_px();
        let charpos = self.progress.charpos();
        let prefix_end_x = {
            let (x, col) = self.progress.row_progress_mut().coordinates_mut();
            context
                .line_prefix_request(
                    self.surface.append_surface,
                    self.row_build.row_geometry,
                    active_face_state,
                    0.0,
                    row_position,
                    params,
                )
                .render_requested_with_source_state_and_apply(
                    self.row_carryover.prefix_request,
                    &mut self.source_render,
                    buffer,
                    charpos,
                    self.face_ids,
                    x,
                    col,
                );
            *x
        };
        if prefix_requested {
            // Like GNU's per-glyph max_ascent/max_descent updates, promote
            // both the emitted row and the walk geometry before buffer text.
            // Only do this at the prefix boundary, not on every text step.
            self.source_render
                .include_current_row_visible_content_metrics(
                self.face_ids,
                crate::display_row::metrics::DisplayRowFallbackMetrics::from_default_face_extents(
                    params.char_width,
                    self.row_build.row_geometry.height(),
                    self.row_build.row_geometry.ascent(),
                ),
                self.row_build.row_geometry,
            );
        }
        // Prefixes decorate the row but do not count as source progress when
        // a pushed string retries an oversized element on a fresh row.
        self.progress.record_row_text_start();
        if wrap_prefix {
            self.progress
                .record_wrap_prefix_width((prefix_end_x - prefix_start_x).max(0.0));
        } else if let (Some(checkpoint), Some(row)) = (
            line_prefix_checkpoint,
            self.source_render.current_row_snapshot(),
        ) {
            self.beyond_accessible_end_line_prefix.replace(
                crate::buffer_source::end_of_buffer_rows::BeyondAccessibleEndLinePrefix::capture(
                    checkpoint, row,
                ),
            );
        }
    }

    fn render_pending_line_number_prefix(&mut self, context: BufferSourceRowPreludeRequestContext) {
        context
            .line_number_prefix_request()
            .render_pending_with_source_state(
                self.row_carryover.line_numbers,
                &mut self.source_render,
                self.face_ids,
                self.row_build.row_geometry,
                self.face_scan,
            );
    }

    fn render_invisible_text_for_context<'request, B: LayoutBufferView>(
        &mut self,
        loop_context: BufferSourceLoopRequestContext,
        source_walk: &mut BufferSourceWalk<'_, B>,
        text: &'request [u8],
        active_face_state: &'request DisplayRowActiveFaceState,
        buffer: &B,
    ) -> BufferSourceInvisibleTextRenderOutcome
    where
        'surface: 'request,
    {
        let request = loop_context.invisible_text_request(
            text,
            self.surface.append_surface,
            active_face_state,
            0.0,
        );
        self.render_invisible_text_at_checkpoint(source_walk, request, buffer)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_next_source_item_for_context<'request, 'face, B: LayoutBufferView>(
        &mut self,
        loop_context: &'face BufferSourceLoopRequestContext,
        source_walk: &mut BufferSourceWalk<'request, B>,
        row_prelude_context: &'face BufferSourceRowPreludeRequestContext,
        face_resolution_context: BufferSourceFaceResolutionContext<'request, B>,
        text: &'request [u8],
        params: &'request WindowParams,
        active_face_state: &'face DisplayRowActiveFaceState,
        buffer: &B,
    ) -> bool
    where
        'surface: 'request,
    {
        BufferSourceRenderRequest::new(
            loop_context,
            text,
            params,
            active_face_state,
            self.reborrow(),
        )
        .with_row_prelude_context(row_prelude_context)
        .render_next_and_apply(source_walk, face_resolution_context, buffer)
    }

    fn render_invisible_text_at_checkpoint<B: LayoutBufferView>(
        &mut self,
        source_walk: &mut BufferSourceWalk<'_, B>,
        request: BufferSourceInvisibleTextRenderContext<'_>,
        buffer: &B,
    ) -> BufferSourceInvisibleTextRenderOutcome {
        request.render_at_checkpoint_and_apply(source_walk, buffer, self.reborrow())
    }

    #[inline]
    pub(super) fn render_face_checkpoint_for_context<B: LayoutBufferView>(
        &mut self,
        face_resolution_context: BufferSourceFaceResolutionContext<'_, B>,
        active_face_state: &mut DisplayRowActiveFaceState,
        text_start_byte: usize,
        walk_caches: &mut BufferWalkCaches,
    ) {
        let charpos = self.progress.charpos();
        if !self.face_scan.should_resolve_at(charpos as usize) {
            return;
        }
        let bytepos = neovm_core::buffer::EmacsBytePos::new(
            text_start_byte.saturating_add(self.progress.byte_idx()),
        );
        let pre_fetched = walk_caches
            .overlays
            .checkpoint_window_at(face_resolution_context.buffer(), bytepos);
        face_resolution_context.resolve_at_checkpoint_with_source_state_and_overlays(
            &mut self.source_render.reborrow(),
            self.face_scan,
            self.face_ids,
            active_face_state,
            self.row_build.row_geometry,
            self.row_build.row_extend,
            self.row_build.box_face,
            self.progress.row_progress().x(),
            charpos,
            pre_fetched,
            Some(&mut walk_caches.faces),
        );
    }
}
