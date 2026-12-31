//! Owned row and hit-position accumulation, independent of window publication.
//!
//! This is the same recorder used by synchronous output. It contains neither
//! evaluator access nor rooted chrome strings; finished rows acquire freshness
//! and publication authority only in the enclosing window emitter.

use super::snapshot_rows::PreparedWindowRows;
use super::{
    DisplayRowTerminator, DisplayTextRowMetrics, RowMetricsSnapshot, RowVisibleStartPosition,
};
use crate::display_status_line::DisplayRowOutputProgress;
use neovm_core::buffer::LispCharPos1;
use neovm_core::window::{
    DisplayPointRow, DisplayPointRows, DisplayPointRowsMode, DisplayPointSnapshot,
    DisplayRowEndSource, DisplayRowSnapshot, display_point_rows_mode,
};

#[derive(Clone, Copy, Debug)]
struct CurrentRowProgress {
    display_row_index: Option<usize>,
    row: i64,
    y: i64,
    col: i64,
    x: i64,
    start_col: i64,
    start_x: i64,
    /// Buffer position where this row's walk began (GNU `row->start = it->start`,
    /// `src/xdisp.c:25875`), recorded at row birth without marking
    /// `current_row_has_output` true so speculative empty rows can still be
    /// abandoned.
    walk_start: Option<LispCharPos1>,
}

/// Emitter lookup precedes publication's canonical sort. A fresh closed row
/// keeps its walk order; retained points arrive as one canonically sorted group.
#[derive(Clone, Copy, Debug)]
enum PointLookupGroup {
    FreshRow { index: usize },
    ReusedRows { start: usize, end: usize },
}

/// Whether a row's string-newline terminator belongs to a `'display`
/// replacement string (which owns the buffer position via `InsertionBoundary`)
/// or an overlay `before-string`/`after-string` (which must stay non-positional
/// via `OverlayString` so `posn-at-point` still lands on the buffer character).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StringRowTerminatorRole {
    DisplayString,
    OverlayString,
}

impl StringRowTerminatorRole {
    const fn point_role(self) -> neovm_core::window::DisplayPointRole {
        match self {
            Self::DisplayString => neovm_core::window::DisplayPointRole::InsertionBoundary,
            Self::OverlayString => neovm_core::window::DisplayPointRole::OverlayString,
        }
    }
}

pub(super) struct WindowRowGeometry {
    pub(super) source_extent: crate::types::WindowSourceExtent,
    pub(super) content_kind: neovm_core::window::SnapshotContentKind,
    pub(super) text_row_base: i64,
    /// True first body matrix row (`top_chrome_rows`), used when projecting
    /// `PresentedBodyRowSnapshot::body_row` even if `text_row_base` was shifted
    /// for a partial scroll/edit replay walk.
    pub(super) body_row_base: i64,
    pub(super) text_x: f32,
    pub(super) window_top: f32,
    /// Enabled only while collecting restart certificates for pixel queries.
    query_translation_exact: Option<bool>,
    points: Vec<DisplayPointSnapshot>,
    point_rows: Option<DisplayPointRows>,
    point_lookup_groups: Vec<PointLookupGroup>,
    rows: Vec<DisplayRowSnapshot>,
    row_metrics: Vec<RowMetricsSnapshot>,
    current_row_first_display_pos: Option<LispCharPos1>,
    current_row_last_display_pos: Option<LispCharPos1>,
    current_row_end_source: DisplayRowEndSource,
    current_row_leading_skip: neovm_core::window::DisplayRowLeadingSkip,
    current_row_scrolled_start: Option<neovm_core::window::ScrolledLineStart>,
    truncated_end_buffer_pos: Option<LispCharPos1>,
    /// The end this row was closed at, when it is a position that draws no
    /// glyph of its own. Recorded rather than published on the spot so that
    /// closing the row is the only thing that can publish it.
    current_row_terminator: Option<DisplayRowTerminator>,
    /// Embedded-newline terminator inside a `'display` replacement string or
    /// overlay string (e.g. `\n` in `"AB\nCD"` / `"BE\nFO"`), published at the
    /// row's end pen even when earlier glyphs on the same row share the same
    /// covered `buffer_pos`.
    current_row_display_string_terminator: Option<(DisplayRowTerminator, StringRowTerminatorRole)>,
    current_row_progress: Option<CurrentRowProgress>,
    last_newline_ascent: Option<i64>,
    current_row_line_number_cols: usize,
    line_number_cols: i64,
    line_number_pixel_width: i64,
    line_number_row_capacity: i64,
    invisible_entry_starts: Vec<LispCharPos1>,
    last_invisible_span_end: Option<LispCharPos1>,
}

impl WindowRowGeometry {
    pub(super) fn new(text_row_base: usize, text_x: f32, window_top: f32) -> Self {
        Self {
            source_extent: crate::types::WindowSourceExtent::Viewport,
            content_kind: neovm_core::window::SnapshotContentKind::FullPresentation,
            text_row_base: text_row_base as i64,
            body_row_base: text_row_base as i64,
            text_x,
            window_top,
            query_translation_exact: None,
            points: Vec::new(),
            point_rows: (display_point_rows_mode() != DisplayPointRowsMode::Off)
                .then(|| DisplayPointRows { rows: Vec::new() }),
            point_lookup_groups: Vec::new(),
            rows: Vec::new(),
            row_metrics: Vec::new(),
            current_row_first_display_pos: None,
            current_row_last_display_pos: None,
            current_row_end_source: DisplayRowEndSource::Buffer,
            current_row_leading_skip: neovm_core::window::DisplayRowLeadingSkip::None,
            current_row_scrolled_start: None,
            truncated_end_buffer_pos: None,
            current_row_terminator: None,
            current_row_display_string_terminator: None,
            current_row_progress: None,
            last_newline_ascent: None,
            current_row_line_number_cols: 0,
            line_number_cols: 0,
            line_number_pixel_width: 0,
            line_number_row_capacity: 0,
            invisible_entry_starts: Vec::new(),
            last_invisible_span_end: None,
        }
    }

    // Integers in this conservative range remain exact through the nominal
    // grid (at most 256 rows of at most 4096 pixels), its signed correction,
    // and frame/window origin subtraction. Rounded snapshot coordinates alone
    // cannot prove this: subtracting a rounded fractional origin changes phase.
    const QUERY_COORDINATE_BOUND: f32 = 1_048_576.0;
    const QUERY_METRIC_BOUND: f32 = 4096.0;

    fn exact_query_value(value: f32, bound: f32) -> bool {
        value.is_finite() && value.abs() <= bound && value.fract() == 0.0
    }

    pub(super) fn set_query_translation_tracking(
        &mut self,
        enabled: bool,
        text_y: f32,
        default_height: f32,
        default_ascent: f32,
    ) {
        self.query_translation_exact = enabled.then(|| {
            Self::exact_query_value(self.window_top, Self::QUERY_COORDINATE_BOUND)
                && Self::exact_query_value(text_y, Self::QUERY_COORDINATE_BOUND)
                && Self::exact_query_value(default_height, Self::QUERY_METRIC_BOUND)
                && Self::exact_query_value(default_ascent, Self::QUERY_METRIC_BOUND)
        });
    }

    pub(super) fn query_translation_is_exact(&self) -> bool {
        self.query_translation_exact == Some(true)
    }

    pub(super) fn note_query_y(&mut self, y: f32) {
        if self.query_translation_exact == Some(true)
            && !Self::exact_query_value(y, Self::QUERY_COORDINATE_BOUND)
        {
            self.query_translation_exact = Some(false);
        }
    }

    pub(super) fn note_query_metrics(&mut self, height: f32, ascent: f32) {
        if self.query_translation_exact == Some(true)
            && !(Self::exact_query_value(height, Self::QUERY_METRIC_BOUND)
                && Self::exact_query_value(ascent, Self::QUERY_METRIC_BOUND))
        {
            self.query_translation_exact = Some(false);
        }
    }

    pub(super) fn set_content_kind(&mut self, kind: neovm_core::window::SnapshotContentKind) {
        self.content_kind = kind;
        if !kind.has_points() {
            self.point_rows = None;
            self.points.clear();
        }
    }

    pub(super) fn content_kind(&self) -> neovm_core::window::SnapshotContentKind {
        self.content_kind
    }

    pub(super) fn set_body_row_base(&mut self, base: usize) {
        self.body_row_base = base as i64;
    }

    pub(super) fn finish(self, body_origin_y: i64) -> PreparedWindowRows {
        let mut prepared = PreparedWindowRows::with_point_rows(
            self.points,
            self.point_rows,
            self.rows,
            self.body_row_base,
            body_origin_y,
        );
        prepared.trailing_newline_ascent = self.last_newline_ascent;
        prepared.line_number_cols = self.line_number_cols;
        prepared.line_number_pixel_width = self.line_number_pixel_width;
        prepared.line_number_row_capacity = self.line_number_row_capacity;
        prepared.invisible_entry_starts = self.invisible_entry_starts;
        prepared
    }

    /// Seed the body half of this emitter from a prior clean pass (Phase 1
    /// cursor-only replay), in place of walking the buffer. `rows` are the
    /// retained body [`DisplayRowSnapshot`]s and `points` the retained per-span
    /// display points — both are point-INDEPENDENT (they describe where glyphs
    /// render, not where the cursor is), so they replay verbatim. Chrome rows
    /// are appended afterward by the normal chrome path, and the cursor is set
    /// separately for the moved point.
    pub(super) fn seed_cursor_only_body(
        &mut self,
        rows: Vec<DisplayRowSnapshot>,
        points: Vec<DisplayPointSnapshot>,
        point_rows: Option<DisplayPointRows>,
    ) {
        self.rows = rows;
        self.points = points;
        if let Some(point_rows) = point_rows {
            self.point_rows = Some(point_rows);
        }
        self.point_lookup_groups.clear();
        if let Some(frozen) = &mut self.point_rows {
            if !self.points.is_empty() {
                frozen
                    .rows
                    .extend(DisplayPointRows::from_points(std::mem::take(&mut self.points)).rows);
            }
            if !frozen.rows.is_empty() {
                self.point_lookup_groups.push(PointLookupGroup::ReusedRows {
                    start: 0,
                    end: frozen.rows.len(),
                });
            }
        }
    }

    /// Append reused (Phase 2 scroll) body rows + points to the emitter, on top
    /// of the newly-exposed rows the partial walk produced. `finish_snapshot`
    /// sorts rows by index and points by buffer position, so insertion order does
    /// not matter. No `row_metrics` are added (reused grid rows are installed
    /// already-finalized, so the exposed-row finalize pass must not touch them).
    pub(super) fn push_reused_body(
        &mut self,
        rows: Vec<DisplayRowSnapshot>,
        points: Vec<DisplayPointSnapshot>,
        point_rows: Option<DisplayPointRows>,
    ) {
        self.rows.extend(rows);
        let lookup_start = self.point_rows.as_ref().map_or(0, |rows| rows.rows.len());
        if let Some(reused) = point_rows {
            self.point_rows
                .get_or_insert_with(DisplayPointRows::default)
                .rows
                .extend(reused.rows);
        }
        if let Some(frozen) = &mut self.point_rows {
            if !points.is_empty() {
                frozen
                    .rows
                    .extend(DisplayPointRows::from_points(points).rows);
            }
            if frozen.rows.len() > lookup_start {
                self.point_lookup_groups.push(PointLookupGroup::ReusedRows {
                    start: lookup_start,
                    end: frozen.rows.len(),
                });
            }
        } else {
            self.points.extend(points);
        }
    }

    /// Normalize the body rows' snapshot columns to the full walk's convention.
    ///
    /// Every display row starts emitting at the left edge of the text area —
    /// GNU's `display_line` opens each glyph row at `it->first_visible_x` —
    /// so `start_col` is a property of the row itself and not of the row above
    /// it, and `end_col` for a row whose pen never moved (an empty line, whose
    /// only content is its own newline) is that same column.
    ///
    /// This used to re-derive a CHAIN instead: `start_col` = the column where
    /// the PREVIOUS row broke. That was faithful to what the walk published,
    /// because the row transitions opened each output row at the pen of the
    /// row that had just ended, and it was invisible on any row that draws a
    /// glyph — the first glyph moves the output cursor and overwrites it. The
    /// transitions now open a row at the column the walk itself uses
    /// (`DisplayRowLineBreakTransitionPlan::row_start_col`), so the chain is
    /// gone from both sides and reused rows need only agree with the row they
    /// are, not with the row above them.
    pub(super) fn normalize_body_start_cols(&mut self) {
        for row in self.rows.iter_mut() {
            if row.start_buffer_pos.is_none() {
                continue;
            }
            row.start_col = if row.start_x > 0 {
                self.line_number_cols
            } else {
                0
            };
            if row.end_x == row.start_x {
                row.end_col = row.start_col;
            }
        }
    }

    pub(super) fn display_point_len(&self) -> usize {
        self.points.len()
    }

    pub(super) fn truncate_display_points(&mut self, len: usize) {
        self.points.truncate(len);
    }

    pub(super) fn rows(&self) -> &[DisplayRowSnapshot] {
        &self.rows
    }

    pub(super) fn point_for_buffer_pos(&self, pos: LispCharPos1) -> Option<DisplayPointSnapshot> {
        let mut fallback: Option<DisplayPointSnapshot> = None;
        if let Some(frozen) = &self.point_rows {
            for group in &self.point_lookup_groups {
                let (preferred, group_fallback) = match *group {
                    PointLookupGroup::FreshRow { index } => {
                        let mut first_overlay = None;
                        let mut first_non_overlay = None;
                        for point in frozen.rows[index].points_emission_order() {
                            if point.buffer_pos != pos {
                                continue;
                            }
                            if point.role != neovm_core::window::DisplayPointRole::OverlayString {
                                first_non_overlay = Some(point);
                                break;
                            }
                            if first_overlay.is_none() {
                                first_overlay = Some(point);
                            }
                        }
                        (first_non_overlay, first_overlay)
                    }
                    PointLookupGroup::ReusedRows { start, end } => {
                        let first_non_overlay = frozen.rows[start..end]
                            .iter()
                            .flat_map(DisplayPointRow::points)
                            .filter(|point| {
                                point.buffer_pos == pos
                                    && point.role
                                        != neovm_core::window::DisplayPointRole::OverlayString
                            })
                            .min_by_key(|point| (point.buffer_pos, point.row, point.col, point.x));
                        let first_overlay = if first_non_overlay.is_none() {
                            frozen.rows[start..end]
                                .iter()
                                .flat_map(DisplayPointRow::points)
                                .filter(|point| point.buffer_pos == pos)
                                .min_by_key(|point| {
                                    (point.buffer_pos, point.row, point.col, point.x)
                                })
                        } else {
                            None
                        };
                        (first_non_overlay, first_overlay)
                    }
                };
                if preferred.is_some() {
                    return preferred;
                }
                if fallback.is_none() {
                    fallback = group_fallback;
                }
            }
        }
        for point in &self.points {
            if point.buffer_pos != pos {
                continue;
            }
            if point.role != neovm_core::window::DisplayPointRole::OverlayString {
                return Some(point.clone());
            }
            if fallback.is_none() {
                fallback = Some(point.clone());
            }
        }
        fallback
    }

    pub(super) fn point_for_lisp_buffer_pos(
        &self,
        pos: LispCharPos1,
    ) -> Option<DisplayPointSnapshot> {
        self.point_for_buffer_pos(pos)
    }

    /// Rightmost `x + width` among drawn points at `pos` on `row`, so a cursor
    /// anchored immediately after a multi-glyph replacement aligns past its
    /// final glyph rather than its first.
    pub(super) fn last_point_right_edge_for_lisp_buffer_pos_on_row(
        &self,
        row: i64,
        pos: LispCharPos1,
    ) -> Option<i64> {
        let mut right_edge: Option<i64> = None;
        let mut observe = |point: &DisplayPointSnapshot| {
            if point.row == row && point.buffer_pos == pos {
                let end_x = point.x.saturating_add(point.width);
                right_edge = Some(right_edge.map_or(end_x, |cur| cur.max(end_x)));
            }
        };
        if let Some(frozen) = &self.point_rows {
            for frozen_row in &frozen.rows {
                if frozen_row.row() == row {
                    for point in frozen_row.points() {
                        observe(&point);
                    }
                }
            }
        }
        for point in &self.points {
            observe(point);
        }
        right_edge
    }

    /// Maximum rendered glyph height on `row` strictly before `pos`, matching
    /// GNU `it->max_ascent + it->max_descent` at `PT` in `line_bottom_y`
    /// (`src/xdisp.c:1511-1543`). Returns `None` when `pos` is at BOL (no
    /// glyphs precede `pos` on `row`).
    pub(super) fn max_glyph_height_on_row_before_pos(
        &self,
        row: i64,
        pos: LispCharPos1,
    ) -> Option<i64> {
        let mut max_h: Option<i64> = None;
        let mut observe = |point: &DisplayPointSnapshot| {
            if point.row == row
                && point.buffer_pos < pos
                && point.role == neovm_core::window::DisplayPointRole::Glyph
            {
                let h = point.height.max(1);
                max_h = Some(max_h.map_or(h, |cur| cur.max(h)));
            }
        };
        if let Some(frozen) = &self.point_rows {
            for point_row in &frozen.rows {
                if point_row.points().next().is_some_and(|p| p.row == row) {
                    for point in point_row.points() {
                        observe(&point);
                    }
                }
            }
        }
        for point in &self.points {
            observe(point);
        }
        max_h
    }

    pub(super) fn row_metrics(&self) -> &[RowMetricsSnapshot] {
        &self.row_metrics
    }

    pub(super) fn current_row_display_positions(
        &self,
    ) -> (Option<LispCharPos1>, Option<LispCharPos1>) {
        (
            self.current_row_first_display_pos,
            self.current_row_last_display_pos,
        )
    }

    pub(super) fn restore_current_row_display_positions(
        &mut self,
        first: Option<LispCharPos1>,
        last: Option<LispCharPos1>,
    ) {
        self.current_row_first_display_pos = first;
        self.current_row_last_display_pos = last;
        // A restore rewinds the row to a checkpoint taken while it was still
        // being filled, so by construction the row had not ended yet.
        self.current_row_terminator = None;
        self.current_row_display_string_terminator = None;
    }

    pub(super) fn restore_current_row_pen(&mut self, x: f32, col: usize) {
        if let Some(progress) = &mut self.current_row_progress {
            progress.x = (x - self.text_x).round() as i64;
            progress.col = col as i64;
        }
    }

    /// Pen coordinates are relative to the first visible text-area X.
    pub(super) fn current_row_visible_start_position(&self) -> RowVisibleStartPosition {
        match self.current_row_progress {
            Some(progress) => {
                if progress.x <= 0 {
                    RowVisibleStartPosition::AtOrBefore
                } else {
                    RowVisibleStartPosition::After
                }
            }
            None => RowVisibleStartPosition::Unavailable,
        }
    }

    pub(super) fn current_row_has_output(&self) -> bool {
        self.current_row_progress.as_ref().is_some_and(|progress| {
            progress.x != progress.start_x
                || progress.col != progress.start_col
                || self.current_row_first_display_pos.is_some()
                || self.current_row_last_display_pos.is_some()
        })
    }

    pub(super) fn begin_current_row_progress(
        &mut self,
        display_row_index: Option<usize>,
        row: i64,
        col: i64,
        y: i64,
        x: i64,
    ) {
        self.begin_current_row_progress_with_walk_start(display_row_index, row, col, y, x, None);
    }

    pub(super) fn begin_current_row_progress_with_walk_start(
        &mut self,
        display_row_index: Option<usize>,
        row: i64,
        col: i64,
        y: i64,
        x: i64,
        walk_start: Option<LispCharPos1>,
    ) {
        self.current_row_line_number_cols = 0;
        self.current_row_leading_skip = neovm_core::window::DisplayRowLeadingSkip::None;
        self.current_row_scrolled_start = None;
        self.current_row_progress = Some(CurrentRowProgress {
            display_row_index,
            row,
            y,
            col,
            x,
            start_col: col,
            start_x: x,
            walk_start,
        });
    }

    pub(super) fn current_row_line_number_cols(&self) -> usize {
        self.current_row_line_number_cols
    }

    pub(super) fn note_window_line_number_cols(&mut self, cols: i64) {
        self.line_number_cols = self.line_number_cols.max(cols.max(0));
    }

    /// Publish the REALIZED pixel width of the line-number field: the sum of
    /// the leading prefix glyphs' pixel widths after shaping and the padding
    /// fit. A scaled line-number face makes this differ from
    /// `line_number_cols * FRAME_COLUMN_WIDTH` (GNU `it.lnum_pixel_width`).
    pub(super) fn note_window_line_number_pixels(&mut self, pixels: f32) {
        let pixels = pixels.max(0.0).round() as i64;
        self.line_number_pixel_width = self.line_number_pixel_width.max(pixels);
    }

    pub(super) fn note_window_line_number_row_capacity(&mut self, rows: i64) {
        self.line_number_row_capacity = self.line_number_row_capacity.max(rows.max(0));
    }

    /// Record the glyph column count of the line-number prefix rendered in
    /// `TEXT_AREA` for the current row (GNU `maybe_produce_line_number`,
    /// `src/xdisp.c:25717-25730`).
    pub(super) fn note_current_row_line_number_cols(&mut self, cols: usize) {
        self.current_row_line_number_cols = cols;
        self.line_number_cols = self.line_number_cols.max(cols as i64);
        if let Some(progress) = self.current_row_progress.as_mut()
            && progress.col == 0
        {
            let gutter = cols as i64;
            progress.start_col = gutter;
            progress.col = gutter;
        }
    }

    pub(super) fn update_current_row_progress(&mut self, row: i64, col: i64, y: i64, x: i64) {
        match self.current_row_progress.as_mut() {
            Some(progress) if progress.row == row => {
                progress.y = y;
                progress.col = col;
                progress.x = x;
            }
            _ => self.begin_current_row_progress(None, row, col, y, x),
        }
    }

    pub(super) fn note_display_buffer_pos(&mut self, buffer_pos: LispCharPos1) {
        if self.current_row_first_display_pos.is_none() {
            self.current_row_first_display_pos = Some(buffer_pos);
        }
        self.current_row_last_display_pos = Some(buffer_pos);
    }

    pub(super) fn note_display_string_row_end(
        &mut self,
        buffer_pos: LispCharPos1,
        cell: Option<super::DisplayRowTerminatorCell>,
    ) {
        self.note_display_buffer_pos(buffer_pos);
        self.current_row_end_source = DisplayRowEndSource::DisplayStringNewline;
        self.current_row_display_string_terminator = cell.map(|cell| {
            (
                DisplayRowTerminator::new(buffer_pos, cell),
                StringRowTerminatorRole::DisplayString,
            )
        });
    }

    pub(super) fn note_display_string_wrap(&mut self, buffer_pos: LispCharPos1) {
        self.note_display_buffer_pos(buffer_pos);
        self.current_row_end_source = DisplayRowEndSource::DisplayStringWrap;
    }

    pub(super) fn note_overlay_string_row_end(
        &mut self,
        buffer_pos: LispCharPos1,
        kind: crate::display_origin::OverlayStringKind,
        cell: Option<super::DisplayRowTerminatorCell>,
        continues_replacement: bool,
    ) {
        use crate::display_origin::OverlayStringKind;
        self.note_display_buffer_pos(buffer_pos);
        self.current_row_end_source = match (kind, continues_replacement) {
            (OverlayStringKind::Before, false) => DisplayRowEndSource::OverlayBeforeString,
            (OverlayStringKind::After, false) => DisplayRowEndSource::OverlayAfterString,
            (OverlayStringKind::Before, true) => {
                DisplayRowEndSource::OverlayBeforeStringReplacement
            }
            (OverlayStringKind::After, true) => DisplayRowEndSource::OverlayAfterStringReplacement,
        };
        if let Some(cell) = cell {
            self.current_row_display_string_terminator = Some((
                DisplayRowTerminator::new(buffer_pos, cell),
                StringRowTerminatorRole::OverlayString,
            ));
        }
    }

    /// Where the walk stood when the current row began.
    pub(super) fn current_row_walk_start(&self) -> Option<LispCharPos1> {
        self.current_row_progress.as_ref()?.walk_start
    }

    /// Record where this row's WALK began, for a row whose first drawn glyph is
    /// not its first position.
    ///
    /// GNU takes a row's start before it does anything about the hscroll:
    /// `row->start = it->start` (src/xdisp.c:25857), and only then
    /// `move_it_in_display_line_to (it, ZV, it->first_visible_x, MOVE_TO_POS |
    /// MOVE_TO_X)` skips the columns scrolled off the left (:25878-25890).
    /// `it->start` is the previous row's end (`it->start = row->end`,
    /// src/xdisp.c:26855), so a truncating row hscrolled by any amount still
    /// starts at its LINE start -- measured, GNU Emacs 31.0.90: `vertical-motion
    /// 0` answers 202 for a line starting at 202 at hscroll 0, 5, 20 and 100
    /// alike (`scripts/l212-marker-column-probe.el`).
    ///
    /// Deliberately narrower than [`Self::note_display_buffer_pos`]: the start
    /// position does not contribute a drawn glyph end.
    pub(super) fn note_row_walk_start(&mut self, buffer_pos: LispCharPos1) {
        if self.current_row_first_display_pos.is_none() {
            self.current_row_first_display_pos = Some(buffer_pos);
        }
    }

    /// Record where a horizontally-scrolled row began before hscroll clipped
    /// its left edge. Horizontal scroll dominates any invisible leading prefix
    /// on the same row so `position_hidden_by_hscroll` stays true when hscroll
    /// clipped the row's left edge.
    pub(super) fn note_row_hscroll_start(&mut self, buffer_pos: LispCharPos1) {
        if self.current_row_first_display_pos.is_none() {
            self.current_row_first_display_pos = Some(buffer_pos);
        }
        self.current_row_leading_skip = neovm_core::window::DisplayRowLeadingSkip::Hscroll;
    }

    /// Record how the visible part of a scrolled line begins.
    pub(super) fn note_row_scrolled_start(
        &mut self,
        scrolled_start: neovm_core::window::ScrolledLineStart,
    ) {
        self.current_row_scrolled_start = Some(scrolled_start);
    }

    /// Record where a row's leading invisible-text prefix began. Unlike
    /// [`Self::note_row_hscroll_start`], these skipped characters are NOT
    /// hidden by hscroll: GNU `display_line` records `row->start = it->start`
    /// (`src/xdisp.c:25874`) before skipping them, and `pos_visible_p`
    /// (`src/xdisp.c:1808-1813`) overshoots to the row's first visible glyph.
    pub(super) fn note_row_invisible_prefix_start(&mut self, buffer_pos: LispCharPos1) {
        if self.current_row_first_display_pos.is_none() {
            // If the immediately preceding row ended in an overlay
            // `before-string` at this exact anchor, GNU's `handle_invisible_prop`
            // advanced past the stacked position before `display_line` opened
            // this row with `row->start = it->start` (`src/xdisp.c:25874`), so
            // this row starts at its first visible buffer character rather than
            // repeating the anchor.
            let preceded_by_before_string_at_anchor = self.rows.last().is_some_and(|prev| {
                prev.end_source.is_overlay_before_string()
                    && prev.end_buffer_pos == Some(buffer_pos)
            });
            if !preceded_by_before_string_at_anchor {
                self.current_row_first_display_pos = Some(buffer_pos);
                self.current_row_leading_skip =
                    neovm_core::window::DisplayRowLeadingSkip::Invisible;
            } else if let Some(progress) = self.current_row_progress.as_mut()
                && progress.walk_start == Some(buffer_pos)
            {
                // Clear `walk_start` too so `push_text_row` does not pull
                // `start_buffer_pos` back to the preceding before-string anchor
                // instead of this row's first visible buffer character.
                progress.walk_start = None;
            }
        }
    }

    /// Record the first buffer charpos of a contiguous invisible span skipped
    /// during the walk. Adjacent invisible runs collapse onto the first run's
    /// entry charpos, matching GNU `it_props` (`src/xdisp.c:1012-1022`) running
    /// `handle_fontified_prop` (`src/xdisp.c:4667-4688`) once before
    /// `handle_invisible_prop` (`src/xdisp.c:5206-5244`) skips the entire
    /// contiguous invisible region.
    pub(super) fn note_invisible_fontification_stop(
        &mut self,
        start: LispCharPos1,
        end: LispCharPos1,
    ) {
        if self.last_invisible_span_end != Some(start) {
            self.invisible_entry_starts.push(start);
        }
        self.last_invisible_span_end = Some(end);
    }

    /// Publish the screen column a truncation `$` or continuation `\` covers,
    /// standing in for the buffer position the walk had reached there.
    ///
    /// See [`neovm_core::window::DisplayPointRole`] for the GNU model this
    /// mirrors. Two things this deliberately does NOT do, both because the
    /// marker owns no position of its own:
    ///
    /// * it does not touch the row's first/last display positions, so a marker
    ///   changes neither `start_buffer_pos` (which is the walk's start, above)
    ///   nor `end_buffer_pos`;
    /// * it publishes with [`DisplayPointRole::OverlaidMarker`], so
    ///   `point_for_buffer_pos` prefers a drawn glyph for the same position and
    ///   reaches the marker only when nothing drew one.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_overlaid_marker_point(
        &mut self,
        buffer_pos: LispCharPos1,
        glyph_x: f32,
        glyph_y: f32,
        width: f32,
        height: f32,
        row: i64,
        col: usize,
    ) {
        self.note_query_y(glyph_y);
        self.note_query_metrics(height, 0.0);
        if !self.content_kind.has_points() {
            return;
        }
        self.points.push(DisplayPointSnapshot {
            role: neovm_core::window::DisplayPointRole::OverlaidMarker,
            buffer_pos,
            x: (glyph_x - self.text_x).round() as i64,
            y: (glyph_y - self.window_top).round() as i64,
            width: width.max(0.0).round() as i64,
            height: height.max(1.0).round() as i64,
            row,
            col: col as i64,
        });
    }

    /// Record that this row ends at a buffer position which draws no glyph of
    /// its own -- GNU's `it->eol_pos`.
    ///
    /// This is the row's end in both senses at once: it is the row's last
    /// display position (so `end_buffer_pos`, and through it `window-end` and
    /// the screen-line motion goal stops, are unchanged) AND the position that
    /// owns every screen column past the row's last glyph. Only
    /// [`Self::push_text_row`] turns it into a display point, so a row cannot
    /// be closed having recorded a terminator and published no slot for it.
    pub(super) fn note_row_terminator(&mut self, terminator: DisplayRowTerminator) {
        self.note_display_buffer_pos(terminator.pos);
        if terminator.cell.ascent > 0.0 {
            self.last_newline_ascent = Some(terminator.cell.ascent.round() as i64);
        }
        self.current_row_terminator = Some(terminator);
    }

    /// Publish the slot of a recorded terminator, unless the row already draws
    /// a glyph at that position.
    ///
    /// The guard is not an optimisation: a row whose terminator coincides with
    /// a drawn glyph -- the accessible end of the buffer, where
    /// `push_text_insertion_boundary` has already published one -- must keep
    /// exactly one point per position, because `point_for_buffer_pos` binary
    /// searches `points` and `point_at_coords` takes the last point at or
    /// before a column.
    fn publish_row_terminator_slot(
        &mut self,
        progress: &CurrentRowProgress,
        row_height: f32,
    ) -> Option<(i64, i64, i64, LispCharPos1)> {
        if !self.content_kind.has_points() {
            self.current_row_display_string_terminator = None;
            self.current_row_terminator = None;
            return None;
        }
        if let Some((terminator, terminator_role)) =
            self.current_row_display_string_terminator.take()
        {
            if !self.points.iter().any(|point| {
                point.row == progress.row
                    && point.x == progress.x
                    && point.col == progress.col
                    && point.buffer_pos == terminator.pos
            }) {
                self.points.push(DisplayPointSnapshot {
                    role: terminator_role.point_role(),
                    buffer_pos: terminator.pos,
                    x: progress.x,
                    y: progress.y,
                    width: terminator.cell.width.max(0.0).round() as i64,
                    height: row_height.max(terminator.cell.height).max(1.0).round() as i64,
                    row: progress.row,
                    col: progress.col,
                });
                return Some((progress.row, progress.x, progress.col, terminator.pos));
            }
            return None;
        }
        let Some(terminator) = self.current_row_terminator.take() else {
            return None;
        };
        if self.points.iter().any(|point| {
            point.row == progress.row
                && point.buffer_pos == terminator.pos
                && point.role.is_position()
        }) {
            return None;
        }
        self.points.push(DisplayPointSnapshot {
            role: neovm_core::window::DisplayPointRole::InsertionBoundary,
            buffer_pos: terminator.pos,
            x: progress.x,
            y: progress.y,
            width: terminator.cell.width.max(0.0).round() as i64,
            height: row_height.max(terminator.cell.height).max(1.0).round() as i64,
            row: progress.row,
            col: progress.col,
        });
        None
    }

    #[inline]
    pub(super) fn reserve_points(&mut self, additional: usize) {
        if self.content_kind.has_points() {
            self.points.reserve(additional);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_display_point(
        &mut self,
        buffer_pos: LispCharPos1,
        glyph_x: f32,
        glyph_y: f32,
        width: f32,
        height: f32,
        row: i64,
        col: usize,
    ) {
        self.note_display_buffer_pos(buffer_pos);
        self.note_query_y(glyph_y);
        self.note_query_metrics(height, 0.0);
        if !self.content_kind.has_points() {
            return;
        }
        self.points.push(DisplayPointSnapshot {
            role: neovm_core::window::DisplayPointRole::Glyph,
            buffer_pos,
            x: crate::glyph_advance::round_signed_px_i64(glyph_x - self.text_x),
            y: crate::glyph_advance::round_signed_px_i64(glyph_y - self.window_top),
            width: crate::glyph_advance::round_non_negative_px_i64(width.max(0.0)),
            height: crate::glyph_advance::round_non_negative_px_i64(height.max(1.0)),
            row,
            col: col as i64,
        });
    }

    /// Record a contiguous ASCII text run of `count` uniform-advance glyphs
    /// starting at `start_buffer_pos` on `row`, hoisting constant geometry
    /// projections and returning in O(1) when display points are omitted.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_contiguous_text_display_points(
        &mut self,
        start_buffer_pos: LispCharPos1,
        start_x: f32,
        glyph_y: f32,
        char_width: f32,
        height: f32,
        row: usize,
        start_col: usize,
        count: usize,
    ) {
        if count == 0 {
            return;
        }
        self.note_display_buffer_pos(start_buffer_pos);
        if count > 1 {
            let last_pos =
                LispCharPos1::new(start_buffer_pos.as_i64().saturating_add((count - 1) as i64));
            self.note_display_buffer_pos(last_pos);
        }
        self.note_query_y(glyph_y);
        self.note_query_metrics(height, 0.0);
        if !self.content_kind.has_points() {
            return;
        }
        let output_row = self.text_row_base + row as i64;
        let base_col = start_col.saturating_add(self.current_row_line_number_cols) as i64;
        let y = crate::glyph_advance::round_signed_px_i64(glyph_y - self.window_top);
        let width = crate::glyph_advance::round_non_negative_px_i64(char_width.max(0.0));
        let height = crate::glyph_advance::round_non_negative_px_i64(height.max(1.0));
        let start_buf = start_buffer_pos.as_i64();
        self.points.reserve(count);
        let mut x_px = start_x;
        for i in 0..count {
            self.points.push(DisplayPointSnapshot {
                role: neovm_core::window::DisplayPointRole::Glyph,
                buffer_pos: LispCharPos1::new(start_buf + i as i64),
                x: crate::glyph_advance::round_signed_px_i64(x_px - self.text_x),
                y,
                width,
                height,
                row: output_row,
                col: base_col + i as i64,
            });
            x_px += char_width;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_text_display_point(
        &mut self,
        buffer_pos: LispCharPos1,
        glyph_x: f32,
        glyph_y: f32,
        width: f32,
        height: f32,
        row: usize,
        col: usize,
    ) {
        self.push_display_point(
            buffer_pos,
            glyph_x,
            glyph_y,
            width,
            height,
            self.text_row_base + row as i64,
            col.saturating_add(self.current_row_line_number_cols),
        );
    }

    /// Publish a position the hscroll hides, at its x left of the text area
    /// (GNU `pos_visible_p` on an hscrolled line).  Unlike a drawn glyph it
    /// is not the row's first or last display position: the row still starts
    /// at its line start and ends at its last drawn glyph.
    ///
    /// `line_x` is relative to the text area's left edge, not to the content
    /// origin: GNU's iterator has not produced a line number while it skips
    /// the hscrolled columns, so the reported x carries no gutter (GNU 31.1:
    /// -24 with or without `display-line-numbers' for a position three
    /// columns left of the hscroll).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_text_hidden_display_point(
        &mut self,
        buffer_pos: LispCharPos1,
        line_x: f32,
        glyph_y: f32,
        width: f32,
        height: f32,
        row: usize,
        col: i64,
        role: neovm_core::window::DisplayPointRole,
    ) {
        self.note_query_y(glyph_y);
        self.note_query_metrics(height, 0.0);
        if !self.content_kind.has_points() {
            return;
        }
        self.points.push(DisplayPointSnapshot {
            role,
            buffer_pos,
            x: line_x.round() as i64,
            y: (glyph_y - self.window_top).round() as i64,
            width: width.max(0.0).round() as i64,
            height: height.max(1.0).round() as i64,
            row: self.text_row_base + row as i64,
            col,
        });
    }

    /// [`Self::push_overlaid_marker_point`] for a BODY row, whose row index is
    /// relative to the window's first text row.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_text_overlaid_marker_point(
        &mut self,
        buffer_pos: LispCharPos1,
        glyph_x: f32,
        glyph_y: f32,
        width: f32,
        height: f32,
        row: usize,
        col: usize,
    ) {
        self.push_overlaid_marker_point(
            buffer_pos,
            glyph_x,
            glyph_y,
            width,
            height,
            self.text_row_base + row as i64,
            col,
        );
    }

    /// Publish one glyph slot of an overlay `before-string` or `after-string`
    /// attached at `buffer_pos` on a BODY row and, when `string_pos` is
    /// present, return the matching [`PresentedDisplayStringGlyph`] using the
    /// exact same published `(row, x, col)` coordinates.
    ///
    /// Shared by both canonical layout (`WindowOutputEmitter`) and the
    /// offscreen prepared-body path (`prepared_body.rs`) so both paths follow
    /// one contract.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_text_overlay_string_point(
        &mut self,
        buffer_pos: LispCharPos1,
        glyph_x: f32,
        glyph_y: f32,
        width: f32,
        height: f32,
        row: usize,
        col: usize,
        string_pos: Option<super::DisplayStringGlyphPos>,
    ) -> Option<neovm_core::window::PresentedDisplayStringGlyph> {
        self.note_query_y(glyph_y);
        self.note_query_metrics(height, 0.0);
        if !self.content_kind.has_points() {
            return None;
        }
        let row_i64 = self.text_row_base + row as i64;
        let x = (glyph_x - self.text_x).round() as i64;
        let end_x = (glyph_x + width.max(0.0) - self.text_x).round() as i64;
        let y = (glyph_y - self.window_top).round() as i64;
        let height_i64 = height.max(1.0).round() as i64;
        let col_i64 = col.saturating_add(self.current_row_line_number_cols) as i64;
        self.points.push(DisplayPointSnapshot {
            role: neovm_core::window::DisplayPointRole::OverlayString,
            buffer_pos,
            x,
            y,
            width: end_x.saturating_sub(x).max(0),
            height: height_i64,
            row: row_i64,
            col: col_i64,
        });
        string_pos.map(|pos| neovm_core::window::PresentedDisplayStringGlyph {
            row: row_i64,
            x,
            col: col_i64,
            buffer_pos,
            string_index: pos.string_index,
            charpos: pos.charpos,
        })
    }

    /// Publish a visible insertion boundary that has row geometry but no
    /// source glyph of its own, such as end-of-buffer.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_text_insertion_boundary(
        &mut self,
        buffer_pos: LispCharPos1,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        row: usize,
        col: usize,
    ) {
        self.push_text_display_point(buffer_pos, x, y, width, height, row, col);
        if let Some(point) = self.points.last_mut() {
            point.role = neovm_core::window::DisplayPointRole::InsertionBoundary;
        }
    }

    /// Publish an EOB insertion boundary on a virtual continuation row opened
    /// by a multi-line EOB overlay string without marking that virtual row as
    /// owning a buffer source span (`start_buffer_pos`/`end_buffer_pos` stay
    /// `None` so vertical motion preserves physical source-row distances).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_sourceless_text_insertion_boundary(
        &mut self,
        buffer_pos: LispCharPos1,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        row: usize,
        col: usize,
    ) {
        self.note_query_y(y);
        self.note_query_metrics(height, 0.0);
        if !self.content_kind.has_points() {
            return;
        }
        self.points.push(DisplayPointSnapshot {
            role: neovm_core::window::DisplayPointRole::InsertionBoundary,
            buffer_pos,
            x: (x - self.text_x).round() as i64,
            y: (y - self.window_top).round() as i64,
            width: width.max(0.0).round() as i64,
            height: height.max(1.0).round() as i64,
            row: self.text_row_base + row as i64,
            col: col.saturating_add(self.current_row_line_number_cols) as i64,
        });
    }

    pub(super) fn current_display_text_row_index(&self) -> usize {
        self.current_row_progress
            .and_then(|progress| progress.display_row_index)
            .expect("text row must have display row progress before finishing")
    }

    pub(super) fn current_output_row(&self) -> Option<i64> {
        self.current_row_progress.map(|progress| progress.row)
    }

    pub(super) fn note_truncated_end(&mut self, end: LispCharPos1) {
        self.truncated_end_buffer_pos = Some(end);
    }

    /// Whether the current or a previously emitted row has reached or passed
    /// `target` (including a right-truncated tail). Returns `false` when
    /// `target` was a zero-glyph character skipped right at a wrap boundary so
    /// both `Position` queries and `RowsUntil`/`PixelsUntil` stops allow the
    /// following continuation row to render and own `target`.
    pub(super) fn has_covered_target(&self, target: LispCharPos1) -> bool {
        self.current_row_last_display_pos
            .is_some_and(|end| end >= target)
            || self
                .truncated_end_buffer_pos
                .is_some_and(|end| end >= target)
            || self
                .current_row_progress
                .and_then(|progress| progress.walk_start)
                .is_some_and(|start| start > target)
            || self.rows.last().is_some_and(|row| {
                row.truncated_end_buffer_pos
                    .or(row.end_buffer_pos)
                    .is_some_and(|end| end >= target)
                    || row.start_buffer_pos.is_some_and(|start| start > target)
            })
    }

    pub(super) fn push_text_row(
        &mut self,
        metrics: DisplayTextRowMetrics,
    ) -> Option<(i64, i64, i64, LispCharPos1)> {
        let DisplayTextRowMetrics {
            y: row_y_start,
            height: row_height,
            ascent: row_ascent,
            line_spacing,
        } = metrics;
        self.note_query_y(row_y_start);
        self.note_query_metrics(row_height, row_ascent);
        if self.rows.len() >= 256 {
            self.query_translation_exact = self.query_translation_exact.map(|_| false);
        }
        let row_progress = self
            .current_row_progress
            .take()
            .expect("text row must have live output progress before finishing");
        // GNU's `display_line` gives the row its own end before the row is
        // handed on (`it->eol_pos`, then `find_row_edges`); doing it here means
        // the slot is part of closing a row rather than a step a caller can
        // forget. The push must precede the `take()`s below, which clear the
        // row's first/last display positions.
        // Record whether this row closed on a rendered buffer newline break
        // BEFORE `publish_row_terminator_slot` consumes `current_row_terminator`.
        let ended_at_buffer_newline = self.current_row_terminator.is_some();
        let emitted_display_string_end =
            self.publish_row_terminator_slot(&row_progress, row_height);
        if let Some(point_rows) = &mut self.point_rows {
            if !self.points.is_empty() {
                let index = point_rows.rows.len();
                point_rows
                    .rows
                    .push(DisplayPointRow::from_points_reusing(&mut self.points));
                self.point_lookup_groups
                    .push(PointLookupGroup::FreshRow { index });
            }
        }
        let first_display_pos = self.current_row_first_display_pos.take();
        let last_display_pos = self.current_row_last_display_pos.take();
        let mut leading_skip = std::mem::take(&mut self.current_row_leading_skip);
        let scrolled_start = self.current_row_scrolled_start.take();
        let start_buffer_pos = match (first_display_pos, row_progress.walk_start) {
            (Some(first), Some(walk_start)) if walk_start < first => {
                if leading_skip == neovm_core::window::DisplayRowLeadingSkip::None {
                    leading_skip = neovm_core::window::DisplayRowLeadingSkip::Invisible;
                }
                Some(walk_start)
            }
            (first, _) => first,
        };
        let mut end_source = std::mem::take(&mut self.current_row_end_source);
        if ended_at_buffer_newline && end_source == DisplayRowEndSource::Buffer {
            end_source = DisplayRowEndSource::BufferNewline;
        }
        self.rows.push(DisplayRowSnapshot {
            row: row_progress.row,
            y: row_progress.y,
            height: row_height.max(0.0).round() as i64,
            extra_line_spacing: line_spacing.max(0.0).round() as i64,
            start_x: row_progress.start_x,
            start_col: row_progress.start_col,
            end_x: row_progress.x,
            end_col: row_progress.col,
            start_buffer_pos,
            end_buffer_pos: last_display_pos,
            end_source,
            leading_skip,
            scrolled_start,
            truncated_end_buffer_pos: self.truncated_end_buffer_pos.take(),
            // Fringe bitmaps are stamped onto the matrix row after the walk
            // that pushes this snapshot row, so they are filled in later from
            // the finished matrix (`fringe_snapshot::publish_row_fringe_bitmaps`).
            fringe: Default::default(),
        });
        self.row_metrics.push(RowMetricsSnapshot::new(
            row_progress
                .display_row_index
                .expect("text row must have display row progress before recording metrics"),
            row_progress.row.max(0) as usize,
            row_y_start,
            row_height.max(1.0),
            row_ascent.max(0.0).min(row_height.max(1.0)),
        ));
        emitted_display_string_end
    }

    fn push_chrome_row(&mut self, row: DisplayRowSnapshot) {
        self.rows.push(row);
    }

    /// Seed the chrome rows a SKIPPED chrome walk would have pushed. Same
    /// destination as [`Self::push_chrome_row`], so `finish_snapshot` (which
    /// sorts by row index) cannot tell a reused chrome row from a walked one.
    pub(super) fn push_reused_chrome(&mut self, rows: Vec<DisplayRowSnapshot>) {
        self.rows.extend(rows);
    }

    pub(super) fn push_chrome_row_progress(&mut self, progress: DisplayRowOutputProgress) {
        let row_progress = self
            .current_row_progress
            .take()
            .expect("chrome row must have live output progress before finishing");
        self.push_chrome_row(DisplayRowSnapshot {
            row: row_progress.row,
            y: row_progress.y,
            height: progress.height().round() as i64,
            extra_line_spacing: 0,
            start_x: row_progress.start_x,
            start_col: row_progress.start_col,
            end_x: row_progress.x,
            end_col: row_progress.col,
            start_buffer_pos: None,
            end_buffer_pos: None,
            end_source: DisplayRowEndSource::Buffer,
            leading_skip: neovm_core::window::DisplayRowLeadingSkip::None,
            scrolled_start: None,
            truncated_end_buffer_pos: None,
            fringe: Default::default(),
        });
    }
}

#[cfg(test)]
#[path = "tests/row_geometry_test.rs"]
mod tests;

#[cfg(test)]
#[path = "row_geometry/tests/lookup_test.rs"]
mod lookup_test;
