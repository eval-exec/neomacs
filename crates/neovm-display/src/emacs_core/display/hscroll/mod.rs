//! Automatic horizontal scrolling (GNU `hscroll_window_tree`, src/xdisp.c).
//!
//! GNU decides auto-hscroll in PIXELS after building the desired matrix
//! (src/xdisp.c:16745-16862): the TRIGGER compares `w->cursor.x` with
//! `hscroll-margin * FRAME_COLUMN_WIDTH`; the AMOUNT re-walks the cursor row
//! to an infinite width and computes `(it.current_x - wanted_x) / colw`.
//! Neomacs now follows that shape exactly:
//!
//! * STEP 4 (`update_auto_hscroll_before_redisplay`) runs before layout: it
//!   un-suspends a window whose point moved and records `old_point`.
//! * STEP 5/7/8 (`update_auto_hscroll_after_layout`) runs on the produced
//!   rows. The trigger reads the produced cursor: a point in a truncated
//!   row's tail is seated at the row edge (GNU `set_cursor_from_row`), every
//!   other point uses the published logical cursor. The amount comes from an
//!   inert unbounded-width `TextExtent` walk from the LOGICAL line start
//!   (continuation widths included), the equivalent of GNU's infinite-width
//!   iterator.
//! * A frontend re-lays out its frame (up to `MAX_HSCROLL_RETRIES` retries,
//!   xdisp.c:17344) when any window's hscroll changed, mirroring GNU's
//!   cleared desired matrices plus redisplay retry.
//!
//! The pure decision core keeps the TRIGGER (`AutoHscrollTrigger`: the
//! produced cursor and row flags) separate from the amount's input
//! (`AutoHscrollInput` plus a measured `LineX`). GNU never derives the amount
//! from the matrix cursor: when the inert walk cannot answer this cycle
//! (`Unavailable`, `LayoutBusy`, `Failed`), the window keeps its hscroll and
//! the next redisplay retries.

use crate::window::DisplayFrameExt;
#[cfg(test)]
use crate::window::DisplayFrameManagerExt;
use neovm_edit::emacs_core::display_metrics::{FrameColumnWidth, LineX, WindowX};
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

/// Inputs GNU's auto-hscroll TRIGGER reads: the produced matrix cursor and
/// the row flags.
///
/// This deliberately has no `point_x`. The trigger compares
/// `w->cursor.x` with `hscroll-margin * FRAME_COLUMN_WIDTH`
/// (src/xdisp.c:16745); STEP 7's unbounded line x is the AMOUNT's input
/// only. Keeping it out of this type makes "the clamped cursor decides the
/// amount" a type error rather than a silent fallback.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AutoHscrollTrigger {
    /// GNU `w->cursor.x`: point's window-relative x, line-number gutter
    /// included (it is drawn inside the text area). CLAMPED: the desired
    /// matrix never produces a cursor x past the row's truncation column.
    pub(crate) cursor_x: WindowX,
    /// GNU `text_area_width`: the text area in pixels (gutter included).
    pub(crate) body_px: i64,
    /// The line-number gutter's pixel width (GNU `x_offset`).
    pub(crate) gutter_px: i64,
    /// GNU `h_margin`: `hscroll-margin` in pixels.
    pub(crate) h_margin_px: i64,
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
}

/// Inputs to the pure auto-hscroll COMPUTATION.
///
/// GNU `hscroll_window_tree` decides in PIXELS: `hscroll = max(0,
/// it.current_x - wanted_x) / FRAME_COLUMN_WIDTH` (src/xdisp.c:16830-16862).
/// `point_x` must come from STEP 7's unbounded `TextExtent` walk; the trigger
/// never supplies it. `column_width` is the frame's canonical cell width, the
/// only place columns are reintroduced (the committed `w->hscroll` is a
/// column count).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AutoHscrollInput {
    pub(crate) trigger: AutoHscrollTrigger,
    /// GNU `it.current_x`: point's LINE-relative x with the line-number
    /// gutter excluded (the infinite-width walk does not produce it).
    /// UNCLAMPED: this is the value STEP 7 subtracts from.
    pub(crate) point_x: LineX,
    /// `FRAME_COLUMN_WIDTH`: pixels per canonical column.
    pub(crate) column_width: FrameColumnWidth,
    /// Whether point sits at the end of its display line (GNU
    /// `ITERATOR_AT_END_OF_LINE_P`).  This is the `C-e` case: GNU then targets
    /// the right end of the window (`text_area_width - 4 * colw`) instead of
    /// the center, so the maximum amount of preceding text stays visible.
    pub(crate) point_at_eol: bool,
    /// Decoded `hscroll-step`.
    pub step: HscrollStep,
}

/// GNU `hscroll_window_tree` STEP 5 (trigger): whether the produced matrix
/// asks for a recompute. This reads only the desired matrix's cursor and row
/// flags, exactly like GNU's trigger at src/xdisp.c:16740-16770.
pub(crate) fn auto_hscroll_triggered(trigger: &AutoHscrollTrigger) -> bool {
    // GNU only auto-hscrolls when the line is truncated. A wrapped line is
    // fully visible, so the cursor never leaves the window horizontally.
    if !trigger.line_truncated {
        return false;
    }
    let h_margin = trigger.h_margin_px;
    let cursor_x = trigger.cursor_x.px();
    // (A) Point inside the LEFT margin while already hscrolled -> scroll back
    //     toward column 0.  GNU: `w->hscroll && cursor.x <= h_margin +
    //     x_offset` (src/xdisp.c:16745).
    let in_left_margin = trigger.cur_hscroll != 0 && cursor_x <= h_margin + trigger.gutter_px;
    // (B) Point inside the RIGHT margin on a right-truncated line -> scroll
    //     right (the `C-e` case).  GNU: `truncated_on_right_p &&
    //     cursor.x >= text_area_width - h_margin`.
    let in_right_margin = trigger.truncated_right && cursor_x >= trigger.body_px - h_margin;
    // (C) Moved onto a short line that needs no hscroll while still hscrolled
    //     -> reset.  GNU: `hscl && w->hscroll != w->min_hscroll &&
    //     !truncated_on_left_p`. `hscl` is load-bearing: with the default
    //     `auto-hscroll-mode' t GNU never resets a window's hscroll from this
    //     branch, and an explicit `set-window-hscroll' survives redisplay.
    let reset_short_line = trigger.hscrolling_current_line
        && trigger.cur_hscroll != trigger.min_hscroll
        && !trigger.truncated_left;
    in_left_margin || in_right_margin || reset_short_line
}

/// Compute the new `hscroll` for a window following point, or `None` if no
/// change is needed.
///
/// Pure mirror of GNU `hscroll_window_tree`'s STEP 5 (trigger) + STEP 7
/// (compute) + STEP 8 (commit), in pixels. Returns `Some(new)` only when a
/// recompute is triggered AND `new != cur_hscroll`.
#[cfg(test)]
pub(crate) fn compute_auto_hscroll(input: &AutoHscrollInput) -> Option<i64> {
    if !auto_hscroll_triggered(&input.trigger) {
        return None;
    }
    compute_auto_hscroll_amount(input)
}

/// STEP 7 + STEP 8 for an already-fired trigger and a MEASURED line x.
///
/// GNU's STEP 7 walk always runs; a frontend whose inert `TextExtent` query
/// cannot answer this cycle (`Unavailable`, `LayoutBusy`, `Failed`) must not
/// commit an amount derived from the clamped cursor x. The caller passes the
/// walk's outcome here; `None` keeps the window's current hscroll and lets
/// the next redisplay retry, exactly as GNU's cleared/retried redisplay does.
pub(crate) fn compute_auto_hscroll_with_walk(
    trigger: &AutoHscrollTrigger,
    walk: Option<LineX>,
    column_width: FrameColumnWidth,
    point_at_eol: bool,
    step: HscrollStep,
) -> Option<i64> {
    let point_x = walk?;
    compute_auto_hscroll_amount(&AutoHscrollInput {
        trigger: *trigger,
        point_x,
        column_width,
        point_at_eol,
        step,
    })
}

fn compute_auto_hscroll_amount(input: &AutoHscrollInput) -> Option<i64> {
    let trigger = &input.trigger;
    let width = input.column_width.px();
    let h_margin = trigger.h_margin_px;
    let cursor_x = trigger.cursor_x.px();
    let point_x = input.point_x.px();
    let in_right_margin = trigger.truncated_right && cursor_x >= trigger.body_px - h_margin;

    // STEP 7 compute (pixel form).  `point_x` is point's line x without the
    // line-number gutter (`it.current_x`); the wanted positions are pixels.
    let wanted_headroom = |wanted_px: i64| point_x - wanted_px;
    let new_px = match input.step {
        HscrollStep::Center => {
            let target_left = if input.point_at_eol {
                (trigger.body_px - 4 * width).max(0)
            } else {
                trigger.body_px / 2
            };
            wanted_headroom(target_left)
        }
        HscrollStep::Columns(n) => {
            let wanted = if in_right_margin {
                trigger.body_px - n * width - h_margin
            } else {
                n * width + h_margin + trigger.gutter_px
            };
            wanted_headroom(wanted)
        }
        HscrollStep::Fraction(f) => {
            let wanted = if in_right_margin {
                (trigger.body_px as f64 * (1.0 - f)) as i64 - h_margin
            } else {
                (trigger.body_px as f64 * f) as i64 + h_margin + trigger.gutter_px
            };
            wanted_headroom(wanted)
        }
    };

    // GNU divides the pixel headroom by the frame column width (integer
    // division) and never goes below the user lower bound.
    let new_hscroll = (new_px.max(0) / width).max(trigger.min_hscroll);

    // STEP 8 commit: only report a change.
    (new_hscroll != trigger.cur_hscroll).then_some(new_hscroll)
}

// ---------------------------------------------------------------------------
// Redisplay integration: GNU's STEP 4 before layout, STEP 5/7/8 after it.
// ---------------------------------------------------------------------------

use crate::window::display::WindowDisplayContextExt;
use crate::window::{FrameId, Window, WindowId, WindowLayoutQueryOutcome, WindowLayoutQueryScope};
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
            // GNU's `ITERATOR_AT_END_OF_LINE_P` is also true at a `^M` when
            // selective display folds the line (src/xdisp.c:11158-11163).
            let point_at_eol = ctx.edit.buffers.get(buffer_id).is_some_and(|buf| {
                let byte = buf.emacs_byte_at_pos(point_byte);
                byte == Some(b'\n')
                    || (byte == Some(b'\r')
                        && ctx
                            .variables()
                            .value_in_buffer_by_name(Some(buf), "selective-display")
                            .is_some_and(|value| !value.is_nil() && value.as_fixnum() != Some(0)))
            });
            let column_width = FrameColumnWidth::from_char_width(frame.char_width);
            let body_px = crate::emacs_core::window_cmds::window_body_width_pixels(
                &ctx.frame_manager(),
                frame_id,
                window,
            );
            let snapshot = frame.shared_redisplay_snapshot(win_id);
            (
                buffer_id,
                point_lisp,
                point_at_eol,
                leaf_hscroll(window),
                window.min_hscroll() as i64,
                !window.suspend_auto_hscroll() && mode == AutoHscrollMode::CurrentLine,
                column_width,
                body_px,
                frame.effective_window_system().is_none(),
                snapshot,
            )
        };
        let (
            buffer_id,
            point_lisp,
            point_at_eol,
            cur_hscroll,
            min_hscroll,
            hscrolling_current_line,
            column_width,
            body_px,
            is_tty,
            snapshot,
        ) = gathered;
        let Some(snapshot) = snapshot else {
            continue;
        };
        // GNU reads `w->cursor` from the desired matrix it just built
        // (xdisp.c:16639, 16745): vpos selects the row, and `cursor.x` is the
        // cursor's x measured from the text area's left edge, line-number
        // field included. A window whose cursor has no row is skipped
        // (`w->cursor.vpos < 0`).
        //
        // A point past a truncated row's right edge is seated by GNU's
        // `set_cursor_from_row` at that row's truncation column. The TTY
        // layout's logical cursor is not reliable there (it publishes x=0 or
        // no cursor at all), so a point in the row's truncated tail takes the
        // row edge; every other point uses the published cursor.
        let tail_row = snapshot.rows.iter().find(|row| {
            crate::window::WindowDisplaySnapshot::pos_in_truncated_tail(row, point_lisp)
        });
        let (cursor_x, row) = if let Some(row) = tail_row {
            (WindowX::new(row.end_x), row)
        } else {
            let Some(cursor) = snapshot.logical_cursor else {
                continue;
            };
            let Some(row) = snapshot.rows.iter().find(|row| row.row == cursor.row) else {
                continue;
            };
            (WindowX::new(cursor.x), row)
        };
        let gutter_px = if snapshot.line_number_pixel_width > 0 {
            snapshot.line_number_pixel_width
        } else {
            snapshot.line_number_cols.saturating_mul(column_width.px())
        };
        let truncated_right = row.truncated_end_buffer_pos.is_some();
        let truncated_left = row.leading_skip == crate::window::DisplayRowLeadingSkip::Hscroll;
        // GNU's `x_offset` is the width of the leading line-number glyphs, and
        // on a TTY frame it excludes the left truncation glyph (xdisp.c:16665-
        // 16699). `it.current_x` in STEP 7 is the cursor's LINE x: the matrix
        // cursor x plus the columns the hscroll hides, with the line-number
        // field counted (GNU 31.1: hscroll 148 for a 300-column line in a
        // 160-column window with a 4-column line-number field, versus 144
        // without it).
        let x_offset = (gutter_px
            - if is_tty && truncated_left {
                column_width.px()
            } else {
                0
            })
        .max(0);
        let trigger = AutoHscrollTrigger {
            cursor_x,
            body_px,
            gutter_px: x_offset,
            h_margin_px: h_margin_cols.saturating_mul(column_width.px()),
            cur_hscroll,
            min_hscroll,
            truncated_right,
            truncated_left,
            line_truncated: cur_hscroll != 0 || truncated_right,
            hscrolling_current_line,
        };
        if !auto_hscroll_triggered(&trigger) {
            continue;
        }
        // GNU STEP 7 walks the row with `last_visible_x = DISP_INFINITY`
        // (xdisp.c:16790-16824): `it.current_x` is point's x on the whole
        // line, not the desired matrix's clamped cursor x. When the inert
        // TextExtent walk cannot answer this cycle (`Unavailable`,
        // `LayoutBusy`, `Failed`), skip the commit: GNU never derives the
        // amount from the matrix cursor, and the next redisplay retries.
        let Some(walk) = infinite_line_x(ctx, frame_id, win_id, buffer_id, point_lisp) else {
            continue;
        };
        let decision = compute_auto_hscroll_with_walk(
            &trigger,
            Some(walk),
            column_width,
            point_at_eol,
            step_kind,
        );
        let Some(new_hscroll) = decision else {
            continue;
        };
        let wrote = if let Some(frame) = ctx.frame_manager_mut().get_mut(frame_id)
            && let Some(Window::Leaf { hscroll, .. }) = frame.find_window_mut(win_id)
        {
            tracing::debug!(
                "auto-hscroll: win={:?} cursor_x={} point_x={} body_px={} {} -> {}",
                win_id,
                cursor_x.px(),
                walk.px(),
                body_px,
                *hscroll,
                new_hscroll,
            );
            *hscroll = new_hscroll.max(0) as usize;
            true
        } else {
            false
        };
        if wrote {
            // GNU xdisp.c:16872-16881: changing hscroll raises the BUFFER's
            // prevent-redisplay-optimizations flag before the desired
            // matrices are cleared, so the retry rebuilds instead of reusing
            // a matrix produced under the old hscroll.
            ctx.gnu_mark_buffer_prevent_redisplay_optimizations(buffer_id);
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

/// GNU STEP 7's `it.current_x`: point's x on its display line laid out to an
/// INFINITE width.
///
/// The desired matrix clamps a cursor past the right edge to the row's
/// truncation column, so `w->cursor.x` cannot answer STEP 7 for a long line
/// (GNU 31.1: a 1,200,320-column line ending at hscroll 0 reports cursor x
/// 156 but scrolls to 1,199,920). GNU re-walks the row with
/// `last_visible_x = DISP_INFINITY` (src/xdisp.c:16790-16824); the inert
/// `TextExtent` projection is that walk, with no window or presentation
/// change.
fn infinite_line_x(
    ctx: &mut Context,
    frame_id: FrameId,
    window_id: WindowId,
    buffer_id: neovm_edit::buffer::BufferId,
    point: neovm_edit::buffer::LispCharPos1,
) -> Option<LineX> {
    // GNU's iterator accumulates `continuation_lines_width` across the rows of
    // a wrapped line, so `it.current_x` is measured from the LOGICAL line
    // start, not from the cursor row's start.
    let line_start = {
        let buffer = ctx.edit.buffers.get(buffer_id)?;
        let mut byte = buffer.lisp_pos_to_emacs_byte_pos(point);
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
    if point <= line_start {
        return Some(LineX::new(0));
    }
    let outcome = ctx
        .query_window_layout_scope(
            frame_id,
            window_id,
            WindowLayoutQueryScope::TextExtent {
                buffer: buffer_id,
                start: line_start,
                end: point,
                width: None,
                height: std::num::NonZeroUsize::new(1),
            },
        )
        .ok()?;
    match outcome {
        WindowLayoutQueryOutcome::Ready(query) => query
            .into_geometry()?
            .rows
            .first()
            .map(|row| LineX::new(row.end_x)),
        WindowLayoutQueryOutcome::Unavailable
        | WindowLayoutQueryOutcome::LayoutBusy
        | WindowLayoutQueryOutcome::Failed(_) => None,
    }
}

#[cfg(test)]
#[path = "tests/hscroll_test.rs"]
mod tests;
