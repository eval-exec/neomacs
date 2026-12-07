//! Point leaving the bottom of a window whose lines wrap, with the default
//! `scroll-conservatively` 0. GNU `redisplay_window` goes to `recenter:`,
//! which moves back from point by DISPLAY rows (`move_it_vertically_backward`,
//! src/xdisp.c:21128-21223): point lands in the middle of the window after one
//! `try_window`, and the following motions stay on screen.

use super::*;
use crate::engine::viewport_retry_depth_probe as probe;

/// Text rows of `window` in the last published snapshot.
fn text_rows(
    eval: &Context,
    frame: neovm_core::window::FrameId,
    window: neovm_core::window::WindowId,
) -> Vec<neovm_core::window::DisplayRowSnapshot> {
    eval.frame_manager()
        .get(frame)
        .unwrap()
        .redisplay_snapshot(window)
        .unwrap()
        .rows
        .iter()
        .filter(|row| row.start_buffer_pos.is_some())
        .cloned()
        .collect()
}

/// Row index of a point that sits at the start of a logical line.
fn row_starting_at(rows: &[neovm_core::window::DisplayRowSnapshot], point: i64) -> Option<usize> {
    rows.iter()
        .position(|row| row.start_buffer_pos.map(LispCharPos1::as_i64) == Some(point))
}

fn window_start(
    eval: &Context,
    frame: neovm_core::window::FrameId,
    window: neovm_core::window::WindowId,
) -> i64 {
    match eval
        .frame_manager()
        .get(frame)
        .unwrap()
        .find_window(window)
        .unwrap()
    {
        neovm_core::window::Window::Leaf { window_start, .. } => window_start.as_i64(),
        _ => unreachable!("selected window is a leaf"),
    }
}

/// Characters per text row, measured from the first (continued) row.
fn row_columns(rows: &[neovm_core::window::DisplayRowSnapshot]) -> i64 {
    let row = &rows[0];
    row.end_buffer_pos.unwrap().as_i64() - row.start_buffer_pos.unwrap().as_i64()
}

#[test]
fn recentering_below_wrapped_lines_takes_one_walk_and_centres_point() {
    const LINE_CHARS: usize = 520;
    let line = format!("{}\n", "x".repeat(LINE_CHARS));
    let (mut eval, frame, _buffer, window) = incr_editing_frame(&line.repeat(200), 640, 400);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame);
    let rows = text_rows(&eval, frame, window);
    let window_rows = rows.len();
    let rows_per_line = LINE_CHARS.div_ceil(row_columns(&rows) as usize);
    assert!(
        rows_per_line >= 3 && window_rows >= 12,
        "fixture must wrap every line over several rows: {window_rows} rows, {rows_per_line} rows per line"
    );

    // A motion that stays on screen: the cost of a frame with no scroll.
    eval.eval_str("(goto-char (point-min)) (forward-line 1)")
        .unwrap();
    probe::reset();
    engine.layout_frame_rust(&mut eval, frame);
    let still_attempts = probe::attempts();

    // Point at the start of the first logical line that begins below the
    // last visible row.
    let line_len = line.len() as i64;
    let last_visible = rows.last().unwrap().end_buffer_pos.unwrap().as_i64();
    let point = ((last_visible - 1) / line_len + 1) * line_len + 1;
    eval.eval_str(&format!("(goto-char {point})")).unwrap();
    probe::reset();
    engine.layout_frame_rust(&mut eval, frame);
    let scroll_attempts = probe::attempts();

    let rows = text_rows(&eval, frame, window);
    let point_row = row_starting_at(&rows, point).unwrap_or_else(|| {
        panic!(
            "point {point} must be visible after redisplay; window-start {}",
            window_start(&eval, frame, window)
        )
    });
    assert!(
        scroll_attempts <= still_attempts + 1,
        "recentering must lay the window out at most once more than a frame \
         without scrolling: {scroll_attempts} walks vs {still_attempts} \
         (point on row {point_row} of {window_rows}, {rows_per_line} rows per line)"
    );
    assert!(
        point_row.abs_diff(window_rows / 2) <= 1,
        "recenter puts point half the window's DISPLAY rows down: row {point_row} of {window_rows}"
    );
}

#[test]
fn forward_line_through_wrapped_lines_recenters_by_display_rows() {
    const STEPS: usize = 200;
    let (mut eval, frame, buffer, window) = incr_editing_frame("x\n", 800, 1000);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame);
    // Size the lines to wrap over exactly three rows of this window.
    eval.eval_str(&format!(
        "(progn (erase-buffer) (insert (make-string {} ?x) \"\\n\") (goto-char (point-min)))",
        8 * 1024
    ))
    .unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    let columns = row_columns(&text_rows(&eval, frame, window));
    let line_chars = 2 * columns + columns / 2;
    eval.eval_str(&format!(
        "(let ((lines {}))
           (erase-buffer)
           (while (> lines 0)
             (insert (make-string {line_chars} ?x) \"\\n\")
             (setq lines (1- lines)))
           (goto-char (point-min)))",
        STEPS * 2
    ))
    .unwrap();
    scroll_window_to(&mut eval, frame, window, buffer, 1, 0);
    engine.layout_frame_rust(&mut eval, frame);
    let window_rows = text_rows(&eval, frame, window).len() as i64;
    assert!(
        window_rows >= 40,
        "fixture needs a tall window: {window_rows} rows"
    );

    let mut start = window_start(&eval, frame, window);
    let mut changes = 0usize;
    for step in 0..STEPS {
        eval.eval_str("(forward-line 1)").unwrap();
        engine.layout_frame_rust(&mut eval, frame);
        let point = eval.eval_str("(point)").unwrap().as_fixnum().unwrap();
        assert!(
            row_starting_at(&text_rows(&eval, frame, window), point).is_some(),
            "step {step}: point {point} must be visible"
        );
        let now = window_start(&eval, frame, window);
        if now != start {
            changes += 1;
            start = now;
        }
    }
    // Model of a display-row recenter (GNU `recenter:`): point lands on row
    // rows/2; each step moves it three rows, so it leaves the window again
    // after `steps_per_recenter` motions.
    let steps_per_recenter = ((window_rows - 1 - window_rows / 2) / 3 + 1) as usize;
    let model_changes = STEPS.div_ceil(steps_per_recenter);
    assert!(
        changes <= model_changes + 2,
        "{STEPS} forward-line steps changed window-start {changes} times; \
         recentering by display rows does it about {model_changes} times \
         ({window_rows} rows, 3 rows per line)"
    );
}

#[test]
fn forward_line_through_two_row_wrapped_lines_recenters_by_display_rows() {
    // Two-row wrapped lines in an odd-height window (such as 57 rows in a
    // 200x60 terminal) are the critical regression case for a speculative
    // buffer-line recenter: `line_start_above(point, H/2)` advances past the
    // old window start (e.g., line 30 - 28 = line 2 > line 1), so accepting
    // any advancing buffer-line start places point on the bottom row and
    // rescrolls on every subsequent `forward-line`.
    const STEPS: usize = 200;
    // 944px frame height -> 57 text rows (odd, matching a 200x60 terminal).
    let (mut eval, frame, buffer, window) = incr_editing_frame("x\n", 800, 944);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame);
    eval.eval_str(&format!(
        "(progn (erase-buffer) (insert (make-string {} ?x) \"\\n\") (goto-char (point-min)))",
        8 * 1024
    ))
    .unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    let columns = row_columns(&text_rows(&eval, frame, window));
    let line_chars = columns + columns / 2;
    eval.eval_str(&format!(
        "(let ((lines {}))
           (erase-buffer)
           (while (> lines 0)
             (insert (make-string {line_chars} ?x) \"\\n\")
             (setq lines (1- lines)))
           (goto-char (point-min)))",
        STEPS * 2
    ))
    .unwrap();
    scroll_window_to(&mut eval, frame, window, buffer, 1, 0);
    engine.layout_frame_rust(&mut eval, frame);
    let window_rows = text_rows(&eval, frame, window).len() as i64;
    assert!(
        window_rows >= 41 && window_rows % 2 == 1,
        "fixture needs a tall odd-row window: {window_rows} rows"
    );

    let mut start = window_start(&eval, frame, window);
    let mut changes = 0usize;
    for step in 0..STEPS {
        eval.eval_str("(forward-line 1)").unwrap();
        engine.layout_frame_rust(&mut eval, frame);
        let point = eval.eval_str("(point)").unwrap().as_fixnum().unwrap();
        assert!(
            row_starting_at(&text_rows(&eval, frame, window), point).is_some(),
            "step {step}: point {point} must be visible"
        );
        let now = window_start(&eval, frame, window);
        if now != start {
            changes += 1;
            start = now;
        }
    }
    let steps_per_recenter = ((window_rows - 1 - window_rows / 2) / 2 + 1) as usize;
    let model_changes = STEPS.div_ceil(steps_per_recenter);
    assert!(
        changes <= model_changes + 2,
        "{STEPS} forward-line steps through 2-row wrapped lines changed \
         window-start {changes} times; GNU display-row recentering does it \
         about {model_changes} times ({window_rows} rows, 2 rows per line)"
    );
}

#[test]
fn recentering_below_unwrapped_lines_takes_one_walk_and_centres_point() {
    // Short lines: counting buffer lines is exact, so the retry needs no
    // display motion and the window is still laid out once more at most.
    let (mut eval, frame, _buffer, window) = incr_editing_frame(&"x\n".repeat(400), 640, 400);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame);
    let rows = text_rows(&eval, frame, window);
    let window_rows = rows.len();
    assert!(
        window_rows >= 12,
        "fixture needs a tall window: {window_rows} rows"
    );

    eval.eval_str("(goto-char (point-min)) (forward-line 1)")
        .unwrap();
    probe::reset();
    engine.layout_frame_rust(&mut eval, frame);
    let still_attempts = probe::attempts();

    let last_visible = rows.last().unwrap().end_buffer_pos.unwrap().as_i64();
    // The start of the first line below the last visible row (2-char lines).
    let point = ((last_visible - 1) / 2 + 1) * 2 + 1;
    eval.eval_str(&format!("(goto-char {point})")).unwrap();
    probe::reset();
    engine.layout_frame_rust(&mut eval, frame);
    let scroll_attempts = probe::attempts();

    let rows = text_rows(&eval, frame, window);
    let point_row = row_starting_at(&rows, point).unwrap_or_else(|| {
        panic!(
            "point {point} must be visible after redisplay; window-start {}",
            window_start(&eval, frame, window)
        )
    });
    assert!(
        scroll_attempts <= still_attempts + 1,
        "{scroll_attempts} walks vs {still_attempts} (point on row {point_row} of {window_rows})"
    );
    assert!(
        point_row.abs_diff(window_rows / 2) <= 1,
        "recenter puts point half the window down: row {point_row} of {window_rows}"
    );
}

#[test]
fn forced_start_above_wrapped_lines_moves_point_into_the_window() {
    // GNU `redisplay_window`'s force_start branch keeps a start set with
    // `set-window-start` and moves POINT into the window instead.
    const LINE_CHARS: usize = 520;
    let line = format!("{}\n", "x".repeat(LINE_CHARS));
    let (mut eval, frame, _buffer, window) = incr_editing_frame(&line.repeat(200), 640, 400);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame);
    let rows = text_rows(&eval, frame, window);
    let line_len = line.len() as i64;
    let last_visible = rows.last().unwrap().end_buffer_pos.unwrap().as_i64();
    // The start of the first logical line below the last visible row.
    let below = ((last_visible - 1) / line_len + 1) * line_len + 1;

    eval.eval_str(&format!("(goto-char {below}) (set-window-start nil 1)"))
        .unwrap();
    engine.layout_frame_rust(&mut eval, frame);

    let start = window_start(&eval, frame, window);
    let point = eval.eval_str("(point)").unwrap().as_fixnum().unwrap();
    let rows = text_rows(&eval, frame, window);
    let first = rows.first().unwrap().start_buffer_pos.unwrap().as_i64();
    let end = rows.last().unwrap().end_buffer_pos.unwrap().as_i64();
    assert_eq!(start, 1, "a forced window start is kept");
    // Point moves back to the end of the last text row
    // (`forced_start_point_target`), not further.
    assert!(
        (first..=end).contains(&point),
        "point moves back to the window {first}..={end}: point {point}, was {below}"
    );
}

#[test]
fn recentering_counts_leading_before_string_rows_as_display_rows() {
    // Rows produced only by a before-string at the window start occupy
    // screen space but offer no buffer position past the start. GNU
    // `recenter:` moves back from point by display height
    // (`move_it_vertically_backward`, src/xdisp.c:21219), so those rows
    // count like any other row.
    const STRING_ROWS: usize = 7;
    let (mut eval, frame, _buffer, window) = incr_editing_frame(&"x\n".repeat(400), 640, 400);
    eval.eval_str(&format!(
        "(progn (setq scroll-margin 3)
                (overlay-put (make-overlay 1 2) 'before-string {:?}))",
        "s\n".repeat(STRING_ROWS)
    ))
    .unwrap();
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame);
    let all_rows = |eval: &Context| {
        eval.frame_manager()
            .get(frame)
            .unwrap()
            .redisplay_snapshot(window)
            .unwrap()
            .rows
            .clone()
    };
    let rows = all_rows(&eval);
    let string_rows = rows
        .iter()
        .take_while(|row| {
            row.end_source == neovm_core::window::DisplayRowEndSource::OverlayBeforeString
        })
        .count();
    let window_rows = rows
        .iter()
        .filter(|row| row.start_buffer_pos.is_some())
        .count();
    assert!(
        string_rows == STRING_ROWS && window_rows >= 2 * STRING_ROWS,
        "fixture needs {STRING_ROWS} string rows above the first buffer line: \
         {string_rows} string rows of {window_rows}"
    );

    // Point inside the bottom scroll margin, on a row that was laid out.
    let point = rows[window_rows - 2].start_buffer_pos.unwrap().as_i64();
    assert!(
        point > 1,
        "point must sit on a buffer row, not a string row"
    );
    eval.eval_str(&format!("(goto-char {point})")).unwrap();
    engine.layout_frame_rust(&mut eval, frame);

    let rows = all_rows(&eval);
    let point_row = row_starting_at(&rows, point).unwrap_or_else(|| {
        panic!(
            "point {point} must be visible after redisplay; window-start {}",
            window_start(&eval, frame, window)
        )
    });
    assert!(
        point_row.abs_diff(window_rows / 2) <= 1,
        "recenter puts point half the window's DISPLAY rows down, string rows \
         included: row {point_row} of {window_rows}, window-start {}",
        window_start(&eval, frame, window)
    );
}

#[test]
fn forced_start_scroll_down_off_bottom_moves_point_to_middle_row_start_21151() {
    // Mirrors GNU `redisplay_window`'s `force_start` branch
    // (`src/xdisp.c:20774-20873`): when a forced start (e.g. `scroll-down`
    // followed by `next-line` pushing point to `window-end`, which is also
    // eligible for the Phase 2 pure-scroll replay!) leaves point off-screen,
    // redisplay MUST keep the forced window start and move point to
    // `MATRIX_ROW_START_CHARPOS(row)` where `MATRIX_ROW_BOTTOM_Y(row) >=
    // window_box_height / 2` — NOT leave point off-screen via Phase 2 scroll
    // replay and NOT clamp to `visible_end - 1`.
    let mut text = String::new();
    for i in 0..200usize {
        text.push_str(&format!("line-{i:03}-abcdefghijklmnopqrstuvwxyz\n"));
    }
    let (mut eval, frame, _buffer, window) = incr_editing_frame(&text, 640, 400);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame);

    let initial_rows = text_rows(&eval, frame, window);
    let visible_count = initial_rows.len();
    assert!(
        visible_count >= 10,
        "need >= 10 visible rows, got {visible_count}"
    );
    let line_len = "line-000-abcdefghijklmnopqrstuvwxyz\n".len() as i64;
    let start_line_80 = 80 * line_len + 1;
    let start_line_60 = 60 * line_len + 1;

    // 1. Lay out at line 80 so Phase 2 pure-scroll replay has a retained
    //    viewport starting at line 80.
    eval.eval_str(&format!(
        "(progn (goto-char {start_line_80}) (set-window-start nil {start_line_80}))"
    ))
    .unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    assert_eq!(window_start(&eval, frame, window), start_line_80);

    // 2. Simulate `scroll-down` moving window-start up by a partial screenful
    //    (e.g. 20 lines -> line 60, leaving bottom rows reusable by Phase 2
    //    scroll replay!) while `next-line` pushes point onto `window-end`
    //    (first char of the row just past the last visible row).
    let off_bottom = (60 + visible_count as i64) * line_len + 1;
    eval.eval_str(&format!(
        "(progn (set-window-start nil {start_line_60}) (goto-char {off_bottom}))"
    ))
    .unwrap();
    engine.layout_frame_rust(&mut eval, frame);

    let after_start = window_start(&eval, frame, window);
    let after_point = eval.eval_str("(point)").unwrap().as_fixnum().unwrap();
    let rows = text_rows(&eval, frame, window);
    let text_top = rows.first().unwrap().y;
    let text_bottom = rows.last().unwrap().y + rows.last().unwrap().height;
    let half_height = (text_bottom - text_top) / 2;
    let expected_mid_row = rows
        .iter()
        .find(|row| row.y + row.height >= half_height)
        .unwrap_or_else(|| rows.last().unwrap());
    let expected_mid_start = expected_mid_row.start_buffer_pos.unwrap().as_i64();

    assert_eq!(
        after_start, start_line_60,
        "forced window-start must be preserved when point moves off-bottom"
    );
    assert_eq!(
        after_point, expected_mid_start,
        "forced-start off-bottom point must move to middle visible row start (GNU xdisp.c:20803, 20866-20872), not {after_point}"
    );

    // 3. With a header-line (`text_area_top > 0`), GNU's `MATRIX_ROW_BOTTOM_Y`
    //    already includes header-line height while `window_box_height` excludes
    //    it (`src/xdisp.c:3522-3523, 20803, 20867`), so point lands one
    //    header-height higher than a text-relative origin would compute.
    eval.eval_str("(setq header-line-format \"h\")").unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    let hdr_rows = text_rows(&eval, frame, window);
    let hdr_top = hdr_rows.first().unwrap().y;
    assert!(
        hdr_top > 0,
        "header-line must shift row.y > 0, got {hdr_top}"
    );
    eval.eval_str(&format!(
        "(progn (set-window-start nil {start_line_60}) (goto-char {off_bottom}))"
    ))
    .unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    let hdr_after_point = eval.eval_str("(point)").unwrap().as_fixnum().unwrap();
    let hdr_rows = text_rows(&eval, frame, window);
    let hdr_bottom = hdr_rows.last().unwrap().y + hdr_rows.last().unwrap().height;
    let hdr_half = (hdr_bottom - hdr_top) / 2;
    let expected_hdr_row = hdr_rows
        .iter()
        .find(|row| row.y + row.height >= hdr_half)
        .unwrap_or_else(|| hdr_rows.last().unwrap());
    let expected_hdr_start = expected_hdr_row.start_buffer_pos.unwrap().as_i64();
    assert_eq!(
        hdr_after_point, expected_hdr_start,
        "header-line force_start must compare window-relative row bottom against box_height/2"
    );
    assert!(
        hdr_after_point < after_point,
        "header-line must shift force_start point up vs no-header-line: hdr={hdr_after_point} no_hdr={after_point}"
    );

    // 4. `scroll-margin = 3` with point inside the top margin under
    //    `force_start` must drop `force_start` and recenter (GNU
    //    `src/xdisp.c:20837-20842`).
    let line_61 = 61 * line_len + 1;
    eval.eval_str(&format!(
        "(progn (setq header-line-format nil) (setq scroll-margin 3) \
                (set-window-start nil {start_line_60}) (goto-char {line_61}))"
    ))
    .unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    let margin_start = window_start(&eval, frame, window);
    let margin_point = eval.eval_str("(point)").unwrap().as_fixnum().unwrap();
    assert_eq!(
        margin_point, line_61,
        "point stays at line 61 when recentering out of top scroll-margin"
    );
    assert!(
        margin_start < start_line_60,
        "force_start with point inside top scroll-margin must drop force_start and scroll up: {margin_start} vs {start_line_60}"
    );
}

#[test]
fn forced_start_point_clamp_single_pass_vs_dirty_retry() {
    // GH #914 RC1 (GNU `src/xdisp.c:20862-20904`):
    // When `force_start` moves point to the middle visible row because point
    // fell outside the laid-out viewport:
    // 1. Plain buffer with non-dirtying `pre-redisplay-function`: completes in
    //    ONE `layout_window_rust` pass, placing both logical and physical
    //    cursors on the clamped row and updating chrome (`header-line-format`
    //    `:eval`) with the new `(point)`.
    // 2. `pre-redisplay-function` dirtying the buffer/window: runs with
    //    `(list window)` observing the clamped `(point)` and triggers a 2nd
    //    layout pass so the edit is rendered.
    // 3. `display-line-numbers = 'relative`: triggers a 2nd layout pass so
    //    relative line numbers reflect the clamped point row.
    let mut text = String::new();
    for i in 0..200usize {
        text.push_str(&format!("line-{i:03}-abcdefghijklmnopqrstuvwxyz\n"));
    }
    let (mut eval, frame, _buffer, window) = incr_editing_frame(&text, 640, 400);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame);

    let initial_rows = text_rows(&eval, frame, window);
    let visible_count = initial_rows.len();
    assert!(visible_count >= 10);
    let line_len = "line-000-abcdefghijklmnopqrstuvwxyz\n".len() as i64;
    let start_line_60 = 60 * line_len + 1;
    let off_bottom = (60 + visible_count as i64 + 2) * line_len + 1;

    // 1. Plain buffer + header-line `:eval` reading `(point)`: single pass!
    // Establish the header-line once first so its chrome height is reserved.
    eval.eval_str("(setq header-line-format '(:eval (format \"PT=%d\" (point))))")
        .unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    eval.eval_str(&format!(
        "(progn
           (setq rc1-hook-calls nil)
           (setq pre-redisplay-function
                 (lambda (wins)
                   (setq rc1-hook-calls (cons (list wins (point)) rc1-hook-calls))))
           (set-window-start nil {start_line_60})
           (goto-char {off_bottom}))"
    ))
    .unwrap();
    engine.layout_frame_rust(&mut eval, frame);

    let attempts_plain = engine.last_frame_window_layout_attempts(window);
    assert_eq!(
        attempts_plain, 1,
        "plain force_start point clamp must complete in 1 layout pass (GNU xdisp.c:20862-20904), got {attempts_plain}"
    );
    let clamped_point = eval.eval_str("(point)").unwrap().as_fixnum().unwrap();
    assert!(
        clamped_point >= start_line_60 && clamped_point < off_bottom,
        "point must clamp inside visible viewport, got {clamped_point}"
    );
    let hook_saw_point = eval
        .eval_str("(car (cdr (car rc1-hook-calls)))")
        .unwrap()
        .as_fixnum()
        .unwrap();
    assert_eq!(
        hook_saw_point, clamped_point,
        "pre-redisplay-function must run after force_start clamp with clamped (point)"
    );
    let phys_cursor = engine
        .last_frame_display_state
        .as_ref()
        .and_then(|s| s.phys_cursor.as_ref())
        .expect("phys_cursor must be placed on clamped row");
    assert_eq!(
        phys_cursor.charpos as i64 + 1,
        clamped_point,
        "phys_cursor charpos must match clamped point"
    );
    // Header line must reflect the NEW clamped point, not the old off-bottom point.
    let header_text: String = engine
        .last_frame_display_state
        .as_ref()
        .and_then(|s| {
            s.window_matrices
                .iter()
                .find(|m| m.window_id.get() as u64 == window.0)
        })
        .and_then(|m| {
            m.matrix
                .rows
                .iter()
                .find(|r| r.role == neomacs_display_protocol::GlyphRowRole::HeaderLine)
        })
        .map(|row| {
            row.glyphs
                .iter()
                .flatten()
                .filter_map(|g| match g.glyph_type {
                    neomacs_display_protocol::GlyphType::Char { ch } => Some(ch),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    assert!(
        header_text.contains(&format!("PT={clamped_point}")),
        "header-line :eval must see clamped point PT={clamped_point}, got {header_text:?}"
    );

    // 2. `pre-redisplay-function` dirtying the buffer MUST trigger a 2nd pass!
    eval.eval_str("(setq header-line-format nil pre-redisplay-function nil)")
        .unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    let start_line_40 = 40 * line_len + 1;
    let off_bottom_2 = (40 + visible_count as i64 + 2) * line_len + 1;
    eval.eval_str(&format!(
        "(progn
           (setq rc1-dirty-ran nil)
           (setq pre-redisplay-function
                 (lambda (_wins)
                   (if (null rc1-dirty-ran)
                       (progn
                         (setq rc1-dirty-ran t)
                         (save-excursion
                           (insert \"MARK:\"))))))
           (set-window-start nil {start_line_40})
           (goto-char {off_bottom_2}))"
    ))
    .unwrap();
    engine.layout_frame_rust(&mut eval, frame);

    let attempts_dirty = engine.last_frame_window_layout_attempts(window);
    assert_eq!(
        attempts_dirty, 2,
        "dirtying pre-redisplay-function must trigger a 2nd pass, got {attempts_dirty}"
    );
    let clamped_row_text: String = engine
        .last_frame_display_state
        .as_ref()
        .and_then(|s| {
            s.window_matrices
                .iter()
                .find(|m| m.window_id.get() as u64 == window.0)
        })
        .map(|m| {
            m.matrix
                .rows
                .iter()
                .map(|row| {
                    row.glyphs
                        .iter()
                        .flatten()
                        .filter_map(|g| match g.glyph_type {
                            neomacs_display_protocol::GlyphType::Char { ch } => Some(ch),
                            _ => None,
                        })
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    assert!(
        clamped_row_text.contains("MARK:"),
        "2nd pass after dirtying pre-redisplay-function must render inserted MARK:"
    );

    // 3. `display-line-numbers = 'relative` MUST trigger a 2nd pass!
    let start_line_20 = 20 * line_len + 1;
    let off_bottom_3 = (20 + visible_count as i64 + 2) * line_len + 1;
    eval.eval_str(&format!(
        "(progn
           (setq pre-redisplay-function nil)
           (setq display-line-numbers 'relative)
           (set-window-start nil {start_line_20})
           (goto-char {off_bottom_3}))"
    ))
    .unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    let attempts_rel = engine.last_frame_window_layout_attempts(window);
    assert_eq!(
        attempts_rel, 2,
        "display-line-numbers = 'relative must trigger a 2nd pass on force_start clamp, got {attempts_rel}"
    );
}
