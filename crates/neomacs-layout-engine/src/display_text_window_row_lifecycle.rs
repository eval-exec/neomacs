//! Text window row lifecycle and append surface construction.
//!
//! This module holds helpers that translate text-window geometry and chrome
//! reservation policy into a generic `DisplayRowAppendSurface`, then install
//! rendered rows, cursor effects, retry metadata, and final window snapshots.

use crate::display_row::append_context::{
    DisplayRowAppendArea, DisplayRowAppendSurface, DisplayRowLineWrap, RightEdgeMarkerColumn,
};
use crate::display_row::builder::DisplayTabPolicy;
use crate::display_row::geometry::{
    DisplayRowFlags, DisplayRowGeometryState, DisplayRowLimit, DisplayRowYPositions,
};
use crate::display_row::source_render::TextRowOutputRenderState;
use crate::display_row::special_glyphs::{
    TextWindowRightEdgeMarkers, TextWindowTerminalRightBorder, WindowMarginColumns,
    install_text_window_terminal_right_border,
};
use crate::display_row::walk_state::{
    DisplayRowSourceStart, TallPointRowScrollContext, TallPointRowScrollTarget,
    next_window_start_for_partially_visible_point_row,
    next_window_start_for_point_line_continuation,
    next_window_start_for_tall_partially_visible_point_row, next_window_start_from_visible_rows,
    row_next_window_start_charpos, scrollable_row_count,
};
use crate::display_status_line::ChromeRowRenderServices;
use crate::neovm_bridge::{ForwardScrollMeasurement, LayoutBufferView, RustBufferAccess};
use crate::scroll_policy::{
    ForwardScroll, LineText, PartiallyVisiblePointRow, ScrollPolicy, count_lines_bounded,
    last_usable_row, line_start_above, line_start_below,
};
use crate::types::{LineWrapMode, WindowParams};
use crate::viewport_resolution::{
    ForwardViewportMeasurement, ViewportAttemptStart, ViewportDecision,
};
use crate::window_output::{
    DisplayTextRowBegin, TextWindowBegin, TextWindowBodyOutputInstall, TextWindowCursorEffects,
    TextWindowOutputTarget, TextWindowPendingRowFinish, TextWindowRedisplayPositions,
    WindowOutputEmitter, begin_text_window_output_and_row, close_text_window_output,
    finish_pending_text_window_row, install_text_window_body_output,
    install_text_window_cursor_effects,
};
use neomacs_display_protocol::effect_config::EffectsConfig;
use neomacs_display_protocol::types::FaceId;
use neovm_core::buffer::LispCharPos1;
use neovm_core::emacs_core::Context;
use neovm_core::window::ScrollMargin;
use neovm_core::window::{
    DisplayRowSnapshot, FrameId, PresentedWindowRegions, WindowDisplaySnapshot, WindowId,
    geometry::CellOrigin,
};

use crate::coords::layout_i64_char_pos_to_lisp_char_pos;
use crate::display_cursor::{
    CapturedTextWindowCursorPublishContext, CapturedTextWindowCursorPublishOutcome,
    CursorCaptureState, VisualTextWindowCursorPublishContext, VisualTextWindowCursorPublishSummary,
};
use crate::display_face_policy::WindowBlankFaces;

/// Columns at the terminal right edge that body text must not consume.
///
/// Keeping the combinations as an enum makes the layout budget exhaustive:
/// adding a marker or border cannot silently leave its width out of the text
/// extent.  GNU applies the same policy by subtracting the continuation glyph
/// width from `last_visible_x` before producing body glyphs (`init_iterator`,
/// xdisp.c), and then separately reserving a non-rightmost TTY border.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextWindowRightEdgeReservation {
    None,
    EdgeMarker,
    TerminalBorder,
    EdgeMarkerAndTerminalBorder,
}

impl TextWindowRightEdgeReservation {
    const fn for_columns(reserve_edge_marker: bool, reserve_terminal_border: bool) -> Self {
        match (reserve_edge_marker, reserve_terminal_border) {
            (false, false) => Self::None,
            (true, false) => Self::EdgeMarker,
            (false, true) => Self::TerminalBorder,
            (true, true) => Self::EdgeMarkerAndTerminalBorder,
        }
    }

    const fn column_count(self) -> usize {
        match self {
            Self::None => 0,
            Self::EdgeMarker | Self::TerminalBorder => 1,
            Self::EdgeMarkerAndTerminalBorder => 2,
        }
    }

    /// Does the reservation cover the vertical border glyph's column?
    ///
    /// GNU leaves room for that glyph on a terminal frame by subtracting one
    /// column from `it->last_visible_x` for every window that is not the
    /// rightmost (`!FRAME_WINDOW_P (f) && !WINDOW_RIGHTMOST_P (w)`,
    /// src/xdisp.c:3524-3527), and `extend_face_to_end_of_line` fills exactly
    /// to that edge.
    const fn leaves_border_column(self) -> bool {
        matches!(
            self,
            Self::TerminalBorder | Self::EdgeMarkerAndTerminalBorder
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TextWindowAppendSurfaceRequest {
    content_x: f32,
    text_width: f32,
    line_number_width: f32,
    right_edge_reservation: TextWindowRightEdgeReservation,
    char_width: f32,
    tab_width: i32,
    /// GNU `it->line_wrap` for every row this window appends into the surface;
    /// see `DisplayRowLineWrap`.  Required, never defaulted: the glyph writer
    /// decides GNU's image-crop rule with it.
    line_wrap: DisplayRowLineWrap,
}

impl TextWindowAppendSurfaceRequest {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        content_x: f32,
        text_width: f32,
        line_number_width: f32,
        reserve_right_border_col: bool,
        reserve_right_special_col: bool,
        char_width: f32,
        tab_width: i32,
        line_wrap: DisplayRowLineWrap,
    ) -> Self {
        Self {
            content_x,
            text_width,
            line_number_width,
            right_edge_reservation: TextWindowRightEdgeReservation::for_columns(
                reserve_right_special_col,
                reserve_right_border_col,
            ),
            char_width,
            tab_width,
            line_wrap,
        }
    }

    fn reserved_width(self) -> f32 {
        self.char_width * self.right_edge_reservation.column_count() as f32
    }

    fn append_width(self) -> f32 {
        (self.text_width - self.line_number_width - self.reserved_width()).max(self.char_width)
    }

    fn right_edge_marker_column(self) -> RightEdgeMarkerColumn {
        match self.right_edge_reservation {
            TextWindowRightEdgeReservation::EdgeMarker
            | TextWindowRightEdgeReservation::EdgeMarkerAndTerminalBorder => {
                RightEdgeMarkerColumn::Reserved
            }
            TextWindowRightEdgeReservation::None
            | TextWindowRightEdgeReservation::TerminalBorder => RightEdgeMarkerColumn::NotReserved,
        }
    }

    pub(crate) fn into_surface(self) -> DisplayRowAppendSurface {
        let right_edge_marker_column = self.right_edge_marker_column();
        let line_end_border_width = if self.right_edge_reservation.leaves_border_column() {
            self.char_width
        } else {
            0.0
        };
        DisplayRowAppendSurface::new(
            DisplayRowAppendArea::new(
                self.content_x,
                self.append_width(),
                self.text_width,
                self.line_number_width,
                line_end_border_width,
            ),
            DisplayTabPolicy::from_origin_and_tab_width(self.content_x, self.tab_width),
            self.line_wrap,
        )
        .with_right_edge_marker_column(right_edge_marker_column)
    }
}

pub(crate) struct TextWindowCursorEffectsRequest {
    window_id: i64,
    effects: Option<EffectsConfig>,
}

impl TextWindowCursorEffectsRequest {
    pub(crate) fn new(window_id: i64, effects: Option<EffectsConfig>) -> Self {
        Self { window_id, effects }
    }

    pub(crate) fn install_and_apply(self, output: TextWindowOutputTarget<'_>) -> bool {
        let Some(effects) = self.effects else {
            return false;
        };
        install_text_window_cursor_effects(
            output,
            TextWindowCursorEffects {
                window_id: self.window_id,
                effects,
            },
        );
        true
    }
}

pub(crate) struct TextWindowTerminalRightBorderRequest {
    ch: char,
    face_name: &'static str,
    char_width: f32,
    margins: WindowMarginColumns,
}

impl TextWindowTerminalRightBorderRequest {
    pub(crate) fn new(char_width: f32, margins: WindowMarginColumns) -> Self {
        Self {
            ch: '|',
            face_name: "vertical-border",
            char_width,
            margins,
        }
    }

    pub(crate) fn install_and_apply(
        self,
        mut output: TextWindowOutputTarget<'_>,
        render_services: ChromeRowRenderServices<'_, '_>,
        blank_faces: &WindowBlankFaces,
    ) -> FaceId {
        install_text_window_terminal_right_border(
            output.builder(),
            TextWindowTerminalRightBorder {
                ch: self.ch,
                face_name: self.face_name,
                char_width: self.char_width,
                margins: self.margins,
            },
            render_services,
            blank_faces,
        )
    }
}

pub(crate) struct TextWindowBeginRequest {
    frame_id: FrameId,
    window_id: WindowId,
    display_text_row_base: usize,
    text_area_left: f32,
    window_top: f32,
    output_window_id: u64,
    output_rows: usize,
    output_cols: usize,
    bounds: neomacs_display_protocol::types::Rect,
    text_bounds: neomacs_display_protocol::types::Rect,
    text_clip_bounds: neomacs_display_protocol::types::Rect,
    selected: bool,
    first_row: DisplayTextRowBegin,
    source_extent: crate::types::WindowSourceExtent,
    growing_row_capacity: bool,
    bidi_paragraph_directions: crate::bidi::ParagraphDirections,
    /// Where the directions of the text rows are read from. `None` lets each
    /// row decide by its own text; only tests without a buffer do that.
    text_origin: Option<crate::row_directions::WindowTextOrigin>,
    text_geometry_units: neomacs_display_protocol::glyph_matrix::TextGeometryUnits,
    terminal_border: crate::output::window_request::TerminalBorderColumn,
    content_kind: neovm_core::window::SnapshotContentKind,
    margin_blanks: neovm_core::window::MarginBlanks,
}

pub(crate) struct TextWindowTailFinalizeRequest<'a> {
    context: TextWindowTailFinalizeContext<'a>,
}

#[derive(Clone, Copy)]
pub(crate) struct TextWindowTailFinalizeContext<'a> {
    params: &'a WindowParams,
    text: crate::unicode::EmacsTextSlice<'a>,
    display_text_row_base: usize,
    text_area_left: f32,
    window_top: f32,
    text_y: f32,
    text_height: f32,
    char_w: f32,
    char_h: f32,
    window_start: i64,
    point_charpos: i64,
    charpos: i64,
    point_is_visible_eob: bool,
    row_limit: DisplayRowLimit,
    preceding_zv_byte: crate::window_output::MiniPrecedingZvByte,
}

pub(crate) struct TextWindowTailFinalizeState<'a, 'emit> {
    cursor_info: &'emit mut CursorCaptureState,
    row_geometry: &'a DisplayRowGeometryState,
    row_y_positions: &'a DisplayRowYPositions,
    row_source_start: &'emit mut DisplayRowSourceStart,
    output_render: TextRowOutputRenderState<'emit>,
}

pub(crate) struct TextWindowBodyInstallRequest<'a> {
    context: TextWindowBodyInstallRenderContext<'a>,
    graphical_fringe_widths: Option<(f32, f32)>,
}

#[derive(Clone, Copy)]
pub(crate) struct TextWindowBodyInstallRenderContext<'a> {
    window_id: u64,
    window_start: i64,
    /// The walk's ZV (layout 0-based), for the truncated-last-row window end.
    accessible_end: i64,
    reserve_right_special_col: bool,
    reserve_right_border_col: bool,
    display_text_row_base: usize,
    output_cols: usize,
    row_flags: &'a DisplayRowFlags,
    right_edge_face_id: FaceId,
    right_edge_face: &'a crate::neovm_bridge::ResolvedFace,
    char_w: f32,
}

pub(crate) struct TextWindowBodyInstallState<'emit, 'output, 'face> {
    output: TextWindowOutputTarget<'output>,
    output_emitter: &'output mut WindowOutputEmitter,
    render_services: ChromeRowRenderServices<'emit, 'face>,
}

/// Attempt-local admission for the ordinary TTY EOB insertion row.
/// Source exhaustion alone is not a visible-row witness. Other source kinds
/// retain their existing explicit-cursor and partial-row policies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OrdinaryEobRowAdmission {
    ExistingPolicy,
    Visible,
    Unavailable,
}

static_assertions::assert_impl_all!(OrdinaryEobRowAdmission: Copy, Send, Sync);
const _: () = assert!(std::mem::size_of::<OrdinaryEobRowAdmission>() == 1);

/// Join the point-proven capture's absolute matrix row to its actual enabled
/// ZV row and insertion geometry. No physical cursor style is required.
#[inline]
pub(crate) fn ordinary_eob_row_admission(
    row_index: neovm_core::window::MatrixRow0,
    row: &neomacs_display_protocol::glyph_matrix::GlyphRow,
    insertion: Option<neovm_core::window::DisplayPointSnapshot>,
    viewport: crate::buffer_source::tail_render::BufferSourceRetryBounds,
) -> OrdinaryEobRowAdmission {
    let visible = row.enabled
        && row.role == neomacs_display_protocol::frame_glyphs::GlyphRowRole::Text
        && row.ends_at_zv
        && insertion.is_some_and(|point| {
            i64::try_from(row_index.get()).ok() == Some(point.row)
                && point.height > 0
                && point.y >= viewport.text_area_top()
                && point.y.saturating_add(point.height) <= viewport.text_area_bottom()
        });
    if visible {
        OrdinaryEobRowAdmission::Visible
    } else {
        OrdinaryEobRowAdmission::Unavailable
    }
}

/// Per-attempt scrolling mode for a tall partially visible point row.
///
/// Mirrors GNU `redisplay_window`'s `temp_scroll_step` flag (set by
/// `try_cursor_movement` on cursor-only motion, `src/xdisp.c:20116`) and
/// single-commit termination (once `try_scrolling` or `recenter:` commits a
/// start, `redisplay_window` jumps to `done:` without re-scrolling).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TallPointRowScrollMode {
    pub(crate) temp_scroll_step: bool,
    pub(crate) already_scrolled: bool,
    pub(crate) initial_extra_scroll_margin_lines: i64,
}

pub(crate) struct TextWindowVisibilityRetryRequest<'a, 'buf, B: LayoutBufferView> {
    rows: &'a [DisplayRowSnapshot],
    window_start: i64,
    accessible_start: i64,
    accessible_end: i64,
    point_charpos: i64,
    charpos: i64,
    point_is_visible_eob: bool,
    ordinary_eob_row_admission: OrdinaryEobRowAdmission,
    text_area_top: i64,
    text_area_bottom: i64,
    scroll_policy: ScrollPolicy,
    scroll_margin: ScrollMargin,
    wrap_mode: LineWrapMode,
    tall_point_row_context: Option<TallPointRowScrollContext>,
    forward_viewport_measurement: Option<&'a ForwardViewportMeasurement>,
    buf_access: &'a RustBufferAccess<'buf, B>,
}

pub(crate) struct TextWindowFinishRequest {
    cell_origin: CellOrigin,
    regions: PresentedWindowRegions,
    mode_line_height: i64,
    header_line_height: i64,
    tab_line_height: i64,
}

pub(crate) struct TextWindowFinishState<'a> {
    output: TextWindowOutputTarget<'a>,
    output_emitter: WindowOutputEmitter,
    evaluator: &'a mut Context,
}

pub(crate) struct TextWindowFinishOutput {
    snapshot: WindowDisplaySnapshot,
}

impl TextWindowFinishOutput {
    pub(crate) fn into_snapshot(self) -> WindowDisplaySnapshot {
        self.snapshot
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ForcedStartPointTarget {
    pub(crate) charpos: i64,
    pub(crate) body_row_idx: usize,
    pub(crate) row_fully_visible: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TextWindowVisibilityRetryOutcome {
    /// The start the rows behind this outcome were laid out from: the
    /// publishable one, or a forward measurement probe and its origin.
    start: ViewportAttemptStart,
    visible_end_lisp: Option<LispCharPos1>,
    visible_progress: i64,
    point_beyond_visible_span: bool,
    forced_start_point_target: Option<ForcedStartPointTarget>,
    scroll_down: ViewportDecision,
    point_row_window_start: Option<i64>,
    point_line_window_start: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextWindowTailFinalizeOutcome {
    cursor_requested: bool,
    cursor_publish_status: TextWindowCursorPublishStatus,
    visual_cursor_summary: VisualTextWindowCursorPublishSummary,
    pending_row_finished: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextWindowCursorPublishStatus {
    NotRequested,
    MissingCapture,
    NoWindowCursor,
    Clipped,
    Published,
}

impl From<CapturedTextWindowCursorPublishOutcome> for TextWindowCursorPublishStatus {
    fn from(outcome: CapturedTextWindowCursorPublishOutcome) -> Self {
        match outcome {
            CapturedTextWindowCursorPublishOutcome::NoWindowCursor => Self::NoWindowCursor,
            CapturedTextWindowCursorPublishOutcome::Clipped => Self::Clipped,
            CapturedTextWindowCursorPublishOutcome::Published => Self::Published,
        }
    }
}

impl TextWindowTailFinalizeOutcome {
    #[cfg(test)]
    pub(crate) fn cursor_requested(self) -> bool {
        self.cursor_requested
    }

    #[cfg(test)]
    pub(crate) fn cursor_published(self) -> bool {
        matches!(
            self.cursor_publish_status,
            TextWindowCursorPublishStatus::Published
        )
    }

    pub(crate) fn cursor_publish_status(self) -> TextWindowCursorPublishStatus {
        self.cursor_publish_status
    }

    #[cfg(test)]
    pub(crate) fn visual_cursor_summary(self) -> VisualTextWindowCursorPublishSummary {
        self.visual_cursor_summary
    }

    #[cfg(test)]
    pub(crate) fn pending_row_finished(self) -> bool {
        self.pending_row_finished
    }
}

impl<'a, 'emit> TextWindowTailFinalizeState<'a, 'emit> {
    pub(crate) fn new(
        cursor_info: &'emit mut CursorCaptureState,
        row_geometry: &'a DisplayRowGeometryState,
        row_y_positions: &'a DisplayRowYPositions,
        row_source_start: &'emit mut DisplayRowSourceStart,
        output_render: TextRowOutputRenderState<'emit>,
    ) -> Self {
        Self {
            cursor_info,
            row_geometry,
            row_y_positions,
            row_source_start,
            output_render,
        }
    }
}

impl<'emit, 'output, 'face> TextWindowBodyInstallState<'emit, 'output, 'face> {
    pub(crate) fn new(
        output: TextWindowOutputTarget<'output>,
        output_emitter: &'output mut WindowOutputEmitter,
        render_services: ChromeRowRenderServices<'emit, 'face>,
    ) -> Self {
        Self {
            output,
            output_emitter,
            render_services,
        }
    }
}

impl<'a> TextWindowFinishState<'a> {
    pub(crate) fn new(
        output: TextWindowOutputTarget<'a>,
        output_emitter: WindowOutputEmitter,
        evaluator: &'a mut Context,
    ) -> Self {
        Self {
            output,
            output_emitter,
            evaluator,
        }
    }

    fn finish_snapshot(
        self,
        cell_origin: CellOrigin,
        regions: PresentedWindowRegions,
        mode_line_height: i64,
        header_line_height: i64,
        tab_line_height: i64,
    ) -> WindowDisplaySnapshot {
        close_text_window_output(self.output);

        self.output_emitter.finish_snapshot_with_geometry(
            self.evaluator,
            cell_origin,
            regions,
            mode_line_height,
            header_line_height,
            tab_line_height,
        )
    }
}

impl TextWindowBeginRequest {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        frame_id: FrameId,
        window_id: WindowId,
        display_text_row_base: usize,
        text_area_left: f32,
        window_top: f32,
        output_window_id: u64,
        output_rows: usize,
        output_cols: usize,
        bounds: neomacs_display_protocol::types::Rect,
        text_bounds: neomacs_display_protocol::types::Rect,
        text_clip_bounds: neomacs_display_protocol::types::Rect,
        selected: bool,
        first_row: DisplayTextRowBegin,
    ) -> Self {
        Self {
            frame_id,
            window_id,
            display_text_row_base,
            text_area_left,
            window_top,
            output_window_id,
            output_rows,
            output_cols,
            bounds,
            text_bounds,
            text_clip_bounds,
            selected,
            first_row,
            source_extent: crate::types::WindowSourceExtent::Viewport,
            growing_row_capacity: false,
            bidi_paragraph_directions: crate::bidi::ParagraphDirections::default(),
            text_origin: None,
            text_geometry_units: neomacs_display_protocol::glyph_matrix::TextGeometryUnits::default(
            ),
            terminal_border: crate::output::window_request::TerminalBorderColumn::Absent,
            content_kind: neovm_core::window::SnapshotContentKind::FullPresentation,
            margin_blanks: neovm_core::window::MarginBlanks::Empty,
        }
    }

    pub(crate) fn with_margin_blanks(
        mut self,
        margin_blanks: neovm_core::window::MarginBlanks,
    ) -> Self {
        self.margin_blanks = margin_blanks;
        self
    }

    pub(crate) fn with_text_origin(
        mut self,
        origin: crate::row_directions::WindowTextOrigin,
    ) -> Self {
        self.text_origin = Some(origin);
        self
    }

    pub(crate) fn with_bidi_paragraph_directions(
        mut self,
        direction: crate::bidi::ParagraphDirections,
    ) -> Self {
        self.bidi_paragraph_directions = direction;
        self
    }

    pub(crate) fn with_text_geometry_units(
        mut self,
        units: neomacs_display_protocol::glyph_matrix::TextGeometryUnits,
    ) -> Self {
        self.text_geometry_units = units;
        self
    }

    pub(crate) fn with_terminal_border(
        mut self,
        border: crate::output::window_request::TerminalBorderColumn,
    ) -> Self {
        self.terminal_border = border;
        self
    }

    pub(crate) fn with_source_extent(mut self, extent: crate::types::WindowSourceExtent) -> Self {
        self.source_extent = extent;
        self
    }

    pub(crate) fn with_growing_row_capacity(mut self, growing: bool) -> Self {
        self.growing_row_capacity = growing;
        self
    }

    pub(crate) fn with_content_kind(
        mut self,
        content_kind: neovm_core::window::SnapshotContentKind,
    ) -> Self {
        self.content_kind = content_kind;
        self
    }

    pub(crate) fn begin_and_apply(
        self,
        output: TextWindowOutputTarget<'_>,
        evaluator: &mut Context,
    ) -> WindowOutputEmitter {
        let mut output_emitter = WindowOutputEmitter::new_speculative(
            self.frame_id,
            self.window_id,
            self.display_text_row_base,
            self.text_area_left,
            self.window_top,
        );
        output_emitter.set_source_extent(self.source_extent);
        output_emitter.set_content_kind(self.content_kind);
        output_emitter.set_margin_blanks(self.margin_blanks);
        if let Some(origin) = self.text_origin {
            output_emitter.set_row_directions(crate::row_directions::RowDirections::begin(
                evaluator, origin,
            ));
        }
        output_emitter.begin_update(evaluator);
        begin_text_window_output_and_row(
            output,
            &mut output_emitter,
            evaluator,
            TextWindowBegin {
                window_id: self.output_window_id,
                rows: self.output_rows,
                cols: self.output_cols,
                bounds: self.bounds,
                text_bounds: self.text_bounds,
                text_clip_bounds: self.text_clip_bounds,
                selected: self.selected,
                first_row: self.first_row,
                bidi_paragraph_directions: self.bidi_paragraph_directions,
                text_geometry_units: self.text_geometry_units,
                terminal_border: self.terminal_border,
                content_kind: self.content_kind,
                row_capacity: if self.growing_row_capacity
                    || self.source_extent == crate::types::WindowSourceExtent::AccessibleEnd
                {
                    crate::output::window_request::OutputWindowRowCapacity::Growing
                } else {
                    crate::output::window_request::OutputWindowRowCapacity::Fixed
                },
            },
        );
        output_emitter
    }

    pub(crate) fn frame_id(&self) -> FrameId {
        self.frame_id
    }

    pub(crate) fn window_id(&self) -> WindowId {
        self.window_id
    }
}

impl<'a> TextWindowTailFinalizeContext<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        params: &'a WindowParams,
        text: crate::unicode::EmacsTextSlice<'a>,
        display_text_row_base: usize,
        text_area_left: f32,
        window_top: f32,
        text_y: f32,
        text_height: f32,
        char_w: f32,
        char_h: f32,
        window_start: i64,
        point_charpos: i64,
        charpos: i64,
        point_is_visible_eob: bool,
        row_limit: DisplayRowLimit,
    ) -> Self {
        Self {
            params,
            text,
            display_text_row_base,
            text_area_left,
            window_top,
            text_y,
            text_height,
            char_w,
            char_h,
            window_start,
            point_charpos,
            charpos,
            point_is_visible_eob,
            row_limit,
            preceding_zv_byte: crate::window_output::MiniPrecedingZvByte::Unknown,
        }
    }

    pub(crate) fn with_preceding_zv_byte(
        mut self,
        byte: crate::window_output::MiniPrecedingZvByte,
    ) -> Self {
        self.preceding_zv_byte = byte;
        self
    }
}

impl<'a> TextWindowTailFinalizeRequest<'a> {
    pub(crate) fn new(context: TextWindowTailFinalizeContext<'a>) -> Self {
        Self { context }
    }

    pub(crate) fn finalize_and_apply(
        self,
        state: TextWindowTailFinalizeState<'_, '_>,
    ) -> TextWindowTailFinalizeOutcome {
        let TextWindowTailFinalizeState {
            cursor_info,
            row_geometry,
            row_y_positions,
            row_source_start,
            output_render,
        } = state;
        let context = self.context;

        let cursor_requested = context.point_charpos >= context.window_start
            && (context.point_charpos <= context.charpos || context.point_is_visible_eob);
        let initial_cursor_publish_status = if cursor_requested {
            TextWindowCursorPublishStatus::MissingCapture
        } else {
            TextWindowCursorPublishStatus::NotRequested
        };

        let (cursor_publish_status, pending_row_finished, visual_cursor_summary) =
            output_render.with_output_target_parts(|mut output, output_emitter, _evaluator| {
                // GNU resize_mini_window (xdisp.c:13355–13368) uses the
                // completed iterator's zero-current-metrics branch. The row's
                // structural prefix minimum is not produced glyph metrics.
                // A real prefix/glyph moves or marks emitter progress and must
                // retain its current-row height. X is in visible text-area
                // coordinates; hscroll skipping is already applied upstream.
                let source_exhausted = context.charpos
                    >= context.params.accessible_end_charpos().get();
                if context.params.is_minibuffer()
                    && !context.params.window_system
                    && source_exhausted
                    && row_geometry.is_within_row_limit(context.row_limit)
                {
                    use crate::output::window_state::AutomaticMiniTailHeight;
                    let height = if !output_emitter.current_row_has_output()
                        && match output_emitter.current_row_visible_start_position() {
                            crate::window_output::RowVisibleStartPosition::AtOrBefore => true,
                            crate::window_output::RowVisibleStartPosition::After
                            | crate::window_output::RowVisibleStartPosition::Unavailable => false,
                        }
                        && context.params.wrap_mode == crate::types::LineWrapMode::Truncate
                    {
                        context.preceding_zv_byte.automatic_tail_height(
                            output_emitter.previous_automatic_mini_row_end(),
                            neomacs_display_protocol::types::Px(row_geometry.current_row_y(
                                row_y_positions,
                                context.text_y,
                                context.char_h,
                            ) - context.window_top),
                        )
                    } else {
                        AutomaticMiniTailHeight::CurrentRow
                    };
                    output.builder().install_automatic_mini_tail_height(height);
                }

                let pending_row_finished = finish_pending_text_window_row(
                    output.reborrow(),
                    output_emitter,
                    TextWindowPendingRowFinish {
                        row_geometry,
                        source_exhausted,
                        row_limit: context.row_limit,
                        row_y_positions,
                        text_y: context.text_y,
                        char_height: context.char_h,
                        charpos: context.charpos,
                        extra_line_spacing: context.params.extra_line_spacing,
                        row_source_start,
                    },
                );

                // The last row is in display order by now, as every row above
                // it, so the cursor finds its place the same way on all rows.
                let mut cursor_publish_status = initial_cursor_publish_status;
                if cursor_requested {
                    if let Some(cursor) = cursor_info.captured() {
                        let cursor_row_metrics = output_emitter.row_metrics().to_vec();
                        cursor_publish_status = CapturedTextWindowCursorPublishContext::new(
                            context.params,
                            context.text,
                            context.display_text_row_base,
                            context.text_area_left,
                            context.window_top,
                            context.text_y,
                            context.text_height,
                            context.char_w,
                            context.char_h,
                            context.point_charpos,
                            context.point_is_visible_eob,
                        )
                        .publish_captured_cursor(
                            cursor,
                            &cursor_row_metrics,
                            row_geometry.row_metrics_snapshot(context.display_text_row_base),
                            output.reborrow(),
                            output_emitter,
                        )
                        .into();
                    } else {
                        tracing::debug!(
                            "layout_window_rust: no explicit cursor capture for point={} window_start={} charpos_end={}",
                            context.point_charpos,
                            context.window_start,
                            context.charpos
                        );
                    }
                }

                let visual_cursor_summary = VisualTextWindowCursorPublishContext::new(
                    context.params,
                    context.text_area_left,
                    context.window_top,
                    context.text_y,
                    context.text_height,
                    context.char_w,
                )
                .publish_visual_cursors(output.reborrow(), output_emitter);
                (
                    cursor_publish_status,
                    pending_row_finished,
                    visual_cursor_summary,
                )
            });

        TextWindowTailFinalizeOutcome {
            cursor_requested,
            cursor_publish_status,
            visual_cursor_summary,
            pending_row_finished,
        }
    }
}

impl<'a> TextWindowBodyInstallRenderContext<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        window_id: u64,
        window_start: i64,
        accessible_end: i64,
        reserve_right_special_col: bool,
        reserve_right_border_col: bool,
        display_text_row_base: usize,
        output_cols: usize,
        row_flags: &'a DisplayRowFlags,
        right_edge_face_id: FaceId,
        right_edge_face: &'a crate::neovm_bridge::ResolvedFace,
        char_w: f32,
    ) -> Self {
        Self {
            window_id,
            window_start,
            accessible_end,
            reserve_right_special_col,
            reserve_right_border_col,
            display_text_row_base,
            output_cols,
            row_flags,
            right_edge_face_id,
            right_edge_face,
            char_w,
        }
    }
}

impl<'a> TextWindowBodyInstallRequest<'a> {
    pub(crate) fn new(context: TextWindowBodyInstallRenderContext<'a>) -> Self {
        Self {
            context,
            graphical_fringe_widths: None,
        }
    }

    pub(crate) fn with_graphical_fringe_widths(mut self, widths: Option<(f32, f32)>) -> Self {
        self.graphical_fringe_widths = widths;
        self
    }

    pub(crate) fn install_and_apply(
        self,
        state: TextWindowBodyInstallState<'_, '_, '_>,
        char_to_byte: impl FnOnce(neovm_core::buffer::CharPos0) -> neovm_core::buffer::EmacsBytePos,
    ) -> TextWindowRedisplayPositions {
        let context = self.context;
        let right_edge_markers = TextWindowRightEdgeMarkers::for_reserved_special_column(
            context.reserve_right_special_col,
            context.reserve_right_border_col,
            context.display_text_row_base,
            context.output_cols,
            context.row_flags,
            context.right_edge_face_id,
            context.right_edge_face,
            context.char_w,
        )
        .map(|mut markers| {
            markers.graphical_fringe_widths = self.graphical_fringe_widths;
            markers
        });

        install_text_window_body_output(
            state.output,
            state.output_emitter,
            TextWindowBodyOutputInstall {
                window_id: context.window_id,
                window_start: context.window_start,
                accessible_end: context.accessible_end,
                right_edge_markers,
            },
            Some(state.render_services),
            char_to_byte,
        )
    }
}

impl<'a, 'buf, B: LayoutBufferView> TextWindowVisibilityRetryRequest<'a, 'buf, B> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        rows: &'a [DisplayRowSnapshot],
        window_start: i64,
        accessible_start: i64,
        accessible_end: i64,
        point_charpos: i64,
        charpos: i64,
        point_is_visible_eob: bool,
        text_area_top: i64,
        text_area_bottom: i64,
        scroll_policy: ScrollPolicy,
        scroll_margin: ScrollMargin,
        forward_viewport_measurement: Option<&'a ForwardViewportMeasurement>,
        buf_access: &'a RustBufferAccess<'buf, B>,
    ) -> Self {
        Self {
            rows,
            window_start,
            accessible_start,
            accessible_end,
            point_charpos,
            charpos,
            point_is_visible_eob,
            ordinary_eob_row_admission: OrdinaryEobRowAdmission::ExistingPolicy,
            text_area_top,
            text_area_bottom,
            scroll_policy,
            scroll_margin,
            wrap_mode: LineWrapMode::Wrap,
            tall_point_row_context: None,
            forward_viewport_measurement,
            buf_access,
        }
    }

    /// The tail producer supplies this only after inspecting actual row and
    /// insertion witnesses. It is not a retained viewport/invalidation key.
    #[inline]
    pub(crate) fn with_ordinary_eob_row_admission(
        mut self,
        admission: OrdinaryEobRowAdmission,
    ) -> Self {
        self.ordinary_eob_row_admission = admission;
        self
    }

    #[inline]
    pub(crate) fn with_wrap_mode(mut self, wrap_mode: LineWrapMode) -> Self {
        self.wrap_mode = wrap_mode;
        self
    }

    #[inline]
    pub(crate) fn with_tall_point_row_context(
        mut self,
        context: TallPointRowScrollContext,
    ) -> Self {
        self.tall_point_row_context = Some(context);
        self
    }

    pub(crate) fn decide(self) -> TextWindowVisibilityRetryOutcome {
        let start = self.forward_viewport_measurement.map_or(
            ViewportAttemptStart::Semantic(self.window_start),
            |measurement| ViewportAttemptStart::MeasurementProbe {
                origin: measurement.origin_window_start().get(),
            },
        );
        let point_lisp = layout_i64_char_pos_to_lisp_char_pos(self.point_charpos);
        let visible_end_lisp = self.rows.iter().rev().find_map(|row| row.end_buffer_pos);
        let eob_row_unavailable =
            self.ordinary_eob_row_admission == OrdinaryEobRowAdmission::Unavailable;
        let visible_end_lisp = if self.point_is_visible_eob && !eob_row_unavailable {
            Some(visible_end_lisp.unwrap_or(point_lisp).max(point_lisp))
        } else {
            visible_end_lisp
        };
        let visible_progress = visible_end_lisp
            .map(LispCharPos1::as_i64)
            .unwrap_or(self.charpos);
        let point_beyond_visible_span = eob_row_unavailable
            || visible_end_lisp
                .map(|end_lisp| point_lisp > end_lisp)
                .unwrap_or(self.point_charpos > self.charpos);

        // When point sits on a laid-out bottom-overflowing row at least as tall
        // as the text area, row-count `scroll_down_from_available_rows` would
        // shrink `laid_out_rows` and fire a bogus row-count scroll before
        // `next_window_start_for_tall_partially_visible_point_row` runs GNU's
        // pixel-accurate `try_scrolling` + `scroll_margin` loop.
        let text_area_height = self.text_area_bottom.saturating_sub(self.text_area_top);
        let point_on_tall_partially_visible_row = self.tall_point_row_context.is_some()
            && text_area_height > 0
            && self.rows.iter().any(|row| {
                row.start_buffer_pos
                    .zip(row.end_buffer_pos)
                    .is_some_and(|(start, end)| start <= point_lisp && point_lisp <= end)
                    && row.height >= text_area_height
                    && row.y.saturating_add(row.height) > self.text_area_bottom
            });

        // GNU `resize_mini_window` (src/xdisp.c:13361) scrolls a mini-window
        // whose measured content exceeds `max-mini-window-height` so the END
        // (where point sits in an active fido/vertico minibuffer) shows.  This
        // is the same point-driven scroll an ordinary window uses, so the
        // minibuffer is no longer excluded.  An inactive echo-area mini-window
        // has point reset to BEGV, so `point_beyond_visible_span` is false and
        // it never scrolls.
        let scroll_down = if !point_on_tall_partially_visible_row
            && (self.forward_viewport_measurement.is_some()
                || eob_row_unavailable
                || visible_progress > self.window_start)
        {
            self.scroll_down_decision(point_lisp, visible_end_lisp, point_beyond_visible_span)
        } else {
            ViewportDecision::Keep
        };
        let make_cursor_line_fully_visible = self
            .tall_point_row_context
            .is_none_or(|ctx| ctx.make_cursor_line_fully_visible);
        let point_row_window_start = if !make_cursor_line_fully_visible {
            None
        } else {
            next_window_start_for_partially_visible_point_row(
                self.rows,
                self.point_charpos,
                self.text_area_top,
                self.text_area_bottom,
                self.window_start,
            )
            .map(|fitted| {
                match self
                    .scroll_policy
                    .partially_visible_point_row(self.window_row_capacity(), self.scroll_margin)
                {
                    PartiallyVisiblePointRow::FitRow => fitted,
                    // A recenter that would not move the start forward cannot
                    // bring the bottom row into view; keep the fitting start.
                    PartiallyVisiblePointRow::Recenter { lines_above_point } => {
                        let point_row_in_rows = self.rows.iter().position(|row| {
                            row.start_buffer_pos.zip(row.end_buffer_pos).is_some_and(
                                |(start, end)| start <= point_lisp && point_lisp <= end,
                            )
                        });
                        point_row_in_rows
                            .and_then(|row| self.measured_recenter_top_row(row, lines_above_point))
                            .and_then(|top_row| {
                                row_next_window_start_charpos(&self.rows[top_row - 1])
                            })
                            .or_else(|| {
                                (self.wrap_mode == LineWrapMode::Truncate).then(|| {
                                    line_start_above(
                                        self.point_charpos,
                                        lines_above_point,
                                        self.accessible_start,
                                        self.buf_access,
                                    )
                                })
                            })
                            .filter(|start| *start > self.window_start)
                            .unwrap_or(fitted)
                    }
                }
            })
            .or_else(|| {
                let ctx = self.tall_point_row_context?;
                match next_window_start_for_tall_partially_visible_point_row(
                    self.rows,
                    self.point_charpos,
                    self.text_area_top,
                    self.text_area_bottom,
                    self.window_start,
                    self.scroll_policy,
                    self.scroll_margin,
                    ctx,
                )? {
                    TallPointRowScrollTarget::WindowStart(pos) => Some(pos),
                    TallPointRowScrollTarget::LinesBeforeCurrentStart(lines) => {
                        Some(line_start_above(
                            self.window_start,
                            lines,
                            self.accessible_start,
                            self.buf_access,
                        ))
                        .filter(|&pos| pos != self.window_start)
                    }
                }
            })
        };
        // GNU cursor_row_fully_visible_p tests the screen row, not the
        // remainder of its physical source line. A wrapped line may continue
        // below the viewport while point's row is already completely visible.
        // Scrolling it again undoes a precision-scroll command's destination.
        let point_row_index = self
            .rows
            .iter()
            .position(|row| row.start_buffer_pos == Some(point_lisp))
            .or_else(|| {
                self.rows.iter().position(|row| {
                    row.start_buffer_pos
                        .is_some_and(|start| start <= point_lisp)
                        && row.end_buffer_pos.is_some_and(|end| point_lisp <= end)
                })
            });
        let point_row = point_row_index.map(|idx| &self.rows[idx]);
        let point_row_fully_visible = point_row.is_some_and(|row| {
            row.y >= self.text_area_top && row.y.saturating_add(row.height) <= self.text_area_bottom
        });
        // GNU `redisplay_window` `force_start` branch (src/xdisp.c:20837-20842):
        // when point IS visible on screen under a forced start, entering the top
        // `scroll-margin` still drops `force_start` and goes to `try_to_scroll`.
        let scroll_down = if matches!(scroll_down, ViewportDecision::Keep)
            && !point_beyond_visible_span
            && self.window_start > self.accessible_start
            && self
                .tall_point_row_context
                .is_some_and(|ctx| ctx.force_start)
            && let Some(row_idx) = point_row_index
        {
            let capacity = self.window_row_capacity();
            let effective_margin = self.scroll_margin.lines(capacity as i64);
            if effective_margin > 0 && (row_idx as i64) < effective_margin {
                let lines_back = effective_margin - (row_idx as i64);
                let lines_above_point = self.scroll_policy.backward_scroll(
                    lines_back,
                    true,
                    capacity,
                    self.scroll_margin,
                );
                let fallback_window_start =
                    crate::buffer_source::window_source::ResolvedWindowStart::from_layout_charpos(
                        line_start_above(
                            self.point_charpos,
                            lines_above_point,
                            self.accessible_start,
                            self.buf_access,
                        ),
                    );
                ViewportDecision::PlaceRelativeToPoint {
                    lines_above_point,
                    fallback_window_start,
                }
            } else {
                scroll_down
            }
        } else {
            scroll_down
        };
        let point_line_window_start = if point_row_fully_visible {
            None
        } else {
            next_window_start_for_point_line_continuation(
                self.rows,
                self.point_charpos,
                self.window_start,
                self.buf_access,
                self.accessible_end,
            )
        };

        let forced_start_point_target = self.forced_start_middle_row_start();

        TextWindowVisibilityRetryOutcome {
            start,
            visible_end_lisp,
            visible_progress,
            point_beyond_visible_span,
            forced_start_point_target,
            scroll_down,
            point_row_window_start,
            point_line_window_start,
        }
    }

    fn forced_start_middle_row_start(&self) -> Option<ForcedStartPointTarget> {
        forced_start_point_target_from_rows(
            self.rows,
            self.text_area_top,
            self.text_area_bottom,
            None,
        )
    }

    /// New window start when point laid out below the bottom scroll margin —
    /// GNU `try_scrolling` (src/xdisp.c:19487-19556) run against the rows we
    /// just measured, then its `recenter:` fallback (src/xdisp.c:21108).
    /// `None` when point is where it belongs and nothing should move.
    ///
    /// Scrolling to `visible_end` (a whole windowful) is what GNU never does:
    /// it is the "arbitrary page break" users see when walking down a buffer
    /// one line at a time.
    fn scroll_down_decision(
        &self,
        point_lisp: LispCharPos1,
        visible_end_lisp: Option<LispCharPos1>,
        point_beyond_visible_span: bool,
    ) -> ViewportDecision {
        if let Some(measurement) = self.forward_viewport_measurement {
            return measurement
                .clone()
                .observe(self.rows, point_lisp, point_beyond_visible_span);
        }
        if self.ordinary_eob_row_admission == OrdinaryEobRowAdmission::Unavailable {
            // The consumed newline/source endpoint cannot stand in for the
            // missing EOB row. Default recenter uses canonical display motion;
            // conservative/step policies measure rows through the same existing
            // bounded continuation, rather than inventing an endpoint offset.
            return ForwardViewportMeasurement::begin(
                self.rows,
                crate::buffer_source::window_source::ResolvedWindowStart::from_layout_charpos(
                    self.window_start,
                ),
                self.scroll_policy,
                self.scroll_margin,
            );
        }
        // A point below the measured rows can be extrapolated in source lines
        // only when source and display progress monotonically together.  If an
        // intervening property may consume source text, advance solely through
        // rows this render actually measured and retry from that proven
        // boundary.  The next render can then walk the fold/replacement and
        // either place point or make another measured step.
        let first_unmeasured = visible_end_lisp
            .map(crate::coords::lisp_char_pos_to_layout_i64)
            .unwrap_or(self.charpos);
        let forward_measurement = point_beyond_visible_span.then(|| {
            self.buf_access
                .forward_scroll_measurement(first_unmeasured, self.point_charpos)
        });
        if forward_measurement == Some(ForwardScrollMeasurement::DisplayRowsRequired) {
            return ForwardViewportMeasurement::begin(
                self.rows,
                crate::buffer_source::window_source::ResolvedWindowStart::from_layout_charpos(
                    self.window_start,
                ),
                self.scroll_policy,
                self.scroll_margin,
            );
        }

        self.scroll_down_from_available_rows(
            point_lisp,
            visible_end_lisp,
            point_beyond_visible_span,
            self.buf_access,
        )
    }

    /// Rows the text area holds, for the scroll-margin and recenter
    /// arithmetic. GNU measures both against the window box: the forced and
    /// optional start checks compare `w->cursor.y` with `window_box_height (w)
    /// - margin * frame_line_height` (src/xdisp.c:20829-20856), `try_scrolling`
    /// stops at `it.last_visible_y - this_scroll_margin` (src/xdisp.c:19440),
    /// and `window_scroll_margin` caps the margin by `window_box_height (w) /
    /// frame_line_height` (src/window.c:6207). Blank space below ZV is still
    /// window height, so when the laid-out rows reach ZV the remaining text
    /// area counts in rows of the window's default line height (falling back
    /// to the last row's height when no context is supplied). Rows that stop
    /// short of ZV already fill the window and are counted as laid out.
    fn window_row_capacity(&self) -> usize {
        let laid_out_rows = self.rows.len();
        let accessible_end = layout_i64_char_pos_to_lisp_char_pos(self.accessible_end);
        let reached_accessible_end =
            self.rows.iter().rev().find_map(|row| row.end_buffer_pos) == Some(accessible_end);
        if !reached_accessible_end {
            return laid_out_rows;
        }
        let Some(last) = self.rows.last() else {
            return laid_out_rows;
        };
        let blank_row_height = self
            .tall_point_row_context
            .map(|ctx| ctx.default_line_height)
            .filter(|&height| height > 0)
            .unwrap_or(last.height);
        if blank_row_height <= 0 {
            return laid_out_rows;
        }
        let blank_height = self
            .text_area_bottom
            .saturating_sub(last.y.saturating_add(last.height));
        laid_out_rows.saturating_add(usize::try_from(blank_height / blank_row_height).unwrap_or(0))
    }

    /// Index of the new top row within `self.rows` for a recenter from
    /// `point_row`, matching GNU `recenter:` (`centering_position =
    /// window_box_height(w) / 2`, `src/xdisp.c:21208`) and
    /// `move_it_vertically_backward` (`src/xdisp.c:11386-11433`) when row
    /// heights are known.
    ///
    /// Returns `None` when the target top row is row 0 (no forward advance
    /// from the current window start).
    fn measured_recenter_top_row(&self, point_row: usize, lines_above_point: i64) -> Option<usize> {
        if matches!(self.scroll_policy, ScrollPolicy::Unlimited) {
            let top_row = point_row as i64 - lines_above_point;
            return (top_row > 0).then_some(top_row as usize);
        }
        let box_height = self.text_area_bottom.saturating_sub(self.text_area_top);
        if box_height <= 0 || self.rows[point_row].height <= 0 {
            let top_row = point_row as i64 - lines_above_point;
            return (top_row > 0).then_some(top_row as usize);
        }
        let dy = box_height / 2;
        let start_y = self.rows[point_row].y;
        let mut idx = point_row;
        while idx > 0 {
            let moved = start_y.saturating_sub(self.rows[idx].y);
            let rem = dy - moved;
            if rem <= 0 {
                break;
            }
            let prev = idx - 1;
            let prev_h = self.rows[prev].height.max(1);
            let next_moved = start_y.saturating_sub(self.rows[prev].y);
            if next_moved <= dy {
                idx = prev;
            } else {
                // GNU `move_it_vertically_backward` (src/xdisp.c:11391-11392):
                // step back one more row when the remaining shortfall exceeds
                // min(window_box_height(w), line_height * 2 / 3).
                if rem > box_height.min(prev_h.saturating_mul(2) / 3) {
                    idx = prev;
                }
                break;
            }
        }
        (idx > 0).then_some(idx)
    }

    fn scroll_down_from_available_rows(
        &self,
        point_lisp: LispCharPos1,
        visible_end_lisp: Option<LispCharPos1>,
        point_beyond_visible_span: bool,
        text: &(impl LineText + ?Sized),
    ) -> ViewportDecision {
        // GNU measures display height, including rows entirely produced by a
        // string. Buffer anchors say where a later walk can resume; they do
        // not say how many display rows are visible. Keep those two measures
        // separate or a before-string at BOL spuriously shrinks the viewport.
        let laid_out_rows = self.rows.len() as i64;
        let window_rows = self.window_row_capacity();
        let bottom_row = last_usable_row(window_rows, self.scroll_margin);

        // Which display row point landed on. Inside the laid-out rows this is
        // exact — it accounts for wrapped lines and for text the display hides.
        // Below them nothing was measured, so estimate one row per newline.
        let point_row_in_rows = self.rows.iter().position(|row| {
            row.start_buffer_pos
                .zip(row.end_buffer_pos)
                .is_some_and(|(start, end)| start <= point_lisp && point_lisp <= end)
        });
        let (point_row, bounded) = match point_row_in_rows {
            Some(row) => (row as i64, true),
            None if point_beyond_visible_span => {
                let first_hidden = visible_end_lisp.map_or(self.point_charpos, |end| end.as_i64());
                let (extra_lines, bounded) = count_lines_bounded(
                    first_hidden,
                    self.point_charpos,
                    self.scroll_policy.search_limit_lines(),
                    text,
                );
                (laid_out_rows + extra_lines, bounded)
            }
            None => return ViewportDecision::Keep,
        };
        let dy = point_row - bottom_row;
        if dy <= 0 {
            return ViewportDecision::Keep;
        }

        let advance = |lines: i64| {
            let start = next_window_start_from_visible_rows(self.rows, self.window_start, lines)?;
            // Rows below the window were never laid out; walk the remainder in
            // buffer lines. Under-shooting is safe — the retry runs again.
            let scrollable_rows = scrollable_row_count(self.rows, self.window_start);
            let unsatisfied = lines - scrollable_rows.min(lines);
            Some(line_start_below(
                start,
                unsatisfied,
                self.accessible_end,
                text,
            ))
        };

        let commit = |window_start: i64| ViewportDecision::Commit {
            window_start:
                crate::buffer_source::window_source::ResolvedWindowStart::from_layout_charpos(
                    window_start,
                ),
        };
        match self
            .scroll_policy
            .forward_scroll(dy, bounded, window_rows, self.scroll_margin)
        {
            ForwardScroll::Advance { lines } => {
                advance(lines).map_or(ViewportDecision::Keep, commit)
            }
            // GNU `recenter:` moves back from point by DISPLAY rows
            // (`move_it_vertically_backward`, src/xdisp.c:21128-21223).
            ForwardScroll::Recenter { lines_above_point } => {
                // A start that does not recenter still has to make progress,
                // as the measured display-row scroll does.
                let progress = advance(dy);
                let place_relative_to_point = ViewportDecision::PlaceRelativeToPoint {
                    lines_above_point,
                    fallback_window_start:
                        crate::buffer_source::window_source::ResolvedWindowStart::from_layout_charpos(
                            progress.unwrap_or(self.window_start),
                        ),
                };
                if let Some(row) = point_row_in_rows {
                    // Point's row was measured, so walk back across `self.rows`
                    // by display height (`window_box_height / 2` with GNU's
                    // 2/3-row-height threshold, src/xdisp.c:21208, 11386-11433).
                    // String-only rows occupy vertical space like any other row.
                    let Some(top_row) = self.measured_recenter_top_row(row, lines_above_point)
                    else {
                        return progress.map_or(ViewportDecision::Keep, commit);
                    };
                    // The walk resumes where the row above the new top row
                    // ends. A row that does not pass the start, such as a
                    // before-string row at the start, cannot be committed.
                    return row_next_window_start_charpos(&self.rows[top_row - 1])
                        .filter(|&start| start > self.window_start)
                        .map_or(place_relative_to_point, commit);
                }
                // Point is below the measured rows.
                match self.wrap_mode {
                    // Truncated lines never wrap (and `forward_measurement`
                    // already ruled out intervening display/invisible folds),
                    // matching GNU's truncated fast path (src/xdisp.c:21210-21221).
                    LineWrapMode::Truncate => Some(line_start_above(
                        self.point_charpos,
                        lines_above_point,
                        self.accessible_start,
                        text,
                    ))
                    .filter(|&start| start > self.window_start)
                    .map_or(place_relative_to_point, commit),
                    // Wrapped lines (including 2-row wrapped lines in odd-height
                    // windows, mixed prose, and long jumps) can advance past
                    // `window_start` under buffer-line arithmetic while still
                    // landing point at the bottom or off-screen. Always move
                    // backward by display rows as GNU `move_it_vertically_backward`
                    // does (src/xdisp.c:21223).
                    LineWrapMode::Wrap => place_relative_to_point,
                }
            }
        }
    }
}

impl TextWindowFinishRequest {
    pub(crate) fn new(
        cell_origin: CellOrigin,
        regions: PresentedWindowRegions,
        mode_line_height: i64,
        header_line_height: i64,
        tab_line_height: i64,
    ) -> Self {
        Self {
            cell_origin,
            regions,
            mode_line_height,
            header_line_height,
            tab_line_height,
        }
    }

    pub(crate) fn finish_and_snapshot(
        self,
        state: TextWindowFinishState<'_>,
    ) -> TextWindowFinishOutput {
        let snapshot = state.finish_snapshot(
            self.cell_origin,
            self.regions,
            self.mode_line_height,
            self.header_line_height,
            self.tab_line_height,
        );
        TextWindowFinishOutput { snapshot }
    }
}

impl TextWindowVisibilityRetryOutcome {
    pub(crate) fn semantic_window_start(&self) -> i64 {
        self.start.semantic_window_start()
    }

    pub(crate) fn visible_end_lisp(&self) -> Option<LispCharPos1> {
        self.visible_end_lisp
    }

    pub(crate) fn point_beyond_visible_span(&self) -> bool {
        self.point_beyond_visible_span
    }

    pub(crate) fn forced_start_point_target(&self) -> Option<ForcedStartPointTarget> {
        self.forced_start_point_target
    }

    pub(crate) fn scroll_down_window_start(&self) -> Option<i64> {
        match self.scroll_down {
            ViewportDecision::Commit { window_start } => Some(window_start.get()),
            // A forced start never resolves the placement; its fallback still
            // says point is below the window, so point moves into it.
            ViewportDecision::PlaceRelativeToPoint {
                fallback_window_start,
                ..
            } => Some(fallback_window_start.get()),
            ViewportDecision::Keep | ViewportDecision::NeedMoreMeasurement(_) => None,
        }
    }

    pub(crate) fn viewport_decision(&self) -> ViewportDecision {
        self.scroll_down.clone()
    }

    pub(crate) fn start(&self) -> ViewportAttemptStart {
        self.start
    }

    pub(crate) fn point_row_window_start(&self) -> Option<i64> {
        self.point_row_window_start
    }

    pub(crate) fn point_line_window_start(&self) -> Option<i64> {
        self.point_line_window_start
    }

    pub(crate) fn retry_window_start(&self) -> Option<i64> {
        self.scroll_down_window_start()
            .or(self.point_row_window_start)
            .or(self.point_line_window_start)
    }
}

/// GNU `row_containing_pos (w, alt_pt, w->desired_matrix->rows, NULL, 0)`
/// (`src/xdisp.c:20797-20798, 22445-22515, 24941-25021`) on laid-out text rows.
///
/// Rejects partially visible rows (`row.y + row.height > text_area_bottom`,
/// matching GNU `MATRIX_ROW_BOTTOM_Y (row) > last_y`) and skips non-buffer
/// overlay string rows when
/// `alt_pt == end` so the subsequent buffer row owns the anchor.
fn row_containing_pos_for_force_start(
    rows: &[DisplayRowSnapshot],
    text_area_bottom: i64,
    alt_pt: LispCharPos1,
) -> Option<&DisplayRowSnapshot> {
    for (idx, row) in rows.iter().enumerate() {
        if row.y.saturating_add(row.height) > text_area_bottom {
            return None;
        }
        let Some(start) = row.start_buffer_pos else {
            continue;
        };
        let Some(end) = row.truncated_end_buffer_pos.or(row.end_buffer_pos) else {
            continue;
        };
        if alt_pt < start || alt_pt > end {
            continue;
        }
        if alt_pt == end
            && row.end_source.is_overlay_string()
            && rows
                .get(idx + 1)
                .and_then(|next| next.start_buffer_pos)
                .is_some_and(|next_start| next_start <= alt_pt)
        {
            continue;
        }
        return Some(row);
    }
    None
}

/// GNU `redisplay_window` `force_start` point target (`src/xdisp.c:3522-3523,
/// 20774-20804, 20866-20872`): when `w->cursor.vpos < 0` on a forced window
/// start, if `invisible_alt_pt` is `Some(alt_pt)` and lies on a fully visible
/// row `r`, use `new_vpos = MATRIX_ROW_BOTTOM_Y (r)`; otherwise fall back to
/// `new_vpos = window_box_height (w) / 2` (excluding header/tab/mode lines).
/// Walk from the first text row while `MATRIX_ROW_BOTTOM_Y (row) < new_vpos`
/// and move point to `MATRIX_ROW_START_CHARPOS (row)`.
pub(crate) fn forced_start_point_target_from_rows(
    rows: &[DisplayRowSnapshot],
    text_area_top: i64,
    text_area_bottom: i64,
    invisible_alt_pt: Option<LispCharPos1>,
) -> Option<ForcedStartPointTarget> {
    if rows.is_empty() {
        return None;
    }
    let text_area_height = text_area_bottom.saturating_sub(text_area_top);
    let new_vpos = invisible_alt_pt
        .and_then(|alt_pt| row_containing_pos_for_force_start(rows, text_area_bottom, alt_pt))
        .map(|row| row.y.saturating_add(row.height))
        .unwrap_or(text_area_height / 2);
    let mut idx = 0usize;
    while idx + 1 < rows.len() && rows[idx].y.saturating_add(rows[idx].height) < new_vpos {
        idx += 1;
    }
    let (matched_idx, start_pos) = rows
        .get(idx)
        .and_then(|row| row.start_buffer_pos.map(|pos| (idx, pos)))
        .or_else(|| {
            rows[..=idx]
                .iter()
                .enumerate()
                .rev()
                .find_map(|(row_idx, row)| row.start_buffer_pos.map(|pos| (row_idx, pos)))
        })
        .or_else(|| {
            rows.iter()
                .enumerate()
                .find_map(|(row_idx, row)| row.start_buffer_pos.map(|pos| (row_idx, pos)))
        })?;
    let row = &rows[matched_idx];
    Some(ForcedStartPointTarget {
        charpos: crate::coords::lisp_char_pos_to_layout_i64(start_pos),
        body_row_idx: matched_idx,
        row_fully_visible: row.y.saturating_add(row.height) <= text_area_bottom,
    })
}

#[cfg(test)]
#[path = "display_text_window_row_lifecycle/tests/display_text_window_row_lifecycle_test.rs"]
mod tests;
