use super::*;

/// GNU reaches a `vertical-motion` goal column at `first_x + to_x`
/// (`src/indent.c:2540`), `first_x` being `it.first_visible_x` (`:2321`), i.e.
/// the hscroll.  The scanner in `indent.rs` counts columns from the LINE start,
/// so the window-relative goal has to be moved into that space.
///
/// The table is GNU Emacs 31.0.90's own, 80x24 pty, `truncate-lines' t, a line
/// starting at 202 (`scripts/l216-hscroll-origin-probe.el`, PARTA): at hscroll
/// 5 the goals 0 / 10 / 40 / 79 answer 207 / 217 / 247 / 286, every one
/// `202 + hscroll + goal`.
#[test]
fn a_goal_column_is_window_relative_and_the_walk_is_line_relative() {
    let unscrolled = ScreenLineExtent {
        first_visible_col: 0,
        last_visible_col: 79,
    };
    let scrolled = ScreenLineExtent {
        first_visible_col: 5,
        last_visible_col: 84,
    };
    // A terminal cell is one pixel, so the measured GNU column table is the
    // same table in pixels.
    let cell = FrameColumnWidth::new(1);
    let goal = |col: f64| cell.goal_x(col).expect("in range");
    for col in [0.0, 10.0, 40.0, 79.0] {
        assert_eq!(
            unscrolled.goal_px_in_line_space(goal(col), cell).px(),
            col as i64
        );
        assert_eq!(
            scrolled.goal_px_in_line_space(goal(col), cell).px(),
            col as i64 + 5
        );
    }
    // GNU clamps a negative COLS to the row start, not to a negative column.
    assert_eq!(scrolled.goal_px_in_line_space(goal(-3.0), cell).px(), 5);
    // The edge is the OTHER term and is not the goal's business: a goal past
    // it stays past it, and the walk clamps.
    assert_eq!(scrolled.goal_px_in_line_space(goal(200.0), cell).px(), 205);
    // On a GUI frame the hscroll origin is `first_visible_x` in PIXELS
    // (src/xdisp.c:3500-3501), never a column count folded back into the goal.
    let gui_cell = FrameColumnWidth::new(24);
    // Column 10 on a 24-pixel grid is a 240-pixel goal.
    let gui_goal = gui_cell.goal_x(10.0).expect("in range");
    assert_eq!(
        scrolled.goal_px_in_line_space(gui_goal, gui_cell).px(),
        5 * 24 + 240
    );
}

/// `window_column_x` (src/indent.c:2176-2186) keeps the column fraction until
/// its single `+ 0.5` rounding, and only the rounded pixel value reaches the
/// walk. The table is GNU 31.1 at frame-char-width 24: a row ending at
/// `200 + 24 = 224` pixels answers the row end for goals 9.3333, 9.5 and 9.9,
/// and stays one glyph left for 9.0 and 9.1.
#[test]
fn goal_x_is_pixels_with_one_rounding_not_a_truncated_column() {
    let w = FrameColumnWidth::new(24);
    let px = |col: f64| w.goal_x(col).expect("in range").px();
    assert_eq!(px(9.0), 216);
    assert_eq!(px(9.1), 218); // 9.1*24+0.5 = 218.9 -> 218
    assert_eq!(px(9.3333), 224); // 224.4992 -> 224
    assert_eq!(px(9.5), 228);
    assert_eq!(px(9.9), 238); // 238.1 -> 238
    // A TTY cell is 1 px: 9.9 rounds to 10, not 9.
    let tty = FrameColumnWidth::new(1);
    assert_eq!(tty.goal_x(9.9).unwrap().px(), 10);
    assert_eq!(tty.goal_x(9.5).unwrap().px(), 10);
    assert_eq!(tty.goal_x(9.4).unwrap().px(), 9);
    // Outside the C int range GNU signals args-out-of-range.
    assert_eq!(w.goal_x(f64::NAN), None);
    assert_eq!(w.goal_x(1e12), None);
}

/// GNU's WORD_WRAP goal backtrack lives in `move_it_in_display_line`
/// (`src/xdisp.c:10859-10888`), the CALLER of the walk, and applies only to a
/// row the walk left by continuation.  Measured, GNU Emacs 31.0.90, 80x24 pty,
/// one 300-character line of `x' with no wrap opportunity in it
/// (`tmp/l216/wrapgoal-gnu-cold.txt`): goal 80 answers 80 with `word-wrap' nil
/// and 79 with it t, while goal 79 answers 80 under both.
#[test]
fn only_word_wrap_backs_a_goal_off_the_row_edge() {
    assert!(LineWrap::Truncate.goal_stops_at_row_edge());
    assert!(LineWrap::WindowWrap.goal_stops_at_row_edge());
    assert!(!LineWrap::WordWrap.goal_stops_at_row_edge());
}

#[cfg(test)]
#[path = "gdm_columns.rs"]
mod gdm_columns;

#[cfg(test)]
#[path = "compute_motion_scan.rs"]
mod compute_motion_scan;
