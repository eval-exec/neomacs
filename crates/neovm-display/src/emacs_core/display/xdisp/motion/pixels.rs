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
    let char_h = eval
        .frame_manager()
        .get(frame)
        .map_or(16.0, |f| f64::from(f.char_height.max(1.0)));
    let est_lines = ((offset.unsigned_abs() as f64) / char_h)
        .ceil()
        .clamp(1.0, 32.0) as usize;
    let Some(source) = eval.edit.buffers.get(buffer) else {
        return Ok(None);
    };
    let mut start = measurement::backtrack(source, origin, est_lines);
    // Start near the requested anchor using `RowGeometry` (skips per-char
    // `DisplayPoint`s while still populating `QueryCache` for the immediately
    // following `pos-visible-in-window-p` query). Wrapped lines and larger
    // pixel displacements expand through the loop.
    let mut count = est_lines.saturating_add(1).max(2);
    let mut progress_guard = super::MeasurementProgressGuard::new();
    loop {
        let Some(snapshot) = measurement::query_row_geometry(
            eval,
            frame,
            window,
            buffer,
            start,
            NonZeroUsize::new(count).unwrap(),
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
            start = measurement::backtrack(
                eval.edit.buffers.get(buffer).expect("validated buffer"),
                start,
                count,
            );
        } else if rows.is_empty()
            || stamp.last_end() == Some(accessible.end_lisp())
            || progress == super::MeasurementProgress::Stalled
        {
            return Err(signal(
                LispCondition::Error,
                vec![Value::string(
                    "Pixel measurement origin is outside measured coverage",
                )],
            ));
        }
        count = count.checked_mul(2).ok_or_else(|| {
            signal(
                LispCondition::Error,
                vec![Value::string(
                    "Pixel measurement exceeds the row address space",
                )],
            )
        })?;
    }
}
