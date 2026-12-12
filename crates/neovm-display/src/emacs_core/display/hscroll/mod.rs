//! Automatic horizontal scrolling (GNU `hscroll_window_tree`, src/xdisp.c).
//!
//! When a window's buffer line is *truncated* (does not wrap) and point moves
//! off the visible right edge — the classic `C-e` on a long line with
//! `truncate-lines` non-nil — GNU recomputes `w->hscroll` so the cursor stays
//! visible.  neomacs renders with whatever `hscroll` it is given but, before
//! this module existed, never *computed* one to follow the cursor, so the
//! cursor dropped off-screen (issue #140).
//!
//! GNU's real algorithm walks the laid-out display matrix in pixels.  neomacs
//! splits text layout into a separate engine that runs *after* this point, so
//! we reproduce GNU's decision in the equivalent **column form** (LTR), using
//! `current-column` (tab/char-width aware) for point's true column even when it
//! is off-screen.  The pixel form and the column form agree because every term
//! in GNU's comparison is a multiple of the frame column width `colw`:
//! dividing GNU's `>=`/`<=` pixel comparisons through by `colw` yields the
//! column comparisons below, and GNU's `hscroll = max(0, X - wanted_px) / colw`
//! becomes `max(0, point_col - wanted_col)`.
//!
//! See `tmp/hscroll_gnu_spec.txt` for the full pixel-form spec this mirrors.
//!
//! This module is the **pure** core (`compute_auto_hscroll`) plus a thin
//! per-window redisplay pass (`update_auto_hscroll_before_redisplay`) that
//! feeds it the live window/buffer geometry and writes the result back to
//! `Window::Leaf.hscroll`.  Writing that single field makes BOTH the cursor
//! visible (the layout engine renders with the new hscroll) AND
//! `(window-hscroll)` correct (GNU parity) — no separate write-back is needed.

use crate::window::DisplayFrameExt;
use crate::window::DisplayFrameManagerExt;
use neovm_value::value::Value;

/// Decoded form of the `hscroll-step` variable (GNU STEP 0 in the spec).
///
/// `hscroll-step` is a single Lisp value with three meanings: 0/nil/negative
/// means "center point", a positive integer means "scroll that many columns",
/// and a positive float means "that fraction of the window width".
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum HscrollStep {
    /// Default: center point (or near the right end at EOL) in the window.
    Center,
    /// Scroll so point sits this many columns in from the relevant edge.
    Columns(i64),
    /// Scroll so point sits this fraction of the window width in from the edge.
    Fraction(f64),
}

impl HscrollStep {
    /// Decode the raw `hscroll-step` Lisp value (GNU STEP 0).
    ///
    /// * A float >= 0 selects the relative (fraction) form.  A negative float
    ///   degrades to `Center` (GNU clears `hscroll_relative_p`).
    /// * An integer > 0 selects the absolute (columns) form.  <= 0 -> `Center`.
    /// * Anything else (nil, t, symbols, out-of-range) -> `Center`.
    pub(crate) fn decode(value: Option<&Value>) -> Self {
        match value {
            Some(v) => {
                if let Some(f) = v.as_float() {
                    if f >= 0.0 {
                        HscrollStep::Fraction(f)
                    } else {
                        HscrollStep::Center
                    }
                } else if let Some(n) = v.as_int() {
                    if n > 0 {
                        HscrollStep::Columns(n)
                    } else {
                        HscrollStep::Center
                    }
                } else {
                    HscrollStep::Center
                }
            }
            None => HscrollStep::Center,
        }
    }
}

/// Inputs to the pure auto-hscroll computation.
///
/// GNU `hscroll_window_tree` decides in PIXELS: it compares the produced
/// matrix cursor's window x against `hscroll-margin * FRAME_COLUMN_WIDTH`
/// (src/xdisp.c:16745) and computes `hscroll = max(0, it.current_x -
/// wanted_x) / FRAME_COLUMN_WIDTH` (src/xdisp.c:16830-16862). Every x here
/// is a pixel value from the laid-out row; `column_width` is the frame's
/// canonical cell width, the only place columns are reintroduced (the
/// committed `w->hscroll` is a column count).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AutoHscrollInput {
    /// GNU `w->cursor.x`: point's window-relative x, line-number gutter
    /// included (it is drawn inside the text area).
    pub(crate) cursor_x: i64,
    /// GNU `it.current_x`: point's LINE-relative x with the line-number
    /// gutter excluded (the infinite-width walk does not produce it).
    pub(crate) point_x: i64,
    /// GNU `text_area_width`: the text area in pixels (gutter included).
    pub(crate) body_px: i64,
    /// The line-number gutter's pixel width (GNU `x_offset`).
    pub(crate) gutter_px: i64,
    /// GNU `h_margin`: `hscroll-margin` in pixels.
    pub(crate) h_margin_px: i64,
    /// `FRAME_COLUMN_WIDTH`: pixels per canonical column.
    pub(crate) column_width: i64,
    /// The window's current `hscroll` (columns).
    pub(crate) cur_hscroll: i64,
    /// Lower bound on auto hscroll (`w->min_hscroll`); usually 0.
    pub min_hscroll: i64,
    /// GNU `cursor_row->truncated_on_right_p`: the row overflows the right
    /// edge (only then can the right margin arm).
    pub(crate) truncated_right: bool,
    /// GNU `cursor_row->truncated_on_left_p`: the row's start is left of the
    /// visible area.
    pub(crate) truncated_left: bool,
    /// Whether point's line is *truncated* (does not wrap) in this window —
    /// i.e. the effective wrap mode is Truncate.  GNU only auto-hscrolls
    /// truncated lines; a wrapped line is fully visible by construction.
    pub(crate) line_truncated: bool,
    /// GNU's `hscl` (`hscrolling_current_line_p`, src/xdisp.c:3074): auto
    /// hscroll is not suspended *and* `auto-hscroll-mode` is `current-line`.
    /// Only that mode arms trigger (C) below.
    pub(crate) hscrolling_current_line: bool,
    /// Whether point sits at the end of its display line (GNU
    /// `ITERATOR_AT_END_OF_LINE_P`).  This is the `C-e` case: GNU then targets
    /// the right end of the window (`text_area_width - 4 * colw`) instead of
    /// the center, so the maximum amount of preceding text stays visible.
    pub(crate) point_at_eol: bool,
    /// Decoded `hscroll-step`.
    pub step: HscrollStep,
}

/// Compute the new `hscroll` for a window following point, or `None` if no
/// change is needed.
///
/// Pure mirror of GNU `hscroll_window_tree`'s STEP 5 (trigger) + STEP 7
/// (compute) + STEP 8 (commit), in pixels. Returns `Some(new)` only when a
/// recompute is triggered AND `new != cur_hscroll`.
pub(crate) fn compute_auto_hscroll(input: &AutoHscrollInput) -> Option<i64> {
    // STEP 5 trigger: GNU only auto-hscrolls when the line is truncated. A
    // wrapped line is fully visible, so the cursor never leaves the window
    // horizontally and there is nothing to follow.
    if !input.line_truncated {
        return None;
    }

    let width = input.column_width.max(1);
    let h_margin = input.h_margin_px;

    // (A) Point inside the LEFT margin while already hscrolled -> scroll back
    //     toward column 0.  GNU: `w->hscroll && cursor.x <= h_margin +
    //     x_offset` (src/xdisp.c:16745).
    let in_left_margin = input.cur_hscroll != 0 && input.cursor_x <= h_margin + input.gutter_px;
    // (B) Point inside the RIGHT margin on a right-truncated line -> scroll
    //     right (the `C-e` case).  GNU: `truncated_on_right_p &&
    //     cursor.x >= text_area_width - h_margin`.
    let in_right_margin = input.truncated_right && input.cursor_x >= input.body_px - h_margin;
    // (C) Moved onto a short line that needs no hscroll while still hscrolled
    //     -> reset.  GNU: `hscl && w->hscroll != w->min_hscroll &&
    //     !truncated_on_left_p`. `hscl` is load-bearing: with the default
    //     `auto-hscroll-mode' t GNU never resets a window's hscroll from this
    //     branch, and an explicit `set-window-hscroll' survives redisplay.
    let reset_short_line = input.hscrolling_current_line
        && input.cur_hscroll != input.min_hscroll
        && !input.truncated_left;

    if !(in_left_margin || in_right_margin || reset_short_line) {
        return None;
    }

    // STEP 7 compute (pixel form).  `point_x` is point's line x without the
    // line-number gutter (`it.current_x`); the wanted positions are pixels.
    let wanted_headroom = |wanted_px: i64| input.point_x - wanted_px;
    let new_px = match input.step {
        HscrollStep::Center => {
            // Default centering target (GNU STEP 7):
            //   target_left = ITERATOR_AT_END_OF_LINE_P
            //                 ? text_area_width - 4 * colw
            //                 : text_area_width / 2
            // At end of line (the `C-e` case) GNU pushes point to the right end
            // of the window — only 4 columns of slack — so the maximum amount
            // of the preceding line stays visible.  Otherwise it centers point.
            let target_left = if input.point_at_eol {
                (input.body_px - 4 * width).max(0)
            } else {
                input.body_px / 2
            };
            wanted_headroom(target_left)
        }
        HscrollStep::Columns(n) => {
            let wanted = if in_right_margin {
                input.body_px - n * width - h_margin
            } else {
                n * width + h_margin + input.gutter_px
            };
            wanted_headroom(wanted)
        }
        HscrollStep::Fraction(f) => {
            let wanted = if in_right_margin {
                (input.body_px as f64 * (1.0 - f)) as i64 - h_margin
            } else {
                (input.body_px as f64 * f) as i64 + h_margin + input.gutter_px
            };
            wanted_headroom(wanted)
        }
    };

    // GNU divides the pixel headroom by the frame column width (integer
    // division) and never goes below the user lower bound.
    let new_hscroll = (new_px.max(0) / width).max(input.min_hscroll);

    // STEP 8 commit: only report a change.
    (new_hscroll != input.cur_hscroll).then_some(new_hscroll)
}

// ---------------------------------------------------------------------------
// Redisplay integration: GNU's STEP 4 before layout, STEP 5/7/8 after it.
// ---------------------------------------------------------------------------

use crate::window::{FrameId, Window, WindowId};
use neovm_eval::emacs_core::eval::Context;
use neovm_value::intern::WellKnown;

// Fixed GNU DEFVAR_LISP spellings read on every redisplay; `hscroll_window_tree`
// previously re-interned each name at its probe.
static HSCROLL_MARGIN: WellKnown = WellKnown::HscrollMargin;
static HSCROLL_STEP: WellKnown = WellKnown::HscrollStep;
static AUTO_HSCROLL_MODE: WellKnown = WellKnown::AutoHscrollMode;

/// Decoded `auto-hscroll-mode`.
///
/// GNU reads this variable buffer-locally in two places that mean different
/// things: `hscroll_window_tree` gates the whole pass on it being non-nil, and
/// `hscrolling_current_line_p` (src/xdisp.c:3074) tests it against
/// `current-line` specifically.  Naming the three cases keeps the second test
/// from silently degrading into "non-nil", which is what made an explicit
/// `set-window-hscroll` get reset to 0 by the very next redisplay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AutoHscrollMode {
    /// nil: no automatic horizontal scrolling for this window at all.
    Off,
    /// `current-line`: hscroll only the line point is on.
    CurrentLine,
    /// t, or any other non-nil value: hscroll the whole window.
    AllLines,
}

/// Read `auto-hscroll-mode` buffer-local-then-global.  GNU's default when the
/// variable is unbound is the `t` behaviour.
fn auto_hscroll_mode(ctx: &Context, buffer_id: neovm_edit::buffer::BufferId) -> AutoHscrollMode {
    let symbol_mode = ctx.symbol_mode();
    let buf = ctx.edit.buffers.get(buffer_id);
    let value = neovm_edit::emacs_core::indent::dynamic_buffer_or_global_symbol_value_fixed(
        ctx.variables(),
        &[],
        buf,
        &AUTO_HSCROLL_MODE,
    )
    .unwrap_or(Value::T);
    if value.is_nil() {
        AutoHscrollMode::Off
    } else if value.is_symbol_named("current-line", symbol_mode) {
        AutoHscrollMode::CurrentLine
    } else {
        AutoHscrollMode::AllLines
    }
}

fn leaf_hscroll(window: &Window) -> i64 {
    match window {
        Window::Leaf { hscroll, .. } => *hscroll as i64,
        Window::Internal { .. } => 0,
    }
}

/// GNU `clip_to_bounds(0, hscroll_margin, 1000000)` of the `hscroll-margin`
/// variable, in columns.
fn hscroll_margin_cols(ctx: &Context) -> i64 {
    ctx.builtin_var_value(HSCROLL_MARGIN.id())
        .and_then(|v| v.as_int())
        .unwrap_or(5)
        .clamp(0, 1_000_000)
}

/// One leaf window's point bookkeeping, gathered while the frame is borrowed
/// immutably so the write-back can take `&mut`.
struct LeafPointStep {
    frame_id: FrameId,
    window_id: WindowId,
    point_lisp: neovm_edit::buffer::LispCharPos1,
    old_point_lisp: neovm_edit::buffer::LispCharPos1,
    suspend_auto_hscroll: bool,
}

/// GNU `hscroll_window_tree` STEP 4, which reads the freshly built matrix's
/// point and old-point markers: un-suspend auto hscroll when window point has
/// explicitly moved since the previous pass, and record the new old point.
///
/// The decision itself (STEP 5/7/8) runs after layout in
/// [`update_auto_hscroll_after_layout`], where point's pixel cursor x from the
/// produced row is available, exactly as GNU reads `w->cursor.x` from the
/// desired matrix it has just built (src/xdisp.c:16745).
pub(crate) fn update_auto_hscroll_before_redisplay(ctx: &mut Context) {
    let mut steps: Vec<LeafPointStep> = Vec::new();
    let frame_ids: Vec<FrameId> = ctx.frame_manager().frame_list();
    let selected_buffer_pt = ctx
        .edit
        .buffers
        .current_buffer()
        .map(|b| (b.id(), b.point_emacs_byte_pos()));
    let selected_frame_id = ctx.frame_manager().selected_frame().map(|f| f.id);

    for frame_id in frame_ids {
        let Some(frame) = ctx.frame_manager().get(frame_id) else {
            continue;
        };
        if !frame.visibility.is_visible() {
            continue;
        }
        let selected_window_id = frame.selected_window;
        for win_id in frame.all_leaf_ids() {
            let Some(window) = frame
                .tree()
                .find(win_id)
                .or_else(|| frame.minibuffer_leaf.as_ref().filter(|m| m.id() == win_id))
            else {
                continue;
            };
            let Some(buffer_id) = window.buffer_id() else {
                continue;
            };
            let point_lisp = if selected_frame_id == Some(frame_id)
                && selected_window_id == win_id
                && selected_buffer_pt.map(|(id, _)| id) == Some(buffer_id)
            {
                let byte = selected_buffer_pt.unwrap().1;
                match ctx.edit.buffers.get(buffer_id) {
                    Some(buf) => buf.emacs_byte_pos_to_char_pos_clamped(byte).to_lisp(),
                    None => continue,
                }
            } else {
                window_point_lisp(window)
            };
            steps.push(LeafPointStep {
                frame_id,
                window_id: win_id,
                point_lisp,
                old_point_lisp: leaf_old_point_lisp(window),
                suspend_auto_hscroll: window.suspend_auto_hscroll(),
            });
        }
    }

    for step in steps {
        // STEP 4: if auto hscroll is suspended and window point has explicitly
        // moved since the last pass, un-suspend. Record the new old point
        // unconditionally (GNU's `Fset_marker (w->old_pointm, ...)`).
        let effective_suspend = step.suspend_auto_hscroll && step.point_lisp == step.old_point_lisp;
        if step.suspend_auto_hscroll == effective_suspend && step.old_point_lisp == step.point_lisp
        {
            continue;
        }
        let (frames, mut buffers) = ctx.frame_manager_and_buffer_view_mut();
        let Some(frame) = frames.get_mut(step.frame_id) else {
            continue;
        };
        let Some(window) = frame.find_window_mut(step.window_id) else {
            continue;
        };
        if let Window::Leaf {
            suspend_auto_hscroll,
            ..
        } = window
        {
            *suspend_auto_hscroll = effective_suspend;
        }
        // The MARKER, as GNU sets it: writing only the cached position let the
        // next marker sync (every redisplay starts with one) put the stale
        // position back, so `window-old-point` flipped between the two and the
        // redisplay signature never matched -- no idle `(redisplay)` could ever
        // skip.
        crate::window::window_markers::set_window_old_point_with_marker(
            &mut buffers,
            window,
            step.point_lisp,
        );
    }
}

/// Point's published row geometry in the frame's freshly produced snapshot.
fn snapshot_point_and_row<'a>(
    snapshot: &'a crate::window::WindowDisplaySnapshot,
    pos: neovm_edit::buffer::LispCharPos1,
) -> Option<(
    crate::window::DisplayPointSnapshot,
    &'a crate::window::DisplayRowSnapshot,
)> {
    // Point may lie in a row's right-truncated tail. GNU's desired matrix
    // still places the cursor there at the truncation column (clamped x), and
    // `hscroll_window_tree` reads that x to scroll the text into view. The
    // published snapshot keeps the same clamped tail point.
    let point = match snapshot.point_for_buffer_pos(pos) {
        Some(point) => point,
        None => {
            let tail_row = snapshot.rows.iter().find(|row| {
                crate::window::WindowDisplaySnapshot::pos_in_truncated_tail(row, pos)
            })?;
            snapshot.truncated_tail_point(tail_row)?
        }
    };
    let row = snapshot.rows.iter().find(|row| row.row == point.row)?;
    Some((point, row))
}

/// Run GNU `hscroll_window_tree` STEP 5 (trigger) + STEP 7 (compute) + STEP 8
/// (commit) for FRAME's leaf windows against the rows this redisplay just
/// produced.
///
/// Returns true when any window's `hscroll` changed, in which case the caller
/// must lay the frame out once more before painting (GNU sets
/// `prevent_redisplay_optimizations_p` and redisplays).
pub fn update_auto_hscroll_after_layout(ctx: &mut Context, frame_id: FrameId) -> bool {
    let Some(frame) = ctx.frame_manager().get(frame_id) else {
        return false;
    };
    if !frame.visibility.is_visible() {
        return false;
    }
    let leaf_ids = frame.all_leaf_ids();
    let selected_frame_id = ctx.frame_manager().selected_frame().map(|f| f.id);
    let selected_buffer_pt = ctx
        .edit
        .buffers
        .current_buffer()
        .map(|b| (b.id(), b.point_emacs_byte_pos()));
    let h_margin_cols = hscroll_margin_cols(ctx);
    let step_kind = HscrollStep::decode(ctx.builtin_var_value(HSCROLL_STEP.id()).as_ref());
    let mut changed = false;

    for win_id in leaf_ids {
        // Gather under immutable borrows; the write-back below needs `&mut`.
        let gathered = {
            let Some(frame) = ctx.frame_manager().get(frame_id) else {
                break;
            };
            let Some(window) = frame
                .tree()
                .find(win_id)
                .or_else(|| frame.minibuffer_leaf.as_ref().filter(|m| m.id() == win_id))
            else {
                continue;
            };
            let Some(buffer_id) = window.buffer_id() else {
                continue;
            };
            let mode = auto_hscroll_mode(ctx, buffer_id);
            // STEP 4 already ran; a still-suspended window keeps its hscroll.
            if mode == AutoHscrollMode::Off || window.suspend_auto_hscroll() {
                continue;
            }
            let is_selected =
                selected_frame_id == Some(frame_id) && frame.selected_window == win_id;
            let point_byte =
                if is_selected && selected_buffer_pt.map(|(id, _)| id) == Some(buffer_id) {
                    selected_buffer_pt.unwrap().1
                } else {
                    let lisp = window_point_lisp(window);
                    match ctx.edit.buffers.get(buffer_id) {
                        Some(buf) => buf.char_pos_to_emacs_byte_pos_clamped(lisp.to_char_pos()),
                        None => continue,
                    }
                };
            let point_lisp = match ctx.edit.buffers.get(buffer_id) {
                Some(buf) => buf.emacs_byte_pos_to_char_pos_clamped(point_byte).to_lisp(),
                None => continue,
            };
            let point_at_eol = ctx
                .edit
                .buffers
                .get(buffer_id)
                .is_some_and(|buf| buf.emacs_byte_at_pos(point_byte) == Some(b'\n'));
            let column_width = frame.char_width.max(1.0).round() as i64;
            let body_px = crate::emacs_core::window_cmds::window_body_width_pixels(
                &ctx.frame_manager(),
                frame_id,
                window,
            );
            let snapshot = frame.shared_redisplay_snapshot(win_id);
            (
                point_lisp,
                point_at_eol,
                leaf_hscroll(window),
                window.min_hscroll() as i64,
                !window.suspend_auto_hscroll() && mode == AutoHscrollMode::CurrentLine,
                column_width,
                body_px,
                snapshot,
            )
        };
        let (
            point_lisp,
            point_at_eol,
            cur_hscroll,
            min_hscroll,
            hscrolling_current_line,
            column_width,
            body_px,
            snapshot,
        ) = gathered;
        let Some(snapshot) = snapshot else {
            continue;
        };
        let Some((point, row)) = snapshot_point_and_row(&snapshot, point_lisp) else {
            // GNU skips a window whose cursor has no row in the matrix
            // (`w->cursor.vpos < 0`).
            continue;
        };
        let gutter_px = snapshot.line_number_cols.saturating_mul(column_width);
        // The matrix cursor x includes the line-number gutter; GNU's
        // infinite-width walk (`it.current_x`) does not, and is line-relative.
        let point_x = point
            .x
            .saturating_sub(gutter_px)
            .saturating_add(cur_hscroll.saturating_mul(column_width));
        let truncated_right = row.truncated_end_buffer_pos.is_some();
        let truncated_left = row.leading_skip == crate::window::DisplayRowLeadingSkip::Hscroll;
        let input = AutoHscrollInput {
            cursor_x: point.x,
            point_x,
            body_px,
            gutter_px,
            h_margin_px: h_margin_cols.saturating_mul(column_width),
            column_width,
            cur_hscroll,
            min_hscroll,
            truncated_right,
            truncated_left,
            line_truncated: cur_hscroll != 0 || truncated_right,
            hscrolling_current_line,
            point_at_eol,
            step: step_kind,
        };
        let decision = compute_auto_hscroll(&input);
        let Some(new_hscroll) = decision else {
            continue;
        };
        if let Some(frame) = ctx.frame_manager_mut().get_mut(frame_id)
            && let Some(Window::Leaf { hscroll, .. }) = frame.find_window_mut(win_id)
        {
            tracing::debug!(
                "auto-hscroll: win={:?} cursor_x={} point_x={} body_px={} {} -> {}",
                win_id,
                point.x,
                point_x,
                body_px,
                *hscroll,
                new_hscroll,
            );
            *hscroll = new_hscroll.max(0) as usize;
            changed = true;
        }
    }
    changed
}

/// Read a window's `old_point` (`w->old_pointm`) as a Lisp char position.
fn leaf_old_point_lisp(window: &Window) -> neovm_edit::buffer::LispCharPos1 {
    match window {
        Window::Leaf { old_point, .. } => *old_point,
        Window::Internal { .. } => neovm_edit::buffer::LispCharPos1::ONE,
    }
}

/// Read a window's `pointm` as a Lisp char position.
fn window_point_lisp(window: &Window) -> neovm_edit::buffer::LispCharPos1 {
    match window {
        Window::Leaf { point, .. } => *point,
        Window::Internal { .. } => neovm_edit::buffer::LispCharPos1::ONE,
    }
}

#[cfg(test)]
#[path = "tests/hscroll_test.rs"]
mod tests;
