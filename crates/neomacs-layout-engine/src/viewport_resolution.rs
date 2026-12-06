//! Display-row evidence used to resolve a semantic window viewport.
//!
//! GNU's display iterator may need to walk beyond the current viewport before
//! `try_scrolling` can decide how far to move `window-start`.  That forward
//! walk is measurement, not a viewport change.  This module keeps the two
//! states distinct so an uncertain display span cannot be published as an
//! arbitrary page-sized scroll.

use crate::buffer_source::window_source::ResolvedWindowStart;
use crate::display_row::walk_state::row_next_window_start_charpos;
use crate::scroll_policy::{ForwardScroll, ScrollPolicy, last_usable_row};
use crate::types::LayoutCharPos0;
use neovm_core::buffer::LispCharPos1;
use neovm_core::window::{DisplayRowSnapshot, ScrollMargin};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ViewportDecision {
    Keep,
    NeedMoreMeasurement(ForwardViewportMeasurement),
    Commit {
        window_start: ResolvedWindowStart,
    },
    PlaceRelativeToPoint {
        lines_above_point: i64,
        fallback_window_start: ResolvedWindowStart,
    },
}

/// The start the rows behind a decision were laid out from.
///
/// The frame coordinator may publish a semantic start as the window's
/// viewport, but a measurement probe is evidence only
/// ([`ForwardViewportMeasurement::probe_window_start`]): rows produced from
/// it can never become the accepted presentation, and the semantic start
/// they stand in for is the probe's origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewportAttemptStart {
    /// `window-start`, or a placement the coordinator already committed.
    Semantic(i64),
    /// A transient forward probe rooted at `origin`, the last semantic start.
    MeasurementProbe { origin: i64 },
}

impl ViewportAttemptStart {
    /// The start that is Lisp-visible for this attempt.
    pub(crate) const fn semantic_window_start(self) -> i64 {
        match self {
            Self::Semantic(start) | Self::MeasurementProbe { origin: start } => start,
        }
    }
}

impl ViewportDecision {
    /// Resolve this decision against the leaf attempts the coordinator can
    /// still grant.
    ///
    /// GNU bounds the same search in two places: `try_scrolling` gives up
    /// once point is more than `scroll_max` lines away (src/xdisp.c:19445-
    /// 19446, emacs-31.0.90) and, after `try_window` has run from the
    /// `recenter:` start, `redisplay_window` re-recenters at most twice
    /// before reaching `done:` with whatever start it has (xdisp.c:21360-
    /// 21398). With retries left, the decision stands. With none left, a
    /// semantic start is final: returning `None` lets the producer finish
    /// its rows there, the port's `done:`. A probe start is never
    /// publishable, so its decision is replaced by the policy's
    /// point-relative placement, which the coordinator commits with no
    /// retries left and the producer then accepts on the next attempt.
    /// Every path therefore ends at most one leaf attempt after the budget
    /// is spent; the caller must never re-derive a decision from a spent
    /// budget on its own.
    ///
    /// Declared divergence: GNU answers `SCROLLING_FAILED` with `recenter:`
    /// (xdisp.c:21097-21108) and so always ends with a start placed around
    /// point. The coordinator spends its last retry on that placement; when
    /// core display motion cannot produce one (it returned the start already
    /// laid out), the leaf ends at that start and point may be outside the
    /// window for this redisplay, where GNU would have recentered. Ending
    /// there is what keeps the leaf loop bounded.
    pub(crate) fn resolve_with_budget(
        self,
        remaining_visibility_retries: usize,
        start: ViewportAttemptStart,
    ) -> Option<Self> {
        match self {
            Self::Keep | Self::Commit { .. } => None,
            Self::NeedMoreMeasurement(_) | Self::PlaceRelativeToPoint { .. }
                if remaining_visibility_retries > 0 =>
            {
                Some(self)
            }
            Self::NeedMoreMeasurement(measurement) => match start {
                ViewportAttemptStart::Semantic(_) => None,
                ViewportAttemptStart::MeasurementProbe { .. } => {
                    Some(measurement.fallback_placement())
                }
            },
            Self::PlaceRelativeToPoint { .. } => match start {
                ViewportAttemptStart::Semantic(_) => None,
                ViewportAttemptStart::MeasurementProbe { .. } => Some(self),
            },
        }
    }
}

/// A forward display-row probe rooted at the last semantic `window-start`.
///
/// `probe_window_start` is deliberately not a candidate for publication.  The
/// accumulated row starts are evidence from which [`Self::observe`] eventually
/// derives one policy-approved commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ForwardViewportMeasurement {
    origin_window_start: ResolvedWindowStart,
    probe_window_start: LayoutCharPos0,
    viewport_rows: usize,
    rows_before_probe: i64,
    /// One possible semantic start per measured display row. `None` means the
    /// row has no distinct buffer boundary that a live window marker can
    /// represent (for example an overlay-string-only row).
    scroll_starts: Vec<Option<LayoutCharPos0>>,
    scroll_policy: ScrollPolicy,
    scroll_margin: ScrollMargin,
}

impl ForwardViewportMeasurement {
    pub(crate) fn begin(
        rows: &[DisplayRowSnapshot],
        origin_window_start: ResolvedWindowStart,
        scroll_policy: ScrollPolicy,
        scroll_margin: ScrollMargin,
    ) -> ViewportDecision {
        let mut scroll_starts = scroll_starts_after(rows, origin_window_start.get());
        let viewport_rows = rows.len();
        if scroll_policy.search_limit_lines() == 0 {
            return relative_point_placement(
                scroll_policy,
                viewport_rows,
                scroll_margin,
                origin_window_start,
            );
        }
        let Some((probe_row, probe_window_start)) = scroll_starts
            .iter()
            .enumerate()
            .rev()
            .find_map(|(row, start)| start.map(|start| (row, start)))
        else {
            return relative_point_placement(
                scroll_policy,
                viewport_rows,
                scroll_margin,
                origin_window_start,
            );
        };
        scroll_starts.truncate(probe_row + 1);

        ViewportDecision::NeedMoreMeasurement(Self {
            origin_window_start,
            probe_window_start,
            viewport_rows,
            rows_before_probe: probe_row as i64 + 1,
            scroll_starts,
            scroll_policy,
            scroll_margin,
        })
    }

    pub(crate) const fn probe_window_start(&self) -> LayoutCharPos0 {
        self.probe_window_start
    }

    pub(crate) const fn origin_window_start(&self) -> ResolvedWindowStart {
        self.origin_window_start
    }

    pub(crate) fn observe(
        mut self,
        rows: &[DisplayRowSnapshot],
        point: LispCharPos1,
        point_beyond_visible_span: bool,
    ) -> ViewportDecision {
        let point_row_in_probe = rows.iter().position(|row| {
            row.start_buffer_pos
                .zip(row.end_buffer_pos)
                .is_some_and(|(start, end)| start <= point && point <= end)
        });
        let point_row = point_row_in_probe.map(|row| self.rows_before_probe + row as i64);
        let previous_probe = self.probe_window_start;
        self.extend_evidence(rows);

        if let Some(point_row) = point_row {
            return self.resolve_measured_point(point_row);
        }
        let minimum_unseen_point_row = self.rows_before_probe;
        let bottom_row = last_usable_row(self.viewport_rows, self.scroll_margin);
        if !point_beyond_visible_span
            || self.probe_window_start.get() <= previous_probe.get()
            || minimum_unseen_point_row - bottom_row > self.scroll_policy.search_limit_lines()
        {
            return self.fallback_placement();
        }

        ViewportDecision::NeedMoreMeasurement(self)
    }

    fn extend_evidence(&mut self, rows: &[DisplayRowSnapshot]) {
        let mut starts = scroll_starts_after(rows, self.probe_window_start.get());
        let Some((probe_row, probe_window_start)) = starts
            .iter()
            .enumerate()
            .rev()
            .find_map(|(row, start)| start.map(|start| (row, start)))
        else {
            return;
        };
        starts.truncate(probe_row + 1);
        self.rows_before_probe += probe_row as i64 + 1;
        self.scroll_starts.extend(starts);
        self.probe_window_start = probe_window_start;
    }

    fn resolve_measured_point(self, point_row: i64) -> ViewportDecision {
        let bottom_row = last_usable_row(self.viewport_rows, self.scroll_margin);
        let dy = point_row - bottom_row;
        if dy <= 0 {
            return ViewportDecision::Commit {
                window_start: self.origin_window_start,
            };
        }
        let bounded = dy <= self.scroll_policy.search_limit_lines();
        match self
            .scroll_policy
            .forward_scroll(dy, bounded, self.viewport_rows, self.scroll_margin)
        {
            ForwardScroll::Advance { lines } => {
                let fallback = self.fallback_placement();
                self.start_after_rows(lines)
                    .map_or(fallback, |window_start| ViewportDecision::Commit {
                        window_start,
                    })
            }
            ForwardScroll::Recenter { lines_above_point } => {
                let rows_from_origin = (point_row - lines_above_point).max(0);
                if rows_from_origin == 0 {
                    ViewportDecision::Commit {
                        window_start: self.origin_window_start,
                    }
                } else {
                    self.start_after_rows(rows_from_origin).map_or(
                        ViewportDecision::PlaceRelativeToPoint {
                            lines_above_point,
                            fallback_window_start: self.origin_window_start,
                        },
                        |window_start| ViewportDecision::Commit { window_start },
                    )
                }
            }
        }
    }

    pub(crate) fn fallback_placement(&self) -> ViewportDecision {
        let ForwardScroll::Recenter { lines_above_point } =
            self.scroll_policy
                .forward_scroll(1, false, self.viewport_rows, self.scroll_margin)
        else {
            unreachable!("an unbounded forward distance must use policy fallback placement")
        };
        ViewportDecision::PlaceRelativeToPoint {
            lines_above_point,
            fallback_window_start: self.origin_window_start,
        }
    }

    fn start_after_rows(&self, rows: i64) -> Option<ResolvedWindowStart> {
        if rows <= 0 {
            return Some(self.origin_window_start);
        }
        self.scroll_starts
            .get(rows as usize - 1)
            .copied()
            .flatten()
            .map(|start| ResolvedWindowStart::from_layout_charpos(start.get()))
    }
}

fn relative_point_placement(
    policy: ScrollPolicy,
    viewport_rows: usize,
    scroll_margin: ScrollMargin,
    fallback_window_start: ResolvedWindowStart,
) -> ViewportDecision {
    let ForwardScroll::Recenter { lines_above_point } =
        policy.forward_scroll(1, false, viewport_rows, scroll_margin)
    else {
        unreachable!("an unbounded forward distance must use policy fallback placement")
    };
    ViewportDecision::PlaceRelativeToPoint {
        lines_above_point,
        fallback_window_start,
    }
}

fn scroll_starts_after(
    rows: &[DisplayRowSnapshot],
    current_start: i64,
) -> Vec<Option<LayoutCharPos0>> {
    let mut previous = current_start;
    rows.iter()
        .map(|row| {
            let start = row_next_window_start_charpos(row)?;
            if start <= previous {
                return None;
            }
            previous = start;
            Some(LayoutCharPos0::new(start))
        })
        .collect()
}

/// Which GNU `redisplay_window` call site requested
/// `compute_window_start_on_continuation_line`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ContinuationStartTrigger {
    /// GNU `src/xdisp.c:20575-20580`: `windows_or_buffers_changed != 0`.
    /// Runs before `force_start` and preserves the window's existing
    /// `force_start` flag.
    WindowsOrBuffersChanged,
    /// GNU `src/xdisp.c:20993-21022`: `!w->start_at_line_beg && track_mouse == nil`
    /// with an edit before continuation `window-start`. Commits (with
    /// `force_start = true`) only when point stays fully visible at the snapped
    /// start (`pos_visible_p` + `(rtop != 0) == (rbot != 0)`).
    ModifiedBeforeStart,
}

/// Result of feeding one measured row pass into [`ContinuationStartMeasurement`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ContinuationStartOutcome {
    /// The continuation line wrapped beyond the measured rows without reaching
    /// or passing `target_start`; walk one more viewport chunk from `probe_start`.
    NeedMore(ContinuationStartMeasurement),
    /// Snap `window_start` to `snapped` (0-based layout charpos).
    Resolved { snapped: i64, set_force_start: bool },
    /// Decline snapping (e.g. `ModifiedBeforeStart` when point would not be
    /// fully visible at the snapped start, GNU `src/xdisp.c:21011-21014`).
    Keep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MeasuredContinuationRow {
    start: i64,
    end: i64,
    y: i64,
    height: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContinuationMeasureStage {
    /// Walk rows from `line_start` to pick the display-line start minimizing
    /// `|target_start - cand|` (with `pos <= point_char` fallback).
    FindStart {
        best_pos: i64,
        pos_before_pt: i64,
        min_distance: i64,
        last_candidate: Option<i64>,
    },
    /// For `ModifiedBeforeStart`: `snapped` is chosen; keep walking until
    /// `point_char` is observed or one full viewport height from `snapped` is
    /// covered (`pos_visible_p` + `(rtop != 0) == (rbot != 0)`).
    VerifyPointVisible { snapped: i64 },
}

/// Canonical-walker state machine for GNU `compute_window_start_on_continuation_line`
/// (`src/xdisp.c:19718-19811`).
///
/// Walks the real display rows starting at `line_start` (`reseat_at_previous_visible_line_start`),
/// picking the display-line start with minimum `|target_start - cand|`, and
/// falling back to `pos_before_pt` if the closest candidate exceeds `point_char`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ContinuationStartMeasurement {
    target_start: i64,
    point_char: i64,
    accessible_end: i64,
    probe_start: i64,
    stage: ContinuationMeasureStage,
    trigger: ContinuationStartTrigger,
    remaining_probes: usize,
    /// Accumulated rows (y normalized continuously across probes) for
    /// `ModifiedBeforeStart`'s `pos_visible_p` check.
    measured_rows: Vec<MeasuredContinuationRow>,
    accumulated_y: i64,
}

impl ContinuationStartMeasurement {
    /// Maximum multi-viewport probe steps for a single giant continuation line.
    pub(crate) const MAX_PROBES: usize = 16;

    pub(crate) fn new(
        target_start: i64,
        point_char: i64,
        accessible_end: i64,
        line_start: i64,
        trigger: ContinuationStartTrigger,
    ) -> Self {
        Self {
            target_start,
            point_char,
            accessible_end,
            probe_start: line_start,
            stage: ContinuationMeasureStage::FindStart {
                best_pos: line_start,
                pos_before_pt: line_start,
                min_distance: i64::MAX,
                last_candidate: None,
            },
            trigger,
            remaining_probes: Self::MAX_PROBES,
            measured_rows: Vec::new(),
            accumulated_y: 0,
        }
    }

    pub(crate) const fn probe_start(&self) -> i64 {
        self.probe_start
    }

    fn consider_candidate(&mut self, cand: i64) -> bool {
        let ContinuationMeasureStage::FindStart {
            best_pos,
            pos_before_pt,
            min_distance,
            last_candidate,
        } = &mut self.stage
        else {
            return false;
        };
        if *last_candidate == Some(cand) {
            return false;
        }
        *last_candidate = Some(cand);
        let distance = (self.target_start - cand).abs();
        if distance < *min_distance {
            *min_distance = distance;
            if *best_pos <= self.point_char {
                *pos_before_pt = *best_pos;
            }
            *best_pos = cand;
            true
        } else {
            false
        }
    }

    /// Observe one viewport's worth of display rows laid out from `probe_start`.
    pub(crate) fn observe(
        mut self,
        rows: &[DisplayRowSnapshot],
        text_area_height: i64,
    ) -> ContinuationStartOutcome {
        let mut stopped = !matches!(self.stage, ContinuationMeasureStage::FindStart { .. });
        let base_y = self.accumulated_y;
        let mut max_bottom = base_y;

        for row in rows {
            let Some(start_lisp) = row.start_buffer_pos else {
                continue;
            };
            let start = crate::coords::lisp_char_pos_to_layout_i64(start_lisp);
            let end = row
                .end_buffer_pos
                .map(crate::coords::lisp_char_pos_to_layout_i64)
                .unwrap_or(start);
            let row_y = base_y.saturating_add(row.y);
            let row_height = row.height.max(1);
            max_bottom = max_bottom.max(row_y.saturating_add(row_height));
            if self.trigger == ContinuationStartTrigger::ModifiedBeforeStart {
                self.measured_rows.push(MeasuredContinuationRow {
                    start,
                    end,
                    y: row_y,
                    height: row_height,
                });
            }
            if !stopped && !self.consider_candidate(start) {
                stopped = true;
            }
        }
        self.accumulated_y = max_bottom;

        let next_cand = rows.last().and_then(row_next_window_start_charpos);

        let snapped = match self.stage {
            ContinuationMeasureStage::FindStart {
                min_distance,
                last_candidate,
                ..
            } => {
                if !stopped
                    && let Some(next_cand) = next_cand
                    && last_candidate != Some(next_cand)
                {
                    let next_dist = (self.target_start - next_cand).abs();
                    if next_dist < min_distance
                        && next_cand < self.accessible_end
                        && self.remaining_probes > 0
                    {
                        self.probe_start = next_cand;
                        self.remaining_probes -= 1;
                        return ContinuationStartOutcome::NeedMore(self);
                    }
                    let _ = self.consider_candidate(next_cand);
                }
                let ContinuationMeasureStage::FindStart {
                    best_pos,
                    pos_before_pt,
                    ..
                } = self.stage
                else {
                    unreachable!("stage remains FindStart until snapped is computed")
                };
                if best_pos > self.point_char {
                    pos_before_pt
                } else {
                    best_pos
                }
            }
            ContinuationMeasureStage::VerifyPointVisible { snapped } => snapped,
        };

        match self.trigger {
            ContinuationStartTrigger::WindowsOrBuffersChanged => {
                ContinuationStartOutcome::Resolved {
                    snapped,
                    set_force_start: false,
                }
            }
            ContinuationStartTrigger::ModifiedBeforeStart => {
                self.stage = ContinuationMeasureStage::VerifyPointVisible { snapped };
                self.evaluate_point_visibility(snapped, text_area_height, next_cand)
            }
        }
    }

    /// Mirrors GNU `pos_visible_p (w, PT, ..., &rtop, &rbot, ...) && (rtop != 0) == (rbot != 0)`
    /// (`src/xdisp.c:21011-21014`) against display rows starting at `snapped`.
    fn evaluate_point_visibility(
        mut self,
        snapped: i64,
        text_area_height: i64,
        next_cand: Option<i64>,
    ) -> ContinuationStartOutcome {
        if text_area_height <= 0 || self.point_char < snapped {
            return ContinuationStartOutcome::Keep;
        }
        let Some(start_idx) = self
            .measured_rows
            .iter()
            .position(|row| row.start >= snapped)
        else {
            if snapped < self.accessible_end
                && self.probe_start != snapped
                && self.remaining_probes > 0
            {
                self.probe_start = snapped;
                self.remaining_probes -= 1;
                return ContinuationStartOutcome::NeedMore(self);
            }
            return ContinuationStartOutcome::Keep;
        };
        let start_y = self.measured_rows[start_idx].y;
        let tail = &self.measured_rows[start_idx..];
        // `DisplayRowSnapshot::end_buffer_pos` is inclusive (1-based), so
        // `row.end` is the inclusive 0-based position of the last char on the row.
        let point_row = tail
            .iter()
            .find(|row| row.start <= self.point_char && self.point_char <= row.end)
            .or_else(|| {
                tail.iter().rev().find(|row| {
                    row.start <= self.point_char
                        && self.point_char == self.accessible_end
                        && row.end.saturating_add(1) >= self.accessible_end
                })
            });
        if let Some(point_row) = point_row {
            let rel_top = point_row.y.saturating_sub(start_y);
            let rel_bottom = rel_top.saturating_add(point_row.height);
            return if rel_top >= 0
                && (rel_bottom <= text_area_height
                    || (rel_top == 0 && point_row.height > text_area_height))
            {
                ContinuationStartOutcome::Resolved {
                    snapped,
                    set_force_start: true,
                }
            } else {
                ContinuationStartOutcome::Keep
            };
        }
        let covered_height = self.accumulated_y.saturating_sub(start_y);
        if covered_height < text_area_height
            && let Some(next_cand) = next_cand
            && next_cand > self.probe_start
            && next_cand < self.accessible_end
            && self.remaining_probes > 0
        {
            self.probe_start = next_cand;
            self.remaining_probes -= 1;
            return ContinuationStartOutcome::NeedMore(self);
        }
        ContinuationStartOutcome::Keep
    }
}

#[cfg(test)]
#[path = "viewport_resolution/tests/viewport_resolution_test.rs"]
mod tests;
