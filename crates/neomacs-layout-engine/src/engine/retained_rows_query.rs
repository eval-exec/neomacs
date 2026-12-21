//! Bounded GUI row queries over the last accepted layout.

use super::{LayoutEngine, prepared_viewports::measure_retained_rows};
use crate::display_when::DisplayWhenRecord;
use crate::fixed_symbols::{LINE_PREFIX, WRAP_PREFIX};
use crate::incremental_layout::MatrixValidity;
use crate::neovm_bridge::{
    ForwardScrollMeasurement, LayoutBufferView, RustBufferAccess, point_breaks_static_composition,
    visible_display_value,
};
use neomacs_display_protocol::types::DisplayWindowId;
use neovm_core::emacs_core::{Context, Value};
use neovm_core::window::display::{
    SnapshotFontificationStatus, WindowDisplayContextExt, layout_query_plists_are_current,
    snapshot_fontification_status,
};
use neovm_core::window::{
    FontificationHookMatch, FrameId, SnapshotContentKind, SnapshotReuseScope, WindowId,
    WindowLayoutQuery, WindowLayoutQueryScope,
};

/// Projection scope for [`LayoutEngine::query_published_gui_rows`].
#[derive(Clone, Copy, Debug)]
enum PublishedGuiQuery {
    /// Bounded row slice (`WindowLayoutQueryScope::Rows`).
    Rows {
        scope: WindowLayoutQueryScope,
        start: neovm_core::buffer::LispCharPos1,
        count: std::num::NonZeroUsize,
    },
    /// Geometry-only text extent (`WindowLayoutQueryScope::TextExtentGeometry`,
    /// used by `window-text-pixel-size` when `direct_text_extent` declines on
    /// non-ASCII, `display` properties, or non-zero `vscroll`).
    TextExtentGeometry {
        buffer_id: neovm_core::buffer::BufferId,
        start: neovm_core::buffer::LispCharPos1,
        end: neovm_core::buffer::LispCharPos1,
        width: Option<usize>,
        height: Option<std::num::NonZeroUsize>,
    },
}

impl PublishedGuiQuery {
    fn from_scope(scope: WindowLayoutQueryScope) -> Option<Self> {
        match scope {
            WindowLayoutQueryScope::Rows { start, count } => Some(Self::Rows {
                scope,
                start,
                count,
            }),
            WindowLayoutQueryScope::TextExtentGeometry {
                buffer,
                start,
                end,
                width,
                height,
            } => Some(Self::TextExtentGeometry {
                buffer_id: buffer,
                start,
                end,
                width,
                height,
            }),
            _ => None,
        }
    }
}

impl LayoutEngine {
    pub(super) fn query_published_gui_rows(
        &self,
        evaluator: &Context,
        frame: FrameId,
        window: WindowId,
        scope: WindowLayoutQueryScope,
    ) -> Option<WindowLayoutQuery> {
        match PublishedGuiQuery::from_scope(scope)? {
            PublishedGuiQuery::Rows {
                scope,
                start,
                count,
            } => self.query_published_gui_rows_slice(evaluator, frame, window, scope, start, count),
            PublishedGuiQuery::TextExtentGeometry {
                buffer_id,
                start,
                end,
                width,
                height,
            } => self.query_published_gui_text_extent_geometry(
                evaluator, frame, window, buffer_id, start, end, width, height,
            ),
        }
    }

    fn query_published_gui_rows_slice(
        &self,
        evaluator: &Context,
        frame: FrameId,
        window: WindowId,
        scope: WindowLayoutQueryScope,
        start: neovm_core::buffer::LispCharPos1,
        count: std::num::NonZeroUsize,
    ) -> Option<WindowLayoutQuery> {
        let live_frame = evaluator.frame_manager().get(frame)?;
        if self.retained_frame != Some(frame)
            || live_frame.effective_window_system().is_none()
            || live_frame.selected_window != window
        {
            return None;
        }
        let buffer_id = live_frame.find_window(window)?.buffer_id()?;
        let buffer = evaluator.buffer_manager().get(buffer_id)?;
        let window_id = DisplayWindowId::new(window.0 as i64);
        let retained = self.retained_window_matrices.get(&window_id)?;
        let accepted = retained.display_snapshot.as_ref();
        if retained.validity != MatrixValidity::Valid
            || !std::ptr::eq(accepted, live_frame.redisplay_snapshot(window)?)
            || !accepted.regions_materialized
            || retained.key.chars_modified_tick != buffer.chars_modified_tick()
            || retained.key.props_modified_tick != buffer.props_modified_tick()
            || retained.text_props_mutation_tick != Some(buffer.text_props_mutation_tick())
            || retained.key.show_trailing_whitespace
            || retained.key.display_line_numbers.enabled()
            || retained.key.selective_display != 0
            || retained.key.extra_line_spacing.fract() != 0.0
        {
            return None;
        }

        // The published body rows use body-relative row numbering. A walk
        // counts accepted header and tab rows before the first body row.
        if accepted.regions.header_line.is_some() || accepted.regions.tab_line.is_some() {
            return None;
        }

        let recorded = accepted.layout_freshness.as_ref()?;
        let current = evaluator.window_display_snapshot_freshness(frame, window, buffer_id)?;
        let pinned = recorded.match_for_reuse(
            &current,
            SnapshotReuseScope::ExactIgnoringPoint,
            FontificationHookMatch::DeferredToPendingFontificationCheck,
        )?;
        if !current.overlays_face_only
            || current.window.hscroll != 0
            || current.window.vscroll != 0
            || buffer.point_lisp_char_pos() != current.window.point
            || point_breaks_static_composition(
                buffer,
                recorded.window.point.to_char_pos(),
                current.window.point.to_char_pos(),
            )
        {
            return None;
        }
        let SnapshotFontificationStatus::Satisfied(_) =
            snapshot_fontification_status(evaluator, buffer, accepted, pinned)
        else {
            return None;
        };

        let history = self.frame_visual_histories.get(frame)?;
        let sources = history.cursor_sources_for(window_id)?;
        // Row projection drops cursor geometry. A fresh walk is needed to
        // resolve explicit string cursors, even when their sources are unchanged.
        if history.display_when_for(window_id)?.record != DisplayWhenRecord::NoSites
            || sources.ordinary_cursor_source_proof().is_none()
            || !super::scroll_coverage::inactive_overlay_arrows(evaluator, Some(buffer_id))
            || crate::neovm_bridge::resolve_single_layout_var(
                buffer,
                evaluator.variables(),
                crate::neovm_bridge::LayoutVar::FaceRemappingAlist,
            )
            .is_some_and(|value| !value.is_nil())
            || [&LINE_PREFIX, &WRAP_PREFIX].into_iter().any(|property| {
                visible_display_value(evaluator, buffer_id, property.id())
                    .is_some_and(|value| !value.is_nil())
                    || buffer.layout_text_prop_present_anywhere(Value::symbol(property))
            })
        {
            return None;
        }

        // An interior slice needs a real source restart and a visible row
        // after the requested range. Display strings and clipped edges do
        // not prove either boundary.
        let first = accepted
            .rows
            .iter()
            .position(|row| row.start_buffer_pos == Some(start))?;
        let after = first.checked_add(count.get())?;
        let bracketed = accepted.rows.get(first.checked_sub(1)?..=after)?;
        let previous = bracketed.first()?;
        let previous_glyphs = retained
            .matrix
            .rows
            .get(usize::try_from(previous.row).ok()?)?;
        if previous_glyphs.continued
            || previous_glyphs.next_buffer_row_start() != Some(start.to_char_pos().get())
            || bracketed
                .iter()
                .any(|row| !row.end_source.is_buffer() || row.truncated_end_buffer_pos.is_some())
        {
            return None;
        }
        let source_start = start.as_i64() - 1;
        if RustBufferAccess::new(buffer).forward_scroll_measurement(source_start - 1, source_start)
            != ForwardScrollMeasurement::SourceLineEstimate
        {
            return None;
        }
        let body = accepted.regions.text_body;
        for row in accepted.rows.get(first..after)? {
            let glyphs = retained.matrix.rows.get(usize::try_from(row.row).ok()?)?;
            let top = accepted.regions.outer.y + glyphs.pixel_y;
            if top < body.y
                || top + glyphs.height_px > body.bottom()
                || glyphs.height_px.fract() != 0.0
                || glyphs.line_spacing_px.fract() != 0.0
            {
                return None;
            }
        }

        let query = measure_retained_rows(evaluator, retained, buffer, &current, scope, start)?;
        let end = query.end();
        if bracketed.last()?.start_buffer_pos != Some(end) {
            return None;
        }
        let mut snapshot = query.into_geometry()?;
        snapshot.posn_matrix = None;
        snapshot.eob_overlay_motion = Default::default();
        snapshot.trailing_newline_ascent = None;
        Some(WindowLayoutQuery::new(end, Some(snapshot)))
    }

    /// Answer `TextExtentGeometry` (`window-text-pixel-size`) directly from the
    /// window's validated published GUI matrix when `direct_text_extent`
    /// declined (e.g. CJK/NerdFont, `display` properties, or non-zero `vscroll`)
    /// and `[start, end)` is covered by non-wrapping, non-truncated, LTR buffer
    /// rows in the current accepted layout.
    #[allow(clippy::too_many_arguments)]
    fn query_published_gui_text_extent_geometry(
        &self,
        evaluator: &Context,
        frame: FrameId,
        window: WindowId,
        buffer_id: neovm_core::buffer::BufferId,
        start: neovm_core::buffer::LispCharPos1,
        end: neovm_core::buffer::LispCharPos1,
        width: Option<usize>,
        height: Option<std::num::NonZeroUsize>,
    ) -> Option<WindowLayoutQuery> {
        let live_frame = evaluator.frame_manager().get(frame)?;
        if self.retained_frame != Some(frame) || live_frame.effective_window_system().is_none() {
            return None;
        }
        if live_frame.find_window(window)?.buffer_id()? != buffer_id {
            return None;
        }
        let buffer = evaluator.buffer_manager().get(buffer_id)?;
        let window_id = DisplayWindowId::new(window.0 as i64);
        let retained = self.retained_window_matrices.get(&window_id)?;
        let accepted = retained.display_snapshot.as_ref();
        if retained.validity != MatrixValidity::Valid
            || !std::ptr::eq(accepted, live_frame.redisplay_snapshot(window)?)
            || !accepted.regions_materialized
            || retained.key.chars_modified_tick != buffer.chars_modified_tick()
            || retained.key.props_modified_tick != buffer.props_modified_tick()
            || retained.text_props_mutation_tick != Some(buffer.text_props_mutation_tick())
            || retained.key.show_trailing_whitespace
            || retained.key.display_line_numbers.enabled()
            || retained.key.selective_display != 0
            || retained.key.extra_line_spacing != 0.0
        {
            return None;
        }
        if accepted.regions.header_line.is_some() || accepted.regions.tab_line.is_some() {
            return None;
        }

        let recorded = accepted.layout_freshness.as_ref()?;
        let current = evaluator.window_display_snapshot_freshness(frame, window, buffer_id)?;
        let pinned = recorded.match_for_reuse(
            &current,
            SnapshotReuseScope::ExactIgnoringPoint,
            FontificationHookMatch::DeferredToPendingFontificationCheck,
        )?;
        if !current.overlays_face_only
            || current.window.hscroll != 0
            || buffer.point_lisp_char_pos() != current.window.point
            || point_breaks_static_composition(
                buffer,
                recorded.window.point.to_char_pos(),
                current.window.point.to_char_pos(),
            )
        {
            return None;
        }
        let SnapshotFontificationStatus::Satisfied(_) =
            snapshot_fontification_status(evaluator, buffer, accepted, pinned)
        else {
            return None;
        };

        let history = self.frame_visual_histories.get(frame)?;
        let sources = history.cursor_sources_for(window_id)?;
        if history.display_when_for(window_id)?.record != DisplayWhenRecord::NoSites
            || sources.ordinary_cursor_source_proof().is_none()
            || !sources.can_replay()
            || !sources.unchanged()
            || !super::scroll_coverage::inactive_overlay_arrows(evaluator, Some(buffer_id))
            || crate::neovm_bridge::resolve_single_layout_var(
                buffer,
                evaluator.variables(),
                crate::neovm_bridge::LayoutVar::FaceRemappingAlist,
            )
            .is_some_and(|value| !value.is_nil())
            || [&LINE_PREFIX, &WRAP_PREFIX].into_iter().any(|property| {
                visible_display_value(evaluator, buffer_id, property.id())
                    .is_some_and(|value| !value.is_nil())
                    || buffer.layout_text_prop_present_anywhere(Value::symbol(property))
            })
        {
            return None;
        }

        let accessible = buffer.accessible_char_region();
        let begv = accessible.start_lisp();
        let zv = accessible.end_lisp();
        let start = start.clamp(begv, zv);
        let end = end.clamp(begv, zv);
        if start >= end {
            return None;
        }
        if start != begv
            && buffer.char_before_emacs_byte_pos(buffer.lisp_pos_to_emacs_byte_pos(start))
                != Some('\n')
        {
            return None;
        }

        let first = accepted
            .rows
            .iter()
            .position(|row| row.start_buffer_pos == Some(start))?;
        if first > 0 {
            let previous = accepted.rows.get(first - 1)?;
            let previous_glyphs = retained
                .matrix
                .rows
                .get(usize::try_from(previous.row).ok()?)?;
            if previous_glyphs.continued
                || previous_glyphs.next_buffer_row_start() != Some(start.to_char_pos().get())
            {
                return None;
            }
        }

        let end_preceded_by_newline =
            buffer.char_before_emacs_byte_pos(buffer.lisp_pos_to_emacs_byte_pos(end)) == Some('\n');
        let y_limit_px = height.map(|h| i64::try_from(h.get()).unwrap_or(i64::MAX));
        let max_width_px = width.map(|w| i64::try_from(w).unwrap_or(i64::MAX));

        let available = accepted.rows.get(first..)?;
        let mut count = 0usize;
        let mut cum_height = 0i64;
        let mut reached_end = start;
        let mut covered_end = false;
        let mut stopped_by_y_limit = false;

        for row in available {
            let glyphs = retained.matrix.rows.get(usize::try_from(row.row).ok()?)?;
            let row_start = row.start_buffer_pos?;
            let _row_end = row.end_buffer_pos?;
            if row_start > end {
                return None;
            }
            if row_start == end {
                if end == zv && end_preceded_by_newline && glyphs.ends_at_zv {
                    if y_limit_px.is_some_and(|limit| cum_height >= limit) {
                        stopped_by_y_limit = true;
                        break;
                    }
                    if !row.end_source.is_buffer()
                        || row.height <= 0
                        || glyphs.height_px.fract() != 0.0
                        || glyphs.line_spacing_px.fract() != 0.0
                    {
                        return None;
                    }
                    count += 1;
                    reached_end = end;
                    covered_end = true;
                }
                break;
            }
            if y_limit_px.is_some_and(|limit| cum_height >= limit) {
                stopped_by_y_limit = true;
                break;
            }
            // GNU `window_text_pixel_size` disables bidi (`it.bidi_p = false`),
            // and non-wrapping/non-truncated lines have identical layout across
            // any `x_limit >= row.end_x`. Require every text glyph to be pure
            // LTR (`bidi_level == 0`) so embedded RTL runs cannot differ.
            if !glyphs.displays_text
                || glyphs.reversed_p
                || glyphs.glyphs[neomacs_display_protocol::glyph_matrix::GlyphArea::Text.index()]
                    .iter()
                    .any(|glyph| glyph.bidi_level != 0)
                || glyphs.continued
                || glyphs.truncated_left
                || row.truncated_end_buffer_pos.is_some()
                || !row.end_source.is_buffer()
                || row.height <= 0
                || glyphs.height_px.fract() != 0.0
                || glyphs.line_spacing_px.fract() != 0.0
            {
                return None;
            }
            if max_width_px.is_some_and(|limit| row.end_x > limit) {
                return None;
            }
            let next_start = neovm_core::buffer::LispCharPos1::from_one_based_usize(
                glyphs.next_buffer_row_start()?.checked_add(1)?,
            )
            .min(zv);
            if next_start > end {
                // `end` falls mid-line; defer to canonical walk.
                return None;
            }
            count += 1;
            cum_height = cum_height.checked_add(row.height)?;
            reached_end = next_start;
            if next_start == end {
                covered_end = true;
                if !(end == zv && end_preceded_by_newline) {
                    break;
                }
            } else if glyphs.ends_at_zv && end == zv {
                reached_end = end;
                covered_end = true;
                break;
            }
        }

        if count == 0 || (!covered_end && !stopped_by_y_limit) {
            return None;
        }
        let selected = available.get(..count)?;
        if selected
            .windows(2)
            .any(|pair| pair[0].y + pair[0].height != pair[1].y)
        {
            return None;
        }
        if !layout_query_plists_are_current(evaluator, buffer, accepted, start, reached_end) {
            return None;
        }

        let first_row = selected.first()?;
        let last_row = selected.last()?;
        let top = (accepted.regions.text_body.y - accepted.regions.outer.y).round() as i64;
        let dy = top.checked_sub(first_row.y)?;
        let dr = -first_row.row;

        // When `end < zv` is preceded by `'\n'` and `y_limit` was not reached,
        // canonical `TextExtent` emits an empty insertion row at `end`. Only
        // synthesize it with `default_line_pixel_height` when `end` is proven
        // not to carry a non-default-height face (and overlays are empty).
        let needs_trailing_empty_row = covered_end
            && !stopped_by_y_limit
            && end_preceded_by_newline
            && last_row.start_buffer_pos != Some(end)
            && y_limit_px.is_none_or(|limit| cum_height < limit);
        let trailing_empty_row = if needs_trailing_empty_row {
            let default_h = retained.key.default_line_pixel_height.max(1);
            let boundary_face_is_default_height = buffer.overlays().is_empty()
                && (buffer
                    .text_props_get_property_at_char_pos(end.to_char_pos(), Value::symbol("face"))
                    .is_none_or(Value::is_nil)
                    || available.get(count).is_some_and(|next_row| {
                        next_row.start_buffer_pos == Some(end) && next_row.height == default_h
                    }));
            if !boundary_face_is_default_height {
                return None;
            }
            let next_row_idx = last_row.row + dr + 1;
            let next_y = last_row.y + dy + last_row.height;
            Some(neovm_core::window::DisplayRowSnapshot {
                row: next_row_idx,
                y: next_y,
                height: default_h,
                extra_line_spacing: 0,
                start_x: 0,
                start_col: 0,
                end_x: 0,
                end_col: 0,
                start_buffer_pos: Some(end),
                end_buffer_pos: Some(end),
                end_source: neovm_core::window::DisplayRowEndSource::Buffer,
                leading_skip: neovm_core::window::DisplayRowLeadingSkip::None,
                truncated_end_buffer_pos: None,
                fringe: Default::default(),
            })
        } else {
            None
        };
        let mut rows = selected.to_vec();
        for row in &mut rows {
            row.row += dr;
            row.y += dy;
        }
        if let Some(empty_row) = trailing_empty_row {
            rows.push(empty_row);
        }
        let snapshot = neovm_core::window::WindowDisplaySnapshot {
            window_id: window,
            content_kind: SnapshotContentKind::GUI_ROW_GEOMETRY_ONLY,
            rows,
            ..Default::default()
        };
        Some(WindowLayoutQuery::new(reached_end, Some(snapshot)))
    }
}
