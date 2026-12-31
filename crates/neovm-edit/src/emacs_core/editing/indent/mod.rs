//! Indentation builtins for the Elisp interpreter.
//!
//! Implements stub versions of Emacs indentation primitives:
//! - `current-indentation`, `indent-to`, `current-column`, `move-to-column`
//! - `indent-line-to`, `indent-rigidly`, `newline-and-indent`,
//!   `tab-to-tab-stop`, `delete-indentation`
//!
//! Variables: `tab-width`, `indent-tabs-mode`, `standard-indent`, `tab-stop-list`

use super::buffer::{extract_cons_fixnums, point_char_pos};
use crate::buffer::{
    Buffer, BufferManager, CharLen, CharPos0, DisplayColumn, EmacsByteLen, EmacsBytePos,
    EmacsByteRange, TextExtent,
};
use crate::buffer::{BufferId, LispCharPos1};
use crate::emacs_core::display_metrics::{
    FrameColumnWidth, GoalX, InvisibleRunContext, LineWrap, LineX, MotionEngine, WindowGeometry,
    line_number_digit_width,
};
use crate::emacs_core::edit_host::{EditHost, EditVariableRead};
use crate::emacs_core::word_wrap::{WordWrapDirection, WordWrapOpportunity, WordWrapPolicy};
use neovm_value::emacs_char::EmacsChar;
use neovm_value::error::LispCondition;
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::error::{expect_args, expect_args_range, expect_fixnum};
use neovm_value::heap_types::LispString;
use neovm_value::value::ValueKind;
use neovm_value::value::*;
use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::OnceLock;

/// Characters a column scan decodes, counted for the flat-vs-size tests.
///
/// GNU measures a long hscrolled truncated line by jumping
/// (`fast_move_it_horizontally`, src/xdisp.c:11676) instead of walking it
/// character by character, so the work must not grow with the line length.
/// Test-only: the increment sites are gated with this declaration.
#[cfg(any(test, feature = "test-support"))]
static COLUMN_SCAN_CHARACTERS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn reset_column_scan_characters_for_test() {
    COLUMN_SCAN_CHARACTERS.store(0, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn column_scan_characters_for_test() -> usize {
    COLUMN_SCAN_CHARACTERS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(any(test, feature = "test-support"))]
#[inline(always)]
fn count_column_scan_character() {
    COLUMN_SCAN_CHARACTERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(any(test, feature = "test-support"))]
#[inline(always)]
fn count_column_scan_characters(n: usize) {
    if n > 0 {
        COLUMN_SCAN_CHARACTERS.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(not(any(test, feature = "test-support")))]
#[inline(always)]
fn count_column_scan_character() {}

#[cfg(not(any(test, feature = "test-support")))]
#[inline(always)]
fn count_column_scan_characters(_n: usize) {}
fn next_visible_line_start<H: EditHost>(
    host: &mut H,
    buffer_id: crate::buffer::BufferId,
    pos: EmacsBytePos,
    screen_width: usize,
    wrap: LineWrap,
) -> Result<Option<ScreenLineStep>, Flow> {
    let Some(step) = next_screen_line_start_from(host, buffer_id, pos, screen_width, wrap)? else {
        return Ok(None);
    };
    Ok(Some(step))
}

/// Why a screen line ended.
///
/// GNU's goal-column walk (`move_it_in_display_line_to` with `MOVE_TO_X`) may
/// come to rest ON the row's end boundary, but only when the row actually
/// reached the window edge.  Measured under GNU Emacs 31.0.90 on a 24-column
/// window over `"  alpha beta gamma delta epsilon zeta eta theta iota kappa
/// lambda mu nu xi omicron\n"`, with the goal walked from 20 to 40:
///
/// ```text
///   word wrap,  row 1..19   saturates at 19  -- the row's LAST GLYPH
///   word wrap,  row 20..42  saturates at 42  -- likewise
///   word wrap,  row 60..83  saturates at 83  -- the NEWLINE, which draws none
///   char wrap,  row 1..23   saturates at 24  -- the NEXT ROW's first position
/// ```
///
/// So the extra stop past the last glyph exists for a row that filled the
/// width, and does NOT exist for a row that `WORD_WRAP` broke early: that
/// break position is drawn on the next row, not on this one.  A `bool`
/// "did it wrap" cannot say which, which is why the reason is in the type.
///
/// The reason is ALSO in the type because `vertical-motion` is two engines
/// (see [`MotionEngine`]) that read one of these reasons differently, and a
/// `bool` "did this count as a line" cannot be a function of the engine while
/// it is a field.  Three questions are asked of a row end and they are three
/// different questions, so each has its own predicate:
///
/// * [`ScreenLineEnd::counts_forward_line`] -- did crossing it move one
///   screen line?  This is the engine-dependent one, and exactly one variant
///   depends on the engine.
/// * [`ScreenLineEnd::starts_a_row`] -- is the position past it the START of
///   a displayed row?  GNU's backward walk asks this, and it is NOT the
///   forward count with the engine dropped: a clipped `TRUNCATE` row counts
///   forward under the display iterator yet its remainder begins no row.
/// * whether the boundary itself is a goal-column stop, which is the
///   measurement above and is answered by `Edge` alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum ScreenLineEnd {
    /// A newline terminated the row.  The newline is itself a position on the
    /// row -- it draws nothing, so it sits one column past the last glyph.
    Newline,
    /// The row filled the width and the text CONTINUES on the next row:
    /// `WINDOW_WRAP` continuation.  The next row's first position is a stop on
    /// this row, at column `screen_width`.
    Edge,
    /// `WORD_WRAP` broke at a saved wrap point BEFORE the edge.  That position
    /// belongs to the next row and is not a stop on this one.
    WordWrapPoint,
    /// A `TRUNCATE` row was CLIPPED at the right edge and the clipped
    /// remainder ran to the end of the accessible buffer without a newline.
    ///
    /// This is the one row end GNU's two motion engines read differently, and
    /// the reason it is a variant of its own rather than a `BufferEnd`.  See
    /// [`ScreenLineEnd::counts_forward_line`].
    ClippedAtBufferEnd,
    /// The scan ran out of accessible buffer without the row being clipped:
    /// the last character the buffer had was drawn on this row.
    BufferEnd,
}

impl ScreenLineEnd {
    /// Whether crossing this boundary is one screen line MOVED FORWARD --
    /// GNU's `it.vpos` after a forward `vertical-motion`.
    ///
    /// Every reason but one answers the same under both engines, and the
    /// exception is [`ScreenLineEnd::ClippedAtBufferEnd`]:
    ///
    /// * `compute_motion`'s truncating branch skips to the next newline and
    ///   leaves `vpos` alone (`src/indent.c:1494-1502`), where its CONTINUING
    ///   branch increments it (`src/indent.c:1524`).  A clipped row whose
    ///   remainder ends at ZV therefore has no newline for the main loop to
    ///   reach and crosses no screen line at all.
    /// * The display iterator's `MOVE_LINE_TRUNCATED` arm reseats to the next
    ///   visible line start and falls through to `++it->vpos`
    ///   (`src/xdisp.c:11118-11143` and `:11200`).  Its ONLY uncounted exit is
    ///   "Stop when ZV reached" (`src/xdisp.c:10250-10257`), which runs BEFORE
    ///   the overflow is discovered -- so it fires for a row the buffer merely
    ///   ran out on and not for one that was clipped.
    ///
    /// Measured under GNU Emacs 31.0.90, `truncate-lines' t, body width 80,
    /// one line of `x' with no trailing newline, as
    /// `(LEN (vertical-motion (buffer-size)) point count-screen-lines)':
    ///
    /// ```text
    ///   --batch        (79 0 80 1)  (80 0 81 1)  (81 0 82 0)  (160 0 161 0)
    ///   -nw in a pty   (79 0 80 1)  (80 1 81 2)  (81 1 82 1)  (160 1 161 1)
    /// ```
    ///
    /// `count-screen-lines` answering 0 for a buffer with text in it is GNU's
    /// own `--batch` answer, not a defect: it is `1+` this count only when the
    /// region end is on screen (`lisp/window.el:9886-9889`).
    fn counts_forward_line(self, engine: MotionEngine) -> bool {
        match self {
            // A newline ends the row under both engines, and both then stand
            // one past it: the display iterator through MOVE_NEWLINE_OR_CR,
            // `compute_motion' through the newline it skipped to.
            Self::Newline => true,
            // GNU `compute_motion' src/indent.c:1524 increments `vpos' on the
            // continuing branch, and the display iterator does so through
            // MOVE_LINE_CONTINUED.
            Self::Edge => true,
            // Only ever produced under the display iterator: `WORD_WRAP` is
            // reachable only from `init_iterator`.  See
            // [`MotionEngine::continuation_wrap`].
            Self::WordWrapPoint => true,
            Self::ClippedAtBufferEnd => matches!(engine, MotionEngine::DisplayIterator),
            Self::BufferEnd => false,
        }
    }

    /// Whether the step's `next` is the START of a displayed row -- the
    /// question the BACKWARD walk and "which row is point on" ask.
    ///
    /// This is deliberately NOT [`ScreenLineEnd::counts_forward_line`] with
    /// the engine dropped, because GNU is asymmetric at exactly one place and
    /// that place is the clipped row.  Its backward walk starts from
    /// `move_it_vertically_backward (it, 0)` (`src/xdisp.c:11473-11492`),
    /// which finds the start of the display line CONTAINING point -- and the
    /// clipped remainder is not drawn on a row of its own, it is the part of
    /// the clipped row that the window edge cut off.  Measured under GNU
    /// 31.0.90 at body width 80, `truncate-lines' t, from `point-max':
    ///
    /// ```text
    ///   len  80  81  160     (vertical-motion 0) -> 1   in BOTH engines
    ///                        (vertical-motion -1) -> (0 1)   in BOTH engines
    /// ```
    ///
    /// so a fix that made the clipped boundary a row start would answer 81,
    /// 82 and 161 here where GNU answers 1.
    fn starts_a_row(self) -> bool {
        match self {
            Self::Newline | Self::Edge | Self::WordWrapPoint => true,
            Self::ClippedAtBufferEnd | Self::BufferEnd => false,
        }
    }
}

#[cfg(not(any(test, feature = "test-support")))]
#[derive(Clone, Copy, Debug)]
struct ScreenLineStep {
    next: EmacsBytePos,
    end: ScreenLineEnd,
}
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug)]
pub struct ScreenLineStep {
    pub(crate) next: EmacsBytePos,
    pub(crate) end: ScreenLineEnd,
}

impl ScreenLineStep {
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Copied next byte position (VIS read arm, lead #1052).  The fields are
    /// `pub(crate)` in every arm; these getters are the only cross-crate
    /// read routes.
    pub(crate) fn next_for_test(&self) -> EmacsBytePos {
        self.next
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Copied row-end classification (VIS read arm, lead #1052).
    pub(crate) fn end_for_test(&self) -> ScreenLineEnd {
        self.end
    }
}

impl ScreenLineStep {
    /// See [`ScreenLineEnd::counts_forward_line`].
    fn counts_forward_line(self, engine: MotionEngine) -> bool {
        self.end.counts_forward_line(engine)
    }

    /// See [`ScreenLineEnd::starts_a_row`].
    fn starts_a_row(self) -> bool {
        self.end.starts_a_row()
    }
}

fn previous_logical_line_start(
    buf: &crate::buffer::buffer::Buffer,
    pos: EmacsBytePos,
) -> Option<EmacsBytePos> {
    let begv = buf.accessible_emacs_byte_region().start();
    let line_start = line_start_at_or_before(buf, pos);
    if line_start <= begv {
        return None;
    }
    Some(line_start_at_or_before(
        buf,
        line_start.saturating_sub_len(EmacsByteLen::new(1)),
    ))
}

/// Byte position proven to begin a displayed screen line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScreenLineStart(EmacsBytePos);

impl ScreenLineStart {
    #[inline(always)]
    fn pos(self) -> EmacsBytePos {
        self.0
    }
}

/// Result of resolving the screen line containing a target position.
///
/// When the forward scan from the logical line start already computed the step
/// beginning at `start` (to confirm the target sits on this screen line),
/// `first_step` retains it so forward `vertical-motion` / `next-line` does not
/// rescan the same screen line a second time.
#[derive(Clone, Copy, Debug)]
struct ResolvedScreenLine {
    start: ScreenLineStart,
    first_step: Option<ScreenLineStep>,
}

/// Jump backward to the start of the logical line containing the start of the
/// `'invisible` property run ending at `search_end_lisp` (whose initial sample
/// character is `search_end_lisp - 1`).
fn previous_invisible_run_line_start<H: EditHost>(
    host: &mut H,
    buffer_id: BufferId,
    search_end_lisp: i64,
    point_min: EmacsBytePos,
) -> Result<EmacsBytePos, Flow> {
    let (edit, vars) = host.edit_and_vars();
    let Some(buf) = edit.buffers.get(buffer_id) else {
        return Ok(point_min);
    };
    let point_min_lisp = super::textprop::byte_to_elisp_pos(buf, point_min);
    if search_end_lisp <= point_min_lisp {
        return Ok(point_min);
    }
    let prev =
        super::textprop::builtin_previous_single_char_property_change_in_buffers_with_symbols(
            vars,
            |_| super::textprop::WindowBufferLookup::NotAvailable,
            &edit.buffers,
            &[
                Value::fixnum(search_end_lisp),
                invisible_prop_symbol(),
                Value::make_buffer(buffer_id),
                Value::fixnum(point_min_lisp),
            ],
            neovm_value::tagged::SymbolMode::Bare,
        )?;
    let run_start_byte = match prev.as_fixnum() {
        Some(pos) => EmacsBytePos::new(super::textprop::validate_buffer_point(buf, pos)?),
        None => point_min,
    };
    Ok(line_start_at_or_before(buf, run_start_byte).max(point_min))
}

/// Move backward by several displayed rows without restarting at `point-min`
/// for every row.
///
/// GNU's `move_it_by_lines` first backs up across approximately the requested
/// number of logical lines, then scans forward once to correct for wrapping
/// and display properties.  Do the same here.  When an anchor lands inside an
/// `invisible` run, jump directly to that run's starting line via
/// `previous-single-char-property-change` in `O(log N)` instead of stepping
/// through hundreds of thousands of hidden lines.
fn previous_screen_line_target<H: EditHost>(
    host: &mut H,
    buffer_id: crate::buffer::BufferId,
    current: ScreenLineStart,
    screen_width: usize,
    wrap: LineWrap,
    count: usize,
) -> Result<(EmacsBytePos, i64), Flow> {
    let current = current.pos();
    if count == 0 {
        return Ok((current, 0));
    }
    let point_min = match host.edit_and_vars().0.buffers.get(buffer_id) {
        Some(buf) => buf.accessible_emacs_byte_region().start(),
        None => return Ok((current, 0)),
    };
    if current <= point_min {
        return Ok((current, 0));
    }

    let mut anchor = host
        .edit_and_vars()
        .0
        .buffers
        .get(buffer_id)
        .map(|buf| line_start_at_or_before(buf, current))
        .unwrap_or(point_min);
    let mut logical_lines_to_back = count.max(1);

    loop {
        if let Some(buf) = host.edit_and_vars().0.buffers.get(buffer_id) {
            for _ in 0..logical_lines_to_back {
                let Some(previous) = previous_logical_line_start(buf, anchor) else {
                    anchor = point_min;
                    break;
                };
                anchor = previous;
            }
        }

        // GNU accepts BEGV before testing invisibility (xdisp.c:
        // back_to_previous_visible_line_start). Even a hidden accessible
        // beginning is a valid anchor: measure forward from it to retain
        // the actual row count and position reached by backward motion.
        let mut selective_back = 1usize;
        while anchor > point_min {
            let anchor_hidden_by_selective = host
                .edit_and_vars()
                .0
                .buffers
                .get(buffer_id)
                .is_some_and(|buf| SelectiveDisplayMode::buffer_hides_line_at(buf, anchor));
            if anchor_hidden_by_selective {
                if let Some(buf) = host.edit_and_vars().0.buffers.get(buffer_id) {
                    for _ in 0..selective_back {
                        let Some(previous) = previous_logical_line_start(buf, anchor) else {
                            anchor = point_min;
                            break;
                        };
                        anchor = previous;
                    }
                }
                selective_back = selective_back.saturating_mul(2);
                continue;
            }
            if host
                .invisible_source_run_end(
                    buffer_id,
                    anchor.get(),
                    InvisibleRunContext::DisplayMotion,
                )?
                .is_some_and(|next_visible| next_visible > anchor.get())
            {
                let prev_anchor = anchor;
                let next_char_lisp = host
                    .edit_and_vars()
                    .0
                    .buffers
                    .get(buffer_id)
                    .map(|buf| {
                        let anchor_lisp = buf.emacs_byte_pos_to_lisp_char_pos(anchor).as_i64();
                        let point_max = buf.point_max_lisp_char_pos().as_i64();
                        anchor_lisp.saturating_add(1).min(point_max)
                    })
                    .unwrap_or(1);
                anchor =
                    previous_invisible_run_line_start(host, buffer_id, next_char_lisp, point_min)?;
                if anchor >= prev_anchor {
                    anchor = host
                        .edit_and_vars()
                        .0
                        .buffers
                        .get(buffer_id)
                        .and_then(|buf| previous_logical_line_start(buf, prev_anchor))
                        .unwrap_or(point_min);
                }
                continue;
            }
            // GNU `back_to_previous_visible_line_start` (`src/xdisp.c`): an
            // invisible newline immediately before `anchor` merges this line
            // onto the preceding visual row, even when `anchor` itself is
            // visible.
            let preceding = anchor.saturating_sub_len(EmacsByteLen::new(1));
            if host
                .invisible_source_run_end(
                    buffer_id,
                    preceding.get(),
                    InvisibleRunContext::DisplayMotion,
                )?
                .is_some_and(|next_visible| next_visible > preceding.get())
            {
                let prev_anchor = anchor;
                let anchor_lisp = host
                    .edit_and_vars()
                    .0
                    .buffers
                    .get(buffer_id)
                    .map(|buf| buf.emacs_byte_pos_to_lisp_char_pos(anchor).as_i64())
                    .unwrap_or(1);
                anchor =
                    previous_invisible_run_line_start(host, buffer_id, anchor_lisp, point_min)?;
                if anchor >= prev_anchor {
                    anchor = host
                        .edit_and_vars()
                        .0
                        .buffers
                        .get(buffer_id)
                        .and_then(|buf| previous_logical_line_start(buf, prev_anchor))
                        .unwrap_or(point_min);
                }
                continue;
            }
            break;
        }

        let mut recent_rows = VecDeque::with_capacity(count.saturating_add(1));
        recent_rows.push_back(anchor);
        let mut cursor = anchor;
        while cursor < current {
            let Some(step) =
                next_screen_line_start_from(host, buffer_id, cursor, screen_width, wrap)?
            else {
                break;
            };
            if step.next <= cursor || step.next > current {
                break;
            }
            cursor = step.next;
            if step.starts_a_row() {
                recent_rows.push_back(cursor);
                if recent_rows.len() > count.saturating_add(1) {
                    recent_rows.pop_front();
                }
            }
        }

        if recent_rows.back().copied() == Some(current) && recent_rows.len() > count {
            return Ok((recent_rows[recent_rows.len() - count - 1], -(count as i64)));
        }
        if anchor <= point_min {
            let moved = recent_rows.len().saturating_sub(1);
            return Ok((
                recent_rows.front().copied().unwrap_or(point_min),
                -(moved as i64),
            ));
        }
        logical_lines_to_back = logical_lines_to_back.saturating_mul(2);
    }
}

/// GNU's horizontal display-area geometry for one window, in COLUMNS.
///
/// GNU establishes this ONCE, in `init_iterator`, and the comment above it
/// names the coordinate system the whole display engine works in: "The display
/// area consists of the visible window area plus a horizontally scrolled part
/// to the left of the window.  All x-values are relative to the start of this
/// total display area." (`src/xdisp.c:3473-3476`).  So `it->current_x` is 0 at
/// the LINE start however far the window is scrolled, and the window's left
/// edge sits at `first_visible_x` inside that space:
///
/// * `it->first_visible_x = window_hscroll_limited (w, f) *
///   FRAME_COLUMN_WIDTH (it->f)` (`src/xdisp.c:3500-3501`);
/// * `it->last_visible_x = it->first_visible_x + body_width`
///   (`src/xdisp.c:3507`);
/// * less the truncation or continuation glyph, which on a terminal costs one
///   column (`src/xdisp.c:3512-3518`).
///
/// The two terms are carried TOGETHER because a `vertical-motion` goal column
/// needs the first and the row's clip needs the second, and this port has
/// dropped one or the other at each of them in turn (ledger 210 residual 3,
/// ledger 211 section 4 and item 3, ledger 212 item 2).  Naming the origin
/// makes "a window-relative column handed to a line-relative walk" something
/// a call site has to write out rather than something it can forget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScreenLineExtent {
    /// GNU `it->first_visible_x`, in columns.
    first_visible_col: usize,
    /// GNU `it->last_visible_x`, in columns, less the marker glyph.
    last_visible_col: usize,
}

impl ScreenLineExtent {
    /// GNU `first_x + to_x` (`src/indent.c:2540`, with `first_x =
    /// it.first_visible_x` from `:2321`).
    ///
    /// `vertical-motion`'s `(COLS . LINES)` goal is WINDOW-relative and the
    /// scanner counts LINE-relative pixels, so the goal has to be moved into
    /// the walk's space before it can be compared with anything.  The
    /// docstring says so outright: "If the line is scrolled horizontally, COLS
    /// is interpreted visually, i.e., as addition to the columns of text
    /// beyond the left edge of the window" (`src/indent.c:2226-2228`).
    ///
    /// Measured, GNU Emacs 31.0.90, 80x24 pty, `truncate-lines' t, a line
    /// starting at 202 (`scripts/l216-hscroll-origin-probe.el`): at hscroll 5
    /// the goals 0, 10, 40 and 79 answer 207, 217, 247 and 286 -- every one
    /// `line-start + hscroll + goal` -- and goals past the edge saturate at
    /// 286, which is `line-start + hscroll + 79`, the OTHER term.
    fn goal_px_in_line_space(self, goal: GoalX, column_width: FrameColumnWidth) -> LineX {
        LineX::new(
            i64::try_from(self.first_visible_col)
                .unwrap_or(i64::MAX)
                .saturating_mul(column_width.px())
                .saturating_add(goal.px().max(0)),
        )
    }
}

/// The column at which a display row is cut off -- GNU's `it->last_visible_x`
/// expressed in columns.
///
/// GNU builds it in `init_iterator` out of three terms, and this port needs
/// all three:
///
/// * `it->first_visible_x = window_hscroll_limited (w, f) *
///   FRAME_COLUMN_WIDTH (it->f)` (`src/xdisp.c:3500-3501`);
/// * `it->last_visible_x = it->first_visible_x + body_width`
///   (`src/xdisp.c:3507`);
/// * less the truncation or continuation glyph, which on a terminal costs one
///   column (`src/xdisp.c:3512-3518`).
///
/// The HSCROLL is the term this port used to drop, and dropping it is not a
/// small error: `it->current_x` still starts at 0 at the line start, so the
/// hscroll does not move the text, it moves the EDGE.  A row clipped at column
/// 79 in an unscrolled 80-column window is clipped at column 179 once the
/// window is scrolled 100 columns right, and a 160-column line that was
/// clipped stops being clipped.  Measured against GNU 31.0.90, body width 80,
/// `truncate-lines' t, `(vertical-motion (buffer-size))' over a 160-character
/// line: `(1 161)` at hscroll 0, 1, 5 and 40, and `(0 161)` at 100 and 200 --
/// the boundary being exactly `hscroll + 79`.
///
/// Not modelled: `hscrolling_current_line_p` (`src/xdisp.c:3492-3498`), where
/// `auto-hscroll-mode` is `current-line` and `init_iterator` uses
/// `w->min_hscroll` instead, leaving the real hscroll to `display_line`.  The
/// default `auto-hscroll-mode` is `t`, so that branch is not taken here.
fn vertical_motion_screen_extent<H: EditHost>(
    host: &mut H,
    window: Option<Value>,
) -> ScreenLineExtent {
    let geometry: WindowGeometry = host.window_geometry(window);
    let body_width = (geometry.body_width > 1)
        .then(|| (geometry.body_width as usize).saturating_sub(1))
        .unwrap_or(79)
        .max(1);
    let hscroll = (geometry.hscroll > 0)
        .then(|| geometry.hscroll as usize)
        .unwrap_or(0);
    ScreenLineExtent {
        first_visible_col: hscroll,
        last_visible_col: body_width.saturating_add(hscroll),
    }
}

#[inline]
fn line_start_at_or_before(buf: &crate::buffer::buffer::Buffer, pos: EmacsBytePos) -> EmacsBytePos {
    let accessible = buf.accessible_emacs_byte_region();
    let begv = accessible.start();
    let clamped = accessible.clamp(pos);
    buf.prev_newline_emacs_byte(clamped, begv)
        .map_or(begv, |nl| nl.add_len(EmacsByteLen::new(1)))
}

fn current_screen_line_start_with_truncation<H: EditHost>(
    host: &mut H,
    buffer_id: crate::buffer::BufferId,
    pos: EmacsBytePos,
    screen_width: usize,
    wrap: LineWrap,
) -> Result<Option<ResolvedScreenLine>, Flow> {
    let (accessible, target, mut current) = {
        let Some(buf) = host.edit_and_vars().0.buffers.get(buffer_id) else {
            return Ok(None);
        };
        let accessible = buf.accessible_emacs_byte_region();
        let target = accessible.clamp(pos);
        (accessible, target, line_start_at_or_before(buf, target))
    };

    // GNU `vmotion` backs across lines hidden by `selective-display` or
    // invisible newline characters before it computes the current display row
    // (`src/indent.c:2009-2017, 2059-2067`; `src/xdisp.c:7819-7831`). A folded
    // group of logical lines can therefore share one visual row with the text
    // on either side of it.
    let mut direct_display_stops: Option<bool> = None;
    while current > accessible.start() {
        let (hidden_by_selective, preceding_clear) = {
            let (edit, vars) = host.edit_and_vars();
            match edit.buffers.get(buffer_id) {
                Some(buf) => {
                    let hidden = SelectiveDisplayMode::buffer_hides_line_at(buf, current);
                    let clear = if hidden {
                        false
                    } else {
                        let direct = *direct_display_stops.get_or_insert_with(|| {
                            crate::emacs_core::textprop::buffer_has_direct_display_stop_path(
                                vars, buf,
                            )
                        });
                        if direct {
                            let preceding = current.saturating_sub_len(EmacsByteLen::new(1));
                            let preceding_char = buf.emacs_byte_pos_to_char_pos_clamped(preceding);
                            matches!(
                                buf.display_stop_probe_at_char_pos(preceding_char),
                                neovm_value::value::text_props::DirectDisplayStop::Clear { .. }
                            )
                        } else {
                            false
                        }
                    };
                    (hidden, clear)
                }
                None => (false, true),
            }
        };
        if !hidden_by_selective {
            if preceding_clear {
                break;
            }
            let preceding = current.saturating_sub_len(EmacsByteLen::new(1));
            if host
                .invisible_source_run_end(
                    buffer_id,
                    preceding.get(),
                    InvisibleRunContext::DisplayMotion,
                )?
                .is_none()
            {
                break;
            }
            let current_lisp = host
                .edit_and_vars()
                .0
                .buffers
                .get(buffer_id)
                .map(|buf| buf.emacs_byte_pos_to_lisp_char_pos(current).as_i64())
                .unwrap_or(1);
            let jumped = previous_invisible_run_line_start(
                host,
                buffer_id,
                current_lisp,
                accessible.start(),
            )?;
            if jumped < current {
                current = jumped;
                continue;
            }
        }
        let Some(previous) = host
            .edit_and_vars()
            .0
            .buffers
            .get(buffer_id)
            .and_then(|buf| previous_logical_line_start(buf, current))
        else {
            current = accessible.start();
            break;
        };
        current = previous;
    }

    // When `current == target` (point already sits at a logical line start
    // whose preceding newline is visible), every valid forward step has
    // `step.next > current == target`, so `current` is guaranteed to begin the
    // screen line without running an extra scan.
    if current == target {
        return Ok(Some(ResolvedScreenLine {
            start: ScreenLineStart(current),
            first_step: None,
        }));
    }

    loop {
        let Some(step) = next_screen_line_start_from(host, buffer_id, current, screen_width, wrap)?
        else {
            return Ok(Some(ResolvedScreenLine {
                start: ScreenLineStart(current),
                first_step: None,
            }));
        };
        if step.next <= target && step.starts_a_row() {
            current = step.next;
        } else {
            return Ok(Some(ResolvedScreenLine {
                start: ScreenLineStart(current),
                first_step: Some(step),
            }));
        }
    }
}

/// Where a [`LineWrap::WordWrap`] row is allowed to break, as GNU's `wrap_it`
/// records it (src/xdisp.c:10280-10300).
///
/// GNU saves a wrap point when it reaches a glyph that both FOLLOWS a
/// wrappable glyph (`may_wrap`) and CAN BE WRAPPED BEFORE; when the row then
/// overflows it restores that saved point.  With no saved point the row falls
/// back to breaking at the edge, which is exactly `LineWrap::WindowWrap` --
/// GNU: `if (it->line_wrap != WORD_WRAP || wrap_it.sp < 0)` (src/xdisp.c:10612).
#[derive(Clone, Copy, Debug)]
struct WordWrapPoint {
    /// True once the previous glyph on this row allowed a wrap after it.
    may_wrap: bool,
    /// The last saved wrap position -- GNU's `wrap_it`.
    saved: Option<EmacsBytePos>,
}

impl WordWrapPoint {
    /// GNU starts every row with `may_wrap` false and no saved point.
    fn new() -> Self {
        Self {
            may_wrap: false,
            saved: None,
        }
    }

    /// Observe the glyph at `pos` before it is placed, updating the saved wrap
    /// point the way GNU does inside `move_it_in_display_line_to`.
    fn observe(
        &mut self,
        pos: EmacsBytePos,
        row_start: EmacsBytePos,
        opportunity: WordWrapOpportunity,
    ) {
        if self.may_wrap && opportunity.before() && pos > row_start {
            self.saved = Some(pos);
        }
        self.may_wrap = opportunity.after();
    }

    /// Where the row breaks when the glyph at `overflow_at` does not fit.
    fn break_at(self, overflow_at: EmacsBytePos) -> EmacsBytePos {
        self.saved.unwrap_or(overflow_at)
    }

    /// Whether a saved candidate exists at all -- GNU's `wrap_it.sp >= 0`.
    ///
    /// This, and not "did the break position move", is what distinguishes a
    /// `WORD_WRAP` break from an edge break: the saved candidate is very often
    /// the overflowing glyph itself (the first non-blank after the whitespace
    /// that filled the row), and that position is still drawn on the NEXT row.
    fn has_candidate(self) -> bool {
        self.saved.is_some()
    }
}

// Only the three scan policies below implement this private seal. Selection is
// exhaustive at the scan boundary, never a runtime mode test in the glyph loop.
mod screen_line_scan_seal {
    pub(super) trait Sealed {}
}

/// Compile-time row-ending behavior for one forward scan. A policy carries no
/// Context, buffer view or callback-spanning loan. Its state owns only native
/// data, refreshed after any display stop that can enter Lisp.
trait ScreenLineScanPolicy<H: EditHost>: screen_line_scan_seal::Sealed {
    type State;

    /// Whether `observe` inspects every character (true for word-wrap, false
    /// for truncate/window-wrap where printable ASCII runs can batch in SWAR).
    const NEEDS_PER_CHAR_OBSERVE: bool = false;

    fn initial(host: &H, buffer_id: BufferId) -> Self::State;

    #[inline(always)]
    fn after_display_stop(_state: &mut Self::State, _host: &H, _buffer_id: BufferId) {}

    #[inline(always)]
    fn observe(
        _state: &mut Self::State,
        _host: &mut H,
        _buffer_id: BufferId,
        _scan: EmacsBytePos,
        _start: EmacsBytePos,
    ) {
    }

    // The default has no truncation predicate at all. WindowWrap cannot test a
    // spilled LineWrap value: no such value reaches its monomorphized scan.
    #[inline(always)]
    fn truncate_overflow(
        _host: &mut H,
        _buffer_id: BufferId,
        _scan: EmacsBytePos,
        _end_column: DisplayColumn,
        _screen_width: DisplayColumn,
    ) -> Result<Option<ScreenLineStep>, Flow> {
        Ok(None)
    }

    fn break_step(state: Self::State, overflow_at: EmacsBytePos) -> ScreenLineStep;

    #[inline(always)]
    fn full_row_step(
        _host: &mut H,
        _buffer_id: BufferId,
        scan: EmacsBytePos,
        point_max: EmacsBytePos,
        state: Self::State,
    ) -> Result<ScreenLineStep, Flow> {
        let mut step = Self::break_step(state, scan);
        if step.next >= point_max {
            step.end = ScreenLineEnd::BufferEnd;
        }
        Ok(step)
    }
}

#[derive(Debug)]
struct TruncateScan;
#[derive(Debug)]
struct WindowWrapScan;
#[derive(Debug)]
struct WordWrapScan;

impl screen_line_scan_seal::Sealed for TruncateScan {}
impl screen_line_scan_seal::Sealed for WindowWrapScan {}
impl screen_line_scan_seal::Sealed for WordWrapScan {}

// Policies are stateless types, not owner-bearing capabilities. They may be
// Send/Sync; all live Context/buffer borrows remain scoped inside the scan.
static_assertions::assert_eq_size!(TruncateScan, ());
static_assertions::assert_eq_size!(WindowWrapScan, ());
static_assertions::assert_eq_size!(WordWrapScan, ());
static_assertions::assert_impl_all!(TruncateScan: screen_line_scan_seal::Sealed, Send, Sync);
static_assertions::assert_impl_all!(WindowWrapScan: screen_line_scan_seal::Sealed, Send, Sync);
static_assertions::assert_impl_all!(WordWrapScan: screen_line_scan_seal::Sealed, Send, Sync);

impl<H: EditHost> ScreenLineScanPolicy<H> for TruncateScan {
    type State = ();

    #[inline(always)]
    fn initial(_host: &H, _buffer_id: BufferId) {}

    #[inline(always)]
    fn truncate_overflow(
        host: &mut H,
        buffer_id: BufferId,
        scan: EmacsBytePos,
        end_column: DisplayColumn,
        screen_width: DisplayColumn,
    ) -> Result<Option<ScreenLineStep>, Flow> {
        if end_column.get() > screen_width.get() {
            Ok(Some(truncated_logical_line_step(
                &host.edit_and_vars().0.buffers,
                buffer_id,
                scan,
            )?))
        } else {
            Ok(None)
        }
    }

    #[inline(always)]
    fn break_step(_state: (), overflow_at: EmacsBytePos) -> ScreenLineStep {
        ScreenLineStep {
            next: overflow_at,
            end: ScreenLineEnd::Edge,
        }
    }

    #[inline(always)]
    fn full_row_step(
        host: &mut H,
        buffer_id: BufferId,
        scan: EmacsBytePos,
        _point_max: EmacsBytePos,
        _state: (),
    ) -> Result<ScreenLineStep, Flow> {
        truncated_logical_line_step(&host.edit_and_vars().0.buffers, buffer_id, scan)
    }
}

impl<H: EditHost> ScreenLineScanPolicy<H> for WindowWrapScan {
    type State = ();

    #[inline(always)]
    fn initial(_host: &H, _buffer_id: BufferId) {}

    #[inline(always)]
    fn break_step(_state: (), overflow_at: EmacsBytePos) -> ScreenLineStep {
        ScreenLineStep {
            next: overflow_at,
            end: ScreenLineEnd::Edge,
        }
    }
}

impl<H: EditHost> ScreenLineScanPolicy<H> for WordWrapScan {
    type State = WordWrapScanState;

    const NEEDS_PER_CHAR_OBSERVE: bool = true;

    #[inline(always)]
    fn initial(host: &H, buffer_id: BufferId) -> WordWrapScanState {
        WordWrapScanState::for_buffer(host, buffer_id)
    }

    fn after_display_stop(state: &mut WordWrapScanState, host: &H, buffer_id: BufferId) {
        state.refresh_policy(host, buffer_id);
    }

    #[inline(always)]
    fn observe(
        state: &mut WordWrapScanState,
        host: &mut H,
        buffer_id: BufferId,
        scan: EmacsBytePos,
        start: EmacsBytePos,
    ) {
        // Reacquire after display_advance_at, which may call Lisp at a stop.
        if let Some(code) = host
            .edit_and_vars()
            .0
            .buffers
            .get(buffer_id)
            .and_then(|buf| buf.char_after_emacs_byte_pos(scan).map(EmacsChar::code))
        {
            state.point.observe(
                scan,
                start,
                state.policy.opportunity(code, WordWrapDirection::Forward),
            );
        }
    }

    #[inline(always)]
    fn break_step(state: WordWrapScanState, overflow_at: EmacsBytePos) -> ScreenLineStep {
        ScreenLineStep {
            next: state.point.break_at(overflow_at),
            end: if state.point.has_candidate() {
                ScreenLineEnd::WordWrapPoint
            } else {
                ScreenLineEnd::Edge
            },
        }
    }
}

/// The policy can survive a callback because it owns no live Lisp values.
/// Seeded once at scan entry (so buffers with no display stops or clear
/// direct-stop spans never stay on a stale whitespace-only default) and
/// refreshed after any display stop that may have entered Lisp.
struct WordWrapScanState {
    point: WordWrapPoint,
    policy: WordWrapPolicy,
}

impl WordWrapScanState {
    #[inline(always)]
    fn for_buffer<H: EditHost>(host: &H, buffer_id: BufferId) -> Self {
        let mut state = Self {
            point: WordWrapPoint::new(),
            policy: WordWrapPolicy::default(),
        };
        state.refresh_policy(host, buffer_id);
        state
    }

    #[inline(always)]
    fn refresh_policy<H: EditHost>(&mut self, host: &H, buffer_id: BufferId) {
        // The buffer comes by id: a not-live buffer keeps the last policy,
        // exactly the old early return on the missing buffer.
        if let Some(mode) = host.word_wrap_mode(buffer_id)
            && let Some(policy) = host.word_wrap_policy(buffer_id, mode)
        {
            self.policy = policy;
        }
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// Choose the mode once, retaining the original post-callback buffer reads.
#[inline(always)]
fn next_screen_line_start_from<H: EditHost>(
    host: &mut H,
    buffer_id: BufferId,
    start: EmacsBytePos,
    screen_width: usize,
    wrap: LineWrap,
) -> Result<Option<ScreenLineStep>, Flow> {
    match wrap {
        LineWrap::Truncate => {
            next_screen_line_scan::<H, TruncateScan>(host, buffer_id, start, screen_width)
        }
        LineWrap::WindowWrap => {
            next_screen_line_scan::<H, WindowWrapScan>(host, buffer_id, start, screen_width)
        }
        LineWrap::WordWrap => {
            next_screen_line_scan::<H, WordWrapScan>(host, buffer_id, start, screen_width)
        }
    }
}

// Keep the three mode-specialized loops separate through shipping LTO. The
// wrapper is inlined; this replaces its existing per-scan call, adding no
// per-glyph call, closure carrier, mode discriminant or loan guard.
#[inline(never)]
fn next_screen_line_scan<H: EditHost, P: ScreenLineScanPolicy<H>>(
    host: &mut H,
    buffer_id: BufferId,
    start: EmacsBytePos,
    screen_width: usize,
) -> Result<Option<ScreenLineStep>, Flow> {
    let (mut headers, stop_cache, mut direct_stops) = {
        let (edit, vars) = host.edit_and_vars();
        let Some(buf) = edit.buffers.get(buffer_id) else {
            return Ok(None);
        };
        let headers = DisplayCharacterHeaders::read(vars, buf);
        let stop_cache = DisplayStopCache::for_buffer(vars, buf, headers.end);
        let direct_stops = !stop_cache.is_clear_through(headers.end)
            && crate::emacs_core::textprop::buffer_has_direct_display_stop_path(vars, buf);
        (headers, stop_cache, direct_stops)
    };
    let point_max = headers.end;
    let mut scan = start;
    let mut column = 0usize;
    let mut word_wrap = P::initial(host, buffer_id);

    while scan < point_max {
        let mut probes_can_run = stop_cache.probes_at(scan.get());
        // Single-descent direct text-property stop path when overlays,
        // `char-property-alias-alist`, and `default-text-properties` are absent:
        // one interval-tree lookup either advances `stop_cache` past a clear
        // interval (skipping all three `DisplayStopProp` probes and
        // `next_display_stop`) or skips a direct `invisible` run under `t` spec.
        let mut direct_invisible_advance: Option<DisplayAdvance> = None;
        #[cfg(not(feature = "display-stop-validate"))]
        if probes_can_run && direct_stops {
            let (edit, vars) = host.edit_and_vars();
            if let Some(buf) = edit.buffers.get(buffer_id) {
                let char_pos = buf.emacs_byte_pos_to_char_pos_clamped(scan);
                match buf.display_stop_probe_at_char_pos(char_pos) {
                    neovm_value::value::text_props::DirectDisplayStop::Clear { until_char } => {
                        let next_stop = match until_char {
                            Some(end_char) => buf
                                .char_pos_to_emacs_byte_pos_clamped(end_char)
                                .get()
                                .min(point_max.get())
                                .max(scan.get().saturating_add(1)),
                            None => point_max.get(),
                        };
                        stop_cache.recompute_at.set(next_stop);
                        probes_can_run = false;
                    }
                    neovm_value::value::text_props::DirectDisplayStop::HasRelevantProp {
                        invisible: Some(inv_val),
                        has_category: false,
                        ..
                    } if inv_val.is_truthy() && buf.invisibility_spec_slot_value() == Value::T => {
                        let end_char = buf.emacs_byte_pos_to_char_pos_clamped(point_max);
                        let inv_sym = invisible_prop_symbol();
                        let inv_sym_id = inv_sym.as_bare_symbol_id();
                        let obarray = vars.obarray();
                        if let Some(run_end_char) = buf.run_end_while_property_char_pos(
                            char_pos,
                            end_char,
                            inv_sym,
                            Value::symbol("category"),
                            |cat| {
                                let inv_id = inv_sym_id?;
                                cat.as_bare_symbol_id()
                                    .and_then(|cat_id| obarray.get_property_id(cat_id, inv_id))
                            },
                            |v| v.is_truthy(),
                        ) {
                            let run_end = buf
                                .char_pos_to_emacs_byte_pos_clamped(run_end_char)
                                .get()
                                .min(point_max.get());
                            if run_end > scan.get() {
                                stop_cache.recompute_at.set(run_end);
                                direct_invisible_advance = Some(DisplayAdvance {
                                    next_byte: run_end,
                                    width: 0,
                                    hard_newline: false,
                                    unbreakable_wide: false,
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        // Below the cached stop (and when display-stop validation is off), no
        // property probe can enter Lisp: reuse hoisted `headers` and batch
        // printable ASCII runs for policies that do not observe per character.
        let advance = if let Some(advance) = direct_invisible_advance {
            #[cfg(any(test, feature = "test-support"))]
            SCREEN_LINE_SCAN_STEPS.with(|steps| steps.set(steps.get().saturating_add(1)));
            advance
        } else {
            #[cfg(not(feature = "display-stop-validate"))]
            let fast_path = !probes_can_run;
            #[cfg(feature = "display-stop-validate")]
            let fast_path = false;

            if fast_path {
                if scan >= headers.end {
                    return Ok(None);
                }
                let stop_limit = headers
                    .end
                    .get()
                    .min(point_max.get())
                    .min(stop_cache.recompute_at.get());
                if !P::NEEDS_PER_CHAR_OBSERVE
                    && headers.display_table.is_none()
                    && headers.selective == SelectiveDisplayMode::Off
                    && scan.get() < stop_limit
                    && column < screen_width
                {
                    let taken = host
                        .edit_and_vars()
                        .0
                        .buffers
                        .get(buffer_id)
                        .and_then(|buf| {
                            let (win_start, base, win_len) =
                                buf.contiguous_window_at(scan.get())?;
                            // SAFETY: pure read of the buffer's contiguous window;
                            // nothing mutates `buf` within this closure.
                            let window = unsafe { std::slice::from_raw_parts(base, win_len) };
                            let off = scan.get() - win_start;
                            let end = (stop_limit - win_start).min(win_len);
                            let remaining_cols = screen_width.saturating_sub(column);
                            let run =
                                printable_ascii_prefix_len(&window[off..end]).min(remaining_cols);
                            (run > 0).then_some(run)
                        });
                    if let Some(run) = taken {
                        #[cfg(any(test, feature = "test-support"))]
                        SCREEN_LINE_SCAN_STEPS
                            .with(|steps| steps.set(steps.get().saturating_add(run)));
                        scan = scan.add_len(EmacsByteLen::new(run));
                        column = column.saturating_add(run);
                        if column >= screen_width {
                            if host
                                .edit_and_vars()
                                .0
                                .buffers
                                .get(buffer_id)
                                .is_some_and(|buf| buf.is_at_newline(scan))
                            {
                                continue;
                            }
                            return Ok(Some(P::full_row_step(
                                host, buffer_id, scan, point_max, word_wrap,
                            )?));
                        }
                        continue;
                    }
                }
                #[cfg(any(test, feature = "test-support"))]
                SCREEN_LINE_SCAN_STEPS.with(|steps| steps.set(steps.get().saturating_add(1)));
                let Some(advance) = host
                    .edit_and_vars()
                    .0
                    .buffers
                    .get(buffer_id)
                    .and_then(|buf| {
                        decode_display_character(buf, headers, scan, DisplayColumn::new(column))
                    })
                else {
                    return Ok(None);
                };
                advance
            } else {
                // The accessor below is test-support-visible; display's window tests
                // assert this counter, so it must move in that build too.
                #[cfg(any(test, feature = "test-support"))]
                SCREEN_LINE_SCAN_STEPS.with(|steps| steps.set(steps.get().saturating_add(1)));
                let Some(advance) =
                    display_advance_at(host, buffer_id, scan.get(), column, &stop_cache)?
                else {
                    return Ok(None);
                };
                if probes_can_run {
                    P::after_display_stop(&mut word_wrap, host, buffer_id);
                    let (edit, vars) = host.edit_and_vars();
                    if let Some(buf) = edit.buffers.get(buffer_id) {
                        headers = DisplayCharacterHeaders::read(vars, buf);
                        direct_stops =
                            crate::emacs_core::textprop::buffer_has_direct_display_stop_path(
                                vars, buf,
                            );
                    }
                }
                advance
            }
        };

        if advance.next_byte <= scan.get() {
            return Ok(None);
        }
        let next = EmacsBytePos::new(advance.next_byte);
        if advance.hard_newline {
            return Ok(Some(ScreenLineStep {
                next,
                end: ScreenLineEnd::Newline,
            }));
        }
        P::observe(&mut word_wrap, host, buffer_id, scan, start);
        if let Some(step) = P::truncate_overflow(
            host,
            buffer_id,
            scan,
            DisplayColumn::new(column.saturating_add(advance.width)),
            DisplayColumn::new(screen_width),
        )? {
            return Ok(Some(step));
        }
        if advance.unbreakable_wide
            && scan > start
            && column.saturating_add(advance.width) > screen_width
        {
            return Ok(Some(P::break_step(word_wrap, scan)));
        }
        scan = next;
        column = column.saturating_add(advance.width);
        if column >= screen_width {
            // A newline occupies no column, and under CR-hiding
            // `selective-display` a `\r` hides the remainder of the line up to
            // `\n` without starting a continuation row. Let the next iteration
            // consume either rather than breaking at `Edge`.
            if host
                .edit_and_vars()
                .0
                .buffers
                .get(buffer_id)
                .is_some_and(
                    |buf| match buf.char_after_emacs_byte_pos(scan).map(EmacsChar::code) {
                        Some(code) if code == b'\n' as u32 => true,
                        Some(code) if code == b'\r' as u32 => {
                            headers.selective == SelectiveDisplayMode::HideAfterCarriageReturn
                        }
                        _ => false,
                    },
                )
            {
                continue;
            }
            // GNU inspects the glyph FIRST and only then discovers that it
            // overflows the row (src/xdisp.c:10280 runs before PRODUCE_GLYPHS),
            // so the overflowing glyph can itself be the saved wrap point --
            // that is how "delta epsilon zeta eta |theta" breaks before
            // `theta' rather than before `eta'.  `scan' is one past the last
            // glyph that fit, i.e. exactly at the glyph that does not.
            P::observe(&mut word_wrap, host, buffer_id, scan, start);
            // A wrap only begins a screen line if something is left to put on
            // it. Filling the width with the buffer's LAST character moves
            // point to the end without occupying a following line, and GNU
            // stops there without counting under both engines: the display
            // iterator's "Stop when ZV reached" (src/xdisp.c:10250-10257) runs
            // BEFORE the row is found to overflow, and `compute_motion's
            // `while (pos < to)' has already ended. Counting it would also
            // report a line that redisplay never draws.
            return Ok(Some(P::full_row_step(
                host, buffer_id, scan, point_max, word_wrap,
            )?));
        }
    }

    if start < point_max {
        Ok(Some(ScreenLineStep {
            next: point_max,
            end: ScreenLineEnd::BufferEnd,
        }))
    } else {
        Ok(None)
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static SCREEN_LINE_SCAN_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn reset_screen_line_scan_steps_for_test() {
    SCREEN_LINE_SCAN_STEPS.with(|steps| steps.set(0));
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn screen_line_scan_steps_for_test() -> usize {
    SCREEN_LINE_SCAN_STEPS.with(std::cell::Cell::get)
}

/// Where a `TRUNCATE` row's boundary is, once the row has reached the window's
/// right edge at `from`.
///
/// GNU's display iterator answers this with `reseat_at_next_visible_line_start`
/// (`src/xdisp.c:11121`) and `compute_motion` with `find_before_next_newline`
/// (`src/indent.c:1497`): both skip the clipped remainder and stand at the
/// start of the next logical line.  The two engines part company only over
/// whether that skip crossed a screen line, and this function's job is to say
/// WHICH skip it was so that [`ScreenLineEnd::counts_forward_line`] can decide.
///
/// `from == point_max` is the row that was NOT clipped: the buffer's last
/// character landed on it and the scan stopped at the edge with nothing beyond.
/// GNU stops there without counting under either engine, because the display
/// iterator's "Stop when ZV reached" exit runs before the overflow is
/// discovered (`src/xdisp.c:10250-10257`).
fn truncated_logical_line_step(
    buffers: &BufferManager,
    buffer_id: crate::buffer::BufferId,
    from: EmacsBytePos,
) -> Result<ScreenLineStep, Flow> {
    let Some(buf) = buffers.get(buffer_id) else {
        return Ok(ScreenLineStep {
            next: from,
            end: ScreenLineEnd::BufferEnd,
        });
    };
    let point_max = buf.accessible_emacs_byte_region().end();
    if from >= point_max {
        return Ok(ScreenLineStep {
            next: point_max,
            end: ScreenLineEnd::BufferEnd,
        });
    }
    let selective = SelectiveDisplayMode::from_buffer(buf);
    let tab_width = TabWidth::from(buf.slots[crate::buffer::buffer::BUFFER_SLOT_TAB_WIDTH.index()]);
    if let Some(newline) = buf.next_newline_emacs_byte(from, point_max) {
        let mut next = newline.add_len(EmacsByteLen::new(1));
        // GNU `reseat_at_next_visible_line_start` (`src/xdisp.c:7923-7933`)
        // skips consecutive lines hidden by positive `selective-display`.
        if let SelectiveDisplayMode::HideIndentedAtLeast(threshold) = selective {
            while next < point_max && indented_beyond_p(buf, next, threshold, tab_width) {
                let Some(hidden_nl) = buf.next_newline_emacs_byte(next, point_max) else {
                    return Ok(ScreenLineStep {
                        next: point_max,
                        end: ScreenLineEnd::ClippedAtBufferEnd,
                    });
                };
                next = hidden_nl.add_len(EmacsByteLen::new(1));
            }
        }
        // The clipped row is terminated by a newline, which both engines
        // count: the display iterator counted the row itself, and
        // `compute_motion' reaches the newline it skipped to.
        return Ok(ScreenLineStep {
            next,
            end: ScreenLineEnd::Newline,
        });
    }
    Ok(ScreenLineStep {
        next: point_max,
        end: ScreenLineEnd::ClippedAtBufferEnd,
    })
}

/// `(vertical-motion LINES &optional WINDOW CUR-COL)` -> integer
///
/// Move point to the start of the screen line LINES lines down (or up if
/// negative).  Returns the number of lines actually moved.
///
/// In GNU Emacs this uses the full display engine to handle word-wrap,
/// display properties, etc. In live frames, use fresh measured rows, querying
/// the canonical producer when necessary. Until offscreen queries are supported,
/// motion outside measured coverage still falls back to buffer scanning.
#[doc(hidden)]
pub fn vertical_motion<H: EditHost>(host: &mut H, args: &[Value]) -> EvalResult {
    expect_args_range("vertical-motion", &args, 1, 3)?;
    // First arg can be LINES (integer) or (COLS . LINES) cons pair.
    // When (COLS . LINES), move LINES then position at column COLS.
    // The car stays a double until `FrameColumnWidth::goal_x` performs GNU's
    // single `+ 0.5` rounding: a float COLS carries a sub-column pixel target
    // that an integer column cannot represent.
    let (goal_cols, lines): (Option<f64>, i64) = match args[0].kind() {
        ValueKind::Fixnum(n) => (None, n),
        ValueKind::Cons => {
            let car = args[0].cons_car();
            let cdr = args[0].cons_cdr();
            // GNU `CHECK_NUMBER (lcols)` (src/indent.c:2261-2263); bignums
            // convert like `XFLOATINT`.
            let cols_val = extract_number_float(&car)?;
            let lines_val = match cdr.kind() {
                ValueKind::Fixnum(n) => n,
                _ => {
                    return Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("fixnump"), cdr],
                    ));
                }
            };
            (Some(cols_val), lines_val)
        }
        _ => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("fixnump"), args[0]],
            ));
        }
    };
    // Validate optional WINDOW arg.
    if let Some(window) = args.get(1)
        && !window.is_nil()
        && !window.is_window()
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("window-live-p"), *window],
        ));
    }

    let Some(current_id) = host.edit_and_vars().0.buffers.current_buffer_id() else {
        return Ok(Value::fixnum(0));
    };
    let engine = host.motion_engine();
    if !engine.honors_goal_column()
        || (goal_cols.is_none() && args.get(2).is_none_or(|value| value.is_nil()))
    {
        let Some(pt) = host.edit_and_vars().0.buffers.get(current_id).map(|buf| {
            buf.accessible_emacs_byte_region()
                .clamp(buf.point_emacs_byte_pos())
        }) else {
            return Ok(Value::fixnum(0));
        };
        let (target, moved) = if engine == MotionEngine::ComputeMotion {
            let scan = scan_screen_line_motion_target_with_engine(
                host,
                current_id,
                pt,
                args.get(1).copied(),
                lines,
                engine,
            )?;
            (scan.target, scan.moved)
        } else {
            screen_line_motion_target(host, current_id, pt, args.get(1).copied(), lines)?
        };
        let _ = host
            .edit_and_vars()
            .0
            .buffers
            .goto_buffer_emacs_byte_pos(current_id, target);
        return Ok(Value::fixnum(moved));
    }
    // GNU computes the goal in the frame's canonical pixel space with
    // `window_column_x` (src/indent.c:2176-2186), and only inside the
    // interactive (display iterator) arm; `--batch` ignores COLS entirely
    // (src/indent.c:2280-2284).
    let column_width = host
        .frame_column_width(args.get(1).copied())
        .unwrap_or_else(|| FrameColumnWidth::new(1));
    let goal_x = match goal_cols {
        Some(col) if engine.honors_goal_column() => Some(canonical_goal_x(
            args.get(1).copied(),
            args[0].cons_car(),
            col,
            column_width,
        )?),
        _ => None,
    };
    // GNU's CUR-COL is the same conversion applied to the walk's START x
    // (src/indent.c:2300-2304). With LINES = 0 it decides whether the walk
    // reseats at the screen line start: GNU reseats only when CUR-COL is
    // absent or lies past the goal; a start at or before the goal walks
    // forward FROM point (src/indent.c:2468-2473).
    let start_x_goal = match args.get(2).filter(|value| !value.is_nil()) {
        Some(cur_col) if engine.honors_goal_column() => {
            let col = extract_number_float(cur_col)?;
            Some(canonical_goal_x(
                args.get(1).copied(),
                *cur_col,
                col,
                column_width,
            )?)
        }
        _ => None,
    };

    let (pt, pt_lisp, begv) = {
        let Some(buf) = host.edit_and_vars().0.buffers.get(current_id) else {
            return Ok(Value::fixnum(0));
        };
        let accessible = buf.accessible_emacs_byte_region();
        let pt = accessible.clamp(buf.point_emacs_byte_pos());
        (
            pt,
            buf.emacs_byte_pos_to_lisp_char_pos(pt),
            accessible.start(),
        )
    };

    if goal_cols.is_none() {
        let (target, moved) =
            screen_line_motion_target(host, current_id, pt, args.get(1).copied(), lines)?;
        let _ = host
            .edit_and_vars()
            .0
            .buffers
            .goto_buffer_emacs_byte_pos(current_id, target);
        return Ok(Value::fixnum(moved));
    }

    if let Some(snapshot_motion) = host.resolve_motion(
        current_id,
        args.get(1).copied(),
        pt_lisp,
        lines,
        goal_x,
        start_x_goal,
        column_width,
    )? {
        let target = host
            .edit_and_vars()
            .0
            .buffers
            .get(current_id)
            .map(|buf| buf.lisp_pos_to_emacs_byte_pos(snapshot_motion.target))
            .unwrap_or(pt);
        let _ = host
            .edit_and_vars()
            .0
            .buffers
            .goto_buffer_emacs_byte_pos(current_id, target);
        return Ok(Value::fixnum(snapshot_motion.moved));
    }

    let extent = vertical_motion_screen_extent(host, args.get(1).copied());
    let screen_width = extent.last_visible_col;
    let wrap = host.window_line_wrap(current_id, args.get(1).copied(), engine);

    if lines == 0 && goal_cols.is_none() {
        // Move to beginning of current screen line.
        let bol =
            current_screen_line_start_with_truncation(host, current_id, pt, screen_width, wrap)?
                .map_or(begv, |r| r.start.pos());
        let _ = host
            .edit_and_vars()
            .0
            .buffers
            .goto_buffer_emacs_byte_pos(current_id, bol);
        return Ok(Value::fixnum(0));
    }

    let resolved =
        current_screen_line_start_with_truncation(host, current_id, pt, screen_width, wrap)?;
    let mut pos = resolved.map_or(pt, |r| r.start.pos());
    let mut first_step = resolved.and_then(|r| r.first_step);
    let mut moved: i64 = 0;

    if lines > 0 {
        for _ in 0..lines {
            let Some(step) = (match first_step.take() {
                Some(step) => Some(step),
                None => next_visible_line_start(host, current_id, pos, screen_width, wrap)?,
            }) else {
                break;
            };
            pos = step.next;
            if !step.counts_forward_line(engine) {
                break;
            }
            moved += 1;
        }
    } else if lines < 0 {
        (pos, moved) = previous_screen_line_target(
            host,
            current_id,
            resolved.map_or(ScreenLineStart(pt), |r| r.start),
            screen_width,
            wrap,
            (-lines) as usize,
        )?;
    } else {
        // lines == 0 but cols is Some. GNU reseats at the start of the current
        // screen line only when CUR-COL is absent or past the goal; a start at
        // or before the goal walks forward FROM point (src/indent.c:2468-2473).
        let forward_from_point = start_x_goal
            .zip(goal_x)
            .is_some_and(|(start_x, goal_x)| start_x.px() <= goal_x.px());
        pos = if forward_from_point {
            pt
        } else {
            resolved.map_or(begv, |r| r.start.pos())
        };
    }

    // Now pos is at beginning of target line.
    // If COLS was specified, advance to that column.
    let _ = host
        .edit_and_vars()
        .0
        .buffers
        .goto_buffer_emacs_byte_pos(current_id, pos);
    if let Some(goal) = goal_x {
        // GNU positions to COLS through the display engine, which needs a live
        // window with glyph matrices. The batch engine never runs that walk at
        // all -- `lcols` is consumed inside the interactive arm
        // (src/indent.c:2528-2558) -- so a batch `vertical-motion` leaves point
        // at the beginning of the line. Mirror that so display-driven Lisp such
        // as `shr-fill-line` sees GNU's line breaking.
        // GNU `move_it_in_display_line (&it, ZV, first_x + to_x, MOVE_TO_X)`
        // (src/indent.c:2540).  The walk below counts pixels from the LINE
        // start, so the window-relative goal plus the hscroll origin is the
        // target; see `ScreenLineExtent::goal_px_in_line_space`.
        let target = goal_target_on_screen_line(
            host,
            current_id,
            pos,
            screen_width,
            wrap,
            extent.goal_px_in_line_space(goal, column_width),
            column_width,
        )?;
        let _ = host
            .edit_and_vars()
            .0
            .buffers
            .goto_buffer_emacs_byte_pos(current_id, target);
    }
    Ok(Value::fixnum(moved))
}

/// GNU `move_it_in_display_line (&it, ZV, first_x + to_x, MOVE_TO_X)`
/// (src/indent.c:2540) over one screen row, for the fallback scanner.
///
/// The walk stops at the LAST position on the row whose pixel x does not pass
/// the goal, and never leaves the row: GNU's
/// `move_it_in_display_line_to` also stops where the display line itself ends
/// (`it->last_visible_x`), so a goal past everything the row draws answers the
/// row's end rather than running on into the next one.
///
/// Measured under GNU Emacs 31.0.90 on a 24-column window (body 24, so the
/// reachable columns are 0..=23 in BOTH a wrapped and a truncated window):
///
/// * a row of `x` characters answers column N for every goal N <= 23, and
///   saturates at column 23 for every goal above it -- truncated or wrapped;
/// * a row starting with a TAB answers the TAB's own position for goals 1..7
///   and only reaches the glyph after it at goal 8.
///
/// That last case is why `move-to-column` cannot stand in here: GNU stops
/// BEFORE the glyph that would pass the goal, while `move-to-column` moves
/// past a TAB to the column where it ends.
fn goal_target_on_screen_line<H: EditHost>(
    host: &mut H,
    buffer_id: BufferId,
    row_start: EmacsBytePos,
    screen_width: usize,
    wrap: LineWrap,
    goal: LineX,
    column_width: FrameColumnWidth,
) -> Result<EmacsBytePos, Flow> {
    let point_max = match host.edit_and_vars().0.buffers.get(buffer_id) {
        Some(buf) => buf.accessible_emacs_byte_region().end(),
        None => return Ok(row_start),
    };
    // Where this row ends, and WHY -- the reason decides whether the boundary
    // is itself a stop on this row.
    let row_end = next_screen_line_start_from(host, buffer_id, row_start, screen_width, wrap)?;
    let goal_px = goal.px().max(0);
    let stop_cache = DisplayStopCache::new();
    let mut scan = row_start;
    let mut column = 0usize;
    // Pixel x of the scan, in the same line-relative space as `goal_px`.
    // GNU's `move_it_in_display_line_to` compares `new_x > to_x` with
    // `new_x = x + single_glyph_width` (src/xdisp.c:10374-10390); this
    // scanner's canonical-cell projection of a glyph is `width *
    // FRAME_COLUMN_WIDTH`, which is exact for a monospace grid (a TTY, where
    // the width is 1) and for ordinary text on a GUI frame.
    let mut x_px = 0i64;
    let mut reached = row_start;

    while scan < point_max {
        if let Some(step) = row_end
            && step.next == scan
        {
            // The row's own end boundary.  It is a stop on THIS row only when
            // the row reached the window edge AND the text continues past it;
            // a `WORD_WRAP` break position is drawn on the next row, and a
            // newline was already taken as a stop below (it is a position on
            // the row that draws nothing).  A clipped `TRUNCATE` row cannot
            // reach here: its boundary is past the newline it skipped to, or
            // at `point_max`, and the walk below stops at the window edge
            // first.
            if step.end == ScreenLineEnd::Edge && x_px <= goal_px {
                reached = scan;
            }
            break;
        }
        // A stop past the row's right edge is not on this row at all.
        if column > screen_width {
            break;
        }
        if x_px <= goal_px {
            reached = scan;
        } else {
            break;
        }
        let Some(advance) = display_advance_at(host, buffer_id, scan.get(), column, &stop_cache)?
        else {
            break;
        };
        if advance.next_byte <= scan.get() || advance.hard_newline {
            // The newline is the row's last stop; nothing after it is on it.
            break;
        }
        scan = EmacsBytePos::new(advance.next_byte);
        column = column.saturating_add(advance.width);
        x_px = x_px.saturating_add((advance.width as i64).saturating_mul(column_width.px()));
    }
    // The row has one more stop than it has glyphs when the BUFFER is what
    // ended it.  GNU's walk tests `get_next_display_element` -- "Stop when ZV
    // reached" -- before it tests the row's right edge
    // (src/xdisp.c:10250-10257), so such a row returns MOVE_POS_MATCH_OR_ZV
    // with the iterator standing ON ZV; ZV draws nothing, so it sits one
    // column past the last glyph exactly as a newline does.
    //
    // Every other exit above breaks with `scan < point_max`, so `scan` can
    // only be at `point_max` here by the scan having run out of buffer -- this
    // is that stop and nothing else.  It stays subject to the row's right edge
    // and to the goal, which is what keeps a CLIPPED row's ZV off it: that ZV
    // is past the edge and is not drawn on this row at all.
    //
    // Measured under GNU Emacs 31.0.90, body width 80, one line of `x' with no
    // trailing newline, `(vertical-motion (cons GOAL 0))' from point-min,
    // identical truncating and wrapping:
    //
    //   len 78   goal 77 -> 78   goal 78..200 -> 79   (79 is ZV)
    //   len 79   goal 78 -> 79   goal 79..200 -> 80   (80 is ZV)
    //   len 80   goal 78 -> 79   goal 79..200 -> 80   (the row was CLIPPED, so
    //                                                  its ZV is not on it)
    if scan >= point_max && column <= screen_width && x_px <= goal_px {
        reached = scan;
    }
    Ok(reached)
}

/// Extract a `NUMBERP` argument as `f64`, including bignums.
///
/// GNU `extract_float` (`src/floatfns.c:77-81`) is `CHECK_NUMBER` followed by
/// `XFLOATINT`; the bignum conversion is the documented precision-loss path.
fn extract_number_float(value: &Value) -> Result<f64, Flow> {
    use malachite::base::num::conversion::traits::RoundingFrom;
    use malachite::base::rounding_modes::RoundingMode;
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(n as f64),
        ValueKind::Float => Ok(value.xfloat()),
        ValueKind::Veclike(VecLikeType::Bignum) => Ok(f64::rounding_from(
            value.as_bignum().expect("bignum value"),
            RoundingMode::Nearest,
        )
        .0),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("numberp"), *value],
        )),
    }
}

/// Build GNU's pixel goal for one Lisp column value.
///
/// `window_column_x` signals `args-out-of-range` with `(WINDOW COLUMN)` when
/// the pixel result leaves the C `int` range (`src/indent.c:2181-2183`).
fn canonical_goal_x(
    window: Option<Value>,
    column: Value,
    col: f64,
    column_width: FrameColumnWidth,
) -> Result<GoalX, Flow> {
    column_width.goal_x(col).ok_or_else(|| {
        signal(
            LispCondition::ArgsOutOfRange,
            vec![window.unwrap_or(Value::NIL), column],
        )
    })
}

/// Result of a display-property-aware screen-line scan.
///
/// `target` preserves GNU `vertical-motion`'s end-of-buffer behavior, while
/// `last_occupied_target` records the last row that actually counted as
/// motion. Pixel-distance consumers need the latter when an unterminated
/// final row exhausts the scan.
#[doc(hidden)]
pub struct ScreenLineMotionScan {
    pub(crate) target: EmacsBytePos,
    pub(crate) moved: i64,
    pub(crate) last_occupied_target: EmacsBytePos,
}

/// Resolve screen-line motion without changing point.
///
/// This is the shared display-motion seam used by both `vertical-motion` and
/// window scrolling. It prefers the last live redisplay snapshot and falls
/// back to the display-property-aware scanner for motion beyond the currently
/// visible rows.
#[doc(hidden)]
pub fn screen_line_motion_target<H: EditHost>(
    host: &mut H,
    current_buffer: BufferId,
    point: EmacsBytePos,
    window: Option<Value>,
    lines: i64,
) -> Result<(EmacsBytePos, i64), Flow> {
    let engine = host.motion_engine();
    if engine == MotionEngine::ComputeMotion {
        return scan_screen_line_motion_target_with_engine(
            host,
            current_buffer,
            point,
            window,
            lines,
            engine,
        )
        .map(|motion| (motion.target, motion.moved));
    }

    let point_lisp = {
        let Some(buf) = host.edit_and_vars().0.buffers.get(current_buffer) else {
            return Ok((point, 0));
        };
        let point = buf.accessible_emacs_byte_region().clamp(point);
        buf.emacs_byte_pos_to_lisp_char_pos(point)
    };

    // No goal column here, so the frame's canonical cell width is only carried
    // through; the resolver never reads it without a goal.
    let column_width = host
        .frame_column_width(window)
        .unwrap_or_else(|| FrameColumnWidth::new(1));
    if let Some(snapshot_motion) = host.resolve_motion(
        current_buffer,
        window,
        point_lisp,
        lines,
        None,
        None,
        column_width,
    )? {
        let target = host
            .edit_and_vars()
            .0
            .buffers
            .get(current_buffer)
            .map(|buf| buf.lisp_pos_to_emacs_byte_pos(snapshot_motion.target))
            .unwrap_or(point);
        return Ok((target, snapshot_motion.moved));
    }

    scan_screen_line_motion_target(host, current_buffer, point, window, lines)
        .map(|motion| (motion.target, motion.moved))
}

/// Scan screen lines without consulting retained redisplay geometry.
///
/// Callers use this when they have already consumed a live snapshot (and may
/// have reached its edge), or when that snapshot is stale for current layout
/// state. Keeping the scanner independently callable prevents a fallback from
/// accidentally re-entering the same retained rows.
#[doc(hidden)]
pub fn scan_screen_line_motion_target<H: EditHost>(
    host: &mut H,
    current_buffer: BufferId,
    point: EmacsBytePos,
    window: Option<Value>,
    lines: i64,
) -> Result<ScreenLineMotionScan, Flow> {
    let engine = host.motion_engine();
    scan_screen_line_motion_target_with_engine(host, current_buffer, point, window, lines, engine)
}

/// Bounded display-row distance from a starting buffer position forward to a
/// target position (GNU `try_scrolling`'s `move_it_to` distance check,
/// `src/xdisp.c:19570-19580`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayRowDistance {
    /// Reached or passed `target` within `rows` display rows (`rows <= limit`).
    Within(i64),
    /// Did not reach `target` within `limit` display rows.
    ExceedsLimit,
}

/// Count displayed screen rows from `from` forward to `target`, stopping once
/// `limit` rows have been crossed without reaching `target`.
///
/// Mirrors GNU `try_scrolling`'s backward-branch distance measurement
/// (`src/xdisp.c:19570-19580`), skipping invisible text, `selective-display`,
/// and display-string replacements rather than counting raw buffer newlines.
#[doc(hidden)]
pub fn count_screen_lines_between_bounded<H: EditHost>(
    host: &mut H,
    current_buffer: BufferId,
    from: EmacsBytePos,
    target: EmacsBytePos,
    window: Option<Value>,
    limit: i64,
) -> Result<DisplayRowDistance, Flow> {
    let (from, target) = {
        let Some(buf) = host.edit_and_vars().0.buffers.get(current_buffer) else {
            return Ok(DisplayRowDistance::Within(0));
        };
        let region = buf.accessible_emacs_byte_region();
        (region.clamp(from), region.clamp(target))
    };
    if from >= target {
        return Ok(DisplayRowDistance::Within(0));
    }

    let engine = host.motion_engine();
    let screen_width = vertical_motion_screen_extent(host, window).last_visible_col;
    let wrap = host.window_line_wrap(current_buffer, window, engine);
    let resolved =
        current_screen_line_start_with_truncation(host, current_buffer, from, screen_width, wrap)?;
    let mut cursor = resolved.map_or(from, |r| r.start.pos());
    let mut first_step = resolved.and_then(|r| r.first_step);
    let mut rows = 0_i64;
    let limit = limit.max(0);

    while cursor < target {
        let Some(step) = (match first_step.take() {
            Some(step) => Some(step),
            None => next_visible_line_start(host, current_buffer, cursor, screen_width, wrap)?,
        }) else {
            break;
        };
        if step.next <= cursor {
            break;
        }
        // If `target` falls strictly before `step.next`, it lies on the
        // current row (`cursor..step.next`), so no additional row boundary is
        // crossed to reach it.
        if step.next > target {
            cursor = step.next;
            break;
        }
        cursor = step.next;
        if !step.counts_forward_line(engine) {
            break;
        }
        if rows >= limit {
            return Ok(DisplayRowDistance::ExceedsLimit);
        }
        rows += 1;
    }

    if cursor >= target {
        Ok(DisplayRowDistance::Within(rows))
    } else {
        Ok(DisplayRowDistance::ExceedsLimit)
    }
}

/// GNU `vmotion` (`src/indent.c:1963`, which calls `compute_motion`): the
/// motion engine GNU's `window_scroll_for_long_lines` (`src/window.c:6242`)
/// and `Frecenter`'s long-line fallback (`src/window.c:7434`) use directly,
/// even when a display iterator is live.  Returns the target and the number
/// of lines actually moved.
pub fn vmotion_target<H: EditHost>(
    host: &mut H,
    current_buffer: BufferId,
    point: EmacsBytePos,
    window: Option<Value>,
    lines: i64,
) -> Result<(EmacsBytePos, i64), Flow> {
    let scan = scan_screen_line_motion_target_with_engine(
        host,
        current_buffer,
        point,
        window,
        lines,
        MotionEngine::ComputeMotion,
    )?;
    Ok((scan.target, scan.moved))
}

fn scan_screen_line_motion_target_with_engine<H: EditHost>(
    host: &mut H,
    current_buffer: BufferId,
    point: EmacsBytePos,
    window: Option<Value>,
    lines: i64,
    engine: MotionEngine,
) -> Result<ScreenLineMotionScan, Flow> {
    let point = {
        let Some(buf) = host.edit_and_vars().0.buffers.get(current_buffer) else {
            return Ok(ScreenLineMotionScan {
                target: point,
                moved: 0,
                last_occupied_target: point,
            });
        };
        buf.accessible_emacs_byte_region().clamp(point)
    };

    let screen_width = vertical_motion_screen_extent(host, window).last_visible_col;
    let wrap = host.window_line_wrap(current_buffer, window, engine);
    let resolved =
        current_screen_line_start_with_truncation(host, current_buffer, point, screen_width, wrap)?;
    let mut target = resolved.map_or(point, |r| r.start.pos());
    let mut first_step = resolved.and_then(|r| r.first_step);
    let mut moved = 0_i64;
    let mut last_occupied_target = target;

    if lines > 0 {
        for _ in 0..lines {
            let Some(step) = (match first_step.take() {
                Some(step) => Some(step),
                None => next_visible_line_start(host, current_buffer, target, screen_width, wrap)?,
            }) else {
                break;
            };
            target = step.next;
            if !step.counts_forward_line(engine) {
                break;
            }
            moved += 1;
            last_occupied_target = target;
        }
    } else if lines < 0 {
        (target, moved) = previous_screen_line_target(
            host,
            current_buffer,
            resolved.map_or(ScreenLineStart(point), |r| r.start),
            screen_width,
            wrap,
            (-lines) as usize,
        )?;
        last_occupied_target = target;
    }

    Ok(ScreenLineMotionScan {
        target,
        moved,
        last_occupied_target,
    })
}

// ---------------------------------------------------------------------------
// last_known_column cache (GNU src/indent.c:40-51, 323-342)
// ---------------------------------------------------------------------------
//
// GNU caches the column of point so a `current-column' that immediately follows
// an operation which already computed it (e.g. `indent-to') returns the cached
// value without rescanning the line.  This is not merely an optimization: it is
// observable, because the cached value reflects the `tab-width' in effect *when
// the column was computed*, even if `tab-width' has since changed (e.g. a
// dynamic `let' has been unwound).  Rescanning would use the current
// `tab-width' and produce a different answer (oracle test cx122).
//
// GNU keeps a single global tied to the current buffer; we additionally key on
// the buffer id so a buffer switch invalidates the cache, and on the buffer's
// modification tick so any edit invalidates it (GNU compares `MODIFF').

/// Column-affecting settings for a simple single-byte buffer with no display
/// table, overlays, or text properties. Two `current-column` queries on the
/// same buffer/tick/restriction with an identical `SimpleColumnStyle` can
/// reuse the cached column incrementally across the byte delta between points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SimpleColumnStyle {
    tab_width: TabWidth,
    line_end: LineEndPolicy,
    control: ControlRendering,
}

impl SimpleColumnStyle {
    fn from_buffer(buf: &Buffer) -> Self {
        let line_end = if buf.slots[crate::buffer::buffer::BUFFER_SLOT_SELECTIVE_DISPLAY.index()]
            == Value::T
        {
            LineEndPolicy::NewlineOrCarriageReturn
        } else {
            LineEndPolicy::Newline
        };
        Self {
            tab_width: TabWidth::from(
                buf.slots[crate::buffer::buffer::BUFFER_SLOT_TAB_WIDTH.index()],
            ),
            line_end,
            control: control_rendering_in_state(buf),
        }
    }
}

/// Identity of a buffer state under which a cached column remains valid.
///
/// Point movement, buffer edits, and restriction changes (including from
/// another parallel thread narrowing/widening the same buffer without bumping
/// `modiff`) self-invalidate via `(buffer_id, modiff, begv, zv)`, while buffer
/// switches, same-bounds no-op `widen`/`save-restriction`, and active frame
/// redisplay call [`invalidate_current_column`] explicitly, matching GNU
/// `src/indent.c:323-342`, `src/buffer.c:2351`, and `src/editfns.c:2941,3001,3126`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ColumnCacheKey {
    buffer_id: BufferId,
    modiff: i64,
    begv: EmacsBytePos,
    zv: EmacsBytePos,
}

impl ColumnCacheKey {
    #[inline]
    fn from_buffer(buf: &Buffer) -> Self {
        let range = buf.accessible_emacs_byte_region().range();
        Self {
            buffer_id: buf.id,
            modiff: buf.modified_tick(),
            begv: range.start(),
            zv: range.end(),
        }
    }
}

#[derive(Clone, Copy)]
struct LastKnownColumn {
    key: ColumnCacheKey,
    point: EmacsBytePos,
    column: usize,
    simple_style: Option<SimpleColumnStyle>,
}

thread_local! {
    static LAST_KNOWN_COLUMN: Cell<Option<LastKnownColumn>> = const { Cell::new(None) };
}

/// Clear the cached column of point.
///
/// Mirrors GNU `invalidate_current_column ()` (`src/indent.c:323-326`), called
/// on every actual buffer switch (`set_buffer_internal_2`, `src/buffer.c:2351`),
/// narrowing/widening/`save-restriction` unwind (`src/editfns.c:2941,3001,3126`),
/// and live frame redisplay passes that visit other windows/minibuffer.
pub fn invalidate_current_column() {
    LAST_KNOWN_COLUMN.with(|slot| slot.set(None));
}

/// Record the column of point after it has just been computed.
fn set_last_known_column(
    key: ColumnCacheKey,
    point: EmacsBytePos,
    column: usize,
    simple_style: Option<SimpleColumnStyle>,
) {
    LAST_KNOWN_COLUMN.with(|slot| {
        slot.set(Some(LastKnownColumn {
            key,
            point,
            column,
            simple_style,
        }))
    });
}

/// Return the cached column if it is still valid for `(key, point)`.
fn cached_current_column(key: ColumnCacheKey, point: EmacsBytePos) -> Option<usize> {
    LAST_KNOWN_COLUMN.with(|slot| {
        slot.get()
            .and_then(|c| (c.key == key && c.point == point).then_some(c.column))
    })
}

/// Return the cached `(point, column)` when it belongs to the same
/// `ColumnCacheKey` and `SimpleColumnStyle`, so a nearby `current-column`
/// query on a simple buffer can advance/retract incrementally.
fn cached_simple_column_anchor(
    key: ColumnCacheKey,
    style: SimpleColumnStyle,
) -> Option<(EmacsBytePos, usize)> {
    LAST_KNOWN_COLUMN.with(|slot| {
        slot.get().and_then(|c| {
            (c.key == key && c.simple_style == Some(style)).then_some((c.point, c.column))
        })
    })
}

// ---------------------------------------------------------------------------
// Argument helpers (local to this module)
// ---------------------------------------------------------------------------

fn expect_fixnump(val: &Value) -> Result<i64, Flow> {
    match val.kind() {
        ValueKind::Fixnum(n) => Ok(n),
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("fixnump"), *val],
        )),
    }
}

fn expect_wholenump(val: &Value) -> Result<usize, Flow> {
    match val.kind() {
        ValueKind::Fixnum(n) if n >= 0 => Ok(n as usize),
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("wholenump"), *val],
        )),
    }
}

// Well-known symbol ids for the display/column-scan hot path, interned once.
//
// GNU holds these names as staticpro'd statics (`Qinvisible`, `Qdisplay`,
// `Qcomposition`, `Vstandard_display_table`, ...) and never re-interns them
// per character. The scans below (`display_advance_at`, `next_display_stop`,
// their property probes, `scan_for_column`) run once per character or per
// display stop, so spelling the names out (`Value::symbol("...")`,
// `Obarray::symbol_value("...")`) re-hashed the same handful of literals on
// every advance: an ELB `scroll` run made ~4M `intern()` calls this way, and
// the short-string memcmp inside those lookups then swung with unrelated
// .rodata layout shifts. Each accessor interns once and caches the `SymId`
// (a plain index GC cannot invalidate), the same pattern as
// `cached_symbol_id!` in `runtime/eval` and the `syntax-table` symbol in
// `text/syntax`.
//
// Threading: the id resolves once from the process-global symbol registry
// through a `OnceLock` and reads lock-free afterwards, so any number of
// mutator threads share one resolution; no Lisp state is cached.

/// `Vstandard_display_table` (DEFVAR_LISP, src/buffer.c): the global display
/// table `display_advance_at` and `scan_for_column` fall back to per
/// character when `buffer-display-table` is nil.
#[inline(always)]
fn standard_display_table_sym_id() -> neovm_value::intern::SymId {
    static SYMBOL: OnceLock<neovm_value::intern::SymId> = OnceLock::new();
    *SYMBOL.get_or_init(|| neovm_value::intern::intern("standard-display-table"))
}

/// `buffer-display-table` (DEFVAR_PER_BUFFER): read through the buffer's slot
/// by identity each advance.
#[inline(always)]
fn buffer_display_table_sym_id() -> neovm_value::intern::SymId {
    static SYMBOL: OnceLock<neovm_value::intern::SymId> = OnceLock::new();
    *SYMBOL.get_or_init(|| neovm_value::intern::intern("buffer-display-table"))
}

/// `tab-width` (DEFVAR_PER_BUFFER): read through the buffer's slot by
/// identity on every width computation. `pub(crate)` for the char-width
/// policy's `&Context` read above the edit layer.
#[inline(always)]
#[doc(hidden)]
pub fn tab_width_sym_id() -> neovm_value::intern::SymId {
    static SYMBOL: OnceLock<neovm_value::intern::SymId> = OnceLock::new();
    *SYMBOL.get_or_init(|| neovm_value::intern::intern("tab-width"))
}

/// `long-line-threshold` (DEFVAR_LISP, src/buffer.c:5995-6042): the line
/// length above which redisplay sets `long_line_optimizations_p`, and the
/// gate of `current_column`'s approximation (src/indent.c:348-351).
#[inline(always)]
fn long_line_threshold_sym_id() -> neovm_value::intern::SymId {
    static SYMBOL: OnceLock<neovm_value::intern::SymId> = OnceLock::new();
    *SYMBOL.get_or_init(|| neovm_value::intern::intern("long-line-threshold"))
}

/// `large-hscroll-threshold` (DEFVAR_INT, src/buffer.c:6044): the column
/// above which GNU's long+truncated column scans take their shortcut.
#[inline(always)]
fn large_hscroll_threshold_sym_id() -> neovm_value::intern::SymId {
    static SYMBOL: OnceLock<neovm_value::intern::SymId> = OnceLock::new();
    *SYMBOL.get_or_init(|| neovm_value::intern::intern("large-hscroll-threshold"))
}

/// GNU's staticpro'd `Qinvisible`.
#[inline(always)]
fn invisible_prop_symbol() -> Value {
    static SYMBOL: OnceLock<neovm_value::intern::SymId> = OnceLock::new();
    Value::symbol(*SYMBOL.get_or_init(|| neovm_value::intern::intern("invisible")))
}

/// GNU's staticpro'd `Qdisplay`.
#[inline(always)]
fn display_prop_symbol() -> Value {
    static SYMBOL: OnceLock<neovm_value::intern::SymId> = OnceLock::new();
    Value::symbol(*SYMBOL.get_or_init(|| neovm_value::intern::intern("display")))
}

/// GNU's staticpro'd `Qcomposition`.
#[inline(always)]
fn composition_prop_symbol() -> Value {
    static SYMBOL: OnceLock<neovm_value::intern::SymId> = OnceLock::new();
    Value::symbol(*SYMBOL.get_or_init(|| neovm_value::intern::intern("composition")))
}

/// GNU's staticpro'd `Qspace` (the `(space ...)` display-spec tag).
#[inline(always)]
fn space_prop_symbol() -> Value {
    static SYMBOL: OnceLock<neovm_value::intern::SymId> = OnceLock::new();
    Value::symbol(*SYMBOL.get_or_init(|| neovm_value::intern::intern("space")))
}

/// GNU's staticpro'd `QCwidth`.
#[inline(always)]
fn width_keyword_symbol() -> Value {
    static SYMBOL: OnceLock<neovm_value::intern::SymId> = OnceLock::new();
    Value::symbol(*SYMBOL.get_or_init(|| neovm_value::intern::intern(":width")))
}

/// GNU's staticpro'd `QCrelative_width`.
#[inline(always)]
fn relative_width_keyword_symbol() -> Value {
    static SYMBOL: OnceLock<neovm_value::intern::SymId> = OnceLock::new();
    Value::symbol(*SYMBOL.get_or_init(|| neovm_value::intern::intern(":relative-width")))
}

/// GNU's staticpro'd `QCalign_to`.
#[inline(always)]
fn align_to_keyword_symbol() -> Value {
    static SYMBOL: OnceLock<neovm_value::intern::SymId> = OnceLock::new();
    Value::symbol(*SYMBOL.get_or_init(|| neovm_value::intern::intern(":align-to")))
}

pub(crate) fn dynamic_buffer_or_global_symbol_value<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    _dynamic: &[OrderedRuntimeBindingMap],
    buf: Option<&Buffer>,
    name: &str,
) -> Option<Value> {
    // Phase 10D: BUFFER_OBJFWD slots (always-local AND conditional)
    // store the live value in `buf.slots[offset]`. After
    // `set-default` propagation, conditional slots whose
    // local-flags bit is clear still reflect the latest global
    // default in their per-buffer slot, so reading the slot
    // directly is correct in both cases. `get_buffer_local`
    // returns None for conditional slots with the bit clear,
    // which would otherwise lose the live value here.
    vars.value_in_buffer(buf, neovm_value::intern::intern(name))
}

/// [`dynamic_buffer_or_global_symbol_value`] for a fixed GNU spelling.
///
/// Same per-buffer-slot / buffer-local / global precedence, entirely by
/// identity: the handle is a compile-time id and the slot and buffer-local
/// maps are keyed by the same identity.
#[doc(hidden)]
pub fn dynamic_buffer_or_global_symbol_value_fixed<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    _dynamic: &[OrderedRuntimeBindingMap],
    buf: Option<&Buffer>,
    symbol: &neovm_value::intern::WellKnown,
) -> Option<Value> {
    vars.value_in_buffer(buf, symbol.id())
}

/// A GNU tab stop width: only 1..=1000 are valid; other Lisp values mean eight.
/// This immutable value is local to one scan and carries no mutator state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TabWidth(usize);

impl From<Value> for TabWidth {
    fn from(value: Value) -> Self {
        Self(match value.as_fixnum() {
            Some(width @ 1..=1000) => width as usize,
            _ => 8,
        })
    }
}

impl TabWidth {
    const fn get(self) -> usize {
        self.0
    }
}

fn tab_width_in_state<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    _dynamic: &[OrderedRuntimeBindingMap],
    buf: Option<&Buffer>,
) -> TabWidth {
    // Resolve by identity while retaining GNU's validated tab-width fallback.
    TabWidth::from(
        vars.value_in_buffer(buf, tab_width_sym_id())
            .unwrap_or(Value::NIL),
    )
}

/// GNU SANE_TAB_WIDTH from an already-read `tab-width` value: only
/// 1..=1000 are valid, other Lisp values mean eight. The char-width
/// policy above the edit layer reads the current buffer's slot itself
/// (it holds the context by shared reference) and reuses this
/// validation, which is all of `tab_width_in_state` it needs.
#[doc(hidden)]
pub fn sane_tab_width_from_value(value: Value) -> usize {
    TabWidth::from(value).get()
}

fn indent_tabs_mode_in_state<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    dynamic: &[OrderedRuntimeBindingMap],
    buf: Option<&Buffer>,
) -> bool {
    dynamic_buffer_or_global_symbol_value(vars, dynamic, buf, "indent-tabs-mode")
        .is_none_or(|value| value.is_truthy())
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn buffer_read_only_active<'a, Vars: EditVariableRead<'a>>(vars: Vars, buf: &Buffer) -> bool {
    super::editfns::buffer_read_only_active_in_state(vars, &[], buf)
}

#[derive(Clone, Copy, Debug)]
struct ColumnScan {
    byte_pos: EmacsBytePos,
    column: usize,
    previous_byte_pos: EmacsBytePos,
    previous_column: usize,
    previous_code: Option<u32>,
}

#[cfg(not(any(test, feature = "test-support")))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct DisplayAdvance {
    pub(crate) next_byte: usize,
    pub(crate) width: usize,
    pub(crate) hard_newline: bool,
    pub(crate) unbreakable_wide: bool,
}
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug)]
pub struct DisplayAdvance {
    pub(crate) next_byte: usize,
    pub(crate) width: usize,
    pub(crate) hard_newline: bool,
    pub(crate) unbreakable_wide: bool,
}

#[cfg(any(test, feature = "test-support"))]
impl DisplayAdvance {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Copied next byte offset (VIS read arm, lead #1052).  The fields are
    /// `pub(crate)` in every arm; these getters are the only cross-crate
    /// read routes.
    pub(crate) fn next_byte_for_test(&self) -> usize {
        self.next_byte
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Copied display width (VIS read arm, lead #1052).
    pub(crate) fn width_for_test(&self) -> usize {
        self.width
    }
}

fn line_bounds(buf: &Buffer, point: EmacsBytePos) -> EmacsByteRange {
    let zv = buf.accessible_emacs_byte_region().end();
    let pt = buf.accessible_emacs_byte_region().clamp(point);
    // GNU `find_newline`: memchr over the contiguous gap segments.  The
    // byte-at-a-time walk through the checked accessor this replaces cost
    // ~35 Ir per byte -- 2.7K per `current-column` call in indent-region.
    let bol = bol_emacs_byte(buf, point);
    let eol = buf.next_newline_emacs_byte(pt, zv).unwrap_or(zv);
    EmacsByteRange::new(bol, eol)
}

/// Beginning of the line's source text at `point`: the byte after the
/// previous newline, or BEGV — GNU `find_newline`'s backward half. Kept
/// separate from `line_bounds` because a position-targeted column scan needs
/// only this half; see `scan_for_column`.
fn bol_emacs_byte(buf: &Buffer, point: EmacsBytePos) -> EmacsBytePos {
    let accessible = buf.accessible_emacs_byte_region();
    let begv = accessible.start();
    let pt = accessible.clamp(point);
    buf.prev_newline_emacs_byte(pt, begv)
        .map(|newline| newline.add_len(EmacsByteLen::new(1)))
        .unwrap_or(begv)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn next_column(column: usize, ch: char, tab_width: usize) -> usize {
    if ch == '\t' {
        let tab = tab_width.max(1);
        column + (tab - (column % tab))
    } else {
        column + neovm_value::emacs_char::char_width(ch)
    }
}

fn next_column_for_code(column: usize, code: u32, width: usize, tab_width: TabWidth) -> usize {
    if code == b'\t' as u32 {
        let tab = tab_width.get();
        column + (tab - (column % tab))
    } else {
        column + width
    }
}

fn raw_unibyte_display_width(byte: u8) -> usize {
    if !(0o40..0o177).contains(&byte) { 4 } else { 1 }
}

/// Upper bound (in chars) on how far ahead a single stop computation looks for
/// the next display-relevant property change. Mirrors GNU's
/// `TEXT_PROP_DISTANCE_LIMIT` (src/xdisp.c): it caps the interval walk so the
/// cost of recomputing a stop stays bounded even in a buffer with no display
/// properties at all, at the price of an occasional redundant recompute.
const DISPLAY_STOP_CHAR_CAP: usize = 100;

/// Per-scan cache of the next byte position at which a display-relevant property
/// (`invisible`, `display`, `composition`, or any overlay) could change, so the
/// per-char display scanner runs the three expensive property probes only at a
/// stop and skips them in between. This mirrors GNU's `it->stop_charpos` /
/// `compute_stop_pos` (src/xdisp.c) and reuses the same discipline as
/// `SyntaxPropRange` in syntax.rs: construct one fresh per forward scan so it
/// never observes a mid-scan edit (screen-line motion is read-only; font-lock
/// and syntax-propertize ran earlier).
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct DisplayStopCache {
    recompute_at: std::cell::Cell<usize>,
}

impl DisplayStopCache {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn new() -> Self {
        // recompute_at = 0 forces the first call (at any byte >= 0) to probe.
        Self {
            recompute_at: std::cell::Cell::new(0),
        }
    }

    /// The validation feature probes even below a cached stop. Consumers that
    /// freeze native inputs must refresh after that path too.
    fn probes_at(&self, byte: usize) -> bool {
        cfg!(feature = "display-stop-validate") || byte >= self.recompute_at.get()
    }

    /// True when the cache already proves no display/invisible/composition
    /// probe can trigger anywhere before `end`, so callers need not query
    /// `buffer_has_direct_display_stop_path`.
    fn is_clear_through(&self, end: EmacsBytePos) -> bool {
        !cfg!(feature = "display-stop-validate") && self.recompute_at.get() >= end.get()
    }
    #[cfg_attr(feature = "display-stop-validate", allow(unused_variables))]
    fn for_buffer<'a, Vars: EditVariableRead<'a>>(
        vars: Vars,
        buf: &Buffer,
        end: EmacsBytePos,
    ) -> Self {
        #[cfg(not(feature = "display-stop-validate"))]
        if buf.text_props_is_empty()
            && buf.overlays().is_empty()
            && crate::emacs_core::textprop::buffer_default_text_properties_is_nil(vars, buf)
        {
            return Self {
                recompute_at: std::cell::Cell::new(end.get()),
            };
        }
        Self::new()
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Counts how many times `display_advance_at` recomputes a stop (i.e. runs
    /// the three property probes). For plain text this must be O(scan / cap),
    /// not O(scan); a test asserts the ratio to guard against regressing to
    /// per-char probing.
    static DISPLAY_STOP_RECOMPUTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn reset_display_stop_recomputes_for_test() {
    DISPLAY_STOP_RECOMPUTES.with(|n| n.set(0));
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn display_stop_recomputes_for_test() -> usize {
    DISPLAY_STOP_RECOMPUTES.with(std::cell::Cell::get)
}

/// Byte position of the next stop after `byte`: the earliest place at which
/// `invisible`, `display`, or `composition` could change value, folding in the
/// coarse next-overlay-boundary (GNU `next_overlay_change`) and bounded by
/// `DISPLAY_STOP_CHAR_CAP` and the accessible end. The result is strictly
/// greater than `byte`, so the scan always makes progress before re-probing.
/// The display-relevant properties `display_advance_at` probes per stop. This is
/// the SINGLE source of truth binding together the three things that MUST agree:
/// the STOP-branch probes, the watched keys `next_display_stop` scans for, and
/// the fast-path validator. Adding a variant is a compiler-forced exhaustiveness
/// error in `key()` and `probe()`, and `ALL` carries it into every consumer, so
/// a new display-relevant probe cannot silently desync from the stop it computes
/// (the footgun of three hand-synced lists this replaces).
#[derive(Clone, Copy)]
enum DisplayStopProp {
    Invisible,
    Display,
    Composition,
}

impl DisplayStopProp {
    const ALL: [DisplayStopProp; 3] = [Self::Invisible, Self::Display, Self::Composition];

    /// The text-property name whose value-change bounds this property's run
    /// (what `next_display_stop` watches). The validation-only caller formats
    /// this name, so it stays a `&'static str` for diagnostics.
    #[cfg(feature = "display-stop-validate")]
    fn key(self) -> &'static str {
        match self {
            Self::Invisible => "invisible",
            Self::Display => "display",
            Self::Composition => "composition",
        }
    }

    /// The interned symbol for this property, resolved once (see the cached
    /// well-known-symbol block above): `next_display_stop` runs per display
    /// stop and must not re-intern the watched names each time.
    fn watched_symbol(self) -> Value {
        match self {
            Self::Invisible => invisible_prop_symbol(),
            Self::Display => display_prop_symbol(),
            Self::Composition => composition_prop_symbol(),
        }
    }

    /// Probe this property at `byte`, returning the coalesced run as
    /// `(display_width, run_end_byte)` when it is present and its run ends
    /// strictly after `byte` (run end clamped to `end`); None otherwise.
    fn probe<H: EditHost>(
        self,
        host: &mut H,
        buffer_id: crate::buffer::BufferId,
        byte: usize,
        column: usize,
        end: usize,
    ) -> Result<Option<(usize, usize)>, Flow> {
        let hit = match self {
            Self::Invisible => host
                .invisible_source_run_end(buffer_id, byte, InvisibleRunContext::DisplayMotion)?
                .filter(|&next_visible| next_visible > byte)
                .map(|next_visible| (0usize, next_visible)),
            Self::Display => {
                let (edit, vars) = host.edit_and_vars();
                display_run_at(vars, &edit.buffers, buffer_id, byte, column)
                    .filter(|&(_, run_end)| run_end > byte)
            }
            Self::Composition => {
                let (edit, vars) = host.edit_and_vars();
                composition_run_at(vars, &edit.buffers, buffer_id, byte)
                    .filter(|&(_, comp_end)| comp_end > byte)
            }
        };
        Ok(hit.map(|(width, run_end)| (width, run_end.min(end))))
    }
}

fn next_display_stop(
    buffers: &BufferManager,
    buffer_id: crate::buffer::BufferId,
    byte: usize,
    end: usize,
) -> usize {
    let Some(buf) = buffers.get(buffer_id) else {
        return end;
    };
    if buf.text_props_is_empty() && buf.overlays().is_empty() {
        return end.max(byte.saturating_add(1));
    }
    let char_pos = buf.emacs_byte_pos_to_char_pos_clamped(EmacsBytePos::new(byte));
    let cap_char = CharPos0::new(char_pos.get().saturating_add(DISPLAY_STOP_CHAR_CAP));
    // Watched keys derive from the SAME source as the probes (DisplayStopProp),
    // so a new probe automatically becomes a watched key here.
    let watched = DisplayStopProp::ALL.map(|prop| prop.watched_symbol());
    let change_char = buf.next_watched_property_change_at_char_pos(char_pos, cap_char, &watched);
    let mut stop = buf.char_pos_to_emacs_byte_pos_clamped(change_char).get();
    if let Some(overlay_boundary) = buf
        .overlays
        .next_boundary_after_emacs_byte_pos(EmacsBytePos::new(byte))
    {
        stop = stop.min(overlay_boundary.get());
    }
    stop.min(end).max(byte.saturating_add(1))
}

/// Buffer-local `selective-display` mode (GNU `src/indent.c:1268-1271`,
/// `src/xdisp.c:3396-3401`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectiveDisplayMode {
    /// `nil` or `0`: selective display is inactive.
    Off,
    /// Non-nil non-fixnum (e.g., `t`) or negative fixnum: `\r` hides text up
    /// to the next `\n`.
    HideAfterCarriageReturn,
    /// Positive fixnum `threshold`: logical lines indented by at least
    /// `threshold` columns are hidden under the preceding visible line.
    HideIndentedAtLeast(usize),
}

impl SelectiveDisplayMode {
    fn from_value(value: Value) -> Self {
        match value.kind() {
            ValueKind::Nil => Self::Off,
            ValueKind::Fixnum(0) => Self::Off,
            ValueKind::Fixnum(n) if n > 0 => Self::HideIndentedAtLeast(n as usize),
            _ => Self::HideAfterCarriageReturn,
        }
    }

    fn from_buffer(buf: &Buffer) -> Self {
        Self::from_value(buf.slots[crate::buffer::buffer::BUFFER_SLOT_SELECTIVE_DISPLAY.index()])
    }

    fn is_active(self) -> bool {
        !matches!(self, Self::Off)
    }

    fn hides_line_at(self, buf: &Buffer, line_start: EmacsBytePos, tab_width: TabWidth) -> bool {
        match self {
            Self::Off | Self::HideAfterCarriageReturn => false,
            Self::HideIndentedAtLeast(threshold) => {
                indented_beyond_p(buf, line_start, threshold, tab_width)
            }
        }
    }

    fn buffer_hides_line_at(buf: &Buffer, line_start: EmacsBytePos) -> bool {
        let selective = Self::from_buffer(buf);
        if !matches!(selective, Self::HideIndentedAtLeast(_)) {
            return false;
        }
        let tab_width =
            TabWidth::from(buf.slots[crate::buffer::buffer::BUFFER_SLOT_TAB_WIDTH.index()]);
        selective.hides_line_at(buf, line_start, tab_width)
    }

    /// GNU `selective_rlen` (`src/indent.c:1272-1274`): length of
    /// `DISP_INVIS_VECTOR(dp)` (display-table extra slot 4) when selective
    /// display is active and the active display table specifies one, else 0.
    fn display_table_ellipsis_len(self, display_table: Option<&Value>) -> usize {
        if !self.is_active() {
            return 0;
        }
        display_table
            .and_then(|dt| neovm_value::chartab::char_table_extra_slot_value(dt, 4))
            .and_then(|v| v.as_vector_data().map(|slice| slice.len()))
            .unwrap_or(0)
    }
}

/// Column indentation of the line starting at `pos` (GNU
/// `position_indentation`, `src/indent.c:1059-1088`).
fn position_indentation_columns(buf: &Buffer, pos: EmacsBytePos, tab_width: TabWidth) -> usize {
    let zv = buf.accessible_emacs_byte_region().end();
    let multibyte = buf.get_multibyte();
    let tab = tab_width.get();
    let mut scan = pos;
    let mut col = 0usize;
    while scan < zv {
        let Some(byte) = buf.emacs_byte_at_pos(scan) else {
            break;
        };
        match byte {
            b' ' => {
                col += 1;
                scan = scan.add_len(EmacsByteLen::new(1));
            }
            b'\t' => {
                col += tab - (col % tab);
                scan = scan.add_len(EmacsByteLen::new(1));
            }
            0o240 if !multibyte => {
                col += 1;
                scan = scan.add_len(EmacsByteLen::new(1));
            }
            _ => break,
        }
    }
    col
}

/// Whether the line starting at `pos` is indented by at least `threshold`
/// columns (GNU `indented_beyond_p`, `src/indent.c:1096-1106`). Blank lines
/// inherit the preceding line's indentation.
fn indented_beyond_p(
    buf: &Buffer,
    mut pos: EmacsBytePos,
    threshold: usize,
    tab_width: TabWidth,
) -> bool {
    let begv = buf.accessible_emacs_byte_region().start();
    while pos > begv && buf.emacs_byte_at_pos(pos) == Some(b'\n') {
        let prev = pos.saturating_sub_len(EmacsByteLen::new(1));
        pos = bol_emacs_byte(buf, prev);
    }
    position_indentation_columns(buf, pos, tab_width) >= threshold
}

/// Header values captured before any display-stop probe can run Lisp.
///
/// They are detached from World storage, with exactly the original read timing.
/// Character decoding after a probe still uses these captured headers, while
/// its Buffer loan is freshly acquired.
#[derive(Clone, Copy, Debug)]
struct DisplayCharacterHeaders {
    end: EmacsBytePos,
    tab_width: TabWidth,
    display_table: Option<Value>,
    selective: SelectiveDisplayMode,
}

static_assertions::assert_not_impl_any!(DisplayCharacterHeaders: Send, Sync);

impl DisplayCharacterHeaders {
    /// One out-of-line call per character reads all three variables, in the
    /// original order and at the original time: the two per-buffer slots
    /// inline as leaves, the standard table by the canonical walk, the owner
    /// only from a projected arm. Separate calls per variable kept the
    /// Context and the first answer live across the others (elb-scroll).
    #[inline(never)]
    #[doc(hidden)]
    pub fn read<'a, Vars: EditVariableRead<'a>>(vars: Vars, buf: &Buffer) -> Self {
        // `buffer-display-table` and `tab-width` are always-present buffer
        // slots (GNU `BVAR(buf, display_table)` / `BVAR(buf, tab_width)`),
        // matching `Obarray::value_in_buffer_with`'s slot-first read without
        // repeating the `SLOT_META_TABLE` lookup. `standard-display-table` is
        // almost always a plain global, so read its plain cell directly before
        // falling back to the general buffer-aware reader.
        let buf_table = buf.slots[crate::buffer::buffer::BUFFER_SLOT_BUFFER_DISPLAY_TABLE.index()];
        let display_table = if !buf_table.is_nil() {
            Some(buf_table)
        } else {
            let std_id = standard_display_table_sym_id();
            match vars.obarray().get_by_id(std_id).map(|sym| sym.value_cell()) {
                Some(neovm_value::symbol::ValueCell::Plain(v)) if !v.is_unbound() => {
                    (!v.is_nil()).then_some(v)
                }
                _ => vars
                    .value_in_buffer(Some(buf), std_id)
                    .filter(|v| !v.is_nil()),
            }
        };
        Self {
            end: buf.accessible_emacs_byte_region().end(),
            tab_width: TabWidth::from(
                buf.slots[crate::buffer::buffer::BUFFER_SLOT_TAB_WIDTH.index()],
            ),
            display_table,
            selective: SelectiveDisplayMode::from_buffer(buf),
        }
    }
}

/// Decode and advance one ordinary character without a Context or callback.
///
/// Both the cached-stop fast phase and the post-probe reborrow use this same
/// algorithm. The caller has checked `byte < headers.end` before any probes;
/// checking against the live buffer here would change the original timing.
#[inline(always)]
fn decode_display_character(
    buf: &Buffer,
    headers: DisplayCharacterHeaders,
    byte: EmacsBytePos,
    column: DisplayColumn,
) -> Option<DisplayAdvance> {
    let code = buf.char_after_emacs_byte_pos(byte).map(EmacsChar::code)?;
    let char_len = buf
        .char_after_emacs_byte_len(byte)
        .map(|len| len.max(EmacsByteLen::new(1)))
        .unwrap_or(EmacsByteLen::new(1));
    let width = buffer_char_display_width(buf, byte, code);
    let next_byte = byte
        .get()
        .saturating_add(char_len.get())
        .min(headers.end.get());
    if code == b'\n' as u32 {
        if let SelectiveDisplayMode::HideIndentedAtLeast(threshold) = headers.selective
            && next_byte < headers.end.get()
            && indented_beyond_p(
                buf,
                EmacsBytePos::new(next_byte),
                threshold,
                headers.tab_width,
            )
        {
            let mut hidden = EmacsBytePos::new(next_byte);
            while hidden < headers.end
                && indented_beyond_p(buf, hidden, threshold, headers.tab_width)
            {
                hidden = buf
                    .next_newline_emacs_byte(hidden, headers.end)
                    .map(|nl| nl.add_len(EmacsByteLen::new(1)))
                    .unwrap_or(headers.end);
            }
            // Stop right before the terminating newline of the hidden block
            // so the next iteration consumes that newline as a visible row
            // break (`src/indent.c:1744-1765`). If the hidden block ran to ZV
            // without a trailing newline, stop at ZV so the row ends at
            // BufferEnd.
            let stop_byte = if hidden.get() > next_byte
                && buf.emacs_byte_at_pos(hidden.saturating_sub_len(EmacsByteLen::new(1)))
                    == Some(b'\n')
            {
                hidden.saturating_sub_len(EmacsByteLen::new(1)).get()
            } else {
                hidden.get()
            };
            return Some(DisplayAdvance {
                next_byte: stop_byte.max(next_byte),
                width: headers
                    .selective
                    .display_table_ellipsis_len(headers.display_table.as_ref()),
                hard_newline: false,
                unbreakable_wide: false,
            });
        }
        return Some(DisplayAdvance {
            next_byte,
            width: 0,
            hard_newline: true,
            unbreakable_wide: false,
        });
    }
    if code == b'\r' as u32 && headers.selective == SelectiveDisplayMode::HideAfterCarriageReturn {
        let stop_byte = buf
            .next_newline_emacs_byte(EmacsBytePos::new(next_byte), headers.end)
            .unwrap_or(headers.end)
            .get();
        return Some(DisplayAdvance {
            next_byte: stop_byte.max(next_byte),
            width: headers
                .selective
                .display_table_ellipsis_len(headers.display_table.as_ref()),
            hard_newline: false,
            unbreakable_wide: false,
        });
    }

    let next_column = match headers
        .display_table
        .as_ref()
        .and_then(|dt| display_table_glyph_width(dt, code))
    {
        Some(glyph_width) => column.get().saturating_add(glyph_width),
        None => next_column_for_code(column.get(), code, width, headers.tab_width),
    };
    Some(DisplayAdvance {
        next_byte,
        width: next_column.saturating_sub(column.get()),
        hard_newline: false,
        unbreakable_wide: code > 0x7f && width > 1 && char_len.get() > 1,
    })
}

// The ordinary-character fast path below `display_advance_at` keeps the
// discipline this module's former `DisplayCharacterPhase` struct enforced
// (stage-3): below a cached display stop no property probe can call Lisp, so
// the headers read and the decode share ONE edit phase over the same buffer
// loan, and the values that leave it are copied coordinates, widths and table
// Values -- never references into the phase. The next stop reacquires after
// every callback.

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn display_advance_at<H: EditHost>(
    host: &mut H,
    buffer_id: crate::buffer::BufferId,
    byte: usize,
    column: usize,
    stop: &DisplayStopCache,
) -> Result<Option<DisplayAdvance>, Flow> {
    // The default ordinary-character path contains no callback. Keep its
    // complete World read phase together instead of reacquiring the buffer.
    // The validation feature retains the existing probe decision and order.
    #[cfg(not(feature = "display-stop-validate"))]
    if !stop.probes_at(byte) {
        let (edit, vars) = host.edit_and_vars();
        let Some(buffer) = edit.buffers.get(buffer_id) else {
            return Ok(None);
        };
        let headers = DisplayCharacterHeaders::read(vars, buffer);
        if byte >= headers.end.get() {
            return Ok(None);
        }
        return Ok(decode_display_character(
            buffer,
            headers,
            EmacsBytePos::new(byte),
            DisplayColumn::new(column),
        ));
    }

    let headers = {
        // Header loans end before any mutable stop/property probe. The copied
        // headers deliberately retain the original pre-probe value timing.
        let (edit, vars) = host.edit_and_vars();
        let buf = match edit.buffers.get(buffer_id) {
            Some(buf) => buf,
            None => return Ok(None),
        };
        DisplayCharacterHeaders::read(vars, buf)
    };
    let end = headers.end.get();
    if byte >= end {
        return Ok(None);
    }

    if byte >= stop.recompute_at.get() {
        // See next_screen_line_scan: display's window tests assert this.
        #[cfg(any(test, feature = "test-support"))]
        DISPLAY_STOP_RECOMPUTES.with(|n| n.set(n.get().saturating_add(1)));
        // STOP: probe each display-relevant property (DisplayStopProp) in order.
        // On a hit, return the coalesced run and arm the cache to re-probe at its
        // end (GNU sets it->stop_charpos to the run end so handle_stop refires).
        for prop in DisplayStopProp::ALL {
            if let Some((width, run_end)) = prop.probe(host, buffer_id, byte, column, end)? {
                stop.recompute_at.set(run_end);
                return Ok(Some(DisplayAdvance {
                    next_byte: run_end,
                    width,
                    hard_newline: false,
                    unbreakable_wide: false,
                }));
            }
        }

        // None present here: cache the span over which none can appear so the
        // following chars skip these probes entirely, then fall through to the
        // ordinary per-char width branch.
        stop.recompute_at.set(next_display_stop(
            &host.edit_and_vars().0.buffers,
            buffer_id,
            byte,
            end,
        ));
    } else {
        // FAST PATH: below the cached stop, no watched property can be present,
        // so skip the probes. The validator (opt-in via the `display-stop-validate`
        // feature, mirroring GNU's MARKER_DEBUG) re-runs every probe and asserts
        // none fire, catching a stale/over-far stop -- but it is OFF by default so
        // ordinary debug/test builds do not pay the per-char probes the cache
        // exists to skip. The DisplayStopProp enum already keeps the probe/key set
        // compiler-consistent, which is the always-on guard.
        #[cfg(feature = "display-stop-validate")]
        {
            let recompute_at = stop.recompute_at.get();
            for prop in DisplayStopProp::ALL {
                debug_assert!(
                    prop.probe(host, buffer_id, byte, column, end)?.is_none(),
                    "DisplayStopCache skipped a {} run at byte {byte} < stop {recompute_at}",
                    prop.key(),
                );
            }
        }
    }

    // A stop probe may have changed or killed the buffer. Reacquire it, but
    // keep the headers captured before probes, matching the existing timing.
    let buf = match host.edit_and_vars().0.buffers.get(buffer_id) {
        Some(buf) => buf,
        None => return Ok(None),
    };
    Ok(decode_display_character(
        buf,
        headers,
        EmacsBytePos::new(byte),
        DisplayColumn::new(column),
    ))
}

/// Compute the column width of a `(space ...)` display spec, mirroring GNU's
/// `check_display_width` (src/indent.c) — the column-only subset of the display
/// engine's spec evaluation. `col` is the current column at the spec (needed for
/// `:align-to`); the char-at-pos width factor for `:relative-width` is applied by
/// the caller. Returns the width in canonical columns, or None when the spec
/// carries no width-bearing keyword (in which case GNU lets the underlying
/// character display at its own width).
///
/// GNU's exact precedence (indent.c:506-520):
///   * `:width N` or `:relative-width N` — N a FIXNUM in [0, INT_MAX] -> width N.
///   * a FLOAT `:relative-width` -> round(F).  (A float `:width` is NOT honored:
///     GNU only inspects the *last* `plist_get` result for the float branch, and
///     for `:width` that result was overwritten by the `:relative-width` lookup.)
///   * `:align-to COL` — COL a FIXNUM in [col, col+INT_MAX] -> width COL - col.
///   * a FLOAT `:align-to` in [col, ...] -> round(COL) - col.
fn space_spec_width(plist: Value, col: usize) -> Option<usize> {
    let qcwidth = width_keyword_symbol();
    let qcrel = relative_width_keyword_symbol();
    let qcalign = align_to_keyword_symbol();

    // GNU's `align_to_max` upper bound for `:align-to` is `col + INT_MAX`
    // (indent.c:501-504); `:width`/`:relative-width` use plain `INT_MAX`.
    let int_max = i64::from(i32::MAX);
    let align_to_max = (col as i64).saturating_add(int_max);

    // `:width N` (fixnum), else `:relative-width N` (fixnum). GNU's `||` leaves
    // `prop` holding the `:relative-width` value when `:width` is absent/non-fixnum.
    let width_prop = neovm_value::plist::plist_get(plist, &qcwidth).unwrap_or(Value::NIL);
    if let Some(n) = ranged_fixnum(width_prop, 0, int_max) {
        return Some(n as usize);
    }
    let rel_prop = neovm_value::plist::plist_get(plist, &qcrel).unwrap_or(Value::NIL);
    if let Some(n) = ranged_fixnum(rel_prop, 0, int_max) {
        return Some(n as usize);
    }
    // Float branch reads the *last* probed value, which is `:relative-width`.
    if let Some(f) = rel_prop.as_float()
        && (0.0..=(i32::MAX as f64)).contains(&f)
    {
        return Some((f + 0.5) as usize);
    }
    // `:align-to COL`: width = COL - col.
    let align_prop = neovm_value::plist::plist_get(plist, &qcalign).unwrap_or(Value::NIL);
    if let Some(n) = ranged_fixnum(align_prop, col as i64, align_to_max) {
        return Some((n as usize).saturating_sub(col));
    }
    if let Some(f) = align_prop.as_float()
        && f >= col as f64
        && f <= align_to_max as f64
    {
        return Some(((f + 0.5) as usize).saturating_sub(col));
    }
    None
}

/// GNU `RANGED_FIXNUMP (lo, x, hi)` — `x` is a fixnum in `[lo, hi]`.
fn ranged_fixnum(value: Value, lo: i64, hi: i64) -> Option<i64> {
    let n = value.as_fixnum()?;
    if n >= lo && n <= hi { Some(n) } else { None }
}

/// If buffer position `byte` carries a `display` property (text property OR
/// overlay — GNU consults both via `get_char_property_and_overlay`) whose value
/// replaces the covered text for layout, return `(display_width, run_end_byte)`.
/// Mirrors GNU's `check_display_width` (src/indent.c): a `display` STRING lays
/// out at its `string-width`; a `(space ...)` spec at the width computed by
/// `space_spec_width`. `column` is the current column at `byte`, needed for
/// `(space :align-to ...)`. Image/slice specs are measured by GNU through the
/// display iterator; on TTY/batch frames they fall back to a one-column
/// placeholder while still replacing the whole property range.
fn display_run_at<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buffer_id: crate::buffer::BufferId,
    byte: usize,
    column: usize,
) -> Option<(usize, usize)> {
    let buf = buffers.get(buffer_id)?;
    let charpos0 = buf.emacs_byte_pos_to_char_pos_clamped(EmacsBytePos::new(byte));
    let charpos1 = charpos0.get() as i64 + 1;

    // GNU `get_char_property_and_overlay (pos, Qdisplay, ...)`: returns the
    // `display` value and, when it came from an overlay, the overlay itself.
    let display_sym = display_prop_symbol();
    let (display, overlay) = super::textprop::buffer_overlay_property_at_byte_pos(
        vars,
        buffers,
        buf,
        byte,
        display_sym,
        None,
    )
    .map(|(v, ov)| (v, Some(ov)))
    .or_else(|| {
        let v = super::textprop::builtin_get_text_property_in_state(
            vars,
            buffers,
            &[Value::fixnum(charpos1), display_sym],
        )
        .ok()?;
        if v.is_nil() { None } else { Some((v, None)) }
    })?;

    let is_space_spec = display.is_cons() && display.cons_car() == space_prop_symbol();

    // Compute the spec's column width (GNU `check_display_width`'s `width`).
    let mut width = if let Some(disp_str) = display.as_lisp_string() {
        // `display` STRING -> its display columns.
        lisp_string_display_columns(disp_str)
    } else if is_space_spec {
        // `(space ...)` spec -> evaluate the `:width`/`:relative-width`/`:align-to`
        // keywords. A spec with no width-bearing keyword leaves the char at its
        // own width.
        space_spec_width(display.cons_cdr(), column)?
    } else if display_image_or_slice_spec_p(display) {
        // GNU `check_display_width` measures image/slice display specs via the
        // display iterator. On a TTY/batch frame, bare image and slice specs
        // render as a single-column placeholder.
        1
    } else {
        // other display specs do not contribute a computable column width here.
        return None;
    };

    // `:relative-width` is multiplied by the column width of the covered char
    // (GNU multiplies by `MULTIBYTE_BYTES_WIDTH` of the char at POS).
    if is_space_spec
        && neovm_value::plist::plist_get(display.cons_cdr(), &relative_width_keyword_symbol())
            .is_some_and(|v| !v.is_nil())
    {
        let scan_pos = EmacsBytePos::new(byte);
        if let Some(code) = buf.char_after_emacs_byte_pos(scan_pos).map(EmacsChar::code) {
            let char_w = buffer_char_display_width(buf, scan_pos, code);
            width = width.saturating_mul(char_w);
        }
    }

    // End of the run: overlay-end for overlay `display`, else the text-property
    // range end (GNU `OVERLAY_END` vs `get_property_and_range`).
    let run_end_byte = if let Some(ov) = overlay {
        buf.overlays
            .overlay_end_emacs_byte_pos(ov)
            .map(|p| p.get())
            .unwrap_or_else(|| buf.accessible_emacs_byte_region().end().get())
    } else {
        let run_end_char1 = super::textprop::builtin_next_single_property_change_in_state(
            vars,
            buffers,
            &[Value::fixnum(charpos1), display_prop_symbol()],
        )
        .ok()
        .and_then(|v| match v.kind() {
            ValueKind::Fixnum(n) => Some(n),
            _ => None,
        })
        .unwrap_or_else(|| buf.accessible_char_region().end().get() as i64 + 1);
        buf.char_pos_to_emacs_byte_pos_clamped(CharPos0::new((run_end_char1 - 1).max(0) as usize))
            .get()
    };
    Some((width, run_end_byte))
}

fn display_image_or_slice_spec_p(spec: Value) -> bool {
    if !spec.is_cons() {
        return false;
    }
    let car = spec.cons_car();
    car.is_bare_symbol_named("image") || car.is_bare_symbol_named("slice")
}

/// If display table `dt` remaps character `code` to a glyph vector, return the
/// total display width of that glyph sequence (each glyph's character at its
/// own width). Returns None when there is no glyph-vector entry for `code`.
fn display_table_glyph_width(dt: &Value, code: u32) -> Option<usize> {
    // POINT lookup, not `char_table_ref_and_range`: this only needs the glyph
    // vector at `code`, never the surrounding range. The range variant
    // (`ct_value_span_at`, extended cell-by-cell) was ~15% of Doom
    // scroll CPU here -- pure waste, since the span it computes is discarded.
    // `ct_ref` resolves the identical effective value (same local/default/
    // parent descent) and adds an ASCII fast-cache the range variant lacks.
    let entry = neovm_value::chartab::ct_ref(dt, i64::from(code));
    let glyphs = entry.as_vector_data()?;
    let mut total = 0usize;
    for glyph in glyphs.iter() {
        let w = match glyph.kind() {
            // A glyph code packs the character in the low 22 bits (face above).
            ValueKind::Fixnum(n) => char::from_u32((n & 0x3F_FFFF) as u32)
                .map(neovm_value::emacs_char::char_width)
                .unwrap_or(1),
            _ => 1,
        };
        total += w;
    }
    Some(total)
}

/// If a `composition` property begins at buffer byte `byte`, return
/// `(composed_width, run_end_byte)` — the composed glyphs' display width and the
/// byte position just past the composed characters. Returns None otherwise.
fn composition_run_at<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &crate::buffer::BufferManager,
    buffer_id: crate::buffer::BufferId,
    byte: usize,
) -> Option<(usize, usize)> {
    let buf = buffers.get(buffer_id)?;
    let charpos0 = buf.emacs_byte_pos_to_char_pos_clamped(EmacsBytePos::new(byte));
    let charpos1 = charpos0.get() as i64 + 1;
    // Resolve the property here (the edit layer owns textprop); the width
    // itself comes from the substrate's host-free C7 table.
    let seams = crate::buffer::composition::seams();
    let prop_sym = seams.property_symbol();
    let width_env = || {
        static CHAR_WIDTH_TABLE_SYM: std::sync::OnceLock<neovm_value::intern::SymId> =
            std::sync::OnceLock::new();
        let cwt_sym =
            *CHAR_WIDTH_TABLE_SYM.get_or_init(|| neovm_value::intern::intern("char-width-table"));
        let char_width_table = vars
            .value_in_buffer(Some(buf), cwt_sym)
            .filter(|v| v.is_char_table());
        let control_char_width = match control_rendering_in_state(buf) {
            ControlRendering::Caret => crate::buffer::composition::ControlCharWidth::Caret,
            ControlRendering::Octal => crate::buffer::composition::ControlCharWidth::Octal,
        };
        crate::buffer::composition::CompositionWidthEnv {
            char_width_table,
            control_char_width,
        }
    };
    // GNU `composition_compute_stop_pos` (`src/composite.c:1080-1084`) requires
    // `start >= charpos` (a scan starting mid-composition does not compose) and
    // `composition_valid_p (start, end, prop)` (`end - start == length`),
    // unclipped by narrowing (`get_property_and_range`).
    if let Some((prop, run_start, run_end)) =
        buf.text_props_single_property_unclipped_char_range(charpos0, prop_sym, None)
    {
        if run_start != charpos0 {
            return None;
        }
        let metrics = seams.width_of(prop, buf, charpos1, width_env())?;
        let len_usize = usize::try_from(metrics.char_len).ok()?;
        if len_usize == 0 || run_end.get().saturating_sub(run_start.get()) != len_usize {
            return None;
        }
        let end_byte = buf.char_pos_to_emacs_byte_pos_clamped(run_end).get();
        return Some((metrics.width.max(0) as usize, end_byte));
    }
    // Fallback for `category`-inherited composition properties (not stored as
    // a direct `composition` interval).
    let prop = super::textprop::builtin_get_text_property_in_state(
        vars,
        buffers,
        &[
            Value::fixnum(charpos1),
            prop_sym,
            Value::make_buffer(buffer_id),
        ],
    )
    .ok()?;
    if prop.is_nil() {
        return None;
    }
    let metrics = seams.width_of(prop, buf, charpos1, width_env())?;
    let len_usize = usize::try_from(metrics.char_len).ok()?;
    if len_usize == 0 {
        return None;
    }
    let end_charpos0 = charpos0.get().saturating_add(len_usize);
    let end_byte = buf
        .char_pos_to_emacs_byte_pos_clamped(CharPos0::new(end_charpos0))
        .get();
    Some((metrics.width.max(0) as usize, end_byte))
}

/// Total display columns of a Lisp string (sum of per-character display widths).
fn lisp_string_display_columns(text: &LispString) -> usize {
    let mut total = 0usize;
    if text.is_multibyte() {
        let bytes = text.as_bytes();
        let mut pos = 0usize;
        while pos < bytes.len() {
            let (code, len) = neovm_value::emacs_char::string_char(&bytes[pos..]);
            total += char::from_u32(code.code())
                .map(neovm_value::emacs_char::char_width)
                .unwrap_or(1);
            pos += len;
        }
    } else {
        for &b in text.as_bytes() {
            total += raw_unibyte_display_width(b);
        }
    }
    total
}

fn buffer_char_display_width(buf: &Buffer, byte_pos: EmacsBytePos, code: u32) -> usize {
    if !buf.get_multibyte() {
        return buf
            .emacs_byte_at_pos(byte_pos)
            .map(raw_unibyte_display_width)
            .unwrap_or(1);
    }
    if neovm_value::emacs_char::char_byte8_p(code) {
        4
    } else if let Some(ch) = char::from_u32(code) {
        neovm_value::emacs_char::char_width(ch)
    } else {
        1
    }
}

fn current_buffer_line_bounds(
    buffers: &BufferManager,
    buffer_id: crate::buffer::BufferId,
    point: EmacsBytePos,
) -> Result<EmacsByteRange, Flow> {
    let buf = buffers.get(buffer_id).ok_or_else(|| {
        signal(
            LispCondition::Error,
            vec![Value::string("No current buffer")],
        )
    })?;
    Ok(line_bounds(buf, point))
}

/// Byte position of the next change of char-property `prop` (text property
/// or overlay) strictly after `byte`, clamped to `limit`.  GNU's
/// `scan_for_column` re-probes `invisible` only when `scan == next_boundary`
/// (`skip_invisible`, indent.c); neomacs extends the same memo to the
/// `display` and `composition` probes, so a property-free line costs one
/// boundary lookup per property instead of three full lookups per character.
fn next_char_property_boundary_byte(
    buffers: &BufferManager,
    buffer_id: crate::buffer::BufferId,
    byte: usize,
    prop: Value,
    limit: usize,
) -> usize {
    let Some(buf) = buffers.get(buffer_id) else {
        return limit;
    };
    // GNU next-single-char-property-change = the nearer of the text
    // property's next change and the next overlay boundary; both stores are
    // byte-keyed, so no char<->byte round trips (they dominated the first
    // cut of this memo).
    let limit_pos = EmacsBytePos::new(limit);
    let pos = EmacsBytePos::new(byte);
    let text_next = buf
        .text_props_next_single_change_after_emacs_byte_pos_bounded(pos, prop, limit_pos)
        .map(|p| p.get())
        .unwrap_or(limit);
    let overlay_next = buf
        .overlays
        .next_boundary_after_until_emacs_byte_pos(pos, limit_pos)
        .map(|p| p.get())
        .unwrap_or(limit);
    let next = text_next.min(overlay_next).min(limit);
    if next > byte { next } else { limit }
}

/// Closed scan targets prevent combining a point limit with a column goal.
/// They carry only positions/columns, and are local to the current mutator call.
#[derive(Clone, Copy, Debug)]
enum ColumnTarget {
    Position(EmacsBytePos),
    Column(DisplayColumn),
}

/// Whether a column scan may take GNU's long+truncated shortcut
/// (`scan_for_column`, src/indent.c:629-668).
///
/// `Exact` is for callers where GNU does not reach that code: the reader's
/// invalid-read-syntax column (GNU `current_column`'s simple scan when the
/// buffer has no intervals/overlays and is unibyte) and the auto-hscroll
/// primitive (which has its own hscroll jump at the hscroll call site).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColumnScanPolicy {
    Exact,
    GnuLongTruncated,
}

/// GNU selective-display recognizes CR as line end only for the symbol t.
/// This per-scan copy has no Lisp handles or shared mutable state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineEndPolicy {
    Newline,
    NewlineOrCarriageReturn,
}

impl LineEndPolicy {
    fn is_line_end(self, code: u32) -> bool {
        match self {
            Self::Newline => code == u32::from(b'\n'),
            Self::NewlineOrCarriageReturn => matches!(code, 10 | 13),
        }
    }
}

/// Per-scan control-character rendering, immutable and safe for any mutator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ControlRendering {
    Caret,
    Octal,
}

impl ControlRendering {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn width(self) -> usize {
        match self {
            Self::Caret => 2,
            Self::Octal => 4,
        }
    }
}

/// Control rendering is read only if a scan encounters a control character.
/// The answer lives in the scan's OnceCell, never in shared mutator state.
#[cold]
fn control_rendering_in_state(buf: &Buffer) -> ControlRendering {
    if buf.slots[crate::buffer::buffer::BUFFER_SLOT_CTL_ARROW.index()].is_truthy() {
        ControlRendering::Caret
    } else {
        ControlRendering::Octal
    }
}

/// A display-vector newline stops inside the vector without consuming its
/// source character. Non-newline glyphs each occupy one column in indent.c.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColumnAdvance {
    Continue(DisplayColumn),
    EndOfLine(DisplayColumn),
}

fn advance_column_glyphs(
    column: DisplayColumn,
    entry: &Value,
    tab_width: TabWidth,
    line_end: LineEndPolicy,
) -> Option<ColumnAdvance> {
    let glyphs = entry.as_vector_data()?;
    let mut column = column.get();
    for glyph in glyphs.iter() {
        let code = super::display_metrics::display_glyph_character(glyph)
            .map(|character| character.code())
            .unwrap_or(u32::from(b' '));
        if line_end.is_line_end(code) {
            return Some(ColumnAdvance::EndOfLine(DisplayColumn::new(column)));
        }
        column = if code == u32::from(b'\t') {
            next_column_for_code(column, code, 1, tab_width)
        } else {
            column.saturating_add(1)
        };
    }
    Some(ColumnAdvance::Continue(DisplayColumn::new(column)))
}

/// Length of the longest prefix of `bytes` consisting solely of printable
/// ASCII (`0x20..=0x7E`), scanned 8 bytes at a time via SWAR.
///
/// Proof of correctness for each 64-bit word `w`:
/// - If every byte `b` is in `0x20..=0x7E`, then `b & 0x80 == 0`, `b - 0x20`
///   is in `0x00..=0x5E` (no borrow, bit 7 = 0), and `b + 0x01` is in
///   `0x21..=0x7F` (no carry, bit 7 = 0), so the mask expression is `0`.
/// - Conversely, if any byte lies outside `0x20..=0x7E`, the least-significant
///   such byte receives no carry/borrow from earlier bytes and sets bit 7 in
///   `w` (`>= 0x80`), `w - 0x2020..` (`< 0x20`), or `w + 0x0101..` (`== 0x7F`),
///   so the mask expression is non-zero.
#[inline]
fn printable_ascii_prefix_len(bytes: &[u8]) -> usize {
    const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
    const LO_BIAS: u64 = 0x2020_2020_2020_2020;
    const HI_BIAS: u64 = 0x0101_0101_0101_0101;

    #[inline(always)]
    fn word_all_printable(w: u64) -> bool {
        ((w | w.wrapping_sub(LO_BIAS) | w.wrapping_add(HI_BIAS)) & HIGH_BITS) == 0
    }

    let mut i = 0usize;
    // 32-byte unrolled loop to maximize instruction-level parallelism.
    let (chunks32, _) = bytes.as_chunks::<32>();
    for chunk in chunks32 {
        let (words, _) = chunk.as_chunks::<8>();
        if word_all_printable(u64::from_ne_bytes(words[0]))
            && word_all_printable(u64::from_ne_bytes(words[1]))
            && word_all_printable(u64::from_ne_bytes(words[2]))
            && word_all_printable(u64::from_ne_bytes(words[3]))
        {
            i += 32;
        } else {
            break;
        }
    }
    let (chunks8, _) = bytes[i..].as_chunks::<8>();
    for &word in chunks8 {
        if word_all_printable(u64::from_ne_bytes(word)) {
            i += 8;
        } else {
            break;
        }
    }
    while i < bytes.len() && (0x20..=0x7E).contains(&bytes[i]) {
        i += 1;
    }
    i
}

/// Advance `column` forward across `range` in a simple single-byte buffer with
/// no display table, resetting to column 0 on any `style.line_end` byte.
fn advance_simple_column_forward(
    buf: &Buffer,
    range: EmacsByteRange,
    mut column: usize,
    style: SimpleColumnStyle,
) -> usize {
    let tab = style.tab_width.get();
    let ctrl_width = style.control.width();
    let _ = buf.try_for_each_emacs_byte_range_chunk::<std::convert::Infallible>(range, |chunk| {
        count_column_scan_characters(chunk.len());
        let mut idx = 0usize;
        while idx < chunk.len() {
            let run = printable_ascii_prefix_len(&chunk[idx..]);
            if run > 0 {
                column = column.saturating_add(run);
                idx += run;
                if idx >= chunk.len() {
                    break;
                }
            }
            let b = chunk[idx];
            idx += 1;
            if style.line_end.is_line_end(u32::from(b)) {
                column = 0;
            } else if b == b'\t' {
                column = column.saturating_add(tab - (column % tab));
            } else if b < 0x20 || b == 0x7F {
                column = column.saturating_add(ctrl_width);
            } else {
                // Single-byte buffer with byte >= 0x80 (unibyte raw byte).
                column = column.saturating_add(4);
            }
        }
        Ok(())
    });
    column
}

/// Retract `column` backward across `range` (`point..anchor`) in a simple
/// single-byte buffer with no display table. Succeeds only when no line-end
/// byte and no TAB appear inside `range` (every remaining byte has a
/// position-independent display width); otherwise returns `None` so the caller
/// falls back to a full line scan from BOL.
fn retract_simple_column_same_line(
    buf: &Buffer,
    range: EmacsByteRange,
    anchor_column: usize,
    style: SimpleColumnStyle,
) -> Option<usize> {
    let ctrl_width = style.control.width();
    let mut delta = 0usize;
    let res = buf.try_for_each_emacs_byte_range_chunk::<()>(range, |chunk| {
        let mut idx = 0usize;
        while idx < chunk.len() {
            let run = printable_ascii_prefix_len(&chunk[idx..]);
            if run > 0 {
                delta = delta.saturating_add(run);
                count_column_scan_characters(run);
                idx += run;
                if idx >= chunk.len() {
                    break;
                }
            }
            let b = chunk[idx];
            count_column_scan_character();
            idx += 1;
            if style.line_end.is_line_end(u32::from(b)) || b == b'\t' {
                return Err(());
            } else if b < 0x20 || b == 0x7F {
                delta = delta.saturating_add(ctrl_width);
            } else {
                delta = delta.saturating_add(4);
            }
        }
        Ok(())
    });
    res.ok().and_then(|()| anchor_column.checked_sub(delta))
}

/// Fast exact `current-column` for a simple single-byte buffer with no display
/// table, using incremental delta reuse from `LAST_KNOWN_COLUMN` when on the
/// same buffer/tick/restriction/style, else scanning `bol..point` with SWAR.
///
/// Work is `O(min(|point - cached_point|, point - bol))` for forward moves and
/// for backward moves that do not cross a `\t`:
/// - Forward jumps past `NEWLINE_PROBE_THRESHOLD` probe `prev_line_end_emacs_byte`
///   (honoring `style.line_end`, including `\r` under `selective-display = t`)
///   so multi-line jumps across megabytes scan only `bol..point`.
/// - Backward jumps compare distance to `begv` and probe `prev_line_end_emacs_byte`
///   within `delta` bytes of `point`, so jumps toward BOL never retract across
///   an entire long line.
/// - Because a tab's displayed width depends on the column preceding it, a
///   backward move that crosses `\t` cannot retract locally and falls back to
///   scanning `bol..point`.
fn simple_buffer_current_column(
    buf: &Buffer,
    key: ColumnCacheKey,
    point: EmacsBytePos,
) -> (usize, SimpleColumnStyle) {
    const NEWLINE_PROBE_THRESHOLD: usize = 256;
    let style = SimpleColumnStyle::from_buffer(buf);
    if point <= key.begv {
        return (0, style);
    }
    let probe_line_end = match style.line_end {
        LineEndPolicy::Newline => crate::buffer::buffer_text::LineEnd::Newline,
        LineEndPolicy::NewlineOrCarriageReturn => {
            crate::buffer::buffer_text::LineEnd::NewlineOrCarriageReturn
        }
    };
    if let Some((cached_point, cached_col)) = cached_simple_column_anchor(key, style) {
        match point.cmp(&cached_point) {
            std::cmp::Ordering::Equal => return (cached_col, style),
            std::cmp::Ordering::Greater => {
                let delta = point.get() - cached_point.get();
                if delta > NEWLINE_PROBE_THRESHOLD
                    && let Some(line_break) =
                        buf.prev_line_end_emacs_byte(point, cached_point, probe_line_end)
                {
                    let bol = line_break.add_len(EmacsByteLen::new(1));
                    let col = advance_simple_column_forward(
                        buf,
                        EmacsByteRange::new(bol, point),
                        0,
                        style,
                    );
                    return (col, style);
                }
                let col = advance_simple_column_forward(
                    buf,
                    EmacsByteRange::new(cached_point, point),
                    cached_col,
                    style,
                );
                return (col, style);
            }
            std::cmp::Ordering::Less => {
                let delta = cached_point.get() - point.get();
                let dist_from_begv = point.get() - key.begv.get();
                if delta < dist_from_begv {
                    if delta > NEWLINE_PROBE_THRESHOLD
                        && let Some(line_break) = buf.prev_line_end_emacs_byte(
                            point,
                            EmacsBytePos::new(point.get() - delta),
                            probe_line_end,
                        )
                    {
                        let bol = line_break.add_len(EmacsByteLen::new(1));
                        let col = advance_simple_column_forward(
                            buf,
                            EmacsByteRange::new(bol, point),
                            0,
                            style,
                        );
                        return (col, style);
                    }
                    if let Some(col) = retract_simple_column_same_line(
                        buf,
                        EmacsByteRange::new(point, cached_point),
                        cached_col,
                        style,
                    ) {
                        return (col, style);
                    }
                }
            }
        }
    }
    let bol = buf
        .prev_line_end_emacs_byte(point, key.begv, probe_line_end)
        .map_or(key.begv, |line_break| {
            line_break.add_len(EmacsByteLen::new(1))
        });
    let col = advance_simple_column_forward(buf, EmacsByteRange::new(bol, point), 0, style);
    (col, style)
}

/// GNU indent.c:395-462 walks the simple buffer backwards, including each
/// display vector. Its tab accumulator measures the suffix after the last tab.
/// This call borrows one mutator's buffer and holds no shared or cached state.
fn simple_backward_column(
    buf: &Buffer,
    point: EmacsBytePos,
    display_table: Option<&Value>,
    tab_width: TabWidth,
    line_end: LineEndPolicy,
    control: ControlRendering,
) -> DisplayColumn {
    if display_table.is_none() && line_end == LineEndPolicy::Newline {
        let clamped = buf.accessible_emacs_byte_region().clamp(point);
        let bol = bol_emacs_byte(buf, clamped);
        let style = SimpleColumnStyle {
            tab_width,
            line_end,
            control,
        };
        return DisplayColumn::new(advance_simple_column_forward(
            buf,
            EmacsByteRange::new(bol, clamped),
            0,
            style,
        ));
    }
    let mut scan = point;
    let start = buf.accessible_emacs_byte_region().start();
    let mut column = DisplayColumn::ZERO;
    let mut post_tab = None::<DisplayColumn>;
    let tab = tab_width.get();
    'text: while scan > start {
        count_column_scan_character();
        scan = scan.saturating_sub_len(EmacsByteLen::new(1));
        let Some(byte) = buf.emacs_byte_at_pos(scan) else {
            break;
        };
        let entry = display_table.map(|table| neovm_value::chartab::ct_ref(table, i64::from(byte)));
        let glyphs = entry.as_ref().and_then(|entry| entry.as_vector_data());
        let count = glyphs.as_ref().map_or(1, |glyphs| glyphs.len());
        for index in (0..count).rev() {
            let code = match glyphs.as_ref() {
                Some(glyphs) => super::display_metrics::display_glyph_character(glyphs.at(index))
                    .map(|character| character.code())
                    .unwrap_or(u32::from(b' ')),
                None => u32::from(byte),
            };
            if (0o40..0o177).contains(&code) {
                column = DisplayColumn::new(column.get().saturating_add(1));
            } else if line_end.is_line_end(code) {
                break 'text;
            } else if code == u32::from(b'\t') {
                let before = match post_tab {
                    Some(_) => (column.get() + tab) / tab * tab,
                    None => column.get(),
                };
                post_tab = Some(DisplayColumn::new(
                    post_tab
                        .map_or(0, DisplayColumn::get)
                        .saturating_add(before),
                ));
                column = DisplayColumn::ZERO;
            } else {
                let width = if glyphs.is_some() {
                    1
                } else if code < 0x80 {
                    control.width()
                } else {
                    4
                };
                column = DisplayColumn::new(column.get().saturating_add(width));
            }
        }
    }
    match post_tab {
        Some(following) => {
            DisplayColumn::new(((column.get() + tab) / tab * tab).saturating_add(following.get()))
        }
        None => column,
    }
}

/// Display-table vectors are uncommon in ordinary column scans. Keep their
/// interpretation out of the character loop when no table is installed.
/// The borrowed table belongs to this scan's mutator and is never retained.
#[cold]
#[inline(never)]
fn display_table_column_advance(
    table: &Value,
    code: u32,
    encoding: super::case_encoding::CaseEncoding,
    column: DisplayColumn,
    tab_width: TabWidth,
    line_end: LineEndPolicy,
) -> Option<ColumnAdvance> {
    let entry = neovm_value::chartab::ct_ref(table, i64::from(code));
    // GNU indent.c:283-295 counts a multibyte display vector by length;
    // :760-788 interprets TAB/newline within single-byte glyph vectors.
    if matches!(encoding, super::case_encoding::CaseEncoding::Multibyte) && code >= 0x80 {
        entry.as_vector_data().map(|glyphs| {
            ColumnAdvance::Continue(DisplayColumn::new(
                column.get().saturating_add(glyphs.len().min(1000)),
            ))
        })
    } else {
        advance_column_glyphs(column, &entry, tab_width, line_end)
    }
}

/// GNU `scan_for_column`'s long+truncated shortcut (src/indent.c:629-668).
///
/// On a buffer whose long-line flag is set and whose lines are truncated
/// (`truncate-lines`, or the partial-width rule GNU reads at :637-643), GNU
/// replaces the width walk with one-column-per-character arithmetic:
///
/// * `eolpos` is `find_newline`'s forward result, which is the position
///   AFTER the newline (src/search.c:675-830), or ZV with no newline;
/// * `scan = bolpos + goal`, clamped to ENDPOS (ZV for move-to-column, PT for
///   current_column_1) and then to `eolpos - 1` (or ZV at end of buffer);
/// * `col = scan - bolpos`; above `large-hscroll-threshold` the scan stops
///   with `prev_col = col - 1`, `prev_pos = scan - 1`, and
///   `prev_bpos = CHAR_TO_BYTE (scan)`.
///
/// The `prev_bpos` detail matters: Fmove_to_column compares it against the
/// new PT_BYTE, so its FORCE tab-split can never trigger on this path.
///
/// Returns `None` when any gate fails or the clamped column is at or below
/// `large-hscroll-threshold`; the caller then runs the exact walk.
fn long_truncated_column_scan<H: EditHost>(
    host: &mut H,
    buffer_id: crate::buffer::BufferId,
    target: ColumnTarget,
) -> Result<Option<ColumnScan>, Flow> {
    let truncate_lines = {
        let (edit, _vars) = host.edit_and_vars();
        let buf = edit.buffers.get(buffer_id).ok_or_else(|| {
            signal(
                LispCondition::Error,
                vec![Value::string("No current buffer")],
            )
        })?;
        if !buf.long_line_optimizations_p() {
            return Ok(None);
        }
        buf.truncate_lines_p()
    };
    let large_hscroll_threshold = host
        .forwarded_variable_value(large_hscroll_threshold_sym_id())
        .and_then(|value| value.as_fixnum())
        .unwrap_or(10_000);
    // A column target at or below `large-hscroll-threshold` can never reach the
    // long-line truncation shortcut; bail before querying partial-width window
    // state or scanning for BOL/EOL.
    if let ColumnTarget::Column(goal) = target
        && i64::try_from(goal.get()).is_ok_and(|g| g <= large_hscroll_threshold)
    {
        return Ok(None);
    }
    // GNU `:635-643`: truncate-lines, else the partial-width rule (only query
    // window state when `truncate-lines` is nil).
    if !truncate_lines && !host.long_line_partial_width_truncation(buffer_id) {
        return Ok(None);
    }
    let (edit, _vars) = host.edit_and_vars();
    let buf = edit.buffers.get(buffer_id).ok_or_else(|| {
        signal(
            LispCondition::Error,
            vec![Value::string("No current buffer")],
        )
    })?;
    let point_byte = buf
        .accessible_emacs_byte_region()
        .clamp(buf.point_emacs_byte_pos());
    let bol_byte = bol_emacs_byte(buf, point_byte);
    let bol_char = buf.emacs_byte_pos_to_lisp_char_pos(bol_byte).as_i64();
    let accessible = buf.accessible_emacs_byte_region();
    let zv = accessible.end();
    let zv_char = buf.point_max_lisp_char_pos().as_i64();
    // `find_newline (PT, ..., ZV, ..., 1)` is the position after the newline.
    let (eolpos_char, eol_is_zv) = match buf.next_newline_emacs_byte(point_byte, zv) {
        Some(newline) => (
            buf.emacs_byte_pos_to_lisp_char_pos(newline).as_i64() + 1,
            false,
        ),
        None => (zv_char, true),
    };
    // goalcol (MOST_POSITIVE for a position target) and endpos (ZV for
    // move-to-column, the target position for current_column_1).
    let (goal, end_char) = match target {
        ColumnTarget::Column(goal) => (goal.get() as i64, zv_char),
        ColumnTarget::Position(pos) => (
            i64::MAX,
            buf.emacs_byte_pos_to_lisp_char_pos(accessible.clamp(pos))
                .as_i64(),
        ),
    };
    let mut scan_char = bol_char.saturating_add(goal).min(end_char);
    if scan_char > eolpos_char {
        scan_char = if eol_is_zv { zv_char } else { eolpos_char - 1 };
    }
    let column = scan_char - bol_char;
    if column <= large_hscroll_threshold {
        return Ok(None);
    }
    let scan_byte =
        buf.char_pos_to_emacs_byte_pos_clamped(CharPos0::new((scan_char - 1).max(0) as usize));
    Ok(Some(ColumnScan {
        byte_pos: scan_byte,
        column: column as usize,
        // GNU `:658-659`: prev_bpos is CHAR_TO_BYTE (scan), not scan - 1.
        previous_byte_pos: scan_byte,
        previous_column: column.saturating_sub(1) as usize,
        previous_code: None,
    }))
}

fn scan_for_column<H: EditHost>(
    host: &mut H,
    buffer_id: crate::buffer::BufferId,
    target: ColumnTarget,
    policy: ColumnScanPolicy,
) -> Result<ColumnScan, Flow> {
    if policy == ColumnScanPolicy::GnuLongTruncated
        && let Some(scan) = long_truncated_column_scan(host, buffer_id, target)?
    {
        return Ok(scan);
    }
    // This memo exists only for this scan. Property probes execute no Lisp;
    // native composition registration does not modify character widths.
    // Cache numeric non-ASCII widths, never display vectors or tab positions.
    #[derive(Clone, Copy, Debug)]
    struct CachedCharacterWidth {
        code: u32,
        width: usize,
    }
    #[derive(Debug)]
    struct ColumnWidthMemo {
        table: Option<Value>,
        entries: [Option<CachedCharacterWidth>; 8],
    }
    /// The memo's width read. A nested fn, not a method: an inherent impl
    /// cannot carry the scan's host parameter `H`, and this needs it.
    #[inline(always)]
    fn memo_width<H: EditHost>(memo: &mut ColumnWidthMemo, host: &H, code: u32) -> usize {
        let slot = ((code ^ (code >> 8)) as usize) % memo.entries.len();
        if let Some(entry) = memo.entries[slot]
            && entry.code == code
        {
            return entry.width;
        }
        let width = host.character_width(memo.table, code);
        memo.entries[slot] = Some(CachedCharacterWidth { code, width });
        width
    }

    let (end_byte, goal) = match target {
        ColumnTarget::Position(pos) => (Some(pos), usize::MAX),
        ColumnTarget::Column(goal) => (None, goal.get()),
    };
    let control_rendering = std::cell::OnceCell::new();
    let mut character_widths = None;
    let (mut scan, end, tab_width, line_end_policy, encoding) = {
        let (edit, _vars) = host.edit_and_vars();
        let buf = edit.buffers.get(buffer_id).ok_or_else(|| {
            signal(
                LispCondition::Error,
                vec![Value::string("No current buffer")],
            )
        })?;
        // Anchor the line at the target byte position when one is given so the
        // column is measured from *that* position's beginning-of-line, not the
        // buffer's current point.  For the two in-buffer callers
        // (`current-column`, `move-to-column`) `end_byte`, when `Some`, is point
        // itself, so this is behavior-preserving; it additionally lets callers
        // (auto-hscroll) measure the column at an arbitrary position such as a
        // non-selected window's `pointm`.
        let anchor = end_byte.unwrap_or_else(|| buf.point_emacs_byte_pos());
        // Only the beginning of the line is always needed. The line END is
        // resolved solely for column-goal scans: a position-targeted scan
        // stops at its own target, which lies inside its line, so GNU's
        // compute_motion with a position goal never resolves the line end
        // either. Eagerly resolving it made auto-hscroll's pre-redisplay
        // probe walk a whole newline-less tail to ZV (three full-buffer
        // scans on the first redisplay after a large inserted block).
        let accessible = buf.accessible_emacs_byte_region();
        let zv = accessible.end();
        let pt = accessible.clamp(anchor);
        let end = match end_byte {
            Some(pos) => pos.get().min(zv.get()),
            None => buf.next_newline_emacs_byte(pt, zv).unwrap_or(zv).get(),
        };
        // These BUFFER_OBJFWD slots already contain live local/default
        // values. GNU reads BVAR directly; avoid resolving fixed slot names.
        let line_end_policy = if buf.slots
            [crate::buffer::buffer::BUFFER_SLOT_SELECTIVE_DISPLAY.index()]
            == Value::T
        {
            LineEndPolicy::NewlineOrCarriageReturn
        } else {
            LineEndPolicy::Newline
        };
        (
            bol_emacs_byte(buf, anchor).get(),
            end,
            TabWidth::from(buf.slots[crate::buffer::buffer::BUFFER_SLOT_TAB_WIDTH.index()]),
            line_end_policy,
            if buf.get_multibyte() {
                super::case_encoding::CaseEncoding::Multibyte
            } else {
                super::case_encoding::CaseEncoding::Unibyte
            },
        )
    };
    let mut column = 0usize;
    let mut previous_byte_pos = scan;
    let mut previous_column = 0usize;
    let mut previous_code = None;

    // The active display table (buffer-display-table, else standard-display-table)
    // remaps individual characters to glyph sequences; consulted per char below.
    // Read by cached identity -- see the well-known-symbol block above.
    let display_table = {
        let (edit, vars) = host.edit_and_vars();
        let buf = edit.buffers.get(buffer_id);
        vars.value_in_buffer(buf, buffer_display_table_sym_id())
            .filter(|v| !v.is_nil())
            .or_else(|| vars.value_in_buffer(buf, standard_display_table_sym_id()))
            .filter(|v| !v.is_nil())
    };

    // GNU `current_column` (src/indent.c:352-357) takes its simple backward
    // scan whenever the buffer has no intervals, no overlays and no multibyte
    // characters (Z == Z_BYTE). That scan also resolves glyph vectors before
    // deciding that CR ends a line: a literal-CR prefix reset would ignore
    // table overrides and choose the wrong side of a line break inside a
    // vector. Without a display table it reduces to a byte scan of the line.
    if let ColumnTarget::Position(point) = target
        && let Some(buf) = host.edit_and_vars().0.buffers.get(buffer_id)
        && buf.text_props_is_empty()
        && buf.overlays.is_empty()
        && buf.total_char_len().get() == buf.total_emacs_byte_len().get()
    {
        let column = simple_backward_column(
            buf,
            point,
            display_table.as_ref(),
            tab_width,
            line_end_policy,
            *control_rendering.get_or_init(|| control_rendering_in_state(buf)),
        );
        return Ok(ColumnScan {
            byte_pos: point,
            column: column.get(),
            previous_byte_pos: point,
            previous_column: column.get(),
            previous_code: None,
        });
    }

    // Property probes are re-run only at the next change boundary of their
    // property (GNU `skip_invisible`'s `next_boundary`, extended to all
    // three); between boundaries the answer cannot change.
    let invisible_sym = invisible_prop_symbol();
    let display_sym = display_prop_symbol();
    let composition_sym = composition_prop_symbol();
    // `invisible`, `display` and `composition` reach the column scan only
    // through text properties or overlays (`composition_width_at` reads the
    // text property); a buffer with no overlays and a name never assigned
    // (the conservative presence summary) cannot have a run of it, so that
    // probe -- three byte<->char conversions and two tree queries per run --
    // is skipped for the whole line.
    let (invisible_possible, display_possible, composition_possible) = {
        let buf = host.edit_and_vars().0.buffers.get(buffer_id);
        let possible = |name: Value| {
            buf.is_none_or(|buf| {
                !buf.overlays.is_empty()
                    || buf.text_props_property_name_presence(name)
                        != crate::buffer::text_props::PropertyNamePresence::DefinitelyAbsent
            })
        };
        (
            possible(invisible_sym),
            possible(display_sym),
            possible(composition_sym),
        )
    };
    let mut next_invisible_probe = if invisible_possible { scan } else { end };
    let mut next_display_probe = if display_possible { scan } else { end };
    let mut next_composition_probe = if composition_possible { scan } else { end };

    while scan < end {
        if scan >= next_invisible_probe {
            if let Some(next_visible) =
                host.invisible_source_run_end(buffer_id, scan, InvisibleRunContext::ColumnScan)?
                && next_visible > scan
            {
                count_column_scan_character();
                scan = next_visible.min(end);
                if scan >= end {
                    break;
                }
                next_invisible_probe = scan;
                continue;
            }
            next_invisible_probe = next_char_property_boundary_byte(
                &host.edit_and_vars().0.buffers,
                buffer_id,
                scan,
                invisible_sym,
                end,
            );
        }

        if column >= goal {
            break;
        }

        // A `display` property (text property or overlay) whose value is a string
        // or a `(space ...)` spec replaces the covered text for layout (GNU's
        // `current_column_1` / `Fmove_to_column` consult `display` specs via
        // `check_display_width`). Advance by the spec's display width over the
        // whole property/overlay run, atomically (no splitting a display run).
        if scan >= next_display_probe {
            let display_run = {
                let (edit, vars) = host.edit_and_vars();
                display_run_at(vars, &edit.buffers, buffer_id, scan, column)
            };
            if let Some((disp_width, run_end_byte)) = display_run
                && run_end_byte > scan
            {
                count_column_scan_character();
                previous_byte_pos = scan;
                previous_column = column;
                previous_code = None;
                column = column.saturating_add(disp_width);
                scan = run_end_byte.min(end);
                next_display_probe = scan;
                continue;
            }
            next_display_probe = next_char_property_boundary_byte(
                &host.edit_and_vars().0.buffers,
                buffer_id,
                scan,
                display_sym,
                end,
            );
        }

        // A `composition` property lays its covered characters out as the
        // composed glyphs (GNU's display scan via get_composition_id), so the
        // run advances by the glyphs' width over the composed character count.
        if scan >= next_composition_probe {
            if let Some((comp_width, comp_end)) = {
                let (edit, vars) = host.edit_and_vars();
                composition_run_at(vars, &edit.buffers, buffer_id, scan)
            } && comp_end > scan
            {
                count_column_scan_character();
                previous_byte_pos = scan;
                previous_column = column;
                previous_code = None;
                column = column.saturating_add(comp_width);
                scan = comp_end.min(end);
                next_composition_probe = scan;
                continue;
            }
            next_composition_probe = next_char_property_boundary_byte(
                &host.edit_and_vars().0.buffers,
                buffer_id,
                scan,
                composition_sym,
                end,
            );
        }

        // Single buffer borrow: attempt a fast SWAR burst across printable
        // ASCII (`0x20..=0x7E`) up to the next property boundary and goal
        // column whenever no display table is active, and fall back directly
        // to decoding one character in the same borrow when the first byte is
        // not printable ASCII (or a display table is active).
        enum ColumnScanStep {
            SwarBurst {
                advanced: usize,
                last_byte: u8,
            },
            SingleChar {
                code: u32,
                char_len: EmacsByteLen,
                width: Option<usize>,
            },
            EndOfBuffer,
        }

        let safe_limit = end
            .min(next_invisible_probe)
            .min(next_display_probe)
            .min(next_composition_probe);
        let step = {
            let (edit, _vars) = host.edit_and_vars();
            let buf = edit.buffers.get(buffer_id).ok_or_else(|| {
                signal(
                    LispCondition::Error,
                    vec![Value::string("No current buffer")],
                )
            })?;
            let total_bytes = buf.total_emacs_byte_len().get();
            let mut advanced = 0usize;
            let mut last_byte = 0u8;
            if display_table.is_none() && scan < safe_limit && column < goal {
                let remaining_cols = goal - column;
                let burst_end = (scan + (safe_limit - scan).min(remaining_cols)).min(total_bytes);
                if scan < burst_end {
                    let _ = buf.try_for_each_emacs_byte_range_chunk::<()>(
                        EmacsByteRange::new(EmacsBytePos::new(scan), EmacsBytePos::new(burst_end)),
                        |chunk| {
                            let run = printable_ascii_prefix_len(chunk);
                            if run > 0 {
                                advanced += run;
                                last_byte = chunk[run - 1];
                            }
                            if run < chunk.len() { Err(()) } else { Ok(()) }
                        },
                    );
                }
            }
            if advanced > 0 {
                ColumnScanStep::SwarBurst {
                    advanced,
                    last_byte,
                }
            } else {
                let scan_pos = EmacsBytePos::new(scan);
                match buf.char_after_emacs_byte_pos(scan_pos).map(EmacsChar::code) {
                    None => ColumnScanStep::EndOfBuffer,
                    Some(code) => {
                        let char_len = buf
                            .char_after_emacs_byte_len(scan_pos)
                            .map(|len| len.max(EmacsByteLen::new(1)))
                            .unwrap_or(EmacsByteLen::new(1));
                        // TAB/newline use their own column rules (GNU indent.c:810-821),
                        // so they do not require a ctl-arrow lookup.
                        // Printable ASCII has width one in both buffer encodings.
                        // Avoid decoding the same unibyte position again for its width.
                        // A multibyte non-ASCII width is None: it needs the session's
                        // char-width table, read through the host just below.
                        let width = if (0o40..0o177).contains(&code) {
                            Some(1)
                        } else if matches!(code, 9 | 10) {
                            Some(0)
                        } else if code < 0x20 || code == 0x7f {
                            Some(
                                control_rendering
                                    .get_or_init(|| control_rendering_in_state(buf))
                                    .width(),
                            )
                        } else {
                            match encoding {
                                super::case_encoding::CaseEncoding::Multibyte => None,
                                super::case_encoding::CaseEncoding::Unibyte => Some(4),
                            }
                        };
                        ColumnScanStep::SingleChar {
                            code,
                            char_len,
                            width,
                        }
                    }
                }
            }
        };

        let (code, char_len, width) = match step {
            ColumnScanStep::SwarBurst {
                advanced,
                last_byte,
            } => {
                count_column_scan_characters(advanced);
                previous_byte_pos = scan + advanced - 1;
                previous_column = column + advanced - 1;
                previous_code = Some(u32::from(last_byte));
                scan += advanced;
                column += advanced;
                continue;
            }
            ColumnScanStep::EndOfBuffer => break,
            ColumnScanStep::SingleChar {
                code,
                char_len,
                width,
            } => {
                count_column_scan_character();
                (code, char_len, width)
            }
        };
        let width = match width {
            Some(width) => width,
            // The memo is created at the first multibyte non-ASCII character,
            // not at scan start: the probes above can run Lisp in between, and
            // the table read stays lazy exactly as before.
            None => memo_width(
                character_widths.get_or_insert_with(|| ColumnWidthMemo {
                    table: host.char_width_table(),
                    entries: [None; 8],
                }),
                &*host,
                code,
            ),
        };

        previous_byte_pos = scan;
        previous_column = column;
        previous_code = Some(code);
        let glyph_advance = display_table.as_ref().and_then(|table| {
            display_table_column_advance(
                table,
                code,
                encoding,
                DisplayColumn::new(column),
                tab_width,
                line_end_policy,
            )
        });
        match glyph_advance {
            Some(ColumnAdvance::Continue(next)) => column = next.get(),
            Some(ColumnAdvance::EndOfLine(next)) => {
                column = next.get();
                break;
            }
            None => {
                if line_end_policy.is_line_end(code) {
                    break;
                }
                column = next_column_for_code(column, code, width, tab_width);
            }
        }
        scan += char_len.get();
    }

    Ok(ColumnScan {
        byte_pos: EmacsBytePos::new(scan),
        column,
        previous_byte_pos: EmacsBytePos::new(previous_byte_pos),
        previous_column,
        previous_code,
    })
}

fn spaces_to_column(column: usize, target: usize) -> String {
    " ".repeat(target.saturating_sub(column))
}

/// Insert indentation with GNU `Finsert_char(..., INHERIT=t)` semantics.
///
/// Keeping the property policy out of the signature makes it impossible for
/// an indentation caller to select plain insertion accidentally.  The closed
/// `InsertPiecePropertyMode` choice remains explicit at the lower insertion
/// boundary, independently of marker placement.
fn insert_inheriting_indentation<H: EditHost>(
    host: &mut H,
    indentation: String,
) -> Result<(), Flow> {
    if indentation.is_empty() {
        return Ok(());
    }
    debug_assert!(indentation.bytes().all(|byte| matches!(byte, b' ' | b'\t')));

    let current_id = host
        .edit_and_vars()
        .0
        .buffers
        .current_buffer_id()
        .ok_or_else(|| {
            signal(
                LispCondition::Error,
                vec![Value::string("No current buffer")],
            )
        })?;
    let insert_pos = host
        .edit_and_vars()
        .0
        .buffers
        .get(current_id)
        .map(Buffer::point_emacs_byte_pos)
        .unwrap_or(EmacsBytePos::ZERO);
    let indentation_len = indentation.len();
    let change = super::editfns::text_change_for_empty_insertion_at_emacs_byte_pos(
        &host.edit_and_vars().0.buffers,
        current_id,
        insert_pos,
        TextExtent::new(
            CharLen::new(indentation_len),
            EmacsByteLen::new(indentation_len),
        ),
    )?;
    let permit = super::editfns::signal_before_text_change(host, change)?;
    let symbol_mode = host.symbol_mode();
    // Edit phase: `symbol_mode` (Copy, captured above as before) is the only
    // value crossing the boundary; the view never escapes it.
    let (edit, vars) = host.edit_and_vars();
    // Direct `buffer` path, not the `builtins` glob re-export: the insert
    // piece lives in the edit crate's own buffer module, and edit code must
    // not route through the builtins layer (stage-3 K2).
    super::buffer::insert_string_value_in_current_buffer(
        vars,
        &[],
        &mut edit.buffers,
        &permit,
        Value::string(indentation),
        super::buffer::InsertPieceMarkerPlacement::AfterMarkers,
        super::buffer::InsertPiecePropertyMode::InheritAdjoining,
        symbol_mode,
    )?;
    super::editfns::signal_after_text_change(host, change)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Shared-runtime indentation builtins
// ---------------------------------------------------------------------------

/// (current-indentation) -> integer
///
/// Return indentation columns for the current line.
#[doc(hidden)]
pub fn current_indentation<H: EditHost>(host: &mut H) -> EvalResult {
    let Some(current_id) = host.edit_and_vars().0.buffers.current_buffer_id() else {
        return Ok(Value::fixnum(0));
    };
    let (mut scan, end, tabw, invisible_possible) = {
        let (edit, vars) = host.edit_and_vars();
        let Some(buf) = edit.buffers.get(current_id) else {
            return Ok(Value::fixnum(0));
        };
        let line = line_bounds(buf, buf.point_emacs_byte_pos());
        (
            line.start().get(),
            buf.accessible_emacs_byte_region().end().get(),
            tab_width_in_state(vars, &[], Some(buf)),
            !buf.overlays.is_empty()
                || buf.text_props_property_name_presence(Value::symbol("invisible"))
                    != crate::buffer::text_props::PropertyNamePresence::DefinitelyAbsent,
        )
    };
    let mut column = 0usize;
    let mut next_invisible_probe = if invisible_possible { scan } else { end };
    while scan < end {
        if scan >= next_invisible_probe {
            if let Some(next_visible) =
                host.invisible_source_run_end(current_id, scan, InvisibleRunContext::ColumnScan)?
                && next_visible > scan
            {
                scan = next_visible.min(end);
                next_invisible_probe = scan;
                continue;
            }
            next_invisible_probe = next_char_property_boundary_byte(
                &host.edit_and_vars().0.buffers,
                current_id,
                scan,
                Value::symbol("invisible"),
                end,
            );
        }
        let Some(buf) = host.edit_and_vars().0.buffers.get(current_id) else {
            break;
        };
        let pos = EmacsBytePos::new(scan);
        let Some(byte) = buf.emacs_byte_at_pos(pos) else {
            break;
        };
        if byte == b' ' || byte == b'\t' || (byte == 0xa0 && !buf.get_multibyte()) {
            column = next_column_for_code(column, u32::from(byte), 1, tabw);
        } else {
            break;
        }
        // Only the single-byte whitespace cases above advance this scan.
        scan += 1;
    }

    Ok(Value::fixnum(column as i64))
}

/// (current-column) -> integer
///
/// Return the display column at point on the current line.
#[doc(hidden)]
pub fn current_column<H: EditHost>(host: &mut H) -> EvalResult {
    let Some(current_id) = host.edit_and_vars().0.buffers.current_buffer_id() else {
        return Ok(Value::fixnum(0));
    };
    let (point, cache_key) = {
        let Some(buf) = host.edit_and_vars().0.buffers.get(current_id) else {
            return Ok(Value::fixnum(0));
        };
        let accessible = buf.accessible_emacs_byte_region();
        (
            accessible.clamp(buf.point_emacs_byte_pos()),
            ColumnCacheKey::from_buffer(buf),
        )
    };
    // GNU `Fcurrent_column`/`current_column' (src/indent.c:298-342) returns the
    // cached `last_known_column' when point and MODIFF are unchanged, so the
    // column reflects the `tab-width' in effect when it was last computed.
    if let Some(column) = cached_current_column(cache_key, point) {
        return Ok(Value::fixnum(column as i64));
    }
    // GNU `current_column` (src/indent.c:348-351): on a buffer whose
    // redisplay found a long line, a point farther than
    // `long-line-threshold` from the line's beginning gets the character
    // distance as its column.  The early return deliberately does NOT update
    // `last_known_column`.
    if let Some(column) = long_line_current_column_approximation(host, current_id, point) {
        return Ok(Value::fixnum(column));
    }
    // Fast exact path for simple single-byte buffers (no intervals, overlays,
    // multibyte chars, or display table): reuses `LAST_KNOWN_COLUMN` deltas on
    // the same line and scans contiguous byte chunks with SWAR.
    let simple_fast = {
        let (edit, vars) = host.edit_and_vars();
        if let Some(buf) = edit.buffers.get(current_id)
            && !current_column_uses_scan(buf)
        {
            let has_display_table = vars
                .value_in_buffer(Some(buf), buffer_display_table_sym_id())
                .is_some_and(|v| !v.is_nil())
                || vars
                    .value_in_buffer(Some(buf), standard_display_table_sym_id())
                    .is_some_and(|v| !v.is_nil());
            if !has_display_table {
                Some(simple_buffer_current_column(buf, cache_key, point))
            } else {
                None
            }
        } else {
            None
        }
    };
    if let Some((column, style)) = simple_fast {
        set_last_known_column(cache_key, point, column, Some(style));
        return Ok(Value::fixnum(column as i64));
    }

    // GNU `current_column` takes the scan path (current_column_1) only when
    // intervals, overlays or multibyte text are present (src/indent.c:365-370);
    // otherwise the simple backward scan runs and only the approximation above
    // applies.  Keep the shortcut on the branch GNU reaches.
    let policy = {
        let (edit, _vars) = host.edit_and_vars();
        match edit.buffers.get(current_id) {
            Some(buffer) if current_column_uses_scan(buffer) => ColumnScanPolicy::GnuLongTruncated,
            _ => ColumnScanPolicy::Exact,
        }
    };
    let scan = scan_for_column(host, current_id, ColumnTarget::Position(point), policy)?;
    set_last_known_column(cache_key, point, scan.column, None);
    Ok(Value::fixnum(scan.column as i64))
}

/// Whether GNU `current_column`'s properties/overlays/multibyte branch
/// (`current_column_1`, src/indent.c:365-370) applies, which is the only
/// branch that reaches `scan_for_column` from `current-column`.
///
/// The first test is GNU's `buffer_intervals (current_buffer)`, i.e. the
/// interval tree EXISTS.  It is not "has a property": GNU keeps the tree
/// after `remove-text-properties`, so the properties branch (and with it the
/// long+truncated scan shortcut) still applies then.
fn current_column_uses_scan(buffer: &Buffer) -> bool {
    buffer.text_props_tree_present()
        || !buffer.overlays.is_empty()
        || buffer.total_char_len().get() != buffer.total_emacs_byte_len().get()
}

/// GNU's `current_column` long-line approximation (`src/indent.c:348-351`):
/// when the buffer's `long_line_optimizations_p` is set, `long-line-threshold`
/// is a non-nil fixnum, and point is more than that many characters past the
/// beginning of its line, return that character distance.  GNU explicitly
/// calls this "an approximation": tabs, wide characters, control
/// representations and display properties are ignored.
fn long_line_current_column_approximation<H: EditHost>(
    host: &mut H,
    buffer_id: BufferId,
    point: EmacsBytePos,
) -> Option<i64> {
    let threshold = host
        .forwarded_variable_value(long_line_threshold_sym_id())
        .and_then(|value| value.as_fixnum())?;
    let (edit, _vars) = host.edit_and_vars();
    let buffer = edit.buffers.get(buffer_id)?;
    if !buffer.long_line_optimizations_p() {
        return None;
    }
    let bol = bol_emacs_byte(buffer, point);
    let distance = buffer.emacs_byte_pos_to_lisp_char_pos(point).as_i64()
        - buffer.emacs_byte_pos_to_lisp_char_pos(bol).as_i64();
    (distance > threshold).then_some(distance)
}

/// Display column (`current-column`-equivalent) of an explicit byte position in
/// a buffer, measured from that position's beginning-of-line.
///
/// Unlike `current-column`, this does not consult the current buffer or point:
/// it is the column primitive auto-hscroll (`hscroll`) needs to follow a
/// window's `pointm`, which for a non-selected window may differ from the
/// buffer's `pt`.  Tab- and char-width-aware, honoring `tab-width`, display
/// tables, `display`/`composition` properties, and invisibility, exactly as
/// `current-column` does (it shares `scan_for_column`).
#[doc(hidden)]
pub fn display_column_at_emacs_byte_pos<H: EditHost>(
    host: &mut H,
    buffer_id: crate::buffer::BufferId,
    pos: EmacsBytePos,
) -> Result<usize, Flow> {
    let clamped = {
        let Some(buf) = host.edit_and_vars().0.buffers.get(buffer_id) else {
            return Ok(0);
        };
        buf.accessible_emacs_byte_region().clamp(pos)
    };
    // Exact: the reader's invalid-read-syntax column and auto-hscroll both
    // come through here; GNU's reader uses current_column's different gate,
    // and auto-hscroll has its own long-line jump at the hscroll call site.
    let scan = scan_for_column(
        host,
        buffer_id,
        ColumnTarget::Position(clamped),
        ColumnScanPolicy::Exact,
    )?;
    Ok(scan.column)
}

/// The character after point as a deletion range, clamped like
/// `del_range_1` to the accessible region; None when point is at ZV.
fn char_after_point_edit_range(buffers: &BufferManager) -> Option<crate::buffer::TextEditRange> {
    let buf = buffers.current_buffer()?;
    let from = buf.point_char_pos();
    let to = from
        .add_len(crate::buffer::CharLen::new(1))
        .min(buf.point_max_char_pos());
    (from < to).then(|| buf.edit_range_for_char_range(crate::buffer::CharRange::new(from, to)))
}

fn current_point_char_pos(buffers: &BufferManager) -> Option<crate::buffer::CharPos0> {
    buffers.current_buffer().map(Buffer::point_char_pos)
}

/// Move point to a character position saved before Lisp ran (GNU
/// `SET_PT_BOTH (goal_pt, goal_pt_byte)`), measured in the live text so a
/// stale position can neither reach past it nor split a character.
fn goto_current_buffer_char_pos(buffers: &mut BufferManager, char_pos: crate::buffer::CharPos0) {
    let Some((buffer, byte_pos)) = buffers
        .current_buffer()
        .map(|buf| (buf.id, buf.char_pos_to_emacs_byte_pos_clamped(char_pos)))
    else {
        return;
    };
    let _ = buffers.goto_buffer_emacs_byte_pos(buffer, byte_pos);
}

/// (move-to-column COLUMN &optional FORCE) -> COLUMN-REACHED
///
/// Move point on the current line according to display columns.
#[doc(hidden)]
pub fn move_to_column<H: EditHost>(host: &mut H, column: Value, force_arg: Value) -> EvalResult {
    let target = expect_wholenump(&column)?;
    let force_non_nil = force_arg.is_truthy();
    let force_is_t = force_arg == Value::T;
    let Some(current_id) = host.edit_and_vars().0.buffers.current_buffer_id() else {
        return Ok(Value::fixnum(0));
    };
    let (read_only, pt, buffer_name) = {
        let (edit, vars) = host.edit_and_vars();
        let Some(buf) = edit.buffers.get(current_id) else {
            return Ok(Value::fixnum(0));
        };
        (
            super::editfns::buffer_read_only_active_in_state(vars, &[], buf),
            buf.accessible_emacs_byte_region()
                .clamp(buf.point_emacs_byte_pos()),
            buf.name_value(),
        )
    };

    if target == 0 {
        let line = current_buffer_line_bounds(&host.edit_and_vars().0.buffers, current_id, pt)?;
        let _ = host
            .edit_and_vars()
            .0
            .buffers
            .goto_buffer_emacs_byte_pos(current_id, line.start());
        return Ok(Value::fixnum(0));
    }

    let mut tab_split: Option<(EmacsBytePos, usize, usize)> = None;
    // GNU `Fmove_to_column` always reaches `scan_for_column` (src/indent.c:1142),
    // so the long+truncated shortcut applies here.
    let scan = scan_for_column(
        host,
        current_id,
        ColumnTarget::Column(DisplayColumn::new(target)),
        ColumnScanPolicy::GnuLongTruncated,
    )?;
    let dest_byte = scan.byte_pos;
    let mut reached = scan.column;

    if force_non_nil
        && scan.column > target
        && scan.previous_column < target
        && scan.previous_code == Some(b'\t' as u32)
        && scan.previous_byte_pos < scan.byte_pos
    {
        tab_split = Some((scan.previous_byte_pos, scan.previous_column, scan.column));
    }

    if let Some((tab_byte, col_before_tab, col_after_tab)) = tab_split {
        if read_only {
            return Err(signal(LispCondition::BufferReadOnly, vec![buffer_name]));
        }
        let _ = host
            .edit_and_vars()
            .0
            .buffers
            .goto_buffer_emacs_byte_pos(current_id, tab_byte);
        let pad = spaces_to_column(col_before_tab, target);
        insert_inheriting_indentation(host, pad)?;
        // GNU Fmove_to_column (indent.c:1163-1168): `del_range (PT, PT + 1)`
        // at the PT the insertion's callbacks left, then `goal_pt = PT`. Each
        // step reads the live buffer: any callback may have edited it.
        if let Some(tab) = char_after_point_edit_range(&host.edit_and_vars().0.buffers) {
            super::editfns::delete_text_range(host, tab, super::editfns::DeletedText::Discard)?;
        }
        let goal_point = current_point_char_pos(&host.edit_and_vars().0.buffers);
        let _ = indent_to(host, Value::fixnum(col_after_tab as i64), Value::NIL)?;
        if let Some(goal_point) = goal_point {
            goto_current_buffer_char_pos(&mut host.edit_and_vars().0.buffers, goal_point);
        }
        return Ok(Value::fixnum(target as i64));
    }

    let _ = host
        .edit_and_vars()
        .0
        .buffers
        .goto_buffer_emacs_byte_pos(current_id, dest_byte);

    if force_is_t && reached < target {
        if read_only {
            return Err(signal(LispCondition::BufferReadOnly, vec![buffer_name]));
        }
        // GNU Fmove_to_column delegates short-line padding to Findent_to
        // (src/indent.c:1176-1177), keeping indentation construction and
        // inheriting insertion in one path.
        let _ = indent_to(host, Value::fixnum(target as i64), Value::NIL)?;
        reached = target;
    }

    Ok(Value::fixnum(reached as i64))
}

/// (indent-to COLUMN &optional MINIMUM) -> COLUMN
///
/// GNU Emacs `Findent_to` primitive from `src/indent.c`.
#[doc(hidden)]
pub fn indent_to<H: EditHost>(host: &mut H, col: Value, minimum_arg: Value) -> EvalResult {
    let column = expect_fixnump(&col)?.max(0) as usize;
    let minimum = if !minimum_arg.is_nil() {
        expect_fixnump(&minimum_arg)?.max(0) as usize
    } else {
        0
    };

    let current_id = host
        .edit_and_vars()
        .0
        .buffers
        .current_buffer_id()
        .ok_or_else(|| {
            signal(
                LispCondition::Error,
                vec![Value::string("No current buffer")],
            )
        })?;
    let fromcol = expect_fixnump(&current_column(host)?)? as usize;
    // One edit phase covers every pre-insertion buffer read: `tab-width`,
    // `buffer-read-only`, the buffer's name and byte length, and
    // `indent-tabs-mode`. All are pure reads inside the no-Lisp window
    // between `current-column` and the first insertion, so consolidating
    // them preserves every value (GNU reads BVAR and the globals in this
    // same span, src/indent.c:969-982).
    let (tab_width, read_only, buffer_name, use_tabs, total_bytes) = {
        let (edit, vars) = host.edit_and_vars();
        let buf = edit.buffers.current_buffer().ok_or_else(|| {
            signal(
                LispCondition::Error,
                vec![Value::string("No current buffer")],
            )
        })?;
        (
            tab_width_in_state(vars, &[], Some(buf)).get(),
            super::editfns::buffer_read_only_active_in_state(vars, &[], buf),
            buf.name_value(),
            indent_tabs_mode_in_state(vars, &[], Some(buf)),
            buf.total_emacs_byte_len().get(),
        )
    };

    let mincol = column.max(
        fromcol
            .checked_add(minimum)
            .ok_or_else(neovm_value::alloc::buffer_overflow)?,
    );
    if fromcol >= mincol {
        return Ok(Value::fixnum(mincol as i64));
    }

    if read_only {
        return Err(signal(LispCondition::BufferReadOnly, vec![buffer_name]));
    }

    // Compute the run lengths before allocating or entering a repeat loop.
    let tab = tab_width.max(1);
    let tabs = if use_tabs {
        mincol / tab - fromcol / tab
    } else {
        0
    };
    let after_tabs = if tabs > 0 {
        (mincol / tab) * tab
    } else {
        fromcol
    };
    let spaces = mincol - after_tabs;
    let count = tabs
        .checked_add(spaces)
        .and_then(|count| i64::try_from(count).ok())
        .ok_or_else(neovm_value::alloc::buffer_overflow)?;
    let length = neovm_value::alloc::BufferByteLen::repeated(
        1,
        neovm_value::alloc::RepeatCount::try_from(count).map_err(
            |neovm_value::alloc::RepeatCountError::OutOfRange| {
                neovm_value::alloc::buffer_overflow()
            },
        )?,
        total_bytes,
    )?;

    // GNU indent.c:969-982 inserts tabs and spaces separately, exposing
    // both inheriting edits to the before/after-change hooks.
    if tabs > 0 {
        let mut tab_run = length.reserved_text()?;
        for _ in 0..tabs {
            tab_run.push('\t');
        }
        insert_inheriting_indentation(host, tab_run)?;
    }
    insert_inheriting_indentation(host, " ".repeat(spaces))?;

    // GNU `Findent_to` caches the resulting column at the new point/MODIFF so a
    // following `current-column' returns it without rescanning (src/indent.c:
    // 831-833).  Record it for the same reason here.
    if let Some(buf) = host.edit_and_vars().0.buffers.get(current_id) {
        set_last_known_column(
            ColumnCacheKey::from_buffer(buf),
            buf.point_emacs_byte_pos(),
            mincol,
            None,
        );
    }

    Ok(Value::fixnum(mincol as i64))
}

// ---------------------------------------------------------------------------
// Variable initialisation
// ---------------------------------------------------------------------------

/// Pre-populate the obarray with standard indentation variables.
///
/// Must be called during evaluator initialisation (after the obarray is created
/// but before any user code runs).
pub fn init_indent_vars(obarray: &mut neovm_value::symbol::Obarray) {
    // tab-width: default 8 (buffer-local in real Emacs, global default here)
    obarray.seed_value("tab-width", Value::fixnum(8));
    obarray.make_special("tab-width");

    // standard-indent: default 4
    obarray.seed_value("standard-indent", Value::fixnum(4));
    obarray.make_special("standard-indent");

    // tab-stop-list: default nil
    obarray.seed_value("tab-stop-list", Value::NIL);
    obarray.make_special("tab-stop-list");
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[doc(hidden)]
pub fn compute_motion<H: EditHost>(host: &mut H, args: &[Value]) -> EvalResult {
    expect_args("compute-motion", &args, 7)?;

    let from = crate::emacs_core::position::fix_position_with_buffers(
        &host.edit_and_vars().0.buffers,
        &args[0],
    )?;
    if !args[1].is_cons() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("consp"), args[1]],
        ));
    }
    let to = crate::emacs_core::position::fix_position_with_buffers(
        &host.edit_and_vars().0.buffers,
        &args[2],
    )?;
    if !args[3].is_nil() && !args[3].is_cons() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("consp"), args[3]],
        ));
    }
    if !args[4].is_nil() {
        let _ = expect_fixnum(&args[4])?;
    }
    if !args[5].is_nil() && !args[5].is_cons() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("consp"), args[5]],
        ));
    }
    if !args[6].is_nil() && !args[6].is_window() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("window-live-p"), args[6]],
        ));
    }

    // Extract FROMPOS (HPOS . VPOS).
    let (from_hpos, from_vpos) = extract_cons_fixnums(args[1])?;

    // Extract TOPOS (HPOS . VPOS) or nil.
    let (to_hpos, to_vpos) = if args[3].is_nil() {
        (i64::MAX, i64::MAX)
    } else {
        extract_cons_fixnums(args[3])?
    };

    // Extract WIDTH (GNU passes -1 when nil, which resolves to body width - 1
    // on TTY/batch frames without fringes; `src/indent.c:1326-1334`).
    let window_arg = args[6].is_window().then_some(args[6]);
    let geometry = host.window_geometry(window_arg);
    let width = if args[4].is_nil() {
        (geometry.body_width - 1).max(1)
    } else {
        let raw = expect_fixnum(&args[4])?;
        if raw < 0 {
            (geometry.body_width - 1).max(1)
        } else {
            raw
        }
    };
    let (hscroll, tab_offset) = if !args[5].is_nil() {
        let (hscroll, tab_offset) = extract_cons_fixnums(args[5])?;
        if hscroll < 0 || tab_offset < 0 || tab_offset > i32::MAX as i64 {
            return Err(signal(
                LispCondition::ArgsOutOfRange,
                vec![args[5].cons_car(), args[5].cons_cdr()],
            ));
        }
        (hscroll, tab_offset)
    } else {
        (0, 0)
    };

    // Inspect buffer metadata and pick either the zero-copy fast path (plain
    // buffers with no invisible text, no compositions, no selective-display,
    // and no truncation) or the host-aware path that shares the exact same
    // `ComputeMotionState` state machine.
    let (
        buffer_id,
        from_pos,
        to_pos,
        limits,
        needs_host_scan,
        may_have_invisible,
        may_have_composition,
    ) = {
        let (edit, vars) = host.edit_and_vars();
        let Some(buffer_id) = edit.buffers.current_buffer_id() else {
            return Ok(Value::list(vec![
                Value::fixnum(from),
                Value::fixnum(from_hpos),
                Value::fixnum(from_vpos),
                Value::fixnum(0),
                Value::NIL,
            ]));
        };
        let Some(buf) = edit.buffers.get(buffer_id) else {
            return Ok(Value::list(vec![
                Value::fixnum(from),
                Value::fixnum(from_hpos),
                Value::fixnum(from_vpos),
                Value::fixnum(0),
                Value::NIL,
            ]));
        };
        // GNU `SANE_TAB_WIDTH (current_buffer)` (`src/indent.c:1265`): 1..=1000, else 8.
        let tab_width = TabWidth::from(
            vars.value_in_buffer(Some(buf), tab_width_sym_id())
                .unwrap_or(Value::NIL),
        );

        // Convert 1-based char positions to byte offsets.
        let point_min = buf.point_min_lisp_char_pos().as_i64();
        let point_max = buf.point_max_lisp_char_pos().as_i64();
        if from < point_min || from > point_max {
            return Err(signal(
                LispCondition::ArgsOutOfRange,
                vec![
                    Value::fixnum(from),
                    Value::fixnum(point_min),
                    Value::fixnum(point_max),
                ],
            ));
        }
        if to < point_min || to > point_max {
            return Err(signal(
                LispCondition::ArgsOutOfRange,
                vec![
                    Value::fixnum(to),
                    Value::fixnum(point_min),
                    Value::fixnum(point_max),
                ],
            ));
        }

        let from_pos = buf.lisp_pos_to_accessible_emacs_byte_pos(LispCharPos1::new(from));
        let to_pos = buf.lisp_pos_to_accessible_emacs_byte_pos(LispCharPos1::new(to));
        let ctl_arrow = buf.slots[crate::buffer::buffer::BUFFER_SLOT_CTL_ARROW.index()].is_truthy();
        let selective = SelectiveDisplayMode::from_buffer(buf);
        let display_table = vars
            .value_in_buffer(Some(buf), buffer_display_table_sym_id())
            .filter(|v| !v.is_nil())
            .or_else(|| vars.value_in_buffer(Some(buf), standard_display_table_sym_id()))
            .filter(|v| !v.is_nil());
        let selective_rlen = selective.display_table_ellipsis_len(display_table.as_ref()) as i64;
        let continuation_glyph_width = 1i64;
        let total_width = width.saturating_add(continuation_glyph_width);
        let partial_width_truncate = if total_width < geometry.body_width {
            let tpw = vars
                .value_in_buffer(
                    Some(buf),
                    neovm_value::display_vocab::WindowLayoutVariable::TruncatePartialWidthWindows
                        .sym_id(),
                )
                .unwrap_or(Value::NIL);
            match tpw.kind() {
                ValueKind::Nil => false,
                ValueKind::Fixnum(n) => total_width < n.max(0),
                _ => true,
            }
        } else {
            false
        };
        let truncate = hscroll > 0 || partial_width_truncate || buf.truncate_lines_p();
        let invis_spec = buf.slots[crate::buffer::buffer::BUFFER_SLOT_INVISIBILITY_SPEC.index()];
        let has_overlays = !buf.overlays.is_empty();
        let may_have_invisible = !invis_spec.is_nil()
            && (has_overlays
                || buf.text_props_property_name_presence(invisible_prop_symbol())
                    != crate::buffer::text_props::PropertyNamePresence::DefinitelyAbsent);
        let may_have_composition = has_overlays
            || buf.text_props_property_name_presence(composition_prop_symbol())
                != crate::buffer::text_props::PropertyNamePresence::DefinitelyAbsent;

        let limits = MotionLimits {
            to_hpos,
            to_vpos,
            width,
            tab_width,
            hscroll,
            tab_offset,
            continuation_glyph_width,
            ctl_arrow,
            truncate,
            selective,
            selective_rlen,
        };
        let needs_host_scan =
            may_have_invisible || may_have_composition || selective.is_active() || truncate;
        (
            buffer_id,
            from_pos,
            to_pos,
            limits,
            needs_host_scan,
            may_have_invisible,
            may_have_composition,
        )
    };

    let start = MotionScan {
        pos: from_pos,
        hpos: from_hpos,
        vpos: from_vpos,
        prev_hpos: 0,
        contin: false,
    };

    let scan = if needs_host_scan {
        scan_compute_motion_with_host(
            host,
            buffer_id,
            from_pos,
            to_pos,
            start,
            limits,
            may_have_invisible,
            may_have_composition,
        )?
    } else {
        let plain_limits = PlainMotionLimits::try_from(limits)
            .expect("fast path requires non-truncating, non-selective limits");
        let (edit, _vars) = host.edit_and_vars();
        let Some(buf) = edit.buffers.get(buffer_id) else {
            return Ok(Value::list(vec![
                Value::fixnum(from),
                Value::fixnum(from_hpos),
                Value::fixnum(from_vpos),
                Value::fixnum(0),
                Value::NIL,
            ]));
        };
        scan_compute_motion(
            buf,
            EmacsByteRange::new(from_pos, to_pos),
            start,
            plain_limits,
        )
    };

    let final_charpos = host
        .edit_and_vars()
        .0
        .buffers
        .get(buffer_id)
        .map(|buf| point_char_pos(buf, scan.pos))
        .unwrap_or(from);

    Ok(Value::list(vec![
        Value::fixnum(final_charpos),
        Value::fixnum(scan.hpos),
        Value::fixnum(scan.vpos),
        Value::fixnum(scan.prev_hpos),
        if scan.contin { Value::T } else { Value::NIL },
    ]))
}

/// Where a `compute-motion` scan stands: the byte position reached and the
/// screen coordinates there, with the column before the last character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MotionScan {
    pos: EmacsBytePos,
    hpos: i64,
    vpos: i64,
    prev_hpos: i64,
    contin: bool,
}

/// The TOPOS stop and the geometry a `compute-motion` scan runs under.
#[derive(Clone, Copy, Debug)]
struct MotionLimits {
    to_hpos: i64,
    to_vpos: i64,
    width: i64,
    tab_width: TabWidth,
    hscroll: i64,
    tab_offset: i64,
    continuation_glyph_width: i64,
    ctl_arrow: bool,
    truncate: bool,
    selective: SelectiveDisplayMode,
    selective_rlen: i64,
}

/// Fast-path subset of [`MotionLimits`] for plain sequential chunk scanning.
///
/// Encoding the absence of `truncate` and `selective` in the type makes it
/// impossible for [`scan_compute_motion`] to jump `state.pos` non-sequentially
/// and desynchronize from the chunk iterator.
#[derive(Clone, Copy, Debug)]
struct PlainMotionLimits {
    to_hpos: i64,
    to_vpos: i64,
    width: i64,
    tab_width: TabWidth,
    hscroll: i64,
    tab_offset: i64,
    continuation_glyph_width: i64,
    ctl_arrow: bool,
}

impl PlainMotionLimits {
    #[cfg(test)]
    fn simple(width: i64) -> Self {
        Self {
            to_hpos: i64::MAX,
            to_vpos: i64::MAX,
            width,
            tab_width: TabWidth::from(Value::fixnum(8)),
            hscroll: 0,
            tab_offset: 0,
            continuation_glyph_width: 1,
            ctl_arrow: true,
        }
    }

    fn into_motion_limits(self) -> MotionLimits {
        MotionLimits {
            to_hpos: self.to_hpos,
            to_vpos: self.to_vpos,
            width: self.width,
            tab_width: self.tab_width,
            hscroll: self.hscroll,
            tab_offset: self.tab_offset,
            continuation_glyph_width: self.continuation_glyph_width,
            ctl_arrow: self.ctl_arrow,
            truncate: false,
            selective: SelectiveDisplayMode::Off,
            selective_rlen: 0,
        }
    }
}

impl TryFrom<MotionLimits> for PlainMotionLimits {
    type Error = ();

    fn try_from(limits: MotionLimits) -> Result<Self, Self::Error> {
        if limits.truncate || limits.selective.is_active() {
            return Err(());
        }
        Ok(Self {
            to_hpos: limits.to_hpos,
            to_vpos: limits.to_vpos,
            width: limits.width,
            tab_width: limits.tab_width,
            hscroll: limits.hscroll,
            tab_offset: limits.tab_offset,
            continuation_glyph_width: limits.continuation_glyph_width,
            ctl_arrow: limits.ctl_arrow,
        })
    }
}

/// The scan terminated (reached TOPOS, rewound past TO, or hit ZV).
struct MotionStop;

/// What a `compute-motion` scan reads at one buffer position.
#[derive(Clone, Copy, Debug)]
enum MotionChar {
    /// A character with a Unicode scalar, or U+FFFD for an Emacs code above
    /// U+10FFFF that is not a raw byte.
    Char(char),
    /// An eight-bit raw byte of a multibyte buffer.
    RawByte,
    /// A byte >= 0x80 of a unibyte buffer.
    UnibyteByte,
}

/// Columns of a raw byte, which GNU displays as `\NNN`: `CHARACTER_WIDTH`
/// of an eight-bit character, and `(ctl_arrow && c < 0200) ? 2 : 4` for a
/// unibyte byte (indent.c `compute_motion`).
const RAW_BYTE_COLUMNS: i64 = 4;

/// Exact GNU `compute_motion` loop state (`src/indent.c:1254-1844`).
///
/// Both the zero-copy chunk fast path (`scan_compute_motion`) and the
/// property/selective-aware host path (`scan_compute_motion_with_host`) drive
/// this single state machine so continuation, `prev_hpos` rewinding, and
/// `contin` never diverge between paths.
#[derive(Clone, Copy, Debug)]
struct ComputeMotionState {
    pos: EmacsBytePos,
    prev_pos: EmacsBytePos,
    hpos: i64,
    vpos: i64,
    prev_hpos: i64,
    prev_vpos: i64,
    contin_hpos: i64,
    wide_column_end_hpos: i64,
    tab_offset: i64,
    prev_tab_offset: i64,
}

impl ComputeMotionState {
    fn new(start: MotionScan, tab_offset: i64) -> Self {
        Self {
            pos: start.pos,
            prev_pos: start.pos,
            hpos: start.hpos,
            vpos: start.vpos,
            prev_hpos: 0,
            prev_vpos: 0,
            contin_hpos: 0,
            wide_column_end_hpos: 0,
            tab_offset,
            prev_tab_offset: tab_offset,
        }
    }

    fn reached_topos(&self, limits: &MotionLimits) -> bool {
        self.vpos > limits.to_vpos || (self.vpos == limits.to_vpos && self.hpos >= limits.to_hpos)
    }

    /// Rewind when a line break occurred because the next character did not
    /// fit on the previous line and we already overshot `to_hpos`
    /// (`src/indent.c:1367-1381`, `1564-1578`).
    fn maybe_rewind_topos_continuation(&mut self, limits: &MotionLimits) {
        if self.contin_hpos != 0
            && self.prev_hpos == 0
            && self.hpos > limits.to_hpos
            && (self.contin_hpos == limits.width || self.wide_column_end_hpos > limits.width)
        {
            self.pos = self.prev_pos;
            self.hpos = self.prev_hpos;
            self.vpos = self.prev_vpos;
            self.tab_offset = self.prev_tab_offset;
        }
    }

    /// Execute the top of GNU's `compute_motion` loop after invisible
    /// boundary skipping: right-margin handling (`indent.c:1474-1529`),
    /// `pos > to` rewind (`1532-1560`), TOPOS stop (`1562-1580`), `pos == ZV`
    /// stop (`1581-1582`), and saving `prev_*` (`1584-1588`).
    fn prepare_before_step(
        &mut self,
        buf: &Buffer,
        limits: &MotionLimits,
        to: EmacsBytePos,
        zv: EmacsBytePos,
        next_boundary: Option<&mut EmacsBytePos>,
    ) -> Result<(), MotionStop> {
        if self.hpos > limits.width {
            if limits.truncate {
                if self.pos <= to {
                    self.pos = buf.next_newline_emacs_byte(self.pos, to).unwrap_or(to);
                    self.hpos = limits.width;
                    if let Some(nb) = next_boundary
                        && self.pos >= *nb
                    {
                        *nb = self.pos.add_len(EmacsByteLen::new(1));
                    }
                    self.prev_hpos = limits.width;
                    self.prev_vpos = self.vpos;
                    self.prev_tab_offset = self.tab_offset;
                }
            } else {
                self.prev_tab_offset = self.tab_offset;
                if self.wide_column_end_hpos > limits.width {
                    self.hpos = self.hpos.saturating_sub(self.prev_hpos);
                    self.tab_offset = self.tab_offset.saturating_add(self.prev_hpos);
                } else {
                    self.tab_offset = self.tab_offset.saturating_add(limits.width);
                    self.hpos = self.hpos.saturating_sub(limits.width);
                }
                self.vpos = self.vpos.saturating_add(1);
                self.contin_hpos = self.prev_hpos;
                self.prev_hpos = 0;
                self.prev_vpos = self.vpos;
            }
        }

        if self.pos > to {
            self.pos = self.prev_pos;
            self.hpos = self.prev_hpos;
            self.vpos = self.prev_vpos;
            self.tab_offset = self.prev_tab_offset;
            if self.contin_hpos != 0
                && self.prev_hpos == 0
                && self.contin_hpos < limits.width
                && self.wide_column_end_hpos == 0
            {
                self.hpos = self.contin_hpos;
                self.vpos = self.vpos.saturating_sub(1);
            }
            return Err(MotionStop);
        }

        if self.reached_topos(limits) {
            self.maybe_rewind_topos_continuation(limits);
            return Err(MotionStop);
        }

        if self.pos == zv {
            return Err(MotionStop);
        }

        self.prev_hpos = self.hpos;
        self.prev_vpos = self.vpos;
        self.prev_pos = self.pos;
        self.wide_column_end_hpos = 0;
        Ok(())
    }

    fn apply_composition(&mut self, comp_end: EmacsBytePos, width: i64) {
        self.pos = comp_end;
        self.hpos = self.hpos.saturating_add(width);
    }

    fn apply_char(
        &mut self,
        buf: &Buffer,
        ch: MotionChar,
        len: usize,
        limits: &MotionLimits,
        to: EmacsBytePos,
        zv: EmacsBytePos,
        next_boundary: Option<&mut EmacsBytePos>,
    ) {
        self.pos = self.pos.add_len(EmacsByteLen::new(len));
        match ch {
            MotionChar::Char('\n') => {
                if let SelectiveDisplayMode::HideIndentedAtLeast(threshold) = limits.selective
                    && self.pos < zv
                    && indented_beyond_p(buf, self.pos, threshold, limits.tab_width)
                {
                    if self.pos < to {
                        loop {
                            self.pos = buf.next_newline_emacs_byte(self.pos, to).unwrap_or(to);
                            if self.pos < to {
                                self.pos = self.pos.add_len(EmacsByteLen::new(1));
                            }
                            if self.pos >= to
                                || !indented_beyond_p(buf, self.pos, threshold, limits.tab_width)
                            {
                                break;
                            }
                        }
                        if limits.selective_rlen > 0 {
                            self.hpos = self
                                .hpos
                                .saturating_add(limits.selective_rlen)
                                .min(limits.width);
                        }
                        // GNU `dec_both (&pos, &pos_byte)` (`src/indent.c:1762`):
                        // step back onto the terminating newline (or char before
                        // `to`) so the next iteration handles it.
                        let prev_len = buf
                            .char_before_emacs_byte_len(self.pos)
                            .unwrap_or(EmacsByteLen::new(1));
                        self.pos = self.pos.saturating_sub_len(prev_len);
                    }
                } else {
                    self.vpos = self.vpos.saturating_add(1);
                    self.hpos = limits.hscroll.saturating_neg();
                    if limits.hscroll > 0 {
                        self.hpos = self.hpos.saturating_add(limits.continuation_glyph_width);
                    }
                    self.tab_offset = 0;
                }
                self.contin_hpos = 0;
            }
            MotionChar::Char('\r')
                if limits.selective == SelectiveDisplayMode::HideAfterCarriageReturn =>
            {
                if self.pos < to {
                    self.pos = buf.next_newline_emacs_byte(self.pos, to).unwrap_or(to);
                }
                if let Some(nb) = next_boundary
                    && self.pos > *nb
                {
                    *nb = self.pos;
                }
                if limits.selective_rlen > 0 {
                    self.hpos = self
                        .hpos
                        .saturating_add(limits.selective_rlen)
                        .min(limits.width);
                }
            }
            MotionChar::Char('\t') => {
                let tw = limits.tab_width.get() as i128;
                let numerator = i128::from(self.hpos)
                    + i128::from(self.tab_offset)
                    + i128::from(limits.hscroll)
                    - i128::from(limits.hscroll > 0);
                let mut tem = numerator % tw;
                if tem < 0 {
                    tem += tw;
                }
                self.hpos = self.hpos.saturating_add((tw - tem) as i64);
            }
            MotionChar::Char(c) => {
                let code = c as u32;
                if (0o40..0o177).contains(&code) {
                    self.hpos = self.hpos.saturating_add(1);
                } else if code < 0o200 {
                    self.hpos = self
                        .hpos
                        .saturating_add(if limits.ctl_arrow { 2 } else { 4 });
                } else {
                    let mb_width = neovm_value::emacs_char::char_width(c) as i64;
                    if mb_width > 1 {
                        self.wide_column_end_hpos = self.hpos.saturating_add(mb_width);
                    }
                    self.hpos = self.hpos.saturating_add(mb_width);
                }
            }
            MotionChar::RawByte => {
                self.wide_column_end_hpos = self.hpos.saturating_add(RAW_BYTE_COLUMNS);
                self.hpos = self.hpos.saturating_add(RAW_BYTE_COLUMNS);
            }
            MotionChar::UnibyteByte => {
                self.hpos = self.hpos.saturating_add(RAW_BYTE_COLUMNS);
            }
        }
    }

    fn finish(self) -> MotionScan {
        let contin = self.contin_hpos != 0 && self.prev_hpos == 0;
        let prev_hpos = if contin {
            self.contin_hpos
        } else {
            self.prev_hpos
        };
        MotionScan {
            pos: self.pos,
            hpos: self.hpos,
            vpos: self.vpos,
            prev_hpos,
            contin,
        }
    }
}

/// Scan plain text of BUF from `span.start()` toward `span.end()` in place
/// without copying buffer text. Uses the exact same [`ComputeMotionState`] as
/// the host-aware scanner; iterates chunks up to `zv` and stops as soon as
/// `pos > to`, TOPOS, or `zv` is reached (stepping onto `to` and rewinding
/// when `to < zv`, matching GNU `src/indent.c:1532-1588`).
///
/// # Contract
///
/// `BUF`'s text backend must never split a multibyte character across two
/// chunks yielded by `try_for_each_emacs_byte_range_chunk` (chunk boundaries
/// must fall on character boundaries, as gap, rope leaf, and piece edges do).
fn scan_compute_motion(
    buf: &Buffer,
    span: EmacsByteRange,
    start: MotionScan,
    plain_limits: PlainMotionLimits,
) -> MotionScan {
    debug_assert_eq!(
        span.start(),
        start.pos,
        "scan_compute_motion expects span.start() == start.pos"
    );
    let limits = plain_limits.into_motion_limits();
    let zv = buf.accessible_emacs_byte_region().end();
    let to = span.end();
    let mut state = ComputeMotionState::new(start, limits.tab_offset);
    let chunk_span = EmacsByteRange::new(start.pos.min(zv), zv);

    let stopped: Result<(), MotionStop> = if !buf.get_multibyte() {
        buf.try_for_each_emacs_byte_range_chunk(chunk_span, |chunk| {
            for &b in chunk {
                state.prepare_before_step(buf, &limits, to, zv, None)?;
                let ch = if b < 0x80 {
                    MotionChar::Char(b as char)
                } else {
                    MotionChar::UnibyteByte
                };
                state.apply_char(buf, ch, 1, &limits, to, zv, None);
            }
            Ok(())
        })
    } else {
        buf.try_for_each_emacs_byte_range_chunk(chunk_span, |chunk| {
            let mut i = 0;
            while i < chunk.len() {
                state.prepare_before_step(buf, &limits, to, zv, None)?;
                debug_assert!(
                    chunk.len() - i >= neovm_value::emacs_char::bytes_by_char_head(chunk[i]),
                    "a buffer chunk ends inside a character"
                );
                let (code, len) = neovm_value::emacs_char::string_char(&chunk[i..]);
                let ch = if code.is_byte8() {
                    MotionChar::RawByte
                } else {
                    MotionChar::Char(char::from_u32(code.code()).unwrap_or('\u{FFFD}'))
                };
                state.apply_char(buf, ch, len, &limits, to, zv, None);
                i += len;
            }
            Ok(())
        })
    };

    if stopped.is_ok() {
        // Handle right-margin continuation, `pos > to` rewind, or TOPOS after
        // the final character at `zv` (or when `start.pos == zv`).
        let _ = state.prepare_before_step(buf, &limits, to, zv, None);
    }

    state.finish()
}

/// Property-, composition-, truncation-, and selective-display-aware
/// `compute-motion` scanner (`src/indent.c:1355-1843`).
#[allow(clippy::too_many_arguments)]
fn scan_compute_motion_with_host<H: EditHost>(
    host: &mut H,
    buffer_id: BufferId,
    from_pos: EmacsBytePos,
    to_pos: EmacsBytePos,
    start: MotionScan,
    limits: MotionLimits,
    may_have_invisible: bool,
    may_have_composition: bool,
) -> Result<MotionScan, Flow> {
    let mut state = ComputeMotionState::new(start, limits.tab_offset);
    let mut next_boundary = from_pos;

    loop {
        if may_have_invisible {
            while state.pos == next_boundary {
                if state.reached_topos(&limits) {
                    state.maybe_rewind_topos_continuation(&limits);
                    break;
                }
                if state.pos >= to_pos {
                    break;
                }
                if let Some(next_visible) = host.invisible_source_run_end(
                    buffer_id,
                    state.pos.get(),
                    InvisibleRunContext::DisplayMotion,
                )? && next_visible > state.pos.get()
                {
                    let new_pos = EmacsBytePos::new(next_visible);
                    if new_pos >= to_pos {
                        state.pos = to_pos.min(new_pos);
                        return Ok(state.finish());
                    }
                    state.pos = new_pos;
                    next_boundary = new_pos;
                } else {
                    let next = next_char_property_boundary_byte(
                        &host.edit_and_vars().0.buffers,
                        buffer_id,
                        state.pos.get(),
                        invisible_prop_symbol(),
                        to_pos.get(),
                    );
                    next_boundary = EmacsBytePos::new(next.max(state.pos.get().saturating_add(1)));
                }
            }
        }

        let (edit, vars) = host.edit_and_vars();
        let Some(buf) = edit.buffers.get(buffer_id) else {
            break;
        };
        let zv = buf.accessible_emacs_byte_region().end();

        if state
            .prepare_before_step(buf, &limits, to_pos, zv, Some(&mut next_boundary))
            .is_err()
        {
            break;
        }

        if may_have_composition
            && let Some((comp_width, comp_end)) =
                composition_run_at(vars, &edit.buffers, buffer_id, state.pos.get())
            && comp_end > state.pos.get()
        {
            // Do not clamp `comp_end` to `zv`: GNU `src/indent.c:1654` advances
            // `pos += cmp_it.nchars` so a composition extending past `to`
            // (including under narrowing) trips `pos > to` and rewinds.
            state.apply_composition(EmacsBytePos::new(comp_end), comp_width as i64);
            continue;
        }

        let Some(code) = buf
            .char_after_emacs_byte_pos(state.pos)
            .map(EmacsChar::code)
        else {
            break;
        };
        let len = buf
            .char_after_emacs_byte_len(state.pos)
            .map(|l| l.max(EmacsByteLen::new(1)).get())
            .unwrap_or(1);
        let ch = if !buf.get_multibyte() {
            let b = buf.emacs_byte_at_pos(state.pos).unwrap_or(0);
            if b < 0x80 {
                MotionChar::Char(b as char)
            } else {
                MotionChar::UnibyteByte
            }
        } else if neovm_value::emacs_char::char_byte8_p(code) {
            MotionChar::RawByte
        } else {
            MotionChar::Char(char::from_u32(code).unwrap_or('\u{FFFD}'))
        };
        state.apply_char(buf, ch, len, &limits, to_pos, zv, Some(&mut next_boundary));
    }

    Ok(state.finish())
}

/// (line-number-display-width &optional ON-DISPLAY) -> integer
///
/// Return the selected window's line-number width.  GNU returns the digit
/// width without the two display padding columns when ON-DISPLAY is nil; with
/// non-nil ON-DISPLAY it returns the actual displayed gutter width in pixels,
/// except the symbol `columns' returns that gutter in canonical columns.
#[doc(hidden)]
pub fn line_number_display_width<H: EditHost>(host: &mut H, args: &[Value]) -> EvalResult {
    expect_args_range("line-number-display-width", &args, 0, 1)?;
    let columns = args
        .first()
        .is_some_and(|value| value == &Value::symbol(neovm_value::intern::WellKnown::Columns));
    // GNU indent.c:2160-2165 returns make_float for `columns` even when
    // no gutter was produced. Keep that type on every zero-result path.
    let zero = || {
        if columns {
            Value::make_float(0.0)
        } else {
            Value::fixnum(0)
        }
    };
    let Some(target) = host.line_number_display_target() else {
        return Ok(zero());
    };
    // Only an explicit minimum above one can depend on the horizontal clamp.
    // Read that scalar before the existing geometry query, without keeping a
    // buffer loan across its display callout. The ordinary automatic-width
    // path needs only the window positions already projected in `target`.
    let clamp_minimum = {
        let (edit, vars) = host.edit_and_vars();
        edit.buffers.get(target.buffer).is_some_and(|buffer| {
            vars.value_in_buffer(
                Some(buffer),
                neovm_value::intern::WellKnown::DisplayLineNumbers.id(),
            )
            .is_some_and(|value| value.is_truthy())
                && vars
                    .value_in_buffer(
                        Some(buffer),
                        neovm_value::display_vocab::WindowLayoutVariable::DisplayLineNumbersWidth
                            .sym_id(),
                    )
                    .and_then(|value| value.as_fixnum())
                    .is_some_and(|width| width > 1)
        })
    };
    let body_columns = if clamp_minimum {
        host.window_geometry(None).body_width
    } else {
        i64::MAX
    };
    // The buffer loan lives in the match scrutinee: every use below is a
    // pure read, so one phase covers them all.
    let (edit, vars) = host.edit_and_vars();
    match edit.buffers.get(target.buffer) {
        Some(buffer) => {
            let enabled = vars
                .value_in_buffer(
                    Some(buffer),
                    neovm_value::intern::WellKnown::DisplayLineNumbers.id(),
                )
                .is_some_and(|value| value.is_truthy());
            if !enabled {
                return Ok(zero());
            }

            let digit_width = line_number_digit_width(
                buffer,
                vars,
                target.visible_lines,
                target.window_start,
                buffer.point_emacs_byte_pos(),
                body_columns,
            );
            let displayed_columns = digit_width + 2;

            match args.first() {
                Some(value) if value == &Value::symbol(neovm_value::intern::WellKnown::Columns) => {
                    // GNU divides the realized field width by
                    // FRAME_COLUMN_WIDTH (indent.c:2160-2165), so a scaled
                    // line-number face reports more canonical columns than
                    // the digit count.
                    let columns = target
                        .displayed_pixel_width
                        .map(|pixels| pixels as f64 / target.char_width.max(1) as f64)
                        .unwrap_or(displayed_columns as f64);
                    Ok(Value::make_float(columns))
                }
                Some(value) if value.is_truthy() => {
                    // GNU returns the REALIZED field width in pixels
                    // (`it.lnum_pixel_width`), which a scaled line-number face
                    // makes wider than columns * FRAME_COLUMN_WIDTH.
                    Ok(Value::fixnum(
                        target
                            .displayed_pixel_width
                            .unwrap_or(displayed_columns * target.char_width),
                    ))
                }
                _ => Ok(Value::fixnum(digit_width)),
            }
        }
        None => Ok(zero()),
    }
}

/// Carrier park: drop the last-known-column memo.
#[doc(hidden)]
pub fn reset_carrier_tls() {
    LAST_KNOWN_COLUMN.with(|slot| slot.set(None));
}

/// Debug-only carrier TLS fingerprint for this module's classified records.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn carrier_tls_fingerprint(h: &mut u64) {
    neovm_value::tls_fingerprint::mix(
        h,
        LAST_KNOWN_COLUMN.with(|slot| slot.get().is_some() as u64),
    );
}

#[doc(hidden)]
impl ScreenLineMotionScan {
    #[inline]
    pub fn target(&self) -> EmacsBytePos {
        self.target
    }
    #[inline]
    pub fn moved(&self) -> i64 {
        self.moved
    }
    #[inline]
    pub fn last_occupied_target(&self) -> EmacsBytePos {
        self.last_occupied_target
    }
}

#[cfg(test)]
#[path = "tests/indent_test.rs"]
mod tests;
