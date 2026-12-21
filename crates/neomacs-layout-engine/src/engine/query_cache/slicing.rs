//! A producer-certified source-line restart can reuse a complete pixel-query
//! suffix. These measurements own neither live markers nor presentation rights.

use std::num::NonZeroUsize;

use neovm_core::{
    buffer::LispCharPos1,
    window::{
        FontificationHookMatch, MatrixRow0, WindowDisplaySnapshotFreshness, WindowLayoutQuery,
        display::{FontificationClearedProof, FontificationSpan},
    },
};

pub(super) fn pixels_suffix<'snap>(
    query: &'snap WindowLayoutQuery,
    current: &WindowDisplaySnapshotFreshness,
    source_point: LispCharPos1,
    start: LispCharPos1,
    height: NonZeroUsize,
    restart_rows: &[(LispCharPos1, i64)],
    fontification_cleared: FontificationClearedProof<'snap>,
) -> Option<WindowLayoutQuery> {
    let snapshot = query.geometry()?;
    if !fontification_cleared.matches_snapshot_for_span(snapshot, FontificationSpan::EntireSnapshot)
    {
        return None;
    }
    if !snapshot
        .layout_freshness
        .as_ref()?
        .same_query_row_content_with_fontification(
            current,
            FontificationHookMatch::DeferredToPendingFontificationCheck,
        )
        || !snapshot.regions_materialized
        || !snapshot.chrome_strings.is_empty()
    {
        return None;
    }
    // A retained row boundary is not itself a source restart certificate:
    // wraps and pushed strings can share its anchor. Only the producer knows
    // that it consumed an ordinary newline with no deferred source state.
    let first = snapshot.rows.first()?;
    let offset = snapshot.rows.iter().position(|row| {
        row.start_buffer_pos == Some(start)
            && restart_rows
                .iter()
                .any(|(anchor, index)| *anchor == start && *index == row.row)
    })?;
    if offset == 0 {
        return None;
    }
    let suffix = &snapshot.rows[offset..];
    let selected = suffix.first()?;
    let last = suffix.last()?;
    let row_delta = selected.row.checked_sub(first.row)?;
    let y_delta = selected.y.checked_sub(first.y)?;
    if row_delta <= 0
        || y_delta <= 0
        || suffix.iter().any(|row| {
            row.height <= 0 || row.start_buffer_pos.is_none() || row.end_buffer_pos.is_none()
        })
        || suffix.windows(2).any(|rows| {
            rows[0].y.checked_add(rows[0].height) != Some(rows[1].y)
                || rows[0].row.checked_add(1) != Some(rows[1].row)
        })
        || last.y.checked_add(last.height)?.checked_sub(selected.y)?
            < i64::try_from(height.get()).ok()?
    {
        return None;
    }
    let record = snapshot.window_end_record?;
    // Pixel walks can stage an incomplete extra string row before observing
    // their stop. Its metadata must not masquerade as the complete suffix end.
    if i64::try_from(record.matrix_row().get()).ok()? != last.row {
        return None;
    }
    // Cursor clipping depends on the viewport, rather than on translation
    // alone. The initial restart path admits only point outside the complete
    // retained source extent; such a canonical walk emits neither cursor.
    if (source_point >= start && source_point <= query.end())
        || snapshot
            .logical_cursor
            .is_some_and(|cursor| cursor.row >= selected.row)
        || snapshot
            .phys_cursor
            .as_ref()
            .is_some_and(|cursor| cursor.row >= selected.row)
        || snapshot
            .iter_points()
            .any(|point| point.row >= selected.row && point.buffer_pos < start)
    {
        return None;
    }
    let mut placed = snapshot.clone();
    placed.rows.drain(..offset);
    for row in &mut placed.rows {
        row.row = row.row.checked_sub(row_delta)?;
        row.y = row.y.checked_sub(y_delta)?;
    }
    if let Some(points) = &mut placed.point_rows {
        points.rows = points
            .rows
            .iter()
            .filter(|row| row.row() >= selected.row)
            .map(|row| {
                row.try_replaced_placement(
                    row.row().checked_sub(row_delta)?,
                    row.y().checked_sub(y_delta)?,
                    0,
                )
            })
            .collect::<Option<_>>()?;
    }
    placed.points.retain(|point| point.row >= selected.row);
    for point in &mut placed.points {
        point.row = point.row.checked_sub(row_delta)?;
        point.y = point.y.checked_sub(y_delta)?;
    }
    placed.display_strings = snapshot.display_strings.filter_map_glyphs(|mut glyph| {
        if glyph.row < selected.row {
            return None;
        }
        glyph.row = glyph.row.checked_sub(row_delta)?;
        Some(glyph)
    });
    placed
        .body_rows
        .retain(|row| row.output_row >= selected.row);
    for row in &mut placed.body_rows {
        row.output_row = row.output_row.checked_sub(row_delta)?;
        row.body_row = row.body_row.checked_sub(row_delta)?;
        row.body_y = row.body_y.checked_sub(y_delta)?;
    }
    placed.invisible_entry_starts.retain(|&pos| pos >= start);
    placed.logical_cursor = None;
    placed.logical_cursor_dimensions = None;
    placed.phys_cursor = None;
    placed.window_end_record = Some(
        record.with_matrix_row(MatrixRow0::new(
            record
                .matrix_row()
                .get()
                .checked_sub(usize::try_from(row_delta).ok()?)?,
        )),
    );
    placed.layout_freshness = Some(current.clone());
    tracing::trace!(target: "neomacs_layout_engine::query_cache", ?start,
        dropped_rows = offset, retained_rows = placed.rows.len(),
        "reused certified pixel-query suffix");
    // Pixels may answer with a larger certified observation. Keeping the
    // complete suffix preserves the exact final char/byte offsets from the
    // original walk, instead of inferring a new end from visible positions.
    Some(WindowLayoutQuery::new(query.end(), Some(placed)))
}

/// Slice a producer-certified `RowGeometry` prefix of `count` rows starting at
/// `start` from a larger cached `Rows`/`RowGeometry` query.
///
/// Preserves the snapshot's `content_kind` contract: when `content_kind.has_points()`
/// is true (e.g. GUI `FullPresentation`), per-row points, `point_rows`,
/// `display_strings`, `body_rows`, and `invisible_entry_starts` are filtered and
/// translated in lockstep so every row retains complete point geometry.
pub(super) fn row_geometry_slice<'snap>(
    query: &'snap WindowLayoutQuery,
    current: &WindowDisplaySnapshotFreshness,
    source_point: LispCharPos1,
    start: LispCharPos1,
    count: NonZeroUsize,
    restart_rows: &[(LispCharPos1, i64)],
    fontification_cleared: FontificationClearedProof<'snap>,
) -> Option<WindowLayoutQuery> {
    let snapshot = query.geometry()?;
    if !fontification_cleared.matches_snapshot_for_span(snapshot, FontificationSpan::EntireSnapshot)
    {
        return None;
    }
    if !snapshot
        .layout_freshness
        .as_ref()?
        .same_query_row_content_with_fontification(
            current,
            FontificationHookMatch::DeferredToPendingFontificationCheck,
        )
        || !snapshot.regions_materialized
        || !snapshot.chrome_strings.is_empty()
    {
        return None;
    }
    let first = snapshot.rows.first()?;
    let offset = snapshot.rows.iter().position(|row| {
        row.start_buffer_pos == Some(start)
            && restart_rows
                .iter()
                .any(|(anchor, index)| *anchor == start && *index == row.row)
    })?;
    if offset == 0 {
        return None;
    }
    let end_idx = offset.checked_add(count.get())?;
    let slice = snapshot.rows.get(offset..end_idx)?;
    // Require a following row in the cached snapshot so the exact exclusive
    // `query.end()` is directly observed (or exact full suffix end).
    let end_pos = if let Some(after) = snapshot.rows.get(end_idx) {
        after.start_buffer_pos?
    } else {
        query.end()
    };
    let selected = slice.first()?;
    let last = slice.last()?;
    let row_delta = selected.row.checked_sub(first.row)?;
    let y_delta = selected.y.checked_sub(first.y)?;
    if row_delta <= 0
        || y_delta <= 0
        || slice.iter().any(|row| {
            row.height <= 0
                || row.start_buffer_pos.is_none()
                || row.end_buffer_pos.is_none()
                || !row.end_source.is_buffer()
                || row.truncated_end_buffer_pos.is_some()
        })
        || slice.windows(2).any(|rows| {
            rows[0].y.checked_add(rows[0].height) != Some(rows[1].y)
                || rows[0].row.checked_add(1) != Some(rows[1].row)
        })
    {
        return None;
    }
    if (source_point >= start && source_point <= end_pos)
        || snapshot
            .logical_cursor
            .is_some_and(|cursor| cursor.row >= selected.row && cursor.row <= last.row)
        || snapshot
            .phys_cursor
            .as_ref()
            .is_some_and(|cursor| cursor.row >= selected.row && cursor.row <= last.row)
        || snapshot.iter_points().any(|point| {
            point.row >= selected.row && point.row <= last.row && point.buffer_pos < start
        })
    {
        return None;
    }
    let mut placed = snapshot.clone();
    placed.rows = slice
        .iter()
        .map(|row| {
            let mut r = row.clone();
            r.row = r.row.checked_sub(row_delta)?;
            r.y = r.y.checked_sub(y_delta)?;
            Some(r)
        })
        .collect::<Option<_>>()?;
    if snapshot.content_kind.has_points() {
        if let Some(points) = &mut placed.point_rows {
            points.rows = points
                .rows
                .iter()
                .filter(|row| row.row() >= selected.row && row.row() <= last.row)
                .map(|row| {
                    row.try_replaced_placement(
                        row.row().checked_sub(row_delta)?,
                        row.y().checked_sub(y_delta)?,
                        0,
                    )
                })
                .collect::<Option<_>>()?;
        }
        placed
            .points
            .retain(|point| point.row >= selected.row && point.row <= last.row);
        for point in &mut placed.points {
            point.row = point.row.checked_sub(row_delta)?;
            point.y = point.y.checked_sub(y_delta)?;
        }
        placed.display_strings = snapshot.display_strings.filter_map_glyphs(|mut glyph| {
            if glyph.row < selected.row || glyph.row > last.row {
                return None;
            }
            glyph.row = glyph.row.checked_sub(row_delta)?;
            Some(glyph)
        });
        placed
            .body_rows
            .retain(|row| row.output_row >= selected.row && row.output_row <= last.row);
        for row in &mut placed.body_rows {
            row.output_row = row.output_row.checked_sub(row_delta)?;
            row.body_row = row.body_row.checked_sub(row_delta)?;
            row.body_y = row.body_y.checked_sub(y_delta)?;
        }
    } else {
        placed.points.clear();
        placed.point_rows = None;
        placed.display_strings = Default::default();
        placed.body_rows.clear();
    }
    placed
        .invisible_entry_starts
        .retain(|&pos| pos >= start && pos < end_pos);
    placed.logical_cursor = None;
    placed.logical_cursor_dimensions = None;
    placed.phys_cursor = None;
    placed.window_end_record = None;
    placed.posn_matrix = None;
    placed.eob_overlay_motion = Default::default();
    placed.trailing_newline_ascent = None;
    placed.full_points_from_row = None;
    placed.layout_freshness = Some(current.clone());
    Some(WindowLayoutQuery::new(end_pos, Some(placed)))
}
