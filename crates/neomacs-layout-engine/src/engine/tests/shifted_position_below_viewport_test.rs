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
