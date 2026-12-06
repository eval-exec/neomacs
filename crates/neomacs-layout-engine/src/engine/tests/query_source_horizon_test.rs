//! Query acquisition must preserve canonical geometry and complete source spans.
use super::*;
use neovm_core::window::{FrameId, WindowId, WindowLayoutQueryScope};

fn query_fixture(text: &str, setup: &str, start: usize) -> (Context, FrameId, WindowId) {
    let (mut eval, frame, buffer, window) = incr_editing_frame(text, 80, 24);
    eval.eval_str(setup).expect("source properties");
    {
        let frame = eval.frame_manager_mut().get_mut(frame).unwrap();
        frame.char_width = 1.0;
        frame.char_height = 1.0;
        frame.font_pixel_size = 1.0;
        frame.set_window_system(None);
        frame.set_window_layout_text_size(80, 24);
        if let Some(mini) = frame.minibuffer_leaf.as_mut() {
            let mut bounds = *mini.bounds();
            bounds.height = 1.0;
            mini.set_bounds(bounds);
        }
        if let neovm_core::window::Window::Leaf { window_start, .. } =
            frame.find_window_mut(window).unwrap()
        {
            *window_start = LispCharPos1::new(start as i64);
        }
    }
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .goto_emacs_byte_pos(EmacsBytePos::new(start - 1));
    (eval, frame, window)
}

fn viewport(text: &str, setup: &str, start: usize) -> WindowDisplaySnapshot {
    let (mut eval, frame, window) = query_fixture(text, setup, start);
    let mut engine = LayoutEngine::new_without_font_metrics();
    engine
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .expect("canonical query converges")
        .into_geometry()
        .expect("query geometry")
}

#[test]
fn truncated_position_target_stops_before_long_physical_tail() {
    for start in [1, 161] {
        for target in [
            start as i64,
            start as i64 + 40,
            start as i64 + 78,
            start as i64 + 79,
        ] {
            let mut observations = Vec::new();
            for tail in [50_000, 800_000] {
                let (mut eval, frame, window) = query_fixture(
                    &format!("{}λ", "x".repeat(tail)),
                    "(setq truncate-lines t)",
                    start,
                );
                let mut engine = LayoutEngine::new_without_font_metrics();
                let geometry = engine
                    .query_window_layout(
                        &mut eval,
                        frame,
                        window,
                        WindowLayoutQueryScope::Position {
                            target: LispCharPos1::new(target),
                        },
                    )
                    .expect("position query")
                    .into_geometry()
                    .unwrap();
                assert_eq!(engine.query_row_coverage, QueryRowCoverage::TargetPrefix);
                assert!(
                    engine.text_buf.len() < 4_096,
                    "acquisition must remain geometry bounded"
                );
                assert!(
                    geometry
                        .point_for_buffer_pos(LispCharPos1::new(target))
                        .is_some()
                );
                assert!(
                    geometry
                        .point_for_buffer_pos(LispCharPos1::new(tail as i64 + 2))
                        .is_none()
                );
                // A Position query now measures chrome, so the snapshot's rows
                // can include a chrome row after the last source row. Bound the
                // final SOURCE row, which is what this acquisition asserts.
                assert!(
                    geometry
                        .rows
                        .iter()
                        .rev()
                        .find(|row| row.start_buffer_pos.is_some())
                        .expect("last source row")
                        .end_buffer_pos
                        .expect("complete source row")
                        .as_i64()
                        <= target + 1
                );
                observations.push(geometry);
            }
            assert_eq!(observations[0].rows, observations[1].rows);
            assert_eq!(
                observations[0].point_for_buffer_pos(LispCharPos1::new(target)),
                observations[1].point_for_buffer_pos(LispCharPos1::new(target)),
            );
        }
    }
}

#[test]
fn truncated_multibyte_target_keeps_absolute_source_positions() {
    let (mut eval, frame, window) =
        query_fixture(&"λ".repeat(800_000), "(setq truncate-lines t)", 1);
    let mut engine = LayoutEngine::new_without_font_metrics();
    let geometry = engine
        .query_window_layout(
            &mut eval,
            frame,
            window,
            WindowLayoutQueryScope::Position {
                target: LispCharPos1::new(41),
            },
        )
        .expect("multibyte target")
        .into_geometry()
        .unwrap();
    assert_eq!(engine.query_row_coverage, QueryRowCoverage::TargetPrefix);
    assert!(engine.text_buf.len() < 8_192);
    let target = geometry
        .point_for_buffer_pos(LispCharPos1::new(41))
        .unwrap();
    assert_eq!(target.buffer_pos, LispCharPos1::new(41));
    assert_eq!(target.col, 40);
}

#[test]
fn truncated_target_edge_keeps_the_real_end_distinct() {
    for length in [80, 5_000] {
        let text = "x".repeat(length);
        let reference = viewport(&text, "(setq truncate-lines t)", 1);
        let (mut eval, frame, window) = query_fixture(&text, "(setq truncate-lines t)", 1);
        let mut engine = LayoutEngine::new_without_font_metrics();
        let edge = engine
            .query_window_layout(
                &mut eval,
                frame,
                window,
                WindowLayoutQueryScope::Position {
                    target: LispCharPos1::new(80),
                },
            )
            .unwrap()
            .into_geometry()
            .unwrap();
        let point = edge.point_for_buffer_pos(LispCharPos1::new(80)).unwrap();
        assert_eq!((point.col, point.row), (79, 0));
        assert_eq!(engine.query_row_coverage, QueryRowCoverage::TargetPrefix);
        assert!(engine.text_buf.len() < 4_096);
        let after = engine
            .query_window_layout(
                &mut eval,
                frame,
                window,
                WindowLayoutQueryScope::Position {
                    target: LispCharPos1::new(81),
                },
            )
            .unwrap()
            .into_geometry()
            .unwrap();
        assert_eq!(engine.query_row_coverage, QueryRowCoverage::Complete);
        assert_eq!(
            after.point_for_buffer_pos(LispCharPos1::new(81)),
            reference.point_for_buffer_pos(LispCharPos1::new(81)),
        );
        // Position 81 is visible either way: the end-of-buffer slot of the
        // 80-character line, and for the long line a position in the tail
        // the truncated row did not draw -- which GNU `pos_visible_p` reports
        // at the truncation column with the `$' glyph's own position
        // (src/xdisp.c:11122-11146; GNU 31.1 (119 . 10)/102938 in the ttykey
        // `truncate' scene).  The real end stays distinct: the complete query
        // still had to walk to find that out.
        let point = after
            .point_for_buffer_pos(LispCharPos1::new(81))
            .expect("position 81 is visible");
        if length == 80 {
            assert_eq!(point.buffer_pos, LispCharPos1::new(81));
        } else {
            assert_eq!((point.col, point.row), (79, 0));
            assert_eq!(point.buffer_pos, LispCharPos1::new(80));
            assert_eq!(
                point.role,
                neovm_core::window::DisplayPointRole::OverlaidMarker
            );
        }
    }
}

#[test]
fn truncated_target_prefix_does_not_include_later_tall_face_or_reuse_its_coverage() {
    let (mut eval, frame, window) =
        query_fixture(&"x".repeat(50_000), "(setq truncate-lines t)", 1);
    realize_test_gui_frame(&mut eval, frame);
    eval.eval_str(
        "(progn
        (internal-set-lisp-face-attribute 'query-tall-test :height 200 (selected-frame))
        (put-text-property 3 4 'face 'query-tall-test))",
    )
    .unwrap();
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let early_scope = WindowLayoutQueryScope::Position {
        target: LispCharPos1::new(1),
    };
    let later_scope = WindowLayoutQueryScope::Position {
        target: LispCharPos1::new(5),
    };
    let early = engine
        .query_window_layout(&mut eval, frame, window, early_scope)
        .unwrap()
        .into_geometry()
        .unwrap();
    assert_eq!(engine.query_row_coverage, QueryRowCoverage::TargetPrefix);
    // Position queries never consult the cache (they must re-evaluate and
    // measure chrome, GNU `pos_visible_p`), and a measured snapshot carries
    // chrome strings that are not cache roots. The canonical walk still has to
    // produce the early prefix on every call.
    assert!(
        engine
            .query_cache
            .get(&eval, frame, window, early_scope)
            .is_none()
    );
    let later = engine
        .query_window_layout(&mut eval, frame, window, later_scope)
        .unwrap()
        .into_geometry()
        .unwrap();
    assert!(later.rows[0].height > early.rows[0].height);
    engine.query_cache.clear();
    engine
        .query_window_layout(&mut eval, frame, window, later_scope)
        .unwrap();
    assert!(
        engine
            .query_cache
            .get(&eval, frame, window, early_scope)
            .is_none(),
        "a later partial row must not certify an earlier target's metrics"
    );
    let recomputed = engine
        .query_window_layout(&mut eval, frame, window, early_scope)
        .unwrap()
        .into_geometry()
        .unwrap();
    assert_eq!(recomputed.rows[0].height, early.rows[0].height);
    engine.query_cache.clear();
    engine
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .unwrap();
    assert!(
        engine
            .query_cache
            .get(&eval, frame, window, early_scope)
            .is_none(),
        "a completed viewport's later metrics must not substitute for target-prefix metrics"
    );
    engine
        .query_window_layout(&mut eval, frame, window, early_scope)
        .unwrap();
    if let neovm_core::window::Window::Leaf { vscroll, .. } = eval
        .frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .find_window_mut(window)
        .unwrap()
    {
        *vscroll = -1;
    }
    assert!(
        engine
            .query_cache
            .get(&eval, frame, window, early_scope)
            .is_none(),
        "a partial row cannot certify repositioning after vscroll"
    );
    let moved = engine
        .query_window_layout(&mut eval, frame, window, early_scope)
        .unwrap()
        .into_geometry()
        .unwrap();
    assert_eq!(moved.rows[0].y, early.rows[0].y - 1);
}

#[test]
fn truncated_query_retains_complete_element_and_real_eob_fallbacks() {
    for (text, setup, target) in [
        ("abc\n", "(setq truncate-lines t)", 5),
        (
            "abc\n",
            "(progn (setq truncate-lines t) (setq word-wrap t))",
            1,
        ),
        (
            "abtail\n",
            "(progn (setq truncate-lines t) (put-text-property 1 3 'composition '(0 2 [9673])))",
            1,
        ),
        (
            "abtail\n",
            "(progn (setq truncate-lines t) (put-text-property 1 3 'display \"hello\"))",
            1,
        ),
        (
            "atail\n",
            "(progn (setq truncate-lines t) (put-text-property 1 2 'display \"hello\"))",
            1,
        ),
    ] {
        let (mut eval, frame, window) = query_fixture(text, setup, 1);
        let mut engine = LayoutEngine::new_without_font_metrics();
        let geometry = engine
            .query_window_layout(
                &mut eval,
                frame,
                window,
                WindowLayoutQueryScope::Position {
                    target: LispCharPos1::new(target),
                },
            )
            .unwrap()
            .into_geometry()
            .unwrap();
        assert_eq!(engine.query_row_coverage, QueryRowCoverage::Complete);
        if target == 5 {
            assert!(
                geometry
                    .point_for_buffer_pos(LispCharPos1::new(5))
                    .is_some()
            );
        }
    }
}

#[test]
fn query_long_wrapped_tail_does_not_change_visible_rows_or_points() {
    for start in [1, 161] {
        let short = viewport(&"x".repeat(5_000), "nil", start);
        let long = viewport(&"x".repeat(800_000), "nil", start);
        assert_eq!(short.rows, long.rows);
        for pos in [start as i64, start as i64 + 40] {
            let pos = LispCharPos1::new(pos);
            assert_eq!(
                short.point_for_buffer_pos(pos),
                long.point_for_buffer_pos(pos)
            );
            assert!(long.point_for_buffer_pos(pos).is_some());
        }
        assert!(long.rows.last().unwrap().end_buffer_pos.unwrap().as_i64() < 5_000);
    }
}

#[test]
fn query_horizon_retry_preserves_hidden_span_and_visible_suffix() {
    let hidden = viewport(
        &format!("{}{}", "x".repeat(4_000), "abc\n".repeat(40)),
        "(put-text-property 1 4001 'invisible t)",
        1,
    );
    assert!(
        hidden
            .rows
            .iter()
            .any(|row| row.end_buffer_pos.is_some_and(|p| p.as_i64() > 4_001))
    );
    assert!(
        hidden
            .point_for_buffer_pos(LispCharPos1::new(4_002))
            .is_some()
    );
}

#[test]
fn final_truncated_query_row_requires_a_real_physical_line_end() {
    let (mut eval, frame, window) = query_fixture(
        &format!("{}\nvisible\n", "x".repeat(10_000)),
        "(setq truncate-lines t)",
        1,
    );
    let mut engine = LayoutEngine::new_without_font_metrics();
    let geometry = engine
        .query_window_layout(
            &mut eval,
            frame,
            window,
            WindowLayoutQueryScope::Rows {
                start: LispCharPos1::ONE,
                count: std::num::NonZeroUsize::new(1).unwrap(),
            },
        )
        .unwrap()
        .into_geometry()
        .unwrap();
    assert_eq!(geometry.rows.len(), 1);
    assert_eq!(
        geometry.rows[0].truncated_end_buffer_pos,
        Some(LispCharPos1::new(10_001))
    );
    assert_eq!(engine.query_row_coverage, QueryRowCoverage::Complete);
}

#[test]
fn selective_query_classifies_complete_indentation_and_carriage_return_tails() {
    for (text, setup, visible) in [
        (
            format!("header\n{}hidden\nvisible\n", " ".repeat(5_000)),
            "(setq selective-display 4000)",
            5_015,
        ),
        (
            format!("header\r{}\nvisible\n", "x".repeat(5_000)),
            "(setq selective-display t)",
            5_009,
        ),
    ] {
        let geometry = viewport(&text, setup, 1);
        let point = geometry
            .point_for_buffer_pos(LispCharPos1::new(visible))
            .unwrap();
        assert_eq!(
            point.row, 1,
            "the long hidden source must not occupy visible rows"
        );
        assert_eq!(point.col, 0);
    }
}

/// GNU `pos_visible_p` on an hscrolled line keeps the iterator's x counting
/// from the line start while it skips to `first_visible_x`, so a position
/// the hscroll hides is reported at its line x minus the hscroll, left of
/// the text area, on its row (GNU 31.1: (-85 10) for column 0 and (-45 10)
/// for column 40 under hscroll 85).  Redisplay publishes nothing for those
/// characters; a `Position` query publishes the one it is asked about.
#[test]
fn hscrolled_out_query_target_is_published_left_of_the_text_area() {
    let text = format!("{}\n{}\n", "x".repeat(300), "y".repeat(300));
    for (col, expected_x) in [(0i64, -85i64), (40, -45), (84, -1)] {
        let (mut eval, frame, window) = query_fixture(&text, "(setq truncate-lines t)", 1);
        {
            let frame = eval.frame_manager_mut().get_mut(frame).unwrap();
            if let neovm_core::window::Window::Leaf { hscroll, .. } =
                frame.find_window_mut(window).unwrap()
            {
                *hscroll = 85;
            }
        }
        let target = LispCharPos1::new(1 + col);
        let mut engine = LayoutEngine::new_without_font_metrics();
        let geometry = engine
            .query_window_layout(
                &mut eval,
                frame,
                window,
                WindowLayoutQueryScope::Position { target },
            )
            .unwrap()
            .into_geometry()
            .unwrap();
        let point = geometry
            .point_for_buffer_pos(target)
            .unwrap_or_else(|| panic!("column {col} is reported under hscroll 85"));
        assert_eq!(
            (point.x, point.row, point.col),
            (expected_x, 0, expected_x),
            "column {col}"
        );
        assert_eq!(point.buffer_pos, target);
        // The first drawn glyph, column 85, is still at x 0 and the row still
        // starts at its line start (GNU `row->start`, src/xdisp.c:25857).
        let first_drawn = geometry
            .point_for_buffer_pos(LispCharPos1::new(86))
            .expect("column 85 is drawn");
        assert_eq!((first_drawn.x, first_drawn.row), (0, 0));
        assert_eq!(
            geometry.rows.first().and_then(|row| row.start_buffer_pos),
            Some(LispCharPos1::new(1))
        );
        // A walk without a target (redisplay's shape) publishes nothing for
        // the hidden prefix: no per-frame cost in the common case.
        let untargeted = engine
            .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
            .unwrap()
            .into_geometry()
            .unwrap();
        assert!(
            untargeted.point_for_buffer_pos(target).is_none(),
            "column {col}"
        );
        assert!(
            untargeted.position_hidden_by_hscroll(target),
            "column {col}"
        );
    }
}

#[test]
fn gui_query_cache_serves_row_geometry_only_without_leaking_to_full_20934() {
    use neovm_core::{
        buffer::LispCharPos1,
        window::{SnapshotContentKind, WindowLayoutQueryScope},
    };

    let (mut eval, frame, _buffer, window) =
        incr_editing_frame("line 1\nline 2\nline 3\nline 4\nline 5\n", 640, 320);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .set_window_system(Some(neovm_core::emacs_core::value::Value::symbol("x")));
    let mut engine = LayoutEngine::new();
    let px_height = std::num::NonZeroUsize::new(320).unwrap();
    let geom_scope = WindowLayoutQueryScope::PixelsGeometry {
        start: LispCharPos1::ONE,
        height: px_height,
    };
    let full_scope = WindowLayoutQueryScope::Pixels {
        start: LispCharPos1::ONE,
        height: px_height,
    };

    let first = engine
        .query_window_layout(&mut eval, frame, window, geom_scope)
        .expect("first PixelsGeometry")
        .into_geometry()
        .expect("first geometry");
    assert_eq!(first.point_count(), 0);

    // 1. QueryCache must HIT for a repeat PixelsGeometry query on GUI.
    let cached_geom = engine
        .query_cache
        .get(&eval, frame, window, geom_scope)
        .expect("QueryCache must serve cached GuiRowGeometryOnly to PixelsGeometry callers");
    assert_eq!(cached_geom.geometry().unwrap().point_count(), 0);

    // 2. QueryCache must MISS for a FullPresentation Pixels query on GUI.
    assert!(
        engine
            .query_cache
            .get(&eval, frame, window, full_scope)
            .is_none(),
        "QueryCache must never serve cached GuiRowGeometryOnly to FullPresentation Pixels callers"
    );

    // 3. After running FullPresentation Pixels, BOTH FullPresentation and PixelsGeometry hit!
    let full = engine
        .query_window_layout(&mut eval, frame, window, full_scope)
        .expect("FullPresentation Pixels")
        .into_geometry()
        .expect("full geometry");
    assert_eq!(full.content_kind, SnapshotContentKind::FullPresentation);
    assert!(full.point_count() > 0);
    assert!(
        engine
            .query_cache
            .get(&eval, frame, window, full_scope)
            .is_some(),
        "QueryCache must serve cached FullPresentation to Pixels callers"
    );
    assert!(
        engine
            .query_cache
            .get(&eval, frame, window, geom_scope)
            .is_some(),
        "QueryCache must serve cached FullPresentation to PixelsGeometry callers"
    );
}
