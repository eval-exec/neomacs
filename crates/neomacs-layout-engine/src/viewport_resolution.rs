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

/// Buffer dirty-span bounds for GNU `src/xdisp.c:20996-20997`
/// (`CHARPOS(startp) > BEG + beg_unchanged && CHARPOS(startp) <= Z - end_unchanged`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ModifiedBeforeStartGate {
    pub(crate) beg_unchanged: LayoutCharPos0,
    pub(crate) dirty_end: LayoutCharPos0,
}

impl ModifiedBeforeStartGate {
    pub(crate) const fn contains(self, start: LayoutCharPos0) -> bool {
        start.get() > self.beg_unchanged.get() && start.get() <= self.dirty_end.get()
    }
}

/// Which GNU `redisplay_window` call site requested
/// `compute_window_start_on_continuation_line`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ContinuationStartTrigger {
    /// GNU `src/xdisp.c:20575-20580`: `windows_or_buffers_changed != 0`.
    /// Runs before `force_start` and preserves the window's existing
    /// `force_start` flag. When `then_modified_before_start` is `Some`,
    /// GNU `src/xdisp.c:20993-21022` can ALSO run in the same redisplay if
    /// the snapped start remains mid-line and falls inside the dirty span.
    WindowsOrBuffersChanged {
        then_modified_before_start: Option<ModifiedBeforeStartGate>,
    },
    /// GNU `src/xdisp.c:20993-21022`: `!w->start_at_line_beg && track_mouse == nil`
    /// with an edit straddling continuation `window-start`. Commits (with
    /// `force_start = true`) only when point stays fully visible at the snapped
    /// start (`pos_visible_p` + `(rtop != 0) == (rbot != 0)`).
    ModifiedBeforeStart,
}

impl ContinuationStartTrigger {
    const fn records_rows_for_visibility(self) -> bool {
        matches!(
            self,
            Self::ModifiedBeforeStart
                | Self::WindowsOrBuffersChanged {
                    then_modified_before_start: Some(_),
                }
        )
    }
}

/// How a resolved continuation window-start snap commits to the live window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ContinuationSnapCommit {
    /// Call site 1 (`src/xdisp.c:20580`): update `w->start` silently without
    /// setting `w->force_start` or firing `window-scroll-functions`.
    SilentSnap,
    /// Call site 2 (`src/xdisp.c:21016`): update `w->start` and set live
    /// `w->force_start = true` so `window-scroll-functions` runs even on a
    /// no-op snap.
    ForceStart,
}

impl ContinuationSnapCommit {
    pub(crate) const fn sets_force_start(self) -> bool {
        matches!(self, Self::ForceStart)
    }
}

/// Result of feeding one measured row pass into [`ContinuationStartMeasurement`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ContinuationStartOutcome {
    /// The continuation line wrapped beyond the measured rows without reaching
    /// `target_start` (or without covering `point_char` / one viewport height
    /// in `VerifyPointVisible`); walk one more chunk from `probe_start`.
    NeedMore(ContinuationStartMeasurement),
    /// Snap `window_start` to `snapped` (0-based layout charpos).
    Resolved {
        snapped: LayoutCharPos0,
        commit: ContinuationSnapCommit,
    },
    /// Decline snapping (e.g. `ModifiedBeforeStart` when point would not be
    /// fully visible at the snapped start, GNU `src/xdisp.c:21011-21014`, or
    /// when `MAX_PROBES` is exhausted before converging on `target_start`).
    Keep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MeasuredContinuationRow {
    start: LayoutCharPos0,
    end: LayoutCharPos0,
    y: i64,
    height: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ContinuationFindState {
    best_pos: LayoutCharPos0,
    pos_before_pt: LayoutCharPos0,
    min_distance: i64,
    last_candidate: Option<LayoutCharPos0>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FindStartCandidateStep {
    Improved,
    Converged,
}

impl ContinuationFindState {
    fn new(line_start: LayoutCharPos0) -> Self {
        Self {
            best_pos: line_start,
            pos_before_pt: line_start,
            min_distance: i64::MAX,
            last_candidate: None,
        }
    }

    fn consider(
        &mut self,
        cand: LayoutCharPos0,
        target_start: LayoutCharPos0,
        point_char: LayoutCharPos0,
    ) -> FindStartCandidateStep {
        if self.last_candidate == Some(cand) {
            return FindStartCandidateStep::Converged;
        }
        self.last_candidate = Some(cand);
        let distance = (target_start.get() - cand.get()).abs();
        if distance < self.min_distance {
            self.min_distance = distance;
            if self.best_pos <= point_char {
                self.pos_before_pt = self.best_pos;
            }
            self.best_pos = cand;
            FindStartCandidateStep::Improved
        } else {
            FindStartCandidateStep::Converged
        }
    }

    fn finish(self, point_char: LayoutCharPos0) -> LayoutCharPos0 {
        if self.best_pos > point_char {
            self.pos_before_pt
        } else {
            self.best_pos
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContinuationMeasureStage {
    /// Walk rows from `line_start` to pick the display-line start minimizing
    /// `|target_start - cand|` (with `pos <= point_char` fallback).
    FindStart(ContinuationFindState),
    /// For `ModifiedBeforeStart` (or Call site 2 after Call site 1): `snapped`
    /// is chosen; keep walking until `point_char` is observed or one full
    /// viewport height from `snapped` is covered (`pos_visible_p` +
    /// `(rtop != 0) == (rbot != 0)`). If `decline_fallback` is `Some`, Call
    /// site 1 already resolved a silent snap that persists even when Call site
    /// 2 declines `force_start`.
    VerifyPointVisible {
        snapped: LayoutCharPos0,
        decline_fallback: Option<LayoutCharPos0>,
    },
}

/// Canonical-walker state machine for GNU `compute_window_start_on_continuation_line`
/// (`src/xdisp.c:19718-19811`).
///
/// Walks the real display rows starting at `line_start` (`reseat_at_previous_visible_line_start`),
/// picking the display-line start with minimum `|target_start - cand|`, and
/// falling back to `pos_before_pt` if the closest candidate exceeds `point_char`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ContinuationStartMeasurement {
    target_start: LayoutCharPos0,
    point_char: LayoutCharPos0,
    accessible_end: LayoutCharPos0,
    probe_start: LayoutCharPos0,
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
        target_start: LayoutCharPos0,
        point_char: LayoutCharPos0,
        accessible_end: LayoutCharPos0,
        line_start: LayoutCharPos0,
        trigger: ContinuationStartTrigger,
    ) -> Self {
        Self {
            target_start,
            point_char,
            accessible_end,
            probe_start: line_start,
            stage: ContinuationMeasureStage::FindStart(ContinuationFindState::new(line_start)),
            trigger,
            remaining_probes: Self::MAX_PROBES,
            measured_rows: Vec::new(),
            accumulated_y: 0,
        }
    }

    pub(crate) const fn probe_start(&self) -> LayoutCharPos0 {
        self.probe_start
    }

    /// Position past which the canonical probe walk can stop immediately via
    /// `measurement_stop_after_charpos`.
    pub(crate) const fn probe_stop_charpos(&self) -> LayoutCharPos0 {
        match self.stage {
            ContinuationMeasureStage::FindStart(_) => self.target_start,
            ContinuationMeasureStage::VerifyPointVisible { .. } => self.point_char,
        }
    }

    fn record_measured_rows(&mut self, rows: &[DisplayRowSnapshot]) {
        let base_y = self.accumulated_y;
        let mut max_bottom = base_y;
        for row in rows {
            let Some(start_lisp) = row.start_buffer_pos else {
                continue;
            };
            let start = LayoutCharPos0::new(crate::coords::lisp_char_pos_to_layout_i64(start_lisp));
            let end = row
                .end_buffer_pos
                .map(|p| LayoutCharPos0::new(crate::coords::lisp_char_pos_to_layout_i64(p)))
                .unwrap_or(start);
            let row_y = base_y.saturating_add(row.y);
            let row_height = row.height.max(1);
            max_bottom = max_bottom.max(row_y.saturating_add(row_height));
            self.measured_rows.push(MeasuredContinuationRow {
                start,
                end,
                y: row_y,
                height: row_height,
            });
        }
        self.accumulated_y = max_bottom;
    }

    /// Observe one bounded row pass laid out from `probe_start`.
    pub(crate) fn observe(
        mut self,
        rows: &[DisplayRowSnapshot],
        text_area_height: i64,
        is_mid_line: impl Fn(LayoutCharPos0) -> bool,
    ) -> ContinuationStartOutcome {
        if self.trigger.records_rows_for_visibility() {
            self.record_measured_rows(rows);
        }
        let next_cand = rows
            .last()
            .and_then(row_next_window_start_charpos)
            .map(LayoutCharPos0::new);

        match self.stage {
            ContinuationMeasureStage::FindStart(mut find) => {
                let mut progress = FindStartCandidateStep::Improved;
                for row in rows {
                    let Some(start_lisp) = row.start_buffer_pos else {
                        continue;
                    };
                    let start =
                        LayoutCharPos0::new(crate::coords::lisp_char_pos_to_layout_i64(start_lisp));
                    if progress == FindStartCandidateStep::Improved {
                        progress = find.consider(start, self.target_start, self.point_char);
                    }
                }
                if progress == FindStartCandidateStep::Improved
                    && let Some(next_cand) = next_cand
                    && find.last_candidate != Some(next_cand)
                {
                    let next_dist = (self.target_start.get() - next_cand.get()).abs();
                    if next_cand < self.target_start
                        && next_dist < find.min_distance
                        && next_cand < self.accessible_end
                    {
                        if self.remaining_probes == 0 {
                            return ContinuationStartOutcome::Keep;
                        }
                        self.stage = ContinuationMeasureStage::FindStart(find);
                        self.probe_start = next_cand;
                        self.remaining_probes -= 1;
                        return ContinuationStartOutcome::NeedMore(self);
                    }
                    let _ = find.consider(next_cand, self.target_start, self.point_char);
                }

                let snapped = find.finish(self.point_char);
                match self.trigger {
                    ContinuationStartTrigger::WindowsOrBuffersChanged {
                        then_modified_before_start: Some(gate),
                    } if is_mid_line(snapped)
                        && gate.contains(snapped)
                        && self.point_char >= snapped =>
                    {
                        self.stage = ContinuationMeasureStage::VerifyPointVisible {
                            snapped,
                            decline_fallback: Some(snapped),
                        };
                        self.evaluate_point_visibility(
                            snapped,
                            Some(snapped),
                            text_area_height,
                            next_cand,
                        )
                    }
                    ContinuationStartTrigger::WindowsOrBuffersChanged { .. } => {
                        ContinuationStartOutcome::Resolved {
                            snapped,
                            commit: ContinuationSnapCommit::SilentSnap,
                        }
                    }
                    ContinuationStartTrigger::ModifiedBeforeStart => {
                        self.stage = ContinuationMeasureStage::VerifyPointVisible {
                            snapped,
                            decline_fallback: None,
                        };
                        self.evaluate_point_visibility(snapped, None, text_area_height, next_cand)
                    }
                }
            }
            ContinuationMeasureStage::VerifyPointVisible {
                snapped,
                decline_fallback,
            } => self.evaluate_point_visibility(
                snapped,
                decline_fallback,
                text_area_height,
                next_cand,
            ),
        }
    }

    fn decline_visibility(decline_fallback: Option<LayoutCharPos0>) -> ContinuationStartOutcome {
        match decline_fallback {
            Some(snapped) => ContinuationStartOutcome::Resolved {
                snapped,
                commit: ContinuationSnapCommit::SilentSnap,
            },
            None => ContinuationStartOutcome::Keep,
        }
    }

    /// Mirrors GNU `pos_visible_p (w, PT, ..., &rtop, &rbot, ...) && (rtop != 0) == (rbot != 0)`
    /// (`src/xdisp.c:21011-21014`) against display rows starting at `snapped`.
    /// With no vscroll (`rtop == 0`), `(rtop != 0) == (rbot != 0)` requires
    /// `rbot == 0` (`rel_bottom <= text_area_height`).
    fn evaluate_point_visibility(
        mut self,
        snapped: LayoutCharPos0,
        decline_fallback: Option<LayoutCharPos0>,
        text_area_height: i64,
        next_cand: Option<LayoutCharPos0>,
    ) -> ContinuationStartOutcome {
        if text_area_height <= 0 || self.point_char < snapped {
            return Self::decline_visibility(decline_fallback);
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
            return Self::decline_visibility(decline_fallback);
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
                        && row.end.get().saturating_add(1) >= self.accessible_end.get()
                })
            });
        if let Some(point_row) = point_row {
            let rel_top = point_row.y.saturating_sub(start_y);
            let rel_bottom = rel_top.saturating_add(point_row.height);
            return if rel_top >= 0 && rel_bottom <= text_area_height {
                ContinuationStartOutcome::Resolved {
                    snapped,
                    commit: ContinuationSnapCommit::ForceStart,
                }
            } else {
                Self::decline_visibility(decline_fallback)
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
        Self::decline_visibility(decline_fallback)
    }
}

#[cfg(test)]
#[path = "viewport_resolution/tests/viewport_resolution_test.rs"]
mod tests;
