//! Buffer source special-row lifecycle rendering.
//!
//! This module owns the buffer source row lifecycle actions that sit between
//! source walking and generic row/source append rendering: hscroll skip,
//! selective display, invisible text, line breaks, and end-of-buffer tails.

use crate::buffer_source::loop_state::{
    BufferSourceLoopMutableState, BufferSourceRowCarryoverState,
};
use crate::buffer_source::walk::BufferSourceWalk;
use crate::coords::layout_i64_char_pos_to_lisp_char_pos;
use crate::display_cursor::{
    CapturedCursorInfo, CapturedCursorPlacement, CapturedCursorSlotWidth, CursorCaptureState,
    capture_cursor_approximation,
};
use crate::display_row::append_context::DisplayRowAppendSurface;
use crate::display_row::builder::{DisplayRowAppendStatus, DisplayRowPosition};
use crate::display_row::face_state::DisplayRowActiveFaceState;
use crate::display_row::geometry::{
    DisplayRowExtendState, DisplayRowFlags, DisplayRowGeometryDefaults, DisplayRowGeometryState,
    DisplayRowLimit, DisplayRowYPositions,
};
use crate::display_row::line_end::{
    LineEndContext, LineEndExtend, LineEndFillGeometry, LineEndIndicator,
};
use crate::display_row::metrics::DisplayRowFallbackMetrics;
use crate::display_row::overlay_string::{
    BufferOverlayStringTextRowRenderContext, OverlayStringRenderPositions,
};
use crate::display_row::replacement::DisplayReplacementStringLineBreak;
use crate::display_row::source_append::{
    BufferSyntheticTextRenderContext, SyntheticTextAppendRequest, SyntheticTextMarker,
};
use crate::display_row::source_render::TextRowSourceRenderState;
use crate::display_row::transition::{
    DisplayRowLineBreakTransitionPlan, DisplayRowTextWindowEmitContext,
    DisplayRowTransitionContinuation,
};
use crate::display_row::walk_state::{
    BoxFaceRowState, DisplayRowSourceStart, FaceScanCheckpoint, HorizontalScrollDisplayItem,
    HorizontalScrollSkipState, HorizontalScrollTruncationTarget, HorizontalScrollVisibleRemainder,
    HscrollConsumedTextDisposition, InvisibleTextScanCheckpoint, LineNumberRenderState,
    TrailingWhitespaceRenderState, sync_position_after_row_transition,
};
use crate::display_source::{
    DisplaySourceStepChar, DisplaySourceTextPosition, DisplaySpaceWidthPolicy,
};
use crate::display_source_progress::{
    DisplaySourceProgressState, DisplaySourceRowProgressState, DisplaySourceVisualRowProgress,
};
use crate::frame_face_arena::FrameFaceAttempt;
use crate::neovm_bridge::{
    LayoutBufferView, LayoutCharPropertyLookup, LayoutVar, RustTextPropAccess,
};
use crate::types::LayoutCharPos0;
use crate::unicode::is_wide_char;
use crate::window_output::{
    DisplayRowTerminator, DisplayRowTerminatorCell, DisplayTextRowTransition, WindowOutputEmitter,
};
use neomacs_display_protocol::types::Color;
use neovm_core::buffer::{CharPos0, EmacsByteLen, EmacsBytePos, LispCharPos1};
use neovm_core::emacs_core::value::{Value, list_to_vec};

mod source_line_restart;
use source_line_restart::CanonicalSourceLineRestart;
pub(crate) use source_line_restart::SourceLineRestart;

/// Typed numeric tail admission for one exclusive source walk. It carries
/// no Lisp references or shared mutable state between mutator threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BufferSourceEobOverlayPolicy {
    Render,
    SourcePositionReached,
}

#[derive(Clone, Copy)]
pub(crate) struct BufferSourceEndOfBufferTailRenderContext<'a> {
    byte_idx: usize,
    charpos: i64,
    accessible_end: i64,
    walk_end: i64,
    point_charpos: i64,
    overlay_context: BufferOverlayStringTextRowRenderContext<'a>,
    active_face_state: &'a DisplayRowActiveFaceState,
    overlay_policy: BufferSourceEobOverlayPolicy,
}

/// Actual producer stop, owned by this exclusive numeric row attempt.
/// No Lisp state or mutable cache is retained across mutators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BufferSourceEobTailProgress {
    Complete,
    SourceRowsExhausted,
    OverlayRowsExhausted,
}

#[derive(Clone, Copy)]
pub(crate) struct BufferSourceEndOfBufferTailRenderOutcome {
    point_is_visible_eob: bool,
    pub(crate) progress: BufferSourceEobTailProgress,
}

impl BufferSourceEndOfBufferTailRenderOutcome {
    pub(crate) fn point_is_visible_eob(self) -> bool {
        self.point_is_visible_eob
    }
}

fn sync_row_extend_to_active_face(
    row_extend: &mut DisplayRowExtendState,
    row_geometry: &DisplayRowGeometryState,
    active_face_state: &DisplayRowActiveFaceState,
) {
    if let Some(fill) = active_face_state.row_extend_fill() {
        row_extend.activate(row_geometry.current_row_marker(), fill);
    } else {
        row_extend.clear();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BufferSourceHscrollSkipAction {
    LineBreak {
        source_char: DisplaySourceStepChar,
    },
    DisplayVectorLineBreak {
        source_char: DisplaySourceStepChar,
        mid_display_vector: bool,
        crossed_buffer_newline: bool,
    },
    Text {
        source_char: DisplaySourceStepChar,
        disposition: HscrollConsumedTextDisposition,
    },
}

impl BufferSourceHscrollSkipAction {
    pub(crate) fn is_line_break(self) -> bool {
        matches!(
            self,
            Self::LineBreak { .. } | Self::DisplayVectorLineBreak { .. }
        )
    }

    pub(crate) fn line_break_transition(self) -> DisplayRowLineBreakTransitionPlan {
        match self {
            Self::DisplayVectorLineBreak {
                crossed_buffer_newline: false,
                ..
            } => DisplayRowLineBreakTransitionPlan::display_string_line_break(),
            _ => DisplayRowLineBreakTransitionPlan::hscroll_line_break(),
        }
    }

    pub(crate) fn ch_start_byte_idx(self) -> usize {
        match self {
            Self::LineBreak { source_char }
            | Self::DisplayVectorLineBreak { source_char, .. }
            | Self::Text { source_char, .. } => source_char.start_byte_idx(),
        }
    }

    pub(crate) fn end_charpos(self) -> i64 {
        match self {
            Self::DisplayVectorLineBreak {
                source_char,
                mid_display_vector: true,
                ..
            } => source_char.start_charpos(),
            Self::LineBreak { source_char }
            | Self::DisplayVectorLineBreak { source_char, .. }
            | Self::Text { source_char, .. } => source_char.start_charpos() + 1,
        }
    }

    /// The charpos of the first char AT or after the hscroll boundary: the
    /// chars this action's skip consumed (and any before this one) are the
    /// hscrolled-off prefix. Point below this charpos lies hidden.
    pub(crate) fn hidden_prefix_end_charpos(self) -> i64 {
        match self {
            Self::LineBreak { source_char }
            | Self::DisplayVectorLineBreak { source_char, .. }
            | Self::Text { source_char, .. } => source_char.start_charpos(),
        }
    }

    fn left_truncation_effect(
        self,
    ) -> Option<(
        HorizontalScrollTruncationTarget,
        HorizontalScrollVisibleRemainder,
    )> {
        match self {
            Self::Text {
                disposition:
                    HscrollConsumedTextDisposition::InstallLeftTruncation {
                        target,
                        visible_remainder,
                    },
                ..
            } => Some((target, visible_remainder)),
            Self::LineBreak { .. }
            | Self::DisplayVectorLineBreak { .. }
            | Self::Text {
                disposition: HscrollConsumedTextDisposition::Hidden,
                ..
            } => None,
        }
    }

    pub(crate) fn apply_line_break_before_row_transition(
        self,
        row_extend: &mut DisplayRowExtendState,
        output_emitter: &mut WindowOutputEmitter,
        x: &mut f32,
        content_x: f32,
    ) {
        if self.is_line_break() {
            *x = content_x;
            let note_pos = match self {
                Self::DisplayVectorLineBreak {
                    source_char,
                    mid_display_vector: true,
                    ..
                } => source_char.start_charpos() + 1,
                _ => self.end_charpos(),
            };
            output_emitter.note_display_buffer_pos(LispCharPos1::new(note_pos));
            row_extend.clear();
        }
    }

    /// The charpos the continuation row starts at, taken before the tracker
    /// is advanced onto it so the two can never disagree.
    pub(crate) fn line_break_next_row_start(
        self,
        row_source_start: &mut DisplayRowSourceStart,
    ) -> Option<LayoutCharPos0> {
        if !self.is_line_break() {
            return None;
        }
        row_source_start.advance_to(self.end_charpos());
        Some(LayoutCharPos0::new(self.end_charpos()))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn capture_line_break_cursor_if_point(
        self,
        target: &mut CursorCaptureState,
        active_face_state: &DisplayRowActiveFaceState,
        row_geometry: &DisplayRowGeometryState,
        point_charpos: i64,
        x: f32,
        col: usize,
        char_h: f32,
    ) {
        if !target.is_missing() || point_charpos != self.end_charpos() {
            return;
        }
        capture_cursor_approximation(
            target,
            CapturedCursorInfo::line_break_from_active_face_state(
                active_face_state,
                CapturedCursorPlacement::from_row_text_position(
                    row_geometry.text_position(x, self.ch_start_byte_idx(), col),
                    CapturedCursorSlotWidth::FaceChar,
                    false,
                ),
                char_h,
            ),
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_after_line_break_row_transition(
        self,
        row_transition: DisplayTextRowTransition,
        target: &mut CursorCaptureState,
        active_face_state: &DisplayRowActiveFaceState,
        row_geometry: &DisplayRowGeometryState,
        point_charpos: i64,
        x: f32,
        col: usize,
        char_h: f32,
    ) -> DisplayRowTransitionContinuation {
        if row_transition.is_exhausted() {
            return DisplayRowTransitionContinuation::Exhausted;
        }
        self.capture_line_break_cursor_if_point(
            target,
            active_face_state,
            row_geometry,
            point_charpos,
            x,
            col,
            char_h,
        );
        DisplayRowTransitionContinuation::Continue
    }

    pub(crate) fn capture_text_cursor_if_point(
        self,
        target: &mut CursorCaptureState,
        active_face_state: &DisplayRowActiveFaceState,
        row_geometry: &DisplayRowGeometryState,
        point_charpos: i64,
        x: f32,
        col: usize,
    ) {
        let Self::Text {
            source_char,
            disposition,
        } = self
        else {
            return;
        };
        if !target.is_missing() || point_charpos != disposition.cursor_anchor_charpos(source_char) {
            return;
        }
        capture_cursor_approximation(
            target,
            CapturedCursorInfo::from_active_face_state(
                active_face_state,
                CapturedCursorPlacement::from_row_text_position(
                    row_geometry.text_position(x, source_char.start_byte_idx(), col),
                    CapturedCursorSlotWidth::FaceChar,
                    false,
                ),
            ),
        );
    }

    pub(crate) fn append_left_truncation_marker_to_text_row_and_apply<
        'ctx,
        FS: crate::neovm_bridge::FaceServices,
    >(
        self,
        render_context: BufferSyntheticTextRenderContext<'ctx>,
        row_geometry: &'ctx mut DisplayRowGeometryState,
        source_render: &mut TextRowSourceRenderState<'_, FS>,
        mut row_progress: DisplaySourceRowProgressState<'_>,
        content_x: f32,
    ) -> Option<DisplayRowPosition> {
        let (target, visible_remainder) = self.left_truncation_effect()?;
        let body_position = row_progress.row_position();

        // GNU produces the marker with `CHARPOS (truncate_it.position) = -1`
        // and `object = Qnil` (src/xdisp.c:23858-23860), then overwrites an
        // already-laid-out glyph.  In the ordinary case that glyph represents
        // the first visible source character.  With line numbers it is the
        // first structural prefix glyph, while the source walk is already at
        // the first visible character (`maybe_produce_line_number`,
        // xdisp.c:10182-10188, 10628-10634).
        let metrics = render_context.metrics();
        let active_face_id = render_context.active_face().face_id();
        let marker_x = match target {
            HorizontalScrollTruncationTarget::FirstVisibleSourceGlyph => row_progress.x(),
            HorizontalScrollTruncationTarget::LineNumberPrefix => render_context.text_area_left(),
        };
        let marker_pos = if target == HorizontalScrollTruncationTarget::LineNumberPrefix
            && visible_remainder == HorizontalScrollVisibleRemainder::None
        {
            // When `LineNumberPrefix` lands on an exact hscroll column
            // boundary, `self` is the last fully hidden character, so the
            // first visible position is the character immediately after it.
            LispCharPos1::new(self.end_charpos() + 1)
        } else {
            LispCharPos1::new(self.end_charpos())
        };
        source_render
            .output_emitter()
            .push_text_overlaid_marker_point(
                marker_pos,
                marker_x,
                row_geometry.y(),
                metrics.char_width(),
                row_geometry.height(),
                row_geometry.row(),
                match target {
                    HorizontalScrollTruncationTarget::FirstVisibleSourceGlyph => row_progress.col(),
                    HorizontalScrollTruncationTarget::LineNumberPrefix => 0,
                },
            );
        append_hscroll_truncation_marker_to_text_row(
            render_context,
            row_geometry,
            source_render,
            &mut row_progress,
            content_x,
        );
        if target == HorizontalScrollTruncationTarget::LineNumberPrefix {
            source_render.install_leading_hscroll_marker_from_tail();
            // The appended marker was only a vehicle for normal face/glyph
            // construction.  Moving it over the prefix must not consume a
            // body column; the next source character starts at `content_x`.
            row_progress.apply_position(body_position);
            source_render.move_text_output_to(row_geometry, body_position);
        }
        let cursor_anchor = row_progress.row_position();
        if visible_remainder != HorizontalScrollVisibleRemainder::None {
            let end = source_render.append_hscroll_visible_remainder(
                visible_remainder,
                active_face_id,
                match self {
                    Self::Text { source_char, .. } => source_char.start_charpos().max(0) as usize,
                    Self::LineBreak { .. } | Self::DisplayVectorLineBreak { .. } => {
                        unreachable!("line breaks have no visible remainder")
                    }
                },
                metrics.char_width(),
                cursor_anchor,
            );
            row_progress.apply_position(end);
            source_render.move_text_output_to(row_geometry, end);
        }
        Some(cursor_anchor)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferSourceEndOfBufferCursorAction {
    byte_idx: usize,
    charpos: i64,
    accessible_end: i64,
    point_charpos: i64,
}

impl BufferSourceEndOfBufferCursorAction {
    pub(crate) fn new(
        byte_idx: usize,
        charpos: i64,
        accessible_end: i64,
        point_charpos: i64,
    ) -> Self {
        Self {
            byte_idx,
            charpos,
            accessible_end,
            point_charpos,
        }
    }

    fn is_at_accessible_end(self) -> bool {
        self.charpos == self.accessible_end
    }

    fn point_is_visible_eob(self) -> bool {
        self.point_charpos == self.accessible_end && self.is_at_accessible_end()
    }

    pub(crate) fn capture_cursor_if_point(
        self,
        target: &mut CursorCaptureState,
        active_face_state: &DisplayRowActiveFaceState,
        row_geometry: &DisplayRowGeometryState,
        x: f32,
        col: usize,
    ) {
        if !target.is_missing()
            || (self.charpos != self.point_charpos && !self.point_is_visible_eob())
        {
            return;
        }
        if self.point_is_visible_eob() {
            tracing::debug!(
                "layout_window_rust: capturing EOB cursor at x={:.1} y={:.1} point={} point-max={}",
                x,
                row_geometry.glyph_y(0.0),
                self.point_charpos,
                self.accessible_end
            );
        }
        capture_cursor_approximation(
            target,
            CapturedCursorInfo::from_active_face_state(
                active_face_state,
                CapturedCursorPlacement::from_row_text_position(
                    row_geometry.text_position(x, self.byte_idx, col),
                    CapturedCursorSlotWidth::FaceChar,
                    false,
                ),
            ),
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferSourceEndOfBufferTailAction {
    cursor: BufferSourceEndOfBufferCursorAction,
}

impl BufferSourceEndOfBufferTailAction {
    pub(crate) fn new(
        byte_idx: usize,
        charpos: i64,
        accessible_end: i64,
        point_charpos: i64,
    ) -> Self {
        Self {
            cursor: BufferSourceEndOfBufferCursorAction::new(
                byte_idx,
                charpos,
                accessible_end,
                point_charpos,
            ),
        }
    }

    pub(crate) fn point_is_visible_eob(self) -> bool {
        self.cursor.point_is_visible_eob()
    }

    fn is_at_accessible_end(self) -> bool {
        self.cursor.is_at_accessible_end()
    }

    pub(crate) fn capture_cursor_if_point(
        self,
        target: &mut CursorCaptureState,
        active_face_state: &DisplayRowActiveFaceState,
        row_geometry: &DisplayRowGeometryState,
        x: f32,
        col: usize,
    ) {
        self.cursor
            .capture_cursor_if_point(target, active_face_state, row_geometry, x, col);
    }
}

impl<'a> BufferSourceEndOfBufferTailRenderContext<'a> {
    pub(crate) fn new(
        byte_idx: usize,
        charpos: i64,
        accessible_end: i64,
        point_charpos: i64,
        overlay_context: BufferOverlayStringTextRowRenderContext<'a>,
        active_face_state: &'a DisplayRowActiveFaceState,
    ) -> Self {
        Self {
            byte_idx,
            charpos,
            accessible_end,
            walk_end: accessible_end,
            point_charpos,
            overlay_context,
            active_face_state,
            overlay_policy: BufferSourceEobOverlayPolicy::Render,
        }
    }

    pub(crate) fn with_walk_end(mut self, walk_end: i64) -> Self {
        self.walk_end = walk_end;
        self
    }

    pub(crate) fn with_overlay_policy(mut self, policy: BufferSourceEobOverlayPolicy) -> Self {
        self.overlay_policy = policy;
        self
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_and_apply<B: LayoutBufferView, FS: crate::neovm_bridge::FaceServices>(
        self,
        buffer: &B,
        source_render: TextRowSourceRenderState<'_, FS>,
        row_progress: DisplaySourceVisualRowProgress<'_>,
        row_geometry: &mut DisplayRowGeometryState,
        row_flags: &mut DisplayRowFlags,
        cursor_info: &mut CursorCaptureState,
        row_source_start: &mut DisplayRowSourceStart,
        row_y_positions: &mut DisplayRowYPositions,
        face_ids: &mut FrameFaceAttempt,
        row_carryover: BufferSourceRowCarryoverState<'_>,
        face_scan: &mut FaceScanCheckpoint,
    ) -> BufferSourceEndOfBufferTailRenderOutcome {
        let mut row_progress = row_progress;
        let mut source_render = source_render;

        let tail = BufferSourceEndOfBufferTailAction::new(
            self.byte_idx,
            self.charpos,
            self.accessible_end,
            self.point_charpos,
        );
        let point_is_visible_eob = tail.point_is_visible_eob();
        tail.capture_cursor_if_point(
            cursor_info,
            self.active_face_state,
            row_geometry,
            row_progress.x().get(),
            row_progress.col().get(),
        );

        let is_at_walk_end = self.charpos == self.walk_end;

        // Source coverage at ZV does not certify an unmeasured overlay tail.
        // If the bounded walk cannot begin that tail, preserve the distinction
        // so motion can request a larger observation instead of settling here.
        if tail.is_at_accessible_end()
            && (self.overlay_policy != BufferSourceEobOverlayPolicy::Render
                || !self.overlay_context.should_render(row_geometry))
            && let Some(window) = self.overlay_context.string_window_id()
            && !RustTextPropAccess::new_for_window(buffer, window)
                .overlay_strings_at(self.charpos)
                .is_empty()
        {
            source_render
                .output_emitter()
                .mark_eob_overlay_motion_incomplete(layout_i64_char_pos_to_lisp_char_pos(
                    self.charpos,
                ));
        }

        let mut progress = if point_is_visible_eob
            && !self.overlay_context.should_render(row_geometry)
            && !row_geometry.is_within_row_limit(self.overlay_context.row_limit_for_eob_proof())
        {
            BufferSourceEobTailProgress::SourceRowsExhausted
        } else {
            BufferSourceEobTailProgress::Complete
        };

        // The END-OF-BUFFER anchor keeps its own call: the producer stops at
        // point-max (or a `TextExtent` walk stop `TO`), so an overlay string
        // anchored there (completion UIs, or GNU `window-text-pixel-size`
        // stopping at `TO`) has no following element to ride on. When a
        // composition or display replacement overshot `walk_end` (`charpos >
        // walk_end`), do not render overlay strings anchored past `TO`.
        let row_before_eob_overlay = row_geometry.row();
        let mut eob_overlay_continuation = DisplayRowTransitionContinuation::Continue;
        if is_at_walk_end
            && self.overlay_policy == BufferSourceEobOverlayPolicy::Render
            && self.overlay_context.should_render(row_geometry)
        {
            eob_overlay_continuation = self.overlay_context.render_eob_anchor_strings_at_text_row(
                buffer,
                OverlayStringRenderPositions::from_layout_i64(self.charpos, self.point_charpos),
                self.active_face_state.resolved_face().box_type != 0,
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
                self.active_face_state,
            );
            if point_is_visible_eob
                && eob_overlay_continuation == DisplayRowTransitionContinuation::Exhausted
            {
                progress = BufferSourceEobTailProgress::OverlayRowsExhausted;
            }
        }

        // Publish the EOB insertion boundary AFTER any EOB overlay strings so
        // `posn-at-point` at `(point-max)` and clicks past the overlay string
        // land at GNU's `IT_EOB` pen with `posn-string = nil` rather than on
        // the overlay string's first glyph. When an EOB overlay string opened a
        // virtual continuation row (`row > row_before_eob_overlay`), publish a
        // sourceless insertion boundary so `current_row_has_output()` and
        // virtual row `start_buffer_pos`/`end_buffer_pos` stay unchanged
        // (preserving `resize_mini_window`, `TextExtent`, and
        // `motion_overlay_eob_test`) while still resolving `(posn-at-point
        // (point-max))` and `pos-visible-in-window-p` even after trailing `\n`.
        if is_at_walk_end && eob_overlay_continuation == DisplayRowTransitionContinuation::Continue
        {
            let face_metrics = self.active_face_state.metrics();
            if row_geometry.row() > row_before_eob_overlay {
                source_render
                    .output_emitter()
                    .push_sourceless_text_insertion_boundary(
                        layout_i64_char_pos_to_lisp_char_pos(self.charpos),
                        row_progress.x().get(),
                        row_geometry.glyph_y(0.0),
                        face_metrics.char_width(),
                        row_geometry.height().max(face_metrics.row_height()),
                        row_geometry.row(),
                        row_progress.col().get(),
                    );
            } else {
                source_render.output_emitter().push_text_insertion_boundary(
                    layout_i64_char_pos_to_lisp_char_pos(self.charpos),
                    row_progress.x().get(),
                    row_geometry.glyph_y(0.0),
                    face_metrics.char_width(),
                    row_geometry.height().max(face_metrics.row_height()),
                    row_geometry.row(),
                    row_progress.col().get(),
                );
            }
        }

        BufferSourceEndOfBufferTailRenderOutcome {
            point_is_visible_eob,
            progress,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct BufferSourceHscrollSkipRenderContext<'a> {
    text: &'a [u8],
    tab_width: i32,
    content_x: f32,
    append_surface: &'a DisplayRowAppendSurface,
    active_face_state: &'a DisplayRowActiveFaceState,
    metrics: DisplayRowFallbackMetrics,
    point_charpos: i64,
    /// See `BufferSourceLoopRequestContext::query_target`.
    query_target: Option<i64>,
    has_prefix: bool,
    row_geometry_defaults: DisplayRowGeometryDefaults,
    display_text_row_base: usize,
    max_rows: usize,
    row_limit: DisplayRowLimit,
}

/// Characters the hscroll walk consumed one at a time. The long-line jump
/// must make this independent of how far the window is hscrolled.
#[cfg(test)]
static HSCROLL_SKIP_CHAR_STEPS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn reset_hscroll_skip_char_steps() {
    HSCROLL_SKIP_CHAR_STEPS.store(0, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn hscroll_skip_char_steps() -> usize {
    HSCROLL_SKIP_CHAR_STEPS.load(std::sync::atomic::Ordering::Relaxed)
}

fn hscroll_text_display_columns(
    text: &str,
    tab_width: i32,
    consumed_columns: i32,
) -> (i32, Option<char>) {
    let mut cols = 0i32;
    let mut first = None;
    let tw = tab_width.max(1);
    for ch in text.chars() {
        if first.is_none() {
            first = Some(ch);
        }
        if ch == '\t' {
            let cur = consumed_columns.saturating_add(cols);
            cols = cols.saturating_add(((cur / tw + 1) * tw) - cur);
        } else if is_wide_char(ch) {
            cols = cols.saturating_add(2);
        } else {
            cols = cols.saturating_add(1);
        }
    }
    (cols, first)
}

pub(crate) fn consume_hscroll_skip_from_position<B: LayoutBufferView + ?Sized>(
    text: &[u8],
    position: &mut DisplaySourceTextPosition,
    hscroll_skip: &mut HorizontalScrollSkipState,
    tab_width: i32,
    buffer: &B,
    text_start_byte: usize,
    window_id: Option<u64>,
    point_char: Option<CharPos0>,
) -> Option<BufferSourceHscrollSkipAction> {
    #[cfg(test)]
    HSCROLL_SKIP_CHAR_STEPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if position.byte_idx() >= text.len() {
        return None;
    }
    let typed_text = crate::unicode::EmacsTextSlice::new(text, buffer.layout_text_storage());

    if position.dpvec_index() == 0 && crate::neovm_bridge::buffer_may_collapse_newlines(buffer) {
        let saved_position = *position;
        let cur_charpos_i64 = position.charpos();
        let cur_charpos = CharPos0::new(cur_charpos_i64.max(0) as usize);
        let cur_byte = EmacsBytePos::new(text_start_byte.saturating_add(position.byte_idx()));
        let slice_end_byte = EmacsBytePos::new(text_start_byte.saturating_add(text.len()));
        let point_max_byte = buffer.layout_point_max_emacs_byte_pos();

        // 1. Invisible span (GNU `handle_invisible_prop`): consume hidden text
        //    without breaking on hidden newlines.
        let prop_access =
            crate::neovm_bridge::RustTextPropAccess::new_for_optional_window(buffer, window_id);
        let (invis, next_vis_charpos) = prop_access.check_invisible(cur_charpos_i64);
        if invis.hidden() && next_vis_charpos > cur_charpos_i64 {
            let target_char = CharPos0::new(next_vis_charpos as usize);
            let target_byte = buffer.layout_char_pos_to_emacs_byte_pos(target_char);
            if target_byte > slice_end_byte && slice_end_byte < point_max_byte {
                *position = saved_position;
                return None;
            }
            let first_char = position.consume_step_char(typed_text)?;
            let target_rel = target_byte
                .get()
                .saturating_sub(text_start_byte)
                .min(text.len());
            while position.byte_idx() < target_rel {
                if position.consume_step_char(typed_text).is_none() {
                    break;
                }
            }
            let disposition = if matches!(
                invis,
                crate::neovm_bridge::InvisibleStatus::Hidden { ellipsis: true, .. }
            ) {
                let ellipsis = crate::neovm_bridge::buffer_invisible_ellipsis_text(buffer)
                    .unwrap_or_else(|| "...".to_string());
                let (cols, first) = hscroll_text_display_columns(
                    &ellipsis,
                    tab_width,
                    hscroll_skip.consumed_columns(),
                );
                if cols > 0 {
                    hscroll_skip.consume_display_item(HorizontalScrollDisplayItem::glyph(
                        first.unwrap_or('.'),
                        cols,
                    ))
                } else {
                    HscrollConsumedTextDisposition::Hidden
                }
            } else {
                HscrollConsumedTextDisposition::Hidden
            };
            return Some(BufferSourceHscrollSkipAction::Text {
                source_char: first_char,
                disposition,
            });
        }

        // 2. Replacing `display` property/overlay (string, stretch, media, etc.).
        if let Some(repl) =
            crate::neovm_bridge::display_replacement_span_at(buffer, cur_byte, window_id)
        {
            if !repl.is_stretch {
                if repl.end_byte > slice_end_byte && slice_end_byte < point_max_byte {
                    *position = saved_position;
                    return None;
                }
                let first_char = position.consume_step_char(typed_text)?;
                let target_rel = repl
                    .end_byte
                    .get()
                    .saturating_sub(text_start_byte)
                    .min(text.len());
                while position.byte_idx() < target_rel {
                    if position.consume_step_char(typed_text).is_none() {
                        break;
                    }
                }
                if repl.breaks_row {
                    return Some(BufferSourceHscrollSkipAction::LineBreak {
                        source_char: first_char,
                    });
                }
                let disposition = if let Some(ref repl_text) = repl.string_text {
                    let (cols, first) = hscroll_text_display_columns(
                        repl_text,
                        tab_width,
                        hscroll_skip.consumed_columns(),
                    );
                    if cols > 0 {
                        hscroll_skip.consume_display_item(HorizontalScrollDisplayItem::glyph(
                            first.unwrap_or(' '),
                            cols,
                        ))
                    } else {
                        HscrollConsumedTextDisposition::Hidden
                    }
                } else {
                    HscrollConsumedTextDisposition::Hidden
                };
                return Some(BufferSourceHscrollSkipAction::Text {
                    source_char: first_char,
                    disposition,
                });
            }
        }

        // 3. Valid static `composition` property spanning 1+ chars (may include `\n`).
        if let Some(comp) =
            crate::neovm_bridge::valid_static_composition_at(buffer, cur_charpos, point_char, true)
        {
            let count = comp.display.char_len().max(1);
            let first_char = position.consume_step_char(typed_text)?;
            for _ in 1..count {
                if position.consume_step_char(typed_text).is_none() {
                    if slice_end_byte < point_max_byte {
                        *position = saved_position;
                        return None;
                    }
                    break;
                }
            }
            let (cols, first) = hscroll_text_display_columns(
                comp.display.text(),
                tab_width,
                hscroll_skip.consumed_columns(),
            );
            let disposition = if cols > 0 {
                hscroll_skip.consume_display_item(HorizontalScrollDisplayItem::glyph(
                    first.unwrap_or(first_char.ch()),
                    cols,
                ))
            } else {
                HscrollConsumedTextDisposition::Hidden
            };
            return Some(BufferSourceHscrollSkipAction::Text {
                source_char: first_char,
                disposition,
            });
        }

        // 4. Automatic composition span starting at or covering `cur_charpos`.
        let auto_spans = buffer.layout_automatic_composition_spans();
        if !auto_spans.is_empty() {
            let idx = auto_spans.partition_point(|span| span.end() <= cur_charpos);
            if let Some(span) = auto_spans.get(idx)
                && span.start() <= cur_charpos
                && cur_charpos < span.end()
            {
                let remain = span.end().get().saturating_sub(cur_charpos.get()).max(1);
                let first_char = position.consume_step_char(typed_text)?;
                for _ in 1..remain {
                    if position.consume_step_char(typed_text).is_none() {
                        if slice_end_byte < point_max_byte {
                            *position = saved_position;
                            return None;
                        }
                        break;
                    }
                }
                let cols = if is_wide_char(first_char.ch()) { 2 } else { 1 };
                let disposition = hscroll_skip.consume_display_item(
                    HorizontalScrollDisplayItem::glyph(first_char.ch(), cols),
                );
                return Some(BufferSourceHscrollSkipAction::Text {
                    source_char: first_char,
                    disposition,
                });
            }
        }
    }

    // When a display table maps the character at `position` to a glyph vector,
    // iterate element-by-element starting at `position.dpvec_index()` (GNU
    // `next_element_from_display_vector`), so an embedded `?\n` breaks the row
    // leaving suffix glyphs at the same buffer charpos, and hitting the hscroll
    // boundary mid-vector leaves the remaining suffix visible on this row.
    if crate::neovm_bridge::buffer_has_active_display_table(buffer) {
        let peek = position.peek_step_char(typed_text)?;
        let spec_columns = if position.dpvec_index() == 0 {
            hscroll_display_spec_columns(
                buffer,
                text_start_byte + peek.start_byte_idx(),
                hscroll_skip.consumed_columns(),
                window_id,
            )
        } else {
            None
        };
        if spec_columns.is_none() {
            if let Some(glyphs) =
                crate::neovm_bridge::buffer_display_table_glyphs(buffer, peek.character())
            {
                let start_idx = position.dpvec_index();
                let total_chars = glyphs.text.chars().count();
                let tw = tab_width.max(1);
                for (rel, g) in glyphs.text.chars().skip(start_idx).enumerate() {
                    let next_idx = start_idx + rel + 1;
                    if g == '\n' {
                        if next_idx < total_chars {
                            position.set_dpvec_index(next_idx);
                            return Some(BufferSourceHscrollSkipAction::DisplayVectorLineBreak {
                                source_char: peek,
                                mid_display_vector: true,
                                crossed_buffer_newline: false,
                            });
                        }
                        let source_char = position.consume_step_char(typed_text)?;
                        return Some(BufferSourceHscrollSkipAction::DisplayVectorLineBreak {
                            source_char,
                            mid_display_vector: false,
                            crossed_buffer_newline: peek.ch() == '\n',
                        });
                    }
                    let cols = if g == '\t' {
                        let cur = hscroll_skip.consumed_columns();
                        ((cur / tw + 1) * tw) - cur
                    } else if is_wide_char(g) {
                        2
                    } else {
                        1
                    };
                    let disposition = hscroll_skip
                        .consume_display_item(HorizontalScrollDisplayItem::glyph(g, cols));
                    if !matches!(disposition, HscrollConsumedTextDisposition::Hidden) {
                        if next_idx < total_chars {
                            position.set_dpvec_index(next_idx);
                            return Some(BufferSourceHscrollSkipAction::Text {
                                source_char: peek,
                                disposition,
                            });
                        }
                        let source_char = position.consume_step_char(typed_text)?;
                        return Some(BufferSourceHscrollSkipAction::Text {
                            source_char,
                            disposition,
                        });
                    }
                }
                let source_char = position.consume_step_char(typed_text)?;
                return Some(BufferSourceHscrollSkipAction::Text {
                    source_char,
                    disposition: HscrollConsumedTextDisposition::Hidden,
                });
            }
        }
    }

    let source_char = position.consume_step_char(typed_text)?;
    // A `(space :align-to N)` / `(space :width N)` spec on the skipped char
    // occupies its RESOLVED width, not one column: GNU's hscroll move
    // (`move_it_in_display_line_to_x` to `first_visible_x - 1`,
    // src/xdisp.c) produces every element with glyph_row == NULL and
    // accumulates the true advance, so a hscrolled line stops exactly at
    // the spec's boundary and the field after it lands where GNU put it.
    // Counting the spec's single source character as one column made the
    // skip overshoot into the following field (issue #446).
    let spec_columns = hscroll_display_spec_columns(
        buffer,
        text_start_byte + source_char.start_byte_idx(),
        hscroll_skip.consumed_columns(),
        window_id,
    );
    Some(consume_source_char_for_hscroll(
        source_char,
        hscroll_skip,
        tab_width,
        spec_columns,
    ))
}

/// Outcome of GNU's long-line hscroll jump (`src/xdisp.c:25906-25922`,
/// `fast_move_it_horizontally` at `src/xdisp.c:11676-11707`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LongLineHscrollJump {
    /// The shortcut does not apply on this row (no `long_line_optimizations_p`,
    /// hscroll at or below `large-hscroll-threshold`, already mid-row or
    /// mid-display-vector, or a synchronous query targets a hidden position);
    /// fall back to the element-aware per-character skip.
    NotApplicable,
    /// The shortcut applied and landed at the returned position inside the
    /// current text slice.
    Jumped(DisplaySourceTextPosition),
    /// The shortcut applies, but the target position lies past the current
    /// bounded text slice. Advance directly to the slice end and break out of
    /// this attempt so the viewport read budget grows without walking the
    /// skipped prefix character by character.
    NeedsMoreText(DisplaySourceTextPosition),
}

/// GNU's long-line hscroll shortcut in `display_line`
/// (`src/xdisp.c:25896-25922`): a truncated line hscrolled past
/// `large-hscroll-threshold` in a long-line buffer is not walked character by
/// character. `fast_move_it_horizontally` (`src/xdisp.c:11676-11707`) finds the
/// line's newline, jumps `first_visible_x / column-width` characters, and seats
/// the iterator at that boundary — one column per character, ignoring tabs,
/// wide characters, compositions, display tables and display specs, exactly as
/// GNU approximates it.
pub(crate) fn long_line_hscroll_jump<B: LayoutBufferView + ?Sized>(
    text: &[u8],
    position: DisplaySourceTextPosition,
    hscroll_skip: &mut HorizontalScrollSkipState,
    buffer: &B,
    text_start_byte: usize,
    query_target: Option<i64>,
) -> LongLineHscrollJump {
    if hscroll_skip.consumed_columns() != 0 || !buffer.layout_long_line_optimizations_p() {
        return LongLineHscrollJump::NotApplicable;
    }
    // Mid-display-vector resumption is already inside a display element rather
    // than at the raw line start. Note: GNU `display_line` (`src/xdisp.c:25906`)
    // does NOT disable `fast_move_it_horizontally` for `auto-composition-mode`,
    // display tables, or text properties — gating on `buffer_may_collapse_newlines`
    // disabled the jump on every long buffer with default `auto-composition-mode`.
    if position.dpvec_index() > 0 {
        return LongLineHscrollJump::NotApplicable;
    }
    let configured_columns = hscroll_skip.configured_columns();
    let threshold = buffer
        .layout_buffer_local_value(LayoutVar::LargeHscrollThreshold)
        .and_then(|value| value.as_fixnum())
        .unwrap_or(10_000);
    if i64::from(configured_columns) <= threshold {
        return LongLineHscrollJump::NotApplicable;
    }
    // GNU `find_newline_no_quit` starts after an already-consumed newline.
    if text.get(position.byte_idx()) == Some(&b'\n') {
        return LongLineHscrollJump::NotApplicable;
    }
    let slice_end_byte = text_start_byte.saturating_add(text.len());
    let point_max_byte = buffer.layout_point_max_emacs_byte_pos();
    let slice_limit = EmacsBytePos::new(slice_end_byte).min(point_max_byte);
    let (past_newline, crossed) = buffer.layout_nth_newline_emacs_byte(
        EmacsBytePos::new(text_start_byte + position.byte_idx()),
        slice_limit,
        1,
    );
    let from_char = position.charpos();
    let chars_to_skip = i64::from(configured_columns);

    if crossed == 0 && slice_limit < point_max_byte {
        let slice_end_char = buffer.layout_emacs_byte_pos_to_char_pos(slice_limit).get() as i64;
        let hidden_end_char = from_char.saturating_add(chars_to_skip);
        if query_target.is_some_and(|target| target >= from_char && target < hidden_end_char) {
            return LongLineHscrollJump::NotApplicable;
        }
        // No newline appeared before `slice_limit`. If `from_char + chars_to_skip`
        // is already strictly inside this slice, GNU's `nl_pos - IT_CHARPOS > nchars`
        // branch (`src/xdisp.c:11684`) is already proven without reading further.
        if slice_end_char.saturating_sub(from_char) > chars_to_skip {
            let target_char = from_char + chars_to_skip;
            let target_byte =
                buffer.layout_char_pos_to_emacs_byte_pos(CharPos0::new(target_char as usize));
            if target_byte.get() <= slice_end_byte {
                hscroll_skip.complete_at_visible_boundary();
                return LongLineHscrollJump::Jumped(DisplaySourceTextPosition::new(
                    target_byte.get() - text_start_byte,
                    target_char,
                ));
            }
        }
        return LongLineHscrollJump::NeedsMoreText(DisplaySourceTextPosition::new(
            text.len(),
            slice_end_char,
        ));
    }

    let newline_byte = if crossed == 0 {
        slice_limit
    } else {
        past_newline.saturating_sub_len(EmacsByteLen::new(1))
    };
    let newline_char = buffer.layout_emacs_byte_pos_to_char_pos(newline_byte).get() as i64;
    let chars_before_newline = newline_char.saturating_sub(from_char);
    // A synchronous query for a position inside the skipped span publishes
    // its off-screen point (GNU `pos_visible_p`), so it keeps the walk.
    let hidden_end_char = from_char.saturating_add(chars_to_skip.min(chars_before_newline));
    if query_target.is_some_and(|target| target >= from_char && target < hidden_end_char) {
        return LongLineHscrollJump::NotApplicable;
    }
    if chars_to_skip < chars_before_newline {
        let target_char = from_char + chars_to_skip;
        let target_byte =
            buffer.layout_char_pos_to_emacs_byte_pos(CharPos0::new(target_char as usize));
        if target_byte.get() > slice_end_byte {
            let slice_end_char = buffer.layout_emacs_byte_pos_to_char_pos(slice_limit).get() as i64;
            return LongLineHscrollJump::NeedsMoreText(DisplaySourceTextPosition::new(
                text.len(),
                slice_end_char,
            ));
        }
        hscroll_skip.complete_at_visible_boundary();
        LongLineHscrollJump::Jumped(DisplaySourceTextPosition::new(
            target_byte.get() - text_start_byte,
            target_char,
        ))
    } else {
        hscroll_skip.complete_hidden_line();
        LongLineHscrollJump::Jumped(DisplaySourceTextPosition::new(
            newline_byte.get() - text_start_byte,
            newline_char,
        ))
    }
}

/// The column width a `(space …)` display spec occupies at the shared pen
/// `consumed_columns`, resolved by the renderer's own
/// [`DisplaySpaceWidthPolicy`] rather than a second parser.
/// `None` leaves the char to the ordinary per-char width (a non-space
/// `display` value or a spec that computes no width).
///
/// The lookup resolves the SAME effective `display` value the renderer uses
/// (overlay properties win in priority order, then text properties, with
/// window-filtered overlays); a text-property-only read made an overlay's
/// stretch invisible to the skip, so the boundary clipped the whole stretch
/// instead of leaving its visible padding columns (GNU overwrites the first
/// cell with `$` and keeps the rest, `insert_left_trunc_glyphs`).
///
/// The skip works in terminal canonical cells, so the resolver context is a
/// one-column frame: a display-spec pixel is a cell, the text area starts at
/// 0, and the pen is the columns consumed so far. Numeric operands and
/// `(+ …)` / `(- …)` expressions therefore resolve exactly as on a terminal
/// (`(space :align-to (11))`, `(+ 6 5)`, `:width (8)`).
fn hscroll_display_spec_columns<B: LayoutBufferView + ?Sized>(
    buffer: &B,
    byte_pos: usize,
    consumed_columns: i32,
    window_id: Option<u64>,
) -> Option<i32> {
    let spec = LayoutCharPropertyLookup::new(buffer, Value::symbol(&crate::fixed_symbols::DISPLAY))
        .overlay_or_text_value_at(buffer, EmacsBytePos::new(byte_pos), window_id)?;
    let items = list_to_vec(&spec)?;
    let width_policy = DisplaySpaceWidthPolicy::from_items(&items);
    if matches!(width_policy, DisplaySpaceWidthPolicy::Default) {
        return None;
    }
    let pctx = crate::display_pixel_calc::PixelCalcContext {
        frame_column_width: 1.0,
        frame_line_height: 1.0,
        frame_res_x: 96.0,
        frame_res_y: 96.0,
        face_font_height: 1.0,
        face_font_width: 1.0,
        text_area_left: 0.0,
        text_area_right: f64::from(i32::MAX),
        text_area_width: f64::from(i32::MAX),
        left_margin_left: 0.0,
        left_margin_width: 0.0,
        right_margin_left: f64::from(i32::MAX),
        right_margin_width: 0.0,
        left_fringe_width: 0.0,
        right_fringe_width: 0.0,
        fringes_outside_margins: false,
        scroll_bar_width: 0.0,
        scroll_bar_on_left: false,
        line_number_pixel_width: 0.0,
        symbol_values: std::collections::HashMap::new(),
        image_sizes: crate::display_pixel_calc::PixelCalcImageSizes::default(),
    };
    let width = width_policy.resolve(&pctx, consumed_columns as f32, 1.0, 1.0);
    Some(width.max(0.0).trunc() as i32)
}

fn consume_source_char_for_hscroll(
    source_char: DisplaySourceStepChar,
    hscroll_skip: &mut HorizontalScrollSkipState,
    tab_width: i32,
    spec_columns: Option<i32>,
) -> BufferSourceHscrollSkipAction {
    if source_char.ch() == '\n' {
        return BufferSourceHscrollSkipAction::LineBreak { source_char };
    }

    let columns = spec_columns.unwrap_or_else(|| {
        hscroll_skip_column_width(source_char, tab_width, hscroll_skip.consumed_columns())
    });
    let display_item = if source_char.ch() == '\t' {
        HorizontalScrollDisplayItem::tab(columns)
    } else {
        HorizontalScrollDisplayItem::glyph(source_char.ch(), columns)
    };
    let disposition = hscroll_skip.consume_display_item(display_item);
    BufferSourceHscrollSkipAction::Text {
        source_char,
        disposition,
    }
}

fn hscroll_skip_column_width(
    source_char: DisplaySourceStepChar,
    tab_width: i32,
    consumed_columns: i32,
) -> i32 {
    if source_char.character().is_byte8() {
        return 4;
    }

    if source_char.ch() == '\t' {
        let tab_width = tab_width.max(1);
        return ((consumed_columns / tab_width + 1) * tab_width) - consumed_columns;
    }

    if is_wide_char(source_char.ch()) { 2 } else { 1 }
}

impl<'a> BufferSourceHscrollSkipRenderContext<'a> {
    pub(crate) fn render_next_and_apply<
        B: LayoutBufferView,
        FS: crate::neovm_bridge::FaceServices,
    >(
        self,
        source_walk: &mut BufferSourceWalk<'_, B>,
        state: BufferSourceLoopMutableState<'_, '_, '_, FS>,
    ) -> DisplayRowTransitionContinuation {
        let BufferSourceLoopMutableState {
            progress,
            mut row_carryover,
            row_build,
            source_render,
            row_source_start,
            cursor_info,
            row_y_positions,
            face_ids,
            ..
        } = state;
        let mut progress = progress;
        let mut source_render = source_render;
        let context = self;

        // GNU's long-line hscroll shortcut (src/xdisp.c:25906) seats the
        // iterator at the first visible boundary in one jump. Take it before
        // the per-character skip; the next call renders the boundary glyph
        // and installs the left-truncation marker.
        let hscroll_start = progress.source_position();
        match source_walk.try_long_line_hscroll_jump(
            context.text,
            hscroll_start,
            row_carryover.hscroll_skip,
            context.query_target,
        ) {
            LongLineHscrollJump::Jumped(jumped) => {
                // The row starts at its first hidden position even though the
                // walk never produced it (GNU records `row->start` before the
                // skip, src/xdisp.c:25857).
                source_render
                    .output_emitter()
                    .note_row_hscroll_start(LispCharPos1::new(hscroll_start.charpos() + 1));
                progress.apply_source_position(jumped);
                return DisplayRowTransitionContinuation::Continue;
            }
            LongLineHscrollJump::NeedsMoreText(slice_end) => {
                progress.apply_source_position(slice_end);
                return DisplayRowTransitionContinuation::Exhausted;
            }
            LongLineHscrollJump::NotApplicable => {}
        }

        let columns_before = row_carryover.hscroll_skip.consumed_columns();
        let hscroll_columns = row_carryover.hscroll_skip.configured_columns();
        let Some(hscroll_action) = source_walk
            .consume_hscroll_skip(
                context.text,
                progress.source_position(),
                row_carryover.hscroll_skip,
                context.tab_width,
            )
            .apply_to_progress(&mut progress)
        else {
            return DisplayRowTransitionContinuation::Exhausted;
        };

        // If the line ends here, this is where it ended.
        source_render.mark_hidden_line_end(
            row_carryover
                .hscroll_skip
                .hidden_line_end(context.metrics.char_width),
        );

        // GNU `pos_visible_p` answers for a position the hscroll hides: its
        // iterator keeps counting x from the line start while it skips
        // (`move_it_in_display_line_to` up to `first_visible_x`), so the
        // position is reported at its line x minus the hscroll, left of the
        // text area, on its row (GNU 31.1: (-85 10) for column 0 under
        // hscroll 85; `posn-at-point' then refuses x < -1).  Redisplay draws
        // nothing for these characters and publishes nothing; a synchronous
        // query that asks about one of them publishes exactly that one point,
        // which is also the whole per-query cost.
        if let Some(target) = context.query_target
            && !hscroll_action.is_line_break()
            && hscroll_action.hidden_prefix_end_charpos() == target
        {
            let char_width = context.metrics.char_width;
            let hidden_col = i64::from(columns_before) - i64::from(hscroll_columns);
            source_render
                .output_emitter()
                .push_text_hidden_display_point(
                    LispCharPos1::new(target + 1),
                    hidden_col as f32 * char_width,
                    row_build.row_geometry.y(),
                    char_width,
                    row_build.row_geometry.height(),
                    row_build.row_geometry.row(),
                    hidden_col,
                );
        }

        // GNU records a row's start BEFORE it skips the hscrolled columns
        // (`row->start = it->start`, src/xdisp.c:25857; the skip is at
        // :25878-25890), and `it->start` is the previous row's end
        // (src/xdisp.c:26855).  A truncating row hscrolled by any amount
        // therefore starts at its LINE start, which is why GNU's
        // `vertical-motion 0' answers the same position at every hscroll.  The
        // characters this skip consumes draw nothing, so they are the row's
        // START and never its END; only the first one takes.
        source_render
            .output_emitter()
            .note_row_hscroll_start(LispCharPos1::new(hscroll_action.end_charpos()));

        if hscroll_action.is_line_break() {
            progress.reset_physical_line_tabs();
            hscroll_action.apply_line_break_before_row_transition(
                row_build.row_extend,
                source_render.output_emitter(),
                progress.row_progress_mut().x_mut(),
                context.content_x,
            );
            let row_position = progress.row_position();
            let line_break_transition = hscroll_action.line_break_transition();
            let next_row_start = hscroll_action
                .line_break_next_row_start(row_source_start)
                .expect("hscroll line break next row start");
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
            .emit_line_break_then_row_start(
                line_break_transition,
                next_row_start,
                row_position,
                0.0,
                row_carryover.render_state(context.has_prefix),
                progress.row_progress_mut().coordinates_mut().1,
            );
            return hscroll_action.apply_after_line_break_row_transition(
                row_transition,
                cursor_info,
                context.active_face_state,
                row_build.row_geometry,
                context.point_charpos,
                row_position.x_px(),
                row_position.col(),
                context.metrics.row_height(),
            );
        }

        if matches!(
            hscroll_action,
            BufferSourceHscrollSkipAction::Text { source_char, .. } if source_char.ch() == '\n'
        ) && progress.dpvec_index() == 0
        {
            row_carryover.line_numbers.resume_after_replacement(1);
        }

        let marker_cell_position = progress.row_position();
        let point_hidden_on_this_line = row_source_start.covers(context.point_charpos)
            && context.point_charpos < hscroll_action.hidden_prefix_end_charpos();
        let cursor_position = hscroll_action
            .append_left_truncation_marker_to_text_row_and_apply(
                BufferSyntheticTextRenderContext::with_face_attempt(
                    context.append_surface,
                    context.active_face_state,
                    0.0,
                    context.metrics,
                    face_ids.clone(),
                ),
                row_build.row_geometry,
                &mut source_render.reborrow(),
                progress.row_progress_mut().reborrow(),
                context.content_x,
            )
            .unwrap_or_else(|| progress.row_position());
        hscroll_action.capture_text_cursor_if_point(
            cursor_info,
            context.active_face_state,
            row_build.row_geometry,
            context.point_charpos,
            cursor_position.x_px(),
            cursor_position.col(),
        );
        // GNU keeps the cursor of a line whose point lies in the hscrolled-off
        // prefix on the line's first visible cell -- the truncation marker's
        // cell (the reporter's `C-x <`: GNU paints the cursor on the `$`,
        // Neomacs left it hidden at the frame corner). The anchor capture
        // above only answers point == the first visible char; a point deeper
        // in the hidden prefix is clamped here, exactly once per walk (the
        // capture marks the cursor found).
        if point_hidden_on_this_line && cursor_info.is_missing() {
            capture_cursor_approximation(
                cursor_info,
                CapturedCursorInfo::from_active_face_state(
                    context.active_face_state,
                    CapturedCursorPlacement::from_row_text_position(
                        row_build.row_geometry.text_position(
                            marker_cell_position.x_px(),
                            0,
                            marker_cell_position.col(),
                        ),
                        CapturedCursorSlotWidth::FaceChar,
                        false,
                    ),
                ),
            );
        }
        DisplayRowTransitionContinuation::Continue
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        text: &'a [u8],
        tab_width: i32,
        content_x: f32,
        append_surface: &'a DisplayRowAppendSurface,
        active_face_state: &'a DisplayRowActiveFaceState,
        metrics: DisplayRowFallbackMetrics,
        point_charpos: i64,
        query_target: Option<i64>,
        has_prefix: bool,
        row_geometry_defaults: DisplayRowGeometryDefaults,
        display_text_row_base: usize,
        max_rows: usize,
        row_limit: DisplayRowLimit,
    ) -> Self {
        Self {
            text,
            tab_width,
            content_x,
            append_surface,
            active_face_state,
            metrics,
            point_charpos,
            query_target,
            has_prefix,
            row_geometry_defaults,
            display_text_row_base,
            max_rows,
            row_limit,
        }
    }
}

pub(crate) struct BufferSourceSelectiveDisplayTailRenderRequest<'a> {
    source_char: DisplaySourceStepChar,
    context: BufferSourceSelectiveDisplayTailRenderContext<'a>,
}

#[derive(Clone, Copy)]
pub(crate) struct BufferSourceSelectiveDisplayTailRenderContext<'a> {
    text: &'a [u8],
    text_start_byte: usize,
    selective_display: i32,
    tab_width: i32,
    append_surface: &'a DisplayRowAppendSurface,
    active_face_state: &'a DisplayRowActiveFaceState,
    glyph_y_offset: f32,
    metrics: DisplayRowFallbackMetrics,
    content_x: f32,
    has_prefix: bool,
    row_geometry_defaults: DisplayRowGeometryDefaults,
    display_text_row_base: usize,
    max_rows: usize,
    row_limit: DisplayRowLimit,
}

#[derive(Clone, Copy)]
pub(crate) struct BufferSourceInvisibleTextRenderContext<'a> {
    text: &'a [u8],
    accessible_end: i64,
    point_charpos: i64,
    append_surface: &'a DisplayRowAppendSurface,
    active_face_state: &'a DisplayRowActiveFaceState,
    glyph_y_offset: f32,
    metrics: DisplayRowFallbackMetrics,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BufferSourceSelectiveDisplayTailRenderOutcome {
    NotHidden,
    ContinueBufferWalk,
    Stop,
}

/// Folding hidden text does not by itself end the row unless its ellipsis
/// clips on a wrapping row. Under `word-wrap` with an earlier break candidate,
/// GNU rewinds to that candidate so the preceding word moves down together
/// with the whole ellipsis (src/xdisp.c:26379-26406); otherwise the fitting
/// dot(s) remain on this row and the remaining dots continue on the next row
/// (src/xdisp.c:5653-5672, 9258, 4115-4121).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BufferSourceInvisibleTextRenderOutcome {
    /// No hidden text begins at the current source position.
    Visible,
    /// GNU preserves an overlay string anchored at the entry to a hidden text
    /// property.  The caller must render the producer's insertion element
    /// before asking this checkpoint to commit the skip on the next iteration.
    RenderBoundaryOverlayStrings,
    /// The hidden span (and optional ellipsis) was consumed; restart the walk
    /// at its first visible position.
    HiddenSpanApplied,
    /// The hidden span was consumed, but its ellipsis clipped on a wrapping
    /// row. End this row as a continuation with the given wrap-break kind and
    /// resume the remaining ellipsis dot(s) at the start of the next row,
    /// before the text following the span.
    EllipsisContinuesOnNextRow(crate::display_row::transition::VisualWrapBreak),
    /// The hidden span's ellipsis clipped under `word-wrap` while an earlier
    /// word-wrap break candidate stands on this row. Rewind to that candidate
    /// so the word in front moves down together with the whole ellipsis.
    RewindToWordWrap(crate::display_row::walk_state::WordWrapBreakCandidate),
}

/// Where an invisible-text ellipsis landed on the current row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InvisibleEllipsisRowPlacement {
    /// Nothing to draw, the whole marker fit, the row truncated in place
    /// (`truncate-lines`), or an empty row overflowed without progress.
    Settled,
    /// Wrapping row clipped before or inside the ellipsis. The glyphs that fit
    /// remain on this row; the caller continues from this character offset
    /// (GNU `dpvec_index`, src/xdisp.c:4115-4121) on the next row.
    ContinueOnNextRow(usize),
}

impl BufferSourceSelectiveDisplayTailRenderOutcome {
    pub(crate) fn should_break(self) -> bool {
        matches!(self, Self::Stop)
    }

    pub(crate) fn should_continue_buffer_walk(self) -> bool {
        matches!(self, Self::ContinueBufferWalk)
    }
}

impl BufferSourceInvisibleTextRenderOutcome {
    // Intentionally no boolean projection: the visible loop must exhaustively
    // handle all three ordering states, so adding a fourth cannot silently
    // acquire the behavior of an existing branch.
}

impl<'a> BufferSourceSelectiveDisplayTailRenderContext<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        text: &'a [u8],
        text_start_byte: usize,
        selective_display: i32,
        tab_width: i32,
        append_surface: &'a DisplayRowAppendSurface,
        active_face_state: &'a DisplayRowActiveFaceState,
        glyph_y_offset: f32,
        metrics: DisplayRowFallbackMetrics,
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
            selective_display,
            tab_width,
            append_surface,
            active_face_state,
            glyph_y_offset,
            metrics,
            content_x,
            has_prefix,
            row_geometry_defaults,
            display_text_row_base,
            max_rows,
            row_limit,
        }
    }
}

impl<'a> BufferSourceInvisibleTextRenderContext<'a> {
    pub(crate) fn new(
        text: &'a [u8],
        accessible_end: i64,
        point_charpos: i64,
        append_surface: &'a DisplayRowAppendSurface,
        active_face_state: &'a DisplayRowActiveFaceState,
        glyph_y_offset: f32,
        metrics: DisplayRowFallbackMetrics,
    ) -> Self {
        Self {
            text,
            accessible_end,
            point_charpos,
            append_surface,
            active_face_state,
            glyph_y_offset,
            metrics,
        }
    }
}

impl<'a> BufferSourceSelectiveDisplayTailRenderRequest<'a> {
    pub(crate) fn new(
        source_char: DisplaySourceStepChar,
        context: BufferSourceSelectiveDisplayTailRenderContext<'a>,
    ) -> Self {
        Self {
            source_char,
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
    ) -> BufferSourceSelectiveDisplayTailRenderOutcome {
        let context = self.context;
        let selective_display = BufferSourceSelectiveDisplayContext::new(
            crate::unicode::EmacsTextSlice::new(context.text, buffer.layout_text_storage()),
            context.selective_display,
            context.tab_width,
        );
        let Some(marker) = selective_display.carriage_return_tail_marker(self.source_char.ch())
        else {
            return BufferSourceSelectiveDisplayTailRenderOutcome::NotHidden;
        };

        let BufferSourceLoopMutableState {
            mut progress,
            source_render,
            row_build,
            mut row_carryover,
            row_source_start,
            row_y_positions,
            face_ids,
            ..
        } = state;
        let mut source_render = source_render;
        let ellipsis_text = crate::neovm_bridge::buffer_invisible_ellipsis_text(buffer);

        marker.append_to_text_row_and_apply(
            BufferSyntheticTextRenderContext::with_face_attempt(
                context.append_surface,
                context.active_face_state,
                context.glyph_y_offset,
                context.metrics,
                face_ids.clone(),
            ),
            row_build.row_geometry,
            &mut source_render.reborrow(),
            progress.row_progress_mut().reborrow(),
            ellipsis_text.as_deref(),
        );

        let tail_action = source_walk
            .consume_selective_display_tail(selective_display, progress.source_position())
            .apply_to_progress(&mut progress);
        match tail_action {
            BufferSourceSelectiveDisplayLineTailAction::Exhausted => {
                // GNU `display_line` sets `row->end = it->current` after
                // skipping a selective-display '\r' tail to EOB (no trailing
                // newline). The synthetic ellipsis emits no buffer-sourced
                // glyph, so advance `row.end_charpos` explicitly here.
                source_render.advance_current_row_source_end(progress.charpos() as usize);
                return BufferSourceSelectiveDisplayTailRenderOutcome::ContinueBufferWalk;
            }
            BufferSourceSelectiveDisplayLineTailAction::LineBreak { charpos } => {
                source_render.advance_current_row_source_end(charpos.saturating_sub(1) as usize);
            }
        }

        progress.reset_physical_line_tabs();
        tail_action.apply_hidden_line_break_row_state(
            row_build.row_geometry,
            row_build.row_extend,
            row_build.box_face,
            context.content_x,
            progress.row_progress_mut().x_mut(),
        );
        let row_position = progress.row_position();
        let line_break_transition = DisplayRowLineBreakTransitionPlan::hidden_line_break();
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
        .emit_line_break_then_row_start(
            line_break_transition,
            LayoutCharPos0::new(progress.charpos()),
            row_position,
            0.0,
            row_carryover.render_state(context.has_prefix),
            progress.row_progress_mut().coordinates_mut().1,
        );
        let synced_charpos = buffer
            .layout_emacs_byte_pos_to_char_pos(EmacsBytePos::new(
                context.text_start_byte + progress.source_position().byte_idx(),
            ))
            .get() as i64;
        let mut synced_source_position = progress.source_position();
        let continuation = tail_action.apply_after_hidden_line_break_transition(
            row_transition,
            synced_charpos,
            &mut synced_source_position,
            row_source_start,
        );
        source_walk
            .source_position_update(synced_source_position)
            .apply_to_progress(&mut progress);
        if continuation.should_break() {
            return BufferSourceSelectiveDisplayTailRenderOutcome::Stop;
        }

        BufferSourceSelectiveDisplayTailRenderOutcome::ContinueBufferWalk
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BufferSourceInvisibleTextScanAction {
    Unchecked,
    Visible { next_visible: i64 },
    Hidden(BufferSourceInvisibleTextSkip),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferSourceInvisibleTextSkip {
    start_byte_idx: usize,
    start_charpos: i64,
    skip_to: i64,
    next_visible: i64,
    point_in_hidden_region: bool,
    ellipsis: bool,
    hidden_newline_count: usize,
}

impl BufferSourceInvisibleTextSkip {
    pub(crate) fn new(
        start_byte_idx: usize,
        start_charpos: i64,
        skip_to: i64,
        next_visible: i64,
        point_in_hidden_region: bool,
        ellipsis: bool,
        hidden_newline_count: usize,
    ) -> Self {
        Self {
            start_byte_idx,
            start_charpos,
            skip_to,
            next_visible,
            point_in_hidden_region,
            ellipsis,
            hidden_newline_count,
        }
    }

    #[cfg(test)]
    pub(crate) fn start_byte_idx(self) -> usize {
        self.start_byte_idx
    }

    #[cfg(test)]
    pub(crate) fn start_charpos(self) -> i64 {
        self.start_charpos
    }

    #[cfg(test)]
    pub(crate) fn skip_to(self) -> i64 {
        self.skip_to
    }

    #[cfg(test)]
    pub(crate) fn next_visible(self) -> i64 {
        self.next_visible
    }

    #[cfg(test)]
    pub(crate) fn point_in_hidden_region(self) -> bool {
        self.point_in_hidden_region
    }

    #[cfg(test)]
    pub(crate) fn ellipsis(self) -> bool {
        self.ellipsis
    }

    #[cfg(test)]
    pub(crate) fn hidden_newline_count(self) -> usize {
        self.hidden_newline_count
    }

    /// GNU `maybe_produce_line_number` derives the displayed line number from a
    /// raw BUFFER newline count, so newlines inside an invisible (folded) region
    /// are still counted. Advance the line number by the newlines this skip
    /// crossed so the next visible row shows its true buffer line — folding
    /// buffer lines 2..12 makes the next row's gutter read 13, not 4. No render
    /// is re-armed: the hidden span produces no row, only a line-number offset
    /// (mirrors the selective-display hidden-line path).
    pub(crate) fn apply_to_line_numbers(self, line_numbers: &mut LineNumberRenderState) {
        for _ in 0..self.hidden_newline_count {
            line_numbers.advance_hidden_line();
        }
    }

    /// GNU `handle_invisible_prop` (`src/xdisp.c:5316-5323`, `5585-5604`):
    /// every glyph of an invisible-text ellipsis is stamped with `BUFFERP`
    /// provenance at `newpos - 1` (the last invisible character position), so
    /// `set_cursor_from_row` lands on the first dot whenever point lies inside
    /// the hidden span.
    pub(crate) fn last_invisible_charpos(self) -> neovm_core::buffer::CharPos0 {
        let start = self.start_charpos.max(0) as usize;
        let last = (self.skip_to.max(0) as usize).saturating_sub(1).max(start);
        neovm_core::buffer::CharPos0::new(last)
    }

    pub(crate) fn capture_cursor_if_point(
        self,
        target: &mut CursorCaptureState,
        active_face_state: &DisplayRowActiveFaceState,
        row_geometry: &DisplayRowGeometryState,
        x: f32,
        col: usize,
    ) {
        if !self.point_in_hidden_region {
            return;
        }
        capture_cursor_approximation(
            target,
            CapturedCursorInfo::from_active_face_state(
                active_face_state,
                CapturedCursorPlacement::from_row_text_position(
                    row_geometry.text_position(x, self.start_byte_idx, col),
                    CapturedCursorSlotWidth::FaceChar,
                    false,
                ),
            ),
        );
    }

    pub(crate) fn ellipsis_append_request(
        self,
        position: DisplayRowPosition,
        ellipsis_text: Option<&str>,
    ) -> Option<SyntheticTextAppendRequest> {
        self.ellipsis.then(|| {
            SyntheticTextAppendRequest::active_marker_with_text(
                position,
                SyntheticTextMarker::InvisibleEllipsis,
                ellipsis_text,
            )
            .with_buffer_charpos(self.last_invisible_charpos())
        })
    }

    pub(crate) fn append_to_text_row_and_apply<'ctx, FS: crate::neovm_bridge::FaceServices>(
        self,
        render_context: BufferSyntheticTextRenderContext<'ctx>,
        row_geometry: &'ctx mut DisplayRowGeometryState,
        cursor_info: &mut CursorCaptureState,
        source_render: &mut TextRowSourceRenderState<'_, FS>,
        row_progress: &mut DisplaySourceRowProgressState<'_>,
        ellipsis_text: Option<&str>,
        break_at_ellipsis_start: bool,
    ) -> InvisibleEllipsisRowPlacement {
        let position = row_progress.row_position();
        let skip_end = self.skip_to.max(0) as usize;
        let Some(request) = self.ellipsis_append_request(position, ellipsis_text) else {
            if self.point_in_hidden_region {
                let candidate = CapturedCursorInfo::from_active_face_state(
                    render_context.active_face(),
                    CapturedCursorPlacement::from_row_text_position(
                        row_geometry.text_position(
                            position.x_px(),
                            self.start_byte_idx,
                            position.col(),
                        ),
                        CapturedCursorSlotWidth::FaceChar,
                        false,
                    ),
                );
                if render_context.wraps() {
                    // Without an ellipsis, a hidden span at a full row's right
                    // edge produces no glyphs on this row; defer point to the
                    // next visible glyph (or newline) just like an empty
                    // display vector so cursor follows wrapped text onto the
                    // continuation row (GNU `display_line` / `set_cursor_from_row`).
                    cursor_info.defer_zero_width_to_next_glyph(candidate);
                } else {
                    capture_cursor_approximation(cursor_info, candidate);
                }
            }
            source_render.advance_current_row_source_end(skip_end);
            return InvisibleEllipsisRowPlacement::Settled;
        };
        let total_chars = ellipsis_char_count(ellipsis_text);
        // GNU `setup_for_ellipsis` (src/xdisp.c:5653-5672) and
        // `next_element_from_display_vector` (src/xdisp.c:9258) produce one
        // ellipsis glyph per element. Keep the glyphs that fit on this row;
        // under `LineWrapMode::Wrap` resume the remaining dots at `dpvec_index`
        // on the next continuation row (xdisp.c:4115-4121), unless a word-wrap
        // break candidate stands right before the hidden span (in which case
        // GNU moves all dots onto the next row while keeping `row->end` at the
        // post-skip position). Under `LineWrapMode::Truncate`, keep the partial
        // dots and stay on this row so truncation handles the rest of the line.
        let placement = place_invisible_ellipsis(
            render_context.clone(),
            row_geometry,
            source_render,
            row_progress,
            request,
            0,
            total_chars,
            Some(skip_end),
            break_at_ellipsis_start,
        );
        // When zero ellipsis glyphs fit on this row (`ContinueOnNextRow(0)` —
        // either full-row overflow or a word-wrap break right before the
        // ellipsis), the entire ellipsis moves to the continuation row, so
        // defer cursor capture there as well instead of leaving it stranded on
        // this row. Dots that stay on this row contribute their font box to
        // the row extent before the cursor is captured (`src/xdisp.c:34356`).
        if placement != InvisibleEllipsisRowPlacement::ContinueOnNextRow(0) {
            render_context.fold_visible_glyph_extents_into_row(source_render, row_geometry);
            self.capture_cursor_if_point(
                cursor_info,
                render_context.active_face(),
                row_geometry,
                position.x_px(),
                position.col(),
            );
        }
        placement
    }
}

fn ellipsis_char_count(ellipsis_text: Option<&str>) -> usize {
    match ellipsis_text {
        Some(text) if !text.is_empty() => text.chars().count(),
        _ => SyntheticTextMarker::InvisibleEllipsis
            .text()
            .chars()
            .count(),
    }
}

#[allow(clippy::too_many_arguments)]
fn place_invisible_ellipsis<FS: crate::neovm_bridge::FaceServices>(
    render_context: BufferSyntheticTextRenderContext<'_>,
    row_geometry: &DisplayRowGeometryState,
    source_render: &mut TextRowSourceRenderState<'_, FS>,
    row_progress: &mut DisplaySourceRowProgressState<'_>,
    request: SyntheticTextAppendRequest,
    start_offset: usize,
    total_chars: usize,
    skip_end: Option<usize>,
    break_at_ellipsis_start: bool,
) -> InvisibleEllipsisRowPlacement {
    let wraps = render_context.wraps();
    let checkpoint = source_render.capture_glyph_checkpoint();
    let had_other_glyphs = checkpoint.text_glyph_count() > 0;
    let output_progress_before = source_render
        .output_emitter_ref()
        .capture_row_progress(row_progress.row_position());
    let rendered = render_context.render_request_to_text_row(source_render, row_geometry, request);
    if let Some(progress) = &rendered {
        row_progress.apply_position(progress.end());
    }
    if let Some(source_end) = skip_end {
        source_render.advance_current_row_source_end(source_end);
    }
    let Some(progress) = rendered else {
        return InvisibleEllipsisRowPlacement::Settled;
    };
    if progress.status() == DisplayRowAppendStatus::Complete || !wraps {
        // GNU `xdisp.c:26695` reseats a truncated (`!wraps`) row at the next
        // visible line start before `xdisp.c:26806` computes
        // `ends_in_ellipsis_p`, so truncated rows never set `ends_in_ellipsis`.
        return InvisibleEllipsisRowPlacement::Settled;
    }
    if break_at_ellipsis_start && had_other_glyphs {
        // Restore both the glyph row and the emitter's progress atomically;
        // row height/ascent are restored by the caller's `resume_offset == 0`
        // `replace_current_row_metrics` branch before row finish writes them.
        source_render.restore_glyph_checkpoint(checkpoint);
        source_render
            .output_emitter()
            .restore_row_progress(output_progress_before);
        row_progress.apply_position(output_progress_before.row_position());
        if let Some(source_end) = skip_end {
            source_render.advance_current_row_source_end(source_end);
        }
        return InvisibleEllipsisRowPlacement::ContinueOnNextRow(0);
    }
    let emitted = progress.emitted_glyphs();
    let next_offset = start_offset.saturating_add(emitted);
    if (had_other_glyphs || emitted > 0) && next_offset < total_chars {
        if next_offset > 0 {
            source_render.mark_text_row_ends_in_ellipsis();
        }
        return InvisibleEllipsisRowPlacement::ContinueOnNextRow(next_offset);
    }
    InvisibleEllipsisRowPlacement::Settled
}

impl<'a> BufferSourceInvisibleTextRenderContext<'a> {
    pub(crate) fn render_at_checkpoint_and_apply<
        B: LayoutBufferView,
        FS: crate::neovm_bridge::FaceServices,
    >(
        self,
        source_walk: &mut BufferSourceWalk<'_, B>,
        buffer: &B,
        state: BufferSourceLoopMutableState<'_, '_, '_, FS>,
    ) -> BufferSourceInvisibleTextRenderOutcome {
        let BufferSourceLoopMutableState {
            invisible_text_checkpoint,
            mut progress,
            source_render,
            row_build,
            cursor_info,
            face_ids,
            row_carryover,
            ..
        } = state;
        let mut source_render = source_render;
        let context = self;

        let scan_context = BufferSourceInvisibleTextScanContext::new(
            context.text,
            context.accessible_end,
            context.point_charpos,
            cursor_info.is_missing(),
        );

        // GNU xdisp.c `handle_invisible_prop` advances the buffer iterator but,
        // for text-property invisibility, calls `get_overlay_strings` with the
        // OLD stop position first.  Keep the insertion in the producer: merely
        // tell the visible loop to consume its next typed element before this
        // checkpoint is entered again to commit the hidden-span skip.
        if source_walk.has_pending_overlay_strings_at(progress.source_position())
            && scan_context.will_skip_at_checkpoint(
                buffer,
                invisible_text_checkpoint,
                progress.source_position(),
            )
        {
            return BufferSourceInvisibleTextRenderOutcome::RenderBoundaryOverlayStrings;
        }

        let invisible_start = layout_i64_char_pos_to_lisp_char_pos(progress.charpos());
        let action = source_walk
            .consume_invisible_checkpoint(
                buffer,
                scan_context,
                invisible_text_checkpoint,
                progress.source_position(),
            )
            .apply_to_progress(&mut progress);
        let BufferSourceInvisibleTextScanAction::Hidden(hidden_text) = action else {
            return BufferSourceInvisibleTextRenderOutcome::Visible;
        };
        // A hidden prefix belongs to the source coverage of this row even
        // though it contributes no glyph. Record the walk's start ONLY when
        // text was actually hidden, tagging it as an invisible prefix rather
        // than hscroll so `pos-visible-in-window-p` overshoots to the row's
        // first visible glyph (GNU `src/xdisp.c:1808-1813`).
        let invisible_end = layout_i64_char_pos_to_lisp_char_pos(progress.charpos());
        source_render
            .output_emitter()
            .note_row_invisible_prefix_start(invisible_start);
        source_render
            .output_emitter()
            .note_invisible_fontification_stop(invisible_start, invisible_end);

        let ellipsis_text = crate::neovm_bridge::buffer_invisible_ellipsis_text(buffer);
        let first_ellipsis_char = ellipsis_text
            .as_deref()
            .and_then(|text| text.chars().next())
            .or_else(|| SyntheticTextMarker::InvisibleEllipsis.text().chars().next())
            .unwrap_or('.');
        let pen_before_ellipsis = progress.row_progress().x();
        let break_at_ellipsis_start = context.append_surface.line_wrap().is_word_wrap()
            && row_carryover
                .word_wrap
                .can_record_candidate(first_ellipsis_char);
        let word_wrap_candidate = (!break_at_ellipsis_start
            && context.append_surface.line_wrap().is_word_wrap()
            && row_carryover.word_wrap.has_candidate())
        .then(|| row_carryover.word_wrap.candidate())
        .filter(|candidate| {
            candidate.glyph_checkpoint().text_glyph_count() > 0
                && candidate.row_position().x_px() < pen_before_ellipsis
        });

        let row_height = row_build.row_geometry.height();
        let row_ascent = row_build.row_geometry.ascent();
        let mut row_progress = progress.row_progress_mut().reborrow();
        let placement = hidden_text.append_to_text_row_and_apply(
            BufferSyntheticTextRenderContext::with_face_attempt(
                context.append_surface,
                context.active_face_state,
                context.glyph_y_offset,
                context.metrics,
                face_ids.clone(),
            ),
            row_build.row_geometry,
            cursor_info,
            &mut source_render.reborrow(),
            &mut row_progress,
            ellipsis_text.as_deref(),
            break_at_ellipsis_start,
        );
        if let InvisibleEllipsisRowPlacement::ContinueOnNextRow(resume_offset) = placement {
            if let Some(candidate) = word_wrap_candidate {
                // GNU `wrap_row_used > 0` / `goto back_to_wrap`
                // (src/xdisp.c:26379-26406) rewinds to the earlier word break
                // before applying this span's hidden line count (the rewind
                // replays this hidden span on the continuation row).
                return BufferSourceInvisibleTextRenderOutcome::RewindToWordWrap(candidate);
            }
            // Advance display-line-numbers past the buffer lines this fold hid,
            // matching GNU's physical line counting across hidden spans.
            hidden_text.apply_to_line_numbers(row_carryover.line_numbers);
            if resume_offset == 0 {
                row_build
                    .row_geometry
                    .replace_current_row_metrics(row_height, row_ascent);
            }
            invisible_text_checkpoint.defer_ellipsis(
                crate::display_row::walk_state::DeferredInvisibleEllipsis {
                    char_offset: resume_offset,
                    last_invisible_charpos: hidden_text.last_invisible_charpos(),
                    deferred_cursor_start_byte_idx: (resume_offset == 0
                        && hidden_text.point_in_hidden_region)
                        .then_some(hidden_text.start_byte_idx),
                },
            );
            let wrap_break = if break_at_ellipsis_start && resume_offset == 0 {
                crate::display_row::transition::VisualWrapBreak::AtWordBoundary
            } else {
                crate::display_row::transition::VisualWrapBreak::MidElement
            };
            return BufferSourceInvisibleTextRenderOutcome::EllipsisContinuesOnNextRow(wrap_break);
        }

        // Advance display-line-numbers past the buffer lines this fold hid, so
        // the next visible row's gutter shows its true buffer line number (GNU
        // counts every buffer newline, including ones inside invisible text).
        hidden_text.apply_to_line_numbers(row_carryover.line_numbers);

        // The strings anchored at the post-skip position are NOT rendered here
        // since P4.6: the producer surfaces them as an element when it produces
        // at that position, which is the very next step and appends nothing in
        // between.
        BufferSourceInvisibleTextRenderOutcome::HiddenSpanApplied
    }

    /// Draw the remaining invisible-ellipsis glyphs from `deferred.char_offset`
    /// (GNU `dpvec_index`, src/xdisp.c:4115-4121) on a continuation row.
    pub(crate) fn place_deferred_ellipsis<
        B: LayoutBufferView,
        FS: crate::neovm_bridge::FaceServices,
    >(
        self,
        buffer: &B,
        deferred: crate::display_row::walk_state::DeferredInvisibleEllipsis,
        state: BufferSourceLoopMutableState<'_, '_, '_, FS>,
    ) -> BufferSourceInvisibleTextRenderOutcome {
        let BufferSourceLoopMutableState {
            invisible_text_checkpoint,
            mut progress,
            source_render,
            row_build,
            cursor_info,
            face_ids,
            ..
        } = state;
        let mut source_render = source_render;
        let ellipsis_text = crate::neovm_bridge::buffer_invisible_ellipsis_text(buffer);
        let total_chars = ellipsis_char_count(ellipsis_text.as_deref());
        let mut row_progress = progress.row_progress_mut().reborrow();
        let position = row_progress.row_position();
        let Some(request) = SyntheticTextAppendRequest::active_marker_with_text_from_offset(
            position,
            SyntheticTextMarker::InvisibleEllipsis,
            ellipsis_text.as_deref(),
            deferred.char_offset,
        )
        .map(|req| req.with_buffer_charpos(deferred.last_invisible_charpos)) else {
            return BufferSourceInvisibleTextRenderOutcome::HiddenSpanApplied;
        };
        let render_context = BufferSyntheticTextRenderContext::with_face_attempt(
            self.append_surface,
            self.active_face_state,
            self.glyph_y_offset,
            self.metrics,
            face_ids.clone(),
        );
        let placement = place_invisible_ellipsis(
            render_context.clone(),
            row_build.row_geometry,
            &mut source_render,
            &mut row_progress,
            request,
            deferred.char_offset,
            total_chars,
            None,
            false,
        );
        if placement != InvisibleEllipsisRowPlacement::ContinueOnNextRow(0) {
            render_context
                .fold_visible_glyph_extents_into_row(&mut source_render, row_build.row_geometry);
        }
        let mut remaining_deferred_cursor = deferred.deferred_cursor_start_byte_idx;
        if let Some(start_byte_idx) = remaining_deferred_cursor
            && placement != InvisibleEllipsisRowPlacement::ContinueOnNextRow(0)
        {
            capture_cursor_approximation(
                cursor_info,
                CapturedCursorInfo::from_active_face_state(
                    render_context.active_face(),
                    CapturedCursorPlacement::from_row_text_position(
                        row_build.row_geometry.text_position(
                            position.x_px(),
                            start_byte_idx,
                            position.col(),
                        ),
                        CapturedCursorSlotWidth::FaceChar,
                        false,
                    ),
                ),
            );
            remaining_deferred_cursor = None;
        }
        if let InvisibleEllipsisRowPlacement::ContinueOnNextRow(next_offset) = placement {
            invisible_text_checkpoint.defer_ellipsis(
                crate::display_row::walk_state::DeferredInvisibleEllipsis {
                    char_offset: next_offset,
                    last_invisible_charpos: deferred.last_invisible_charpos,
                    deferred_cursor_start_byte_idx: remaining_deferred_cursor,
                },
            );
            return BufferSourceInvisibleTextRenderOutcome::EllipsisContinuesOnNextRow(
                crate::display_row::transition::VisualWrapBreak::MidElement,
            );
        }
        BufferSourceInvisibleTextRenderOutcome::HiddenSpanApplied
    }
}

pub(crate) struct BufferSourceInvisibleTextScanContext<'a> {
    text: &'a [u8],
    accessible_end: i64,
    point_charpos: i64,
    cursor_missing: bool,
}

impl<'a> BufferSourceInvisibleTextScanContext<'a> {
    pub(crate) fn new(
        text: &'a [u8],
        accessible_end: i64,
        point_charpos: i64,
        cursor_missing: bool,
    ) -> Self {
        Self {
            text,
            accessible_end,
            point_charpos,
            cursor_missing,
        }
    }

    pub(crate) fn consume_at_checkpoint<B: LayoutBufferView>(
        &self,
        buffer: &B,
        checkpoints: &mut InvisibleTextScanCheckpoint,
        position: &mut DisplaySourceTextPosition,
    ) -> BufferSourceInvisibleTextScanAction {
        if !checkpoints.should_check(position.charpos()) {
            return BufferSourceInvisibleTextScanAction::Unchecked;
        }

        let start_byte_idx = position.byte_idx();
        let start_charpos = position.charpos();
        let text_props = RustTextPropAccess::new(buffer);
        let (invisible, next_visible) = text_props.check_invisible(start_charpos);
        checkpoints.record_next_visible(next_visible);

        if !invisible.hidden() {
            return BufferSourceInvisibleTextScanAction::Visible { next_visible };
        }

        // GNU runs handle_display_prop BEFORE handle_invisible_prop, and a
        // REPLACING spec returns HANDLED_RETURN, so handle_stop never reaches
        // the invisible handler at this position: the display string or image
        // wins and the text it covers is replaced rather than hidden
        // (xdisp.c:1012-1021, :5974). The replacement consumes its own range,
        // and this checkpoint runs again at the position past it - where, if
        // the text there is still invisible, it hides from there.
        //
        // Asked only on the hidden branch: when the text is visible the answer
        // cannot change the outcome, and this keeps the check off the path
        // every ordinary character takes.
        if text_props.replacing_display_at(start_charpos) {
            return BufferSourceInvisibleTextScanAction::Visible { next_visible };
        }

        let skip_to = next_visible.min(self.accessible_end);
        let point_in_hidden_region = self.cursor_missing
            && self.point_charpos >= start_charpos
            && self.point_charpos < skip_to;
        position.skip_chars_until(
            crate::unicode::EmacsTextSlice::new(self.text, buffer.layout_text_storage()),
            skip_to,
        );

        // Count the buffer newlines crossed by this fold so display-line-numbers
        // advance past the hidden lines (GNU counts every buffer '\n', visible or
        // not). Half-open range [start_byte_idx, end): the '\n' that begins the
        // first visible line after the fold sits at `skip_to` and is NOT in the
        // range — it is counted by the following real line-break transition, so
        // the count is exact (no off-by-one). Counting 0x0A in a UTF-8 slice is
        // safe: 0x0A never appears as a continuation byte.
        let end_byte_idx = position.byte_idx();
        let hidden_newline_count = self
            .text
            .get(start_byte_idx..end_byte_idx)
            .map_or(0, |slice| slice.iter().filter(|&&b| b == b'\n').count());

        BufferSourceInvisibleTextScanAction::Hidden(BufferSourceInvisibleTextSkip::new(
            start_byte_idx,
            start_charpos,
            skip_to,
            next_visible,
            point_in_hidden_region,
            invisible.ellipsis(),
            hidden_newline_count,
        ))
    }

    /// Whether the checkpoint would commit an invisible-text skip at this
    /// position.  This read-only classification exists so an anchored producer
    /// insertion can be rendered first without mutating either the checkpoint
    /// or source progress.
    fn will_skip_at_checkpoint<B: LayoutBufferView>(
        &self,
        buffer: &B,
        checkpoints: &InvisibleTextScanCheckpoint,
        position: DisplaySourceTextPosition,
    ) -> bool {
        if !checkpoints.should_check(position.charpos()) {
            return false;
        }
        let text_props = RustTextPropAccess::new(buffer);
        let (invisible, _) = text_props.check_invisible(position.charpos());
        invisible.preserves_boundary_overlay_strings()
            && !text_props.replacing_display_at(position.charpos())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BufferSourceSelectiveDisplayLineTailAction {
    Exhausted,
    LineBreak { charpos: i64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferSourceSelectiveDisplayLineTailMarker;

impl BufferSourceSelectiveDisplayLineTailMarker {
    pub(crate) fn ellipsis_append_request(
        self,
        position: DisplayRowPosition,
        ellipsis_text: Option<&str>,
    ) -> SyntheticTextAppendRequest {
        SyntheticTextAppendRequest::active_marker_with_text(
            position,
            SyntheticTextMarker::SelectiveEllipsis,
            ellipsis_text,
        )
    }

    pub(crate) fn append_to_text_row_and_apply<'ctx, FS: crate::neovm_bridge::FaceServices>(
        self,
        render_context: BufferSyntheticTextRenderContext<'ctx>,
        row_geometry: &'ctx mut DisplayRowGeometryState,
        source_render: &mut TextRowSourceRenderState<'_, FS>,
        mut row_progress: DisplaySourceRowProgressState<'_>,
        ellipsis_text: Option<&str>,
    ) {
        let request = self.ellipsis_append_request(row_progress.row_position(), ellipsis_text);
        append_synthetic_request_to_text_row(
            render_context,
            row_geometry,
            source_render,
            &mut row_progress,
            request,
        );
    }
}

impl BufferSourceSelectiveDisplayLineTailAction {
    pub(crate) fn is_line_break(self) -> bool {
        matches!(self, Self::LineBreak { .. })
    }

    pub(crate) fn apply_hidden_line_break_row_state(
        self,
        row_geometry: &DisplayRowGeometryState,
        row_extend: &mut DisplayRowExtendState,
        box_face: &mut BoxFaceRowState,
        content_x: f32,
        x: &mut f32,
    ) {
        if self.is_line_break() {
            *x = content_x;
            row_extend.clear();
            box_face.continue_on_row(row_geometry.next_row_marker(), content_x);
        }
    }

    pub(crate) fn apply_after_hidden_line_break_transition(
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

    #[cfg(test)]
    pub(crate) fn charpos(self) -> Option<i64> {
        match self {
            Self::LineBreak { charpos } => Some(charpos),
            Self::Exhausted => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferSourceSelectiveDisplayHiddenLines {
    hidden_line_count: usize,
}

impl BufferSourceSelectiveDisplayHiddenLines {
    fn new(hidden_line_count: usize) -> Self {
        Self { hidden_line_count }
    }

    #[cfg(test)]
    pub(crate) fn hidden_line_count(self) -> usize {
        self.hidden_line_count
    }

    pub(crate) fn apply_to_line_numbers(self, line_numbers: &mut LineNumberRenderState) {
        for _ in 0..self.hidden_line_count {
            line_numbers.advance_hidden_line();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferSourceSelectiveDisplayContext<'a> {
    text: crate::unicode::EmacsTextSlice<'a>,
    selective_display: i32,
    tab_width: i32,
}

impl<'a> BufferSourceSelectiveDisplayContext<'a> {
    pub(crate) fn new(
        text: crate::unicode::EmacsTextSlice<'a>,
        selective_display: i32,
        tab_width: i32,
    ) -> Self {
        Self {
            text,
            selective_display,
            tab_width: tab_width.max(1),
        }
    }

    pub(crate) fn hides_carriage_return_tail(self, ch: char) -> bool {
        self.selective_display > 0 && ch == '\r'
    }

    pub(crate) fn carriage_return_tail_marker(
        self,
        ch: char,
    ) -> Option<BufferSourceSelectiveDisplayLineTailMarker> {
        self.hides_carriage_return_tail(ch)
            .then_some(BufferSourceSelectiveDisplayLineTailMarker)
    }

    pub(crate) fn hides_indented_lines_after_line_break(self, byte_idx: usize) -> bool {
        self.selective_display > 0
            && self.selective_display < i32::MAX
            && byte_idx < self.text.len()
    }

    pub(crate) fn skip_rest_of_line_after_carriage_return(
        self,
        position: &mut DisplaySourceTextPosition,
    ) -> BufferSourceSelectiveDisplayLineTailAction {
        // Callers invoke selective-display CR skipping while `position` still
        // points at the '\r' byte (before `item_render` advances `byte_idx`).
        // Consume '\r' and the rest of the line atomically so `byte_idx` and
        // `charpos` never desync (including at EOB with no trailing newline).
        debug_assert_eq!(
            self.text.get_byte(position.byte_idx()),
            Some(b'\r'),
            "selective-display CR skip must start at the '\\r' byte"
        );
        if position.consume_one_then_until_line_break(self.text) {
            return BufferSourceSelectiveDisplayLineTailAction::LineBreak {
                charpos: position.charpos(),
            };
        }

        BufferSourceSelectiveDisplayLineTailAction::Exhausted
    }

    pub(crate) fn skip_hidden_indented_lines_after_line_break(
        self,
        position: &mut DisplaySourceTextPosition,
    ) -> BufferSourceSelectiveDisplayHiddenLines {
        let mut hidden_line_count = 0;
        while position.byte_idx() < self.text.len() {
            if !self.indented_beyond_p(position.byte_idx()).unwrap_or(false) {
                break;
            }

            if self.skip_line(position) {
                hidden_line_count += 1;
            }
        }

        BufferSourceSelectiveDisplayHiddenLines::new(hidden_line_count)
    }

    pub(crate) fn apply_hidden_indented_lines_after_line_break(
        self,
        position: &mut DisplaySourceTextPosition,
        line_numbers: &mut LineNumberRenderState,
    ) -> BufferSourceSelectiveDisplayHiddenLines {
        if !self.hides_indented_lines_after_line_break(position.byte_idx()) {
            return BufferSourceSelectiveDisplayHiddenLines::new(0);
        }
        let hidden_lines = self.skip_hidden_indented_lines_after_line_break(position);
        hidden_lines.apply_to_line_numbers(line_numbers);
        hidden_lines
    }

    /// GNU `indented_beyond_p` (`src/indent.c:1097-1106`): blank lines inherit
    /// the indentation of the preceding non-empty line, and a line is hidden
    /// when `position_indentation >= selective_display`.
    fn indented_beyond_p(self, mut byte_idx: usize) -> Option<bool> {
        let bytes = self.text.as_bytes();
        if byte_idx >= bytes.len() {
            return None;
        }
        while byte_idx > 0 && bytes[byte_idx] == b'\n' {
            byte_idx -= 1;
            while byte_idx > 0 && bytes[byte_idx - 1] != b'\n' {
                byte_idx -= 1;
            }
        }
        let indent = self.indentation_columns_at(byte_idx)?;
        Some(indent >= self.selective_display)
    }

    fn indentation_columns_at(self, mut byte_idx: usize) -> Option<i32> {
        let bytes = self.text.as_bytes();
        if byte_idx >= bytes.len() {
            return None;
        }

        let mut indent = 0i32;
        while byte_idx < bytes.len() {
            match bytes[byte_idx] {
                b' ' => {
                    indent += 1;
                    byte_idx += 1;
                }
                b'\t' => {
                    indent = ((indent / self.tab_width) + 1) * self.tab_width;
                    byte_idx += 1;
                }
                _ => break,
            }
        }
        Some(indent)
    }

    fn skip_line(self, position: &mut DisplaySourceTextPosition) -> bool {
        position.consume_until_line_break(self.text)
    }
}

/// NOTE(cursor capture, buffer vs item renderer): the point->cursor-info
/// COMPUTATION is already shared — every capture site builds a
/// `CapturedCursorInfo` through `display_cursor.rs`
/// (`CapturedCursorPlacement::from_row_text_position` +
/// `CapturedCursorInfo::from_active_face_state`, first-capture-wins via
/// `capture_once`), and the ordinary main-character capture goes through the
/// one shared seam
/// `DisplaySourceTextCharPreparedAppend::capture_cursor_info_for_main_char_if_point`
/// (display_source_item_append.rs) from `buffer_source/char_render.rs`. The
/// capture wrappers that remain in this file — line break at point (below),
/// end-of-buffer, invisible-region, and hscroll-truncated text — are gates on
/// BUFFER-POINT cases that a Lisp-string row cannot have (a string has no
/// point), mirroring GNU `set_cursor_from_row` operating on buffer positions
/// only. They are deliberately NOT merged into the item renderer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BufferSourceLineBreakSourceAction {
    ch_start_byte_idx: usize,
    charpos: i64,
    next_charpos: i64,
    line_spacing: f32,
}

/// What ended a display row, from the point of view of "which buffer position
/// owns every screen column past the row's last glyph".
///
/// GNU asks this question once, in `find_row_edges` (src/xdisp.c:25246-25360),
/// whose comment enumerates the cases and gives each one a different
/// `row->maxpos`. Only two of them reach this seam, and naming them is what
/// stops a third from being added without answering the question:
///
/// * a real buffer newline, which draws no glyph and therefore needs a slot
///   published for it (`row->maxpos = eol_pos + 1`);
/// * a newline that came from a `display` string, where GNU takes the
///   `ends_in_newline_from_string_p` branch and derives the row's end from the
///   string's own glyphs instead -- and where this port's `next_charpos`
///   deliberately does not advance over a buffer character at all.
///
/// Measured against GNU Emacs 31.0.90 in an 80-column pty: a row ending at a
/// buffer newline maps every trailing column to that newline
/// ("abcdef\nghijkl\n", row 0 by x: 1 2 3 4 5 6 7 7 7 ...), while a row that
/// ends by CONTINUATION or by TRUNCATION maps each of its columns to a
/// distinct position and repeats none -- so those rows correctly reach neither
/// arm of this enum.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DisplayRowEnd {
    /// The row ends at a newline that is in the buffer and on screen.
    BufferNewline { cell: DisplayRowTerminatorCell },
    /// The row ends where a `display` string's own newline ended the display
    /// line, consuming no buffer character.
    DisplayStringNewline {
        cell: Option<DisplayRowTerminatorCell>,
        string_pos: Option<crate::window_output::DisplayStringGlyphPos>,
    },
}

pub(crate) struct BufferSourceLineBreakRenderRequest<'a> {
    source_char: DisplaySourceStepChar,
    context: BufferSourceLineBreakRenderContext<'a>,
    box_vertical_edges: neomacs_display_protocol::face::BoxVerticalEdges,
    line_spacing: crate::display_item::DisplayLineSpacingPolicy,
    line_height: crate::display_item::DisplayLineHeightPolicy,
    display_string_line_break: Option<DisplayReplacementStringLineBreak>,
    string_newline_row_end: bool,
    next_row_start_charpos: Option<i64>,
}

#[derive(Clone, Copy)]
pub(crate) struct BufferSourceLineBreakRenderContext<'a> {
    text: &'a [u8],
    text_start_byte: usize,
    selective_display: i32,
    tab_width: i32,
    active_face_state: &'a DisplayRowActiveFaceState,
    point_charpos: i64,
    char_h: f32,
    extra_line_spacing: f32,
    content_x: f32,
    has_prefix: bool,
    row_geometry_defaults: DisplayRowGeometryDefaults,
    display_text_row_base: usize,
    max_rows: usize,
    row_limit: DisplayRowLimit,
    append_surface: &'a DisplayRowAppendSurface,
    frame_background: Color,
    fill_column_indicator: i32,
    fill_column_indicator_char: char,
    /// Default-face character advance, the unit GNU locates the
    /// fill-column indicator column in (`fill_column_indicator_column` uses
    /// `default_face->font->average_width`, src/xdisp.c:24540-24546).
    default_char_width: f32,
}

impl<'a> BufferSourceLineBreakRenderContext<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        text: &'a [u8],
        text_start_byte: usize,
        selective_display: i32,
        tab_width: i32,
        active_face_state: &'a DisplayRowActiveFaceState,
        point_charpos: i64,
        char_h: f32,
        extra_line_spacing: f32,
        content_x: f32,
        has_prefix: bool,
        row_geometry_defaults: DisplayRowGeometryDefaults,
        display_text_row_base: usize,
        max_rows: usize,
        row_limit: DisplayRowLimit,
        append_surface: &'a DisplayRowAppendSurface,
        frame_background: Color,
        fill_column_indicator: i32,
        fill_column_indicator_char: char,
        default_char_width: f32,
    ) -> Self {
        Self {
            text,
            text_start_byte,
            selective_display,
            tab_width,
            active_face_state,
            point_charpos,
            char_h,
            extra_line_spacing,
            content_x,
            has_prefix,
            row_geometry_defaults,
            display_text_row_base,
            max_rows,
            row_limit,
            append_surface,
            frame_background,
            fill_column_indicator,
            fill_column_indicator_char,
            default_char_width,
        }
    }
}

impl<'a> BufferSourceLineBreakRenderRequest<'a> {
    pub(crate) fn new(
        source_char: DisplaySourceStepChar,
        context: BufferSourceLineBreakRenderContext<'a>,
    ) -> Self {
        debug_assert_eq!(source_char.ch(), '\n');
        Self {
            source_char,
            context,
            box_vertical_edges: neomacs_display_protocol::face::BoxVerticalEdges::Neither,
            line_spacing: crate::display_item::DisplayLineSpacingPolicy::Inherit,
            line_height: crate::display_item::DisplayLineHeightPolicy::Default,
            display_string_line_break: None,
            string_newline_row_end: false,
            next_row_start_charpos: None,
        }
    }

    pub(crate) fn with_box_vertical_edges(
        mut self,
        edges: neomacs_display_protocol::face::BoxVerticalEdges,
    ) -> Self {
        self.box_vertical_edges = edges;
        self
    }

    pub(crate) fn with_line_spacing(
        mut self,
        line_spacing: crate::display_item::DisplayLineSpacingPolicy,
    ) -> Self {
        self.line_spacing = line_spacing;
        self
    }

    pub(crate) fn with_line_height(
        mut self,
        policy: crate::display_item::DisplayLineHeightPolicy,
    ) -> Self {
        self.line_height = policy;
        self
    }

    pub(crate) fn with_display_string_line_break(
        mut self,
        line_break: DisplayReplacementStringLineBreak,
    ) -> Self {
        self.display_string_line_break = Some(line_break);
        self
    }

    /// Record that this row break comes from a newline inside a Lisp string
    /// (GNU `row->ends_in_newline_from_string_p`, `src/xdisp.c:26543`) and,
    /// when that newline exhausts the display property, open the following row
    /// at the post-replacement buffer charpos instead of the covered charpos.
    pub(crate) fn with_string_newline_row_end(mut self, next_row_start: Option<i64>) -> Self {
        self.string_newline_row_end = true;
        self.next_row_start_charpos = next_row_start;
        self
    }

    /// Resolve source-newline font geometry and line-end effects before
    /// advancing the row transition, including intercepted display newlines.
    pub(crate) fn render_and_apply<B: LayoutBufferView, FS: crate::neovm_bridge::FaceServices>(
        self,
        source_walk: &mut BufferSourceWalk<'_, B>,
        buffer: &B,
        state: BufferSourceLoopMutableState<'_, '_, '_, FS>,
    ) -> DisplayRowTransitionContinuation {
        let BufferSourceLoopMutableState {
            mut progress,
            cursor_info,
            row_build,
            mut row_carryover,
            source_render,
            row_source_start,
            row_y_positions,
            face_ids,
            ..
        } = state;
        let mut source_render = source_render;
        let context = self.context;

        // The frame default is a fallback, not a minimum for a small font.
        // Share this decision with worker-prepared rows; ordinary default-font
        // rows keep their accumulated geometry without scanning glyphs.
        let defaults = context.row_geometry_defaults;
        let face = context.active_face_state.metrics();
        let resolved_height = if source_render
            .measurement_mode()
            .uses_concrete_font_geometry()
            && crate::display_row::metrics::newline_requires_height_resolution(
                self.line_height,
                (face.row_height(), face.ascent()),
                (defaults.height, defaults.ascent),
            ) {
            let fallback =
                crate::display_row::metrics::DisplayRowFallbackMetrics::from_default_face_extents(
                    context.default_char_width,
                    defaults.height,
                    defaults.ascent,
                );
            let content = source_render.current_row_visible_content_metrics(face_ids, fallback);
            let metrics = crate::display_row::metrics::resolve_line_height(
                self.line_height,
                (content.height_px(), content.ascent_px()),
                (face.row_height(), face.ascent()),
                (defaults.height, defaults.ascent),
            );
            row_build
                .row_geometry
                .replace_current_row_metrics(metrics.height, metrics.ascent);
            Some(metrics)
        } else {
            if source_render
                .measurement_mode()
                .uses_concrete_font_geometry()
            {
                // A default-font newline still contributes its own font height
                // to the row (matching GNU `produce_glyphs` for '\n'), so a
                // short `(space :height (1))` followed by a plain newline
                // expands to the newline's line height.
                row_build
                    .row_geometry
                    .include_glyph_vertical_metrics(face.row_height(), face.ascent());
            }
            None
        };
        let line_break_action = BufferSourceLineBreakSourceAction::for_source_step_newline(
            self.source_char,
            context.char_h,
            context.extra_line_spacing,
            if self.line_height == crate::display_item::DisplayLineHeightPolicy::ContentOnly {
                crate::display_item::DisplayLineSpacingPolicy::Pixels(0.0)
            } else {
                self.line_spacing
            },
        );
        // Strings anchored at the newline position are emitted by the producer's
        // element arm before this line-break step runs (P4.6), in the same order
        // this call used to produce them.
        let row_position = progress.row_position();
        line_break_action.capture_cursor_if_point(
            cursor_info,
            context.active_face_state,
            row_build.row_geometry,
            context.point_charpos,
            row_position.x_px(),
            row_position.col(),
        );
        // GNU order at a real newline (xdisp.c:26525-26533), decided by the
        // shared line-end seam: trailing-whitespace highlight first (a real
        // line end, so the run IS trailing, and it must precede the fills
        // that would otherwise be swept up and painted red past end-of-line),
        // then append_space_for_newline -- the appended glyph keeps the
        // newline's face on a terminal frame, or becomes the fill-column
        // indicator when the pen is exactly at the indicator column -- then
        // the indicator / `:extend` fill from the advanced pen.
        {
            let metrics = self
                .display_string_line_break
                .map(DisplayReplacementStringLineBreak::metrics)
                .unwrap_or_else(|| context.active_face_state.metrics());
            let line_end_ctx = LineEndContext {
                newline_face_id: context.active_face_state.face_id(),
                measurement_mode: source_render.measurement_mode(),
                pen_x: progress.row_progress().x(),
                pen_col: progress.row_progress().col() as i64,
                right_edge_x: context.append_surface.line_end_fill_right_edge(),
                char_width: metrics.char_width(),
                indicator: (context.fill_column_indicator >= 0).then_some(LineEndIndicator {
                    col: context.fill_column_indicator,
                    ch: context.fill_column_indicator_char,
                }),
                // Handed over unfiltered: the frame-background visibility skip
                // is GNU's FRAME_WINDOW_P-guarded one (xdisp.c:24388) and now
                // belongs to line_end::extend_fill_runs, which never applies it
                // to a terminal row.
                extend: row_build
                    .row_extend
                    .value_on(row_build.row_geometry)
                    .copied()
                    .map(|face| LineEndExtend {
                        bg: face.background(),
                        face_id: face.face_id(),
                    }),
                frame_background: context.frame_background,
                trailing_whitespace_enabled: row_carryover.trailing_whitespace.is_enabled(),
                box_vertical_edges: self.box_vertical_edges,
                box_run_membership: self
                    .display_string_line_break
                    .map(DisplayReplacementStringLineBreak::box_run_membership)
                    .unwrap_or_else(|| {
                        neomacs_display_protocol::face::BoxRunMembership::from_boxed(
                            context.active_face_state.resolved_face().box_type > 0,
                        )
                    }),
            };
            let line_end_geometry = LineEndFillGeometry {
                content_x: context.content_x,
                height_px: resolved_height
                    .as_ref()
                    .map_or(metrics.row_height(), |height| height.newline_height),
                ascent_px: resolved_height
                    .as_ref()
                    .map_or(metrics.ascent(), |height| height.newline_ascent),
                fill_char_width: metrics.char_width(),
                indicator_char_width: context.default_char_width,
            };
            source_render.render_line_end(&line_end_ctx, line_end_geometry, face_ids, &|from| {
                crate::display_row::trailing_whitespace::buffer_trailing_whitespace_p(
                    buffer,
                    context.point_charpos,
                    from,
                )
            });
        }
        // The row ends at a real buffer newline, so it owns the columns past
        // its last glyph. The cell is the one GNU's `append_space_for_newline`
        // would have appended, which is the face active at the line end.
        let terminator_cell = {
            let metrics = context.active_face_state.metrics();
            DisplayRowTerminatorCell::new(
                metrics.char_width(),
                resolved_height
                    .as_ref()
                    .map_or(metrics.row_height(), |height| height.newline_height),
            )
            .with_ascent(
                resolved_height
                    .as_ref()
                    .map_or(metrics.ascent(), |height| height.newline_ascent),
            )
        };
        line_break_action.apply_before_row_transition(
            row_build.row_geometry,
            row_carryover.trailing_whitespace,
            row_build.row_extend,
            row_build.box_face,
            source_render.output_emitter(),
            DisplayRowEnd::BufferNewline {
                cell: terminator_cell,
            },
            context.content_x,
            &mut progress,
        );

        // GNU `set_iterator_to_next` (`src/xdisp.c:8904-8909`) calls
        // `reseat_at_next_visible_line_start` (`src/xdisp.c:7913-7934`) to skip
        // lines hidden by `selective-display > 0` BEFORE `display_line` opens
        // the next row (`row->start = it->start`, `src/xdisp.c:25875`). Run the
        // skip here so the new row's `begin.start_charpos` / `walk_start` and
        // `row_source_start` start at the next visible line (or ZV), never at
        // the hidden indented line, while text-property invisibility and empty
        // `'display ""` at BOL remain part of the new row.
        if !self.string_newline_row_end {
            source_walk
                .consume_hidden_indented_lines_after_line_break(
                    BufferSourceSelectiveDisplayContext::new(
                        crate::unicode::EmacsTextSlice::new(
                            context.text,
                            buffer.layout_text_storage(),
                        ),
                        context.selective_display,
                        context.tab_width,
                    ),
                    progress.source_position(),
                    row_carryover.line_numbers,
                )
                .apply_to_progress(&mut progress);
        }
        let synced_charpos = buffer
            .layout_emacs_byte_pos_to_char_pos(EmacsBytePos::new(
                context.text_start_byte + progress.source_position().byte_idx(),
            ))
            .get() as i64;
        let line_break_transition = DisplayRowLineBreakTransitionPlan::line_break();
        if self.string_newline_row_end {
            source_render.mark_text_row_ends_in_newline_from_string();
        } else {
            // A real buffer newline closes the row at its own 0-based charpos
            // (`next_buffer_row_start() == end_charpos + 1`, one before GNU's
            // post-advance `row->end = it->current` at `src/xdisp.c:26736`),
            // even when trailing zero-width items (such as an empty
            // display-table vector `[]` for `\r`, zero-width glyphless chars,
            // or empty `'display ""` spans) emitted no buffer-sourced glyph.
            source_render
                .advance_current_row_source_end(self.source_char.start_charpos().max(0) as usize);
        }
        let next_row_start = self.next_row_start_charpos.unwrap_or(synced_charpos);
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
        .emit_line_break_then_row_start(
            line_break_transition,
            LayoutCharPos0::new(next_row_start),
            progress.row_position(),
            line_break_action.line_spacing(),
            row_carryover.render_state(context.has_prefix),
            progress.row_progress_mut().col_mut(),
        );

        let mut synced_source_position = progress.source_position();
        let continuation = line_break_action.apply_after_line_break_row_transition(
            row_transition,
            synced_charpos,
            &mut synced_source_position,
            row_source_start,
            row_build.row_geometry,
            row_build.row_extend,
            context.active_face_state,
            row_build.box_face,
            context.content_x,
        );
        source_walk
            .source_position_update(synced_source_position)
            .apply_to_progress(&mut progress);
        if continuation.should_break() {
            return continuation;
        }
        // Preserve query-only short-circuiting. A normal walk asks for this
        // proof only at a prepared earlier frontier, before any next-row work.
        use crate::incremental_layout::edit_sync::{
            EditSyncRowIndex, EditSyncWindowY, RestartInterest,
        };
        use crate::window_output::RestartSyncDecision;
        let next = LayoutCharPos0::new(progress.charpos());
        let query_restarts = source_render.output_emitter().collects_query_restarts();
        let edit_restart = source_render.output_emitter().restart_sync_interest(next);
        let candidate = match edit_restart {
            RestartInterest::NotApplicable => false,
            RestartInterest::Candidate => true,
        };
        if (query_restarts || candidate)
            && let Ok(proof) = CanonicalSourceLineRestart::certify(
                &self,
                source_walk,
                next,
                row_carryover.line_numbers,
                row_build.box_face,
                row_build.min_width,
            )
        {
            if query_restarts {
                source_render.output_emitter().note_query_restart(
                    layout_i64_char_pos_to_lisp_char_pos(proof.source_position().get()),
                );
            }
            if candidate {
                let stopped = source_render.output_render().with_output_target_parts(
                    |mut output, emitter, _| {
                        let Some(window_y) = EditSyncWindowY::new(
                            row_build.row_geometry.y()
                                - output.builder().current_window_pixel_bounds().y,
                        ) else {
                            return RestartSyncDecision::Continue;
                        };
                        let restart = SourceLineRestart::new(
                            proof,
                            EditSyncRowIndex::new(emitter.current_display_text_row_index()),
                            window_y,
                        );
                        emitter.try_restart_sync(restart, output)
                    },
                );
                match stopped {
                    RestartSyncDecision::Continue => {}
                    RestartSyncDecision::Stopped => {
                        return DisplayRowTransitionContinuation::Exhausted;
                    }
                }
            }
        }
        DisplayRowTransitionContinuation::Continue
    }

    /// Terminate the current display row because a `display` string ended a
    /// display line with a newline. Unlike `render_and_apply`, this consumes NO
    /// buffer character: the buffer position (already advanced past the covered
    /// region by the replacement) is unchanged, so the following buffer text —
    /// including a bare trailing newline that must still produce its own blank
    /// row — starts on the freshly opened row. Mirrors GNU xdisp.c, where a
    /// display line "ends in a newline from a display string" and the buffer
    /// text after the display property resumes on the next glyph row.
    pub(crate) fn render_display_string_break_and_apply<
        B: LayoutBufferView,
        FS: crate::neovm_bridge::FaceServices,
    >(
        self,
        source_walk: &mut BufferSourceWalk<'_, B>,
        buffer: &B,
        state: BufferSourceLoopMutableState<'_, '_, '_, FS>,
        line_break_transition: DisplayRowLineBreakTransitionPlan,
    ) -> DisplayRowTransitionContinuation {
        let BufferSourceLoopMutableState {
            mut progress,
            row_build,
            mut row_carryover,
            source_render,
            row_source_start,
            row_y_positions,
            face_ids,
            ..
        } = state;
        let mut source_render = source_render;
        let context = self.context;

        let line_break_action = BufferSourceLineBreakSourceAction::for_display_string_newline(
            progress.charpos(),
            progress.source_position().byte_idx(),
            self.display_string_line_break
                .map(|line_break| line_break.line_spacing(context.extra_line_spacing))
                .unwrap_or(context.extra_line_spacing),
        );

        {
            let metrics = self
                .display_string_line_break
                .map(DisplayReplacementStringLineBreak::metrics)
                .unwrap_or_else(|| context.active_face_state.metrics());
            // A pushed-string newline takes the same GNU line-end path as a
            // buffer newline: append_space_for_newline, optional fill-column
            // indicator, then extend_face_to_end_of_line. Only its semantic
            // face/source position differs from the buffer walk.
            let (newline_face_id, extend) = self.display_string_line_break.map_or_else(
                || {
                    (
                        context.active_face_state.face_id(),
                        row_build
                            .row_extend
                            .value_on(row_build.row_geometry)
                            .copied()
                            .map(|face| LineEndExtend {
                                bg: face.background(),
                                face_id: face.face_id(),
                            }),
                    )
                },
                |face| {
                    (
                        face.face_id(),
                        face.extend_face().map(|face| LineEndExtend {
                            bg: face.background(),
                            face_id: face.face_id(),
                        }),
                    )
                },
            );
            let line_end_ctx = LineEndContext {
                newline_face_id,
                measurement_mode: source_render.measurement_mode(),
                pen_x: progress.row_progress().x(),
                pen_col: progress.row_progress().col() as i64,
                right_edge_x: context.append_surface.line_end_fill_right_edge(),
                char_width: metrics.char_width(),
                indicator: (context.fill_column_indicator >= 0).then_some(LineEndIndicator {
                    col: context.fill_column_indicator,
                    ch: context.fill_column_indicator_char,
                }),
                extend,
                frame_background: context.frame_background,
                trailing_whitespace_enabled: row_carryover.trailing_whitespace.is_enabled(),
                box_vertical_edges: self
                    .display_string_line_break
                    .map(DisplayReplacementStringLineBreak::box_vertical_edges)
                    .unwrap_or(self.box_vertical_edges),
                box_run_membership: self
                    .display_string_line_break
                    .map(DisplayReplacementStringLineBreak::box_run_membership)
                    .unwrap_or_else(|| {
                        neomacs_display_protocol::face::BoxRunMembership::from_boxed(
                            context.active_face_state.resolved_face().box_type > 0,
                        )
                    }),
            };
            source_render.render_line_end(
                &line_end_ctx,
                LineEndFillGeometry {
                    content_x: context.content_x,
                    height_px: metrics.row_height(),
                    ascent_px: metrics.ascent(),
                    fill_char_width: metrics.char_width(),
                    indicator_char_width: context.default_char_width,
                },
                face_ids,
                &|from| {
                    crate::display_row::trailing_whitespace::buffer_trailing_whitespace_p(
                        buffer,
                        context.point_charpos,
                        from,
                    )
                },
            );
        }
        let display_string_pos = self
            .display_string_line_break
            .and_then(DisplayReplacementStringLineBreak::display_string_pos);
        let display_string_cell = display_string_pos.map(|_| {
            let metrics = self
                .display_string_line_break
                .map(DisplayReplacementStringLineBreak::metrics)
                .unwrap_or_else(|| context.active_face_state.metrics());
            DisplayRowTerminatorCell::new(metrics.char_width(), metrics.row_height())
                .with_ascent(metrics.ascent())
        });
        line_break_action.apply_before_row_transition(
            row_build.row_geometry,
            row_carryover.trailing_whitespace,
            row_build.row_extend,
            row_build.box_face,
            source_render.output_emitter(),
            DisplayRowEnd::DisplayStringNewline {
                cell: display_string_cell,
                string_pos: display_string_pos,
            },
            context.content_x,
            &mut progress,
        );

        if self.string_newline_row_end {
            source_render.mark_text_row_ends_in_newline_from_string();
        }
        let next_row_start = self.next_row_start_charpos.unwrap_or(progress.charpos());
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
        .emit_line_break_then_row_start(
            line_break_transition,
            LayoutCharPos0::new(next_row_start),
            progress.row_position(),
            line_break_action.line_spacing(),
            row_carryover.render_state(context.has_prefix),
            progress.row_progress_mut().col_mut(),
        );

        let synced_charpos = buffer
            .layout_emacs_byte_pos_to_char_pos(EmacsBytePos::new(
                context.text_start_byte + progress.source_position().byte_idx(),
            ))
            .get() as i64;
        let mut synced_source_position = progress.source_position();
        let continuation = line_break_action.apply_after_line_break_row_transition(
            row_transition,
            synced_charpos,
            &mut synced_source_position,
            row_source_start,
            row_build.row_geometry,
            row_build.row_extend,
            context.active_face_state,
            row_build.box_face,
            context.content_x,
        );
        source_walk
            .source_position_update(synced_source_position)
            .apply_to_progress(&mut progress);
        continuation
    }
}

impl BufferSourceLineBreakSourceAction {
    pub(crate) fn for_newline(
        charpos: i64,
        ch_start_byte_idx: usize,
        char_h: f32,
        extra_line_spacing: f32,
        line_spacing: crate::display_item::DisplayLineSpacingPolicy,
    ) -> Self {
        let line_spacing = line_spacing.resolve(char_h, extra_line_spacing);
        Self {
            ch_start_byte_idx,
            charpos,
            next_charpos: charpos + 1,
            line_spacing,
        }
    }

    pub(crate) fn for_source_step_newline(
        source_char: DisplaySourceStepChar,
        char_h: f32,
        extra_line_spacing: f32,
        line_spacing: crate::display_item::DisplayLineSpacingPolicy,
    ) -> Self {
        Self::for_newline(
            source_char.start_charpos(),
            source_char.start_byte_idx(),
            char_h,
            extra_line_spacing,
            line_spacing,
        )
    }

    /// A row break produced by a newline embedded in a `display` string, which
    /// consumes NO buffer character: unlike a buffer newline, `next_charpos`
    /// stays at `charpos` so the following buffer text keeps its position (GNU
    /// xdisp.c `display_line` ends the row on a display-string '\n' without
    /// advancing over a buffer char).
    pub(crate) fn for_display_string_newline(
        charpos: i64,
        ch_start_byte_idx: usize,
        line_spacing: f32,
    ) -> Self {
        Self {
            ch_start_byte_idx,
            charpos,
            next_charpos: charpos,
            line_spacing,
        }
    }

    pub(crate) fn point_matches(self, point_charpos: i64) -> bool {
        point_charpos == self.charpos
    }

    pub(crate) fn next_charpos(self) -> i64 {
        self.next_charpos
    }

    pub(crate) fn line_spacing(self) -> f32 {
        self.line_spacing
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_before_row_transition(
        self,
        row_geometry: &DisplayRowGeometryState,
        trailing_whitespace: &mut TrailingWhitespaceRenderState,
        row_extend: &mut DisplayRowExtendState,
        box_face: &mut BoxFaceRowState,
        output_emitter: &mut WindowOutputEmitter,
        row_end: DisplayRowEnd,
        content_x: f32,
        progress: &mut DisplaySourceProgressState<'_>,
    ) {
        progress.reset_physical_line_tabs();
        trailing_whitespace.reset_after_row_transition();
        row_extend.clear();
        box_face.continue_on_row(row_geometry.current_row_marker(), content_x);
        progress.set_charpos(self.next_charpos());
        *progress.row_progress_mut().x_mut() = content_x;
        // The newline's source position is zero-based in BOTH cases. A buffer
        // newline advances the source; a display-string newline does not.
        // Converting the post-step cursor as though it were already one-based
        // manufactured position 0 for a replacement at the buffer beginning.
        let row_end_pos = layout_i64_char_pos_to_lisp_char_pos(self.charpos);
        match row_end {
            DisplayRowEnd::BufferNewline { cell } => {
                output_emitter.note_row_terminator(DisplayRowTerminator::new(row_end_pos, cell))
            }
            DisplayRowEnd::DisplayStringNewline { cell, string_pos } => {
                output_emitter.note_display_string_row_end(row_end_pos, cell, string_pos)
            }
        }
    }

    pub(crate) fn apply_after_row_transition(
        self,
        row_geometry: &DisplayRowGeometryState,
        box_face: &mut BoxFaceRowState,
        content_x: f32,
    ) {
        box_face.continue_on_row(row_geometry.current_row_marker(), content_x);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_after_line_break_row_transition(
        self,
        row_transition: DisplayTextRowTransition,
        synced_charpos: i64,
        position: &mut DisplaySourceTextPosition,
        row_source_start: &mut DisplayRowSourceStart,
        row_geometry: &DisplayRowGeometryState,
        row_extend: &mut DisplayRowExtendState,
        active_face_state: &DisplayRowActiveFaceState,
        box_face: &mut BoxFaceRowState,
        content_x: f32,
    ) -> DisplayRowTransitionContinuation {
        if row_transition.is_exhausted() {
            return DisplayRowTransitionContinuation::Exhausted;
        }
        sync_position_after_row_transition(synced_charpos, position, row_source_start);
        sync_row_extend_to_active_face(row_extend, row_geometry, active_face_state);
        self.apply_after_row_transition(row_geometry, box_face, content_x);
        DisplayRowTransitionContinuation::Continue
    }

    pub(crate) fn cursor_info(
        self,
        active_face_state: &DisplayRowActiveFaceState,
        row_geometry: &DisplayRowGeometryState,
        x: f32,
        col: usize,
    ) -> CapturedCursorInfo {
        // append_space_for_newline gives the synthetic glyph the accumulated
        // row extents. Resolve after finalization, when spacing is also known.
        CapturedCursorInfo {
            vertical_source: crate::display_cursor::CursorVerticalSource::SyntheticNewline,
            ..CapturedCursorInfo::from_active_face_state(
                active_face_state,
                CapturedCursorPlacement::from_row_text_position(
                    row_geometry.text_position(x, self.ch_start_byte_idx, col),
                    CapturedCursorSlotWidth::FaceChar,
                    false,
                ),
            )
        }
    }

    pub(crate) fn capture_cursor_if_point(
        self,
        target: &mut CursorCaptureState,
        active_face_state: &DisplayRowActiveFaceState,
        row_geometry: &DisplayRowGeometryState,
        point_charpos: i64,
        x: f32,
        col: usize,
    ) {
        let captures = if self.consumes_buffer_newline() {
            // A buffer newline's glyph is the last glyph of point's row, so
            // it is the `glyph_after' for point on an empty display vector
            // earlier in that row: GNU `set_cursor_from_row' looks for it
            // only among the row's own glyphs (src/xdisp.c, Step 1).
            target.should_capture_visible_glyph_at(self.charpos, point_charpos)
        } else {
            target.is_missing() && self.point_matches(point_charpos)
        };
        if !captures {
            return;
        }
        capture_cursor_approximation(
            target,
            self.cursor_info(active_face_state, row_geometry, x, col),
        );
    }

    /// Whether this break is a buffer newline rather than one inside a
    /// `display` string, which consumes no buffer character.
    fn consumes_buffer_newline(self) -> bool {
        self.next_charpos > self.charpos
    }
}

pub(crate) fn append_synthetic_request_to_text_row<'ctx, FS: crate::neovm_bridge::FaceServices>(
    render_context: BufferSyntheticTextRenderContext<'ctx>,
    row_geometry: &'ctx mut DisplayRowGeometryState,
    source_render: &mut TextRowSourceRenderState<'_, FS>,
    row_progress: &mut DisplaySourceRowProgressState<'_>,
    request: SyntheticTextAppendRequest,
) {
    // `render_request_to_text_row` consumes its context. Clone so the fold
    // below can still see the face attempt. GNU `gui_produce_glyphs`
    // (`src/xdisp.c:34356`) maxes every produced glyph, including a
    // selective-display ellipsis and the hscroll `$`. Those markers are
    // appended after earlier glyphs have replaced the frame seed, and finish
    // publishes this geometry. Without the fold a taller default-face marker
    // is dropped.
    let Some(progress) =
        render_context
            .clone()
            .render_request_to_text_row(source_render, row_geometry, request)
    else {
        return;
    };
    render_context.fold_visible_glyph_extents_into_row(source_render, row_geometry);
    row_progress.apply_position(progress.end());
}

pub(crate) fn append_hscroll_truncation_marker_to_text_row<
    'ctx,
    FS: crate::neovm_bridge::FaceServices,
>(
    render_context: BufferSyntheticTextRenderContext<'ctx>,
    row_geometry: &'ctx mut DisplayRowGeometryState,
    source_render: &mut TextRowSourceRenderState<'_, FS>,
    row_progress: &mut DisplaySourceRowProgressState<'_>,
    content_x: f32,
) {
    let request = render_context.hscroll_truncation_request(source_render, content_x);
    append_synthetic_request_to_text_row(
        render_context,
        row_geometry,
        source_render,
        row_progress,
        request,
    );
    source_render.mark_current_text_row_truncated_left();
}

#[cfg(test)]
#[path = "tests/hscroll_jump_test.rs"]
mod hscroll_jump_tests;
