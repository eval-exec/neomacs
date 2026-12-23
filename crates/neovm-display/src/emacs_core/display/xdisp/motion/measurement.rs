//! Offscreen motion through the canonical row producer. Source newlines only
//! choose a safe backtracking region; they never answer a display-row count.

use super::*;
use crate::window::display::WindowDisplayContextExt;
use crate::window::{WindowLayoutQueryOutcome, WindowLayoutQueryScope};
use neovm_edit::buffer::{Buffer, EmacsByteLen, EmacsBytePos};
use neovm_value::intern::WellKnown;
use std::num::NonZeroUsize;

pub(super) fn source_line_start(buffer: &Buffer, pos: EmacsBytePos) -> EmacsBytePos {
    let region = buffer.accessible_emacs_byte_region();
    let raw_line_start = |position| {
        buffer
            .prev_newline_emacs_byte(position, region.start())
            .map_or(region.start(), |newline| {
                newline.add_len(EmacsByteLen::new(1))
            })
    };
    let mut start = raw_line_start(region.clamp(pos));
    // A source newline is not necessarily a display boundary. A replacing
    // or invisible property may consume it. Retreat to the owning span and
    // measure forward; never start a fresh interpretation in its middle.
    // Conservatively include all overlay carriers: over-measuring is safe,
    // choosing a boundary based on a lower-priority carrier is not.
    // Fixed GNU text-property DEFSYMs; this measurement runs for every
    // queried motion stop and previously re-interned both spellings.
    static DISPLAY_PROPERTY: WellKnown = WellKnown::Display;
    static INVISIBLE_PROPERTY: WellKnown = WellKnown::Invisible;
    let properties = [
        (
            Value::symbol(DISPLAY_PROPERTY),
            buffer.text_props_has_property_anywhere(Value::symbol(DISPLAY_PROPERTY)),
            buffer
                .overlays()
                .may_contain_property(Value::symbol(DISPLAY_PROPERTY)),
        ),
        (
            Value::symbol(INVISIBLE_PROPERTY),
            buffer.text_props_has_property_anywhere(Value::symbol(INVISIBLE_PROPERTY)),
            buffer
                .overlays()
                .may_contain_property(Value::symbol(INVISIBLE_PROPERTY)),
        ),
    ];
    if properties
        .iter()
        .all(|&(_, has_text, has_overlay)| !has_text && !has_overlay)
    {
        return start;
    }
    while start > region.start() {
        let newline = start.saturating_sub_len(EmacsByteLen::new(1));
        let mut owner_start = start;
        for &(property, has_text, has_overlay) in &properties {
            if has_text
                && buffer
                    .text_props_get_property_at_emacs_byte_pos(newline, property)
                    .is_some_and(|value| value.is_truthy())
            {
                owner_start = owner_start.min(
                    buffer
                        .text_props_previous_single_change_before_emacs_byte_pos(start, property)
                        .unwrap_or(region.start()),
                );
            }
            if has_overlay {
                for overlay in buffer.overlays().iter_overlays_at_emacs_byte_pos(newline) {
                    if buffer
                        .overlays()
                        .overlay_get_named(overlay, property)
                        .is_some_and(|value| value.is_truthy())
                    {
                        owner_start = owner_start.min(
                            buffer
                                .overlays()
                                .overlay_start_emacs_byte_pos(overlay)
                                .unwrap_or(start),
                        );
                    }
                }
            }
        }
        if owner_start >= start {
            break;
        }
        start = raw_line_start(region.clamp(owner_start));
    }
    start
}

pub(super) fn backtrack(buffer: &Buffer, start: LispCharPos1, count: usize) -> LispCharPos1 {
    let begv = buffer.accessible_emacs_byte_region().start();
    let mut position = source_line_start(buffer, buffer.lisp_pos_to_emacs_byte_pos(start));
    for _ in 0..count {
        if position <= begv {
            break;
        }
        position = source_line_start(buffer, position.saturating_sub_len(EmacsByteLen::new(1)));
    }
    buffer.emacs_byte_pos_to_lisp_char_pos(position)
}

/// Sanitized integer default line height in pixels for backtracking heuristics.
pub(super) fn default_line_height_px(eval: &Context, frame: FrameId) -> u64 {
    eval.frame_manager()
        .get(frame)
        .and_then(|f| f.char_height.is_finite().then_some(f.char_height))
        .map_or(16, |h| h.round().clamp(1.0, i32::MAX as f32) as u64)
}

/// Backtrack from `origin` by enough source lines to cover `delta_px` pixels,
/// bounding line retreat by estimated wrap columns when the window wraps lines
/// (GNU `move_it_vertically_backward`, `src/xdisp.c:11270-11281`).
pub(super) fn backtrack_for_pixel_delta(
    eval: &mut Context,
    frame: FrameId,
    window: WindowId,
    buffer: BufferId,
    origin: LispCharPos1,
    delta_px: u64,
    max_lines: usize,
) -> Option<(LispCharPos1, usize, u64)> {
    let line_h = default_line_height_px(eval, frame);
    let est_lines = delta_px.div_ceil(line_h).clamp(1, max_lines.max(1) as u64) as usize;
    let wrap = crate::emacs_core::window_cmds::window_line_wrap(
        eval,
        Some(Value::make_window(window.0)),
        buffer,
        MotionEngine::DisplayIterator,
    );
    let wrap_cols = (!matches!(wrap, LineWrap::Truncate))
        .then(|| estimated_wrap_columns(eval, frame, window))
        .flatten();
    let source = eval.edit.buffers.get(buffer)?;
    let (start, lines_backed) = backtrack_with_wrap_estimate(source, origin, est_lines, wrap_cols);
    Some((start, lines_backed.max(1), line_h))
}

/// Estimate the window's text column width for backward wrapped-line
/// backtracking. This is only a starting-point heuristic; the canonical row
/// walk below still establishes the exact visual row count.
fn estimated_wrap_columns(eval: &Context, frame: FrameId, window: WindowId) -> Option<usize> {
    let frame_ref = eval.frame_manager().get(frame)?;
    let char_w = frame_ref.char_width.max(1.0);
    let bounds = frame_ref.find_window(window)?.bounds();
    let cols = (bounds.width / char_w).floor() as usize;
    (cols >= 4).then_some(cols)
}

/// Backtrack through source lines until the estimated visual row count covers
/// `target_rows`, returning `(start, source_lines_backed)`. When `wrap_cols` is
/// `None` (truncated lines), every source line contributes 1 visual row.
fn backtrack_with_wrap_estimate(
    buffer: &Buffer,
    start: LispCharPos1,
    target_rows: usize,
    wrap_cols: Option<usize>,
) -> (LispCharPos1, usize) {
    let begv = buffer.accessible_emacs_byte_region().start();
    let origin_byte = buffer.lisp_pos_to_emacs_byte_pos(start);
    let mut position = source_line_start(buffer, origin_byte);
    let mut estimated_rows = match wrap_cols {
        Some(cols) => origin_byte
            .get()
            .saturating_sub(position.get())
            .checked_div(cols)
            .unwrap_or(0)
            .saturating_sub(1),
        None => 0,
    };
    let mut lines_backed = 0usize;
    while estimated_rows < target_rows && position > begv && lines_backed < target_rows {
        let prev_end = position.saturating_sub_len(EmacsByteLen::new(1));
        let prev_start = source_line_start(buffer, prev_end);
        let line_rows = match wrap_cols {
            Some(cols) => prev_end
                .get()
                .saturating_sub(prev_start.get())
                .max(1)
                .div_ceil(cols),
            None => 1,
        };
        estimated_rows = estimated_rows.saturating_add(line_rows);
        position = prev_start;
        lines_backed += 1;
    }
    (
        buffer.emacs_byte_pos_to_lisp_char_pos(position),
        lines_backed,
    )
}

fn failed(message: &str) -> Flow {
    signal(LispCondition::Error, vec![Value::string(message)])
}

/// A row query is speculative: it never installs a presentation or moves a
/// window marker. All motion consumers share its identity/freshness checks.
pub(super) fn query(
    eval: &mut Context,
    frame: FrameId,
    window: WindowId,
    buffer: BufferId,
    start: LispCharPos1,
    count: NonZeroUsize,
) -> Result<Option<WindowDisplaySnapshot>, Flow> {
    query_scope(
        eval,
        frame,
        window,
        buffer,
        WindowLayoutQueryScope::Rows { start, count },
    )
}

pub(super) fn query_rows_until(
    eval: &mut Context,
    frame: FrameId,
    window: WindowId,
    buffer: BufferId,
    start: LispCharPos1,
    count: NonZeroUsize,
    stop_after: LispCharPos1,
) -> Result<Option<WindowDisplaySnapshot>, Flow> {
    query_scope(
        eval,
        frame,
        window,
        buffer,
        WindowLayoutQueryScope::RowsUntil {
            start,
            count,
            stop_after,
        },
    )
}

pub(super) fn query_row_geometry(
    eval: &mut Context,
    frame: FrameId,
    window: WindowId,
    buffer: BufferId,
    start: LispCharPos1,
    count: NonZeroUsize,
) -> Result<Option<WindowDisplaySnapshot>, Flow> {
    query_scope(
        eval,
        frame,
        window,
        buffer,
        WindowLayoutQueryScope::RowGeometry { start, count },
    )
}

pub(super) fn query_row_geometry_until(
    eval: &mut Context,
    frame: FrameId,
    window: WindowId,
    buffer: BufferId,
    start: LispCharPos1,
    count: NonZeroUsize,
    stop_after: LispCharPos1,
) -> Result<Option<WindowDisplaySnapshot>, Flow> {
    query_scope(
        eval,
        frame,
        window,
        buffer,
        WindowLayoutQueryScope::RowGeometryUntil {
            start,
            count,
            stop_after,
        },
    )
}

pub(super) fn query_pixels_geometry(
    eval: &mut Context,
    frame: FrameId,
    window: WindowId,
    buffer: BufferId,
    start: LispCharPos1,
    height: NonZeroUsize,
) -> Result<Option<WindowDisplaySnapshot>, Flow> {
    query_scope(
        eval,
        frame,
        window,
        buffer,
        WindowLayoutQueryScope::PixelsGeometry { start, height },
    )
}

pub(super) fn query_pixels_geometry_until(
    eval: &mut Context,
    frame: FrameId,
    window: WindowId,
    buffer: BufferId,
    start: LispCharPos1,
    height: NonZeroUsize,
    stop_after: LispCharPos1,
) -> Result<Option<WindowDisplaySnapshot>, Flow> {
    query_scope(
        eval,
        frame,
        window,
        buffer,
        WindowLayoutQueryScope::PixelsGeometryUntil {
            start,
            height,
            stop_after,
        },
    )
}

pub(super) fn query_scope(
    eval: &mut Context,
    frame: FrameId,
    window: WindowId,
    buffer: BufferId,
    scope: WindowLayoutQueryScope,
) -> Result<Option<WindowDisplaySnapshot>, Flow> {
    eval.maybe_quit()?;
    let snapshot = match eval.query_window_layout_scope(frame, window, scope)? {
        WindowLayoutQueryOutcome::Ready(query) => query
            .into_geometry()
            .ok_or_else(|| failed("Display motion query produced no rows"))?,
        WindowLayoutQueryOutcome::Unavailable => return Ok(None),
        WindowLayoutQueryOutcome::LayoutBusy => {
            return Err(failed(
                "Window layout query reentered an active layout callback",
            ));
        }
        WindowLayoutQueryOutcome::Failed(error) => {
            return Err(failed(error.message()));
        }
    };
    if motion_window(eval, Some(window), buffer) != Some((frame, window)) {
        return Err(failed("Window changed during display motion"));
    }
    if snapshot.layout_freshness.as_ref().is_some_and(|freshness| {
        Some(freshness)
            != eval
                .window_display_snapshot_freshness(frame, window, buffer)
                .as_ref()
    }) {
        return Err(failed("Display motion query returned stale rows"));
    }
    Ok(Some(snapshot))
}

pub(super) fn resolve_with_snapshot(
    eval: &mut Context,
    frame: FrameId,
    window: WindowId,
    request: MotionRequest,
) -> Result<Option<(MeasuredMotion, WindowDisplaySnapshot)>, Flow> {
    resolve_with_snapshot_min_rows(eval, frame, window, request, None)
}

pub(super) fn resolve_with_snapshot_min_rows(
    eval: &mut Context,
    frame: FrameId,
    window: WindowId,
    request: MotionRequest,
    min_rows: Option<NonZeroUsize>,
) -> Result<Option<(MeasuredMotion, WindowDisplaySnapshot)>, Flow> {
    let Some((_, initial_wrap)) = motion_parameters(eval, request) else {
        return Ok(None);
    };
    let wrap_cols = (request.rows < 0 && !matches!(initial_wrap, LineWrap::Truncate))
        .then(|| estimated_wrap_columns(eval, frame, window))
        .flatten();
    let Some(buffer) = eval.edit.buffers.get(request.buffer) else {
        return Ok(None);
    };
    let needed_backward = if request.rows < 0 {
        request.rows.unsigned_abs() as usize
    } else {
        0
    };
    let (mut start, mut backtrack_lines) = if request.rows < 0 {
        backtrack_with_wrap_estimate(buffer, request.origin, needed_backward.min(64), wrap_cols)
    } else if request.rows == 0 && min_rows.is_none() {
        (backtrack(buffer, request.origin, 1), 1)
    } else {
        (backtrack(buffer, request.origin, 0), 0)
    };
    // For backward motion (`request.rows < 0`), `RowsUntil` stops the walk
    // immediately after the row covering `request.origin`, so a generous safety
    // cap avoids the 24 -> 48 doubling retry on moderately wrapped lines
    // without laying out a single row past `origin`.
    let initial_rows = if request.rows < 0 {
        needed_backward
            .saturating_mul(2)
            .saturating_add(2)
            .clamp(4, 128)
    } else {
        let base = request.rows.unsigned_abs().saturating_add(2).clamp(4, 64) as usize;
        min_rows.map_or(base, |min| base.max(min.get()))
    };
    let mut count = NonZeroUsize::new(initial_rows).expect("nonzero initial row budget");
    let mut needs_points = request.goal_x.is_some();
    let mut progress_guard = super::MeasurementProgressGuard::new();
    let mut widened_to_begv = false;
    loop {
        let Some(snapshot) = (if request.rows < 0 {
            if needs_points {
                query_rows_until(
                    eval,
                    frame,
                    window,
                    request.buffer,
                    start,
                    count,
                    request.origin,
                )?
            } else {
                query_row_geometry_until(
                    eval,
                    frame,
                    window,
                    request.buffer,
                    start,
                    count,
                    request.origin,
                )?
            }
        } else if needs_points {
            query(eval, frame, window, request.buffer, start, count)?
        } else {
            query_row_geometry(eval, frame, window, request.buffer, start, count)?
        }) else {
            return Ok(None);
        };
        let (accessible, wrap_opt) = motion_parameters_opt_wrap(eval, request)
            .ok_or_else(|| failed("Buffer changed during display motion"))?;
        let (motion, resolved_wrap) =
            vertical_motion_on_rows_with_lazy_wrap(eval, &snapshot, request, accessible, wrap_opt);
        match motion {
            RowMotion::Complete(motion) | RowMotion::AccessibleBoundary(motion) => {
                return Ok(Some((motion, snapshot)));
            }
            RowMotion::NeedsPoints | RowMotion::NeedsGoalColumnRow { .. } if !needs_points => {
                needs_points = true;
                continue;
            }
            RowMotion::NeedsPoints
            | RowMotion::NeedsGoalColumnRow { .. }
            | RowMotion::NeedsMoreRows
            | RowMotion::NeedsWrapInfo => {}
        }
        // GNU backs up through source lines and measures forward. Expand
        // geometrically only when the measured rows prove the region too short.
        let rows = snapshot_text_rows(&snapshot);
        if rows.is_empty() {
            debug_assert!(false, "Display motion measurement produced no source rows");
            tracing::error!(
                "Display motion measurement produced no source rows for origin {:?}",
                request.origin
            );
            let motion = MeasuredMotion {
                target: request
                    .origin
                    .clamp(accessible.start_lisp(), accessible.end_lisp()),
                moved: 0,
            };
            return Ok(Some((motion, snapshot)));
        }
        let origin_idx = match snapshot_row_index_for_origin(
            &rows,
            request.origin,
            accessible.end_lisp(),
            Some(resolved_wrap),
        ) {
            OriginRowLookup::Found(idx) => Some(idx),
            OriginRowLookup::NeedsWrapInfo | OriginRowLookup::Missing => None,
        };
        let incomplete_eob_tail = request.rows > 0
            && request.goal_x.is_none()
            && matches!(
                snapshot.eob_overlay_motion,
                crate::window::EobOverlayMotionCoverage::Incomplete { anchor }
                    if anchor == accessible.end_lisp()
            )
            && origin_idx.is_some();
        let stamp = super::MeasurementProgressStamp::from_rows(start, &rows);
        let last_end = stamp.last_end();
        let stopped_without_exhausting_budget =
            request.rows < 0 && rows.len() < count.get() && !incomplete_eob_tail;
        let made_no_progress = progress_guard.observe(stamp) == super::MeasurementProgress::Stalled
            && !incomplete_eob_tail;

        if request.rows < 0
            && let Some(origin_idx) = origin_idx
            && start > accessible.start_lisp()
        {
            let covered_rows = origin_idx.max(1);
            let missing_rows = needed_backward.saturating_sub(origin_idx).max(1);
            let extra_lines = missing_rows
                .saturating_mul(backtrack_lines.max(1))
                .div_ceil(covered_rows)
                .clamp(1, 128);
            let buffer = eval
                .edit
                .buffers
                .get(request.buffer)
                .expect("validated source buffer");
            start = backtrack(buffer, start, extra_lines);
            backtrack_lines = backtrack_lines.saturating_add(extra_lines);
        } else if (last_end == Some(accessible.end_lisp()) && !incomplete_eob_tail)
            || stopped_without_exhausting_budget
            || made_no_progress
        {
            // More rows cannot expose an origin missing from complete source
            // coverage, or after `RowsUntil`/`RowGeometryUntil` already stopped
            // before exhausting `count`. Widen to BEGV once before degrading
            // without signalling an internal Lisp error.
            // Note: on forward queries (`request.rows >= 0`) in huge buffers,
            // widening to BEGV and geometrically doubling `count` can lay out
            // up to ~2x the buffer before settling; this path is only entered
            // on unexpected coverage gaps (e.g. a backtrack landing inside a
            // newline-spanning display replacement).
            if !widened_to_begv && start > accessible.start_lisp() {
                start = accessible.start_lisp();
                widened_to_begv = true;
                progress_guard.reset();
                continue;
            }
            debug_assert!(
                false,
                "Display motion origin {:?} is outside measured source coverage (start={:?}, rows={}, last_end={:?})",
                request.origin,
                start,
                rows.len(),
                last_end,
            );
            tracing::error!(
                "Display motion origin {:?} is outside measured source coverage (start={:?}, rows={}, last_end={:?}); degrading without signalling",
                request.origin,
                start,
                rows.len(),
                last_end,
            );
            let motion =
                degraded_motion_from_rows(&snapshot, &rows, request, accessible, resolved_wrap);
            return Ok(Some((motion, snapshot)));
        }
        let Some(next_count) = count.get().checked_mul(2).and_then(NonZeroUsize::new) else {
            debug_assert!(
                false,
                "Display motion measurement exceeded row address space for origin {:?}",
                request.origin
            );
            tracing::error!(
                "Display motion measurement exceeded row address space for origin {:?}; degrading without signalling",
                request.origin
            );
            let motion =
                degraded_motion_from_rows(&snapshot, &rows, request, accessible, resolved_wrap);
            return Ok(Some((motion, snapshot)));
        };
        count = next_count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neovm_edit::buffer::EmacsByteRange;

    /// Equivalence parity pin for `source_line_start`'s presence-gated branches
    /// (all-absent fast return, overlay-only, and text-only). Passes on the
    /// parent commit too, pinning behavioral equivalence across the RC4c gate.
    #[test]
    fn source_line_start_skips_unrelated_overlays_and_retreats_for_display_and_invisible_914() {
        let mut eval = crate::test_utils::unit_context();
        let buf_id = eval.edit.buffers.create_buffer("src-line-start-914");
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buf.insert("line0\nline1\nline2\n");
        // Face-only overlay covering the newline between line1 and line2 must
        // not cause retreat past line2's start (byte 12).
        let face_ov = Value::make_overlay(neovm_value::heap_types::OverlayDataInit {
            serial: neovm_value::heap_types::OverlaySerialSource::Preserved(
                neovm_value::heap_types::OverlaySerial::from_u64(1).unwrap(),
            ),
            plist: Value::list(vec![Value::symbol("face"), Value::symbol("bold")]),
            buffer: Some(buf_id),
            start: 6,
            end: 14,
            front_advance: false,
            rear_advance: false,
        });
        buf.overlays_mut().insert_overlay(face_ov);
        assert_eq!(
            source_line_start(buf, EmacsBytePos::new(14)),
            EmacsBytePos::new(12)
        );

        // Overlay carrying `invisible` across byte 11 (line1's newline) retreats to line1's start (byte 6).
        let inv_ov = Value::make_overlay(neovm_value::heap_types::OverlayDataInit {
            serial: neovm_value::heap_types::OverlaySerialSource::Preserved(
                neovm_value::heap_types::OverlaySerial::from_u64(2).unwrap(),
            ),
            plist: Value::list(vec![Value::symbol("invisible"), Value::T]),
            buffer: Some(buf_id),
            start: 8,
            end: 14,
            front_advance: false,
            rear_advance: false,
        });
        buf.overlays_mut().insert_overlay(inv_ov);
        assert_eq!(
            source_line_start(buf, EmacsBytePos::new(14)),
            EmacsBytePos::new(6)
        );

        // Text property `display` across byte 5 (line0's newline) retreats all the way to byte 0.
        buf.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(EmacsBytePos::new(3), EmacsBytePos::new(8)),
            Value::symbol("display"),
            Value::string("X"),
        );
        assert_eq!(
            source_line_start(buf, EmacsBytePos::new(14)),
            EmacsBytePos::new(0)
        );
    }
}
