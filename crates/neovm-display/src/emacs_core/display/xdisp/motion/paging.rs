//! Graphical scrolling: measure first, choose a viewport, then commit its
//! start, point and pixel offset together. GNU: window_scroll_pixel_based.

use super::policy::{PreservePoint, ScrollPolicy};
use super::*;
use crate::window::display::WindowDisplayContextExt;
use crate::window::{Window, WindowScrollUpdate};
use std::num::NonZeroUsize;
use std::sync::Arc;

/// The goal is committed with the viewport, never during speculative layout.
pub(crate) struct ScrollPlan {
    viewport: WindowScrollUpdate,
    goal: Option<ScrollGoal>,
    // GNU's partially visible final-row branch adjusts even for contraction.
    adjust_glyph_matrices: bool,
    /// Complete viewport snapshot starting at `viewport.start` produced while
    /// planning this scroll, carried forward for burst / key-repeat scrolls
    /// that arrive before redisplay runs.
    carried_viewport: Option<WindowDisplaySnapshot>,
}

impl ScrollPlan {
    pub(crate) fn with_goal_and_carried(
        viewport: WindowScrollUpdate,
        goal: Option<ScrollGoal>,
        carried_viewport: Option<WindowDisplaySnapshot>,
    ) -> Self {
        Self {
            viewport,
            goal,
            adjust_glyph_matrices: false,
            carried_viewport,
        }
    }
}

impl From<WindowScrollUpdate> for ScrollPlan {
    fn from(viewport: WindowScrollUpdate) -> Self {
        Self {
            viewport,
            goal: None,
            adjust_glyph_matrices: false,
            carried_viewport: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScrollAmount {
    Rows(i64),
    Page(i64),
}

/// A display-row start and the accessible end have different scrolling
/// semantics. In particular, EOF can reveal a clipped final row instead of
/// becoming a new window-start. Keep callers from treating it as a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScrollTarget {
    Row(LispCharPos1),
    EndOfBuffer,
}

impl ScrollTarget {
    fn from_position(position: LispCharPos1, end: LispCharPos1) -> Self {
        if position >= end {
            Self::EndOfBuffer
        } else {
            Self::Row(position)
        }
    }
}

impl ScrollAmount {
    fn from_argument(arg: Option<Value>, direction: i64) -> Self {
        match arg {
            None => Self::Page(direction),
            Some(value) if value.is_nil() => Self::Page(direction),
            Some(value) if neovm_value::value::eq_value(&value, &Value::symbol("-")) => {
                Self::Page(-direction)
            }
            // Mirror GNU `scroll_command` (`src/window.c:7011-7015`):
            // `XFIXNUM (Fprefix_numeric_value (n)) * direction` so raw list
            // prefixes like `'(4)` (`C-u C-v`) and `'(16)` scroll by 4 / 16
            // lines rather than 1.
            Some(value) => Self::Rows(
                neovm_value::prefix::prefix_numeric_value(&value).saturating_mul(direction),
            ),
        }
    }

    fn pixels(self, body_height: i64, line_height: i64, context: i64) -> i64 {
        match self {
            Self::Rows(rows) => rows.saturating_mul(line_height),
            Self::Page(direction) => direction.saturating_mul(
                (body_height / line_height - context)
                    .max(1)
                    .saturating_mul(line_height),
            ),
        }
    }
}

fn failure(message: &str) -> Flow {
    signal(LispCondition::Error, vec![Value::string(message)])
}

/// Row production is shared with redisplay, but these owned rows do not become
/// the visible frame. Expand coverage, not the live viewport.
struct RowMeasurer {
    frame: FrameId,
    window: WindowId,
    buffer: BufferId,
}

impl RowMeasurer {
    fn accessible(&self, eval: &Context) -> Result<AccessibleCharRange, Flow> {
        eval.edit
            .buffers
            .get(self.buffer)
            .map(|buffer| buffer.accessible_char_region())
            .ok_or_else(|| failure("Scroll buffer was deleted"))
    }

    fn backtrack(
        &self,
        eval: &Context,
        start: LispCharPos1,
        lines: usize,
    ) -> Result<LispCharPos1, Flow> {
        let buffer = eval
            .edit
            .buffers
            .get(self.buffer)
            .ok_or_else(|| failure("Scroll buffer was deleted"))?;
        Ok(measurement::backtrack(buffer, start, lines))
    }

    /// GNU `move_it_vertically_backward` (`src/xdisp.c:11270-11282`) backs up
    /// by an estimate of `dy / line_height` lines while bounding the raw
    /// character distance when wrapping so gigantic wrapped lines do not force
    /// an oversized forward walk. Invisible/display spans count as one logical
    /// step rather than consuming the visible-character budget.
    fn backtrack_bounded(
        &self,
        eval: &Context,
        start: LispCharPos1,
        lines: usize,
        visible_char_budget: Option<usize>,
    ) -> Result<(LispCharPos1, usize), Flow> {
        let buffer = eval
            .edit
            .buffers
            .get(self.buffer)
            .ok_or_else(|| failure("Scroll buffer was deleted"))?;
        let begv = buffer.accessible_emacs_byte_region().start();
        let mut position =
            measurement::source_line_start(buffer, buffer.lisp_pos_to_emacs_byte_pos(start));
        let mut stepped = 0usize;
        let mut visible_bytes = 0usize;
        for _ in 0..lines {
            if position <= begv {
                break;
            }
            let prev_end = position.saturating_sub_len(neovm_edit::buffer::EmacsByteLen::new(1));
            let next = measurement::source_line_start(buffer, prev_end);
            let span_bytes = position.get().saturating_sub(next.get());
            // A span containing internal newlines jumped an invisible or
            // replacing display region; do not charge its hidden bytes
            // against the visible wrapped-line character budget.
            let jumped_hidden =
                next < prev_end && buffer.prev_newline_emacs_byte(prev_end, next).is_some();
            if stepped > 0
                && !jumped_hidden
                && visible_char_budget
                    .is_some_and(|budget| visible_bytes.saturating_add(span_bytes) > budget)
            {
                break;
            }
            position = next;
            stepped += 1;
            if !jumped_hidden {
                visible_bytes = visible_bytes.saturating_add(span_bytes);
            }
        }
        Ok((buffer.emacs_byte_pos_to_lisp_char_pos(position), stepped))
    }

    fn pixels(
        &self,
        eval: &mut Context,
        origin: LispCharPos1,
        delta: i64,
        line_height: i64,
        reference_rows: &SnapshotTextRows<'_>,
    ) -> Result<ScrollTarget, Flow> {
        if delta < 0 {
            return Ok(self
                .pixels_backward(eval, origin, delta, line_height, reference_rows)?
                .0);
        }
        // Forward pixel walk (when the retained viewport snapshot did not cover
        // `delta`, e.g. burst scrolling or recenter).
        let mut height = i64::try_from(delta.unsigned_abs())
            .ok()
            .and_then(|pixels| pixels.checked_add(line_height.max(1)))
            .ok_or_else(|| failure("Scroll measurement exceeds the pixel address space"))?;
        let mut start = self.backtrack(eval, origin, 0)?;
        let mut progress_guard = super::MeasurementProgressGuard::new();
        let mut widened_to_begv = false;

        enum ForwardPixelDecision {
            Resolved(ScrollTarget),
            WidenToBegv,
            GrowBudget,
        }

        enum ForwardCoverageTail {
            /// Final row covers `accessible_end` (or layout stalled at maximal
            /// coverage): scrolling past the final row resolves to `EndOfBuffer`.
            Exhausted,
            /// Goal falls strictly within the currently measured rows.
            WithinMeasuredRows,
        }

        let resolve_target = |rows: &SnapshotTextRows<'_>,
                              goal: i64,
                              accessible_end: LispCharPos1,
                              tail: ForwardCoverageTail|
         -> Result<ScrollTarget, Flow> {
            let mut target = rows.iter().rposition(|row| row.y <= goal).unwrap_or(0);
            if delta > 0 {
                while target + 1 < rows.len() && rows[target].start_buffer_pos <= Some(origin) {
                    target += 1;
                }
                let last = rows.last().expect("origin row");
                if matches!(tail, ForwardCoverageTail::Exhausted)
                    && (goal >= last.y.saturating_add(last.height)
                        || rows[target].start_buffer_pos <= Some(origin))
                {
                    return Ok(ScrollTarget::EndOfBuffer);
                }
            }
            rows[target]
                .start_buffer_pos
                .map(|position| ScrollTarget::from_position(position, accessible_end))
                .ok_or_else(|| failure("Scroll row has no source position"))
        };

        loop {
            let snapshot = self
                .pixel_rows(eval, start, height)?
                .ok_or_else(|| failure("Scroll row producer disappeared"))?;
            let rows = snapshot_text_rows(&snapshot);
            let accessible = self.accessible(eval)?;
            let accessible_end = accessible.end_lisp();
            let stamp = super::MeasurementProgressStamp::from_rows(start, &rows);
            let progress = progress_guard.observe(stamp);

            let decision = if let Some(index) =
                snapshot_row_index_for_pos_or_truncated_line(&rows, origin, accessible_end)
            {
                let goal = rows[index].y.saturating_add(delta);
                let last = rows.last().expect("origin row");
                let reached_end = last.reaches_accessible_end(accessible_end);
                if goal >= last.y && !reached_end {
                    match progress {
                        super::MeasurementProgress::Advanced => ForwardPixelDecision::GrowBudget,
                        super::MeasurementProgress::Stalled => {
                            // Never keep doubling `height` into OOM if layout
                            // stopped extending coverage before ZV. Resolve
                            // from the maximal measured coverage instead.
                            tracing::error!(
                                "Forward scroll layout stalled before ZV (origin={:?}, start={:?}, rows={}, last_end={:?}, zv={:?}); resolving from available rows",
                                origin,
                                start,
                                rows.len(),
                                stamp.last_end(),
                                accessible_end,
                            );
                            ForwardPixelDecision::Resolved(resolve_target(
                                &rows,
                                goal,
                                accessible_end,
                                ForwardCoverageTail::Exhausted,
                            )?)
                        }
                    }
                } else {
                    let tail = if reached_end {
                        ForwardCoverageTail::Exhausted
                    } else {
                        ForwardCoverageTail::WithinMeasuredRows
                    };
                    ForwardPixelDecision::Resolved(resolve_target(
                        &rows,
                        goal,
                        accessible_end,
                        tail,
                    )?)
                }
            } else if stamp.last_end() == Some(accessible_end)
                || progress == super::MeasurementProgress::Stalled
            {
                // Note: on huge buffers, widening a forward pixel query to BEGV
                // and geometrically doubling `height` can lay out up to ~2x the
                // buffer before settling; this path is only entered on
                // unexpected coverage gaps.
                if !widened_to_begv && start > accessible.start_lisp() {
                    ForwardPixelDecision::WidenToBegv
                } else {
                    debug_assert!(
                        false,
                        "Scroll origin {:?} is outside measured source coverage (start={:?}, rows={}, last_end={:?})",
                        origin,
                        start,
                        rows.len(),
                        stamp.last_end(),
                    );
                    tracing::error!(
                        "Scroll origin {:?} is outside measured source coverage (start={:?}, rows={}, last_end={:?}); degrading without signalling",
                        origin,
                        start,
                        rows.len(),
                        stamp.last_end(),
                    );
                    let fallback = rows
                        .iter()
                        .find(|row| row.start_buffer_pos.is_some_and(|s| s >= origin))
                        .or_else(|| rows.last())
                        .and_then(|row| row.start_buffer_pos)
                        .unwrap_or_else(|| origin.clamp(accessible.start_lisp(), accessible_end));
                    ForwardPixelDecision::Resolved(ScrollTarget::from_position(
                        fallback,
                        accessible_end,
                    ))
                }
            } else {
                ForwardPixelDecision::GrowBudget
            };

            match decision {
                ForwardPixelDecision::Resolved(target) => return Ok(target),
                ForwardPixelDecision::WidenToBegv => {
                    start = accessible.start_lisp();
                    widened_to_begv = true;
                    progress_guard.reset();
                }
                ForwardPixelDecision::GrowBudget => {
                    height = height.checked_mul(2).ok_or_else(|| {
                        failure("Scroll measurement exceeds the pixel address space")
                    })?;
                }
            }
        }
    }

    /// GNU `move_it_vertically_backward` (`src/xdisp.c:11255-11430`) estimate-
    /// and-walk: back up by `delta / typical_row_height` lines, lay out forward
    /// stopping immediately at `stop_pos` (never laying out rows past `origin`
    /// that the retained snapshot already has), and on an under-estimate extend
    /// backward by only the remaining pixel deficit.
    fn pixels_backward(
        &self,
        eval: &mut Context,
        origin: LispCharPos1,
        delta: i64,
        line_height: i64,
        reference_rows: &SnapshotTextRows<'_>,
    ) -> Result<(ScrollTarget, Vec<WindowDisplaySnapshot>), Flow> {
        let line_h = line_height.max(1);
        let initial_lines = if let (Some(first), Some(last), Some(buffer)) = (
            reference_rows.first(),
            reference_rows.last(),
            eval.edit.buffers.get(self.buffer),
        ) {
            let ref_height = last
                .y
                .saturating_add(last.height)
                .saturating_sub(first.y)
                .max(line_h) as u64;
            let accessible = buffer.accessible_emacs_byte_region();
            let ref_phys_lines = reference_rows
                .iter()
                .filter(|row| {
                    row.start_buffer_pos.is_some_and(|pos| {
                        let byte = buffer.lisp_pos_to_emacs_byte_pos(pos);
                        byte <= accessible.start()
                            || buffer.char_before_emacs_byte_pos(byte) == Some('\n')
                    })
                })
                .count()
                .max(1) as u64;
            delta
                .unsigned_abs()
                .saturating_mul(ref_phys_lines)
                .div_ceil(ref_height)
                .clamp(1, 256) as usize
        } else {
            (delta.unsigned_abs() / line_h as u64).clamp(1, 256) as usize
        };
        let wrap = crate::emacs_core::window_cmds::window_line_wrap(
            eval,
            Some(Value::make_window(self.window.0)),
            self.buffer,
            MotionEngine::DisplayIterator,
        );
        let cols = if matches!(wrap, LineWrap::Truncate) {
            None
        } else {
            eval.frame_manager().get(self.frame).and_then(|frame| {
                let char_w = (frame.char_width as i64).max(1);
                frame
                    .find_window(self.window)
                    .map(|w| ((w.bounds().width as i64) / char_w).max(1) as usize)
            })
        };

        let mut remaining_delta = delta; // negative
        let mut stop_pos = origin;
        let mut stop_line = self.backtrack(eval, origin, 0)?;
        let char_budget = cols.map(|c| {
            let visual_rows = (remaining_delta.unsigned_abs() / line_h as u64).max(1) as usize;
            visual_rows.saturating_mul(c).max(c)
        });
        let (mut start, mut backtracked_lines) =
            self.backtrack_bounded(eval, stop_pos, initial_lines, char_budget)?;
        let min_walk_budget = i64::try_from(
            delta
                .unsigned_abs()
                .saturating_mul(2)
                .saturating_add(line_h as u64),
        )
        .ok()
        .map(|h| h.max(line_h.saturating_mul(4)))
        .ok_or_else(|| failure("Scroll measurement exceeds the pixel address space"))?;
        let mut budget_height = min_walk_budget;
        let mut chunks_rev: Vec<WindowDisplaySnapshot> = Vec::new();
        let mut progress_guard = super::MeasurementProgressGuard::new();
        let mut widened_to_begv = false;

        enum BackwardPixelOutcome {
            Settled(ScrollTarget),
            Extend {
                missing: u64,
                lines: usize,
                can_chain: bool,
            },
            WidenToBegv,
            GrowBudget,
        }

        loop {
            let snapshot = self
                .pixel_rows_until(eval, start, budget_height, stop_pos)?
                .ok_or_else(|| failure("Scroll row producer disappeared"))?;
            let accessible = self.accessible(eval)?;
            let outcome = {
                let rows = snapshot_text_rows(&snapshot);
                let stamp = super::MeasurementProgressStamp::from_rows(start, &rows);
                let progress = progress_guard.observe(stamp);
                if let Some(index) = snapshot_row_index_for_pos_or_truncated_line(
                    &rows,
                    stop_pos,
                    accessible.end_lisp(),
                ) {
                    let goal = rows[index].y.saturating_add(remaining_delta);
                    if goal < rows[0].y && start > accessible.start_lisp() {
                        let missing = rows[0].y.saturating_sub(goal).max(1) as u64;
                        let preceding_end = snapshot_row_index_for_pos_or_truncated_line(
                            &rows,
                            stop_line,
                            accessible.end_lisp(),
                        )
                        .map_or(rows[index].y, |line| rows[line].y);
                        let covered = (preceding_end - rows[0].y).max(line_h).max(1) as u64;
                        let lines = missing
                            .saturating_mul(backtracked_lines.max(1) as u64)
                            .div_ceil(covered)
                            .clamp(1, 512) as usize;
                        let can_chain = rows[0].start_buffer_pos == Some(start)
                            && eval.edit.buffers.get(self.buffer).is_some_and(|buffer| {
                                is_clean_line_boundary(buffer, start, accessible)
                            });
                        BackwardPixelOutcome::Extend {
                            missing,
                            lines,
                            can_chain,
                        }
                    } else {
                        let mut target = rows.iter().rposition(|row| row.y <= goal).unwrap_or(0);
                        // GNU rounds a backwards page to the nearer boundary if
                        // it overshot by more than half a default-height row.
                        if target + 1 < rows.len()
                            && goal - rows[target].y > line_height / 2
                            && rows[target + 1].y - goal < goal - rows[target].y
                        {
                            target += 1;
                        }
                        while target > 0 && rows[target].start_buffer_pos >= Some(origin) {
                            target -= 1;
                        }
                        let scroll_target = rows[target]
                            .start_buffer_pos
                            .map(|position| {
                                ScrollTarget::from_position(position, accessible.end_lisp())
                            })
                            .ok_or_else(|| failure("Scroll row has no source position"))?;
                        BackwardPixelOutcome::Settled(scroll_target)
                    }
                } else if stamp.last_end() == Some(accessible.end_lisp())
                    || progress == super::MeasurementProgress::Stalled
                {
                    if !widened_to_begv && start > accessible.start_lisp() {
                        BackwardPixelOutcome::WidenToBegv
                    } else {
                        debug_assert!(
                            false,
                            "Backward scroll origin {:?} is outside measured source coverage (start={:?}, rows={})",
                            stop_pos,
                            start,
                            rows.len(),
                        );
                        tracing::error!(
                            "Backward scroll origin {:?} is outside measured source coverage (start={:?}, rows={}); degrading without signalling",
                            stop_pos,
                            start,
                            rows.len(),
                        );
                        let fallback = rows
                            .iter()
                            .find(|row| row.start_buffer_pos.is_some_and(|s| s >= stop_pos))
                            .or_else(|| rows.first())
                            .and_then(|row| row.start_buffer_pos)
                            .unwrap_or_else(|| {
                                stop_pos.clamp(accessible.start_lisp(), accessible.end_lisp())
                            });
                        BackwardPixelOutcome::Settled(ScrollTarget::from_position(
                            fallback,
                            accessible.end_lisp(),
                        ))
                    }
                } else {
                    BackwardPixelOutcome::GrowBudget
                }
            };
            match outcome {
                BackwardPixelOutcome::Settled(scroll_target) => {
                    chunks_rev.push(snapshot);
                    chunks_rev.reverse();
                    return Ok((scroll_target, chunks_rev));
                }
                BackwardPixelOutcome::WidenToBegv => {
                    chunks_rev.clear();
                    start = accessible.start_lisp();
                    backtracked_lines = 1;
                    widened_to_begv = true;
                    progress_guard.reset();
                    continue;
                }
                BackwardPixelOutcome::Extend {
                    missing,
                    lines,
                    can_chain,
                } => {
                    let extra_budget = cols.map(|c| lines.saturating_mul(c).max(c));
                    if can_chain {
                        // Keep this measured chunk and advance `stop_pos` to
                        // `start` so the corrective extension measures ONLY the
                        // remaining pixel deficit without re-laying out rows.
                        chunks_rev.push(snapshot);
                        stop_pos = start;
                        stop_line = start;
                        remaining_delta = -(missing as i64);
                        let (next_start, stepped) =
                            self.backtrack_bounded(eval, stop_pos, lines, extra_budget)?;
                        start = next_start;
                        backtracked_lines = stepped.max(1);
                        budget_height =
                            i64::try_from(missing.saturating_mul(2).saturating_add(line_h as u64))
                                .ok()
                                .map(|h| h.max(min_walk_budget))
                                .ok_or_else(|| {
                                    failure("Scroll measurement exceeds the pixel address space")
                                })?;
                    } else {
                        chunks_rev.clear();
                        let (next_start, stepped) =
                            self.backtrack_bounded(eval, start, lines, extra_budget)?;
                        start = next_start;
                        backtracked_lines = backtracked_lines.saturating_add(stepped);
                        budget_height = budget_height.checked_mul(2).ok_or_else(|| {
                            failure("Scroll measurement exceeds the pixel address space")
                        })?;
                    }
                    continue;
                }
                BackwardPixelOutcome::GrowBudget => {}
            }
            // The backtracked region exceeded `budget_height` (e.g. heavily
            // wrapped lines or tall images). If we backed up multiple lines,
            // halve the backtrack distance first so we measure close to one
            // page rather than doubling into a giant multi-page walk.
            if backtracked_lines > 1 {
                let half = (backtracked_lines / 2).max(1);
                let (closer, stepped) = self.backtrack_bounded(eval, stop_pos, half, None)?;
                if closer > start {
                    start = closer;
                    backtracked_lines = stepped.max(1);
                    continue;
                }
            }
            budget_height = budget_height
                .checked_mul(2)
                .ok_or_else(|| failure("Scroll measurement exceeds the pixel address space"))?;
        }
    }

    fn pixel_rows(
        &self,
        eval: &mut Context,
        start: LispCharPos1,
        height: i64,
    ) -> Result<Option<WindowDisplaySnapshot>, Flow> {
        let height = usize::try_from(height.max(1))
            .ok()
            .and_then(NonZeroUsize::new)
            .ok_or_else(|| failure("Scroll pixel extent exceeds the address space"))?;
        measurement::query_scope(
            eval,
            self.frame,
            self.window,
            self.buffer,
            crate::window::WindowLayoutQueryScope::PixelsGeometry { start, height },
        )
    }

    fn pixel_rows_until(
        &self,
        eval: &mut Context,
        start: LispCharPos1,
        height: i64,
        stop_after: LispCharPos1,
    ) -> Result<Option<WindowDisplaySnapshot>, Flow> {
        let height = usize::try_from(height.max(1))
            .ok()
            .and_then(NonZeroUsize::new)
            .ok_or_else(|| failure("Scroll pixel extent exceeds the address space"))?;
        measurement::query_scope(
            eval,
            self.frame,
            self.window,
            self.buffer,
            crate::window::WindowLayoutQueryScope::PixelsGeometryUntil {
                start,
                height,
                stop_after,
            },
        )
    }

    fn pixel_rows_with_points(
        &self,
        eval: &mut Context,
        start: LispCharPos1,
        height: i64,
    ) -> Result<Option<WindowDisplaySnapshot>, Flow> {
        let height = usize::try_from(height.max(1))
            .ok()
            .and_then(NonZeroUsize::new)
            .ok_or_else(|| failure("Scroll pixel extent exceeds the address space"))?;
        measurement::query_scope(
            eval,
            self.frame,
            self.window,
            self.buffer,
            crate::window::WindowLayoutQueryScope::Pixels { start, height },
        )
    }

    fn pixel_rows_with_points_until(
        &self,
        eval: &mut Context,
        start: LispCharPos1,
        height: i64,
        stop_after: LispCharPos1,
    ) -> Result<Option<WindowDisplaySnapshot>, Flow> {
        let height = usize::try_from(height.max(1))
            .ok()
            .and_then(NonZeroUsize::new)
            .ok_or_else(|| failure("Scroll pixel extent exceeds the address space"))?;
        measurement::query_scope(
            eval,
            self.frame,
            self.window,
            self.buffer,
            crate::window::WindowLayoutQueryScope::PixelsUntil {
                start,
                height,
                stop_after,
            },
        )
    }

    /// Measure a single row with per-character `DisplayPointSnapshot`s for
    /// `scroll-preserve-screen-position` when a `RowGeometryOnly` snapshot
    /// lacks points.
    fn single_row_with_points(
        &self,
        eval: &mut Context,
        target: TargetRowIdentity,
        viewport_anchor: LispCharPos1,
        viewport_height: i64,
        expected_line_number_cols: i64,
        accessible: AccessibleCharRange,
    ) -> Result<Option<(WindowDisplaySnapshot, DisplayRowSnapshot)>, Flow> {
        let clean = eval.edit.buffers.get(self.buffer).is_some_and(|buffer| {
            is_clean_line_boundary(buffer, target.start_buffer_pos, accessible)
        });
        let fast_snap = if clean {
            self.pixel_rows_with_points(eval, target.start_buffer_pos, 1)?
        } else {
            let line_start = self.backtrack(eval, target.start_buffer_pos, 0)?;
            // Only walk from `line_start` when it lies at or after
            // `viewport_anchor` (inside the current viewport). When
            // `line_start < viewport_anchor` (e.g. a long wrapped line starting
            // dozens of rows above the viewport), backtracking to `line_start`
            // wastes a bounded walk that misses and forces a second walk from
            // `viewport_anchor`.
            if line_start >= viewport_anchor {
                let budget = target
                    .height
                    .max(1)
                    .saturating_mul(32)
                    .max(viewport_height.max(1));
                self.pixel_rows_with_points_until(
                    eval,
                    line_start,
                    budget,
                    target.start_buffer_pos,
                )?
            } else {
                None
            }
        };
        if let Some(snap) = fast_snap
            && snap.line_number_cols == expected_line_number_cols
        {
            let rows = snapshot_text_rows(&snap);
            let mut matches = rows.iter().filter(|r| target.matches_exact(r));
            if let Some(first_match) = matches.next().cloned()
                && matches.next().is_none()
            {
                return Ok(Some((snap, first_match)));
            }
        }
        // Fallback: measure directly from the viewport anchor (`new_start` or
        // `viewport_start`), matching GNU `window_scroll_pixel_based`'s
        // `move_it_to(preserve_x, goal_y)` from `w->start` (`src/window.c:6742-6757`).
        // Bound the walk with `stop_after = target.start_buffer_pos` first so
        // wrapped lines stop right after emitting all rows at the target's
        // start position rather than laying out the rest of the viewport.
        let fallback_height = target
            .relative_top
            .saturating_add(target.height)
            .max(viewport_height)
            .max(1);
        let find_target_row = |snap: &WindowDisplaySnapshot| -> Option<DisplayRowSnapshot> {
            let rows = snapshot_text_rows(snap);
            let first_y = rows.first().map_or(0, |r| r.y);
            rows.iter()
                .find(|r| target.matches_exact(r) && r.y - first_y == target.relative_top)
                .or_else(|| rows.iter().find(|r| target.matches_exact(r)))
                .cloned()
        };
        if let Some(snap) = self.pixel_rows_with_points_until(
            eval,
            viewport_anchor,
            fallback_height,
            target.start_buffer_pos,
        )? && let Some(row) = find_target_row(&snap)
        {
            return Ok(Some((snap, row)));
        }
        let Some(snap) = self.pixel_rows_with_points(eval, viewport_anchor, fallback_height)?
        else {
            return Ok(None);
        };
        let rows = snapshot_text_rows(&snap);
        let row = find_target_row(&snap).or_else(|| {
            rows.iter()
                .find(|r| r.start_buffer_pos == Some(target.start_buffer_pos))
                .or_else(|| {
                    snapshot_row_index_for_pos_or_truncated_line(
                        &rows,
                        target.start_buffer_pos,
                        accessible.end_lisp(),
                    )
                    .map(|idx| rows.at(idx))
                })
                .cloned()
        });
        Ok(row.map(|row| (snap, row)))
    }
}

pub(crate) fn try_scroll(
    eval: &mut Context,
    argument: Option<Value>,
    direction: i64,
) -> Result<bool, Flow> {
    commit_scroll_plan(eval, |eval| plan_scroll(eval, argument, direction))
}

/// Scrolling follows the selection on each retry; recentering retains the
/// window captured when its command began, even if layout Lisp selects another.
#[derive(Clone, Copy)]
pub(super) enum MeasurementTarget {
    Selected,
    Fixed {
        frame: FrameId,
        window: WindowId,
        buffer: BufferId,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ViewportIdentity {
    frame: FrameId,
    window: WindowId,
    buffer: BufferId,
}

impl MeasurementTarget {
    fn resolve(self, eval: &Context) -> Result<Option<ViewportIdentity>, Flow> {
        match self {
            Self::Selected => {
                let Some(frame) = eval.frame_manager().selected_frame() else {
                    return Ok(None);
                };
                let Some(buffer) = frame
                    .find_window(frame.selected_window)
                    .and_then(Window::buffer_id)
                else {
                    return Ok(None);
                };
                Ok(Some(ViewportIdentity {
                    frame: frame.id,
                    window: frame.selected_window,
                    buffer,
                }))
            }
            Self::Fixed {
                frame,
                window,
                buffer,
            } => {
                if eval
                    .frame_manager()
                    .get(frame)
                    .and_then(|frame| frame.find_window(window))
                    .and_then(Window::buffer_id)
                    != Some(buffer)
                    || eval.edit.buffers.get(buffer).is_none()
                {
                    return Err(failure("Viewport window changed during measurement"));
                }
                Ok(Some(ViewportIdentity {
                    frame,
                    window,
                    buffer,
                }))
            }
        }
    }

    fn policy(self, eval: &Context, identity: ViewportIdentity) -> ScrollPolicy {
        match self {
            Self::Selected => ScrollPolicy::capture(eval),
            Self::Fixed { .. } => ScrollPolicy::capture_for_buffer(eval, identity.buffer),
        }
    }
}

fn synchronize_selected_point(eval: &mut Context) {
    if let Some(frame) = eval.frame_manager().selected_frame().map(|frame| frame.id) {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        crate::emacs_core::window_cmds::remember_selected_window_point_in_state(
            frames,
            &mut buffers,
            frame,
        );
    }
}

/// Both graphical and terminal planners cross Lisp-bearing measurement.
/// Keep one transaction boundary around the entire plan, not each query.
pub(crate) fn commit_scroll_plan<Plan: Into<ScrollPlan>>(
    eval: &mut Context,
    measure: impl FnMut(&mut Context) -> Result<Option<Plan>, Flow>,
) -> Result<bool, Flow> {
    let Some(plan) = measure_stable_plan(eval, MeasurementTarget::Selected, measure)? else {
        return Ok(false);
    };
    let plan = plan.into();
    let frame_id = plan.viewport.frame;
    let window_id = plan.viewport.window;
    let buffer_id = plan.viewport.buffer;
    plan.viewport
        .commit_with_matrix_adjustment(eval, plan.adjust_glyph_matrices)?;
    let carried = plan.carried_viewport.and_then(|mut snapshot| {
        snapshot.layout_freshness =
            eval.window_display_snapshot_freshness(frame_id, window_id, buffer_id);
        snapshot
            .layout_freshness
            .is_some()
            .then(|| Arc::new(snapshot))
    });
    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
        frame.set_scroll_carried_snapshot(window_id, carried);
    }
    eval.scroll_goal = plan.goal;
    Ok(true)
}

/// All queries contributing to a viewport decision must describe the same
/// source, point, geometry and scrolling policy, including after fontification.
pub(super) fn measure_stable_plan<Plan>(
    eval: &mut Context,
    target: MeasurementTarget,
    mut measure: impl FnMut(&mut Context) -> Result<Option<Plan>, Flow>,
) -> Result<Option<Plan>, Flow> {
    // Fontification is Lisp and may edit the source, resize a window, or
    // change its restrictions. Per-query freshness is insufficient: all
    // measurements in a plan must belong to one coherent input state.
    for _ in 0..12 {
        eval.maybe_quit()?;
        eval.sync_pending_resize_events();
        let Some(identity) = target.resolve(eval)? else {
            return Ok(None);
        };
        let ViewportIdentity {
            frame,
            window,
            buffer,
        } = identity;
        crate::window::window_markers::sync_all_frames_for_buffer(eval.frame_manager_mut(), buffer);
        synchronize_selected_point(eval);
        let before = eval.window_layout_attempt_freshness(frame, window, buffer);
        let policy = target.policy(eval, identity);
        let plan = measure(eval);
        // Only the globally selected window takes point from its buffer.
        // Other windows keep their independent marker, including a fixed
        // recenter target which its callback has just deselected.
        synchronize_selected_point(eval);
        let after = eval.window_layout_attempt_freshness(frame, window, buffer);
        if target.resolve(eval)? != Some(identity)
            || before != after
            || policy != target.policy(eval, identity)
        {
            continue;
        }
        return plan;
    }
    Err(failure("Scroll measurement did not converge"))
}
fn plan_scroll(
    eval: &mut Context,
    argument: Option<Value>,
    direction: i64,
) -> Result<Option<ScrollPlan>, Flow> {
    if !engine_for_context(eval).uses_display_rows() {
        return Ok(None);
    }
    let Some(frame) = eval.frame_manager().selected_frame() else {
        return Ok(None);
    };
    if frame.window_system.is_none() {
        return Ok(None);
    }
    let frame_id = frame.id;
    let window_id = frame.selected_window;
    let line_height = (frame.char_height as i64).max(1);
    let Some(Window::Leaf {
        buffer_id,
        window_start,
        vscroll,
        ..
    }) = frame.find_window(window_id)
    else {
        return Ok(None);
    };
    let buffer_id = *buffer_id;
    let mut start = *window_start;
    let hidden_top = -(*vscroll as i64);
    let point = eval
        .edit
        .buffers
        .get(buffer_id)
        .map(|buffer| buffer.emacs_byte_pos_to_lisp_char_pos(buffer.point_emacs_byte_pos()))
        .ok_or_else(|| failure("Scroll buffer was deleted"))?;
    let height = crate::emacs_core::window_cmds::builtin_window_body_height(
        eval,
        &[Value::make_window(window_id.0), Value::T],
    )?
    .as_fixnum()
    .unwrap_or(1)
    .max(1);
    let policy = ScrollPolicy::capture(eval);
    let amount = ScrollAmount::from_argument(argument, direction);
    let delta = amount.pixels(height, line_height, policy.context_lines);
    let measurer = RowMeasurer {
        frame: frame_id,
        window: window_id,
        buffer: buffer_id,
    };
    let accessible = measurer.accessible(eval)?;
    start = start.clamp(accessible.start_lisp(), accessible.end_lisp());
    let viewport_start = start;
    let snapshot = match fresh_current_viewport_snapshot(
        eval,
        frame_id,
        window_id,
        buffer_id,
        start,
        height + hidden_top,
        accessible.end_lisp(),
    ) {
        Some(snapshot) => snapshot,
        None => {
            let need_points_for_wrapped_start = policy.preserve != PreservePoint::KeepVisible
                && !policy.continues_scroll
                && eval
                    .edit
                    .buffers
                    .get(buffer_id)
                    .is_some_and(|buffer| !is_clean_line_boundary(buffer, start, accessible));
            let Some(snapshot) = (if need_points_for_wrapped_start {
                measurer.pixel_rows_with_points(eval, start, height + hidden_top)?
            } else {
                measurer.pixel_rows(eval, start, height + hidden_top)?
            }) else {
                return Ok(None);
            };
            Arc::new(snapshot)
        }
    };
    let rows = snapshot_text_rows(&snapshot);
    let point_index =
        snapshot_row_index_for_pos_or_truncated_line(&rows, point, accessible.end_lisp());
    let point_geometry = point_index.map(|index| {
        let row = rows.at(index);
        let top = row.y - rows[0].y - hidden_top;
        (index, top, top + row.height)
    });
    let auto_vscroll = policy.auto_vscroll;
    let next_offset = point_geometry
        .filter(|(_, top, bottom)| *top < height && *bottom > 0)
        .and_then(|(point_index, top, bottom)| {
            if auto_vscroll && delta < 0 && hidden_top > 0 && top < 0 {
                Some((hidden_top - (-top).min(-delta)).max(0))
            } else if auto_vscroll
                && delta > 0
                && bottom > height
                && (hidden_top > 0 || point_index == 0)
            {
                Some(hidden_top + (bottom - height).min(delta))
            } else {
                None
            }
        });
    if let Some(offset) = next_offset {
        return Ok(Some(ScrollPlan {
            goal: eval.scroll_goal,
            adjust_glyph_matrices: false,
            carried_viewport: None,
            viewport: WindowScrollUpdate {
                frame: frame_id,
                window: window_id,
                buffer: buffer_id,
                start,
                point,
                hidden_top_pixels: offset.min(i32::MAX as i64) as i32,
            },
        }));
    }
    if auto_vscroll
        && delta > 0
        && let Some((index, top, bottom)) = point_geometry
        && top < height
        && bottom > height
        && index > 0
    {
        // GNU first promotes a bottom-clipped point row past ordinary rows
        // above it. Do not lose point by treating that row as invisible; the
        // following command can then scroll within its pixel extent.
        return Ok(Some(ScrollPlan {
            goal: eval.scroll_goal,
            adjust_glyph_matrices: false,
            carried_viewport: None,
            viewport: WindowScrollUpdate {
                frame: frame_id,
                window: window_id,
                buffer: buffer_id,
                start: rows[index].start_buffer_pos.expect("source row"),
                point,
                hidden_top_pixels: 0,
            },
        }));
    }
    if point_geometry.is_none_or(|(_, top, bottom)| top >= height || bottom <= 0) {
        start = match measurer.pixels(eval, point, -(height / 2), line_height, &rows)? {
            ScrollTarget::Row(position) => position,
            ScrollTarget::EndOfBuffer => accessible.end_lisp(),
        };
    }
    let mut backward_prefix_snapshots: Vec<WindowDisplaySnapshot> = Vec::new();
    let new_start = match amount {
        ScrollAmount::Page(_) => {
            // A forward page normally fits inside the current measured body.
            // Use that exact geometry, including a wrapped first row's actual
            // context, instead of starting another walk at its physical line.
            let covered = (delta > 0)
                .then(|| rows.first())
                .flatten()
                .filter(|first| first.start_buffer_pos == Some(start))
                .and_then(|first| {
                    let goal = first.y.saturating_add(delta);
                    rows.iter()
                        .rev()
                        .find(|row| row.y <= goal)
                        .filter(|row| goal < row.y.saturating_add(row.height))
                        .and_then(|row| row.start_buffer_pos)
                        .filter(|target| *target > start)
                });
            match covered {
                Some(target) => ScrollTarget::from_position(target, accessible.end_lisp()),
                None if delta < 0 => {
                    let (target, prefix_chunks) =
                        measurer.pixels_backward(eval, start, delta, line_height, &rows)?;
                    if start == viewport_start {
                        backward_prefix_snapshots = prefix_chunks;
                    }
                    target
                }
                None => measurer.pixels(eval, start, delta, line_height, &rows)?,
            }
        }
        ScrollAmount::Rows(row_delta) => {
            let request = MotionRequest {
                buffer: buffer_id,
                window: Some(window_id),
                origin: start,
                rows: row_delta,
                goal_x: None,
                start_x: None,
                column_width_px: super::frame_column_width(eval, window_id),
            };
            let settled_from_snapshot = if row_delta >= 0 {
                motion_parameters(eval, request).and_then(|(params_accessible, wrap)| {
                    vertical_motion_on_rows(&snapshot, request, params_accessible, wrap).settled()
                })
            } else {
                None
            };
            let target = match settled_from_snapshot {
                Some(motion) => motion.target,
                None => {
                    let (motion, prefix) =
                        measurement::resolve_with_snapshot(eval, frame_id, window_id, request)?
                            .ok_or_else(|| failure("Scroll row producer disappeared"))?;
                    if row_delta < 0 {
                        backward_prefix_snapshots.push(prefix);
                    }
                    motion.target
                }
            };
            ScrollTarget::from_position(target, accessible.end_lisp())
        }
    };
    let new_start = match new_start {
        ScrollTarget::Row(position) => position,
        ScrollTarget::EndOfBuffer if delta <= 0 => accessible.end_lisp(),
        ScrollTarget::EndOfBuffer => {
            // GNU window.c:6543-6553 fits a partially visible final row even
            // when auto-window-vscroll is nil. Pixel queries retain that row's
            // full metrics, so reaching ZV need not discard its geometry.
            let end_rows_owned;
            let end_rows: &SnapshotTextRows<'_> = if start == viewport_start {
                &rows
            } else {
                let end_snapshot = measurer
                    .pixel_rows(eval, start, height + hidden_top)?
                    .ok_or_else(|| failure("Scroll row producer disappeared"))?;
                end_rows_owned = end_snapshot;
                return finish_eob_scroll_check(
                    eval,
                    frame_id,
                    window_id,
                    buffer_id,
                    viewport_start,
                    height,
                    hidden_top,
                    accessible.end_lisp(),
                    &snapshot_text_rows(&end_rows_owned),
                );
            };
            return finish_eob_scroll_check(
                eval,
                frame_id,
                window_id,
                buffer_id,
                viewport_start,
                height,
                hidden_top,
                accessible.end_lisp(),
                end_rows,
            );
        }
    };
    if delta < 0 && new_start == start && hidden_top == 0 {
        return Err(signal(LispCondition::BeginningOfBuffer, vec![]));
    }
    let margin = policy.margin_pixels(height, line_height);
    let goal = if policy.preserve != PreservePoint::KeepVisible {
        let reused = eval.scroll_goal.filter(|goal| {
            policy.continues_scroll
                && goal.frame == frame_id
                && goal.window == window_id
                && goal.buffer == buffer_id
        });
        match reused {
            Some(goal) => Some(goal),
            None => {
                let first_y = rows.first().map_or(0, |r| r.y);
                let point_row = point_index.and_then(|idx| {
                    let row = rows.at(idx);
                    row.start_buffer_pos
                        .map(|start| TargetRowIdentity::from_row(row, start, row.y - first_y))
                });
                let goal_x = scroll_preserve_goal_x(
                    eval,
                    &measurer,
                    frame_id,
                    buffer_id,
                    &snapshot,
                    viewport_start,
                    point,
                    point_row,
                    height.saturating_add(hidden_top),
                    accessible,
                )?;
                Some(ScrollGoal {
                    frame: frame_id,
                    window: window_id,
                    buffer: buffer_id,
                    y: point_geometry.map_or(0, |(_, top, _)| top),
                    x: goal_x,
                })
            }
        }
    } else {
        None
    };
    let (candidate_resolution, carried_viewport) =
        match resolve_candidate_point_from_spliced_snapshots(
            eval,
            frame_id,
            window_id,
            buffer_id,
            &snapshot,
            &rows,
            &backward_prefix_snapshots,
            viewport_start,
            new_start,
            hidden_top,
            height,
            margin,
            delta,
            point,
            accessible,
            policy.preserve,
            goal,
        ) {
            Some((resolution, carried)) => (resolution, carried),
            None => {
                // When preserving horizontal goal-x onto a viewport starting
                // mid-wrapped-line, a single FullPresentation walk resolves
                // `next_point` immediately and carries points forward for an
                // immediate `next-line` / `vertical-motion`, avoiding a second
                // layout pass from `new_start`.
                let measure_with_points = policy.preserve != PreservePoint::KeepVisible
                    && goal.is_some_and(|g| g.x > 0)
                    && eval.edit.buffers.get(buffer_id).is_some_and(|buffer| {
                        !is_clean_line_boundary(buffer, new_start, accessible)
                    });
                let candidate = (if measure_with_points {
                    measurer.pixel_rows_with_points(eval, new_start, height)?
                } else {
                    measurer.pixel_rows(eval, new_start, height)?
                })
                .ok_or_else(|| failure("Scroll row producer disappeared"))?;
                let candidate_rows = snapshot_text_rows(&candidate);
                let first_y = candidate_rows[0].y;
                let entries: Vec<CandidateRow<'_>> = candidate_rows
                    .iter()
                    .map(|row| CandidateRow {
                        row,
                        top: row.y - first_y,
                        snapshot: &candidate,
                    })
                    .collect();
                let resolution = select_candidate_point(
                    &entries,
                    new_start,
                    height,
                    margin,
                    delta,
                    point,
                    accessible.end_lisp(),
                    policy.preserve,
                    goal,
                );
                (resolution, Some(candidate))
            }
        };
    let carried_line_number_cols = carried_viewport
        .as_ref()
        .map_or(snapshot.line_number_cols, |snap| snap.line_number_cols);
    let next_point = match candidate_resolution {
        CandidatePointResolution::Resolved(pos) => pos,
        CandidatePointResolution::NeedsGoalXRow { target, goal_x } => {
            if goal_x <= 0 && row_start_is_plain_zero_x_stop(eval, buffer_id, target, accessible) {
                target.start_buffer_pos
            } else if let Some((row_snap, row)) = measurer.single_row_with_points(
                eval,
                target,
                new_start,
                height,
                carried_line_number_cols,
                accessible,
            )? {
                pick_stop_for_goal_x(&row_snap, &row, goal_x)
            } else {
                target.start_buffer_pos
            }
        }
    };
    Ok(Some(ScrollPlan {
        goal,
        adjust_glyph_matrices: false,
        carried_viewport,
        viewport: WindowScrollUpdate {
            frame: frame_id,
            window: window_id,
            buffer: buffer_id,
            start: new_start,
            point: next_point,
            hidden_top_pixels: 0,
        },
    }))
}

fn finish_eob_scroll_check(
    eval: &Context,
    frame_id: FrameId,
    window_id: WindowId,
    buffer_id: BufferId,
    viewport_start: LispCharPos1,
    height: i64,
    hidden_top: i64,
    accessible_end: LispCharPos1,
    end_rows: &SnapshotTextRows<'_>,
) -> Result<Option<ScrollPlan>, Flow> {
    let first = end_rows.first();
    let last_visible = first.and_then(|first| {
        end_rows
            .iter()
            .take_while(|row| row.y - first.y - hidden_top < height)
            .last()
    });
    if let Some((first, last)) = first.zip(last_visible)
        && last.reaches_accessible_end(accessible_end)
    {
        let top = last.y - first.y - hidden_top;
        let bottom = top + last.height;
        if top < height && bottom > height {
            return Ok(Some(ScrollPlan {
                goal: eval.scroll_goal,
                adjust_glyph_matrices: true,
                carried_viewport: None,
                viewport: WindowScrollUpdate {
                    frame: frame_id,
                    window: window_id,
                    buffer: buffer_id,
                    start: viewport_start,
                    // GNU continues point adjustment from its iterator
                    // at ZV after fitting the line (:6610-6674).
                    point: accessible_end,
                    hidden_top_pixels: (bottom - height).min(i32::MAX as i64) as i32,
                },
            }));
        }
    }
    Err(signal(LispCondition::EndOfBuffer, vec![]))
}

struct CandidateRow<'a> {
    row: &'a DisplayRowSnapshot,
    top: i64,
    snapshot: &'a WindowDisplaySnapshot,
}

fn fresh_current_viewport_snapshot(
    eval: &Context,
    frame_id: FrameId,
    window_id: WindowId,
    buffer_id: BufferId,
    start: LispCharPos1,
    required_height: i64,
    accessible_end: LispCharPos1,
) -> Option<Arc<WindowDisplaySnapshot>> {
    let snapshot =
        eval.fresh_viewport_or_scroll_carried_snapshot(frame_id, window_id, buffer_id)?;
    let rows = snapshot_text_rows(&snapshot);
    let first = rows.first()?;
    let last = rows.last()?;
    if first.start_buffer_pos != Some(start) {
        return None;
    }
    if rows.iter().any(|row| row.height <= 0) || !rows.has_contiguous_y() {
        return None;
    }
    let covered = last.y.saturating_add(last.height).saturating_sub(first.y);
    if covered < required_height && !last.reaches_accessible_end(accessible_end) {
        return None;
    }
    Some(snapshot)
}

pub(super) fn is_clean_line_boundary(
    buffer: &neovm_edit::buffer::Buffer,
    pos: LispCharPos1,
    accessible: AccessibleCharRange,
) -> bool {
    if pos == accessible.start_lisp() {
        return true;
    }
    let byte_pos = buffer.lisp_pos_to_emacs_byte_pos(pos);
    if buffer.char_before_emacs_byte_pos(byte_pos) != Some('\n') {
        return false;
    }
    if measurement::source_line_start(buffer, byte_pos) != byte_pos {
        return false;
    }
    // An overlay covering the preceding newline with `after-string` would emit
    // text when walking across the newline that starting display at `pos` does
    // not see. Zero-length overlays at `(pos, pos)` (such as inlay-hint
    // `before-string` overlays) start at `byte_pos`, not `byte_pos - 1`.
    static AFTER_STRING: neovm_value::intern::WellKnown =
        neovm_value::intern::WellKnown::AfterString;
    let after_string = Value::symbol(&AFTER_STRING);
    let newline = byte_pos.saturating_sub_len(neovm_edit::buffer::EmacsByteLen::new(1));
    for overlay in buffer.overlays().iter_overlays_at_emacs_byte_pos(newline) {
        if buffer
            .overlays()
            .overlay_get_named(overlay, after_string)
            .is_some_and(|value| value.is_truthy())
        {
            return false;
        }
    }
    true
}

fn decimal_digit_count(n: i64) -> i64 {
    let mut v = n.max(1);
    let mut digits = 1i64;
    while v >= 10 {
        v /= 10;
        digits += 1;
    }
    digits
}

/// GNU `maybe_produce_line_number` (`src/xdisp.c:25476-25606`):
/// line-number row wrapping and horizontal offsets depend ONLY on the gutter
/// column width (`it->lnum_width + 2`). Reuse retained rows across a scroll
/// iff the computed column width at `new_start` equals `snapshot.line_number_cols`:
/// - `display-line-numbers` nil: width is 0.
/// - `relative` or `visual` with `display-line-numbers-current-absolute` nil:
///   `max_lnum = nrows - 2`, independent of `window_start` and `point`.
/// - `visual` with `display-line-numbers-current-absolute` non-nil:
///   `max_lnum = pt_lnum + nrows - 1`; reuse only if the column width is
///   identical across the entire candidate range `[new_start .. visual_upper]`.
/// - `t` / `absolute` / `relative` with `display-line-numbers-current-absolute`
///   non-nil: `max_lnum = line_index(start) + nrows - 1`, where `line_index`
///   counts from `BEG` iff `display-line-numbers-widen` or (`absolute` and
///   `display-line-numbers-offset != 0`), else `BEGV`.
#[allow(clippy::too_many_arguments)]
pub(super) fn line_number_column_width_unchanged(
    eval: &Context,
    frame_id: FrameId,
    window_id: WindowId,
    buffer: &neovm_edit::buffer::Buffer,
    snapshot: &WindowDisplaySnapshot,
    viewport_start: LispCharPos1,
    new_start: LispCharPos1,
    visual_upper_bound: Option<LispCharPos1>,
) -> bool {
    let mode_val = eval
        .variables()
        .value_in_buffer_by_name(Some(buffer), "display-line-numbers");
    let Some(mode_val) = mode_val.filter(|v| !v.is_nil()) else {
        return snapshot.line_number_cols == 0;
    };
    if snapshot.line_number_cols <= 0 || snapshot.line_number_row_capacity <= 0 {
        return false;
    }
    let is_relative = mode_val == Value::symbol("relative");
    let is_visual = mode_val == Value::symbol("visual");
    let is_absolute = !is_relative && !is_visual;
    let current_absolute = eval
        .variables()
        .value_in_buffer_by_name(Some(buffer), "display-line-numbers-current-absolute")
        .is_none_or(|v| !v.is_nil());
    if (is_relative || is_visual) && !current_absolute {
        return true;
    }
    let widen = eval
        .variables()
        .value_in_buffer_by_name(Some(buffer), "display-line-numbers-widen")
        .is_some_and(|v| !v.is_nil());
    let offset = eval
        .variables()
        .value_in_buffer_by_name(Some(buffer), "display-line-numbers-offset")
        .and_then(|v| v.as_fixnum())
        .unwrap_or(0);
    let min_width = eval
        .variables()
        .value_in_buffer_by_name(Some(buffer), "display-line-numbers-width")
        .and_then(|v| v.as_fixnum())
        .filter(|w| *w >= 0);
    let canonical_columns = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| {
            let char_w = frame.char_width.max(1.0);
            frame
                .find_window(window_id)
                .map(|w| (w.bounds().width / char_w).floor().max(0.0) as i64)
        })
        .unwrap_or(80);
    let minimum = min_width
        .map(|w| w.clamp(1, canonical_columns.saturating_sub(7).max(1)))
        .unwrap_or(0);
    let count_begin = if widen || (is_absolute && offset != 0) {
        neovm_edit::buffer::EmacsBytePos::ZERO
    } else {
        buffer.accessible_emacs_byte_region().start()
    };
    let nrows = snapshot.line_number_row_capacity.max(1);
    let cols_at = |pos: LispCharPos1| -> i64 {
        let byte = buffer.lisp_pos_to_emacs_byte_pos(pos);
        let index = if byte > count_begin {
            buffer.count_newlines_emacs_byte(count_begin, byte) as i64
        } else {
            0
        };
        let max_num = index.saturating_add(nrows).saturating_sub(1).max(1);
        decimal_digit_count(max_num).max(minimum).saturating_add(2)
    };
    if is_visual {
        let Some(upper) = visual_upper_bound else {
            return false;
        };
        return cols_at(new_start) == snapshot.line_number_cols
            && cols_at(upper) == snapshot.line_number_cols;
    }
    cols_at(viewport_start) == snapshot.line_number_cols
        && cols_at(new_start) == snapshot.line_number_cols
}

#[allow(clippy::too_many_arguments)]
fn can_reuse_snapshot_rows_across_start(
    eval: &Context,
    frame_id: FrameId,
    window_id: WindowId,
    buffer_id: BufferId,
    snapshot: &WindowDisplaySnapshot,
    rows: &SnapshotTextRows<'_>,
    viewport_start: LispCharPos1,
    new_start: LispCharPos1,
    visual_upper_bound: Option<LispCharPos1>,
) -> bool {
    let Some(buffer) = eval.edit.buffers.get(buffer_id) else {
        return false;
    };
    if !line_number_column_width_unchanged(
        eval,
        frame_id,
        window_id,
        buffer,
        snapshot,
        viewport_start,
        new_start,
        visual_upper_bound,
    ) {
        return false;
    }
    if eval
        .variables()
        .value_in_buffer_by_name(Some(buffer), "selective-display")
        .is_some_and(|value| !value.is_nil() && value.as_fixnum() != Some(0))
    {
        return false;
    }
    let Some(first) = rows.first() else {
        return false;
    };
    first.start_buffer_pos == Some(viewport_start)
        && rows.iter().all(|row| row.height > 0)
        && rows.has_contiguous_y()
}

pub(super) fn build_spliced_carried_snapshot<'a>(
    window_id: WindowId,
    base: &WindowDisplaySnapshot,
    rows: impl IntoIterator<Item = (&'a WindowDisplaySnapshot, &'a DisplayRowSnapshot, i64)>,
) -> WindowDisplaySnapshot {
    let mut spliced_rows = Vec::new();
    let mut spliced_body_rows = Vec::new();
    let mut spliced_points = Vec::new();
    let mut spliced_strings: Vec<neovm_value::tagged::transport::SharedRoot> = Vec::new();
    let mut spliced_string_glyphs: Vec<crate::window::PresentedDisplayStringGlyph> = Vec::new();
    let mut string_index_remap: std::collections::HashMap<(usize, u32), u32> =
        std::collections::HashMap::new();
    let mut last_eob_motion = base.eob_overlay_motion;
    let mut content_kind = base.content_kind;
    let mut combined_display_when: Option<crate::window::SnapshotDisplayWhenStatus> = None;
    let mut full_points_start: Option<i64> = None;
    let plain_top_chrome = base.header_line_height == 0 && base.tab_line_height == 0;
    let preserve_regions = base.regions_materialized && plain_top_chrome;
    for (idx, (source_snap, row, top)) in rows.into_iter().enumerate() {
        let new_row_idx = idx as i64;
        let dy = top.saturating_sub(row.y);
        let mut cloned_row = row.clone();
        cloned_row.row = new_row_idx;
        cloned_row.y = top;
        spliced_rows.push(cloned_row);
        if preserve_regions {
            spliced_body_rows.push(crate::window::PresentedBodyRowSnapshot {
                output_row: new_row_idx,
                body_row: new_row_idx,
                body_y: top,
            });
        }
        content_kind = content_kind.combine_for_splice(source_snap.content_kind);
        combined_display_when = Some(match combined_display_when {
            Some(prev) => prev.combine_for_splice(source_snap.display_when_status),
            None => source_snap.display_when_status,
        });
        if source_snap.row_has_points(row.row) {
            if full_points_start.is_none() {
                full_points_start = Some(new_row_idx);
            }
            for mut pt in source_snap.iter_row_points(row.row) {
                pt.row = new_row_idx;
                pt.y = pt.y.saturating_add(dy);
                spliced_points.push(pt);
            }
            if !source_snap.display_strings.is_empty() {
                let glyphs = source_snap.display_strings.glyphs();
                let start = glyphs.partition_point(|g| g.row < row.row);
                let source_key = source_snap as *const WindowDisplaySnapshot as usize;
                let source_strings = source_snap.display_strings.strings();
                for glyph in &glyphs[start..] {
                    if glyph.row != row.row {
                        break;
                    }
                    let new_string_index = if let Some(&mapped) =
                        string_index_remap.get(&(source_key, glyph.string_index))
                    {
                        mapped
                    } else if let Some(root) = source_strings.get(glyph.string_index as usize)
                        && let Ok(mapped) = u32::try_from(spliced_strings.len())
                    {
                        spliced_strings.push(root.clone());
                        string_index_remap.insert((source_key, glyph.string_index), mapped);
                        mapped
                    } else {
                        continue;
                    };
                    spliced_string_glyphs.push(crate::window::PresentedDisplayStringGlyph {
                        row: new_row_idx,
                        x: glyph.x,
                        col: glyph.col,
                        buffer_pos: glyph.buffer_pos,
                        string_index: new_string_index,
                        charpos: glyph.charpos,
                    });
                }
            }
        } else {
            // Only a contiguous suffix of rows with complete points can be
            // indexed via `full_points_from_row`.
            full_points_start = None;
            spliced_points.clear();
            spliced_strings.clear();
            spliced_string_glyphs.clear();
            string_index_remap.clear();
        }
        last_eob_motion = source_snap.eob_overlay_motion;
    }
    let full_points_from_row = if content_kind.has_points() {
        spliced_points.sort_by_key(|pt| pt.buffer_pos);
        None
    } else if full_points_start.is_some() {
        spliced_points.sort_by_key(|pt| pt.buffer_pos);
        full_points_start
    } else {
        spliced_points.clear();
        spliced_string_glyphs.clear();
        None
    };
    let display_strings = if spliced_string_glyphs.is_empty() {
        crate::window::PresentedWindowDisplayStrings::default()
    } else {
        crate::window::PresentedWindowDisplayStrings::new(spliced_strings, spliced_string_glyphs)
    };
    WindowDisplaySnapshot {
        window_id,
        content_kind,
        cell_origin: base.cell_origin,
        regions: if preserve_regions {
            base.regions
        } else {
            crate::window::PresentedWindowRegions::default()
        },
        regions_materialized: preserve_regions,
        body_rows: spliced_body_rows,
        text_area_left_offset: base.text_area_left_offset,
        mode_line_height: if preserve_regions {
            base.mode_line_height
        } else {
            0
        },
        header_line_height: if preserve_regions {
            base.header_line_height
        } else {
            0
        },
        tab_line_height: if preserve_regions {
            base.tab_line_height
        } else {
            0
        },
        points: spliced_points,
        rows: spliced_rows,
        eob_overlay_motion: last_eob_motion,
        trailing_newline_ascent: base.trailing_newline_ascent,
        line_number_cols: base.line_number_cols,
        line_number_row_capacity: base.line_number_row_capacity,
        buffer_modiff: base.buffer_modiff,
        display_when_status: combined_display_when.unwrap_or_default(),
        display_strings,
        full_points_from_row,
        ..WindowDisplaySnapshot::default()
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct TargetRowIdentity {
    pub(super) start_buffer_pos: LispCharPos1,
    pub(super) end_buffer_pos: Option<LispCharPos1>,
    pub(super) end_source: crate::window::DisplayRowEndSource,
    pub(super) relative_top: i64,
    pub(super) height: i64,
}

impl TargetRowIdentity {
    pub(super) fn from_row(
        row: &DisplayRowSnapshot,
        start_buffer_pos: LispCharPos1,
        relative_top: i64,
    ) -> Self {
        Self {
            start_buffer_pos,
            end_buffer_pos: row.end_buffer_pos,
            end_source: row.end_source,
            relative_top: relative_top.max(0),
            height: row.height.max(1),
        }
    }

    pub(super) fn matches_exact(&self, row: &DisplayRowSnapshot) -> bool {
        row.start_buffer_pos == Some(self.start_buffer_pos)
            && row.end_buffer_pos == self.end_buffer_pos
            && row.end_source == self.end_source
    }
}

enum CandidatePointResolution {
    Resolved(LispCharPos1),
    NeedsGoalXRow {
        target: TargetRowIdentity,
        goal_x: i64,
    },
}

/// Returns `true` when `target.start_buffer_pos` is provably the unique
/// largest buffer position at `x <= 0` on its row, so a `goal_x <= 0` scroll
/// does not need an extra 1-row `FullPresentation` point lookup.
///
/// Any `invisible`, `display`, `composition`, `before-string`, `after-string`,
/// non-ASCII/control character, `selective-display`, display-table override,
/// or non-buffer row end returns `false` and falls through to
/// `single_row_with_points` + `pick_stop_for_goal_x`.
fn row_start_is_plain_zero_x_stop(
    eval: &Context,
    buffer_id: BufferId,
    target: TargetRowIdentity,
    accessible: AccessibleCharRange,
) -> bool {
    if !target.end_source.is_buffer() {
        return false;
    }
    let Some(buffer) = eval.edit.buffers.get(buffer_id) else {
        return false;
    };
    if target.start_buffer_pos >= accessible.end_lisp() {
        return true;
    }
    let vars = eval.variables();
    for var_name in [
        "buffer-display-table",
        "standard-display-table",
        "selective-display",
    ] {
        if vars
            .value_in_buffer_by_name(Some(buffer), var_name)
            .is_some_and(|v| v.is_truthy())
        {
            return false;
        }
    }
    let byte_pos = buffer.lisp_pos_to_emacs_byte_pos(target.start_buffer_pos);
    let Some(ch) = buffer.char_after_emacs_byte_pos(byte_pos) else {
        return false;
    };
    let is_plain_ascii = ch == '\n' || (ch.is_ascii() && (0x20..0x7f).contains(&(ch as u8)));
    if !is_plain_ascii {
        return false;
    }
    static DISPLAY: neovm_value::intern::WellKnown = neovm_value::intern::WellKnown::Display;
    static INVISIBLE: neovm_value::intern::WellKnown = neovm_value::intern::WellKnown::Invisible;
    static COMPOSITION: neovm_value::intern::WellKnown =
        neovm_value::intern::WellKnown::Composition;
    static BEFORE_STRING: neovm_value::intern::WellKnown =
        neovm_value::intern::WellKnown::BeforeString;
    static AFTER_STRING: neovm_value::intern::WellKnown =
        neovm_value::intern::WellKnown::AfterString;
    let text_props = [
        Value::symbol(&DISPLAY),
        Value::symbol(&INVISIBLE),
        Value::symbol(&COMPOSITION),
    ];
    for property in text_props {
        if buffer
            .text_props_get_property_at_emacs_byte_pos(byte_pos, property)
            .is_some_and(|value| value.is_truthy())
        {
            return false;
        }
    }
    let overlay_props = [
        Value::symbol(&DISPLAY),
        Value::symbol(&INVISIBLE),
        Value::symbol(&BEFORE_STRING),
        Value::symbol(&AFTER_STRING),
    ];
    for overlay in buffer.overlays().iter_overlays_at_emacs_byte_pos(byte_pos) {
        for property in overlay_props {
            if buffer
                .overlays()
                .overlay_get_named(overlay, property)
                .is_some_and(|value| value.is_truthy())
            {
                return false;
            }
        }
    }
    true
}

fn resolve_goal_x_candidate(
    snapshot: &WindowDisplaySnapshot,
    row: &DisplayRowSnapshot,
    relative_top: i64,
    goal_x: i64,
) -> CandidatePointResolution {
    if snapshot.content_kind.has_points() {
        return CandidatePointResolution::Resolved(pick_stop_for_goal_x(snapshot, row, goal_x));
    }
    let Some(row_start) = row.start_buffer_pos else {
        return CandidatePointResolution::Resolved(pick_stop_for_goal_x(snapshot, row, goal_x));
    };
    CandidatePointResolution::NeedsGoalXRow {
        target: TargetRowIdentity::from_row(row, row_start, relative_top),
        goal_x,
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_candidate_point_from_spliced_snapshots(
    eval: &Context,
    frame_id: FrameId,
    window_id: WindowId,
    buffer_id: BufferId,
    snapshot: &WindowDisplaySnapshot,
    rows: &SnapshotTextRows<'_>,
    backward_prefix: &[WindowDisplaySnapshot],
    viewport_start: LispCharPos1,
    new_start: LispCharPos1,
    hidden_top: i64,
    height: i64,
    margin: i64,
    delta: i64,
    point: LispCharPos1,
    accessible: AccessibleCharRange,
    preserve: PreservePoint,
    goal: Option<ScrollGoal>,
) -> Option<(CandidatePointResolution, Option<WindowDisplaySnapshot>)> {
    let visual_upper_bound = if new_start < viewport_start {
        rows.last()
            .and_then(DisplayRowSnapshot::effective_end_buffer_pos)
    } else {
        rows.last()
            .and_then(DisplayRowSnapshot::effective_end_buffer_pos)
            .filter(|end| *end == accessible.end_lisp())
    };
    if !can_reuse_snapshot_rows_across_start(
        eval,
        frame_id,
        window_id,
        buffer_id,
        snapshot,
        rows,
        viewport_start,
        new_start,
        visual_upper_bound,
    ) {
        return None;
    }
    let buffer = eval.edit.buffers.get(buffer_id)?;

    // Case 0: zero-displacement scroll with no vscroll offset.
    if new_start == viewport_start && hidden_top == 0 {
        let base_y = rows[0].y;
        let entries: Vec<CandidateRow<'_>> = rows
            .iter()
            .filter_map(|row| {
                let top = row.y - base_y;
                (top < height).then_some(CandidateRow { row, top, snapshot })
            })
            .collect();
        let last = entries.last()?;
        if last.top + last.row.height < height
            && !last.row.reaches_accessible_end(accessible.end_lisp())
        {
            return None;
        }
        return Some((
            select_candidate_point(
                &entries,
                new_start,
                height,
                margin,
                delta,
                point,
                accessible.end_lisp(),
                preserve,
                goal,
            ),
            None,
        ));
    }

    // Case 1: forward scroll whose new_start lands on a clean line boundary
    // already present in the current viewport snapshot.
    if new_start > viewport_start {
        let start_idx = rows
            .iter()
            .position(|row| row.start_buffer_pos == Some(new_start))?;
        if !is_clean_line_boundary(buffer, new_start, accessible) {
            return None;
        }
        let base_y = rows[start_idx].y;
        let reused_rows: Vec<&DisplayRowSnapshot> = rows
            .slice(start_idx..)
            .iter()
            .take_while(|row| row.y - base_y < height)
            .collect();
        let last_reused = *reused_rows.last()?;
        let covered_bottom = (last_reused.y - base_y).saturating_add(last_reused.height);
        let complete =
            covered_bottom >= height || last_reused.reaches_accessible_end(accessible.end_lisp());
        let entries: Vec<CandidateRow<'_>> = reused_rows
            .iter()
            .map(|row| CandidateRow {
                row,
                top: row.y - base_y,
                snapshot,
            })
            .collect();
        if complete {
            let carried = build_spliced_carried_snapshot(
                window_id,
                snapshot,
                entries.iter().map(|e| (e.snapshot, e.row, e.top)),
            );
            return Some((
                select_candidate_point(
                    &entries,
                    new_start,
                    height,
                    margin,
                    delta,
                    point,
                    accessible.end_lisp(),
                    preserve,
                    goal,
                ),
                Some(carried),
            ));
        }

        // Partial coverage at the bottom (the newly exposed row(s) start at
        // `covered_bottom`). If point and/or goal are strictly determined by
        // the already-measured prefix `reused_rows`, we do not need to lay out
        // the entire window again.
        let mut known_visible = entries
            .iter()
            .filter(|entry| entry.top >= margin && entry.top + entry.row.height <= height - margin);
        let first_visible = known_visible.next();
        let point_idx = snapshot_row_index_for_pos_or_truncated_line_ref(
            SnapshotTextRowsRef::Owned(&reused_rows),
            point,
            accessible.end_lisp(),
        );
        let point_in_known_visible = point_idx.is_some_and(|idx| {
            let entry = &entries[idx];
            entry.top >= margin && entry.top + entry.row.height <= height - margin
        });
        let carried_prefix = (!entries.is_empty()).then(|| {
            build_spliced_carried_snapshot(
                window_id,
                snapshot,
                entries.iter().map(|e| (e.snapshot, e.row, e.top)),
            )
        });
        if point_in_known_visible && preserve != PreservePoint::Always {
            return Some((CandidatePointResolution::Resolved(point), carried_prefix));
        }
        // Only decide without measuring the newly exposed bottom strip when
        // `point` cannot possibly land inside that unmeasured strip.
        let point_definitely_resolved =
            preserve == PreservePoint::Always || point < new_start || point_idx.is_some();
        if !point_definitely_resolved {
            return None;
        }
        let first = first_visible?;
        if let Some(goal) = goal {
            let goal_y = goal.y.clamp(margin, (height - margin - 1).max(margin));
            if goal_y >= covered_bottom {
                return None;
            }
            let target = entries
                .iter()
                .rfind(|entry| {
                    entry.top >= margin
                        && entry.top + entry.row.height <= height - margin
                        && entry.top <= goal_y
                })
                .unwrap_or(first);
            return Some((
                resolve_goal_x_candidate(target.snapshot, target.row, target.top, goal.x),
                carried_prefix,
            ));
        }
        if point < new_start || delta >= 0 {
            return first
                .row
                .start_buffer_pos
                .map(|pos| (CandidatePointResolution::Resolved(pos), carried_prefix));
        }
        return None;
    }

    // Case 2: backward scroll with measured prefix snapshot chunk(s) covering
    // `[new_start .. viewport_start]`. Splice the newly exposed top rows with
    // the shifted current-viewport rows.
    if backward_prefix.is_empty() {
        return None;
    }
    if !is_clean_line_boundary(buffer, viewport_start, accessible) {
        return None;
    }
    let chunk_rows_list: Vec<SnapshotTextRows<'_>> =
        backward_prefix.iter().map(snapshot_text_rows).collect();
    if backward_prefix
        .iter()
        .any(|chunk| chunk.line_number_cols != snapshot.line_number_cols)
    {
        return None;
    }
    let mut entries = Vec::with_capacity(
        chunk_rows_list
            .iter()
            .map(SnapshotTextRows::len)
            .sum::<usize>()
            + rows.len(),
    );
    let mut exposed_height: i64 = 0;
    let mut found_new_start = false;
    for (ci, (chunk, prefix_rows)) in backward_prefix
        .iter()
        .zip(chunk_rows_list.iter())
        .enumerate()
    {
        let next_sync_row = if let Some(next_rows) = chunk_rows_list.get(ci + 1) {
            next_rows.first()?
        } else {
            rows.at(0)
        };
        let sync_start = next_sync_row.start_buffer_pos?;
        let p0 = if !found_new_start {
            // If `new_start` rounded up to `sync_start` (row 0 of the next
            // chunk), skip this prefix chunk and start splicing at the next.
            if sync_start == new_start {
                continue;
            }
            let Some(pos) = prefix_rows
                .iter()
                .position(|row| row.start_buffer_pos == Some(new_start))
            else {
                continue;
            };
            found_new_start = true;
            pos
        } else {
            0
        };
        let p1 = prefix_rows
            .slice(p0 + 1..)
            .iter()
            .position(|row| row.start_buffer_pos == Some(sync_start))
            .map(|offset| p0 + 1 + offset)?;
        let prefix_slice = prefix_rows.slice(p0..=p1);
        if prefix_slice.iter().any(|row| row.height <= 0) || !prefix_slice.has_contiguous_y() {
            return None;
        }
        // Verify the synchronization row matches row 0 of the following chunk
        // (or the retained viewport snapshot) structurally before splicing.
        let sync_row = prefix_rows.at(p1);
        if sync_row.end_buffer_pos != next_sync_row.end_buffer_pos
            || sync_row.height != next_sync_row.height
            || sync_row.end_source != next_sync_row.end_source
        {
            return None;
        }
        let chunk_base_y = prefix_rows[p0].y;
        for row in prefix_rows.slice(p0..p1).iter() {
            let top = exposed_height.saturating_add(row.y - chunk_base_y);
            if top >= height {
                break;
            }
            entries.push(CandidateRow {
                row,
                top,
                snapshot: chunk,
            });
        }
        exposed_height = exposed_height.saturating_add(sync_row.y.saturating_sub(chunk_base_y));
    }
    if !found_new_start {
        return None;
    }
    let current_base_y = rows[0].y;
    let mut lookahead_rows = Vec::new();
    for row in rows.iter() {
        let top = exposed_height.saturating_add(row.y - current_base_y);
        if top < height {
            entries.push(CandidateRow { row, top, snapshot });
        } else if lookahead_rows.len() < 2 {
            lookahead_rows.push(CandidateRow { row, top, snapshot });
        } else {
            break;
        }
    }
    let last = entries.last()?;
    if last.top + last.row.height < height
        && !last.row.reaches_accessible_end(accessible.end_lisp())
    {
        return None;
    }
    let carried = build_spliced_carried_snapshot(
        window_id,
        snapshot,
        entries
            .iter()
            .chain(lookahead_rows.iter())
            .map(|e| (e.snapshot, e.row, e.top)),
    );
    Some((
        select_candidate_point(
            &entries,
            new_start,
            height,
            margin,
            delta,
            point,
            accessible.end_lisp(),
            preserve,
            goal,
        ),
        Some(carried),
    ))
}

#[allow(clippy::too_many_arguments)]
fn scroll_preserve_goal_x(
    eval: &mut Context,
    measurer: &RowMeasurer,
    frame_id: FrameId,
    buffer_id: BufferId,
    snapshot: &WindowDisplaySnapshot,
    viewport_start: LispCharPos1,
    point: LispCharPos1,
    point_row: Option<TargetRowIdentity>,
    viewport_height: i64,
    accessible: AccessibleCharRange,
) -> Result<i64, Flow> {
    let accessible_start = accessible.start_lisp();
    if let Some(buffer) = eval.edit.buffers.get(buffer_id) {
        let point_byte = buffer.lisp_pos_to_emacs_byte_pos(point);
        let at_physical_line_start = point <= accessible_start
            || buffer.char_before_emacs_byte_pos(point_byte) == Some('\n');
        // GNU `window_scroll_pixel_based` (`src/window.c:6448-6452`) captures
        // `preserve_x` via `start_display(&it, w, start); move_it_to(&it, PT, -1,
        // -1, -1, MOVE_TO_POS)`. When `PT > start` and `PT` starts a physical line,
        // `move_it_to` (`src/xdisp.c:11092-11103`) exits before entering
        // `move_it_in_display_line_to`, so `current_x == 0` regardless of any
        // `before-string`, `line-prefix`, `display-line-numbers`, or `display`
        // property at `PT`.
        if point > viewport_start && at_physical_line_start {
            return Ok(0);
        }
    }
    let single_row_snapshot;
    let source_snapshot = if snapshot.content_kind.has_points() {
        snapshot
    } else if let Some(target) = point_row
        && let Some((snap, _)) = measurer.single_row_with_points(
            eval,
            target,
            viewport_start,
            viewport_height,
            snapshot.line_number_cols,
            accessible,
        )?
    {
        single_row_snapshot = snap;
        &single_row_snapshot
    } else if let Some(snap) =
        measurer.pixel_rows_with_points(eval, viewport_start, viewport_height)?
    {
        single_row_snapshot = snap;
        &single_row_snapshot
    } else {
        return Ok(0);
    };
    Ok(scroll_preserve_goal_x_from_snapshot(
        eval,
        frame_id,
        buffer_id,
        source_snapshot,
        viewport_start,
        point,
        accessible_start,
    ))
}

fn scroll_preserve_goal_x_from_snapshot(
    eval: &Context,
    frame_id: FrameId,
    buffer_id: BufferId,
    snapshot: &WindowDisplaySnapshot,
    viewport_start: LispCharPos1,
    point: LispCharPos1,
    accessible_start: LispCharPos1,
) -> i64 {
    let Some(stop) = snapshot
        .point_for_buffer_pos(point)
        .filter(|stop| stop.role.is_position())
    else {
        return 0;
    };
    let Some(buffer) = eval.edit.buffers.get(buffer_id) else {
        return stop.x;
    };
    let point_byte = buffer.lisp_pos_to_emacs_byte_pos(point);
    let at_physical_line_start =
        point <= accessible_start || buffer.char_before_emacs_byte_pos(point_byte) == Some('\n');
    if point > viewport_start && at_physical_line_start {
        return 0;
    }
    let has_replacing_display = super::super::text_measurement::position_has_replacing_display(
        eval,
        frame_id,
        buffer_id,
        point,
        point_byte.get(),
    );
    // When `PT == start`, `start_display` -> `init_iterator` enters overlay
    // `before-string`s and replacing `display` properties at `PT`, but does not
    // run `handle_line_prefix` or `maybe_produce_line_number`.
    if point == viewport_start && !has_replacing_display {
        let has_overlay_string_at_point = snapshot.iter_row_points(stop.row).any(|p| {
            p.buffer_pos == point && p.role == crate::window::DisplayPointRole::OverlayString
        });
        if !has_overlay_string_at_point {
            return 0;
        }
    }
    // Inside `move_it_in_display_line_to` (`src/xdisp.c:10163-10226`),
    // `BUFFER_POS_REACHED_P` stays false while walking a replacing `display`
    // string/image/stretch, so `move_it_to` exits at its right edge.
    if has_replacing_display {
        return snapshot
            .iter_row_points(stop.row)
            .filter(|p| p.buffer_pos == point && p.role.is_position())
            .map(|p| p.x.saturating_add(p.width.max(0)))
            .max()
            .unwrap_or(stop.x);
    }
    stop.x
}

fn pick_stop_for_goal_x(
    snapshot: &WindowDisplaySnapshot,
    row: &DisplayRowSnapshot,
    goal_x: i64,
) -> LispCharPos1 {
    row_goal_stops(snapshot, row, LineWrap::Truncate)
        .max_by_key(|stop| {
            let x = stop.x.px();
            (x <= goal_x, if x <= goal_x { x } else { -x }, stop.pos)
        })
        .map_or_else(
            || row.start_buffer_pos.expect("source row"),
            |stop| stop.pos,
        )
}

#[allow(clippy::too_many_arguments)]
fn select_candidate_point(
    entries: &[CandidateRow<'_>],
    new_start: LispCharPos1,
    height: i64,
    margin: i64,
    delta: i64,
    point: LispCharPos1,
    accessible_end: LispCharPos1,
    preserve: PreservePoint,
    goal: Option<ScrollGoal>,
) -> CandidatePointResolution {
    // A backwards scroll must not leave point on a partially visible bottom
    // row. A row taller than the entire body is the unavoidable exception.
    let mut visible = entries.iter().enumerate().filter(|(_, entry)| {
        entry.top >= margin && entry.top + entry.row.height <= height - margin
    });
    let first_idx = visible.next().map_or(0, |(idx, _)| idx);
    let last_idx = visible.next_back().map_or(first_idx, |(idx, _)| idx);
    let raw_rows: Vec<&DisplayRowSnapshot> = entries.iter().map(|entry| entry.row).collect();
    // The same rule again: a point past the right margin sits on the truncated
    // row, which is visible, so the new viewport can keep it.
    let point_stays_visible = snapshot_row_index_for_pos_or_truncated_line_ref(
        SnapshotTextRowsRef::Owned(&raw_rows),
        point,
        accessible_end,
    )
    .is_some_and(|index| index >= first_idx && index <= last_idx);
    if point_stays_visible && preserve != PreservePoint::Always {
        CandidatePointResolution::Resolved(point)
    } else if let Some(goal) = goal {
        let goal_y = goal.y.clamp(margin, (height - margin - 1).max(margin));
        let target = entries[first_idx..=last_idx]
            .iter()
            .rfind(|entry| entry.top <= goal_y)
            .unwrap_or(&entries[first_idx]);
        resolve_goal_x_candidate(target.snapshot, target.row, target.top, goal.x)
    } else if point < new_start || delta >= 0 {
        CandidatePointResolution::Resolved(
            entries[first_idx].row.start_buffer_pos.expect("source row"),
        )
    } else {
        CandidatePointResolution::Resolved(
            entries[last_idx].row.start_buffer_pos.expect("source row"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::ScrollAmount;
    use neovm_value::value::Value;

    #[test]
    fn scroll_amount_from_argument_matches_gnu_prefix_numeric_value() {
        let _eval = crate::test_utils::unit_context();
        assert_eq!(ScrollAmount::from_argument(None, 1), ScrollAmount::Page(1));
        assert_eq!(
            ScrollAmount::from_argument(Some(Value::NIL), 1),
            ScrollAmount::Page(1)
        );
        assert_eq!(
            ScrollAmount::from_argument(Some(Value::symbol("-")), 1),
            ScrollAmount::Page(-1)
        );
        assert_eq!(
            ScrollAmount::from_argument(Some(Value::symbol("-")), -1),
            ScrollAmount::Page(1)
        );
        let uninterned_minus = Value::from_sym_id(neovm_value::intern::make_uninterned_symbol("-"));
        assert_eq!(
            ScrollAmount::from_argument(Some(uninterned_minus), 1),
            ScrollAmount::Rows(1)
        );
        assert_eq!(
            ScrollAmount::from_argument(Some(Value::list(vec![Value::fixnum(4)])), 1),
            ScrollAmount::Rows(4)
        );
        assert_eq!(
            ScrollAmount::from_argument(Some(Value::list(vec![Value::fixnum(16)])), -1),
            ScrollAmount::Rows(-16)
        );
        assert_eq!(
            ScrollAmount::from_argument(Some(Value::list(vec![Value::fixnum(-4)])), 1),
            ScrollAmount::Rows(-4)
        );
        assert_eq!(
            ScrollAmount::from_argument(Some(Value::fixnum(-4)), -1),
            ScrollAmount::Rows(4)
        );
        assert_eq!(
            ScrollAmount::from_argument(Some(Value::list(vec![Value::symbol("foo")])), 1),
            ScrollAmount::Rows(1)
        );
    }

    #[test]
    fn build_spliced_carried_snapshot_preserves_regions_and_remaps_display_strings() {
        let eval = crate::test_utils::unit_context();
        let hint_a = Value::string(": HintA");
        let hint_b = Value::string(": HintB");
        let shared = unsafe { eval.share_values(&[hint_a, hint_b]) }.expect("share strings");
        let wid = crate::window::WindowId(42);
        let row_a = crate::window::DisplayRowSnapshot {
            row: 2,
            y: 34,
            height: 17,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: 80,
            end_col: 10,
            start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(10)),
            end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(20)),
            end_source: crate::window::DisplayRowEndSource::Buffer,
            leading_skip: crate::window::DisplayRowLeadingSkip::None,
            scrolled_start: None,
            truncated_end_buffer_pos: None,
            fringe: Default::default(),
        };
        let row_b = crate::window::DisplayRowSnapshot {
            row: 0,
            y: 0,
            height: 17,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: 80,
            end_col: 10,
            start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(21)),
            end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(30)),
            end_source: crate::window::DisplayRowEndSource::Buffer,
            leading_skip: crate::window::DisplayRowLeadingSkip::None,
            scrolled_start: None,
            truncated_end_buffer_pos: None,
            fringe: Default::default(),
        };
        let pt_a = crate::window::DisplayPointSnapshot {
            role: crate::window::DisplayPointRole::OverlayString,
            buffer_pos: neovm_edit::buffer::LispCharPos1::new(15),
            x: 40,
            y: 34,
            width: 8,
            height: 17,
            row: 2,
            col: 5,
        };
        let pt_b = crate::window::DisplayPointSnapshot {
            role: crate::window::DisplayPointRole::OverlayString,
            buffer_pos: neovm_edit::buffer::LispCharPos1::new(25),
            x: 24,
            y: 0,
            width: 8,
            height: 17,
            row: 0,
            col: 3,
        };
        let snap_a = crate::window::WindowDisplaySnapshot {
            window_id: wid,
            regions_materialized: true,
            points: vec![pt_a],
            rows: vec![row_a.clone()],
            display_strings: crate::window::PresentedWindowDisplayStrings::new(
                vec![shared[0].clone()],
                vec![crate::window::PresentedDisplayStringGlyph {
                    row: 2,
                    x: 40,
                    col: 5,
                    buffer_pos: neovm_edit::buffer::LispCharPos1::new(15),
                    string_index: 0,
                    charpos: 2,
                }],
            ),
            ..crate::window::WindowDisplaySnapshot::default()
        };
        let snap_b = crate::window::WindowDisplaySnapshot {
            window_id: wid,
            regions_materialized: true,
            points: vec![pt_b],
            rows: vec![row_b.clone()],
            display_strings: crate::window::PresentedWindowDisplayStrings::new(
                vec![shared[1].clone()],
                vec![crate::window::PresentedDisplayStringGlyph {
                    row: 0,
                    x: 24,
                    col: 3,
                    buffer_pos: neovm_edit::buffer::LispCharPos1::new(25),
                    string_index: 0,
                    charpos: 4,
                }],
            ),
            ..crate::window::WindowDisplaySnapshot::default()
        };

        let spliced = super::build_spliced_carried_snapshot(
            wid,
            &snap_a,
            [(&snap_a, &row_a, 0), (&snap_b, &row_b, 17)],
        );
        assert!(
            spliced.regions_materialized,
            "spliced carried snapshot must keep regions_materialized even with display_strings"
        );
        assert_eq!(spliced.body_rows.len(), 2);
        let (root_a, cp_a) = spliced
            .display_strings
            .lookup(0, 40, 5, neovm_edit::buffer::LispCharPos1::new(15))
            .expect("remapped row 0 overlay string");
        assert_eq!(eval.materialize(root_a).expect("mat a").value(), hint_a);
        assert_eq!(cp_a, 2);
        let (root_b, cp_b) = spliced
            .display_strings
            .lookup(1, 24, 3, neovm_edit::buffer::LispCharPos1::new(25))
            .expect("remapped row 1 overlay string");
        assert_eq!(eval.materialize(root_b).expect("mat b").value(), hint_b);
        assert_eq!(cp_b, 4);
    }

    fn make_row(
        row: i64,
        y: i64,
        height: i64,
        start: i64,
        end: i64,
        truncated_end: Option<i64>,
    ) -> crate::window::DisplayRowSnapshot {
        crate::window::DisplayRowSnapshot {
            row,
            y,
            height,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: 80,
            end_col: 10,
            start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(start)),
            end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(end)),
            end_source: crate::window::DisplayRowEndSource::Buffer,
            leading_skip: crate::window::DisplayRowLeadingSkip::None,
            scrolled_start: None,
            truncated_end_buffer_pos: truncated_end.map(neovm_edit::buffer::LispCharPos1::new),
            fringe: Default::default(),
        }
    }

    #[test]
    fn row_measurer_pixels_stops_when_final_row_truncated_end_reaches_zv() {
        use crate::window::display::WindowDisplayContextExt;
        use crate::window::{DisplayFrameManagerExt, WindowLayoutQuery, WindowLayoutQueryOutcome};
        // GH #1098: When the final row reaches ZV via `truncated_end_buffer_pos`
        // (while `end_buffer_pos < ZV`), forward pixel measurement must recognize
        // EOB on the first query instead of doubling `height` indefinitely.
        let mut eval = crate::test_utils::unit_context();
        let buf_id = eval.edit.buffers.create_buffer("paging-trunc-zv");
        {
            let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
            buf.insert("line 1\nline 2\nline 3\nhead-long-truncated-at-zv");
        }
        let zv = eval
            .edit
            .buffers
            .get(buf_id)
            .expect("buffer")
            .accessible_char_region()
            .end_lisp()
            .as_i64();
        let frame_id = eval.frame_manager_mut().create_frame("f", 640, 480, buf_id);
        let window_id = eval
            .frame_manager()
            .get(frame_id)
            .expect("frame")
            .selected_window;

        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_hook = std::sync::Arc::clone(&calls);
        eval.install_window_layout_query(move |_eval, _fid, wid, _scope| {
            let count = calls_hook.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            assert!(
                count <= 4,
                "RowMeasurer::pixels looped {count} times instead of stopping at truncated ZV"
            );
            WindowLayoutQueryOutcome::Ready(WindowLayoutQuery::new(
                neovm_edit::buffer::LispCharPos1::new(zv),
                Some(crate::window::WindowDisplaySnapshot {
                    window_id: wid,
                    rows: vec![
                        make_row(0, 0, 16, 1, 7, None),
                        make_row(1, 16, 16, 8, 14, None),
                        make_row(2, 32, 16, 15, 21, None),
                        make_row(3, 48, 16, 22, 26, Some(zv)),
                    ],
                    ..crate::window::WindowDisplaySnapshot::default()
                }),
            ))
        })
        .expect("install layout query");

        let measurer = super::RowMeasurer {
            frame: frame_id,
            window: window_id,
            buffer: buf_id,
        };
        let empty = crate::window::WindowDisplaySnapshot::default();
        let ref_rows = super::snapshot_text_rows(&empty);
        let target = measurer
            .pixels(
                &mut eval,
                neovm_edit::buffer::LispCharPos1::ONE,
                400,
                16,
                &ref_rows,
            )
            .expect("forward pixel scroll must succeed with EndOfBuffer");
        assert_eq!(target, super::ScrollTarget::EndOfBuffer);
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "should settle on the very first query when truncated_end_buffer_pos == ZV"
        );
    }

    #[test]
    fn row_measurer_pixels_terminates_when_layout_stalls_before_zv() {
        use crate::window::display::WindowDisplayContextExt;
        use crate::window::{DisplayFrameManagerExt, WindowLayoutQuery, WindowLayoutQueryOutcome};
        // GH #1098: Even if layout stalls early and returns identical rows with
        // `end_buffer_pos < ZV` and `truncated_end_buffer_pos = None`,
        // `RowMeasurer::pixels` must detect lack of progress and terminate
        // cleanly instead of doubling `height` to OOM.
        let mut eval = crate::test_utils::unit_context();
        let buf_id = eval.edit.buffers.create_buffer("paging-stalled");
        {
            let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
            buf.insert("line 1\nline 2\nline 3\nhead\rhidden-tail-at-eob");
        }
        let frame_id = eval.frame_manager_mut().create_frame("f", 640, 480, buf_id);
        let window_id = eval
            .frame_manager()
            .get(frame_id)
            .expect("frame")
            .selected_window;

        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_hook = std::sync::Arc::clone(&calls);
        eval.install_window_layout_query(move |_eval, _fid, wid, _scope| {
            let count = calls_hook.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            assert!(
                count <= 4,
                "RowMeasurer::pixels doubled height {count} times despite zero layout progress"
            );
            WindowLayoutQueryOutcome::Ready(WindowLayoutQuery::new(
                neovm_edit::buffer::LispCharPos1::new(26),
                Some(crate::window::WindowDisplaySnapshot {
                    window_id: wid,
                    rows: vec![
                        make_row(0, 0, 16, 1, 7, None),
                        make_row(1, 16, 16, 8, 14, None),
                        make_row(2, 32, 16, 15, 21, None),
                        make_row(3, 48, 16, 22, 26, None),
                    ],
                    ..crate::window::WindowDisplaySnapshot::default()
                }),
            ))
        })
        .expect("install layout query");

        let measurer = super::RowMeasurer {
            frame: frame_id,
            window: window_id,
            buffer: buf_id,
        };
        let empty = crate::window::WindowDisplaySnapshot::default();
        let ref_rows = super::snapshot_text_rows(&empty);
        let target = measurer
            .pixels(
                &mut eval,
                neovm_edit::buffer::LispCharPos1::ONE,
                400,
                16,
                &ref_rows,
            )
            .expect("stalled forward pixel scroll must terminate without OOM");
        assert_eq!(target, super::ScrollTarget::EndOfBuffer);
        assert!(
            calls.load(std::sync::atomic::Ordering::SeqCst) <= 2,
            "must stop on the first stalled pass (<= 2 queries)"
        );
    }
}
