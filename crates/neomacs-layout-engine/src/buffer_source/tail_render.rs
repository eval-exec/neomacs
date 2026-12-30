//! Buffer source post-loop tail rendering and install context.

use crate::buffer_source::loop_context::BufferSourceLoopRequestContext;
use crate::buffer_source::loop_state::BufferSourceRowCarryoverState;
use crate::display_cursor::CursorCaptureState;
use crate::display_row::face_state::DisplayRowActiveFaceState;
use crate::display_row::geometry::{
    DisplayRowFlags, DisplayRowGeometryState, DisplayRowLimit, DisplayRowYPositions,
};
use crate::display_row::overlay_string::BufferOverlayStringTextRowRenderContext;
use crate::display_row::source_render::TextRowSourceRenderState;
use crate::display_row::walk_state::{
    DisplayRowSourceStart, FaceScanCheckpoint, TallPointRowScrollContext,
};
use crate::display_source_progress::DisplaySourceVisualRowProgress;
use crate::display_text_window_row_lifecycle::{
    OrdinaryEobRowAdmission, TallPointRowScrollMode, TextWindowBodyInstallRenderContext,
    TextWindowBodyInstallRequest, TextWindowCursorPublishStatus, TextWindowFinishRequest,
    TextWindowFinishState, TextWindowTailFinalizeContext, TextWindowTailFinalizeRequest,
    TextWindowTailFinalizeState, TextWindowVisibilityRetryOutcome,
    TextWindowVisibilityRetryRequest, ordinary_eob_row_admission,
};
use crate::frame_face_arena::FrameFaceAttempt;
use crate::neovm_bridge::{LayoutBufferView, ResolvedFace, RustBufferAccess};
use crate::scroll_policy::ScrollPolicy;
use crate::types::WindowParams;
use crate::viewport_resolution::ForwardViewportMeasurement;
use crate::window_layout::WindowChromeMetrics;
use neomacs_display_protocol::types::FaceId;
use neovm_core::window::{
    DisplayRowSnapshot, PresentedWindowRegions, WindowPresentationSnapshot, geometry::CellOrigin,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferSourceBodyInstallContext {
    output_window_id: u64,
    display_text_row_base: usize,
    output_cols: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferSourceRetryBounds {
    text_area_top: i64,
    text_area_bottom: i64,
}

pub(crate) struct BufferSourceTailRequestContext<'a> {
    pub(crate) params: &'a WindowParams,
    pub(crate) window_start: i64,
    accessible_start: i64,
    accessible_end: i64,
    display_text_row_base: usize,
    text_area_left: f32,
    window_top: f32,
    text_y: f32,
    text_height: f32,
    char_width: f32,
    char_height: f32,
    row_limit: DisplayRowLimit,
    retry_bounds: BufferSourceRetryBounds,
    forward_viewport_measurement: Option<ForwardViewportMeasurement>,
    tall_point_row_scroll_mode: TallPointRowScrollMode,
    body_install_context: BufferSourceBodyInstallContext,
    reserve_right_special_col: bool,
    reserve_right_border_col: bool,
    right_edge_face_id: FaceId,
    right_edge_face: &'a ResolvedFace,
    cell_origin: CellOrigin,
    regions: PresentedWindowRegions,
}

/// Cursor-row proof from the completed real source/overlay producer. This
/// numeric result belongs to one exclusive attempt and carries no Lisp owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BufferSourceEobCursorRow {
    Unchanged,
    Unavailable { boundary: GnuMiniEobSourceBoundary },
}

/// Actual buffer-row boundary before EOB strings. The source producer owns
/// this numeric fact exclusively; it carries no Lisp state between mutators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GnuMiniEobSourceBoundary {
    BufferScreenLine,
    FreshLineAfterBufferNewline,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BufferSourcePostLoopRenderOutcome {
    pub(crate) retry: TextWindowVisibilityRetryOutcome,
    pub(crate) rendered_rows_len: usize,
    pub(crate) cursor_publish_status: TextWindowCursorPublishStatus,
    pub(crate) eob_cursor_row: BufferSourceEobCursorRow,
}

impl BufferSourceBodyInstallContext {
    pub(crate) fn new(
        output_window_id: u64,
        display_text_row_base: usize,
        output_cols: usize,
    ) -> Self {
        Self {
            output_window_id,
            display_text_row_base,
            output_cols,
        }
    }

    pub(crate) fn display_text_row_base(self) -> usize {
        self.display_text_row_base
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn request<'a>(
        self,
        window_start: i64,
        accessible_end: i64,
        reserve_right_special_col: bool,
        reserve_right_border_col: bool,
        row_flags: &'a DisplayRowFlags,
        right_edge_face_id: FaceId,
        right_edge_face: &'a ResolvedFace,
        char_width: f32,
    ) -> TextWindowBodyInstallRequest<'a> {
        TextWindowBodyInstallRequest::new(TextWindowBodyInstallRenderContext::new(
            self.output_window_id,
            window_start,
            accessible_end,
            reserve_right_special_col,
            reserve_right_border_col,
            self.display_text_row_base,
            self.output_cols,
            row_flags,
            right_edge_face_id,
            right_edge_face,
            char_width,
        ))
    }

    #[cfg(test)]
    pub(crate) fn output_cols(self) -> usize {
        self.output_cols
    }
}

impl BufferSourceRetryBounds {
    pub(crate) fn new(text_area_top: i64, text_area_bottom: i64) -> Self {
        Self {
            text_area_top,
            text_area_bottom,
        }
    }

    pub(crate) fn text_area_top(self) -> i64 {
        self.text_area_top
    }

    pub(crate) fn text_area_bottom(self) -> i64 {
        self.text_area_bottom
    }
}

impl<'a> BufferSourceTailRequestContext<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        params: &'a WindowParams,
        window_start: i64,
        accessible_start: i64,
        accessible_end: i64,
        display_text_row_base: usize,
        text_area_left: f32,
        window_top: f32,
        text_y: f32,
        text_height: f32,
        char_width: f32,
        char_height: f32,
        row_limit: DisplayRowLimit,
        retry_bounds: BufferSourceRetryBounds,
        forward_viewport_measurement: Option<ForwardViewportMeasurement>,
        tall_point_row_scroll_mode: TallPointRowScrollMode,
        body_install_context: BufferSourceBodyInstallContext,
        reserve_right_special_col: bool,
        reserve_right_border_col: bool,
        right_edge_face_id: FaceId,
        right_edge_face: &'a ResolvedFace,
        cell_origin: CellOrigin,
        regions: PresentedWindowRegions,
    ) -> Self {
        Self {
            params,
            window_start,
            accessible_start,
            accessible_end,
            display_text_row_base,
            text_area_left,
            window_top,
            text_y,
            text_height,
            char_width,
            char_height,
            row_limit,
            retry_bounds,
            forward_viewport_measurement,
            tall_point_row_scroll_mode,
            body_install_context,
            reserve_right_special_col,
            reserve_right_border_col,
            right_edge_face_id,
            right_edge_face,
            cell_origin,
            regions,
        }
    }

    pub(crate) fn tail_finalize_request<'request>(
        &'request self,
        text: crate::unicode::EmacsTextSlice<'request>,
        charpos: i64,
        point_is_visible_eob: bool,
        preceding_zv_byte: crate::window_output::MiniPrecedingZvByte,
    ) -> TextWindowTailFinalizeRequest<'request> {
        TextWindowTailFinalizeRequest::new(
            TextWindowTailFinalizeContext::new(
                self.params,
                text,
                self.display_text_row_base,
                self.text_area_left,
                self.window_top,
                self.text_y,
                self.text_height,
                self.char_width,
                self.char_height,
                self.window_start,
                self.params.point_charpos().get(),
                charpos,
                point_is_visible_eob,
                self.row_limit,
            )
            .with_preceding_zv_byte(preceding_zv_byte),
        )
    }

    pub(crate) fn visibility_retry_request<'rows, 'buf, B>(
        &'rows self,
        rows: &'rows [DisplayRowSnapshot],
        charpos: i64,
        point_is_visible_eob: bool,
        point_row_prefix_height: Option<i64>,
        buf_access: &'rows RustBufferAccess<'buf, B>,
    ) -> TextWindowVisibilityRetryRequest<'rows, 'buf, B>
    where
        B: LayoutBufferView,
    {
        let point = self.params.point_charpos().get();
        let point_row_ends_at_eob_without_newline =
            crate::display_row::walk_state::point_row_ends_at_eob_without_newline(
                rows,
                point,
                self.accessible_end,
                buf_access,
            );
        TextWindowVisibilityRetryRequest::new(
            rows,
            self.window_start,
            self.accessible_start,
            self.accessible_end,
            point,
            charpos,
            point_is_visible_eob,
            self.retry_bounds.text_area_top(),
            self.retry_bounds.text_area_bottom(),
            ScrollPolicy::from_window_params(self.params),
            self.params.scroll_margin,
            self.forward_viewport_measurement.as_ref(),
            buf_access,
        )
        .with_wrap_mode(self.params.wrap_mode)
        .with_tall_point_row_context(TallPointRowScrollContext {
            default_line_height: self.char_height.round().max(1.0) as i64,
            scroll_step: self.params.scroll_step,
            make_cursor_line_fully_visible: self.params.make_cursor_line_fully_visible,
            is_minibuffer: self.params.is_minibuffer(),
            has_vscroll: self.params.vscroll != 0,
            force_start: self.params.force_start,
            temp_scroll_step: self.tall_point_row_scroll_mode.temp_scroll_step,
            already_scrolled_this_redisplay: self.tall_point_row_scroll_mode.already_scrolled,
            initial_extra_scroll_margin_lines: self
                .tall_point_row_scroll_mode
                .initial_extra_scroll_margin_lines,
            point_row_prefix_height,
            point_row_ends_at_eob_without_newline,
        })
    }

    pub(crate) fn body_install_request<'request>(
        &'request self,
        row_flags: &'request DisplayRowFlags,
    ) -> TextWindowBodyInstallRequest<'request> {
        self.body_install_context
            .request(
                self.window_start,
                self.params.walk_end_charpos().get(),
                self.reserve_right_special_col
                    || (self.params.window_system
                        && self.params.measurement_width.is_none()
                        && (self.params.left_fringe_width == 0.0
                            || self.params.right_fringe_width == 0.0)),
                self.reserve_right_border_col,
                row_flags,
                self.right_edge_face_id,
                self.right_edge_face,
                self.char_width,
            )
            .with_graphical_fringe_widths(self.params.window_system.then_some((
                self.params.left_fringe_width,
                self.params.right_fringe_width,
            )))
    }

    pub(crate) fn finish_request(
        &self,
        measured_chrome_heights: WindowChromeMetrics,
    ) -> TextWindowFinishRequest {
        // Report the chrome rows' *measured* heights (GNU `w->mode_line_height`)
        // — a tall `display` element grows these past the face-only estimate the
        // text-area geometry was reserved from.
        TextWindowFinishRequest::new(
            self.cell_origin,
            self.regions,
            measured_chrome_heights.mode_line_height as i64,
            measured_chrome_heights.header_line_height as i64,
            measured_chrome_heights.tab_line_height as i64,
        )
    }

    pub(crate) fn finish_and_install(
        &self,
        finish_state: TextWindowFinishState<'_>,
        measured_chrome_heights: WindowChromeMetrics,
        window_snapshot: &mut Option<WindowPresentationSnapshot>,
    ) {
        let finished_window = self
            .finish_request(measured_chrome_heights)
            .finish_and_snapshot(finish_state);
        assert!(window_snapshot.is_none(), "one snapshot per leaf attempt");
        *window_snapshot = Some(WindowPresentationSnapshot::live(
            finished_window.into_snapshot(),
        ));
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_buffer_source_tail_and_decide_retry<
    'request,
    'rows,
    'emit,
    'surface,
    'buf,
    B: LayoutBufferView,
    FS: crate::neovm_bridge::FaceServices,
>(
    loop_context: BufferSourceLoopRequestContext,
    mut source_render: TextRowSourceRenderState<'emit, FS>,
    mut row_progress: DisplaySourceVisualRowProgress<'emit>,
    row_geometry: &'emit mut DisplayRowGeometryState,
    row_flags: &'emit mut DisplayRowFlags,
    cursor_info: &'emit mut CursorCaptureState,
    row_source_start: &'emit mut DisplayRowSourceStart,
    row_y_positions: &'rows mut DisplayRowYPositions,
    face_ids: &'emit mut FrameFaceAttempt,
    row_carryover: BufferSourceRowCarryoverState<'emit>,
    face_scan: &'emit mut FaceScanCheckpoint,
    overlay_context: BufferOverlayStringTextRowRenderContext<'surface>,
    tail_context: &BufferSourceTailRequestContext<'_>,
    text: &'request [u8],
    byte_idx: usize,
    charpos: i64,
    active_face_state: &'request DisplayRowActiveFaceState,
    buffer: &B,
    buf_access: &'rows RustBufferAccess<'buf, B>,
    source_stop: crate::buffer_source::loop_render::BufferSourceVisibleLoopOutcome,
) -> BufferSourcePostLoopRenderOutcome
where
    'surface: 'request,
{
    use crate::buffer_source::loop_render::BufferSourceVisibleLoopOutcome;
    use crate::window_output::MiniPrecedingZvByte;
    let finalize_prefix = match source_stop {
        BufferSourceVisibleLoopOutcome::QueryTargetReached
        | BufferSourceVisibleLoopOutcome::EarlyBoundaryReached => true,
        BufferSourceVisibleLoopOutcome::Complete
        | BufferSourceVisibleLoopOutcome::MiniSourcePositionReached
        | BufferSourceVisibleLoopOutcome::SyncHorizonExhausted
        | BufferSourceVisibleLoopOutcome::QueryHorizonExhausted
        | BufferSourceVisibleLoopOutcome::GlyphMatrixCapacityExhausted
        | BufferSourceVisibleLoopOutcome::SyncStateInvalid => false,
    };
    if finalize_prefix {
        // Query completion and a selected edit frontier both stop before
        // unconsumed source. Publish the captured cursor and canonically
        // discard an empty begun row, without EOB anchors or after-strings.
        let typed_text =
            crate::unicode::EmacsTextSlice::new(text, buf_access.view().layout_text_storage());
        let finalized = tail_context
            .tail_finalize_request(typed_text, charpos, false, MiniPrecedingZvByte::Unknown)
            .finalize_and_apply(TextWindowTailFinalizeState::new(
                cursor_info,
                row_geometry,
                row_y_positions,
                row_source_start,
                source_render.output_render(),
            ));
        let point = tail_context.params.point_charpos().get();
        let point_row_prefix_height = source_render
            .output_rows()
            .iter()
            .find_map(|row| {
                let start = row
                    .start_buffer_pos
                    .map(crate::coords::lisp_char_pos_to_layout_i64)
                    .unwrap_or(i64::MAX);
                let end = row
                    .end_buffer_pos
                    .map(crate::coords::lisp_char_pos_to_layout_i64)
                    .unwrap_or(i64::MIN);
                (start <= point && point <= end).then_some(row.row)
            })
            .and_then(|row| {
                source_render.max_glyph_height_on_row_before_pos(
                    row,
                    crate::coords::layout_i64_char_pos_to_lisp_char_pos(point),
                )
            });
        let retry = tail_context
            .visibility_retry_request(
                source_render.output_rows(),
                charpos,
                false,
                point_row_prefix_height,
                buf_access,
            )
            .decide();
        return BufferSourcePostLoopRenderOutcome {
            retry,
            rendered_rows_len: source_render.output_rows_len(),
            cursor_publish_status: finalized.cursor_publish_status(),
            eob_cursor_row: BufferSourceEobCursorRow::Unchanged,
        };
    }
    // An empty last line ends before the skip has taken a step in it.
    if row_carryover.hscroll_skip.should_skip()
        && row_geometry.is_within_row_limit(loop_context.row_limit())
    {
        source_render.mark_hidden_line_end(
            row_carryover
                .hscroll_skip
                .hidden_line_end(tail_context.params.char_width),
        );
    }
    let boundary = if text.last() == Some(&b'\n')
        && row_source_start.covers(charpos)
        && !row_source_start.covers(charpos.saturating_sub(1))
        && source_render.output_rows().last().is_some_and(|row| {
            row.end_source.is_buffer()
                && row.end_buffer_pos == Some(neovm_core::buffer::LispCharPos1::new(charpos))
        }) {
        GnuMiniEobSourceBoundary::FreshLineAfterBufferNewline
    } else {
        GnuMiniEobSourceBoundary::BufferScreenLine
    };
    let tail_progress = loop_context
        .end_of_buffer_tail_request(byte_idx, charpos, overlay_context, active_face_state)
        .with_overlay_policy(match source_stop {
            BufferSourceVisibleLoopOutcome::MiniSourcePositionReached =>
                crate::buffer_source::row_lifecycle::BufferSourceEobOverlayPolicy::SourcePositionReached,
            BufferSourceVisibleLoopOutcome::Complete
            | BufferSourceVisibleLoopOutcome::QueryTargetReached
            | BufferSourceVisibleLoopOutcome::EarlyBoundaryReached
            | BufferSourceVisibleLoopOutcome::SyncHorizonExhausted
            | BufferSourceVisibleLoopOutcome::QueryHorizonExhausted
        | BufferSourceVisibleLoopOutcome::GlyphMatrixCapacityExhausted
            | BufferSourceVisibleLoopOutcome::SyncStateInvalid =>
                crate::buffer_source::row_lifecycle::BufferSourceEobOverlayPolicy::Render,
        })
        .render_and_apply(
            buffer,
            source_render.reborrow(),
            row_progress.reborrow(),
            row_geometry,
            row_flags,
            cursor_info,
            row_source_start,
            row_y_positions,
            face_ids,
            row_carryover,
            face_scan,
        );
    let point_is_visible_eob = tail_progress.point_is_visible_eob();
    // Observe one byte only after the whole source/string tail completes.
    // A prefix or bounded stop cannot authorize GNU's exhausted-string exit.
    // The borrowed view can read just before an empty narrowed BEGV==ZV;
    // no text clone or live Lisp query is needed.
    let preceding_zv_byte = match tail_progress.progress {
        crate::buffer_source::row_lifecycle::BufferSourceEobTailProgress::Complete => {
            if tail_context.params.is_minibuffer() && !tail_context.params.window_system {
                // Rust EmacsBytePos is zero-based; GNU ZV_BYTE is one-based.
                // GNU ZV_BYTE <= 1 is therefore Rust zv == 0, and GNU's
                // FETCH_BYTE(ZV_BYTE - 1) is the byte at Rust zv - 1.
                let zv = buf_access.view().layout_point_max_emacs_byte_pos();
                if zv == neovm_core::buffer::EmacsBytePos::ZERO {
                    MiniPrecedingZvByte::AtBufferStart
                } else {
                    buf_access
                        .byte_at_emacs_pos(
                            zv.saturating_sub_len(neovm_core::buffer::EmacsByteLen::new(1)),
                        )
                        .map_or(MiniPrecedingZvByte::Unknown, MiniPrecedingZvByte::from)
                }
            } else {
                MiniPrecedingZvByte::Unknown
            }
        }
        crate::buffer_source::row_lifecycle::BufferSourceEobTailProgress::SourceRowsExhausted
        | crate::buffer_source::row_lifecycle::BufferSourceEobTailProgress::OverlayRowsExhausted => {
            MiniPrecedingZvByte::Unknown
        }
    };

    let typed_text =
        crate::unicode::EmacsTextSlice::new(text, buf_access.view().layout_text_storage());
    let finalized = tail_context
        .tail_finalize_request(typed_text, charpos, point_is_visible_eob, preceding_zv_byte)
        .finalize_and_apply(TextWindowTailFinalizeState::new(
            cursor_info,
            row_geometry,
            row_y_positions,
            row_source_start,
            source_render.output_render(),
        ));

    let eob_cursor_row = if tail_context.params.is_minibuffer()
        && !tail_context.params.window_system
        && match tail_progress.progress {
            crate::buffer_source::row_lifecycle::BufferSourceEobTailProgress::OverlayRowsExhausted => true,
            crate::buffer_source::row_lifecycle::BufferSourceEobTailProgress::SourceRowsExhausted =>
                boundary == GnuMiniEobSourceBoundary::FreshLineAfterBufferNewline,
            crate::buffer_source::row_lifecycle::BufferSourceEobTailProgress::Complete => false,
        }
        && source_render
            .output_render()
            .with_output_target_parts(|_, _, eval| eval.gnu_redisplay_transaction_active())
    {
        // GNU row_for_charpos_p admits a continued string row or an explicit
        // cursor property, but an ordinary overlay newline cannot own point.
        // Inspect only rows the actual producer completed inside the text box.
        let point = crate::coords::layout_i64_char_pos_to_lisp_char_pos(tail_context.params.point_charpos().get());
        let admits_cursor = cursor_info.eob_row_candidates().any(|(offset, explicit)| {
            let index = tail_context.display_text_row_base.saturating_add(offset);
            let Some(row) = source_render.output_rows().iter().find(|row| row.row == index as i64) else {
                return false;
            };
            let top = row.y;
            let bottom = top.saturating_add(row.height);
            let fully_visible = top >= tail_context.retry_bounds.text_area_top()
                && bottom <= tail_context.retry_bounds.text_area_bottom();
            // GNU cursor_row_fully_visible_p accepts a mini cursor row at
            // least as tall as its window, provided that row is on screen.
            let visible_oversized = row.height >= tail_context.params.bounds.height.round() as i64
                && top < tail_context.retry_bounds.text_area_bottom()
                && bottom > tail_context.retry_bounds.text_area_top();
            if !fully_visible && !visible_oversized {
                return false;
            }
            let ordinary_overlay_newline = row.end_buffer_pos == Some(point)
                && row.end_source.is_overlay_after_string();
            explicit == crate::display_cursor::EobCursorCandidateKind::ExplicitStringProperty || !ordinary_overlay_newline
                || source_render.output_render().with_output_target_parts(|mut output, _, _| {
                    output.builder().current_window_row(index).is_some_and(|row| row.continued)
                })
        });
        if admits_cursor { BufferSourceEobCursorRow::Unchanged } else { BufferSourceEobCursorRow::Unavailable { boundary } }
    } else {
        BufferSourceEobCursorRow::Unchanged
    };

    // A consumed trailing newline can reach ZV without beginning its empty
    // insertion row inside this viewport. Keep source progress separate from
    // an actual enabled cursor-owning row, also when this nonselected window
    // has no physical cursor style. Other source/partial-row policies stay in
    // their existing paths above.
    let ordinary_eob_row_admission = if point_is_visible_eob
        && !tail_context.params.is_minibuffer()
        && !tail_context.params.window_system
        && !tail_context.params.force_start
        && tail_context.retry_bounds.text_area_bottom() > tail_context.retry_bounds.text_area_top()
        && !cursor_info.eob_row_candidates().any(|(_, kind)| {
            kind == crate::display_cursor::EobCursorCandidateKind::ExplicitStringProperty
        })
        && source_render
            .output_rows()
            .iter()
            .all(|row| row.end_source.is_buffer())
    {
        let point = crate::coords::layout_i64_char_pos_to_lisp_char_pos(
            tail_context.params.point_charpos().get(),
        );
        let candidate_row = cursor_info
            .eob_row_candidates()
            .find_map(|(offset, _)| tail_context.display_text_row_base.checked_add(offset));
        source_render
            .output_render()
            .with_output_target_parts(|mut output, emitter, _| {
                let insertion = emitter.point_for_lisp_buffer_pos(point);
                candidate_row
                    .and_then(|index| {
                        output.builder().current_window_row(index).map(|row| {
                            ordinary_eob_row_admission(
                                neovm_core::window::MatrixRow0::new(index),
                                row,
                                insertion,
                                tail_context.retry_bounds,
                            )
                        })
                    })
                    .unwrap_or(OrdinaryEobRowAdmission::Unavailable)
            })
    } else {
        OrdinaryEobRowAdmission::ExistingPolicy
    };

    // GNU redisplay keeps iterating until point visibility converges or no
    // further progress can be made. Advance by actual rendered row spans
    // from this pass, since wrapped and variable-height lines are exactly
    // where newline-based retry selection goes wrong.
    let point = tail_context.params.point_charpos().get();
    let point_row_prefix_height = source_render
        .output_rows()
        .iter()
        .find_map(|row| {
            let start = row
                .start_buffer_pos
                .map(crate::coords::lisp_char_pos_to_layout_i64)
                .unwrap_or(i64::MAX);
            let end = row
                .end_buffer_pos
                .map(crate::coords::lisp_char_pos_to_layout_i64)
                .unwrap_or(i64::MIN);
            (start <= point && point <= end).then_some(row.row)
        })
        .and_then(|row| {
            source_render.max_glyph_height_on_row_before_pos(
                row,
                crate::coords::layout_i64_char_pos_to_lisp_char_pos(point),
            )
        });
    let retry = tail_context
        .visibility_retry_request(
            source_render.output_rows(),
            charpos,
            point_is_visible_eob,
            point_row_prefix_height,
            buf_access,
        )
        .with_ordinary_eob_row_admission(ordinary_eob_row_admission)
        .decide();
    BufferSourcePostLoopRenderOutcome {
        retry,
        rendered_rows_len: source_render.output_rows_len(),
        cursor_publish_status: finalized.cursor_publish_status(),
        eob_cursor_row,
    }
}
