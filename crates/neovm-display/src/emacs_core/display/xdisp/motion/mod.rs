//! Measured display-row motion shared by Lisp motion and window scrolling.
//!
//! GNU's interactive `vertical-motion` uses the same display iterator as
//! redisplay. Retained rows are a fast path, not a substitute for measurement.
//! GNU's intentionally different batch engine stays in `editing/indent`.

mod measurement;
pub(crate) mod paging;
pub(crate) mod pixels;
pub(crate) mod policy;
pub(crate) mod recenter;
pub(crate) use policy::ScrollGoal;

use crate::window::display::WindowDisplayContextExt;
use crate::window::{DisplayRowSnapshot, FrameId, WindowDisplaySnapshot, WindowId};
use neovm_edit::buffer::{AccessibleCharRange, BufferId, LispCharPos1};
use neovm_edit::emacs_core::display_metrics::{
    FrameColumnWidth, GoalX, LineWrap, MeasuredMotion, MotionEngine, MotionRequest, WindowX,
};
use neovm_eval::emacs_core::eval::Context;
use neovm_value::error::{Flow, LispCondition, signal};
use neovm_value::value::Value;

/// GNU's own branch, `if (noninteractive)` (`src/indent.c:2280`).
///
/// The batch engine is the only producer of `ComputeMotion`; see the
/// `MotionEngine` type documentation in the edit layer's display metrics.
pub(crate) fn engine_for_context(eval: &Context) -> MotionEngine {
    if eval.noninteractive() {
        MotionEngine::ComputeMotion
    } else {
        MotionEngine::DisplayIterator
    }
}

/// Exhausting measured coverage is not proof of reaching a buffer boundary.
/// Keep that distinction inside the resolver; only settled motion may be
/// returned to a caller that will commit point or window-start.
enum RowMotion {
    Complete(MeasuredMotion),
    AccessibleBoundary(MeasuredMotion),
    NeedsMoreRows,
    /// Snapshot omitted per-character display points (`RowGeometryOnly`),
    /// and a mixed display-string row needs points before the target row can
    /// be determined.
    NeedsPoints,
    /// Origin fell in an unannotated inter-row gap (no `truncated_end_buffer_pos`)
    /// and the caller did not resolve the window's `LineWrap` policy yet.
    NeedsWrapInfo,
    /// Snapshot omitted per-character display points (`RowGeometryOnly`),
    /// but the target row, `moved` count, and optional `source_floor` are
    /// already known — only the goal-column point lookup on that single row
    /// remains.
    NeedsGoalColumnRow {
        target: paging::TargetRowIdentity,
        viewport_anchor: LispCharPos1,
        target_row_index: usize,
        moved: i64,
        source_floor: Option<LispCharPos1>,
    },
}

impl RowMotion {
    fn settled(self) -> Option<MeasuredMotion> {
        match self {
            Self::Complete(motion) | Self::AccessibleBoundary(motion) => Some(motion),
            Self::NeedsMoreRows
            | Self::NeedsPoints
            | Self::NeedsWrapInfo
            | Self::NeedsGoalColumnRow { .. } => None,
        }
    }
}

/// Observable forward-coverage fingerprint for a single layout measurement pass.
///
/// Paired with [`MeasurementProgressGuard`], this prevents any geometric
/// budget-doubling loop (`height *= 2` / `count *= 2`) from looping infinitely
/// into OOM when repeated queries stop extending source coverage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MeasurementProgressStamp {
    start: LispCharPos1,
    row_count: usize,
    last_end: Option<LispCharPos1>,
}

impl MeasurementProgressStamp {
    pub(super) fn from_rows(start: LispCharPos1, rows: &SnapshotTextRows<'_>) -> Self {
        Self {
            start,
            row_count: rows.len(),
            last_end: rows
                .last()
                .and_then(DisplayRowSnapshot::effective_end_buffer_pos),
        }
    }

    #[inline]
    pub(super) fn last_end(self) -> Option<LispCharPos1> {
        self.last_end
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MeasurementProgress {
    Advanced,
    Stalled,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct MeasurementProgressGuard {
    previous: Option<MeasurementProgressStamp>,
}

impl MeasurementProgressGuard {
    pub(super) fn new() -> Self {
        Self { previous: None }
    }

    pub(super) fn reset(&mut self) {
        self.previous = None;
    }

    #[must_use]
    pub(super) fn observe(&mut self, stamp: MeasurementProgressStamp) -> MeasurementProgress {
        let progress = if self.previous == Some(stamp) {
            MeasurementProgress::Stalled
        } else {
            MeasurementProgress::Advanced
        };
        self.previous = Some(stamp);
        progress
    }
}

fn motion_frame_window(eval: &Context, window: Option<WindowId>) -> Option<(FrameId, WindowId)> {
    let (frame_id, window_id) = if let Some(window_id) = window {
        let frame_id = eval.frame_manager().find_window_frame_id(window_id)?;
        (frame_id, window_id)
    } else {
        let frame = eval.frame_manager().selected_frame()?;
        (frame.id, frame.selected_window)
    };
    eval.frame_manager().get(frame_id)?.find_window(window_id)?;
    Some((frame_id, window_id))
}

fn motion_window(
    eval: &Context,
    window: Option<WindowId>,
    current_buffer: BufferId,
) -> Option<(FrameId, WindowId)> {
    let (frame_id, window_id) = motion_frame_window(eval, window)?;
    let leaf = eval.frame_manager().get(frame_id)?.find_window(window_id)?;
    (leaf.buffer_id() == Some(current_buffer)).then_some((frame_id, window_id))
}

/// `FRAME_COLUMN_WIDTH` of WINDOW's frame in pixels (GNU
/// `window_column_x`, `src/indent.c:2176-2186`), 1 on a text terminal.
pub(crate) fn frame_column_width(eval: &Context, window: WindowId) -> FrameColumnWidth {
    let frames = eval.frame_manager();
    frames
        .find_window_frame_id(window)
        .and_then(|frame_id| frames.get(frame_id))
        .map(|frame| FrameColumnWidth::from_char_width(frame.char_width))
        .unwrap_or_else(|| FrameColumnWidth::new(1))
}

/// Text rows extracted from a [`WindowDisplaySnapshot`], ordered by `row`.
///
/// Real snapshots store their text rows as one contiguous, already-sorted run
/// (optionally bracketed by chrome rows), so `Borrowed` avoids the per-call
/// `Vec` allocation and `sort_by_key` on the `vertical-motion` hot path.
/// Interleaved non-text rows or out-of-order `row` numbers fall back to
/// `Owned` with identical semantics.
pub(super) enum SnapshotTextRows<'a> {
    Borrowed(&'a [DisplayRowSnapshot]),
    Owned(Vec<&'a DisplayRowSnapshot>),
}

#[derive(Clone, Copy)]
pub(super) enum SnapshotTextRowsRef<'b, 'a> {
    Borrowed(&'a [DisplayRowSnapshot]),
    Owned(&'b [&'a DisplayRowSnapshot]),
}

pub(super) enum SnapshotTextRowsIter<'b, 'a> {
    Borrowed(std::slice::Iter<'a, DisplayRowSnapshot>),
    Owned(std::iter::Copied<std::slice::Iter<'b, &'a DisplayRowSnapshot>>),
}

impl<'b, 'a> Iterator for SnapshotTextRowsIter<'b, 'a> {
    type Item = &'a DisplayRowSnapshot;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Borrowed(iter) => iter.next(),
            Self::Owned(iter) => iter.next(),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Self::Borrowed(iter) => iter.size_hint(),
            Self::Owned(iter) => iter.size_hint(),
        }
    }
}

impl<'b, 'a> DoubleEndedIterator for SnapshotTextRowsIter<'b, 'a> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        match self {
            Self::Borrowed(iter) => iter.next_back(),
            Self::Owned(iter) => iter.next_back(),
        }
    }
}

impl ExactSizeIterator for SnapshotTextRowsIter<'_, '_> {}

impl<'a> SnapshotTextRows<'a> {
    #[inline]
    pub(super) fn as_ref(&self) -> SnapshotTextRowsRef<'_, 'a> {
        match self {
            Self::Borrowed(rows) => SnapshotTextRowsRef::Borrowed(rows),
            Self::Owned(rows) => SnapshotTextRowsRef::Owned(rows.as_slice()),
        }
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Borrowed(rows) => rows.len(),
            Self::Owned(rows) => rows.len(),
        }
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub(super) fn at(&self, index: usize) -> &'a DisplayRowSnapshot {
        match self {
            Self::Borrowed(rows) => &rows[index],
            Self::Owned(rows) => rows[index],
        }
    }

    #[inline]
    pub(super) fn first(&self) -> Option<&'a DisplayRowSnapshot> {
        match self {
            Self::Borrowed(rows) => rows.first(),
            Self::Owned(rows) => rows.first().copied(),
        }
    }

    #[inline]
    pub(super) fn last(&self) -> Option<&'a DisplayRowSnapshot> {
        match self {
            Self::Borrowed(rows) => rows.last(),
            Self::Owned(rows) => rows.last().copied(),
        }
    }

    #[inline]
    pub(super) fn pop(&mut self) {
        match self {
            Self::Borrowed(rows) => {
                if let Some((_, rest)) = rows.split_last() {
                    *rows = rest;
                }
            }
            Self::Owned(rows) => {
                rows.pop();
            }
        }
    }

    #[inline]
    pub(super) fn truncate(&mut self, max_len: usize) {
        match self {
            Self::Borrowed(rows) => {
                if rows.len() > max_len {
                    *rows = &rows[..max_len];
                }
            }
            Self::Owned(rows) => rows.truncate(max_len),
        }
    }

    #[inline]
    pub(super) fn iter(&self) -> SnapshotTextRowsIter<'_, 'a> {
        self.as_ref().iter()
    }

    #[inline]
    pub(super) fn slice<R>(&self, range: R) -> SnapshotTextRowsRef<'_, 'a>
    where
        R: std::slice::SliceIndex<[DisplayRowSnapshot], Output = [DisplayRowSnapshot]>
            + std::slice::SliceIndex<[&'a DisplayRowSnapshot], Output = [&'a DisplayRowSnapshot]>,
    {
        self.as_ref().slice(range)
    }

    #[inline]
    pub(super) fn has_contiguous_y(&self) -> bool {
        self.as_ref().has_contiguous_y()
    }
}

impl std::ops::Index<usize> for SnapshotTextRows<'_> {
    type Output = DisplayRowSnapshot;

    #[inline]
    fn index(&self, index: usize) -> &Self::Output {
        self.at(index)
    }
}

impl<'b, 'a> SnapshotTextRowsRef<'b, 'a> {
    #[inline]
    pub(super) fn len(self) -> usize {
        match self {
            Self::Borrowed(rows) => rows.len(),
            Self::Owned(rows) => rows.len(),
        }
    }

    #[inline]
    pub(super) fn last(self) -> Option<&'a DisplayRowSnapshot> {
        match self {
            Self::Borrowed(rows) => rows.last(),
            Self::Owned(rows) => rows.last().copied(),
        }
    }

    #[inline]
    pub(super) fn get(self, index: usize) -> Option<&'a DisplayRowSnapshot> {
        match self {
            Self::Borrowed(rows) => rows.get(index),
            Self::Owned(rows) => rows.get(index).copied(),
        }
    }

    #[inline]
    pub(super) fn at(self, index: usize) -> &'a DisplayRowSnapshot {
        match self {
            Self::Borrowed(rows) => &rows[index],
            Self::Owned(rows) => rows[index],
        }
    }

    #[inline]
    pub(super) fn iter(self) -> SnapshotTextRowsIter<'b, 'a> {
        match self {
            Self::Borrowed(rows) => SnapshotTextRowsIter::Borrowed(rows.iter()),
            Self::Owned(rows) => SnapshotTextRowsIter::Owned(rows.iter().copied()),
        }
    }

    #[inline]
    pub(super) fn slice<R>(self, range: R) -> Self
    where
        R: std::slice::SliceIndex<[DisplayRowSnapshot], Output = [DisplayRowSnapshot]>
            + std::slice::SliceIndex<[&'a DisplayRowSnapshot], Output = [&'a DisplayRowSnapshot]>,
    {
        match self {
            Self::Borrowed(rows) => Self::Borrowed(&rows[range]),
            Self::Owned(rows) => Self::Owned(&rows[range]),
        }
    }

    #[inline]
    pub(super) fn has_contiguous_y(self) -> bool {
        match self {
            Self::Borrowed(rows) => rows
                .windows(2)
                .all(|pair| pair[0].y + pair[0].height == pair[1].y),
            Self::Owned(rows) => rows
                .windows(2)
                .all(|pair| pair[0].y + pair[0].height == pair[1].y),
        }
    }
}

impl std::ops::Index<usize> for SnapshotTextRowsRef<'_, '_> {
    type Output = DisplayRowSnapshot;

    #[inline]
    fn index(&self, index: usize) -> &Self::Output {
        self.at(index)
    }
}

#[inline]
fn is_snapshot_text_row(row: &DisplayRowSnapshot) -> bool {
    row.start_buffer_pos.is_some() && row.end_buffer_pos.is_some()
}

fn snapshot_text_rows(snapshot: &WindowDisplaySnapshot) -> SnapshotTextRows<'_> {
    let all = snapshot.rows.as_slice();
    let mut start: Option<usize> = None;
    let mut end: usize = 0;
    let mut prev_row: i64 = i64::MIN;
    let mut contiguous_and_sorted = true;
    for (idx, row) in all.iter().enumerate() {
        if is_snapshot_text_row(row) {
            match start {
                None => {
                    start = Some(idx);
                    end = idx + 1;
                    prev_row = row.row;
                }
                Some(_) => {
                    if idx != end || row.row < prev_row {
                        contiguous_and_sorted = false;
                        break;
                    }
                    end = idx + 1;
                    prev_row = row.row;
                }
            }
        }
    }
    if contiguous_and_sorted {
        return match start {
            Some(s) => SnapshotTextRows::Borrowed(&all[s..end]),
            None => SnapshotTextRows::Borrowed(&[]),
        };
    }
    let mut rows: Vec<&DisplayRowSnapshot> =
        all.iter().filter(|row| is_snapshot_text_row(row)).collect();
    rows.sort_by_key(|row| row.row);
    SnapshotTextRows::Owned(rows)
}

fn snapshot_row_index_for_pos_ref(
    rows: SnapshotTextRowsRef<'_, '_>,
    pos: LispCharPos1,
) -> Option<usize> {
    rows.iter().position(|row| {
        row.start_buffer_pos.is_some_and(|start| start <= pos)
            && row.end_buffer_pos.is_some_and(|end| pos <= end)
    })
}

fn snapshot_row_index_for_pos(rows: &SnapshotTextRows<'_>, pos: LispCharPos1) -> Option<usize> {
    snapshot_row_index_for_pos_ref(rows.as_ref(), pos)
}

/// The row a display-motion origin belongs to.
///
/// GNU never asks which row contains a position.  `Fvertical_motion` reseats at
/// the start of the origin's line, walks forward to the origin, and -- when that
/// walk overshoots a line that is truncated on the right (`it.line_wrap ==
/// TRUNCATE && it.current_x >= it.last_visible_x`) -- backtracks one line,
/// landing back on the truncated row itself (src/indent.c:2393-2400, "We might
/// overshoot if lines are truncated and point lies beyond the right margin").
///
/// A row answers the same question with its span, and a right-truncated row's
/// span stops where the drawing stopped (`find_row_edges` gives it
/// `it->current.pos` for `maxpos`, src/xdisp.c:25269), so a position beyond the
/// right margin falls in the gap before the next row starts instead of in any
/// row at all.  Rows partition the source, so such a gap is always text a row
/// stopped drawing without ending its line, and that row owns the origin --
/// which is exactly the row GNU's overshoot correction lands on.
fn snapshot_row_index_for_pos_or_truncated_line_ref(
    rows: SnapshotTextRowsRef<'_, '_>,
    pos: LispCharPos1,
    end_lisp: LispCharPos1,
) -> Option<usize> {
    if let Some(index) = snapshot_row_index_for_pos_ref(rows, pos) {
        return Some(index);
    }
    rows.iter().enumerate().rev().find_map(|(index, row)| {
        // A next row bounds an omitted (e.g. truncated) source tail. Without
        // one, only an explicitly measured truncation boundary grants ownership.
        let inside_line = match rows.get(index + 1).and_then(|next| next.start_buffer_pos) {
            Some(next_start) => pos < next_start,
            None => row
                .truncated_end_buffer_pos
                .is_some_and(|end| pos <= end.min(end_lisp)),
        };
        (row.start_buffer_pos.is_some_and(|start| start <= pos) && inside_line).then_some(index)
    })
}

fn snapshot_row_index_for_pos_or_truncated_line(
    rows: &SnapshotTextRows<'_>,
    pos: LispCharPos1,
    end_lisp: LispCharPos1,
) -> Option<usize> {
    snapshot_row_index_for_pos_or_truncated_line_ref(rows.as_ref(), pos, end_lisp)
}

enum OriginRowLookup {
    Found(usize),
    NeedsWrapInfo,
    Missing,
}

/// Resolve the display row owning `pos`, distinguishing right-truncated tails
/// (GNU `src/indent.c:2439`, `it.line_wrap == TRUNCATE`) from zero-glyph
/// characters skipped at a wrapped continuation boundary (which GNU overshoots
/// to the following continuation row).
fn snapshot_row_index_for_origin(
    rows: &SnapshotTextRows<'_>,
    pos: LispCharPos1,
    end_lisp: LispCharPos1,
    wrap: Option<LineWrap>,
) -> OriginRowLookup {
    let rows_ref = rows.as_ref();
    if let Some(index) = snapshot_row_index_for_pos_ref(rows_ref, pos) {
        return OriginRowLookup::Found(index);
    }
    for (index, row) in rows_ref.iter().enumerate().rev() {
        if row.start_buffer_pos.is_none_or(|start| start > pos) {
            continue;
        }
        if let Some(next_start) = rows_ref
            .get(index + 1)
            .and_then(|next| next.start_buffer_pos)
        {
            if pos < next_start {
                if row.truncated_end_buffer_pos.is_some() {
                    return OriginRowLookup::Found(index);
                }
                return match wrap {
                    Some(LineWrap::Truncate) => OriginRowLookup::Found(index),
                    Some(LineWrap::WindowWrap | LineWrap::WordWrap) => {
                        OriginRowLookup::Found(index + 1)
                    }
                    None => OriginRowLookup::NeedsWrapInfo,
                };
            }
        } else if row
            .truncated_end_buffer_pos
            .is_some_and(|end| pos <= end.min(end_lisp))
        {
            return OriginRowLookup::Found(index);
        }
    }
    OriginRowLookup::Missing
}

/// Last-resort non-signalling fallback when a motion origin is somehow absent
/// from complete source coverage (GNU `Fvertical_motion` never signals an
/// internal coverage error). Picks the nearest covered row at or after
/// `request.origin`, falling back to the final row.
pub(super) fn degraded_motion_from_rows(
    snapshot: &WindowDisplaySnapshot,
    rows: &SnapshotTextRows<'_>,
    request: MotionRequest,
    accessible: AccessibleCharRange,
    wrap: LineWrap,
) -> MeasuredMotion {
    let Some(origin_idx) = rows
        .iter()
        .position(|row| row.start_buffer_pos.is_some_and(|s| s >= request.origin))
        .or_else(|| rows.len().checked_sub(1))
    else {
        return MeasuredMotion {
            target: request
                .origin
                .clamp(accessible.start_lisp(), accessible.end_lisp()),
            moved: 0,
        };
    };
    let last_idx = rows.len() - 1;
    let target_idx = (origin_idx as i64)
        .saturating_add(request.rows)
        .clamp(0, last_idx as i64) as usize;
    let target = snapshot_target_pos_on_row(
        snapshot,
        rows.at(target_idx),
        request.goal_x,
        request.column_width_px,
        wrap,
    )
    .unwrap_or_else(|| {
        request
            .origin
            .clamp(accessible.start_lisp(), accessible.end_lisp())
    });
    let moved = if request.rows == 0 {
        0
    } else {
        target_idx as i64 - origin_idx as i64
    };
    MeasuredMotion { target, moved }
}

fn resolve_window_line_wrap(eval: &mut Context, request: MotionRequest) -> LineWrap {
    crate::emacs_core::window_cmds::window_line_wrap(
        eval,
        request.window.map(|id| Value::make_window(id.0)),
        request.buffer,
        MotionEngine::DisplayIterator,
    )
}

fn vertical_motion_on_rows_with_lazy_wrap(
    eval: &mut Context,
    snapshot: &WindowDisplaySnapshot,
    request: MotionRequest,
    accessible: AccessibleCharRange,
    wrap: Option<LineWrap>,
) -> (RowMotion, LineWrap) {
    let motion = vertical_motion_on_rows_opt_wrap(snapshot, request, accessible, wrap);
    if matches!(motion, RowMotion::NeedsWrapInfo) {
        let resolved_wrap = resolve_window_line_wrap(eval, request);
        let retried =
            vertical_motion_on_rows_opt_wrap(snapshot, request, accessible, Some(resolved_wrap));
        (retried, resolved_wrap)
    } else {
        (motion, wrap.unwrap_or(LineWrap::Truncate))
    }
}

/// The pixel height of the screen line holding POS.
///
/// GNU's `Fline_pixel_height` runs `start_display` at point and then
/// `move_it_by_lines (&it, 0)` (src/xdisp.c), so the answer does not depend
/// on POS lying inside the window's current rows.  Lay out rows from POS's
/// source line, as vertical motion does, and grow the row budget until a row
/// holds POS.  `None` means no frontend can lay the window out now.
pub(crate) fn screen_line_height_at(
    eval: &mut Context,
    frame: FrameId,
    window: WindowId,
    buffer: BufferId,
    pos: LispCharPos1,
) -> Result<Option<i64>, Flow> {
    // If the installed layout-query adapter cannot reenter (non-reentrant test
    // adapter or recursion cap reached), fall back instead of signalling.
    if eval.window_layout_query_cannot_reenter() {
        return Ok(None);
    }
    let Some(source) = eval.edit.buffers.get(buffer) else {
        return Ok(None);
    };
    let start = measurement::backtrack(source, pos, 0);
    let end = source.accessible_char_region().end_lisp();
    // The common case needs only the complete first screen row. A wrapped
    // point can still grow the measured prefix using the existing retry.
    let mut count = std::num::NonZeroUsize::MIN;
    loop {
        let Some(snapshot) = measurement::query(eval, frame, window, buffer, start, count)? else {
            return Ok(None);
        };
        let rows = snapshot_text_rows(&snapshot);
        if let Some(index) = snapshot_row_index_for_pos_or_truncated_line(&rows, pos, end) {
            return Ok(Some(rows[index].height));
        }
        // Rows already past POS, or fewer rows than asked for, mean more rows
        // cannot place it.
        let covered_pos = rows
            .last()
            .and_then(|row| row.end_buffer_pos)
            .is_some_and(|row_end| row_end >= pos.min(end));
        if rows.len() < count.get() || covered_pos {
            return Ok(None);
        }
        let Some(next) = count
            .get()
            .checked_mul(2)
            .and_then(std::num::NonZeroUsize::new)
        else {
            return Ok(None);
        };
        count = next;
    }
}

enum StopAfterAnchor {
    Found(usize, LispCharPos1),
    NeedsMoreRows,
    NeedsPoints,
}

/// Leave pushed replacement text without discarding the physical rows crossed.
/// GNU's move_it_by_lines advances out of a replacing string before returning
/// a buffer point. Its vpos still counts those rows.
fn stop_after_source_anchor(
    snapshot: &WindowDisplaySnapshot,
    rows: &SnapshotTextRows<'_>,
    from: usize,
    anchor: LispCharPos1,
) -> StopAfterAnchor {
    for (index, row) in rows.iter().enumerate().skip(from) {
        let Some(start) = row.start_buffer_pos else {
            return StopAfterAnchor::NeedsMoreRows;
        };
        let Some(end) = row.end_buffer_pos else {
            return StopAfterAnchor::NeedsMoreRows;
        };
        if start > anchor {
            return StopAfterAnchor::Found(index, start);
        }
        if end > anchor {
            if !snapshot.content_kind.has_points() {
                return StopAfterAnchor::NeedsPoints;
            }
            // Only the final mixed row needs a glyph scan. String-only rows
            // are skipped in O(1), keeping the entire walk O(rows + points).
            let Some(target) = snapshot
                .iter_row_points(row.row)
                .filter(|point| point.buffer_pos > anchor)
                .map(|point| point.buffer_pos)
                .chain(std::iter::once(end))
                .min()
            else {
                return StopAfterAnchor::NeedsMoreRows;
            };
            return StopAfterAnchor::Found(index, target);
        }
    }
    StopAfterAnchor::NeedsMoreRows
}

/// One place on a screen row where GNU's goal-column walk can come to rest.
///
/// GNU reaches a `vertical-motion` goal column with
/// `move_it_in_display_line (&it, ZV, first_x + to_x, MOVE_TO_X)`
/// (src/indent.c:2540), and `move_it_in_display_line_to` has TWO ways to stop:
/// at a glyph that reaches the goal x, or -- when the goal is past everything
/// the row draws -- where the DISPLAY LINE itself ends. Naming both as stops
/// keeps that second exit from being an afterthought: a row's end is a
/// position in its own right, and on a newline-terminated row it is the
/// newline, which sits one column past the last glyph because it draws none.
#[derive(Clone, Copy)]
struct RowGoalStop {
    /// Window-relative pixel x of the stop (`DisplayPointSnapshot::x`).
    x: WindowX,
    pos: LispCharPos1,
}

impl RowGoalStop {
    /// Ordering key for "the LAST stop that does not pass the goal x".
    ///
    /// GNU's `MOVE_TO_X` walk places a glyph only while `new_x = x +
    /// single_glyph_width` still fits before `to_x`, and backs up to
    /// `x_before_this_char` as soon as one would pass it
    /// (src/xdisp.c:10374-10390), so the answer is the greatest stop whose
    /// pixel x is `<= to_x` -- never the nearer stop beyond it.  The
    /// comparison is in PIXELS: a row can mix glyph widths (`space
    /// :align-to`, images, variable pitch), so its integer column axis and
    /// its pixel axis disagree.
    ///
    /// Measured under GNU Emacs 31.0.90 on a 24-column window whose row
    /// starts with a TAB: goal columns 1 through 7 all answer the TAB's own
    /// position at column 0, and only goal 8 reaches the glyph after it.
    fn reach_key(self, target_px: WindowX) -> (i64, i64, i64) {
        let x = self.x.px();
        let reached = x <= target_px.px();
        // Among reachable stops take the greatest x; among unreachable ones
        // (a goal before the row's first stop) take the smallest.
        let order = if reached { x } else { -x };
        (i64::from(reached), order, self.pos.as_i64())
    }
}

/// Every stop the goal-column walk may land on for one row: the drawn glyphs,
/// then the row's own end boundary.
fn row_goal_stops(
    snapshot: &WindowDisplaySnapshot,
    row: &DisplayRowSnapshot,
    wrap: LineWrap,
) -> impl Iterator<Item = RowGoalStop> {
    let admit_edge = wrap.goal_stops_at_row_edge();
    let glyphs = snapshot
        .iter_row_points(row.row)
        // A marker column IS a goal stop, except under WORD_WRAP. Overlay
        // `before-string`/`after-string` spans are always goal stops at their
        // anchor position (GNU `move_it_in_display_line_to`, src/xdisp.c:10385).
        .filter(move |point| point.role.is_goal_stop(admit_edge))
        .map(|point| RowGoalStop {
            x: WindowX::new(point.x),
            pos: point.buffer_pos,
        });
    let row_end = row.end_buffer_pos.map(|pos| RowGoalStop {
        x: WindowX::new(row.end_x),
        pos,
    });
    glyphs.chain(row_end)
}

/// The position a `(COLS . LINES)` goal lands on within one published row.
///
/// `goal_x` is the pixel x GNU's `window_column_x` produced for the Lisp
/// column. The snapshot's point x is WINDOW-relative (`DisplayPointSnapshot::x`
/// is measured from the text area's left edge), which is the space GNU's goal
/// is already expressed in. GNU has to add `it->first_visible_x`
/// (`src/indent.c:2540`) only because its walk counts from the LINE start; the
/// scanner in `editing/indent` does the same for the same reason
/// (`ScreenLineExtent::goal_px_in_line_space`), and doing it here as well
/// would apply the hscroll twice.
fn snapshot_target_pos_on_row(
    snapshot: &WindowDisplaySnapshot,
    row: &DisplayRowSnapshot,
    goal_x: Option<GoalX>,
    column_width: FrameColumnWidth,
    wrap: LineWrap,
) -> Option<LispCharPos1> {
    // GNU `vertical-motion` (`src/indent.c:2463-2466`) adds `lnum_pixel_width`
    // to `to_x` so Lisp column 0 targets the first text column after the
    // line-number gutter. The published point x includes the gutter, so the
    // target must too; `line_number_cols` is the published gutter width in
    // columns and the frame's canonical cell is `column_width` pixels.
    let Some(target_px) = goal_x.map(|goal| {
        let gutter_px = if snapshot.line_number_pixel_width > 0 {
            snapshot.line_number_pixel_width
        } else {
            snapshot.line_number_cols.saturating_mul(column_width.px())
        };
        WindowX::new(goal.px().max(0).saturating_add(gutter_px))
    }) else {
        return row.start_buffer_pos;
    };
    let target_px = match row
        .scrolled_start
        .map(|start| start.place_at(target_px.px()))
    {
        None => target_px,
        Some(crate::window::ScrolledPlace::ShownAt(x)) => WindowX::new(x),
        Some(crate::window::ScrolledPlace::First) => {
            return row
                .scrolled_start
                .and_then(|start| start.first_pos)
                .or_else(|| {
                    // Text of a string has the point of what it replaces.
                    snapshot
                        .iter_row_points(row.row)
                        .filter(|point| point.x >= 0)
                        .min_by_key(|point| point.x)
                        .map(|point| point.buffer_pos)
                })
                .or(row.start_buffer_pos);
        }
    };
    let best = row_goal_stops(snapshot, row, wrap).max_by_key(|stop| stop.reach_key(target_px));
    // If a leading non-gutter prefix (`line-prefix` / `wrap-prefix`) already
    // pushed the first drawn stop strictly past `target_px` on a row with an
    // invisible/zero-glyph leading skip, GNU `move_it_in_display_line_to(...,
    // MOVE_TO_X)` stops on the prefix at `row.start_buffer_pos` before skipping
    // the leading zero-glyph character. Gate on `DisplayRowLeadingSkip::Invisible`
    // so GUI hscrolled rows (`Hscroll`) whose first visible glyph begins past
    // `target_px` do not jump back to the hscrolled-off line start.
    if row.leading_skip == crate::window::DisplayRowLeadingSkip::Invisible
        && let Some(best) = best
        && best.x.px() > target_px.px()
        && let Some(row_start) = row.start_buffer_pos
    {
        return Some(row_start);
    }
    best.map(|stop| stop.pos).or(row.start_buffer_pos)
}

/// Resolve motion from fresh retained rows or the canonical row producer.
/// No point, viewport marker, or presentation is committed here.
pub(crate) fn resolve(
    eval: &mut Context,
    request: MotionRequest,
) -> Result<Option<MeasuredMotion>, Flow> {
    Ok(resolve_with_snapshot(eval, request)?.map(|(motion, _)| motion))
}

/// Resolve a motion request directly against an already-measured snapshot
/// produced earlier in the same scroll plan without issuing another walk.
pub(crate) fn resolve_on_snapshot(
    eval: &mut Context,
    snapshot: &WindowDisplaySnapshot,
    request: MotionRequest,
) -> Option<MeasuredMotion> {
    let (accessible, wrap) = motion_parameters_opt_wrap(eval, request)?;
    vertical_motion_on_rows_with_lazy_wrap(eval, snapshot, request, accessible, wrap)
        .0
        .settled()
}

/// Resolve motion and return the offscreen measurement snapshot when the
/// canonical row producer ran (returns `None` for the snapshot when settled
/// from the already-retained viewport snapshot).
pub(crate) fn resolve_with_snapshot(
    eval: &mut Context,
    request: MotionRequest,
) -> Result<Option<(MeasuredMotion, Option<WindowDisplaySnapshot>)>, Flow> {
    resolve_with_snapshot_min_rows(eval, request, None)
}

/// Like [`resolve_with_snapshot`], but ensures a forward offscreen walk
/// measures at least `min_rows` rows so callers (e.g. burst `scroll-up` with
/// `scroll-preserve-screen-position`) can carry the full viewport snapshot
/// forward for the next scroll command without a second walk.
pub(crate) fn resolve_with_snapshot_min_rows(
    eval: &mut Context,
    request: MotionRequest,
    min_rows: Option<std::num::NonZeroUsize>,
) -> Result<Option<(MeasuredMotion, Option<WindowDisplaySnapshot>)>, Flow> {
    if !engine_for_context(eval).uses_display_rows() {
        return Ok(None);
    }
    let Some((frame_id, window_id)) = motion_frame_window(eval, request.window) else {
        return Ok(None);
    };
    let request = MotionRequest {
        window: Some(window_id),
        ..request
    };
    let window_shows_buffer = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.find_window(window_id))
        .and_then(|leaf| leaf.buffer_id())
        == Some(request.buffer);
    if !window_shows_buffer {
        // GNU runs the display iterator of the selected window even for a
        // buffer the window does not display (indent.c:2337-2346). The
        // canonical row producer answers exactly that walk through its inert
        // source projection: the same display properties, faces and wrapping
        // width, without installing a window or a presentation.
        return resolve_with_source_projection(eval, frame_id, window_id, request);
    }
    let Some((accessible, wrap)) = motion_parameters_opt_wrap(eval, request) else {
        return Ok(None);
    };
    // Use the window buffer's live point (not `request.origin`, which scroll
    // callers set to `window-start` rather than point). Exact-point freshness
    // then rejects snapshots laid out at an older point while scroll paths in
    // point-sensitive buffers (`display-line-numbers`) still hit
    // `same_viewport_rows` when point has not moved, and point-insensitive
    // buffers still hit `same_viewport_rows_ignoring_point`.
    if let Some(current) =
        eval.window_display_snapshot_freshness_at_live_point(frame_id, window_id, request.buffer)
    {
        if let Some(snapshot) =
            eval.fresh_window_display_snapshot_for(frame_id, window_id, &current)
        {
            let needs_wrap =
                match vertical_motion_on_rows_opt_wrap(snapshot, request, accessible, wrap) {
                    RowMotion::NeedsWrapInfo => true,
                    other => {
                        if let Some(settled) = other.settled() {
                            return Ok(Some((settled, None)));
                        }
                        false
                    }
                };
            if needs_wrap {
                let resolved_wrap = resolve_window_line_wrap(eval, request);
                if let Some(snapshot) =
                    eval.fresh_window_display_snapshot_for(frame_id, window_id, &current)
                    && let Some(settled) = vertical_motion_on_rows_opt_wrap(
                        snapshot,
                        request,
                        accessible,
                        Some(resolved_wrap),
                    )
                    .settled()
                {
                    return Ok(Some((settled, None)));
                }
            }
        }
        if let Some(snapshot) = eval.fresh_viewport_or_scroll_carried_snapshot_for_motion(
            frame_id,
            window_id,
            request.buffer,
            &current,
        ) {
            let (motion, resolved_wrap) =
                vertical_motion_on_rows_with_lazy_wrap(eval, &snapshot, request, accessible, wrap);
            match motion {
                RowMotion::Complete(motion) | RowMotion::AccessibleBoundary(motion) => {
                    return Ok(Some((motion, None)));
                }
                RowMotion::NeedsGoalColumnRow {
                    target,
                    viewport_anchor,
                    target_row_index,
                    moved,
                    source_floor,
                } => {
                    if let Some(motion) = resolve_goal_column_on_target_row(
                        eval,
                        frame_id,
                        window_id,
                        request,
                        target,
                        viewport_anchor,
                        target_row_index,
                        snapshot.line_number_cols,
                        accessible,
                        resolved_wrap,
                        moved,
                        source_floor,
                    )? {
                        return Ok(Some((motion, None)));
                    }
                }
                RowMotion::NeedsMoreRows | RowMotion::NeedsPoints | RowMotion::NeedsWrapInfo => {}
            }
        }
    }

    // GNU reruns the display iterator when redisplay's rows are unavailable.
    // The column scanner cannot substitute for that walk: display strings,
    // proportional faces and replacements can change the row boundaries.
    Ok(
        measurement::resolve_with_snapshot_min_rows(eval, frame_id, window_id, request, min_rows)?
            .map(|(motion, snapshot)| (motion, Some(snapshot))),
    )
}

/// GNU's display iterator for a buffer WINDOW does not display: lay the
/// buffer out at the window's body width with the inert `TextExtent`
/// projection and run the same retained-row motion. This replaces the
/// canonical-column scanner for non-displayed buffers (GNU never uses one).
fn resolve_with_source_projection(
    eval: &mut Context,
    frame_id: FrameId,
    window_id: WindowId,
    request: MotionRequest,
) -> Result<Option<(MeasuredMotion, Option<WindowDisplaySnapshot>)>, Flow> {
    use std::num::NonZeroUsize;
    let Some((accessible, wrap)) = motion_parameters_opt_wrap(eval, request) else {
        return Ok(None);
    };
    let Some(body_px) = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.find_window(window_id))
        .map(|window| {
            crate::emacs_core::window_cmds::window_body_width_pixels(
                &eval.frame_manager(),
                frame_id,
                window,
            )
        })
    else {
        return Ok(None);
    };
    let line_start = {
        let Some(buffer) = eval.edit.buffers.get(request.buffer) else {
            return Ok(None);
        };
        let mut byte = buffer.lisp_pos_to_emacs_byte_pos(request.origin);
        let begv = buffer.accessible_emacs_byte_region().start();
        while byte > begv {
            let previous = byte.saturating_sub_len(neovm_edit::buffer::EmacsByteLen::new(1));
            if buffer.emacs_byte_at_pos(previous) == Some(b'\n') {
                break;
            }
            byte = previous;
        }
        buffer.emacs_byte_pos_to_char_pos_clamped(byte).to_lisp()
    };
    let point_max = eval
        .edit
        .buffers
        .get(request.buffer)
        .map(|buffer| buffer.accessible_emacs_byte_region().end())
        .and_then(|end| {
            eval.edit
                .buffers
                .get(request.buffer)
                .map(|buffer| buffer.emacs_byte_pos_to_char_pos_clamped(end).to_lisp())
        });
    let Some(point_max) = point_max else {
        return Ok(None);
    };
    let rows = request.rows.unsigned_abs() as usize;
    let Some(count) = NonZeroUsize::new(rows.saturating_add(3)) else {
        return Ok(None);
    };
    // `TextExtent.height` is a PIXEL bound, not a row count
    // (`window-text-pixel-size` passes its y limit straight through). A
    // terminal cell is one pixel, a GUI line is its realized height.
    let row_height_px = eval
        .frame_manager()
        .get(frame_id)
        .map(|frame| frame.char_height.max(1.0).ceil() as usize)
        .unwrap_or(1);
    let height_px = count.get().saturating_mul(row_height_px.max(1));
    let scope = crate::window::WindowLayoutQueryScope::TextExtent {
        buffer: request.buffer,
        start: line_start,
        end: point_max.max(line_start),
        width: Some(body_px.max(1) as usize),
        height: NonZeroUsize::new(height_px),
    };
    let outcome = eval.query_window_layout_scope(frame_id, window_id, scope)?;
    let snapshot = match outcome {
        crate::window::WindowLayoutQueryOutcome::Ready(query) => match query.into_geometry_shared()
        {
            Some(snapshot) => snapshot,
            None => return Ok(None),
        },
        crate::window::WindowLayoutQueryOutcome::Unavailable
        | crate::window::WindowLayoutQueryOutcome::LayoutBusy
        | crate::window::WindowLayoutQueryOutcome::Failed(_) => return Ok(None),
    };
    let (motion, _) =
        vertical_motion_on_rows_with_lazy_wrap(eval, &snapshot, request, accessible, wrap);
    Ok(motion.settled().map(|motion| (motion, None)))
}

/// Answer `window_scroll_line_based`'s backward viewport end (`visible_height`
/// rows from `new_start`) and last visible row start (`visible_height - 1`)
/// directly from the backward walk's snapshot spliced with the retained
/// viewport snapshot, avoiding a second offscreen `Rows` walk per scroll-down.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_backward_screen_line_viewport_from_snapshot(
    eval: &Context,
    frame_id: FrameId,
    window_id: WindowId,
    buffer_id: BufferId,
    backward_snapshot: &WindowDisplaySnapshot,
    viewport_start: LispCharPos1,
    new_start: LispCharPos1,
    visible_height: i64,
    body_height: i64,
) -> Option<(
    LispCharPos1,
    Option<LispCharPos1>,
    Option<WindowDisplaySnapshot>,
)> {
    use crate::window::display::WindowDisplayContextExt;

    let visible_rows = usize::try_from(visible_height.max(1)).ok()?;
    let carry_rows = usize::try_from(body_height.max(visible_height).max(1)).ok()?;
    let buffer = eval.edit.buffers.get(buffer_id)?;
    let accessible = buffer.accessible_char_region();
    if eval
        .variables()
        .value_in_buffer_by_name(Some(buffer), "selective-display")
        .is_some_and(|value| !value.is_nil() && value.as_fixnum() != Some(0))
    {
        return None;
    }

    let back_rows = snapshot_text_rows(backward_snapshot);
    let p0 = back_rows
        .iter()
        .position(|row| row.start_buffer_pos == Some(new_start))?;
    let mut spliced: Vec<(&WindowDisplaySnapshot, &DisplayRowSnapshot)> =
        Vec::with_capacity(carry_rows + 1);

    // First check if the backward snapshot itself already covers `visible_rows + 1`
    // rows from `new_start` (or reaches EOB), which needs no retained splice.
    let self_tail = back_rows.slice(p0..);
    if self_tail.len() > visible_rows {
        let exclusive_end = self_tail[visible_rows].start_buffer_pos?;
        let last_visible = self_tail[visible_rows - 1].start_buffer_pos;
        let carried = (self_tail.len() >= carry_rows
            || self_tail
                .last()
                .is_some_and(|row| row.reaches_accessible_end(accessible.end_lisp())))
        .then(|| {
            let mut y = 0i64;
            paging::build_spliced_carried_snapshot(
                window_id,
                backward_snapshot,
                self_tail.iter().take(carry_rows).map(|row| {
                    let top = y;
                    y = y.saturating_add(row.height.max(1));
                    (backward_snapshot, row, top)
                }),
            )
        });
        return Some((exclusive_end, last_visible, carried));
    }
    if self_tail
        .last()
        .is_some_and(|row| row.reaches_accessible_end(accessible.end_lisp()))
    {
        let last_visible = self_tail.last().and_then(|row| row.start_buffer_pos);
        let mut y = 0i64;
        let carried = paging::build_spliced_carried_snapshot(
            window_id,
            backward_snapshot,
            self_tail.iter().take(carry_rows).map(|row| {
                let top = y;
                y = y.saturating_add(row.height.max(1));
                (backward_snapshot, row, top)
            }),
        );
        return Some((accessible.end_lisp(), last_visible, Some(carried)));
    }

    // Otherwise splice `backward_snapshot[new_start .. viewport_start]` with
    // the fresh retained or scroll-carried viewport snapshot at `viewport_start`.
    let retained =
        eval.fresh_viewport_or_scroll_carried_snapshot(frame_id, window_id, buffer_id)?;
    let retained_rows = snapshot_text_rows(&retained);
    let retained_first = retained_rows.first()?;
    if retained_first.start_buffer_pos != Some(viewport_start) {
        return None;
    }
    if backward_snapshot.line_number_cols != retained.line_number_cols {
        return None;
    }
    if !paging::line_number_column_width_unchanged(
        eval,
        frame_id,
        window_id,
        buffer,
        &retained,
        viewport_start,
        new_start,
        retained_rows.last().and_then(|r| r.end_buffer_pos),
    ) {
        return None;
    }
    if !paging::is_clean_line_boundary(buffer, viewport_start, accessible) {
        return None;
    }
    let p1 = back_rows
        .slice(p0 + 1..)
        .iter()
        .position(|row| row.start_buffer_pos == Some(viewport_start))
        .map(|offset| p0 + 1 + offset)?;
    let sync_row = back_rows.at(p1);
    if sync_row.end_buffer_pos != retained_first.end_buffer_pos
        || sync_row.height != retained_first.height
        || sync_row.end_source != retained_first.end_source
    {
        return None;
    }

    spliced.extend(
        back_rows
            .slice(p0..p1)
            .iter()
            .map(|row| (backward_snapshot, row)),
    );
    spliced.extend(retained_rows.iter().map(|row| (&*retained, row)));

    let make_carried = |items: &[(&WindowDisplaySnapshot, &DisplayRowSnapshot)]| {
        let mut y = 0i64;
        paging::build_spliced_carried_snapshot(
            window_id,
            &retained,
            items.iter().take(carry_rows).map(|(snap, row)| {
                let top = y;
                y = y.saturating_add(row.height.max(1));
                (*snap, *row, top)
            }),
        )
    };

    if spliced.len() > visible_rows {
        let exclusive_end = spliced[visible_rows].1.start_buffer_pos?;
        let last_visible = spliced[visible_rows - 1].1.start_buffer_pos;
        let carried = (spliced.len() >= carry_rows
            || spliced
                .last()
                .is_some_and(|(_, row)| row.reaches_accessible_end(accessible.end_lisp())))
        .then(|| make_carried(&spliced));
        Some((exclusive_end, last_visible, carried))
    } else if spliced
        .last()
        .is_some_and(|(_, row)| row.reaches_accessible_end(accessible.end_lisp()))
    {
        let last_visible = spliced.last().and_then(|(_, row)| row.start_buffer_pos);
        Some((
            accessible.end_lisp(),
            last_visible,
            Some(make_carried(&spliced)),
        ))
    } else {
        None
    }
}

/// Check whether `point` lies inside the first `body_height` rows of a fresh
/// retained or scroll-carried viewport snapshot starting at `window_start`.
pub(crate) fn point_visible_in_fresh_or_carried_viewport(
    eval: &Context,
    frame_id: FrameId,
    window_id: WindowId,
    buffer_id: BufferId,
    window_start: LispCharPos1,
    point: LispCharPos1,
    body_height: i64,
) -> bool {
    let Some(snapshot) =
        eval.fresh_viewport_or_scroll_carried_snapshot(frame_id, window_id, buffer_id)
    else {
        return false;
    };
    let Some(buffer) = eval.edit.buffers.get(buffer_id) else {
        return false;
    };
    let accessible = buffer.accessible_char_region();
    let max_rows = usize::try_from(body_height.max(1)).unwrap_or(1);
    let mut rows = snapshot_text_rows(&snapshot);
    rows.truncate(max_rows);
    if rows.first().and_then(|r| r.start_buffer_pos) != Some(window_start) {
        return false;
    }
    snapshot_row_index_for_pos_or_truncated_line(&rows, point, accessible.end_lisp()).is_some()
}

fn motion_parameters_opt_wrap(
    eval: &mut Context,
    request: MotionRequest,
) -> Option<(AccessibleCharRange, Option<LineWrap>)> {
    // Read wrapping after a query's Lisp callbacks, not before them. A plain
    // row request has no goal-column walk and only resolves wrapping lazily if
    // the origin falls in an unannotated inter-row gap.
    let wrap = request
        .goal_x
        .map(|_| resolve_window_line_wrap(eval, request));
    Some((
        eval.edit
            .buffers
            .get(request.buffer)?
            .accessible_char_region(),
        wrap,
    ))
}

fn motion_parameters(
    eval: &mut Context,
    request: MotionRequest,
) -> Option<(AccessibleCharRange, LineWrap)> {
    let (accessible, wrap) = motion_parameters_opt_wrap(eval, request)?;
    Some((accessible, wrap.unwrap_or(LineWrap::Truncate)))
}

/// Integer motion leaves an EOB overlay before returning a valid buffer point.
/// Its physical distance is independent of the reachable-source-row view.
/// GNU resets that distance only when the motion origin itself is ZV
/// (`src/indent.c:2496-2525`), not whenever the current row happens to end there.
fn integer_eob_overlay_motion(
    snapshot: &WindowDisplaySnapshot,
    request: MotionRequest,
    end: LispCharPos1,
    current: &DisplayRowSnapshot,
    anchor_row: &DisplayRowSnapshot,
) -> Option<RowMotion> {
    use crate::window::EobOverlayMotionCoverage;

    // A goal-column walk has a separate GNU traversal phase; this extent
    // certifies the integer-LINES walk only.
    if request.rows <= 0 || request.goal_x.is_some() || anchor_row.end_buffer_pos != Some(end) {
        return None;
    }
    let extent = match snapshot.eob_overlay_motion {
        EobOverlayMotionCoverage::NotObserved => {
            if !anchor_row.end_source.is_overlay_string() {
                return None;
            }
            None
        }
        EobOverlayMotionCoverage::Incomplete { anchor } => {
            if anchor != end && !anchor_row.end_source.is_overlay_string() {
                return None;
            }
            None
        }
        EobOverlayMotionCoverage::Complete(extent) => {
            if extent.anchor() == end {
                Some(extent)
            } else {
                if !anchor_row.end_source.is_overlay_string() {
                    return None;
                }
                None
            }
        }
    };
    if request.origin == end {
        return Some(RowMotion::AccessibleBoundary(MeasuredMotion {
            target: end,
            moved: 0,
        }));
    }
    let Some(extent) = extent else {
        return Some(RowMotion::NeedsMoreRows);
    };
    let moved = anchor_row
        .row
        .checked_sub(current.row)
        .filter(|distance| *distance >= 0)
        .and_then(|distance| {
            i64::try_from(extent.following_rows())
                .ok()
                .and_then(|tail| distance.checked_add(tail))
        });
    Some(match moved {
        Some(moved) => RowMotion::AccessibleBoundary(MeasuredMotion { target: end, moved }),
        None => RowMotion::NeedsMoreRows,
    })
}

fn vertical_motion_on_rows(
    snapshot: &WindowDisplaySnapshot,
    request: MotionRequest,
    accessible: AccessibleCharRange,
    wrap: LineWrap,
) -> RowMotion {
    vertical_motion_on_rows_opt_wrap(snapshot, request, accessible, Some(wrap))
}

fn vertical_motion_on_rows_opt_wrap(
    snapshot: &WindowDisplaySnapshot,
    request: MotionRequest,
    accessible: AccessibleCharRange,
    wrap_opt: Option<LineWrap>,
) -> RowMotion {
    use crate::window::DisplayRowEndSource;

    let wrap = wrap_opt.unwrap_or(LineWrap::Truncate);
    // GNU indent.c:2468-2473 with LINES = 0 and CUR-COL at/before the goal:
    // the walk stays at point and moves to the goal ON POINT'S DISPLAY LINE.
    // The target row is therefore the row that displays point -- a line-start
    // position already belongs to the following row, not to the newline row
    // that precedes it.
    if request.rows == 0
        && let (Some(start_x), Some(goal_x)) = (request.start_x, request.goal_x)
        && start_x.px() <= goal_x.px()
        && let Some(target) = forward_goal_from_point(snapshot, request, start_x, goal_x, wrap)
    {
        // GNU indent.c:2372-2378: with CUR-COL given the iterator stays at
        // point and its pen x is OVERRIDDEN with start_x; the LINES = 0
        // reseat at the line start is skipped when start_x <= to_x
        // (indent.c:2468-2473). The goal therefore advances from point by
        // the glyphs that fit between start_x and to_x.
        return RowMotion::Complete(MeasuredMotion {
            target: target.clamp(accessible.start_lisp(), accessible.end_lisp()),
            moved: 0,
        });
    }
    let mut rows = snapshot_text_rows(snapshot);
    // Further EOB overlay rows carry the same anchor, so they are not distinct
    // source landings. Keep their physical distance in the producer's extent
    // instead of trying to recover it from repeated or sourceless rows.
    while rows.len() > 1 {
        let last = rows.at(rows.len() - 1);
        let previous = rows.at(rows.len() - 2);
        if !last.end_source.is_overlay_string()
            || !previous.end_source.is_overlay_string()
            || last.end_buffer_pos != Some(accessible.end_lisp())
            || previous.end_buffer_pos != Some(accessible.end_lisp())
        {
            break;
        }
        rows.pop();
    }
    let mut current_idx =
        match snapshot_row_index_for_origin(&rows, request.origin, accessible.end_lisp(), wrap_opt)
        {
            OriginRowLookup::Found(idx) => idx,
            OriginRowLookup::NeedsWrapInfo => return RowMotion::NeedsWrapInfo,
            OriginRowLookup::Missing => return RowMotion::NeedsMoreRows,
        };
    // At an interior after-string anchor, start where the source
    // character resumes, after the inserted rows.
    if request.origin < accessible.end_lisp() {
        while rows[current_idx].end_source.is_overlay_after_string()
            && rows[current_idx].end_buffer_pos == Some(request.origin)
        {
            if current_idx + 1 == rows.len() {
                return RowMotion::NeedsMoreRows;
            }
            current_idx += 1;
        }
    }
    // A before-string inserts rows before the source cursor; positive motion
    // begins where its buffer character resumes. Backwards motion still
    // counts every inserted physical row.
    if request.rows >= 0 {
        while current_idx + 1 < rows.len()
            && rows[current_idx].end_source.is_overlay_before_string()
            && rows[current_idx].end_buffer_pos == Some(request.origin)
        {
            current_idx += 1;
        }
    }
    let mut target_idx = (current_idx as i64).saturating_add(request.rows);
    let mut source_floor = None;

    // GNU's first positive step leaves the entire replacement at point; any
    // remaining steps advance from that valid source position. Keep the
    // original physical index so traversed replacement rows remain counted.
    let current = rows.at(current_idx);
    if let Some(motion) =
        integer_eob_overlay_motion(snapshot, request, accessible.end_lisp(), current, current)
    {
        return motion;
    }
    if request.rows > 0 && current.end_source.is_overlay_string() {
        if current.end_buffer_pos == Some(accessible.end_lisp()) {
            return RowMotion::AccessibleBoundary(MeasuredMotion {
                target: accessible.end_lisp(),
                moved: 0,
            });
        }
        let mut first_step = current_idx + 1;
        while first_step < rows.len() && rows[first_step].end_source.is_overlay_string() {
            first_step += 1;
        }
        if first_step == rows.len() {
            return RowMotion::NeedsMoreRows;
        }
        target_idx = (first_step as i64).saturating_add(request.rows - 1);
    }
    // Zero motion reseats before the current logical line. Reaching an
    // anchor from the preceding buffer newline is a valid source cursor;
    // starting at BEGV already inside pushed text is not. Query the missing
    // predecessor rather than treating the retained viewport edge as BEGV.
    let zero_at_source_boundary =
        request.rows == 0 && current_idx > 0 && rows[current_idx - 1].end_source.is_buffer();
    if request.rows == 0
        && current_idx == 0
        && request.origin > accessible.start_lisp()
        && current.end_source.is_display_string()
    {
        return RowMotion::NeedsMoreRows;
    }
    if request.rows >= 0
        && !zero_at_source_boundary
        && current.end_source.is_display_string()
        && current.end_buffer_pos == Some(request.origin)
    {
        let (after_idx, after_pos) =
            match stop_after_source_anchor(snapshot, &rows, current_idx + 1, request.origin) {
                StopAfterAnchor::Found(idx, pos) => (idx, pos),
                StopAfterAnchor::NeedsMoreRows => return RowMotion::NeedsMoreRows,
                StopAfterAnchor::NeedsPoints => return RowMotion::NeedsPoints,
            };
        let steps = if request.rows == 0 {
            // GNU move_it_vertically_backward(dy=0) probes until the source
            // cursor is valid, or until an explicit newline in a pushed
            // string, then replays that many physical rows. A visual wrap is
            // not the same cursor state as a string newline.
            rows.slice(current_idx..after_idx)
                .iter()
                .position(|row| row.end_source == DisplayRowEndSource::DisplayStringNewline)
                .map_or(after_idx - current_idx, |index| index + 1) as i64
        } else {
            request.rows
        };
        target_idx = (after_idx as i64).saturating_add(steps.saturating_sub(1).max(0));
        source_floor = Some((after_idx, after_pos));
    }

    let before_first_row = target_idx < 0;
    if before_first_row && rows[0].start_buffer_pos != Some(accessible.start_lisp()) {
        return RowMotion::NeedsMoreRows;
    }
    if target_idx >= rows.len() as i64 {
        // A viewport edge is not evidence of an accessible-buffer boundary.
        let last_idx = rows.len() - 1;
        if !rows[last_idx].reaches_accessible_end(accessible.end_lisp()) {
            return RowMotion::NeedsMoreRows;
        }
        if let Some(motion) = integer_eob_overlay_motion(
            snapshot,
            request,
            accessible.end_lisp(),
            current,
            rows.at(last_idx),
        ) {
            return motion;
        }
        return RowMotion::AccessibleBoundary(MeasuredMotion {
            target: accessible.end_lisp(),
            moved: last_idx as i64 - current_idx as i64,
        });
    }
    // A backward request past the measured rows still has to resolve the
    // first row as a landing. An after-string at BEGV cannot add movement.
    let mut target_idx = target_idx.max(0) as usize;
    if request.rows < 0 && request.origin < accessible.end_lisp() {
        // Inserted-only rows at the origin have no new buffer landing.
        while rows[target_idx].end_source.is_overlay_after_string()
            && rows[target_idx].start_buffer_pos == Some(request.origin)
            && rows[target_idx].end_buffer_pos == Some(request.origin)
        {
            let Some(previous_idx) = target_idx.checked_sub(1) else {
                // A retained viewport can start in the after-string and omit
                // the source row. Measure from an earlier position in that case.
                if request.origin > accessible.start_lisp() {
                    return RowMotion::NeedsMoreRows;
                }
                return RowMotion::AccessibleBoundary(MeasuredMotion {
                    target: request.origin,
                    moved: 0,
                });
            };
            target_idx = previous_idx;
        }
    }
    // GNU resumes at anchor + 1 only when movement stopped inside a
    // replacing display string (xdisp.c:11513-11529). Check this before
    // skipping plain overlay rows so a trailing overlay newline cannot
    // change the kind of the string reached by the requested motion.
    let target_starts_in_overlay_replacement = request.rows > 0 && target_idx > 0 && {
        let previous = rows.at(target_idx - 1);
        previous.end_source.continues_overlay_replacement()
            && previous.end_buffer_pos == rows[target_idx].start_buffer_pos
            && previous
                .end_buffer_pos
                .is_some_and(|anchor| anchor < accessible.end_lisp())
    };
    if request.rows > 0 && !target_starts_in_overlay_replacement {
        while target_idx + 1 < rows.len()
            && rows[target_idx].end_source.is_overlay_string()
            && rows[target_idx].end_buffer_pos != Some(accessible.end_lisp())
        {
            target_idx += 1;
        }
        if rows[target_idx].end_source.is_overlay_string()
            && rows[target_idx].end_buffer_pos != Some(accessible.end_lisp())
        {
            return RowMotion::NeedsMoreRows;
        }
    }
    if request.rows >= 0 && target_idx > 0 {
        let previous = rows.at(target_idx - 1);
        if (previous.end_source.is_display_string() || target_starts_in_overlay_replacement)
            && previous.end_buffer_pos == rows[target_idx].start_buffer_pos
        {
            let anchor = previous.end_buffer_pos.expect("source row");
            let (after_idx, after_pos) =
                match stop_after_source_anchor(snapshot, &rows, target_idx, anchor) {
                    StopAfterAnchor::Found(idx, pos) => (idx, pos),
                    StopAfterAnchor::NeedsMoreRows => return RowMotion::NeedsMoreRows,
                    StopAfterAnchor::NeedsPoints => return RowMotion::NeedsPoints,
                };
            target_idx = after_idx;
            source_floor = Some((after_idx, after_pos));
        }
    }
    let moved = if request.rows == 0 {
        0
    } else {
        target_idx as i64 - current_idx as i64
    };
    if request.goal_x.is_some() && !snapshot.row_has_points(rows.at(target_idx).row) {
        let Some(viewport_anchor) = rows.first().and_then(|r| r.start_buffer_pos) else {
            return RowMotion::NeedsPoints;
        };
        let target_row = rows.at(target_idx);
        let Some(target_start) = target_row.start_buffer_pos else {
            return RowMotion::NeedsPoints;
        };
        let first_y = rows[0].y;
        return RowMotion::NeedsGoalColumnRow {
            target: paging::TargetRowIdentity::from_row(
                target_row,
                target_start,
                target_row.y - first_y,
            ),
            viewport_anchor,
            target_row_index: target_idx,
            moved,
            source_floor: source_floor.and_then(|(idx, pos)| (idx == target_idx).then_some(pos)),
        };
    }
    let Some(mut target) = snapshot_target_pos_on_row(
        snapshot,
        rows.at(target_idx),
        request.goal_x,
        request.column_width_px,
        wrap,
    ) else {
        return RowMotion::NeedsMoreRows;
    };
    if let Some((row_idx, source_pos)) = source_floor
        && row_idx == target_idx
    {
        // A goal column inside pushed text cannot move point back into the
        // replacement after the vertical walk has left it.
        target = target.max(source_pos);
    }
    if request.rows == 0
        && let (Some(start_x), Some(goal_x)) = (request.start_x, request.goal_x)
        && start_x.px() <= goal_x.px()
    {
        // GNU indent.c:2468-2473: with LINES = 0 the walk reseats at the
        // start of the current screen line only when CUR-COL is absent or
        // past the goal. Otherwise it walks forward from point, so the goal
        // can never move point backwards on the row.
        target = target.max(request.origin);
    }
    let motion = MeasuredMotion { target, moved };
    if before_first_row {
        RowMotion::AccessibleBoundary(motion)
    } else {
        RowMotion::Complete(motion)
    }
}

/// The stop GNU's display iterator reaches from POINT when the caller
/// supplied CUR-COL at or before the goal: the iterator remains at point,
/// its pen x is set to `start_x`, and it advances glyph by glyph until the
/// next glyph's x would pass `to_x` (src/indent.c:2372-2378, 2468-2473).
fn forward_goal_from_point(
    snapshot: &WindowDisplaySnapshot,
    request: MotionRequest,
    start_x: GoalX,
    goal_x: GoalX,
    wrap: LineWrap,
) -> Option<LispCharPos1> {
    let point = snapshot.point_for_buffer_pos(request.origin)?;
    let row = snapshot.rows.iter().find(|row| row.row == point.row)?;
    let mut stops = row_goal_stops(snapshot, row, wrap)
        .filter(|stop| stop.pos >= request.origin)
        .collect::<Vec<_>>()
        .into_iter();
    let mut target = stops.next()?.pos;
    let mut current = start_x.px();
    let mut previous_x = point.x;
    for stop in stops {
        let advance = stop.x.px().saturating_sub(previous_x).max(0);
        if current.saturating_add(advance) > goal_x.px() {
            break;
        }
        current = current.saturating_add(advance);
        previous_x = stop.x.px();
        target = stop.pos;
    }
    Some(target)
}

/// Resolve per-character goal-column stops for a single target row already
/// identified in a fresh `RowGeometryOnly` carried snapshot, avoiding a full
/// offscreen backtrack to the start of a long wrapped line.
#[allow(clippy::too_many_arguments)]
fn resolve_goal_column_on_target_row(
    eval: &mut Context,
    frame_id: FrameId,
    window_id: WindowId,
    request: MotionRequest,
    target: paging::TargetRowIdentity,
    viewport_anchor: LispCharPos1,
    target_row_index: usize,
    expected_line_number_cols: i64,
    accessible: AccessibleCharRange,
    wrap: LineWrap,
    moved: i64,
    source_floor: Option<LispCharPos1>,
) -> Result<Option<MeasuredMotion>, Flow> {
    use std::num::NonZeroUsize;

    let (clean, line_start) = {
        let Some(buffer) = eval.edit.buffers.get(request.buffer) else {
            return Ok(None);
        };
        let clean = paging::is_clean_line_boundary(buffer, target.start_buffer_pos, accessible);
        let line_start = if clean {
            target.start_buffer_pos
        } else {
            measurement::backtrack(buffer, target.start_buffer_pos, 0)
        };
        (clean, line_start)
    };

    let finish = |snap: &WindowDisplaySnapshot,
                  row: &DisplayRowSnapshot|
     -> Option<MeasuredMotion> {
        if !snap.content_kind.has_points() || snap.line_number_cols != expected_line_number_cols {
            return None;
        }
        let mut pos =
            snapshot_target_pos_on_row(snap, row, request.goal_x, request.column_width_px, wrap)?;
        if let Some(floor) = source_floor {
            pos = pos.max(floor);
        }
        if request.rows == 0
            && let (Some(start_x), Some(goal_x)) = (request.start_x, request.goal_x)
            && start_x.px() <= goal_x.px()
        {
            // Same forward-from-point rule as the retained-row walk
            // (GNU indent.c:2468-2473).
            pos = pos.max(request.origin);
        }
        Some(MeasuredMotion { target: pos, moved })
    };

    // Fast path 1: clean line boundary -> 1-row query with points.
    if clean {
        if let Some(snap) = measurement::query(
            eval,
            frame_id,
            window_id,
            request.buffer,
            target.start_buffer_pos,
            NonZeroUsize::new(1).expect("nonzero"),
        )? {
            let rows = snapshot_text_rows(&snap);
            let mut matches = rows.iter().filter(|r| target.matches_exact(r));
            if let Some(first_match) = matches.next()
                && matches.next().is_none()
                && let Some(motion) = finish(&snap, first_match)
            {
                return Ok(Some(motion));
            }
        }
    }

    // Fast path 2: wrapped continuation or overlay row -> bounded `RowsUntil`
    // starting at `line_start.max(viewport_anchor)` (never backtracking above
    // the viewport on a long wrapped line).
    let anchor = if !clean && line_start >= viewport_anchor {
        line_start
    } else {
        viewport_anchor
    };
    let row_budget = NonZeroUsize::new(target_row_index.saturating_add(4).max(4)).expect("nonzero");
    if let Some(snap) = measurement::query_rows_until(
        eval,
        frame_id,
        window_id,
        request.buffer,
        anchor,
        row_budget,
        target.start_buffer_pos,
    )? {
        let rows = snapshot_text_rows(&snap);
        let matched = if anchor == viewport_anchor {
            let first_y = rows.first().map_or(0, |r| r.y);
            rows.iter()
                .find(|r| target.matches_exact(r) && r.y - first_y == target.relative_top)
                .or_else(|| {
                    let mut m = rows.iter().filter(|r| target.matches_exact(r));
                    m.next().filter(|_| m.next().is_none())
                })
        } else {
            let mut m = rows.iter().filter(|r| target.matches_exact(r));
            m.next().filter(|_| m.next().is_none())
        };
        if let Some(row) = matched
            && let Some(motion) = finish(&snap, row)
        {
            return Ok(Some(motion));
        }
    }

    Ok(None)
}

#[cfg(test)]
#[path = "tests/motion_test.rs"]
mod tests;
