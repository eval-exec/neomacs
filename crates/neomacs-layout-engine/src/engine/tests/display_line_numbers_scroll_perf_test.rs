//! Benchmarks and regression tests for `display-line-numbers-mode` fast paths
//! on ordinary buffers during pixel/line scrolling and coordinate queries.

use super::*;
use std::time::Instant;

fn build_ordinary_1500_line_source_buffer() -> (String, Vec<usize>) {
    let mut text = String::with_capacity(1500 * 72);
    let mut line_starts = Vec::with_capacity(1501);
    let mut char_pos = 1usize;
    for i in 0..1500 {
        line_starts.push(char_pos);
        let line = format!(
            "fn process_item_{i:04}(input: &str, count: usize) -> usize {{ input.len() + count + {i} }}\n"
        );
        char_pos += line.chars().count();
        text.push_str(&line);
    }
    line_starts.push(char_pos);
    (text, line_starts)
}

fn measure_ordinary_buffer_case(dln_value: &str) {
    let (text, line_starts) = build_ordinary_1500_line_source_buffer();
    let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    realize_test_gui_frame(&mut eval, frame_id);

    let start_line = 1200usize;
    let start_pos = line_starts[start_line];
    let mid_pos = line_starts[start_line + 10];
    let end_pos = line_starts[start_line + 25];
    eval.eval_str(&format!(
        "(progn (make-local-variable 'display-line-numbers) (setq display-line-numbers {dln_value}) (set-window-start (selected-window) {start_pos}) (goto-char {mid_pos}))"
    ))
    .expect("setup buffer");

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);

    // 1. Unshifted Viewport query (as used by `posn-at-x-y`)
    let iters = 30;
    let mut viewport_reused = 0usize;
    let t0 = Instant::now();
    for _ in 0..iters {
        let _ = engine
            .query_window_layout(
                &mut eval,
                frame_id,
                win_id,
                neovm_core::window::WindowLayoutQueryScope::Viewport,
            )
            .expect("viewport query");
        if engine.query_body_cache_state == QueryBodyCacheState::Reused {
            viewport_reused += 1;
        }
    }
    let viewport_us = t0.elapsed().as_secs_f64() * 1e6 / iters as f64;

    // 2. TextExtentGeometry query on visible range with vscroll=7 (pixel-scroll state)
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 7.0, true, true)
        .expect("set vscroll 7");
    engine.layout_frame_rust(&mut eval, frame_id);
    let mut extent_reused = 0usize;
    let t0 = Instant::now();
    for _ in 0..iters {
        let _ = engine
            .query_window_layout(
                &mut eval,
                frame_id,
                win_id,
                neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                    buffer: buf_id,
                    start: neovm_core::buffer::LispCharPos1::new(start_pos as i64),
                    end: neovm_core::buffer::LispCharPos1::new(end_pos as i64),
                    width: None,
                    height: None,
                },
            )
            .expect("text extent query");
        if engine.query_body_cache_state == QueryBodyCacheState::Reused {
            extent_reused += 1;
        }
    }
    let extent_us = t0.elapsed().as_secs_f64() * 1e6 / iters as f64;

    // 3. Shifted Position query after forward set-window-start (as used by `pos-visible-in-window-p` during scroll)
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 0.0, true, true)
        .expect("reset vscroll");
    engine.layout_frame_rust(&mut eval, frame_id);
    let mut shifted_pos_reused = 0usize;
    let t0 = Instant::now();
    for i in 0..iters {
        let shifted_start = line_starts[start_line + 1 + (i % 5)];
        let target_pos = line_starts[start_line + 30];
        eval.eval_str(&format!(
            "(set-window-start (selected-window) {shifted_start})"
        ))
        .expect("set window start");
        let _ = engine
            .query_window_layout(
                &mut eval,
                frame_id,
                win_id,
                neovm_core::window::WindowLayoutQueryScope::Position {
                    target: neovm_core::buffer::LispCharPos1::new(target_pos as i64),
                },
            )
            .expect("shifted position query");
        if engine.query_body_cache_state == QueryBodyCacheState::Reused {
            shifted_pos_reused += 1;
        }
    }
    let shifted_pos_us = t0.elapsed().as_secs_f64() * 1e6 / iters as f64;

    // 4. Pixel-scroll redisplay (vscroll change + layout_frame_rust)
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 0.0, true, true)
        .expect("reset vscroll");
    engine.layout_frame_rust(&mut eval, frame_id);
    let mut scroll_wins = 0usize;
    let mut full_wins = 0usize;
    let t0 = Instant::now();
    for i in 0..iters {
        let vs = ((i % 10) + 1) as f64;
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, vs, true, true)
            .expect("set vscroll");
        engine.layout_frame_rust(&mut eval, frame_id);
        let stats = engine.last_layout_stats();
        scroll_wins += stats.scroll_windows;
        full_wins += stats.full_windows;
    }
    let vscroll_redisplay_us = t0.elapsed().as_secs_f64() * 1e6 / iters as f64;

    eprintln!(
        "display-line-numbers={dln_value:>3} | Viewport: {viewport_us:7.1}us (reused {viewport_reused}/{iters}) | TextExtent: {extent_us:7.1}us (reused {extent_reused}/{iters}) | ShiftedPos: {shifted_pos_us:7.1}us (reused {shifted_pos_reused}/{iters}) | VscrollRedisplay: {vscroll_redisplay_us:7.1}us (scroll={scroll_wins}, full={full_wins})"
    );
}

#[test]
#[ignore = "manual benchmark comparing ordinary buffer with display-line-numbers nil vs t"]
fn ordinary_buffer_display_line_numbers_scroll_bench() {
    measure_ordinary_buffer_case("nil");
    measure_ordinary_buffer_case("t");
}

#[test]
fn display_line_numbers_viewport_and_text_extent_reuse_matches_canonical() {
    let (text, line_starts) = build_ordinary_1500_line_source_buffer();
    let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    realize_test_gui_frame(&mut eval, frame_id);

    let start_pos = line_starts[1200];
    let mid_pos = line_starts[1210];
    let end_pos = line_starts[1225];
    eval.eval_str(&format!(
        "(progn (make-local-variable 'display-line-numbers) (setq display-line-numbers t) (set-window-start (selected-window) {start_pos}) (goto-char {mid_pos}))"
    ))
    .expect("setup buffer");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);

    // 1. Unshifted Viewport query (`posn-at-x-y`) reuses published snapshot and matches canonical.
    let warm_vp = warm
        .query_window_layout(
            &mut eval,
            frame_id,
            win_id,
            neovm_core::window::WindowLayoutQueryScope::Viewport,
        )
        .expect("warm viewport");
    assert_eq!(warm.query_body_cache_state, QueryBodyCacheState::Reused);

    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    let cold_vp = cold
        .query_window_layout(
            &mut eval,
            frame_id,
            win_id,
            neovm_core::window::WindowLayoutQueryScope::Viewport,
        )
        .expect("cold viewport");
    assert_eq!(cold.query_body_cache_state, QueryBodyCacheState::Produced);
    assert_eq!(warm_vp.end(), cold_vp.end());
    let warm_vp_snap = warm_vp.geometry().expect("warm vp snapshot");
    let cold_vp_snap = cold_vp.geometry().expect("cold vp snapshot");
    let warm_vp_body: Vec<_> = warm_vp_snap
        .rows
        .iter()
        .filter(|r| r.start_buffer_pos.is_some())
        .collect();
    let cold_vp_body: Vec<_> = cold_vp_snap
        .rows
        .iter()
        .filter(|r| r.start_buffer_pos.is_some())
        .collect();
    assert_eq!(warm_vp_body, cold_vp_body);
    assert_eq!(warm_vp_snap.line_number_cols, cold_vp_snap.line_number_cols);
    assert_eq!(
        warm_vp_snap.line_number_pixel_width,
        cold_vp_snap.line_number_pixel_width
    );

    // 2. TextExtentGeometry query at non-zero vscroll reuses published rows and matches canonical.
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 7.0, true, true)
        .expect("set vscroll 7");
    warm.layout_frame_rust(&mut eval, frame_id);

    // Line-aligned `end_pos` (preceded by '\n') must reuse published rows and match canonical.
    let extent_scope = neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
        buffer: buf_id,
        start: neovm_core::buffer::LispCharPos1::new(start_pos as i64),
        end: neovm_core::buffer::LispCharPos1::new(end_pos as i64),
        width: None,
        height: None,
    };
    let warm_ext = warm
        .query_window_layout(&mut eval, frame_id, win_id, extent_scope)
        .expect("warm text extent");
    assert_eq!(warm.query_body_cache_state, QueryBodyCacheState::Reused);

    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    let cold_ext = cold
        .query_window_layout(&mut eval, frame_id, win_id, extent_scope)
        .expect("cold text extent");
    assert_eq!(cold.query_body_cache_state, QueryBodyCacheState::Produced);
    assert_eq!(warm_ext.end(), cold_ext.end());
    let warm_ext_snap = warm_ext.geometry().expect("warm ext snapshot");
    let cold_ext_snap = cold_ext.geometry().expect("cold ext snapshot");
    assert_eq!(warm_ext_snap.rows, cold_ext_snap.rows);
    assert_eq!(
        warm_ext_snap.line_number_cols,
        cold_ext_snap.line_number_cols
    );
    assert_eq!(
        warm_ext_snap.line_number_pixel_width,
        cold_ext_snap.line_number_pixel_width
    );
}

#[test]
fn display_line_numbers_shifted_position_and_vscroll_replay_match_canonical() {
    let (text, line_starts) = build_ordinary_1500_line_source_buffer();
    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    realize_test_gui_frame(&mut eval, frame_id);

    let start_pos = line_starts[1200];
    let target_pos = line_starts[1220];
    eval.eval_str(&format!(
        "(progn (make-local-variable 'display-line-numbers) (setq display-line-numbers t) (set-window-start (selected-window) {start_pos}) (goto-char {target_pos}))"
    ))
    .expect("setup buffer");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);

    // 1. Pure vscroll shifted Position query (`pos-visible-in-window-p`) reuses retained snapshot.
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 6.0, true, true)
        .expect("set vscroll 6");
    let pos_scope = neovm_core::window::WindowLayoutQueryScope::Position {
        target: neovm_core::buffer::LispCharPos1::new(target_pos as i64),
    };
    let warm_pos = warm
        .query_window_layout(&mut eval, frame_id, win_id, pos_scope)
        .expect("warm shifted pos (vscroll)");
    assert_eq!(warm.query_body_cache_state, QueryBodyCacheState::Reused);

    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    let cold_pos = cold
        .query_window_layout(&mut eval, frame_id, win_id, pos_scope)
        .expect("cold shifted pos (vscroll)");
    assert_eq!(cold.query_body_cache_state, QueryBodyCacheState::Produced);
    let warm_pt = warm_pos
        .geometry()
        .expect("warm pos snap")
        .point_for_buffer_pos(neovm_core::buffer::LispCharPos1::new(target_pos as i64))
        .expect("warm target point");
    let cold_pt = cold_pos
        .geometry()
        .expect("cold pos snap")
        .point_for_buffer_pos(neovm_core::buffer::LispCharPos1::new(target_pos as i64))
        .expect("cold target point");
    assert_eq!(warm_pt.x, cold_pt.x);
    assert_eq!(warm_pt.y, cold_pt.y);
    assert_eq!(warm_pt.col, cold_pt.col);
    assert_eq!(warm_pt.row, cold_pt.row);

    // 2. Forward set-window-start shifted Position query (within 4-digit invariant) reuses retained snapshot.
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 0.0, true, true)
        .expect("reset vscroll");
    eval.eval_str(&format!(
        "(set-window-start (selected-window) {})",
        line_starts[1203]
    ))
    .expect("forward window-start");
    let warm_fwd = warm
        .query_window_layout(&mut eval, frame_id, win_id, pos_scope)
        .expect("warm shifted pos (forward)");
    assert_eq!(warm.query_body_cache_state, QueryBodyCacheState::Reused);

    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    let cold_fwd = cold
        .query_window_layout(&mut eval, frame_id, win_id, pos_scope)
        .expect("cold shifted pos (forward)");
    let warm_fwd_pt = warm_fwd
        .geometry()
        .expect("warm fwd snap")
        .point_for_buffer_pos(neovm_core::buffer::LispCharPos1::new(target_pos as i64))
        .expect("warm fwd target point");
    let cold_fwd_pt = cold_fwd
        .geometry()
        .expect("cold fwd snap")
        .point_for_buffer_pos(neovm_core::buffer::LispCharPos1::new(target_pos as i64))
        .expect("cold fwd target point");
    assert_eq!(warm_fwd_pt.x, cold_fwd_pt.x);
    assert_eq!(warm_fwd_pt.y, cold_fwd_pt.y);
    assert_eq!(warm_fwd_pt.col, cold_fwd_pt.col);
    assert_eq!(warm_fwd_pt.row, cold_fwd_pt.row);

    // 3. Pixel-scroll redisplay (vscroll 0 -> 7 -> 2) hits scroll_replay (0 full layouts)
    //    and produces identical rows + line_number_pixel_width to a fresh full layout.
    eval.eval_str(&format!("(set-window-start (selected-window) {start_pos})"))
        .expect("restore window-start");
    warm.layout_frame_rust(&mut eval, frame_id);

    for vscroll in [7.0, 2.0] {
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, vscroll, true, true)
            .expect("set vscroll");
        warm.layout_frame_rust(&mut eval, frame_id);
        let stats = warm.last_layout_stats();
        assert_eq!(
            stats.scroll_windows, 1,
            "vscroll={vscroll} must hit scroll_replay"
        );
        assert_eq!(
            stats.full_windows, 0,
            "vscroll={vscroll} must not fall back to full layout"
        );
        let warm_snap = eval
            .frame_manager()
            .get(frame_id)
            .and_then(|f| f.redisplay_snapshot(win_id))
            .expect("warm redisplay snapshot")
            .clone();

        let mut cold = crate::font::metrics::test_catalog::layout_engine();
        cold.layout_frame_rust(&mut eval, frame_id);
        let cold_snap = eval
            .frame_manager()
            .get(frame_id)
            .and_then(|f| f.redisplay_snapshot(win_id))
            .expect("cold redisplay snapshot")
            .clone();

        assert_eq!(warm_snap.rows, cold_snap.rows, "vscroll={vscroll} rows");
        assert_eq!(
            warm_snap.line_number_cols, cold_snap.line_number_cols,
            "vscroll={vscroll} line_number_cols"
        );
        assert_eq!(
            warm_snap.line_number_pixel_width, cold_snap.line_number_pixel_width,
            "vscroll={vscroll} line_number_pixel_width"
        );
    }
}

#[test]
fn display_line_numbers_fast_paths_fail_closed_when_point_moves_or_width_grows() {
    // 105 lines: window_start at line 1..50 has 2-digit max_lnum (< 100),
    // scrolling forward past line 60 pushes max_lnum >= 100 (3 digits).
    let mut text = String::new();
    let mut line_starts = Vec::new();
    let mut pos = 1usize;
    for i in 0..105 {
        line_starts.push(pos);
        let line = format!("line {i:03} content\n");
        pos += line.chars().count();
        text.push_str(&line);
    }
    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 800, 400);
    realize_test_gui_frame(&mut eval, frame_id);
    eval.eval_str(&format!(
        "(progn (make-local-variable 'display-line-numbers) (setq display-line-numbers t) (set-window-start (selected-window) {}) (goto-char {}))",
        line_starts[0], line_starts[10]
    ))
    .expect("setup");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);

    // Forward shift when buffer has 105 lines (>= 10^2) must fail closed on shifted Position.
    eval.eval_str(&format!(
        "(set-window-start (selected-window) {})",
        line_starts[2]
    ))
    .expect("shift window-start");
    let _ = warm
        .query_window_layout(
            &mut eval,
            frame_id,
            win_id,
            neovm_core::window::WindowLayoutQueryScope::Position {
                target: neovm_core::buffer::LispCharPos1::new(line_starts[10] as i64),
            },
        )
        .expect("shifted pos");
    assert_eq!(warm.query_body_cache_state, QueryBodyCacheState::Produced);

    // Moving point during vscroll with display-line-numbers enabled must fail closed on scroll_replay.
    eval.eval_str(&format!(
        "(set-window-start (selected-window) {})",
        line_starts[0]
    ))
    .expect("restore");
    warm.layout_frame_rust(&mut eval, frame_id);
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 5.0, true, true)
        .expect("vscroll 5");
    eval.eval_str(&format!("(goto-char {})", line_starts[12]))
        .expect("move point");
    warm.layout_frame_rust(&mut eval, frame_id);
    let stats = warm.last_layout_stats();
    assert_eq!(stats.scroll_windows, 0);
    assert_eq!(stats.full_windows, 1);
}

#[test]
fn display_line_numbers_cursor_only_replay_preserves_line_number_pixel_width() {
    let (text, line_starts) = build_ordinary_1500_line_source_buffer();
    let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    realize_test_gui_frame(&mut eval, frame_id);

    let start_pos = line_starts[1200];
    let mid_pos = line_starts[1210];
    let end_pos = line_starts[1225];
    eval.eval_str(&format!(
        "(progn (make-local-variable 'display-line-numbers) (setq display-line-numbers t) (set-window-start (selected-window) {start_pos}) (goto-char {mid_pos}))"
    ))
    .expect("setup buffer");

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);
    let initial_snap = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.redisplay_snapshot(win_id))
        .expect("initial snapshot")
        .clone();
    assert!(initial_snap.line_number_cols > 0);
    assert!(initial_snap.line_number_pixel_width > 0);

    // Move point horizontally within the same line: triggers `CursorOnlyReplay`
    // (line numbers are unchanged when staying on the same line in absolute mode,
    // or unchanged point on a re-layout). Re-layout at unchanged point must
    // hit `CursorOnlyReplay` (or unchanged replay) and preserve
    // `line_number_pixel_width`.
    eval.eval_str(&format!("(goto-char {})", mid_pos + 3))
        .expect("move point within same line");
    engine.layout_frame_rust(&mut eval, frame_id);
    assert_eq!(
        engine.last_layout_stats().cursor_only_windows,
        1,
        "same-line point motion in absolute mode must take CursorOnlyReplay"
    );
    let after_cursor_snap = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.redisplay_snapshot(win_id))
        .expect("after cursor-only snapshot")
        .clone();
    assert_eq!(
        after_cursor_snap.line_number_pixel_width, initial_snap.line_number_pixel_width,
        "CursorOnlyReplay must preserve realized line_number_pixel_width"
    );
    assert_eq!(
        after_cursor_snap.line_number_cols,
        initial_snap.line_number_cols
    );

    // Subsequent TextExtentGeometry must still reuse the retained rows and match canonical.
    let extent_scope = neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
        buffer: buf_id,
        start: neovm_core::buffer::LispCharPos1::new(start_pos as i64),
        end: neovm_core::buffer::LispCharPos1::new(end_pos as i64),
        width: None,
        height: None,
    };
    let warm_ext = engine
        .query_window_layout(&mut eval, frame_id, win_id, extent_scope)
        .expect("warm extent after cursor-only");
    assert_eq!(engine.query_body_cache_state, QueryBodyCacheState::Reused);
    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    let cold_ext = cold
        .query_window_layout(&mut eval, frame_id, win_id, extent_scope)
        .expect("cold extent");
    assert_eq!(
        warm_ext.geometry().expect("warm snap").rows,
        cold_ext.geometry().expect("cold snap").rows
    );
}

#[test]
fn display_line_numbers_narrow_window_min_width_unbounded_text_extent_matches_canonical() {
    let text = "abc\ndef\nghi\njkl\n";
    // Narrow frame (~15 cols) where `display-line-numbers-width = 20` is clamped
    // during full frame layout (`canonical_columns - 7`), but unclamped during
    // unbounded `TextExtentGeometry { width: None }`.
    let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(text, 140, 200);
    realize_test_gui_frame(&mut eval, frame_id);
    eval.eval_str(
        "(progn (make-local-variable 'display-line-numbers) (setq display-line-numbers t) (make-local-variable 'display-line-numbers-width) (setq display-line-numbers-width 20) (goto-char 1))",
    )
    .expect("setup narrow window");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);

    let extent_scope = neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
        buffer: buf_id,
        start: neovm_core::buffer::LispCharPos1::new(1),
        end: neovm_core::buffer::LispCharPos1::new(9),
        width: None,
        height: None,
    };
    let warm_ext = warm
        .query_window_layout(&mut eval, frame_id, win_id, extent_scope)
        .expect("warm narrow extent");
    assert_eq!(
        warm.query_body_cache_state,
        QueryBodyCacheState::Produced,
        "TextExtentGeometry with width: None and display-line-numbers-width set must fail closed"
    );

    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    let cold_ext = cold
        .query_window_layout(&mut eval, frame_id, win_id, extent_scope)
        .expect("cold narrow extent");
    let warm_snap = warm_ext.geometry().expect("warm snap");
    let cold_snap = cold_ext.geometry().expect("cold snap");
    assert_eq!(warm_snap.rows, cold_snap.rows);
    assert_eq!(warm_snap.line_number_cols, cold_snap.line_number_cols);
    assert_eq!(
        warm_snap.line_number_pixel_width,
        cold_snap.line_number_pixel_width
    );
}

#[test]
fn issue_1312_forward_scroll_replay_with_hidden_cr_and_relative_line_numbers_matches_cold() {
    // Reproduces #1312: CRLF lines with `?\r` mapped to an empty display-table
    // vector `[]` (common "hide ^M" config) + `display-line-numbers = 'relative`.
    // Moving point to line 20 and running `z t` (setting `window-start` to line
    // 20) triggers forward `scroll_replay`. If the last retained row's
    // `end_charpos` stopped at `\r` instead of `\n`, the tail walk resumes on
    // line 37's `\n` and emits a phantom blank row with a repeated relative line
    // number.
    let mut text = String::new();
    let mut line_starts = Vec::new();
    let mut pos = 1usize;
    for i in 1..=90 {
        line_starts.push(pos);
        let line = format!("    {{&RES_BUF_EQ_{i:02}, &RES_LEN_EQ_{i:02}}}, //line_{i}\r\n");
        pos += line.chars().count();
        text.push_str(&line);
    }

    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 900, 520);
    realize_test_gui_frame(&mut eval, frame_id);
    eval.eval_str(&format!(
        "(progn \
           (make-local-variable 'display-line-numbers) \
           (setq display-line-numbers 'relative) \
           (setq buffer-display-table (progn (put 'display-table 'char-table-extra-slots 18) (make-char-table 'display-table))) \
           (aset buffer-display-table ?\\r []) \
           (set-window-start (selected-window) {}) \
           (goto-char {}))",
        line_starts[0], line_starts[19]
    ))
    .expect("setup #1312 buffer");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);

    // Simulate Evil `z t`: move window-start to line 20 while point stays on line 20.
    eval.eval_str(&format!(
        "(set-window-start (selected-window) {})",
        line_starts[19]
    ))
    .expect("z t window-start");
    warm.layout_frame_rust(&mut eval, frame_id);
    let stats = warm.last_layout_stats();
    assert_eq!(
        stats.scroll_windows, 1,
        "forward scroll with hidden \\r must still hit scroll_replay once row.end_charpos tracks \\n"
    );
    let warm_snap = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.redisplay_snapshot(win_id))
        .expect("warm snapshot")
        .clone();

    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    cold.layout_frame_rust(&mut eval, frame_id);
    let cold_snap = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.redisplay_snapshot(win_id))
        .expect("cold snapshot")
        .clone();

    assert_eq!(
        warm_snap.rows, cold_snap.rows,
        "forward scroll_replay with hidden \\r must match cold layout without any phantom blank row"
    );
}

#[test]
fn issue_1312_forward_scroll_replay_with_hidden_cr_in_tty_matches_cold() {
    let mut crlf_text = String::new();
    let mut crlf_starts = Vec::new();
    let mut pos = 1usize;
    for i in 1..=90 {
        crlf_starts.push(pos);
        let line = format!("    {{&RES_BUF_EQ_{i:02}}}, //line_{i}\r\n");
        pos += line.chars().count();
        crlf_text.push_str(&line);
    }
    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&crlf_text, 800, 480);
    assert!(
        eval.frame_manager()
            .get(frame_id)
            .expect("tty frame")
            .effective_window_system()
            .is_none(),
        "test must exercise non-GUI (TTY) layout"
    );
    eval.eval_str(&format!(
        "(progn \
           (make-local-variable 'display-line-numbers) \
           (setq display-line-numbers 'relative) \
           (setq buffer-display-table (progn (put 'display-table 'char-table-extra-slots 18) (make-char-table 'display-table))) \
           (aset buffer-display-table ?\\r []) \
           (set-window-start (selected-window) {}) \
           (goto-char {}))",
        crlf_starts[0], crlf_starts[10]
    ))
    .expect("setup tty #1312 buffer");
    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);
    eval.eval_str(&format!(
        "(set-window-start (selected-window) {})",
        crlf_starts[10]
    ))
    .expect("tty z t");
    warm.layout_frame_rust(&mut eval, frame_id);
    assert_eq!(
        warm.last_layout_stats().scroll_windows,
        1,
        "TTY forward scroll with hidden \\r must hit scroll_replay"
    );
    let warm_tty = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.redisplay_snapshot(win_id))
        .expect("warm tty snapshot")
        .clone();
    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    cold.layout_frame_rust(&mut eval, frame_id);
    let cold_tty = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.redisplay_snapshot(win_id))
        .expect("cold tty snapshot")
        .clone();
    assert_eq!(
        warm_tty.rows, cold_tty.rows,
        "TTY forward scroll_replay with hidden \\r must match cold layout"
    );
}

#[test]
fn issue_1312_forward_scroll_after_right_truncated_bottom_row_fails_closed_and_matches_cold() {
    let mut long_text = String::new();
    let mut long_starts = Vec::new();
    let mut pos = 1usize;
    for i in 1..=80 {
        long_starts.push(pos);
        let line = format!(
            "line-{i:02}-abcdefghijklmnopqrstuvwxyz-0123456789-ABCDEFGHIJKLMNOPQRSTUVWXYZ-tail\n"
        );
        pos += line.chars().count();
        long_text.push_str(&line);
    }
    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&long_text, 260, 320);
    realize_test_gui_frame(&mut eval, frame_id);
    eval.eval_str(&format!(
        "(progn \
           (make-local-variable 'truncate-lines) \
           (setq truncate-lines t) \
           (set-window-start (selected-window) {}) \
           (goto-char {}))",
        long_starts[0], long_starts[8]
    ))
    .expect("setup truncated buffer");
    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);
    let initial_snap = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.redisplay_snapshot(win_id))
        .expect("initial truncated snapshot")
        .clone();
    let last_body_row = initial_snap
        .rows
        .iter()
        .rev()
        .find(|row| row.start_buffer_pos.is_some())
        .expect("last body row");
    assert!(
        last_body_row.truncated_end_buffer_pos.is_some(),
        "test fixture must actually have a right-truncated bottom body row"
    );

    eval.eval_str(&format!(
        "(set-window-start (selected-window) {})",
        long_starts[8]
    ))
    .expect("forward scroll truncated");
    warm.layout_frame_rust(&mut eval, frame_id);
    // PR #1382 taught incremental scroll replay to reuse right-truncated rows
    // with invariant right-truncation fringes using `truncated_end_buffer_pos`;
    // verify the replay executes and still matches cold layout row-for-row.
    assert_eq!(
        warm.last_layout_stats().scroll_windows,
        1,
        "forward scroll after a right-truncated bottom row must reuse retained rows"
    );
    let warm_trunc = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.redisplay_snapshot(win_id))
        .expect("warm truncated snapshot")
        .clone();
    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    cold.layout_frame_rust(&mut eval, frame_id);
    let cold_trunc = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.redisplay_snapshot(win_id))
        .expect("cold truncated snapshot")
        .clone();
    assert_eq!(
        warm_trunc.rows, cold_trunc.rows,
        "forward scroll after right-truncated bottom row must match cold layout"
    );
}

#[test]
fn issue_1312_forward_scroll_after_trailing_empty_display_span_matches_cold() {
    let mut disp_text = String::new();
    let mut disp_starts = Vec::new();
    let mut pos = 1usize;
    for i in 1..=80 {
        disp_starts.push(pos);
        let line = format!("row-{i:02} bodyXYZ\n");
        pos += line.chars().count();
        disp_text.push_str(&line);
    }
    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&disp_text, 600, 320);
    realize_test_gui_frame(&mut eval, frame_id);
    // Hide "XYZ" right before '\n' on every line via `'display ""`.
    let mut prop_expr = String::from("(progn ");
    for i in 0..disp_starts.len() {
        let eol = if i + 1 < disp_starts.len() {
            disp_starts[i + 1] - 1
        } else {
            pos - 1
        };
        prop_expr.push_str(&format!(
            "(put-text-property {} {} 'display \"\") ",
            eol - 3,
            eol
        ));
    }
    prop_expr.push_str(&format!(
        "(set-window-start (selected-window) {}) (goto-char {}))",
        disp_starts[0], disp_starts[8]
    ));
    eval.eval_str(&prop_expr)
        .expect("setup empty display span buffer");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);
    eval.eval_str(&format!(
        "(set-window-start (selected-window) {})",
        disp_starts[8]
    ))
    .expect("forward scroll empty display");
    warm.layout_frame_rust(&mut eval, frame_id);
    assert_eq!(
        warm.last_layout_stats().scroll_windows,
        1,
        "forward scroll after trailing empty 'display \"\" must hit scroll_replay cleanly"
    );
    let warm_disp = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.redisplay_snapshot(win_id))
        .expect("warm empty display snapshot")
        .clone();
    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    cold.layout_frame_rust(&mut eval, frame_id);
    let cold_disp = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.redisplay_snapshot(win_id))
        .expect("cold empty display snapshot")
        .clone();
    assert_eq!(
        warm_disp.rows, cold_disp.rows,
        "forward scroll after trailing empty display span must match cold layout"
    );
}
