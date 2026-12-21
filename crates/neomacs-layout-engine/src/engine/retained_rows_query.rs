//! Bounded GUI row queries over the last accepted layout.

use super::{LayoutEngine, prepared_viewports::measure_retained_rows};
use crate::display_when::DisplayWhenRecord;
use crate::fixed_symbols::{LINE_PREFIX, WRAP_PREFIX};
use crate::incremental_layout::{MatrixValidity, RetainedWindowMatrix};
use crate::neovm_bridge::{
    ForwardScrollMeasurement, LayoutBufferView, RustBufferAccess, point_breaks_static_composition,
    visible_display_value,
};
use neomacs_display_protocol::types::DisplayWindowId;
use neovm_core::emacs_core::{Context, Value};
use neovm_core::window::display::{
    FontificationSpan, SnapshotFontificationStatus, WindowDisplayContextExt,
    layout_query_plists_are_current, snapshot_fontification_status,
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
    TextExtentGeometry(PublishedTextExtentRequest),
}

#[derive(Clone, Copy, Debug)]
struct PublishedTextExtentRequest {
    buffer_id: neovm_core::buffer::BufferId,
    start: neovm_core::buffer::LispCharPos1,
    end: neovm_core::buffer::LispCharPos1,
    width: Option<usize>,
    height: Option<std::num::NonZeroUsize>,
}

#[derive(Clone, Copy, Debug)]
struct PublishedGuiMatrixRequirements {
    require_selected_window: bool,
    expected_buffer: Option<neovm_core::buffer::BufferId>,
    require_zero_vscroll: bool,
    require_zero_extra_line_spacing: bool,
    require_replayable_cursor_sources: bool,
}

struct ValidatedPublishedSnapshotBase<'a> {
    live_frame: &'a neovm_core::window::Frame,
    leaf: &'a neovm_core::window::Window,
    buffer_id: neovm_core::buffer::BufferId,
    buffer: &'a neovm_core::buffer::Buffer,
    retained: &'a RetainedWindowMatrix,
    published: std::sync::Arc<neovm_core::window::WindowDisplaySnapshot>,
    sources: crate::cursor_source_dependencies::CursorSourceDependencies,
}

struct ValidatedPublishedGuiMatrix<'a> {
    buffer: &'a neovm_core::buffer::Buffer,
    retained: &'a RetainedWindowMatrix,
    accepted: &'a neovm_core::window::WindowDisplaySnapshot,
    current: neovm_core::window::WindowDisplaySnapshotFreshness,
}

/// Typed motion-query scope eligible to reuse a window's complete published
/// `redisplay_snapshot` verbatim when only `point` may have moved since
/// publication.
pub(super) enum PublishedMotionSnapshotScope<'a> {
    /// `WindowLayoutQueryScope::Viewport` (`(pos-visible-in-window-p t nil t)`,
    /// `window-end`), keeping the accepted chrome partition.
    Viewport,
    /// `WindowLayoutQueryScope::Position { target }` AFTER
    /// `MeasuredPositionChrome` has freshly measured chrome and verified the
    /// live partition.
    Position {
        target: neovm_core::buffer::LispCharPos1,
        params: &'a super::WindowParams,
        layout: super::WindowLayoutBox,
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
            } => Some(Self::TextExtentGeometry(PublishedTextExtentRequest {
                buffer_id: buffer,
                start,
                end,
                width,
                height,
            })),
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
            PublishedGuiQuery::TextExtentGeometry(request) => {
                self.query_published_gui_text_extent_geometry(evaluator, frame, window, request)
            }
        }
    }

    fn retained_window_matrix(
        &self,
        frame: FrameId,
        window_id: DisplayWindowId,
    ) -> Option<&RetainedWindowMatrix> {
        if self.retained_frame == Some(frame) {
            self.retained_window_matrices.get(&window_id)
        } else {
            self.retained_by_frame
                .get(&frame)
                .and_then(|parked| parked.matrices.get(&window_id))
        }
    }

    /// Common soundness gate shared by every published-snapshot reuse path
    /// (`Rows`, `TextExtentGeometry`, `Viewport`, and `Position`).
    ///
    /// Proves that the live window's published `redisplay_snapshot` is
    /// pointer-identical to a valid retained matrix in this engine, matches
    /// buffer char/prop/direct-text-prop mutation ticks, saw zero `display
    /// (when ...)` sites, and holds an unconditional
    /// `OrdinaryCursorSourceProof` (certifying both absence of explicit string
    /// `'cursor` overrides and unchanged `CollectionReads` across all observed
    /// strings, face plists, and cons/vector `display` specs).
    fn validate_published_snapshot_base<'a>(
        &'a self,
        evaluator: &'a Context,
        frame: FrameId,
        window: WindowId,
    ) -> Option<ValidatedPublishedSnapshotBase<'a>> {
        let live_frame = evaluator.frame_manager().get(frame)?;
        let leaf = live_frame.find_window(window)?;
        let buffer_id = leaf.buffer_id()?;
        let buffer = evaluator.buffer_manager().get(buffer_id)?;
        let window_id = DisplayWindowId::new(window.0 as i64);
        let retained = self.retained_window_matrix(frame, window_id)?;
        let published = live_frame.shared_redisplay_snapshot(window)?;
        if retained.validity != MatrixValidity::Valid
            || !std::ptr::eq(retained.display_snapshot.as_ref(), published.as_ref())
            || published.window_id != window
            || !published.regions_materialized
            || published.layout_freshness.is_none()
            || retained.key.chars_modified_tick != buffer.chars_modified_tick()
            || retained.key.props_modified_tick != buffer.props_modified_tick()
            || retained.text_props_mutation_tick != Some(buffer.text_props_mutation_tick())
        {
            return None;
        }
        let history = self.frame_visual_histories.get(frame)?;
        if history.display_when_for(window_id)?.record != DisplayWhenRecord::NoSites {
            return None;
        }
        let sources = history.cursor_sources_for(window_id)?;
        sources.ordinary_cursor_source_proof()?;
        Some(ValidatedPublishedSnapshotBase {
            live_frame,
            leaf,
            buffer_id,
            buffer,
            retained,
            published,
            sources,
        })
    }

    fn validate_published_gui_matrix<'a>(
        &'a self,
        evaluator: &'a Context,
        frame: FrameId,
        window: WindowId,
        requirements: PublishedGuiMatrixRequirements,
    ) -> Option<ValidatedPublishedGuiMatrix<'a>> {
        let base = self.validate_published_snapshot_base(evaluator, frame, window)?;
        if base.live_frame.effective_window_system().is_none() {
            return None;
        }
        if requirements.require_selected_window && base.live_frame.selected_window != window {
            return None;
        }
        if requirements
            .expected_buffer
            .is_some_and(|expected| expected != base.buffer_id)
        {
            return None;
        }
        let buffer = base.buffer;
        let retained = base.retained;
        let accepted = retained.display_snapshot.as_ref();
        let line_spacing_ok = if requirements.require_zero_extra_line_spacing {
            retained.key.extra_line_spacing == 0.0
        } else {
            retained.key.extra_line_spacing.fract() == 0.0
        };
        if retained.key.show_trailing_whitespace
            || retained.key.display_line_numbers.enabled()
            || retained.key.selective_display != 0
            || !line_spacing_ok
        {
            return None;
        }

        // The published body rows use body-relative row numbering. A walk
        // counts accepted header and tab rows before the first body row.
        if accepted.regions.header_line.is_some() || accepted.regions.tab_line.is_some() {
            return None;
        }

        let recorded = accepted.layout_freshness.as_ref()?;
        let current = evaluator.window_display_snapshot_freshness(frame, window, base.buffer_id)?;
        let pinned = recorded.match_for_reuse(
            &current,
            SnapshotReuseScope::ExactIgnoringPoint,
            FontificationHookMatch::DeferredToPendingFontificationCheck,
        )?;
        if !current.overlays_face_only
            || current.window.hscroll != 0
            || (requirements.require_zero_vscroll && current.window.vscroll != 0)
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

        if (requirements.require_replayable_cursor_sources
            && (!base.sources.can_replay() || !base.sources.unchanged()))
            || !super::scroll_coverage::inactive_overlay_arrows(evaluator, Some(base.buffer_id))
            || crate::neovm_bridge::resolve_single_layout_var(
                buffer,
                evaluator.variables(),
                crate::neovm_bridge::LayoutVar::FaceRemappingAlist,
            )
            .is_some_and(|value| !value.is_nil())
            || [&LINE_PREFIX, &WRAP_PREFIX].into_iter().any(|property| {
                visible_display_value(evaluator, base.buffer_id, property.id())
                    .is_some_and(|value| !value.is_nil())
                    || buffer.layout_text_prop_present_anywhere(Value::symbol(property))
            })
        {
            return None;
        }

        Some(ValidatedPublishedGuiMatrix {
            buffer,
            retained,
            accepted,
            current,
        })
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
        let ValidatedPublishedGuiMatrix {
            buffer,
            retained,
            accepted,
            current,
        } = self.validate_published_gui_matrix(
            evaluator,
            frame,
            window,
            PublishedGuiMatrixRequirements {
                require_selected_window: true,
                expected_buffer: None,
                require_zero_vscroll: true,
                require_zero_extra_line_spacing: false,
                require_replayable_cursor_sources: false,
            },
        )?;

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
    fn query_published_gui_text_extent_geometry(
        &self,
        evaluator: &Context,
        frame: FrameId,
        window: WindowId,
        request: PublishedTextExtentRequest,
    ) -> Option<WindowLayoutQuery> {
        // GNU `window_text_pixel_size` with `x == 0` forces single-glyph
        // wrapping that cannot be answered from an unwrapped published row.
        if request.width == Some(0) {
            return None;
        }
        let ValidatedPublishedGuiMatrix {
            buffer,
            retained,
            accepted,
            ..
        } = self.validate_published_gui_matrix(
            evaluator,
            frame,
            window,
            PublishedGuiMatrixRequirements {
                require_selected_window: false,
                expected_buffer: Some(request.buffer_id),
                require_zero_vscroll: false,
                require_zero_extra_line_spacing: true,
                require_replayable_cursor_sources: true,
            },
        )?;

        let accessible = buffer.accessible_char_region();
        let begv = accessible.start_lisp();
        let zv = accessible.end_lisp();
        let start = request.start.clamp(begv, zv);
        let end = request.end.clamp(begv, zv);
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
        let y_limit_px = request
            .height
            .map(|h| i64::try_from(h.get()).unwrap_or(i64::MAX));
        let max_width_px = request.width.map(|w| i64::try_from(w).unwrap_or(i64::MAX));
        let width_differs_from_body = request
            .width
            .is_none_or(|w| (w as f32) != accepted.regions.text_body.width);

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
            // any `x_limit >= exact_width_px` (unless a Stretch glyph such as
            // `:align-to right/center` depends on the window width). Require
            // every text glyph to be pure LTR (`bidi_level == 0`) and sum exact
            // `f32` advances so fractional widths (e.g. `40.4px` vs `width: 40`)
            // cannot diverge from canonical wrapping.
            if !glyphs.displays_text
                || glyphs.reversed_p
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
            let mut exact_width_px = 0.0f32;
            for glyph in
                &glyphs.glyphs[neomacs_display_protocol::glyph_matrix::GlyphArea::Text.index()]
            {
                if glyph.bidi_level != 0 {
                    return None;
                }
                if width_differs_from_body
                    && matches!(
                        glyph.glyph_type,
                        neomacs_display_protocol::glyph_matrix::GlyphType::Stretch { .. }
                    )
                {
                    return None;
                }
                exact_width_px += glyph.pixel_width;
            }
            if let Some(limit) = max_width_px
                && (row.end_x > limit || exact_width_px > limit as f32)
            {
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
        // to carry no face-affecting properties (face, font-lock-face,
        // category, aliases, default-text-properties, or overlays).
        let needs_trailing_empty_row = covered_end
            && !stopped_by_y_limit
            && end_preceded_by_newline
            && last_row.start_buffer_pos != Some(end)
            && y_limit_px.is_none_or(|limit| cum_height < limit);
        let trailing_empty_row = if needs_trailing_empty_row {
            let default_h = retained.key.default_line_pixel_height.max(1);
            let boundary_pos = end.to_char_pos();
            let boundary_has_no_face_props = ["face", "font-lock-face", "category"]
                .into_iter()
                .all(|prop| {
                    buffer
                        .text_props_get_property_at_char_pos(boundary_pos, Value::symbol(prop))
                        .is_none_or(Value::is_nil)
                })
                && [
                    crate::neovm_bridge::LayoutVar::CharPropertyAliasAlist,
                    crate::neovm_bridge::LayoutVar::DefaultTextProperties,
                ]
                .into_iter()
                .all(|var| {
                    crate::neovm_bridge::resolve_single_layout_var(
                        buffer,
                        evaluator.variables(),
                        var,
                    )
                    .is_none_or(|value| value.is_nil())
                });
            let next_row_proves_default_face_height = || -> Option<bool> {
                if !["display", "invisible"].into_iter().all(|prop| {
                    buffer
                        .text_props_get_property_at_char_pos(boundary_pos, Value::symbol(prop))
                        .is_none_or(Value::is_nil)
                }) {
                    return Some(false);
                }
                let next_row = available.get(count)?;
                if next_row.start_buffer_pos != Some(end) || next_row.height != default_h {
                    return Some(false);
                }
                let next_glyphs = retained
                    .matrix
                    .rows
                    .get(usize::try_from(next_row.row).ok()?)?;
                if !next_glyphs.displays_text {
                    return Some(false);
                }
                let first_glyph = next_glyphs.glyphs
                    [neomacs_display_protocol::glyph_matrix::GlyphArea::Text.index()]
                .first()?;
                if first_glyph.provenance
                    != (neomacs_display_protocol::glyph_matrix::GlyphProvenance::Buffer {
                        charpos: boundary_pos.get(),
                    })
                    || !matches!(
                        first_glyph.glyph_type,
                        neomacs_display_protocol::glyph_matrix::GlyphType::Char { .. }
                    )
                {
                    return Some(false);
                }
                let arena = self.frame_face_arenas.get(&frame)?;
                if arena.generation() != retained.face_generation {
                    return Some(false);
                }
                let face = arena.committed_face(first_glyph.face_id)?;
                let face_height =
                    i64::from(face.font_ascent.max(0)) + i64::from(face.font_descent.max(0));
                Some(
                    face.box_type == neomacs_display_protocol::face::BoxType::None
                        && !face
                            .attributes
                            .contains(neomacs_display_protocol::face::FaceAttributes::OVERLINE)
                        && face_height == default_h,
                )
            };
            let boundary_face_is_default_height = buffer.overlays().is_empty()
                && (boundary_has_no_face_props
                    || next_row_proves_default_face_height().unwrap_or(false));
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

    /// Answer `WindowLayoutQueryScope::Viewport` or `WindowLayoutQueryScope::Position`
    /// directly from the window's validated published `redisplay_snapshot` when
    /// only `point` may have moved since publication.
    ///
    /// Shares [`Self::validate_published_snapshot_base`] with `Rows` and
    /// `TextExtentGeometry` so every published-snapshot consumer enforces
    /// `MatrixValidity::Valid`, pointer equality with `retained.display_snapshot`,
    /// `text_props_mutation_tick`, `DisplayWhenRecord::NoSites`, and
    /// unconditional `OrdinaryCursorSourceProof` (including `CollectionReads`
    /// over observed strings, face plists, and cons/vector `display` specs).
    pub(super) fn query_published_motion_snapshot(
        &self,
        evaluator: &Context,
        frame: FrameId,
        window: WindowId,
        scope: PublishedMotionSnapshotScope<'_>,
    ) -> Option<WindowLayoutQuery> {
        let base = self.validate_published_snapshot_base(evaluator, frame, window)?;
        if base.published.content_kind != SnapshotContentKind::FullPresentation
            || base.published.line_number_cols != 0
            || base.retained.key.display_line_numbers.enabled()
            || base.leaf.window_end_valid() != Some(true)
        {
            return None;
        }
        let buffer_z = neovm_core::buffer::LispCharPos1::from_one_based_usize(
            base.buffer.point_max_char_pos().get().saturating_add(1),
        );
        let query_end = base.leaf.window_end_charpos(buffer_z)?;
        let current = evaluator.window_display_snapshot_freshness_at_live_point(
            frame,
            window,
            base.buffer_id,
        )?;
        let recorded = base.published.layout_freshness.as_ref()?;
        if base.retained.key.show_trailing_whitespace
            && recorded.window.point != current.window.point
        {
            return None;
        }
        let fontification_span = match scope {
            PublishedMotionSnapshotScope::Viewport => FontificationSpan::EntireSnapshot,
            PublishedMotionSnapshotScope::Position {
                target,
                params,
                layout,
            } => {
                if params.display_line_numbers != crate::types::DisplayLineNumbersMode::Off
                    || params.hscroll != 0
                    || current.window.hscroll != 0
                    || super::WindowChromeMetrics::from_snapshot(&base.published) != layout.chrome()
                    || base.published.regions != layout.regions()
                {
                    return None;
                }
                FontificationSpan::PrefixThrough(target)
            }
        };
        let fresh = evaluator.fresh_published_redisplay_snapshot_for_motion_span(
            frame,
            window,
            base.buffer_id,
            &current,
            fontification_span,
        )?;
        if !std::sync::Arc::ptr_eq(&base.published, &fresh) {
            return None;
        }
        Some(WindowLayoutQuery::new(
            query_end,
            Some((*base.published).clone()),
        ))
    }
}
