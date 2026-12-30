//! Regression test for `query_shifted_retained_position_snapshot` answering
//! `NotVisible` when `target` lies strictly below the bottom of a shifted
//! viewport without falling back to a full layout.

use super::*;

fn build_200_line_buffer() -> (String, Vec<usize>) {
    let mut text = String::with_capacity(200 * 48);
    let mut line_starts = Vec::with_capacity(201);
    let mut pos = 1usize;
    for i in 0..200 {
        line_starts.push(pos);
        let line = format!("line {i:03}: abcdefghijklmnopqrstuvwxyz\n");
        pos += line.chars().count();
        text.push_str(&line);
    }
    line_starts.push(pos);
    (text, line_starts)
}

#[test]
fn shifted_position_below_viewport_reuses_retained_snapshot_and_matches_canonical() {
    let (text, line_starts) = build_200_line_buffer();
    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 800, 300);
    realize_test_gui_frame(&mut eval, frame_id);

    // Keep point visible inside the viewport during initial layout so redisplay
    // does not recenter, while querying `target` at line 150 (strictly below
    // the 300px viewport, never present in `published.points`).
    eval.eval_str(&format!(
        "(progn (set-window-start (selected-window) {}) (goto-char {}))",
        line_starts[20], line_starts[25]
    ))
    .expect("setup");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 6.0, true, true)
        .expect("vscroll 6");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);

    // Pure vscroll downward shift (vscroll 6 -> 2, dy = +4px) pushes bottom rows
    // past body_bottom while keeping target (line 150) strictly below the viewport.
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 2.0, true, true)
        .expect("vscroll 2");

    let target = neovm_core::buffer::LispCharPos1::new(line_starts[150] as i64);
    let scope = neovm_core::window::WindowLayoutQueryScope::Position { target };
    let warm_q = warm
        .query_window_layout(&mut eval, frame_id, win_id, scope)
        .expect("warm position query");
    assert_eq!(
        warm.query_body_cache_state,
        QueryBodyCacheState::Reused,
        "target strictly below shifted viewport must reuse retained snapshot"
    );

    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    let cold_q = cold
        .query_window_layout(&mut eval, frame_id, win_id, scope)
        .expect("cold position query");
    assert_eq!(cold.query_body_cache_state, QueryBodyCacheState::Produced);

    let warm_snap = warm_q.geometry().expect("warm geometry");
    let cold_snap = cold_q.geometry().expect("cold geometry");
    assert!(
        warm_snap.point_for_buffer_pos(target).is_none(),
        "warm snapshot must report target not visible"
    );
    assert!(
        cold_snap.point_for_buffer_pos(target).is_none(),
        "cold snapshot must report target not visible"
    );
    let warm_body: Vec<_> = warm_snap
        .rows
        .iter()
        .filter(|r| r.start_buffer_pos.is_some())
        .collect();
    let cold_body: Vec<_> = cold_snap
        .rows
        .iter()
        .filter(|r| r.start_buffer_pos.is_some())
        .collect();
    assert_eq!(warm_body, cold_body);
}

#[test]
fn shifted_position_reuses_rows_after_allocation_only_vscroll_change() {
    let (text, line_starts) = build_200_line_buffer();
    for target_line in [25, 150] {
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 800, 300);
        realize_test_gui_frame(&mut eval, frame_id);
        eval.eval_str(&format!(
            "(progn (setq display-line-numbers nil) (set-window-start (selected-window) {}) (goto-char {}))",
            line_starts[20], line_starts[25]
        ))
        .expect("setup");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 6.0, true, true)
            .expect("vscroll 6");
        // Set up the desired-matrix allocation independently of viewport
        // geometry, as happens after a GUI vscroll allocation adjustment.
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
        capacity.adjust(300, -6, 11).expect("initial allocation");
        let mut warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);
        let old = capacity.snapshot();
        assert!(old.allocated_rows().is_some());

        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 2.0, true, true)
            .expect("vscroll 2");
        // Simulate the capacity-only update. Keep the row scale, live window
        // geometry and every font and source input unchanged.
        let old_rows = old.allocated_rows().unwrap();
        let scale = usize::try_from(old.row_scale().get()).unwrap();
        let font_rows = (old_rows - 5) / scale + 1;
        let new = capacity
            .adjust(i64::try_from(font_rows * 11).unwrap(), 0, 11)
            .expect("updated allocation");
        assert_eq!(new.row_scale(), old.row_scale());
        assert_ne!(new.allocated_rows(), old.allocated_rows());

        let target = neovm_core::buffer::LispCharPos1::new(line_starts[target_line] as i64);
        let scope = neovm_core::window::WindowLayoutQueryScope::Position { target };
        let warm_q = warm
            .query_window_layout(&mut eval, frame_id, win_id, scope)
            .expect("warm query");
        assert_eq!(
            warm.query_body_cache_state,
            QueryBodyCacheState::Reused,
            "matrix allocation alone must not invalidate the position query"
        );
        let mut cold = crate::font::metrics::test_catalog::layout_engine();
        let cold_q = cold
            .query_window_layout(&mut eval, frame_id, win_id, scope)
            .expect("canonical query");
        assert_eq!(cold.query_body_cache_state, QueryBodyCacheState::Produced);
        assert_eq!(
            warm_q.geometry().unwrap().point_for_buffer_pos(target),
            cold_q.geometry().unwrap().point_for_buffer_pos(target)
        );
    }
}

#[test]
fn backward_shifted_position_remeasures_clipped_truncated_target_prefix() {
    check_shifted_clipped_truncated_target_prefix(ClippedShift::Backward);
}

#[test]
fn pure_vscroll_shifted_position_remeasures_clipped_truncated_target_prefix() {
    check_shifted_clipped_truncated_target_prefix(ClippedShift::PureVscroll);
}

#[test]
fn forward_shifted_position_remeasures_clipped_truncated_target_prefix() {
    check_shifted_clipped_truncated_target_prefix(ClippedShift::Forward);
}

#[test]
fn backward_shifted_position_remeasures_clipped_target_with_prefix_only_drift() {
    check_shifted_clipped_truncated_target_prefix(ClippedShift::PrefixOnly);
}

#[derive(Clone, Copy)]
enum ClippedShift {
    Backward,
    PureVscroll,
    Forward,
    PrefixOnly,
}

fn check_shifted_clipped_truncated_target_prefix(shift: ClippedShift) {
    let (text, line_starts) = build_200_line_buffer();
    let (mut eval, frame_id, buf_id, win_id) = incr_editing_frame(&text, 800, 300);
    realize_test_gui_frame(&mut eval, frame_id);
    let mut setup = String::from(
        "(progn
           (setq truncate-lines t word-wrap nil display-line-numbers nil)
           (internal-set-lisp-face-attribute 'shifted-tall-test :height 200 (selected-frame))",
    );
    // This minimal evaluator fixture does not load the Lisp definition of
    // 'not'. Construct the exact text-property updates in Rust instead.
    for &start in line_starts.iter().take(200) {
        setup.push_str(&format!(
            " (put-text-property {} {} 'face 'shifted-tall-test)",
            start + 5,
            start + 6,
        ));
    }
    setup.push_str(&format!(
        " (set-window-start (selected-window) {}) (goto-char {}))",
        line_starts[20], line_starts[25],
    ));
    eval.eval_str(&setup).expect("setup");
    let allocation = eval
        .frame_manager()
        .get(frame_id)
        .unwrap()
        .find_window(win_id)
        .unwrap()
        .display()
        .unwrap()
        .glyph_matrix_row_scale
        .clone();
    allocation.adjust(300, 0, 11).expect("initial allocation");
    let mut initial_vscroll = if matches!(shift, ClippedShift::PureVscroll) {
        6
    } else {
        0
    };
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, initial_vscroll as f64, true, true)
        .expect("initial vscroll");
    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);
    if matches!(shift, ClippedShift::Forward) {
        // Start with nearly the entire first row scrolled out so advancing
        // one source row can still leave a clipped retained bottom row.
        let row_height = eval
            .frame_manager()
            .get(frame_id)
            .unwrap()
            .redisplay_snapshot(win_id)
            .unwrap()
            .rows
            .iter()
            .find(|r| r.start_buffer_pos.is_some())
            .unwrap()
            .height;
        initial_vscroll = row_height - 1;
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, initial_vscroll as f64, true, true)
            .expect("forward initial vscroll");
        warm = crate::font::metrics::test_catalog::layout_engine();
        warm.layout_frame_rust(&mut eval, frame_id);
    }
    let initial = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.redisplay_snapshot(win_id))
        .expect("initial retained snapshot")
        .clone();
    let body_bottom = (initial.regions.text_body.bottom() - initial.regions.outer.y).round() as i64;
    let body_rows: Vec<_> = initial
        .rows
        .iter()
        .filter(|row| row.start_buffer_pos.is_some())
        .collect();
    let line_height = body_rows[0].height;
    assert!(line_height > 1);
    let prefix_lines = match shift {
        ClippedShift::Backward => 1,
        ClippedShift::PureVscroll => 0,
        ClippedShift::Forward => -1,
        ClippedShift::PrefixOnly => 2,
    };
    let (vscroll, target) = (0..line_height)
        .filter(|&vscroll| prefix_lines != 0 || vscroll != initial_vscroll)
        .find_map(|vscroll| {
            let dy = prefix_lines * line_height + initial_vscroll - vscroll;
            body_rows
                .iter()
                .find(|r| r.y + dy < body_bottom && r.y + dy + r.height > body_bottom)
                .and_then(|r| r.start_buffer_pos)
                .map(|target| (vscroll, target))
        })
        .expect("one shifted bottom row must be partially visible");
    let old = allocation.snapshot();
    let row_scale = old.row_scale().get() as usize;
    let font_rows = (old.allocated_rows().unwrap() - 5) / row_scale + 1;
    let change_allocation = || {
        let new = allocation.adjust((font_rows * 11) as i64, 0, 11).unwrap();
        assert_ne!(old.allocated_rows(), new.allocated_rows());
        assert_eq!(old.row_scale(), new.row_scale());
    };
    if matches!(shift, ClippedShift::PrefixOnly) {
        // Only the earlier hop (18 -> 19) has stale allocation. The
        // retained snapshot and the last hop (19 -> 20) must stay current.
        change_allocation();
        let earlier = neovm_core::buffer::LispCharPos1::new(line_starts[18] as i64);
        let earlier_q = warm
            .query_window_layout_observed_with_policy(
                &mut eval,
                frame_id,
                win_id,
                neovm_core::window::WindowLayoutQueryScope::PixelsGeometry {
                    start: earlier,
                    height: std::num::NonZeroUsize::new((line_height + 1) as usize).unwrap(),
                },
                &RowsQueryPolicy::disabled(),
                None,
            )
            .expect("earlier prefix hop");
        assert!(earlier_q.end().as_i64() <= line_starts[20] as i64);
        assert!(
            !earlier_q.geometry().unwrap().rows.iter().any(|row| {
                row.start_buffer_pos
                    == Some(neovm_core::buffer::LispCharPos1::new(
                        line_starts[20] as i64,
                    ))
            }),
            "earlier hop must not cover the final anchor"
        );
        allocation
            .adjust(300, 0, 11)
            .expect("restore retained allocation");
        assert_eq!(allocation.snapshot(), old);
    }
    if prefix_lines > 0 {
        let prefix = neovm_core::buffer::LispCharPos1::new(line_starts[19] as i64);
        warm.query_window_layout_observed_with_policy(
            &mut eval,
            frame_id,
            win_id,
            neovm_core::window::WindowLayoutQueryScope::PixelsGeometry {
                start: prefix,
                height: std::num::NonZeroUsize::new((line_height * 3) as usize).unwrap(),
            },
            &RowsQueryPolicy::disabled(),
            None,
        )
        .expect("measure prefix");
        eval.eval_str(&format!(
            "(set-window-start (selected-window) {} t)",
            line_starts[(20 - prefix_lines) as usize]
        ))
        .expect("backward start");
    } else if matches!(shift, ClippedShift::Forward) {
        eval.eval_str(&format!(
            "(set-window-start (selected-window) {} t)",
            line_starts[21]
        ))
        .expect("forward start");
    }
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, vscroll as f64, true, true)
        .expect("partial vscroll");
    if !matches!(shift, ClippedShift::PrefixOnly) {
        change_allocation();
    } else {
        assert_eq!(allocation.snapshot(), old);
        let paragraph_direction = crate::neovm_bridge::layout_paragraph_directions(
            eval.buffer_manager().get(buf_id).unwrap(),
            eval.variables(),
        )
        .text;
        let metrics = |start: usize, end: usize| {
            warm.query_cache
                .cached_prefix_metrics_to(
                    &eval,
                    crate::engine::query_cache::CachedPrefixMetricsRequest {
                        frame: frame_id,
                        window: win_id,
                        start: neovm_core::buffer::LispCharPos1::new(line_starts[start] as i64),
                        end: neovm_core::buffer::LispCharPos1::new(line_starts[end] as i64),
                        point_move_affects_geometry: false,
                        text_body_width: initial.regions.text_body.width,
                        paragraph_direction,
                    },
                )
                .expect("certified prefix metrics")
        };
        let first = metrics(18, 19);
        let last = metrics(19, 20);
        let combined = metrics(18, 20);
        assert!(first.allocation_changed);
        assert!(!last.allocation_changed);
        assert!(combined.allocation_changed);
        assert_eq!(combined.rows, first.rows + last.rows);
        assert_eq!(combined.height, first.height + last.height);
    }

    let scope = neovm_core::window::WindowLayoutQueryScope::Position { target };
    let warm_q = warm
        .query_window_layout_observed_with_policy(
            &mut eval,
            frame_id,
            win_id,
            scope,
            &RowsQueryPolicy::disabled(),
            None,
        )
        .expect("warm target");
    assert_eq!(warm.query_body_cache_state, QueryBodyCacheState::Produced);
    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    let cold_q = cold
        .query_window_layout_with_policy(
            &mut eval,
            frame_id,
            win_id,
            scope,
            &RowsQueryPolicy::disabled(),
        )
        .expect("canonical target");
    let warm = warm_q.geometry().unwrap();
    let cold = cold_q.geometry().unwrap();
    let warm_point = warm
        .point_for_buffer_pos(target)
        .expect("warm target point");
    let cold_point = cold
        .point_for_buffer_pos(target)
        .expect("canonical target point");
    assert_eq!(warm_point, cold_point);
    assert_eq!(
        warm.row_metrics(warm_point.row),
        cold.row_metrics(cold_point.row),
        "clipped target must preserve canonical prefix metrics"
    );
}

#[test]
fn shifted_position_fails_closed_for_target_in_truncated_tail_of_last_visible_row() {
    let shifted_last_line = {
        let mut text = String::new();
        let mut line_starts = Vec::new();
        let mut pos = 1usize;
        for i in 0..80 {
            line_starts.push(pos);
            let line = format!("line {i:03}: short\n");
            pos += line.chars().count();
            text.push_str(&line);
        }
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 320, 300);
        realize_test_gui_frame(&mut eval, frame_id);
        eval.eval_str(&format!(
            "(progn (make-local-variable 'truncate-lines) (setq truncate-lines t) (set-window-start (selected-window) {}) (goto-char {}))",
            line_starts[20], line_starts[22]
        ))
        .expect("setup truncated probe");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 6.0, true, true)
            .expect("vscroll 6");
        let mut probe = crate::font::metrics::test_catalog::layout_engine();
        probe.layout_frame_rust(&mut eval, frame_id);
        let initial_snap = eval
            .frame_manager()
            .get(frame_id)
            .and_then(|f| f.redisplay_snapshot(win_id))
            .expect("initial snapshot")
            .clone();
        let body_bottom =
            (initial_snap.regions.text_body.bottom() - initial_snap.regions.outer.y).round() as i64;
        let shifted_last = initial_snap
            .rows
            .iter()
            .filter(|r| r.start_buffer_pos.is_some())
            .take_while(|r| r.y + 4 < body_bottom)
            .last()
            .expect("shifted last row");
        line_starts
            .iter()
            .position(|&s| {
                Some(neovm_core::buffer::LispCharPos1::new(s as i64))
                    == shifted_last.start_buffer_pos
            })
            .expect("matching line start")
    };
    // Rebuild with the long truncated line positioned at `shifted_last_line`.
    let mut text = String::new();
    let mut line_starts = Vec::new();
    let mut pos = 1usize;
    for i in 0..80 {
        line_starts.push(pos);
        let line = if i == shifted_last_line {
            format!("line {i:03}: {}\n", "x".repeat(300))
        } else {
            format!("line {i:03}: short\n")
        };
        pos += line.chars().count();
        text.push_str(&line);
    }
    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 320, 300);
    realize_test_gui_frame(&mut eval, frame_id);
    eval.eval_str(&format!(
        "(progn (make-local-variable 'truncate-lines) (setq truncate-lines t) (set-window-start (selected-window) {}) (goto-char {}))",
        line_starts[20], line_starts[22]
    ))
    .expect("setup truncated");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 6.0, true, true)
        .expect("vscroll 6");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 2.0, true, true)
        .expect("vscroll 2");

    // Target lies deep inside the truncated tail of the bottom visible row.
    let target =
        neovm_core::buffer::LispCharPos1::new((line_starts[shifted_last_line] + 200) as i64);
    let scope = neovm_core::window::WindowLayoutQueryScope::Position { target };
    let warm_q = warm
        .query_window_layout(&mut eval, frame_id, win_id, scope)
        .expect("warm truncated tail query");
    assert_eq!(
        warm.query_body_cache_state,
        QueryBodyCacheState::Produced,
        "truncated last visible row must fail closed rather than misreporting target NotVisible"
    );

    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    let cold_q = cold
        .query_window_layout(&mut eval, frame_id, win_id, scope)
        .expect("cold truncated tail query");
    assert_eq!(
        warm_q
            .geometry()
            .expect("warm geom")
            .point_for_buffer_pos(target),
        cold_q
            .geometry()
            .expect("cold geom")
            .point_for_buffer_pos(target)
    );
}

#[test]
fn shifted_position_preserves_visibility_for_target_inside_display_span_on_last_row() {
    let (text, line_starts) = build_200_line_buffer();
    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 800, 300);
    realize_test_gui_frame(&mut eval, frame_id);

    eval.eval_str(&format!(
        "(progn (set-window-start (selected-window) {}) (goto-char {}))",
        line_starts[20], line_starts[22]
    ))
    .expect("setup");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 6.0, true, true)
        .expect("vscroll 6");

    let mut probe = crate::font::metrics::test_catalog::layout_engine();
    probe.layout_frame_rust(&mut eval, frame_id);
    let initial_snap = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.redisplay_snapshot(win_id))
        .expect("initial snapshot")
        .clone();
    let body_bottom =
        (initial_snap.regions.text_body.bottom() - initial_snap.regions.outer.y).round() as i64;
    let shifted_last = initial_snap
        .rows
        .iter()
        .filter(|r| r.start_buffer_pos.is_some())
        .take_while(|r| r.y + 4 < body_bottom)
        .last()
        .expect("shifted last row");
    let shifted_last_line = line_starts
        .iter()
        .position(|&s| {
            Some(neovm_core::buffer::LispCharPos1::new(s as i64)) == shifted_last.start_buffer_pos
        })
        .expect("matching line start");

    // Put a replacing `'display` string spanning across the end of `shifted_last_line`
    // into `shifted_last_line + 2` (covering multiple lines including newlines).
    let span_start = line_starts[shifted_last_line] + 5;
    let span_end = line_starts[shifted_last_line + 3] - 1;
    let target =
        neovm_core::buffer::LispCharPos1::new((line_starts[shifted_last_line + 1] + 3) as i64);
    eval.eval_str(&format!(
        "(put-text-property {span_start} {span_end} 'display \"[folded]\")"
    ))
    .expect("put display property");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 2.0, true, true)
        .expect("vscroll 2");

    let scope = neovm_core::window::WindowLayoutQueryScope::Position { target };
    let warm_q = warm
        .query_window_layout(&mut eval, frame_id, win_id, scope)
        .expect("warm display span query");
    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    let cold_q = cold
        .query_window_layout(&mut eval, frame_id, win_id, scope)
        .expect("cold display span query");
    let warm_pt = warm_q
        .geometry()
        .expect("warm geom")
        .point_for_buffer_pos(target);
    let cold_pt = cold_q
        .geometry()
        .expect("cold geom")
        .point_for_buffer_pos(target);
    assert!(
        cold_pt.is_some(),
        "target inside replacing display span on bottom row is visible in canonical layout"
    );
    assert_eq!(warm_pt, cold_pt);
}

#[test]
fn shifted_position_fails_closed_for_wrapped_final_published_row_with_unfontified_boundary() {
    // Build lines where the final published row wraps onto an offscreen
    // continuation row (`slice.get(shifted_rows.len()) == None`, `continued == true`).
    // Use `word-wrap` with a trailing word so canonical layout must inspect the
    // unfontified wrap-boundary word (invoking `fontification-functions`) to decide
    // the wrap break, proving `query_shifted_retained_position_snapshot` must fail closed.
    let (shifted_last_line, approx_cols, wrap_offset) = {
        let mut text = String::new();
        let mut line_starts = Vec::new();
        let mut pos = 1usize;
        for i in 0..60 {
            line_starts.push(pos);
            let line = format!("line {i:02}\n");
            pos += line.chars().count();
            text.push_str(&line);
        }
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 244, 260);
        realize_test_gui_frame(&mut eval, frame_id);
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {}) (goto-char {}))",
            line_starts[0], line_starts[1]
        ))
        .expect("probe setup");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 8.0, true, true)
            .expect("vscroll 8");
        let mut probe = crate::font::metrics::test_catalog::layout_engine();
        probe.layout_frame_rust(&mut eval, frame_id);
        let snap = eval
            .frame_manager()
            .get(frame_id)
            .and_then(|f| f.redisplay_snapshot(win_id))
            .expect("probe snapshot")
            .clone();
        let body_bottom = (snap.regions.text_body.bottom() - snap.regions.outer.y).round() as i64;
        let last = snap
            .rows
            .iter()
            .rfind(|r| r.start_buffer_pos.is_some())
            .expect("last published row");
        assert!(
            last.y + 1 < body_bottom,
            "last published row must stay visible after +1px vscroll shift"
        );
        let last_line = line_starts
            .iter()
            .position(|&s| {
                Some(neovm_core::buffer::LispCharPos1::new(s as i64)) == last.start_buffer_pos
            })
            .expect("last line idx");
        let cols = (snap.regions.text_body.width / 8.0).ceil() as usize;
        drop(eval);
        let mut text2 = String::new();
        let mut line_starts2 = Vec::new();
        let mut pos2 = 1usize;
        for i in 0..60 {
            line_starts2.push(pos2);
            let line = if i == last_line {
                format!(
                    "{} {}\n",
                    "a".repeat(cols.saturating_sub(12)),
                    "b".repeat(40)
                )
            } else {
                format!("line {i:02}\n")
            };
            pos2 += line.chars().count();
            text2.push_str(&line);
        }
        let (mut eval2, frame_id2, _buf_id2, win_id2) = incr_editing_frame(&text2, 244, 260);
        realize_test_gui_frame(&mut eval2, frame_id2);
        eval2
            .eval_str(&format!(
                "(progn (make-local-variable 'word-wrap) (setq word-wrap t) (set-window-start (selected-window) {}) (goto-char {}))",
                line_starts2[0], line_starts2[1]
            ))
            .expect("probe2 setup");
        eval2
            .frame_manager_mut()
            .set_window_vscroll(win_id2, 8.0, true, true)
            .expect("vscroll 8");
        let mut probe2 = crate::font::metrics::test_catalog::layout_engine();
        probe2.layout_frame_rust(&mut eval2, frame_id2);
        let snap2 = eval2
            .frame_manager()
            .get(frame_id2)
            .and_then(|f| f.redisplay_snapshot(win_id2))
            .expect("probe2 snapshot")
            .clone();
        let last2 = snap2
            .rows
            .iter()
            .rfind(|r| r.start_buffer_pos.is_some())
            .expect("last2 row");
        let wrap_off = (last2.end_buffer_pos.expect("end pos").as_i64() + 1)
            - (line_starts2[last_line] as i64);
        assert!(
            wrap_off < (cols + 20) as i64,
            "final published row must wrap before its newline"
        );
        (last_line, cols, wrap_off as usize)
    };

    let mut text = String::new();
    let mut line_starts = Vec::new();
    let mut pos = 1usize;
    for i in 0..60 {
        line_starts.push(pos);
        let line = if i == shifted_last_line {
            format!(
                "{} {}\n",
                "a".repeat(approx_cols.saturating_sub(12)),
                "b".repeat(40)
            )
        } else {
            format!("line {i:02}\n")
        };
        pos += line.chars().count();
        text.push_str(&line);
    }

    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 244, 260);
    realize_test_gui_frame(&mut eval, frame_id);
    let wrap_boundary = line_starts[shifted_last_line] + wrap_offset;
    // Pre-fontify `[1, wrap_boundary)` and install a no-op counting hook BEFORE
    // initial layout so `text_props_mutation_tick` and `display_vars` stay
    // identical across the subsequent vscroll shift, while `wrap_boundary`
    // remains unfontified.
    eval.eval_str(&format!(
        "(progn \
           (make-local-variable 'word-wrap) \
           (setq word-wrap t) \
           (put-text-property 1 {wrap_boundary} 'fontified t) \
           (setq fontify-calls 0) \
           (setq fontification-functions \
             (list (lambda (_pos) \
                     (setq fontify-calls (1+ fontify-calls))))) \
           (set-window-start (selected-window) {}) \
           (goto-char {}))",
        line_starts[0], line_starts[1]
    ))
    .expect("setup");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 8.0, true, true)
        .expect("vscroll 8");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);

    // Reset counter and shift vscroll slightly (8 -> 7, dy = +1px) so the
    // wrapped final published row stays the final visible row covering `body_bottom`.
    eval.eval_str("(setq fontify-calls 0)").expect("reset");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 7.0, true, true)
        .expect("vscroll 7");

    let target = neovm_core::buffer::LispCharPos1::new(line_starts[55] as i64);
    let scope = neovm_core::window::WindowLayoutQueryScope::Position { target };
    let warm_q = warm
        .query_window_layout(&mut eval, frame_id, win_id, scope)
        .expect("warm wrapped final row query");
    assert_eq!(
        warm.query_body_cache_state,
        QueryBodyCacheState::Produced,
        "wrapped final published row must fail closed so wrap-boundary handling matches canonical"
    );
    let warm_calls = eval
        .eval_str("fontify-calls")
        .expect("read fontify-calls")
        .as_fixnum()
        .expect("fixnum");
    eval.eval_str("(setq fontify-calls 0)").expect("reset");
    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    let cold_q = cold
        .query_window_layout(&mut eval, frame_id, win_id, scope)
        .expect("cold wrapped final row query");
    let cold_calls = eval
        .eval_str("fontify-calls")
        .expect("read cold fontify-calls")
        .as_fixnum()
        .expect("fixnum");
    assert_eq!(warm_calls, cold_calls);
    assert_eq!(
        warm_q.geometry().expect("warm geom").rows,
        cold_q.geometry().expect("cold geom").rows
    );
}

#[test]
fn shifted_position_fails_closed_for_wrapped_display_span_on_final_published_row() {
    // Place a replacing `'display` span right before the wrap edge of the final
    // published row (`slice.get(shifted_rows.len()) == None`, `continued == true`).
    // `target` inside `(span_start, span_end)` must NOT be misclassified as
    // `StrictlyBelowViewport`.
    let (shifted_last_line, fit_prefix_len) = {
        let mut text = String::new();
        let mut line_starts = Vec::new();
        let mut pos = 1usize;
        for i in 0..60 {
            line_starts.push(pos);
            let line = format!("line {i:02}\n");
            pos += line.chars().count();
            text.push_str(&line);
        }
        let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 244, 260);
        realize_test_gui_frame(&mut eval, frame_id);
        eval.eval_str(&format!(
            "(progn (set-window-start (selected-window) {}) (goto-char {}))",
            line_starts[0], line_starts[1]
        ))
        .expect("probe setup");
        eval.frame_manager_mut()
            .set_window_vscroll(win_id, 8.0, true, true)
            .expect("vscroll 8");
        let mut probe = crate::font::metrics::test_catalog::layout_engine();
        probe.layout_frame_rust(&mut eval, frame_id);
        let snap = eval
            .frame_manager()
            .get(frame_id)
            .and_then(|f| f.redisplay_snapshot(win_id))
            .expect("probe snapshot")
            .clone();
        let last = snap
            .rows
            .iter()
            .rfind(|r| r.start_buffer_pos.is_some())
            .expect("last published row");
        let last_line = line_starts
            .iter()
            .position(|&s| {
                Some(neovm_core::buffer::LispCharPos1::new(s as i64)) == last.start_buffer_pos
            })
            .expect("last line idx");
        let cols = (snap.regions.text_body.width / 8.0).ceil() as usize;
        drop(eval);
        // Probe the exact number of 'a' glyphs that fit on the final published row.
        let mut text2 = String::new();
        let mut line_starts2 = Vec::new();
        let mut pos2 = 1usize;
        for i in 0..60 {
            line_starts2.push(pos2);
            let line = if i == last_line {
                format!("{}\n", "a".repeat(cols + 40))
            } else {
                format!("line {i:02}\n")
            };
            pos2 += line.chars().count();
            text2.push_str(&line);
        }
        let (mut eval2, frame_id2, _buf_id2, win_id2) = incr_editing_frame(&text2, 244, 260);
        realize_test_gui_frame(&mut eval2, frame_id2);
        eval2
            .eval_str(&format!(
                "(progn (set-window-start (selected-window) {}) (goto-char {}))",
                line_starts2[0], line_starts2[1]
            ))
            .expect("probe2 setup");
        eval2
            .frame_manager_mut()
            .set_window_vscroll(win_id2, 8.0, true, true)
            .expect("vscroll 8");
        let mut probe2 = crate::font::metrics::test_catalog::layout_engine();
        probe2.layout_frame_rust(&mut eval2, frame_id2);
        let snap2 = eval2
            .frame_manager()
            .get(frame_id2)
            .and_then(|f| f.redisplay_snapshot(win_id2))
            .expect("probe2 snapshot")
            .clone();
        let last2 = snap2
            .rows
            .iter()
            .rfind(|r| r.start_buffer_pos.is_some())
            .expect("last2 row");
        let chars_on_row = (last2.end_buffer_pos.expect("end pos").as_i64() + 1)
            - (line_starts2[last_line] as i64);
        assert!(chars_on_row >= 4, "row must fit multiple glyphs");
        (last_line, (chars_on_row as usize).saturating_sub(1))
    };

    let mut text = String::new();
    let mut line_starts = Vec::new();
    let mut pos = 1usize;
    for i in 0..60 {
        line_starts.push(pos);
        let line = if i == shifted_last_line {
            format!(
                "{}{}{}\n",
                "a".repeat(fit_prefix_len),
                "b".repeat(20),
                "c".repeat(20)
            )
        } else {
            format!("line {i:02}\n")
        };
        pos += line.chars().count();
        text.push_str(&line);
    }

    let (mut eval, frame_id, _buf_id, win_id) = incr_editing_frame(&text, 244, 260);
    realize_test_gui_frame(&mut eval, frame_id);
    let span_start = line_starts[shifted_last_line] + fit_prefix_len;
    let span_end = span_start + 20;
    let target = neovm_core::buffer::LispCharPos1::new((span_start + 10) as i64);
    eval.eval_str(&format!(
        "(progn \
           (put-text-property {span_start} {span_end} 'display \"X\") \
           (set-window-start (selected-window) {}) \
           (goto-char {}))",
        line_starts[0], line_starts[1]
    ))
    .expect("setup wrapped display span");
    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 8.0, true, true)
        .expect("vscroll 8");

    let mut warm = crate::font::metrics::test_catalog::layout_engine();
    warm.layout_frame_rust(&mut eval, frame_id);

    eval.frame_manager_mut()
        .set_window_vscroll(win_id, 7.0, true, true)
        .expect("vscroll 7");

    let scope = neovm_core::window::WindowLayoutQueryScope::Position { target };
    let warm_q = warm
        .query_window_layout(&mut eval, frame_id, win_id, scope)
        .expect("warm wrapped display span query");
    assert_eq!(
        warm.query_body_cache_state,
        QueryBodyCacheState::Produced,
        "wrapped final published row with trailing display span must fail closed"
    );

    let mut cold = crate::font::metrics::test_catalog::layout_engine();
    let cold_q = cold
        .query_window_layout(&mut eval, frame_id, win_id, scope)
        .expect("cold wrapped display span query");
    assert_eq!(
        warm_q
            .geometry()
            .expect("warm geom")
            .point_for_buffer_pos(target),
        cold_q
            .geometry()
            .expect("cold geom")
            .point_for_buffer_pos(target)
    );
}
