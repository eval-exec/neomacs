//! Pixel extents preceding a source anchor, measured by redisplay's row walk.

use super::*;
use std::num::NonZeroUsize;

pub(crate) struct BackwardPixelExtent {
    pub start: LispCharPos1,
    pub width: i64,
    pub height: i64,
}

/// The precision-scroll caller excludes the row at `origin`. A negative pixel
/// offset selects the row covering that displacement, then measures all whole
/// rows up to the anchor. Neither the selected row nor its height can be
/// inferred from the frame's default font, even for a one-pixel displacement.
pub(crate) fn backward_extent(
    eval: &mut Context,
    frame: FrameId,
    window: WindowId,
    buffer: BufferId,
    origin: LispCharPos1,
    offset: i64,
) -> Result<Option<BackwardPixelExtent>, Flow> {
    debug_assert!(offset < 0);
    let delta_px = offset.unsigned_abs();
    let Some((mut start, mut backtrack_lines, line_h)) =
        measurement::backtrack_for_pixel_delta(eval, frame, window, buffer, origin, delta_px, 32)
    else {
        return Ok(None);
    };
    // Start with `PixelsGeometry` (`GUI_ROW_GEOMETRY_ONLY` / `TTY_ROW_GEOMETRY_ONLY`):
    // skips per-character `DisplayPoint` and glyph-row materialization on GUI
    // while populating `QueryCache` so an immediately following backward-scroll
    // `Position` query (`pos-visible-in-window-p`) can reuse `[new_start, old_start)`.
    let initial_height = (backtrack_lines as u64)
        .saturating_mul(line_h)
        .saturating_add(line_h)
        .max(line_h.saturating_mul(3))
        .min((usize::MAX / 2) as u64);
    let mut budget_height = usize::try_from(initial_height.max(1)).unwrap_or(usize::MAX / 2);
    let mut progress_guard = super::MeasurementProgressGuard::new();
    loop {
        let Some(snapshot) = measurement::query_pixels_geometry(
            eval,
            frame,
            window,
            buffer,
            start,
            NonZeroUsize::new(budget_height).expect("nonzero pixel budget"),
        )?
        else {
            return Ok(None);
        };
        let accessible = eval
            .edit
            .buffers
            .get(buffer)
            .ok_or_else(|| {
                signal(
                    LispCondition::Error,
                    vec![Value::string("Pixel measurement buffer was deleted")],
                )
            })?
            .accessible_char_region();
        let rows = snapshot_text_rows(&snapshot);
        let stamp = super::MeasurementProgressStamp::from_rows(start, &rows);
        let progress = progress_guard.observe(stamp);
        let measured_height = rows.first().zip(rows.last()).map_or(0u64, |(first, last)| {
            last.y
                .saturating_add(last.height)
                .saturating_sub(first.y)
                .max(0) as u64
        });
        // A continuation boundary can also be the preceding row's end. The
        // row starting at the anchor owns its y, not the preceding row.
        let anchor = rows
            .iter()
            .position(|row| row.start_buffer_pos == Some(origin))
            .or_else(|| snapshot_row_index_for_pos(&rows, origin));
        if let Some(anchor) = anchor {
            let goal = rows[anchor].y.saturating_add(offset);
            if goal >= rows[0].y || start == accessible.start_lisp() {
                let target = rows
                    .slice(..=anchor)
                    .iter()
                    .rposition(|row| row.y <= goal)
                    .unwrap_or(0);
                return Ok(Some(BackwardPixelExtent {
                    start: rows[target].start_buffer_pos.expect("source row"),
                    height: rows[anchor].y.saturating_sub(rows[target].y),
                    width: rows
                        .slice(target..anchor)
                        .iter()
                        .map(|row| row.end_x.saturating_sub(row.start_x).max(0))
                        .max()
                        .unwrap_or(0),
                }));
            }
            // Grow backtracking geometrically in lockstep with `budget_height`
            // (lower-bounded by the observed pixel deficit) so large negative
            // pixel offsets reach `BEGV` in `O(log N)` iterations without
            // overflowing `budget_height`.
            let deficit_px = rows[0].y.saturating_sub(goal).max(0) as u64;
            let deficit_lines = usize::try_from(deficit_px.div_ceil(line_h)).unwrap_or(usize::MAX);
            let extra_lines = backtrack_lines.max(deficit_lines).max(1);
            start = measurement::backtrack(
                eval.edit.buffers.get(buffer).expect("validated buffer"),
                start,
                extra_lines,
            );
            backtrack_lines = backtrack_lines.saturating_add(extra_lines);
        } else if rows.is_empty()
            || stamp.last_end() == Some(accessible.end_lisp())
            || (progress == super::MeasurementProgress::Stalled
                && measured_height < budget_height as u64)
        {
            return Err(signal(
                LispCondition::Error,
                vec![Value::string(
                    "Pixel measurement origin is outside measured coverage",
                )],
            ));
        }
        // Jump past a single tall row (e.g. an image or scaled face) whose
        // height exceeded `budget_height`, then double geometrically.
        let floor_next = usize::try_from(measured_height.saturating_add(line_h))
            .ok()
            .unwrap_or(usize::MAX);
        budget_height = budget_height
            .checked_mul(2)
            .map(|doubled| doubled.max(floor_next))
            .ok_or_else(|| {
                signal(
                    LispCondition::Error,
                    vec![Value::string(
                        "Pixel measurement exceeds the row address space",
                    )],
                )
            })?;
    }
}
