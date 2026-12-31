//! Mutable output window state owned while layout builds a frame snapshot.

use crate::bidi::{ParagraphDirection, ParagraphDirections};
use crate::display_cursor::{CursorVisualColumnResolutionContext, CursorVisualColumnRows};
use crate::display_row::finalizer::GlyphRowFinalizationContext;
use crate::output::row_request::{
    DisplayCurrentRowMutation, DisplayWindowRowMutation, DisplayWindowRowsMutation,
    OutputCompleteRowInstallRequest, OutputRowBeginRequest, OutputRowLifecycleRequest,
    OutputRowMetricsRequest,
};
use crate::output::window_request::{
    OutputWindowLifecycleRequest, OutputWindowRowCapacity, TerminalBorderColumn,
};
use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
use neomacs_display_protocol::frame_glyphs::PhysCursor;
use neomacs_display_protocol::glyph_matrix::MatrixRow;
use neomacs_display_protocol::glyph_matrix::{
    GlyphMatrix, GlyphRow, TextGeometryUnits, WindowMatrixEntry,
};
use neomacs_display_protocol::types::{DisplayWindowId, Rect};

#[cfg(test)]
#[path = "window_state/tests/bidi_role_selection_test.rs"]
mod bidi_role_selection_tests;

/// Owned by one exclusive frame-build attempt, never shared across mutators.
/// Numeric publication boundary and inactive-window geometry saved before an
/// attempt begins. An active grid belongs solely to the failed attempt.
pub(crate) struct OutputSourceWindowCheckpoint {
    windows_len: usize,
    current_window_id: u64,
    current_pixel_bounds: Rect,
    current_text_pixel_bounds: Rect,
    current_text_clip_bounds: Rect,
    current_selected: bool,
    current_row: usize,
    current_bidi_paragraph_directions: ParagraphDirections,
    current_text_geometry_units: TextGeometryUnits,
    current_terminal_border: TerminalBorderColumn,
}

/// Completed GNU automatic-mini observation, owned only by this output attempt.
/// This never changes the public row matrix or text-extent query.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum AutomaticMiniTailHeight {
    #[default]
    CurrentRow,
    TruncatedLineStop {
        height_px: neomacs_display_protocol::types::Px,
    },
    ZeroMetricsTruncatedEnd {
        height_px: neomacs_display_protocol::types::Px,
    },
}

static_assertions::assert_impl_all!(AutomaticMiniTailHeight: Copy, Send, Sync);
const _: () =
    assert!(std::mem::size_of::<AutomaticMiniTailHeight>() == 2 * std::mem::size_of::<f32>());

pub(crate) struct OutputWindowBuildState {
    windows: Vec<OutputWindowGridEntry>,
    current_row_grid: Option<OutputWindowRowGrid>,
    current_window_id: u64,
    current_pixel_bounds: Rect,
    current_text_pixel_bounds: Rect,
    current_text_clip_bounds: Rect,
    current_selected: bool,
    current_row: usize,
    /// The paragraph direction of the window being built (GNU
    /// `it->paragraph_embedding` read from the displayed buffer's
    /// `bidi-display-reordering` / `bidi-paragraph-direction`).
    current_bidi_paragraph_directions: ParagraphDirections,
    /// Terminal-cell or pixel geometry for this window's cursor math.
    current_text_geometry_units: TextGeometryUnits,
    current_terminal_border: TerminalBorderColumn,
}

impl OutputWindowBuildState {
    pub(crate) fn new() -> Self {
        Self {
            windows: Vec::new(),
            current_row_grid: None,
            current_window_id: 0,
            current_pixel_bounds: Rect::new(0.0, 0.0, 0.0, 0.0),
            current_text_pixel_bounds: Rect::new(0.0, 0.0, 0.0, 0.0),
            current_text_clip_bounds: Rect::new(0.0, 0.0, 0.0, 0.0),
            current_selected: false,
            current_row: 0,
            current_bidi_paragraph_directions: ParagraphDirections::default(),
            current_text_geometry_units: TextGeometryUnits::default(),
            current_terminal_border: TerminalBorderColumn::Absent,
        }
    }

    #[inline]
    pub(crate) fn capture_source_attempt_checkpoint(&self) -> OutputSourceWindowCheckpoint {
        assert!(
            self.current_row_grid.is_none(),
            "a source attempt must begin between completed windows"
        );
        OutputSourceWindowCheckpoint {
            windows_len: self.windows.len(),
            current_window_id: self.current_window_id,
            current_pixel_bounds: self.current_pixel_bounds,
            current_text_pixel_bounds: self.current_text_pixel_bounds,
            current_text_clip_bounds: self.current_text_clip_bounds,
            current_selected: self.current_selected,
            current_row: self.current_row,
            current_bidi_paragraph_directions: self.current_bidi_paragraph_directions,
            current_text_geometry_units: self.current_text_geometry_units,
            current_terminal_border: self.current_terminal_border,
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn restore_source_attempt_checkpoint(
        &mut self,
        checkpoint: OutputSourceWindowCheckpoint,
    ) {
        assert_eq!(
            self.windows.len(),
            checkpoint.windows_len,
            "source horizon retry must precede completed window publication"
        );
        self.restore_leaf_attempt_checkpoint(checkpoint);
    }

    /// Reject one leaf even when its tail already closed the speculative grid.
    /// Previously completed siblings retain their original row ownership.
    #[cold]
    #[inline(never)]
    pub(crate) fn restore_leaf_attempt_checkpoint(
        &mut self,
        checkpoint: OutputSourceWindowCheckpoint,
    ) {
        assert!(
            self.windows.len() >= checkpoint.windows_len,
            "a leaf attempt must not remove completed sibling windows"
        );
        self.windows.truncate(checkpoint.windows_len);
        self.current_row_grid = None;
        self.current_window_id = checkpoint.current_window_id;
        self.current_pixel_bounds = checkpoint.current_pixel_bounds;
        self.current_text_pixel_bounds = checkpoint.current_text_pixel_bounds;
        self.current_text_clip_bounds = checkpoint.current_text_clip_bounds;
        self.current_selected = checkpoint.current_selected;
        self.current_row = checkpoint.current_row;
        self.current_bidi_paragraph_directions = checkpoint.current_bidi_paragraph_directions;
        self.current_text_geometry_units = checkpoint.current_text_geometry_units;
        self.current_terminal_border = checkpoint.current_terminal_border;
    }

    /// The window owning the currently open (unpublished) row grid, if any.
    #[inline]
    pub(crate) fn unpublished_window_grid_owner(&self) -> Option<u64> {
        self.current_row_grid
            .as_ref()
            .map(|_| self.current_window_id)
    }

    /// Drop the row grid of an unpublished (discarded) window attempt.
    ///
    /// A live visibility/point retry re-enters the window producer before the
    /// discarded attempt's `End` lifecycle. Its grid was never pushed into
    /// `windows`, so nothing references it, and the next `Begin` would replace
    /// it anyway; dropping it here lets a bounded source retry capture its
    /// checkpoint between completed windows. Only the SAME window's discarded
    /// grid may be dropped — an open grid of another window is published row
    /// content, not a discarded attempt.
    pub(crate) fn discard_unpublished_window_grid(&mut self, window_id: u64) {
        debug_assert!(
            self.current_row_grid.is_none() || self.current_window_id == window_id,
            "only the same window's unpublished grid may be discarded"
        );
        self.current_row_grid = None;
    }

    pub(crate) fn reset(&mut self) {
        self.windows.clear();
        self.current_row_grid = None;
        self.current_window_id = 0;
        self.current_selected = false;
        self.current_row = 0;
        self.current_bidi_paragraph_directions = ParagraphDirections::default();
        self.current_text_geometry_units = TextGeometryUnits::default();
        self.current_terminal_border = TerminalBorderColumn::Absent;
    }

    pub(crate) fn install_window_lifecycle(&mut self, request: OutputWindowLifecycleRequest) {
        match request {
            OutputWindowLifecycleRequest::Begin(begin) => {
                self.current_row_grid = Some(
                    OutputWindowRowGrid::new(begin.nrows, begin.ncols)
                        .with_row_capacity(begin.row_capacity)
                        .with_content_kind(begin.content_kind),
                );
                self.current_window_id = begin.window_id;
                self.current_pixel_bounds = begin.pixel_bounds;
                self.current_text_pixel_bounds = begin.text_pixel_bounds;
                self.current_text_clip_bounds = begin.text_clip_bounds;
                self.current_selected = begin.selected;
                self.current_row = 0;
                self.current_bidi_paragraph_directions = begin.bidi_paragraph_directions;
                self.current_text_geometry_units = begin.text_geometry_units;
                self.current_terminal_border = begin.terminal_border;
            }
            OutputWindowLifecycleRequest::End => {
                if let Some(grid) = self.current_row_grid.take() {
                    self.windows.push(OutputWindowGridEntry::new(
                        self.current_window_id,
                        grid,
                        self.current_pixel_bounds,
                        self.current_text_pixel_bounds,
                        self.current_text_clip_bounds,
                        self.current_selected,
                    ));
                }
            }
        }
    }

    pub(crate) fn install_row_lifecycle(
        &mut self,
        request: OutputRowLifecycleRequest,
        phys_cursor: Option<&mut PhysCursor>,
    ) {
        match request {
            OutputRowLifecycleRequest::Begin(begin) => self.begin_current_row(begin),
            OutputRowLifecycleRequest::AbandonEmptyBegin { row } => {
                if let Some(grid) = self.current_row_grid.as_mut() {
                    grid.abandon_empty_begin(row);
                }
            }
            OutputRowLifecycleRequest::Complete(complete) => {
                self.install_complete_row(complete, phys_cursor);
            }
            OutputRowLifecycleRequest::Metrics { row, metrics } => {
                self.write_row_metrics_at(row, metrics);
            }
            OutputRowLifecycleRequest::Finalize { row } => {
                self.finalize_output_row(row, phys_cursor)
            }
            OutputRowLifecycleRequest::Cursor { row, col, style } => {
                self.write_row_cursor(row, col, style);
            }
        }
    }

    fn edit_current_row<R>(&mut self, f: impl FnOnce(&mut GlyphRow) -> R) -> Option<R> {
        let grid = self.current_row_grid.as_mut()?;
        let row = grid.row_mut(self.current_row)?;
        Some(f(row))
    }

    pub(crate) fn set_current_row_paragraph_direction(
        &mut self,
        direction: crate::glyph_row_writer::ResolvedRowParagraphDirection,
    ) {
        let row = self.current_row;
        if let Some(slot) = self
            .current_row_grid
            .as_mut()
            .and_then(|grid| grid.pending_paragraph_directions.get_mut(row))
        {
            *slot = Some(direction);
        }
    }

    pub(crate) fn resolve_current_row_paragraph_direction(
        &mut self,
    ) -> Option<crate::glyph_row_writer::ResolvedRowParagraphDirection> {
        let row = self.current_row;
        let grid = self.current_row_grid.as_mut()?;
        if let Some(resolved) = grid
            .pending_paragraph_directions
            .get(row)
            .copied()
            .flatten()
        {
            return Some(resolved);
        }
        let glyph_row = grid.row(row)?;
        let resolved = crate::glyph_row_writer::resolve_row_paragraph_direction(
            glyph_row,
            self.current_bidi_paragraph_directions.text,
        );
        *grid.pending_paragraph_directions.get_mut(row)? = Some(resolved);
        Some(resolved)
    }

    pub(crate) fn current_row_for_render(&self) -> Option<&GlyphRow> {
        self.current_row_grid.as_ref()?.row(self.current_row)
    }

    pub(crate) fn apply_current_row_mutation<M>(&mut self, mutation: M) -> Option<M::Output>
    where
        M: DisplayCurrentRowMutation,
    {
        self.edit_current_row(|row| mutation.apply(row))
    }

    pub(crate) fn apply_current_window_row_mutation<M>(
        &mut self,
        row_idx: usize,
        mutation: M,
    ) -> Option<M::Output>
    where
        M: DisplayWindowRowMutation,
    {
        self.current_row_grid
            .as_mut()?
            .edit_row_with_matrix_cols(row_idx, |row, matrix_cols| mutation.apply(row, matrix_cols))
    }

    pub(crate) fn apply_last_window_rows_mutation<M>(&mut self, mut mutation: M)
    where
        M: DisplayWindowRowsMutation,
    {
        if let Some(entry) = self.windows.last_mut() {
            entry.edit_rows_with_matrix_cols(|row, matrix_cols| {
                mutation.apply(row, matrix_cols);
            });
        }
    }

    #[cfg(test)]
    pub(crate) fn current_row_index(&self) -> usize {
        self.current_row
    }

    pub(crate) fn current_window_id_i64(&self) -> i64 {
        self.current_window_id as i64
    }

    pub(crate) fn current_window_pixel_bounds(&self) -> Rect {
        self.current_pixel_bounds
    }

    pub(crate) fn current_window_text_pixel_bounds(&self) -> Rect {
        self.current_text_pixel_bounds
    }

    /// The part of the text area that a line of text can fill.
    pub(crate) fn current_window_line_pixel_bounds(&self, char_width: f32) -> Rect {
        self.current_terminal_border
            .line_bounds(self.current_text_pixel_bounds, char_width)
    }

    pub(crate) fn current_text_geometry_units(&self) -> TextGeometryUnits {
        self.current_text_geometry_units
    }

    pub(crate) fn cursor_visual_column_context(&self) -> CursorVisualColumnResolutionContext<'_> {
        CursorVisualColumnResolutionContext::new(
            self.current_window_id,
            self.current_row_grid
                .as_ref()
                .map(OutputWindowRowGrid::cursor_rows),
        )
    }

    fn write_row_cursor(
        &mut self,
        row: usize,
        col: u16,
        style: neomacs_display_protocol::frame_glyphs::CursorStyle,
    ) {
        if let Some(grid) = self.current_row_grid.as_mut() {
            grid.write_row_cursor(row, col, style);
        }
    }

    pub(crate) fn clear_current_window_row_cursors(&mut self) {
        if let Some(grid) = self.current_row_grid.as_mut() {
            grid.clear_row_cursors();
        }
    }

    pub(crate) fn window_content_height_px(
        &self,
        window_id: i64,
        fallback_row_height: f32,
    ) -> Option<f32> {
        self.windows
            .iter()
            .find(|window| window.window_id == window_id as u64)
            .map(|window| window.grid.content_height_px(fallback_row_height))
    }

    pub(crate) fn install_automatic_mini_tail_height(&mut self, height: AutomaticMiniTailHeight) {
        if let Some(grid) = self.current_row_grid.as_mut() {
            grid.automatic_mini_tail_height = height;
        }
    }

    pub(crate) fn mini_measurement_height_px(
        &self,
        window_id: i64,
        fallback_row_height: f32,
    ) -> Option<f32> {
        self.windows
            .iter()
            .find(|window| window.window_id == window_id as u64)
            .map(|window| window.grid.mini_measurement_height_px(fallback_row_height))
    }

    #[cfg(test)]
    pub(crate) fn completed_window_count(&self) -> usize {
        self.windows.len()
    }

    #[cfg(test)]
    pub(crate) fn completed_window_id(&self, index: usize) -> Option<u64> {
        self.windows
            .get(index)
            .map(OutputWindowGridEntry::window_id)
    }

    pub(crate) fn window_rows(
        &self,
        window_id: i64,
    ) -> Option<&[neomacs_display_protocol::glyph_matrix::MatrixRow]> {
        self.windows
            .iter()
            .find(|window| window.window_id == window_id as u64)
            .map(|window| window.grid.matrix.rows.as_slice())
    }

    pub(crate) fn into_window_matrix_entries(self) -> Vec<WindowMatrixEntry> {
        self.windows
            .into_iter()
            .map(OutputWindowGridEntry::into_window_matrix_entry)
            .collect()
    }

    fn write_row_metrics_at(&mut self, row: usize, metrics: OutputRowMetricsRequest) {
        if let Some(grid) = self.current_row_grid.as_mut() {
            grid.write_row_metrics(row, metrics);
        }
    }

    fn replace_current_row(&mut self, source: GlyphRow) {
        let current_row = self.current_row;
        if let Some(grid) = self.current_row_grid.as_mut() {
            grid.replace_row(current_row, source);
        }
    }

    /// Install a complete, already bidi-finalized row into the current window
    /// grid verbatim (Phase 1 cursor-only replay). See
    /// [`OutputWindowRowGrid::install_finalized_row`].
    pub(crate) fn install_finalized_window_row(&mut self, row: usize, source: MatrixRow) {
        if let Some(grid) = self.current_row_grid.as_mut() {
            grid.install_finalized_row(row, source);
        }
    }

    /// Find the current window row that owns the cursor at `charpos` (Phase 2
    /// scroll/edit cursor re-decorate).
    pub(crate) fn find_current_window_cursor_row(&self, charpos: usize) -> Option<usize> {
        let bidi_policy = CursorRowBidiPolicy::from_paragraph_direction(
            self.current_bidi_paragraph_directions.text,
        );
        self.current_row_grid
            .as_ref()?
            .find_cursor_row_for_charpos_with_policy(charpos, bidi_policy)
    }

    /// Whether an enabled text row of the current window grid covers
    /// `charpos` and lies wholly within the window-relative `[top_y, bottom_y]`.
    pub(crate) fn current_window_shows_charpos(
        &self,
        charpos: usize,
        top_y: f32,
        bottom_y: f32,
    ) -> bool {
        self.current_row_grid.as_ref().is_some_and(|grid| {
            grid.matrix.rows.iter().any(|row| {
                row.enabled
                    && row.role == GlyphRowRole::Text
                    && row.start_charpos <= charpos
                    && charpos <= row.end_charpos
                    && row.pixel_y >= top_y - 0.5
                    && row.pixel_y + row.height_px <= bottom_y + 0.5
            })
        })
    }

    /// Read a row from the current window grid.
    pub(crate) fn current_window_row(&self, row: usize) -> Option<&GlyphRow> {
        self.current_row_grid.as_ref()?.row(row)
    }

    pub(crate) fn current_row_is_finalized(&self, row: usize) -> bool {
        self.current_row_grid
            .as_ref()
            .and_then(|grid| grid.finalized_rows.get(row))
            .copied()
            .unwrap_or(false)
    }

    fn begin_current_row(&mut self, begin: OutputRowBeginRequest) {
        self.current_row = begin.row;
        if let Some(grid) = self.current_row_grid.as_mut() {
            grid.begin_row(begin);
        }
    }

    fn install_complete_row(
        &mut self,
        request: OutputCompleteRowInstallRequest,
        phys_cursor: Option<&mut PhysCursor>,
    ) {
        let row = request.row_index();
        self.begin_current_row(request.begin_request());
        self.replace_current_row(request.into_glyph_row());
        self.finalize_output_row(row, phys_cursor);
    }

    fn finalize_output_row(&mut self, row: usize, phys_cursor: Option<&mut PhysCursor>) {
        // Buffer text (and the minibuffer's own text) resolves under the
        // displayed buffer's paragraph direction.  Chrome rows are strings
        // drawn by `display_mode_line` / `display_tab_bar`, which GNU pins to
        // L2R (`src/xdisp.c:28165`, `14727`) and reorders only while the
        // DEFAULT `bidi-display-reordering` is non-nil.
        let directions = self.current_bidi_paragraph_directions;
        let paragraph_direction = match self
            .current_row_grid
            .as_ref()
            .and_then(|grid| grid.row(row))
            .map(|row| row.role)
        {
            Some(
                GlyphRowRole::ModeLine
                | GlyphRowRole::HeaderLine
                | GlyphRowRole::TabLine
                | GlyphRowRole::TabBar,
            ) => directions.chrome,
            _ => directions.text,
        };
        if let Some(grid) = self.current_row_grid.as_mut() {
            grid.finalize_row(
                self.current_window_id,
                row,
                self.current_pixel_bounds,
                phys_cursor,
                paragraph_direction,
                self.current_text_geometry_units,
            );
        }
    }
}

// Output row grid storage for text/window rows.
//
// This region owns the low-level `GlyphMatrix` row storage used by the output
// builder. Callers install already-built rows and metadata; the grid is
// responsible only for placing, finalizing, and exporting matrix rows.

pub(crate) struct OutputWindowRowGrid {
    matrix: GlyphMatrix,
    /// Per-row flag: has this matrix row already been bidi-finalized (reordered
    /// to visual order) at install? Bidi reordering must happen exactly once per
    /// row. Some buffer-text install flows issue a redundant `Finalize` for the
    /// last row (the row-end path finalizes it, then `finish_output_rows`
    /// finalizes the trailing row again); this flag makes that second
    /// `Finalize` a true no-op instead of a double-reorder. Cleared whenever a
    /// row's contents are (re)installed via `begin_row` / `replace_row`.
    finalized_rows: Vec<bool>,
    /// A source row can freeze Auto before installing neutral truncation glyphs.
    /// This is pending finalization input, never an already-reordered row flag.
    pending_paragraph_directions:
        Vec<Option<crate::glyph_row_writer::ResolvedRowParagraphDirection>>,
    row_capacity: OutputWindowRowCapacity,
    content_kind: neovm_core::window::SnapshotContentKind,
    automatic_mini_tail_height: AutomaticMiniTailHeight,
}

/// Why an enabled buffer row owns point.
///
/// GNU `row_containing_pos` scans rows in display order and a row owns CHARPOS
/// when `START_CHARPOS <= charpos < END_CHARPOS` (src/xdisp.c:22476-22483),
/// where `END_CHARPOS` is "the position after the last glyph on this row ... In
/// an up-to-date display, this should always be equal to the start position of
/// the next row" (src/dispextern.h:974-981).  A position exactly at that shared
/// end therefore belongs to the FOLLOWING row, unless `row_for_charpos_p` sees
/// this row ending at visible ZV.
///
/// Neomacs stamps a row's bounds from its buffer glyphs
/// (`apply_display_row_source_slot_bounds`), so only a row that WRAPS ends where
/// the next one starts.  A row that ends its line stops one position short:
/// its terminator newline is owned by the row's end-of-line slot rather than by
/// a glyph, so `end_charpos` IS the newline's own position -- the position the
/// cursor goes to at end of line -- and the next row starts one past it.  That
/// is what tells the two endpoint cases apart, and reading them as one dropped
/// every end-of-line cursor position out of every row: a scrolling replay's
/// cursor lookup then found no row at all, and the frame was sealed without the
/// physical cursor (`C-l` after an isearch).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CursorRowBufferMatch {
    DisplayedInterior,
    VisibleBufferEnd,
}

impl CursorRowBufferMatch {
    /// Whether ROW owns CHARPOS, given the next enabled text row's start
    /// position and whether ROW was right-truncated.
    ///
    /// Classify whether `row` can own `charpos` by its `[start, end]` bounds
    /// and row-ending flags, given the next enabled text row's start position
    /// and whether `row` was right-truncated.
    ///
    /// Mirrors GNU `row_containing_pos` (`src/xdisp.c:22476-22483`) and
    /// `row_for_charpos_p` (`src/xdisp.c:24941-25022`). When `bidi-display-reordering`
    /// is non-nil and a continued line wraps across rows with overlapping
    /// bounds, `find_cursor_row_in_matrix` runs GNU's `best_row` scan
    /// (`src/xdisp.c:22486-22512`) over candidate rows.
    fn classify(
        row: &GlyphRow,
        row_below_start: Option<usize>,
        row_truncated_end: bool,
        charpos: usize,
    ) -> Option<Self> {
        if !row.enabled
            || row.role != GlyphRowRole::Text
            || charpos < row.start_charpos
            || charpos > row.end_charpos
        {
            return None;
        }
        if charpos < row.end_charpos {
            return Some(Self::DisplayedInterior);
        }
        // CHARPOS is the row's end position.
        // 1. GNU keeps ZV on the row that ends at visible ZV (`row->ends_at_zv_p`).
        if row.ends_at_zv {
            return Some(Self::VisibleBufferEnd);
        }
        // 2. GNU keeps the cursor on a continued row that ends inside the
        //    character at its end (`ends_in_middle_of_char_p`, xdisp.c:25000).
        //    The next row starts with the rest of that character.
        if row.continued && !row.ends_in_ellipsis && shows_character_at(row, charpos) {
            return Some(Self::DisplayedInterior);
        }
        // 3. GNU `row_for_charpos_p` rejects `charpos == end` on a row that
        //    ended inside an ellipsis (`ends_in_ellipsis_p`), wrapped/continued
        //    (`continued_p`), truncated on the right, or ended on a newline
        //    produced by a display/overlay string (`ends_in_newline_from_string_p`).
        //    Note on GNU's continued-row string exception (`xdisp.c:24958-24960`,
        //    `25000-25008`): in Neomacs a wrapped `'display` replacement stamps
        //    `row.end_charpos` past its replaced buffer char, so `charpos < end`
        //    above already selects the first wrapped row; for a wrapped overlay
        //    `before-string` without `'cursor`, GNU's `set_cursor_from_row`
        //    (`xdisp.c:19070-19077`) places point on the following row, matching
        //    this rejection of `row.continued` at `charpos == end_charpos`.
        if row.ends_in_ellipsis
            || row.continued
            || row.ends_in_newline_from_string
            || row_truncated_end
        {
            return None;
        }
        // 4. A shared non-ZV endpoint with the next enabled text row belongs to
        //    the following row (`row_containing_pos`).
        if row_below_start == Some(row.end_charpos) {
            return None;
        }
        // 5. Otherwise `end_charpos` is this row's own buffer newline (EOL slot),
        //    including an empty buffer line (`start == end`, `displays_text == false`)
        //    and a zero-width-only line (`start < end`, `displays_text == false`,
        //    e.g. an empty CRLF line `"\r\n"` with `?\r` mapped to `[]`, an
        //    all-invisible line without ellipsis, or a trailing `'display ""`).
        Some(Self::DisplayedInterior)
    }
}

/// Whether a text glyph of `row` stands for the buffer character at `charpos`.
fn shows_character_at(row: &GlyphRow, charpos: usize) -> bool {
    use neomacs_display_protocol::glyph_matrix::{GlyphArea, GlyphProvenance};
    row.glyphs[GlyphArea::Text.index()]
        .iter()
        .any(|glyph| glyph.provenance == GlyphProvenance::Buffer { charpos })
}

/// Whether cursor-row lookup may disambiguate overlapping continued rows using
/// GNU `row_containing_pos`'s bidi `best_row` scan (`src/xdisp.c:22487-22512`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CursorRowBidiPolicy {
    /// `bidi-display-reordering` is `nil`: rows are strictly monotonic in
    /// buffer order, so the first matching row always wins (`src/xdisp.c:22487`).
    LiteralOrder,
    /// `bidi-display-reordering` is non-nil: continued rows of a bidi-reordered
    /// line can overlap around `charpos`, so scan candidate rows' non-string
    /// TEXT_AREA glyphs for `best_row` with minimum `|glyph_charpos - charpos|`.
    BidiReordered,
}

impl CursorRowBidiPolicy {
    pub(crate) fn from_paragraph_direction(direction: crate::bidi::ParagraphDirection) -> Self {
        if direction.base_dir().is_some() {
            Self::BidiReordered
        } else {
            Self::LiteralOrder
        }
    }
}

/// Find the enabled text row in `rows` that owns `charpos` for cursor placement.
///
/// Single shared cursor-row resolver used by both `OutputWindowRowGrid`
/// (scroll/edit/face-overlay fast paths) and `RetainedWindowMatrix::cursor_only_replay`,
/// mirroring GNU `row_containing_pos` (`src/xdisp.c:22444-22515`) and
/// `row_for_charpos_p` (`src/xdisp.c:24941-25022`), including bidi `best_row`
/// disambiguation across continued rows (`src/xdisp.c:22486-22512`).
pub(crate) fn find_cursor_row_in_matrix(
    rows: &[MatrixRow],
    charpos: usize,
    bidi_policy: CursorRowBidiPolicy,
    is_truncated_end: impl Fn(usize) -> bool,
) -> Option<usize> {
    let mut best_row: Option<usize> = None;
    let mut mindif = usize::MAX;

    for (row_index, row) in rows.iter().enumerate() {
        if !row.enabled || row.role != GlyphRowRole::Text {
            continue;
        }
        let row_below_start = rows[row_index + 1..]
            .iter()
            .find(|below| below.enabled && below.role == GlyphRowRole::Text)
            .map(|below| below.start_charpos);
        let row_truncated_end = is_truncated_end(row_index);
        let matches = matches!(
            CursorRowBufferMatch::classify(row, row_below_start, row_truncated_end, charpos),
            Some(CursorRowBufferMatch::DisplayedInterior | CursorRowBufferMatch::VisibleBufferEnd)
        );
        if matches {
            if bidi_policy == CursorRowBidiPolicy::LiteralOrder
                || (best_row.is_none() && !row.continued)
            {
                return Some(row_index);
            }
            // GNU `row_containing_pos` (`src/xdisp.c:22490-22510`): in
            // bidi-reordered rows, several rows of the same continued line can
            // surround `charpos`. Pick the row whose non-string TEXT_AREA
            // glyph is closest to `charpos`; an exact match wins immediately.
            for glyph in
                &row.glyphs[neomacs_display_protocol::glyph_matrix::GlyphArea::Text.index()]
            {
                if glyph.padding {
                    continue;
                }
                let glyph_charpos = match glyph.provenance {
                    neomacs_display_protocol::glyph_matrix::GlyphProvenance::Buffer {
                        charpos: pos,
                    }
                    | neomacs_display_protocol::glyph_matrix::GlyphProvenance::EmptyLineNewline {
                        charpos: pos,
                    } => pos,
                    neomacs_display_protocol::glyph_matrix::GlyphProvenance::Str {
                        source, ..
                    } => {
                        // GNU skips `STRINGP (g->object)` at `src/xdisp.c:22498`
                        // because a string glyph's `g->charpos` is a string
                        // index, not a buffer position. For a wrapped `'display`
                        // replacement string whose `covered_buffer_range`
                        // contains `charpos`, no `Buffer` glyph for `charpos`
                        // exists anywhere in the matrix, so the first row
                        // displaying that replacement string owns `charpos`
                        // (matching GNU `try_cursor_movement`,
                        // `src/xdisp.c:19984`). Non-replacing strings (overlay
                        // before/after strings, prefixes) have `covered_buffer
                        // == None` and stay ignored.
                        if row
                            .string_source(source)
                            .is_some_and(|entry| entry.covers_buffer_charpos(charpos))
                        {
                            return Some(row_index);
                        }
                        continue;
                    }
                    neomacs_display_protocol::glyph_matrix::GlyphProvenance::LineEnd
                    | neomacs_display_protocol::glyph_matrix::GlyphProvenance::Mark
                    | neomacs_display_protocol::glyph_matrix::GlyphProvenance::LeftTruncation => {
                        continue;
                    }
                };
                let diff = glyph_charpos.abs_diff(charpos);
                if diff < mindif {
                    mindif = diff;
                    best_row = Some(row_index);
                    if mindif == 0 {
                        return best_row;
                    }
                }
            }
        } else if best_row.is_some() && !row.continued {
            return best_row;
        }
    }
    best_row
}

pub(crate) struct OutputWindowGridEntry {
    window_id: u64,
    grid: OutputWindowRowGrid,
    pixel_bounds: Rect,
    text_pixel_bounds: Rect,
    text_clip_bounds: Rect,
    selected: bool,
}

impl OutputWindowRowGrid {
    pub(crate) fn new(nrows: usize, ncols: usize) -> Self {
        Self {
            matrix: GlyphMatrix::new(nrows, ncols),
            finalized_rows: vec![false; nrows],
            pending_paragraph_directions: vec![None; nrows],
            row_capacity: OutputWindowRowCapacity::Fixed,
            content_kind: neovm_core::window::SnapshotContentKind::FullPresentation,
            automatic_mini_tail_height: AutomaticMiniTailHeight::CurrentRow,
        }
    }

    fn with_row_capacity(mut self, capacity: OutputWindowRowCapacity) -> Self {
        self.row_capacity = capacity;
        self
    }

    fn with_content_kind(mut self, content_kind: neovm_core::window::SnapshotContentKind) -> Self {
        self.content_kind = content_kind;
        self
    }

    fn clear_finalized(&mut self, row: usize) {
        if let Some(pending) = self.pending_paragraph_directions.get_mut(row) {
            *pending = None;
        }
        if let Some(flag) = self.finalized_rows.get_mut(row) {
            *flag = false;
        }
    }

    /// Mark `row` finalized; returns true if it had NOT been finalized yet
    /// (i.e. this is the reorder that should run).
    fn take_unfinalized(&mut self, row: usize) -> bool {
        match self.finalized_rows.get_mut(row) {
            Some(flag) if !*flag => {
                *flag = true;
                true
            }
            // Out of range rows fall through to the finalizer (which itself
            // bounds-checks); never been tracked, so treat as unfinalized.
            None => true,
            _ => false,
        }
    }

    fn into_matrix(mut self) -> GlyphMatrix {
        self.matrix.share_rows();
        self.matrix
    }

    fn ensure_hashes(&mut self) {
        self.matrix.ensure_hashes();
    }

    /// GNU removes the final row's spacing after move_it_to(ZV).
    fn mini_measurement_height_px(&self, fallback_row_height: f32) -> f32 {
        match self.automatic_mini_tail_height {
            AutomaticMiniTailHeight::TruncatedLineStop { height_px }
            | AutomaticMiniTailHeight::ZeroMetricsTruncatedEnd { height_px } => height_px.get(),
            AutomaticMiniTailHeight::CurrentRow => {
                let last = self
                    .matrix
                    .rows
                    .iter()
                    .rev()
                    .find(|row| row.enabled && row.height_px > 0.0);
                last.map_or_else(
                    || self.content_height_px(fallback_row_height),
                    |row| row.pixel_y + row.height_without_line_spacing(),
                )
            }
        }
    }

    pub(crate) fn content_height_px(&self, fallback_row_height: f32) -> f32 {
        let measured_bottom = self
            .matrix
            .rows
            .iter()
            .filter(|row| row.enabled && row.height_px > 0.0)
            .map(|row| row.pixel_y + row.height_px)
            .fold(0.0_f32, f32::max);

        if measured_bottom > 0.0 {
            measured_bottom
        } else {
            self.matrix.rows.iter().filter(|row| row.enabled).count() as f32 * fallback_row_height
        }
    }

    pub(crate) fn cursor_rows(&self) -> CursorVisualColumnRows<'_> {
        CursorVisualColumnRows::new(&self.matrix.rows)
    }

    pub(crate) fn row(&self, row: usize) -> Option<&GlyphRow> {
        self.matrix.rows.get(row).map(|row| row.as_ref())
    }

    /// Find the enabled buffer row that owns `charpos` for cursor placement.
    ///
    /// Return the first enabled row that owns `charpos` in display order.
    ///
    /// This is GNU `row_containing_pos`'s decisive ordering: an earlier real
    /// span wins immediately, while an end position is admitted only when that
    /// row ends at visible ZV -- or is the row's own end-of-line position.  No
    /// second pass can let a later synthetic row steal an already-resolved
    /// point.
    pub(crate) fn find_cursor_row_for_charpos_with_policy(
        &self,
        charpos: usize,
        bidi_policy: CursorRowBidiPolicy,
    ) -> Option<usize> {
        find_cursor_row_in_matrix(&self.matrix.rows, charpos, bidi_policy, |_| false)
    }

    #[cfg(test)]
    pub(crate) fn find_cursor_row_for_charpos(&self, charpos: usize) -> Option<usize> {
        self.find_cursor_row_for_charpos_with_policy(charpos, CursorRowBidiPolicy::BidiReordered)
    }

    pub(crate) fn row_mut(&mut self, row: usize) -> Option<&mut GlyphRow> {
        // Copy-on-write: rows under construction are uniquely owned, so this
        // is an in-place borrow; a shared (reused) row is cloned on first
        // mutation only.
        self.matrix.rows.get_mut(row).map(MatrixRow::make_mut)
    }

    pub(crate) fn edit_row_with_matrix_cols<R>(
        &mut self,
        row: usize,
        f: impl FnOnce(&mut GlyphRow, usize) -> R,
    ) -> Option<R> {
        let ncols = self.matrix.ncols;
        let row = self.row_mut(row)?;
        Some(f(row, ncols))
    }

    fn edit_rows_with_matrix_cols(&mut self, mut f: impl FnMut(&mut GlyphRow, usize)) {
        let ncols = self.matrix.ncols;
        for row in &mut self.matrix.rows {
            f(MatrixRow::make_mut(row), ncols);
        }
    }

    pub(crate) fn write_row_metrics(&mut self, row: usize, metrics: OutputRowMetricsRequest) {
        let Some(row) = self.row_mut(row) else {
            return;
        };
        metrics.apply_to_row(row);
    }

    pub(crate) fn write_row_cursor(
        &mut self,
        row: usize,
        col: u16,
        style: neomacs_display_protocol::frame_glyphs::CursorStyle,
    ) {
        let Some(row) = self.row_mut(row) else {
            return;
        };
        row.cursor_col = Some(col);
        row.cursor_type = Some(style);
    }

    pub(crate) fn clear_row_cursors(&mut self) {
        for slot in &mut self.matrix.rows {
            if slot.cursor_col.is_some() || slot.cursor_type.is_some() {
                let row = MatrixRow::make_mut(slot);
                row.cursor_col = None;
                row.cursor_type = None;
            }
        }
    }

    pub(crate) fn replace_row(&mut self, row: usize, source: GlyphRow) {
        self.clear_finalized(row);
        let Some(slot) = self.matrix.rows.get_mut(row) else {
            return;
        };
        // A freshly built row replaces the slot wholesale; assigning a unique
        // row avoids both a make_mut copy of any shared row and atomic refcount
        // operations during subsequent edits before sealing.
        *slot = MatrixRow::new_unique(source);
    }

    /// Install a complete, ALREADY bidi-finalized (visual-order) row verbatim
    /// and mark it finalized so a later [`Self::finalize_row`] is a true no-op.
    ///
    /// The cursor-only fast path (Phase 1) replays rows captured from a prior
    /// clean pass — those glyphs were reordered to visual order at install, so
    /// re-finalizing them would double-reverse an RTL row. Unlike `replace_row`
    /// (which clears the finalized flag for the normal install→finalize flow),
    /// this sets it.
    pub(crate) fn install_finalized_row(&mut self, row: usize, source: MatrixRow) {
        if let Some(pending) = self.pending_paragraph_directions.get_mut(row) {
            *pending = None;
        }
        // Store the shared row directly — verbatim replay never copies.
        let Some(slot) = self.matrix.rows.get_mut(row) else {
            return;
        };
        *slot = source;
        if let Some(flag) = self.finalized_rows.get_mut(row) {
            *flag = true;
        }
    }

    pub(crate) fn begin_row(&mut self, begin: OutputRowBeginRequest) {
        if begin.row >= self.matrix.nrows && self.row_capacity == OutputWindowRowCapacity::Growing {
            let rows = begin.row.saturating_add(1);
            self.matrix.resize(rows, self.matrix.ncols);
            self.finalized_rows.resize(rows, false);
            self.pending_paragraph_directions.resize(rows, None);
        }
        self.clear_finalized(begin.row);
        let Some(slot) = self.matrix.rows.get_mut(begin.row) else {
            return;
        };
        if !slot.enabled {
            *slot = MatrixRow::new_unique(GlyphRow::new(GlyphRowRole::Text));
        }
        let row = MatrixRow::make_mut(slot);
        begin.apply_to_row(row);
    }

    fn abandon_empty_begin(&mut self, row: usize) {
        let Some(slot) = self.matrix.rows.get_mut(row) else {
            return;
        };
        let begun = slot.as_ref();
        let is_uncommitted = begun.enabled
            && begun.height_px == 0.0
            && begun.ascent_px == 0.0
            && begun.glyphs.iter().all(Vec::is_empty)
            && begun.cursor_col.is_none()
            && begun.cursor_type.is_none();
        if !is_uncommitted {
            return;
        }
        let mut disabled = GlyphRow::new(GlyphRowRole::Text);
        disabled.enabled = false;
        *slot = MatrixRow::new(disabled);
        self.clear_finalized(row);
    }

    pub(crate) fn finalize_row(
        &mut self,
        window_id: u64,
        row: usize,
        pixel_bounds: Rect,
        phys_cursor: Option<&mut PhysCursor>,
        paragraph_direction: ParagraphDirection,
        text_geometry_units: TextGeometryUnits,
    ) {
        // Reorder exactly once per row. A redundant trailing-row `Finalize`
        // (see `finalized_rows`) is a true no-op, not a second reorder.
        if !self.take_unfinalized(row) {
            return;
        }
        // Monospace TTY geometry-only walks omit GlyphRow cells (GNU
        // `it->glyph_row == NULL`), so bidi reordering and pointer-run
        // rebuilding have no presentation glyphs to finalize.
        if self.content_kind.omits_glyph_rows() {
            return;
        }
        let paragraph_direction = self
            .pending_paragraph_directions
            .get_mut(row)
            .and_then(Option::take)
            .map_or(paragraph_direction, |resolved| {
                resolved.paragraph_direction()
            });
        let matrix_ncols = self.matrix.ncols;
        let Some(matrix_row) = self.row_mut(row) else {
            return;
        };
        GlyphRowFinalizationContext::new(window_id, row, pixel_bounds)
            .with_bidi_paragraph_direction(paragraph_direction)
            .with_text_geometry_units(text_geometry_units)
            .finalize_row(matrix_row, matrix_ncols, phys_cursor);
    }
}

impl OutputWindowGridEntry {
    pub(crate) fn new(
        window_id: u64,
        grid: OutputWindowRowGrid,
        pixel_bounds: Rect,
        text_pixel_bounds: Rect,
        text_clip_bounds: Rect,
        selected: bool,
    ) -> Self {
        Self {
            window_id,
            grid,
            pixel_bounds,
            text_pixel_bounds,
            text_clip_bounds,
            selected,
        }
    }

    pub(crate) fn edit_rows_with_matrix_cols(&mut self, f: impl FnMut(&mut GlyphRow, usize)) {
        self.grid.edit_rows_with_matrix_cols(f);
    }

    #[cfg(test)]
    pub(crate) fn window_id(&self) -> u64 {
        self.window_id
    }

    pub(crate) fn into_window_matrix_entry(mut self) -> WindowMatrixEntry {
        self.grid.ensure_hashes();
        WindowMatrixEntry {
            // Single u64→DisplayWindowId conversion point for the published
            // matrix entry; the output pipeline's internal ids stay u64.
            window_id: DisplayWindowId::new(self.window_id as i64),
            matrix: self.grid.into_matrix(),
            pixel_bounds: self.pixel_bounds,
            text_pixel_bounds: self.text_pixel_bounds,
            text_clip_bounds: Some(self.text_clip_bounds),
            selected: self.selected,
        }
    }
}

#[cfg(test)]
#[path = "window_state/tests/window_state_test.rs"]
mod tests;

#[cfg(test)]
#[path = "window_state/tests/mini_preparation_test.rs"]
mod mini_preparation_tests;
