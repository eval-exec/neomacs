//! Read certified worker geometry as a bounded, renderer-inert row query.
//! History alone grants no authority: source identity and captured Lisp reads
//! must still match. Partial, ambiguous or unsupported coverage falls back.
use super::*;
use neovm_core::window::display::{WindowDisplayContextExt, layout_query_plists_are_current};
use neovm_core::{
    buffer::LispCharPos1,
    window::{
        FrameId, PresentedBodyRowSnapshot, WindowId, WindowLayoutQuery, WindowLayoutQueryScope,
    },
};

impl PreparedViewports {
    pub(in crate::engine) fn measure_rows(
        &self,
        evaluator: &neovm_core::emacs_core::Context,
        frame: FrameId,
        window: WindowId,
        scope: WindowLayoutQueryScope,
    ) -> Option<WindowLayoutQuery> {
        tracing::trace!(target: "neomacs_layout_engine::motion_geometry", ?scope,
            entries = self.entries.len(), "prepared row candidates");
        let start = match scope {
            WindowLayoutQueryScope::Rows { start, .. }
            | WindowLayoutQueryScope::RowsUntil { start, .. }
            | WindowLayoutQueryScope::RowGeometry { start, .. }
            | WindowLayoutQueryScope::RowGeometryUntil { start, .. }
            | WindowLayoutQueryScope::Pixels { start, .. }
            | WindowLayoutQueryScope::PixelsUntil { start, .. }
            | WindowLayoutQueryScope::PixelsGeometry { start, .. }
            | WindowLayoutQueryScope::PixelsGeometryUntil { start, .. } => start,
            WindowLayoutQueryScope::Viewport
            | WindowLayoutQueryScope::CoordinateY { .. }
            | WindowLayoutQueryScope::Position { .. }
            | WindowLayoutQueryScope::TextExtent { .. }
            | WindowLayoutQueryScope::TextExtentGeometry { .. } => {
                return None;
            }
        };
        let buffer_id = evaluator
            .frame_manager()
            .get(frame)?
            .find_window(window)?
            .buffer_id()?;
        if !scroll_coverage::inactive_overlay_arrows(evaluator, Some(buffer_id)) {
            tracing::trace!(target: "neomacs_layout_engine::motion_geometry",
                "prepared rows declined: active overlay arrows");
            return None;
        }
        let buffer = evaluator.buffer_manager().get(buffer_id)?;
        // A synchronous query must still run unfontified-source Lisp. Worker
        // paint alone does not certify that those callbacks have happened.
        let fontification = crate::neovm_bridge::visible_display_value(
            evaluator,
            buffer_id,
            crate::fixed_symbols::FONTIFICATION_FUNCTIONS.id(),
        );
        if fontification.is_some_and(|value| !value.is_nil()) {
            tracing::trace!(target: "neomacs_layout_engine::motion_geometry",
                "prepared rows declined: fontification callbacks");
            return None;
        }
        let current = evaluator.window_display_snapshot_freshness(frame, window, buffer_id)?;
        self.entries.iter().rev().find_map(|entry| {
            tracing::trace!(target: "neomacs_layout_engine::motion_geometry", ?scope,
                computed = entry.computed,
                collections_match = entry.cursor_sources.as_ref()
                    .is_some_and(|sources| sources.can_replay() && sources.unchanged()),
                fontset_matches = entry.retained.key.fontset_generation
                    == neovm_core::emacs_core::fontset::fontset_generation(),
                start_present = entry.retained.display_snapshot.rows.iter()
                    .any(|row| row.start_buffer_pos == Some(start)),
                owner_matches = entry.frame == frame && entry.window.get() == window.0 as i64,
                point_matches = buffer.point_lisp_char_pos().as_i64() == entry.retained.key.point + 1,
                freshness_matches = entry.query_freshness.as_ref()
                    .is_some_and(|freshness| freshness.same_query_row_content(&current)),
                "prepared row candidate");
            if !entry.computed
                || entry.frame != frame
                || entry.window.get() != window.0 as i64
                || !entry.dependencies_valid()
                || !entry
                    .query_freshness
                    .as_ref()?
                    .same_query_row_content(&current)
                || buffer.point_lisp_char_pos().as_i64() != entry.retained.key.point + 1
            {
                return None;
            }
            measure_retained_rows(evaluator, &entry.retained, buffer, &current, scope, start)
        })
    }
}

/// Project a validated viewport's covered rows into the query's coordinate space.
pub(in crate::engine) fn measure_retained_rows(
    evaluator: &neovm_core::emacs_core::Context,
    retained: &RetainedWindowMatrix,
    buffer: &neovm_core::buffer::Buffer,
    current: &neovm_core::window::WindowDisplaySnapshotFreshness,
    scope: WindowLayoutQueryScope,
    start: LispCharPos1,
) -> Option<WindowLayoutQuery> {
    let original = &retained.display_snapshot;
    let first = original
        .rows
        .iter()
        .position(|row| row.start_buffer_pos == Some(start))?;
    let available = original.rows.get(first..)?;
    let pixel_bottom = match scope {
        WindowLayoutQueryScope::Pixels { height, .. }
        | WindowLayoutQueryScope::PixelsUntil { height, .. }
        | WindowLayoutQueryScope::PixelsGeometry { height, .. }
        | WindowLayoutQueryScope::PixelsGeometryUntil { height, .. } => Some(
            available
                .first()?
                .y
                .checked_add(i64::try_from(height.get()).ok()?)?,
        ),
        _ => None,
    };
    let take_until_stop_after =
        |limit: Option<usize>, stop_after: LispCharPos1, bottom: Option<i64>| -> (usize, bool) {
            let mut taken = 0;
            let mut covered = false;
            for row in available {
                if limit.is_some_and(|max| taken >= max) {
                    break;
                }
                if bottom.is_some_and(|limit_y| row.y >= limit_y) {
                    break;
                }
                // Admit one continuation row past `stop_after` when
                // `stop_after` fell in a zero-glyph wrap-boundary gap
                // uncovered by the preceding row.
                if row.start_buffer_pos.is_some_and(|pos| pos > stop_after) && covered {
                    break;
                }
                taken += 1;
                if row
                    .truncated_end_buffer_pos
                    .or(row.end_buffer_pos)
                    .is_some_and(|end| end >= stop_after)
                    || row.start_buffer_pos.is_some_and(|pos| pos > stop_after)
                {
                    covered = true;
                }
            }
            (taken, covered)
        };
    let (count, stop_after_covered) = match scope {
        WindowLayoutQueryScope::Rows { count, .. }
        | WindowLayoutQueryScope::RowGeometry { count, .. } => (count.get(), true),
        WindowLayoutQueryScope::RowsUntil {
            count, stop_after, ..
        }
        | WindowLayoutQueryScope::RowGeometryUntil {
            count, stop_after, ..
        } => take_until_stop_after(Some(count.get()), stop_after, None),
        WindowLayoutQueryScope::Pixels { .. } | WindowLayoutQueryScope::PixelsGeometry { .. } => (
            available
                .iter()
                .take_while(|row| row.y < pixel_bottom.expect("pixel extent"))
                .count(),
            true,
        ),
        WindowLayoutQueryScope::PixelsUntil { stop_after, .. }
        | WindowLayoutQueryScope::PixelsGeometryUntil { stop_after, .. } => {
            take_until_stop_after(None, stop_after, pixel_bottom)
        }
        WindowLayoutQueryScope::Viewport
        | WindowLayoutQueryScope::CoordinateY { .. }
        | WindowLayoutQueryScope::Position { .. }
        | WindowLayoutQueryScope::TextExtent { .. }
        | WindowLayoutQueryScope::TextExtentGeometry { .. } => {
            return None;
        }
    };
    let selected = available.get(..count)?;
    let first_row = selected.first()?;
    let last_row = selected.last()?;
    // Starting in a continuation can change prefix/tab/bidi context.
    // Leave that case to the canonical source walker.
    if start != buffer.accessible_char_region().start_lisp()
        && buffer.char_before_emacs_byte_pos(buffer.lisp_pos_to_emacs_byte_pos(start)) != Some('\n')
    {
        return None;
    }
    if selected
        .windows(2)
        .any(|pair| pair[0].y + pair[0].height != pair[1].y)
        || selected.iter().any(|row| {
            row.height <= 0 || row.start_buffer_pos.is_none() || row.end_buffer_pos.is_none()
        })
    {
        return None;
    }
    let last_glyph = retained
        .matrix
        .rows
        .get(usize::try_from(last_row.row).ok()?)?;
    let end =
        LispCharPos1::from_one_based_usize(last_glyph.next_buffer_row_start()?.checked_add(1)?)
            .min(buffer.accessible_char_region().end_lisp());
    // Worker admission can hold only a prefix of the requested
    // extent. Never confuse that storage boundary with buffer EOB.
    if let Some(bottom) = pixel_bottom
        && last_row.y.checked_add(last_row.height)? < bottom
        && end != buffer.accessible_char_region().end_lisp()
    {
        return None;
    }
    if let WindowLayoutQueryScope::RowsUntil {
        count: requested_count,
        stop_after,
        ..
    }
    | WindowLayoutQueryScope::RowGeometryUntil {
        count: requested_count,
        stop_after,
        ..
    } = scope
        && selected.len() < requested_count.get()
        && (end <= stop_after || !stop_after_covered)
        && end != buffer.accessible_char_region().end_lisp()
    {
        return None;
    }
    // Projection still depends on the original rows and restart boundaries.
    // Stale live plists must not let this route rescue a rejected cache hit.
    if !layout_query_plists_are_current(evaluator, buffer, original, start, end) {
        return None;
    }
    let top = (original.regions.text_body.y - original.regions.outer.y).round() as i64;
    let dy = top.checked_sub(first_row.y)?;
    let base = original.rows.first()?.row;
    let dr = base.checked_sub(first_row.row)?;
    // An owned copy: the query takes the snapshot by value.
    let mut snapshot = neovm_core::window::WindowDisplaySnapshot::clone(original);
    snapshot.rows = selected.to_vec();
    snapshot.shown_rows = original
        .shown_rows
        .as_ref()
        .and_then(|shown| shown.translated(dr));
    for row in &mut snapshot.rows {
        row.row += dr;
        row.y += dy;
    }
    snapshot.materialize_points_mut();
    snapshot
        .points
        .retain(|point| point.row >= first_row.row && point.row <= last_row.row);
    for point in &mut snapshot.points {
        point.row += dr;
        point.y += dy;
    }
    snapshot.body_rows = snapshot
        .rows
        .iter()
        .map(|row| PresentedBodyRowSnapshot {
            output_row: row.row,
            body_row: row.row - base,
            body_y: row.y - top,
        })
        .collect();
    snapshot.logical_cursor = None;
    snapshot.logical_cursor_dimensions = None;
    snapshot.phys_cursor = None;
    snapshot.chrome_strings = Default::default();
    snapshot.display_strings = original.display_strings.filter_map_glyphs(|mut glyph| {
        if glyph.row < first_row.row || glyph.row > last_row.row {
            return None;
        }
        glyph.row += dr;
        Some(glyph)
    });
    snapshot.regions_materialized = true;
    snapshot.layout_freshness = Some(current.clone());
    snapshot.window_end_record = None;
    snapshot.buffer_modiff = Some(buffer.modified_tick() as i64);
    Some(WindowLayoutQuery::new(end, Some(snapshot)))
}
