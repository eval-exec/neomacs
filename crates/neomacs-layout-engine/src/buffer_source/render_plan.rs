//! Buffer source render plan construction and completion.

use crate::buffer_source::body_render::BufferSourceWalkSetup;
use crate::buffer_source::end_of_buffer_rows::EndOfBufferRowsFillRequest;
use crate::buffer_source::face_resolution::*;
use crate::buffer_source::fringe_arrows::TruncationContinuationFringeRequest;
use crate::buffer_source::loop_context::BufferSourceLoopRequestContext;
use crate::buffer_source::render_attempt::{
    BufferSourceRedisplayPublishRequest, BufferSourceRenderAttemptContext,
    BufferSourceRenderAttemptOutcome, BufferSourceRetryPlan, WindowPositionPublication,
};
use crate::buffer_source::tail_render::{
    BufferSourceBodyInstallContext, BufferSourceRetryBounds, BufferSourceTailRequestContext,
};
use crate::buffer_source::window_geometry::{BufferWindowGeometry, BufferWindowLocalDisplayPolicy};
use crate::buffer_source::window_source::BufferWindowSource;
use crate::display_cursor::{
    CursorGlyphFaceColors, CursorVisualColumnResolutionRequest, ResolvedBoxCursorPaint,
    ResolvedCursorCoordinatePair, cursor_style_for_window,
};
use crate::display_face_policy::{EffectiveWindowDefaultFace, WindowBlankFaces};
use crate::display_row::append_context::DisplayRowAppendSurface;
use crate::display_row::face_environment::FrameFaces;
use crate::display_row::face_state::{
    DisplayRowActiveFaceState, DisplayRowMeasurementMode, DisplayRowMeasurementPolicy,
};
use crate::display_row::geometry::{DisplayRowLimit, DisplayRowVisibilityLimit};
use crate::display_row::metrics::DisplayRowFallbackMetrics;
use crate::display_row::overlay_string::BufferOverlayStringTextRowRenderContext;
use crate::display_row::walk_state::{
    FaceScanCheckpoint, LineNumberFieldLayout, TallPointRowScrollContext,
};
use crate::display_status_line::{
    ChromeRowRenderServices, WindowChromeRowsRenderOutcome, WindowChromeRowsRenderRequest,
};
use crate::display_text_window_row_lifecycle::{
    TallPointRowScrollMode, TextWindowBeginRequest, TextWindowFinishState,
};
use crate::font::frame_fonts::FrameFonts;
use crate::frame_face_arena::FrameFaceAttempt;
use crate::incremental_layout::{
    CursorOnlyReplay, RetainedChrome, RetainedTextWindowCursor, ScrollReplay,
};
use crate::neovm_bridge::{FaceResolver, LayoutBufferView, ResolvedFace, RustBufferAccess};
use crate::types::WindowParams;
use crate::viewport_resolution::ForwardViewportMeasurement;
use crate::window_layout::{WindowChromeMetrics, WindowLayoutBox};
use crate::window_output::{
    TextWindowCursor, TextWindowCursorGeometry, TextWindowCursorRole, TextWindowCursorSlots,
    TextWindowOutputTarget, TextWindowRedisplayPositions, WindowOutputEmitter,
    publish_text_window_cursor, record_text_window_display_range, render_window_chrome_rows,
};
use neomacs_display_protocol::frame_glyphs::{
    CursorStyle, DisplaySlotId, GlyphRowRole, PhysCursor,
};
use neomacs_display_protocol::glyph_matrix::{FaceFillItem, GlyphRow, GlyphType};
use neomacs_display_protocol::types::{Color, DisplayWindowId, Rect};
use neovm_core::buffer::BufferId;
use neovm_core::window::display::WindowDisplayContextExt;
use neovm_core::window::{FrameId, WindowCursorSnapshot, WindowId};

/// Selects the one authoritative source for a window's chrome rows.
///
/// The variants make the three legal redisplay states explicit: rebuild the
/// rows from live Lisp, reuse rows admitted by an incremental replay, or keep
/// the already-reserved geometry for a synchronous query that must not run
/// status-line Lisp. In particular, there is no representable state that both
/// retains and rebuilds chrome.
enum WindowChromeRowSource<'chrome> {
    Recompute,
    /// Rebuild from live Lisp, but install the previous row wherever the
    /// evaluation renders the same (`NEOMACS_CHROME_MEMO`).
    RecomputeWithMemo(&'chrome crate::incremental_layout::chrome_memo::ChromeMemo),
    Retained(&'chrome RetainedChrome),
    PreserveReservedMetrics(WindowChromeMetrics),
}

impl<'chrome> WindowChromeRowSource<'chrome> {
    /// A replay's chrome source: its retained chrome, else its memo, else a
    /// plain rebuild.
    fn for_replay(
        retained: Option<&'chrome RetainedChrome>,
        memo: Option<&'chrome crate::incremental_layout::chrome_memo::ChromeMemo>,
    ) -> Self {
        match (retained, memo) {
            (Some(chrome), _) => Self::Retained(chrome),
            (None, Some(memo)) => Self::RecomputeWithMemo(memo),
            (None, None) => Self::Recompute,
        }
    }
}

/// Pre-chrome body-certificate failure (`freshness_before_window_chrome`).
/// Converts into [`BufferSourceRenderAttemptOutcome::LogicalInputsChanged`] so
/// non-chrome retries retain the shared frame-layout budget.
#[derive(Debug)]
struct LogicalInputsChanged;

impl From<LogicalInputsChanged> for BufferSourceRenderAttemptOutcome {
    fn from(_: LogicalInputsChanged) -> Self {
        Self::LogicalInputsChanged
    }
}

/// Window chrome evaluation invalidated the window's live source projection
/// (`WindowChromeRowsRenderOutcome::SourceInvalidated`). Converts into
/// [`BufferSourceRenderAttemptOutcome::ChromeSourceInvalidated`] so the frame
/// coordinator classifies it distinctly from pre-chrome body invalidations.
#[derive(Debug)]
struct ChromeSourceInvalidated;

impl From<ChromeSourceInvalidated> for BufferSourceRenderAttemptOutcome {
    fn from(_: ChromeSourceInvalidated) -> Self {
        Self::ChromeSourceInvalidated
    }
}

/// Resolve chrome production and translate an invalidated Lisp source into the
/// containing buffer attempt's retry contract in exactly one place.
fn render_or_retain_window_chrome(
    output: TextWindowOutputTarget<'_>,
    output_emitter: &mut WindowOutputEmitter,
    evaluator: &mut neovm_core::emacs_core::Context,
    request: WindowChromeRowsRenderRequest<'_, '_>,
    render_services: ChromeRowRenderServices<'_, '_>,
    source: WindowChromeRowSource<'_>,
    eval_mode: crate::display_status_line::WindowChromeEvalMode<'_>,
    pass_records: &mut crate::pass_records::PassRecords,
) -> Result<
    (
        WindowChromeMetrics,
        crate::attempt_freshness::LayoutLispAdmission,
    ),
    ChromeSourceInvalidated,
> {
    let _cursor_source_pause = crate::cursor_source_dependencies::pause();
    let memo = match source {
        WindowChromeRowSource::Recompute => None,
        WindowChromeRowSource::RecomputeWithMemo(memo) => Some(memo),
        WindowChromeRowSource::Retained(chrome) => {
            return Ok((
                crate::window_output::install_retained_window_chrome(
                    output,
                    output_emitter,
                    chrome,
                ),
                crate::attempt_freshness::LayoutLispAdmission::NativeOnly,
            ));
        }
        WindowChromeRowSource::PreserveReservedMetrics(metrics) => {
            return Ok((
                metrics,
                crate::attempt_freshness::LayoutLispAdmission::NativeOnly,
            ));
        }
    };
    match render_window_chrome_rows(
        output,
        output_emitter,
        evaluator,
        request,
        render_services,
        memo,
        eval_mode,
        pass_records,
    ) {
        WindowChromeRowsRenderOutcome::Rendered {
            metrics,
            lisp_admission,
        } => Ok((metrics, lisp_admission)),
        WindowChromeRowsRenderOutcome::SourceInvalidated => Err(ChromeSourceInvalidated),
    }
}

fn freshness_before_window_chrome(
    evaluator: &neovm_core::emacs_core::Context,
    frame_id: FrameId,
    params: &WindowParams,
    completion: &mut crate::buffer_source::render_attempt::BodyCompletionRequest<'_>,
) -> Result<crate::buffer_source::render_attempt::CompletedBodyCertificate, LogicalInputsChanged> {
    evaluator
        .window_layout_attempt_freshness(
            frame_id,
            WindowId(params.window_id as u64),
            BufferId(params.buffer_id),
        )
        .and_then(|attempt| completion.complete(attempt))
        .ok_or(LogicalInputsChanged)
}

pub(crate) struct BufferSourceOutputSetup {
    begin_request: TextWindowBeginRequest,
    row_visibility_limit: DisplayRowVisibilityLimit,
    row_limit: DisplayRowLimit,
    body_install_context: BufferSourceBodyInstallContext,
    retry_bounds: BufferSourceRetryBounds,
    position_publication: WindowPositionPublication,
    /// A Position query evaluates chrome on its first attempt. Its retry runs
    /// with the measured metrics already seeded into `WindowParams`, so chrome
    /// must not be evaluated a second time (GNU `pos_visible_p` evaluates once
    /// before walking the body).
    remeasure_chrome: bool,
}

#[cfg(test)]
#[path = "render_plan/tests/render_plan_test.rs"]
mod tests;

pub(crate) struct BufferSourceDefaultFacePlan {
    face: ResolvedFace,
    metrics: DisplayRowFallbackMetrics,
    measurement_policy: DisplayRowMeasurementPolicy,
}

/// Background ownership for one buffer window.
///
/// GNU's iterator always begins with the window's effective default face.  A
/// terminal-default background needs no explicit paint; every other effective
/// background must be published independently of whether the body is walked or
/// replayed.  Encoding that distinction here prevents an incremental path from
/// returning before it has restored the window-level paint contract.
#[derive(Clone, Debug)]
enum BufferWindowBackground<'a> {
    TerminalDefault,
    Resolved {
        face_id: neomacs_display_protocol::types::FaceId,
        face: &'a ResolvedFace,
    },
}

impl<'a> BufferWindowBackground<'a> {
    fn from_default_face(default_face: &'a EffectiveWindowDefaultFace) -> Self {
        let face = default_face.face();
        if face.use_default_background {
            Self::TerminalDefault
        } else {
            Self::Resolved {
                face_id: default_face.face_id(),
                face,
            }
        }
    }

    fn publish(
        &self,
        output: &mut TextWindowOutputTarget<'_>,
        params: &WindowParams,
        geometry: &BufferWindowGeometry,
        layout_box: &WindowLayoutBox,
    ) {
        let Self::Resolved { face_id, face } = self else {
            return;
        };
        if geometry.text_height <= 0.0 {
            return;
        }
        {
            let bound = output.builder().bind_resolved_face(*face_id, face);
            output.install_resolved_face(&bound, None)
        };
        output.builder().add_output_face_fill(FaceFillItem {
            window_id: DisplayWindowId::new(params.window_id),
            row_role: GlyphRowRole::Text,
            clip_rect: Some(params.bounds),
            bounds: Rect::new(
                params.bounds.x,
                // Window background always covers the full physical viewport
                // body (even when a partial replay starts its walk lower down).
                layout_box.body().y,
                params.bounds.width,
                geometry.text_height,
            ),
            face_id: *face_id,
        });
    }
}

/// Publish a fast-path (cursor-only / scroll / edit) window's re-decorated cursor
/// through the SAME production machinery a full rebuild uses
/// ([`publish_text_window_cursor`] → [`TextWindowCursorPublication`]), so the
/// frame's single overwritable phys-cursor slot is stored ONLY for the active
/// window while an inactive window gets its per-window (hollow) cursor artifact
/// instead — never the reverse.
///
/// The frame phys_cursor is one slot per frame; installing it unconditionally for
/// every fast-path window let a non-selected window clobber the selected window's
/// caret (split-window `C-x 3` + `C-p`: the selected window's cursor vanished).
/// Routing through the shared publication keeps the fast paths from drifting
/// from full redisplay. Both roles first use one resolved slot; the role enum
/// chooses only the transport afterward.
///
/// The typed variants distinguish a point-derived cursor that must be resolved
/// against the installed row from an accepted presentation that already owns
/// both output and display coordinates.
enum FastPathCursorPlacement {
    /// A point-derived cursor whose output-space seed still needs mapping onto
    /// the retained row's materialized glyph slots.
    Reconstructed {
        output_cursor: PhysCursor,
        char_width: f32,
    },
    /// A semantic display-string cursor retained with both coordinate
    /// identities from the accepted presentation.
    Retained(RetainedTextWindowCursor),
}

impl FastPathCursorPlacement {
    fn resolve(
        self,
        output: &mut TextWindowOutputTarget<'_>,
        text_area_left: f32,
    ) -> ResolvedFastPathCursorPlacement {
        match self {
            Self::Reconstructed {
                mut output_cursor,
                char_width,
            } => {
                let coordinates = match output
                    .builder()
                    .resolve_cursor_placement_after_row_decoration(&output_cursor, char_width)
                {
                    Some(placement) => {
                        let coordinates = placement.coordinates();
                        placement.apply_to(&mut output_cursor);
                        coordinates
                    }
                    // No retained row to measure (or the slot is outside the
                    // materialized text): fall back to the nominal cell grid.
                    None => {
                        let coordinates =
                            CursorVisualColumnResolutionRequest::from_cursor(&output_cursor)
                                .resolve_cursor_coordinates(
                                    output.builder().cursor_visual_column_context(),
                                )
                                .unwrap_or_else(|| {
                                    ResolvedCursorCoordinatePair::same(output_cursor.slot_id)
                                });
                        coordinates.apply_display_to(&mut output_cursor);
                        output_cursor.x =
                            text_area_left + f32::from(output_cursor.col) * char_width.max(1.0);
                        coordinates
                    }
                };
                ResolvedFastPathCursorPlacement {
                    presented: output_cursor,
                    coordinates,
                    output_snapshot: None,
                }
            }
            Self::Retained(retained) => ResolvedFastPathCursorPlacement {
                presented: retained.presented().clone(),
                coordinates: retained.coordinates(),
                output_snapshot: Some(retained.output_snapshot().clone()),
            },
        }
    }
}

/// A fast-path cursor after its one coordinate-pair resolution step.
///
/// Keeping the presentation and its validated pair named until publication
/// prevents replay code from reassembling interchangeable raw slot IDs.
struct ResolvedFastPathCursorPlacement {
    presented: PhysCursor,
    coordinates: ResolvedCursorCoordinatePair,
    output_snapshot: Option<WindowCursorSnapshot>,
}

fn publish_fast_path_cursor(
    output: &mut TextWindowOutputTarget<'_>,
    output_emitter: &mut WindowOutputEmitter,
    cursor: FastPathCursorPlacement,
    params: &WindowParams,
    text_area_left: f32,
    window_top: f32,
) {
    let cursor = cursor.resolve(output, text_area_left);
    let geometry = match cursor.output_snapshot {
        Some(snapshot) => TextWindowCursorGeometry::Retained(snapshot),
        None if params.cursor_follow_glyph => TextWindowCursorGeometry::Glyph,
        None => TextWindowCursorGeometry::Row,
    };
    publish_text_window_cursor(
        output.reborrow(),
        output_emitter,
        TextWindowCursor {
            role: TextWindowCursorRole::from_window_role(params.cursor_role),
            window_id: cursor.presented.window_id.get(),
            charpos: cursor.presented.charpos,
            slots: TextWindowCursorSlots::resolved(cursor.coordinates),
            x: cursor.presented.x,
            y: cursor.presented.y,
            width: cursor.presented.width,
            height: cursor.presented.height,
            ascent: cursor.presented.ascent,
            style: cursor.presented.style,
            color: cursor.presented.color,
            cursor_fg: cursor.presented.cursor_fg,
            text_area_left,
            window_top,
            grid_x_override: None,
        },
        geometry,
    );
}

fn replay_cursor_paint(
    output: &mut TextWindowOutputTarget<'_>,
    cursor_row: usize,
    point: usize,
    params: &WindowParams,
) -> ResolvedBoxCursorPaint {
    let fallback_face = CursorGlyphFaceColors::new(
        Color::from_pixel(params.default_fg),
        Color::from_pixel(params.default_bg),
    );
    let glyph_face_id = output
        .builder()
        .current_window_row(cursor_row)
        .and_then(|row| {
            crate::display_cursor::CursorVisualColumnResolutionRequest::point_glyph(row, point)
                .map(|glyph| glyph.face_id)
        });
    let glyph_face = glyph_face_id
        .and_then(|face_id| output.builder().output_face(face_id))
        .map(|face| CursorGlyphFaceColors::new(face.foreground, face.background))
        .unwrap_or(fallback_face);

    ResolvedBoxCursorPaint::resolve_gnu(
        Color::from_pixel(params.cursor_color),
        glyph_face,
        Color::from_pixel(params.cursor_foreground),
    )
}

/// Retained point glyphs keep their measured descent; a real newline is the
/// synthetic full-row glyph from GNU append_space_for_newline, including spacing.
fn retained_point_cursor_metrics(
    row: &GlyphRow,
    point: usize,
    buffer_newline: bool,
    measurement: DisplayRowMeasurementPolicy,
) -> Option<(f32, f32)> {
    if buffer_newline && !row.continued && point == row.end_charpos {
        return Some((row.height_px, row.ascent_px));
    }
    if let Some(glyph) =
        crate::display_cursor::CursorVisualColumnResolutionRequest::point_glyph(row, point)
    {
        if glyph.pixel_height > 0.0 {
            return Some((glyph.pixel_height, glyph.pixel_ascent));
        }
        if measurement.uses_concrete_font_geometry() {
            // Zero means unmeasured, not a zero-descent point font. Fresh
            // capture distinguishes active-face and special-glyph fallbacks;
            // without a measurement replay cannot prove either geometry.
            return None;
        }
    }
    Some((row.height_without_line_spacing(), row.ascent_px))
}

/// Publish an ordinary buffer-point selection without manufacturing paint or
/// font metrics. The caller must first exclude explicit string overrides.
fn publish_canonical_logical_cursor(
    output: &mut TextWindowOutputTarget<'_>,
    emitter: &mut WindowOutputEmitter,
    window_id: u64,
    row: usize,
    point: usize,
    text_area_left: f32,
    char_width: f32,
) -> bool {
    let Some(mut pixel_y) = output
        .builder()
        .current_window_row(row)
        .map(|row| row.pixel_y)
    else {
        return false;
    };
    // The retained empty ZV placeholder can still have y=0. As on painted
    // replay, its logical position must not precede the previous body row.
    if let Some(previous_bottom) = row
        .checked_sub(1)
        .and_then(|previous| output.builder().current_window_row(previous))
        .filter(|row| !row.role.is_chrome())
        .map(|row| row.pixel_y + row.height_px)
    {
        pixel_y = pixel_y.max(previous_bottom);
    }
    let Some(placement) = output.builder().resolve_finalized_cursor_placement(
        CursorVisualColumnResolutionRequest::new(window_id as i64, row, point),
        char_width,
    ) else {
        return false;
    };
    emitter.set_logical_cursor(
        neovm_core::window::WindowCursorPos {
            x: (placement.x() - text_area_left).round() as i64,
            y: pixel_y.round() as i64,
            row: row as i64,
            col: i64::from(placement.coordinates().output_col()),
        },
        placement.logical_dimensions(),
    );
    true
}

/// Publish a role-directed cursor on an installed scroll row. Return false
/// when retained point metrics cannot prove fresh-layout geometry.
#[allow(clippy::too_many_arguments)]
fn try_decorate_window_cursor(
    output: &mut TextWindowOutputTarget<'_>,
    output_emitter: &mut WindowOutputEmitter,
    window_id: u64,
    cursor_row: usize,
    point: usize,
    buffer_newline: bool,
    style: CursorStyle,
    params: &WindowParams,
    text_area_left: f32,
    window_top: f32,
    frame_char_width: f32,
    default_face_char_width: f32,
    default_height: f32,
    default_ascent: f32,
    measurement: DisplayRowMeasurementPolicy,
) -> bool {
    let (row_pixel_y, row_height, row_ascent, cursor_width) = match output
        .builder()
        .current_window_row(cursor_row)
    {
        Some(row) => {
            // Preserve buffer-default remapping in the glyphless insertion
            // fallback; the frame width describes grid geometry.
            let mut width = default_face_char_width;
            if let Some(glyph) =
                crate::display_cursor::CursorVisualColumnResolutionRequest::point_glyph(row, point)
            {
                width = crate::display_cursor::resolve_cursor_width(
                    style,
                    glyph.pixel_width,
                    matches!(glyph.glyph_type, GlyphType::Stretch { .. }),
                    params.x_stretch_cursor,
                    frame_char_width,
                );
            }
            let Some((face_height, face_ascent)) =
                retained_point_cursor_metrics(row, point, buffer_newline, measurement)
            else {
                return false;
            };
            let (y, height, ascent) = crate::display_cursor::resolve_cursor_vertical_metrics(
                row.pixel_y,
                face_height,
                face_ascent,
                row.height_px,
                row.ascent_px,
                default_height,
                row.ends_at_zv,
            );
            (y, height, ascent, width)
        }
        None => (0.0, default_height, default_ascent, default_face_char_width),
    };
    let window_id_i64 = window_id as i64;
    let paint = replay_cursor_paint(output, cursor_row, point, params);
    let cursor = PhysCursor {
        window_id: DisplayWindowId::new(window_id_i64),
        charpos: point,
        row: cursor_row,
        col: 0,
        slot_id: DisplaySlotId {
            window_id: DisplayWindowId::new(window_id_i64),
            row: cursor_row as u32,
            col: 0,
        },
        x: text_area_left,
        y: window_top + row_pixel_y,
        width: cursor_width,
        height: row_height,
        ascent: row_ascent,
        style,
        color: paint.background,
        cursor_fg: paint.glyph_foreground,
        anchor: None,
    };
    publish_fast_path_cursor(
        output,
        output_emitter,
        FastPathCursorPlacement::Reconstructed {
            output_cursor: cursor,
            char_width: frame_char_width,
        },
        params,
        text_area_left,
        window_top,
    );
    true
}

impl BufferSourceOutputSetup {
    pub(crate) fn from_window_geometry(
        frame_id: FrameId,
        window_id: WindowId,
        params: &WindowParams,
        geometry: &BufferWindowGeometry,
        layout_box: &WindowLayoutBox,
        max_rows: usize,
        terminal_border: crate::output::window_request::TerminalBorderColumn,
        walk_setup: &BufferSourceWalkSetup,
    ) -> Self {
        let mut setup = Self::new(
            frame_id,
            window_id,
            params.window_id as u64,
            geometry.display_text_row_base,
            geometry.matrix_body_rows,
            geometry.bottom_chrome_rows,
            geometry.matrix_columns.get(),
            params.bounds,
            params.text_bounds,
            layout_box.body(),
            params.selected,
            geometry.text_y,
            geometry.text_height,
            geometry.walk_bottom_y,
            max_rows,
            walk_setup,
        );
        setup.begin_request = setup
            .begin_request
            .with_source_extent(params.source_extent)
            .with_growing_row_capacity(params.measurement_pixels.is_some())
            .with_content_kind(params.snapshot_content_kind)
            .with_terminal_border(terminal_border)
            .with_bidi_paragraph_directions(params.bidi_paragraph_directions)
            .with_text_origin(crate::row_directions::WindowTextOrigin::of_params(params))
            .with_text_geometry_units(if params.window_system {
                neomacs_display_protocol::glyph_matrix::TextGeometryUnits::Pixels
            } else {
                neomacs_display_protocol::glyph_matrix::TextGeometryUnits::TerminalCells
            });
        setup.row_visibility_limit.allow_partial = params.window_system
            && !params.kind.is_minibuffer()
            && params.measurement_rows.is_none();
        if setup.row_visibility_limit.allow_partial
            && params.measurement_pixels.is_none()
            && params.source_extent == crate::types::WindowSourceExtent::Viewport
        {
            setup.row_visibility_limit.bottom_y = layout_box.body().bottom();
        }
        setup
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        frame_id: FrameId,
        window_id: WindowId,
        output_window_id: u64,
        display_text_row_base: usize,
        display_text_rows: usize,
        bottom_chrome_rows: usize,
        cols: usize,
        bounds: Rect,
        text_bounds: Rect,
        text_clip_bounds: Rect,
        selected: bool,
        text_y: f32,
        text_height: f32,
        walk_bottom_y: f32,
        max_rows: usize,
        walk_setup: &BufferSourceWalkSetup,
    ) -> BufferSourceOutputSetup {
        let output_cols = cols.max(1);
        BufferSourceOutputSetup {
            begin_request: TextWindowBeginRequest::new(
                frame_id,
                window_id,
                display_text_row_base,
                walk_setup.text_area_left,
                walk_setup.window_top,
                output_window_id,
                display_text_row_base + display_text_rows + bottom_chrome_rows,
                output_cols,
                bounds,
                text_bounds,
                text_clip_bounds,
                selected,
                walk_setup.row_geometry.display_text_row_begin(
                    display_text_row_base,
                    walk_setup.col,
                    walk_setup.x,
                    crate::types::LayoutCharPos0::new(walk_setup.charpos),
                ),
            ),
            row_visibility_limit: DisplayRowVisibilityLimit {
                allow_partial: false,
                max_rows,
                // Lifted to span `max_rows` for a minibuffer or vscrolled window
                // so the walk can emit content rows up to its shifted bottom
                // edge (see `BufferWindowGeometry::walk_bottom_y`).
                bottom_y: walk_bottom_y,
            },
            row_limit: DisplayRowLimit { max_rows },
            body_install_context: BufferSourceBodyInstallContext::new(
                output_window_id,
                display_text_row_base,
                output_cols,
            ),
            retry_bounds: BufferSourceRetryBounds::new(
                (text_y - walk_setup.window_top).round() as i64,
                (text_y + text_height - walk_setup.window_top).round() as i64,
            ),
            position_publication: WindowPositionPublication::Redisplay,
            remeasure_chrome: false,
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

    /// A retained chrome partition can consume the whole body after a resize.
    /// Its current format must still get a chance to shrink before we skip it.
    pub(crate) fn measure_chrome_for_empty_body<FS: crate::neovm_bridge::FaceServices>(
        self,
        state: BufferSourceRenderAttemptContext<'_, '_, FS>,
        request: WindowChromeRowsRenderRequest<'_, '_>,
        params: &WindowParams,
        pass_records: &mut crate::pass_records::PassRecords,
    ) -> BufferSourceRenderAttemptOutcome {
        let (
            mut output,
            mut font_metrics,
            face_resolver,
            mut face_ids,
            _,
            mut body_completion,
            chrome_eval_mode,
            _,
        ) = state.into_parts();
        if !self.remeasure_chrome
            || !self.position_publication.remeasures_chrome()
            || neovm_core::emacs_core::xdisp::mode_line_display_active(output.evaluator())
        {
            return BufferSourceRenderAttemptOutcome::Skipped;
        }
        let freshness_before_chrome = match freshness_before_window_chrome(
            output.evaluator(),
            self.begin_request.frame_id(),
            params,
            &mut body_completion,
        ) {
            Ok(freshness) => freshness,
            Err(changed) => return changed.into(),
        };
        let window_id = self.begin_request.window_id();
        let mut emitter = output.begin_text_window_output(self.begin_request);
        let (mut output, evaluator) = output.into_parts();
        let services = ChromeRowRenderServices::new(
            font_metrics.reborrow(),
            face_resolver.resolver(),
            &mut face_ids,
            crate::string_property_snapshot::StringSourceRootScope::Rooted(
                evaluator.owned_root_retainer(),
            ),
            params.overline_margin,
        )
        .with_pending_sync_images(params.pending_sync_images.clone());
        let measured = render_or_retain_window_chrome(
            output.reborrow(),
            &mut emitter,
            evaluator,
            request,
            services,
            WindowChromeRowSource::Recompute,
            chrome_eval_mode,
            pass_records,
        );
        // This query needs chrome metrics, never a chrome-only presentation.
        // Discard its scratch grid on success and source invalidation alike;
        // closing it would publish rows without a finished window snapshot.
        output
            .builder()
            .discard_unpublished_window_grid(window_id.0);
        match measured {
            Ok((measured, chrome_lisp_admission)) => {
                BufferSourceRenderAttemptOutcome::EmptyBodyChromeMeasured {
                    measured,
                    freshness_before_chrome,
                    chrome_lisp_admission,
                }
            }
            Err(changed) => changed.into(),
        }
    }
}

impl BufferSourceDefaultFacePlan {
    pub(crate) fn new(
        face_resolver: &FaceResolver,
        buffer: &impl LayoutBufferView,
        mut font_metrics: FrameFonts<'_>,
        measurement_mode: DisplayRowMeasurementMode,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) -> Self {
        let face = face_resolver.resolve_buffer_default_face(buffer);
        let metrics = if measurement_mode.uses_concrete_font_geometry()
            && let Some(service) = font_metrics.as_mut()
        {
            let metrics = service.font_metrics_for_selection(face.font_selection());
            DisplayRowFallbackMetrics::from_font_metrics(metrics)
        } else {
            fallback_metrics
        };

        Self {
            face,
            metrics,
            measurement_policy: DisplayRowMeasurementPolicy::for_mode(measurement_mode),
        }
    }

    pub(crate) fn face(&self) -> &ResolvedFace {
        &self.face
    }

    pub(crate) fn face_mut(&mut self) -> &mut ResolvedFace {
        &mut self.face
    }

    /// Reserve the effective display identity of this buffer's default face.
    ///
    /// The basic `default` face owns the canonical frame ID only while buffer
    /// face remapping leaves its realized rendering unchanged. A remapped
    /// default is a distinct realized face and must receive a dynamic ID before
    /// any leading synthetic glyph can publish it.
    pub(crate) fn reserve_effective_face(
        &self,
        face_resolver: &FaceResolver,
        face_ids: &mut FrameFaceAttempt,
    ) -> EffectiveWindowDefaultFace {
        EffectiveWindowDefaultFace::resolve(face_resolver, &self.face, face_ids)
    }

    pub(crate) fn char_width(&self) -> f32 {
        self.metrics.char_width()
    }

    pub(crate) fn row_height(&self) -> f32 {
        self.metrics.row_height()
    }

    pub(crate) fn ascent(&self) -> f32 {
        self.metrics.ascent()
    }

    pub(crate) fn metrics(&self) -> DisplayRowFallbackMetrics {
        self.metrics
    }

    pub(crate) fn row_metrics_for_body_width(&self, char_width: f32) -> DisplayRowFallbackMetrics {
        self.metrics
            .with_extents(char_width, self.metrics.row_height())
    }

    pub(crate) fn measurement_policy(&self) -> DisplayRowMeasurementPolicy {
        self.measurement_policy
    }
}

impl BufferSourceOutputSetup {
    #[cfg(test)]
    pub(crate) fn row_visibility_limit(&self) -> DisplayRowVisibilityLimit {
        self.row_visibility_limit
    }

    #[cfg(test)]
    pub(crate) fn row_limit(&self) -> DisplayRowLimit {
        self.row_limit
    }

    #[cfg(test)]
    pub(crate) fn body_install_context(&self) -> BufferSourceBodyInstallContext {
        self.body_install_context
    }

    #[cfg(test)]
    pub(crate) fn retry_bounds(&self) -> BufferSourceRetryBounds {
        self.retry_bounds
    }

    #[allow(clippy::too_many_arguments)]
    /// Render a window body using eligible retained-row replay or source layout,
    /// returning the resulting installation or retry outcome.
    pub(crate) fn render_body_attempt<
        'a,
        'surface,
        'buf,
        B,
        FS: crate::neovm_bridge::FaceServices,
    >(
        mut self,
        walk_setup: &mut BufferSourceWalkSetup,
        state: BufferSourceRenderAttemptContext<'_, '_, FS>,
        chrome_request: WindowChromeRowsRenderRequest<'_, '_>,
        pass_records: &mut crate::pass_records::PassRecords,
        remaining_visibility_retries: usize,
        forward_viewport_measurement: Option<ForwardViewportMeasurement>,
        tall_point_row_scroll_mode: TallPointRowScrollMode,
        local_display_policy: BufferWindowLocalDisplayPolicy,
        line_number_field: LineNumberFieldLayout,
        geometry: &BufferWindowGeometry,
        layout_box: &WindowLayoutBox,
        buffer: &'a B,
        buffer_id: BufferId,
        source: BufferWindowSource,
        params: &'a WindowParams,
        default_face: &'a BufferSourceDefaultFacePlan,
        window_metrics: DisplayRowFallbackMetrics,
        output_window_id: u64,
        append_surface: &'surface DisplayRowAppendSurface,
        reserve_right_special_col: bool,
        reserve_right_border_col: bool,
        text: &'a [u8],
        buf_access: &RustBufferAccess<'buf, B>,
        cursor_only: Option<CursorOnlyReplay>,
        scroll: Option<ScrollReplay>,
        full_walk_retained_chrome: Option<crate::buffer_source::window_render::FullWalkChromeCarry>,
    ) -> BufferSourceRenderAttemptOutcome
    where
        B: LayoutBufferView,
    {
        let (
            mut output,
            mut font_metrics,
            face_resolver,
            mut face_ids,
            window_snapshot,
            mut body_completion,
            chrome_eval_mode,
            saved_force_start_point,
        ) = state.into_parts();
        let retry_checkpoint = output.capture_retry_checkpoint();
        let effective_default_face =
            default_face.reserve_effective_face(face_resolver.resolver(), &mut face_ids);
        let default_face_id = effective_default_face.face_id();
        BufferWindowBackground::from_default_face(&effective_default_face).publish(
            &mut output.output_target(),
            params,
            geometry,
            layout_box,
        );
        let blank_faces = WindowBlankFaces::resolve(
            effective_default_face,
            face_resolver.resolver(),
            buffer,
            params,
            &mut face_ids,
        );
        blank_faces
            .margin()
            .publish(&mut output.output_target(), params, layout_box);
        self.begin_request = self
            .begin_request
            .with_margin_blanks(blank_faces.margin().blanks());

        let has_overlays = !buffer.layout_overlays().is_empty();
        // Live, complete source absence is stronger than glyph provenance:
        // even a string emitting only synthetic/control primitives may override point.
        // This is O(1), excludes category/alias properties too, and caches no
        // mutable string-property claim under buffer ticks.
        let canonical_buffer_cursor = cursor_only
            .as_ref()
            .is_some_and(|replay| replay.ordinary_cursor_source.is_some())
            || (buffer.layout_text_props_is_empty()
                && !has_overlays
                && !local_display_policy.has_prefix()
                && !buffer
                    .layout_buffer_local_value(
                        crate::neovm_bridge::LayoutVar::DefaultTextProperties,
                    )
                    .is_some_and(|value| value.is_cons()));
        let face_resolution = BufferSourceFaceResolutionContext::new(
            buffer,
            face_resolver.resolver(),
            default_face.measurement_policy(),
            default_face.face(),
            default_face_id,
            default_face.metrics(),
            window_metrics,
            params.image_scale_environment,
        );
        let row_fallback_metrics = default_face.row_metrics_for_body_width(geometry.char_width);
        let row_prelude_context =
            local_display_policy.row_prelude_context(line_number_field, row_fallback_metrics);
        let overlay_text_row = BufferOverlayStringTextRowRenderContext::new(
            has_overlays,
            output_window_id,
            append_surface,
            row_fallback_metrics,
            // Overlay-string rows share the body row grid, so they start from the
            // same vscroll-shifted origin (`text_y - vscroll`) as the buffer walk.
            geometry.row_origin_y(),
            self.body_install_context.display_text_row_base(),
            self.row_visibility_limit.max_rows,
        )
        .with_row_visibility_limit(self.row_visibility_limit)
        .with_continuation_row_prelude(row_prelude_context, params);
        let loop_context = BufferSourceLoopRequestContext::new(
            buffer_id,
            source.text_start_byte(),
            source.accessible_end(),
            source.point_charpos(),
            params,
            geometry.content_x,
            local_display_policy.has_prefix(),
            row_fallback_metrics,
            self.row_visibility_limit,
            walk_setup.row_geometry_defaults,
            self.body_install_context.display_text_row_base(),
            self.row_visibility_limit.max_rows,
            self.row_limit,
            // Frame background = default-face background pixel. Used to gate the
            // trailing `:extend` fill (GNU extend_face_to_end_of_line): a fill
            // whose bg equals the frame bg is a visual no-op and is skipped.
            Color::from_pixel(default_face.face().bg),
        )
        .with_read_boundary(source.read_boundary())
        .with_walk_end(source.walk_end())
        .with_desired_matrix_rows(
            matches!(
                self.position_publication,
                WindowPositionPublication::Redisplay
                    | WindowPositionPublication::RedisplayResumedScrollHook
            )
            .then_some(geometry.desired_matrix_rows)
            .flatten(),
        );
        let fallback_metrics = default_face.metrics();
        let tail_context = BufferSourceTailRequestContext::new(
            params,
            source.window_start(),
            source.accessible_start(),
            source.accessible_end(),
            self.body_install_context.display_text_row_base(),
            walk_setup.text_area_left,
            walk_setup.window_top,
            geometry.text_y,
            geometry.text_height,
            geometry.char_width,
            geometry.char_height,
            self.row_limit,
            self.retry_bounds,
            forward_viewport_measurement,
            tall_point_row_scroll_mode,
            self.body_install_context,
            reserve_right_special_col,
            reserve_right_border_col,
            default_face_id,
            default_face.face(),
            neovm_core::window::geometry::CellOrigin::new(params.left_col, params.top_line),
            layout_box.regions(),
        );
        let publish_request = BufferSourceRedisplayPublishRequest::new(
            self.begin_request.frame_id(),
            self.begin_request.window_id(),
            source.accessible_end_position(),
            self.position_publication,
        );

        // --- Phase 1 cursor-only fast path ---
        //
        // Point moved but every other layout input + the neovm-core invalidation
        // ticks are unchanged: install the retained body rows verbatim instead of
        // walking the buffer, re-decorate only the cursor, and fall through to the
        // SAME chrome + finish path. The output is byte-identical to a full
        // rebuild (honest layering, spec §4.6) — the win is skipping fontify /
        // shaping / measurement for the body.
        if let Some(mut replay) = cursor_only {
            // Row coverage cannot establish an explicit selection, regardless
            // of paint visibility. Moved authority needs a fresh source walk.
            if replay.retained_logical_cursor.is_none() && !canonical_buffer_cursor {
                output.restore_retry_checkpoint(retry_checkpoint);
                return BufferSourceRenderAttemptOutcome::ReplayMispredicted;
            }
            // Taken before the replay's rows are moved into the grid below.
            let retained_chrome = replay.chrome.take();
            let chrome_memo = replay.chrome_memo.take();
            let mut output_emitter = output.begin_text_window_output(self.begin_request);
            if let Some(logical) = replay.retained_logical_cursor.take() {
                output_emitter.set_logical_cursor(logical.position, logical.dimensions);
            }

            // Capture the point glyph's metrics from the new cursor row before the
            // rows are moved into the grid (fall back to the window face metrics
            // when point is at EOL / on hidden text with no glyph of its own).
            // Combine row ascent with the point face's descent through the
            // canonical cursor geometry rule. Width comes from the point glyph.
            // Fall back to row metrics at EOL or hidden text without a glyph.
            // A newline has no semantic point glyph. Preserve the remapped
            // default width for that insertion fallback, independently of the
            // frame grid (the ordinary newline inherits this default font).
            let mut cursor_width = default_face.char_width();
            let mut cursor_stretch_like = false;
            let mut cursor_height = geometry.char_height;
            let mut cursor_ascent = window_metrics.ascent();
            let mut cursor_row_pixel_y = 0.0_f32;
            // Body rows are in matrix (top-to-bottom) order; track the bottom
            // edge of the row above the cursor row.
            let mut prev_row_bottom = 0.0_f32;
            for (idx, row) in &replay.body_rows {
                if *idx == replay.new_cursor_row_index {
                    // The retained empty end-of-buffer placeholder row (point at
                    // the empty last line / ZV) can carry a stale `pixel_y` of 0
                    // because its geometry is not advanced from the running y
                    // during the layout walk. Trusting it verbatim placed the
                    // cursor at `window_top` — the whole "C-p then C-n at the last
                    // line jumps the cursor to line 1" bug. Clamp to the bottom of
                    // the row above so the cursor lands on its real line; a genuine
                    // top row (no row above) keeps `pixel_y` via `prev_row_bottom`
                    // starting at 0. The full-rebuild path is unaffected: it
                    // captures the cursor y during emission from `row_geometry`.
                    cursor_row_pixel_y = row.pixel_y.max(prev_row_bottom);
                    if let Some(glyph) =
                        crate::display_cursor::CursorVisualColumnResolutionRequest::point_glyph(
                            row,
                            replay.new_point as usize,
                        )
                    {
                        cursor_width = glyph.pixel_width;
                        cursor_stretch_like = matches!(glyph.glyph_type, GlyphType::Stretch { .. });
                    }
                    if replay.retained_cursor.is_none() && cursor_style_for_window(params).is_some()
                    {
                        let buffer_newline = buf_access
                            .byte_at(buf_access.charpos_to_bytepos(replay.new_point))
                            == Some(b'\n');
                        let Some((face_height, face_ascent)) = retained_point_cursor_metrics(
                            row,
                            replay.new_point as usize,
                            buffer_newline,
                            default_face.measurement_policy(),
                        ) else {
                            output.restore_retry_checkpoint(retry_checkpoint);
                            return BufferSourceRenderAttemptOutcome::ReplayMispredicted;
                        };
                        let (y, height, ascent) =
                            crate::display_cursor::resolve_cursor_vertical_metrics(
                                cursor_row_pixel_y,
                                face_height,
                                face_ascent,
                                row.height_px,
                                row.ascent_px,
                                geometry.char_height,
                                row.ends_at_zv,
                            );
                        cursor_row_pixel_y = y;
                        cursor_height = height;
                        cursor_ascent = ascent;
                    }
                }
                prev_row_bottom = row.pixel_y + row.height_px;
            }

            let (mut output, evaluator) = output.into_parts();
            // Phase A admitted every replaying window's retained faces and
            // reserved their complete frame-wide ID range before any fresh face
            // allocation. This window can now install rows without mutating the
            // namespace behind glyphs emitted by an earlier sibling.
            let mut render_services = ChromeRowRenderServices::new(
                font_metrics.reborrow(),
                face_resolver.resolver(),
                &mut face_ids,
                crate::string_property_snapshot::StringSourceRootScope::Rooted(
                    evaluator.owned_root_retainer(),
                ),
                params.overline_margin,
            )
            .with_pending_sync_images(params.pending_sync_images.clone());

            // Install retained body rows verbatim (already bidi-finalized), with
            // the prior cursor decoration stripped — the new cursor is set below.
            for (idx, row) in replay.body_rows {
                // Verbatim install is a refcount bump; only a row still
                // carrying the prior cursor decoration pays a copy to strip
                // it (the new cursor is set below).
                let row = if row.cursor_col.is_some() || row.cursor_type.is_some() {
                    let mut stripped = neomacs_display_protocol::GlyphRow::clone(&row);
                    stripped.cursor_col = None;
                    stripped.cursor_type = None;
                    stripped.keep_appearance_of(&row);
                    neomacs_display_protocol::glyph_matrix::MatrixRow::new(stripped)
                } else {
                    row
                };
                output.builder().install_finalized_output_row(idx, row);
            }

            // Seed the emitter's point-independent body half, then publish the
            // (unchanged) redisplay positions for the mode-line chrome.
            output_emitter.note_window_line_number_cols(i64::from(line_number_field.columns()));
            if replay.reused_line_number_pixel_width > 0 {
                output_emitter
                    .note_window_line_number_pixels(replay.reused_line_number_pixel_width as f32);
            }
            output_emitter
                .note_window_line_number_row_capacity(line_number_field.row_capacity() as i64);
            output_emitter.seed_cursor_only_body(
                replay.body_row_snapshots,
                replay.points,
                replay.point_rows,
            );
            output_emitter.reuse_display_strings(replay.display_strings);
            let char_to_byte = |pos: neovm_core::buffer::CharPos0| {
                neovm_core::buffer::EmacsBytePos::new(
                    buf_access.charpos_to_bytepos(pos.get() as i64) as usize,
                )
            };
            let redisplay_positions = TextWindowRedisplayPositions::from_output_rows(
                &output_emitter,
                tail_context.window_start,
                source.walk_end(),
                char_to_byte,
            );
            record_text_window_display_range(
                output.reborrow(),
                redisplay_positions.display_range(output_window_id),
            );
            publish_request.publish_window_end(evaluator, redisplay_positions);

            // Re-decorate the cursor. When point is unchanged, preserve the
            // authoritative presented placement captured by the full walk; it
            // may come from a display-string `cursor` property and therefore
            // intentionally differ from the buffer-point column. When point
            // moved, resolve a fresh buffer-point placement on the retained row.
            let window_id_i64 = output_window_id as i64;
            let display_window_id = DisplayWindowId::new(window_id_i64);
            // Cursor visibility/style belongs to current window policy, not
            // retained row decoration: absent decoration must stay absent.
            if !output_emitter.has_logical_cursor()
                && canonical_buffer_cursor
                && !publish_canonical_logical_cursor(
                    &mut output,
                    &mut output_emitter,
                    output_window_id,
                    replay.new_cursor_row_index,
                    replay.new_point as usize,
                    walk_setup.text_area_left,
                    geometry.char_width,
                )
            {
                crate::window_output::restore_text_window_retry_checkpoint(
                    output.reborrow(),
                    retry_checkpoint,
                );
                return BufferSourceRenderAttemptOutcome::ReplayMispredicted;
            }
            if let Some(style) = cursor_style_for_window(params) {
                let cursor = if let Some(retained) = replay.retained_cursor.as_ref() {
                    FastPathCursorPlacement::Retained(retained.clone())
                } else {
                    let paint = replay_cursor_paint(
                        &mut output,
                        replay.new_cursor_row_index,
                        replay.new_point as usize,
                        params,
                    );
                    let cursor = PhysCursor {
                        window_id: display_window_id,
                        charpos: replay.new_point as usize,
                        row: replay.new_cursor_row_index,
                        col: 0,
                        slot_id: DisplaySlotId {
                            window_id: display_window_id,
                            row: replay.new_cursor_row_index as u32,
                            col: 0,
                        },
                        x: walk_setup.text_area_left,
                        y: walk_setup.window_top + cursor_row_pixel_y,
                        width: crate::display_cursor::resolve_cursor_width(
                            style,
                            cursor_width,
                            cursor_stretch_like,
                            params.x_stretch_cursor,
                            geometry.char_width,
                        ),
                        height: cursor_height,
                        ascent: cursor_ascent,
                        style,
                        color: paint.background,
                        cursor_fg: paint.glyph_foreground,
                        anchor: None,
                    };
                    FastPathCursorPlacement::Reconstructed {
                        output_cursor: cursor,
                        char_width: geometry.char_width,
                    }
                };
                // Publish through the shared role-directed machinery so a non-selected
                // window in a split never clobbers the selected window's frame
                // phys-cursor (see `publish_fast_path_cursor`).
                publish_fast_path_cursor(
                    &mut output,
                    &mut output_emitter,
                    cursor,
                    params,
                    walk_setup.text_area_left,
                    walk_setup.window_top,
                );
            }

            // Check overlay view usability as the body walk seals, before
            // chrome Lisp: a range view may have underflowed/exhausted, or a
            // live view may have gone stale before/during the body walk.
            // Late chrome mutations do not rewind completed body rows (GNU
            // `xdisp.c:21419-21483`), and chrome never reads `buffer.layout_overlays()`.
            let window_end_char = redisplay_positions
                .window_end_position()
                .anchor()
                .char_pos();
            if let Some(reason) = buffer.layout_overlay_view_unusable(window_end_char) {
                crate::window_output::restore_text_window_retry_checkpoint(
                    output.reborrow(),
                    retry_checkpoint,
                );
                return BufferSourceRenderAttemptOutcome::OverlayViewUnusable(reason);
            }

            // Chrome is re-walked unless the replay carries a retained chrome
            // plan — GNU's one-line optimization never reaches
            // `display_mode_lines` (xdisp.c:17572-17726). The permission is
            // decided in `RetainedWindowMatrix::chrome_reusable_after_cursor_move`,
            // where the dirty flags and the point-stayed-on-this-line
            // precondition live.
            let freshness_before_chrome = match freshness_before_window_chrome(
                evaluator,
                publish_request.frame_id(),
                params,
                &mut body_completion,
            ) {
                Ok(freshness) => freshness,
                Err(changed) => return changed.into(),
            };
            let (measured_chrome_heights, chrome_lisp_admission) =
                match render_or_retain_window_chrome(
                    output.reborrow(),
                    &mut output_emitter,
                    evaluator,
                    chrome_request,
                    render_services.reborrow(),
                    WindowChromeRowSource::for_replay(
                        retained_chrome.as_ref(),
                        chrome_memo.as_ref(),
                    ),
                    chrome_eval_mode,
                    pass_records,
                ) {
                    Ok(metrics) => metrics,
                    Err(changed) => return changed.into(),
                };
            tail_context.finish_and_install(
                TextWindowFinishState::new(output, output_emitter, evaluator),
                measured_chrome_heights,
                window_snapshot,
            );
            return BufferSourceRenderAttemptOutcome::Finished {
                redisplay_positions,
                query_translation_proof:
                    crate::buffer_source::render_attempt::QueryTranslationProof::Inexact,
                query_row_coverage:
                    crate::buffer_source::render_attempt::QueryRowCoverage::Complete,
                query_target_prefix_policy: params.wrap_mode
                    == crate::types::LineWrapMode::Truncate
                    && !params.word_wrap,
                window_end_record: publish_request.window_end_record(redisplay_positions),
                freshness_before_chrome,
                chrome_lisp_admission,
                blank_faces,
                cursor_only: true,
                reused_matrix_rows: None,
                line_number_field_width: line_number_field.extent().get(),
            };
        }

        let mut line_numbers = local_display_policy.initial_line_numbers(
            buf_access,
            tail_context.window_start,
            loop_context.point_charpos(),
        );
        let mut face_scan = FaceScanCheckpoint::initial();
        let default_measured_face = default_face.measurement_policy().measured_face(
            default_face_id,
            default_face.face(),
            None,
            default_face.char_width(),
            fallback_metrics,
            font_metrics.reborrow(),
        );
        let mut active_face_state =
            DisplayRowActiveFaceState::new(default_face.face().clone(), default_measured_face);
        // --- Phase 2 pure-scroll fast path ---
        //
        // render_into overrode the geometry so THIS walk lays ONLY the
        // newly-exposed rows (at matrix indices [exposed_row_base..]); the source
        // reads from the replay's typed partial-body walk start. We then install the reused rows
        // (shifted) above them, splice the snapshots, re-decorate the cursor, and
        // re-walk chrome. Byte-identical to a full rebuild of the scrolled window.
        if let Some(mut scroll) = scroll {
            let retained_chrome = scroll.chrome.take();
            let chrome_memo = scroll.chrome_memo.take();
            // Window-relative physical text-area bottom (never the vscroll-lifted
            // `walk_bottom_y`), used for cursor visibility checks, retry bounds,
            // and `edit_sync` row placement.
            let visible_bottom = geometry.physical_text_bottom_y() - params.bounds.y;
            // P3.5 G2: arm the walk to stop where it synchronizes with the
            // rows below the edit (GNU try_window_id's stop_pos).
            let preparation = scroll.sync.take();
            let conservative_stop = preparation.as_ref().map(|plan| plan.conservative_stop());
            if let Some(stop) = conservative_stop {
                output.output_target().builder().begin_edit_sync(stop);
            }
            // Phase A already admitted the frame-wide retained face namespace
            // before this partial walk can mint IDs.
            let (mut output_emitter, post_loop) = walk_setup.begin_render_body_and_tail(
                self.begin_request,
                preparation,
                &mut output,
                font_metrics.reborrow(),
                face_resolver,
                &mut face_ids,
                &mut line_numbers,
                &mut face_scan,
                &mut active_face_state,
                row_prelude_context,
                loop_context,
                face_resolution,
                &tail_context,
                text,
                params,
                overlay_text_row,
                buffer,
                buf_access,
            );
            let post_loop = match post_loop {
                crate::buffer_source::body_render::BufferSourceBodyRenderOutcome::GlyphMatrixCapacityExhausted => {
                    output.output_target().builder().finish_edit_sync();
                    output.restore_retry_checkpoint(retry_checkpoint);
                    return BufferSourceRenderAttemptOutcome::GlyphMatrixCapacityExhausted;
                }
                crate::buffer_source::body_render::BufferSourceBodyRenderOutcome::QueryHorizonExhausted => {
                    output.output_target().builder().finish_edit_sync();
                    output.restore_retry_checkpoint(retry_checkpoint);
                    return BufferSourceRenderAttemptOutcome::QuerySourceHorizonExhausted;
                }

                crate::buffer_source::body_render::BufferSourceBodyRenderOutcome::SyncStateInvalid => {
                    output.output_target().builder().finish_edit_sync();
                    output.restore_retry_checkpoint(retry_checkpoint);
                    return BufferSourceRenderAttemptOutcome::ReplayMispredicted;
                }
                crate::buffer_source::body_render::BufferSourceBodyRenderOutcome::Complete(outcome) => outcome,
                crate::buffer_source::body_render::BufferSourceBodyRenderOutcome::SyncHorizonExhausted => {
                    output.output_target().builder().finish_edit_sync();
                    scroll.sync = match output_emitter.take_edit_sync_for_retry() {
                        Ok(preparation) => preparation,
                        Err(
                            crate::window_output::SyncStateError::AlreadyArmed
                            | crate::window_output::SyncStateError::SelectedBeforeRetry
                            | crate::window_output::SyncStateError::UnownedBuilderReach
                            | crate::window_output::SyncStateError::ConflictingReach,
                        ) => {
                            output.restore_retry_checkpoint(retry_checkpoint);
                            return BufferSourceRenderAttemptOutcome::ReplayMispredicted;
                        }
                    };
                    output.restore_retry_checkpoint(retry_checkpoint);
                    // The body failed before sync installation consumed its
                    // rows. Preserve the exact admitted replay for an uncapped
                    // local retry; restore the chrome taken before this walk.
                    scroll.chrome = retained_chrome;
                    scroll.chrome_memo = chrome_memo;
                    return BufferSourceRenderAttemptOutcome::SyncSourceHorizonExhausted {
                        replay: Some(Box::new(scroll)),
                    };
                }
            };
            let (mut output, evaluator) = output.into_parts();
            // The rows below the edit move by what the walk produced; a walk
            // that never synchronized ran to the window bottom instead and
            // produced those rows itself.
            let selected_sync =
                match output_emitter.finish_edit_sync(output.builder().finish_edit_sync()) {
                    Ok(selected) => selected,
                    Err(
                        crate::window_output::SyncStateError::AlreadyArmed
                        | crate::window_output::SyncStateError::SelectedBeforeRetry
                        | crate::window_output::SyncStateError::UnownedBuilderReach
                        | crate::window_output::SyncStateError::ConflictingReach,
                    ) => {
                        crate::window_output::restore_text_window_retry_checkpoint(
                            output.reborrow(),
                            retry_checkpoint,
                        );
                        return BufferSourceRenderAttemptOutcome::ReplayMispredicted;
                    }
                };
            // A backward scroll that never met its old first row (the start
            // moved back by more than the window, or into a line the rows do
            // not align with) walked the whole window without the viewport
            // checks a full layout makes: lay it out properly instead.
            if !scroll.edit && conservative_stop.is_some() && selected_sync.is_none() {
                crate::window_output::restore_text_window_retry_checkpoint(
                    output.reborrow(),
                    retry_checkpoint,
                );
                return BufferSourceRenderAttemptOutcome::ReplayMispredicted;
            }
            let mut edit_sync_shift = None;
            // Where the walked rows end when the walk synchronized: the first
            // synchronized row starts here.
            let mut synced_stop = None;
            if let Some(selected) = selected_sync {
                synced_stop = Some(selected.source_position().get());
                let Some(bottom) =
                    crate::incremental_layout::edit_sync::EditSyncWindowY::new(visible_bottom)
                else {
                    crate::window_output::restore_text_window_retry_checkpoint(
                        output.reborrow(),
                        retry_checkpoint,
                    );
                    return BufferSourceRenderAttemptOutcome::ReplayMispredicted;
                };
                let row_limit = crate::incremental_layout::edit_sync::EditSyncRowLimit::new(
                    geometry.allocated_mode_line_row(),
                );
                let placed = if scroll.edit {
                    selected.install_edit(bottom, row_limit)
                } else {
                    selected.install_scroll(bottom, row_limit)
                };
                edit_sync_shift = placed.shift_ledger();
                scroll.reused_rows.extend(placed.rows);
                scroll.reused_row_snapshots.extend(placed.row_snapshots);
                scroll.reused_points.extend(placed.points);
                if let (Some(reused), Some(placed)) =
                    (&mut scroll.reused_point_rows, placed.point_rows)
                {
                    reused.rows.extend(placed.rows);
                }
                if !placed.display_strings.is_empty() {
                    scroll.reused_display_strings =
                        scroll.reused_display_strings.merge(&placed.display_strings);
                }
            }
            // Whether reused rows sit BELOW the walked span.
            // Sync still reuses rows below the walk when dy is zero; the
            // optional vertical-shift ledger does not name this fact.
            let below_reused = scroll.bound_walk || synced_stop.is_some();

            // Post-walk validation (GNU try_window_id: the regenerated region
            // must sync back up with the reused rows). The bounded walk just
            // relaid the dirty span optimistically; if the span's structure
            // changed in any way the prove-ahead gates could not see — a row
            // wrapped (continued), the span re-flowed to a different height, or
            // its end charpos no longer meets the first reused-below row — the
            // reused rows below it are positioned wrong. Bail the whole replay:
            // the caller re-lays the window from scratch, exactly as if no
            // fast path had been planned.
            if let Some(expected) = scroll.expected_walk {
                let mut height = 0.0f32;
                let mut last_end = None;
                let mut broken = false;
                for i in 0..expected.row_count {
                    match output
                        .builder()
                        .current_window_row(scroll.exposed_row_base + i)
                    {
                        Some(row) if row.enabled && !row.continued => {
                            height += row.height_px;
                            last_end = Some(row.end_charpos);
                        }
                        _ => {
                            broken = true;
                            break;
                        }
                    }
                }
                if broken
                    || last_end != Some(expected.last_row_end_charpos)
                    || (height - expected.total_height_px).abs() >= 0.5
                {
                    crate::window_output::restore_text_window_retry_checkpoint(
                        output.reborrow(),
                        retry_checkpoint,
                    );
                    return BufferSourceRenderAttemptOutcome::ReplayMispredicted;
                }
            }

            let mut render_services = ChromeRowRenderServices::new(
                font_metrics.reborrow(),
                face_resolver.resolver(),
                &mut face_ids,
                crate::string_property_snapshot::StringSourceRootScope::Rooted(
                    evaluator.owned_root_retainer(),
                ),
                params.overline_margin,
            )
            .with_pending_sync_images(params.pending_sync_images.clone());

            // Redisplay positions: window_end is the LAST visible row.
            //  - SCROLL: reused rows sit ABOVE the exposed (bottom) rows, so the
            //    last visible row is the last EXPOSED row — compute BEFORE the
            //    reused rows are spliced in out of visual order.
            //  - BELOW-REUSE (bound_walk): reused rows sit BELOW the exposed
            //    (edited) line, so the last visible row is the last reused-below
            //    row — compute AFTER they are spliced into the emitter.
            let char_to_byte = |pos: neovm_core::buffer::CharPos0| {
                neovm_core::buffer::EmacsBytePos::new(
                    buf_access.charpos_to_bytepos(pos.get() as i64) as usize,
                )
            };
            if geometry.bottom_chrome_rows > 0 {
                let mode_line_row = geometry.allocated_mode_line_row();
                let collides_with_mode_line = scroll
                    .reused_rows
                    .iter()
                    .any(|(idx, _)| *idx >= mode_line_row)
                    || output_emitter
                        .rows()
                        .iter()
                        .any(|row| usize::try_from(row.row).is_ok_and(|idx| idx >= mode_line_row));
                if collides_with_mode_line {
                    crate::window_output::restore_text_window_retry_checkpoint(
                        output.reborrow(),
                        retry_checkpoint,
                    );
                    return BufferSourceRenderAttemptOutcome::ReplayMispredicted;
                }
            }
            let scroll_positions =
                (!below_reused && !output_emitter.rows().is_empty()).then(|| {
                    TextWindowRedisplayPositions::from_output_rows(
                        &output_emitter,
                        scroll.new_window_start,
                        source.walk_end(),
                        char_to_byte,
                    )
                });

            // Install the reused (shifted, already-finalized) rows and splice
            // their snapshots/points into the emitter.
            // The walk asks for the cursor whenever point lies between
            // window-start and where its source ends, so for a point in the
            // reused rows above it -- or in the synchronized rows below it --
            // the cursor it publishes is not point's. Such a point is found in
            // the reused rows like one the walk never asked for.
            let point_in_walk = scroll.new_point >= scroll.walk_start.get()
                && synced_stop.is_none_or(|stop| scroll.new_point < stop);
            let cursor_status = {
                use crate::display_text_window_row_lifecycle::TextWindowCursorPublishStatus;
                match post_loop.cursor_publish_status {
                    TextWindowCursorPublishStatus::Published
                    | TextWindowCursorPublishStatus::NoWindowCursor
                    | TextWindowCursorPublishStatus::Clipped
                        if !point_in_walk =>
                    {
                        TextWindowCursorPublishStatus::MissingCapture
                    }
                    status => status,
                }
            };
            let mut reused_matrix_rows =
                crate::incremental_layout::ReusedMatrixRows::from_replay_rows(&scroll.reused_rows);
            if let Some((shifted, dy)) = edit_sync_shift.take() {
                reused_matrix_rows = reused_matrix_rows.with_shift(shifted, dy);
            }
            for (idx, row) in &scroll.reused_rows {
                output
                    .builder()
                    .install_finalized_output_row(*idx, row.clone());
            }
            // Both scroll and edit replays keep `scroll.new_window_start`: they
            // never recompute the viewport or move point into the window. Point
            // must end up on a row wholly on screen (and when the walk did not
            // place the cursor itself, on a reused row the cursor can be put
            // back on). Otherwise point moved below/above the window (e.g.
            // `scroll-down` + `next-line` landing on `window-end` with
            // `force_start` active) or onto a partly visible last row, and a
            // full layout is what places it -- GNU's try_window_id likewise
            // gives up when it cannot find the cursor (xdisp.c:23077-23110).
            {
                use crate::display_text_window_row_lifecycle::TextWindowCursorPublishStatus;
                let point = scroll.new_point.max(0) as usize;
                let viewport_rows = i64::try_from(geometry.max_rows).unwrap_or(i64::MAX);
                let scroll_margin = params.scroll_margin.lines(viewport_rows);
                let pixel_margin = (scroll_margin.max(0) as f32) * geometry.char_height;
                let window_at_buffer_top = scroll.new_window_start <= source.accessible_start();
                let text_top = layout_box.body().y - params.bounds.y;
                let outside_scroll_margin = |rel_y: f32| -> bool {
                    if scroll_margin <= 0 {
                        return true;
                    }
                    let above_bottom_margin = rel_y < geometry.text_height - pixel_margin - 0.5;
                    let below_top_margin = window_at_buffer_top || rel_y >= pixel_margin - 0.5;
                    above_bottom_margin && below_top_margin
                };
                let point_row_on_screen = match cursor_status {
                    // `output_emitter.phys_cursor().y` is window-top relative
                    // (including any header/tab line height `text_top`), so the
                    // physical text area spans `[text_top, visible_bottom]`.
                    // Both top-clipped (e.g. `vscroll > 0` row 0) and bottom-
                    // clipped cursor rows must fail here so replay falls back
                    // to the same visibility/vscroll adjustment as full layout.
                    // A settled tall row at window-absolute vpos 0 (no
                    // header-line above it) cannot be scrolled any higher (GNU
                    // xdisp.c:19333), so replay accepts it without forcing
                    // ReplayMispredicted.
                    TextWindowCursorPublishStatus::Published => {
                        output_emitter.phys_cursor().is_some_and(|cursor| {
                            let rel_y = (cursor.y as f32) - text_top;
                            ((cursor.y as f32) >= text_top - 0.5
                                && (cursor.y + cursor.height) as f32 <= visible_bottom + 0.5
                                && outside_scroll_margin(rel_y))
                                || (cursor.row == 0
                                    && cursor.y >= 0
                                    && rel_y < geometry.text_height
                                    && output_emitter
                                        .rows()
                                        .iter()
                                        .find(|r| r.row == 0)
                                        .is_some_and(|r| (r.height as f32) >= geometry.text_height))
                        })
                    }
                    TextWindowCursorPublishStatus::NoWindowCursor => {
                        scroll_margin <= 0
                            && output.builder().current_window_shows_charpos(
                                point,
                                text_top,
                                visible_bottom,
                            )
                    }
                    TextWindowCursorPublishStatus::Clipped => false,
                    TextWindowCursorPublishStatus::NotRequested
                    | TextWindowCursorPublishStatus::MissingCapture => output
                        .builder()
                        .find_current_window_cursor_row(point)
                        .and_then(|row| output.builder().current_window_row(row))
                        .is_some_and(|row| {
                            row.pixel_y >= text_top - 0.5
                                && row.pixel_y + row.height_px <= visible_bottom + 0.5
                                && outside_scroll_margin(row.pixel_y - text_top)
                        }),
                };
                if !point_row_on_screen {
                    // An above-only edit walk has already measured point and
                    // the viewport tail. Together with its unchanged prefix it
                    // supplies the same rows a full walk would use to choose
                    // the next start. Pure scroll replays, synchronized tails,
                    // EOB insertion and forced starts keep the full fallback.
                    let outcome = if scroll.edit
                        && point_in_walk
                        && !below_reused
                        && !params.force_start
                        && scroll.new_point < source.accessible_end()
                        && scroll.new_window_start == params.window_start
                    {
                        let mut rows = scroll.reused_row_snapshots.clone();
                        rows.extend_from_slice(output_emitter.rows());
                        rows.sort_by_key(|row| row.row);
                        let text_top = (layout_box.body().y - params.bounds.y).round() as i64;
                        let text_bottom = visible_bottom.round() as i64;
                        let point_row_prefix_height = rows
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
                                (start <= scroll.new_point && scroll.new_point <= end)
                                    .then_some(row.row)
                            })
                            .and_then(|row| {
                                output_emitter.max_glyph_height_on_row_before_pos(
                                    row,
                                    crate::coords::layout_i64_char_pos_to_lisp_char_pos(
                                        scroll.new_point,
                                    ),
                                )
                            });
                        let point_row_ends_at_eob_without_newline =
                            crate::display_row::walk_state::point_row_ends_at_eob_without_newline(
                                &rows,
                                scroll.new_point,
                                source.accessible_end(),
                                buf_access,
                            );
                        let retry =
                            crate::display_text_window_row_lifecycle::TextWindowVisibilityRetryRequest::new(
                                &rows,
                                scroll.new_window_start,
                                source.accessible_start(),
                                source.accessible_end(),
                                scroll.new_point,
                                walk_setup.charpos,
                                false,
                                text_top,
                                text_bottom,
                                crate::scroll_policy::ScrollPolicy::from_window_params(params),
                                params.scroll_margin,
                                None,
                                buf_access,
                            )
                            .with_wrap_mode(params.wrap_mode)
                            .with_tall_point_row_context(TallPointRowScrollContext {
                                default_line_height: geometry.char_height.round().max(1.0) as i64,
                                scroll_step: params.scroll_step,
                                make_cursor_line_fully_visible: params
                                    .make_cursor_line_fully_visible,
                                is_minibuffer: params.is_minibuffer(),
                                has_vscroll: params.vscroll != 0,
                                force_start: params.force_start,
                                temp_scroll_step: false,
                                already_scrolled_this_redisplay: tall_point_row_scroll_mode
                                    .already_scrolled,
                                initial_extra_scroll_margin_lines: tall_point_row_scroll_mode
                                    .initial_extra_scroll_margin_lines,
                                point_row_prefix_height,
                                point_row_ends_at_eob_without_newline,
                            })
                            .decide();
                        let retry_plan = BufferSourceRetryPlan::from_post_loop(
                            params.window_id,
                            scroll.new_window_start,
                            scroll.new_point,
                            walk_setup.charpos,
                            BufferSourceRetryBounds::new(text_top, text_bottom),
                            crate::buffer_source::tail_render::BufferSourcePostLoopRenderOutcome {
                                retry,
                                rendered_rows_len: rows.len(),
                                ..post_loop
                            },
                        );
                        retry_plan
                            .viewport_resolution(remaining_visibility_retries)
                            .map(
                                |decision| BufferSourceRenderAttemptOutcome::ResolveViewport {
                                    decision,
                                },
                            )
                            .or_else(|| {
                                retry_plan.should_retry(remaining_visibility_retries).map(
                                    |window_start| BufferSourceRenderAttemptOutcome::Retry {
                                        window_start,
                                        tall_point_row_settled: retry_plan
                                            .is_tall_point_row_settled(
                                            crate::scroll_policy::ScrollPolicy::from_window_params(
                                                params,
                                            ),
                                        ),
                                    },
                                )
                            })
                    } else {
                        None
                    };
                    crate::window_output::restore_text_window_retry_checkpoint(
                        output.reborrow(),
                        retry_checkpoint,
                    );
                    return outcome.unwrap_or(BufferSourceRenderAttemptOutcome::ReplayMispredicted);
                }
            }
            output_emitter.note_window_line_number_cols(i64::from(line_number_field.columns()));
            if scroll.reused_line_number_pixel_width > 0 {
                output_emitter
                    .note_window_line_number_pixels(scroll.reused_line_number_pixel_width as f32);
            }
            output_emitter
                .note_window_line_number_row_capacity(line_number_field.row_capacity() as i64);
            output_emitter.push_reused_body(
                scroll.reused_row_snapshots,
                scroll.reused_points,
                scroll.reused_point_rows,
            );
            output_emitter.set_body_row_base(geometry.body_text_row_base);
            output_emitter.push_reused_display_strings(scroll.reused_display_strings);
            output_emitter.normalize_body_start_cols();

            let redisplay_positions = scroll_positions.unwrap_or_else(|| {
                TextWindowRedisplayPositions::from_output_rows(
                    &output_emitter,
                    scroll.new_window_start,
                    source.walk_end(),
                    char_to_byte,
                )
            });

            // Finalize the exposed rows (reused rows are already finalized), then
            // publish the corrected positions for the mode-line chrome.
            let _ = walk_setup.install_body(
                output.reborrow(),
                &mut output_emitter,
                render_services.reborrow(),
                &tail_context,
                char_to_byte,
            );
            // The exposed walk can wrap even when its reused prefix contains
            // only natural rows. Finalize its fringe indicators through the
            // same installer as a full walk, at the exposed output-row base.
            if let Some(arrows) = TruncationContinuationFringeRequest::new(
                buffer,
                evaluator,
                params,
                geometry.display_text_row_base,
                {
                    let resolved = FrameFaces::new(face_resolver)
                        .for_window(buffer)
                        .resolve_fixed_face(neovm_core::emacs_core::intern::WellKnown::Fringe);
                    let face_id = crate::display_row::face_state::stable_face_id_for_resolved(
                        render_services.face_ids(),
                        &resolved,
                    );
                    {
                        let bound = output.builder().bind_resolved_face(face_id, &resolved);
                        output.install_resolved_face(&bound, None)
                    };
                    face_id
                },
            ) {
                arrows.install(output.builder(), &walk_setup.row_flags);
            }
            record_text_window_display_range(
                output.reborrow(),
                redisplay_positions.display_range(output_window_id),
            );
            publish_request.publish_window_end(evaluator, redisplay_positions);

            // GNU try_window_id finds the cursor in reused rows only when the
            // damaged-region walk did not already find it. Our partial walk
            // also uses the real window point: preserve its authoritative
            // placement, including newline and display-string positions which
            // cannot be reconstructed from buffer glyph spans alone.
            // Reused rows arrive without cursor decorations.
            use crate::display_text_window_row_lifecycle::TextWindowCursorPublishStatus;
            let cursor_row = match cursor_status {
                TextWindowCursorPublishStatus::Published
                | TextWindowCursorPublishStatus::NoWindowCursor
                | TextWindowCursorPublishStatus::Clipped => None,
                TextWindowCursorPublishStatus::NotRequested
                | TextWindowCursorPublishStatus::MissingCapture => output
                    .builder()
                    .find_current_window_cursor_row(scroll.new_point as usize),
            };
            if let Some(cursor_row) = cursor_row
                && canonical_buffer_cursor
                && !output_emitter.has_logical_cursor()
                && !publish_canonical_logical_cursor(
                    &mut output,
                    &mut output_emitter,
                    output_window_id,
                    cursor_row,
                    scroll.new_point as usize,
                    walk_setup.text_area_left,
                    geometry.char_width,
                )
            {
                crate::window_output::restore_text_window_retry_checkpoint(
                    output.reborrow(),
                    retry_checkpoint,
                );
                return BufferSourceRenderAttemptOutcome::ReplayMispredicted;
            }
            if let Some(cursor_row) = cursor_row
                && let Some(style) = cursor_style_for_window(params)
            {
                if !try_decorate_window_cursor(
                    &mut output,
                    &mut output_emitter,
                    output_window_id,
                    cursor_row,
                    scroll.new_point as usize,
                    buf_access.byte_at(buf_access.charpos_to_bytepos(scroll.new_point))
                        == Some(b'\n'),
                    style,
                    params,
                    walk_setup.text_area_left,
                    walk_setup.window_top,
                    geometry.char_width,
                    default_face.char_width(),
                    geometry.char_height,
                    window_metrics.ascent(),
                    default_face.measurement_policy(),
                ) {
                    crate::window_output::restore_text_window_retry_checkpoint(
                        output.reborrow(),
                        retry_checkpoint,
                    );
                    return BufferSourceRenderAttemptOutcome::ReplayMispredicted;
                }
            }

            // Partial walks may find semantic authority freshly. Reused rows
            // alone do not certify hidden explicit string-cursor overrides.
            if cursor_style_for_window(params).is_none() && !output_emitter.has_logical_cursor() {
                crate::window_output::restore_text_window_retry_checkpoint(
                    output.reborrow(),
                    retry_checkpoint,
                );
                return BufferSourceRenderAttemptOutcome::ReplayMispredicted;
            }

            // A replay may not be SEALED without the frame's physical cursor.
            //
            // GNU's reuse gives the optimization up rather than proceed without
            // the cursor: `try_window_reusing_current_matrix` searches the
            // current matrix with `row_containing_pos` and otherwise
            //     /* Give up if point isn't in a row displayed or reused.  This
            //        also handles the case where w->cursor.vpos < nrows_scrolled
            //        after the calls to display_line, which can happen with
            //        scroll margins.  (See bug#1295.)  */
            //     clear_glyph_matrix (w->desired_matrix); return false;
            // (src/xdisp.c:21916-21926, :22098-22105), and `try_window_id` gives
            // up the same way (src/xdisp.c:23077-23085: "Give up if cursor was
            // not found.").  The reason is that the cursor is not optional: a
            // frame has exactly ONE physical cursor slot, `tty_set_cursor`
            // places the terminal cursor from the selected window's `w->cursor`
            // (src/dispnew.c:5673) and `tty_update_end` shows it after every
            // update (src/term.c:253).  A replay that found no row for point --
            // or whose cursor ended outside the window's text area, GNU's
            // scroll-margin case -- leaves that slot empty, and the tty then
            // hides the cursor on the echo-area row instead of showing it on
            // point's (the `C-l` after an isearch case).  Reject the replay
            // instead: the retried layout carries no fast-path plan, so it
            // cannot mispredict, and a full walk always places the cursor.
            if params.cursor_role.is_active()
                && cursor_style_for_window(params).is_some()
                && output.builder().phys_cursor().is_none()
            {
                crate::window_output::restore_text_window_retry_checkpoint(
                    output.reborrow(),
                    retry_checkpoint,
                );
                return BufferSourceRenderAttemptOutcome::ReplayMispredicted;
            }

            // As on the cursor-only path: an EDIT replay confined to the cursor's
            // own row may re-install the retained chrome, while a genuine scroll
            // never may (its `%p` moved). The discriminator is in
            // `RetainedWindowMatrix::chrome_reusable_after_edit`.
            //
            // Under `NEOMACS_MODE_LINE_GATE=gnu` the plan-time decision is only
            // half of GNU's: optimization 1 also requires `display_line` to
            // produce the line it expected (xdisp.c:17678-17690), else `goto
            // cancel` and the full redisplay draws the mode line.
            let retained_chrome = match (retained_chrome, scroll.one_line_contract) {
                (Some(chrome), Some(contract))
                    if !contract
                        .holds_for(output.builder().current_window_row(contract.row_index)) =>
                {
                    tracing::debug!(
                        window = params.window_id,
                        reason = ?crate::incremental_layout::mode_line_gate::ModeLineEvaluateReason::LineChanged,
                        "mode-line gate (gnu): the walked line broke optimization 1"
                    );
                    crate::neovm_bridge::CHROME_ROWS_REUSED
                        .fetch_sub(chrome.rows.len(), std::sync::atomic::Ordering::Relaxed);
                    None
                }
                (chrome, _) => chrome,
            };
            // Check overlay view usability as the body walk seals, before
            // chrome Lisp: late chrome mutations do not rewind completed body
            // rows, and chrome never reads `buffer.layout_overlays()`.
            let window_end_char = redisplay_positions
                .window_end_position()
                .anchor()
                .char_pos();
            if let Some(reason) = buffer.layout_overlay_view_unusable(window_end_char) {
                crate::window_output::restore_text_window_retry_checkpoint(
                    output.reborrow(),
                    retry_checkpoint,
                );
                return BufferSourceRenderAttemptOutcome::OverlayViewUnusable(reason);
            }
            if !below_reused
                && params.source_extent != crate::types::WindowSourceExtent::AccessibleEnd
                && !output_emitter.query_target_reached()
                && !output_emitter.measurement_stop_reached()
            {
                let remaining_body_rows = geometry.display_text_rows.saturating_sub(
                    geometry
                        .display_text_row_base
                        .saturating_sub(geometry.body_text_row_base),
                );
                let window_faces = FrameFaces::new(face_resolver).for_window(buffer);
                EndOfBufferRowsFillRequest::new(
                    params,
                    geometry.display_text_row_base,
                    remaining_body_rows,
                    geometry.text_y,
                    geometry.text_height,
                    geometry.char_height,
                    window_metrics.ascent(),
                    line_number_field,
                    walk_setup.beyond_accessible_end_line_prefix.as_ref(),
                )
                .fill(
                    buffer,
                    output.reborrow(),
                    evaluator,
                    window_faces,
                    render_services.face_ids(),
                    &walk_setup.row_geometry,
                );
            }
            let freshness_before_chrome = match freshness_before_window_chrome(
                evaluator,
                publish_request.frame_id(),
                params,
                &mut body_completion,
            ) {
                Ok(freshness) => freshness,
                Err(changed) => return changed.into(),
            };
            let (measured_chrome_heights, chrome_lisp_admission) =
                match render_or_retain_window_chrome(
                    output.reborrow(),
                    &mut output_emitter,
                    evaluator,
                    chrome_request,
                    render_services.reborrow(),
                    WindowChromeRowSource::for_replay(
                        retained_chrome.as_ref(),
                        chrome_memo.as_ref(),
                    ),
                    chrome_eval_mode,
                    pass_records,
                ) {
                    Ok(metrics) => metrics,
                    Err(changed) => return changed.into(),
                };
            tail_context.finish_and_install(
                TextWindowFinishState::new(output, output_emitter, evaluator),
                measured_chrome_heights,
                window_snapshot,
            );
            #[cfg(test)]
            if scroll.edit && synced_stop.is_some() {
                // The stop was reached, install_edit ran, all cursor/replay and
                // chrome checks passed, and this real producer returns Finished.
                crate::incremental_layout::edit_sync::fontify_coverage_test_support::note_completed_sync_install();
            }
            return BufferSourceRenderAttemptOutcome::Finished {
                redisplay_positions,
                query_translation_proof:
                    crate::buffer_source::render_attempt::QueryTranslationProof::Inexact,
                query_row_coverage:
                    crate::buffer_source::render_attempt::QueryRowCoverage::Complete,
                query_target_prefix_policy: params.wrap_mode
                    == crate::types::LineWrapMode::Truncate
                    && !params.word_wrap,
                window_end_record: publish_request.window_end_record(redisplay_positions),
                freshness_before_chrome,
                chrome_lisp_admission,
                blank_faces,
                cursor_only: false,
                reused_matrix_rows: Some(reused_matrix_rows),
                line_number_field_width: line_number_field.extent().get(),
            };
        }

        let (output_emitter, post_loop) = walk_setup.begin_render_body_and_tail(
            self.begin_request,
            None,
            &mut output,
            font_metrics.reborrow(),
            face_resolver,
            &mut face_ids,
            &mut line_numbers,
            &mut face_scan,
            &mut active_face_state,
            row_prelude_context,
            loop_context,
            face_resolution,
            &tail_context,
            text,
            params,
            overlay_text_row,
            buffer,
            buf_access,
        );

        let post_loop = match post_loop {
            crate::buffer_source::body_render::BufferSourceBodyRenderOutcome::GlyphMatrixCapacityExhausted => {
                output.output_target().builder().finish_edit_sync();
                output.restore_retry_checkpoint(retry_checkpoint);
                return BufferSourceRenderAttemptOutcome::GlyphMatrixCapacityExhausted;
            }
            crate::buffer_source::body_render::BufferSourceBodyRenderOutcome::SyncStateInvalid => {
                output.output_target().builder().finish_edit_sync();
                output.restore_retry_checkpoint(retry_checkpoint);
                return BufferSourceRenderAttemptOutcome::ReplayMispredicted;
            }
                crate::buffer_source::body_render::BufferSourceBodyRenderOutcome::QueryHorizonExhausted => {
                    output.output_target().builder().finish_edit_sync();
                    output.restore_retry_checkpoint(retry_checkpoint);
                    return BufferSourceRenderAttemptOutcome::QuerySourceHorizonExhausted;
                }

            crate::buffer_source::body_render::BufferSourceBodyRenderOutcome::Complete(outcome) => outcome,
            crate::buffer_source::body_render::BufferSourceBodyRenderOutcome::SyncHorizonExhausted => {
                // A replay-free source has no sync horizon. Retain a complete
                // retry route if a future caller violates that admission rule.
                output.output_target().builder().finish_edit_sync();
                output.restore_retry_checkpoint(retry_checkpoint);
                return BufferSourceRenderAttemptOutcome::SyncSourceHorizonExhausted { replay: None };
            }
        };

        if let crate::buffer_source::tail_render::BufferSourceEobCursorRow::Unavailable { boundary } =
            post_loop.eob_cursor_row
            && !params.force_start
            && matches!(
                self.position_publication,
                WindowPositionPublication::Redisplay
                    | WindowPositionPublication::RedisplayResumedScrollHook
            )
        {
            output.restore_retry_checkpoint(retry_checkpoint);
            return BufferSourceRenderAttemptOutcome::GnuMiniEobCursorUnavailable { boundary };
        }

        let retry_plan = BufferSourceRetryPlan::from_post_loop(
            tail_context.params.window_id,
            tail_context.window_start,
            tail_context.params.point_charpos().get(),
            walk_setup.charpos,
            self.retry_bounds,
            post_loop,
        );
        retry_plan.log_visibility_adjustments();

        let source_exhausted = walk_setup.charpos >= source.accessible_end();
        let retry_budget = if self
            .position_publication
            .keeps_complete_minibuffer_measurement_start()
            && source_exhausted
        {
            0
        } else {
            remaining_visibility_retries
        };
        let mut forced_start_in_place_clamp: Option<
            crate::display_text_window_row_lifecycle::ForcedStartPointTarget,
        > = None;
        if params.force_start && retry_plan.point_outside_visible_rows() {
            // GNU `w->force_start` (`redisplay_window` force_start branch,
            // src/xdisp.c:20774-20904): when point did not appear in the
            // laid-out rows, first check whether point is in invisible text and
            // if so target the row containing the first property-change position
            // (`new_vpos = MATRIX_ROW_BOTTOM_Y (r)`), otherwise target the row
            // reaching `window_box_height / 2`. Then move POINT to that row's
            // start, run `pre-redisplay-function` for `(list window)` in the
            // window's buffer with temp PT, and re-walk ONLY when the hook
            // dirtied the window/buffer/inputs or when row rendering depends on
            // point (`display-line-numbers`, `hscroll`, `display` `when`,
            // string cursor overrides, static composition, unusable overlay
            // view, or a partially clipped target row).
            if retry_budget > 0 && !self.position_publication.uses_exact_window_start() {
                let current_point_charpos = tail_context.params.point_charpos().get();
                let current_point_lisp =
                    neovm_core::buffer::LispCharPos1::new(current_point_charpos + 1);
                let invisible_alt_pt = output
                    .evaluator_mut()
                    .gnu_force_start_invisible_skip_alt_pt(buffer_id, current_point_lisp);
                let target = if invisible_alt_pt.is_some() {
                    crate::display_text_window_row_lifecycle::forced_start_point_target_from_rows(
                        output_emitter.rows(),
                        self.retry_bounds.text_area_top(),
                        self.retry_bounds.text_area_bottom(),
                        invisible_alt_pt,
                    )
                } else {
                    retry_plan.forced_start_point_target()
                };
                if let Some(target) =
                    target.filter(|target| target.charpos != current_point_charpos)
                {
                    let overlay_view_ok = buffer
                        .layout_overlay_view_unusable(neovm_core::buffer::CharPos0::new(
                            walk_setup.charpos.max(0) as usize,
                        ))
                        .is_none();
                    let point_charpos = target.charpos;
                    let point_lisp = neovm_core::buffer::LispCharPos1::new(point_charpos + 1);
                    let frame_id = publish_request.frame_id();
                    let window_id = neovm_core::window::WindowId(params.window_id as u64);
                    let evaluator = output.evaluator_mut();
                    let window_selected = evaluator
                        .frame_manager()
                        .get(frame_id)
                        .is_some_and(|frame| frame.selected_window == window_id);
                    let current_buffer_matches =
                        evaluator.buffer_manager().current_buffer_id() == Some(buffer_id);
                    // GNU `src/xdisp.c:20871-20877, 21607-21633`:
                    // - Non-selected window: update `w->pointm` permanently,
                    //   temporarily set `PT` for `pre-redisplay-function`, then
                    //   restore `opoint`.
                    // - Selected window displaying `current_buffer`: update both
                    //   buffer `PT` (`lpoint`) and window point permanently.
                    // - Selected window redisplayed while another buffer is
                    //   current (`with-current-buffer other (redisplay)`):
                    //   temporarily set `PT` for `pre-redisplay-function` and
                    //   restore `opoint` without overwriting `buf`'s real `PT`.
                    let selected_and_current = window_selected && current_buffer_matches;
                    if selected_and_current {
                        let byte_pos = evaluator
                            .buffer_manager()
                            .get(buffer_id)
                            .map(|buf| buf.lisp_pos_to_emacs_byte_pos(point_lisp));
                        if let Some(byte_pos) = byte_pos {
                            let _ = evaluator
                                .buffer_manager_view_mut()
                                .goto_buffer_emacs_byte_pos(buffer_id, byte_pos);
                        }
                        evaluator.set_window_point_for_redisplay(frame_id, window_id, point_lisp);
                    } else if !window_selected {
                        evaluator.set_window_point_for_redisplay(frame_id, window_id, point_lisp);
                    }
                    let restore_buffer_point = !selected_and_current;
                    let (hook_dirtied, newly_saved_point) = {
                        let _cursor_source_pause = crate::cursor_source_dependencies::pause();
                        match evaluator.gnu_run_pre_redisplay_for_force_start_clamp(
                            window_id,
                            buffer_id,
                            point_lisp,
                            restore_buffer_point,
                        ) {
                            Ok(pair) => pair,
                            Err(flow) => {
                                evaluator.defer_redisplay_hook_flow(flow);
                                (true, None)
                            }
                        }
                    };
                    if let Some(saved) = newly_saved_point {
                        saved_force_start_point.get_or_insert(saved);
                    }
                    // Temporary `PT` stays at `point_lisp` until the end of this
                    // window's redisplay (GNU `src/xdisp.c:20866-21622`), so
                    // live freshness checks expect `point_lisp` in all cases.
                    let expected_live_window_point = point_lisp;
                    let freshness_matches = !hook_dirtied
                        && evaluator
                            .window_layout_attempt_freshness(frame_id, window_id, buffer_id)
                            .is_some_and(|after| {
                                body_completion.matches_after_force_start_point_clamp(
                                    &after,
                                    expected_live_window_point,
                                )
                            });
                    let can_complete_in_place = overlay_view_ok
                        && freshness_matches
                        && target.row_fully_visible
                        && params.display_line_numbers == crate::types::DisplayLineNumbersMode::Off
                        && params.hscroll == 0
                        && buffer.layout_display_when_conditions().allows_body_reuse()
                        && body_completion.is_ordinary_cursor_source()
                        && crate::neovm_bridge::valid_static_composition_at(
                            buffer,
                            neovm_core::buffer::CharPos0::new(point_charpos as usize),
                            Some(neovm_core::buffer::CharPos0::new(point_charpos as usize)),
                            true,
                        )
                        .is_none();
                    if can_complete_in_place {
                        body_completion
                            .advance_for_force_start_point_clamp(point_charpos, point_lisp);
                        forced_start_in_place_clamp = Some(target);
                    } else {
                        output.restore_retry_checkpoint(retry_checkpoint);
                        return BufferSourceRenderAttemptOutcome::RetryPointIntoWindow {
                            point_charpos,
                            re_collect_live_inputs: hook_dirtied || !freshness_matches,
                        };
                    }
                }
            }
        } else if let Some(decision) = retry_plan.viewport_resolution(retry_budget) {
            // Includes `force_start` when point IS visible but on a partially
            // visible last row or inside `scroll-margin` (`src/xdisp.c:20806-
            // 20856`): GNU clears `force_start` and falls through to
            // `try_to_scroll`.
            output.restore_retry_checkpoint(retry_checkpoint);
            return BufferSourceRenderAttemptOutcome::ResolveViewport { decision };
        } else if let Some(window_start) = retry_plan.should_retry(retry_budget) {
            retry_plan.log_retry(window_start, remaining_visibility_retries);
            output.restore_retry_checkpoint(retry_checkpoint);
            return BufferSourceRenderAttemptOutcome::Retry {
                window_start,
                tall_point_row_settled: retry_plan.is_tall_point_row_settled(
                    crate::scroll_policy::ScrollPolicy::from_window_params(params),
                ),
            };
        }

        let (mut output, evaluator) = output.into_parts();
        let window_faces = FrameFaces::new(face_resolver).for_window(buffer);
        let mut render_services = ChromeRowRenderServices::new(
            font_metrics.reborrow(),
            face_resolver.resolver(),
            &mut face_ids,
            crate::string_property_snapshot::StringSourceRootScope::Rooted(
                evaluator.owned_root_retainer(),
            ),
            params.overline_margin,
        )
        .with_pending_sync_images(params.pending_sync_images.clone());
        let mut output_emitter = output_emitter;
        let redisplay_positions = walk_setup.install_body(
            output.reborrow(),
            &mut output_emitter,
            render_services.reborrow(),
            &tail_context,
            |pos| {
                neovm_core::buffer::EmacsBytePos::new(
                    buf_access.charpos_to_bytepos(pos.get() as i64) as usize,
                )
            },
        );
        // Live window publication belongs to this evaluator-side orchestrator,
        // after body installation and before chrome reads window-end (%p, etc.).
        publish_request.publish_window_end(evaluator, redisplay_positions);
        // GNU's redisplay tail keeps producing rows below the last buffer line.
        // Compose the decorations for those rows here: a line-number-faced
        // TEXT_AREA prefix when line numbers are active, and an `empty-line`
        // fringe bitmap when requested. This runs after the body is installed
        // (so `walk_setup.row_geometry` is immediately below the last buffer
        // row) and before mode-line chrome, with row and pixel boundary guards.
        // A BEGV-to-ZV mini measurement ends at the real source row; the
        // display-only EOB decoration tail must not hold its old allocation.
        if params.source_extent != crate::types::WindowSourceExtent::AccessibleEnd
            && !output_emitter.query_target_reached()
            && !output_emitter.measurement_stop_reached()
        {
            EndOfBufferRowsFillRequest::new(
                params,
                geometry.display_text_row_base,
                geometry.max_rows,
                geometry.text_y,
                geometry.text_height,
                geometry.char_height,
                window_metrics.ascent(),
                line_number_field,
                walk_setup.beyond_accessible_end_line_prefix.as_ref(),
            )
            .fill(
                buffer,
                output.reborrow(),
                evaluator,
                window_faces,
                render_services.face_ids(),
                &walk_setup.row_geometry,
            );
        }

        // GNU's `overlay_arrow_at_row` draws the overlay arrow — a left-fringe
        // bitmap on a window-system frame with a left fringe, else the string
        // over the marked row's leading glyphs. Stamp it here for the same
        // reason the fringe bitmaps below are: the rows are installed and their
        // start/end charpos are final, which is exactly what GNU's row test
        // needs.
        let overlay_arrow_style = crate::display_overlay_arrow::OverlayArrowStyle::for_window(
            params.window_system,
            params.left_fringe_width,
            geometry.char_width,
        );
        crate::display_overlay_arrow::draw_overlay_arrows(
            output.reborrow(),
            evaluator,
            buffer,
            neovm_core::buffer::BufferId(params.buffer_id),
            window_faces,
            render_services.face_ids(),
            overlay_arrow_style,
        );
        // GNU `draw_window_fringes` (src/fringe.c): every truncated/continued
        // buffer-text row gets a left/right arrow bitmap in its fringe. neomacs's
        // body walk records the truncation/continuation state in `row_flags`
        // (+ `GlyphRow::truncated_left` for the hscroll left edge); resolve the
        // arrow bitmaps through `fringe-indicator-alist` and stamp them onto the
        // already-installed rows here, after the body + empty-line filler so an
        // explicit `(left-fringe …)` spec or the empty-line `~` keeps the slot.
        if let Some(arrows) = TruncationContinuationFringeRequest::new(
            buffer,
            evaluator,
            params,
            geometry.display_text_row_base,
            {
                let resolved = window_faces
                    .resolve_fixed_face(neovm_core::emacs_core::intern::WellKnown::Fringe);
                let face_id = crate::display_row::face_state::stable_face_id_for_resolved(
                    render_services.face_ids(),
                    &resolved,
                );
                {
                    let bound = output.builder().bind_resolved_face(face_id, &resolved);
                    output.install_resolved_face(&bound, None)
                };
                face_id
            },
        ) {
            arrows.install(output.builder(), &walk_setup.row_flags);
        }
        if let Some(target) = forced_start_in_place_clamp {
            // GNU `set_cursor_from_row` (`src/xdisp.c:20879`): clear any
            // pre-clamp boundary cursor (e.g. when the old point sat at
            // `visible_end`) and decorate the already-laid-out target row in
            // place instead of re-walking the window. Any failure falls back
            // to a full 2nd layout pass.
            output
                .builder()
                .clear_current_window_cursors(DisplayWindowId::new(output_window_id as i64));
            output_emitter.clear_cursors();
            let cursor_row = geometry.display_text_row_base + target.body_row_idx;
            let point = target.charpos as usize;
            let logical_ok = publish_canonical_logical_cursor(
                &mut output,
                &mut output_emitter,
                output_window_id,
                cursor_row,
                point,
                walk_setup.text_area_left,
                geometry.char_width,
            );
            let physical_ok = if logical_ok {
                if let Some(style) = cursor_style_for_window(params) {
                    try_decorate_window_cursor(
                        &mut output,
                        &mut output_emitter,
                        output_window_id,
                        cursor_row,
                        point,
                        buf_access.byte_at(buf_access.charpos_to_bytepos(target.charpos))
                            == Some(b'\n'),
                        style,
                        params,
                        walk_setup.text_area_left,
                        walk_setup.window_top,
                        geometry.char_width,
                        default_face.char_width(),
                        geometry.char_height,
                        window_metrics.ascent(),
                        default_face.measurement_policy(),
                    )
                } else {
                    true
                }
            } else {
                false
            };
            if !physical_ok {
                crate::window_output::restore_text_window_retry_checkpoint(
                    output.reborrow(),
                    retry_checkpoint,
                );
                return BufferSourceRenderAttemptOutcome::RetryPointIntoWindow {
                    point_charpos: target.charpos,
                    re_collect_live_inputs: false,
                };
            }
        }
        // GNU `display_mode_line` returns the laid-out row's height into
        // `w->mode_line_height`; the chrome render likewise hands back the
        // *measured* chrome heights so the window snapshot reports the real
        // (possibly taller, e.g. doom-modeline's bar) height rather than the
        // face-only estimate the text-area geometry was reserved from.
        // A chrome `:eval` may itself ask for a position (GNU guards that
        // re-entry, src/xdisp.c:1725-1731). Keep the accepted partition while
        // a chrome formatter is already running instead of recursing.
        let chrome_source = if self.remeasure_chrome
            && self.position_publication.remeasures_chrome()
            && !neovm_core::emacs_core::xdisp::mode_line_display_active(evaluator)
        {
            // GNU `pos_visible_p` re-evaluates and measures mode/header/tab
            // lines on every call, before walking the body (src/xdisp.c:1732-
            // 1770). Measure here too: a mismatch with the reserved metrics
            // becomes `WindowLayoutOutcome::NeedsRelayout`, and the retry lays
            // the body out under the measured text-area partition.
            WindowChromeRowSource::Recompute
        } else if self.position_publication.is_synchronous_query() {
            // GNU `Fwindow_end` builds a stack-local display iterator for the
            // text area.  Reuse the already accepted partition instead of
            // evaluating status-line Lisp as a side effect of a geometry
            // query.  This result is discarded rather than presented, so no
            // chrome rows need to be emitted.
            WindowChromeRowSource::PreserveReservedMetrics(WindowChromeMetrics::from_params(params))
        } else if forced_start_in_place_clamp.is_none()
            && let Some(ref carry) = full_walk_retained_chrome
            && carry.expected_window_start == source.window_start()
            && !evaluator
                .chrome_dirty()
                .is_dirty(neovm_core::window::WindowId(params.window_id as u64))
            && !evaluator.gnu_window_needs_mode_line_update(
                publish_request.frame_id(),
                neovm_core::window::WindowId(params.window_id as u64),
            )
            && evaluator
                .buffer_manager()
                .get(buffer_id)
                .is_some_and(|buf| buf.is_modified() == carry.expected_buffer_modified)
            && carry.expected_redisplay_optimizations.is_none_or(|rev| {
                rev == evaluator.prevent_redisplay_optimizations_revision(buffer_id)
            })
        {
            crate::neovm_bridge::CHROME_ROWS_REUSED.fetch_add(
                carry.chrome.rows.len(),
                std::sync::atomic::Ordering::Relaxed,
            );
            WindowChromeRowSource::for_replay(Some(&carry.chrome), None)
        } else {
            WindowChromeRowSource::Recompute
        };
        // Check overlay view usability as the body walk seals, before chrome
        // Lisp: late chrome mutations do not rewind completed body rows, and
        // chrome never reads `buffer.layout_overlays()`.
        let window_end_char = redisplay_positions
            .window_end_position()
            .anchor()
            .char_pos();
        if let Some(reason) = buffer.layout_overlay_view_unusable(window_end_char) {
            crate::window_output::restore_text_window_retry_checkpoint(
                output.reborrow(),
                retry_checkpoint,
            );
            return BufferSourceRenderAttemptOutcome::OverlayViewUnusable(reason);
        }
        let freshness_before_chrome = match freshness_before_window_chrome(
            evaluator,
            publish_request.frame_id(),
            params,
            &mut body_completion,
        ) {
            Ok(freshness) => freshness,
            Err(changed) => return changed.into(),
        };
        let (measured_chrome_heights, chrome_lisp_admission) = match render_or_retain_window_chrome(
            output.reborrow(),
            &mut output_emitter,
            evaluator,
            chrome_request,
            render_services.reborrow(),
            chrome_source,
            chrome_eval_mode,
            pass_records,
        ) {
            Ok(metrics) => metrics,
            Err(changed) => return changed.into(),
        };
        let query_translation_proof = output_emitter.take_query_translation_proof();
        let query_row_coverage = if output_emitter.query_target_reached() {
            crate::buffer_source::render_attempt::QueryRowCoverage::TargetPrefix
        } else {
            crate::buffer_source::render_attempt::QueryRowCoverage::Complete
        };
        tail_context.finish_and_install(
            TextWindowFinishState::new(output, output_emitter, evaluator),
            measured_chrome_heights,
            window_snapshot,
        );
        BufferSourceRenderAttemptOutcome::Finished {
            redisplay_positions,
            query_translation_proof,
            query_row_coverage,
            query_target_prefix_policy: params.wrap_mode == crate::types::LineWrapMode::Truncate
                && !params.word_wrap,
            window_end_record: publish_request.window_end_record(redisplay_positions),
            freshness_before_chrome,
            chrome_lisp_admission,
            blank_faces,
            cursor_only: false,
            reused_matrix_rows: None,
            line_number_field_width: line_number_field.extent().get(),
        }
    }
}

#[cfg(test)]
#[path = "render_plan/tests/empty_body_chrome_lifecycle_test.rs"]
mod empty_body_chrome_lifecycle_tests;
