//! Headless 1500-line ghostel-like GUI layout microbenchmark.
//!
//! Run with:
//! `cargo test --profile release-fast -p neomacs-layout-engine --lib ghostel_perf_bench -- --ignored --nocapture`

use super::*;
use std::time::Instant;

fn build_ghostel_1500_lines() -> (String, Vec<usize>) {
    let mut text = String::with_capacity(1500 * 96);
    let mut line_starts = Vec::with_capacity(1501);
    let mut char_pos = 1usize;
    for i in 0..1500 {
        line_starts.push(char_pos);
        let line = format!(
            "[11:{:02}:{:02}] kw@mac ~/code/neomacs (main) 输出行#{:04}: status=ok latency=12ms 汉字对齐\n",
            (i / 60) % 60,
            i % 60,
            i
        );
        char_pos += line.chars().count();
        text.push_str(&line);
    }
    line_starts.push(char_pos);
    (text, line_starts)
}

fn apply_ghostel_props(eval: &mut neovm_core::emacs_core::Context) {
    // Apply realistic ghostel properties on the bottom 120 lines (viewport + scroll window):
    // - multiple colored `face` spans per line
    // - `display` `((min-width ((16))) (height 0.85))` on each CJK char
    eval.eval_str(
        r##"(save-excursion
             (goto-char (point-max))
             (forward-line -120)
             (let ((disp '((min-width ((16))) (height 0.85)))
                   (f1 '(:foreground "#89b4fa"))
                   (f2 '(:foreground "#a6e3a1" :weight bold))
                   (f3 '(:foreground "#f9e2af")))
               (while (null (eobp))
                 (let ((bol (point))
                       (eol (line-end-position)))
                   (if (< (+ bol 10) eol)
                       (put-text-property bol (+ bol 10) 'face f1))
                   (if (< (+ bol 28) eol)
                       (put-text-property (+ bol 11) (+ bol 28) 'face f2))
                   (if (< (+ bol 45) eol)
                       (put-text-property (+ bol 29) (+ bol 45) 'face f3))
                   (goto-char bol)
                   (while (< (point) eol)
                     (let ((ch (char-after)))
                       (if (and ch (>= ch #x4e00))
                           (put-text-property (point) (1+ (point)) 'display disp)))
                     (forward-char 1)))
                 (forward-line 1))))"##,
    )
    .expect("apply ghostel props");
}

#[test]
#[ignore = "manual headless performance benchmark for 1500-line ghostel workload"]
fn ghostel_perf_bench_1500_lines() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let mut line_starts = line_starts;
    let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    apply_ghostel_props(&mut eval);

    let start_line = 1455usize;
    let start_pos = line_starts[start_line];
    eval.eval_str(&format!(
        "(progn (set-window-start (selected-window) {start_pos}) (goto-char (point-max)))"
    ))
    .expect("position viewport");

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    // Warm up caches
    engine.layout_frame_rust(&mut eval, frame_id);

    // 1. Cold full layout (fresh engine each time, 10 iters)
    let t0 = Instant::now();
    for _ in 0..10 {
        let mut fresh = crate::font::metrics::test_catalog::layout_engine();
        fresh.layout_frame_rust(&mut eval, frame_id);
    }
    let full_ms = t0.elapsed().as_secs_f64() * 1000.0 / 10.0;

    // 2. Bottom-line edit with vscroll = 0 (20 iters)
    eval.eval_str("(set-window-vscroll (selected-window) 0 t)")
        .expect("vscroll 0");
    engine.layout_frame_rust(&mut eval, frame_id);
    let t0 = Instant::now();
    for i in 0..20 {
        eval.eval_str(&format!(
            "(save-excursion (goto-char (point-max)) (insert \"{}\"))",
            if i % 2 == 0 { "x" } else { "y" }
        ))
        .expect("insert");
        engine.layout_frame_rust(&mut eval, frame_id);
    }
    let edit_v0_ms = t0.elapsed().as_secs_f64() * 1000.0 / 20.0;
    let edit_v0_stats = engine.last_layout_stats().clone();

    // 3. Bottom-line edit with vscroll = 7 preserved (ghostel bottom-anchor typical state, 20 iters)
    eval.eval_str(&format!(
        "(progn (set-window-start (selected-window) {}) (goto-char {}))",
        line_starts[1400], line_starts[1430]
    ))
    .expect("position mid-buffer for vscroll 7");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 7.0, true, true)
        .expect("vscroll 7");
    engine.layout_frame_rust(&mut eval, frame_id);
    let t0 = Instant::now();
    for i in 0..20 {
        eval.eval_str(&format!(
            "(save-excursion (goto-char {}) (insert \"{}\"))",
            line_starts[1430],
            if i % 2 == 0 { "a" } else { "b" }
        ))
        .expect("insert");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 7.0, true, true)
            .expect("preserve vscroll 7");
        engine.layout_frame_rust(&mut eval, frame_id);
    }
    // Account for the 20 characters inserted at `line_starts[1430]` so later
    // scroll steps use accurate line-start positions.
    for pos in &mut line_starts[1431..] {
        *pos += 20;
    }
    let edit_v7_ms = t0.elapsed().as_secs_f64() * 1000.0 / 20.0;
    let edit_v7_stats = engine.last_layout_stats().clone();

    // 4. Continuous 3-line scroll UP across unseen lines with vscroll = 0 (20 iters)
    eval.eval_str("(set-window-vscroll (selected-window) 0 t)")
        .expect("vscroll 0");
    let mut cur_line = start_line;
    eval.eval_str(&format!(
        "(set-window-start (selected-window) {})",
        line_starts[cur_line]
    ))
    .expect("set start");
    engine.layout_frame_rust(&mut eval, frame_id);
    let t0 = Instant::now();
    for _ in 0..20 {
        cur_line -= 3;
        eval.eval_str(&format!(
            "(set-window-start (selected-window) {})",
            line_starts[cur_line]
        ))
        .expect("scroll");
        engine.layout_frame_rust(&mut eval, frame_id);
    }
    let scroll_v0_ms = t0.elapsed().as_secs_f64() * 1000.0 / 20.0;
    let scroll_v0_stats = engine.last_layout_stats().clone();

    // 5. Continuous 3-line scroll DOWN across unseen lines with vscroll = 7 (20 iters)
    eval.eval_str("(set-window-vscroll (selected-window) 7 t)")
        .expect("vscroll 7");
    engine.layout_frame_rust(&mut eval, frame_id);
    let t0 = Instant::now();
    for _ in 0..20 {
        cur_line += 3;
        eval.eval_str(&format!(
            "(set-window-start (selected-window) {})",
            line_starts[cur_line]
        ))
        .expect("scroll");
        engine.layout_frame_rust(&mut eval, frame_id);
    }
    let scroll_v7_ms = t0.elapsed().as_secs_f64() * 1000.0 / 20.0;
    let scroll_v7_stats = engine.last_layout_stats().clone();

    // 6. TextExtent query (ghostel--pixel-anchor window-text-pixel-size, 20 iters)
    let end_pos = eval
        .edit
        .buffers
        .get(buf_id)
        .unwrap()
        .point_max_lisp_char_pos();
    let scope = neovm_core::window::WindowLayoutQueryScope::TextExtent {
        buffer: buf_id,
        start: neovm_edit::buffer::LispCharPos1::new(start_pos as i64),
        end: end_pos,
        width: Some(1200),
        height: None,
    };
    let t0 = Instant::now();
    for _ in 0..20 {
        let _ = engine
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("TextExtent query");
    }
    let text_extent_ms = t0.elapsed().as_secs_f64() * 1000.0 / 20.0;

    // 6b. TextExtentGeometry query over visible viewport (window-text-pixel-size fast path, 20 iters)
    let visible_start = neovm_edit::buffer::LispCharPos1::new(line_starts[1475] as i64);
    eval.eval_str(&format!(
        "(progn (set-window-start (selected-window) {}) (goto-char (point-max)))",
        visible_start.as_i64()
    ))
    .expect("position visible viewport for TextExtentGeometry");
    engine.layout_frame_rust(&mut eval, frame_id);
    let geom_scope = neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
        buffer: buf_id,
        start: visible_start,
        end: end_pos,
        width: Some(1200),
        height: None,
    };
    let t0 = Instant::now();
    for _ in 0..20 {
        let _ = engine
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                geom_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("TextExtentGeometry query");
    }
    let text_extent_geom_ms = t0.elapsed().as_secs_f64() * 1000.0 / 20.0;

    // 7. Off-screen append strictly below viewport (scrolled up reading history, 20 iters)
    eval.eval_str(&format!(
        "(progn (set-window-vscroll (selected-window) 0 t)
                (set-window-start (selected-window) {})
                (goto-char {}))",
        line_starts[1000], line_starts[1010]
    ))
    .expect("scroll up to history");
    engine.layout_frame_rust(&mut eval, frame_id);
    let t0 = Instant::now();
    for i in 0..20 {
        eval.eval_str(&format!(
            "(save-excursion (goto-char (point-max)) (insert \"stream output #{i}\\n\"))"
        ))
        .expect("append offscreen output");
        engine.layout_frame_rust(&mut eval, frame_id);
    }
    let offscreen_edit_ms = t0.elapsed().as_secs_f64() * 1000.0 / 20.0;
    let offscreen_edit_stats = engine.last_layout_stats().clone();
    eprintln!("\n=== Ghostel 1500-line Headless Layout Benchmark ===");
    eprintln!("1. Full cold layout (50 rows):       {full_ms:7.3} ms/frame");
    eprintln!(
        "2. Bottom-line edit (vscroll = 0):   {edit_v0_ms:7.3} ms/frame  (relaid={}, reused={}, shifted={}, class={:?})",
        edit_v0_stats.relaid_body_rows,
        edit_v0_stats.reused_rows,
        edit_v0_stats.reused_shifted_rows,
        edit_v0_stats.window_classes.values().collect::<Vec<_>>(),
    );
    eprintln!(
        "3. Bottom-line edit (vscroll = 7):   {edit_v7_ms:7.3} ms/frame  (relaid={}, reused={}, shifted={}, class={:?})",
        edit_v7_stats.relaid_body_rows,
        edit_v7_stats.reused_rows,
        edit_v7_stats.reused_shifted_rows,
        edit_v7_stats.window_classes.values().collect::<Vec<_>>(),
    );
    eprintln!(
        "4. 3-line scroll UP (vscroll = 0):   {scroll_v0_ms:7.3} ms/frame  (relaid={}, reused={}, shifted={}, class={:?})",
        scroll_v0_stats.relaid_body_rows,
        scroll_v0_stats.reused_rows,
        scroll_v0_stats.reused_shifted_rows,
        scroll_v0_stats.window_classes.values().collect::<Vec<_>>(),
    );
    eprintln!(
        "5. 3-line scroll DN (vscroll = 7):   {scroll_v7_ms:7.3} ms/frame  (relaid={}, reused={}, shifted={}, class={:?})",
        scroll_v7_stats.relaid_body_rows,
        scroll_v7_stats.reused_rows,
        scroll_v7_stats.reused_shifted_rows,
        scroll_v7_stats.window_classes.values().collect::<Vec<_>>(),
    );
    eprintln!("6. TextExtent query (50 rows):       {text_extent_ms:7.3} ms/query");
    eprintln!("6b. TextExtentGeometry (visible):    {text_extent_geom_ms:7.3} ms/query");
    eprintln!(
        "7. Off-screen edit below viewport:   {offscreen_edit_ms:7.3} ms/frame  (relaid={}, reused={}, shifted={}, class={:?})",
        offscreen_edit_stats.relaid_body_rows,
        offscreen_edit_stats.reused_rows,
        offscreen_edit_stats.reused_shifted_rows,
        offscreen_edit_stats
            .window_classes
            .values()
            .collect::<Vec<_>>(),
    );
    eprintln!("===================================================\n");
}

#[test]
fn preserved_nonzero_vscroll_reuses_rows_with_exact_parity() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    apply_ghostel_props(&mut eval);

    let set_vscroll = |eval: &mut neovm_core::emacs_core::Context, px: f64| {
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, px, true, true)
            .expect("set_window_vscroll");
    };
    let get_vscroll = |eval: &neovm_core::emacs_core::Context| -> i32 {
        match eval
            .frame_manager()
            .get(frame_id)
            .and_then(|f| f.find_window(win_id))
        {
            Some(neovm_core::window::Window::Leaf { vscroll, .. }) => *vscroll,
            _ => 0,
        }
    };

    // Position window-start at line 1400 and point at line 1430 (mid-buffer, well
    // inside the 823px viewport) with preserved vscroll = 7px (stored as -7, row0.y == -7.0).
    let start_pos = line_starts[1400];
    let edit_pos = line_starts[1430];
    eval.eval_str(&format!(
        "(progn (set-window-start (selected-window) {start_pos})
                (goto-char {edit_pos}))"
    ))
    .expect("position viewport");
    set_vscroll(&mut eval, 7.0);

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);
    assert_eq!(
        get_vscroll(&eval),
        -7,
        "vscroll must remain -7 when point is inside the viewport"
    );

    // 1. Edit on line 1430 while keeping vscroll = 7px preserved.
    eval.eval_str(&format!(
        "(save-excursion (goto-char {edit_pos}) (insert \"Z\"))"
    ))
    .expect("insert on line 1430");
    set_vscroll(&mut eval, 7.0);
    engine.layout_frame_rust(&mut eval, frame_id);
    let edit_stats = engine.last_layout_stats().clone();
    assert!(
        edit_stats.reused_rows > 25,
        "expected edit replay to reuse rows with unchanged vscroll=7, got stats: {edit_stats:?}"
    );
    let incremental_edit = selected_window_layout_trace(&eval, &engine, frame_id);
    assert_eq!(
        f32::from_bits(incremental_edit.matrix_rows[0].pixel_y_bits),
        -7.0,
        "row 0 must be shifted by -vscroll (-7.0)"
    );
    set_vscroll(&mut eval, 7.0);
    let mut fresh = crate::font::metrics::test_catalog::layout_engine();
    fresh.layout_frame_rust(&mut eval, frame_id);
    let reference_edit = selected_window_layout_trace(&eval, &fresh, frame_id);
    assert_eq!(
        incremental_edit, reference_edit,
        "edit replay with unchanged vscroll=7 must match full layout exactly"
    );

    // 2. Scroll down 2 lines while keeping vscroll = 7px preserved.
    let next_start = line_starts[1402];
    eval.eval_str(&format!(
        "(set-window-start (selected-window) {next_start})"
    ))
    .expect("scroll down");
    set_vscroll(&mut eval, 7.0);
    engine.layout_frame_rust(&mut eval, frame_id);
    let scroll_stats = engine.last_layout_stats().clone();
    assert!(
        scroll_stats.reused_shifted_rows > 30,
        "expected scroll replay to shift-reuse rows with unchanged vscroll=7, got stats: {scroll_stats:?}"
    );
    let incremental_scroll = selected_window_layout_trace(&eval, &engine, frame_id);
    assert_eq!(
        f32::from_bits(incremental_scroll.matrix_rows[0].pixel_y_bits),
        -7.0,
        "scrolled row 0 must still be shifted by -vscroll (-7.0)"
    );
    set_vscroll(&mut eval, 7.0);
    let mut fresh2 = crate::font::metrics::test_catalog::layout_engine();
    fresh2.layout_frame_rust(&mut eval, frame_id);
    let reference_scroll = selected_window_layout_trace(&eval, &fresh2, frame_id);
    assert_eq!(
        incremental_scroll, reference_scroll,
        "scroll replay with unchanged vscroll=7 must match full layout exactly"
    );

    // 3. Scroll UP 4 lines onto unseen lines (line 1398) while keeping vscroll = 7px preserved.
    let back_start = line_starts[1398];
    eval.eval_str(&format!(
        "(set-window-start (selected-window) {back_start})"
    ))
    .expect("scroll up");
    set_vscroll(&mut eval, 7.0);
    engine.layout_frame_rust(&mut eval, frame_id);
    let back_stats = engine.last_layout_stats().clone();
    assert!(
        back_stats.reused_shifted_rows > 30,
        "expected backward scroll replay to shift-reuse rows with unchanged vscroll=7, got stats: {back_stats:?}"
    );
    let incremental_back = selected_window_layout_trace(&eval, &engine, frame_id);
    assert_eq!(
        f32::from_bits(incremental_back.matrix_rows[0].pixel_y_bits),
        -7.0,
        "backward-scrolled row 0 must still be shifted by -vscroll (-7.0)"
    );
    set_vscroll(&mut eval, 7.0);
    let mut fresh3 = crate::font::metrics::test_catalog::layout_engine();
    fresh3.layout_frame_rust(&mut eval, frame_id);
    let reference_back = selected_window_layout_trace(&eval, &fresh3, frame_id);
    assert_eq!(
        incremental_back, reference_back,
        "backward scroll replay with unchanged vscroll=7 must match full layout exactly"
    );
}

#[test]
fn preserved_vscroll_replay_matches_full_layout_on_clipped_cursor_and_eob_fillers() {
    // Build a 120-line buffer; each sub-scenario runs incremental replay and
    // fresh reference in SEPARATE Contexts so `reset_unchanged_region()` from
    // the fresh pass never clears the dirty span before incremental replay runs.
    let mut text = String::new();
    let mut line_starts = Vec::new();
    let mut pos = 1usize;
    for i in 0..120 {
        line_starts.push(pos);
        let line = format!("line-{i:03} abcdefghijklmnopqrstuvwxyz\n");
        pos += line.chars().count();
        text.push_str(&line);
    }

    // 1. Bottom-clipped cursor row under `vscroll = 7` must trigger the same
    //    visibility scroll in incremental replay as in full layout.
    let (bottom_charpos, saved_start_pos, inc_bottom_start, inc_bottom) = {
        let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 800, 320);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {}) (goto-char {}))",
            line_starts[20], line_starts[25]
        ))
        .expect("setup mid viewport");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 7.0, true, true)
            .expect("vscroll 7");
        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        engine.layout_frame_rust(&mut eval, frame_id);
        let initial = selected_window_layout_trace(&eval, &engine, frame_id);
        assert_eq!(f32::from_bits(initial.matrix_rows[0].pixel_y_bits), -7.0);

        let clipped_bottom_row = initial
            .matrix_rows
            .iter()
            .rev()
            .find(|row| row.role == GlyphRowRole::Text && row.start_charpos >= line_starts[20] - 1)
            .expect("bottom text row");
        let bottom_row_bottom = f32::from_bits(clipped_bottom_row.pixel_y_bits)
            + f32::from_bits(clipped_bottom_row.height_px_bits);
        let mode_line_y = initial
            .matrix_rows
            .iter()
            .find(|row| row.role == GlyphRowRole::ModeLine)
            .map(|row| f32::from_bits(row.pixel_y_bits))
            .expect("mode line");
        assert!(
            bottom_row_bottom > mode_line_y + 0.5,
            "bottom text row must actually be partially clipped ({bottom_row_bottom} > {mode_line_y})"
        );
        let bottom_charpos = clipped_bottom_row.start_charpos + 1;
        let saved_start_pos = eval
            .eval_str("(window-start (selected-window))")
            .expect("window-start")
            .as_fixnum()
            .expect("fixnum");

        eval.eval_str(&format!(
            "(progn (goto-char {bottom_charpos}) (insert \"B\"))"
        ))
        .expect("edit on clipped bottom row");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 7.0, true, true)
            .expect("preserve vscroll 7");
        assert!(
            eval.buffer_manager()
                .get(buf_id)
                .unwrap()
                .changed_char_range()
                .is_some(),
            "dirty span must still be live when incremental replay runs"
        );
        engine.layout_frame_rust(&mut eval, frame_id);
        let inc_start = eval
            .eval_str("(window-start (selected-window))")
            .expect("inc window-start")
            .as_fixnum()
            .expect("fixnum");
        let inc_trace = selected_window_layout_trace(&eval, &engine, frame_id);
        (bottom_charpos, saved_start_pos, inc_start, inc_trace)
    };
    let (ref_bottom_start, ref_bottom) = {
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 800, 320);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {saved_start_pos} t) (goto-char {bottom_charpos}) (insert \"B\"))"
        ))
        .expect("setup fresh bottom-clip state");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 7.0, true, true)
            .expect("vscroll 7");
        let mut fresh = crate::font::metrics::test_catalog::layout_engine();
        fresh.layout_frame_rust(&mut eval, frame_id);
        let ref_start = eval
            .eval_str("(window-start (selected-window))")
            .expect("ref window-start")
            .as_fixnum()
            .expect("fixnum");
        let ref_trace = selected_window_layout_trace(&eval, &fresh, frame_id);
        (ref_start, ref_trace)
    };
    assert_ne!(
        ref_bottom_start, saved_start_pos,
        "clipped bottom cursor row must actually trigger visibility scrolling"
    );
    assert_eq!(
        inc_bottom_start, ref_bottom_start,
        "edit on partially clipped bottom row with vscroll=7 must match full layout window-start"
    );
    assert_eq!(
        inc_bottom, ref_bottom,
        "edit on partially clipped bottom row with vscroll=7 must match full layout trace"
    );

    // 2. Top-clipped row 0 under `vscroll = 7`: moving point onto row 0 and
    //    editing must match full layout rather than accepting a top-clipped cursor.
    let (inc_top_vscroll, inc_top) = {
        let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 800, 320);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {}) (goto-char {}))",
            line_starts[20], line_starts[25]
        ))
        .expect("setup top-clip viewport");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 7.0, true, true)
            .expect("vscroll 7");
        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        engine.layout_frame_rust(&mut eval, frame_id);
        eval.eval_str(&format!(
            "(progn (goto-char {}) (insert \"T\"))",
            line_starts[20]
        ))
        .expect("edit on top-clipped row 0");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 7.0, true, true)
            .expect("preserve vscroll 7");
        assert!(
            eval.buffer_manager()
                .get(buf_id)
                .unwrap()
                .changed_char_range()
                .is_some(),
            "dirty span must still be live when top-clip incremental replay runs"
        );
        engine.layout_frame_rust(&mut eval, frame_id);
        let vscroll_after = match eval
            .frame_manager()
            .get(frame_id)
            .and_then(|f| f.find_window(win_id))
        {
            Some(neovm_core::window::Window::Leaf { vscroll, .. }) => *vscroll,
            _ => 0,
        };
        let trace = selected_window_layout_trace(&eval, &engine, frame_id);
        (vscroll_after, trace)
    };
    let (ref_top_vscroll, ref_top) = {
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 800, 320);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {} t) (goto-char {}) (insert \"T\"))",
            line_starts[20], line_starts[20]
        ))
        .expect("setup fresh top-clip state");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 7.0, true, true)
            .expect("vscroll 7");
        let mut fresh = crate::font::metrics::test_catalog::layout_engine();
        fresh.layout_frame_rust(&mut eval, frame_id);
        let vscroll_after = match eval
            .frame_manager()
            .get(frame_id)
            .and_then(|f| f.find_window(win_id))
        {
            Some(neovm_core::window::Window::Leaf { vscroll, .. }) => *vscroll,
            _ => 0,
        };
        let trace = selected_window_layout_trace(&eval, &fresh, frame_id);
        (vscroll_after, trace)
    };
    assert_eq!(
        inc_top_vscroll, ref_top_vscroll,
        "top-clipped row 0 edit must leave identical vscroll to full layout"
    );
    assert_eq!(
        inc_top, ref_top,
        "edit on top-clipped row 0 with vscroll=7 must match full layout trace"
    );

    // 3. `indicate-empty-lines = t` near EOB with vscroll = 7: edit last line
    //    via edit replay and verify empty-line fillers stop at physical bottom.
    let short_text = "alpha\nbeta\ngamma\ndelta\nepsilon\n";
    let inc_eob = {
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(short_text, 800, 320);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str("(progn (setq indicate-empty-lines t) (goto-char (point-max)))")
            .expect("enable indicate-empty-lines");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 7.0, true, true)
            .expect("vscroll 7");
        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        engine.layout_frame_rust(&mut eval, frame_id);

        eval.eval_str("(progn (goto-char (point-max)) (insert \"!\"))")
            .expect("edit last line near EOB");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 7.0, true, true)
            .expect("preserve vscroll 7");
        engine.layout_frame_rust(&mut eval, frame_id);
        let stats = engine.last_layout_stats().clone();
        assert_eq!(
            stats.edit_windows, 1,
            "EOB edit must exercise edit replay, got stats: {stats:?}"
        );
        selected_window_layout_trace(&eval, &engine, frame_id)
    };
    let ref_eob = {
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(short_text, 800, 320);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(
            "(progn (setq indicate-empty-lines t) (goto-char (point-max)) (insert \"!\"))",
        )
        .expect("setup fresh EOB state");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 7.0, true, true)
            .expect("vscroll 7");
        let mut fresh = crate::font::metrics::test_catalog::layout_engine();
        fresh.layout_frame_rust(&mut eval, frame_id);
        selected_window_layout_trace(&eval, &fresh, frame_id)
    };
    let mode_line_y = inc_eob
        .matrix_rows
        .iter()
        .find(|row| row.role == GlyphRowRole::ModeLine)
        .map(|row| f32::from_bits(row.pixel_y_bits))
        .expect("EOB mode line");
    let filler_rows: Vec<_> = inc_eob
        .matrix_rows
        .iter()
        .filter(|row| row.role == GlyphRowRole::Text && row.ends_at_zv && !row.displays_text)
        .collect();
    assert!(
        filler_rows.len() >= 2,
        "expected empty-line filler rows below EOB, got {}",
        filler_rows.len()
    );
    for filler in &filler_rows {
        let bottom = f32::from_bits(filler.pixel_y_bits) + f32::from_bits(filler.height_px_bits);
        assert!(
            bottom <= mode_line_y + 0.5,
            "empty-line filler row must stop at physical viewport bottom ({bottom} <= {mode_line_y})"
        );
    }
    assert_eq!(
        inc_eob, ref_eob,
        "indicate-empty-lines fillers on EOB replay with vscroll=7 must match full layout"
    );
}
#[test]
fn published_gui_text_extent_matches_canonical_with_cjk_display_and_vscroll() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    apply_ghostel_props(&mut eval);

    // Position window-start so the last 25 lines (including EOB) fit inside the viewport.
    let start_pos = neovm_edit::buffer::LispCharPos1::new(line_starts[1475] as i64);
    let mid_end = neovm_edit::buffer::LispCharPos1::new(line_starts[1490] as i64);
    let eob_pos = eval
        .edit
        .buffers
        .get(buf_id)
        .unwrap()
        .point_max_lisp_char_pos();
    eval.eval_str(&format!(
        "(progn (set-window-start (selected-window) {}) (goto-char (point-max)))",
        start_pos.as_i64()
    ))
    .expect("position viewport near EOB");

    for vscroll in [0.0f64, 7.0f64] {
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, vscroll, true, true)
            .expect("set vscroll");

        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);

        let cases = [
            (
                "full-eob-geometry",
                neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                    buffer: buf_id,
                    start: start_pos,
                    end: eob_pos,
                    width: Some(1200),
                    height: None,
                },
                true,
            ),
            (
                "full-eob-geometry-unbounded-width",
                neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                    buffer: buf_id,
                    start: start_pos,
                    end: eob_pos,
                    width: None,
                    height: None,
                },
                true,
            ),
            (
                "interior-end-geometry",
                neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                    buffer: buf_id,
                    start: start_pos,
                    end: mid_end,
                    width: Some(1200),
                    height: None,
                },
                true,
            ),
            (
                "y-limit-geometry",
                neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                    buffer: buf_id,
                    start: start_pos,
                    end: eob_pos,
                    width: Some(1200),
                    height: std::num::NonZeroUsize::new(200),
                },
                true,
            ),
            (
                "narrow-width-declines-to-canonical",
                neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                    buffer: buf_id,
                    start: start_pos,
                    end: mid_end,
                    width: Some(40),
                    height: None,
                },
                false,
            ),
        ];

        for (label, scope, expect_published_hit) in cases {
            let published = warm.query_published_gui_rows(&eval, frame_id, win_id, scope);
            assert_eq!(
                published.is_some(),
                expect_published_hit,
                "vscroll={vscroll} case={label}: unexpected published hit={}",
                published.is_some()
            );

            let fast = warm
                .query_window_layout_with_policy(
                    &mut eval,
                    frame_id,
                    win_id,
                    scope,
                    &RowsQueryPolicy::disabled(),
                )
                .expect("fast TextExtent query");
            let mut cold = crate::font::metrics::test_catalog::layout_engine();
            let canonical = cold
                .query_window_layout_with_policy(
                    &mut eval,
                    frame_id,
                    win_id,
                    scope,
                    &RowsQueryPolicy::disabled(),
                )
                .expect("canonical TextExtent query");

            let fast_rows = &fast.geometry().expect("fast geometry").rows;
            let canonical_rows = &canonical.geometry().expect("canonical geometry").rows;
            let summarize = |rows: &[neovm_core::window::DisplayRowSnapshot]| {
                rows.iter()
                    .map(|r| {
                        (
                            r.row,
                            r.y,
                            r.height,
                            r.end_x,
                            r.start_buffer_pos,
                            r.end_buffer_pos,
                        )
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                summarize(fast_rows),
                summarize(canonical_rows),
                "vscroll={vscroll} case={label}: published TextExtent rows must match canonical"
            );
            assert_eq!(
                fast.end(),
                canonical.end(),
                "vscroll={vscroll} case={label}: query end must match canonical"
            );
        }
    }
}

#[test]
fn append_at_eob_on_nonempty_last_line_uses_edit_replay_with_exact_parity() {
    let (mut text, line_starts) = build_ghostel_1500_lines();
    // Ensure the final line is non-empty without a trailing newline (e.g. a live shell prompt).
    text.push_str("$ ");
    let start_pos = line_starts[1470];

    let (inc_trace, stats) = {
        let (mut eval, frame_id, _buf_id, _win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {start_pos})
                    (goto-char (point-max)))"
        ))
        .expect("position at EOB");
        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        engine.layout_frame_rust(&mut eval, frame_id);

        eval.eval_str("(progn (goto-char (point-max)) (insert \"ls\"))")
            .expect("append at EOB");
        engine.layout_frame_rust(&mut eval, frame_id);
        let stats = engine.last_layout_stats().clone();
        (
            selected_window_layout_trace(&eval, &engine, frame_id),
            stats,
        )
    };
    let ref_trace = {
        let (mut eval, frame_id, _buf_id, _win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {start_pos})
                    (goto-char (point-max))
                    (insert \"ls\"))"
        ))
        .expect("fresh EOB state");
        let mut fresh = crate::font::metrics::test_catalog::layout_engine();
        fresh.layout_frame_rust(&mut eval, frame_id);
        selected_window_layout_trace(&eval, &fresh, frame_id)
    };
    assert_eq!(
        stats.edit_windows, 1,
        "appending on a non-empty ends_at_zv last row must use edit replay, got stats: {stats:?}"
    );
    assert!(
        stats.relaid_body_rows <= 2 && stats.reused_rows >= 25,
        "expected only the last EOB line to be relaid and all rows above reused, got stats: {stats:?}"
    );
    assert_eq!(
        inc_trace, ref_trace,
        "EOB append edit replay must match fresh full layout exactly"
    );
}

#[test]
fn offscreen_edit_strictly_below_viewport_reuses_all_rows_with_exact_parity() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start_pos = line_starts[1000];
    let point_pos = line_starts[1010];

    let (inc_trace, stats) = {
        let (mut eval, frame_id, _buf_id, _win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {start_pos})
                    (goto-char {point_pos}))"
        ))
        .expect("position in scrollback");
        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        engine.layout_frame_rust(&mut eval, frame_id);

        eval.eval_str(
            "(save-excursion
               (goto-char (point-max))
               (insert \"new terminal line 1\\nnew terminal line 2\\n\"))",
        )
        .expect("append strictly below viewport");
        engine.layout_frame_rust(&mut eval, frame_id);
        let stats = engine.last_layout_stats().clone();
        (
            selected_window_layout_trace(&eval, &engine, frame_id),
            stats,
        )
    };
    let ref_trace = {
        let (mut eval, frame_id, _buf_id, _win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {start_pos})
                    (goto-char {point_pos})
                    (save-excursion
                      (goto-char (point-max))
                      (insert \"new terminal line 1\\nnew terminal line 2\\n\")))"
        ))
        .expect("fresh off-screen edit state");
        let mut fresh = crate::font::metrics::test_catalog::layout_engine();
        fresh.layout_frame_rust(&mut eval, frame_id);
        selected_window_layout_trace(&eval, &fresh, frame_id)
    };
    assert_eq!(
        stats.relaid_body_rows, 0,
        "edit strictly below viewport must relayout 0 body rows, got stats: {stats:?}"
    );
    assert_eq!(
        stats.cursor_only_windows, 0,
        "off-screen below-viewport edit must classify as LayoutClass::Edit, not CursorOnly: {stats:?}"
    );
    assert_eq!(
        stats.edit_windows, 1,
        "off-screen below-viewport edit must record edit_windows = 1, got stats: {stats:?}"
    );
    assert!(
        stats.reused_rows >= 30,
        "edit strictly below viewport must reuse all visible rows, got stats: {stats:?}"
    );
    assert_eq!(
        inc_trace, ref_trace,
        "off-screen edit strictly below viewport must match fresh full layout exactly (including window_end_pos and mode-line)"
    );
}

#[test]
fn offscreen_below_edit_declines_when_damage_baseline_was_reset_by_other_frame() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start_pos = line_starts[1000];
    let point_pos = line_starts[1010];
    let visible_edit_pos = line_starts[1005];

    let (inc_trace, stats) = {
        let (mut eval, frame_id, buf_id, _win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {start_pos})
                    (goto-char {point_pos}))"
        ))
        .expect("position in scrollback");
        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        engine.layout_frame_rust(&mut eval, frame_id);

        // 1. Edit visible text inside frame A's viewport.
        eval.eval_str(&format!(
            "(save-excursion (goto-char {visible_edit_pos}) (insert \"VISIBLE_EDIT \"))"
        ))
        .expect("visible edit");
        // 2. Simulate another frame rendering the same buffer and resetting
        //    its buffer-global unchanged-region accumulator.
        eval.buffer_manager()
            .get(buf_id)
            .expect("buffer")
            .reset_unchanged_region();
        // 3. Subsequent edit strictly below frame A's viewport.
        eval.eval_str("(save-excursion (goto-char (point-max)) (insert \"below viewport\\n\"))")
            .expect("below edit");

        engine.layout_frame_rust(&mut eval, frame_id);
        let stats = engine.last_layout_stats().clone();
        (
            selected_window_layout_trace(&eval, &engine, frame_id),
            stats,
        )
    };
    let ref_trace = {
        let (mut eval, frame_id, _buf_id, _win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {start_pos})
                    (goto-char {point_pos})
                    (save-excursion (goto-char {visible_edit_pos}) (insert \"VISIBLE_EDIT \"))
                    (save-excursion (goto-char (point-max)) (insert \"below viewport\\n\")))"
        ))
        .expect("fresh state");
        let mut fresh = crate::font::metrics::test_catalog::layout_engine();
        fresh.layout_frame_rust(&mut eval, frame_id);
        selected_window_layout_trace(&eval, &fresh, frame_id)
    };
    assert!(
        stats.relaid_body_rows > 0,
        "stale damage baseline after another frame's reset must decline off-screen reuse, got stats: {stats:?}"
    );
    assert_eq!(
        inc_trace, ref_trace,
        "declining stale damage baseline must render the intervening visible edit with exact parity"
    );
}

#[test]
fn published_gui_text_extent_declines_width_zero_stretch_and_boundary_font_lock_face() {
    let text = "hello world\nsecond line\nthird line\n";
    let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(text, 800, 400);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    // Put a display stretch (:align-to right) on line 1 and a tall
    // font-lock-face (with char-property-alias-alist mapping face -> font-lock-face)
    // on line 3's boundary so the fast path must decline and match canonical.
    eval.eval_str(
        "(progn
           (set (make-local-variable 'char-property-alias-alist) '((face font-lock-face)))
           (put-text-property 6 7 'display '(space :align-to right))
           (put-text-property 25 35 'font-lock-face '(:height 2.0)))",
    )
    .expect("install stretch and boundary font-lock-face");

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);

    let cases = [
        (
            "width_zero",
            neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                buffer: buf_id,
                start: neovm_edit::buffer::LispCharPos1::new(1),
                end: neovm_edit::buffer::LispCharPos1::new(13),
                width: Some(0),
                height: None,
            },
        ),
        (
            "stretch_with_different_width",
            neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                buffer: buf_id,
                start: neovm_edit::buffer::LispCharPos1::new(1),
                end: neovm_edit::buffer::LispCharPos1::new(13),
                width: Some(300),
                height: None,
            },
        ),
        (
            "stretch_with_unbounded_width",
            neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                buffer: buf_id,
                start: neovm_edit::buffer::LispCharPos1::new(1),
                end: neovm_edit::buffer::LispCharPos1::new(13),
                width: None,
                height: None,
            },
        ),
        (
            "boundary_font_lock_face",
            neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                buffer: buf_id,
                start: neovm_edit::buffer::LispCharPos1::new(13),
                end: neovm_edit::buffer::LispCharPos1::new(25),
                width: None,
                height: None,
            },
        ),
    ];

    for (label, scope) in cases {
        assert!(
            engine
                .query_published_gui_rows(&eval, frame_id, win_id, scope)
                .is_none(),
            "{label}: published GUI text extent must decline to canonical walk"
        );
        let actual = engine
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("query actual");
        let mut fresh = crate::font::metrics::test_catalog::layout_engine();
        let canonical = fresh
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("query canonical");
        assert_eq!(actual.end(), canonical.end(), "{label}: end mismatch");
        assert_eq!(
            actual.geometry().map(|g| g.rows.clone()),
            canonical.geometry().map(|g| g.rows.clone()),
            "{label}: geometry mismatch"
        );
    }
}

#[test]
fn published_gui_text_extent_declines_after_direct_text_prop_mutation_on_verbatim_replay() {
    let text = "line one\nline two\nline three\n";
    let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(text, 800, 400);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);

    // Mutate text property directly without advancing props_modified_tick
    // (simulating an internal property write) and run a cursor-only frame.
    {
        let buf = eval.buffer_manager_mut().get_mut(buf_id).expect("buffer");
        buf.text_props_put_property_in_emacs_byte_range(
            neovm_edit::buffer::EmacsByteRange::new(
                neovm_edit::buffer::EmacsBytePos::new(0),
                neovm_edit::buffer::EmacsBytePos::new(8),
            ),
            Value::symbol("display"),
            Value::string("REPLACED"),
        );
    }
    eval.eval_str("(goto-char 2)").expect("move point");
    engine.layout_frame_rust(&mut eval, frame_id);

    let scope = neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
        buffer: buf_id,
        start: neovm_edit::buffer::LispCharPos1::new(1),
        end: neovm_edit::buffer::LispCharPos1::new(10),
        width: None,
        height: None,
    };
    assert!(
        engine
            .query_published_gui_rows(&eval, frame_id, win_id, scope)
            .is_none(),
        "verbatim replay must carry forward prior text_props_mutation_tick so silent property mutations invalidate published GUI text extent"
    );
}

#[test]
fn copy_mode_position_and_viewport_queries_reuse_published_snapshot_with_vscroll_and_eval_mode_line()
 {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start_pos = line_starts[1400];
    let p1 = line_starts[1410];
    let p2 = line_starts[1415];
    let target = neovm_edit::buffer::LispCharPos1::new(p2 as i64);
    let pos_scope = neovm_core::window::WindowLayoutQueryScope::Position { target };
    let vp_scope = neovm_core::window::WindowLayoutQueryScope::Viewport;

    let summarize = |q: &neovm_core::window::WindowLayoutQuery| {
        q.geometry()
            .expect("geometry")
            .rows
            .iter()
            .map(|r| {
                (
                    r.row,
                    r.y,
                    r.height,
                    r.end_x,
                    r.start_buffer_pos,
                    r.end_buffer_pos,
                )
            })
            .collect::<Vec<_>>()
    };

    // 1. Warm published-snapshot reuse path + negative cursor-property overlay check.
    let (fast_pos_rows, fast_pos_pt, fast_vp_end, fast_vp_body, cursor_ov_rows) = {
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        apply_ghostel_props(&mut eval);

        // Simulate ghostel copy mode:
        // - dynamic `:eval` mode-line (causes `chrome_is_point_independent` to return false)
        // - preserved non-zero `vscroll = 7`
        // - `ghostel--fake-cursor-overlay` with `after-string` near EOB
        eval.eval_str(&format!(
            "(progn
               (setq mode-line-format '(:eval (format \"[Copy L%d]\" (line-number-at-pos))))
               (let ((ov (make-overlay (point-max) (point-max))))
                 (overlay-put ov 'after-string (propertize \" \" 'face '(:inverse-video t))))
               (set-window-start (selected-window) {start_pos})
               (goto-char {p1}))"
        ))
        .expect("setup copy mode");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 7.0, true, true)
            .expect("set vscroll 7");

        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);

        // Move point inside the viewport without redisplaying (as `line-move` does
        // before querying `pos-visible-in-window-p` / `posn-at-point`).
        eval.eval_str(&format!("(goto-char {p2})"))
            .expect("move point");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 7.0, true, true)
            .expect("keep vscroll 7");

        let fast_pos = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("fast Position query");
        assert_eq!(
            warm.query_body_cache_state,
            QueryBodyCacheState::Reused,
            "Position query after point move with unchanged :eval mode-line height and vscroll=7 must reuse published snapshot"
        );

        warm.query_body_cache_state = QueryBodyCacheState::Produced;
        let fast_vp = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                vp_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("fast Viewport query");
        assert_eq!(
            warm.query_body_cache_state,
            QueryBodyCacheState::Reused,
            "Viewport query after point move with unchanged :eval mode-line height and vscroll=7 must reuse published snapshot"
        );

        let fast_pos_rows = summarize(&fast_pos);
        let fast_pos_pt = fast_pos
            .geometry()
            .expect("fast pos geom")
            .point_for_buffer_pos(target);
        let fast_vp_end = fast_vp.end();
        let fast_vp_body: Vec<_> = summarize(&fast_vp)
            .into_iter()
            .filter(|r| r.4.is_some())
            .collect();

        // Negative check: an `after-string` overlay with an explicit `cursor`
        // property must NOT reuse the published snapshot when point moves, because
        // cursor-string geometry depends on point.
        eval.eval_str(&format!(
            "(progn
               (let ((ov (make-overlay {p2} {p2})))
                 (overlay-put ov 'after-string (propertize \"X\" 'cursor 1)))
               (goto-char {p1}))"
        ))
        .expect("add cursor-property overlay");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 7.0, true, true)
            .expect("keep vscroll 7");
        warm.layout_frame_rust(&mut eval, frame_id);

        eval.eval_str(&format!("(goto-char {p2})"))
            .expect("move point to cursor overlay");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 7.0, true, true)
            .expect("keep vscroll 7");
        let cursor_ov_pos = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("Position query with cursor-property overlay");
        assert_eq!(
            warm.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "after-string overlay with explicit `cursor` property must fail closed"
        );

        (
            fast_pos_rows,
            fast_pos_pt,
            fast_vp_end,
            fast_vp_body,
            summarize(&cursor_ov_pos),
        )
    };

    // 2. Canonical reference on a fresh evaluator with no published
    // `redisplay_snapshot`, guaranteeing `ref_pos` and `ref_vp` bypass
    // published-snapshot reuse and run canonical layout.
    let (ref_pos_rows, ref_pos_pt, ref_vp_end, ref_vp_body, ref_cursor_ov_rows) = {
        let (mut ref_eval, ref_frame_id, _ref_buf_id, ref_win_id) =
            incr_editing_frame(&text, 1200, 823);
        ref_eval
            .frame_manager_mut()
            .get_mut(ref_frame_id)
            .expect("ref frame")
            .set_window_system(Some(Value::symbol("neo")));
        apply_ghostel_props(&mut ref_eval);
        ref_eval
            .eval_str(&format!(
                "(progn
                   (setq mode-line-format '(:eval (format \"[Copy L%d]\" (line-number-at-pos))))
                   (let ((ov (make-overlay (point-max) (point-max))))
                     (overlay-put ov 'after-string (propertize \" \" 'face '(:inverse-video t))))
                   (set-window-start (selected-window) {start_pos})
                   (goto-char {p2}))"
            ))
            .expect("setup canonical copy mode");
        ref_eval
            .frame_manager_mut()
            .set_window_vscroll(ref_win_id, 7.0, true, true)
            .expect("set ref vscroll 7");

        let mut cold = crate::font::metrics::test_catalog::layout_engine();
        let ref_pos = cold
            .query_window_layout_with_policy(
                &mut ref_eval,
                ref_frame_id,
                ref_win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("canonical Position query");
        assert_eq!(
            cold.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "canonical Position reference must bypass published-snapshot reuse"
        );
        let ref_vp = cold
            .query_window_layout_with_policy(
                &mut ref_eval,
                ref_frame_id,
                ref_win_id,
                vp_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("canonical Viewport query");
        assert_eq!(
            cold.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "canonical Viewport reference must bypass published-snapshot reuse"
        );

        ref_eval
            .eval_str(&format!(
                "(let ((ov (make-overlay {p2} {p2})))
                   (overlay-put ov 'after-string (propertize \"X\" 'cursor 1)))"
            ))
            .expect("add ref cursor-property overlay");
        let mut cold2 = crate::font::metrics::test_catalog::layout_engine();
        let ref_cursor_ov = cold2
            .query_window_layout_with_policy(
                &mut ref_eval,
                ref_frame_id,
                ref_win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("canonical Position query with cursor-property overlay");
        assert_eq!(
            cold2.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "canonical cursor-overlay reference must bypass published-snapshot reuse"
        );

        (
            summarize(&ref_pos),
            ref_pos
                .geometry()
                .expect("ref pos geom")
                .point_for_buffer_pos(target),
            ref_vp.end(),
            summarize(&ref_vp)
                .into_iter()
                .filter(|r| r.4.is_some())
                .collect::<Vec<_>>(),
            summarize(&ref_cursor_ov),
        )
    };

    assert!(
        fast_pos_rows.len() >= ref_pos_rows.len(),
        "reused Position snapshot must cover at least canonical prefix rows"
    );
    assert_eq!(
        &fast_pos_rows[..ref_pos_rows.len()],
        &ref_pos_rows[..],
        "reused Position query prefix rows must match canonical exactly"
    );
    assert_eq!(
        fast_pos_pt, ref_pos_pt,
        "reused Position query point_for_buffer_pos(target) must match canonical exactly"
    );
    assert_eq!(
        fast_vp_end, ref_vp_end,
        "reused Viewport query end() must match canonical exactly"
    );
    assert_eq!(
        fast_vp_body, ref_vp_body,
        "reused Viewport query body rows must match canonical exactly"
    );
    assert_eq!(
        cursor_ov_rows, ref_cursor_ov_rows,
        "cursor-property overlay Position query must match canonical"
    );
}

#[test]
fn published_motion_reuse_fails_closed_on_show_trailing_whitespace_point_move() {
    let text = "hello   \nworld   \nthird\n";
    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(text, 640, 240);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.eval_str(
        "(progn
           (set (make-local-variable 'show-trailing-whitespace) t)
           (goto-char 9))",
    )
    .expect("setup show-trailing-whitespace");

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);

    // Unmoved point with `show-trailing-whitespace = t` can still reuse.
    let same_pos = engine
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            neovm_core::window::WindowLayoutQueryScope::Position {
                target: neovm_edit::buffer::LispCharPos1::new(9),
            },
            &RowsQueryPolicy::disabled(),
        )
        .expect("Position query at unmoved point");
    assert_eq!(
        engine.query_body_cache_state,
        QueryBodyCacheState::Reused,
        "Position query at unmoved point may still reuse when show-trailing-whitespace is t"
    );
    assert!(same_pos.geometry().is_some());

    // Move point off line 1 so line 1's trailing spaces change highlight state.
    // Both Position and Viewport must fail closed (`Produced`).
    eval.eval_str("(goto-char 18)")
        .expect("move point off line 1");
    let pos_target = neovm_edit::buffer::LispCharPos1::new(18);
    let pos_query = engine
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            neovm_core::window::WindowLayoutQueryScope::Position { target: pos_target },
            &RowsQueryPolicy::disabled(),
        )
        .expect("Position query");
    assert_eq!(
        engine.query_body_cache_state,
        QueryBodyCacheState::Produced,
        "Position query must fail closed when show-trailing-whitespace is t and point moved"
    );

    let vp_query = engine
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            neovm_core::window::WindowLayoutQueryScope::Viewport,
            &RowsQueryPolicy::disabled(),
        )
        .expect("Viewport query");
    assert_eq!(
        engine.query_body_cache_state,
        QueryBodyCacheState::Produced,
        "Viewport query must fail closed when show-trailing-whitespace is t and point moved"
    );
    assert_eq!(
        vp_query.geometry().expect("vp geom").rows[0].height,
        pos_query.geometry().expect("pos geom").rows[0].height
    );
}

#[test]
fn published_motion_reuse_fails_closed_on_in_place_mutated_display_cons_spec() {
    let text = "ab\ncd\nef\n";
    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(text, 640, 240);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.eval_str(
        "(progn
           (setq test-mut-space-spec (list 'space :width 2))
           (put-text-property 1 2 'display test-mut-space-spec)
           (goto-char 1))",
    )
    .expect("install mutable display spec");

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);
    let before_end_x = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .redisplay_snapshot(win_id)
        .expect("published snapshot")
        .rows[0]
        .end_x;

    // Mutate the cons cell in place without touching buffer modification ticks.
    eval.eval_str("(progn (setcar (cdr (cdr test-mut-space-spec)) 12) (goto-char 4))")
        .expect("mutate cons display spec in place");

    let pos_query = engine
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            neovm_core::window::WindowLayoutQueryScope::Position {
                target: neovm_edit::buffer::LispCharPos1::new(4),
            },
            &RowsQueryPolicy::disabled(),
        )
        .expect("Position query after cons mutation");
    assert_eq!(
        engine.query_body_cache_state,
        QueryBodyCacheState::Produced,
        "Position query must fail closed when a cons display spec was mutated in place"
    );
    let after_end_x = pos_query.geometry().expect("pos geom").rows[0].end_x;
    assert!(
        after_end_x > before_end_x,
        "Position row 0 width ({after_end_x}) must reflect mutated :width 12 (was {before_end_x})"
    );

    let vp_query = engine
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            neovm_core::window::WindowLayoutQueryScope::Viewport,
            &RowsQueryPolicy::disabled(),
        )
        .expect("Viewport query after cons mutation");
    assert_eq!(
        engine.query_body_cache_state,
        QueryBodyCacheState::Produced,
        "Viewport query must fail closed when a cons display spec was mutated in place"
    );
    assert_eq!(
        vp_query.geometry().expect("vp geom").rows[0].end_x,
        after_end_x
    );
}

#[test]
fn published_motion_reuse_position_uses_prefix_fontification_and_rejects_nonzero_hscroll() {
    let text = "line01-abcdefghij\nline02-abcdefghij\nline03-abcdefghij\nline04-abcdefghij\n";
    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(text, 640, 240);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    // First two lines are fontified, lines 3-4 are not; fontification-functions is active.
    eval.eval_str(
        "(progn
           (set (make-local-variable 'fontification-functions) (list (lambda (_pos) nil)))
           (put-text-property 1 37 'fontified t)
           (goto-char 1))",
    )
    .expect("setup partial fontification");

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);

    // Move point inside the fontified prefix (line 2).
    // Position uses PrefixThrough(target) and reuses; Viewport uses EntireSnapshot and fails closed.
    eval.eval_str("(goto-char 19)").expect("move to line 2");
    let _pos = engine
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            neovm_core::window::WindowLayoutQueryScope::Position {
                target: neovm_edit::buffer::LispCharPos1::new(19),
            },
            &RowsQueryPolicy::disabled(),
        )
        .expect("Position in fontified prefix");
    assert_eq!(
        engine.query_body_cache_state,
        QueryBodyCacheState::Reused,
        "Position query targeting fontified prefix must reuse under FontificationSpan::PrefixThrough"
    );

    let _vp = engine
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            neovm_core::window::WindowLayoutQueryScope::Viewport,
            &RowsQueryPolicy::disabled(),
        )
        .expect("Viewport with unfontified tail");
    assert_eq!(
        engine.query_body_cache_state,
        QueryBodyCacheState::Produced,
        "Viewport query must fail closed when tail rows remain unfontified"
    );

    // Non-zero hscroll must fail closed for Position published-snapshot reuse.
    eval.eval_str(
        "(progn
           (set (make-local-variable 'fontification-functions) nil)
           (set (make-local-variable 'truncate-lines) t)
           (set-window-hscroll (selected-window) 4)
           (goto-char 1))",
    )
    .expect("enable hscroll");
    engine.layout_frame_rust(&mut eval, frame_id);
    eval.eval_str("(goto-char 19)").expect("move with hscroll");
    let _hscroll_pos = engine
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            neovm_core::window::WindowLayoutQueryScope::Position {
                target: neovm_edit::buffer::LispCharPos1::new(19),
            },
            &RowsQueryPolicy::disabled(),
        )
        .expect("Position with nonzero hscroll");
    assert_eq!(
        engine.query_body_cache_state,
        QueryBodyCacheState::Produced,
        "Position query must fail closed when window hscroll is non-zero"
    );
}

#[test]
fn published_motion_reuse_fails_closed_on_nested_expr_prefix_face_and_line_spacing_mutations() {
    // Regression tests covering nested expression cons cells in `(space :width EXPR)`
    // and `(min-width EXPR)`, `line-prefix` cons `(space ...)`, buffer cons `face`
    // plists, and cons `line-spacing` `(FACE . FACTOR)` mutated in place without
    // bumping buffer ticks.
    struct Case {
        name: &'static str,
        setup: &'static str,
        mutate: &'static str,
        check_height: bool,
    }
    let cases = [
        Case {
            name: "space-nested-expr",
            setup: "(progn (setq test-expr (list 20)) (put-text-property 1 2 'display (list 'space :width test-expr)) (goto-char 1))",
            mutate: "(progn (setcar test-expr 200) (goto-char 4))",
            check_height: false,
        },
        Case {
            name: "min-width-nested-expr",
            setup: "(progn (setq test-mw (list 20)) (put-text-property 1 2 'display (list 'min-width test-mw)) (goto-char 1))",
            mutate: "(progn (setcar test-mw 200) (goto-char 4))",
            check_height: false,
        },
        Case {
            name: "line-prefix-space-cons",
            setup: "(progn (setq test-lp (list 'space :width 2)) (put-text-property 1 4 'line-prefix test-lp) (goto-char 1))",
            mutate: "(progn (setcar (cdr (cdr test-lp)) 14) (goto-char 4))",
            check_height: false,
        },
        Case {
            name: "buffer-face-plist-cons",
            setup: "(progn (setq test-face (list :box (list :line-width 1))) (put-text-property 1 3 'face test-face) (goto-char 1))",
            mutate: "(progn (setcar (cdr (car (cdr test-face))) 12) (goto-char 4))",
            check_height: true,
        },
        Case {
            name: "line-spacing-cons",
            setup: "(progn (setq test-ls (cons nil 0.0)) (put-text-property 1 4 'line-spacing test-ls) (goto-char 1))",
            mutate: "(progn (setcdr test-ls 2.0) (goto-char 4))",
            check_height: true,
        },
    ];

    for case in cases {
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame("ab\ncd\nef\n", 640, 240);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(case.setup).expect(case.name);

        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        engine.layout_frame_rust(&mut eval, frame_id);
        let before = eval
            .frame_manager()
            .get(frame_id)
            .expect("frame")
            .redisplay_snapshot(win_id)
            .expect("published snapshot")
            .rows[0]
            .clone();

        eval.eval_str(case.mutate).expect(case.name);

        let pos_query = engine
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                neovm_core::window::WindowLayoutQueryScope::Position {
                    target: neovm_edit::buffer::LispCharPos1::new(4),
                },
                &RowsQueryPolicy::disabled(),
            )
            .expect(case.name);
        assert_eq!(
            engine.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "case {}: Position must fail closed after in-place cons mutation",
            case.name
        );
        let after = &pos_query.geometry().expect(case.name).rows[0];
        if case.check_height {
            assert!(
                after.height > before.height,
                "case {}: row 0 height ({}) must increase over published ({})",
                case.name,
                after.height,
                before.height
            );
        } else {
            assert!(
                after.end_x > before.end_x,
                "case {}: row 0 end_x ({}) must increase over published ({})",
                case.name,
                after.end_x,
                before.end_x
            );
        }

        let vp_query = engine
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                neovm_core::window::WindowLayoutQueryScope::Viewport,
                &RowsQueryPolicy::disabled(),
            )
            .expect(case.name);
        assert_eq!(
            engine.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "case {}: Viewport must fail closed after in-place cons mutation",
            case.name
        );
        let vp_row0 = &vp_query.geometry().expect(case.name).rows[0];
        assert_eq!(vp_row0.height, after.height, "case {}", case.name);
        assert_eq!(vp_row0.end_x, after.end_x, "case {}", case.name);
    }
}

#[test]
fn pixel_scroll_vscroll_changes_use_scroll_replay_with_exact_parity() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let cases = [
        (
            "pure_vscroll_down",
            1400usize,
            0.0f64,
            1400usize,
            14.0f64,
            1410usize,
        ),
        (
            "forward_with_vscroll",
            1400usize,
            14.0f64,
            1402usize,
            5.0f64,
            1412usize,
        ),
        (
            "backward_with_vscroll",
            1402usize,
            5.0f64,
            1400usize,
            16.0f64,
            1410usize,
        ),
        (
            "pure_vscroll_up",
            1400usize,
            16.0f64,
            1400usize,
            3.0f64,
            1410usize,
        ),
    ];

    for (label, start0, vs0, start1, vs1, pt_line) in cases {
        let s0 = line_starts[start0];
        let s1 = line_starts[start1];
        let pt = line_starts[pt_line];

        let (inc_trace, stats, post_pos_rows, post_vp_end) = {
            let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
            eval.frame_manager_mut()
                .get_mut(frame_id)
                .expect("frame")
                .set_window_system(Some(Value::symbol("neo")));
            apply_ghostel_props(&mut eval);
            eval.eval_str(&format!(
                "(progn
                   (setq mode-line-format '(:eval (format \"[Copy L%d]\" (line-number-at-pos))))
                   (let ((ov (make-overlay (point-max) (point-max))))
                     (overlay-put ov 'after-string (propertize \" \" 'face '(:inverse-video t))))
                   (set-window-start (selected-window) {s0})
                   (goto-char {pt}))"
            ))
            .expect("setup initial scroll state");
            eval.frame_manager_mut()
                .set_window_vscroll(win_id, vs0, true, true)
                .expect("set initial vscroll");
            let mut engine = crate::font::metrics::test_catalog::layout_engine();
            engine.layout_frame_rust(&mut eval, frame_id);

            eval.eval_str(&format!(
                "(progn (set-window-start (selected-window) {s1}) (goto-char {pt}))"
            ))
            .expect("apply pixel scroll");
            eval.frame_manager_mut()
                .set_window_vscroll(win_id, vs1, true, true)
                .expect("set target vscroll");
            engine.layout_frame_rust(&mut eval, frame_id);
            let stats = engine.last_layout_stats().clone();
            let trace = selected_window_layout_trace(&eval, &engine, frame_id);

            // Verify #1242 published-snapshot Position & Viewport queries agree
            // immediately after a vscroll ScrollReplay.
            let target = neovm_edit::buffer::LispCharPos1::new(pt as i64);
            let pos = engine
                .query_window_layout_with_policy(
                    &mut eval,
                    frame_id,
                    win_id,
                    neovm_core::window::WindowLayoutQueryScope::Position { target },
                    &RowsQueryPolicy::disabled(),
                )
                .expect("post-scroll Position query");
            let vp = engine
                .query_window_layout_with_policy(
                    &mut eval,
                    frame_id,
                    win_id,
                    neovm_core::window::WindowLayoutQueryScope::Viewport,
                    &RowsQueryPolicy::disabled(),
                )
                .expect("post-scroll Viewport query");
            let pos_rows: Vec<_> = pos
                .geometry()
                .expect("pos geom")
                .rows
                .iter()
                .map(|r| (r.row, r.y, r.height, r.start_buffer_pos, r.end_buffer_pos))
                .collect();
            (trace, stats, pos_rows, vp.end())
        };

        let (ref_trace, ref_pos_rows, ref_vp_end) = {
            let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
            eval.frame_manager_mut()
                .get_mut(frame_id)
                .expect("frame")
                .set_window_system(Some(Value::symbol("neo")));
            apply_ghostel_props(&mut eval);
            eval.eval_str(&format!(
                "(progn
                   (setq mode-line-format '(:eval (format \"[Copy L%d]\" (line-number-at-pos))))
                   (let ((ov (make-overlay (point-max) (point-max))))
                     (overlay-put ov 'after-string (propertize \" \" 'face '(:inverse-video t))))
                   (set-window-start (selected-window) {s1})
                   (goto-char {pt}))"
            ))
            .expect("setup ref state");
            eval.frame_manager_mut()
                .set_window_vscroll(win_id, vs1, true, true)
                .expect("set ref vscroll");
            let mut fresh = crate::font::metrics::test_catalog::layout_engine();
            fresh.layout_frame_rust(&mut eval, frame_id);
            let trace = selected_window_layout_trace(&eval, &fresh, frame_id);

            let target = neovm_edit::buffer::LispCharPos1::new(pt as i64);
            let mut cold = crate::font::metrics::test_catalog::layout_engine();
            let pos = cold
                .query_window_layout_with_policy(
                    &mut eval,
                    frame_id,
                    win_id,
                    neovm_core::window::WindowLayoutQueryScope::Position { target },
                    &RowsQueryPolicy::disabled(),
                )
                .expect("ref Position query");
            let vp = cold
                .query_window_layout_with_policy(
                    &mut eval,
                    frame_id,
                    win_id,
                    neovm_core::window::WindowLayoutQueryScope::Viewport,
                    &RowsQueryPolicy::disabled(),
                )
                .expect("ref Viewport query");
            let pos_rows: Vec<_> = pos
                .geometry()
                .expect("ref pos geom")
                .rows
                .iter()
                .map(|r| (r.row, r.y, r.height, r.start_buffer_pos, r.end_buffer_pos))
                .collect();
            (trace, pos_rows, vp.end())
        };

        assert_eq!(
            stats.scroll_windows, 1,
            "{label}: pixel-scroll vscroll transition must classify as LayoutClass::Scroll, got {stats:?}"
        );
        assert!(
            stats.relaid_body_rows <= 3 && stats.reused_shifted_rows >= 30,
            "{label}: expected <=3 relaid rows and >=30 reused_shifted_rows, got {stats:?}"
        );
        assert_eq!(
            inc_trace, ref_trace,
            "{label}: pixel-scroll ScrollReplay must match full layout bit-for-bit"
        );
        assert_eq!(
            &post_pos_rows[..ref_pos_rows.len()],
            &ref_pos_rows[..],
            "{label}: post-ScrollReplay Position query must match canonical"
        );
        assert_eq!(
            post_vp_end, ref_vp_end,
            "{label}: post-ScrollReplay Viewport end must match canonical"
        );
    }

    // Near EOB with `indicate-empty-lines` enabled, shifting `vscroll` up and down
    // must never leave overhanging filler rows and must match full layout bit-for-bit.
    let eob_start = line_starts[1482];
    let eob_pt = line_starts[1488];
    for (label, vs0, vs1) in [
        ("eob_vscroll_down", 0.0f64, 12.0f64),
        ("eob_vscroll_up", 12.0f64, 3.0f64),
    ] {
        let (inc_trace, stats) = {
            let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
            eval.frame_manager_mut()
                .get_mut(frame_id)
                .expect("frame")
                .set_window_system(Some(Value::symbol("neo")));
            eval.eval_str(&format!(
                "(progn
                   (setq indicate-empty-lines t)
                   (set-window-start (selected-window) {eob_start})
                   (goto-char {eob_pt}))"
            ))
            .expect("setup eob vscroll");
            eval.frame_manager_mut()
                .set_window_vscroll(win_id, vs0, true, true)
                .expect("set vs0");
            let mut engine = crate::font::metrics::test_catalog::layout_engine();
            engine.layout_frame_rust(&mut eval, frame_id);

            eval.frame_manager_mut()
                .set_window_vscroll(win_id, vs1, true, true)
                .expect("set vs1");
            engine.layout_frame_rust(&mut eval, frame_id);
            (
                selected_window_layout_trace(&eval, &engine, frame_id),
                engine.last_layout_stats().clone(),
            )
        };
        let ref_trace = {
            let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
            eval.frame_manager_mut()
                .get_mut(frame_id)
                .expect("frame")
                .set_window_system(Some(Value::symbol("neo")));
            eval.eval_str(&format!(
                "(progn
                   (setq indicate-empty-lines t)
                   (set-window-start (selected-window) {eob_start})
                   (goto-char {eob_pt}))"
            ))
            .expect("setup ref eob vscroll");
            eval.frame_manager_mut()
                .set_window_vscroll(win_id, vs1, true, true)
                .expect("set ref vs1");
            let mut fresh = crate::font::metrics::test_catalog::layout_engine();
            fresh.layout_frame_rust(&mut eval, frame_id);
            selected_window_layout_trace(&eval, &fresh, frame_id)
        };
        assert_eq!(
            stats.scroll_windows, 1,
            "{label}: expected ScrollReplay near EOB with indicate-empty-lines, got {stats:?}"
        );
        assert_eq!(
            inc_trace, ref_trace,
            "{label}: indicate-empty-lines vscroll replay must match full layout bit-for-bit"
        );
    }
}

#[test]
fn pixel_scroll_vscroll_hardening_edge_cases_match_full_layout_bit_for_bit() {
    // 1. EOB after-string overlay visible on screen + indicate-empty-lines + vscroll change
    //    must NOT duplicate the EOB overlay onto a second row.
    // 2. Buffer without a trailing newline + indicate-empty-lines + vscroll change
    //    must NOT emit a phantom extra EOB row.
    // 3. Backward scroll + vscroll change near EOB with indicate-empty-lines
    //    must NOT leave overhanging filler rows.
    // 4. Header-line + tab-line + vscroll change must preserve exact chrome offsets.
    // 5. TTY window + vscroll change must fail closed (`ShrinkViewport`) with exact parity.
    // 6. `display-line-numbers` + vscroll + point motion must fail closed with exact parity.
    let run_pair = |label: &str,
                    text: &str,
                    gui: bool,
                    setup_lisp: &str,
                    vs0: f64,
                    step_lisp: &str,
                    vs1: f64,
                    expect_scroll: Option<usize>| {
        let (inc_trace, stats) = {
            let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(text, 800, 320);
            if gui {
                eval.frame_manager_mut()
                    .get_mut(frame_id)
                    .expect("frame")
                    .set_window_system(Some(Value::symbol("neo")));
            }
            eval.eval_str(setup_lisp).expect(label);
            eval.frame_manager_mut()
                .set_window_vscroll(win_id, vs0, true, true)
                .expect("set vs0");
            let mut engine = crate::font::metrics::test_catalog::layout_engine();
            engine.layout_frame_rust(&mut eval, frame_id);

            eval.eval_str(step_lisp).expect(label);
            eval.frame_manager_mut()
                .set_window_vscroll(win_id, vs1, true, true)
                .expect("set vs1");
            engine.layout_frame_rust(&mut eval, frame_id);
            (
                selected_window_layout_trace(&eval, &engine, frame_id),
                engine.last_layout_stats().clone(),
            )
        };
        let ref_trace = {
            let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(text, 800, 320);
            if gui {
                eval.frame_manager_mut()
                    .get_mut(frame_id)
                    .expect("frame")
                    .set_window_system(Some(Value::symbol("neo")));
            }
            eval.eval_str(setup_lisp).expect(label);
            eval.eval_str(step_lisp).expect(label);
            eval.frame_manager_mut()
                .set_window_vscroll(win_id, vs1, true, true)
                .expect("set ref vs1");
            let mut fresh = crate::font::metrics::test_catalog::layout_engine();
            fresh.layout_frame_rust(&mut eval, frame_id);
            selected_window_layout_trace(&eval, &fresh, frame_id)
        };
        if let Some(expected_scroll) = expect_scroll {
            assert_eq!(
                stats.scroll_windows, expected_scroll,
                "{label}: unexpected scroll_windows count, stats={stats:?}"
            );
        }
        assert_eq!(
            inc_trace, ref_trace,
            "{label}: vscroll transition must match full layout bit-for-bit"
        );
    };

    // Case 1: EOB after-string overlay visible on screen + indicate-empty-lines.
    run_pair(
        "eob_overlay_visible_vscroll",
        "line1\nline2\nline3\nline4\nline5\n",
        true,
        "(progn
           (setq indicate-empty-lines t)
           (let ((ov (make-overlay (point-max) (point-max))))
             (overlay-put ov 'after-string (propertize \"EOF\" 'face '(:inverse-video t))))
           (goto-char 7))",
        0.0,
        "(goto-char 13)",
        10.0,
        Some(0),
    );

    // Case 2: No trailing newline + indicate-empty-lines + vscroll change.
    run_pair(
        "no_trailing_newline_vscroll",
        "alpha\nbeta\ngamma\ndelta",
        true,
        "(progn (setq indicate-empty-lines t) (goto-char 7))",
        0.0,
        "(goto-char 7)",
        10.0,
        Some(0),
    );

    // Case 3: Backward scroll + vscroll change near EOB with indicate-empty-lines.
    run_pair(
        "backward_eob_indicate_empty_lines_vscroll",
        "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\n",
        true,
        "(progn (setq indicate-empty-lines t) (set-window-start (selected-window) 7) (goto-char 10))",
        10.0,
        "(progn (set-window-start (selected-window) 1) (goto-char 10))",
        4.0,
        Some(0),
    );

    // Case 4: Header-line + tab-line + vscroll change on a tall buffer.
    let mut tall = String::new();
    for i in 0..40 {
        tall.push_str(&format!("row-{i:02} content line\n"));
    }
    run_pair(
        "header_and_tab_line_vscroll",
        &tall,
        true,
        "(progn
           (setq header-line-format \" Header \")
           (setq tab-line-format \" Tab \")
           (goto-char 80))",
        0.0,
        "(goto-char 80)",
        12.0,
        Some(1),
    );

    // Case 5: TTY window (`VscrollMode::ShrinkViewport`) must never shift rows.
    run_pair(
        "tty_vscroll_fails_closed",
        &tall,
        false,
        "(goto-char 80)",
        0.0,
        "(goto-char 80)",
        1.0,
        Some(0),
    );

    // Case 6: `display-line-numbers` ('relative and t) + vscroll + point motion must fail closed.
    run_pair(
        "display_line_numbers_relative_vscroll_fails_closed",
        &tall,
        true,
        "(progn
           (set (make-local-variable 'display-line-numbers) 'relative)
           (goto-char 80))",
        0.0,
        "(goto-char 100)",
        10.0,
        Some(0),
    );
    run_pair(
        "display_line_numbers_absolute_vscroll_fails_closed",
        &tall,
        true,
        "(progn
           (set (make-local-variable 'display-line-numbers) t)
           (goto-char 80))",
        0.0,
        "(goto-char 100)",
        10.0,
        Some(0),
    );

    // Case 7: `line-prefix` (both buffer-local and text-property) near EOB with
    // `indicate-empty-lines` + vscroll change must preserve `beyond_accessible_end_line_prefix`.
    run_pair(
        "line_prefix_var_near_eob_vscroll",
        "l1\nl2\nl3\nl4\n",
        true,
        "(progn
           (setq indicate-empty-lines t)
           (set (make-local-variable 'line-prefix) \">> \")
           (goto-char 4))",
        0.0,
        "(goto-char 4)",
        10.0,
        Some(0),
    );
    run_pair(
        "line_prefix_text_prop_near_eob_vscroll",
        "l1\nl2\nl3\nl4\n",
        true,
        "(progn
           (setq indicate-empty-lines t)
           (put-text-property 1 (point-max) 'line-prefix \">> \")
           (goto-char 4))",
        0.0,
        "(goto-char 4)",
        10.0,
        None,
    );
}

#[test]
#[ignore = "manual headless benchmark for pixel-scroll-precision in ghostel copy mode"]
fn pixel_scroll_copy_mode_bench() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    apply_ghostel_props(&mut eval);

    let mut cur_line = 1420usize;
    let mut cur_vscroll = 0i32;
    let row_h = 23i32;
    let init_start = line_starts[cur_line];
    let init_pt = line_starts[cur_line + 10];
    eval.eval_str(&format!(
        "(progn
           (setq mode-line-format '(:eval (format \"[Copy L%d]\" (line-number-at-pos))))
           (let ((ov (make-overlay (point-max) (point-max))))
             (overlay-put ov 'after-string (propertize \" \" 'face '(:inverse-video t))))
           (set-window-start (selected-window) {init_start})
           (goto-char {init_pt}))"
    ))
    .expect("setup copy mode");

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);

    let steps = 40usize;
    let mut scroll_wins = 0usize;
    let mut full_wins = 0usize;
    let mut total_relaid = 0usize;
    let mut total_reused = 0usize;
    let t0 = Instant::now();
    for step in 0..steps {
        let delta_px = if step < 20 { -14 } else { 14 };
        cur_vscroll += delta_px;
        while cur_vscroll < 0 {
            cur_line = cur_line.saturating_sub(1);
            cur_vscroll += row_h;
        }
        while cur_vscroll >= row_h {
            cur_line += 1;
            cur_vscroll -= row_h;
        }
        let s = line_starts[cur_line];
        let pt = line_starts[cur_line + 10];
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {s}) (goto-char {pt}))"
        ))
        .expect("scroll step");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, f64::from(cur_vscroll), true, true)
            .expect("set vscroll");
        engine.layout_frame_rust(&mut eval, frame_id);
        let st = engine.last_layout_stats();
        scroll_wins += st.scroll_windows;
        full_wins += st.full_windows;
        total_relaid += st.relaid_body_rows;
        total_reused += st.reused_rows + st.reused_shifted_rows;
    }
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "pixel_scroll_copy_mode_bench ({steps} frames): total={elapsed_ms:.2} ms ({:.3} ms/frame), scroll_windows={scroll_wins}, full_windows={full_wins}, relaid_rows={total_relaid}, reused_rows={total_reused}",
        elapsed_ms / steps as f64
    );
}

#[test]
fn shifted_position_reuse_matches_canonical_point_and_body_rows_across_scroll_directions() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[1420];
    let start_fwd = line_starts[1422];
    let start_bwd = line_starts[1418];
    let pt_pos = line_starts[1430];
    let target = neovm_edit::buffer::LispCharPos1::new(pt_pos as i64);
    let pos_scope = neovm_core::window::WindowLayoutQueryScope::Position { target };

    let extract = |q: &neovm_core::window::WindowLayoutQuery| {
        let geom = q.geometry().expect("geom");
        let pt = geom.point_for_buffer_pos(target).expect("target point");
        let body_pos = geom.text_body_position(pt.row, pt.y);
        (pt, body_pos)
    };

    let (fast_vs, fast_fwd, fast_bwd) = {
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        apply_ghostel_props(&mut eval);
        eval.eval_str(&format!(
            "(progn
               (setq mode-line-format '(:eval (format \"[Copy L%d]\" (line-number-at-pos))))
               (let ((ov (make-overlay (point-max) (point-max))))
                 (overlay-put ov 'after-string (propertize \" \" 'face '(:inverse-video t))))
               (set-window-start (selected-window) {start0})
               (goto-char {pt_pos}))"
        ))
        .expect("setup");

        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);

        // (a) Pure vscroll content shift.
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 14.0, true, true)
            .expect("set vscroll 14");
        let q_vs = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("vscroll Position");
        assert_eq!(warm.query_body_cache_state, QueryBodyCacheState::Reused);
        let g_vs = q_vs.geometry().expect("vs geom");
        assert!(g_vs.logical_cursor.is_none());
        assert!(g_vs.phys_cursor.is_none());
        assert!(g_vs.window_end_record.is_none());
        assert!(g_vs.posn_matrix.is_none());

        // (b) Forward window-start + vscroll shift.
        eval.eval_str(&format!(
            "(set-window-start (selected-window) {start_fwd} t)"
        ))
        .expect("fwd start");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 5.0, true, true)
            .expect("set vscroll 5");
        let q_fwd = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("fwd Position");
        assert_eq!(warm.query_body_cache_state, QueryBodyCacheState::Reused);

        // (c) Backward window-start + vscroll after PixelsGeometry populates QueryCache.
        let pg_scope = neovm_core::window::WindowLayoutQueryScope::PixelsGeometry {
            start: neovm_edit::buffer::LispCharPos1::new(start_bwd as i64),
            height: std::num::NonZeroUsize::new(64).expect("non-zero"),
        };
        let _ = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pg_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("PixelsGeometry prefix");
        eval.eval_str(&format!(
            "(set-window-start (selected-window) {start_bwd} t)"
        ))
        .expect("bwd start");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 9.0, true, true)
            .expect("set vscroll 9");
        let q_bwd = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("bwd Position");
        assert_eq!(warm.query_body_cache_state, QueryBodyCacheState::Reused);

        (extract(&q_vs), extract(&q_fwd), extract(&q_bwd))
    };

    let canonical = |start: usize, vs: f64| {
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        apply_ghostel_props(&mut eval);
        eval.eval_str(&format!(
            "(progn
               (setq mode-line-format '(:eval (format \"[Copy L%d]\" (line-number-at-pos))))
               (let ((ov (make-overlay (point-max) (point-max))))
                 (overlay-put ov 'after-string (propertize \" \" 'face '(:inverse-video t))))
               (set-window-start (selected-window) {start} t)
               (goto-char {pt_pos}))"
        ))
        .expect("ref setup");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, vs, true, true)
            .expect("ref vscroll");
        let mut cold = crate::font::metrics::test_catalog::layout_engine();
        let q = cold
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("ref Position");
        assert_eq!(cold.query_body_cache_state, QueryBodyCacheState::Produced);
        extract(&q)
    };

    assert_eq!(
        fast_vs,
        canonical(start0, 14.0),
        "pure vscroll Position + body_rows must match canonical"
    );
    assert_eq!(
        fast_fwd,
        canonical(start_fwd, 5.0),
        "forward scroll Position + body_rows must match canonical"
    );
    assert_eq!(
        fast_bwd,
        canonical(start_bwd, 9.0),
        "backward scroll Position + body_rows must match canonical"
    );
}

#[test]
fn row_geometry_cache_slice_reuses_cached_rows_and_preserves_full_presentation() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    // Keep point far outside [100..115].
    eval.eval_str(&format!("(goto-char {})", line_starts[500]))
        .expect("goto");

    let start_wide = neovm_edit::buffer::LispCharPos1::new(line_starts[100] as i64);
    let start_slice = neovm_edit::buffer::LispCharPos1::new(line_starts[103] as i64);
    let slice_scope = neovm_core::window::WindowLayoutQueryScope::RowGeometry {
        start: start_slice,
        count: std::num::NonZeroUsize::new(4).expect("non-zero"),
    };

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    let _ = warm
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            neovm_core::window::WindowLayoutQueryScope::Rows {
                start: start_wide,
                count: std::num::NonZeroUsize::new(10).expect("non-zero"),
            },
            &RowsQueryPolicy::disabled(),
        )
        .expect("wide Rows");
    let sliced = warm
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            slice_scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("sliced RowGeometry");
    assert_eq!(
        warm.query_body_cache_state,
        QueryBodyCacheState::Reused,
        "RowGeometry starting at a certified interior restart row must slice QueryCache"
    );
    let sliced_geom = sliced.geometry().expect("sliced geom");
    assert_eq!(
        sliced_geom.content_kind,
        neovm_core::window::SnapshotContentKind::FullPresentation,
        "GUI RowGeometry slice must preserve FullPresentation"
    );
    assert!(
        sliced_geom.point_for_buffer_pos(start_slice).is_some(),
        "GUI RowGeometry slice with FullPresentation must retain shifted points"
    );
    assert_eq!(sliced_geom.body_rows.len(), 4);

    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    let canonical = cold
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            slice_scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("canonical RowGeometry");
    assert_eq!(cold.query_body_cache_state, QueryBodyCacheState::Produced);
    let canon_geom = canonical.geometry().expect("canon geom");
    assert_eq!(sliced.end(), canonical.end());
    assert_eq!(sliced_geom.rows, canon_geom.rows);
    assert_eq!(sliced_geom.body_rows, canon_geom.body_rows);
    assert_eq!(
        sliced_geom.point_for_buffer_pos(start_slice),
        canon_geom.point_for_buffer_pos(start_slice)
    );
}

#[test]
fn shifted_position_reuse_rejects_inplace_overlay_face_mutation_and_tty_shrink_viewport() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[1420];
    let pt_pos = line_starts[1430];
    let target = neovm_edit::buffer::LispCharPos1::new(pt_pos as i64);
    let pos_scope = neovm_core::window::WindowLayoutQueryScope::Position { target };

    // 1. In-place mutation of an overlay face plist cons cell must invalidate
    // `CursorSourceDependencies` and force canonical layout.
    {
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(&format!(
            "(progn
               (setq neo-face-plist (list :height 1.0))
               (let ((ov (make-overlay {start0} {pt_pos})))
                 (overlay-put ov 'face neo-face-plist))
               (set-window-start (selected-window) {start0})
               (goto-char {pt_pos}))"
        ))
        .expect("setup");
        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        engine.layout_frame_rust(&mut eval, frame_id);
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 6.0, true, true)
            .expect("vscroll");
        eval.eval_str("(setcar (cdr neo-face-plist) 2.5)")
            .expect("mutate face plist in place");
        let _ = engine
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("Position after face mutation");
        assert_eq!(
            engine.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "in-place overlay face plist mutation must invalidate shifted Position reuse"
        );
    }

    // 2. TTY frame (`VscrollMode::ShrinkViewport`) with non-zero vscroll must
    // not vertically shift rows via the GUI shifted Position reuse path.
    {
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 120, 40);
        eval.eval_str(&format!(
            "(progn
               (set-window-start (selected-window) {start0})
               (goto-char {pt_pos}))"
        ))
        .expect("tty setup");
        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        engine.layout_frame_rust(&mut eval, frame_id);
        {
            let frame = eval
                .frame_manager_mut()
                .get_mut(frame_id)
                .expect("tty frame");
            if let Some(neovm_core::window::Window::Leaf { vscroll, .. }) =
                frame.find_window_mut(win_id)
            {
                *vscroll = -1;
            }
            frame.remove_redisplay_snapshot(win_id);
        }
        let _ = engine
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("tty Position");
        assert_eq!(
            engine.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "TTY ShrinkViewport vscroll must not reuse GUI shifted Position path"
        );
    }

    // 3. GUI minibuffer window (`VscrollMode::ShrinkViewport`) with non-zero
    // vscroll via `set_window_vscroll` must likewise decline shifted reuse.
    {
        let (mut eval, frame_id, _buf_id, _win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        let mini_id = eval
            .frame_manager()
            .get(frame_id)
            .expect("frame")
            .minibuffer_window
            .expect("minibuffer window");
        eval.eval_str(
            "(save-current-buffer
               (set-buffer (window-buffer (minibuffer-window)))
               (erase-buffer)
               (insert \"mini line 1\\nmini line 2\\nmini line 3\\n\")
               (goto-char 1))",
        )
        .expect("minibuffer setup");
        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        engine.layout_frame_rust(&mut eval, frame_id);
        eval.frame_manager_mut()
            .set_window_vscroll(mini_id, 6.0, true, true)
            .expect("minibuffer vscroll");
        let _ = engine
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                mini_id,
                neovm_core::window::WindowLayoutQueryScope::Position {
                    target: neovm_edit::buffer::LispCharPos1::new(1),
                },
                &RowsQueryPolicy::disabled(),
            )
            .expect("minibuffer Position");
        assert_eq!(
            engine.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "GUI minibuffer ShrinkViewport vscroll must not reuse shifted Position path"
        );
    }
}

#[test]
fn end_to_end_backward_pixel_scroll_and_pos_visible_reuse_matches_canonical() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[1420];
    let start_bwd = line_starts[1417];
    let pt_pos = line_starts[1428];

    let run = |warm_first: bool| {
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        apply_ghostel_props(&mut eval);
        eval.eval_str(&format!(
            "(progn
               (setq mode-line-format '(:eval (format \"[Copy L%d]\" (line-number-at-pos))))
               (let ((ov (make-overlay (point-max) (point-max))))
                 (overlay-put ov 'after-string (propertize \" \" 'face '(:inverse-video t))))
               (set-window-start (selected-window) {start0})
               (goto-char {pt_pos}))"
        ))
        .expect("setup");

        let reused_position = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reused_position_cb = std::sync::Arc::clone(&reused_position);
        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        if warm_first {
            engine.layout_frame_rust(&mut eval, frame_id);
        }
        eval.install_window_layout_query(move |eval, frame, window, scope| {
            let is_position = matches!(
                scope,
                neovm_core::window::WindowLayoutQueryScope::Position { .. }
            );
            match engine.query_window_layout_with_policy(
                eval,
                frame,
                window,
                scope,
                &RowsQueryPolicy::disabled(),
            ) {
                Ok(query) => {
                    if is_position && engine.query_body_cache_state == QueryBodyCacheState::Reused {
                        reused_position_cb.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    neovm_core::window::WindowLayoutQueryOutcome::Ready(query)
                }
                Err(err) => neovm_core::window::WindowLayoutQueryOutcome::Failed(err),
            }
        })
        .expect("install layout query");

        // Backward pixel measurement from window-start (matching
        // `pixel-scroll-precision-scroll-down`, exercising `PixelsGeometry` +
        // `backtrack_for_pixel_delta` + `QueryCache` population) followed by
        // `set-window-start` + `set-window-vscroll` + `pos-visible-in-window-p`
        // + `posn-at-point` (exercising shifted retained `Position` reuse).
        let extent_start = eval
            .eval_str(&format!(
                "(nth 2 (window-text-pixel-size (selected-window) (cons {start0} -60) {start0} nil nil nil t))"
            ))
            .expect("backward window-text-pixel-size")
            .as_fixnum()
            .expect("backward start fixnum");
        assert!(
            extent_start < start0 as i64 && extent_start >= line_starts[1414] as i64,
            "unexpected backward pixel start {extent_start} for start0={start0}"
        );
        let _ = start_bwd;
        eval.eval_str(&format!(
            "(progn
               (set-window-start (selected-window) {extent_start} t)
               (goto-char {pt_pos}))"
        ))
        .expect("scroll backward");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 7.0, true, true)
            .expect("vscroll 7");

        let pos_vis = eval
            .eval_str("(prin1-to-string (pos-visible-in-window-p (point) (selected-window) t))")
            .expect("pos-visible-in-window-p")
            .as_utf8_str()
            .expect("string")
            .to_string();
        let posn = eval
            .eval_str("(prin1-to-string (posn-at-point (point) (selected-window)))")
            .expect("posn-at-point")
            .as_utf8_str()
            .expect("string")
            .to_string();
        (
            pos_vis,
            posn,
            reused_position.load(std::sync::atomic::Ordering::Relaxed),
        )
    };

    let (warm_vis, warm_posn, warm_reused) = run(true);
    let (cold_vis, cold_posn, _cold_reused) = run(false);
    assert!(
        warm_reused >= 2,
        "expected both pos-visible-in-window-p and posn-at-point to reuse shifted Position snapshot, got warm_reused={warm_reused}"
    );
    assert_eq!(
        warm_vis, cold_vis,
        "pos-visible-in-window-p after backward pixel motion + shifted Position reuse must match canonical"
    );
    assert_eq!(
        warm_posn, cold_posn,
        "posn-at-point after backward pixel motion + shifted Position reuse must match canonical"
    );
}

#[test]
fn shifted_position_reuse_rejects_wrapped_continuation_forward_scroll() {
    // One long wrapped line spanning multiple visual rows followed by a normal line.
    let long_line = format!("{}\nshort tail line\n", "abcdefghij".repeat(40));
    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&long_line, 240, 400);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.eval_str("(progn (set-window-start (selected-window) 1) (goto-char 200))")
        .expect("setup");

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);
    let cont_start = {
        let live = eval
            .frame_manager()
            .get(frame_id)
            .expect("frame")
            .redisplay_snapshot(win_id)
            .expect("snapshot");
        let body: Vec<_> = live
            .rows
            .iter()
            .filter(|r| r.start_buffer_pos.is_some())
            .collect();
        assert!(
            body.len() >= 3,
            "expected wrapped line to produce >= 3 rows"
        );
        body[1].start_buffer_pos.expect("continuation start")
    };
    let target = neovm_edit::buffer::LispCharPos1::new(200);
    eval.eval_str(&format!(
        "(set-window-start (selected-window) {} t)",
        cont_start.as_i64()
    ))
    .expect("scroll onto continuation row");
    let _ = engine
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            neovm_core::window::WindowLayoutQueryScope::Position { target },
            &RowsQueryPolicy::disabled(),
        )
        .expect("Position on wrapped continuation");
    assert_eq!(
        engine.query_body_cache_state,
        QueryBodyCacheState::Produced,
        "forward scroll onto a wrapped continuation row must not shift retained snapshot"
    );
}

#[test]
fn published_gui_text_extent_reuses_with_face_remapping_and_disjoint_eob_overlay() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    apply_ghostel_props(&mut eval);

    let start_pos = neovm_edit::buffer::LispCharPos1::new(line_starts[1425] as i64);
    let end_pos = neovm_edit::buffer::LispCharPos1::new(line_starts[1440] as i64);
    eval.eval_str(&format!(
        "(progn
           (set (make-local-variable 'face-remapping-alist)
                '((default (:foreground \"#cdd6f4\" :background \"#1e1e2e\") default)))
           (let ((ov (make-overlay (point-max) (point-max))))
             (overlay-put ov 'priority 100)
             (overlay-put ov 'after-string (propertize \" \" 'face '(:inverse-video t))))
           (set-window-start (selected-window) {} t)
           (goto-char {}))",
        line_starts[1420], line_starts[1430]
    ))
    .expect("setup");

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);

    let scope = neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
        buffer: buf_id,
        start: start_pos,
        end: end_pos,
        width: None,
        height: None,
    };
    let fast = engine
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("TextExtentGeometry");
    assert_eq!(
        engine.query_body_cache_state,
        QueryBodyCacheState::Reused,
        "TextExtentGeometry must reuse published GUI matrix with unchanged face-remapping-alist and disjoint EOB overlay"
    );

    // Compare against canonical TextExtent.
    let canonical = engine
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            neovm_core::window::WindowLayoutQueryScope::TextExtent {
                buffer: buf_id,
                start: start_pos,
                end: end_pos,
                width: None,
                height: None,
            },
            &RowsQueryPolicy::disabled(),
        )
        .expect("canonical TextExtent");
    assert_eq!(fast.end(), canonical.end());
    let f_rows: Vec<_> = fast
        .geometry()
        .expect("fast")
        .rows
        .iter()
        .map(|r| (r.row, r.y, r.height, r.end_x, r.start_buffer_pos))
        .collect();
    let c_rows: Vec<_> = canonical
        .geometry()
        .expect("canonical")
        .rows
        .iter()
        .map(|r| (r.row, r.y, r.height, r.end_x, r.start_buffer_pos))
        .collect();
    assert_eq!(
        f_rows, c_rows,
        "reused TextExtentGeometry must match canonical row geometry"
    );

    // Negative check 1: changing face-remapping-alist without redisplay must fail closed.
    eval.eval_str("(setq face-remapping-alist '((default (:height 1.5))))")
        .expect("change remap");
    assert!(
        engine
            .query_published_gui_rows(&eval, frame_id, win_id, scope)
            .is_none(),
        "TextExtentGeometry must fail closed when face-remapping-alist changed after publication"
    );

    // Negative check 1b: direct Buffer::set_buffer_local on non-localized face-remapping-alist
    // must also invalidate published TextExtentGeometry reuse.
    eval.eval_str("(kill-local-variable 'face-remapping-alist)")
        .expect("clear local remap");
    engine.layout_frame_rust(&mut eval, frame_id);
    assert!(
        engine
            .query_published_gui_rows(&eval, frame_id, win_id, scope)
            .is_some(),
        "baseline after clearing local remap should reuse"
    );
    let direct_remap = eval
        .eval_str("'((default (:height 1.5)))")
        .expect("build remap alist");
    eval.buffer_manager_mut()
        .get_mut(buf_id)
        .expect("buf")
        .set_buffer_local("face-remapping-alist", direct_remap);
    assert!(
        engine
            .query_published_gui_rows(&eval, frame_id, win_id, scope)
            .is_none(),
        "TextExtentGeometry must fail closed after direct Buffer::set_buffer_local on face-remapping-alist"
    );

    // Negative check 2: overlay overlapping [start, end] must fail closed.
    engine.layout_frame_rust(&mut eval, frame_id);
    eval.eval_str(&format!(
        "(let ((ov (make-overlay {} {})))
           (overlay-put ov 'before-string \">>\"))",
        start_pos.as_i64(),
        start_pos.as_i64()
    ))
    .expect("add overlapping overlay");
    engine.layout_frame_rust(&mut eval, frame_id);
    assert!(
        engine
            .query_published_gui_rows(&eval, frame_id, win_id, scope)
            .is_none(),
        "TextExtentGeometry must fail closed when a non-face overlay overlaps [start, end]"
    );
}

#[test]
fn translate_rows_preserves_metadata_translates_geometry_and_resets_stale_caches() {
    use neovm_core::buffer::{EmacsBytePos, LispCharPos1};
    use neovm_core::window::{
        DisplayPointRole, DisplayPointSnapshot, DisplayRowSnapshot, EobOverlayMotionCoverage,
        InvisibleEntryFilter, MatrixRow0, PresentedBodyRowSnapshot, SnapshotBodyRowsTranslation,
        SnapshotContentKind, SnapshotDisplayWhenStatus, SnapshotPointTranslation,
        SnapshotRowTranslation, SnapshotTailPreservation, WindowDisplaySnapshot, WindowEndRecord,
        WindowId,
    };

    let row = |idx: i64, y: i64, start: i64, end: i64| DisplayRowSnapshot {
        row: idx,
        y,
        height: 16,
        start_buffer_pos: Some(LispCharPos1::new(start)),
        end_buffer_pos: Some(LispCharPos1::new(end)),
        ..Default::default()
    };
    let pt = |idx: i64, y: i64, pos: i64| DisplayPointSnapshot {
        buffer_pos: LispCharPos1::new(pos),
        role: DisplayPointRole::Glyph,
        x: 0,
        y,
        width: 8,
        height: 16,
        row: idx,
        col: 0,
    };

    let base = WindowDisplaySnapshot {
        window_id: WindowId(42),
        content_kind: SnapshotContentKind::FullPresentation,
        regions_materialized: true,
        text_area_left_offset: 12,
        line_number_cols: 4,
        line_number_pixel_width: 32,
        line_number_row_capacity: 50,
        buffer_modiff: Some(7),
        display_when_status: SnapshotDisplayWhenStatus::NoSites,
        test_posn_object_extent_mode: Some(neovm_core::window::PosnObjectExtentMode::On),
        rows: vec![row(0, 0, 1, 5), row(1, 16, 6, 10), row(2, 32, 11, 15)],
        points: vec![pt(0, 0, 1), pt(1, 16, 6), pt(2, 32, 11)],
        body_rows: vec![
            PresentedBodyRowSnapshot {
                output_row: 0,
                body_row: 0,
                body_y: 0,
            },
            PresentedBodyRowSnapshot {
                output_row: 1,
                body_row: 1,
                body_y: 16,
            },
            PresentedBodyRowSnapshot {
                output_row: 2,
                body_row: 2,
                body_y: 32,
            },
        ],
        invisible_entry_starts: vec![
            LispCharPos1::new(2),
            LispCharPos1::new(7),
            LispCharPos1::new(12),
        ],
        eob_overlay_motion: EobOverlayMotionCoverage::Incomplete {
            anchor: LispCharPos1::new(15),
        },
        trailing_newline_ascent: Some(11),
        full_points_from_row: Some(1),
        window_end_record: Some(WindowEndRecord::from_positions(
            LispCharPos1::new(15),
            EmacsBytePos::new(14),
            LispCharPos1::new(15),
            EmacsBytePos::new(14),
            MatrixRow0::new(2),
        )),
        ..Default::default()
    };
    // Populate the lazy row-indexed prefix span memo before translating so we
    // prove `translate_rows` resets it instead of cloning stale row indices.
    let before_span = base.prefix_row_span(1).expect("row 1 span");
    assert_eq!(before_span.prefix_min, Some(LispCharPos1::new(1)));

    // Complete suffix translation (rows 1..=2 shifted by -1, y by -16).
    let suffix = base
        .translate_rows(SnapshotRowTranslation {
            row_range: 1..=2,
            row_delta: -1,
            y_delta: -16,
            points: SnapshotPointTranslation::Translate,
            body_rows: SnapshotBodyRowsTranslation::TranslateExisting,
            invisible_entries: InvisibleEntryFilter::FromInclusive(LispCharPos1::new(6)),
            tail: SnapshotTailPreservation::CompleteSuffix,
            layout_freshness: None,
        })
        .expect("complete suffix translation");
    assert_eq!(suffix.window_id, base.window_id);
    assert_eq!(suffix.content_kind, base.content_kind);
    assert_eq!(suffix.text_area_left_offset, 12);
    assert_eq!(suffix.line_number_cols, 4);
    assert_eq!(suffix.line_number_pixel_width, 32);
    assert_eq!(suffix.line_number_row_capacity, 50);
    assert_eq!(suffix.buffer_modiff, Some(7));
    assert_eq!(suffix.display_when_status, base.display_when_status);
    assert_eq!(
        suffix.test_posn_object_extent_mode,
        Some(neovm_core::window::PosnObjectExtentMode::On),
        "translate_rows must preserve test_posn_object_extent_mode instead of zeroing via ..Default::default()"
    );
    assert_eq!(suffix.rows.len(), 2);
    assert_eq!((suffix.rows[0].row, suffix.rows[0].y), (0, 0));
    assert_eq!((suffix.rows[1].row, suffix.rows[1].y), (1, 16));
    assert_eq!(suffix.points.len(), 2);
    assert_eq!((suffix.points[0].row, suffix.points[0].y), (0, 0));
    assert_eq!((suffix.points[1].row, suffix.points[1].y), (1, 16));
    assert_eq!(suffix.body_rows.len(), 2);
    assert_eq!(
        (
            suffix.body_rows[0].output_row,
            suffix.body_rows[0].body_row,
            suffix.body_rows[0].body_y
        ),
        (0, 0, 0)
    );
    assert_eq!(
        suffix.invisible_entry_starts,
        vec![LispCharPos1::new(7), LispCharPos1::new(12)]
    );
    assert_eq!(suffix.eob_overlay_motion, base.eob_overlay_motion);
    assert_eq!(suffix.trailing_newline_ascent, Some(11));
    assert_eq!(
        suffix.window_end_record.map(|r| r.matrix_row()),
        Some(MatrixRow0::new(1))
    );
    assert!(suffix.logical_cursor.is_none());
    assert!(suffix.layout_freshness.is_none());
    assert!(suffix.full_points_from_row.is_none());
    assert!(suffix.posn_matrix.is_none());
    // Recomputed prefix_row_span must reflect the translated rows (start=6), not the old row 0 (start=1).
    let after_span = suffix.prefix_row_span(0).expect("translated row 0 span");
    assert_eq!(after_span.prefix_min, Some(LispCharPos1::new(6)));

    // Truncated / viewport slice resets tail fields and respects half-open invisible filter.
    let truncated = base
        .translate_rows(SnapshotRowTranslation {
            row_range: 1..=1,
            row_delta: -1,
            y_delta: -16,
            points: SnapshotPointTranslation::RespectContentKind,
            body_rows: SnapshotBodyRowsTranslation::RebuildFromTranslatedRows {
                first_row_idx: 0,
                body_top: 0,
            },
            invisible_entries: InvisibleEntryFilter::HalfOpen {
                start: LispCharPos1::new(6),
                end: LispCharPos1::new(11),
            },
            tail: SnapshotTailPreservation::TruncatedOrViewport,
            layout_freshness: None,
        })
        .expect("truncated translation");
    assert_eq!(truncated.rows.len(), 1);
    assert_eq!(
        truncated.body_rows,
        vec![PresentedBodyRowSnapshot {
            output_row: 0,
            body_row: 0,
            body_y: 0,
        }]
    );
    assert_eq!(
        truncated.eob_overlay_motion,
        EobOverlayMotionCoverage::NotObserved
    );
    assert_eq!(truncated.trailing_newline_ascent, None);
    assert_eq!(truncated.window_end_record, None);
    assert_eq!(truncated.invisible_entry_starts, vec![LispCharPos1::new(7)]);

    // Geometry-only snapshot with RespectContentKind clears points and body_rows,
    // and Inclusive invisible filter retains both boundary endpoints.
    let mut geom_only = base.clone();
    geom_only.content_kind = SnapshotContentKind::GUI_ROW_GEOMETRY_ONLY;
    let geom_slice = geom_only
        .translate_rows(SnapshotRowTranslation {
            row_range: 1..=2,
            row_delta: -1,
            y_delta: -16,
            points: SnapshotPointTranslation::RespectContentKind,
            body_rows: SnapshotBodyRowsTranslation::RebuildFromTranslatedRows {
                first_row_idx: 0,
                body_top: 0,
            },
            invisible_entries: InvisibleEntryFilter::Inclusive {
                start: LispCharPos1::new(7),
                end: LispCharPos1::new(12),
            },
            tail: SnapshotTailPreservation::TruncatedOrViewport,
            layout_freshness: None,
        })
        .expect("geometry-only translation");
    assert_eq!(geom_slice.rows.len(), 2);
    assert!(geom_slice.points.is_empty());
    assert!(geom_slice.point_rows.is_none());
    assert!(geom_slice.display_strings.is_empty());
    assert!(geom_slice.body_rows.is_empty());
    assert_eq!(
        geom_slice.invisible_entry_starts,
        vec![LispCharPos1::new(7), LispCharPos1::new(12)]
    );

    // Empty range, out-of-range CompleteSuffix window_end_record, and overflow all fail closed.
    assert!(
        base.translate_rows(SnapshotRowTranslation {
            row_range: 2..=1,
            row_delta: 0,
            y_delta: 0,
            points: SnapshotPointTranslation::Translate,
            body_rows: SnapshotBodyRowsTranslation::TranslateExisting,
            invisible_entries: InvisibleEntryFilter::FromInclusive(LispCharPos1::new(1)),
            tail: SnapshotTailPreservation::CompleteSuffix,
            layout_freshness: None,
        })
        .is_none()
    );
    assert!(
        base.translate_rows(SnapshotRowTranslation {
            row_range: 0..=1,
            row_delta: 0,
            y_delta: 0,
            points: SnapshotPointTranslation::Translate,
            body_rows: SnapshotBodyRowsTranslation::TranslateExisting,
            invisible_entries: InvisibleEntryFilter::FromInclusive(LispCharPos1::new(1)),
            tail: SnapshotTailPreservation::CompleteSuffix,
            layout_freshness: None,
        })
        .is_none(),
        "CompleteSuffix must fail closed when window_end_record.matrix_row lies outside row_range"
    );
    assert!(
        base.translate_rows(SnapshotRowTranslation {
            row_range: 1..=2,
            row_delta: i64::MAX,
            y_delta: 0,
            points: SnapshotPointTranslation::Translate,
            body_rows: SnapshotBodyRowsTranslation::TranslateExisting,
            invisible_entries: InvisibleEntryFilter::FromInclusive(LispCharPos1::new(1)),
            tail: SnapshotTailPreservation::TruncatedOrViewport,
            layout_freshness: None,
        })
        .is_none()
    );
}

#[test]
fn backward_scroll_position_reuses_cached_text_extent_geometry_prefix() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[1425];
    let start_bwd = line_starts[1424];
    let pt_pos = line_starts[1435];
    let target = neovm_edit::buffer::LispCharPos1::new(pt_pos as i64);
    let pos_scope = neovm_core::window::WindowLayoutQueryScope::Position { target };

    let fast_pt = {
        let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        apply_ghostel_props(&mut eval);
        eval.eval_str(&format!(
            "(progn
               (set (make-local-variable 'mode-line-format)
                    '(:eval (format \"[Copy L%d]\" (line-number-at-pos))))
               (set-window-start (selected-window) {start0} t)
               (goto-char {pt_pos}))"
        ))
        .expect("setup");

        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);

        // Measure the newly exposed line via TextExtentGeometry (as
        // `window-text-pixel-size` does during `pixel-scroll-precision-scroll-up-page`).
        let _ = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                    buffer: buf_id,
                    start: neovm_edit::buffer::LispCharPos1::new(start_bwd as i64),
                    end: neovm_edit::buffer::LispCharPos1::new(start0 as i64),
                    width: Some(1168),
                    height: None,
                },
                &RowsQueryPolicy::disabled(),
            )
            .expect("TextExtentGeometry prefix");

        eval.eval_str(&format!(
            "(set-window-start (selected-window) {start_bwd} t)"
        ))
        .expect("bwd start");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 9.0, true, true)
            .expect("set vscroll");

        let q = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("bwd Position");
        assert_eq!(
            warm.query_body_cache_state,
            QueryBodyCacheState::Reused,
            "backward-scroll Position must reuse cached TextExtentGeometry prefix"
        );
        q.geometry().expect("geom").point_for_buffer_pos(target)
    };

    let canonical_pt = {
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        apply_ghostel_props(&mut eval);
        eval.eval_str(&format!(
            "(progn
               (set (make-local-variable 'mode-line-format)
                    '(:eval (format \"[Copy L%d]\" (line-number-at-pos))))
               (set-window-start (selected-window) {start_bwd} t)
               (goto-char {pt_pos}))"
        ))
        .expect("ref setup");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 9.0, true, true)
            .expect("ref vscroll");
        let mut cold = crate::font::metrics::test_catalog::layout_engine();
        let q = cold
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("ref Position");
        assert_eq!(cold.query_body_cache_state, QueryBodyCacheState::Produced);
        q.geometry().expect("ref geom").point_for_buffer_pos(target)
    };

    assert_eq!(
        fast_pt, canonical_pt,
        "backward-scroll Position via cached TextExtentGeometry prefix must match canonical"
    );
}

#[test]
fn backward_scroll_position_chains_multi_hop_text_extent_prefixes_and_fails_closed_on_hazards() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[1425];
    let start1 = line_starts[1424];
    let start2 = line_starts[1423];
    let pt_pos = line_starts[1435];
    let target = neovm_edit::buffer::LispCharPos1::new(pt_pos as i64);
    let pos_scope = neovm_core::window::WindowLayoutQueryScope::Position { target };

    // 1. Clean 2-hop chain (`[start2, start1)` + `[start1, start0)`) reuses and matches canonical.
    let chained_pt = {
        let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        realize_test_gui_frame(&mut eval, frame_id);
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {start0} t) (goto-char {pt_pos}))"
        ))
        .expect("setup");
        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);
        for (a, b) in [(start1, start0), (start2, start1)] {
            let _ = warm
                .query_window_layout_with_policy(
                    &mut eval,
                    frame_id,
                    win_id,
                    neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                        buffer: buf_id,
                        start: neovm_edit::buffer::LispCharPos1::new(a as i64),
                        end: neovm_edit::buffer::LispCharPos1::new(b as i64),
                        width: Some(1168),
                        height: None,
                    },
                    &RowsQueryPolicy::disabled(),
                )
                .expect("hop TextExtentGeometry");
        }
        eval.eval_str(&format!("(set-window-start (selected-window) {start2} t)"))
            .expect("set start2");
        let q = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("chained bwd Position");
        assert_eq!(
            warm.query_body_cache_state,
            QueryBodyCacheState::Reused,
            "2-hop clean TextExtentGeometry chain must reuse retained snapshot"
        );
        q.geometry().expect("geom").point_for_buffer_pos(target)
    };
    let canonical_chained_pt = {
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        realize_test_gui_frame(&mut eval, frame_id);
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {start2} t) (goto-char {pt_pos}))"
        ))
        .expect("ref setup");
        let mut cold = crate::font::metrics::test_catalog::layout_engine();
        let q = cold
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("ref chained Position");
        q.geometry().expect("geom").point_for_buffer_pos(target)
    };
    assert_eq!(chained_pt, canonical_chained_pt);

    // 2. Fractional row height (`frame.char_height = 23.3`) must mark
    //    `QueryTranslationProof::Inexact` and fail closed on cached TextExtentGeometry prefix.
    {
        let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        realize_test_gui_frame(&mut eval, frame_id);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .char_height = 23.3;
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {start0} t) (goto-char {pt_pos}))"
        ))
        .expect("setup fractional row height");
        let mut warm = LayoutEngine::new_without_font_metrics();
        warm.layout_frame_rust(&mut eval, frame_id);
        let _ = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                    buffer: buf_id,
                    start: neovm_edit::buffer::LispCharPos1::new(start1 as i64),
                    end: neovm_edit::buffer::LispCharPos1::new(start0 as i64),
                    width: Some(1168),
                    height: None,
                },
                &RowsQueryPolicy::disabled(),
            )
            .expect("fractional TextExtentGeometry");
        eval.eval_str(&format!("(set-window-start (selected-window) {start1} t)"))
            .expect("set start1");
        let warm_q = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("warm fractional Position");
        assert_eq!(
            warm.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "fractional row height must fail closed on cached TextExtentGeometry prefix"
        );
        let mut cold = LayoutEngine::new_without_font_metrics();
        let cold_q = cold
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("cold fractional Position");
        assert_eq!(
            warm_q.geometry().expect("w").point_for_buffer_pos(target),
            cold_q.geometry().expect("c").point_for_buffer_pos(target)
        );
    }

    // 3. `bidi-paragraph-direction = 'right-to-left` must fail closed on TextExtentGeometry prefix.
    {
        let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        realize_test_gui_frame(&mut eval, frame_id);
        eval.eval_str(&format!(
            "(progn (make-local-variable 'bidi-paragraph-direction) (setq bidi-paragraph-direction 'right-to-left) (set-window-start (selected-window) {start0} t) (goto-char {pt_pos}))"
        ))
        .expect("setup rtl");
        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);
        let _ = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                    buffer: buf_id,
                    start: neovm_edit::buffer::LispCharPos1::new(start1 as i64),
                    end: neovm_edit::buffer::LispCharPos1::new(start0 as i64),
                    width: Some(1168),
                    height: None,
                },
                &RowsQueryPolicy::disabled(),
            )
            .expect("rtl TextExtentGeometry");
        eval.eval_str(&format!("(set-window-start (selected-window) {start1} t)"))
            .expect("set start1");
        let warm_q = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("warm rtl Position");
        assert_eq!(
            warm.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "bidi-paragraph-direction right-to-left must fail closed on TextExtentGeometry prefix"
        );
        let mut cold = crate::font::metrics::test_catalog::layout_engine();
        let cold_q = cold
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("cold rtl Position");
        assert_eq!(
            warm_q.geometry().expect("w").point_for_buffer_pos(target),
            cold_q.geometry().expect("c").point_for_buffer_pos(target)
        );
    }

    // 4. Invisible newline at an intermediate multi-hop boundary must fail closed.
    {
        let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        realize_test_gui_frame(&mut eval, frame_id);
        let nl_pos = start1 - 1;
        eval.eval_str(&format!(
            "(progn (setq buffer-invisibility-spec t) (put-text-property {nl_pos} {start1} 'invisible t) (set-window-start (selected-window) {start0} t) (goto-char {pt_pos}))"
        ))
        .expect("setup invisible intermediate newline");
        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);
        for (a, b) in [(start1, start0), (start2, start1)] {
            let _ = warm
                .query_window_layout_with_policy(
                    &mut eval,
                    frame_id,
                    win_id,
                    neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                        buffer: buf_id,
                        start: neovm_edit::buffer::LispCharPos1::new(a as i64),
                        end: neovm_edit::buffer::LispCharPos1::new(b as i64),
                        width: Some(1168),
                        height: None,
                    },
                    &RowsQueryPolicy::disabled(),
                )
                .expect("invisible hop TextExtentGeometry");
        }
        eval.eval_str(&format!("(set-window-start (selected-window) {start2} t)"))
            .expect("set start2");
        let warm_q = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("warm invisible boundary Position");
        assert_eq!(
            warm.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "invisible intermediate newline must fail closed instead of mis-splitting a collapsed row"
        );
        let mut cold = crate::font::metrics::test_catalog::layout_engine();
        let cold_q = cold
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("cold invisible boundary Position");
        assert_eq!(
            warm_q.geometry().expect("w").point_for_buffer_pos(target),
            cold_q.geometry().expect("c").point_for_buffer_pos(target)
        );
    }

    // 5. Width-dependent `'display '(space :align-to right)` must fail closed.
    {
        let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        realize_test_gui_frame(&mut eval, frame_id);
        eval.eval_str(&format!(
            "(progn (put-text-property {start1} {} 'display '(space :align-to right)) (set-window-start (selected-window) {start0} t) (goto-char {pt_pos}))",
            start1 + 1
        ))
        .expect("setup align-to display");
        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);
        let _ = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                    buffer: buf_id,
                    start: neovm_edit::buffer::LispCharPos1::new(start1 as i64),
                    end: neovm_edit::buffer::LispCharPos1::new(start0 as i64),
                    width: None,
                    height: None,
                },
                &RowsQueryPolicy::disabled(),
            )
            .expect("align-to TextExtentGeometry");
        eval.eval_str(&format!("(set-window-start (selected-window) {start1} t)"))
            .expect("set start1");
        let warm_q = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("warm align-to Position");
        assert_eq!(
            warm.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "width-dependent (space :align-to ...) display spec must fail closed"
        );
        let mut cold = crate::font::metrics::test_catalog::layout_engine();
        let cold_q = cold
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("cold align-to Position");
        assert_eq!(
            warm_q.geometry().expect("w").point_for_buffer_pos(target),
            cold_q.geometry().expect("c").point_for_buffer_pos(target)
        );
    }

    // 6. Invisible fold at `old_window_start` preceded by a tall-face newline
    //    must fail closed (`CanonicalSourceLineRestart::certify` refuses hidden boundary).
    {
        let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        realize_test_gui_frame(&mut eval, frame_id);
        let nl_pos = start0 - 1;
        let fold_end = line_starts[1426];
        eval.eval_str(&format!(
            "(progn \
               (setq buffer-invisibility-spec '((fold . t))) \
               (put-text-property {nl_pos} {start0} 'face '(:height 3.0)) \
               (put-text-property {start0} {fold_end} 'invisible 'fold) \
               (set-window-start (selected-window) {start0} t) \
               (goto-char {pt_pos}))"
        ))
        .expect("setup invisible fold at old_window_start");
        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);
        let _ = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                    buffer: buf_id,
                    start: neovm_edit::buffer::LispCharPos1::new(start1 as i64),
                    end: neovm_edit::buffer::LispCharPos1::new(start0 as i64),
                    width: Some(1168),
                    height: None,
                },
                &RowsQueryPolicy::disabled(),
            )
            .expect("fold boundary TextExtentGeometry");
        eval.eval_str(&format!("(set-window-start (selected-window) {start1} t)"))
            .expect("set start1");
        let warm_q = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("warm fold boundary Position");
        assert_eq!(
            warm.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "hidden fold at old_window_start must fail closed via CanonicalSourceLineRestart"
        );
        let mut cold = crate::font::metrics::test_catalog::layout_engine();
        let cold_q = cold
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("cold fold boundary Position");
        assert_eq!(
            warm_q.geometry().expect("w").point_for_buffer_pos(target),
            cold_q.geometry().expect("c").point_for_buffer_pos(target)
        );
    }

    // 7. `line-prefix` text property on the prefix span must fail closed.
    {
        let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        realize_test_gui_frame(&mut eval, frame_id);
        eval.eval_str(&format!(
            "(progn \
               (put-text-property {start1} {start0} 'line-prefix \"  \") \
               (set-window-start (selected-window) {start0} t) \
               (goto-char {pt_pos}))"
        ))
        .expect("setup line-prefix");
        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);
        let _ = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                    buffer: buf_id,
                    start: neovm_edit::buffer::LispCharPos1::new(start1 as i64),
                    end: neovm_edit::buffer::LispCharPos1::new(start0 as i64),
                    width: Some(1168),
                    height: None,
                },
                &RowsQueryPolicy::disabled(),
            )
            .expect("line-prefix TextExtentGeometry");
        eval.eval_str(&format!("(set-window-start (selected-window) {start1} t)"))
            .expect("set start1");
        let warm_q = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("warm line-prefix Position");
        assert_eq!(
            warm.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "line-prefix on prefix span must fail closed"
        );
        let mut cold = crate::font::metrics::test_catalog::layout_engine();
        let cold_q = cold
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("cold line-prefix Position");
        assert_eq!(
            warm_q.geometry().expect("w").point_for_buffer_pos(target),
            cold_q.geometry().expect("c").point_for_buffer_pos(target)
        );
    }

    // 8. Active `window-display-table` must fail closed on TextExtentGeometry prefix.
    {
        let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        realize_test_gui_frame(&mut eval, frame_id);
        eval.eval_str(&format!(
            "(progn \
               (let ((dt (progn (put 'display-table 'char-table-extra-slots 18) (make-char-table 'display-table)))) \
                 (aset dt ?a [?b]) \
                 (set-window-display-table (selected-window) dt)) \
               (set-window-start (selected-window) {start0} t) \
               (goto-char {pt_pos}))"
        ))
        .expect("setup window-display-table");
        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);
        let _ = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                    buffer: buf_id,
                    start: neovm_edit::buffer::LispCharPos1::new(start1 as i64),
                    end: neovm_edit::buffer::LispCharPos1::new(start0 as i64),
                    width: Some(1168),
                    height: None,
                },
                &RowsQueryPolicy::disabled(),
            )
            .expect("window-display-table TextExtentGeometry");
        eval.eval_str(&format!("(set-window-start (selected-window) {start1} t)"))
            .expect("set start1");
        let warm_q = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("warm window-display-table Position");
        assert_eq!(
            warm.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "window-display-table must fail closed on TextExtentGeometry prefix"
        );
        let mut cold = crate::font::metrics::test_catalog::layout_engine();
        let cold_q = cold
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("cold window-display-table Position");
        assert_eq!(
            warm_q.geometry().expect("w").point_for_buffer_pos(target),
            cold_q.geometry().expect("c").point_for_buffer_pos(target)
        );
    }

    // 9. `EQ` `(min-width ...)` spanning across `'\n'` from the prefix row into
    //    `old_window_start` must fail closed (`SourceLineRestartRefusal::ActiveMinWidth`).
    {
        let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        realize_test_gui_frame(&mut eval, frame_id);
        let span_start = start1 + 4;
        let span_end = start0 + 4;
        eval.eval_str(&format!(
            "(progn \
               (let ((mw '(min-width (20)))) \
                 (put-text-property {span_start} {span_end} 'display mw)) \
               (set-window-start (selected-window) {start0} t) \
               (goto-char {pt_pos}))"
        ))
        .expect("setup cross-newline min-width");
        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);
        let _ = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                    buffer: buf_id,
                    start: neovm_edit::buffer::LispCharPos1::new(start1 as i64),
                    end: neovm_edit::buffer::LispCharPos1::new(start0 as i64),
                    width: Some(1168),
                    height: None,
                },
                &RowsQueryPolicy::disabled(),
            )
            .expect("cross-newline min-width TextExtentGeometry");
        eval.eval_str(&format!("(set-window-start (selected-window) {start1} t)"))
            .expect("set start1");
        let warm_q = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("warm cross-newline min-width Position");
        assert_eq!(
            warm.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "cross-newline EQ min-width run must fail closed via ActiveMinWidth"
        );
        let mut cold = crate::font::metrics::test_catalog::layout_engine();
        let cold_q = cold
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                pos_scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("cold cross-newline min-width Position");
        assert_eq!(
            warm_q.geometry().expect("w").point_for_buffer_pos(target),
            cold_q.geometry().expect("c").point_for_buffer_pos(target)
        );
    }
}

#[test]
fn edit_scroll_replay_bottom_append_with_window_start_and_vscroll_matches_cold() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[1470];
    let start1 = line_starts[1471];

    let summarize = |snap: &neovm_core::window::WindowDisplaySnapshot| {
        snap.rows
            .iter()
            .map(|r| {
                (
                    r.row,
                    r.y,
                    r.height,
                    r.end_x,
                    r.start_buffer_pos,
                    r.end_buffer_pos,
                )
            })
            .collect::<Vec<_>>()
    };

    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    apply_ghostel_props(&mut eval);
    eval.eval_str(&format!(
        "(progn (set-window-start (selected-window) {start0} t) (goto-char (point-max)))"
    ))
    .expect("initial anchor");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 4.0, true, true)
        .expect("set vscroll 4");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);

    // Case 1: bottom append + forward window-start shift + vscroll change
    // (exact `ghostel--redraw-now` + `ghostel--pixel-anchor` pattern).
    eval.eval_str(&format!(
        "(progn
           (goto-char (point-max))
           (insert (propertize \"[1500] 终端新增输出行 status=ok\\n\" 'face '(:foreground \"#50fa7b\")))
           (set-window-start (selected-window) {start1} t)
           (goto-char (point-max)))"
    ))
    .expect("append + scroll");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 11.0, true, true)
        .expect("set vscroll 11");

    warm.layout_frame_rust(&mut eval, frame_id);
    let stats = warm.last_layout_stats();
    assert_eq!(
        stats.edit_windows, 1,
        "bottom append + forward window-start + vscroll must hit edit_scroll_replay, got {stats:?}"
    );
    assert_eq!(stats.full_windows, 0);
    let warm_snap = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .shared_redisplay_snapshot(win_id)
        .expect("warm snapshot");

    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    cold.layout_frame_rust(&mut eval, frame_id);
    let cold_snap = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .shared_redisplay_snapshot(win_id)
        .expect("cold snapshot");
    assert_eq!(summarize(&warm_snap), summarize(&cold_snap));

    // Case 2: bottom append + pure vscroll change (unchanged window-start).
    eval.eval_str(
        "(progn
           (goto-char (point-max))
           (insert (propertize \"[1501] 第二行新增输出\\n\" 'face '(:foreground \"#8be9fd\")))
           (goto-char (point-max)))",
    )
    .expect("append second line");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 2.0, true, true)
        .expect("set vscroll 2");

    warm.layout_frame_rust(&mut eval, frame_id);
    let stats2 = warm.last_layout_stats();
    assert_eq!(
        stats2.edit_windows, 1,
        "bottom append + pure vscroll change must hit edit_scroll_replay, got {stats2:?}"
    );
    assert_eq!(stats2.full_windows, 0);
    let warm_snap2 = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .shared_redisplay_snapshot(win_id)
        .expect("warm snapshot 2");

    let mut cold2 = crate::font::metrics::test_catalog::layout_engine();
    cold2.layout_frame_rust(&mut eval, frame_id);
    let cold_snap2 = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .shared_redisplay_snapshot(win_id)
        .expect("cold snapshot 2");
    assert_eq!(summarize(&warm_snap2), summarize(&cold_snap2));
}

#[test]
fn edit_scroll_replay_fails_closed_on_start_edit_and_line_numbers() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[1470];
    let start1 = line_starts[1471];

    // 1. Edit at the new window-start (GNU `try_window_id` GIVE_UP 15).
    {
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        apply_ghostel_props(&mut eval);
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {start0} t) (goto-char (point-max)))"
        ))
        .expect("setup");

        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);

        eval.eval_str(&format!(
            "(progn
               (goto-char {start1})
               (insert \"X\")
               (set-window-start (selected-window) {start1} t)
               (goto-char (point-max)))"
        ))
        .expect("edit at new window-start");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 5.0, true, true)
            .expect("vscroll 5");
        warm.layout_frame_rust(&mut eval, frame_id);
        let stats = warm.last_layout_stats();
        assert_eq!(
            stats.full_windows, 1,
            "edit at new window-start must fail closed to full layout, got {stats:?}"
        );
    }

    // 2. `display-line-numbers` enabled must fail closed on edit+scroll.
    {
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        apply_ghostel_props(&mut eval);
        eval.eval_str(&format!(
            "(progn
               (make-local-variable 'display-line-numbers)
               (setq display-line-numbers t)
               (set-window-start (selected-window) {start0} t)
               (goto-char (point-max)))"
        ))
        .expect("setup with line numbers");

        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);

        eval.eval_str(&format!(
            "(progn
               (goto-char (point-max))
               (insert \"new line\\n\")
               (set-window-start (selected-window) {start1} t)
               (goto-char (point-max)))"
        ))
        .expect("append + scroll with line numbers");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 5.0, true, true)
            .expect("vscroll 5");
        warm.layout_frame_rust(&mut eval, frame_id);
        let stats = warm.last_layout_stats();
        assert_eq!(
            stats.full_windows, 1,
            "edit+scroll with display-line-numbers must fail closed, got {stats:?}"
        );
    }
}

#[test]
fn partial_dirty_text_extent_reuses_clean_prefix_after_bottom_edit_and_matches_cold() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[1470];
    let start1 = line_starts[1471];

    let summarize = |q: &neovm_core::window::WindowLayoutQuery| {
        q.geometry()
            .expect("geometry")
            .rows
            .iter()
            .map(|r| {
                (
                    r.row,
                    r.y,
                    r.height,
                    r.end_x,
                    r.start_buffer_pos,
                    r.end_buffer_pos,
                )
            })
            .collect::<Vec<_>>()
    };

    let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    apply_ghostel_props(&mut eval);
    eval.eval_str(&format!(
        "(progn (set-window-start (selected-window) {start0} t) (goto-char (point-max)))"
    ))
    .expect("setup");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 6.0, true, true)
        .expect("set vscroll 6");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);
    let body_width = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .shared_redisplay_snapshot(win_id)
        .expect("published")
        .regions
        .text_body
        .width as usize;

    // Append 2 lines at EOB WITHOUT redisplaying (exact `ghostel--redraw-now`
    // -> `ghostel--pixel-anchor` call sequence).
    eval.eval_str(
        "(progn
           (goto-char (point-max))
           (insert (propertize \"[1500] 终端日志输出 line-a\\n[1501] 终端日志输出 line-b\\n\"
                               'face '(:foreground \"#50fa7b\")))
           (goto-char (point-max)))",
    )
    .expect("append lines");
    let end_pos = eval
        .buffer_manager()
        .get(buf_id)
        .expect("buf")
        .accessible_char_region()
        .end_lisp();
    let start_pos = neovm_edit::buffer::LispCharPos1::new(start1 as i64);

    // 1. Unbounded height (`NeedsTail` -> splice clean prefix + canonical dirty tail).
    let scope_full = neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
        buffer: buf_id,
        start: start_pos,
        end: end_pos,
        width: Some(body_width),
        height: None,
    };
    let warm_full = warm
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            scope_full,
            &RowsQueryPolicy::disabled(),
        )
        .expect("warm full TextExtentGeometry");
    assert_eq!(
        warm.query_body_cache_state,
        QueryBodyCacheState::Reused,
        "TextExtentGeometry after bottom append must reuse unchanged prefix"
    );
    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    let cold_full = cold
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            scope_full,
            &RowsQueryPolicy::disabled(),
        )
        .expect("cold full TextExtentGeometry");
    assert_eq!(warm_full.end(), cold_full.end());
    assert_eq!(summarize(&warm_full), summarize(&cold_full));

    // 2. Bounded height stopping inside the clean prefix (`Complete`).
    warm.query_body_cache_state = QueryBodyCacheState::Produced;
    let scope_prefix_limit = neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
        buffer: buf_id,
        start: start_pos,
        end: end_pos,
        width: Some(body_width),
        height: std::num::NonZeroUsize::new(200),
    };
    let warm_prefix = warm
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            scope_prefix_limit,
            &RowsQueryPolicy::disabled(),
        )
        .expect("warm prefix-limited TextExtentGeometry");
    assert_eq!(warm.query_body_cache_state, QueryBodyCacheState::Reused);
    let mut cold2 = crate::font::metrics::test_catalog::layout_engine();
    let cold_prefix = cold2
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            scope_prefix_limit,
            &RowsQueryPolicy::disabled(),
        )
        .expect("cold prefix-limited TextExtentGeometry");
    assert_eq!(warm_prefix.end(), cold_prefix.end());
    assert_eq!(summarize(&warm_prefix), summarize(&cold_prefix));

    // 3. Bounded height stopping inside the dirty tail (`NeedsTail` with `remaining_height`).
    let total_h: i64 = cold_full
        .geometry()
        .expect("cold geom")
        .rows
        .iter()
        .map(|r| r.height)
        .sum();
    let tail_limit = std::num::NonZeroUsize::new((total_h - 10).max(1) as usize);
    warm.query_body_cache_state = QueryBodyCacheState::Produced;
    let scope_tail_limit = neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
        buffer: buf_id,
        start: start_pos,
        end: end_pos,
        width: Some(body_width),
        height: tail_limit,
    };
    let warm_tail = warm
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            scope_tail_limit,
            &RowsQueryPolicy::disabled(),
        )
        .expect("warm tail-limited TextExtentGeometry");
    assert_eq!(warm.query_body_cache_state, QueryBodyCacheState::Reused);
    let mut cold3 = crate::font::metrics::test_catalog::layout_engine();
    let cold_tail = cold3
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            scope_tail_limit,
            &RowsQueryPolicy::disabled(),
        )
        .expect("cold tail-limited TextExtentGeometry");
    assert_eq!(warm_tail.end(), cold_tail.end());
    assert_eq!(summarize(&warm_tail), summarize(&cold_tail));
}

#[test]
fn partial_dirty_text_extent_fails_closed_on_prefix_overlay_or_edit_at_start() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[1470];
    let mid = line_starts[1480];

    // 1. Non-face overlay overlapping the clean prefix must fail closed.
    {
        let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        apply_ghostel_props(&mut eval);
        eval.eval_str(&format!(
            "(progn
               (let ((ov (make-overlay {mid} {mid})))
                 (overlay-put ov 'after-string \"OV\"))
               (set-window-start (selected-window) {start0} t)
               (goto-char (point-max)))"
        ))
        .expect("setup with overlay");

        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);
        let body_width = eval
            .frame_manager()
            .get(frame_id)
            .expect("frame")
            .shared_redisplay_snapshot(win_id)
            .expect("published")
            .regions
            .text_body
            .width as usize;

        eval.eval_str("(progn (goto-char (point-max)) (insert \"tail\\n\"))")
            .expect("append");
        let end_pos = eval
            .buffer_manager()
            .get(buf_id)
            .expect("buf")
            .accessible_char_region()
            .end_lisp();
        let scope = neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
            buffer: buf_id,
            start: neovm_edit::buffer::LispCharPos1::new(start0 as i64),
            end: end_pos,
            width: Some(body_width),
            height: None,
        };
        let warm_q = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("warm query");
        assert_eq!(
            warm.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "non-face overlay overlapping clean prefix must fail closed"
        );
        let mut cold = crate::font::metrics::test_catalog::layout_engine();
        let cold_q = cold
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("cold query");
        assert_eq!(warm_q.end(), cold_q.end());
    }

    // 2. Edit at `start` leaves zero clean rows and must fail closed.
    {
        let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        apply_ghostel_props(&mut eval);
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {start0} t) (goto-char (point-max)))"
        ))
        .expect("setup");

        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);
        let body_width = eval
            .frame_manager()
            .get(frame_id)
            .expect("frame")
            .shared_redisplay_snapshot(win_id)
            .expect("published")
            .regions
            .text_body
            .width as usize;

        eval.eval_str(&format!("(progn (goto-char {start0}) (insert \"Z\"))"))
            .expect("edit at start");
        let end_pos = eval
            .buffer_manager()
            .get(buf_id)
            .expect("buf")
            .accessible_char_region()
            .end_lisp();
        let scope = neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
            buffer: buf_id,
            start: neovm_edit::buffer::LispCharPos1::new(start0 as i64),
            end: end_pos,
            width: Some(body_width),
            height: None,
        };
        let _warm_q = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("warm query");
        assert_eq!(
            warm.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "edit at start must fail closed"
        );
    }
}

#[test]
fn bench_ghostel_redraw_pixel_anchor_and_edit_scroll_speedup() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start_idx = 1470usize;

    let setup = || {
        let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        apply_ghostel_props(&mut eval);
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {} t) (goto-char (point-max)))",
            line_starts[start_idx]
        ))
        .expect("setup");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 4.0, true, true)
            .expect("vscroll 4");
        (eval, frame_id, buf_id, win_id)
    };

    // Warm path: 10 consecutive live terminal redraws (append -> pixel-anchor -> edit_scroll_replay).
    let (warm_extent_us, warm_redisplay_us) = {
        let (mut eval, frame_id, buf_id, win_id) = setup();
        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);
        let body_width = eval
            .frame_manager()
            .get(frame_id)
            .expect("frame")
            .shared_redisplay_snapshot(win_id)
            .expect("published")
            .regions
            .text_body
            .width as usize;

        let mut extent_us = Vec::new();
        let mut redisplay_us = Vec::new();
        let mut extent_reused = 0usize;
        let mut edit_reused = 0usize;
        for i in 0..12usize {
            let next_start = line_starts[start_idx + 1 + i];
            eval.eval_str(&format!(
                "(progn
                   (goto-char (point-max))
                   (insert (propertize \"[live-{i}] 终端流式输出行 status=running\\n\"
                                       'face '(:foreground \"#50fa7b\")))
                   (goto-char (point-max)))"
            ))
            .expect("append live line");
            let end_pos = eval
                .buffer_manager()
                .get(buf_id)
                .expect("buf")
                .accessible_char_region()
                .end_lisp();
            let scope = neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                buffer: buf_id,
                start: neovm_edit::buffer::LispCharPos1::new(next_start as i64),
                end: end_pos,
                width: Some(body_width),
                height: None,
            };

            warm.query_body_cache_state = QueryBodyCacheState::Produced;
            let t0 = std::time::Instant::now();
            let _ = warm
                .query_window_layout_with_policy(
                    &mut eval,
                    frame_id,
                    win_id,
                    scope,
                    &RowsQueryPolicy::disabled(),
                )
                .expect("warm extent");
            extent_us.push(t0.elapsed().as_micros());
            if warm.query_body_cache_state == QueryBodyCacheState::Reused {
                extent_reused += 1;
            }

            eval.eval_str(&format!(
                "(set-window-start (selected-window) {next_start} t)"
            ))
            .expect("set-window-start");
            eval.frame_manager_mut()
                .set_window_vscroll(win_id, ((i % 7) + 1) as f64, true, true)
                .expect("set vscroll");

            let t1 = std::time::Instant::now();
            warm.layout_frame_rust(&mut eval, frame_id);
            redisplay_us.push(t1.elapsed().as_micros());
            if warm.last_layout_stats().edit_windows == 1 {
                edit_reused += 1;
            }
        }
        // `MAX_PARTIAL_FACE_DELTAS = 8` periodically compacts cursor-source
        // deltas via one full refresh, after which reuse resumes immediately.
        assert!(
            extent_reused >= 10,
            "expected >=10/12 partial-dirty TextExtentGeometry reuses, got {extent_reused}"
        );
        assert!(
            edit_reused >= 10,
            "expected >=10/12 edit_scroll_replay hits, got {edit_reused}"
        );
        (extent_us, redisplay_us)
    };

    // Cold baseline: identical 10 redraws on fresh engines without retained reuse.
    let (cold_extent_us, cold_redisplay_us) = {
        let (mut eval, frame_id, buf_id, win_id) = setup();
        let mut init = crate::font::metrics::test_catalog::layout_engine();
        init.layout_frame_rust(&mut eval, frame_id);
        let body_width = eval
            .frame_manager()
            .get(frame_id)
            .expect("frame")
            .shared_redisplay_snapshot(win_id)
            .expect("published")
            .regions
            .text_body
            .width as usize;

        let mut extent_us = Vec::new();
        let mut redisplay_us = Vec::new();
        for i in 0..12usize {
            let next_start = line_starts[start_idx + 1 + i];
            eval.eval_str(&format!(
                "(progn
                   (goto-char (point-max))
                   (insert (propertize \"[live-{i}] 终端流式输出行 status=running\\n\"
                                       'face '(:foreground \"#50fa7b\")))
                   (goto-char (point-max)))"
            ))
            .expect("append live line");
            let end_pos = eval
                .buffer_manager()
                .get(buf_id)
                .expect("buf")
                .accessible_char_region()
                .end_lisp();
            let scope = neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                buffer: buf_id,
                start: neovm_edit::buffer::LispCharPos1::new(next_start as i64),
                end: end_pos,
                width: Some(body_width),
                height: None,
            };

            let mut cold_e = crate::font::metrics::test_catalog::layout_engine();
            let t0 = std::time::Instant::now();
            let _ = cold_e
                .query_window_layout_with_policy(
                    &mut eval,
                    frame_id,
                    win_id,
                    scope,
                    &RowsQueryPolicy::disabled(),
                )
                .expect("cold extent");
            extent_us.push(t0.elapsed().as_micros());

            eval.eval_str(&format!(
                "(set-window-start (selected-window) {next_start} t)"
            ))
            .expect("set-window-start");
            eval.frame_manager_mut()
                .set_window_vscroll(win_id, ((i % 7) + 1) as f64, true, true)
                .expect("set vscroll");

            let mut cold_r = crate::font::metrics::test_catalog::layout_engine();
            let t1 = std::time::Instant::now();
            cold_r.layout_frame_rust(&mut eval, frame_id);
            redisplay_us.push(t1.elapsed().as_micros());
        }
        (extent_us, redisplay_us)
    };

    let avg = |v: &[u128]| v.iter().sum::<u128>() / v.len() as u128;
    eprintln!(
        "[bench] TextExtentGeometry after bottom edit: warm={}us vs cold={}us ({:.1}x)",
        avg(&warm_extent_us),
        avg(&cold_extent_us),
        avg(&cold_extent_us) as f64 / avg(&warm_extent_us).max(1) as f64
    );
    eprintln!(
        "[bench] Redisplay after bottom edit + scroll/vscroll: warm={}us vs cold={}us ({:.1}x)",
        avg(&warm_redisplay_us),
        avg(&cold_redisplay_us),
        avg(&cold_redisplay_us) as f64 / avg(&warm_redisplay_us).max(1) as f64
    );
}

#[test]
fn partial_dirty_text_extent_revalidates_prefix_after_tail_fontification_mutation() {
    // Regression test for Greptile/CodeRabbit finding: when the canonical tail
    // walk runs `fontification-functions`, a hook may mutate a face/display
    // property inside the already-fontified prefix while marking the tail
    // fontified. `PendingTextExtentPrefixSplice::splice_if_still_valid` must
    // reject the stale pre-hook prefix and fall back to a full canonical walk.
    let mut text = String::new();
    let mut line_starts = Vec::new();
    let mut pos = 1usize;
    for i in 0..40 {
        line_starts.push(pos);
        // Include a CJK character so `direct_text_extent` declines and
        // `query_partial_dirty_gui_text_extent_prefix` is exercised directly.
        let line = format!("row-{i:02} 汉字 alpha beta gamma\n");
        pos += line.chars().count();
        text.push_str(&line);
    }

    let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 800, 600);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    // Keep only 15 lines from `start_pos` to EOB so the entire `[start_pos .. EOB)`
    // fits inside the 600px window without recentering `window-start`.
    let start_pos = line_starts[25];
    let prefix_line_start = line_starts[28];
    let prefix_line_end = line_starts[29] - 1;
    eval.eval_str(&format!(
        "(progn
           (put-text-property (point-min) (point-max) 'fontified t)
           (make-local-variable 'fontification-functions)
           (setq fontification-functions
             (list (lambda (p)
                     (put-text-property {prefix_line_start} {prefix_line_end} 'face '(:height 2.0))
                     (put-text-property p (point-max) 'fontified t))))
           (set-window-start (selected-window) {start_pos} t)
           (goto-char (point-max)))"
    ))
    .expect("setup fontified buffer");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);
    let body_width = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .shared_redisplay_snapshot(win_id)
        .expect("published")
        .regions
        .text_body
        .width as usize;

    // Append an unfontified line at EOB so the prefix `[start_pos .. old_eob)`
    // is fontified while the tail triggers `fontification-functions`.
    eval.eval_str("(progn (goto-char (point-max)) (insert \"unfontified-tail\\n\"))")
        .expect("append unfontified tail");
    let end_pos = eval
        .buffer_manager()
        .get(buf_id)
        .expect("buf")
        .accessible_char_region()
        .end_lisp();
    let scope = neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
        buffer: buf_id,
        start: neovm_edit::buffer::LispCharPos1::new(start_pos as i64),
        end: end_pos,
        width: Some(body_width),
        height: None,
    };
    assert!(
        matches!(
            warm.query_partial_dirty_gui_text_extent_prefix(
                &eval,
                frame_id,
                win_id,
                buf_id,
                neovm_edit::buffer::LispCharPos1::new(start_pos as i64),
                end_pos,
                Some(body_width),
                None,
            ),
            Some(retained_rows_query::PartialDirtyTextExtentPrefix::NeedsTail(_))
        ),
        "setup must enter NeedsTail so post-tail splice_if_still_valid is exercised"
    );

    let warm_q = warm
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("warm query");
    assert_eq!(
        warm.query_body_cache_state,
        QueryBodyCacheState::Produced,
        "post-tail prefix mutation by fontification-functions must invalidate splice and run full canonical walk"
    );

    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    let cold_q = cold
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("cold query");
    let warm_heights: Vec<i64> = warm_q
        .geometry()
        .expect("warm geom")
        .rows
        .iter()
        .map(|r| r.height)
        .collect();
    let cold_heights: Vec<i64> = cold_q
        .geometry()
        .expect("cold geom")
        .rows
        .iter()
        .map(|r| r.height)
        .collect();
    assert_eq!(warm_heights, cold_heights);
    assert!(
        warm_heights[3] > warm_heights[0],
        "mutated prefix row must reflect taller :height 2.0 face ({warm_heights:?})"
    );
}

#[test]
fn partial_dirty_text_extent_detects_direct_raw_text_prop_writes_and_widening() {
    // 1. Direct `text_props_put_property_in_emacs_byte_range` write in an
    //    earlier prefix row (which bypasses `props_modified_tick` and
    //    `changed_char_range()`) followed by a bottom append must not reuse
    //    the mutated prefix row — both directly and after an intervening
    //    cursor-only replay that calls `reset_unchanged_region()`.
    let mut text = String::new();
    let mut line_starts = Vec::new();
    let mut pos = 1usize;
    for i in 0..35 {
        line_starts.push(pos);
        let line = format!("line-{i:02} content\n");
        pos += line.chars().count();
        text.push_str(&line);
    }

    for with_intervening_cursor_replay in [false, true] {
        let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 800, 600);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        let start_pos = line_starts[2];
        let mutated_start = line_starts[6];
        let mutated_end = line_starts[7] - 1;
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {start_pos} t) (goto-char {}))",
            line_starts[10]
        ))
        .expect("setup");

        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);
        let body_width = eval
            .frame_manager()
            .get(frame_id)
            .expect("frame")
            .shared_redisplay_snapshot(win_id)
            .expect("published")
            .regions
            .text_body
            .width as usize;

        // Direct internal property write bypassing `props_modified_tick` / `changed_char_range`.
        let disp_str = Value::string("WIDE-REPLACEMENT-DISPLAY-STRING-XYZ");
        {
            let buf = eval.buffer_manager_mut().get_mut(buf_id).expect("buf");
            let b0 = buf.lisp_pos_to_emacs_byte_pos(neovm_edit::buffer::LispCharPos1::new(
                mutated_start as i64,
            ));
            let b1 = buf.lisp_pos_to_emacs_byte_pos(neovm_edit::buffer::LispCharPos1::new(
                mutated_end as i64,
            ));
            buf.text_props_put_property_in_emacs_byte_range(
                neovm_core::buffer::EmacsByteRange::new(b0, b1),
                Value::symbol("display"),
                disp_str,
            );
        }

        if with_intervening_cursor_replay {
            eval.eval_str(&format!("(goto-char {})", line_starts[11]))
                .expect("move cursor");
            warm.layout_frame_rust(&mut eval, frame_id);
        }

        eval.eval_str("(progn (goto-char (point-max)) (insert \"bottom-append\\n\"))")
            .expect("bottom append");
        let end_pos = eval
            .buffer_manager()
            .get(buf_id)
            .expect("buf")
            .accessible_char_region()
            .end_lisp();
        let scope = neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
            buffer: buf_id,
            start: neovm_edit::buffer::LispCharPos1::new(start_pos as i64),
            end: end_pos,
            width: Some(body_width),
            height: None,
        };
        let warm_q = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("warm query");
        let mut cold = crate::font::metrics::test_catalog::layout_engine();
        let cold_q = cold
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("cold query");
        let warm_widths: Vec<i64> = warm_q
            .geometry()
            .expect("warm geom")
            .rows
            .iter()
            .map(|r| r.end_x)
            .collect();
        let cold_widths: Vec<i64> = cold_q
            .geometry()
            .expect("cold geom")
            .rows
            .iter()
            .map(|r| r.end_x)
            .collect();
        assert_eq!(
            warm_widths, cold_widths,
            "direct raw text_props mutation must match cold widths (intervening_cursor={with_intervening_cursor_replay})"
        );
        assert!(
            warm_widths[4] > warm_widths[0],
            "mutated row width must reflect display replacement string"
        );
    }

    // 2. Widening at `zv` combined with a bottom edit must fail closed instead
    //    of aligning away `accessible_chars.end()`.
    {
        let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 800, 600);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        let start_pos = line_starts[2];
        let narrow_end = line_starts[20];
        eval.eval_str(&format!(
            "(progn
               (narrow-to-region (point-min) {narrow_end})
               (set-window-start (selected-window) {start_pos} t)
               (goto-char (point-max)))"
        ))
        .expect("narrow setup");

        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);
        let body_width = eval
            .frame_manager()
            .get(frame_id)
            .expect("frame")
            .shared_redisplay_snapshot(win_id)
            .expect("published")
            .regions
            .text_body
            .width as usize;

        eval.eval_str("(progn (widen) (goto-char (point-max)) (insert \"after-widen\\n\"))")
            .expect("widen + append");
        let end_pos = eval
            .buffer_manager()
            .get(buf_id)
            .expect("buf")
            .accessible_char_region()
            .end_lisp();
        assert!(
            warm.query_partial_dirty_gui_text_extent_prefix(
                &eval,
                frame_id,
                win_id,
                buf_id,
                neovm_edit::buffer::LispCharPos1::new(start_pos as i64),
                end_pos,
                Some(body_width),
                None,
            )
            .is_none(),
            "widening at zv must fail closed in query_partial_dirty_gui_text_extent_prefix"
        );
    }
}

#[test]
fn edit_scroll_replay_fails_closed_on_selective_display_and_string_newline_boundaries() {
    let summarize = |snap: &neovm_core::window::WindowDisplaySnapshot| {
        snap.rows
            .iter()
            .map(|r| {
                (
                    r.row,
                    r.y,
                    r.height,
                    r.end_x,
                    r.start_buffer_pos,
                    r.end_buffer_pos,
                )
            })
            .collect::<Vec<_>>()
    };

    // 1. `selective-display > 0` must fail closed and match cold layout.
    {
        let mut text = String::new();
        let mut line_starts = Vec::new();
        let mut pos = 1usize;
        for i in 0..40 {
            line_starts.push(pos);
            let line = if i == 30 {
                format!("    indented-line-{i:02}\n")
            } else {
                format!("plain-line-{i:02}\n")
            };
            pos += line.chars().count();
            text.push_str(&line);
        }
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 800, 400);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        eval.eval_str(&format!(
            "(progn
               (make-local-variable 'selective-display)
               (setq selective-display 2)
               (set-window-start (selected-window) {} t)
               (goto-char (point-max)))",
            line_starts[5]
        ))
        .expect("setup selective-display");

        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);

        eval.eval_str(&format!(
            "(progn
               (goto-char {})
               (delete-char 4)
               (set-window-start (selected-window) {} t)
               (goto-char (point-max)))",
            line_starts[30], line_starts[6]
        ))
        .expect("unindent + scroll");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 3.0, true, true)
            .expect("vscroll 3");

        warm.layout_frame_rust(&mut eval, frame_id);
        assert_eq!(
            warm.last_layout_stats().full_windows,
            1,
            "selective-display > 0 must fail closed in edit_scroll_replay"
        );
        let warm_snap = eval
            .frame_manager()
            .get(frame_id)
            .expect("frame")
            .shared_redisplay_snapshot(win_id)
            .expect("warm snap");
        let mut cold = crate::font::metrics::test_catalog::layout_engine();
        cold.layout_frame_rust(&mut eval, frame_id);
        let cold_snap = eval
            .frame_manager()
            .get(frame_id)
            .expect("frame")
            .shared_redisplay_snapshot(win_id)
            .expect("cold snap");
        assert_eq!(summarize(&warm_snap), summarize(&cold_snap));
    }

    // 2. Multiline `after-string` overlay at `s - 1` (ending at `curr.window_start`)
    //    must fail closed when `window_start` shifts onto the overlay's end pos.
    {
        let mut text = String::new();
        let mut line_starts = Vec::new();
        let mut pos = 1usize;
        for i in 0..40 {
            line_starts.push(pos);
            let line = format!("line-{i:02} body\n");
            pos += line.chars().count();
            text.push_str(&line);
        }
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 800, 400);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        let start0 = line_starts[5];
        // Place the overlay end BEFORE line 5's newline so the first row ends
        // with `ends_in_newline_from_string` and the second row (`AFTER-2\n`)
        // carries `start_charpos == ov_end - 1` (0-based), directly exercising
        // `row_has_clean_buffer_newline_boundary` on `body[s - 1]` when
        // `window-start` shifts onto `ov_end`.
        let ov_end = line_starts[6] - 1;
        eval.eval_str(&format!(
            "(progn
               (let ((ov (make-overlay {start0} {ov_end})))
                 (overlay-put ov 'after-string \"AFTER-1\\nAFTER-2\"))
               (set-window-start (selected-window) {start0} t)
               (goto-char (point-max)))"
        ))
        .expect("setup multiline after-string overlay");

        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);

        eval.eval_str(&format!(
            "(progn
               (goto-char (point-max))
               (insert \"appended-tail\\n\")
               (set-window-start (selected-window) {ov_end} t)
               (goto-char (point-max)))"
        ))
        .expect("append + scroll to overlay end");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 4.0, true, true)
            .expect("vscroll 4");

        warm.layout_frame_rust(&mut eval, frame_id);
        assert_eq!(
            warm.last_layout_stats().full_windows,
            1,
            "edit_scroll_replay must fail closed when body[s - 1] ended in a string-supplied newline"
        );
        let warm_snap = eval
            .frame_manager()
            .get(frame_id)
            .expect("frame")
            .shared_redisplay_snapshot(win_id)
            .expect("warm snap");
        let mut cold = crate::font::metrics::test_catalog::layout_engine();
        cold.layout_frame_rust(&mut eval, frame_id);
        let cold_snap = eval
            .frame_manager()
            .get(frame_id)
            .expect("frame")
            .shared_redisplay_snapshot(win_id)
            .expect("cold snap");
        assert_eq!(
            summarize(&warm_snap),
            summarize(&cold_snap),
            "edit_scroll_replay after multiline after-string boundary must match cold layout"
        );
    }
}

#[test]
fn shifted_viewport_reuses_retained_after_vscroll_and_offscreen_below_edit_matches_cold() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[800];
    let pt0 = line_starts[810];

    let summarize = |q: &neovm_core::window::WindowLayoutQuery| {
        q.geometry()
            .expect("geometry")
            .rows
            .iter()
            .map(|r| {
                (
                    r.row,
                    r.y,
                    r.height,
                    r.end_x,
                    r.start_buffer_pos,
                    r.end_buffer_pos,
                )
            })
            .collect::<Vec<_>>()
    };

    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    apply_ghostel_props(&mut eval);
    eval.eval_str(&format!(
        "(progn (set-window-start (selected-window) {start0} t) (goto-char {pt0}))"
    ))
    .expect("setup scrollback");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 10.0, true, true)
        .expect("set vscroll 10");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);

    // Case 1: Pure vscroll shift UP (vscroll 10 -> 3, dy = +7) clears
    // `live_frame.redisplay_snapshot`; `Viewport` (`posn-at-x-y`) must reuse
    // the shifted retained snapshot and match cold canonical layout.
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 3.0, true, true)
        .expect("set vscroll 3");
    let vp_scope = neovm_core::window::WindowLayoutQueryScope::Viewport;
    warm.query_body_cache_state = QueryBodyCacheState::Produced;
    let warm_vp1 = warm
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            vp_scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("warm shifted Viewport");
    assert_eq!(
        warm.query_body_cache_state,
        QueryBodyCacheState::Reused,
        "pure vscroll UP Viewport query must reuse shifted retained snapshot"
    );
    let mut cold1 = crate::font::metrics::test_catalog::layout_engine();
    let cold_vp1 = cold1
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            vp_scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("cold shifted Viewport");
    assert_eq!(warm_vp1.end(), cold_vp1.end());
    assert_eq!(summarize(&warm_vp1), summarize(&cold_vp1));

    // Case 2: Live terminal output appends at EOB strictly below the scrollback
    // viewport (`lines 800..850`); `Viewport` must still reuse retained rows!
    eval.eval_str(
        "(save-excursion
           (goto-char (point-max))
           (insert (propertize \"[live-eob] 终端输出行\\n\" 'face '(:foreground \"#50fa7b\"))))",
    )
    .expect("append at EOB");
    warm.query_body_cache_state = QueryBodyCacheState::Produced;
    let warm_vp2 = warm
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            vp_scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("warm offscreen-edit Viewport");
    assert_eq!(
        warm.query_body_cache_state,
        QueryBodyCacheState::Reused,
        "Viewport query after offscreen-below EOB edit must reuse retained snapshot"
    );
    let mut cold2 = crate::font::metrics::test_catalog::layout_engine();
    let cold_vp2 = cold2
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            vp_scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("cold offscreen-edit Viewport");
    assert_eq!(warm_vp2.end(), cold_vp2.end());
    assert_eq!(summarize(&warm_vp2), summarize(&cold_vp2));
}

#[test]
fn shifted_position_reuses_retained_during_offscreen_below_edit_and_matches_cold() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[800];
    let start1 = line_starts[802];
    let visible_target = neovm_edit::buffer::LispCharPos1::new(line_starts[815] as i64);
    let below_target = neovm_edit::buffer::LispCharPos1::new(line_starts[1200] as i64);

    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    apply_ghostel_props(&mut eval);
    eval.eval_str(&format!(
        "(progn (set-window-start (selected-window) {start0} t) (goto-char {}))",
        visible_target.as_i64()
    ))
    .expect("setup scrollback");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 6.0, true, true)
        .expect("set vscroll 6");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);

    // Live terminal output appends at EOB while user scrolls in scrollback.
    eval.eval_str(
        "(save-excursion
           (goto-char (point-max))
           (insert (propertize \"[live-eob] 终端新增输出\\n\" 'face '(:foreground \"#50fa7b\"))))",
    )
    .expect("append at EOB");

    // 1. Unshifted Position query during offscreen-below edit.
    let pos_vis_scope = neovm_core::window::WindowLayoutQueryScope::Position {
        target: visible_target,
    };
    warm.query_body_cache_state = QueryBodyCacheState::Produced;
    let warm_p1 = warm
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            pos_vis_scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("warm unshifted Position");
    assert_eq!(warm.query_body_cache_state, QueryBodyCacheState::Reused);
    let mut cold1 = crate::font::metrics::test_catalog::layout_engine();
    let cold_p1 = cold1
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            pos_vis_scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("cold unshifted Position");
    assert_eq!(
        warm_p1
            .geometry()
            .expect("w")
            .point_for_buffer_pos(visible_target),
        cold_p1
            .geometry()
            .expect("c")
            .point_for_buffer_pos(visible_target)
    );

    // 2. Forward scroll + vscroll + Position query during offscreen-below edit.
    eval.eval_str(&format!("(set-window-start (selected-window) {start1} t)"))
        .expect("forward scroll");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 2.0, true, true)
        .expect("vscroll 2");
    warm.query_body_cache_state = QueryBodyCacheState::Produced;
    let warm_p2 = warm
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            pos_vis_scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("warm forward-shifted Position");
    assert_eq!(warm.query_body_cache_state, QueryBodyCacheState::Reused);
    let mut cold2 = crate::font::metrics::test_catalog::layout_engine();
    let cold_p2 = cold2
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            pos_vis_scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("cold forward-shifted Position");
    assert_eq!(
        warm_p2
            .geometry()
            .expect("w")
            .point_for_buffer_pos(visible_target),
        cold_p2
            .geometry()
            .expect("c")
            .point_for_buffer_pos(visible_target)
    );

    // 3. Strictly-below target after pure vscroll UP during offscreen-below edit.
    eval.eval_str(&format!("(set-window-start (selected-window) {start0} t)"))
        .expect("restore start0");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 1.0, true, true)
        .expect("vscroll 1");
    let pos_below_scope = neovm_core::window::WindowLayoutQueryScope::Position {
        target: below_target,
    };
    warm.query_body_cache_state = QueryBodyCacheState::Produced;
    let warm_p3 = warm
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            pos_below_scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("warm strictly-below Position");
    assert_eq!(warm.query_body_cache_state, QueryBodyCacheState::Reused);
    assert!(
        warm_p3
            .geometry()
            .expect("w")
            .point_for_buffer_pos(below_target)
            .is_none()
    );
}

#[test]
fn shifted_viewport_and_position_fail_closed_on_in_viewport_edit() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[800];
    let in_vp = line_starts[810];

    // Edit INSIDE the viewport must fail closed for both Viewport and Position
    // (run on separate fresh warm engines so the first query's canonical walk
    // does not populate QueryCache for the second).
    for query_is_position in [false, true] {
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        apply_ghostel_props(&mut eval);
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {start0} t) (goto-char {in_vp}))"
        ))
        .expect("setup");

        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);

        eval.eval_str(&format!(
            "(save-excursion (goto-char {in_vp}) (insert \"EDIT\"))"
        ))
        .expect("in-viewport edit");

        warm.query_body_cache_state = QueryBodyCacheState::Produced;
        let scope = if query_is_position {
            neovm_core::window::WindowLayoutQueryScope::Position {
                target: neovm_edit::buffer::LispCharPos1::new(in_vp as i64),
            }
        } else {
            neovm_core::window::WindowLayoutQueryScope::Viewport
        };
        let _ = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("query after in-viewport edit");
        assert_eq!(
            warm.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "in-viewport edit must fail closed (query_is_position={query_is_position})"
        );
    }
}

#[test]
fn shifted_viewport_and_position_fail_closed_on_narrowing_after_offscreen_edit() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[800];
    let pt0 = line_starts[810];
    let narrow_end = line_starts[815];

    // Appending at EOB and then narrowing ZV into the visible rows (keeping BEGV
    // unchanged) must fail closed for both Viewport and Position so inaccessible
    // positions past the narrowed end are never projected.
    for query_is_position in [false, true] {
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
        apply_ghostel_props(&mut eval);
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {start0} t) (goto-char {pt0}))"
        ))
        .expect("setup");

        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);

        eval.eval_str(&format!(
            "(progn
               (save-excursion
                 (goto-char (point-max))
                 (insert (propertize \"[live-eob] 终端输出\\n\" 'face '(:foreground \"#50fa7b\"))))
               (narrow-to-region (point-min) {narrow_end}))"
        ))
        .expect("append EOB and narrow");

        warm.query_body_cache_state = QueryBodyCacheState::Produced;
        let scope = if query_is_position {
            neovm_core::window::WindowLayoutQueryScope::Position {
                target: neovm_edit::buffer::LispCharPos1::new(pt0 as i64),
            }
        } else {
            neovm_core::window::WindowLayoutQueryScope::Viewport
        };
        let warm_q = warm
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("query after EOB append + narrow");
        assert_eq!(
            warm.query_body_cache_state,
            QueryBodyCacheState::Produced,
            "narrowing ZV into retained rows after offscreen edit must fail closed (query_is_position={query_is_position})"
        );
        let mut cold = crate::font::metrics::test_catalog::layout_engine();
        let cold_q = cold
            .query_window_layout_with_policy(
                &mut eval,
                frame_id,
                win_id,
                scope,
                &RowsQueryPolicy::disabled(),
            )
            .expect("cold query after EOB append + narrow");
        assert_eq!(warm_q.end(), cold_q.end());
    }
}

#[test]
fn shifted_viewport_and_position_fail_closed_on_raw_visible_text_prop_mutation_before_eob_append() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[800];
    let in_vp = line_starts[810];
    let after_replaced = neovm_edit::buffer::LispCharPos1::new((in_vp + 4) as i64);

    // Exercise both:
    // - `reset_between = false`: proves `effective_dirty_char_start()` catches
    //   a raw visible interval-tree write followed by an EOB append.
    // - `reset_between = true`: simulates another frame calling
    //   `reset_unchanged_region()` after the raw visible write (clearing
    //   `text_props_dirty_start` while advancing `unchanged_text_props_mutation_tick`
    //   without changing `unchanged_modified_tick`), proving the
    //   `retained.text_props_mutation_tick != Some(buffer.unchanged_text_props_mutation_tick())`
    //   baseline check fails closed even when `effective_dirty_char_start()`
    //   only sees the later EOB append.
    for reset_between in [false, true] {
        for query_is_position in [false, true] {
            let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
            eval.frame_manager_mut()
                .get_mut(frame_id)
                .expect("frame")
                .set_window_system(Some(Value::symbol("neo")));
            apply_ghostel_props(&mut eval);
            eval.eval_str(&format!(
                "(progn (set-window-start (selected-window) {start0} t) (goto-char {in_vp}))"
            ))
            .expect("setup");

            let mut warm = crate::font::metrics::test_catalog::layout_engine();
            warm.layout_frame_rust(&mut eval, frame_id);

            // 1. Raw interval-tree write inside the visible viewport, widening
            //    line 810 so `after_replaced`'s x-coordinate shifts markedly.
            {
                let buf = eval.buffer_manager_mut().get_mut(buf_id).expect("buffer");
                let start_byte = buf.lisp_pos_to_emacs_byte_pos(
                    neovm_edit::buffer::LispCharPos1::new(in_vp as i64),
                );
                let end_byte = buf.lisp_pos_to_emacs_byte_pos(after_replaced);
                buf.text_props_put_property_in_emacs_byte_range(
                    neovm_edit::buffer::EmacsByteRange::new(start_byte, end_byte),
                    Value::symbol("display"),
                    Value::string("RAW_REPLACED_VISIBLE"),
                );
                if reset_between {
                    buf.reset_unchanged_region();
                }
            }

            // 2. Tracked EOB append strictly below the viewport.
            eval.eval_str(
                "(save-excursion
                   (goto-char (point-max))
                   (insert (propertize \"[live-eob] 终端输出\\n\" 'face '(:foreground \"#50fa7b\"))))",
            )
            .expect("append at EOB");

            warm.query_body_cache_state = QueryBodyCacheState::Produced;
            let scope = if query_is_position {
                neovm_core::window::WindowLayoutQueryScope::Position {
                    target: after_replaced,
                }
            } else {
                neovm_core::window::WindowLayoutQueryScope::Viewport
            };
            let warm_q = warm
                .query_window_layout_with_policy(
                    &mut eval,
                    frame_id,
                    win_id,
                    scope,
                    &RowsQueryPolicy::disabled(),
                )
                .expect("query after raw visible text-prop write + EOB append");
            assert_eq!(
                warm.query_body_cache_state,
                QueryBodyCacheState::Produced,
                "raw visible text-prop mutation followed by EOB append must fail closed (reset_between={reset_between}, query_is_position={query_is_position})"
            );
            let mut cold = crate::font::metrics::test_catalog::layout_engine();
            let cold_q = cold
                .query_window_layout_with_policy(
                    &mut eval,
                    frame_id,
                    win_id,
                    scope,
                    &RowsQueryPolicy::disabled(),
                )
                .expect("cold query");
            assert_eq!(warm_q.end(), cold_q.end());
            let warm_geom = warm_q.geometry().expect("warm geometry");
            let cold_geom = cold_q.geometry().expect("cold geometry");
            assert_eq!(
                warm_geom.rows, cold_geom.rows,
                "rebuilt rows must match canonical geometry (reset_between={reset_between}, query_is_position={query_is_position})"
            );
            assert_eq!(
                warm_geom.point_for_buffer_pos(after_replaced),
                cold_geom.point_for_buffer_pos(after_replaced),
                "post-replacement point coordinates must reflect RAW_REPLACED_VISIBLE (reset_between={reset_between}, query_is_position={query_is_position})"
            );
        }
    }
}

#[test]
fn partial_dirty_text_extent_prefix_folds_gnu_beg_unchanged_before_property_start() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[800];
    let prop_line_start = line_starts[805];
    let prev_line_start = line_starts[804];
    let req_end = line_starts[812];

    let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.eval_str(&format!(
        "(progn (set-window-start (selected-window) {start0} t) (goto-char {start0}))"
    ))
    .expect("setup");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);

    // Put a text property starting exactly on the first char of line 805.
    // `effective_dirty_char_start()` is `prop_line_start - 1` (0-based), while
    // GNU `textprop.c:87` `gnu_beg_unchanged()` backs up by one more char onto
    // line 804's trailing newline (`prop_line_start - 2` 0-based -> 1-based
    // `prop_line_start - 1`). Line 804 must therefore NOT be reused as a clean
    // prefix row; the tail walk must start at or before `prev_line_start`.
    eval.eval_str(&format!(
        "(put-text-property {prop_line_start} {} 'face 'bold)",
        prop_line_start + 4
    ))
    .expect("put-text-property");

    let prefix = warm
        .query_partial_dirty_gui_text_extent_prefix(
            &eval,
            frame_id,
            win_id,
            buf_id,
            neovm_edit::buffer::LispCharPos1::new(start0 as i64),
            neovm_edit::buffer::LispCharPos1::new(req_end as i64),
            None,
            None,
        )
        .expect("leading rows 800..804 should still produce a partial prefix");
    match prefix {
        crate::engine::retained_rows_query::PartialDirtyTextExtentPrefix::NeedsTail(pending) => {
            assert_eq!(
                pending.tail_start(),
                neovm_edit::buffer::LispCharPos1::new(prev_line_start as i64),
                "gnu_beg_unchanged() must invalidate row 804 while reusing rows 800..804 before property start {prop_line_start}",
            );
        }
        crate::engine::retained_rows_query::PartialDirtyTextExtentPrefix::Complete(_) => {
            panic!("expected NeedsTail after property write before req_end");
        }
    }
}

#[test]
fn backward_scroll_position_chains_multi_hop_pixels_geometry_prefixes() {
    check_backward_scroll_position_chains_multi_hop_pixels_geometry_prefixes(false);
}

#[test]
fn backward_scroll_position_chains_pixels_geometry_across_matrix_reallocation() {
    check_backward_scroll_position_chains_multi_hop_pixels_geometry_prefixes(true);
}

fn check_backward_scroll_position_chains_multi_hop_pixels_geometry_prefixes(reallocate: bool) {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[800];
    let start1 = line_starts[798];
    let start2 = line_starts[796];
    let backtrack1 = line_starts[797];
    let backtrack2 = line_starts[795];
    let target = neovm_edit::buffer::LispCharPos1::new(line_starts[810] as i64);

    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    apply_ghostel_props(&mut eval);
    eval.eval_str(&format!(
        "(progn
           (setq truncate-lines t)
           (setq auto-hscroll-mode nil)
           (set-window-start (selected-window) {start0} t)
           (goto-char {}))",
        target.as_i64()
    ))
    .expect("setup");

    let capacity = eval
        .frame_manager()
        .get(frame_id)
        .unwrap()
        .find_window(win_id)
        .unwrap()
        .display()
        .unwrap()
        .glyph_matrix_row_scale
        .clone();
    if reallocate {
        capacity.adjust(800, 0, 11).expect("initial allocation");
    }
    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);

    // Event #1: `backward_extent` queries `PixelsGeometry` covering `[797..800]`.
    // Use a tight pixel budget (95px ≈ 4 rows of 23px) so Event #2's entry stops
    // before `start0` (line 800), requiring a 2-hop chain `796 -> 798 -> 800`.
    let px1 = neovm_core::window::WindowLayoutQueryScope::PixelsGeometry {
        start: neovm_edit::buffer::LispCharPos1::new(backtrack1 as i64),
        height: std::num::NonZeroUsize::new(95).unwrap(),
    };
    warm.query_window_layout_observed_with_policy(
        &mut eval,
        frame_id,
        win_id,
        px1,
        &RowsQueryPolicy::disabled(),
        None,
    )
    .expect("hop 1 PixelsGeometry");

    // Event #2 (queued before redisplay): `backward_extent` queries `PixelsGeometry`
    // covering `[795..798]` (stops before `start0 = line 800`).
    let px2 = neovm_core::window::WindowLayoutQueryScope::PixelsGeometry {
        start: neovm_edit::buffer::LispCharPos1::new(backtrack2 as i64),
        height: std::num::NonZeroUsize::new(95).unwrap(),
    };
    let px2_res = warm
        .query_window_layout_observed_with_policy(
            &mut eval,
            frame_id,
            win_id,
            px2,
            &RowsQueryPolicy::disabled(),
            None,
        )
        .expect("hop 2 PixelsGeometry");
    assert!(
        px2_res.end().as_i64() <= start0 as i64,
        "hop 2 PixelsGeometry must stop before start0 to exercise multi-hop chaining"
    );

    // Move window-start to `start2` (2 hops above `start0`) with nonzero vscroll.
    eval.eval_str(&format!("(set-window-start (selected-window) {start2} t)"))
        .expect("set start2");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 6.0, true, true)
        .expect("set vscroll");

    if reallocate {
        let old = capacity.snapshot();
        let scale = usize::try_from(old.row_scale().get()).unwrap();
        let font_rows = (old.allocated_rows().unwrap() - 5) / scale + 1;
        let updated = capacity
            .adjust(i64::try_from(font_rows * 11).unwrap(), 0, 11)
            .expect("updated allocation");
        assert_ne!(updated.allocated_rows(), old.allocated_rows());
        assert_eq!(updated.row_scale(), old.row_scale());
    }

    let pos_scope = neovm_core::window::WindowLayoutQueryScope::Position { target };
    let warm_pos = warm
        .query_window_layout_observed_with_policy(
            &mut eval,
            frame_id,
            win_id,
            pos_scope,
            &RowsQueryPolicy::disabled(),
            None,
        )
        .expect("warm multi-hop Position query");
    assert_eq!(
        warm.query_body_cache_state,
        crate::engine::QueryBodyCacheState::Reused,
        "2-hop backward scroll across PixelsGeometry entries must reuse shifted retained snapshot"
    );

    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    let cold_pos = cold
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            pos_scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("cold Position query");
    assert_eq!(
        warm_pos
            .geometry()
            .expect("warm geom")
            .point_for_buffer_pos(target),
        cold_pos
            .geometry()
            .expect("cold geom")
            .point_for_buffer_pos(target),
        "2-hop backward PixelsGeometry shifted point must match cold canonical"
    );
    let _ = start1;
}

#[test]
fn shifted_position_reuses_truncated_lines_on_forward_and_backward_scroll() {
    // Build a buffer of long lines (~180 cols each) so every line is truncated
    // in an 800px window with `truncate-lines = t` (matching ghostel).
    let mut text = String::new();
    let mut line_starts = Vec::with_capacity(200);
    for i in 0..200usize {
        line_starts.push(text.chars().count() + 1);
        text.push_str(&format!(
            "line-{i:03} | {} END-{i:03}\n",
            "abcdefghij0123456789".repeat(8)
        ));
    }
    let start0 = line_starts[80];
    let start_fwd = line_starts[82];
    let start_bwd = line_starts[78];
    let visible_target = neovm_edit::buffer::LispCharPos1::new(line_starts[90] as i64);

    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 800, 500);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.eval_str(&format!(
        "(progn
           (setq truncate-lines t)
           (setq auto-hscroll-mode nil)
           (set-window-start (selected-window) {start0} t)
           (goto-char {}))",
        visible_target.as_i64()
    ))
    .expect("setup truncated buffer");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);

    // Verify rows actually truncated in the published snapshot.
    let published = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.redisplay_snapshot(win_id))
        .expect("published snapshot")
        .clone();
    let body_rows: Vec<_> = published
        .rows
        .iter()
        .filter(|r| r.start_buffer_pos.is_some())
        .collect();
    assert!(
        body_rows[0].truncated_end_buffer_pos.is_some()
            && body_rows[1].truncated_end_buffer_pos.is_some(),
        "test requires truncated body rows"
    );

    // 1. Forward scroll past truncated rows (line 80 -> line 82) with vscroll.
    eval.eval_str(&format!(
        "(set-window-start (selected-window) {start_fwd} t)"
    ))
    .expect("forward start");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 6.0, true, true)
        .expect("set vscroll");

    let fwd_scope = neovm_core::window::WindowLayoutQueryScope::Position {
        target: visible_target,
    };
    let warm_fwd = warm
        .query_window_layout_observed_with_policy(
            &mut eval,
            frame_id,
            win_id,
            fwd_scope,
            &RowsQueryPolicy::disabled(),
            None,
        )
        .expect("warm forward query");
    assert_eq!(
        warm.query_body_cache_state,
        crate::engine::QueryBodyCacheState::Reused,
        "forward scroll past truncated lines must reuse shifted retained snapshot"
    );
    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    let cold_fwd = cold
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            fwd_scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("cold forward query");
    assert_eq!(
        warm_fwd
            .geometry()
            .expect("warm fwd")
            .point_for_buffer_pos(visible_target),
        cold_fwd
            .geometry()
            .expect("cold fwd")
            .point_for_buffer_pos(visible_target),
        "forward shifted point must match cold canonical"
    );

    // 2. Backward scroll across truncated prefix rows (line 80 -> line 78):
    // First populate QueryCache with `PixelsGeometry` (same as `backward_extent`).
    eval.eval_str(&format!("(set-window-start (selected-window) {start0} t)"))
        .expect("restore start0");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 0.0, true, true)
        .expect("reset vscroll");
    warm.layout_frame_rust(&mut eval, frame_id);

    let px_scope = neovm_core::window::WindowLayoutQueryScope::PixelsGeometry {
        start: neovm_edit::buffer::LispCharPos1::new(start_bwd as i64),
        height: std::num::NonZeroUsize::new(200).unwrap(),
    };
    warm.query_window_layout_observed_with_policy(
        &mut eval,
        frame_id,
        win_id,
        px_scope,
        &RowsQueryPolicy::disabled(),
        None,
    )
    .expect("populate PixelsGeometry prefix");

    eval.eval_str(&format!(
        "(set-window-start (selected-window) {start_bwd} t)"
    ))
    .expect("backward start");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 4.0, true, true)
        .expect("set backward vscroll");

    // 2a. Target strictly below the truncated bottom row of the shifted viewport.
    let below_target = neovm_edit::buffer::LispCharPos1::new(line_starts[130] as i64);
    let below_scope = neovm_core::window::WindowLayoutQueryScope::Position {
        target: below_target,
    };
    let warm_below = warm
        .query_window_layout_observed_with_policy(
            &mut eval,
            frame_id,
            win_id,
            below_scope,
            &RowsQueryPolicy::disabled(),
            None,
        )
        .expect("warm backward below query");
    assert_eq!(
        warm.query_body_cache_state,
        crate::engine::QueryBodyCacheState::Reused,
        "backward scroll across truncated prefix with target strictly below truncated bottom row must reuse shifted retained snapshot"
    );
    let mut cold_bwd = crate::font::metrics::test_catalog::layout_engine();
    let cold_below = cold_bwd
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            below_scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("cold backward below query");
    assert_eq!(
        warm_below
            .geometry()
            .expect("warm below")
            .point_for_buffer_pos(below_target),
        cold_below
            .geometry()
            .expect("cold below")
            .point_for_buffer_pos(below_target),
        "backward shifted strictly-below disposition must match cold canonical"
    );

    // 2b. Fail-closed: target inside the truncated tail of the shifted bottom row
    // must match cold canonical (must NOT falsely reuse as StrictlyBelowViewport).
    let cold_last_row = cold_below
        .geometry()
        .expect("cold below geom")
        .rows
        .iter()
        .rev()
        .find(|r| r.start_buffer_pos.is_some())
        .expect("cold last body row");
    let trunc_end = cold_last_row
        .truncated_end_buffer_pos
        .expect("bottom row is truncated");
    let vis_end = cold_last_row.end_buffer_pos.expect("visible end");
    assert!(trunc_end > vis_end, "truncated tail must be non-empty");
    let tail_target = neovm_edit::buffer::LispCharPos1::new(vis_end.as_i64() + 5);
    let tail_scope = neovm_core::window::WindowLayoutQueryScope::Position {
        target: tail_target,
    };
    let warm_tail = warm
        .query_window_layout_observed_with_policy(
            &mut eval,
            frame_id,
            win_id,
            tail_scope,
            &RowsQueryPolicy::disabled(),
            None,
        )
        .expect("warm tail query");
    let mut cold_tail_engine = crate::font::metrics::test_catalog::layout_engine();
    let cold_tail = cold_tail_engine
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            tail_scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("cold tail query");
    assert_eq!(
        warm_tail
            .geometry()
            .expect("warm tail")
            .point_for_buffer_pos(tail_target),
        cold_tail
            .geometry()
            .expect("cold tail")
            .point_for_buffer_pos(tail_target),
        "truncated-tail target must match cold canonical"
    );
}

#[test]
fn shifted_coordinate_y_reuses_retained_on_forward_and_backward_scroll_and_fails_closed() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[800];
    let start_fwd = line_starts[803];
    let start_bwd = line_starts[797];
    let pt0 = line_starts[810];

    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    apply_ghostel_props(&mut eval);
    eval.eval_str(&format!(
        "(progn
           (setq truncate-lines t)
           (setq auto-hscroll-mode nil)
           (set-window-start (selected-window) {start0} t)
           (goto-char {pt0}))"
    ))
    .expect("setup");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);

    let published = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.redisplay_snapshot(win_id))
        .expect("published snapshot")
        .clone();
    let body_top = (published.regions.text_body.y - published.regions.outer.y) as i64;
    let body_bottom = (published.regions.text_body.bottom() - published.regions.outer.y) as i64;

    // 1. Forward scroll (`dy < 0`, matching `pixel-scroll-precision-scroll-down-page`):
    //    `Viewport` fails `covers_viewport` because `dy < 0` leaves an unmeasured
    //    bottom gap, whereas `CoordinateY { y }` near the top MUST reuse and match cold.
    eval.eval_str(&format!(
        "(set-window-start (selected-window) {start_fwd} t)"
    ))
    .expect("forward start");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 8.0, true, true)
        .expect("forward vscroll");

    let top_y = body_top + 25;
    let fwd_coord_scope = neovm_core::window::WindowLayoutQueryScope::CoordinateY { y: top_y };
    let warm_fwd = warm
        .query_window_layout_observed_with_policy(
            &mut eval,
            frame_id,
            win_id,
            fwd_coord_scope,
            &RowsQueryPolicy::disabled(),
            None,
        )
        .expect("warm forward CoordinateY");
    assert_eq!(
        warm.query_body_cache_state,
        crate::engine::QueryBodyCacheState::Reused,
        "forward scroll CoordinateY inside shifted rows must reuse retained snapshot"
    );
    let mut cold_fwd_engine = crate::font::metrics::test_catalog::layout_engine();
    let cold_fwd = cold_fwd_engine
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            neovm_core::window::WindowLayoutQueryScope::Viewport,
            &RowsQueryPolicy::disabled(),
        )
        .expect("cold forward Viewport");
    let at_top = neovm_core::window::TextAreaCoordinate::new(0, top_y, body_top);
    assert_eq!(
        warm_fwd
            .geometry()
            .expect("warm fwd geom")
            .point_at_coords(at_top),
        cold_fwd
            .geometry()
            .expect("cold fwd geom")
            .point_at_coords(at_top),
        "forward CoordinateY hit must match cold canonical point_at_coords"
    );

    // 1b. Fail-closed: CoordinateY in the unmeasured bottom gap of a forward scroll
    //     must NOT reuse shifted retained rows (must produce canonical).
    let bottom_gap_y = body_bottom - 5;
    let gap_scope = neovm_core::window::WindowLayoutQueryScope::CoordinateY { y: bottom_gap_y };
    let warm_gap = warm
        .query_window_layout_observed_with_policy(
            &mut eval,
            frame_id,
            win_id,
            gap_scope,
            &RowsQueryPolicy::disabled(),
            None,
        )
        .expect("warm forward gap CoordinateY");
    assert_eq!(
        warm.query_body_cache_state,
        crate::engine::QueryBodyCacheState::Produced,
        "CoordinateY in unmeasured forward-scroll bottom gap must fail closed"
    );
    let at_gap = neovm_core::window::TextAreaCoordinate::new(0, bottom_gap_y, body_top);
    assert_eq!(
        warm_gap
            .geometry()
            .expect("warm gap geom")
            .point_at_coords(at_gap),
        cold_fwd
            .geometry()
            .expect("cold fwd geom")
            .point_at_coords(at_gap),
        "forward bottom-gap CoordinateY must match cold canonical"
    );

    // 2. Backward scroll (`dy > 0`, matching `pixel-scroll-precision-scroll-up-page`):
    //    Restore published at `start0`, populate `PixelsGeometry` prefix `[start_bwd, start0)`,
    //    then shift to `start_bwd` + vscroll.
    eval.eval_str(&format!("(set-window-start (selected-window) {start0} t)"))
        .expect("restore start0");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 0.0, true, true)
        .expect("reset vscroll");
    warm.layout_frame_rust(&mut eval, frame_id);

    let px_scope = neovm_core::window::WindowLayoutQueryScope::PixelsGeometry {
        start: neovm_edit::buffer::LispCharPos1::new(start_bwd as i64),
        height: std::num::NonZeroUsize::new(200).unwrap(),
    };
    warm.query_window_layout_observed_with_policy(
        &mut eval,
        frame_id,
        win_id,
        px_scope,
        &RowsQueryPolicy::disabled(),
        None,
    )
    .expect("populate PixelsGeometry prefix");

    eval.eval_str(&format!(
        "(set-window-start (selected-window) {start_bwd} t)"
    ))
    .expect("backward start");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 5.0, true, true)
        .expect("backward vscroll");

    // 2a. CoordinateY near the bottom (matching `posn-at-x-y 0 (- max-y delta)`)
    //     MUST reuse shifted retained rows and match cold canonical.
    let bwd_bottom_y = body_bottom - 30;
    let bwd_coord_scope =
        neovm_core::window::WindowLayoutQueryScope::CoordinateY { y: bwd_bottom_y };
    let warm_bwd = warm
        .query_window_layout_observed_with_policy(
            &mut eval,
            frame_id,
            win_id,
            bwd_coord_scope,
            &RowsQueryPolicy::disabled(),
            None,
        )
        .expect("warm backward CoordinateY");
    assert_eq!(
        warm.query_body_cache_state,
        crate::engine::QueryBodyCacheState::Reused,
        "backward scroll CoordinateY inside shifted rows must reuse retained snapshot"
    );
    let mut cold_bwd_engine = crate::font::metrics::test_catalog::layout_engine();
    let cold_bwd = cold_bwd_engine
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            neovm_core::window::WindowLayoutQueryScope::Viewport,
            &RowsQueryPolicy::disabled(),
        )
        .expect("cold backward Viewport");
    let at_bwd_bottom = neovm_core::window::TextAreaCoordinate::new(0, bwd_bottom_y, body_top);
    assert_eq!(
        warm_bwd
            .geometry()
            .expect("warm bwd geom")
            .point_at_coords(at_bwd_bottom),
        cold_bwd
            .geometry()
            .expect("cold bwd geom")
            .point_at_coords(at_bwd_bottom),
        "backward CoordinateY hit must match cold canonical point_at_coords"
    );

    // 2b. Fail-closed: CoordinateY in the newly revealed top prefix of a backward
    //     scroll (`y < first_shifted_y`) must NOT reuse shifted retained rows.
    let bwd_top_y = body_top + 5;
    let bwd_top_scope = neovm_core::window::WindowLayoutQueryScope::CoordinateY { y: bwd_top_y };
    let warm_bwd_top = warm
        .query_window_layout_observed_with_policy(
            &mut eval,
            frame_id,
            win_id,
            bwd_top_scope,
            &RowsQueryPolicy::disabled(),
            None,
        )
        .expect("warm backward top-prefix CoordinateY");
    assert_eq!(
        warm.query_body_cache_state,
        crate::engine::QueryBodyCacheState::Produced,
        "CoordinateY in newly revealed backward-scroll top prefix must fail closed"
    );
    let at_bwd_top = neovm_core::window::TextAreaCoordinate::new(0, bwd_top_y, body_top);
    assert_eq!(
        warm_bwd_top
            .geometry()
            .expect("warm bwd top geom")
            .point_at_coords(at_bwd_top),
        cold_bwd
            .geometry()
            .expect("cold bwd geom")
            .point_at_coords(at_bwd_top),
        "backward top-prefix CoordinateY must match cold canonical"
    );
}

#[test]
fn newer_partial_pixels_geometry_with_invalid_hop_boundary_falls_back_to_older_full_span_entry() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[800];
    let start2 = line_starts[796];
    let full_start = line_starts[795];
    let partial_start = line_starts[794];
    let target = neovm_edit::buffer::LispCharPos1::new(line_starts[810] as i64);

    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    apply_ghostel_props(&mut eval);
    eval.eval_str(&format!(
        "(progn
           (setq truncate-lines t)
           (setq auto-hscroll-mode nil)
           (set-window-display-table (selected-window) (progn (put 'display-table 'char-table-extra-slots 18) (make-char-table 'display-table)))
           (set-window-start (selected-window) {start0} t)
           (goto-char {}))",
        target.as_i64()
    ))
    .expect("setup");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);

    // Older entry covers `[full_start..start0]` completely (direct 1-hop match from `start2`).
    let full_scope = neovm_core::window::WindowLayoutQueryScope::PixelsGeometry {
        start: neovm_edit::buffer::LispCharPos1::new(full_start as i64),
        height: std::num::NonZeroUsize::new(300).unwrap(),
    };
    let full_res = warm
        .query_window_layout_observed_with_policy(
            &mut eval,
            frame_id,
            win_id,
            full_scope,
            &RowsQueryPolicy::disabled(),
            None,
        )
        .expect("older full-span PixelsGeometry");
    assert!(
        full_res.end().as_i64() > start0 as i64,
        "older PixelsGeometry must span past start0"
    );

    // Newer partial entry starts earlier (`partial_start < full_start`) with a tight
    // pixel budget covering `start2` and at least one restart row past `start2`,
    // while stopping before `start0`. With an active window-display-table,
    // intermediate hop boundaries are invalid, so `cached_prefix_hop` must skip
    // this newer partial entry and fall back to the older full-span entry.
    let partial_scope = neovm_core::window::WindowLayoutQueryScope::PixelsGeometry {
        start: neovm_edit::buffer::LispCharPos1::new(partial_start as i64),
        height: std::num::NonZeroUsize::new(80).unwrap(),
    };
    let partial_res = warm
        .query_window_layout_observed_with_policy(
            &mut eval,
            frame_id,
            win_id,
            partial_scope,
            &RowsQueryPolicy::disabled(),
            None,
        )
        .expect("newer partial PixelsGeometry");
    assert!(
        partial_res.end().as_i64() < start0 as i64,
        "newer partial PixelsGeometry must stop before start0"
    );

    let metrics = warm
        .query_cache
        .cached_prefix_metrics_to(
            &eval,
            crate::engine::query_cache::CachedPrefixMetricsRequest {
                frame: frame_id,
                window: win_id,
                start: neovm_edit::buffer::LispCharPos1::new(start2 as i64),
                end: neovm_edit::buffer::LispCharPos1::new(start0 as i64),
                point_move_affects_geometry: false,
                text_body_width: 1200.0,
                paragraph_direction: crate::bidi::ParagraphDirection::LeftToRight,
            },
        )
        .expect(
            "newer partial entry with invalid intermediate hop boundary must fall back to older full-span entry",
        );
    assert_eq!(metrics.rows, 4, "4 lines between line 796 and line 800");
    assert!(metrics.height > 0);
}

#[test]
fn incremental_replay_reuses_right_truncated_rows_on_scroll_and_bottom_edit() {
    let mut text = String::new();
    let mut line_starts = Vec::with_capacity(200);
    for i in 0..200usize {
        line_starts.push(text.chars().count() + 1);
        text.push_str(&format!(
            "line-{i:03} | {} END-{i:03}\n",
            "abcdefghij0123456789".repeat(8)
        ));
    }
    let start0 = line_starts[160];
    let start1 = line_starts[162];
    let pt0 = line_starts[175];

    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 800, 500);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.eval_str(&format!(
        "(progn
           (setq truncate-lines t)
           (setq auto-hscroll-mode nil)
           (set-window-start (selected-window) {start0} t)
           (goto-char {pt0}))"
    ))
    .expect("setup truncated buffer");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);

    // 1. Pure scroll_replay across right-truncated rows (with right-arrow fringe bitmap).
    eval.eval_str(&format!("(set-window-start (selected-window) {start1} t)"))
        .expect("scroll forward");
    warm.layout_frame_rust(&mut eval, frame_id);
    let scroll_stats = warm.last_layout_stats();
    assert_eq!(
        scroll_stats.full_windows, 0,
        "scroll_replay must reuse right-truncated rows instead of full rebuild"
    );
    assert!(
        scroll_stats.reused_shifted_rows > 0,
        "scroll_replay must shift and reuse unchanged truncated rows"
    );

    // 2. edit_scroll_replay: append a new line at EOB + shift window-start forward
    // while keeping point visible in the viewport.
    let start2 = line_starts[163];
    eval.eval_str(&format!(
        "(progn
           (save-excursion
             (goto-char (point-max))
             (insert \"appended-live-output-line\\n\"))
           (set-window-start (selected-window) {start2} t))"
    ))
    .expect("append and scroll");
    warm.layout_frame_rust(&mut eval, frame_id);
    let edit_scroll_stats = warm.last_layout_stats();
    assert_eq!(
        edit_scroll_stats.full_windows, 0,
        "edit_scroll_replay must reuse unchanged right-truncated rows, got {edit_scroll_stats:?}"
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
        "edit_scroll_replay with truncated rows must match cold full layout"
    );

    // 3. edit_replay: edit inside the right-truncated tail of a visible row
    // must still mark that row dirty (via `truncated_end_buffer_pos`) while
    // reusing clean truncated rows above it, and match cold full layout.
    let tail_edit_pos = line_starts[170] + 120;
    eval.eval_str(&format!(
        "(save-excursion
           (goto-char {tail_edit_pos})
           (insert \"\\nsplit-from-truncated-tail\"))"
    ))
    .expect("edit inside truncated tail");
    warm.layout_frame_rust(&mut eval, frame_id);
    let tail_edit_stats = warm.last_layout_stats();
    assert_eq!(
        tail_edit_stats.full_windows, 0,
        "edit_replay must reuse clean right-truncated rows above the dirty truncated tail, got {tail_edit_stats:?}"
    );
    let warm_tail_snap = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.redisplay_snapshot(win_id))
        .expect("warm tail snapshot")
        .clone();
    let mut cold_tail = crate::font::metrics::test_catalog::layout_engine();
    cold_tail.layout_frame_rust(&mut eval, frame_id);
    let cold_tail_snap = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.redisplay_snapshot(win_id))
        .expect("cold tail snapshot")
        .clone();
    assert_eq!(
        warm_tail_snap.rows, cold_tail_snap.rows,
        "edit inside a right-truncated tail must match cold full layout"
    );

    // 4. edit_replay below-reuse: inserting text on a short line above reused
    // right-truncated rows must shift `truncated_end_buffer_pos` on the reused
    // suffix rows so the published snapshot matches cold full layout.
    let short_line_pos = eval
        .eval_str("(save-excursion (goto-char (window-start)) (forward-line 8) (point))")
        .expect("short line pos")
        .as_fixnum()
        .expect("fixnum");
    eval.eval_str(&format!(
        "(save-excursion
           (goto-char {short_line_pos})
           (insert \"short-prefix-\"))"
    ))
    .expect("edit above truncated rows");
    warm.layout_frame_rust(&mut eval, frame_id);
    let warm_below_snap = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.redisplay_snapshot(win_id))
        .expect("warm below snapshot")
        .clone();
    let mut cold_below = crate::font::metrics::test_catalog::layout_engine();
    cold_below.layout_frame_rust(&mut eval, frame_id);
    let cold_below_snap = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.redisplay_snapshot(win_id))
        .expect("cold below snapshot")
        .clone();
    assert_eq!(
        warm_below_snap.rows, cold_below_snap.rows,
        "reused right-truncated rows below an edit must shift truncated_end_buffer_pos identically to cold full layout"
    );
}

#[test]
fn partial_dirty_text_extent_reuses_prefix_with_divergent_point_and_disjoint_eob_overlay_edit() {
    let (text, line_starts) = build_ghostel_1500_lines();
    let start0 = line_starts[1450];
    let pt_old = line_starts[1460];

    let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 1200, 823);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    apply_ghostel_props(&mut eval);
    eval.eval_str(&format!(
        "(progn
           (setq truncate-lines t)
           (setq auto-hscroll-mode nil)
           (set-window-start (selected-window) {start0} t)
           (goto-char {pt_old}))"
    ))
    .expect("setup");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);

    // Simulate `ghostel--redraw-now`: append at EOB, move buffer point to EOB
    // (while window-point has not yet been updated), and create/move an overlay
    // strictly at EOB (disjoint from the clean prefix).
    eval.eval_str(
        "(progn
           (goto-char (point-max))
           (insert \"live-spinner-tick\\n\")
           (let ((ov (make-overlay (point-max) (point-max))))
             (overlay-put ov 'after-string \" \")))",
    )
    .expect("simulate ghostel redraw");

    let body_width = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .shared_redisplay_snapshot(win_id)
        .expect("published")
        .regions
        .text_body
        .width as usize;
    let req_end = eval
        .buffer_manager()
        .get(buf_id)
        .expect("buf")
        .point_max_lisp_char_pos();
    let prefix = warm.query_partial_dirty_gui_text_extent_prefix(
        &eval,
        frame_id,
        win_id,
        buf_id,
        neovm_edit::buffer::LispCharPos1::new(start0 as i64),
        req_end,
        Some(body_width),
        None,
    );
    assert!(
        matches!(
            prefix,
            Some(crate::engine::retained_rows_query::PartialDirtyTextExtentPrefix::NeedsTail(_))
        ),
        "partial-dirty TextExtentGeometry must reuse clean prefix even when buffer point diverges from window point and a disjoint EOB overlay changed"
    );

    // End-to-end splice_if_still_valid check: full query_window_layout must
    // succeed via spliced prefix+tail and match cold full layout.
    let scope = neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
        buffer: buf_id,
        start: neovm_edit::buffer::LispCharPos1::new(start0 as i64),
        end: req_end,
        width: Some(body_width),
        height: None,
    };
    let spliced = warm
        .query_window_layout(&mut eval, frame_id, win_id, scope)
        .expect("spliced TextExtentGeometry");
    assert_eq!(
        warm.query_body_cache_state,
        QueryBodyCacheState::Reused,
        "end-to-end TextExtentGeometry query must reuse the spliced prefix rather than falling back"
    );
    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    let canonical = cold
        .query_window_layout(&mut eval, frame_id, win_id, scope)
        .expect("cold TextExtentGeometry");
    assert_eq!(
        spliced.geometry().expect("spliced geom").rows,
        canonical.geometry().expect("cold geom").rows,
        "spliced partial-dirty TextExtentGeometry with divergent point and EOB overlay must match cold"
    );

    // Fail-closed: adding a face-only overlay inside the prefix must decline reuse.
    let prefix_ov_pos = line_starts[1452];
    eval.eval_str(&format!(
        "(let ((ov (make-overlay {prefix_ov_pos} {})))
           (overlay-put ov 'face 'bold))",
        prefix_ov_pos + 4
    ))
    .expect("add prefix face overlay");
    let declined = warm.query_partial_dirty_gui_text_extent_prefix(
        &eval,
        frame_id,
        win_id,
        buf_id,
        neovm_edit::buffer::LispCharPos1::new(start0 as i64),
        req_end,
        Some(body_width),
        None,
    );
    assert!(
        declined.is_none(),
        "face overlay added inside prefix must fail closed when overlay_modified_tick changed"
    );
}
