//! Unit tests for the pure auto-hscroll computation
//! (`super::compute_auto_hscroll`).
//!
//! These are the fast iteration loop for issue #140.  Each case is the column
//! form of a GNU `hscroll_window_tree` scenario; the headline case is the
//! oracle-verified `C-e` on a 300-column line in a 160-column window with the
//! default `hscroll-step` of 0, which GNU resolves to `window-hscroll` = 220.

use super::*;

/// Convenience builder for the pure decision tests: one-pixel cells, no
/// gutter, `point_col`/`text_cols`/`h_margin` in columns. The trigger flags
/// reproduce the column form's right-edge approximation.
fn centered(point_col: i64, text_cols: i64, h_margin: i64, cur_hscroll: i64) -> AutoHscrollInput {
    let right_edge = text_cols - h_margin;
    let screen_col = point_col - cur_hscroll;
    AutoHscrollInput {
        trigger: AutoHscrollTrigger {
            cursor_x: WindowX::new(screen_col),
            body_px: text_cols,
            gutter_px: 0,
            h_margin_px: h_margin,
            cur_hscroll,
            min_hscroll: 0,
            truncated_right: screen_col >= right_edge,
            truncated_left: point_col >= right_edge,
            // GNU's default `auto-hscroll-mode' is t, not `current-line', so
            // `hscl' is false in every scenario that does not say otherwise.
            hscrolling_current_line: false,
            line_truncated: true,
        },
        point_x: LineX::new(point_col),
        column_width: FrameColumnWidth::new(1),
        point_at_eol: false,
        step: HscrollStep::Center,
    }
}

/// Convenience builder for the end-of-line (`C-e`) case: GNU targets
/// `text_cols - 4` instead of the center.
fn at_eol(point_col: i64, text_cols: i64, h_margin: i64, cur_hscroll: i64) -> AutoHscrollInput {
    let mut input = centered(point_col, text_cols, h_margin, cur_hscroll);
    input.point_at_eol = true;
    input
}

// -------------------------------------------------------------------------
// The issue #140 headline case.
// -------------------------------------------------------------------------

#[test]
fn ce_on_long_line_targets_window_right_end_oracle_144() {
    // C-e puts point at end of line, so GNU uses the `text_cols - 4` target,
    // NOT the center. Live GNU on a 300-col line / 160-col window: cursor lands
    // at screen col 156, window-hscroll = 300 - (160 - 4) = 144.
    let input = at_eol(300, 160, 5, 0);
    assert_eq!(compute_auto_hscroll(&input), Some(144));
}

#[test]
fn ce_already_scrolled_to_eol_target_no_change() {
    // If we are already at the EOL target, no further change.
    let input = at_eol(300, 160, 5, 144);
    assert_eq!(compute_auto_hscroll(&input), None);
}

#[test]
fn mid_line_centers_point_220() {
    // The same column but NOT at end of line (point in the middle of a longer
    // line) uses the center target: 300 - 160/2 = 220.
    let input = centered(300, 160, 5, 0);
    assert_eq!(compute_auto_hscroll(&input), Some(220));
}

// -------------------------------------------------------------------------
// Point already visible -> no scroll.
// -------------------------------------------------------------------------

#[test]
fn point_visible_unscrolled_no_change() {
    // Short line, point at column 40 in a 160-col window, not hscrolled.
    // Point is well within the window (40 < 160 - 5), so no trigger fires.
    let input = centered(40, 160, 5, 0);
    assert_eq!(compute_auto_hscroll(&input), None);
}

#[test]
fn point_just_inside_right_margin_no_trigger() {
    // screen_col = 154, right_edge = 160 - 5 = 155. 154 < 155 -> not in margin.
    let input = centered(154, 160, 5, 0);
    assert_eq!(compute_auto_hscroll(&input), None);
}

#[test]
fn point_exactly_at_right_margin_triggers() {
    // screen_col = 155 == right_edge -> triggers (>= comparison).
    // new = 155 - 80 = 75.
    let input = centered(155, 160, 5, 0);
    assert_eq!(compute_auto_hscroll(&input), Some(75));
}

// -------------------------------------------------------------------------
// Short-line reset (case C): hscrolled, then point fits unscrolled.
// -------------------------------------------------------------------------

#[test]
fn reset_onto_short_line_back_to_zero() {
    // Window is hscrolled to 220 but point is now at column 10 (short line):
    // 10 < 155 fits unscrolled, and cur_hscroll(220) != min_hscroll(0).
    // Centering target: 10 - 80 = -70 -> max(0) = 0.
    let input = centered(10, 160, 5, 220);
    assert_eq!(compute_auto_hscroll(&input), Some(0));
}

#[test]
fn reset_respects_min_hscroll_lower_bound() {
    // Same short line but min_hscroll = 30: never go below it.
    let mut input = centered(10, 160, 5, 220);
    input.trigger.min_hscroll = 30;
    assert_eq!(compute_auto_hscroll(&input), Some(30));
}

#[test]
fn eol_target_respects_min_hscroll_floor() {
    // FOLLOW-UP A: when scroll-left set a min_hscroll higher than the natural
    // EOL target, the floor wins. C-e on a 300-col line / 160-col window would
    // compute 300 - 156 = 144, but min_hscroll = 200 floors it to 200.
    let mut input = at_eol(300, 160, 5, 0);
    input.trigger.min_hscroll = 200;
    assert_eq!(compute_auto_hscroll(&input), Some(200));
}

/// GNU arms case (C) only through `hscl` (`hscrolling_current_line_p`,
/// src/xdisp.c:16644 and :3074), i.e. only under `auto-hscroll-mode' =
/// `current-line'.  Under the default `t' a window whose point sits to the
/// RIGHT of its hscroll -- so cases (A) and (B) both stay quiet -- must keep the
/// hscroll it was explicitly given.  This is the shape `set-window-hscroll'
/// leaves behind, and without the `hscl` guard the next redisplay pass reset it
/// to 0.
#[test]
fn explicit_hscroll_survives_when_only_current_line_mode_would_reset() {
    // A 40-column window, point at column 9, window hscrolled to 2: point is
    // on screen (screen col 7) and nowhere near either margin.
    let input = centered(9, 40, 0, 2);
    assert_eq!(compute_auto_hscroll(&input), None);
}

/// The same scenario with `auto-hscroll-mode' = `current-line' does reset,
/// which is the behaviour case (C) exists to provide.
#[test]
fn current_line_mode_resets_the_same_short_line() {
    let mut input = centered(9, 40, 0, 2);
    input.trigger.hscrolling_current_line = true;
    assert_eq!(compute_auto_hscroll(&input), Some(0));
}

#[test]
fn at_min_hscroll_short_line_no_change() {
    // Already at min_hscroll and point fits -> case C does not fire
    // (cur_hscroll == min_hscroll), and point is left of the right edge so the
    // right-margin case does not fire either.
    let input = centered(10, 160, 5, 0);
    assert_eq!(compute_auto_hscroll(&input), None);
}

// -------------------------------------------------------------------------
// Left-margin scroll-back (case A).
// -------------------------------------------------------------------------

#[test]
fn left_margin_scrolls_back() {
    // Hscrolled to 220, point moved left to column 222: screen_col = 2 <=
    // h_margin(5) -> case A. Point still well past column 80, so centering
    // pulls hscroll back to 222 - 80 = 142.
    let input = centered(222, 160, 5, 220);
    assert_eq!(compute_auto_hscroll(&input), Some(142));
}

#[test]
fn left_margin_not_triggered_when_not_hscrolled() {
    // cur_hscroll == 0 disables case A even though screen_col <= h_margin.
    // And point fits unscrolled so nothing else fires.
    let input = centered(3, 160, 5, 0);
    assert_eq!(compute_auto_hscroll(&input), None);
}

// -------------------------------------------------------------------------
// Wrapped lines never auto-hscroll.
// -------------------------------------------------------------------------

#[test]
fn wrapped_line_never_scrolls() {
    let mut input = centered(300, 160, 5, 0);
    input.trigger.line_truncated = false;
    assert_eq!(compute_auto_hscroll(&input), None);
}

// -------------------------------------------------------------------------
// Integer hscroll-step = N.
// -------------------------------------------------------------------------

#[test]
fn integer_step_right_margin_leaves_slack() {
    // hscroll-step = 10. Right-margin case (point at col 300, screen_col 300 >=
    // 155). wanted = text_cols - N - h_margin = 160 - 10 - 5 = 145.
    // new = 300 - 145 = 155.
    let mut input = centered(300, 160, 5, 0);
    input.step = HscrollStep::Columns(10);
    assert_eq!(compute_auto_hscroll(&input), Some(155));
}

#[test]
fn integer_step_left_margin_case() {
    // hscroll-step = 10, hscrolled to 220, point at col 222 (left margin).
    // Not the right-margin branch -> wanted = N + h_margin = 10 + 5 = 15.
    // new = 222 - 15 = 207.
    let mut input = centered(222, 160, 5, 220);
    input.step = HscrollStep::Columns(10);
    assert_eq!(compute_auto_hscroll(&input), Some(207));
}

// -------------------------------------------------------------------------
// Float (relative) hscroll-step.
// -------------------------------------------------------------------------

#[test]
fn fraction_step_right_margin() {
    // hscroll-step = 0.25 (fraction). Right-margin case.
    // wanted = text_cols * (1 - 0.25) - h_margin = 160 * 0.75 - 5 = 120 - 5 = 115.
    // new = 300 - 115 = 185.
    let mut input = centered(300, 160, 5, 0);
    input.step = HscrollStep::Fraction(0.25);
    assert_eq!(compute_auto_hscroll(&input), Some(185));
}

// -------------------------------------------------------------------------
// hscroll-step decode (STEP 0).
// -------------------------------------------------------------------------

#[test]
fn decode_default_zero_is_center() {
    assert_eq!(
        HscrollStep::decode(Some(&Value::fixnum(0))),
        HscrollStep::Center
    );
}

#[test]
fn decode_positive_integer_is_columns() {
    assert_eq!(
        HscrollStep::decode(Some(&Value::fixnum(7))),
        HscrollStep::Columns(7)
    );
}

#[test]
fn decode_negative_integer_is_center() {
    assert_eq!(
        HscrollStep::decode(Some(&Value::fixnum(-3))),
        HscrollStep::Center
    );
}

#[test]
fn decode_positive_float_is_fraction() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        HscrollStep::decode(Some(&Value::make_float(0.3))),
        HscrollStep::Fraction(0.3)
    );
}

#[test]
fn decode_negative_float_is_center() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        HscrollStep::decode(Some(&Value::make_float(-0.3))),
        HscrollStep::Center
    );
}

#[test]
fn decode_nil_is_center() {
    assert_eq!(HscrollStep::decode(Some(&Value::NIL)), HscrollStep::Center);
    assert_eq!(HscrollStep::decode(None), HscrollStep::Center);
}

// -------------------------------------------------------------------------
// h_margin clamping interaction (margin pushes the right edge inward).
// -------------------------------------------------------------------------

#[test]
fn larger_margin_triggers_earlier() {
    // h_margin = 20: right_edge = 140. Point at col 145 (screen_col 145 >= 140)
    // triggers; new = 145 - 80 = 65.
    let input = centered(145, 160, 20, 0);
    assert_eq!(compute_auto_hscroll(&input), Some(65));
}

// -------------------------------------------------------------------------
// The post-layout decision reads the produced rows in pixels.
// -------------------------------------------------------------------------

use crate::window::{
    DisplayFrameTestExt, DisplayPointRole, DisplayPointSnapshot, DisplayRowLeadingSkip,
};
use neovm_edit::buffer::LispCharPos1;

/// A visible frame whose selected window shows the current buffer.
fn post_layout_context() -> (Context, crate::window::FrameId, crate::window::WindowId) {
    let mut ctx = crate::test_utils::xdisp_test_upper_layer_helpers::interactive_context(|| {
        neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime())
    });
    let buffer_id = ctx
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = ctx
        .frame_manager_mut()
        .create_frame("hscroll-post-layout", 800, 480, buffer_id);
    let window_id = ctx
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    ctx.edit
        .buffers
        .get_mut(buffer_id)
        .expect("buffer")
        .insert("aa b\nccccd\n");
    (ctx, frame_id, window_id)
}

/// Publish the rows a redisplay would have produced for the selected window.
fn publish_rows(
    ctx: &mut Context,
    frame_id: crate::window::FrameId,
    window_id: crate::window::WindowId,
    points: Vec<DisplayPointSnapshot>,
    row: crate::window::DisplayRowSnapshot,
    cursor: (i64, i64),
) {
    // GNU reads `w->cursor` from the desired matrix; production snapshots
    // always publish it for a window whose cursor has a row.
    let snapshot = crate::window::WindowDisplaySnapshot {
        window_id,
        rows: vec![row],
        points,
        logical_cursor: Some(crate::window::WindowCursorPos {
            x: cursor.0,
            y: 0,
            row: 0,
            col: cursor.1,
        }),
        ..Default::default()
    };
    ctx.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .commit_redisplay_cache_for_test(vec![snapshot]);
}

fn point(pos: i64, x: i64) -> DisplayPointSnapshot {
    DisplayPointSnapshot {
        role: DisplayPointRole::Glyph,
        buffer_pos: LispCharPos1::new(pos),
        x,
        y: 0,
        width: 10,
        height: 16,
        row: 0,
        col: pos - 1,
    }
}

/// Move point in the current buffer to 1-based Lisp char position `lisp`.
///
/// `core::goto-char` belongs to the eval upper layer, which the display unit
/// runtime does not link; the buffer's own move is the layer this decision
/// reads anyway.
fn set_point(ctx: &mut Context, lisp: i64) {
    let buffer_id = ctx
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    ctx.edit
        .buffers
        .goto_buffer_emacs_byte_pos(
            buffer_id,
            neovm_edit::buffer::EmacsBytePos::new((lisp - 1) as usize),
        )
        .expect("goto point");
}

fn set_hscroll(
    ctx: &mut Context,
    frame_id: crate::window::FrameId,
    window_id: crate::window::WindowId,
    hscroll: usize,
) {
    if let Some(crate::window::Window::Leaf { hscroll: slot, .. }) = ctx
        .frame_manager_mut()
        .get_mut(frame_id)
        .and_then(|frame| frame.find_window_mut(window_id))
    {
        *slot = hscroll;
    }
}

fn window_hscroll(
    ctx: &Context,
    frame_id: crate::window::FrameId,
    window_id: crate::window::WindowId,
) -> usize {
    match ctx
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.find_window(window_id))
    {
        Some(crate::window::Window::Leaf { hscroll, .. }) => *hscroll,
        _ => 0,
    }
}

/// H1: an explicit hscroll whose point sits far from the left margin is kept.
///
/// The produced row puts point's end at window x = 100 px (the line-end cell
/// after a display stretch, with hscroll 2). GNU compares that PIXEL x against
/// `hscroll-margin * FRAME_COLUMN_WIDTH` (5 * 10 = 50 px); a logical-column
/// comparison (`current-column` 4 - hscroll 2 = 2) would wrongly put point
/// inside the 5-column margin and reset the window to 0.
#[test]
fn post_layout_decision_keeps_hscroll_when_point_is_far_from_the_margin() {
    let (mut ctx, frame_id, window_id) = post_layout_context();
    ctx.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .char_width = 10.0;
    set_hscroll(&mut ctx, frame_id, window_id, 2);
    set_point(&mut ctx, 5);
    let mut row = crate::window::DisplayRowSnapshot {
        row: 0,
        start_buffer_pos: Some(LispCharPos1::new(1)),
        end_buffer_pos: Some(LispCharPos1::new(5)),
        end_x: 100,
        leading_skip: DisplayRowLeadingSkip::Hscroll,
        scrolled_start: None,
        ..Default::default()
    };
    row.start_x = 0;
    publish_rows(
        &mut ctx,
        frame_id,
        window_id,
        vec![
            point(1, -20),
            point(2, -10),
            point(3, -9),
            point(4, -1),
            point(5, 100),
        ],
        row,
        (100, 4),
    );
    let changed = update_auto_hscroll_after_layout(&mut ctx, frame_id);
    assert!(!changed);
    assert_eq!(window_hscroll(&ctx, frame_id, window_id), 2);
}

/// The classic `C-e` shape: a right-truncated row whose cursor sits in the
/// right margin scrolls by `(point_x - wanted_x) / FRAME_COLUMN_WIDTH`.
#[test]
fn post_layout_decision_scrolls_a_right_margin_cursor() {
    let (mut ctx, frame_id, window_id) = post_layout_context();
    ctx.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .char_width = 10.0;
    set_point(&mut ctx, 3);
    // Body 800 px, margin 5 cells = 50 px, so 780 is inside the right margin.
    let mut row = crate::window::DisplayRowSnapshot {
        row: 0,
        start_buffer_pos: Some(LispCharPos1::new(1)),
        end_buffer_pos: Some(LispCharPos1::new(3)),
        truncated_end_buffer_pos: Some(LispCharPos1::new(60)),
        end_x: 780,
        ..Default::default()
    };
    row.start_x = 0;
    publish_rows(
        &mut ctx,
        frame_id,
        window_id,
        vec![point(1, 0), point(3, 780)],
        row,
        (780, 2),
    );
    // GNU STEP 7 re-walks the line to an infinite width; the inert
    // `TextExtent` query answers with point's line x (780 px), not the
    // matrix cursor's clamped 780. Without this walk the pass must skip the
    // commit (`layout_busy_walk_keeps_hscroll_until_the_next_redisplay`).
    let line_end = crate::window::WindowDisplaySnapshot {
        rows: vec![crate::window::DisplayRowSnapshot {
            row: 0,
            start_buffer_pos: Some(LispCharPos1::new(1)),
            end_buffer_pos: Some(LispCharPos1::new(60)),
            end_x: 780,
            ..Default::default()
        }],
        ..Default::default()
    };
    ctx.install_window_layout_query(move |_eval, _frame, _window, _scope| {
        crate::window::WindowLayoutQueryOutcome::Ready(crate::window::WindowLayoutQuery::new(
            LispCharPos1::new(60),
            Some(line_end.clone()),
        ))
    })
    .expect("install the STEP 7 walk");
    let changed = update_auto_hscroll_after_layout(&mut ctx, frame_id);
    assert!(changed);
    // Center target = body/2 = 400 px; (780 - 400) / 10 = 38 columns.
    assert_eq!(window_hscroll(&ctx, frame_id, window_id), 38);
}

/// A wrapped row (no right truncation, no hscroll) never auto-scrolls.
#[test]
fn post_layout_decision_ignores_a_wrapped_row() {
    let (mut ctx, frame_id, window_id) = post_layout_context();
    ctx.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .char_width = 10.0;
    set_point(&mut ctx, 5);
    let mut row = crate::window::DisplayRowSnapshot {
        row: 0,
        start_buffer_pos: Some(LispCharPos1::new(1)),
        end_buffer_pos: Some(LispCharPos1::new(5)),
        end_x: 40,
        ..Default::default()
    };
    row.start_x = 0;
    publish_rows(
        &mut ctx,
        frame_id,
        window_id,
        vec![point(1, 0), point(5, 40)],
        row,
        (40, 4),
    );
    assert!(!update_auto_hscroll_after_layout(&mut ctx, frame_id));
    assert_eq!(window_hscroll(&ctx, frame_id, window_id), 0);
}

/// GNU STEP 7 always walks the line. A frontend whose inert `TextExtent`
/// query cannot answer this cycle (`LayoutBusy`, `Unavailable`, `Failed`)
/// must keep the window's hscroll and retry on the next redisplay instead of
/// committing an amount derived from the clamped matrix cursor x.
#[test]
fn layout_busy_walk_keeps_hscroll_until_the_next_redisplay() {
    let input = at_eol(300, 160, 5, 0);
    assert!(auto_hscroll_triggered(&input.trigger));
    // The walk produces GNU's 300 - (160 - 4) = 144 columns.
    assert_eq!(
        compute_auto_hscroll_with_walk(
            &input.trigger,
            Some(input.point_x),
            input.column_width,
            input.point_at_eol,
            input.step,
        ),
        Some(144)
    );
    // LayoutBusy/Unavailable/Failed => no measured line x => no commit.
    assert_eq!(
        compute_auto_hscroll_with_walk(
            &input.trigger,
            None,
            input.column_width,
            input.point_at_eol,
            input.step,
        ),
        None
    );
}
