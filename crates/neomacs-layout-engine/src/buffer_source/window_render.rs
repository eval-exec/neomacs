//! Buffer window source rendering requests and actions.
use crate::buffer_source::body_render::BufferSourceWalkSetupRequest;
#[cfg(test)]
pub(crate) use crate::buffer_source::display_property_render::BufferDisplayPropertyTextReplacementOutcome;
use crate::buffer_source::render_attempt::WindowPositionPublication;
pub(crate) use crate::buffer_source::render_attempt::{
    BufferSourceRenderAttemptContext, BufferSourceRenderAttemptOutcome,
};
use crate::buffer_source::render_plan::{BufferSourceDefaultFacePlan, BufferSourceOutputSetup};
use crate::buffer_source::window_geometry::{
    BufferWindowGeometryPlan, BufferWindowGeometryRequest, BufferWindowLocalDisplayPolicy,
};
use crate::buffer_source::window_source::{BufferWindowSourceRequest, ResolvedWindowStart};
use crate::display_row::face_environment::FrameFaces;
use crate::display_row::face_state::DisplayRowMeasurementMode;
use crate::display_row::metrics::DisplayRowFallbackMetrics;
use crate::display_status_line::{
    WindowChromeRowsPlan, max_mini_window_lines, max_mini_window_lines_for_buffer,
};
use crate::display_text_window_row_lifecycle::TallPointRowScrollMode;
use crate::neovm_bridge::{LayoutBufferView, RustBufferAccess};
use crate::types::{FrameParams, WindowParams};
use crate::viewport_resolution::ForwardViewportMeasurement;
use crate::window_layout::WindowLayoutBox;
use neovm_core::buffer::{BufferId, CharLen};
use neovm_core::window::{FrameId, WindowId};

/// Attempt-owned numeric read policy. An artificial horizon retry keeps
/// the exact admitted replay and reads its original window-row budget; it
/// does not repeat outer Lisp preparation or change process/TLS policy.
/// Each exclusive source walk owns its selector; independent mutators share no mutable state.
#[derive(Clone, Copy)]
enum SyncSourceRead {
    AllowHorizon,
    UncappedRetry,
}

/// Multiplier applied to visible columns when sizing the initial character
/// allowance for full-viewport `LineWrapMode::Truncate` walks and queries.
///
/// Unlike `LineWrapMode::Wrap` (where a 300-char line spans multiple visual
/// rows), a truncated line consumes at most one visual row regardless of line
/// length, so `(rows + 2) * cols + 1` systematically exhausts mid-viewport on
/// truncated long-line buffers (`scrolling-long-lines`, Magit `--graph` logs).
/// Widening the initial cap by 4x (clamped to [`MAX_TRUNCATED_INITIAL_BUDGET_CHARS`])
/// keeps initial reads strictly `O(rows * visible_cols)` and independent of
/// `hscroll`, while `RowsWithinChars` still cuts immediately at the
/// `(body_read_rows + 2)`-th preserved row-breaking newline on short lines.
const TRUNCATED_LINE_BUDGET_FACTOR: usize = 4;

/// Hard upper ceiling on the widened truncated-line initial character budget
/// (64 KiB, floored at `base_chars` if a giant viewport's unwrapped `1x` grid
/// already exceeds 64 KiB). Prevents wide frames or large `hscroll` values from
/// causing unbounded initial copies.
const MAX_TRUNCATED_INITIAL_BUDGET_CHARS: usize = 65_536;

/// How a bounded viewport read stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ViewportSourceReadMode {
    /// Tight geometry character allowance for single-position synchronous
    /// queries (`SynchronousQueryPosition`: `pos-visible-in-window-p`,
    /// `posn-at-point`). (`SynchronousQueryTextExtent` / `window-text-pixel-size`
    /// uses `WindowSourceExtent::AccessibleEnd` and bypasses bounded viewport
    /// reads altogether.)
    CharHorizon,
    /// Full-viewport character allowance for GUI pixel-height (`Pixels`) and
    /// GUI viewport (`Viewport`: `window-end`, `posn-at-x-y`) synchronous
    /// queries, where shorter faces can fit more display rows than
    /// `body_read_rows` so the read cannot cut at `body_read_rows + 2`
    /// newlines.
    ViewportCharHorizon,
    /// Stop after the row budget's preserved row-breaking newlines, never past
    /// the geometry character allowance. Used by plain live viewport walks and
    /// row-exact `SynchronousQueryEnd` queries (TTY `Pixels`/`Rows`/`Viewport`
    /// and GUI `Rows`). Reaching the allowance is a retryable `WindowChars`
    /// horizon, never an end of buffer.
    RowsWithinChars,
}

/// Acquisition allowance owned by one viewport render attempt. Its numeric
/// geometry estimate limits copied source, never ZV or visible geometry. Each
/// mutator grows its own allowance when the canonical walk needs more source.
///
/// Invariant: `WindowTextReadBudget::initial` is strictly `O(rows * visible_cols)`
/// (capped at `MAX_TRUNCATED_INITIAL_BUDGET_CHARS.max(base_chars)` for widened
/// truncated modes) and NEVER scales with `params.hscroll`.
#[derive(Clone, Copy)]
struct WindowTextReadBudget {
    chars: CharLen,
    mode: ViewportSourceReadMode,
}

impl WindowTextReadBudget {
    fn initial(params: &WindowParams, mode: ViewportSourceReadMode) -> Self {
        let cols = (params.text_bounds.width / params.char_width.max(1.0))
            .ceil()
            .max(1.0) as usize;
        let rows_with_slack = params.source_interpretation_rows().saturating_add(2);
        let base_chars = rows_with_slack
            .saturating_mul(cols)
            .saturating_add(1)
            .max(1);
        let chars = match (params.wrap_mode, mode) {
            (
                crate::types::LineWrapMode::Truncate,
                ViewportSourceReadMode::RowsWithinChars
                | ViewportSourceReadMode::ViewportCharHorizon,
            ) => rows_with_slack
                .saturating_mul(cols.saturating_mul(TRUNCATED_LINE_BUDGET_FACTOR))
                .saturating_add(1)
                .min(MAX_TRUNCATED_INITIAL_BUDGET_CHARS.max(base_chars))
                .max(1),
            (crate::types::LineWrapMode::Truncate, ViewportSourceReadMode::CharHorizon)
            | (crate::types::LineWrapMode::Wrap, _) => base_chars,
        };
        Self {
            chars: CharLen::new(chars),
            mode,
        }
    }

    fn grow(self) -> Self {
        Self {
            chars: CharLen::new(self.chars.get().saturating_mul(2)),
            // If a retry was triggered after a `WindowRows` cut (for example,
            // by a feature that collapsed newlines inside the row-bounded
            // slice), promote to `CharHorizon` so the doubled character budget
            // strictly advances past the previous `WindowRows` boundary.
            mode: ViewportSourceReadMode::CharHorizon,
        }
    }

    fn apply(self, request: BufferWindowSourceRequest) -> BufferWindowSourceRequest {
        match self.mode {
            ViewportSourceReadMode::CharHorizon => request.with_window_chars(self.chars),
            ViewportSourceReadMode::ViewportCharHorizon => {
                request.with_window_chars_within_stop(self.chars)
            }
            ViewportSourceReadMode::RowsWithinChars => request.with_window_rows_within(self.chars),
        }
    }
}

#[cfg(test)]
pub(crate) fn initial_viewport_read_budget_chars_for_test(
    params: &WindowParams,
    mode: &str,
) -> usize {
    let mode = match mode {
        "char_horizon" => ViewportSourceReadMode::CharHorizon,
        "viewport_char_horizon" => ViewportSourceReadMode::ViewportCharHorizon,
        "rows_within_chars" => ViewportSourceReadMode::RowsWithinChars,
        other => panic!("unknown viewport read mode {other}"),
    };
    WindowTextReadBudget::initial(params, mode).chars.get()
}

#[cfg(test)]
thread_local! {
    /// Force the initial viewport source allowance (tests only). Numeric
    /// witness for the bounded read and its re-acquisition; no Lisp state is
    /// retained and the shipping build has no such override.
    static VIEWPORT_READ_ALLOWANCE_OVERRIDE: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    /// Viewport source re-acquisitions on this thread (tests only).
    static VIEWPORT_READ_RETRIES: std::cell::Cell<u64> =
        const { std::cell::Cell::new(0) };
}

/// Force the initial viewport source allowance on this thread (tests only).
#[cfg(test)]
pub(crate) fn set_viewport_read_allowance_for_test(chars: Option<usize>) {
    VIEWPORT_READ_ALLOWANCE_OVERRIDE.with(|cell| cell.set(chars));
}

#[cfg(test)]
pub(crate) fn viewport_read_retries_for_test() -> u64 {
    VIEWPORT_READ_RETRIES.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn reset_viewport_read_retries_for_test() {
    VIEWPORT_READ_RETRIES.with(|cell| cell.set(0));
}

/// Retained chrome carried from a declined `cursor_only` replay into a
/// full-walk body pass (e.g. when `display (when ...)` required a body re-walk
/// without dirtying mode-lines).
///
/// Mirrors GNU `redisplay_window` (`src/xdisp.c:21424-21441`, `:21080-21083`):
/// chrome stays reusable only when `window_start` did not scroll and all four
/// `chrome_reuse_context` invariants remain intact at consumption time.
#[derive(Clone)]
pub(crate) struct FullWalkChromeCarry {
    pub(crate) chrome: crate::incremental_layout::RetainedChrome,
    pub(crate) expected_window_start: i64,
    pub(crate) expected_buffer_modified: bool,
    pub(crate) expected_redisplay_optimizations:
        Option<neovm_core::window::RedisplayOptimizationsRevision>,
}

pub(crate) struct BufferWindowRenderRequest<'a, B>
where
    B: LayoutBufferView,
{
    frame_id: FrameId,
    window_id: WindowId,
    params: &'a WindowParams,
    frame_params: &'a FrameParams,
    layout_box: &'a WindowLayoutBox,
    buffer_id: BufferId,
    buffer: &'a B,
    buffer_name: &'a str,
    reserve_right_border_col: bool,
    position_publication: WindowPositionPublication,
    /// Evaluate and measure chrome on this attempt. Set for a Position query's
    /// first pass; its measured-metric retry clears it.
    remeasure_chrome: bool,
    resolved_window_start: ResolvedWindowStart,
    forward_viewport_measurement: Option<ForwardViewportMeasurement>,
    tall_point_row_scroll_mode: TallPointRowScrollMode,
    full_walk_retained_chrome: Option<FullWalkChromeCarry>,
}

impl<'a, B> BufferWindowRenderRequest<'a, B>
where
    B: LayoutBufferView,
{
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        frame_id: FrameId,
        window_id: WindowId,
        params: &'a WindowParams,
        frame_params: &'a FrameParams,
        layout_box: &'a WindowLayoutBox,
        buffer_id: BufferId,
        buffer: &'a B,
        buffer_name: &'a str,
        reserve_right_border_col: bool,
        resolved_window_start: ResolvedWindowStart,
    ) -> Self {
        Self {
            frame_id,
            window_id,
            params,
            frame_params,
            layout_box,
            buffer_id,
            buffer,
            buffer_name,
            reserve_right_border_col,
            position_publication: WindowPositionPublication::Redisplay,
            remeasure_chrome: false,
            resolved_window_start,
            forward_viewport_measurement: None,
            tall_point_row_scroll_mode: TallPointRowScrollMode::default(),
            full_walk_retained_chrome: None,
        }
    }

    pub(crate) fn with_position_publication(
        mut self,
        publication: WindowPositionPublication,
    ) -> Self {
        self.position_publication = publication;
        self
    }

    pub(crate) fn with_remeasure_chrome(mut self, remeasure: bool) -> Self {
        self.remeasure_chrome = remeasure;
        self
    }

    pub(crate) fn with_forward_viewport_measurement(
        mut self,
        measurement: Option<ForwardViewportMeasurement>,
    ) -> Self {
        self.forward_viewport_measurement = measurement;
        self
    }

    pub(crate) fn with_tall_point_row_scroll_mode(mut self, mode: TallPointRowScrollMode) -> Self {
        self.tall_point_row_scroll_mode = mode;
        self
    }

    pub(crate) fn with_full_walk_retained_chrome(
        mut self,
        retained: Option<FullWalkChromeCarry>,
    ) -> Self {
        self.full_walk_retained_chrome = retained;
        self
    }

    /// A capped source that fails to synchronize retries here, after the
    /// leaf's fontification and display-when preparation. Re-entering the
    /// outer leaf would repeat fontification callbacks that leave fontified
    /// nil. No tail/chrome/end snapshot was published by the failed body.
    ///
    /// A bounded viewport read that runs out of source re-acquires here the
    /// same way, with its geometry allowance grown; the discarded attempt's
    /// unpublished window grid is dropped before the retaken body replaces it.
    pub(crate) fn render_into<FS: crate::neovm_bridge::FaceServices>(
        self,
        mut context: BufferSourceRenderAttemptContext<'_, '_, FS>,
        text_buf: &mut Vec<u8>,
        remaining_visibility_retries: usize,
        mut cursor_only: Option<crate::incremental_layout::CursorOnlyReplay>,
        scroll: Option<crate::incremental_layout::ScrollReplay>,
        pass_records: &mut crate::pass_records::PassRecords,
    ) -> BufferSourceRenderAttemptOutcome {
        if cursor_only.is_none()
            && let Some(mode) = self.viewport_source_read_mode(scroll.is_none())
        {
            // A live visibility/point retry re-enters the producer without
            // finishing the discarded attempt's window; its open grid was
            // never published, and the retaken body replaces it. Drop it so
            // the source-attempt checkpoint begins between completed windows.
            if let Some(owner) = context
                .output_mut()
                .output_target()
                .builder()
                .unpublished_window_grid_owner()
            {
                tracing::debug!(
                    "layout_window_rust: dropping unpublished grid window={} for window={}",
                    owner,
                    self.params.window_id
                );
                context
                    .output_mut()
                    .output_target()
                    .builder()
                    .discard_unpublished_window_grid(self.params.window_id as u64);
            }
            let mut budget = WindowTextReadBudget::initial(self.params, mode);
            #[cfg(test)]
            if let Some(chars) = VIEWPORT_READ_ALLOWANCE_OVERRIDE.with(std::cell::Cell::get) {
                budget.chars = CharLen::new(chars.max(1));
            }
            loop {
                let checkpoint = context
                    .output_mut()
                    .output_target()
                    .builder()
                    .capture_source_attempt_checkpoint(
                        neomacs_display_protocol::types::DisplayWindowId::new(
                            self.params.window_id,
                        ),
                    );
                let request = Self {
                    frame_id: self.frame_id,
                    window_id: self.window_id,
                    params: self.params,
                    frame_params: self.frame_params,
                    layout_box: self.layout_box,
                    buffer_id: self.buffer_id,
                    buffer: self.buffer,
                    buffer_name: self.buffer_name,
                    reserve_right_border_col: self.reserve_right_border_col,
                    position_publication: self.position_publication,
                    remeasure_chrome: self.remeasure_chrome,
                    resolved_window_start: self.resolved_window_start,
                    forward_viewport_measurement: self.forward_viewport_measurement.clone(),
                    tall_point_row_scroll_mode: self.tall_point_row_scroll_mode,
                    full_walk_retained_chrome: self.full_walk_retained_chrome.clone(),
                };
                let outcome = request.render_once(
                    context.reborrow(),
                    text_buf,
                    remaining_visibility_retries,
                    // A retained cursor-only body is consumed by its first
                    // attempt exactly once: it walks no source, so it can
                    // never exhaust the horizon, and a re-acquired body must
                    // be walked afresh.
                    cursor_only.take(),
                    None,
                    SyncSourceRead::AllowHorizon,
                    Some(budget),
                    pass_records,
                );
                if !matches!(
                    outcome,
                    BufferSourceRenderAttemptOutcome::QuerySourceHorizonExhausted
                ) {
                    return outcome;
                }
                context
                    .output_mut()
                    .output_target()
                    .builder()
                    .restore_source_attempt_checkpoint(checkpoint);
                #[cfg(test)]
                VIEWPORT_READ_RETRIES.with(|cell| cell.set(cell.get() + 1));
                budget = budget.grow();
            }
        }
        let uses_sync_budget = scroll
            .as_ref()
            .is_some_and(|replay| replay.edit && replay.sync.is_some())
            && crate::buffer_source::window_source::sync_source_budget_enabled();
        if !uses_sync_budget {
            return self.render_once(
                context,
                text_buf,
                remaining_visibility_retries,
                cursor_only,
                scroll,
                SyncSourceRead::AllowHorizon,
                None,
                pass_records,
            );
        }
        let full_request = Self {
            frame_id: self.frame_id,
            window_id: self.window_id,
            params: self.params,
            frame_params: self.frame_params,
            layout_box: self.layout_box,
            buffer_id: self.buffer_id,
            buffer: self.buffer,
            buffer_name: self.buffer_name,
            reserve_right_border_col: self.reserve_right_border_col,
            position_publication: self.position_publication,
            remeasure_chrome: self.remeasure_chrome,
            resolved_window_start: self.resolved_window_start,
            forward_viewport_measurement: self.forward_viewport_measurement.clone(),
            tall_point_row_scroll_mode: self.tall_point_row_scroll_mode,
            full_walk_retained_chrome: self.full_walk_retained_chrome.clone(),
        };
        let checkpoint = context
            .output_mut()
            .output_target()
            .builder()
            .capture_source_attempt_checkpoint(
                neomacs_display_protocol::types::DisplayWindowId::new(self.params.window_id),
            );
        let outcome = self.render_once(
            context.reborrow(),
            text_buf,
            remaining_visibility_retries,
            cursor_only,
            scroll,
            SyncSourceRead::AllowHorizon,
            None,
            pass_records,
        );
        if let BufferSourceRenderAttemptOutcome::SyncSourceHorizonExhausted { replay } = outcome {
            #[cfg(test)]
            crate::buffer_source::window_source::record_sync_source_budget_retry_for_test();
            context
                .output_mut()
                .output_target()
                .builder()
                .restore_source_attempt_checkpoint(checkpoint);
            // RetainedWindowKey does not own the buffer-local remapping
            // alist. A raw remap can leave admitted prefix glyphs resolved
            // against an older default/named face even though the namespace
            // generation is current. This rare retry must freshly resolve
            // every body face when remapping is present; restoring numeric
            // face IDs cannot establish those glyphs' semantic freshness.
            // Ordinary joined-line retries retain their exact edit replay.
            let replay = replay.filter(|_| {
                full_request
                    .buffer
                    .layout_buffer_local_value(crate::neovm_bridge::LayoutVar::FaceRemappingAlist)
                    .is_none_or(|alist| alist.is_nil())
            });
            full_request.render_once(
                context,
                text_buf,
                remaining_visibility_retries,
                None,
                replay.map(|replay| *replay),
                SyncSourceRead::UncappedRetry,
                None,
                pass_records,
            )
        } else {
            outcome
        }
    }

    /// The bounded source mode for this attempt, when its acquisition may be
    /// limited by the viewport geometry.
    ///
    /// - `SynchronousQueryEnd` (TTY `Pixels`/`Rows`/`Viewport`, and GUI `Rows`):
    ///   `RowsWithinChars`, cutting after `body_read_rows + 2` preserved
    ///   row-breaking newlines within the bounded character cap.
    /// - `SynchronousQueryEnd` (GUI `Pixels` and GUI `Viewport`):
    ///   `ViewportCharHorizon`, using the bounded character cap without a
    ///   row-count cut because shorter GUI faces can pack more rows.
    /// - `SynchronousQueryPosition` (`pos-visible-in-window-p`, `posn-at-point`):
    ///   `CharHorizon` (tight 1x geometry allowance).
    /// - Plain live viewport walk (no edit replay to synchronize):
    ///   `RowsWithinChars`.
    /// - `SynchronousQueryTextExtent` (`window-text-pixel-size`) and
    ///   mini-window `AccessibleEnd` walks return `None` (unbounded).
    fn viewport_source_read_mode(
        &self,
        plain_viewport_walk: bool,
    ) -> Option<ViewportSourceReadMode> {
        if self.params.source_extent != crate::types::WindowSourceExtent::Viewport
            // Selective indentation classification needs a complete indent.
            // Its current scanner has no incomplete-acquisition witness.
            || self.params.selective_display != 0
        {
            return None;
        }
        if self.position_publication.is_synchronous_query() {
            match self.position_publication {
                WindowPositionPublication::SynchronousQueryEnd
                    if !self.frame_params.window_system
                        || self.params.measurement_rows.is_some() =>
                {
                    Some(ViewportSourceReadMode::RowsWithinChars)
                }
                WindowPositionPublication::SynchronousQueryEnd => {
                    Some(ViewportSourceReadMode::ViewportCharHorizon)
                }
                _ => Some(ViewportSourceReadMode::CharHorizon),
            }
        } else if plain_viewport_walk {
            Some(ViewportSourceReadMode::RowsWithinChars)
        } else {
            None
        }
    }

    fn render_once<FS: crate::neovm_bridge::FaceServices>(
        self,
        context: BufferSourceRenderAttemptContext<'_, '_, FS>,
        text_buf: &mut Vec<u8>,
        remaining_visibility_retries: usize,
        cursor_only: Option<crate::incremental_layout::CursorOnlyReplay>,
        scroll: Option<crate::incremental_layout::ScrollReplay>,
        sync_source_read: SyncSourceRead,
        window_text_budget: Option<WindowTextReadBudget>,
        pass_records: &mut crate::pass_records::PassRecords,
    ) -> BufferSourceRenderAttemptOutcome {
        let Self {
            frame_id,
            window_id,
            params,
            frame_params,
            layout_box,
            buffer_id,
            buffer,
            buffer_name,
            reserve_right_border_col,
            position_publication,
            remeasure_chrome,
            resolved_window_start,
            forward_viewport_measurement,
            tall_point_row_scroll_mode,
            full_walk_retained_chrome,
        } = self;
        let mut state = context;
        let buf_access = RustBufferAccess::new(buffer);
        state.output_mut().install_cursor_effects(params);

        let char_w = params.char_width;
        let char_h = params.char_height;
        let window_metrics = DisplayRowFallbackMetrics::from_window_defaults(params);
        let local_display_policy = BufferWindowLocalDisplayPolicy::from_window(buffer, params);

        let mut default_face = state.with_face_services(|face_resolver, font_metrics| {
            BufferSourceDefaultFacePlan::new(
                face_resolver.resolver(),
                buffer,
                font_metrics,
                DisplayRowMeasurementMode::from_frame_window_system(frame_params.window_system),
                window_metrics,
            )
        });
        state.realize_face_for_display(default_face.face_mut());
        let default_resolved = default_face.face();

        // GNU derives `lnum_pixel_width` from glyphs produced with the
        // window-resolved line-number face, not from FRAME_COLUMN_WIDTH.  Plan
        // the widest line-number role Neomacs can emit so every row keeps one
        // stable buffer-text origin even when face remapping changes font size.
        let line_number_cell_width = if params.display_line_numbers.enabled() {
            state.with_face_services(|face_resolver, mut font_metrics| {
                let faces = FrameFaces::new(face_resolver).for_window(buffer);
                crate::display_row::walk_state::LineNumberTextPrefixFace::ALL
                    .into_iter()
                    .map(|role| faces.resolve_named_face(role.face_name()))
                    .map(|face| {
                        font_metrics.as_mut().map_or(char_w, |service| {
                            service
                                .font_metrics_for_selection(face.font_selection())
                                .char_width
                        })
                    })
                    .fold(char_w.max(1.0), f32::max)
            })
        } else {
            char_w
        };

        tracing::debug!(
            "layout font metrics: family={:?} weight={} italic={} size={} char_w={:.2} char_h={:.2} ascent={:.2} (window char_w={:.2} char_h={:.2})",
            default_resolved.font_family,
            default_resolved.font_weight,
            default_resolved.is_italic(),
            default_resolved.font_size,
            default_face.char_width(),
            default_face.row_height(),
            default_face.ascent(),
            char_w,
            char_h,
        );

        let chrome_plan = state.with_face_services(|face_resolver, _font_metrics| {
            WindowChromeRowsPlan::new(params, buffer, face_resolver.resolver())
        });
        let max_mini_window_rows = {
            let frame_rows = frame_params.height / char_h.max(1.0);
            if params.is_minibuffer() {
                max_mini_window_lines_for_buffer(state.output_mut().evaluator(), buffer, frame_rows)
            } else {
                max_mini_window_lines(state.output_mut().evaluator(), frame_rows)
            }
            .ceil()
            .max(1.0) as usize
        };
        let geometry_request = BufferWindowGeometryRequest::new(params, layout_box, char_w, char_h);
        let geometry_request = if params.is_minibuffer()
            && matches!(
                self.position_publication,
                WindowPositionPublication::Redisplay
                    | WindowPositionPublication::RedisplayResumedScrollHook
                    | WindowPositionPublication::RedisplayMiniEobFallback
            )
            && state
                .output_mut()
                .evaluator()
                .gnu_redisplay_transaction_active()
        {
            // GNU resize_mini_window already measured and committed allocation.
            // try_window now produces only its physical rows; extending this
            // walk to the sizing ceiling invokes virtual strings off screen.
            geometry_request
        } else {
            geometry_request.with_max_mini_window_rows(max_mini_window_rows)
        };
        let BufferWindowGeometryPlan {
            mut geometry,
            line_number_field,
        } = geometry_request.into_window_plan(
            &local_display_policy,
            &buf_access,
            resolved_window_start.get(),
            params.point,
            line_number_cell_width,
        );

        // Phase 2 pure-scroll: lay ONLY the newly-exposed rows. Start the body
        // walk at the exposed region (`walk_origin` + first row index); the
        // unchanged `walk_bottom_y` caps it at the walk stop — exactly the
        // newly-exposed row count. Chrome geometry is left intact (the mode-line
        // re-walks at the full-window bottom). The source reads from
        // `walk_start` so its text slice + byte indices align with the
        // walk, while the published positions later use the real window_start.
        if scroll.is_none()
            && params.window_system
            && !params.is_minibuffer()
            && params.measurement_rows.is_none()
            && params.measurement_pixels.is_none()
            && params.source_extent == crate::types::WindowSourceExtent::Viewport
        {
            let face_line = state.with_face_services(|resolver, mut font_metrics| {
                let metrics = font_metrics.as_mut()?;
                shorter_face_line_at_window_start(
                    buffer,
                    params.window_id as u64,
                    neovm_core::buffer::CharPos0::new(resolved_window_start.get().max(0) as usize),
                    default_resolved,
                    resolver.resolver().font_sizing(),
                    metrics,
                )
            });
            if let Some(face_line) = face_line {
                geometry.widen_body_for_shorter_face(face_line);
            }
        }

        let source_request = if let Some(scroll) = &scroll {
            // `scroll.exposed_text_y` is already the window-relative origin of
            // the first regenerated row (including any active `vscroll`). Keep
            // physical `geometry.text_y` immutable so EOB fillers, retry bounds,
            // and physical visibility checks stay anchored to the real text area.
            geometry.set_partial_replay_origin(params.bounds.y + scroll.exposed_text_y);
            geometry.display_text_row_base = scroll.exposed_row_base;
            // Phase 3 below-reuse: BOUND the walk to the edited line only — the
            // rows below it are reused (charpos-shifted) and supplied as reused
            // rows. Without this the walk would run to the window bottom and
            // overwrite the reused-below rows (no CPU saving + wrong positions).
            if scroll.bound_walk {
                geometry.max_rows = scroll.exposed_row_count;
            }
            // Exact partial reads do not run the viewport scrolling heuristic,
            // so there is no need to counterfeit point.  The request keeps the
            // real semantic point for line numbers and other row decoration.
            let request = BufferWindowSourceRequest::for_partial_walk(
                params,
                scroll.walk_start,
                geometry.max_rows,
            );
            if scroll.edit
                && matches!(sync_source_read, SyncSourceRead::AllowHorizon)
                && let Some(plan) = &scroll.sync
                && crate::buffer_source::window_source::sync_source_budget_enabled()
            {
                request.with_sync_stop(crate::types::LayoutCharPos0::new(
                    plan.conservative_source_position().get(),
                ))
            } else {
                request
            }
        } else {
            let source_rows = if params.measurement_pixels.is_some() {
                geometry.display_text_rows
            } else {
                geometry.max_rows
            };
            BufferWindowSourceRequest::from_window_params(params, source_rows)
                .with_body_read_rows(geometry.matrix_body_rows)
        };

        let source_request = match window_text_budget {
            Some(budget) => budget.apply(source_request),
            None => source_request,
        };

        let text_source = if cursor_only.is_some() {
            source_request.metadata_without_read(resolved_window_start, &buf_access)
        } else if scroll.is_some() {
            source_request.read_exact_into(&buf_access, text_buf)
        } else {
            source_request.read_resolved_into(resolved_window_start, &buf_access, text_buf)
        };
        let bytes_read = text_source.bytes_read();
        let text = if bytes_read > 0 {
            &text_buf[..bytes_read]
        } else {
            &[]
        };
        tracing::debug!(
            "  layout_window_rust id={}: text_y={:.1} text_h={:.1} max_rows={} bytes_read={}",
            params.window_id,
            geometry.text_y,
            geometry.text_height,
            geometry.max_rows,
            bytes_read
        );

        if geometry.text_width <= 0.0 {
            return BufferSourceRenderAttemptOutcome::Skipped;
        }

        // A non-minibuffer window laid out at a degenerate (<= 1 row) height is a
        // transient/probe pass (child-frame/posframe or frame resize in flight).
        // Disable the visibility scroll retries for it: the retry would scroll
        // window_start to point — which then PERSISTS and corrupts the real (tall)
        // window. Pairs with the forward-scroll guard in
        // `BufferWindowSourceRequest::should_forward_scroll_without_layout`.
        let remaining_visibility_retries = if scroll.as_ref().is_some_and(|replay| !replay.edit)
            || (geometry.max_rows <= 1 && !params.is_minibuffer())
        {
            // A genuine scroll consumes an authoritative window_start.
            // An edit can still discover that point needs a new viewport;
            // preserve its retry budget for the measured-row decision.
            0
        } else {
            remaining_visibility_retries
        };

        let reserve_right_border_col =
            reserve_right_border_col && params.measurement_width.is_none();
        let reserve_right_special_col = params.measurement_width.is_none()
            && !frame_params.window_system
            && params.right_fringe_width == 0.0;
        let mut walk_setup = BufferSourceWalkSetupRequest::from_window_geometry(
            text_source,
            params,
            &geometry,
            &local_display_policy,
            &default_face,
            reserve_right_border_col,
            reserve_right_special_col,
        )
        .into_setup();
        let text_append_surface = walk_setup.text_append_surface.clone();
        // `display_text_rows` is 1 for a growing AccessibleEnd grid while
        // `max_rows` stays the real walk budget. Use the widened slot count
        // only after a shorter face actually grew it.
        let walk_rows = if scroll.as_ref().is_some_and(|replay| replay.bound_walk) {
            geometry.max_rows
        } else if geometry.display_text_row_base > geometry.body_text_row_base {
            let remaining = geometry.remaining_body_rows();
            geometry
                .desired_matrix_rows
                .map(|rows| rows.saturating_sub(geometry.display_text_row_base))
                .unwrap_or(remaining)
                .max(remaining)
        } else if let Some(rows) = geometry.desired_matrix_rows {
            // Body row indices exclude top chrome; an actual attempt at total
            // matrix row N must reach the capacity retry before any tail work.
            geometry
                .matrix_body_rows
                .max(rows.saturating_sub(geometry.display_text_row_base))
        } else if geometry.matrix_body_rows <= geometry.display_text_rows {
            geometry.max_rows
        } else {
            geometry.matrix_body_rows
        };
        let output_setup = BufferSourceOutputSetup::from_window_geometry(
            frame_id,
            window_id,
            params,
            &geometry,
            layout_box,
            walk_rows,
            crate::output::window_request::TerminalBorderColumn::for_window(
                reserve_right_border_col,
            ),
            &walk_setup,
        )
        .with_position_publication(position_publication)
        .with_remeasure_chrome(remeasure_chrome);

        if geometry.text_height <= 0.0 {
            return output_setup.measure_chrome_for_empty_body(
                state,
                chrome_plan.render_request(
                    params,
                    *layout_box,
                    geometry.allocated_mode_line_row(),
                    reserve_right_border_col,
                    window_metrics,
                    buffer_name,
                ),
                params,
                pass_records,
            );
        }

        output_setup.render_body_attempt(
            &mut walk_setup,
            state,
            chrome_plan.render_request(
                params,
                *layout_box,
                geometry.allocated_mode_line_row(),
                reserve_right_border_col,
                window_metrics,
                buffer_name,
            ),
            pass_records,
            remaining_visibility_retries,
            forward_viewport_measurement,
            tall_point_row_scroll_mode,
            local_display_policy,
            line_number_field,
            &geometry,
            layout_box,
            buffer,
            buffer_id,
            text_source,
            params,
            &default_face,
            window_metrics,
            params.window_id as u64,
            &text_append_surface,
            reserve_right_special_col,
            reserve_right_border_col,
            text,
            &buf_access,
            cursor_only,
            scroll,
            full_walk_retained_chrome,
        )
    }
}

/// Line box of a `face` text property or window-applicable overlay (including
/// overlay `category` faces) at the window start, when that spec names a
/// height. Named faces and specs without `:height` stay `None`, so the
/// frame-font row count is unchanged.
pub(crate) fn shorter_face_line_at_window_start<B: crate::neovm_bridge::LayoutBufferView>(
    buffer: &B,
    window_id: u64,
    window_start: neovm_core::buffer::CharPos0,
    default_face: &crate::neovm_bridge::ResolvedFace,
    font_sizing: crate::font::sizing::FontSizing,
    metrics: &mut crate::font::metrics::FontMetricsService,
) -> Option<f32> {
    use neovm_core::emacs_core::Value;

    let start_byte = buffer.layout_char_pos_to_emacs_byte_pos(window_start);
    let face_lookup = crate::neovm_bridge::LayoutCharPropertyLookup::new(
        buffer,
        Value::symbol(&crate::fixed_symbols::FACE),
    );
    let mut probe_spec = |spec: &Value| -> Option<f32> {
        let (font_size, family) = face_spec_probe(spec, default_face.font_size, font_sizing)?;
        metrics
            .vertical_metrics_for_face_probe(
                'X',
                crate::font::metrics::RealizedFaceFontSelection::new(
                    family
                        .as_deref()
                        .unwrap_or(default_face.font_family.as_ref()),
                    default_face.font_weight,
                    default_face.is_italic(),
                    font_size,
                )
                .with_foundry(default_face.font_foundry.as_deref())
                .with_fontset_name(default_face.font_fontset.as_deref())
                .with_slant(default_face.font_slant)
                .with_width(default_face.font_width),
            )
            .map(|measured| measured.line_height)
    };
    let mut shortest = face_lookup
        .text_value_at(buffer, start_byte)
        .as_ref()
        .and_then(&mut probe_spec);
    let overlays = buffer.layout_overlays();
    for overlay in overlays
        .iter_overlays_at_emacs_byte_pos(start_byte)
        .take(32)
    {
        if !overlays.overlay_applies_to_window(overlay, Some(window_id)) {
            continue;
        }
        if let Some(height) = face_lookup
            .effective_overlay_value(buffer, overlay)
            .as_ref()
            .and_then(&mut probe_spec)
        {
            shortest = Some(shortest.map_or(height, |current| current.min(height)));
        }
    }
    shortest
}

fn face_spec_probe(
    spec: &neovm_core::emacs_core::Value,
    inherited_px: f32,
    font_sizing: crate::font::sizing::FontSizing,
) -> Option<(f32, Option<String>)> {
    if let Some(found) = probe_in_face_plist(spec, inherited_px, font_sizing) {
        return Some(found);
    }
    if spec.is_cons() && !is_face_keyword(spec.cons_car()) {
        let mut cursor = *spec;
        while cursor.is_cons() {
            if let Some(found) = face_spec_probe(&cursor.cons_car(), inherited_px, font_sizing) {
                return Some(found);
            }
            cursor = cursor.cons_cdr();
        }
    }
    None
}

fn probe_in_face_plist(
    spec: &neovm_core::emacs_core::Value,
    inherited_px: f32,
    font_sizing: crate::font::sizing::FontSizing,
) -> Option<(f32, Option<String>)> {
    if !spec.is_cons() || !is_face_keyword(spec.cons_car()) {
        return None;
    }
    let mut height_px = None;
    let mut family = None;
    let mut cursor = *spec;
    while cursor.is_cons() {
        let key = cursor.cons_car();
        let rest = cursor.cons_cdr();
        if !rest.is_cons() {
            return None;
        }
        let value = rest.cons_car();
        if height_px.is_none() && is_height_keyword(key) {
            if let Some(tenths) = value.as_fixnum() {
                let tenths = i32::try_from(tenths).ok()?;
                height_px = Some(font_sizing.face_height_to_layout_pixels(tenths));
            } else if let Some(factor) = value.as_float() {
                height_px = Some(inherited_px * factor as f32);
            } else {
                return None;
            }
        } else if family.is_none() && is_family_keyword(key) {
            if let Some(name) = value.as_utf8_str()
                && !name.is_empty()
            {
                family = Some(name.to_owned());
            }
        }
        cursor = rest.cons_cdr();
    }
    height_px.map(|px| (px, family))
}

/// Probe-only keyword test. Out of line, and it does not call
/// `is_bare_keyword`, `is_keyword_id`, or `intern`. A second caller of
/// `is_keyword_id` outlines that body out of `face_spec_is_plist`, and
/// interning from redisplay would make `intern-soft` observe a new symbol.
/// Identity is an already-interned keyword id via `lookup_interned`.
#[cold]
#[inline(never)]
fn is_face_keyword(value: neovm_core::emacs_core::Value) -> bool {
    let Some(id) = value.as_bare_symbol_id() else {
        return false;
    };
    let Some(name) = value.as_bare_symbol_name() else {
        return false;
    };
    if !name.starts_with(':') {
        return false;
    }
    neovm_core::emacs_core::intern::lookup_interned(name) == Some(id)
}

/// Probe-only `:height` test. Symbol id equality with the interned keyword,
/// not a name compare, and out of line for the same reason as
/// [`is_face_keyword`].
#[cold]
#[inline(never)]
fn is_height_keyword(value: neovm_core::emacs_core::Value) -> bool {
    let Some(id) = value.as_bare_symbol_id() else {
        return false;
    };
    neovm_core::emacs_core::intern::lookup_interned(":height") == Some(id)
}

/// Probe-only `:family` test. Same non-interning rule as [`is_height_keyword`].
#[cold]
#[inline(never)]
fn is_family_keyword(value: neovm_core::emacs_core::Value) -> bool {
    let Some(id) = value.as_bare_symbol_id() else {
        return false;
    };
    neovm_core::emacs_core::intern::lookup_interned(":family") == Some(id)
}

#[cfg(test)]
mod face_keyword_identity_tests {
    use super::{is_face_keyword, is_height_keyword};
    use neovm_core::emacs_core::Value;
    use neovm_core::emacs_core::intern::make_uninterned_symbol;

    /// An uninterned symbol named `:height` does not take the short-face path.
    /// The probe only grows the body-matrix slot count; face realization
    /// already matches keywords by id, so the drawn row is unchanged and a
    /// GNU redisplay pair would not observe this gate.
    #[test]
    fn uninterned_colon_height_does_not_open_the_short_face_path() {
        let uninterned = Value::from_sym_id(make_uninterned_symbol(":height"));
        assert!(!uninterned.is_bare_keyword());
        assert!(!is_face_keyword(uninterned));
        assert!(!is_height_keyword(uninterned));

        let height = Value::keyword(":height");
        assert!(is_face_keyword(height));
        assert!(is_height_keyword(height));
        assert!(is_face_keyword(Value::keyword(":weight")));
        assert!(!is_height_keyword(Value::keyword(":weight")));

        let unique = Value::from_sym_id(make_uninterned_symbol(":foo-probe-unique"));
        assert!(!is_face_keyword(unique));
        assert!(neovm_core::emacs_core::intern::lookup_interned(":foo-probe-unique").is_none());
    }
}

#[cfg(test)]
mod viewport_read_budget_tests {
    use super::{CharLen, ViewportSourceReadMode, WindowTextReadBudget};

    #[test]
    fn viewport_char_horizon_grow_promotes_to_char_horizon_914() {
        let initial = WindowTextReadBudget {
            chars: CharLen::new(512),
            mode: ViewportSourceReadMode::ViewportCharHorizon,
        };
        let grown = initial.grow();
        assert_eq!(grown.mode, ViewportSourceReadMode::CharHorizon);
        assert_eq!(grown.chars.get(), 1024);
    }
}
