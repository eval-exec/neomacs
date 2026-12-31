//! Exact, bounded geometry reuse for synchronous queries. These entries are
//! observations, never presentations or a source of retained window markers.
use super::position_chrome::{PositionBodyPartition, PositionQueryPartition};
use super::rows_lifetime::{CertifiedRowsHit, PublicationCandidate, StoredRows};
use crate::buffer_source::render_attempt::{QueryRowCoverage, QueryTranslationProof};
use crate::neovm_bridge::{ForwardScrollMeasurement, RustBufferAccess};
use neovm_core::emacs_core::emacs_char::EmacsChar;
use neovm_core::window::display::{
    FontificationSpan, SnapshotFontificationStatus, WindowDisplayContextExt,
    layout_query_plists_are_current, snapshot_fontification_status_for_span,
};
use neovm_core::{
    buffer::LispCharPos1,
    emacs_core::Context,
    window::{
        FontificationHookMatch, FrameId, SnapshotReuseScope, WindowDisplaySnapshot, WindowId,
        WindowLayoutQuery, WindowLayoutQueryScope,
    },
};
use std::collections::VecDeque;

mod placement;
mod slicing;

pub(super) use placement::absolute_rows;

// A page plan uses several row budgets at both ends. Bound payload as well
// as entry count so these small observations can coexist without increasing
// the previous worst-case point allocation (4 * 16,384).
const MAX_ENTRIES: usize = 16;
const MAX_TOTAL_ROWS: usize = 512;
const MAX_TOTAL_POINTS: usize = 65_536;
const MAX_ROWS: usize = 256;
const MAX_POINTS: usize = 16_384;

#[derive(Clone, Copy)]
enum PartitionRequest {
    Accepted,
    Measured(PositionBodyPartition),
}

struct Entry {
    frame: FrameId,
    window: WindowId,
    scope: WindowLayoutQueryScope,
    source_point: neovm_core::buffer::LispCharPos1,
    payload: Payload,
    translation_proof: QueryTranslationProof,
    row_coverage: QueryRowCoverage,
    target_prefix_policy: bool,
}

enum Payload {
    Legacy {
        query: WindowLayoutQuery,
        collections: neovm_core::tagged::collection_reads::CollectionReads,
    },
    Certified(Box<StoredRows>),
}

impl Entry {
    fn geometry(&self) -> Option<&WindowDisplaySnapshot> {
        match &self.payload {
            Payload::Legacy { query, .. } => query.geometry(),
            Payload::Certified(stored) => stored.geometry(),
        }
    }
}

fn snapshot_fits(snapshot: &WindowDisplaySnapshot) -> bool {
    snapshot.layout_freshness.is_some()
        && snapshot.chrome_strings.is_empty()
        && snapshot.rows.len() <= MAX_ROWS
        && snapshot.body_rows.len() <= MAX_ROWS
        && snapshot.point_count() <= MAX_POINTS
}

/// Returns `true` when `[start, end)` contains no RTL script or bidirectional
/// formatting control characters (so `TextExtentGeometry`'s `bidi_p = false`
/// produces identical row breaks and pixel heights to normal bidi layout).
fn span_has_no_rtl_or_bidi_controls(
    buffer: &neovm_core::buffer::Buffer,
    start: LispCharPos1,
    end: LispCharPos1,
) -> bool {
    let Ok(char_len) = usize::try_from(end.as_i64() - start.as_i64()) else {
        return false;
    };
    if char_len > 4096 {
        return false;
    }
    let start_byte = buffer.lisp_pos_to_emacs_byte_pos(start);
    let end_byte = buffer.lisp_pos_to_emacs_byte_pos(end);
    if !buffer.get_multibyte() || end_byte.get().saturating_sub(start_byte.get()) == char_len {
        return true;
    }
    let mut pos = start_byte;
    while pos < end_byte {
        let Some(code) = buffer.char_after_emacs_byte_pos(pos).map(EmacsChar::code) else {
            return false;
        };
        if code > 0x10FFFF
            || matches!(
                code,
                0x0590..=0x08FF
                    | 0x200E..=0x200F
                    | 0x202A..=0x202E
                    | 0x2066..=0x2069
                    | 0xFB1D..=0xFDFF
                    | 0xFE70..=0xFEFF
                    | 0x10800..=0x10FFF
                    | 0x1E800..=0x1EFFF
            )
        {
            return false;
        }
        let step = if code < 0x80 {
            1
        } else if code < 0x800 {
            2
        } else if code < 0x10000 {
            3
        } else {
            4
        };
        pos = neovm_core::buffer::EmacsBytePos::new(pos.get() + step);
    }
    true
}

/// Returns `true` when `value` is a non-replacing `'display` spec whose width
/// and bidi behavior cannot depend on `measurement_width` vs `text_body_width`
/// or `bidi_p` (`Height`, `Raise`, `MinWidth`, or bounded compound lists
/// thereof). Any `min-width` run that stays open across `'\n'` is rejected by
/// `CanonicalSourceLineRestart::certify` (`ActiveMinWidth`). Fails closed on
/// strings, `(space ...)` / `:align-to`, images, slices, `when`, and unknown
/// forms.
fn display_spec_is_width_and_bidi_invariant(
    value: neovm_core::emacs_core::value::Value,
    depth: usize,
) -> bool {
    use neovm_core::emacs_core::display_spec::{DisplayEval, DisplaySpecKind, display_spec_kind};
    if value.is_nil() {
        return true;
    }
    if depth >= 4 {
        return false;
    }
    match display_spec_kind(value, DisplayEval::Enabled) {
        DisplaySpecKind::Height | DisplaySpecKind::Raise | DisplaySpecKind::MinWidth => true,
        // Compound list of display specs such as `((min-width ((16))) (height 0.85))`.
        DisplaySpecKind::Other if value.is_cons() => {
            let mut cursor = value;
            let mut count = 0usize;
            while cursor.is_cons() {
                if count >= 8 {
                    return false;
                }
                if !display_spec_is_width_and_bidi_invariant(cursor.cons_car(), depth + 1) {
                    return false;
                }
                cursor = cursor.cons_cdr();
                count += 1;
            }
            cursor.is_nil()
        }
        DisplaySpecKind::When
        | DisplaySpecKind::SpaceWidth
        | DisplaySpecKind::Slice
        | DisplaySpecKind::LeftFringe
        | DisplaySpecKind::RightFringe
        | DisplaySpecKind::Margin
        | DisplaySpecKind::Space
        | DisplaySpecKind::Image
        | DisplaySpecKind::Xwidget
        | DisplaySpecKind::Media(_)
        | DisplaySpecKind::KeywordPlist
        | DisplaySpecKind::Text
        | DisplaySpecKind::Other => false,
    }
}

/// Returns `true` when no non-nil `prop` text property exists anywhere in
/// `[start_byte, end_byte)`.
fn span_lacks_text_property(
    buffer: &neovm_core::buffer::Buffer,
    start_byte: neovm_core::buffer::EmacsBytePos,
    end_byte: neovm_core::buffer::EmacsBytePos,
    prop: neovm_core::emacs_core::value::Value,
) -> bool {
    if !buffer.text_props_has_property_anywhere(prop) {
        return true;
    }
    let mut pos = start_byte;
    while pos < end_byte {
        if buffer
            .text_props_get_property_at_emacs_byte_pos(pos, prop)
            .is_some_and(|val| !val.is_nil())
        {
            return false;
        }
        let next = buffer
            .text_props_next_single_change_after_emacs_byte_pos_bounded(pos, prop, end_byte)
            .unwrap_or(end_byte)
            .min(end_byte);
        if next <= pos {
            return false;
        }
        pos = next;
    }
    true
}

/// Returns `true` when `[start, end)` is guaranteed to have identical row
/// breaks and pixel heights under `TextExtentGeometry` (`bidi_p = false`,
/// `measurement_width`) and canonical `Position` layout (`bidi_p = true`,
/// `text_body_width`).
fn text_extent_prefix_span_is_bidi_and_width_invariant(
    evaluator: &Context,
    buffer: &neovm_core::buffer::Buffer,
    window_display_table_active: bool,
    start: LispCharPos1,
    end: LispCharPos1,
    paragraph_direction: crate::bidi::ParagraphDirection,
) -> bool {
    if window_display_table_active
        || paragraph_direction == crate::bidi::ParagraphDirection::RightToLeft
    {
        return false;
    }
    if !span_has_no_rtl_or_bidi_controls(buffer, start, end) {
        return false;
    }
    if !super::retained_rows_query::no_overlay_overlaps_inclusive(buffer, start, end) {
        return false;
    }
    if [
        crate::neovm_bridge::LayoutVar::BufferDisplayTable,
        crate::neovm_bridge::LayoutVar::StandardDisplayTable,
        crate::neovm_bridge::LayoutVar::CharPropertyAliasAlist,
        crate::neovm_bridge::LayoutVar::DefaultTextProperties,
        crate::neovm_bridge::LayoutVar::LinePrefix,
        crate::neovm_bridge::LayoutVar::WrapPrefix,
    ]
    .into_iter()
    .any(|var| {
        crate::neovm_bridge::resolve_single_layout_var(buffer, evaluator.variables(), var)
            .is_some_and(|val| !val.is_nil())
    }) {
        return false;
    }
    let start_byte = buffer.lisp_pos_to_emacs_byte_pos(start);
    let end_byte = buffer.lisp_pos_to_emacs_byte_pos(end);
    for prop in [
        neovm_core::emacs_core::value::Value::symbol(&crate::fixed_symbols::CATEGORY),
        neovm_core::emacs_core::value::Value::symbol(&crate::fixed_symbols::LINE_PREFIX),
        neovm_core::emacs_core::value::Value::symbol(&crate::fixed_symbols::WRAP_PREFIX),
    ] {
        if !span_lacks_text_property(buffer, start_byte, end_byte, prop) {
            return false;
        }
    }
    let display_sym = neovm_core::emacs_core::value::Value::symbol(&crate::fixed_symbols::DISPLAY);
    if buffer.text_props_has_property_anywhere(display_sym) {
        let mut pos = start_byte;
        while pos < end_byte {
            if let Some(val) = buffer.text_props_get_property_at_emacs_byte_pos(pos, display_sym)
                && !display_spec_is_width_and_bidi_invariant(val, 0)
            {
                return false;
            }
            let next = buffer
                .text_props_next_single_change_after_emacs_byte_pos_bounded(
                    pos,
                    display_sym,
                    end_byte,
                )
                .unwrap_or(end_byte)
                .min(end_byte);
            if next <= pos {
                return false;
            }
            pos = next;
        }
    }
    true
}

fn query_source_start(scope: WindowLayoutQueryScope, window_start: LispCharPos1) -> LispCharPos1 {
    match scope {
        WindowLayoutQueryScope::Viewport
        | WindowLayoutQueryScope::CoordinateY { .. }
        | WindowLayoutQueryScope::Position { .. } => window_start,
        WindowLayoutQueryScope::TextExtent { start, .. }
        | WindowLayoutQueryScope::TextExtentGeometry { start, .. }
        | WindowLayoutQueryScope::Rows { start, .. }
        | WindowLayoutQueryScope::RowsUntil { start, .. }
        | WindowLayoutQueryScope::RowGeometry { start, .. }
        | WindowLayoutQueryScope::RowGeometryUntil { start, .. }
        | WindowLayoutQueryScope::Pixels { start, .. }
        | WindowLayoutQueryScope::PixelsUntil { start, .. }
        | WindowLayoutQueryScope::PixelsGeometry { start, .. }
        | WindowLayoutQueryScope::PixelsGeometryUntil { start, .. } => start,
    }
}

/// Check the existing entry payload limits before any retained query clone.
/// A successful bound check supplies no producer or lifetime authority.
pub(super) fn geometry_fits(query: &WindowLayoutQuery) -> bool {
    query.geometry().is_some_and(snapshot_fits)
}

#[derive(Default)]
pub(super) struct QueryCache {
    entries: VecDeque<Entry>,
}

/// Exact prefix row count and pixel height spanning `[start, end)` extracted
/// from a verified fresh measurement entry in [`QueryCache`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct CachedPrefixMetrics {
    pub(super) rows: usize,
    pub(super) height: i64,
    pub(super) first_row_height: i64,
    /// At least one hop reused a measurement across allocation-only drift.
    pub(super) allocation_changed: bool,
}

/// Typed request for looking up cached backward-scroll prefix metrics spanning
/// `[start, end)` under the live window's body width and paragraph direction.
#[derive(Clone, Copy, Debug)]
pub(super) struct CachedPrefixMetricsRequest {
    pub(super) frame: FrameId,
    pub(super) window: WindowId,
    pub(super) start: LispCharPos1,
    pub(super) end: LispCharPos1,
    pub(super) point_move_affects_geometry: bool,
    pub(super) text_body_width: f32,
    pub(super) paragraph_direction: crate::bidi::ParagraphDirection,
}

struct PrefixHopSearchContext<'a> {
    evaluator: &'a Context,
    request: CachedPrefixMetricsRequest,
    buffer_id: neovm_core::buffer::BufferId,
    buffer: &'a neovm_core::buffer::Buffer,
    window_display_table_active: bool,
    current: &'a neovm_core::window::WindowDisplaySnapshotFreshness,
    live_point: LispCharPos1,
}

impl QueryCache {
    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    /// Only the Terminal+ExactProven Rows route calls this lookup. Refusal
    /// must go straight to canonical production, not legacy/prepared reuse.
    pub(super) fn get_certified(
        &self,
        evaluator: &Context,
        frame: FrameId,
        window: WindowId,
        scope: WindowLayoutQueryScope,
    ) -> Option<CertifiedRowsHit> {
        if !matches!(
            scope,
            WindowLayoutQueryScope::Rows { .. } | WindowLayoutQueryScope::RowGeometry { .. }
        ) {
            return None;
        }
        // This is prospective evidence only. A subscriber may invalidate any
        // candidate; all input/owner checks and leases occur AFTER this trace.
        tracing::trace!(target: "neomacs_layout_engine::query_cache", ?scope,
            entries = self.entries.len(), "certified Rows candidates before validation");
        let source = evaluator
            .frame_manager()
            .get(frame)?
            .find_window(window)?
            .buffer_id()?;
        let source_point = evaluator
            .buffer_manager()
            .get(source)?
            .point_lisp_char_pos();
        let mut current = None;
        for entry in self.entries.iter().rev() {
            if entry.frame != frame
                || entry.window != window
                || entry.scope != scope
                || entry.source_point != source_point
                || entry.row_coverage != QueryRowCoverage::Complete
            {
                continue;
            }
            let stored = match &entry.payload {
                Payload::Certified(stored) => stored,
                Payload::Legacy { .. } => continue,
            };
            // The first relevant original owner must be current before any
            // full projection. No callback/trace follows this capture. Each
            // try_hit still checks its OWN original epoch before saved keys.
            if current.is_none() {
                current = stored.current_inputs(evaluator);
            }
            let Some(current) = current.as_ref() else {
                continue;
            };
            if let Some(hit) = stored.try_hit(frame, window, scope, current) {
                return Some(hit);
            }
        }
        None
    }

    pub(super) fn get(
        &self,
        evaluator: &Context,
        frame: FrameId,
        window: WindowId,
        scope: WindowLayoutQueryScope,
    ) -> Option<WindowLayoutQuery> {
        // Position callers must supply a freshly measured partition.
        if matches!(scope, WindowLayoutQueryScope::Position { .. }) {
            return None;
        }
        self.get_with_partition(evaluator, frame, window, scope, PartitionRequest::Accepted)
    }

    pub(super) fn get_position(
        &self,
        measured: PositionQueryPartition<'_>,
        target: neovm_core::buffer::LispCharPos1,
    ) -> Option<WindowLayoutQuery> {
        let (evaluator, frame, window, partition) = measured.into_parts();
        self.get_with_partition(
            evaluator,
            frame,
            window,
            WindowLayoutQueryScope::Position { target },
            PartitionRequest::Measured(partition),
        )
    }

    /// Look up the exact row count and pixel height of a fresh cached
    /// `Rows`/`RowGeometry`/`Pixels`/`PixelsGeometry`/`TextExtentGeometry`
    /// prefix spanning `[start, end)` (e.g. measured moments earlier by
    /// `window-text-pixel-size` during `pixel-scroll-precision-scroll-up-page`).
    pub(super) fn cached_prefix_metrics_to(
        &self,
        evaluator: &Context,
        request: CachedPrefixMetricsRequest,
    ) -> Option<CachedPrefixMetrics> {
        let CachedPrefixMetricsRequest {
            frame,
            window,
            start,
            end,
            ..
        } = request;
        if start >= end {
            return None;
        }
        let frame_owner = evaluator.frame_manager().get(frame)?;
        let window_owner = frame_owner.find_window(window)?;
        let window_display_table_active = window_owner
            .display()
            .is_some_and(|display| !display.display_table.is_nil());
        let buffer_id = window_owner.buffer_id()?;
        let buffer = evaluator.buffer_manager().get(buffer_id)?;
        let live_point = buffer.point_lisp_char_pos();
        let current =
            evaluator.window_display_snapshot_freshness_at_live_point(frame, window, buffer_id)?;

        let hop_ctx = PrefixHopSearchContext {
            evaluator,
            request,
            buffer_id,
            buffer,
            window_display_table_active,
            current: &current,
            live_point,
        };

        // Chain up to 16 contiguous cached prefix hops (e.g. `[start_k, start_{k-1})`,
        // ..., `[start_1, old_window_start)`) produced by back-to-back
        // `pixel-scroll-precision-scroll-up-page` events before redisplay.
        const MAX_PREFIX_HOPS: usize = 16;
        let mut cursor = start;
        let mut total_rows = 0usize;
        let mut total_height = 0i64;
        let mut first_row_height = None;
        let mut allocation_changed = false;

        for _ in 0..MAX_PREFIX_HOPS {
            let (next_anchor, hop) = self.cached_prefix_hop(&hop_ctx, cursor)?;
            if next_anchor <= cursor || next_anchor > end {
                return None;
            }
            if first_row_height.is_none() {
                first_row_height = Some(hop.first_row_height);
            }
            allocation_changed |= hop.allocation_changed;
            total_rows = total_rows.checked_add(hop.rows)?;
            total_height = total_height.checked_add(hop.height)?;
            cursor = next_anchor;
            if cursor == end {
                return Some(CachedPrefixMetrics {
                    rows: total_rows,
                    height: total_height,
                    first_row_height: first_row_height?,
                    allocation_changed,
                });
            }
            // Intermediate hop boundaries must sit right after an uncollapsed
            // literal '\n' (not invisible, not `'display`-replaced, not
            // overlaid, no active display table) so the next hop's row layout
            // is independent of earlier rows.
            if !is_valid_intermediate_hop_boundary(buffer, window_display_table_active, cursor) {
                return None;
            }
        }
        None
    }

    fn cached_prefix_hop(
        &self,
        ctx: &PrefixHopSearchContext<'_>,
        start: neovm_core::buffer::LispCharPos1,
    ) -> Option<(neovm_core::buffer::LispCharPos1, CachedPrefixMetrics)> {
        let evaluator = ctx.evaluator;
        let frame = ctx.request.frame;
        let window = ctx.request.window;
        let buffer_id = ctx.buffer_id;
        let buffer = ctx.buffer;
        let current = ctx.current;
        let live_point = ctx.live_point;
        let final_end = ctx.request.end;
        let point_move_affects_geometry = ctx.request.point_move_affects_geometry;
        let text_body_width = ctx.request.text_body_width;
        let paragraph_direction = ctx.request.paragraph_direction;
        let max_unwrapped_end_x = text_body_width.floor() as i64;
        self.entries.iter().rev().find_map(|entry| {
            let text_extent_limits = match entry.scope {
                WindowLayoutQueryScope::TextExtentGeometry {
                    buffer: scope_buf,
                    width,
                    height,
                    ..
                } if scope_buf == buffer_id => Some((width, height)),
                _ => None,
            };
            let is_text_extent = text_extent_limits.is_some();
            if entry.frame != frame
                || entry.window != window
                || (!is_text_extent && entry.row_coverage != QueryRowCoverage::Complete)
                || (!is_text_extent
                    && !matches!(
                        entry.scope,
                        WindowLayoutQueryScope::Rows { .. }
                            | WindowLayoutQueryScope::RowGeometry { .. }
                            | WindowLayoutQueryScope::Pixels { .. }
                            | WindowLayoutQueryScope::PixelsGeometry { .. }
                    ))
            {
                return None;
            }
            if let Some((width_limit, _)) = text_extent_limits
                && width_limit.is_some_and(|w| (w as f32) < text_body_width)
            {
                return None;
            }
            let (query, collections) = match &entry.payload {
                Payload::Legacy { query, collections } => (query, collections),
                Payload::Certified(_) => return None,
            };
            let hop_end = if is_text_extent {
                if query.end() > start && query.end() < final_end {
                    if !is_valid_intermediate_hop_boundary(
                        buffer,
                        ctx.window_display_table_active,
                        query.end(),
                    ) {
                        return None;
                    }
                    query.end()
                } else {
                    final_end
                }
            } else {
                // Non-`TextExtentGeometry` entries (`PixelsGeometry`, `Pixels`,
                // `Rows`, `RowGeometry`) may cover only the earlier portion of
                // `[start, final_end)` during queued backward scroll events
                // (e.g. `backward_extent` querying `[backtrack_k .. S_{k-1}]`).
                // Pick the furthest certified restart row in `(start, final_end]`
                // that either reaches `final_end` directly or sits at a valid
                // intermediate hop boundary; otherwise return `None` so
                // `find_map` continues to older entries that may cover the span.
                entry
                    .translation_proof
                    .restart_rows()
                    .iter()
                    .map(|(anchor, _)| *anchor)
                    .filter(|&anchor| {
                        anchor > start
                            && (anchor == final_end
                                || (anchor < final_end
                                    && is_valid_intermediate_hop_boundary(
                                        buffer,
                                        ctx.window_display_table_active,
                                        anchor,
                                    )))
                    })
                    .max()?
            };
            if is_text_extent
                && !text_extent_prefix_span_is_bidi_and_width_invariant(
                    evaluator,
                    buffer,
                    ctx.window_display_table_active,
                    start,
                    hop_end,
                    paragraph_direction,
                )
            {
                return None;
            }
            if !entry.translation_proof.is_exact() {
                return None;
            }
            let snapshot = query.geometry()?;
            if (!is_text_extent && !snapshot.regions_materialized)
                || !snapshot.chrome_strings.is_empty()
                || snapshot.display_when_status
                    != neovm_core::window::SnapshotDisplayWhenStatus::NoSites
            {
                return None;
            }
            let recorded = snapshot.layout_freshness.as_ref()?;
            // Point movement (either buffer point or a non-selected window's
            // saved point) invalidates cached prefix geometry whenever
            // point-sensitive layout is active or either the recorded or live
            // point falls inside the measured prefix `[start, hop_end)`.
            let buffer_point_moved = entry.source_point != live_point;
            let window_point_moved = recorded.window.point != current.window.point;
            if (buffer_point_moved || window_point_moved) && point_move_affects_geometry {
                return None;
            }
            if buffer_point_moved
                && ((entry.source_point >= start && entry.source_point < hop_end)
                    || (live_point >= start && live_point < hop_end))
            {
                return None;
            }
            if window_point_moved
                && ((recorded.window.point >= start && recorded.window.point < hop_end)
                    || (current.window.point >= start && current.window.point < hop_end))
            {
                return None;
            }
            let mut aligned = current.clone();
            aligned.window.point = recorded.window.point;
            // Backward pixel scrolling measures a source prefix before
            // committing the new start/vscroll. A desired-matrix allocation
            // adjustment between that measurement and the position query
            // does not change these independently measured pixel rows.
            // Line-number width does depend on allocated rows; do not relax
            // that case, and keep the allocation scale and all remaining
            // freshness, restart and collection proofs intact.
            let old_matrix = recorded.window.glyph_matrix_row_scale;
            let new_matrix = current.window.glyph_matrix_row_scale;
            if matches!(entry.scope, WindowLayoutQueryScope::PixelsGeometry { .. })
                && current.frame.has_window_system
                && snapshot.line_number_cols == 0
                && crate::neovm_bridge::resolve_single_layout_var(
                    buffer,
                    evaluator.variables(),
                    crate::neovm_bridge::LayoutVar::DisplayLineNumbers,
                )
                .is_none_or(|value| value.is_nil())
                && old_matrix.row_scale() == new_matrix.row_scale()
                && old_matrix.allocated_rows().is_some()
                && new_matrix.allocated_rows().is_some()
            {
                aligned.window.glyph_matrix_row_scale = old_matrix;
            }
            let pinned = recorded.match_for_reuse(
                &aligned,
                SnapshotReuseScope::QueryRowContent,
                FontificationHookMatch::DeferredToPendingFontificationCheck,
            )?;
            let SnapshotFontificationStatus::Satisfied(_) = snapshot_fontification_status_for_span(
                evaluator,
                buffer,
                snapshot,
                pinned,
                FontificationSpan::EntireSnapshot,
            ) else {
                return None;
            };
            if !collections.unchanged_and_observe() {
                return None;
            }
            if !layout_query_plists_are_current(evaluator, buffer, snapshot, start, hop_end) {
                return None;
            }
            let body_rows: Vec<&neovm_core::window::DisplayRowSnapshot> = snapshot
                .rows
                .iter()
                .filter(|row| row.start_buffer_pos.is_some())
                .collect();
            let entry_start = query_source_start(entry.scope, recorded.window.window_start);
            let first = body_rows.iter().position(|row| {
                row.start_buffer_pos == Some(start)
                    && (entry_start == start
                        || entry
                            .translation_proof
                            .restart_rows()
                            .iter()
                            .any(|(anchor, index)| *anchor == start && *index == row.row))
            })?;
            let first_row = body_rows[first];
            if first_row.height <= 0 {
                return None;
            }
            let mut count = 0usize;
            let mut total_height = 0i64;
            let mut expected_row = first_row.row;
            let mut expected_y = first_row.y;
            for (idx, row) in body_rows[first..].iter().enumerate() {
                if row.height <= 0
                    || row.row != expected_row
                    || row.y != expected_y
                    || !row.end_source.is_buffer()
                    || (is_text_extent
                        && (row.end_source != neovm_core::window::DisplayRowEndSource::BufferNewline
                            || row.truncated_end_buffer_pos.is_some()
                            // `row.end_x` is rounded to `i64`; require strict `<` so
                            // fractional pen positions like `text_body_width + 0.25`
                            // (which round down to `text_body_width` and wrap in
                            // canonical `f32` layout) fail closed.
                            || row.end_x >= max_unwrapped_end_x))
                {
                    return None;
                }
                count += 1;
                total_height = total_height.checked_add(row.height)?;
                expected_row = expected_row.checked_add(1)?;
                expected_y = expected_y.checked_add(row.height)?;
                if let Some(next) = body_rows.get(first + idx + 1) {
                    if next.start_buffer_pos == Some(hop_end) {
                        let height_ok = text_extent_limits
                            .and_then(|(_, h)| h)
                            .is_none_or(|h| total_height < h.get() as i64);
                        let restart_ok = entry
                            .translation_proof
                            .restart_rows()
                            .iter()
                            .any(|(anchor, index)| *anchor == hop_end && *index == next.row)
                            && (!is_text_extent || height_ok);
                        if next.row == expected_row && next.y == expected_y && restart_ok {
                            return Some((
                                hop_end,
                                CachedPrefixMetrics {
                                    rows: count,
                                    height: total_height,
                                    first_row_height: first_row.height,
                                    allocation_changed: old_matrix != new_matrix,
                                },
                            ));
                        }
                        return None;
                    }
                    if next.start_buffer_pos.is_some_and(|p| p > hop_end) {
                        return None;
                    }
                }
            }
            None
        })
    }

    fn get_with_partition(
        &self,
        evaluator: &Context,
        frame: FrameId,
        window: WindowId,
        scope: WindowLayoutQueryScope,
        partition: PartitionRequest,
    ) -> Option<WindowLayoutQuery> {
        let frame_owner = evaluator.frame_manager().get(frame)?;
        let backend = neovm_core::window::WindowLayoutBackend::from_window_system(
            frame_owner.effective_window_system().is_some(),
        );
        let required_content_kind = scope.content_kind(backend);
        let buffer = frame_owner.find_window(window)?.buffer_id()?;
        let current = evaluator.window_display_snapshot_freshness(frame, window, buffer)?;
        let source = evaluator.buffer_manager().get(buffer)?;
        let source_point = source.point_lisp_char_pos();
        tracing::trace!(target: "neomacs_layout_engine::query_cache", ?scope,
            entries = self.entries.len(),
            invisible_presence = ?evaluator.buffer_manager().get(buffer).map(|source|
                source.text_props_property_name_presence(
                    neovm_core::emacs_core::value::Value::symbol(&crate::fixed_symbols::INVISIBLE))),
            "query cache candidates");
        self.entries.iter().rev().find_map(|entry| {
            // Certified payloads have their own closed owner/source/read
            // consumer. The generic legacy transformations cannot use them.
            let (query, collections) = match &entry.payload {
                Payload::Legacy { query, collections } => (query, collections),
                Payload::Certified(_) => return None,
            };
            match partition {
                PartitionRequest::Accepted => {}
                PartitionRequest::Measured(measured) => {
                    if PositionBodyPartition::observed(query.geometry()?) != measured {
                        return None;
                    }
                }
            }
            // Target-prefix metrics can differ from a completed row's metrics
            // when a later display element increases its height. Until the
            // cache carries a metric certificate for each stop, another scope
            // cannot answer this target merely because it emitted its point.
            if entry.target_prefix_policy
                && matches!(scope, WindowLayoutQueryScope::Position { .. }) && entry.scope != scope {
                return None;
            }
            // A partial final row certifies only the original target under
            // identical inputs. Its metrics cannot answer an earlier target
            // or prove placement after a viewport change.
            if entry.row_coverage == QueryRowCoverage::TargetPrefix
                && (entry.scope != scope
                    || !query.geometry()?.layout_freshness.as_ref()?.matches_for_reuse(
                        &current,
                        SnapshotReuseScope::Exact,
                        FontificationHookMatch::DeferredToPendingFontificationCheck,
                    ))
            {
                return None;
            }
            tracing::trace!(target: "neomacs_layout_engine::query_cache", ?scope, entry_scope = ?entry.scope,
                point_matches = entry.source_point == source_point,
                collections_match = collections.unchanged(),
                freshness_matches = query.geometry().and_then(|g| g.layout_freshness.as_ref()) == Some(&current),
                "query cache lookup");
            // A later target completes all earlier exact source points. A
            // hidden target resolved through a neighbor is insufficient: the
            // canonical earlier stop might not yet have emitted that neighbor.
            let covers_scope = entry.scope == scope || matches!(
                (entry.scope, scope),
                (
                    WindowLayoutQueryScope::Viewport | WindowLayoutQueryScope::CoordinateY { .. },
                    WindowLayoutQueryScope::Position { .. }
                        | WindowLayoutQueryScope::CoordinateY { .. }
                )
            ) || matches!(
                (entry.scope, scope),
                (WindowLayoutQueryScope::Position { target: cached_target },
                 WindowLayoutQueryScope::Position { target })
                    if cached_target >= target && query.geometry()
                        .and_then(|geometry| geometry.point_for_buffer_pos(target))
                        .is_some_and(|point| point.buffer_pos == target)
            ) || matches!(
                (entry.scope, scope),
                (
                    WindowLayoutQueryScope::Rows { start: cached_start, count: cached_count },
                    WindowLayoutQueryScope::Rows { start, count }
                        | WindowLayoutQueryScope::RowsUntil { start, count, .. }
                        | WindowLayoutQueryScope::RowGeometry { start, count }
                        | WindowLayoutQueryScope::RowGeometryUntil { start, count, .. }
                ) if cached_start == start && cached_count >= count
            ) || matches!(
                (entry.scope, scope),
                (
                    WindowLayoutQueryScope::RowGeometry { start: cached_start, count: cached_count },
                    WindowLayoutQueryScope::RowGeometry { start, count }
                        | WindowLayoutQueryScope::RowGeometryUntil { start, count, .. }
                ) if cached_start == start && cached_count >= count
            ) || matches!(
                (entry.scope, scope),
                (
                    WindowLayoutQueryScope::Pixels { start: cached_start, height: cached_height },
                    WindowLayoutQueryScope::Pixels { start, height }
                        | WindowLayoutQueryScope::PixelsUntil { start, height, .. }
                        | WindowLayoutQueryScope::PixelsGeometry { start, height }
                        | WindowLayoutQueryScope::PixelsGeometryUntil { start, height, .. }
                ) if cached_start == start && cached_height >= height
            ) || matches!(
                (entry.scope, scope),
                (
                    WindowLayoutQueryScope::PixelsGeometry { start: cached_start, height: cached_height },
                    WindowLayoutQueryScope::PixelsGeometry { start, height }
                        | WindowLayoutQueryScope::PixelsGeometryUntil { start, height, .. }
                ) if cached_start == start && cached_height >= height
            ) || matches!(
                (entry.scope, scope),
                (
                    WindowLayoutQueryScope::Pixels { start: cached_start, .. }
                        | WindowLayoutQueryScope::PixelsGeometry { start: cached_start, .. },
                    WindowLayoutQueryScope::Pixels { start, .. }
                        | WindowLayoutQueryScope::PixelsGeometry { start, .. }
                ) if cached_start < start && entry.translation_proof.restart_rows().iter()
                    .any(|(anchor, _)| *anchor == start)
            ) || matches!(
                (entry.scope, scope),
                (
                    WindowLayoutQueryScope::Rows { start: cached_start, .. }
                        | WindowLayoutQueryScope::RowGeometry { start: cached_start, .. },
                    WindowLayoutQueryScope::RowGeometry { start, .. }
                ) if cached_start < start && entry.translation_proof.restart_rows().iter()
                    .any(|(anchor, _)| *anchor == start)
            );
            tracing::trace!(target: "neomacs_layout_engine::query_cache", ?scope,
                entry_scope = ?entry.scope, covers_scope,
                owner_matches = entry.frame == frame && entry.window == window,
                "query cache coverage");
            let snapshot = query.geometry()?;
            if !(entry.frame == frame
                && entry.window == window
                && covers_scope
                && entry.source_point == source_point
                && snapshot.content_kind.satisfies(required_content_kind)
                && collections.unchanged_and_observe())
            {
                return None;
            }
            // A native absent-property shortcut can avoid reading any cons.
            // Publishing that spine later makes the shortcut revocable even
            // when every recorded collection and native input still matches.
            let recorded = snapshot.layout_freshness.as_ref()?;
            let source_start = query_source_start(entry.scope, recorded.window.window_start);
            if !layout_query_plists_are_current(
                evaluator,
                source,
                snapshot,
                source_start,
                query.end(),
            ) {
                return None;
            }
            // GNU `handle_fontified_prop` (`src/xdisp.c:4679-4689`) only calls
            // `fontification-functions` when a visited buffer character `< Z`
            // lacks a non-nil `fontified` property. `pin_buffer_span` yields
            // the compile-time proof required by `snapshot_fontification_status`
            // so `snapshot.fontified_span_memo` cannot observe stale properties.
            let pinned = recorded.pin_buffer_span(&current)?;
            let fontification_span = match scope {
                WindowLayoutQueryScope::Position { target } => {
                    FontificationSpan::PrefixThrough(target)
                }
                WindowLayoutQueryScope::Viewport
                | WindowLayoutQueryScope::CoordinateY { .. }
                | WindowLayoutQueryScope::TextExtent { .. }
                | WindowLayoutQueryScope::TextExtentGeometry { .. }
                | WindowLayoutQueryScope::Rows { .. }
                | WindowLayoutQueryScope::RowsUntil { .. }
                | WindowLayoutQueryScope::RowGeometry { .. }
                | WindowLayoutQueryScope::RowGeometryUntil { .. }
                | WindowLayoutQueryScope::Pixels { .. }
                | WindowLayoutQueryScope::PixelsUntil { .. }
                | WindowLayoutQueryScope::PixelsGeometry { .. }
                | WindowLayoutQueryScope::PixelsGeometryUntil { .. } => {
                    FontificationSpan::EntireSnapshot
                }
            };
            let SnapshotFontificationStatus::Satisfied(fontification_cleared) =
                snapshot_fontification_status_for_span(
                    evaluator,
                    source,
                    snapshot,
                    pinned,
                    fontification_span,
                )
            else {
                return None;
            };
            if let (
                WindowLayoutQueryScope::Rows {
                    start: cached_start,
                    ..
                }
                | WindowLayoutQueryScope::RowGeometry {
                    start: cached_start,
                    ..
                },
                WindowLayoutQueryScope::RowGeometry { start, count },
            ) = (entry.scope, scope)
                && cached_start < start
            {
                return slicing::row_geometry_slice(
                    query,
                    &current,
                    source_point,
                    start,
                    count,
                    entry.translation_proof.restart_rows(),
                    fontification_cleared,
                );
            }
            if let (
                WindowLayoutQueryScope::Pixels {
                    start: cached_start,
                    ..
                }
                | WindowLayoutQueryScope::PixelsGeometry {
                    start: cached_start,
                    ..
                },
                WindowLayoutQueryScope::Pixels { start, height }
                | WindowLayoutQueryScope::PixelsGeometry { start, height },
            ) = (entry.scope, scope)
                && cached_start < start
            {
                return slicing::pixels_suffix(
                    query,
                    &current,
                    source_point,
                    start,
                    height,
                    entry.translation_proof.restart_rows(),
                    fontification_cleared,
                );
            }
            if recorded.matches_for_reuse(
                &current,
                SnapshotReuseScope::Exact,
                FontificationHookMatch::DeferredToPendingFontificationCheck,
            ) {
                if recorded == &current {
                    return Some(query.clone());
                }
                let mut updated = snapshot.clone();
                updated.layout_freshness = Some(current.clone());
                return Some(WindowLayoutQuery::new(query.end(), Some(updated)));
            }
            if let WindowLayoutQueryScope::Position { target } = scope {
                // A full observation keeps the existing viewport-edge proof.
                // A target prefix needs its complete final row, rather than
                // coverage of unrelated rows below the target.
                return if matches!(
                    entry.scope,
                    WindowLayoutQueryScope::Viewport | WindowLayoutQueryScope::CoordinateY { .. }
                ) {
                    placement::reposition_for_position(
                        query,
                        &current,
                        source_point,
                        fontification_span,
                        fontification_cleared,
                    )
                } else {
                    // Re-place the complete certified prefix, including its
                    // original final row. An earlier requested point cannot
                    // turn that coverage proof into a shorter row-set proof.
                    let completed_target = match entry.scope {
                        WindowLayoutQueryScope::Position { target } => target,
                        _ => target,
                    };
                    placement::reposition_position(
                        query,
                        &current,
                        source_point,
                        completed_target,
                        fontification_span,
                        fontification_cleared,
                    )
                };
            }
            if matches!(
                scope,
                WindowLayoutQueryScope::Rows { .. }
                    | WindowLayoutQueryScope::RowsUntil { .. }
                    | WindowLayoutQueryScope::RowGeometry { .. }
                    | WindowLayoutQueryScope::RowGeometryUntil { .. }
                    | WindowLayoutQueryScope::Pixels { .. }
                    | WindowLayoutQueryScope::PixelsUntil { .. }
                    | WindowLayoutQueryScope::PixelsGeometry { .. }
                    | WindowLayoutQueryScope::PixelsGeometryUntil { .. }
            ) {
                return placement::absolute_rows_with_cleared_fontification(
                    query,
                    &current,
                    fontification_cleared,
                );
            }
            placement::reposition(query, &current, source_point, fontification_cleared)
        })
    }

    pub(super) fn remember(
        &mut self,
        evaluator: &Context,
        frame: FrameId,
        window: WindowId,
        scope: WindowLayoutQueryScope,
        query: &WindowLayoutQuery,
        collections: neovm_core::tagged::collection_reads::CollectionReads,
        mut translation_proof: QueryTranslationProof,
        row_coverage: QueryRowCoverage,
        target_prefix_policy: bool,
    ) {
        let Some(snapshot) = query.geometry() else {
            return;
        };
        // A frontend cache is not an evaluator GC root. Never retain Lisp
        // chrome objects here, and do not turn unbounded measurement requests
        // into persistent geometry allocations.
        if !snapshot_fits(snapshot) {
            return;
        }
        // Direct query clients need not have synchronized the selected
        // window's saved point yet. The producer also reads the source point.
        let Some(buffer) = evaluator
            .frame_manager()
            .get(frame)
            .and_then(|frame| frame.find_window(window))
            .and_then(|window| window.buffer_id())
            .and_then(|buffer| evaluator.buffer_manager().get(buffer))
        else {
            return;
        };
        let source_point = buffer.point_lisp_char_pos();
        translation_proof.retain_restart_rows(|(anchor, index)| {
            snapshot
                .rows
                .iter()
                .any(|row| row.row == *index && row.start_buffer_pos == Some(*anchor))
        });
        translation_proof.normalize_restart_rows(MAX_ROWS);
        // Preserve the old allocation order: release matching observations
        // before cloning the next numeric query payload.
        self.forget_matching(frame, window, scope, source_point, snapshot);
        self.push_bounded(Entry {
            frame,
            window,
            scope,
            source_point,
            payload: Payload::Legacy {
                query: query.clone(),
                collections,
            },
            translation_proof,
            row_coverage,
            target_prefix_policy,
        });
    }

    /// Consume only the opaque actual producer candidate after all report and
    /// test callbacks. Publication revalidates its ORIGINAL facts/read journal
    /// and drops the short source lease before any native cache insertion.
    pub(super) fn remember_certified(
        &mut self,
        evaluator: &Context,
        candidate: PublicationCandidate,
    ) {
        let Some(stored) = candidate.publish_if_current(evaluator) else {
            return;
        };
        let Some(snapshot) = stored.geometry() else {
            return;
        };
        if !snapshot_fits(snapshot) {
            return;
        }
        self.forget_matching(
            stored.frame(),
            stored.window(),
            stored.scope(),
            stored.source_point(),
            snapshot,
        );
        self.push_bounded(Entry {
            frame: stored.frame(),
            window: stored.window(),
            scope: stored.scope(),
            source_point: stored.source_point(),
            payload: Payload::Certified(Box::new(stored)),
            translation_proof: QueryTranslationProof::Inexact,
            row_coverage: QueryRowCoverage::Complete,
            target_prefix_policy: false,
        });
    }

    // Dedup remains before the payload clone/box in both native constructors.
    // Keep the previous exact key and release matching entries immediately.
    fn forget_matching(
        &mut self,
        frame: FrameId,
        window: WindowId,
        scope: WindowLayoutQueryScope,
        source_point: neovm_core::buffer::LispCharPos1,
        snapshot: &WindowDisplaySnapshot,
    ) {
        // Motion commands temporarily move point while querying the same
        // viewport. Preserve independent observations within the old bound.
        self.entries.retain(|previous| {
            previous.frame != frame
                || previous.window != window
                || previous.scope != scope
                || previous.source_point != source_point
                || previous
                    .geometry()
                    .and_then(|g| g.layout_freshness.as_ref())
                    != snapshot.layout_freshness.as_ref()
                || previous.geometry().map(PositionBodyPartition::observed)
                    != Some(PositionBodyPartition::observed(snapshot))
        });
    }

    // Both constructors checked the same per-entry bounds before cloning or
    // boxing. Keep the old global bounds and oldest-first eviction.
    fn push_bounded(&mut self, entry: Entry) {
        self.entries.push_back(entry);
        while self.entries.len() > MAX_ENTRIES
            || self
                .entries
                .iter()
                .filter_map(|entry| entry.geometry())
                .map(|s| s.rows.len())
                .sum::<usize>()
                > MAX_TOTAL_ROWS
            || self
                .entries
                .iter()
                .filter_map(|entry| entry.geometry())
                .map(|s| s.point_count())
                .sum::<usize>()
                > MAX_TOTAL_POINTS
        {
            self.entries.pop_front();
        }
    }
}

/// Intermediate hop boundaries must sit right after an uncollapsed literal
/// `'\n'` (not invisible, not `'display`-replaced, not overlaid, no active
/// window display table) so the next hop's row layout is independent of earlier
/// rows.
fn is_valid_intermediate_hop_boundary(
    buffer: &neovm_core::buffer::Buffer,
    window_display_table_active: bool,
    boundary: neovm_core::buffer::LispCharPos1,
) -> bool {
    let next_source = boundary.as_i64() - 1;
    let next_byte = buffer.lisp_pos_to_emacs_byte_pos(boundary);
    next_source > 0
        && !window_display_table_active
        && buffer.is_after_newline(next_byte)
        && RustBufferAccess::new(buffer).forward_scroll_measurement(next_source - 1, next_source)
            == ForwardScrollMeasurement::SourceLineEstimate
}
