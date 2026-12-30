//! Lisp-visible motion through the real row producer, not a synthetic matrix.

use super::*;
use neovm_core::window::WindowLayoutQueryOutcome;

fn position_query_fixture(
    text: &str,
    width: u32,
    height: u32,
) -> (
    Context,
    neovm_core::window::FrameId,
    neovm_core::window::WindowId,
) {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(text);
    let frame = eval
        .frame_manager_mut()
        .create_frame("position-query", width, height, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str("(setq mode-line-format nil header-line-format nil tab-line-format nil) (goto-char 1) (set-window-start nil 1 t)").unwrap();
    (eval, frame, window)
}

#[test]
fn position_query_finishes_the_target_row_without_publishing_or_certifying_a_viewport() {
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    let (mut eval, frame, window) = position_query_fixture(&"ordinary row\n".repeat(100), 400, 320);
    eval.eval_str("(put-text-property 9 12 'face '(:height 200))")
        .unwrap();
    let start_before = eval.eval_str("(window-start)").unwrap();
    let target = LispCharPos1::new(3);
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    let prefix = query
        .query_window_layout(
            &mut eval,
            frame,
            window,
            WindowLayoutQueryScope::Position { target },
        )
        .unwrap();
    let full = query
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .unwrap();
    let actual = prefix.geometry().unwrap();
    let expected = full.geometry().unwrap();
    assert_eq!(actual.rows.len(), 1, "target query walked later rows");
    assert!(
        expected.rows.len() > actual.rows.len(),
        "prefix was reused as a viewport"
    );
    assert_eq!(
        actual.rows[0], expected.rows[0],
        "late target-row metrics were omitted"
    );
    assert_eq!(
        actual.point_for_buffer_pos(target),
        expected.point_for_buffer_pos(target)
    );
    assert_eq!(actual.regions, expected.regions);
    assert!(prefix.end() < full.end());
    assert_eq!(eval.eval_str("(window-start)").unwrap(), start_before);
    assert!(
        eval.frame_manager()
            .get(frame)
            .unwrap()
            .redisplay_snapshot(window)
            .is_none()
    );
}

#[test]
fn position_queries_reuse_full_viewports_with_exact_inputs_only() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    let (mut eval, frame, window) = position_query_fixture(&"ordinary row\n".repeat(100), 400, 240);
    eval.eval_str("(setq position-cache-face (list :height 100)) (put-text-property 1 30 'face position-cache-face)").unwrap();
    let target = LispCharPos1::new(50);
    let scope = WindowLayoutQueryScope::Position { target };
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    let full = query
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .unwrap();
    for target in [target, LispCharPos1::new(1000)] {
        probe::reset();
        let actual = query
            .query_window_layout(
                &mut eval,
                frame,
                window,
                WindowLayoutQueryScope::Position { target },
            )
            .unwrap();
        assert_eq!(
            probe::max_depth(),
            0,
            "exact viewport was walked again for target {target:?}"
        );
        assert_eq!(actual.geometry(), full.geometry());
        let fresh = WindowLayoutQueryEngine::new_without_font_metrics()
            .query_window_layout(
                &mut eval,
                frame,
                window,
                WindowLayoutQueryScope::Position { target },
            )
            .unwrap();
        assert_eq!(
            actual.geometry().unwrap().point_for_buffer_pos(target),
            fresh.geometry().unwrap().point_for_buffer_pos(target)
        );
    }
    for mutation in [
        "(setcar (cdr position-cache-face) 200)",
        "(goto-char 20)",
        "(set-window-start nil 14 t)",
    ] {
        eval.eval_str(mutation).unwrap();
        probe::reset();
        let actual = query
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert!(
            probe::max_depth() > 0,
            "changed source reused a full viewport: {mutation}"
        );
        let fresh = WindowLayoutQueryEngine::new_without_font_metrics()
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert_eq!(actual.geometry(), fresh.geometry(), "{mutation}");
    }
}

#[test]
fn position_prefix_reuses_earlier_complete_rows_with_exact_inputs() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    let (mut eval, frame, window) = position_query_fixture(&"ordinary row\n".repeat(100), 400, 240);
    eval.eval_str("(goto-char 1000) (set-window-vscroll nil 2 t t)")
        .unwrap();
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    let prefix = query
        .query_window_layout(
            &mut eval,
            frame,
            window,
            WindowLayoutQueryScope::Position {
                target: LispCharPos1::new(60),
            },
        )
        .unwrap();
    for pixels in [2, 3, 7, 2] {
        eval.eval_str(&format!("(set-window-vscroll nil {pixels} t t)"))
            .unwrap();
        for position in [1, 3, 14, 39, 59, 60] {
            let target = LispCharPos1::new(position);
            let scope = WindowLayoutQueryScope::Position { target };
            probe::reset();
            let actual = query
                .query_window_layout(&mut eval, frame, window, scope)
                .unwrap();
            assert_eq!(
                probe::max_depth(),
                0,
                "prefix walked again at {position}, vscroll {pixels}"
            );
            let expected = WindowLayoutQueryEngine::new_without_font_metrics()
                .query_window_layout(&mut eval, frame, window, scope)
                .unwrap();
            assert_eq!(actual.end(), prefix.end());
            let actual = actual.geometry().unwrap();
            let expected = expected.geometry().unwrap();
            let point = expected.point_for_buffer_pos(target).unwrap();
            assert_eq!(actual.point_for_buffer_pos(target), Some(point.clone()));
            assert_eq!(
                actual.row_metrics(point.row),
                expected.row_metrics(point.row)
            );
            assert_eq!(actual.regions, expected.regions);
        }
    }
    for position in [61, 1000] {
        let scope = WindowLayoutQueryScope::Position {
            target: LispCharPos1::new(position),
        };
        probe::reset();
        let actual = query
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert!(
            probe::max_depth() > 0,
            "prefix claimed an uncertified target {position}"
        );
        let expected = WindowLayoutQueryEngine::new_without_font_metrics()
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert_eq!(actual.geometry(), expected.geometry());
    }
}

#[test]
fn position_prefix_reuse_preserves_wrap_inserted_strings_and_hidden_target_points() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    for decoration in [
        "(setq word-wrap t) (put-text-property 1 150 'wrap-prefix \"p>\")",
        "(let ((o (make-overlay 5 12))) (overlay-put o 'before-string \"before\\nmore\\n\") (overlay-put o 'after-string \"after\\nend\")) (put-text-property 45 60 'display \"replace\\nnext\\nlast\")",
        "(setq buffer-invisibility-spec t) (put-text-property 15 60 'invisible t)",
    ] {
        let (mut eval, frame, window) = position_query_fixture(
            &"ab\twords around the wrapping edge and more\n".repeat(100),
            160,
            400,
        );
        eval.eval_str("(goto-char 3000)").unwrap();
        eval.eval_str(decoration).unwrap();
        let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
        let prefix = query
            .query_window_layout(
                &mut eval,
                frame,
                window,
                WindowLayoutQueryScope::Position {
                    target: LispCharPos1::new(80),
                },
            )
            .unwrap();
        let covered: Vec<_> = (1..80)
            .map(LispCharPos1::new)
            .filter(|target| {
                prefix
                    .geometry()
                    .unwrap()
                    .point_for_buffer_pos(*target)
                    .is_some_and(|point| point.buffer_pos == *target)
            })
            .collect();
        assert!(!covered.is_empty(), "empty fixture: {decoration}");
        for target in covered {
            probe::reset();
            let scope = WindowLayoutQueryScope::Position { target };
            let actual = query
                .query_window_layout(&mut eval, frame, window, scope)
                .unwrap();
            assert_eq!(
                probe::max_depth(),
                0,
                "covered target rewalked: {decoration}, {target:?}"
            );
            let expected = WindowLayoutQueryEngine::new_without_font_metrics()
                .query_window_layout(&mut eval, frame, window, scope)
                .unwrap();
            assert_eq!(
                actual.geometry().unwrap().point_for_buffer_pos(target),
                expected.geometry().unwrap().point_for_buffer_pos(target),
                "{decoration}, {target:?}"
            );
        }
    }
}

#[test]
fn position_prefix_reuse_falls_back_for_hidden_neighbor_and_missing_points() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    let (mut eval, frame, window) = position_query_fixture(&"ordinary row\n".repeat(100), 400, 240);
    eval.eval_str(
        "(goto-char 1000) (setq buffer-invisibility-spec t) (put-text-property 3 8 'invisible t)",
    )
    .unwrap();
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    let prefix = query
        .query_window_layout(
            &mut eval,
            frame,
            window,
            WindowLayoutQueryScope::Position {
                target: LispCharPos1::new(60),
            },
        )
        .unwrap();
    let hidden = LispCharPos1::new(5);
    assert_ne!(
        prefix
            .geometry()
            .unwrap()
            .point_for_buffer_pos(hidden)
            .unwrap()
            .buffer_pos,
        hidden,
        "fixture must resolve hidden position through a neighbor"
    );
    for target in [hidden, LispCharPos1::new(0)] {
        let scope = WindowLayoutQueryScope::Position { target };
        probe::reset();
        let actual = query
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert!(
            probe::max_depth() > 0,
            "prefix claimed absent exact point {target:?}"
        );
        let expected = WindowLayoutQueryEngine::new_without_font_metrics()
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert_eq!(actual.geometry(), expected.geometry());
    }
}

#[test]
fn position_prefix_reuse_rejects_changed_collections_point_callbacks_and_clipped_cursor() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    for mutation in [
        "(setcar (cdr position-prefix-face) 200)",
        "(goto-char 20)",
        "(setq fontification-functions position-prefix-hooks)",
        "(set-window-vscroll nil 80 t t)",
    ] {
        let (mut eval, frame, window) =
            position_query_fixture(&"ordinary row\n".repeat(100), 400, 240);
        eval.eval_str(
            r#"(goto-char 1000) (set-window-vscroll nil 2 t t)
            (setq position-prefix-face (list :height 100))
            (put-text-property 1 80 'face position-prefix-face)
            (setq fontification-functions nil position-prefix-hooks
                (list (lambda (start) (put-text-property start (point-max) 'fontified t))))"#,
        )
        .unwrap();
        let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
        query
            .query_window_layout(
                &mut eval,
                frame,
                window,
                WindowLayoutQueryScope::Position {
                    target: LispCharPos1::new(60),
                },
            )
            .unwrap();
        eval.eval_str(mutation).unwrap();
        let scope = WindowLayoutQueryScope::Position {
            target: LispCharPos1::new(14),
        };
        probe::reset();
        let actual = query
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert!(
            probe::max_depth() > 0,
            "changed inputs reused prefix: {mutation}"
        );
        let expected = WindowLayoutQueryEngine::new_without_font_metrics()
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert_eq!(actual.geometry(), expected.geometry(), "{mutation}");
    }
    for decoration in [
        "(goto-char 1)",
        r#"(goto-char 1000) (setq prefix-condition-calls 0)
            (put-text-property 1 2 'display
                '(when (progn (setq prefix-condition-calls (1+ prefix-condition-calls)) nil) . "unused"))"#,
    ] {
        let (mut eval, frame, window) =
            position_query_fixture(&"ordinary row\n".repeat(100), 400, 240);
        eval.eval_str(decoration).unwrap();
        eval.eval_str("(set-window-vscroll nil 2 t t)").unwrap();
        let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
        query
            .query_window_layout(
                &mut eval,
                frame,
                window,
                WindowLayoutQueryScope::Position {
                    target: LispCharPos1::new(60),
                },
            )
            .unwrap();
        eval.eval_str("(set-window-vscroll nil 3 t t)").unwrap();
        let scope = WindowLayoutQueryScope::Position {
            target: LispCharPos1::new(14),
        };
        probe::reset();
        let actual = query
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert!(
            probe::max_depth() > 0,
            "callback/clipped cursor reused prefix: {decoration}"
        );
        let expected = WindowLayoutQueryEngine::new_without_font_metrics()
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert_eq!(actual.geometry(), expected.geometry());
    }
}

#[test]
fn position_prefixes_reposition_complete_rows_with_variable_heights_and_overlays() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    for decoration in [
        "nil",
        "(put-text-property 1 40 'face '(:height 150))",
        "(let ((o (make-overlay 14 25))) (overlay-put o 'before-string \"prefix\") (overlay-put o 'after-string \"suffix\") (overlay-put o 'face '(:height 125)))",
        "(put-text-property 1 40 'line-height 1.3) (put-text-property 18 21 'display '(raise 0.2))",
    ] {
        let (mut eval, frame, window) =
            position_query_fixture(&"ordinary row\n".repeat(200), 400, 240);
        eval.eval_str("(goto-char 1000) (set-window-vscroll nil 2 t t)")
            .unwrap();
        eval.eval_str(decoration).unwrap();
        let scope = WindowLayoutQueryScope::Position {
            target: LispCharPos1::new(60),
        };
        let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
        query
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        let mut reused = 0;
        for pixels in 3..16 {
            eval.eval_str(&format!("(set-window-vscroll nil {pixels} t t)"))
                .unwrap();
            probe::reset();
            let actual = query
                .query_window_layout(&mut eval, frame, window, scope)
                .unwrap();
            reused += usize::from(probe::max_depth() == 0);
            let fresh = WindowLayoutQueryEngine::new_without_font_metrics()
                .query_window_layout(&mut eval, frame, window, scope)
                .unwrap();
            assert_eq!(actual.end(), fresh.end(), "pixels={pixels}, {decoration}");
            assert_eq!(
                actual.geometry(),
                fresh.geometry(),
                "pixels={pixels}, {decoration}"
            );
        }
        assert!(
            reused > 0,
            "complete target prefix was walked again: {decoration}"
        );
        // Crossing the first-row edge requires a fresh canonical observation.
        eval.eval_str("(set-window-vscroll nil 80 t t)").unwrap();
        probe::reset();
        let actual = query
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert!(
            probe::max_depth() > 0,
            "first-row edge crossing reused a prefix"
        );
        let fresh = WindowLayoutQueryEngine::new_without_font_metrics()
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert_eq!(actual.end(), fresh.end());
        assert_eq!(actual.geometry(), fresh.geometry());
    }
}

#[test]
fn position_prefix_reposition_preserves_partial_bottom_target_row_clipping() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    let (mut eval, frame, window) = position_query_fixture(&"ordinary row\n".repeat(200), 400, 160);
    eval.eval_str("(goto-char 1000) (set-window-vscroll nil 2 t t) (put-text-property 119 129 'face '(:height 150))").unwrap();
    let target = LispCharPos1::new(128);
    let scope = WindowLayoutQueryScope::Position { target };
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    let first = query
        .query_window_layout(&mut eval, frame, window, scope)
        .unwrap();
    let snapshot = first.geometry().unwrap();
    let point = snapshot
        .point_for_buffer_pos(target)
        .expect("partial bottom target");
    let row = snapshot.row_metrics(point.row).unwrap();
    let top = (snapshot.regions.text_body.y - snapshot.regions.outer.y) as i64;
    let bottom = top + snapshot.regions.text_body.height as i64;
    assert!(
        row.y < bottom && row.y + row.height > bottom,
        "fixture target must begin partially clipped"
    );
    for pixels in 3..16 {
        eval.eval_str(&format!("(set-window-vscroll nil {pixels} t t)"))
            .unwrap();
        probe::reset();
        let actual = query
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert_eq!(
            probe::max_depth(),
            0,
            "partial target row was walked again at {pixels}"
        );
        let fresh = WindowLayoutQueryEngine::new_without_font_metrics()
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert_eq!(actual.end(), fresh.end());
        assert_eq!(
            actual.geometry(),
            fresh.geometry(),
            "partial target at {pixels}"
        );
    }
}

#[test]
fn position_prefix_reposition_falls_back_for_missing_targets_and_clipped_cursors() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    for (point, target) in [(1000, 2000), (1, 50)] {
        let (mut eval, frame, window) =
            position_query_fixture(&"ordinary row\n".repeat(200), 400, 240);
        eval.eval_str(&format!(
            "(goto-char {point}) (set-window-vscroll nil 2 t t)"
        ))
        .unwrap();
        let scope = WindowLayoutQueryScope::Position {
            target: LispCharPos1::new(target),
        };
        let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
        query
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        eval.eval_str("(set-window-vscroll nil 3 t t)").unwrap();
        probe::reset();
        let actual = query
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert!(
            probe::max_depth() > 0,
            "ambiguous target/cursor placement reused rows: point={point}, target={target}"
        );
        let fresh = WindowLayoutQueryEngine::new_without_font_metrics()
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert_eq!(actual.end(), fresh.end());
        assert_eq!(actual.geometry(), fresh.geometry());
    }
}

#[test]
fn position_queries_preserve_wrap_overlay_hidden_and_partial_row_geometry() {
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    for decoration in [
        "nil",
        "(setq word-wrap t) (put-text-property 1 180 'wrap-prefix \"p>\")",
        "(put-text-property 1 20 'line-height 1.3) (put-text-property 8 10 'display '(raise 0.2)) (put-text-property 30 55 'face '(:height 175))",
        "(let ((o (make-overlay 5 12))) (overlay-put o 'before-string \"before\\nmore\\n\") (overlay-put o 'after-string \"after\\nend\")) (put-text-property 45 60 'display \"replace\\nnext\\nlast\")",
        "(setq buffer-invisibility-spec t) (put-text-property 15 60 'invisible t)",
        "(setq truncate-lines t) (set-window-hscroll nil 3)",
    ] {
        let (mut eval, frame, window) = position_query_fixture(
            &"ab\twords around the wrapping edge and more\n".repeat(100),
            160,
            150,
        );
        eval.eval_str(decoration).unwrap();
        for vscroll in [0, 3, 15] {
            eval.eval_str(&format!("(set-window-vscroll nil {vscroll} t t)"))
                .unwrap();
            let full = WindowLayoutQueryEngine::new_without_font_metrics()
                .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
                .unwrap()
                .into_geometry()
                .unwrap();
            let mut targets = vec![
                LispCharPos1::new(1),
                LispCharPos1::new(16),
                LispCharPos1::new(46),
                LispCharPos1::new(1000),
            ];
            // Row starts include exact wrap boundaries and the partial bottom row.
            targets.extend(full.rows.iter().filter_map(|row| row.start_buffer_pos));
            targets.sort();
            targets.dedup();
            for target in targets {
                let prefix = WindowLayoutQueryEngine::new_without_font_metrics()
                    .query_window_layout(
                        &mut eval,
                        frame,
                        window,
                        WindowLayoutQueryScope::Position { target },
                    )
                    .unwrap()
                    .into_geometry()
                    .unwrap();
                let actual = prefix.point_for_buffer_pos(target);
                let expected = full.point_for_buffer_pos(target);
                if full.position_hidden_by_hscroll(target) {
                    // A position the hscroll hides: the untargeted walk
                    // publishes nothing for it (redisplay draws nothing
                    // there), while the targeted query publishes GNU's
                    // `pos_visible_p` answer -- the position's line x minus
                    // the hscroll, left of the text area, on its row (see
                    // `hscrolled_out_query_target_is_published_left_of_the_text_area`).
                    // The bounded walk still measures the row exactly.  The
                    // untargeted walk may hold the left-truncation `$' marker
                    // for the glyph straddling the boundary; that is a
                    // `posn-at-x-y' answer for column 0, not the position's x.
                    assert!(
                        expected.as_ref().is_none_or(|point| {
                            point.role == neovm_core::window::DisplayPointRole::OverlaidMarker
                        }),
                        "target={target:?}: {expected:?}, {decoration}"
                    );
                    let point = actual.unwrap_or_else(|| {
                        panic!("hidden target={target:?} is reported, {decoration}")
                    });
                    assert!(
                        point.x < 0 && point.col < 0 && point.role.is_position(),
                        "target={target:?}: {point:?}, {decoration}"
                    );
                    assert_eq!(prefix.regions, full.regions);
                    assert_eq!(
                        prefix.row_metrics(point.row),
                        full.row_metrics(point.row),
                        "target row incomplete: target={target:?}, {decoration}"
                    );
                    continue;
                }
                assert_eq!(
                    actual, expected,
                    "target={target:?}, vscroll={vscroll}, {decoration}"
                );
                assert_eq!(prefix.regions, full.regions);
                if let Some(point) = expected {
                    assert_eq!(
                        prefix.row_metrics(point.row),
                        full.row_metrics(point.row),
                        "target row incomplete: target={target:?}, {decoration}"
                    );
                }
            }
        }
    }
}

#[test]
fn position_queries_preserve_end_of_buffer_insertion_rows() {
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    for text in ["", "last", "last\n"] {
        let (mut eval, frame, window) = position_query_fixture(text, 240, 160);
        let target = LispCharPos1::new(text.chars().count() as i64 + 1);
        let full = WindowLayoutQueryEngine::new_without_font_metrics()
            .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
            .unwrap();
        let prefix = WindowLayoutQueryEngine::new_without_font_metrics()
            .query_window_layout(
                &mut eval,
                frame,
                window,
                WindowLayoutQueryScope::Position { target },
            )
            .unwrap();
        assert_eq!(prefix.end(), full.end(), "{text:?}");
        assert_eq!(
            prefix.geometry().unwrap().rows,
            full.geometry().unwrap().rows,
            "{text:?}"
        );
        assert_eq!(
            prefix.geometry().unwrap().point_for_buffer_pos(target),
            full.geometry().unwrap().point_for_buffer_pos(target),
            "{text:?}"
        );
    }
}

#[test]
fn position_query_in_fontified_font_lock_buffer_stops_after_target_row() {
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    let (mut eval, frame, window) = position_query_fixture(&"ordinary row\n".repeat(40), 400, 320);
    eval.eval_str(
        r#"(progn
             (put-text-property (point-min) (point-max) 'fontified t)
             (setq fontification-functions
                   (list (lambda (start)
                           (put-text-property start (min (point-max) (+ start 80)) 'fontified t)))))"#,
    )
    .unwrap();
    let result = WindowLayoutQueryEngine::new_without_font_metrics()
        .query_window_layout(
            &mut eval,
            frame,
            window,
            WindowLayoutQueryScope::Position {
                target: LispCharPos1::new(2),
            },
        )
        .unwrap();
    let rows = result.geometry().unwrap().rows.len();
    assert_eq!(
        rows, 1,
        "GNU pos_visible_p (src/xdisp.c:1773) stops after target's row even with fontification-functions set; got {rows} rows"
    );
}

#[test]
fn position_queries_stop_after_target_row_and_skip_post_fold_fontification_like_gnu() {
    // GNU `pos_visible_p` (src/xdisp.c:1772-1774, 1824) runs `move_it_to` with
    // `MOVE_TO_POS | MOVE_TO_Y` and completes only the target row. Attested GNU
    // Emacs 31.1 oracle (`a360712c9d`, `linux-gtk3`) on this exact folded
    // buffer with `(pos-visible-in-window-p 2 nil t)` and `(posn-at-point 2)`:
    // `calls=(1)` and `(get-text-property tail 'fontified)` stays `nil`.
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    let hidden = "hidden\n".repeat(2000);
    let text = format!("first\n{hidden}TAIL\n");
    let tail = 7 + hidden.len();

    let vp_first_row = {
        let (mut eval_vp, frame_vp, window_vp) = position_query_fixture(&text, 360, 140);
        eval_vp.eval_str(&format!(r#"(setq buffer-invisibility-spec t) (put-text-property 7 {tail} 'invisible t)
            (setq position-fontify-calls nil fontification-functions
                (list (lambda (start) (setq position-fontify-calls (cons start position-fontify-calls))
                    (put-text-property start (min (point-max) (+ start 80)) 'fontified t))))"#)).unwrap();
        let vp_result = WindowLayoutQueryEngine::new_without_font_metrics()
            .query_window_layout(
                &mut eval_vp,
                frame_vp,
                window_vp,
                WindowLayoutQueryScope::Viewport,
            )
            .unwrap();
        assert!(
            eval_vp
                .eval_str(&format!("(get-text-property {tail} 'fontified)"))
                .unwrap()
                .is_t(),
            "Viewport query must still fontify visible text after the fold"
        );
        vp_result.geometry().unwrap().rows[0].clone()
    };

    let (mut eval, frame, window) = position_query_fixture(&text, 360, 140);
    eval.eval_str(&format!(
        r#"(setq buffer-invisibility-spec t) (put-text-property 7 {tail} 'invisible t)
        (setq position-fontify-calls nil fontification-functions
            (list (lambda (start) (setq position-fontify-calls (cons start position-fontify-calls))
                (put-text-property start (min (point-max) (+ start 80)) 'fontified t))))"#
    ))
    .unwrap();
    let pos_result = WindowLayoutQueryEngine::new_without_font_metrics()
        .query_window_layout(
            &mut eval,
            frame,
            window,
            WindowLayoutQueryScope::Position {
                target: LispCharPos1::new(2),
            },
        )
        .unwrap();
    assert_eq!(
        pos_result.geometry().unwrap().rows.len(),
        1,
        "Position query must stop after target row like GNU pos_visible_p"
    );
    assert_eq!(
        pos_result.geometry().unwrap().rows[0],
        vp_first_row,
        "target row geometry must match Viewport"
    );
    assert!(
        eval.eval_str("(get-text-property 1 'fontified)")
            .unwrap()
            .is_t(),
        "target row must be fontified"
    );
    assert!(
        eval.eval_str(&format!("(get-text-property {tail} 'fontified)"))
            .unwrap()
            .is_nil(),
        "post-fold tail beyond target row must stay unfontified like GNU pos_visible_p"
    );
}

#[test]
fn position_queries_fontify_target_row_and_keep_row_stop_when_display_conditions_install_fontification()
 {
    // Attested GNU Emacs 31.1 oracle (`a360712c9d`, `linux-gtk3`): when a
    // `display (when ...)` form installs `fontification-functions` at char 1
    // during `(pos-visible-in-window-p 3 nil t)`, GNU invokes the hook on the
    // target row (`f3=t`) and stops after row 1 (`f50=nil`).
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    let (mut eval, frame, window) = position_query_fixture(&"ordinary row\n".repeat(100), 400, 240);
    eval.eval_str(r#"(setq fontification-functions nil position-fontify-calls nil)
        (put-text-property 1 2 'display
            '(when (progn
                (if fontification-functions nil
                    (setq fontification-functions
                        (list (lambda (start)
                            (setq position-fontify-calls (cons start position-fontify-calls))
                            (put-text-property start (min (point-max) (+ start 20)) 'fontified t)))))
                nil) . "unused"))"#).unwrap();
    let prefix = WindowLayoutQueryEngine::new_without_font_metrics()
        .query_window_layout(
            &mut eval,
            frame,
            window,
            WindowLayoutQueryScope::Position {
                target: LispCharPos1::new(3),
            },
        )
        .unwrap();
    assert_eq!(
        prefix.geometry().unwrap().rows.len(),
        1,
        "Position query must stop after target row like GNU pos_visible_p"
    );
    assert!(!eval.eval_str("position-fontify-calls").unwrap().is_nil());
    assert!(
        eval.eval_str("(get-text-property 3 'fontified)")
            .unwrap()
            .is_t(),
        "target position must be fontified by callbacks installed during preparation"
    );
    assert!(
        eval.eval_str("(get-text-property 50 'fontified)")
            .unwrap()
            .is_nil(),
        "later rows beyond target must stay unfontified like GNU pos_visible_p"
    );
}

#[test]
fn position_query_cache_observes_newly_enabled_existing_fontification_hooks() {
    // Attested GNU Emacs 31.1 oracle (`a360712c9d`, `linux-gtk3`): enabling
    // `fontification-functions` after a callback-free query must bypass the
    // cached prefix so row 1 is fontified (`f1=t`), while still stopping after
    // row 1 (`ftail=nil`).
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    let hidden = "hidden\n".repeat(2000);
    let tail = 7 + hidden.len();
    let scope = WindowLayoutQueryScope::Position {
        target: LispCharPos1::new(2),
    };
    for initial_scope in [scope, WindowLayoutQueryScope::Viewport] {
        let (mut eval, frame, window) =
            position_query_fixture(&format!("first\n{hidden}TAIL\n"), 360, 140);
        // Prepare the function before caching so enabling it does not change the
        // function epoch, buffer properties or any captured collection identity.
        eval.eval_str(&format!(
            r#"(setq buffer-invisibility-spec t) (put-text-property 7 {tail} 'invisible t)
        (setq fontification-functions nil position-fontify-calls nil)
        (setq prepared-position-fontify-hooks
            (list (lambda (start)
                (setq position-fontify-calls (cons start position-fontify-calls))
                (put-text-property start (min (point-max) (+ start 80)) 'fontified t))))"#
        ))
        .unwrap();
        let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
        let first = query
            .query_window_layout(&mut eval, frame, window, initial_scope)
            .unwrap();
        if initial_scope == scope {
            assert_eq!(first.geometry().unwrap().rows.len(), 1);
        } else {
            assert!(first.geometry().unwrap().rows.len() > 1);
        }
        eval.eval_str("(setq fontification-functions prepared-position-fontify-hooks)")
            .unwrap();
        let second = query
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert_eq!(
            second.geometry().unwrap().rows.len(),
            1,
            "Position query must stop after target row like GNU pos_visible_p"
        );
        assert!(
            eval.eval_str("(get-text-property 1 'fontified)")
                .unwrap()
                .is_t(),
            "cached prefix bypassed newly installed hooks"
        );
        assert!(
            eval.eval_str(&format!("(get-text-property {tail} 'fontified)"))
                .unwrap()
                .is_nil(),
            "post-fold tail beyond target row must stay unfontified like GNU pos_visible_p"
        );
        assert!(!eval.eval_str("position-fontify-calls").unwrap().is_nil());
    }
}

#[test]
fn redisplay_keeps_a_fully_visible_cursor_row_when_its_source_line_continues() {
    use neovm_core::window::WindowLayoutQueryScope;
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&format!("head\n{}\n", "x".repeat(2000)));
    let frame = eval
        .frame_manager_mut()
        .create_frame("visible-wrap-cursor", 160, 160, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    eval.eval_str("(setq mode-line-format nil header-line-format nil tab-line-format nil) (goto-char 1) (set-window-start nil 1 t)").unwrap();
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    let snapshot = query
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .unwrap()
        .into_geometry()
        .unwrap();
    let body = snapshot.regions.text_body;
    let outer = snapshot.regions.outer;
    let row = snapshot
        .rows
        .iter()
        .rev()
        .find(|row| {
            row.start_buffer_pos.is_some()
                && row.y as f32 + outer.y >= body.y
                && (row.y + row.height) as f32 + outer.y <= body.bottom()
        })
        .unwrap();
    let point = row.start_buffer_pos.unwrap();
    assert!(point.as_i64() > 6 && point.as_i64() < 2000);
    eval.eval_str(&format!(
        "(goto-char {}) (set-window-start nil 1 t)",
        point.as_i64()
    ))
    .unwrap();
    let mut engine = LayoutEngine::new_without_font_metrics();
    engine.layout_frame_rust(&mut eval, frame);
    assert_eq!(
        eval.eval_str("(window-start)").unwrap(),
        Value::fixnum(1),
        "a complete visible screen row must not scroll to expose the rest of its physical line"
    );
    assert_eq!(
        eval.eval_str("(point)").unwrap(),
        Value::fixnum(point.as_i64())
    );
}

#[test]
fn line_pixel_height_includes_hscrolled_prefix_metrics() {
    assert_hscrolled_prefix_metrics("(put-text-property 5 6 'face '(:height 2.0))");
}

#[test]
fn line_pixel_height_includes_hscrolled_content_with_newline_height_t() {
    assert_hscrolled_prefix_metrics(
        "(put-text-property 5 6 'face '(:height 2.0))
         (put-text-property 301 302 'line-height t)",
    );
}

#[test]
fn line_pixel_height_includes_hscrolled_glyph_after_overlay_before_string() {
    assert_hscrolled_prefix_metrics(
        "(put-text-property 5 6 'face '(:height 2.0))
         (overlay-put (make-overlay 5 6) 'before-string \"p\")",
    );
}

#[test]
fn line_pixel_height_includes_hscrolled_overlay_string_metrics() {
    assert_hscrolled_prefix_metrics(
        "(overlay-put (make-overlay 5 6) 'before-string
                      (propertize \"p\" 'face '(:height 2.0)))",
    );
}

#[test]
fn line_pixel_height_includes_hscrolled_display_replacement_metrics() {
    assert_hscrolled_prefix_metrics(
        "(put-text-property 5 6 'display
                            (propertize \"Y\" 'face '(:height 2.0)))",
    );
}

#[test]
fn hscrolled_row_does_not_inherit_the_previous_rows_tall_face() {
    use neovm_core::buffer::LispCharPos1;
    use neovm_core::window::display::WindowDisplayContextExt;

    let text = format!("{}\n{}\n", "x".repeat(300), "x".repeat(300));
    let (mut eval, frame, window) = position_query_fixture(&text, 640, 408);
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.eval_str(
        "(setq truncate-lines t auto-hscroll-mode nil)
         (goto-char 500) (set-window-hscroll nil 180)",
    )
    .unwrap();
    let mut display = crate::font::metrics::test_catalog::layout_engine();
    let row_heights = |eval: &Context| {
        let snapshot = eval
            .fresh_window_display_snapshot(frame, window, buffer)
            .expect("real redisplay must publish fresh rows");
        let point = snapshot
            .point_for_buffer_pos(LispCharPos1::new(500))
            .expect("the second-row target must be visible");
        (
            snapshot.rows.first().expect("first row").height,
            snapshot.row_metrics(point.row).expect("target row").height,
        )
    };
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    let plain = row_heights(&eval);

    // Include visible first-row text and its newline, so the active face is
    // tall when that row ends. The next row has no face or height properties.
    eval.eval_str("(put-text-property 200 302 'face '(:height 2.0))")
        .unwrap();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    let tall_first = row_heights(&eval);
    assert!(
        tall_first.0 > plain.0,
        "the first row must realize its tall face"
    );
    assert_eq!(
        tall_first.1, plain.1,
        "row metrics must reset at the newline"
    );
    assert_eq!(
        eval.eval_str("(line-pixel-height)").unwrap(),
        Value::fixnum(plain.1)
    );
}

#[test]
fn right_clipped_replacement_keeps_its_later_newline_for_position_queries() {
    use neovm_core::buffer::LispCharPos1;
    use neovm_core::window::display::WindowDisplayContextExt;

    fn sample(prefix: usize) -> (String, String) {
        let (mut eval, frame, window) = position_query_fixture("X\n", 640, 408);
        let buffer = eval.buffer_manager().current_buffer().unwrap().id();
        eval.eval_str(&format!(
            r#"(setq truncate-lines t auto-hscroll-mode nil)
               (put-text-property 1 2 'display (concat (make-string {prefix} ?p) "\nx"))
               (goto-char 2) (set-window-start nil 1 t)"#,
        ))
        .unwrap();
        let mut query = crate::font::metrics::test_catalog::query_engine();
        eval.install_window_layout_query(move |eval, frame, window, scope| {
            match query.query_window_layout(eval, frame, window, scope) {
                Ok(query) => WindowLayoutQueryOutcome::Ready(query),
                Err(error) => WindowLayoutQueryOutcome::Failed(error),
            }
        })
        .unwrap();
        let visible = |eval: &mut Context| {
            eval.eval_str(
                "(let ((noninteractive nil))
                   (prin1-to-string (pos-visible-in-window-p 2 nil t)))",
            )
            .unwrap()
            .as_runtime_string_owned()
            .unwrap()
        };
        let direct = visible(&mut eval);
        let mut display = crate::font::metrics::test_catalog::layout_engine();
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
        let retained = visible(&mut eval);
        let snapshot = eval
            .fresh_window_display_snapshot(frame, window, buffer)
            .expect("redisplay must publish a fresh snapshot");
        let target = snapshot
            .point_for_buffer_pos(LispCharPos1::new(2))
            .expect("the buffer newline after the replacement must be visible");
        assert_eq!(target.row, 1, "the owned newline must advance one row");
        assert_ne!(direct, "nil");
        assert_eq!(direct, retained, "direct and retained query must agree");
        (direct, retained)
    }

    // Right clipping skips the rest of this display row, rather than the
    // enclosing replacement. GNU forward_to_next_line_start keeps its newline.
    assert_eq!(sample(300), sample(3));
}

#[test]
fn hscroll_preserves_a_zero_height_stretch_advance_before_visible_glyphs() {
    use neomacs_display_protocol::glyph_matrix::{GlyphArea, GlyphRow, GlyphType};
    use neovm_core::buffer::LispCharPos1;
    use neovm_core::window::display::WindowDisplayContextExt;

    // GNU produce_stretch_glyph (xdisp.c:32970-33002) emits no glyph for
    // :height 0 while retaining its pixel_width. A later painted primitive
    // therefore need not start at the sum of preceding materialized widths.
    let (mut eval, frame, window) = position_query_fixture("Xabc\n", 640, 408);
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.eval_str(
        "(setq truncate-lines t auto-hscroll-mode nil)
         (put-text-property 1 2 'display '(space :width (100) :height (0)))
         (goto-char 3)",
    )
    .unwrap();
    let neovm_core::window::Window::Leaf { display, .. } = eval
        .frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .find_window_mut(window)
        .unwrap()
    else {
        panic!("text window");
    };
    // A real fringe excludes the separate text-marker overwrite policy.
    display.left_fringe_width = 8;
    display.right_fringe_width = 8;

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let capture = |eval: &Context, engine: &LayoutEngine| {
        let snapshot = eval
            .fresh_window_display_snapshot(frame, window, buffer)
            .expect("real redisplay must publish fresh rows");
        let point = snapshot
            .point_for_buffer_pos(LispCharPos1::new(2))
            .expect("a after the glyphless stretch must remain visible");
        let matrix = engine
            .last_frame_display_state
            .as_ref()
            .expect("frame output")
            .window_matrices
            .iter()
            .find(|entry| entry.window_id.get() == window.0 as i64)
            .expect("selected window matrix");
        let row: GlyphRow = matrix
            .matrix
            .rows
            .iter()
            .find(|row| row.enabled && row.role == GlyphRowRole::Text && row.displays_text)
            .expect("first text row")
            .as_ref()
            .clone();
        (row, point)
    };

    engine.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &engine, frame);
    let (control, control_point) = capture(&eval, &engine);
    let first_source = |row: &GlyphRow| {
        row.glyphs[GlyphArea::Text.index()]
            .iter()
            .find_map(|glyph| match glyph.glyph_type {
                GlyphType::Char { ch } => Some((ch, glyph.provenance.buffer_charpos())),
                _ => None,
            })
    };
    assert_eq!(first_source(&control), Some(('a', Some(1))));
    // This is Neo's unscrolled source-query control. GNU's query mover
    // separately repeats the zero-height advance when checking row height;
    // its exported painted row nevertheless begins with `a` at body x=0.
    assert_eq!(control_point.x, 100);

    let column_width = eval
        .eval_str("(frame-char-width)")
        .unwrap()
        .as_fixnum()
        .unwrap();
    assert!(column_width > 0 && column_width < control_point.x);
    eval.eval_str("(set-window-hscroll nil 1)").unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &engine, frame);
    let (scrolled, scrolled_point) = capture(&eval, &engine);
    assert_eq!(
        scrolled_point.x,
        control_point.x - column_width,
        "the public source point must retain the glyphless advance"
    );
    assert_eq!(
        first_source(&scrolled),
        first_source(&control),
        "hscroll inside a glyphless advance must not remove visible source glyphs"
    );
    assert!(
        scrolled.pixel_x.abs() < 0.01,
        "GNU paints the retained first glyph at body x=0, row_x={}",
        scrolled.pixel_x
    );
}

#[test]
fn hscrolled_replacement_rearms_clipping_after_an_explicit_string_newline() {
    assert_hscrolled_nested_source_rows("(put-text-property 1 2 'display nested)");
}

#[test]
fn hscrolled_overlay_rearms_clipping_after_an_explicit_string_newline() {
    assert_hscrolled_nested_source_rows("(overlay-put (make-overlay 1 1) 'before-string nested)");
}

fn assert_hscrolled_nested_source_rows(install: &str) {
    let (mut eval, frame, window) = position_query_fixture("X\n", 640, 408);
    eval.eval_str(&format!(
        r#"(setq truncate-lines t auto-hscroll-mode nil)
           (let ((nested (concat (make-string 300 ?p) "\n" "Z" (make-string 299 ?x))))
             (put-text-property 301 302 'face '(:height 2.0) nested)
             {install})
           (set-window-start nil 1 t)
           (set-window-hscroll nil 180)"#,
    ))
    .unwrap();
    let mut display = crate::font::metrics::test_catalog::layout_engine();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    let matrix = &display
        .last_frame_display_state
        .as_ref()
        .expect("frame output")
        .window_matrices
        .iter()
        .find(|entry| entry.window_id.get() == window.0 as i64)
        .expect("selected window matrix")
        .matrix;
    let rows: Vec<_> = matrix
        .rows
        .iter()
        .filter(|row| row.enabled && row.role == GlyphRowRole::Text && row.displays_text)
        .take(2)
        .collect();
    assert_eq!(
        rows.len(),
        2,
        "both pushed-string rows must be rendered; actual rows: {:?}",
        matrix
            .rows
            .iter()
            .filter(|row| row.enabled && row.role == GlyphRowRole::Text)
            .map(|row| (
                row.start_charpos,
                row.end_charpos,
                row.height_px,
                row.displays_text,
                row.total_glyphs()
            ))
            .collect::<Vec<_>>()
    );
    assert!(
        rows[1].height_px > rows[0].height_px,
        "the hidden tall glyph must still contribute to the second row's metrics"
    );
    let second = &rows[1].glyphs[neomacs_display_protocol::glyph_matrix::GlyphArea::Text.index()];
    assert!(
        second.iter().any(|glyph| matches!(
            glyph.glyph_type,
            neomacs_display_protocol::glyph_matrix::GlyphType::Char { ch: 'x' }
        )),
        "the second row must retain the visible tail of the same string"
    );
    assert!(
        !second.iter().any(|glyph| matches!(
            glyph.glyph_type,
            neomacs_display_protocol::glyph_matrix::GlyphType::Char { ch: 'Z' }
        )),
        "the second row must reapply horizontal clipping before publication"
    );
}

fn assert_hscrolled_prefix_metrics(setup: &str) {
    use neovm_core::buffer::LispCharPos1;
    use neovm_core::window::display::WindowDisplayContextExt;
    use std::{cell::Cell, rc::Rc};

    // GNU display_line keeps metrics produced while glyph_row == NULL during
    // the left-prefix walk (xdisp.c:10334, 25924, 25981-25986). Moving the
    // same tall glyph off the left edge must not shrink its physical row.
    let (mut eval, frame, window) =
        position_query_fixture(&format!("{}\n", "x".repeat(300)), 640, 408);
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.eval_str("(setq truncate-lines t auto-hscroll-mode nil)")
        .unwrap();
    let mut display = crate::font::metrics::test_catalog::layout_engine();
    let row_metrics = |eval: &Context, display: &LayoutEngine, pos: LispCharPos1| {
        let snapshot = eval
            .fresh_window_display_snapshot(frame, window, buffer)
            .expect("real redisplay must publish fresh rows");
        let point = snapshot.point_for_buffer_pos(pos).expect("visible point");
        let row = snapshot.row_metrics(point.row).expect("point's row");
        let state = display
            .last_frame_display_state
            .as_ref()
            .expect("frame output");
        let matrix = state
            .window_matrices
            .iter()
            .find(|entry| entry.window_id.get() == window.0 as i64)
            .expect("selected window matrix");
        let output_row = matrix
            .matrix
            .rows
            .iter()
            .find(|row| row.enabled && row.role == GlyphRowRole::Text && row.displays_text)
            .expect("first text row");
        // DisplayRowSnapshot exports height; ascent stays on the actual glyph row.
        assert_eq!(row.height, output_row.height_px.round() as i64);
        (row.height, output_row.ascent_px.round() as i64)
    };

    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    let plain = row_metrics(&eval, &display, LispCharPos1::ONE);
    eval.eval_str(setup).unwrap();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    let visible = row_metrics(&eval, &display, LispCharPos1::ONE);
    assert!(
        visible.0 > plain.0 && visible.1 > plain.1,
        "the prefix glyph must enlarge the unscrolled row: plain={plain:?}, visible={visible:?}"
    );
    assert_eq!(
        eval.eval_str("(line-pixel-height)").unwrap(),
        Value::fixnum(visible.0)
    );

    let calls = Rc::new(Cell::new(0));
    let observed = Rc::clone(&calls);
    let mut query = crate::font::metrics::test_catalog::query_engine();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        observed.set(observed.get() + 1);
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the public measurement adapter");

    eval.eval_str("(goto-char 200) (set-window-hscroll nil 180)")
        .unwrap();
    assert!(
        eval.fresh_window_display_snapshot(frame, window, buffer)
            .is_none(),
        "changing the horizontal scroll must invalidate retained geometry"
    );
    let stale = eval.eval_str("(line-pixel-height)").unwrap();
    assert!(
        calls.get() > 0,
        "stale rows must use the installed layout query"
    );

    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    let scrolled = row_metrics(&eval, &display, LispCharPos1::new(200));
    calls.set(0);
    let fresh = eval.eval_str("(line-pixel-height)").unwrap();
    assert_eq!(
        calls.get(),
        0,
        "fresh rows must answer without a second layout"
    );
    assert_eq!(
        eval.eval_str("(window-hscroll)").unwrap(),
        Value::fixnum(180)
    );
    assert_eq!(eval.eval_str("(point)").unwrap(), Value::fixnum(200));
    assert_eq!(
        (stale, fresh, scrolled),
        (Value::fixnum(visible.0), Value::fixnum(visible.0), visible),
        "hscroll must retain skipped glyph ascent/descent in both measured and retained rows; plain={plain:?}"
    );
}

#[test]
fn line_pixel_height_measures_only_its_complete_screen_row() {
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    use std::{cell::RefCell, rc::Rc};
    let (mut eval, frame, window) = position_query_fixture(
        &format!("current\n{}", "unrelated tail\n".repeat(1000)),
        400,
        320,
    );
    eval.eval_str("(put-text-property 6 7 'display '(space :height 3.0))")
        .unwrap();
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    let expected = query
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
        .geometry()
        .unwrap()
        .rows[0]
        .height;
    assert!(expected > 16, "late current-row metrics must be included");
    let counts = Rc::new(RefCell::new(Vec::new()));
    let observed = counts.clone();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        if let WindowLayoutQueryScope::Rows { count, .. } = scope {
            observed.borrow_mut().push(count.get());
        }
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .unwrap();
    let result = eval.eval_str("(line-pixel-height)").unwrap();
    assert_eq!(result, Value::fixnum(expected));
    assert_eq!(
        *counts.borrow(),
        vec![1],
        "current-row height must not eagerly measure unrelated later rows"
    );
    assert_eq!(eval.eval_str("(window-start)").unwrap(), Value::fixnum(1));
    assert!(
        eval.frame_manager()
            .get(frame)
            .unwrap()
            .redisplay_snapshot(window)
            .is_none()
    );
}

#[test]
fn line_pixel_height_grows_for_wrapped_point_without_walking_the_tail() {
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    use std::{cell::RefCell, rc::Rc};
    let (mut eval, frame, window) = position_query_fixture(
        &format!("{}\n{}", "x".repeat(120), "tail\n".repeat(1000)),
        160,
        320,
    );
    eval.eval_str(
        "(setq truncate-lines nil) (put-text-property 60 80 'face '(:height 200)) (goto-char 70)",
    )
    .unwrap();
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    let full = query
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .unwrap();
    let geometry = full.geometry().unwrap();
    let row = geometry
        .point_for_buffer_pos(LispCharPos1::new(70))
        .unwrap()
        .row;
    let expected = geometry.row_metrics(row).unwrap().height;
    let counts = Rc::new(RefCell::new(Vec::new()));
    let observed = counts.clone();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        if let WindowLayoutQueryScope::Rows { count, .. } = scope {
            observed.borrow_mut().push(count.get());
        }
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .unwrap();
    let result = eval.eval_str("(line-pixel-height)").unwrap();
    assert_eq!(result, Value::fixnum(expected));
    let counts = counts.borrow();
    assert_eq!(counts.first(), Some(&1), "height queries begin at one row");
    assert!(
        counts.len() > 1 && counts.iter().all(|count| *count <= 16),
        "wrapped point needs bounded growth: {counts:?}"
    );
    assert_eq!(eval.eval_str("(window-start)").unwrap(), Value::fixnum(1));
}

#[test]
fn small_vertical_motion_measures_only_the_needed_rows() {
    use neovm_core::window::WindowLayoutQueryScope;
    use std::{cell::RefCell, rc::Rc};
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&"row\n".repeat(1000));
    let frame = eval
        .frame_manager_mut()
        .create_frame("motion-budget", 400, 160, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    let counts = Rc::new(RefCell::new(Vec::new()));
    let observed = counts.clone();
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        if let WindowLayoutQueryScope::Rows { count, .. }
        | WindowLayoutQueryScope::RowsUntil { count, .. }
        | WindowLayoutQueryScope::RowGeometry { count, .. }
        | WindowLayoutQueryScope::RowGeometryUntil { count, .. } = &scope
        {
            observed.borrow_mut().push(count.get());
        }
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval.eval_str("(progn (goto-char 2001) (let ((noninteractive nil)) (list (vertical-motion 1) (point) (vertical-motion -1) (point))))").unwrap();
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "(1 2005 -1 2001)"
    );
    let counts = counts.borrow();
    assert!(
        !counts.is_empty(),
        "must exercise offscreen row measurement"
    );
    assert!(
        counts.iter().all(|count| *count <= 4),
        "one-row motion overmeasured: {counts:?}"
    );
}

#[test]
fn small_backward_pixel_measurement_starts_with_bounded_rows() {
    use neovm_core::window::WindowLayoutQueryScope;
    use std::{cell::RefCell, rc::Rc};
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&"row\n".repeat(1000));
    let frame = eval
        .frame_manager_mut()
        .create_frame("pixel-budget", 400, 160, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    let budgets = Rc::new(RefCell::new(Vec::new()));
    let observed = budgets.clone();
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match &scope {
            WindowLayoutQueryScope::Rows { count, .. }
            | WindowLayoutQueryScope::RowsUntil { count, .. }
            | WindowLayoutQueryScope::RowGeometry { count, .. }
            | WindowLayoutQueryScope::RowGeometryUntil { count, .. } => {
                observed.borrow_mut().push(count.get());
            }
            WindowLayoutQueryScope::PixelsGeometry { height, .. }
            | WindowLayoutQueryScope::PixelsGeometryUntil { height, .. } => {
                // Convert pixel budget to 16px default-row units.
                observed.borrow_mut().push(height.get().div_ceil(16));
            }
            _ => {}
        }
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval.eval_str("(progn (goto-char 2001) (cdr (window-text-pixel-size nil '(2001 . -1) 2001 nil nil nil t)))").unwrap();
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "(16 1997)"
    );
    assert!(!budgets.borrow().is_empty());
    assert!(
        budgets.borrow().iter().all(|rows| *rows <= 4),
        "one-pixel measurement overmeasured: {:?}",
        budgets.borrow()
    );
}

#[test]
fn backward_pixel_measurement_uses_the_offscreen_rows_actual_height() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert("row\nnext\n");
    let frame = eval
        .frame_manager_mut()
        .create_frame("pixel-height", 400, 160, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    eval.eval_str("(progn (put-text-property 1 2 'display '(space :height 4)) (goto-char 5) (set-window-start nil 5 t))").unwrap();
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval.eval_str("(list (mapcar (lambda (offset) (cdr (window-text-pixel-size nil (cons 5 offset) 5 nil nil nil t))) '(-1 -63 -64 -65)) (window-start) (point))").unwrap();
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "(((64 1) (64 1) (64 1) (64 1)) 5 5)"
    );
    let result = eval.eval_str("(progn (put-text-property 1 2 'display '(space :height 2)) (cdr (window-text-pixel-size nil '(5 . -1) 5 nil nil nil t)))").unwrap();
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "(32 1)"
    );
}

#[test]
fn backward_pixel_measurement_expands_past_wrapped_source_lines() {
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&format!("{}\nnext\n", "x".repeat(2000)));
    let frame = eval
        .frame_manager_mut()
        .create_frame("pixel-wrap", 160, 160, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    let snapshot = query
        .query_window_layout(
            &mut eval,
            frame,
            window,
            WindowLayoutQueryScope::Rows {
                start: LispCharPos1::ONE,
                count: NonZeroUsize::new(256).unwrap(),
            },
        )
        .unwrap()
        .into_geometry()
        .unwrap();
    let rows: Vec<_> = snapshot
        .rows
        .iter()
        .filter(|row| row.start_buffer_pos.is_some())
        .collect();
    let anchor = rows
        .iter()
        .position(|row| row.start_buffer_pos == Some(LispCharPos1::new(2002)))
        .unwrap();
    assert!(
        anchor > 16,
        "exercise expansion beyond the initial query budget"
    );
    let preceding = rows[anchor - 1];
    let expected = format!(
        "({} {})",
        rows[anchor].y - preceding.y,
        preceding.start_buffer_pos.unwrap().as_i64()
    );
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval
        .eval_str("(cdr (window-text-pixel-size nil '(2002 . -1) 2002 nil nil nil t))")
        .unwrap();
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        expected
    );
    // The same ambiguity occurs at a continuation boundary shared with the
    // preceding row's end, not only after the source newline.
    let origin = preceding.start_buffer_pos.unwrap().as_i64();
    let earlier = rows[anchor - 2];
    let result = eval
        .eval_str(&format!(
            "(cdr (window-text-pixel-size nil '({origin} . -1) {origin} nil nil nil t))"
        ))
        .unwrap();
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        format!(
            "({} {})",
            preceding.y - earlier.y,
            earlier.start_buffer_pos.unwrap().as_i64()
        )
    );
}

#[test]
fn consecutive_scroll_commands_preserve_the_original_goal_past_short_rows() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert(&"abcdefghij\nx\nabcdefghij\n".repeat(10));
    let frame = eval
        .frame_manager_mut()
        .create_frame("scroll-goal", 400, 160, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .expect("frame")
        .window_system = Some(Value::symbol("neomacs"));
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    // GNU `syms_of_window` (`src/window.c:9195-9196`) seeds `scroll-command` on
    // both `scroll-up` and `scroll-down` at bootstrap; no manual `put` needed.
    let result = eval
        .eval_str(
            r#"(let ((noninteractive nil)
      (scroll-preserve-screen-position 'always) (last-command nil))
      (goto-char 6) (set-window-start nil 1 t)
      (scroll-up 1)
      (let ((short-row (list (window-start) (point))))
        (setq last-command 'scroll-up)
        (scroll-up 1)
        (let ((long-row (list (window-start) (point))))
          (setq last-command 'scroll-down)
          (scroll-down 1)
          (let ((back-short (list (window-start) (point))))
            (setq last-command 'scroll-down)
            (scroll-down 1)
            (let ((back-long (list (window-start) (point))))
              (set-window-start nil 14 t)
              (goto-char 16) (setq last-command 'forward-char)
              (scroll-up 1)
              (list short-row long-row back-short back-long
                    (list (window-start) (point))))))))"#,
        )
        .expect("retain the original pixel goal across scroll commands");
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "((12 13) (14 19) (12 13) (1 6) (25 27))"
    );
}

#[test]
fn graphical_scrolling_honors_screen_position_and_scroll_margin() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert(&"row\n".repeat(40));
    let frame = eval
        .frame_manager_mut()
        .create_frame("scroll-policy", 400, 160, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .expect("frame")
        .window_system = Some(Value::symbol("neomacs"));
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval
        .eval_str(
            r#"(let ((noninteractive nil))
      (setq scroll-preserve-screen-position 'always scroll-margin 0)
      (goto-char 10) (set-window-start nil 1 t) (scroll-up 1)
      (let ((preserved (list (window-start) (point))))
        (setq scroll-preserve-screen-position nil scroll-margin 2 maximum-scroll-margin 0.5)
        (goto-char 1) (set-window-start nil 1 t) (scroll-up 1)
        (list preserved (list (window-start) (point)))))"#,
        )
        .expect("scroll policy");
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "((5 14) (5 13))"
    );
}

#[test]
fn motion_backtracking_does_not_reseat_inside_a_multiline_replacement() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert("AAA\n\nBBB\nCCC\n");
    eval.frame_manager_mut()
        .create_frame("source-boundary", 400, 160, buffer);
    eval.eval_str(r#"(put-text-property 1 7 'display "X")"#)
        .expect("replacement covers newlines");
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval
        .eval_str(
            r#"(progn (goto-char 8)
        (let ((noninteractive nil)) (list (vertical-motion 0) (point))))"#,
        )
        .expect("backtrack over replacement owner");
    assert_eq!(neovm_core::emacs_core::print::print_value(&result), "(0 1)");
}

#[test]
fn offscreen_row_queries_preserve_automatic_composition_metrics() {
    use neovm_core::window::{DisplayPointRole, WindowLayoutQueryScope};
    use std::num::NonZeroUsize;
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    crate::test_composition::install_rules(&mut eval);
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    let text = format!("{}👩‍💻Z\n", format!("{}\n", "a".repeat(40)).repeat(240));
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert(&text);
    let frame = eval
        .frame_manager_mut()
        .create_frame("offscreen-composition", 400, 160, buffer);
    let window = eval
        .frame_manager()
        .get(frame)
        .expect("frame")
        .selected_window;
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    let mut widths = Vec::new();
    for (start, count) in [(9841, 2), (1, 256)] {
        let snapshot = query
            .query_window_layout(
                &mut eval,
                frame,
                window,
                WindowLayoutQueryScope::Rows {
                    start: LispCharPos1::new(start),
                    count: NonZeroUsize::new(count).expect("row budget"),
                },
            )
            .expect("canonical row query")
            .into_geometry()
            .expect("geometry");
        widths.push(
            snapshot
                .iter_points()
                .find(|point| {
                    point.role == DisplayPointRole::Glyph
                        && point.buffer_pos == LispCharPos1::new(9841)
                })
                .expect("emoji source position in measured rows")
                .width,
        );
    }
    assert_eq!(
        widths,
        vec![32, 32],
        "query distance must not change composition"
    );
}

#[test]
fn scrolling_restarts_after_fontification_moves_source_positions() {
    for window_system in [None, Some(Value::symbol("neomacs"))] {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
        eval.buffer_manager_mut()
            .get_mut(buffer)
            .expect("buffer")
            .insert(&"row\n".repeat(40));
        let frame = eval
            .frame_manager_mut()
            .create_frame("scroll-fontification", 400, 160, buffer);
        eval.frame_manager_mut()
            .get_mut(frame)
            .expect("frame")
            .window_system = window_system;
        eval.eval_str(
        "(progn (set-window-buffer nil (current-buffer)) (goto-char 5) (set-window-start nil 5 t))",
    )
    .expect("initial marker-backed viewport");
        let mut display = LayoutEngine::new_without_font_metrics();
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
        eval.eval_str(
            r#"(progn (setq motion-fontified nil)
        (setq fontification-functions
          (list (lambda (_start)
            (if motion-fontified nil
              (progn (setq motion-fontified t)
                (save-excursion (goto-char 1) (insert "new\n"))))
            (put-text-property (point-min) (point-max) 'fontified t)))))"#,
        )
        .expect("fontification edits source");
        let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
        eval.install_window_layout_query(move |eval, frame, window, scope| {
            match query.query_window_layout(eval, frame, window, scope) {
                Ok(query) => WindowLayoutQueryOutcome::Ready(query),
                Err(error) => WindowLayoutQueryOutcome::Failed(error),
            }
        })
        .expect("install the layout-query handler");
        let result = eval
            .eval_str(
                r#"(let ((noninteractive nil))
        (scroll-up 0) (list motion-fontified (window-start) (point)))"#,
            )
            .expect("scroll survives fontification");
        assert_eq!(
            neovm_core::emacs_core::print::print_value(&result),
            "(t 9 9)"
        );
    }
}

#[test]
fn vertical_motion_resumes_after_a_preview_after_string_at_its_anchor() {
    let (mut eval, _, _) = position_query_fixture("\\[ x \\]\nnext line\nlast line\n", 400, 240);
    eval.eval_str("(overlay-put (make-overlay 1 8) 'after-string \"\\n\u{200b} \" )")
        .unwrap();
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .unwrap();
    let result = eval
        .eval_str(
            r#"(let ((noninteractive nil))
      (goto-char 7)
      (list (vertical-motion 1) (point)
            (vertical-motion 0) (point)
            (vertical-motion 1) (point)
            (progn (goto-char 8) (vertical-motion -1)) (point)))"#,
        )
        .unwrap();
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "(1 8 0 8 1 9 -1 1)"
    );
}

#[test]
fn measured_motion_distinguishes_overlay_insertions_from_replacements() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert("AAA\n\nBBB\n");
    eval.frame_manager_mut()
        .create_frame("overlay-motion", 400, 240, buffer);
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval.eval_str(r#"(let ((noninteractive nil))
        (mapcar (lambda (property)
          (let ((overlay (make-overlay 1 2)))
            (overlay-put overlay property "X\nY\n")
            (prog1
              (list
                (mapcar (lambda (n) (goto-char 1) (list (vertical-motion n) (point))) '(0 1 2 3 4 5))
                (mapcar (lambda (n) (goto-char 10) (list (vertical-motion n) (point))) '(-1 -2 -3 -4 -5)))
              (delete-overlay overlay)))) '(before-string after-string)))"#).expect("motion through overlay insertions");
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "((((0 1) (1 5) (2 6) (3 10) (3 10) (3 10)) ((-1 6) (-2 5) (-3 1) (-4 1) (-5 1))) (((0 1) (2 2) (3 5) (4 6) (5 10) (5 10)) ((-1 6) (-2 5) (-3 2) (-4 2) (-5 1))))"
    );
}

#[test]
fn measured_motion_reaches_an_invisible_accessible_beginning() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert(&"row\n".repeat(100));
    eval.frame_manager_mut()
        .create_frame("hidden-beginning", 400, 160, buffer);
    eval.eval_str(
        r#"(progn (setq buffer-invisibility-spec '(hidden))
        (put-text-property 1 3 'invisible 'hidden) (goto-char 101))"#,
    )
    .expect("hidden prefix");
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval
        .eval_str(
            r#"(let ((noninteractive nil))
        (list (vertical-motion -1000) (point)))"#,
        )
        .expect("back past beginning");
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "(-25 1)"
    );
}

#[test]
fn page_scrolling_back_to_a_tall_row_keeps_point_in_the_new_viewport() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert(&"row\n".repeat(40));
    let frame = eval
        .frame_manager_mut()
        .create_frame("pixel-paging", 400, 160, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .expect("frame")
        .window_system = Some(Value::symbol("neomacs"));
    eval.eval_str(
        r#"(progn
        (setq auto-window-vscroll nil scroll-preserve-screen-position nil)
        (put-text-property 1 2 'display '(space :height 20))
        (goto-char 5) (set-window-start nil 5 t))"#,
    )
    .expect("start below a tall row");
    let mut display = LayoutEngine::new_without_font_metrics();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval
        .eval_str(
            r#"(let ((noninteractive nil))
        (scroll-down)
        (list (window-start) (point) (window-vscroll nil t)))"#,
        )
        .expect("back over tall row");
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "(1 1 0)"
    );
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    let result = eval
        .eval_str(
            r#"(let ((noninteractive nil))
        (list (condition-case nil (scroll-down) (beginning-of-buffer 'at-start))
              (window-start) (point)))"#,
        )
        .expect("stay at beginning after redisplay");
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "(at-start 1 1)"
    );
}

#[test]
fn scrolling_promotes_a_bottom_clipped_point_row_before_pixel_scrolling() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert(&"row\n".repeat(40));
    let frame = eval
        .frame_manager_mut()
        .create_frame("clipped-point-row", 400, 160, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .expect("frame")
        .window_system = Some(Value::symbol("neomacs"));
    eval.eval_str(
        r#"(progn
      (setq auto-window-vscroll t scroll-preserve-screen-position nil)
      (put-text-property 9 10 'display '(space :height 20))
      (goto-char 9) (set-window-start nil 1 t))"#,
    )
    .expect("point on clipped third row");
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval
        .eval_str(
            r#"(let ((noninteractive nil))
      (scroll-up 1)
      (let ((promoted (list (window-start) (point) (window-vscroll nil t))))
        (scroll-up 1)
        (list promoted (window-start) (point) (> (window-vscroll nil t) 0))))"#,
        )
        .expect("promote then pixel-scroll the tall point row");
    // GNU window_scroll_pixel_based first moves start to the clipped point
    // row, keeping point; only the next scroll changes its pixel offset.
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "((9 9 0) 9 9 t)"
    );
}

#[test]
fn page_scrolling_a_tall_first_row_uses_pixels_and_returns_to_the_same_viewport() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert(&"row\n".repeat(40));
    let frame = eval
        .frame_manager_mut()
        .create_frame("pixel-paging", 400, 160, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .expect("frame")
        .window_system = Some(Value::symbol("neomacs"));
    eval.eval_str(
        r#"(progn
        (setq auto-window-vscroll t scroll-preserve-screen-position nil)
        (put-text-property 1 2 'display '(space :height 20))
        (goto-char 1) (set-window-start nil 1 t))"#,
    )
    .expect("tall row");
    let mut display = LayoutEngine::new_without_font_metrics();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval
        .eval_str(
            r#"(let ((noninteractive nil))
        (scroll-up)
        (let ((forward (list (window-start) (> (window-vscroll nil t) 0))))
          (scroll-down)
          (list forward (window-start) (window-vscroll nil t) (point))))"#,
        )
        .expect("page inside a tall row and back");
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "((1 t) 1 0 1)"
    );
}

/// GNU window_scroll_pixel_based moves its iterator towards ZV
/// (src/window.c:6502-6530).  When the page goal lies past the last screen
/// line, or the "ensure we actually do move" step starts on that line, the
/// iterator stops at ZV itself, and a forward scroll that reaches ZV signals
/// `end-of-buffer' without moving (:6536-6562).  Text that does not end in a
/// newline has no row starting at ZV, so this must not depend on one.
/// `mwheel-scroll' loops on `(scroll-up)' until it gets that signal.
#[test]
fn page_scroll_reaching_zv_without_final_newline_signals_end_of_buffer() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("page-to-zv", 400, 160, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .expect("frame")
        .window_system = Some(Value::symbol("neomacs"));
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval
        .eval_str(
            r#"(let ((noninteractive nil)
            (auto-window-vscroll t)
            (scroll-preserve-screen-position nil)
            (next-screen-context-lines 2)
            (try (lambda (form)
                   (condition-case nil (progn (funcall form) 'moved)
                     (end-of-buffer 'end-of-buffer))))
            (setup (lambda (text start)
                     (widen) (erase-buffer) (insert text)
                     (goto-char start)
                     (set-window-vscroll nil 0 t)
                     (set-window-start nil start t))))
      (list
       ;; Window starting on a last line that has no newline.
       (progn (funcall setup "a\nb\nlast" 5)
              (list (funcall try (lambda () (scroll-up)))
                    (funcall try (lambda () (scroll-up 1)))
                    (window-start) (point)))
       ;; The page goal lies below the last line of such a buffer.
       (progn (funcall setup "a\nb\nlast" 1)
              (list (funcall try (lambda () (scroll-up))) (window-start) (point)))
       ;; The same with a final newline, which already worked.
       (progn (funcall setup "a\nb\nlast\n" 1)
              (list (funcall try (lambda () (scroll-up))) (window-start) (point)))
       ;; ZV is the accessible end, here in the middle of a line.
       (progn (funcall setup "a\nb\nlast line\nmore\n" 1)
              (narrow-to-region 1 9)
              (list (funcall try (lambda () (scroll-up))) (window-start) (point)))
       ;; A last line taller than a page that still fits in the window:
       ;; the "ensure we actually do move" step from it reaches ZV.
       (progn (funcall setup "a\nb\nX" 5)
              (put-text-property 5 6 'display '(space :height (112)))
              (list (funcall try (lambda () (scroll-up))) (window-start) (point)))
       ;; A goal that lands inside the last line stops at that line's
       ;; start, as GNU's iterator does; it is not a scroll to ZV.
       (progn (funcall setup
                       (concat (mapconcat #'identity (make-list 40 "row") "\n")
                               "\nlast")
                       1)
              (put-text-property 161 162 'display '(space :height (48)))
              (goto-char (point-max))
              (list (funcall try (lambda () (scroll-up))) (window-start) (point)))))"#,
        )
        .expect("page scrolls towards ZV");
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "((end-of-buffer end-of-buffer 5 5) (end-of-buffer 1 1) (end-of-buffer 1 1) \
         (end-of-buffer 1 1) (end-of-buffer 5 5) (moved 161 165))"
    );
}

#[test]
fn page_scroll_reaching_a_partially_visible_final_row_keeps_gnu_vscroll() {
    let (mut eval, _, _) = position_query_fixture("a\nb\nX", 400, 160);
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval
        .eval_str(
            r#"(let ((noninteractive nil)
                      (auto-window-vscroll nil)
                      (scroll-preserve-screen-position nil)
                      (next-screen-context-lines 2))
                 (put-text-property 5 6 'display '(space :height (400)))
                 (goto-char 5)
                 (set-window-start nil 5 t)
                 (let ((first (condition-case nil (progn (scroll-up) 'moved)
                                (end-of-buffer 'end-of-buffer))))
                   (list first (window-start) (point)
                         (= (window-vscroll nil t)
                            (- 400 (window-body-height nil t)))
                         (condition-case nil (progn (scroll-up) 'moved)
                           (end-of-buffer 'end-of-buffer)))))"#,
        )
        .expect("scroll a partially visible final row");
    // GNU window.c:6543-6553 fits the final row even with automatic
    // vscroll disabled, then :6634-6674 moves point to the EOF iterator.
    // Once the bottom is visible, another forward page signals instead.
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "(moved 5 6 t end-of-buffer)"
    );
}

#[test]
fn page_scroll_final_row_accounts_for_an_existing_pixel_offset() {
    let (mut eval, _, _) = position_query_fixture("a\nb\nX", 400, 160);
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval
        .eval_str(
            r#"(let ((noninteractive nil)
                      (auto-window-vscroll nil)
                      (scroll-preserve-screen-position nil)
                      (next-screen-context-lines 2))
                 (put-text-property 5 6 'display '(space :height (400)))
                 (goto-char 5)
                 (set-window-start nil 5 t)
                 (set-window-vscroll nil 32 t)
                 (scroll-up)
                 (let ((first (list (window-start) (point)
                                   (= (window-vscroll nil t)
                                      (- 400 (window-body-height nil t) 32)))))
                   (scroll-up)
                   (list first (window-start) (point) (window-vscroll nil t))))"#,
        )
        .expect("fit the final row from an existing pixel offset");
    // GNU assigns the current clipped excess to vscroll, rather than
    // adding it to the old offset (window.c:6549-6550).
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "((5 6 t) 5 6 32)"
    );
}

#[test]
fn vertical_motion_measures_replacements_outside_the_presented_viewport() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert(&"line\n".repeat(100));
    let frame = eval
        .frame_manager_mut()
        .create_frame("offscreen-motion", 400, 80, buffer);
    eval.eval_str(
        r#"(progn
        (put-text-property 201 206 'display "X\nY\n")
        (goto-char 1) (set-window-start nil 1 t))"#,
    )
    .expect("offscreen replacement");
    let mut display = LayoutEngine::new_without_font_metrics();
    display.layout_frame_rust(&mut eval, frame);
    let presentation = activate_last_engine_presentation(&mut eval, &display, frame);
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    // GNU -nw in a real PTY: the first step leaves both replacement rows;
    // the second reaches source line 43, with three physical rows crossed.
    let result = eval
        .eval_str(
            r#"(progn (goto-char 201)
        (let ((noninteractive nil))
          (list (vertical-motion 2) (point) (window-start))))"#,
        )
        .expect("offscreen motion");
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "(3 211 1)"
    );
    assert_eq!(
        eval.frame_manager()
            .get(frame)
            .expect("frame")
            .active_presentation(),
        Some(presentation)
    );
    let zero = eval
        .eval_str(
            r#"(progn (goto-char 201)
        (let ((noninteractive nil)) (list (vertical-motion 0) (point))))"#,
        )
        .expect("zero motion at a replacement following a buffer newline");
    assert_eq!(neovm_core::emacs_core::print::print_value(&zero), "(0 201)");
}

#[test]
fn vertical_motion_leaves_a_wrapped_replacement_before_taking_another_step() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert("ABC\n\nDEF\n");
    eval.frame_manager_mut()
        .create_frame("wrapped-display-motion", 400, 240, buffer);
    eval.eval_str(
        "(put-text-property 1 2 'display (make-string (1+ (* 2 (window-body-width))) ?X))",
    )
    .expect("wrapped replacement");
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval
        .eval_str(
            r#"(let ((noninteractive nil))
                 (mapcar (lambda (n)
                           (goto-char 1)
                           (list (vertical-motion n) (point)))
                         '(0 1 2)))"#,
        )
        .expect("motion leaves a wrapped replacement");
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "((0 5) (2 2) (3 5))"
    );
}

#[test]
fn vertical_motion_remeasures_display_rows_after_a_display_property_change() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert("AAA\n\nBBB\n");
    let frame = eval
        .frame_manager_mut()
        .create_frame("display-motion", 400, 240, buffer);
    eval.eval_str("(goto-char 1)").expect("initial point");
    let mut display = LayoutEngine::new_without_font_metrics();
    display.layout_frame_rust(&mut eval, frame);
    let presentation = activate_last_engine_presentation(&mut eval, &display, frame);
    let presented_frame = eval.frame_manager().get(frame).expect("frame");
    let window = presented_frame.selected_window;
    let retained = presented_frame.redisplay_snapshot(window).cloned();

    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval
        .eval_str(
            r#"(progn
                 (put-text-property 1 5 'display "X\n")
                 (let ((noninteractive nil))
                   (list (vertical-motion 2) (point) (window-start))))"#,
        )
        .expect("interactive motion through changed display text");

    // GNU's interactive iterator counts X, the blank line, then BBB.
    // The column-only scanner swallows the display-string newline and lands
    // at 10 instead. Changing point must not publish a speculative viewport.
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "(2 6 1)"
    );
    assert_eq!(
        eval.frame_manager()
            .get(frame)
            .expect("frame")
            .active_presentation(),
        Some(presentation),
        "a motion query must not replace the renderer's presentation"
    );
    let presented_frame = eval.frame_manager().get(frame).expect("frame");
    assert_eq!(
        presented_frame.redisplay_snapshot(window),
        retained.as_ref()
    );
    assert!(!presented_frame.has_prepared_display_presentations());
    // These expectations come from a real GNU -nw session. Binding Lisp's
    // `noninteractive` under GNU --batch does not switch its C motion engine.
    let zero = eval
        .eval_str(
            "(progn (goto-char 1) (let ((noninteractive nil)) (list (vertical-motion 0) (point))))",
        )
        .expect("start of a row occupied by a replacement");
    assert_eq!(neovm_core::emacs_core::print::print_value(&zero), "(0 5)");
    let multi_line = eval
        .eval_str(
            r#"(progn
                 (put-text-property 1 5 'display "X\nY\n")
                 (let ((noninteractive nil))
                   (mapcar (lambda (n)
                             (goto-char 1)
                             (list (vertical-motion n) (point)))
                           '(0 1 2 3 4))))"#,
        )
        .expect("motion across multiple display-string newlines");
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&multi_line),
        "((0 5) (2 5) (3 6) (4 10) (4 10))"
    );
    let backward = eval
        .eval_str(
            r#"(let ((noninteractive nil))
                 (mapcar (lambda (n)
                           (goto-char (point-max))
                           (list (vertical-motion n) (point)))
                         '(-1 -2 -3 -4 -5)))"#,
        )
        .expect("backward motion keeps physical display-row distances");
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&backward),
        "((-1 6) (-2 5) (-3 1) (-4 1) (-4 1))"
    );
    let mixed_row_goals = eval
        .eval_str(
            r#"(progn
                 (put-text-property 1 5 'display "X\nY")
                 (let ((noninteractive nil))
                   (mapcar (lambda (goal)
                             (goto-char 1)
                             (list (vertical-motion goal) (point)))
                           '(1 (0 . 1) (1 . 1) (2 . 1)))))"#,
        )
        .expect("goal column cannot return inside a replacement just left");
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&mixed_row_goals),
        "((1 5) (1 5) (1 5) (1 5))"
    );
    let mixed_row_zero = eval
        .eval_str(
            r#"(let ((noninteractive nil))
                 (mapcar (lambda (goal)
                           (goto-char 5)
                           (list (vertical-motion goal) (point)))
                         '(0 (0 . 0) (1 . 0) (2 . 0))))"#,
        )
        .expect("zero motion at the buffer text following a replacement");
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&mixed_row_zero),
        "((0 5) (0 5) (0 5) (0 5))"
    );
}

#[test]
fn vertical_motion_counts_measured_rows_at_accessible_boundaries() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert("AAA\n\nBBB\n");
    eval.frame_manager_mut()
        .create_frame("display-motion", 400, 240, buffer);
    eval.eval_str(r#"(put-text-property 1 5 'display "X\n")"#)
        .expect("display replacement");
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval
        .eval_str(
            r#"(let ((noninteractive nil))
                 (list
                   (progn (goto-char 1)
                          (list (vertical-motion 4) (point)))
                   (progn (goto-char (point-max))
                          (list (vertical-motion -4) (point)))))"#,
        )
        .expect("motion through accessible boundaries");

    // GNU counts the rendered replacement newline in both directions, even
    // when fewer rows remain than were requested.
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "((3 10) (-3 1))"
    );
    let goal = eval
        .eval_str(
            r#"(progn
                 (remove-text-properties (point-min) (point-max) '(display nil))
                 (goto-char (point-max))
                 (let ((noninteractive nil))
                   (list (vertical-motion '(2 . -4)) (point))))"#,
        )
        .expect("goal column at the accessible beginning");
    assert_eq!(neovm_core::emacs_core::print::print_value(&goal), "(-3 3)");
}

#[test]
fn vertical_motion_does_not_treat_measured_viewport_edges_as_buffer_boundaries() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert(&"line\n".repeat(80));
    let frame = eval
        .frame_manager_mut()
        .create_frame("display-motion", 400, 80, buffer);
    // Start halfway through a buffer much taller than the measured viewport.
    eval.eval_str("(progn (goto-char 201) (set-window-start nil 201 t))")
        .expect("middle viewport");
    let mut display = LayoutEngine::new_without_font_metrics();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    let result = eval
        .eval_str(
            r#"(let ((noninteractive nil))
                 (list (list (vertical-motion -20) (point))
                       (progn (goto-char 201)
                              (list (vertical-motion 20) (point)))
                       (window-start)))"#,
        )
        .expect("motion beyond measured rows");
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "((-20 101) (20 301) 201)"
    );
}

#[test]
fn vertical_motion_preserves_a_labeled_accessible_region_during_measurement() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert("a\nb\nc\nd\ne\n");
    eval.frame_manager_mut()
        .create_frame("display-motion", 400, 240, buffer);
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval
        .eval_str(
            r#"(progn
                 (goto-char 5)
                 (internal--labeled-narrow-to-region 5 7 'motion-test)
                 (let ((noninteractive nil))
                   (list (point-min) (point-max) (vertical-motion 2) (point))))"#,
        )
        .expect("motion within a labeled restriction");
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "(5 7 1 7)"
    );
}

/// A point past the right margin of a truncated line is on that line's row for
/// the scrolling planner too.
///
/// The planner asks the same "which row holds this position" question motion
/// does.  A position it cannot place reads as a point that has left the window:
/// the plan recenters the viewport around it, or -- when the measured rows reach
/// the end of the buffer -- fails with "Scroll origin is outside measured source
/// coverage".  GNU walks the display iterator from the start of the origin's
/// line and backtracks when the walk overshoots a line truncated on the right
/// (src/indent.c:2393-2400, the same walk `window_scroll_pixel_based` uses),
/// which puts such a point on the truncated row.
#[test]
fn scrolling_places_a_point_past_the_right_margin_on_the_truncated_row() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    // A long truncated line early, and enough lines after it that the window can
    // start well below point: the buffer's own end is then inside the rows the
    // measurement reaches, which is what turns the unplaced origin into a
    // failure rather than one more measurement.
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert(&format!(
            "line\n{}\n{}",
            "x".repeat(3000),
            "line\n".repeat(60)
        ));
    let frame = eval
        .frame_manager_mut()
        .create_frame("scroll-truncated-line", 400, 240, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .expect("frame")
        .window_system = Some(Value::symbol("neomacs"));
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval
        .eval_str(
            r#"(let ((noninteractive nil) (truncate-lines t))
                 (set-window-hscroll nil 50)
                 (goto-char 2500)
                 (set-window-start nil 307 t)
                 (scroll-down 1)
                 (list (window-start) (point)))"#,
        )
        .expect("scroll with a point past the right margin of a truncated line");
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "(1 2500)"
    );
}

/// A position past the right margin of a truncated line belongs to that line's
/// row.
///
/// GNU never asks which row holds a position: `Fvertical_motion` reseats at the
/// start of the origin's line, walks forward to the origin, and when that walk
/// overshoots a line truncated on the right (`it.line_wrap == TRUNCATE &&
/// it.current_x >= it.last_visible_x`) backtracks one line, landing back on the
/// truncated row itself (src/indent.c:2393-2400).  Nothing implemented that for
/// rows, so the newline ending a truncated line was in no row at all, and
/// `C-e` -- whose `line-move-1` walks to `(line-end-position)` and then asks for
/// a screen line -- was answered with "Display motion origin is outside measured
/// source coverage" instead of reaching the end of its line.
#[test]
fn vertical_motion_reaches_the_end_of_a_truncated_line() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert(&format!("{}\n", "x".repeat(300)));
    // Narrow enough that the line cannot fit at any plausible character width,
    // so redisplay truncates it -- which is the premise of this case.
    eval.frame_manager_mut()
        .create_frame("display-motion", 160, 240, buffer);
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let result = eval
        .eval_str(
            r#"(let ((noninteractive nil) (truncate-lines t))
                 (list
                   (progn (goto-char (point-min))
                          (list (vertical-motion 1) (point)))
                   (progn (goto-char 301)
                          (list (vertical-motion 0) (point)))
                   (progn (goto-char 301)
                          (list (vertical-motion 1) (point)))))"#,
        )
        .expect("screen-line motion from inside a truncated line");

    // Measured against GNU Emacs 31 on the same buffer: one screen line down from
    // the beginning is the empty line after the newline, zero lines from the
    // newline answers the start of its own screen line, and one line from it
    // reaches that empty line.  Before the row lookup learned the overflow rule,
    // the zero-line probe signalled instead of answering.
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "((1 302) (0 1) (1 302))"
    );
}

#[test]
fn graphical_posn_queries_follow_live_scroll_before_presentation() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    let text: String = (0..400)
        .map(|i| format!("Line {i:03} -- native scrolling diagnostic\n"))
        .collect();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&text);
    let frame = eval
        .frame_manager_mut()
        .create_frame("live-posn", 1000, 700, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    eval.eval_str(
        "(progn (goto-char 881) (set-window-start nil 801 t) (set-window-vscroll nil 12 t))",
    )
    .unwrap();
    let mut display = LayoutEngine::new_without_font_metrics();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let observe = |eval: &mut Context| {
        let value = eval.eval_str(
            "(let ((noninteractive nil)) (list (nth 1 (posn-at-x-y 0 100 (selected-window))) (nth 2 (posn-at-point 881))))",
        ).unwrap();
        neovm_core::emacs_core::print::print_value(&value)
    };
    let old = observe(&mut eval);
    eval.eval_str("(progn (set-window-start nil 721 t) (set-window-vscroll nil 14 t))")
        .unwrap();
    let before_presentation = observe(&mut eval);
    let positions = eval
        .eval_str("(list (window-start) (window-vscroll nil t) (point))")
        .unwrap();
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&positions),
        "(721 14 881)"
    );
    display.layout_frame_rust(&mut eval, frame);
    let after_layout = observe(&mut eval);
    activate_last_engine_presentation(&mut eval, &display, frame);
    let after_presentation = observe(&mut eval);
    assert_ne!(old, after_presentation, "the viewport really moved");
    assert_eq!(
        after_layout, after_presentation,
        "completed redisplay rows must answer before renderer activation"
    );
    assert_eq!(
        before_presentation, after_presentation,
        "Lisp coordinate queries must follow live scrolling before renderer acknowledgement"
    );
}

#[test]
fn identical_geometry_queries_reuse_rows_and_mutations_force_a_new_walk() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;
    for scope in [
        WindowLayoutQueryScope::Viewport,
        WindowLayoutQueryScope::Position {
            target: LispCharPos1::new(50),
        },
        WindowLayoutQueryScope::Rows {
            start: LispCharPos1::ONE,
            count: NonZeroUsize::new(8).unwrap(),
        },
    ] {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let buffer = eval.buffer_manager().current_buffer().unwrap().id();
        eval.buffer_manager_mut()
            .get_mut(buffer)
            .unwrap()
            .insert(&"ordinary row\n".repeat(100));
        let frame = eval
            .frame_manager_mut()
            .create_frame("query-cache", 400, 160, buffer);
        eval.frame_manager_mut()
            .get_mut(frame)
            .unwrap()
            .window_system = Some(Value::symbol("neomacs"));
        let window = eval.frame_manager().get(frame).unwrap().selected_window;
        let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
        let initial = query
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        probe::reset();
        let repeated = query
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert_eq!(initial.end(), repeated.end());
        assert_eq!(
            probe::max_depth(),
            0,
            "identical query walked the body again: {scope:?}"
        );
        for change in [
            "(put-text-property 1 8 'face '(:height 175))",
            r#"(overlay-put (make-overlay 1 20) 'display "replacement")"#,
            "(goto-char 20)",
            "(set-window-vscroll nil 3 t)",
            "(setq tab-width 3)",
            "(narrow-to-region 1 100)",
            "(progn (overlay-put (make-overlay 30 40) 'category 'query-face-category) (put 'query-face-category 'face '(:height 125)))",
            "(put 'query-face-category 'face '(:height 200))",
            r#"(progn (setq query-replacement (copy-sequence "a")) (put-text-property 50 51 'display query-replacement))"#,
            "(aset query-replacement 0 9)",
            "(progn (setq query-face (list :height 100)) (put-text-property 50 51 'face query-face))",
            "(setcar (cdr query-face) 200)",
        ] {
            eval.eval_str(change).unwrap();
            probe::reset();
            let actual = query
                .query_window_layout(&mut eval, frame, window, scope)
                .unwrap();
            if matches!(scope, WindowLayoutQueryScope::Rows { .. })
                && change == "(set-window-vscroll nil 3 t)"
            {
                assert_eq!(
                    probe::max_depth(),
                    0,
                    "absolute rows moved with the viewport"
                );
            } else if !(matches!(scope, WindowLayoutQueryScope::Position { .. })
                && change == "(set-window-vscroll nil 3 t)")
            {
                assert!(
                    probe::max_depth() > 0,
                    "mutation reused stale rows: {change}"
                );
            }
            let mut fresh = WindowLayoutQueryEngine::new_without_font_metrics();
            let expected = fresh
                .query_window_layout(&mut eval, frame, window, scope)
                .unwrap();
            assert_eq!(actual.end(), expected.end(), "{change}");
            let actual = actual.into_geometry().unwrap();
            let expected = expected.into_geometry().unwrap();
            assert_eq!(actual.rows, expected.rows, "{change}");
            assert_eq!(
                actual.iter_points().collect::<Vec<_>>(),
                expected.iter_points().collect::<Vec<_>>(),
                "{change}"
            );
        }
    }
}

#[test]
fn geometry_queries_reevaluate_conditional_display_without_source_edits() {
    use neovm_core::window::WindowLayoutQueryScope;
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert("ordinary row\nnext row\n");
    let frame = eval
        .frame_manager_mut()
        .create_frame("query-conditions", 400, 160, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str(r#"(progn (setq query-condition t query-calls 0) (put-text-property 1 2 'display '(when (progn (setq query-calls (1+ query-calls)) query-condition) . "REPLACED")))"#).unwrap();
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    query
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .unwrap();
    let before = eval.eval_str("query-calls").unwrap().as_fixnum().unwrap();
    eval.eval_str("(setq query-condition nil)").unwrap();
    let actual = query
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .unwrap()
        .into_geometry()
        .unwrap();
    let after = eval.eval_str("query-calls").unwrap().as_fixnum().unwrap();
    assert!(
        after > before,
        "query cache skipped Lisp display conditions"
    );
    let mut fresh = WindowLayoutQueryEngine::new_without_font_metrics();
    let expected = fresh
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .unwrap()
        .into_geometry()
        .unwrap();
    assert_eq!(actual.rows, expected.rows);
    assert_eq!(
        actual.iter_points().collect::<Vec<_>>(),
        expected.iter_points().collect::<Vec<_>>()
    );
}

#[test]
fn pixel_only_queries_reuse_complete_row_geometry() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&"ordinary row\n".repeat(100));
    let frame = eval
        .frame_manager_mut()
        .create_frame("query-pixel-placement", 400, 170, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str("(setq mode-line-format nil header-line-format nil tab-line-format nil) (goto-char 30) (set-window-vscroll nil 2 t t)").unwrap();
    let mut query = LayoutEngine::new_without_font_metrics();
    query
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .unwrap();
    eval.eval_str("(set-window-vscroll nil 3 t t)").unwrap();
    probe::reset();
    let actual = query
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .unwrap();
    let walks = probe::max_depth();
    let mut fresh = WindowLayoutQueryEngine::new_without_font_metrics();
    let expected = fresh
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .unwrap();
    assert_eq!(actual.end(), expected.end());
    assert_eq!(actual.geometry(), expected.geometry());
    assert_eq!(walks, 0, "pixel placement rewalked unchanged complete rows");
}

#[test]
fn pixel_query_placement_matches_fresh_wrapped_and_decorated_rows() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    for decoration in [
        "nil",
        "(put-text-property 1 121 'face '(:height 1.5))",
        r#"(progn (put-text-property 1 121 'line-height 1.3)
            (put-text-property 31 35 'display '(raise 0.2))
            (let ((o (make-overlay 90 110)))
              (overlay-put o 'before-string "prefix")
              (overlay-put o 'after-string "suffix")
              (overlay-put o 'face '(:height 1.2))))"#,
    ] {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let buffer = eval.buffer_manager().current_buffer().unwrap().id();
        eval.buffer_manager_mut()
            .get_mut(buffer)
            .unwrap()
            .insert(&format!("{}\n", "abc def ghi ".repeat(20)).repeat(30));
        let frame =
            eval.frame_manager_mut()
                .create_frame("query-pixel-differential", 180, 200, buffer);
        eval.frame_manager_mut()
            .get_mut(frame)
            .unwrap()
            .window_system = Some(Value::symbol("neomacs"));
        let window = eval.frame_manager().get(frame).unwrap().selected_window;
        eval.eval_str("(setq mode-line-format nil header-line-format nil tab-line-format nil word-wrap t) (goto-char 55)").unwrap();
        eval.eval_str(decoration).unwrap();
        let mut query = LayoutEngine::new_without_font_metrics();
        let mut reused = 0;
        for pixels in (0..32).chain((0..32).rev()) {
            eval.eval_str(&format!("(set-window-vscroll nil {pixels} t t)"))
                .unwrap();
            probe::reset();
            let actual = query
                .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
                .unwrap();
            reused += usize::from(probe::max_depth() == 0);
            let mut fresh = WindowLayoutQueryEngine::new_without_font_metrics();
            let expected = fresh
                .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
                .unwrap();
            assert_eq!(actual.end(), expected.end(), "{decoration} pixels={pixels}");
            assert_eq!(
                actual.geometry(),
                expected.geometry(),
                "{decoration} pixels={pixels}"
            );
        }
        assert!(
            reused > 4,
            "no pixel placement reuse: {decoration}, reused={reused}"
        );
    }
}

#[test]
fn ordinary_query_reuse_ignores_unread_lisp_collection_writes() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&"row\n".repeat(100));
    let frame = eval
        .frame_manager_mut()
        .create_frame("query-collections", 400, 170, buffer);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str("(setq unrelated-scroll-state (vector 0 (list 1 2)))")
        .unwrap();
    let mut engine = LayoutEngine::new_without_font_metrics();
    let initial = engine
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .unwrap();
    eval.eval_str("(aset unrelated-scroll-state 0 1) (setcar (aref unrelated-scroll-state 1) 3)")
        .unwrap();
    probe::reset();
    let actual = engine
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .unwrap();
    assert_eq!(initial.geometry(), actual.geometry());
    assert_eq!(
        probe::max_depth(),
        0,
        "unread collection writes forced another row walk"
    );
}

#[test]
fn ordinary_query_reuse_ignores_unrelated_buffer_local_value_writes() {
    query_reuse_after_unrelated_local_write(false);
}

#[test]
fn ordinary_query_reuse_ignores_local_writes_after_hook_cache_invalidation() {
    query_reuse_after_unrelated_local_write(true);
}

fn query_reuse_after_unrelated_local_write(invalidate_hook_cache: bool) {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let buf = eval.buffer_manager_mut().get_mut(buffer).unwrap();
    buf.insert(&"row\n".repeat(100));
    buf.set_buffer_local("deactivate-mark", Value::NIL);
    // The runtime's index is already warm during native input. Its cold
    // construction can conservatively observe the whole binding list once.
    assert_eq!(buf.buffer_local_value("deactivate-mark"), Some(Value::NIL));
    let frame = eval
        .frame_manager_mut()
        .create_frame("query-local-dependencies", 400, 170, buffer);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    let mut engine = LayoutEngine::new_without_font_metrics();
    // Native scrolling starts after an ordinary redisplay has resolved the
    // current buffer's localized hook cells and variable index.
    engine.layout_frame_rust(&mut eval, frame);
    if invalidate_hook_cache {
        // Timer callbacks commonly create temporary buffers and locals.
        // This invalidates the runtime's global localized-binding epoch.
        let observer = eval.buffer_manager_mut().create_buffer("observer");
        eval.buffer_manager_mut()
            .get_mut(observer)
            .unwrap()
            .set_buffer_local("observer-local", Value::T);
    }
    let initial = engine
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .unwrap();
    for value in [Value::T, Value::NIL] {
        eval.buffer_manager_mut()
            .get_mut(buffer)
            .unwrap()
            .set_buffer_local("deactivate-mark", value);
        probe::reset();
        let actual = engine
            .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
            .unwrap();
        assert_eq!(initial.geometry(), actual.geometry());
        assert_eq!(
            probe::max_depth(),
            0,
            "unrelated local binding forced another row walk"
        );
    }
}

#[test]
fn bounded_gui_rows_reuse_published_layout_after_point_motion() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;

    let line = "ordinary row\n";
    let (mut eval, frame, window) = position_query_fixture(&line.repeat(80), 400, 240);
    eval.eval_str(
        r#"(set (make-local-variable 'display-line-numbers) nil)
           (put-text-property 30 35 'display "XY")
           (goto-char 2)"#,
    )
    .unwrap();
    let mut engine = LayoutEngine::new_without_font_metrics();
    engine.layout_frame_rust(&mut eval, frame);
    engine.layout_frame_rust(&mut eval, frame);
    eval.eval_str("(set-window-point nil 3)").unwrap();

    let scope = WindowLayoutQueryScope::Rows {
        start: LispCharPos1::from_one_based_usize(2 * line.len() + 1),
        count: NonZeroUsize::new(3).unwrap(),
    };
    probe::reset();
    let actual = engine
        .query_window_layout(&mut eval, frame, window, scope)
        .unwrap();
    let walks = probe::attempts();
    let expected = WindowLayoutQueryEngine::new_without_font_metrics()
        .query_window_layout(&mut eval, frame, window, scope)
        .unwrap();
    assert_eq!(actual.end(), expected.end());
    let actual = actual.into_geometry().unwrap();
    let expected = expected.into_geometry().unwrap();
    assert_eq!(actual.rows, expected.rows);
    assert_eq!(actual.body_rows, expected.body_rows);
    assert_eq!(actual.regions, expected.regions);
    assert_ne!(expected.display_strings, Default::default());
    assert_eq!(actual.display_strings, expected.display_strings);
    let actual_inputs = &actual.layout_freshness.as_ref().unwrap().window;
    let expected_inputs = &expected.layout_freshness.as_ref().unwrap().window;
    assert_eq!(actual_inputs.window_start, expected_inputs.window_start);
    assert_eq!(
        actual.iter_points().collect::<Vec<_>>(),
        expected.iter_points().collect::<Vec<_>>()
    );
    assert_eq!(walks, 0, "published rows should not require a second walk");
}

#[test]
fn bounded_gui_pixel_geometry_scopes_match_the_canonical_walk() {
    use neovm_core::window::{SnapshotContentKind, WindowLayoutQueryScope};
    use std::num::NonZeroUsize;

    let line = "ordinary row\n";
    let start = LispCharPos1::from_one_based_usize(2 * line.len() + 1);
    let height = NonZeroUsize::new(64).unwrap();
    for scope in [
        WindowLayoutQueryScope::PixelsGeometry { start, height },
        WindowLayoutQueryScope::PixelsGeometryUntil {
            start,
            height,
            stop_after: start,
        },
    ] {
        // Give each scope a published viewport and an empty query cache.
        let (mut eval, frame, window) = position_query_fixture(&line.repeat(80), 400, 240);
        eval.eval_str("(set-window-point nil 2)").unwrap();
        let mut engine = LayoutEngine::new_without_font_metrics();
        engine.layout_frame_rust(&mut eval, frame);
        engine.layout_frame_rust(&mut eval, frame);
        eval.eval_str("(set-window-point nil 3)").unwrap();

        let actual = engine
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        let expected = WindowLayoutQueryEngine::new_without_font_metrics()
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();

        assert_eq!(actual.end(), expected.end(), "{scope:?}");
        let actual = actual.into_geometry().unwrap();
        let expected = expected.into_geometry().unwrap();
        assert_eq!(
            actual.content_kind,
            SnapshotContentKind::GUI_ROW_GEOMETRY_ONLY
        );
        assert_eq!(actual.point_count(), 0);
        assert_eq!(actual.rows, expected.rows, "{scope:?}");
        assert_eq!(actual.body_rows, expected.body_rows, "{scope:?}");
        assert_eq!(actual.regions, expected.regions, "{scope:?}");
        if matches!(scope, WindowLayoutQueryScope::PixelsGeometryUntil { .. }) {
            assert_eq!(actual.rows.len(), 1, "stop at the starting row");
        } else {
            assert!(actual.rows.len() > 1, "the pixel extent covers more rows");
        }
    }
}

#[test]
fn bounded_gui_rows_match_the_canonical_walk_across_display_variable_let_transitions() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;

    let line = "ordinary row\n";
    let (mut eval, frame, window) = position_query_fixture(&line.repeat(80), 400, 240);
    eval.eval_str("(setq truncate-lines nil) (set-window-point nil 2)")
        .unwrap();
    let mut engine = LayoutEngine::new_without_font_metrics();
    engine.layout_frame_rust(&mut eval, frame);
    engine.layout_frame_rust(&mut eval, frame);
    eval.eval_str("(set-window-point nil 3)").unwrap();
    let scope = WindowLayoutQueryScope::Rows {
        start: LispCharPos1::from_one_based_usize(2 * line.len() + 1),
        count: NonZeroUsize::new(3).unwrap(),
    };
    probe::reset();
    engine
        .query_window_layout(&mut eval, frame, window, scope)
        .unwrap();
    assert_eq!(probe::attempts(), 0, "the published rows start eligible");

    let depth = eval.specpdl().len();
    eval.specbind_resolved(
        neovm_core::emacs_core::intern::intern("truncate-lines"),
        Value::T,
    )
    .unwrap();
    for binding in ["active", "unwound"] {
        if binding == "unwound" {
            eval.unbind_to(depth);
        }
        probe::reset();
        let actual = engine
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        // Unwinding can restore the fingerprint of the published rows.
        if binding == "active" {
            assert!(
                probe::attempts() > 0,
                "the active let must reject published rows"
            );
        }
        let expected = WindowLayoutQueryEngine::new_without_font_metrics()
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert_eq!(actual.end(), expected.end());
        let actual = actual.into_geometry().unwrap();
        let expected = expected.into_geometry().unwrap();
        assert_eq!(actual.rows, expected.rows);
        assert_eq!(actual.body_rows, expected.body_rows);
        assert_eq!(actual.regions, expected.regions);
        assert_eq!(
            actual.layout_freshness.as_ref().unwrap().display_vars,
            expected.layout_freshness.as_ref().unwrap().display_vars,
            "{binding} let must report the live display-variable fingerprint"
        );
    }
}

#[test]
fn bounded_gui_rows_walk_when_top_chrome_changes_the_row_origin() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;

    let line = "ordinary row\n";
    let (mut eval, frame, window) = position_query_fixture(&line.repeat(80), 400, 350);
    eval.eval_str(
        "(setq header-line-format
                 '(:eval (propertize \"header\" 'face
                                     (list :height (if (= (point) 2) 1.0 3.0)))))
          (set-window-point nil 2)",
    )
    .unwrap();
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame);
    engine.layout_frame_rust(&mut eval, frame);
    let accepted_header_height = eval
        .frame_manager()
        .get(frame)
        .unwrap()
        .redisplay_snapshot(window)
        .unwrap()
        .header_line_height;
    assert!(accepted_header_height > 0);
    eval.eval_str("(set-window-point nil 3)").unwrap();
    let scope = WindowLayoutQueryScope::Rows {
        start: LispCharPos1::from_one_based_usize(2 * line.len() + 1),
        count: NonZeroUsize::new(3).unwrap(),
    };
    probe::reset();
    crate::display_status_line::reset_mode_line_eval_count();
    let actual = engine
        .query_window_layout(&mut eval, frame, window, scope)
        .unwrap();
    assert!(
        probe::attempts() > 0,
        "top chrome needs the canonical Rows origin"
    );
    assert_eq!(crate::display_status_line::header_line_eval_count(), 0);
    let mut fresh = WindowLayoutQueryEngine::for_test_catalog();
    probe::reset();
    let expected = fresh
        .query_window_layout(&mut eval, frame, window, scope)
        .unwrap();
    assert!(probe::attempts() > 0);
    assert_eq!(crate::display_status_line::header_line_eval_count(), 0);
    assert_eq!(actual.end(), expected.end());
    let actual = actual.into_geometry().unwrap();
    let expected = expected.into_geometry().unwrap();
    assert_eq!(actual.rows, expected.rows);
    assert_eq!(actual.body_rows, expected.body_rows);
    assert_eq!(actual.regions, expected.regions);
    let position = fresh
        .query_window_layout(
            &mut eval,
            frame,
            window,
            WindowLayoutQueryScope::Position {
                target: LispCharPos1::new(3),
            },
        )
        .unwrap()
        .into_geometry()
        .unwrap();
    assert!(position.header_line_height > accepted_header_height);
}

#[test]
fn bounded_gui_rows_remeasure_explicit_string_cursor() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;

    let line = "ordinary row\n";
    for published_point in [32, 2] {
        let (mut eval, frame, window) = position_query_fixture(&line.repeat(80), 400, 240);
        eval.eval_str(&format!(
            r#"(set (make-local-variable 'display-line-numbers) nil)
               (put-text-property 30 35 'display (concat "X" (propertize "Y" 'cursor 4)))
               (set-window-point nil {published_point})"#
        ))
        .unwrap();
        let mut engine = LayoutEngine::new_without_font_metrics();
        engine.layout_frame_rust(&mut eval, frame);
        engine.layout_frame_rust(&mut eval, frame);
        eval.eval_str("(set-window-point nil 32)").unwrap();

        let scope = WindowLayoutQueryScope::Rows {
            start: LispCharPos1::from_one_based_usize(2 * line.len() + 1),
            count: NonZeroUsize::new(3).unwrap(),
        };
        probe::reset();
        let actual = engine
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        let walks = probe::attempts();
        let expected = WindowLayoutQueryEngine::new_without_font_metrics()
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert_eq!(actual.end(), expected.end());
        let actual = actual.into_geometry().unwrap();
        let expected = expected.into_geometry().unwrap();
        assert!(expected.logical_cursor.is_some());
        assert_eq!(
            actual.logical_cursor, expected.logical_cursor,
            "bounded query lost the explicit string cursor at point 32 (published at {published_point})"
        );
        assert!(
            walks > 0,
            "explicit string cursor should require a fresh walk"
        );
    }
}

#[test]
fn bounded_gui_rows_walk_when_published_coverage_or_inputs_change() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;

    let line = "ordinary row\n";
    for (before, after, count) in [
        ("nil", "(set-window-point nil 3)", 30),
        ("nil", "(narrow-to-region 2 120)", 3),
        (
            r#"(progn (setq use-special-row t)
                       (put-text-property 27 28 'display
                          '(when use-special-row . "replacement")))"#,
            "(setq use-special-row nil)",
            3,
        ),
        (
            "(set (make-local-variable 'display-line-numbers) 'relative)",
            "(set-window-point nil 16)",
            3,
        ),
        (
            "(setq fontification-functions
                   (list (lambda (start)
                           (put-text-property start (point-max) 'fontified t))))",
            "(remove-text-properties 25 70 '(fontified nil))",
            3,
        ),
        ("nil", "(goto-char 32) (insert \"edit\")", 3),
        (
            "(setq face-overlay (make-overlay 30 35)) (overlay-put face-overlay 'face 'bold)",
            "(overlay-put face-overlay 'face 'italic)",
            3,
        ),
        ("nil", "(set-window-hscroll nil 2)", 3),
        (
            "(compose-region-internal 30 34 [?X])",
            "(set-window-point nil 32)",
            3,
        ),
        (
            "(compose-region-internal 30 34 [?X]) (set-window-point nil 32)",
            "(set-window-point nil 3)",
            3,
        ),
        (
            "(set (make-local-variable 'line-prefix) \"| \")",
            "(set-window-point nil 3)",
            3,
        ),
        (
            "(set (make-local-variable 'wrap-prefix) \"| \")",
            "(set-window-point nil 3)",
            3,
        ),
    ] {
        let (mut eval, frame, window) = position_query_fixture(&line.repeat(80), 400, 240);
        eval.eval_str("(set (make-local-variable 'display-line-numbers) nil) (goto-char 2)")
            .unwrap();
        eval.eval_str(before).unwrap();
        let mut engine = LayoutEngine::new_without_font_metrics();
        engine.layout_frame_rust(&mut eval, frame);
        engine.layout_frame_rust(&mut eval, frame);
        eval.eval_str(after).unwrap();
        let scope = WindowLayoutQueryScope::Rows {
            start: LispCharPos1::from_one_based_usize(2 * line.len() + 1),
            count: NonZeroUsize::new(count).unwrap(),
        };
        probe::reset();
        let actual = engine
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert!(probe::attempts() > 0, "{before} then {after}");
        let expected = WindowLayoutQueryEngine::new_without_font_metrics()
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert_eq!(actual.end(), expected.end());
        let actual = actual.into_geometry().unwrap();
        let expected = expected.into_geometry().unwrap();
        assert_eq!(actual.rows, expected.rows, "{before} then {after}");
        assert_eq!(
            actual.iter_points().collect::<Vec<_>>(),
            expected.iter_points().collect::<Vec<_>>(),
            "{before} then {after}"
        );
    }
}

#[test]
fn bounded_gui_rows_walk_at_unproven_source_boundaries() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;

    let wrapped_line = "x".repeat(160);
    let text = format!("{wrapped_line}\n{}", "ordinary row\n".repeat(80));
    for row_index in [0, 1] {
        let (mut eval, frame, window) = position_query_fixture(&text, 400, 240);
        eval.eval_str(
            "(set (make-local-variable 'display-line-numbers) nil) (set-window-point nil 2)",
        )
        .unwrap();
        let mut engine = LayoutEngine::new_without_font_metrics();
        engine.layout_frame_rust(&mut eval, frame);
        engine.layout_frame_rust(&mut eval, frame);
        let start = eval
            .frame_manager()
            .get(frame)
            .unwrap()
            .redisplay_snapshot(window)
            .unwrap()
            .rows[row_index]
            .start_buffer_pos
            .unwrap();
        if row_index == 0 {
            assert_eq!(start, LispCharPos1::ONE);
        } else {
            assert!((2..=wrapped_line.len() as i64).contains(&start.as_i64()));
        }
        eval.eval_str("(set-window-point nil 3)").unwrap();
        let scope = WindowLayoutQueryScope::Rows {
            start,
            count: NonZeroUsize::new(3).unwrap(),
        };
        probe::reset();
        let actual = engine
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert!(probe::attempts() > 0, "reused from visible row {row_index}");
        let expected = WindowLayoutQueryEngine::new_without_font_metrics()
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap();
        assert_eq!(actual.end(), expected.end());
        assert_eq!(
            actual.geometry().unwrap().rows,
            expected.geometry().unwrap().rows
        );
    }
}

#[test]
fn bounded_gui_rows_preserve_lisp_vertical_motion() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    use std::{cell::RefCell, rc::Rc};

    let (mut eval, frame, _) = position_query_fixture(&"ordinary row\n".repeat(80), 400, 240);
    // A static composition far below the viewport (row 70; GNU's answer is
    // unchanged by it) makes the redisplay-snapshot motion layer refuse to
    // reuse the viewport across a bare point move
    // (`point_move_affects_body_geometry`, neovm-display
    // `window/display.rs`), so both motions below fall through to the
    // layout query. The published-slice path still serves the forward
    // `Rows` query: it declines only when the point move enters or leaves
    // that composition (`point_breaks_static_composition`).
    eval.eval_str(
        "(set (make-local-variable 'display-line-numbers) nil)
         (compose-region-internal 900 904 [?X])
         (goto-char 2)",
    )
    .unwrap();
    let mut engine = LayoutEngine::new_without_font_metrics();
    engine.layout_frame_rust(&mut eval, frame);
    engine.layout_frame_rust(&mut eval, frame);
    let requests = Rc::new(RefCell::new(Vec::new()));
    let observed = requests.clone();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        let before = probe::attempts();
        let result = engine.query_window_layout(eval, frame, window, scope);
        observed
            .borrow_mut()
            .push((scope, probe::attempts() - before));
        match result {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .unwrap();
    probe::reset();
    let result = eval
        .eval_str(
            "(let ((noninteractive nil))
               (set-window-point nil 31)
               (list (vertical-motion (cons 4 1)) (point)
                     (vertical-motion (cons 4 -1)) (point)))",
        )
        .unwrap();
    assert_eq!(
        neovm_core::emacs_core::print::print_value(&result),
        "(1 44 -1 31)"
    );
    let requests = requests.borrow();
    assert!(
        requests.iter().any(
            |(scope, walks)| matches!(scope, WindowLayoutQueryScope::Rows { .. }) && *walks == 0
        ),
        "forward motion must reuse a bounded published slice: {requests:?}"
    );
    assert!(
        requests.iter().any(|(scope, walks)| matches!(
            scope,
            WindowLayoutQueryScope::RowsUntil { .. }
        ) && *walks == 1),
        "backward motion must use the canonical RowsUntil walk: {requests:?}"
    );
    assert_eq!(
        probe::attempts(),
        1,
        "only the RowsUntil query needs a walk"
    );
}

#[test]
fn repeated_query_points_keep_bounded_independent_observations() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    for decoration in [
        "nil",
        r#"(progn (put-text-property 1 121 'face '(:height 1.5))
            (put-text-property 31 35 'display '(raise 0.2))
            (let ((o (make-overlay 90 110)))
              (overlay-put o 'before-string "prefix")
              (overlay-put o 'after-string "suffix")
              (overlay-put o 'face '(:height 1.2))))"#,
    ] {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let buffer = eval.buffer_manager().current_buffer().unwrap().id();
        eval.buffer_manager_mut()
            .get_mut(buffer)
            .unwrap()
            .insert(&format!("{}\n", "abc def ghi ".repeat(20)).repeat(30));
        let frame =
            eval.frame_manager_mut()
                .create_frame("query-alternating-points", 180, 200, buffer);
        eval.frame_manager_mut()
            .get_mut(frame)
            .unwrap()
            .window_system = Some(Value::symbol("neomacs"));
        let window = eval.frame_manager().get(frame).unwrap().selected_window;
        eval.eval_str(
            "(setq mode-line-format nil header-line-format nil tab-line-format nil word-wrap t)",
        )
        .unwrap();
        eval.eval_str(decoration).unwrap();
        let mut engine = LayoutEngine::new_without_font_metrics();
        for (step, point) in [30, 55, 30, 55, 30].into_iter().enumerate() {
            eval.eval_str(&format!("(goto-char {point})")).unwrap();
            probe::reset();
            let actual = engine
                .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
                .unwrap();
            let walks = probe::max_depth();
            let mut fresh = WindowLayoutQueryEngine::new_without_font_metrics();
            let expected = fresh
                .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
                .unwrap();
            assert_eq!(actual.end(), expected.end());
            assert_eq!(actual.geometry(), expected.geometry());
            if step >= 2 {
                assert_eq!(
                    walks, 0,
                    "returning to point {point} evicted an unchanged observation: {decoration}"
                );
            }
        }
    }
}

#[test]
fn backward_page_does_not_treat_bounded_wrapped_rows_as_covering_the_origin() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&format!("{}\n", "x".repeat(200)).repeat(120));
    let frame = eval
        .frame_manager_mut()
        .create_frame("bounded-page", 160, 160, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    let start = 201 * 90 + 1;
    eval.eval_str(&format!("(setq mode-line-format nil auto-window-vscroll nil scroll-preserve-screen-position nil) (put-text-property 1 200 'face '(:height 2.0)) (goto-char {start}) (set-window-start nil {start} t)")).unwrap();
    let measured = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = measured.clone();
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => {
                observed
                    .borrow_mut()
                    .push(query.geometry().map_or(0, |snapshot| snapshot.rows.len()));
                WindowLayoutQueryOutcome::Ready(query)
            }
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    let actual = eval
        .eval_str("(let ((noninteractive nil)) (scroll-down) (window-start))")
        .unwrap()
        .as_fixnum()
        .unwrap();
    assert!(
        actual < start && actual > start - 201 * 3,
        "one wrapped screen page must stay near its origin: {start} -> {actual}"
    );
    assert!(
        measured.borrow().iter().sum::<usize>() < 128,
        "a nearby page should not measure dozens of physical lines: {:?}",
        measured.borrow()
    );
}

#[test]
fn bounded_truncated_rows_publish_only_their_consumed_line_tail() {
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    for newline in [false, true] {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let buffer = eval.buffer_manager().current_buffer().unwrap().id();
        let text = format!(
            "{}{}",
            "x".repeat(300),
            if newline { "\nlater\n" } else { "" }
        );
        eval.buffer_manager_mut()
            .get_mut(buffer)
            .unwrap()
            .insert(&text);
        let frame = eval
            .frame_manager_mut()
            .create_frame("truncated-tail", 160, 160, buffer);
        let window = eval.frame_manager().get(frame).unwrap().selected_window;
        eval.eval_str("(setq truncate-lines t mode-line-format nil) (goto-char 1)")
            .unwrap();
        let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
        let result = query
            .query_window_layout(
                &mut eval,
                frame,
                window,
                WindowLayoutQueryScope::Rows {
                    start: LispCharPos1::ONE,
                    count: std::num::NonZeroUsize::new(1).unwrap(),
                },
            )
            .unwrap();
        let row = result
            .geometry()
            .unwrap()
            .rows
            .iter()
            .find(|row| row.start_buffer_pos.is_some())
            .unwrap();
        assert_eq!(
            row.truncated_end_buffer_pos,
            Some(LispCharPos1::new(301)),
            "newline={newline}"
        );
    }
}

#[test]
fn absolute_row_queries_survive_viewport_placement_but_not_source_changes() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&"short row\n".repeat(100));
    let frame = eval
        .frame_manager_mut()
        .create_frame("absolute-query", 400, 160, buffer);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str("(goto-char 51) (setq mode-line-format nil)")
        .unwrap();
    let scope = WindowLayoutQueryScope::Rows {
        start: LispCharPos1::ONE,
        count: std::num::NonZeroUsize::new(8).unwrap(),
    };
    let mut engine = LayoutEngine::new_without_font_metrics();
    engine
        .query_window_layout(&mut eval, frame, window, scope)
        .unwrap();
    eval.eval_str("(set-window-start nil 41 t) (set-window-vscroll nil 3 t)")
        .unwrap();
    probe::reset();
    let actual = engine
        .query_window_layout(&mut eval, frame, window, scope)
        .unwrap();
    assert_eq!(
        probe::max_depth(),
        0,
        "absolute rows do not depend on live viewport placement"
    );
    let mut fresh = WindowLayoutQueryEngine::new_without_font_metrics();
    let expected = fresh
        .query_window_layout(&mut eval, frame, window, scope)
        .unwrap();
    assert_eq!(actual.geometry(), expected.geometry());
    eval.eval_str("(put-text-property 1 5 'display \"changed\")")
        .unwrap();
    probe::reset();
    engine
        .query_window_layout(&mut eval, frame, window, scope)
        .unwrap();
    assert!(probe::max_depth() > 0);
}

#[test]
fn page_viewports_measure_their_pixel_extent_in_one_walk() {
    use std::{cell::Cell, rc::Rc};
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&"ordinary row\n".repeat(100));
    let frame = eval
        .frame_manager_mut()
        .create_frame("page-pixel-budget", 400, 160, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    eval.eval_str("(setq mode-line-format nil header-line-format nil tab-line-format nil) (goto-char 1) (set-window-start nil 1 t)").unwrap();
    let calls = Rc::new(Cell::new(0));
    let observed = calls.clone();
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        observed.set(observed.get() + 1);
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    eval.eval_str("(let ((noninteractive nil)) (scroll-up))")
        .unwrap();
    assert!(
        eval.eval_str("(window-start)")
            .unwrap()
            .as_fixnum()
            .unwrap()
            > 1
    );
    assert!(
        calls.get() <= 2,
        "page plan remeasured covered pixels: {}",
        calls.get()
    );
}

#[test]
fn raw_byte_display_replacement_covers_its_cookie_and_finishes_paging() {
    use neovm_core::window::WindowLayoutQueryScope;
    let (mut eval, frame, window) = position_query_fixture("", 400, 400);
    // Like Info's broken-image fallback: both the hidden cookie and its
    // display string contain raw bytes, so displaying the cookie as ordinary
    // UTF-8 cannot conceal a failure to accept the replacement.
    eval.eval_str(
        r#"(insert "before\n")
           (let ((start (point)))
             (insert (string 0) (unibyte-string 255) "cookie")
             (put-text-property
              start (point) 'display
              (propertize (concat "[broken image:" (unibyte-string 255) "]")
                          'fontified nil)))
           (insert "\nafter\n")
           (goto-char 1) (set-window-start nil 1 t)"#,
    )
    .unwrap();
    let end = LispCharPos1::new(eval.eval_str("(point-max)").unwrap().as_fixnum().unwrap());
    let mut query = crate::font::metrics::test_catalog::query_engine();
    let viewport = query
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .unwrap();
    assert_eq!(viewport.end(), end, "replacement stopped source coverage");
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        // A regression must fail before the paging measurer can allocate
        // geometrically larger glyph matrices for this three-row buffer.
        if let WindowLayoutQueryScope::Pixels { height, .. } = scope {
            assert!(height.get() <= 800, "paging did not reach the source end");
        }
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .unwrap();
    assert_eq!(
        eval.eval_str(
            "(condition-case nil (let ((noninteractive nil)) (scroll-up)) (end-of-buffer 'at-end))"
        )
        .unwrap(),
        Value::symbol("at-end"),
    );
    assert_eq!(
        eval.eval_str("(list (window-start) (point) (window-vscroll nil t))")
            .unwrap(),
        Value::list(vec![Value::fixnum(1), Value::fixnum(1), Value::fixnum(0)])
    );
}

#[test]
fn pixel_extent_queries_match_complete_rows_with_mixed_heights_and_overlays() {
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&"mixed\twords wrap around the edge\n".repeat(100));
    let frame = eval
        .frame_manager_mut()
        .create_frame("pixel-extent-parity", 160, 160, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str("(put-text-property 1 6 'face '(:height 250)) (put-text-property 20 80 'face '(:height 75)) (overlay-put (make-overlay 80 100) 'before-string (propertize \"inserted\" 'face '(:height 175)))").unwrap();
    for start in [1, 4, 33] {
        for height in [1, 17, 80, 350] {
            let start = LispCharPos1::from_one_based_usize(start);
            let mut query = crate::font::metrics::test_catalog::query_engine();
            let pixels = query
                .query_window_layout(
                    &mut eval,
                    frame,
                    window,
                    WindowLayoutQueryScope::Pixels {
                        start,
                        height: NonZeroUsize::new(height).unwrap(),
                    },
                )
                .unwrap()
                .into_geometry()
                .unwrap();
            let mut fresh = crate::font::metrics::test_catalog::query_engine();
            let rows = fresh
                .query_window_layout(
                    &mut eval,
                    frame,
                    window,
                    WindowLayoutQueryScope::Rows {
                        start,
                        count: NonZeroUsize::new(128).unwrap(),
                    },
                )
                .unwrap()
                .into_geometry()
                .unwrap();
            let bottom = rows.rows[0].y + height as i64;
            let expected: Vec<_> = rows
                .rows
                .iter()
                .filter(|row| row.y < bottom)
                .cloned()
                .collect();
            assert_eq!(pixels.rows, expected, "start={start:?}, height={height}");
            let last = pixels.rows.last().unwrap().row;
            let expected: Vec<_> = rows
                .iter_points()
                .filter(|point| point.row <= last)
                .collect();
            assert_eq!(
                pixels.iter_points().collect::<Vec<_>>(),
                expected,
                "start={start:?}, height={height}"
            );
        }
    }
}

#[test]
fn forward_page_uses_the_visible_wrap_context_with_tabs_and_overlays() {
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;
    for start in [17, 33, 74] {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let buffer = eval.buffer_manager().current_buffer().unwrap().id();
        eval.buffer_manager_mut().get_mut(buffer).unwrap().insert(
            &"words\twith tabs and wrapping words repeated many times within a single physical line\n".repeat(100));
        let frame = eval
            .frame_manager_mut()
            .create_frame("page-wrap-context", 190, 240, buffer);
        eval.frame_manager_mut()
            .get_mut(frame)
            .unwrap()
            .window_system = Some(Value::symbol("neomacs"));
        let window = eval.frame_manager().get(frame).unwrap().selected_window;
        eval.eval_str(&format!("(setq mode-line-format nil header-line-format nil tab-line-format nil word-wrap t) (goto-char {start}) (set-window-start nil {start} t) (overlay-put (make-overlay 85 100) 'before-string (propertize \"prefix\" 'face '(:height 1.5)))")).unwrap();
        let height = eval
            .eval_str("(window-body-height nil t)")
            .unwrap()
            .as_fixnum()
            .unwrap();
        let mut query = crate::font::metrics::test_catalog::query_engine();
        let snapshot = query
            .query_window_layout(
                &mut eval,
                frame,
                window,
                WindowLayoutQueryScope::Pixels {
                    start: LispCharPos1::from_one_based_usize(start),
                    height: NonZeroUsize::new(height as usize).unwrap(),
                },
            )
            .unwrap()
            .into_geometry()
            .unwrap();
        let line_height = eval.frame_manager().get(frame).unwrap().char_height as i64;
        let delta = (height / line_height - 2).max(1) * line_height;
        let goal = snapshot.rows[0].y + delta;
        let expected = snapshot
            .rows
            .iter()
            .rev()
            .find(|row| row.y <= goal && row.start_buffer_pos.is_some())
            .unwrap()
            .start_buffer_pos
            .unwrap();
        assert!(expected.as_i64() > start as i64);
        eval.install_window_layout_query(move |eval, frame, window, scope| {
            match query.query_window_layout(eval, frame, window, scope) {
                Ok(query) => WindowLayoutQueryOutcome::Ready(query),
                Err(error) => WindowLayoutQueryOutcome::Failed(error),
            }
        })
        .expect("install the layout-query handler");
        eval.eval_str("(let ((noninteractive nil)) (scroll-up))")
            .unwrap();
        assert_eq!(
            eval.eval_str("(window-start)").unwrap().as_fixnum(),
            Some(expected.as_i64()),
            "forward page must use the measured viewport at start {start}"
        );
    }
}

#[test]
fn backward_page_grows_pixel_coverage_without_guessing_row_counts() {
    use std::{cell::Cell, rc::Rc};
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&format!("{}\n", "x".repeat(200)).repeat(120));
    let frame = eval
        .frame_manager_mut()
        .create_frame("page-pixel-budget", 160, 600, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    eval.eval_str("(setq mode-line-format nil header-line-format nil tab-line-format nil) (goto-char 18191) (set-window-start nil 18191 t)").unwrap();
    let calls = Rc::new(Cell::new(0));
    let observed = calls.clone();
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        observed.set(observed.get() + 1);
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    eval.eval_str("(let ((noninteractive nil)) (scroll-down))")
        .unwrap();
    let actual = eval
        .eval_str("(window-start)")
        .unwrap()
        .as_fixnum()
        .unwrap();
    assert!(
        (17000..18191).contains(&actual),
        "page must move backward by a nearby viewport: {actual}"
    );
    assert!(
        calls.get() <= 4,
        "backward page restarted row-count guesses: {}",
        calls.get()
    );
}

#[test]
fn pixel_coverage_reuses_a_larger_certified_observation() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&"mixed words\n".repeat(100));
    let frame = eval
        .frame_manager_mut()
        .create_frame("pixel-coverage-cache", 400, 160, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str("(goto-char 1) (setq mode-line-format nil) (put-text-property 20 60 'face '(:height 1.5)) (overlay-put (make-overlay 80 100) 'before-string \"prefix\")").unwrap();
    let scope = |height| WindowLayoutQueryScope::Pixels {
        start: LispCharPos1::ONE,
        height: NonZeroUsize::new(height).unwrap(),
    };
    let mut engine = crate::font::metrics::test_catalog::query_engine();
    let large = engine
        .query_window_layout(&mut eval, frame, window, scope(400))
        .unwrap();
    probe::reset();
    let covered = engine
        .query_window_layout(&mut eval, frame, window, scope(160))
        .unwrap();
    assert_eq!(
        probe::max_depth(),
        0,
        "smaller coverage rewalked its certified prefix"
    );
    assert_eq!(covered.end(), large.end());
    assert_eq!(covered.geometry(), large.geometry());
    eval.eval_str("(put-text-property 1 10 'face '(:height 2.0))")
        .unwrap();
    probe::reset();
    let changed = engine
        .query_window_layout(&mut eval, frame, window, scope(160))
        .unwrap();
    assert!(
        probe::max_depth() > 0,
        "source mutation must invalidate coverage"
    );
    let fresh = crate::font::metrics::test_catalog::query_engine()
        .query_window_layout(&mut eval, frame, window, scope(160))
        .unwrap();
    assert_eq!(changed.geometry(), fresh.geometry());
}

// Pixels may return a larger complete observation than requested. Compare
// that observation to the canonical producer at its own returned extent,
// including all row numbers, points, cursor coordinates and end records.
fn assert_cross_start_pixel_observation(
    eval: &mut Context,
    frame: neovm_core::window::FrameId,
    window: neovm_core::window::WindowId,
    actual: &neovm_core::window::WindowLayoutQuery,
    start: usize,
    requested_height: usize,
    case: &str,
) {
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;
    let geometry = actual.geometry().unwrap();
    let first = geometry.rows.first().unwrap();
    let last = geometry.rows.last().unwrap();
    let extent = usize::try_from(last.y + last.height - first.y).unwrap();
    let height = extent.max(requested_height);
    let expected = crate::font::metrics::test_catalog::query_engine()
        .query_window_layout(
            eval,
            frame,
            window,
            WindowLayoutQueryScope::Pixels {
                start: LispCharPos1::from_one_based_usize(start),
                height: NonZeroUsize::new(height).unwrap(),
            },
        )
        .unwrap();
    assert_eq!(actual.end(), expected.end(), "{case}: translated end");
    assert_eq!(
        actual.geometry(),
        expected.geometry(),
        "{case}: translated rows, points, cursors and end record"
    );
}

#[test]
fn cross_start_pixels_reuse_complete_physical_line_suffixes() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;
    for decoration in [
        "nil",
        r#"(progn
            (put-text-property 27 40 'face '(:family "monospace" :height 2.0 :weight bold))
            (put-text-property 40 53 'face '(:family "serif" :height 0.75 :slant italic))
            (put-text-property 53 66 'face '(:family "sans-serif" :height 1.5))
            (overlay-put (make-overlay 69 74) 'face '(:height 1.25 :underline t)))"#,
    ] {
        for point in [1, 1000] {
            let (mut eval, frame, window) =
                position_query_fixture(&"ordinary row\n".repeat(100), 400, 200);
            eval.eval_str(decoration).unwrap();
            eval.eval_str(&format!("(goto-char {point})")).unwrap();
            let before = eval
                .eval_str("(list (window-start) (window-vscroll nil t) (point))")
                .unwrap();
            let scope = |start, height| WindowLayoutQueryScope::Pixels {
                start: LispCharPos1::from_one_based_usize(start),
                height: NonZeroUsize::new(height).unwrap(),
            };
            let mut engine = crate::font::metrics::test_catalog::query_engine();
            let original = engine
                .query_window_layout(&mut eval, frame, window, scope(1, 500))
                .unwrap();
            probe::reset();
            let shifted = engine
                .query_window_layout(&mut eval, frame, window, scope(27, 120))
                .unwrap();
            let depth = probe::max_depth();
            assert_cross_start_pixel_observation(
                &mut eval, frame, window, &shifted, 27, 120, decoration,
            );
            assert_eq!(
                eval.eval_str("(list (window-start) (window-vscroll nil t) (point))")
                    .unwrap(),
                before,
                "measurement changed the live viewport"
            );
            assert!(
                original.geometry().unwrap().rows.len() > shifted.geometry().unwrap().rows.len(),
                "discarded leading rows were retained"
            );
            assert_eq!(
                depth, 0,
                "overlapping clean source rows were measured again: {decoration}, point={point}"
            );
        }
    }
}

#[test]
fn cross_start_pixels_reject_changed_source_point_collections_and_callbacks() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;
    for mutation in [
        "(goto-char 44)",
        "(put-text-property 30 35 'face '(:height 2.0))",
        "(overlay-put cross-start-overlay 'face '(:height 1.5))",
        "(setcar (cdr cross-start-face) 200)",
        "(setq fontification-functions cross-start-hooks)",
        "(setq tab-width 3)",
        "(narrow-to-region 1 200)",
    ] {
        let (mut eval, frame, window) =
            position_query_fixture(&"ordinary row\n".repeat(100), 400, 200);
        eval.eval_str(
            r#"(setq cross-start-face (list :height 100))
            (put-text-property 27 80 'face cross-start-face)
            (setq cross-start-overlay (make-overlay 80 100))
            (overlay-put cross-start-overlay 'face '(:height 1.25))
            (setq fontification-functions nil cross-start-hooks
                (list (lambda (start) (put-text-property start (point-max) 'fontified t))))"#,
        )
        .unwrap();
        let scope = |start, height| WindowLayoutQueryScope::Pixels {
            start: LispCharPos1::from_one_based_usize(start),
            height: NonZeroUsize::new(height).unwrap(),
        };
        let mut engine = crate::font::metrics::test_catalog::query_engine();
        engine
            .query_window_layout(&mut eval, frame, window, scope(1, 500))
            .unwrap();
        eval.eval_str(mutation).unwrap();
        probe::reset();
        let actual = engine
            .query_window_layout(&mut eval, frame, window, scope(27, 120))
            .unwrap();
        let depth = probe::max_depth();
        let expected = crate::font::metrics::test_catalog::query_engine()
            .query_window_layout(&mut eval, frame, window, scope(27, 120))
            .unwrap();
        assert_eq!(actual.end(), expected.end(), "{mutation}");
        assert_eq!(actual.geometry(), expected.geometry(), "{mutation}");
        assert!(
            depth > 0,
            "changed inputs reused a cross-start suffix: {mutation}"
        );
    }
}

#[test]
fn cross_start_pixels_walk_for_retained_cursor_and_missing_coverage() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;
    for (point, start, height) in [(44, 27, 120), (1, 27, 600), (1, 1, 120)] {
        let (mut eval, frame, window) =
            position_query_fixture(&"ordinary row\n".repeat(100), 400, 200);
        eval.eval_str(&format!("(goto-char {point})")).unwrap();
        let scope = |start, height| WindowLayoutQueryScope::Pixels {
            start: LispCharPos1::from_one_based_usize(start),
            height: NonZeroUsize::new(height).unwrap(),
        };
        let mut engine = crate::font::metrics::test_catalog::query_engine();
        // Starting after the requested source start cannot certify its prefix.
        let cached_start = if start == 1 { 27 } else { 1 };
        engine
            .query_window_layout(&mut eval, frame, window, scope(cached_start, 500))
            .unwrap();
        probe::reset();
        let actual = engine
            .query_window_layout(&mut eval, frame, window, scope(start, height))
            .unwrap();
        let depth = probe::max_depth();
        let expected = crate::font::metrics::test_catalog::query_engine()
            .query_window_layout(&mut eval, frame, window, scope(start, height))
            .unwrap();
        assert_eq!(actual.end(), expected.end());
        assert_eq!(actual.geometry(), expected.geometry());
        assert!(
            depth > 0,
            "uncertified suffix reused: point={point}, start={start}, height={height}"
        );
    }
}

#[test]
fn cross_start_pixels_walk_when_a_cached_wrap_row_has_no_restart_proof() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;
    let text =
        "words with tabs\tand wrapping repeated many times on one physical line\n".repeat(100);
    let (mut eval, frame, window) = position_query_fixture(&text, 180, 200);
    eval.eval_str("(setq word-wrap t) (put-text-property 1 (point-max) 'wrap-prefix \"w>\")")
        .unwrap();
    let scope = |start, height| WindowLayoutQueryScope::Pixels {
        start: LispCharPos1::from_one_based_usize(start),
        height: NonZeroUsize::new(height).unwrap(),
    };
    let mut engine = crate::font::metrics::test_catalog::query_engine();
    let original = engine
        .query_window_layout(&mut eval, frame, window, scope(1, 500))
        .unwrap();
    let start = original
        .geometry()
        .unwrap()
        .rows
        .iter()
        .filter_map(|row| row.start_buffer_pos)
        .map(|position| position.as_i64() as usize)
        .find(|start| *start > 1 && text.as_bytes()[start - 2] != b'\n')
        .expect("fixture must materialize a continuation with an exact source anchor");
    probe::reset();
    let actual = engine
        .query_window_layout(&mut eval, frame, window, scope(start, 120))
        .unwrap();
    let depth = probe::max_depth();
    let expected = crate::font::metrics::test_catalog::query_engine()
        .query_window_layout(&mut eval, frame, window, scope(start, 120))
        .unwrap();
    assert_eq!(actual.end(), expected.end());
    assert_eq!(actual.geometry(), expected.geometry());
    assert!(depth > 0, "a matching wrap row is not a restart proof");
}

#[test]
fn cross_start_pixels_preserve_multibyte_end_records_and_eob_rows() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;
    for lines in [100, 5] {
        let (mut eval, frame, window) =
            position_query_fixture(&"αβ🙂 row\n".repeat(lines), 400, 200);
        let scope = |start, height| WindowLayoutQueryScope::Pixels {
            start: LispCharPos1::from_one_based_usize(start),
            height: NonZeroUsize::new(height).unwrap(),
        };
        let mut engine = crate::font::metrics::test_catalog::query_engine();
        engine
            .query_window_layout(&mut eval, frame, window, scope(1, 500))
            .unwrap();
        probe::reset();
        let actual = engine
            .query_window_layout(&mut eval, frame, window, scope(17, 120))
            .unwrap();
        let depth = probe::max_depth();
        if depth == 0 {
            assert_cross_start_pixel_observation(
                &mut eval,
                frame,
                window,
                &actual,
                17,
                120,
                "multibyte end record and EOB",
            );
        } else {
            let expected = crate::font::metrics::test_catalog::query_engine()
                .query_window_layout(&mut eval, frame, window, scope(17, 120))
                .unwrap();
            assert_eq!(actual.end(), expected.end());
            assert_eq!(actual.geometry(), expected.geometry());
        }
    }
}

#[test]
fn cross_start_pixels_match_cold_eob_after_a_decorated_final_newline() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;
    for (face, tail) in [
        ("'(:height 2.0)", ""),
        ("'(:family \"serif\" :height 2.0)", ""),
        ("'(:height 2.0)", "hidden"),
    ] {
        let (mut eval, frame, window) =
            position_query_fixture(&format!("{}{tail}", "ordinary row\n".repeat(5)), 400, 200);
        eval.eval_str(&format!("(put-text-property 65 66 'face {face})"))
            .unwrap();
        if !tail.is_empty() {
            eval.eval_str(
                "(setq buffer-invisibility-spec t) (put-text-property 66 (point-max) 'invisible t)",
            )
            .unwrap();
        }
        let start = 66;
        let scope = |start, height| WindowLayoutQueryScope::Pixels {
            start: LispCharPos1::from_one_based_usize(start),
            height: NonZeroUsize::new(height).unwrap(),
        };
        let mut engine = crate::font::metrics::test_catalog::query_engine();
        engine
            .query_window_layout(&mut eval, frame, window, scope(1, 500))
            .unwrap();
        probe::reset();
        let actual = engine
            .query_window_layout(&mut eval, frame, window, scope(start, 1))
            .unwrap();
        if probe::max_depth() == 0 {
            // A warm EOB tail may inherit the final newline's active face;
            // a cold EOB walk starts with the default face and no characters.
            // The same applies when an entirely hidden tail reaches EOB
            // without resolving any fresh buffer face at its initial anchor.
            assert_cross_start_pixel_observation(
                &mut eval,
                frame,
                window,
                &actual,
                start,
                1,
                &format!("final newline {face}, tail={tail:?}"),
            );
        } else {
            let expected = crate::font::metrics::test_catalog::query_engine()
                .query_window_layout(&mut eval, frame, window, scope(start, 1))
                .unwrap();
            assert_eq!(actual.end(), expected.end(), "{face}");
            assert_eq!(actual.geometry(), expected.geometry(), "{face}");
        }
    }
}

#[test]
fn cross_start_pixels_match_fractional_row_origins_and_extents() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;
    // `(space :relative-height ...)` truncates to integer pixels like GNU
    // `produce_stretch_glyph` (`src/xdisp.c:32935`). Drive the fractional-row
    // rounding-phase guard directly via fractional `frame.char_height`:
    // with `23.3px` rows, rows 2..5 land at `46.6, 69.9, 93.2` -> rounded
    // integer origins `47, 70, 93` (which look integer-contiguous `+23`),
    // while a fresh suffix walk from row 2 lands at `0, 23, 47`, not `0, 23, 46`.
    for row_fraction in [0.3_f32, 0.4, 0.15, 0.8] {
        let (mut eval, frame, window) =
            position_query_fixture(&"ordinary row\n".repeat(100), 400, 200);
        let row_height = 23.0 + row_fraction;
        eval.frame_manager_mut().get_mut(frame).unwrap().char_height = row_height;
        let requested_height = (row_height * 2.5).ceil() as usize;
        let initial_height = (row_height * 4.5).ceil() as usize;
        let scope = |start, height| WindowLayoutQueryScope::Pixels {
            start: LispCharPos1::from_one_based_usize(start),
            height: NonZeroUsize::new(height).unwrap(),
        };
        let mut engine = WindowLayoutQueryEngine::new_without_font_metrics();
        let original = engine
            .query_window_layout(&mut eval, frame, window, scope(1, initial_height))
            .unwrap();
        let reproduces_rounding_phase = row_fraction == 0.3;
        if reproduces_rounding_phase {
            let rows = &original.geometry().unwrap().rows[2..];
            assert_eq!(rows.len(), 3, "fixture must complete three suffix rows");
            assert!(
                rows.windows(2)
                    .all(|pair| pair[0].y + pair[0].height == pair[1].y),
                "fractional fixture must defeat integer-contiguity checks"
            );
        }
        probe::reset();
        let actual = engine
            .query_window_layout(&mut eval, frame, window, scope(27, requested_height))
            .unwrap();
        let depth = probe::max_depth();
        if depth == 0 {
            assert_cross_start_pixel_observation(
                &mut eval,
                frame,
                window,
                &actual,
                27,
                requested_height,
                &format!("fractional char_height={row_height}"),
            );
        } else {
            let expected = WindowLayoutQueryEngine::new_without_font_metrics()
                .query_window_layout(&mut eval, frame, window, scope(27, requested_height))
                .unwrap();
            assert_eq!(actual.end(), expected.end());
            assert_eq!(actual.geometry(), expected.geometry());
        }
        if reproduces_rounding_phase {
            assert!(
                depth > 0,
                "rounded-contiguous fractional rows need a fresh walk"
            );
        }
    }
}

#[test]
fn cross_start_pixels_match_canonical_context_sensitive_rows() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    use std::num::NonZeroUsize;
    let wrapped_line = "words with tabs\tand wrapping repeated many times on one physical line\n";
    for (text, width, decoration, start) in [
        (
            "words with tabs\tand wrapping repeated many times on one physical line\n".repeat(100),
            180,
            "(setq word-wrap t)",
            12,
        ),
        (
            wrapped_line.repeat(100),
            180,
            "(setq word-wrap t)",
            wrapped_line.len() + 1,
        ),
        (
            wrapped_line.repeat(100),
            180,
            "(setq truncate-lines t) (set-window-hscroll nil 3)",
            wrapped_line.len() + 1,
        ),
        (
            "ordinary row\n".repeat(100),
            400,
            "(set-window-hscroll nil 3)",
            27,
        ),
        (
            "ordinary row\n".repeat(100),
            400,
            "(put-text-property 20 50 'face '(:box (:line-width 2 :color \"red\") :height 1.5))",
            27,
        ),
        (
            "ordinary row\n".repeat(100),
            400,
            "(put-text-property 1 27 'line-height 3.0) (put-text-property 27 40 'line-height 1.5)",
            27,
        ),
        (
            "ordinary row\n".repeat(100),
            400,
            "(setq line-spacing 3) (put-text-property 1 27 'line-spacing 8) (put-text-property 27 40 'line-spacing 1)",
            27,
        ),
        (
            "ordinary row\n".repeat(100),
            400,
            "(setq header-line-format '(\"header\") tab-line-format '(\"tabs\"))",
            27,
        ),
        (
            "ordinary row\n".repeat(100),
            400,
            "(put-text-property 1 (point-max) 'line-prefix \"p>\")",
            27,
        ),
        (
            "words with tabs\tand wrapping repeated many times on one physical line\n".repeat(100),
            180,
            "(setq word-wrap t) (put-text-property 1 (point-max) 'wrap-prefix \"w>\")",
            12,
        ),
        (
            "abc אבג مرحبا tail\n".repeat(100),
            400,
            "(setq bidi-display-reordering t bidi-paragraph-direction 'right-to-left)",
            20,
        ),
        (
            "ordinary row\n".repeat(100),
            400,
            "(setq buffer-invisibility-spec t) (put-text-property 20 35 'invisible t)",
            40,
        ),
        (
            "ordinary row\n".repeat(100),
            400,
            "(put-text-property 20 35 'display \"replacement\")",
            40,
        ),
        (
            "ordinary row\n".repeat(100),
            400,
            "(overlay-put (make-overlay 27 40) 'before-string \"one\\ntwo\\nthree\")",
            27,
        ),
        (
            "ordinary row\n".repeat(100),
            400,
            "(overlay-put (make-overlay 14 27) 'after-string \"one\\ntwo\\nthree\")",
            27,
        ),
        (
            "ordinary row\n".repeat(100),
            400,
            "(overlay-put (make-overlay 27 40) 'before-string \"inline-prefix\")",
            27,
        ),
        (
            "ordinary row\n".repeat(100),
            400,
            "(overlay-put (make-overlay 14 27) 'after-string \"inline-suffix\")",
            27,
        ),
    ] {
        let (mut eval, frame, window) = position_query_fixture(&text, width, 200);
        eval.eval_str(decoration).unwrap();
        let scope = |start, height| WindowLayoutQueryScope::Pixels {
            start: LispCharPos1::from_one_based_usize(start),
            height: NonZeroUsize::new(height).unwrap(),
        };
        let mut engine = crate::font::metrics::test_catalog::query_engine();
        engine
            .query_window_layout(&mut eval, frame, window, scope(1, 500))
            .unwrap();
        probe::reset();
        let actual = engine
            .query_window_layout(&mut eval, frame, window, scope(start, 120))
            .unwrap();
        let walked = probe::max_depth() > 0;
        if walked {
            let expected = crate::font::metrics::test_catalog::query_engine()
                .query_window_layout(&mut eval, frame, window, scope(start, 120))
                .unwrap();
            assert_eq!(actual.end(), expected.end(), "{decoration}");
            assert_eq!(actual.geometry(), expected.geometry(), "{decoration}");
        } else {
            assert_cross_start_pixel_observation(
                &mut eval, frame, window, &actual, start, 120, decoration,
            );
        }
    }
}

#[test]
fn backward_page_growth_handles_different_physical_line_lengths() {
    use std::{cell::Cell, rc::Rc};
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&format!(
            "{}{}{}",
            format!("{}\n", "x".repeat(200)).repeat(100),
            format!("{}\n", "s".repeat(100)),
            format!("{}\n", "x".repeat(200)).repeat(100)
        ));
    let frame = eval
        .frame_manager_mut()
        .create_frame("page-pixel-budget", 160, 600, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    eval.eval_str("(setq mode-line-format nil header-line-format nil tab-line-format nil) (goto-char 20202) (set-window-start nil 20202 t)").unwrap();
    let calls = Rc::new(Cell::new(0));
    let observed = calls.clone();
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        observed.set(observed.get() + 1);
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");
    eval.eval_str("(let ((noninteractive nil)) (scroll-down))")
        .unwrap();
    let actual = eval
        .eval_str("(window-start)")
        .unwrap()
        .as_fixnum()
        .unwrap();
    assert!(
        (18000..20202).contains(&actual),
        "page must move backward by a nearby viewport: {actual}"
    );
    assert!(
        calls.get() <= 4,
        "backward page restarted row-count guesses: {}",
        calls.get()
    );
}

#[test]
fn pixel_only_queries_reuse_rows_when_point_is_outside_the_viewport() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::WindowLayoutQueryScope;
    for decoration in [
        "nil",
        "(put-text-property 1 121 'face '(:height 1.5))",
        r#"(progn (put-text-property 1 121 'line-height 1.3)
            (put-text-property 31 35 'display '(raise 0.2))
            (let ((o (make-overlay 90 110)))
              (overlay-put o 'before-string "prefix")
              (overlay-put o 'after-string "suffix")
              (overlay-put o 'face '(:height 1.2))))"#,
    ] {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let buffer = eval.buffer_manager().current_buffer().unwrap().id();
        eval.buffer_manager_mut()
            .get_mut(buffer)
            .unwrap()
            .insert(&"ordinary row\n".repeat(200));
        let frame = eval
            .frame_manager_mut()
            .create_frame("query-outside-point", 400, 170, buffer);
        eval.frame_manager_mut()
            .get_mut(frame)
            .unwrap()
            .window_system = Some(Value::symbol("neomacs"));
        let window = eval.frame_manager().get(frame).unwrap().selected_window;
        eval.eval_str("(setq mode-line-format nil header-line-format nil tab-line-format nil) (goto-char 1000) (set-window-vscroll nil 2 t t)").unwrap();
        eval.eval_str(decoration).unwrap();
        let mut query = LayoutEngine::new_without_font_metrics();
        let initial = query
            .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
            .unwrap();
        let snapshot = initial.geometry().unwrap();
        assert!(
            snapshot.logical_cursor.is_none(),
            "fixture has visible logical cursor: {decoration}"
        );
        assert!(
            snapshot.phys_cursor.is_none(),
            "fixture has visible physical cursor: {decoration}"
        );
        assert!(
            snapshot
                .point_for_buffer_pos(neovm_core::buffer::LispCharPos1::from_one_based_usize(1000))
                .is_none()
        );
        let mut reused = 0;
        for pixels in 3..16 {
            eval.eval_str(&format!("(set-window-vscroll nil {pixels} t t)"))
                .unwrap();
            probe::reset();
            let actual = query
                .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
                .unwrap();
            reused += usize::from(probe::max_depth() == 0);
            let mut fresh = WindowLayoutQueryEngine::new_without_font_metrics();
            let expected = fresh
                .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
                .unwrap();
            assert_eq!(actual.end(), expected.end(), "{decoration} pixels={pixels}");
            assert_eq!(
                actual.geometry(),
                expected.geometry(),
                "{decoration} pixels={pixels}"
            );
        }
        assert!(
            reused > 0,
            "unchanged cursorless rows walked again: {decoration}"
        );
        for change in [
            "(goto-char 1001)",
            "(put-text-property 1 8 'face '(:height 175))",
            r#"(overlay-put (make-overlay 1 20) 'display "replacement")"#,
        ] {
            eval.eval_str(change).unwrap();
            probe::reset();
            let actual = query
                .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
                .unwrap();
            assert!(
                probe::max_depth() > 0,
                "cursorless query reused changed inputs: {change}"
            );
            let mut fresh = WindowLayoutQueryEngine::new_without_font_metrics();
            let expected = fresh
                .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
                .unwrap();
            assert_eq!(actual.end(), expected.end(), "{change}");
            assert_eq!(actual.geometry(), expected.geometry(), "{change}");
        }
    }
}

/// Drive `forward-line` one line at a time through a window whose scroll
/// margin asks to keep point centred, returning `(point line, window-start
/// line)` after every redisplay.
///
/// `maximum-scroll-margin` is set explicitly so the test pins GNU's cap
/// (`window_scroll_margin`, src/window.c:6207) rather than the default.
fn centered_cursor_samples(maximum_scroll_margin: f64) -> Vec<(i64, i64)> {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let text: String = (0..200).map(|i| format!("line {i}\n")).collect();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&text);
    let frame = eval
        .frame_manager_mut()
        .create_frame("centered-cursor", 320, 500, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    eval.eval_str(&format!(
        "(setq scroll-conservatively 1 scroll-margin 999 maximum-scroll-margin {maximum_scroll_margin}) (goto-char (point-min)) (set-window-start nil 1 t)"
    ))
    .unwrap();
    let mut engine = LayoutEngine::new_without_font_metrics();
    engine.layout_frame_rust(&mut eval, frame);
    let mut samples = Vec::new();
    for _ in 0..40 {
        eval.eval_str("(forward-line 1)").unwrap();
        engine.layout_frame_rust(&mut eval, frame);
        let sample = eval
            .eval_str("(list (line-number-at-pos (point)) (line-number-at-pos (window-start)))")
            .unwrap();
        let printed = neovm_core::emacs_core::print::print_value(&sample);
        let inner = printed
            .strip_prefix('(')
            .and_then(|rest| rest.strip_suffix(')'))
            .expect("two-integer sample list");
        let (point, start) = inner.split_once(' ').expect("point and start");
        samples.push((
            point.parse::<i64>().expect("point line"),
            start.parse::<i64>().expect("window-start line"),
        ));
    }
    samples
}

/// The constant screen row point occupies while the window follows it.
fn steady_centered_row(samples: &[(i64, i64)]) -> i64 {
    let initial_start = samples[0].1;
    let first_scroll = samples
        .iter()
        .position(|(_, start)| *start != initial_start)
        .expect("the window must eventually scroll");
    let offset = samples[first_scroll].0 - samples[first_scroll].1;
    for window in samples[first_scroll..].windows(2) {
        let (prev_point, prev_start) = window[0];
        let (point, start) = window[1];
        assert_eq!(
            start,
            prev_start + 1,
            "one line of point motion past the margin must scroll exactly one line \
             (GNU try_scrolling dy = 1); got {prev_point}->{point} with start \
             {prev_start}->{start} in {samples:?}"
        );
        assert_eq!(
            point - start,
            offset,
            "point must keep the same screen row while scrolling one line at a time"
        );
    }
    offset
}

/// Issue #654: `scroll-conservatively 1` with a large `scroll-margin` capped by
/// `maximum-scroll-margin 0.5` behaves like GNU's centred cursor — every line
/// of motion past the margin scrolls exactly one line and point holds its row.
///
/// Before the fix the layout engine capped the margin at `rows / 4`, ignored
/// `maximum-scroll-margin`, and the cursor-only fast path never declined for a
/// point inside the margin, so the start stayed pinned until a far-jump
/// recenter moved point in chunks.
#[test]
fn scroll_margin_follows_point_one_line_at_a_time() {
    let half = centered_cursor_samples(0.5);
    let quarter = centered_cursor_samples(0.25);
    let half_row = steady_centered_row(&half);
    let quarter_row = steady_centered_row(&quarter);
    assert!(
        half_row < quarter_row,
        "maximum-scroll-margin 0.5 must keep point on a higher row ({half_row}) than 0.25 ({quarter_row})"
    );
}

/// #861: When point moves onto a partially visible bottom row that is taller
/// than the window's text area, GNU Emacs 31.1 (xdisp.c:19329-19336,
/// 19380-19704, 20098-20118, 21087-21244) scrolls via `try_scrolling` (with
/// `temp_scroll_step = true` on cursor-only motion) and falls through to
/// `recenter:` when `dy > scroll_max`, while still publishing `phys_cursor`.
#[test]
fn tall_partially_visible_point_row_follows_gnu_scroll_and_publishes_cursor() {
    let run_case =
        |sc: i64, ss: i64, tall_line: usize, vscroll: i32, edit_on_tall: bool| -> (i64, bool) {
            let mut text = String::new();
            for ln in 1..=30 {
                text.push_str(&format!("line {ln:02}\n"));
            }
            // Small graphical window (~7 lines of text body); tall row
            // (:height 10.0) is strictly taller than the body and line 5 sits
            // in the bottom half of the body on every platform DPI.
            let base_px =
                crate::font::sizing::FontSizing::native_gui().face_height_to_layout_pixels(100);
            let mut probe_metrics = crate::font::metrics::test_catalog::metrics_service();
            let base_line_h = probe_metrics
                .vertical_metrics_for_realized_face_char(
                    'X',
                    crate::font::metrics::RealizedFaceFontSelection::new(
                        "monospace",
                        400,
                        false,
                        base_px,
                    ),
                )
                .map(|m| m.line_height)
                .expect("monospace vertical metrics for realized GUI frame");
            let frame_height = (base_line_h * 9.0).round() as u32;
            let (mut eval, frame, buffer, window) = incr_editing_frame(&text, 640, frame_height);
            realize_test_gui_frame(&mut eval, frame);
            let tall_start = ((tall_line - 1) * 8 + 1) as i64;
            let tall_end = tall_start + 8;
            eval.eval_str(&format!(
                "(progn
               (make-local-variable 'scroll-conservatively)
               (set 'scroll-conservatively {sc})
               (make-local-variable 'scroll-step)
               (set 'scroll-step {ss})
               (make-local-variable 'scroll-margin)
               (set 'scroll-margin 0)
               (make-local-variable 'truncate-lines)
               (set 'truncate-lines t)
               (put-text-property {tall_start} {tall_end} 'face '(:height 10.0))
               (goto-char (point-min)))"
            ))
            .expect("setup tall-row buffer");

            let mut engine = crate::font::metrics::test_catalog::layout_engine();
            engine.layout_frame_rust(&mut eval, frame);
            activate_last_engine_presentation(&mut eval, &engine, frame);

            // Move to the row just before the tall row and settle (unless tall_line == 1).
            if tall_line > 1 {
                eval.eval_str(&format!(
                    "(progn (goto-char (point-min)) (forward-line {}))",
                    tall_line - 2
                ))
                .expect("move before tall line");
                engine.layout_frame_rust(&mut eval, frame);
                activate_last_engine_presentation(&mut eval, &engine, frame);
            }
            if vscroll != 0 {
                eval.eval_str(&format!("(set-window-vscroll nil {vscroll} t)"))
                    .expect("set vscroll");
            }

            // Move onto the tall row (cursor-only unless edit_on_tall).
            if edit_on_tall {
                eval.eval_str(&format!(
                    "(progn (goto-char (point-min)) (forward-line {}) (insert \"Z\"))",
                    tall_line - 1
                ))
                .expect("edit on tall line");
            } else {
                eval.eval_str(&format!(
                    "(progn (goto-char (point-min)) (forward-line {}))",
                    tall_line - 1
                ))
                .expect("move onto tall line");
            }
            engine.layout_frame_rust(&mut eval, frame);
            activate_last_engine_presentation(&mut eval, &engine, frame);

            let start_line = eval
                .eval_str("(line-number-at-pos (window-start))")
                .expect("window-start line")
                .as_fixnum()
                .expect("fixnum start line");
            let has_phys_cursor = eval
                .frame_manager()
                .get(frame)
                .and_then(|f| f.redisplay_snapshot(window))
                .is_some_and(|snap| snap.phys_cursor.is_some());
            let _ = buffer;
            (start_line, has_phys_cursor)
        };

    // Cursor-only onto tall line 2 under default policy (sc=0, ss=0):
    // GNU `temp_scroll_step = true` scrolls minimally to line 2 and publishes phys_cursor.
    let (start_l2, cursor_l2) = run_case(0, 0, 2, 0, false);
    assert_eq!(start_l2, 2, "def-l2 must scroll minimally to line 2");
    assert!(cursor_l2, "def-l2 must publish phys_cursor on the tall row");

    // Cursor-only onto tall line 3 under default policy: 2-step scroll to line 3.
    let (start_l3, cursor_l3) = run_case(0, 0, 3, 0, false);
    assert_eq!(start_l3, 3, "def-l3 must scroll minimally to line 3");
    assert!(cursor_l3, "def-l3 must publish phys_cursor on the tall row");

    // Buffer edit on tall line 2 under default policy: skips try_cursor_movement
    // (`temp_scroll_step = false`), recenter keeps start at line 1.
    let (start_edit_l2, cursor_edit_l2) = run_case(0, 0, 2, 0, true);
    assert_eq!(
        start_edit_l2, 1,
        "edit-l2 skips temp_scroll_step and keeps line 1"
    );
    assert!(cursor_edit_l2, "edit-l2 must still publish phys_cursor");

    // Tall line 5 under scroll-conservatively=101: iter 0 advances 1->2,
    // iter 1 advances 2->4, iter 2 has to_y < 0 so persistent dy=2*line_h
    // overshoots past line 5 into recenter:, keeping line 1 (GNU 31.1 attested).
    let (start_sc101_l5, cursor_sc101_l5) = run_case(101, 0, 5, 0, false);
    assert_eq!(
        start_sc101_l5, 1,
        "sc101-l5 overshoots past line 5 into recenter: and keeps line 1"
    );
    assert!(cursor_sc101_l5, "sc101-l5 must publish phys_cursor");

    // Tall line 6 under scroll-conservatively=101: iter 0 (1->2), iter 1 (2->4),
    // iter 2 persistent dy=2*line_h lands exactly on line 6 (GNU 31.1 attested).
    let (start_sc101_l6, cursor_sc101_l6) = run_case(101, 0, 6, 0, false);
    assert_eq!(start_sc101_l6, 6, "sc101-l6 must scroll to line 6");
    assert!(cursor_sc101_l6, "sc101-l6 must publish phys_cursor");

    // Tall line 5 under default policy (sc=0, ss=0): try_scrolling fails at
    // extra=1, falls through to recenter (moves start forward past line 1).
    let (start_def_l5, cursor_def_l5) = run_case(0, 0, 5, 0, false);
    assert!(
        start_def_l5 > 1 && start_def_l5 < 5,
        "def-l5 must recenter between line 1 and line 5, got {start_def_l5}"
    );
    assert!(cursor_def_l5, "def-l5 must publish phys_cursor");

    // Non-zero vscroll: GNU `cursor_row_fully_visible_p` returns true, no scroll.
    let (start_vscr, _) = run_case(0, 0, 2, 10, false);
    assert_eq!(
        start_vscr, 1,
        "non-zero vscroll must suppress tall-row scroll"
    );
}

/// Issue #898: the bottom scroll margin is measured against the window's
/// text-area height, not against the rows the buffer happened to fill. GNU's
/// forced-start check (`redisplay_window`, src/xdisp.c:20830-20850) compares
/// `w->cursor.y` with `window_box_height (w) - margin * frame_line_height`;
/// blank space below ZV is still window height. With point at ZV and
/// `scroll-margin = 9`, `recenter -3` / `recenter -1` / `end-of-buffer` must
/// leave 9 blank rows below ZV, `recenter 0` must clip to top margin 9, and
/// `goto-char (point-max)` must recenter to the middle without cascading down.
#[test]
fn bottom_scroll_margin_counts_window_rows_below_zv() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let text: String = (1..=200).map(|i| format!("line {i:03}\n")).collect();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&text);
    let frame = eval
        .frame_manager_mut()
        .create_frame("scroll-margin-zv", 320, 1200, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    let mut engine = LayoutEngine::new_without_font_metrics();
    engine.layout_frame_rust(&mut eval, frame);
    let body_rows = eval
        .eval_str("(window-body-height)")
        .unwrap()
        .as_fixnum()
        .unwrap();
    assert!(
        body_rows >= 40,
        "fixture needs a window of at least 40 rows, got {body_rows}"
    );
    let eff_margin = 9_i64
        .min((body_rows - 1) / 2)
        .min((body_rows as f64 * 0.25) as i64);
    assert_eq!(
        eff_margin, 9,
        "expected unclipped margin 9 for {body_rows} rows"
    );

    let start_line = |eval: &mut neovm_core::emacs_core::eval::Context| {
        eval.eval_str("(line-number-at-pos (window-start))")
            .unwrap()
            .as_fixnum()
            .unwrap()
    };

    // 1. Explicit NOFORCE start 25 lines above ZV: clear of bottom margin, must stay.
    eval.eval_str(
        "(setq scroll-margin 9) (goto-char (point-max)) \
         (set-window-start nil (save-excursion (forward-line -25) (point)) t)",
    )
    .unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    assert_eq!(
        start_line(&mut eval),
        176,
        "point at ZV is 25 rows below window-start in a {body_rows}-row window; \
         the 9-line bottom margin starts at row {}",
        body_rows - 9
    );

    // 2. `recenter -3` (what `end-of-buffer` calls) and `recenter -1` (eshell):
    // must put point at `body_rows - 1 - 9` and redisplay must keep that start.
    let expected_bottom_start = 201 - (body_rows - 1 - eff_margin);
    for arg in [-3, -1] {
        eval.eval_str(&format!("(goto-char (point-max)) (recenter {arg})"))
            .unwrap();
        assert_eq!(
            start_line(&mut eval),
            expected_bottom_start,
            "recenter {arg} pre-redisplay window-start must honor scroll-margin=9"
        );
        engine.layout_frame_rust(&mut eval, frame);
        assert_eq!(
            start_line(&mut eval),
            expected_bottom_start,
            "redisplay must keep recenter {arg} window-start with 9 blank rows below ZV"
        );
    }

    // 3. `recenter 0` must clip to top scroll-margin (row 9) and stay stable.
    eval.eval_str("(goto-char (point-max)) (recenter 0)")
        .unwrap();
    assert_eq!(
        start_line(&mut eval),
        201 - eff_margin,
        "recenter 0 must clip to top scroll-margin=9"
    );
    engine.layout_frame_rust(&mut eval, frame);
    assert_eq!(
        start_line(&mut eval),
        201 - eff_margin,
        "redisplay must keep recenter 0 at top scroll-margin=9"
    );

    // 4. Plain `(goto-char (point-max))` from top recenters to `body_rows / 2`
    // and does NOT cascade down into a 3-row viewport.
    eval.eval_str("(goto-char (point-min)) (set-window-start nil (point-min))")
        .unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    eval.eval_str("(goto-char (point-max))").unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    assert_eq!(
        start_line(&mut eval),
        201 - (body_rows / 2),
        "goto-char point-max must recenter to body_rows/2, not cascade"
    );

    // 5. Typing past bottom margin at ZV: default policy recenters to body_rows/2;
    // scroll-conservatively=101 advances by 1 line and holds row `body_rows - 1 - 9`.
    eval.eval_str("(goto-char (point-max)) (recenter -1)")
        .unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    eval.eval_str("(insert \"extra\\n\")").unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    assert_eq!(
        start_line(&mut eval),
        202 - (body_rows / 2),
        "crossing bottom margin at ZV under default policy must recenter"
    );
    eval.eval_str("(setq scroll-conservatively 101) (recenter -1)")
        .unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    let before_cons = start_line(&mut eval);
    eval.eval_str("(insert \"cons\\n\")").unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    assert_eq!(
        start_line(&mut eval),
        before_cons + 1,
        "crossing bottom margin at ZV under scroll-conservatively=101 must advance by 1"
    );
}

/// Issue #898: blank space below a tall row at ZV is measured in the window's
/// default line height (GNU `frame_line_height`, src/window.c:6211 /
/// src/xdisp.c:20829), not the tall row's own height.
#[test]
fn bottom_scroll_margin_below_tall_zv_row_uses_default_line_height() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let mut text: String = (1..=199).map(|i| format!("line {i:03}\n")).collect();
    text.push_str("tall-last-line");
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&text);
    let frame = eval
        .frame_manager_mut()
        .create_frame("scroll-margin-tall-zv", 320, 1200, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    let mut engine = LayoutEngine::new_without_font_metrics();
    engine.layout_frame_rust(&mut eval, frame);
    let body_rows = eval
        .eval_str("(window-body-height)")
        .unwrap()
        .as_fixnum()
        .unwrap();
    assert!(body_rows >= 40);

    // Make the final ZV row 3x taller than default line height, with point on it
    // and plenty of blank rows (>= 15 * default_line_height) below ZV.
    eval.eval_str(
        "(progn \
           (setq scroll-margin 9) \
           (goto-char (point-max)) \
           (put-text-property (line-beginning-position) (point-max) 'face '(:height 3.0)) \
           (set-window-start nil (save-excursion (forward-line -25) (point)) t))",
    )
    .unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    let start = eval
        .eval_str("(line-number-at-pos (window-start))")
        .unwrap()
        .as_fixnum()
        .unwrap();
    assert_eq!(
        start, 175,
        "blank space below a 3x-tall ZV row must count in default line height, not 3x row height"
    );
}

#[test]
fn one_line_scroll_reuses_fresh_viewport_without_full_window_queries() {
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};
    use neovm_core::window::{FrameDisplayIdentity, WindowLayoutQueryScope};
    use std::cell::RefCell;
    use std::rc::Rc;

    let text: String = (1..=130)
        .map(|i| format!("static int line_{i:03}(const struct header *h, size_t idx);\n"))
        .collect();
    let (mut eval, frame, _buf_id, window) = incr_editing_frame(&text, 900, 1020);
    realize_test_gui_frame(&mut eval, frame);
    let identity = GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::X11);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .set_display_identity(FrameDisplayIdentity::Graphical(identity.clone()));
    eval.eval_str(
        r#"(progn
             (setq mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   scroll-conservatively 100000
                   scroll-step 1
                   auto-window-vscroll t
                   scroll-preserve-screen-position t
                   scroll-margin 0
                   fontification-functions
                   (list (lambda (start)
                           (put-text-property start (point-max) 'fontified t))))
             (save-excursion
               (goto-char (point-min))
               (let ((i 0))
                 (while (< i 60)
                   (forward-line 2)
                   (let ((ov (make-overlay (point) (point))))
                     (overlay-put ov 'before-string "T: "))
                   (setq i (+ i 1)))))
             (goto-char (point-min))
             (forward-line 30)
             (set-window-point nil (point))
             (set-window-start nil (save-excursion (forward-line -10) (point)) t))"#,
    )
    .unwrap();

    let mut display = crate::font::metrics::test_catalog::layout_engine();
    display.set_display_identity(identity);
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    // Second layout so fontified properties from pass 1 are settled in the snapshot.
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    let initial_scale = eval
        .frame_manager()
        .get(frame)
        .unwrap()
        .find_window(window)
        .unwrap()
        .display()
        .unwrap()
        .glyph_matrix_row_scale
        .current();

    let recorded_scopes: Rc<RefCell<Vec<WindowLayoutQueryScope>>> =
        Rc::new(RefCell::new(Vec::new()));
    let scopes_sink = recorded_scopes.clone();
    let mut query = crate::font::metrics::test_catalog::query_engine();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        scopes_sink.borrow_mut().push(scope);
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");

    // 5 consecutive one-line forward scrolls must perform ZERO full-window
    // Pixels queries and hit scroll_replay on redisplay.
    for step in 0..5 {
        recorded_scopes.borrow_mut().clear();
        eval.eval_str("(let ((noninteractive nil)) (scroll-up 1))")
            .unwrap();
        let scopes = recorded_scopes.borrow().clone();
        let pixel_queries = scopes
            .iter()
            .filter(|s| {
                matches!(
                    s,
                    WindowLayoutQueryScope::Pixels { .. }
                        | WindowLayoutQueryScope::PixelsGeometry { .. }
                )
            })
            .count();
        assert_eq!(
            pixel_queries, 0,
            "scroll-up 1 step {step} must not lay out the whole window via Pixels query: {scopes:?}"
        );
        assert!(
            scopes.is_empty(),
            "scroll-up 1 step {step} should resolve purely from the fresh viewport snapshot: {scopes:?}"
        );
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
        let stats = display.last_layout_stats();
        assert!(
            stats.scroll_windows == 1 || stats.prepared_windows == 1,
            "scroll-up 1 step {step} redisplay must reuse retained rows: {stats:?}"
        );
        assert_eq!(stats.full_windows, 0, "scroll-up 1 step {step}: {stats:?}");
    }

    // 5 consecutive one-line backward scrolls must perform ZERO full-window
    // Pixels queries (at most a tiny Rows query for the exposed line) and
    // reuse retained rows on redisplay without growing glyph_matrix_row_scale.
    for step in 0..5 {
        recorded_scopes.borrow_mut().clear();
        eval.eval_str("(let ((noninteractive nil)) (scroll-down 1))")
            .unwrap();
        let scopes = recorded_scopes.borrow().clone();
        let pixel_queries = scopes
            .iter()
            .filter(|s| {
                matches!(
                    s,
                    WindowLayoutQueryScope::Pixels { .. }
                        | WindowLayoutQueryScope::PixelsGeometry { .. }
                )
            })
            .count();
        assert_eq!(
            pixel_queries, 0,
            "scroll-down 1 step {step} must not lay out the whole window via Pixels query: {scopes:?}"
        );
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
        let stats = display.last_layout_stats();
        assert!(
            stats.scroll_windows == 1 || stats.prepared_windows == 1,
            "scroll-down 1 step {step} redisplay must reuse retained rows: {stats:?}"
        );
        assert_eq!(
            stats.full_windows, 0,
            "scroll-down 1 step {step}: {stats:?}"
        );
        let current_scale = eval
            .frame_manager()
            .get(frame)
            .unwrap()
            .find_window(window)
            .unwrap()
            .display()
            .unwrap()
            .glyph_matrix_row_scale
            .current();
        assert_eq!(
            current_scale, initial_scale,
            "scroll-down 1 step {step} must not grow glyph_matrix_row_scale"
        );
    }
}

#[test]
fn one_line_scroll_matches_canonical_full_query_across_policies() {
    let run_case = |preserve: &str,
                    margin: i64,
                    start_line: i64,
                    point_line: i64,
                    point_col: i64,
                    cmd: &str,
                    clear_snapshot: bool|
     -> (i64, i64) {
        let mut text = String::new();
        for i in 1..=120 {
            if i == 25 {
                // Long wrapped line.
                text.push_str(&format!("wrapped_{i:03} {}\n", "abcdefghij ".repeat(14)));
            } else {
                text.push_str(&format!(
                    "static int line_{i:03}(const struct header *h, size_t idx);\n"
                ));
            }
        }
        let (mut eval, frame, _buf_id, window) = incr_editing_frame(&text, 640, 480);
        realize_test_gui_frame(&mut eval, frame);
        eval.eval_str(&format!(
            r#"(progn
                 (setq mode-line-format nil
                       header-line-format nil
                       tab-line-format nil
                       scroll-conservatively 100000
                       scroll-step 1
                       auto-window-vscroll t
                       scroll-preserve-screen-position {preserve}
                       scroll-margin {margin})
                 (save-excursion
                   (goto-char (point-min))
                   (let ((i 0))
                     (while (< i 55)
                       (forward-line 2)
                       (let ((ov (make-overlay (point) (point))))
                         (overlay-put ov 'before-string "T: "))
                       (setq i (+ i 1)))))
                 (save-excursion
                   (goto-char (point-min))
                   (forward-line 28)
                   (put-text-property (point) (line-end-position) 'face '(:height 2.0)))
                 (goto-char (point-min))
                 (forward-line {start_line})
                 (set-window-start nil (point) t)
                 (goto-char (point-min))
                 (forward-line {point_line})
                 (forward-char {point_col})
                 (set-window-point nil (point)))"#
        ))
        .unwrap();

        let mut display = crate::font::metrics::test_catalog::layout_engine();
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
        if clear_snapshot {
            eval.frame_manager_mut()
                .get_mut(frame)
                .unwrap()
                .remove_redisplay_snapshot(window);
        }

        let mut query = crate::font::metrics::test_catalog::query_engine();
        eval.install_window_layout_query(move |eval, frame, window, scope| {
            match query.query_window_layout(eval, frame, window, scope) {
                Ok(query) => WindowLayoutQueryOutcome::Ready(query),
                Err(error) => WindowLayoutQueryOutcome::Failed(error),
            }
        })
        .expect("install the layout-query handler");

        eval.eval_str(&format!("(let ((noninteractive nil)) {cmd})"))
            .unwrap();
        let ws = eval
            .eval_str("(window-start)")
            .unwrap()
            .as_fixnum()
            .unwrap();
        let pt = eval.eval_str("(point)").unwrap().as_fixnum().unwrap();
        (ws, pt)
    };

    for preserve in ["nil", "t", "'always"] {
        for margin in [0, 3] {
            for (start_line, point_line, point_col) in [
                (20, 20, 5),
                (20, 23, 10),
                (20, 30, 12),
                (20, 44, 4),
                (20, 46, 0),
                (24, 24, 3),
                (25, 28, 6),
            ] {
                for cmd in [
                    "(scroll-up 1)",
                    "(scroll-down 1)",
                    "(scroll-up 3)",
                    "(scroll-down 3)",
                    "(scroll-up 0)",
                ] {
                    let fast = run_case(
                        preserve, margin, start_line, point_line, point_col, cmd, false,
                    );
                    let canonical = run_case(
                        preserve, margin, start_line, point_line, point_col, cmd, true,
                    );
                    assert_eq!(
                        fast, canonical,
                        "mismatch for preserve={preserve} margin={margin} start={start_line} pt=({point_line},{point_col}) cmd={cmd}"
                    );
                }
            }
        }
    }
}

#[test]
fn scroll_preserve_goal_x_and_overlay_stops_match_gnu_move_to_pos() {
    use neovm_core::window::WindowLayoutQueryOutcome;

    let setup = || {
        let (mut eval, frame, _buf, window) = incr_editing_frame("", 640, 480);
        eval.eval_str(
            r#"(progn
                 (erase-buffer)
                 (let ((i 0))
                   (while (< i 60)
                     (let ((s (point)))
                       (insert (format "L%03d alpha beta gamma delta\n" (1+ i)))
                       (cond
                        ((= i 25)
                         (let ((ov (make-overlay s s)))
                           (overlay-put ov 'before-string "/*hint*/ ")))
                        ((= i 26)
                         (let ((ov (make-overlay (+ s 6) (+ s 6))))
                           (overlay-put ov 'before-string "/*mid*/ ")))
                        ((= i 27)
                         (let ((ov (make-overlay (+ s 6) (+ s 6))))
                           (overlay-put ov 'after-string "/*aft*/ ")))
                        ((= i 28)
                         (put-text-property (+ s 5) (+ s 10) 'display "REPLACED_STR"))
                        ((= i 29)
                         (put-text-property s (+ s 28) 'line-prefix ">> "))))
                     (setq i (1+ i))))
                 (setq truncate-lines nil))"#,
        )
        .unwrap();
        realize_test_gui_frame(&mut eval, frame);
        let display = crate::font::metrics::test_catalog::layout_engine();
        let mut query = crate::font::metrics::test_catalog::query_engine();
        eval.install_window_layout_query(move |eval, frame, window, scope| {
            match query.query_window_layout(eval, frame, window, scope) {
                Ok(query) => WindowLayoutQueryOutcome::Ready(query),
                Err(error) => WindowLayoutQueryOutcome::Failed(error),
            }
        })
        .expect("install the layout-query handler");
        (eval, frame, window, display)
    };

    let state_tuple = |eval: &mut neovm_core::emacs_core::Context| -> (i64, i64, i64) {
        let ws = eval
            .eval_str("(window-start)")
            .unwrap()
            .as_fixnum()
            .unwrap();
        let pt = eval.eval_str("(point)").unwrap().as_fixnum().unwrap();
        let col = eval
            .eval_str("(current-column)")
            .unwrap()
            .as_fixnum()
            .unwrap();
        (ws, pt, col)
    };

    let redisplay = |eval: &mut neovm_core::emacs_core::Context,
                     frame: neovm_core::window::FrameId,
                     display: &mut crate::engine::LayoutEngine| {
        display.layout_frame_rust(eval, frame);
        activate_last_engine_presentation(eval, display, frame);
    };

    // 1. GNU MOVE_TO_POS (src/window.c:6449, src/xdisp.c:11092-11103):
    //    BOL before-string with ws < pt captures preserve_x = 0 (not 72 after "/*hint*/ ").
    {
        let (mut eval, frame, _window, mut display) = setup();
        eval.eval_str(
            r#"(progn
                 (setq scroll-preserve-screen-position 'always scroll-margin 0)
                 (goto-char (point-min)) (forward-line 20)
                 (set-window-start nil (point) t)
                 (forward-line 5)
                 (set-window-point nil (point)))"#,
        )
        .unwrap();
        redisplay(&mut eval, frame, &mut display);
        eval.eval_str("(let ((noninteractive nil)) (scroll-down 1))")
            .unwrap();
        assert_eq!(
            state_tuple(&mut eval),
            (533, 673, 0),
            "BOL before-string with ws < pt must capture preserve_x = 0 like GNU MOVE_TO_POS"
        );
    }

    // 2. BOL before-string with ws < pt, scroll-up 1 onto mid-line before-string -> col 0.
    {
        let (mut eval, frame, _window, mut display) = setup();
        eval.eval_str(
            r#"(progn
                 (setq scroll-preserve-screen-position 'always scroll-margin 0)
                 (goto-char (point-min)) (forward-line 20)
                 (set-window-start nil (point) t)
                 (forward-line 5)
                 (set-window-point nil (point)))"#,
        )
        .unwrap();
        redisplay(&mut eval, frame, &mut display);
        eval.eval_str("(let ((noninteractive nil)) (scroll-up 1))")
            .unwrap();
        assert_eq!(
            state_tuple(&mut eval),
            (589, 729, 0),
            "BOL before-string scroll-up 1 must preserve col 0"
        );
    }

    // 3. ws == pt at BOL before-string -> init_iterator enters before-string (preserve_x = 72 = col 9),
    //    so scroll-down 1 lands at col 9, and scroll-up 1 with preserve=t lands at mid-line overlay anchor 735 (col 6).
    {
        let (mut eval, frame, _window, mut display) = setup();
        eval.eval_str(
            r#"(progn
                 (setq scroll-preserve-screen-position 'always scroll-margin 0)
                 (goto-char (point-min)) (forward-line 25)
                 (set-window-start nil (point) t)
                 (set-window-point nil (point)))"#,
        )
        .unwrap();
        redisplay(&mut eval, frame, &mut display);
        eval.eval_str("(let ((noninteractive nil)) (scroll-down 1))")
            .unwrap();
        assert_eq!(
            state_tuple(&mut eval),
            (673, 682, 9),
            "ws == pt at BOL before-string must capture x after before-string (col 9)"
        );

        eval.eval_str(
            r#"(progn
                 (setq scroll-preserve-screen-position t scroll-margin 0)
                 (goto-char (point-min)) (forward-line 25)
                 (set-window-start nil (point) t)
                 (set-window-point nil (point)))"#,
        )
        .unwrap();
        redisplay(&mut eval, frame, &mut display);
        eval.eval_str("(let ((noninteractive nil)) (scroll-up 1))")
            .unwrap();
        assert_eq!(
            state_tuple(&mut eval),
            (729, 735, 6),
            "scroll-up 1 with preserve=t into mid-line before-string must land on overlay anchor 735 (col 6)"
        );
    }

    // 4. BOL line-prefix (both ws < pt and ws == pt) captures preserve_x = 0.
    {
        let (mut eval, frame, _window, mut display) = setup();
        for ws_line in [20, 29] {
            eval.eval_str(&format!(
                r#"(progn
                     (setq scroll-preserve-screen-position 'always scroll-margin 0)
                     (goto-char (point-min)) (forward-line {ws_line})
                     (set-window-start nil (point) t)
                     (goto-char (point-min)) (forward-line 29)
                     (set-window-point nil (point)))"#
            ))
            .unwrap();
            redisplay(&mut eval, frame, &mut display);
            eval.eval_str("(let ((noninteractive nil)) (scroll-down 1))")
                .unwrap();
            assert_eq!(
                eval.eval_str("(current-column)").unwrap().as_fixnum(),
                Some(0),
                "BOL line-prefix (ws_line={ws_line}) must capture preserve_x = 0"
            );
        }
    }

    // 5. Mid-line display string start captures preserve_x at right edge of replacement (col 17 -> 766 col 9 on line 28).
    {
        let (mut eval, frame, _window, mut display) = setup();
        eval.eval_str(
            r#"(progn
                 (setq scroll-preserve-screen-position 'always scroll-margin 0)
                 (goto-char (point-min)) (forward-line 20)
                 (set-window-start nil (point) t)
                 (forward-line 8) (forward-char 5)
                 (set-window-point nil (point)))"#,
        )
        .unwrap();
        redisplay(&mut eval, frame, &mut display);
        eval.eval_str("(let ((noninteractive nil)) (scroll-down 1))")
            .unwrap();
        assert_eq!(
            state_tuple(&mut eval),
            (533, 766, 9),
            "mid-line display property must capture preserve_x after the display replacement string"
        );
    }

    // 6. vertical-motion (col . 1) onto mid-line before-string and mid-line after-string
    //    must land on the overlay anchor across every visual column inside the overlay string.
    {
        let (mut eval, frame, _window, mut display) = setup();
        eval.eval_str(
            r#"(progn
                 (goto-char (point-min)) (forward-line 20)
                 (set-window-start nil (point) t)
                 (set-window-point nil (point)))"#,
        )
        .unwrap();
        redisplay(&mut eval, frame, &mut display);
        for (start_line, expected_anchor) in [(25, 735_i64), (26, 763_i64)] {
            for col in [6, 7, 9, 13, 14] {
                eval.eval_str(&format!(
                    "(progn (goto-char (point-min)) (forward-line {start_line}) (let ((noninteractive nil)) (vertical-motion (cons {col} 1))))"
                ))
                .unwrap();
                assert_eq!(
                    eval.eval_str("(point)").unwrap().as_fixnum(),
                    Some(expected_anchor),
                    "vertical-motion ({col} . 1) from line {start_line} must land on overlay anchor {expected_anchor}"
                );
            }
        }
    }

    // 7. pos-visible-in-window-p at BOL before-string still reports post-before-string x,
    //    while window-text-pixel-size from BOL includes the before-string width.
    {
        let (mut eval, frame, _window, mut display) = setup();
        eval.eval_str(
            r#"(progn
                 (goto-char (point-min)) (forward-line 20)
                 (set-window-start nil (point) t)
                 (forward-line 5)
                 (set-window-point nil (point)))"#,
        )
        .unwrap();
        redisplay(&mut eval, frame, &mut display);
        let vis_x = eval
            .eval_str("(let ((noninteractive nil)) (car (pos-visible-in-window-p 701 nil t)))")
            .unwrap()
            .as_fixnum()
            .unwrap();
        assert!(
            vis_x > 0,
            "pos-visible-in-window-p at BOL before-string must stay past before-string, got {vis_x}"
        );
        let wtps_plain = eval
            .eval_str("(let ((noninteractive nil)) (car (window-text-pixel-size nil 673 678)))")
            .unwrap()
            .as_fixnum()
            .unwrap();
        let wtps_with_bs = eval
            .eval_str("(let ((noninteractive nil)) (car (window-text-pixel-size nil 701 706)))")
            .unwrap()
            .as_fixnum()
            .unwrap();
        assert!(
            wtps_with_bs > wtps_plain,
            "window-text-pixel-size from BOL with before-string ({wtps_with_bs}) must exceed plain line ({wtps_plain})"
        );
    }
}

#[test]
fn display_line_numbers_inline_overlay_and_prefix_match_painted_glyph_x() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("issue-911-lnum-overlay", 1200, 600, buffer);
    let window = eval
        .frame_manager()
        .get(frame)
        .expect("frame")
        .selected_window;
    eval.frame_manager_mut()
        .get_mut(frame)
        .expect("frame")
        .window_system = Some(Value::symbol("neomacs"));
    let mut display = LayoutEngine::new_without_font_metrics();
    let mut query = WindowLayoutQueryEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");

    eval.eval_str(
        r#"(progn
             (erase-buffer)
             (let ((i 1))
               (while (<= i 20)
                 (insert (format "    // comment line %d\n" i))
                 (setq i (1+ i))))
             ;; Line 21: plain
             (insert "    let mut f: BTreeMap<i32, Vec<u64>> = std::collections::BTreeMap::new();\n")
             ;; Line 22: 3 inline before-string overlays (inlay hints)
             (let ((l (point)))
               (insert "    let mut f: BTreeMap<i32, Vec<u64>> = std::collections::BTreeMap::new();\n")
               (let ((specs (list (cons (+ l 24) "K: ")
                                  (cons (+ l 29) "V: ")
                                  (cons (+ l 33) "T: "))))
                 (while specs
                   (let* ((spec (car specs))
                          (ov (make-overlay (car spec) (car spec))))
                     (overlay-put ov 'before-string (cdr spec)))
                   (setq specs (cdr specs)))))
             ;; Line 23: inline after-string overlay
             (let ((l (point)))
               (insert "    let mut f: BTreeMap<i32, Vec<u64>> = std::collections::BTreeMap::new();\n")
               (let ((ov (make-overlay (+ l 24) (+ l 24))))
                 (overlay-put ov 'after-string "A: ")))
             ;; Line 24: line-prefix string
             (let ((l (point)))
               (insert "    let mut f: BTreeMap<i32, Vec<u64>> = std::collections::BTreeMap::new();\n")
               (put-text-property l (point) 'line-prefix "LP: "))
             ;; Line 25: line-prefix stretch space
             (let ((l (point)))
               (insert "    let mut f: BTreeMap<i32, Vec<u64>> = std::collections::BTreeMap::new();\n")
               (put-text-property l (point) 'line-prefix '(space :width 3)))
             ;; Line 26: invisible span with ellipsis
             (let ((l (point)))
               (insert "    let mut f: BTreeMap<i32, Vec<u64>> = std::collections::BTreeMap::new();\n")
               (setq buffer-invisibility-spec '((inv911 . t)))
               (let ((ov (make-overlay (+ l 10) (+ l 20))))
                 (overlay-put ov 'invisible 'inv911)))
             (setq display-line-numbers t)
             (setq truncate-lines nil)
             (goto-char (point-min))
             (set-window-start nil (point-min) t))"#,
    )
    .expect("setup #911 buffer");

    // Check both routed (point on line 1) and unrouted (point on target line) renders.
    for point_on_target in [false, true] {
        for ln in 21..=26 {
            eval.eval_str(&format!(
                "(progn (goto-char (point-min)) (forward-line {}) (set-window-point nil (point)))",
                if point_on_target { ln - 1 } else { 0 }
            ))
            .unwrap();
            display.layout_frame_rust(&mut eval, frame);
            activate_last_engine_presentation(&mut eval, &display, frame);

            let owner = neomacs_display_protocol::types::DisplayWindowId::new(window.0 as i64);
            let row = &display.retained_window_matrices[&owner].matrix.rows[ln - 1];
            let mut painted_semi = None;
            let mut acc_x = 0.0_f32;
            // A posn's column counts glyphs. A stretch is one glyph however
            // wide it is: GNU 31.1 prints column 79 for line 25.
            let mut col = 0_i64;
            for glyph in &row.glyphs[1] {
                if matches!(
                    glyph.glyph_type,
                    neomacs_display_protocol::glyph_matrix::GlyphType::Char { ch: ';' }
                ) {
                    painted_semi = Some((acc_x.round() as i64, col));
                    break;
                }
                acc_x += glyph.pixel_width;
                col += i64::from(!glyph.padding);
            }
            let (painted_semi_x, painted_semi_col) = painted_semi.unwrap_or_else(|| {
                panic!("line {ln} (point_on_target={point_on_target}) must paint ';'")
            });
            let painted_eol_x = painted_semi_x + 8;

            let check = eval
                .eval_str(&format!(
                    r#"(let ((noninteractive nil))
                         (save-excursion
                           (goto-char (point-min))
                           (forward-line {})
                           (let* ((eol (line-end-position))
                                  (semi (1- eol))
                                  (p-semi (posn-at-point semi))
                                  (p-eol (posn-at-point eol))
                                  (x-semi (car (nth 2 p-semi)))
                                  (y-semi (cdr (nth 2 p-semi)))
                                  (col-semi (car (nth 6 p-semi)))
                                  (x-eol (car (nth 2 p-eol)))
                                  (hit-semi (nth 1 (posn-at-x-y {} y-semi)))
                                  (hit-after-semi (nth 1 (posn-at-x-y {} y-semi)))
                                  (hit-blank (nth 1 (posn-at-x-y {} y-semi))))
                             (list (= x-semi {})
                                   (= x-eol {})
                                   (= col-semi {})
                                   (= hit-semi semi)
                                   (= hit-after-semi eol)
                                   (= hit-blank eol)
                                   (list x-semi x-eol col-semi hit-semi hit-after-semi hit-blank semi eol)))))"#,
                    ln - 1,
                    painted_semi_x + 1,
                    painted_eol_x + 1,
                    painted_eol_x + 24,
                    painted_semi_x,
                    painted_eol_x,
                    painted_semi_col,
                ))
                .expect("posn check");
            let printed = neovm_core::emacs_core::print::print_value(&check);
            assert!(
                printed.starts_with("(t t t t t t "),
                "line {ln} (point_on_target={point_on_target}) mismatch vs painted semi_x={painted_semi_x}: {printed}"
            );
        }
    }
}

#[test]
fn scroll_down_gui_uses_single_backward_measurement_walk_on_magit_diff() {
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};
    use neovm_core::window::{FrameDisplayIdentity, WindowLayoutQueryScope};
    use std::cell::RefCell;
    use std::rc::Rc;

    let (mut eval, frame, _buf_id, _window) = incr_editing_frame("", 800, 680);
    realize_test_gui_frame(&mut eval, frame);
    let identity = GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::X11);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .set_display_identity(FrameDisplayIdentity::Graphical(identity.clone()));

    eval.eval_str(
        r#"(progn
             (erase-buffer)
             (setq mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   truncate-lines nil)
             (let ((file 0))
               (while (< file 12)
                 (let ((fstart (point)))
                   (insert (format "modified   crates/mod_%02d/file.rs\n" file))
                   (put-text-property fstart (point) 'face '(:weight bold))
                   (let ((hunk 0))
                     (while (< hunk 2)
                       (let ((hstart (point)))
                         (insert (format "@@ -%d,18 +%d,20 @@ fn work_%02d_%d()\n"
                                         (* file 20) (* file 20) file hunk))
                         (let ((i 0))
                           (while (< i 18)
                             (let ((ls (point)))
                               (insert (format "%s    let row_%02d = snapshot.row_geometry(%d, %d);\n"
                                               (if (= (% i 3) 0) "+" (if (= (% i 3) 1) "-" " "))
                                               i file i))
                               (if (< (% i 3) 2)
                                   (let ((ov (make-overlay (+ ls 9) (+ ls 16))))
                                     (overlay-put ov 'face '(:weight bold)))))
                             (setq i (+ i 1))))
                         (let ((hov (make-overlay hstart (point))))
                           (overlay-put hov 'magit-hunk t)))
                       (setq hunk (+ hunk 1))))
                   (let ((fov (make-overlay fstart (point))))
                     (overlay-put fov 'magit-file file)))
                 (setq file (+ file 1))))
             (goto-char (point-min))
             (set-window-start nil (point-min) t))"#,
    )
    .expect("setup synthetic magit buffer");

    let mut display = crate::font::metrics::test_catalog::layout_engine();
    display.set_display_identity(identity.clone());
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);

    let body_rows = eval
        .eval_str("(window-body-height)")
        .unwrap()
        .as_fixnum()
        .unwrap() as usize;
    assert!(body_rows >= 30, "expected >=30 body rows, got {body_rows}");

    let recorded: Rc<RefCell<Vec<(WindowLayoutQueryScope, usize)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let sink = recorded.clone();
    let mut query_engine = crate::font::metrics::test_catalog::query_engine();
    query_engine.set_display_identity(identity);
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query_engine.query_window_layout(eval, frame, window, scope) {
            Ok(query) => {
                let rows = query.geometry().map_or(0, |g| g.rows.len());
                sink.borrow_mut().push((scope, rows));
                WindowLayoutQueryOutcome::Ready(query)
            }
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install layout query");

    for _ in 0..8 {
        eval.eval_str("(let ((noninteractive nil)) (scroll-up nil))")
            .unwrap();
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
    }

    for step in 0..8 {
        recorded.borrow_mut().clear();
        eval.eval_str("(let ((noninteractive nil)) (scroll-down nil))")
            .unwrap();
        let calls = recorded.borrow().clone();
        let total_queries = calls.len();
        let total_rows: usize = calls.iter().map(|(_, r)| *r).sum();
        assert!(
            total_queries == 1,
            "scroll-down step {step} should need 1 total offscreen query (backward walk reused for candidate point), got {total_queries}: {calls:?}"
        );
        assert!(
            total_rows <= body_rows + 4,
            "scroll-down step {step} laid out {total_rows} total rows (budget <= {} = body_rows({body_rows}) + 4): {calls:?}",
            body_rows + 4
        );
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
    }
    let final_start = eval
        .eval_str("(window-start)")
        .unwrap()
        .as_fixnum()
        .unwrap();
    assert_eq!(
        final_start, 1,
        "8 scroll-up + 8 scroll-down should return to point-min"
    );
}

#[test]
fn scroll_down_gui_collapsed_invisible_section_bounds_backward_queries_and_rows() {
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};
    use neovm_core::window::{FrameDisplayIdentity, WindowLayoutQueryScope};
    use std::cell::RefCell;
    use std::rc::Rc;

    let (mut eval, frame, _buf_id, _window) = incr_editing_frame("", 800, 680);
    realize_test_gui_frame(&mut eval, frame);
    let identity = GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::X11);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .set_display_identity(FrameDisplayIdentity::Graphical(identity.clone()));

    eval.eval_str(
        r#"(progn
             (erase-buffer)
             (setq mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   truncate-lines nil)
             (set (make-local-variable 'buffer-invisibility-spec) '((magit-section . t) t))
             (let ((file 0))
               (while (< file 16)
                 (let ((collapsed (= (% file 3) 1)))
                   (insert (format "modified   crates/mod_%02d/collapsed_%s.rs\n"
                                   file (if collapsed "yes" "no")))
                   (let ((body-start (point))
                         (i 0))
                     (while (< i 24)
                       (insert (format "     line %02d of file %02d payload\n" i file))
                       (setq i (+ i 1)))
                     (if collapsed
                         (let ((iov (make-overlay (- body-start 1) (point))))
                           (overlay-put iov 'invisible 'magit-section)))))
                 (setq file (+ file 1))))
             (goto-char (point-min))
             (set-window-start nil (point-min) t))"#,
    )
    .expect("setup collapsed buffer");

    let mut display = crate::font::metrics::test_catalog::layout_engine();
    display.set_display_identity(identity.clone());
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);

    let body_rows = eval
        .eval_str("(window-body-height)")
        .unwrap()
        .as_fixnum()
        .unwrap() as usize;

    let recorded: Rc<RefCell<Vec<(WindowLayoutQueryScope, usize)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let sink = recorded.clone();
    let mut query_engine = crate::font::metrics::test_catalog::query_engine();
    query_engine.set_display_identity(identity);
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query_engine.query_window_layout(eval, frame, window, scope) {
            Ok(query) => {
                let rows = query.geometry().map_or(0, |g| g.rows.len());
                sink.borrow_mut().push((scope, rows));
                WindowLayoutQueryOutcome::Ready(query)
            }
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install layout query");

    for _ in 0..6 {
        eval.eval_str("(let ((noninteractive nil)) (scroll-up nil))")
            .unwrap();
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
    }

    for step in 0..6 {
        recorded.borrow_mut().clear();
        eval.eval_str("(let ((noninteractive nil)) (scroll-down nil))")
            .unwrap();
        let calls = recorded.borrow().clone();
        let backward_calls: Vec<_> = calls
            .iter()
            .filter(|(s, _)| {
                matches!(
                    s,
                    WindowLayoutQueryScope::PixelsUntil { .. }
                        | WindowLayoutQueryScope::PixelsGeometryUntil { .. }
                )
            })
            .collect();
        let backward_queries = backward_calls.len();
        let backward_rows: usize = backward_calls.iter().map(|(_, r)| *r).sum();
        assert!(
            (1..=2).contains(&backward_queries),
            "collapsed scroll-down step {step} should need 1..=2 backward walks (1 walk + at most 1 correction), got {backward_queries}: {calls:?}"
        );
        assert!(
            backward_rows <= body_rows + 8,
            "collapsed scroll-down step {step} laid out {backward_rows} backward rows (budget <= {} = body_rows({body_rows}) + 8): {calls:?}",
            body_rows + 8
        );
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
    }
    let final_start = eval
        .eval_str("(window-start)")
        .unwrap()
        .as_fixnum()
        .unwrap();
    assert_eq!(
        final_start, 1,
        "6 scroll-up + 6 scroll-down across collapsed sections should return to point-min"
    );
}

#[test]
fn scroll_gui_with_display_line_numbers_reuses_snapshot_when_width_unchanged() {
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};
    use neovm_core::window::{FrameDisplayIdentity, WindowLayoutQueryScope};
    use std::cell::RefCell;
    use std::rc::Rc;

    let (mut eval, frame, _buf_id, _window) = incr_editing_frame("", 800, 680);
    realize_test_gui_frame(&mut eval, frame);
    let identity = GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::X11);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .set_display_identity(FrameDisplayIdentity::Graphical(identity.clone()));

    eval.eval_str(
        r#"(progn
             (erase-buffer)
             (setq mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   truncate-lines nil
                   display-line-numbers t
                   display-line-numbers-current-absolute t)
             (let ((i 1))
               (while (<= i 600)
                 (insert (format "line %04d: steady width line-number scroll test payload\n" i))
                 (setq i (+ i 1))))
             ;; Start at line 150 so both old and new starts stay in 3-digit (100..999) width.
             (goto-char (point-min))
             (forward-line 149)
             (set-window-point nil (point))
             (set-window-start nil (point) t))"#,
    )
    .expect("setup line-number buffer");

    let mut display = crate::font::metrics::test_catalog::layout_engine();
    display.set_display_identity(identity.clone());
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);

    let body_rows = eval
        .eval_str("(window-body-height)")
        .unwrap()
        .as_fixnum()
        .unwrap() as usize;

    let recorded: Rc<RefCell<Vec<(WindowLayoutQueryScope, usize)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let sink = recorded.clone();
    let mut query_engine = crate::font::metrics::test_catalog::query_engine();
    query_engine.set_display_identity(identity);
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query_engine.query_window_layout(eval, frame, window, scope) {
            Ok(query) => {
                let rows = query.geometry().map_or(0, |g| g.rows.len());
                sink.borrow_mut().push((scope, rows));
                WindowLayoutQueryOutcome::Ready(query)
            }
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install layout query");

    let start_before = eval
        .eval_str("(window-start)")
        .unwrap()
        .as_fixnum()
        .unwrap();
    for step in 0..5 {
        recorded.borrow_mut().clear();
        eval.eval_str("(let ((noninteractive nil)) (scroll-up nil))")
            .unwrap();
        let calls = recorded.borrow().clone();
        assert_eq!(
            calls.len(),
            0,
            "scroll-up with unchanged line-number width step {step} must perform 0 offscreen queries: {calls:?}"
        );
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
    }

    for step in 0..5 {
        recorded.borrow_mut().clear();
        eval.eval_str("(let ((noninteractive nil)) (scroll-down nil))")
            .unwrap();
        let calls = recorded.borrow().clone();
        let total_rows: usize = calls.iter().map(|(_, r)| *r).sum();
        assert_eq!(
            calls.len(),
            1,
            "scroll-down with unchanged line-number width step {step} must perform 1 offscreen query: {calls:?}"
        );
        assert!(
            total_rows <= body_rows + 4,
            "scroll-down step {step} laid out {total_rows} rows (budget <= {}): {calls:?}",
            body_rows + 4
        );
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
    }
    let start_after = eval
        .eval_str("(window-start)")
        .unwrap()
        .as_fixnum()
        .unwrap();
    assert_eq!(start_after, start_before);
}

#[test]
fn scroll_up_gui_with_display_line_numbers_remeasures_across_digit_boundary() {
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};
    use neovm_core::window::{FrameDisplayIdentity, WindowLayoutQueryScope};
    use std::cell::RefCell;
    use std::rc::Rc;

    let (mut eval, frame, _buf_id, _window) = incr_editing_frame("", 400, 340);
    realize_test_gui_frame(&mut eval, frame);
    let identity = GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::X11);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .set_display_identity(FrameDisplayIdentity::Graphical(identity.clone()));

    eval.eval_str(
        r#"(progn
             (erase-buffer)
             (setq mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   truncate-lines nil
                   display-line-numbers t
                   display-line-numbers-current-absolute t)
             (let ((i 1))
               (while (<= i 300)
                 (insert (format "line %03d: 0123456789abcdefghijklmnopqrstuvwxyz\n" i))
                 (setq i (+ i 1))))
             (goto-char (point-min))
             (forward-line 59)
             (set-window-point nil (point))
             (set-window-start nil (point) t))"#,
    )
    .expect("setup digit-boundary buffer");

    let mut display = crate::font::metrics::test_catalog::layout_engine();
    display.set_display_identity(identity.clone());
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);

    let recorded: Rc<RefCell<Vec<WindowLayoutQueryScope>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = recorded.clone();
    let mut query_engine = crate::font::metrics::test_catalog::query_engine();
    query_engine.set_display_identity(identity);
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        sink.borrow_mut().push(scope);
        match query_engine.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install layout query");

    let mut prev_cols = eval
        .frame_manager()
        .get(frame)
        .unwrap()
        .redisplay_snapshot(eval.frame_manager().get(frame).unwrap().selected_window)
        .unwrap()
        .line_number_cols;
    let mut saw_boundary_remeasure = false;
    for _ in 0..10 {
        recorded.borrow_mut().clear();
        eval.eval_str("(let ((noninteractive nil)) (scroll-up nil))")
            .unwrap();
        let calls = recorded.borrow().clone();
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
        let next_cols = eval
            .frame_manager()
            .get(frame)
            .unwrap()
            .redisplay_snapshot(eval.frame_manager().get(frame).unwrap().selected_window)
            .unwrap()
            .line_number_cols;
        if next_cols != prev_cols {
            assert!(
                calls.iter().any(|s| matches!(
                    s,
                    WindowLayoutQueryScope::Pixels { .. }
                        | WindowLayoutQueryScope::PixelsGeometry { .. }
                )),
                "crossing line-number digit boundary ({prev_cols} -> {next_cols}) must re-measure: {calls:?}"
            );
            saw_boundary_remeasure = true;
        }
        prev_cols = next_cols;
    }
    assert!(
        saw_boundary_remeasure,
        "test must cross a line-number digit boundary (final cols={prev_cols})"
    );
}

#[test]
fn scroll_down_tty_reuses_backward_walk_for_screen_line_viewport() {
    use neovm_core::window::WindowLayoutQueryScope;
    use std::cell::RefCell;
    use std::rc::Rc;

    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("tty-scroll", 100, 40, buffer);
    {
        let f = eval.frame_manager_mut().get_mut(frame).unwrap();
        f.window_system = None;
        f.char_width = 1.0;
        f.char_height = 1.0;
    }
    eval.frame_manager_mut().select_frame(frame);
    eval.eval_str(
        r#"(progn
             (erase-buffer)
             (setq mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   truncate-lines nil
                   scroll-preserve-screen-position nil)
             (let ((i 1))
               (while (<= i 400)
                 (insert (format "line %04d: tty scroll-down single-walk test payload\n" i))
                 (setq i (+ i 1))))
             (goto-char (point-min))
             (set-window-point nil (point))
             (set-window-start nil (point-min) t))"#,
    )
    .expect("setup tty buffer");

    let mut display = crate::font::metrics::test_catalog::layout_engine();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);

    let recorded: Rc<RefCell<Vec<WindowLayoutQueryScope>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = recorded.clone();
    let mut query_engine = crate::font::metrics::test_catalog::query_engine();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        sink.borrow_mut().push(scope);
        match query_engine.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install layout query");

    for _ in 0..6 {
        eval.eval_str("(let ((noninteractive nil)) (scroll-up nil))")
            .unwrap();
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
    }

    for step in 0..6 {
        recorded.borrow_mut().clear();
        eval.eval_str("(let ((noninteractive nil)) (scroll-down nil))")
            .unwrap();
        let calls = recorded.borrow().clone();
        let rows_queries = calls
            .iter()
            .filter(|s| {
                matches!(
                    s,
                    WindowLayoutQueryScope::Rows { .. }
                        | WindowLayoutQueryScope::RowsUntil { .. }
                        | WindowLayoutQueryScope::RowGeometry { .. }
                        | WindowLayoutQueryScope::RowGeometryUntil { .. }
                )
            })
            .count();
        assert_eq!(
            rows_queries, 1,
            "tty scroll-down step {step} must perform exactly 1 Rows query (reusing backward walk for viewport check), got {rows_queries}: {calls:?}"
        );
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
    }
    let final_start = eval
        .eval_str("(window-start)")
        .unwrap()
        .as_fixnum()
        .unwrap();
    assert_eq!(
        final_start, 1,
        "6 scroll-up + 6 scroll-down on tty must return to point-min"
    );
}

#[test]
fn offscreen_gui_walk_resolves_face_metrics_handle_once_per_face_run() {
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};
    use neovm_core::window::{FrameDisplayIdentity, WindowLayoutQueryScope};
    use std::num::NonZeroUsize;

    let (mut eval, frame, _buf_id, window) = incr_editing_frame("", 800, 680);
    realize_test_gui_frame(&mut eval, frame);
    let identity = GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::X11);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .set_display_identity(FrameDisplayIdentity::Graphical(identity.clone()));

    eval.eval_str(
        r#"(progn
             (erase-buffer)
             (setq mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   truncate-lines nil)
             (let ((i 0))
               (while (< i 120)
                 (let ((ls (point)))
                   (insert (format "%s    let metric_%03d = snapshot.row_geometry_at(frame_id, window_id, %d, 100);\n"
                                   (if (= (% i 3) 0) "+" (if (= (% i 3) 1) "-" " "))
                                   i i))
                   (if (= (% i 3) 0)
                       (put-text-property ls (point) 'face '(:weight bold)))
                   (if (= (% i 3) 1)
                       (let ((ov (make-overlay (+ ls 9) (+ ls 19))))
                         (overlay-put ov 'face '(:weight bold)))))
                 (setq i (+ i 1))))
             (goto-char (point-min))
             (set-window-point nil (point))
             (set-window-start nil (point-min) t))"#,
    )
    .expect("setup offscreen walk buffer");

    let mut query_engine = crate::font::metrics::test_catalog::query_engine();
    query_engine.set_display_identity(identity);

    let mut line_starts: Vec<i64> = Vec::new();
    for line in 0..25 {
        let pos = eval
            .eval_str(&format!(
                "(save-excursion (goto-char (point-min)) (forward-line {line}) (point))"
            ))
            .unwrap()
            .as_fixnum()
            .unwrap();
        line_starts.push(pos);
    }

    let make_scope = |start_pos: i64| WindowLayoutQueryScope::PixelsUntil {
        start: neovm_core::buffer::LispCharPos1::new(start_pos),
        height: NonZeroUsize::new(1280).unwrap(),
        stop_after: neovm_core::buffer::LispCharPos1::new(start_pos + 3200),
    };

    // Warm caches once so we measure steady-state offscreen walk key builds.
    let _ = query_engine
        .query_window_layout(&mut eval, frame, window, make_scope(line_starts[0]))
        .expect("warmup query");

    crate::font::metrics::reset_metrics_cache_key_style_builds();
    for &start_pos in &line_starts[1..21] {
        let query = query_engine
            .query_window_layout(&mut eval, frame, window, make_scope(start_pos))
            .expect("offscreen walk");
        assert!(query.geometry().unwrap().rows.len() >= 30);
    }
    let key_builds = crate::font::metrics::metrics_cache_key_style_builds();
    // 20 walks * ~35 rows * ~75 chars = ~52,500 chars; previously ~105,000+
    // MetricsCacheKey::with_face_style rebuilds. With per-face-run handle
    // caching + inline MRU, steady-state offscreen walks must do zero
    // per-character key rebuilds (only face-realization / non-ASCII queries).
    assert!(
        key_builds <= 200,
        "offscreen GUI walk rebuilt MetricsCacheKey {key_builds} times across 20 walks (expected <= 200)"
    );
}

#[test]
fn scroll_down_gui_burst_carries_spliced_viewport_in_one_walk_per_scroll() {
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};
    use neovm_core::window::{FrameDisplayIdentity, WindowLayoutQueryScope};
    use std::cell::RefCell;
    use std::rc::Rc;

    let (mut eval, frame, _buf_id, _window) = incr_editing_frame("", 800, 680);
    realize_test_gui_frame(&mut eval, frame);
    let identity = GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::X11);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .set_display_identity(FrameDisplayIdentity::Graphical(identity.clone()));

    eval.eval_str(
        r#"(progn
             (erase-buffer)
             (setq mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   truncate-lines nil
                   scroll-preserve-screen-position nil)
             (let ((i 1))
               (while (<= i 400)
                 (insert (format "line %04d: gui burst scroll-down carry-forward payload text\n" i))
                 (setq i (+ i 1))))
             (goto-char (point-min))
             (set-window-point nil (point))
             (set-window-start nil (point-min) t))"#,
    )
    .expect("setup gui burst buffer");

    let mut display = crate::font::metrics::test_catalog::layout_engine();
    display.set_display_identity(identity.clone());
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);

    let recorded: Rc<RefCell<Vec<WindowLayoutQueryScope>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = recorded.clone();
    let mut query_engine = crate::font::metrics::test_catalog::query_engine();
    query_engine.set_display_identity(identity);
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        sink.borrow_mut().push(scope);
        match query_engine.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install layout query");

    // Advance 6 pages with redisplay so we start deep in the buffer with a
    // fresh presentation, then run 6 consecutive scroll-downs with NO redisplay
    // between them (key-repeat / burst).
    for _ in 0..6 {
        eval.eval_str("(let ((noninteractive nil)) (scroll-up nil))")
            .unwrap();
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
    }

    for step in 0..6 {
        recorded.borrow_mut().clear();
        eval.eval_str("(let ((noninteractive nil)) (scroll-down nil))")
            .unwrap();
        let calls = recorded.borrow().clone();
        assert_eq!(
            calls.len(),
            1,
            "GUI burst scroll-down step {step} must perform 1 walk by carrying forward the spliced viewport, got {}: {calls:?}",
            calls.len()
        );
    }
    let final_start = eval
        .eval_str("(window-start)")
        .unwrap()
        .as_fixnum()
        .unwrap();
    assert_eq!(
        final_start, 1,
        "6 scroll-up + 6 burst scroll-down on GUI must return to point-min"
    );
}

#[test]
fn scroll_up_gui_burst_preserve_carries_candidate_viewport_in_one_walk_per_scroll() {
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};
    use neovm_core::window::{FrameDisplayIdentity, WindowLayoutQueryScope};
    use std::cell::RefCell;
    use std::rc::Rc;

    let (mut eval, frame, _buf_id, _window) = incr_editing_frame("", 800, 680);
    realize_test_gui_frame(&mut eval, frame);
    let identity = GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::X11);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .set_display_identity(FrameDisplayIdentity::Graphical(identity.clone()));

    eval.eval_str(
        r#"(progn
             (erase-buffer)
             (setq mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   truncate-lines nil
                   scroll-preserve-screen-position t)
             (let ((i 1))
               (while (<= i 400)
                 (insert (format "line %04d: gui burst scroll-up preserve payload text\n" i))
                 (setq i (+ i 1))))
             (goto-char (point-min))
             (forward-line 12)
             (set-window-point nil (point))
             (set-window-start nil (point-min) t))"#,
    )
    .expect("setup gui preserve burst buffer");

    let mut display = crate::font::metrics::test_catalog::layout_engine();
    display.set_display_identity(identity.clone());
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);

    let recorded: Rc<RefCell<Vec<WindowLayoutQueryScope>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = recorded.clone();
    let mut query_engine = crate::font::metrics::test_catalog::query_engine();
    query_engine.set_display_identity(identity);
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        sink.borrow_mut().push(scope);
        match query_engine.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install layout query");

    // 6 consecutive scroll-ups with scroll-preserve-screen-position=t and NO
    // redisplay between them. Each scroll lays out the new candidate viewport
    // once and carries it forward so the next scroll avoids re-measuring it.
    for step in 0..6 {
        recorded.borrow_mut().clear();
        eval.eval_str("(let ((noninteractive nil) (last-command 'scroll-up)) (scroll-up nil))")
            .unwrap();
        let calls = recorded.borrow().clone();
        assert!(
            calls.len() <= 1,
            "GUI burst scroll-up (preserve=t) step {step} must perform <= 1 walk by carrying forward the candidate viewport, got {}: {calls:?}",
            calls.len()
        );
    }
}

#[test]
fn scroll_down_tty_burst_carries_spliced_viewport_in_one_walk_per_scroll() {
    use neovm_core::window::WindowLayoutQueryScope;
    use std::cell::RefCell;
    use std::rc::Rc;

    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("tty-burst", 100, 40, buffer);
    {
        let f = eval.frame_manager_mut().get_mut(frame).unwrap();
        f.window_system = None;
        f.char_width = 1.0;
        f.char_height = 1.0;
    }
    eval.frame_manager_mut().select_frame(frame);
    eval.eval_str(
        r#"(progn
             (erase-buffer)
             (setq mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   truncate-lines nil
                   scroll-preserve-screen-position nil)
             (let ((i 1))
               (while (<= i 400)
                 (insert (format "line %04d: tty burst scroll-down carry-forward payload\n" i))
                 (setq i (+ i 1))))
             (goto-char (point-min))
             (set-window-point nil (point))
             (set-window-start nil (point-min) t))"#,
    )
    .expect("setup tty burst buffer");

    let mut display = crate::font::metrics::test_catalog::layout_engine();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);

    let recorded: Rc<RefCell<Vec<WindowLayoutQueryScope>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = recorded.clone();
    let mut query_engine = crate::font::metrics::test_catalog::query_engine();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        sink.borrow_mut().push(scope);
        match query_engine.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install layout query");

    for _ in 0..6 {
        eval.eval_str("(let ((noninteractive nil)) (scroll-up nil))")
            .unwrap();
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
    }

    for step in 0..6 {
        recorded.borrow_mut().clear();
        eval.eval_str("(let ((noninteractive nil)) (scroll-down nil))")
            .unwrap();
        let calls = recorded.borrow().clone();
        assert_eq!(
            calls.len(),
            1,
            "TTY burst scroll-down step {step} must perform 1 walk by carrying forward the spliced viewport, got {}: {calls:?}",
            calls.len()
        );
    }
    let final_start = eval
        .eval_str("(window-start)")
        .unwrap()
        .as_fixnum()
        .unwrap();
    assert_eq!(
        final_start, 1,
        "6 scroll-up + 6 burst scroll-down on tty must return to point-min"
    );
}

#[test]
fn scroll_up_tty_burst_runs_one_walk_per_scroll() {
    use neovm_core::window::WindowLayoutQueryScope;
    use std::cell::RefCell;
    use std::rc::Rc;

    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("tty-up-burst", 100, 40, buffer);
    {
        let f = eval.frame_manager_mut().get_mut(frame).unwrap();
        f.window_system = None;
        f.char_width = 1.0;
        f.char_height = 1.0;
    }
    eval.frame_manager_mut().select_frame(frame);
    eval.eval_str(
        r#"(progn
             (erase-buffer)
             (setq mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   truncate-lines nil
                   scroll-preserve-screen-position nil)
             (let ((i 1))
               (while (<= i 400)
                 (insert (format "line %04d: tty burst scroll-up single-walk payload\n" i))
                 (setq i (+ i 1))))
             (goto-char (point-min))
             (set-window-point nil (point))
             (set-window-start nil (point-min) t))"#,
    )
    .expect("setup tty up burst buffer");

    let mut display = crate::font::metrics::test_catalog::layout_engine();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);

    let recorded: Rc<RefCell<Vec<WindowLayoutQueryScope>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = recorded.clone();
    let mut query_engine = crate::font::metrics::test_catalog::query_engine();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        sink.borrow_mut().push(scope);
        match query_engine.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install layout query");

    for step in 0..6 {
        recorded.borrow_mut().clear();
        eval.eval_str("(let ((noninteractive nil)) (scroll-up nil))")
            .unwrap();
        let calls = recorded.borrow().clone();
        assert!(
            calls.len() <= 1,
            "TTY burst scroll-up step {step} must perform <= 1 walk (no Position query when point == window-start), got {}: {calls:?}",
            calls.len()
        );
    }
}

#[test]
fn scroll_down_tty_wrapped_lines_avoids_doubling_retry_via_rows_until() {
    use neovm_core::window::WindowLayoutQueryScope;
    use std::cell::RefCell;
    use std::rc::Rc;

    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("tty-down-linenum-wrap", 100, 40, buffer);
    {
        let f = eval.frame_manager_mut().get_mut(frame).unwrap();
        f.window_system = None;
        f.char_width = 1.0;
        f.char_height = 1.0;
    }
    eval.frame_manager_mut().select_frame(frame);
    // Match #914's display-line-numbers + wrapped `@@` hunk headers:
    // ~10% of lines wrap to 2 display rows at 94-col text width (100 - 6 gutter).
    eval.eval_str(
        r#"(progn
             (erase-buffer)
             (setq mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   truncate-lines nil
                   display-line-numbers t
                   scroll-preserve-screen-position nil)
             (let ((i 1))
               (while (<= i 450)
                 (if (= (mod i 12) 0)
                     (insert (format "@@ -%d,28 +%d,30 @@ fn layout_window_rows_%03d(ctx: &mut Context, frame: FrameId) -> Result<bool>\n" i i i))
                   (insert (format "     let row_state_%03d = snapshot.row_geometry_at(frame_id, window_id, %d, %d);\n" i i i)))
                 (setq i (+ i 1))))
             (goto-char (point-min))
             (set-window-point nil (point))
             (set-window-start nil (point-min) t))"#,
    )
    .expect("setup wrapped linenum tty buffer");

    let mut display = crate::font::metrics::test_catalog::layout_engine();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);

    let recorded: Rc<RefCell<Vec<(WindowLayoutQueryScope, usize)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let sink = recorded.clone();
    let mut query_engine = crate::font::metrics::test_catalog::query_engine();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        let outcome = match query_engine.query_window_layout(eval, frame, window, scope) {
            Ok(query) => {
                let row_count = query.geometry().map(|g| g.rows.len()).unwrap_or(0);
                sink.borrow_mut().push((scope, row_count));
                WindowLayoutQueryOutcome::Ready(query)
            }
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        };
        outcome
    })
    .expect("install layout query");

    for _ in 0..6 {
        eval.eval_str("(let ((noninteractive nil)) (scroll-up nil))")
            .unwrap();
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
    }

    let mut gutter_transition_steps = 0usize;
    for step in 0..6 {
        recorded.borrow_mut().clear();
        eval.eval_str("(let ((noninteractive nil)) (scroll-down nil))")
            .unwrap();
        let calls = recorded.borrow().clone();
        let backward_calls: Vec<_> = calls
            .iter()
            .filter(|(scope, _)| {
                matches!(
                    scope,
                    WindowLayoutQueryScope::RowsUntil { .. }
                        | WindowLayoutQueryScope::RowGeometryUntil { .. }
                )
            })
            .collect();
        let backward_rows: usize = backward_calls.iter().map(|(_, n)| *n).sum();
        assert_eq!(
            backward_calls.len(),
            1,
            "TTY scroll-down with wrapped lines step {step} must avoid doubling retries and settle backward motion in 1 RowsUntil walk, got {}: {calls:?}",
            backward_calls.len()
        );
        assert!(
            backward_rows <= 30,
            "TTY scroll-down step {step} must stop at origin without walking past it (got {backward_rows} backward rows across {calls:?})"
        );
        if calls.len() > 1 {
            // Crossing the 3-digit -> 2-digit `display-line-numbers` width
            // boundary legitimately declines snapshot splice because the wider
            // text area can unwrap a line; at most one step crosses line 100.
            assert_eq!(
                calls.len(),
                2,
                "step {step} may add at most 1 viewport re-walk on gutter width change, got {calls:?}"
            );
            gutter_transition_steps += 1;
        }
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
    }
    assert!(
        gutter_transition_steps <= 1,
        "at most 1 scroll-down step crosses the 100-line gutter-width boundary, got {gutter_transition_steps}"
    );
    let final_start = eval
        .eval_str("(window-start)")
        .unwrap()
        .as_fixnum()
        .unwrap();
    assert_eq!(
        final_start, 1,
        "6 scroll-up + 6 scroll-down with wrapped line numbers must return to point-min"
    );
}

#[test]
fn scroll_up_tty_burst_preserve_runs_at_most_one_walk_per_scroll() {
    use neovm_core::window::WindowLayoutQueryScope;
    use std::cell::RefCell;
    use std::rc::Rc;

    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("tty-up-burst-preserve", 100, 40, buffer);
    {
        let f = eval.frame_manager_mut().get_mut(frame).unwrap();
        f.window_system = None;
        f.char_width = 1.0;
        f.char_height = 1.0;
    }
    eval.frame_manager_mut().select_frame(frame);
    eval.eval_str(
        r#"(progn
             (erase-buffer)
             (setq mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   truncate-lines nil
                   scroll-preserve-screen-position t)
             (let ((i 1))
               (while (<= i 450)
                 (insert (format "line %04d: tty burst preserve scroll-up single-walk payload\n" i))
                 (setq i (+ i 1))))
             (goto-char (point-min))
             (forward-line 12)
             (set-window-point nil (point))
             (set-window-start nil (point-min) t))"#,
    )
    .expect("setup tty preserve burst buffer");

    let mut display = crate::font::metrics::test_catalog::layout_engine();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);

    let recorded: Rc<RefCell<Vec<WindowLayoutQueryScope>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = recorded.clone();
    let mut query_engine = crate::font::metrics::test_catalog::query_engine();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        sink.borrow_mut().push(scope);
        match query_engine.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install layout query");

    for step in 0..6 {
        recorded.borrow_mut().clear();
        eval.eval_str(
            "(let ((noninteractive nil)) (scroll-up nil) (setq last-command 'scroll-up))",
        )
        .unwrap();
        let calls = recorded.borrow().clone();
        assert!(
            calls.len() <= 1,
            "TTY burst scroll-up with scroll-preserve-screen-position=t step {step} must perform <= 1 walk by carrying the forward viewport, got {}: {calls:?}",
            calls.len()
        );
        // Point must remain 12 visual lines below window-start on every step.
        let line_delta = eval
            .eval_str("(- (line-number-at-pos (point)) (line-number-at-pos (window-start)))")
            .unwrap()
            .as_fixnum()
            .unwrap();
        assert_eq!(
            line_delta, 12,
            "step {step} must preserve screen row 12 under burst scroll-up"
        );
    }

    // Also verify `goal.y == 0` (point == window-start) carries the forward
    // viewport without backtracking 1 source line behind `new_start`.
    eval.eval_str(
        "(progn (goto-char (point-min)) (set-window-point nil (point-min)) (set-window-start nil (point-min) t) (setq last-command nil))",
    )
    .unwrap();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    for step in 0..6 {
        recorded.borrow_mut().clear();
        eval.eval_str(
            "(let ((noninteractive nil)) (scroll-up nil) (setq last-command 'scroll-up))",
        )
        .unwrap();
        let calls = recorded.borrow().clone();
        assert!(
            calls.len() <= 1,
            "TTY burst scroll-up with preserve=t at top row (goal.y=0) step {step} must perform <= 1 walk, got {}: {calls:?}",
            calls.len()
        );
        let line_delta = eval
            .eval_str("(- (line-number-at-pos (point)) (line-number-at-pos (window-start)))")
            .unwrap()
            .as_fixnum()
            .unwrap();
        assert_eq!(
            line_delta, 0,
            "step {step} must preserve top screen row 0 under burst scroll-up"
        );
    }
}

#[test]
fn cursor_geometry_stays_in_its_row_with_raised_small_text_and_preview_lines() {
    for raise in [-0.5, 0.5] {
        let text = "ordinary text\nx_{-1}=exp(-rh)\nfollowing\n".repeat(3);
        let (mut eval, frame, _) = position_query_fixture(&text, 400, 300);
        eval.eval_str(&format!(
            r#"(save-excursion
          (goto-char 1)
          (while (search-forward "-" nil t)
            (put-text-property (1- (point)) (point) 'face '(:height 0.5))
            (put-text-property (1- (point)) (point) 'display '(raise {raise}))))"#
        ))
        .unwrap();
        eval.eval_str("(overlay-put (make-overlay 15 31) 'after-string \"\\npreview\")")
            .unwrap();
        let mut engine = LayoutEngine::new_without_font_metrics();
        for pos in 1..=text.len() {
            eval.eval_str(&format!("(goto-char {pos})")).unwrap();
            engine.layout_frame_rust(&mut eval, frame);
            let state = engine.last_frame_display_state.as_ref().unwrap();
            let presentation = state.materialize();
            let Some(cursor) = presentation.active_cursor() else {
                continue;
            };
            let Some(slot) = presentation.slot_glyph(cursor.slot_id) else {
                continue;
            };
            let Some((_, y, _, height)) = slot.cell_rect() else {
                continue;
            };
            assert!(
                cursor.y >= y - 0.01 && cursor.y + cursor.height <= y + height + 0.01,
                "pos={pos}, raise={raise}, cursor={cursor:?}, cell=({y},{height})"
            );
        }
    }
}

#[test]
fn hscroll_retains_hidden_control_character_cursor_authority() {
    use neovm_core::window::display::WindowDisplayContextExt;
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    for (point_display, line_numbers) in [("\r", false), ("\r", true), ("Q", false), ("Q", true)] {
        let (mut eval, frame, window) = position_query_fixture(
            &format!("first line\nabcdefghij{{{point_display}xyz\nlast line\n"),
            640,
            408,
        );
        let buffer = eval.buffer_manager().current_buffer().unwrap().id();
        eval.eval_str(&format!(
            "(setq truncate-lines t auto-hscroll-mode nil)
             (setq display-line-numbers {})
             (goto-char 23)
             (set-window-start nil 1 t)
             (set-window-hscroll nil 14)",
            if line_numbers { "t" } else { "nil" },
        ))
        .unwrap();
        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        engine.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &engine, frame);
        // The injected catalog realizes its own frame grid; the evaluator's
        // pre-layout fallback can still be the initial eight-pixel default.
        let column_width = engine
            .last_frame_display_state
            .as_ref()
            .expect("realized frame")
            .char_width
            .round() as i64;
        assert!(column_width > 0);
        let snapshot = eval
            .fresh_window_display_snapshot(frame, window, buffer)
            .unwrap();
        assert!(
            snapshot.logical_cursor.is_some(),
            "left-hidden point still needs cursor authority; display={point_display:?}, lnum={line_numbers}"
        );
        // Do not assert logical or physical cursor X: GNU's selected-row
        // approximation is separate from its signed position-query re-walk.
        let mut query = crate::font::metrics::test_catalog::query_engine();
        let positioned = query
            .query_window_layout(
                &mut eval,
                frame,
                window,
                WindowLayoutQueryScope::Position {
                    target: LispCharPos1::new(23),
                },
            )
            .unwrap();
        let point = positioned
            .geometry()
            .unwrap()
            .point_for_buffer_pos(LispCharPos1::new(23))
            .unwrap();
        assert_eq!(point.x, -3 * column_width);
        eval.install_window_layout_query(move |eval, frame, window, scope| {
            match query.query_window_layout(eval, frame, window, scope) {
                Ok(query) => WindowLayoutQueryOutcome::Ready(query),
                Err(error) => WindowLayoutQueryOutcome::Failed(error),
            }
        })
        .unwrap();
        let result = eval
            .eval_str(
                "(list (null (posn-at-point))
                   (car (pos-visible-in-window-p nil nil t)))",
            )
            .unwrap();
        assert_eq!(
            neovm_core::emacs_core::print::print_value(&result),
            format!("(t {})", -3 * column_width),
        );
    }
}

#[test]
fn hscroll_keeps_a_split_control_characters_first_owned_query_position() {
    use neovm_core::window::display::WindowDisplayContextExt;
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};
    for (point_text, scroll, expected_columns) in [("\r", 2, -1), ("Q", 3, -2), ("中", 4, -3)] {
        for line_numbers in [false, true] {
            let (mut eval, frame, window) = position_query_fixture(
                &format!("first line\n{{{point_text}abcdefghijklmno\nlast line\n"),
                640,
                408,
            );
            let buffer = eval.buffer_manager().current_buffer().unwrap().id();
            eval.eval_str(&format!(
                "(setq truncate-lines t auto-hscroll-mode nil display-line-numbers {})
             (goto-char 13) (set-window-start nil 1 t) (set-window-hscroll nil {scroll})",
                if line_numbers { "t" } else { "nil" },
            ))
            .unwrap();
            let target = LispCharPos1::new(13);
            let mut query = crate::font::metrics::test_catalog::query_engine();
            let cold = query
                .query_window_layout(
                    &mut eval,
                    frame,
                    window,
                    WindowLayoutQueryScope::Position { target },
                )
                .unwrap();
            let cold_x = cold
                .geometry()
                .unwrap()
                .point_for_buffer_pos(target)
                .unwrap()
                .x;
            let mut display = crate::font::metrics::test_catalog::layout_engine();
            display.layout_frame_rust(&mut eval, frame);
            let column_width = display
                .last_frame_display_state
                .as_ref()
                .unwrap()
                .char_width
                .round() as i64;
            assert_eq!(
                cold_x,
                expected_columns * column_width,
                "a targeted walk must preserve the hidden owned head's query start",
            );
            activate_last_engine_presentation(&mut eval, &display, frame);
            assert!(
                eval.fresh_window_display_snapshot(frame, window, buffer)
                    .unwrap()
                    .logical_cursor
                    .is_some()
            );
            eval.install_window_layout_query(move |eval, frame, window, scope| {
                match query.query_window_layout(eval, frame, window, scope) {
                    Ok(query) => WindowLayoutQueryOutcome::Ready(query),
                    Err(error) => WindowLayoutQueryOutcome::Failed(error),
                }
            })
            .unwrap();
            let actual = eval
                .eval_str(
                    "(list (null (posn-at-point))
                   (car (pos-visible-in-window-p nil nil t)))",
                )
                .unwrap();
            assert_eq!(
                neovm_core::emacs_core::print::print_value(&actual),
                format!("(t {})", expected_columns * column_width),
                "retained geometry must use the first owned primitive, lnum={line_numbers}",
            );
            // No physical cursor-X assertion: the visible M remains the final
            // row's cursor/paint candidate, while GNU's query coordinate is -8.
        }
    }
}

#[test]
fn tty_row_geometry_only_query_matches_full_presentation_rows_and_omits_points() {
    use neovm_core::buffer::LispCharPos1;
    use neovm_core::window::{SnapshotContentKind, WindowLayoutQueryScope};
    use std::num::NonZeroUsize;

    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("tty-row-geom-only", 40, 24, buffer);
    {
        let f = eval.frame_manager_mut().get_mut(frame).unwrap();
        f.window_system = None;
        f.char_width = 1.0;
        f.char_height = 1.0;
    }
    eval.frame_manager_mut().select_frame(frame);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str(
        r#"(progn
             (erase-buffer)
             (setq mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   truncate-lines nil
                   display-line-numbers t
                   buffer-invisibility-spec '((fold . t) t))
             (insert "plain ascii line one\n")
             (insert "this line is deliberately longer than forty columns so it wraps across two terminal rows cleanly\n")
             (insert "wide CJK 中文测试 and\ttab\texpansion\n")
             (insert (propertize "replaced-token" 'display "DISP") " after display\n")
             (insert "before-fold " (propertize "hidden\nmultiline\nfold" 'invisible 'fold) " after-fold\n")
             (let ((p (point)))
               (insert "overlay anchored line\n")
               (let ((ov (make-overlay (+ p 8) (+ p 16))))
                 (overlay-put ov 'before-string "[PRE]")
                 (overlay-put ov 'after-string "[POST]")
                 (overlay-put ov 'face 'bold)))
             (insert (propertize "prefixed line body text\n" 'line-prefix ">> "))
             (goto-char (point-min))
             (set-window-point nil (point-min))
             (set-window-start nil (point-min) t))"#,
    )
    .expect("setup rich tty buffer");

    let mut engine = LayoutEngine::new_without_font_metrics();
    let full = engine
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .expect("viewport query")
        .into_geometry()
        .expect("viewport geometry");
    assert_eq!(full.content_kind, SnapshotContentKind::FullPresentation);
    assert!(full.point_count() > 0);

    let count = NonZeroUsize::new(full.rows.len()).expect("nonzero rows");
    let geom_only = engine
        .query_window_layout(
            &mut eval,
            frame,
            window,
            WindowLayoutQueryScope::RowGeometry {
                start: LispCharPos1::ONE,
                count,
            },
        )
        .expect("row geometry only query")
        .into_geometry()
        .expect("row geometry only snapshot");
    assert_eq!(
        geom_only.content_kind,
        SnapshotContentKind::TTY_ROW_GEOMETRY_ONLY,
        "monospace TTY RowGeometry query must produce TtyRowGeometryOnly"
    );
    assert_eq!(
        geom_only.point_count(),
        0,
        "TtyRowGeometryOnly must omit per-character DisplayPointSnapshot entries"
    );
    assert_eq!(geom_only.line_number_cols, full.line_number_cols);
    assert_eq!(geom_only.rows.len(), full.rows.len());
    for (idx, (got, want)) in geom_only.rows.iter().zip(full.rows.iter()).enumerate() {
        assert_eq!(
            (
                got.row,
                got.y,
                got.height,
                got.start_buffer_pos,
                got.end_buffer_pos,
                got.end_source,
            ),
            (
                want.row,
                want.y,
                want.height,
                want.start_buffer_pos,
                want.end_buffer_pos,
                want.end_source,
            ),
            "row {idx} geometry mismatch between TtyRowGeometryOnly and FullPresentation"
        );
    }

    // `Rows` with points must produce `TtyGeometryWithPoints` and match
    // FullPresentation's rows AND points.
    let mut points_engine = LayoutEngine::new_without_font_metrics();
    let with_points = points_engine
        .query_window_layout(
            &mut eval,
            frame,
            window,
            WindowLayoutQueryScope::Rows {
                start: LispCharPos1::ONE,
                count,
            },
        )
        .expect("rows with points query")
        .into_geometry()
        .expect("rows with points snapshot");
    assert_eq!(
        with_points.content_kind,
        SnapshotContentKind::TTY_GEOMETRY_WITH_POINTS,
        "monospace TTY Rows query must produce TtyGeometryWithPoints"
    );
    assert_eq!(with_points.rows.len(), full.rows.len());
    assert_eq!(
        with_points.iter_points().collect::<Vec<_>>(),
        full.iter_points().collect::<Vec<_>>(),
        "TtyGeometryWithPoints points must match FullPresentation"
    );

    // GUI frame must ALWAYS remain FullPresentation even for RowGeometry.
    let gui_frame = eval
        .frame_manager_mut()
        .create_frame("gui-row-geom-check", 320, 240, buffer);
    // A GUI frame is a window-system frame; the engine's fonts alone do not
    // make one.
    eval.frame_manager_mut()
        .get_mut(gui_frame)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    eval.frame_manager_mut().select_frame(gui_frame);
    let gui_window = eval.frame_manager().get(gui_frame).unwrap().selected_window;
    let mut gui_engine = crate::font::metrics::test_catalog::query_engine();
    let gui_snap = gui_engine
        .query_window_layout(
            &mut eval,
            gui_frame,
            gui_window,
            WindowLayoutQueryScope::RowGeometry {
                start: LispCharPos1::ONE,
                count,
            },
        )
        .expect("gui row geometry query")
        .into_geometry()
        .expect("gui snapshot");
    assert_eq!(
        gui_snap.content_kind,
        SnapshotContentKind::FullPresentation,
        "GUI frames must always produce FullPresentation"
    );
    assert!(gui_snap.point_count() > 0);
}

#[test]
fn tty_row_geometry_only_consumer_and_query_cache_guards() {
    use neovm_core::buffer::LispCharPos1;
    use neovm_core::window::{SnapshotContentKind, WindowLayoutQueryScope};
    use std::num::NonZeroUsize;

    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("tty-row-geom-guard", 60, 20, buffer);
    {
        let f = eval.frame_manager_mut().get_mut(frame).unwrap();
        f.window_system = None;
        f.char_width = 1.0;
        f.char_height = 1.0;
    }
    eval.frame_manager_mut().select_frame(frame);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str(
        r#"(progn
             (erase-buffer)
             (setq mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   truncate-lines nil)
             (let ((i 0))
               (while (< i 80)
                 (insert (format "row-%02d: abcdefghijklmnopqrstuvwxyz 0123456789\n" i))
                 (setq i (+ i 1))))
             (goto-char (point-min))
             (set-window-point nil (point-min))
             (set-window-start nil (point-min) t))"#,
    )
    .expect("setup guard buffer");

    // 1. QueryCache must NEVER serve a cached TtyRowGeometryOnly entry to a
    //    points-bearing Rows caller.
    let mut engine = LayoutEngine::new_without_font_metrics();
    let count = NonZeroUsize::new(10).unwrap();
    let geom_only = engine
        .query_window_layout(
            &mut eval,
            frame,
            window,
            WindowLayoutQueryScope::RowGeometry {
                start: LispCharPos1::ONE,
                count,
            },
        )
        .expect("row geometry query")
        .into_geometry()
        .expect("row geometry snapshot");
    assert_eq!(
        geom_only.content_kind,
        SnapshotContentKind::TTY_ROW_GEOMETRY_ONLY
    );
    assert_eq!(geom_only.point_count(), 0);

    let with_points = engine
        .query_window_layout(
            &mut eval,
            frame,
            window,
            WindowLayoutQueryScope::Rows {
                start: LispCharPos1::ONE,
                count,
            },
        )
        .expect("rows query after row geometry")
        .into_geometry()
        .expect("rows snapshot");
    assert!(
        with_points.content_kind.has_points(),
        "Rows query must not receive a cached TtyRowGeometryOnly snapshot"
    );
    assert!(with_points.point_count() > 0);

    // 2. A carried TtyRowGeometryOnly snapshot from scroll-down (whose newly
    //    revealed prefix rows from `RowGeometryUntil` are point-free while
    //    retained overlap suffix rows keep their `FullPresentation` points)
    //    must still settle column-targeted `vertical-motion '(10 . 1)` on the
    //    point-free prefix accurately by rejecting the point-free row and
    //    querying with points.
    let mut display = LayoutEngine::new_without_font_metrics();
    let mut query_engine = LayoutEngine::new_without_font_metrics();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query_engine.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install tty layout query");

    eval.eval_str("(let ((noninteractive nil)) (scroll-up nil) (scroll-up nil))")
        .expect("scroll-up twice");
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    eval.eval_str("(let ((noninteractive nil)) (scroll-down nil))")
        .expect("scroll-down");
    let carried = eval
        .frame_manager()
        .get(frame)
        .unwrap()
        .shared_scroll_carried_snapshot(window)
        .expect("scroll-down carried snapshot");
    assert_eq!(
        carried.content_kind,
        SnapshotContentKind::TTY_ROW_GEOMETRY_ONLY,
        "TTY scroll-down splicing a RowGeometryUntil walk should carry TtyRowGeometryOnly"
    );
    let suffix_start = carried
        .full_points_from_row
        .expect("spliced TTY scroll-down carried snapshot records FullPresentation suffix start");
    assert!(
        suffix_start > 0,
        "backward-walked prefix rows must stay geometry-only (suffix_start={suffix_start})"
    );
    assert!(
        carried.iter_points().all(|pt| pt.row >= suffix_start),
        "geometry-only backward-walked prefix rows must emit zero points"
    );
    let col_after = eval
        .eval_str("(let ((noninteractive nil)) (vertical-motion '(10 . 1)) (current-column))")
        .expect("vertical-motion with goal column")
        .as_fixnum()
        .unwrap();
    assert_eq!(
        col_after, 10,
        "goal-column vertical-motion after TtyRowGeometryOnly carried scroll must land on column 10"
    );
}

#[test]
fn gui_cursor_follows_measured_glyphs_when_enabled_and_can_return_to_row_alignment() {
    use neovm_core::window::display::WindowDisplayContextExt;

    for raise in [-0.5, 0.0, 0.5] {
        let (mut eval, frame, window) =
            position_query_fixture("ordinary text\nx_{-1}=exp(-rh)\nfollowing\n", 400, 240);
        eval.eval_str(&format!(
            "(set (make-local-variable 'cursor-type) 'box)
             (set (make-local-variable 'cursor-in-non-selected-windows) 'box)
             (set (make-local-variable 'neomacs-cursor-follow-glyph) t)
             (put-text-property 18 19 'face '(:height 0.5))
             (put-text-property 18 19 'display '(raise {raise}))"
        ))
        .unwrap();
        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        let mut rectangles = None;
        for point in [18, 18, 19, 18] {
            eval.eval_str(&format!("(set-window-point nil {point})"))
                .unwrap();
            engine.layout_frame_rust(&mut eval, frame);
            let state = engine.last_frame_display_state.as_ref().unwrap();
            let cursor = state.phys_cursor.as_ref().unwrap();
            assert_eq!(cursor.charpos, point - 1);
            let matrix = state
                .window_matrices
                .iter()
                .find(|matrix| matrix.window_id == cursor.window_id)
                .unwrap();
            let row = &matrix.matrix.rows[cursor.row];
            let glyph = crate::display_cursor::CursorVisualColumnResolutionRequest::point_glyph(
                row,
                point - 1,
            )
            .unwrap();
            let row_y = matrix.text_pixel_bounds.y + row.pixel_y;
            let expected_y = row_y + row.ascent_px + glyph.vertical_offset_px - glyph.pixel_ascent;
            assert!(
                (cursor.y - expected_y).abs() < 0.02,
                "opted-in GUI cursor at point {point} should follow the glyph at raise {raise}: {cursor:?}, expected y={expected_y}"
            );
            assert!((cursor.height - glyph.pixel_height).abs() < 0.02);
            assert!(cursor.y >= row_y - 0.02);
            assert!(cursor.y + cursor.height <= row_y + row.height_px + 0.02);
            if point == 18 {
                // The row cursor can be shorter than the full row when the
                // point glyph has a smaller descent than its neighbors.
                let (_, aligned_height, _) = crate::display_cursor::resolve_cursor_vertical_metrics(
                    row_y,
                    glyph.pixel_height,
                    glyph.pixel_ascent,
                    row.height_px,
                    row.ascent_px,
                    state.char_height,
                    row.ends_at_zv,
                );
                rectangles = Some(((cursor.y, cursor.height), (row_y, aligned_height)));
            }
        }

        let snapshot = |eval: &Context| {
            let display = eval
                .frame_manager()
                .get(frame)
                .unwrap()
                .redisplay_snapshot(window)
                .unwrap();
            (display.logical_cursor, display.phys_cursor.clone())
        };
        let logical = snapshot(&eval);
        let (following, aligned) = rectangles.unwrap();
        let buffer = eval.buffer_manager().current_buffer().unwrap().id();
        for setting in ["nil", "t"] {
            let before = eval
                .window_display_snapshot_freshness(frame, window, buffer)
                .unwrap();
            eval.eval_str(&format!("(setq neomacs-cursor-follow-glyph {setting})"))
                .unwrap();
            let after = eval
                .window_display_snapshot_freshness(frame, window, buffer)
                .unwrap();
            assert_ne!(
                before.display_vars, after.display_vars,
                "a buffer-local cursor option change must invalidate the displayed geometry"
            );
            engine.layout_frame_rust(&mut eval, frame);
            let cursor = engine
                .last_frame_display_state
                .as_ref()
                .unwrap()
                .phys_cursor
                .as_ref()
                .unwrap();
            let (expected_y, expected_height) = if setting == "nil" { aligned } else { following };
            assert!(
                (cursor.y - expected_y).abs() < 0.02
                    && (cursor.height - expected_height).abs() < 0.02,
                "cursor at raise {raise} with follow-glyph {setting}: {cursor:?}, expected y={expected_y}, height={expected_height}"
            );
            assert_eq!(snapshot(&eval), logical);
            assert_eq!(eval.eval_str("(point)").unwrap().as_fixnum(), Some(18));
        }
    }
}

#[test]
fn gui_glyph_cursor_keeps_row_alignment_when_text_overlay_arrow_replaces_its_glyph() {
    let (mut eval, frame, _) = position_query_fixture("ordinary\nsabcdef\nfollowing\n", 400, 240);
    eval.eval_str(
        "(set-window-fringes nil 0 0)
         (set (make-local-variable 'cursor-type) 'box)
         (set (make-local-variable 'cursor-in-non-selected-windows) 'box)
         (put-text-property 10 11 'face '(:height 0.5))
         (set-window-point nil 10)",
    )
    .unwrap();
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let mut draw = |setup| {
        eval.eval_str(setup).unwrap();
        engine.layout_frame_rust(&mut eval, frame);
        let state = engine.last_frame_display_state.as_ref().unwrap();
        let cursor = state.phys_cursor.as_ref().unwrap();
        let matrix = state
            .window_matrices
            .iter()
            .find(|entry| entry.window_id == cursor.window_id)
            .unwrap();
        let text = &matrix.matrix.rows[cursor.row].glyphs
            [neomacs_display_protocol::glyph_matrix::GlyphArea::Text.index()];
        let first = text[0].glyph_type.clone();
        ((cursor.y, cursor.height), first)
    };

    let (row_cursor, _) = draw("(default-value 'neomacs-cursor-follow-glyph)");
    let (glyph_cursor, _) = draw("(set (make-local-variable 'neomacs-cursor-follow-glyph) t)");
    assert_ne!(
        glyph_cursor, row_cursor,
        "the unmodified glyph can be followed"
    );
    let (arrow_cursor, first) = draw(
        r#"(set (make-local-variable 'overlay-arrow-string) ">")
            (set (make-local-variable 'overlay-arrow-position) (copy-marker 10))"#,
    );
    assert_eq!(
        first,
        neomacs_display_protocol::glyph_matrix::GlyphType::Char { ch: '>' }
    );
    assert_eq!(arrow_cursor, row_cursor);
}

#[test]
fn gui_hollow_cursor_keeps_row_alignment_on_unshifted_small_text() {
    use neomacs_display_protocol::frame_glyphs::CursorStyle;

    let (mut eval, frame, _) = position_query_fixture("abcdefsghij\nfollowing\n", 400, 240);
    eval.eval_str(
        "(set (make-local-variable 'cursor-type) 'hollow)
         (put-text-property 7 8 'face '(:height 0.5))
         (set-window-point nil 7)",
    )
    .unwrap();
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let mut rectangle = |follow_glyph| {
        eval.eval_str(&format!(
            "(set (make-local-variable 'neomacs-cursor-follow-glyph) {follow_glyph})"
        ))
        .unwrap();
        engine.layout_frame_rust(&mut eval, frame);
        let cursor = engine
            .last_frame_display_state
            .as_ref()
            .unwrap()
            .phys_cursor
            .as_ref()
            .unwrap();
        assert_eq!(cursor.charpos, 6);
        assert_eq!(cursor.style, CursorStyle::Hollow);
        (cursor.y, cursor.height, cursor.ascent)
    };
    assert_eq!(rectangle("t"), rectangle("nil"));
}

#[test]
fn gui_row_geometry_only_matches_full_presentation_on_rich_buffer() {
    use neovm_core::{
        buffer::LispCharPos1,
        window::{SnapshotContentKind, WindowLayoutQueryScope},
    };

    let (mut eval, frame, window) = position_query_fixture("", 640, 578);
    eval.eval_str(
        r##"(progn
             (erase-buffer)
             (setq truncate-lines t
                   mode-line-format nil
                   header-line-format nil
                   tab-line-format nil)
             (insert (propertize "Head:     main 3602ad070d\n" 'face '(:weight bold :foreground "#d7af5f")))
             (insert (propertize "@@ -100,24 +100,28 @@ tall heading\n" 'face '(:height 150 :background "#3a3a4a" :extend t)))
             (insert (propertize "boxed row content\n" 'face '(:box (:line-width 2))))
             (insert (propertize "+    let added = measure_row_geometry_only();\n" 'face '(:background "#223822" :extend t)))
             (insert (propertize "-    let removed = build_full_presentation();\n" 'face '(:background "#3a2222" :extend t)))
             (insert "tab\tseparated\tcolumns\tand\ttext\n")
             (insert "unicode ◐ café 日本語 mixed line\n")
             (let ((p (point)))
               (insert "overlay anchored line\n")
               (let ((ov (make-overlay (+ p 8) (+ p 16))))
                 (overlay-put ov 'before-string "[PRE]")
                 (overlay-put ov 'after-string "[POST]")
                 (overlay-put ov 'face 'bold)))
             (insert (propertize "prefixed line body text\n" 'line-prefix ">> "))
             (insert (propertize "explicit line-height row\n" 'line-height 1.5))
             (insert "wrapped ascii line: the quick brown fox jumps over the lazy dog repeatedly so it crosses the 640px GUI text area and forces a visual continuation row\n")
             (let ((i 0))
               (while (< i 25)
                 (insert (format "     let row_%02d = viewport.measure_row(start_pos, %d);\n" i i))
                 (setq i (1+ i))))
             (let ((root-ov (make-overlay (point-min) (point-max))))
               (overlay-put root-ov 'magit-section 'root))
             (goto-char (point-min))
             (set-window-point nil (point-min))
             (set-window-start nil (point-min) t))"##,
    )
    .expect("setup rich gui buffer");

    let px_height = std::num::NonZeroUsize::new(578).unwrap();
    for truncate in [true, false] {
        eval.eval_str(if truncate {
            "(setq truncate-lines t)"
        } else {
            "(setq truncate-lines nil)"
        })
        .unwrap();
        for (label_base, with_fonts) in
            [("real_font_metrics", true), ("without_font_metrics", false)]
        {
            let label = format!("{label_base}/truncate={truncate}");
            let mut engine = if with_fonts {
                LayoutEngine::new()
            } else {
                LayoutEngine::new_without_font_metrics()
            };
            let full = engine
                .query_window_layout(
                    &mut eval,
                    frame,
                    window,
                    WindowLayoutQueryScope::Pixels {
                        start: LispCharPos1::ONE,
                        height: px_height,
                    },
                )
                .expect("gui full pixels query")
                .into_geometry()
                .expect("gui full pixels geometry");
            assert_eq!(full.content_kind, SnapshotContentKind::FullPresentation);
            assert!(full.point_count() > 0);
            assert!(full.rows.len() >= 15);

            let mut geom_engine = if with_fonts {
                LayoutEngine::new()
            } else {
                LayoutEngine::new_without_font_metrics()
            };
            let geom_only = geom_engine
                .query_window_layout(
                    &mut eval,
                    frame,
                    window,
                    WindowLayoutQueryScope::PixelsGeometry {
                        start: LispCharPos1::ONE,
                        height: px_height,
                    },
                )
                .expect("gui pixels geometry query")
                .into_geometry()
                .expect("gui pixels geometry snapshot");
            assert_eq!(
                geom_only.content_kind,
                SnapshotContentKind::GUI_ROW_GEOMETRY_ONLY,
                "{label}: GUI PixelsGeometry query must produce GuiRowGeometryOnly"
            );
            assert_eq!(
                geom_only.point_count(),
                0,
                "{label}: GuiRowGeometryOnly must omit per-character DisplayPointSnapshot entries"
            );
            assert_eq!(geom_only.line_number_cols, full.line_number_cols);
            assert_eq!(
                geom_only.rows.len(),
                full.rows.len(),
                "{label}: row count mismatch"
            );
            for (idx, (got, want)) in geom_only.rows.iter().zip(full.rows.iter()).enumerate() {
                assert_eq!(
                    (
                        got.row,
                        got.y,
                        got.height,
                        got.start_buffer_pos,
                        got.end_buffer_pos,
                        got.end_source,
                    ),
                    (
                        want.row,
                        want.y,
                        want.height,
                        want.start_buffer_pos,
                        want.end_buffer_pos,
                        want.end_source,
                    ),
                    "{label}: GUI row {idx} geometry mismatch between GuiRowGeometryOnly and FullPresentation"
                );
            }

            // PixelsGeometryUntil stops right after the target row and matches prefix rows.
            let stop_after = full.rows[10].start_buffer_pos.unwrap();
            let mut until_engine = if with_fonts {
                LayoutEngine::new()
            } else {
                LayoutEngine::new_without_font_metrics()
            };
            let geom_until = until_engine
                .query_window_layout(
                    &mut eval,
                    frame,
                    window,
                    WindowLayoutQueryScope::PixelsGeometryUntil {
                        start: LispCharPos1::ONE,
                        height: px_height,
                        stop_after,
                    },
                )
                .expect("gui pixels geometry until query")
                .into_geometry()
                .expect("gui pixels geometry until snapshot");
            assert_eq!(
                geom_until.content_kind,
                SnapshotContentKind::GUI_ROW_GEOMETRY_ONLY
            );
            assert_eq!(geom_until.point_count(), 0);
            assert_eq!(geom_until.rows.len(), 11);
            for (idx, (got, want)) in geom_until.rows.iter().zip(full.rows.iter()).enumerate() {
                assert_eq!(
                    (got.y, got.height, got.start_buffer_pos, got.end_buffer_pos),
                    (
                        want.y,
                        want.height,
                        want.start_buffer_pos,
                        want.end_buffer_pos
                    ),
                    "{label}: GUI PixelsGeometryUntil row {idx} mismatch"
                );
            }

            // QueryCache must NEVER serve a cached GuiRowGeometryOnly entry to a
            // FullPresentation Pixels caller.
            let full_after_geom = geom_engine
                .query_window_layout(
                    &mut eval,
                    frame,
                    window,
                    WindowLayoutQueryScope::Pixels {
                        start: LispCharPos1::ONE,
                        height: px_height,
                    },
                )
                .expect("gui full pixels query after geom")
                .into_geometry()
                .expect("gui full pixels snapshot");
            assert_eq!(
                full_after_geom.content_kind,
                SnapshotContentKind::FullPresentation,
                "{label}: FullPresentation Pixels query must not receive cached GuiRowGeometryOnly"
            );
            assert!(full_after_geom.point_count() > 0);
        }
    }
}

#[test]
fn gui_scroll_down_and_burst_use_gui_row_geometry_only_and_bound_work() {
    use neovm_core::window::{SnapshotContentKind, WindowLayoutQueryScope};
    use std::cell::RefCell;
    use std::rc::Rc;

    let (mut eval, frame, window) = position_query_fixture("", 640, 578);
    // Real GUI frames resolve `default` to a concrete monospace family;
    // `position_query_fixture` starts from `new_context()`'s TTY `"default"`
    // sentinel, which falls back to a proportional font on macOS where bold
    // lines are wider than regular lines so pixel-preserving scroll changes col.
    // The family is `fixed-pitch`'s "Monospace" with the alternatives
    // `faces.el` installs for it: a w32 font driver gives a generic family
    // no font of its own (`fill_in_logfont`, `src/w32font.c`), so on Windows
    // the alternatives are what make it a monospace font.
    eval.eval_str(
        r#"(progn
             (internal-set-alternative-font-family-alist
              '(("Monospace" "Cascadia Code" "Lucida Console" "courier" "fixed")))
             (internal-set-lisp-face-attribute 'default :family "Monospace" (selected-frame)))"#,
    )
    .expect("set monospace default family");
    eval.eval_str(
        r##"(progn
             (erase-buffer)
             (setq truncate-lines t
                   mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   scroll-preserve-screen-position nil)
             (let ((i 0))
               (while (< i 240)
                 (let ((face (cond ((= (% i 8) 0) '(:weight bold :foreground "#87afff"))
                                   ((= (% i 3) 0) '(:background "#223822" :extend t))
                                   ((= (% i 3) 1) '(:background "#3a2222" :extend t))
                                   (t '(:foreground "#999999")))))
                   (insert (propertize
                            (format "%c    let row_%03d = viewport.measure_row(start_pos, %d);\n"
                                    (if (= (% i 3) 0) ?+ ?-) i i)
                            'face face)))
                 (setq i (1+ i))))
             (let ((root-ov (make-overlay (point-min) (point-max))))
               (overlay-put root-ov 'magit-section 'root))
             (goto-char (point-min))
             (set-window-point nil (point-min))
             (set-window-start nil (point-min) t))"##,
    )
    .expect("setup gui magit buffer");

    let recorded: Rc<RefCell<Vec<(WindowLayoutQueryScope, SnapshotContentKind)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let recorded_cb = Rc::clone(&recorded);
    let mut query_engine = LayoutEngine::new();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query_engine.query_window_layout(eval, frame, window, scope) {
            Ok(query) => {
                if let Some(geom) = query.geometry() {
                    recorded_cb.borrow_mut().push((scope, geom.content_kind));
                }
                WindowLayoutQueryOutcome::Ready(query)
            }
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install gui layout query");

    let mut display = LayoutEngine::new();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);

    // 1. Burst forward scroll-up must use PixelsGeometry (GuiRowGeometryOnly),
    //    never FullPresentation.
    recorded.borrow_mut().clear();
    eval.eval_str("(let ((noninteractive nil)) (scroll-up nil) (scroll-up nil) (scroll-up nil))")
        .expect("burst scroll-up");
    let fwd_queries = recorded.borrow().clone();
    assert!(
        !fwd_queries.is_empty(),
        "burst scroll-up past initial viewport must issue pixel geometry queries"
    );
    assert!(
        fwd_queries.iter().all(|(scope, kind)| {
            matches!(scope, WindowLayoutQueryScope::PixelsGeometry { .. })
                && *kind == SnapshotContentKind::GUI_ROW_GEOMETRY_ONLY
        }),
        "burst GUI scroll-up (preserve=nil) must use GuiRowGeometryOnly: {fwd_queries:?}"
    );

    // 2. Refresh viewport presentation at deep offset, then scroll-down:
    //    must use ONLY PixelsGeometryUntil (GuiRowGeometryOnly) and carry a
    //    GuiRowGeometryOnly snapshot whose newly revealed prefix rows are
    //    point-free while the spliced overlap suffix retains FullPresentation
    //    points (`full_points_from_row > 0`).
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    recorded.borrow_mut().clear();
    eval.eval_str("(let ((noninteractive nil)) (scroll-down nil))")
        .expect("gui scroll-down");
    let bwd_queries = recorded.borrow().clone();
    assert!(
        !bwd_queries.is_empty()
            && bwd_queries.iter().all(|(scope, kind)| {
                matches!(scope, WindowLayoutQueryScope::PixelsGeometryUntil { .. })
                    && *kind == SnapshotContentKind::GUI_ROW_GEOMETRY_ONLY
            }),
        "GUI scroll-down (preserve=nil) must use ONLY PixelsGeometryUntil / GuiRowGeometryOnly: {bwd_queries:?}"
    );
    let carried = eval
        .frame_manager()
        .get(frame)
        .unwrap()
        .shared_scroll_carried_snapshot(window)
        .expect("gui scroll-down carried snapshot");
    assert_eq!(
        carried.content_kind,
        SnapshotContentKind::GUI_ROW_GEOMETRY_ONLY
    );
    // The backward-walked prefix ran `GUI_ROW_GEOMETRY_ONLY` (producing zero
    // points), while the overlapping suffix spliced from the prior
    // `FullPresentation` redisplay retains its already-computed points from
    // `full_points_from_row` onward so `posn-at-point` / `vertical-motion` /
    // `line-pixel-height` can reuse them without re-walking the viewport.
    let suffix_start = carried
        .full_points_from_row
        .expect("spliced scroll-down carried snapshot records FullPresentation suffix start");
    assert!(
        suffix_start > 0,
        "backward-walked prefix rows must stay geometry-only (suffix_start={suffix_start})"
    );
    assert!(
        carried.iter_points().all(|pt| pt.row >= suffix_start),
        "geometry-only backward-walked prefix rows must emit zero points"
    );

    // 3. scroll-preserve-screen-position = t with non-zero column (col 12):
    //    scroll-down still runs PixelsGeometryUntil for the page and settles
    //    column 12 accurately via the 1-row point lookup.
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    eval.eval_str(
        "(progn (setq scroll-preserve-screen-position t) (forward-line 5) (move-to-column 12))",
    )
    .expect("position at row 5 col 12");
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    recorded.borrow_mut().clear();
    let col_after = eval
        .eval_str("(let ((noninteractive nil)) (scroll-down nil) (current-column))")
        .expect("gui scroll-down preserve=t")
        .as_fixnum()
        .unwrap();
    assert_eq!(
        col_after, 12,
        "GUI scroll-down with scroll-preserve-screen-position=t must preserve column 12"
    );
    let preserve_queries = recorded.borrow().clone();
    assert!(
        preserve_queries.iter().any(|(scope, kind)| {
            matches!(scope, WindowLayoutQueryScope::PixelsGeometryUntil { .. })
                && *kind == SnapshotContentKind::GUI_ROW_GEOMETRY_ONLY
        }),
        "GUI scroll-down preserve=t must measure backward page with GuiRowGeometryOnly: {preserve_queries:?}"
    );
    // Point lookup for preserve=t must touch ONLY a single target row (height == 1),
    // never a full-viewport FullPresentation walk.
    assert!(
        preserve_queries
            .iter()
            .filter(|(_, kind)| *kind == SnapshotContentKind::FullPresentation)
            .all(|(scope, _)| matches!(
                scope,
                WindowLayoutQueryScope::Pixels { height, .. } if height.get() == 1
            )),
        "GUI scroll-down preserve=t point lookup must be bounded to 1 row: {preserve_queries:?}"
    );
    // Subsequent goal-column vertical-motion after a carried GuiRowGeometryOnly
    // snapshot must still land accurately on column 10.
    let vm_col = eval
        .eval_str("(let ((noninteractive nil)) (vertical-motion '(10 . 1)) (current-column))")
        .expect("gui vertical-motion after carried GuiRowGeometryOnly")
        .as_fixnum()
        .unwrap();
    assert_eq!(
        vm_col, 10,
        "goal-column vertical-motion after carried GuiRowGeometryOnly scroll must land on column 10"
    );
}

#[test]
fn gui_row_geometry_scope_stays_full_presentation_20934() {
    use neovm_core::{
        buffer::LispCharPos1,
        window::{SnapshotContentKind, WindowLayoutQueryScope},
    };

    let (mut eval, frame, window) = position_query_fixture("alpha\nbeta\ngamma\n", 640, 320);
    let mut engine = LayoutEngine::new();
    let rows_geom = engine
        .query_window_layout(
            &mut eval,
            frame,
            window,
            WindowLayoutQueryScope::RowGeometry {
                start: LispCharPos1::ONE,
                count: std::num::NonZeroUsize::new(3).unwrap(),
            },
        )
        .expect("gui RowGeometry query")
        .into_geometry()
        .expect("gui RowGeometry snapshot");
    assert_eq!(
        rows_geom.content_kind,
        SnapshotContentKind::FullPresentation,
        "GUI RowGeometry (vertical-motion) must stay FullPresentation"
    );
    let rows_until = engine
        .query_window_layout(
            &mut eval,
            frame,
            window,
            WindowLayoutQueryScope::RowGeometryUntil {
                start: LispCharPos1::ONE,
                count: std::num::NonZeroUsize::new(3).unwrap(),
                stop_after: LispCharPos1::new(7),
            },
        )
        .expect("gui RowGeometryUntil query")
        .into_geometry()
        .expect("gui RowGeometryUntil snapshot");
    assert_eq!(
        rows_until.content_kind,
        SnapshotContentKind::FullPresentation,
        "GUI RowGeometryUntil (vertical-motion) must stay FullPresentation"
    );
}

#[test]
fn gui_row_geometry_only_matches_full_presentation_on_all_20934_edge_cases() {
    use neovm_core::{
        buffer::LispCharPos1,
        window::{SnapshotContentKind, WindowLayoutQueryScope},
    };

    let (mut eval, frame, window) = position_query_fixture("", 640, 720);
    eval.eval_str(
        r##"(progn
             (erase-buffer)
             (setq truncate-lines nil
                   mode-line-format nil
                   header-line-format " Header Line "
                   tab-line-format " Tab Line "
                   display-line-numbers t
                   buffer-invisibility-spec t)
             ;; 1. Smaller face across entire line INCLUDING newline.
             (insert (propertize "small face line including newline\n" 'face '(:height 0.7)))
             ;; 2. line-height t on short face text and on empty line.
             (insert (propertize "line-height-t small text\n" 'face '(:height 0.7) 'line-height t))
             (insert (propertize "\n" 'line-height t))
             ;; 3. (space :width 4) in line-prefix carrying a taller face.
             (insert (propertize "tall space line-prefix body\n"
                                 'line-prefix (propertize " " 'display '(space :width 4) 'face '(:height 2.0))))
             ;; 4. (space :width 4) in overlay before-string carrying a taller face.
             (let ((p (point)))
               (insert "tall space before-string body\n")
               (let ((ov (make-overlay p (+ p 4))))
                 (overlay-put ov 'before-string
                              (propertize " " 'display '(space :width 4) 'face '(:height 2.0)))))
             ;; 5. Explicit display (space :width 3 :height 2.0) and short (space :width 3 :height (1)) with line-height t.
             (insert (propertize "X" 'display '(space :width 3 :height 2.0)) " after tall space\n")
             (insert (propertize "Y" 'display '(space :width 3 :height (1))) (propertize "\n" 'line-height t))
             ;; 6. raise +0.5 and raise -0.5 (plain and with line-height t).
             (insert "base " (propertize "UP" 'display '(raise 0.5)) " " (propertize "DN" 'display '(raise -0.5)) "\n")
             (insert (propertize "raised-only" 'display '(raise 0.5)) (propertize "\n" 'line-height t))
             ;; 7. Invisible text: whole line invisible + partial invisible prefix.
             (insert (propertize "completely invisible line" 'invisible t) "\n")
             (insert (propertize "hid" 'invisible t) "visible tail after invisible\n")
             ;; 8. Variable-pitch font (tests end_col vs end_x).
             (insert (propertize "iiiiii MMMMMM variable pitch width test 0123456789\n"
                                 'face '(:family "DejaVu Sans" :height 1.2)))
             ;; 9. Inline SVG image display property.
             (insert (propertize "I" 'display
                                 '(image :type svg :data "<svg xmlns='http://www.w3.org/2000/svg' width='24' height='36'><rect width='24' height='36' fill='red'/></svg>"))
                     " image row\n")
             (goto-char (point-min))
             (set-window-point nil (point-min))
             (set-window-start nil (point-min) t))"##,
    )
    .expect("setup 20934 edge case buffer");

    let px_height = std::num::NonZeroUsize::new(720).unwrap();
    for truncate in [false, true] {
        eval.eval_str(if truncate {
            "(setq truncate-lines t)"
        } else {
            "(setq truncate-lines nil)"
        })
        .unwrap();
        for (label_base, with_fonts) in
            [("real_font_metrics", true), ("without_font_metrics", false)]
        {
            let label = format!("{label_base}/truncate={truncate}");
            let mut full_engine = if with_fonts {
                LayoutEngine::new()
            } else {
                LayoutEngine::new_without_font_metrics()
            };
            let full = full_engine
                .query_window_layout(
                    &mut eval,
                    frame,
                    window,
                    WindowLayoutQueryScope::Pixels {
                        start: LispCharPos1::ONE,
                        height: px_height,
                    },
                )
                .expect("gui full pixels")
                .into_geometry()
                .expect("gui full geometry");
            assert_eq!(full.content_kind, SnapshotContentKind::FullPresentation);

            let mut geom_engine = if with_fonts {
                LayoutEngine::new()
            } else {
                LayoutEngine::new_without_font_metrics()
            };
            let geom = geom_engine
                .query_window_layout(
                    &mut eval,
                    frame,
                    window,
                    WindowLayoutQueryScope::PixelsGeometry {
                        start: LispCharPos1::ONE,
                        height: px_height,
                    },
                )
                .expect("gui geom pixels")
                .into_geometry()
                .expect("gui geom geometry");
            assert_eq!(geom.point_count(), 0);
            assert_eq!(
                geom.line_number_cols, full.line_number_cols,
                "{label}: line_number_cols"
            );
            assert_eq!(geom.rows.len(), full.rows.len(), "{label}: row count");
            for (idx, (got, want)) in geom.rows.iter().zip(full.rows.iter()).enumerate() {
                assert_eq!(
                    (
                        got.row,
                        got.y,
                        got.height,
                        got.end_x,
                        got.end_col,
                        got.start_buffer_pos,
                        got.end_buffer_pos,
                        got.end_source,
                    ),
                    (
                        want.row,
                        want.y,
                        want.height,
                        want.end_x,
                        want.end_col,
                        want.start_buffer_pos,
                        want.end_buffer_pos,
                        want.end_source,
                    ),
                    "{label}: row {idx} mismatch between GuiRowGeometryOnly and FullPresentation"
                );
            }
        }
    }
}

#[test]
fn gui_scroll_preserve_goal_x_survives_long_wrapped_line_beyond_32_rows_20934() {
    use neovm_core::window::WindowLayoutQueryScope;

    let run_scenario = |force_full_presentation: bool| -> (i64, Vec<(i64, i64, i64)>) {
        let (mut eval, frame, window) = position_query_fixture("", 640, 320);
        eval.eval_str(
            r##"(progn
                 (erase-buffer)
                 (setq truncate-lines nil
                       mode-line-format nil
                       header-line-format nil
                       tab-line-format nil
                       scroll-preserve-screen-position t)
                 ;; One physical line spanning > 100 wrapped visual rows in a 640px window (> 32-row cap).
                 (let ((i 0))
                   (while (< i 1200)
                     (insert (format "word%03d__" i))
                     (setq i (1+ i))))
                 (insert "\n")
                 (goto-char (point-min))
                 (set-window-point nil (point-min))
                 (set-window-start nil (point-min) t))"##,
        )
        .expect("setup long wrapped line buffer");

        let mut query_engine = LayoutEngine::new();
        eval.install_window_layout_query(move |eval, frame, window, scope| {
            let effective_scope = if force_full_presentation {
                match scope {
                    WindowLayoutQueryScope::PixelsGeometry { start, height } => {
                        WindowLayoutQueryScope::Pixels { start, height }
                    }
                    WindowLayoutQueryScope::PixelsGeometryUntil {
                        start,
                        height,
                        stop_after,
                    } => WindowLayoutQueryScope::PixelsUntil {
                        start,
                        height,
                        stop_after,
                    },
                    other => other,
                }
            } else {
                scope
            };
            match query_engine.query_window_layout(eval, frame, window, effective_scope) {
                Ok(query) => WindowLayoutQueryOutcome::Ready(query),
                Err(error) => WindowLayoutQueryOutcome::Failed(error),
            }
        })
        .expect("install gui layout query");

        let mut display = LayoutEngine::new();
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);

        // Scroll deep past the 32-row cap using the actual wrapped visual-row count
        // (independent of host font metrics) and place point mid-row.
        let mut rows_past_line_start = 0_i64;
        for _ in 0..20 {
            eval.eval_str("(let ((noninteractive nil)) (scroll-up nil))")
                .expect("scroll down into wrapped line");
            display.layout_frame_rust(&mut eval, frame);
            activate_last_engine_presentation(&mut eval, &display, frame);
            rows_past_line_start = eval
                .eval_str(
                    "(save-excursion
                       (let ((target (window-start))
                             (rows 0))
                         (goto-char (point-min))
                         (while (and (< (point) target)
                                     (> (vertical-motion 1) 0))
                           (setq rows (1+ rows)))
                         rows))",
                )
                .expect("count wrapped visual rows past line start")
                .as_fixnum()
                .unwrap();
            if rows_past_line_start > 32 {
                break;
            }
        }
        eval.eval_str(
            "(progn
               (goto-char (window-start))
               (vertical-motion '(20 . 4)))",
        )
        .expect("position mid-row inside wrapped line");
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);

        let snap_state = |eval: &mut Context| -> (i64, i64, i64) {
            let ws = eval
                .eval_str("(window-start)")
                .unwrap()
                .as_fixnum()
                .unwrap();
            let pt = eval.eval_str("(point)").unwrap().as_fixnum().unwrap();
            let x = eval
                .frame_manager()
                .get(frame)
                .and_then(|f| f.redisplay_snapshot(window))
                .and_then(|s| s.point_for_buffer_pos(neovm_core::buffer::LispCharPos1::new(pt)))
                .map_or(-1, |p| p.x);
            (ws, pt, x)
        };

        let mut trace = vec![snap_state(&mut eval)];
        // Scroll up twice (second scroll starts from a carried GuiRowGeometryOnly snapshot!)
        // and scroll down once.
        for form in [
            "(let ((noninteractive nil)) (scroll-up nil))",
            "(let ((noninteractive nil)) (scroll-up nil))",
            "(let ((noninteractive nil)) (scroll-down nil))",
        ] {
            eval.eval_str(form).expect("scroll step");
            display.layout_frame_rust(&mut eval, frame);
            activate_last_engine_presentation(&mut eval, &display, frame);
            trace.push(snap_state(&mut eval));
        }
        (rows_past_line_start, trace)
    };

    let (want_rows, want) = run_scenario(true);
    let (got_rows, got) = run_scenario(false);
    assert_eq!(
        got_rows, want_rows,
        "initial wrapped-row depth must match between GuiRowGeometryOnly and FullPresentation"
    );
    assert!(
        want_rows > 32 && want[0].2 > 0,
        "precondition: must be deep past 32-row cap and mid-row: rows={want_rows} want={want:?}"
    );
    assert!(
        want[1].0 > want[0].0 && want[2].0 > want[1].0 && want[3].0 < want[2].0,
        "precondition: scroll steps must advance and retreat within the wrapped line: want={want:?}"
    );
    assert_eq!(
        got, want,
        "GUI row-geometry-only scroll-preserve beyond 32 wrapped rows must match FullPresentation bit-for-bit"
    );
    for (step, &(_, _, x)) in got.iter().enumerate() {
        assert!(
            x > 0,
            "step {step} lost horizontal goal_x on long wrapped line: trace={got:?}"
        );
    }
}

#[test]
fn gui_scroll_preserve_before_string_newline_and_zero_goal_x_invisible_start_20934() {
    // 6a: overlay before-string containing a newline at target row's start_buffer_pos.
    // 6b: goal_x == 0 with invisible text at the start of the target row.
    let (mut eval, frame, _window) = position_query_fixture("", 640, 240);
    eval.eval_str(
        r##"(progn
             (erase-buffer)
             (setq truncate-lines t
                   mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   scroll-preserve-screen-position t
                   buffer-invisibility-spec t)
             (let ((i 0))
               (while (< i 40)
                 (let ((p (point)))
                   (insert (format "line-%02d-abcdefghijklmnopqrstuvwxyz\n" i))
                   (if (= i 18)
                       (let ((ov (make-overlay p (+ p 4))))
                         (overlay-put ov 'before-string "OVERLAY-HDR\n")))
                   (if (= i 25)
                       (put-text-property p (+ p 5) 'invisible t)))
                 (setq i (1+ i))))
             (goto-char (point-min))
             (set-window-point nil (point-min))
             (set-window-start nil (point-min) t))"##,
    )
    .expect("setup 6a/6b buffer");

    let mut query_engine = LayoutEngine::new();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match query_engine.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install gui layout query");

    let mut display = LayoutEngine::new();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);

    // 6a: Put point on line 5 at col 15, scroll-up onto line 18 (which has before-string "OVERLAY-HDR\n").
    // Must land on line 18's buffer text at col 15, NOT on col 0 or overlay row.
    eval.eval_str("(progn (goto-char (point-min)) (forward-line 5) (move-to-column 15))")
        .unwrap();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    let col_6a = eval
        .eval_str("(let ((noninteractive nil)) (scroll-up 14) (current-column))")
        .expect("6a scroll-up")
        .as_fixnum()
        .unwrap();
    assert_eq!(
        col_6a, 15,
        "6a: scroll-preserve onto row with newline before-string must preserve column 15"
    );

    // 6b: Put window-start at line 10, point at line 11 col 0 (goal_x == 0),
    // then scroll-up 14 visual rows (past the 10-row viewport so candidate is
    // measured via PixelsGeometry / GUI_ROW_GEOMETRY_ONLY!) onto line 25
    // (which has 5 invisible chars at row start; line 18's overlay adds 1 row,
    // so 10 + 14 - 1 = line 23 -> wait: let's scroll from line 10 by 15 visual rows
    // -> new_start = line 24, target = 1 row below = line 25!).
    // Must land on line 25 at column 5 (largest position at x == 0), matching FullPresentation!
    eval.eval_str(
        "(progn
           (goto-char (point-min))
           (forward-line 10)
           (set-window-start nil (point) t)
           (forward-line 1)
           (beginning-of-line))",
    )
    .unwrap();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    let offset_6b = eval
        .eval_str(
            "(let ((noninteractive nil)) (scroll-up 15) (- (point) (line-beginning-position)))",
        )
        .expect("6b scroll-up")
        .as_fixnum()
        .unwrap();
    let line_6b = eval
        .eval_str(
            "(buffer-substring-no-properties (line-beginning-position) (+ (line-beginning-position) 7))",
        )
        .expect("6b line");
    assert_eq!(
        line_6b.as_utf8_str(),
        Some("line-25"),
        "6b precondition: must land on line 25"
    );
    assert_eq!(
        offset_6b, 5,
        "6b: goal_x == 0 onto row with 5 invisible chars at start must land at offset 5 (largest pos at x=0)"
    );
}

#[test]
fn gui_scroll_preserve_x_and_next_line_on_long_wrapped_line_avoids_pos1_rewalk_21176() {
    use neovm_core::{
        buffer::LispCharPos1,
        window::{SnapshotContentKind, WindowLayoutQueryScope},
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Clone, Debug)]
    struct RecordedQuery {
        scope: WindowLayoutQueryScope,
        kind: SnapshotContentKind,
        rows_emitted: usize,
    }

    let run_scenario = |force_full: bool| -> (
        Vec<(i64, i64)>,
        Vec<RecordedQuery>,
        Vec<RecordedQuery>,
        Vec<RecordedQuery>,
    ) {
        let (mut eval, frame, _window) = position_query_fixture("", 640, 320);
        eval.eval_str(
            r##"(progn
                 (erase-buffer)
                 (setq truncate-lines nil
                       word-wrap nil
                       mode-line-format nil
                       header-line-format nil
                       tab-line-format nil
                       scroll-preserve-screen-position t)
                 (let ((i 0))
                   (while (< i 1200)
                     (insert (format "word%03d__" i))
                     (setq i (1+ i))))
                 (insert "\n")
                 (goto-char (point-min))
                 (set-window-point nil (point-min))
                 (set-window-start nil (point-min) t))"##,
        )
        .expect("setup wrapped buffer");

        let recorded: Rc<RefCell<Vec<RecordedQuery>>> = Rc::new(RefCell::new(Vec::new()));
        let recorded_cb = Rc::clone(&recorded);
        let mut query_engine = LayoutEngine::new();
        eval.install_window_layout_query(move |eval, frame, window, scope| {
            let effective_scope = if force_full {
                match scope {
                    WindowLayoutQueryScope::PixelsGeometry { start, height } => {
                        WindowLayoutQueryScope::Pixels { start, height }
                    }
                    WindowLayoutQueryScope::PixelsGeometryUntil {
                        start,
                        height,
                        stop_after,
                    } => WindowLayoutQueryScope::PixelsUntil {
                        start,
                        height,
                        stop_after,
                    },
                    other => other,
                }
            } else {
                scope
            };
            match query_engine.query_window_layout(eval, frame, window, effective_scope) {
                Ok(query) => {
                    if let Some(snap) = query.geometry() {
                        recorded_cb.borrow_mut().push(RecordedQuery {
                            scope: effective_scope,
                            kind: snap.content_kind,
                            rows_emitted: snap.rows.len(),
                        });
                    }
                    WindowLayoutQueryOutcome::Ready(query)
                }
                Err(error) => WindowLayoutQueryOutcome::Failed(error),
            }
        })
        .expect("install layout query");

        let mut display = LayoutEngine::new();
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);

        // Advance > 40 visual rows deep into the single physical line.
        for _ in 0..20 {
            eval.eval_str("(let ((noninteractive nil)) (scroll-up nil))")
                .expect("advance into wrapped line");
            display.layout_frame_rust(&mut eval, frame);
            activate_last_engine_presentation(&mut eval, &display, frame);
            let rows_past = eval
                .eval_str(
                    "(save-excursion
                       (let ((target (window-start)) (rows 0))
                         (goto-char (point-min))
                         (while (and (< (point) target) (> (vertical-motion 1) 0))
                           (setq rows (1+ rows)))
                         rows))",
                )
                .unwrap()
                .as_fixnum()
                .unwrap();
            if rows_past > 40 {
                break;
            }
        }
        // Point goes 20 characters into the fifth screen row, so the scroll
        // below has a preserve-x goal on every platform's default font.
        // `(vertical-motion '(20 . 4))` would not do it: GNU 31.1 moves to the
        // row start there, as plain `(vertical-motion 4)` does, and the goal
        // was then non-zero only where window-start falls mid-row.
        eval.eval_str("(progn (goto-char (window-start)) (vertical-motion 4) (forward-char 20))")
            .expect("place point mid-row");
        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);
        let point_x = eval
            .eval_str("(car (nth 2 (posn-at-point)))")
            .expect("point position")
            .as_fixnum()
            .expect("point is visible");
        assert!(
            point_x > 0,
            "precondition: point must sit mid-row to give scroll a preserve-x goal, x = {point_x}"
        );

        let snap_pos = |eval: &mut Context| -> (i64, i64) {
            (
                eval.eval_str("(window-start)")
                    .unwrap()
                    .as_fixnum()
                    .unwrap(),
                eval.eval_str("(point)").unwrap().as_fixnum().unwrap(),
            )
        };

        // Phase A1: scroll-up followed immediately by vertical-motion '(20 . 1)
        // (matching preserve-x's scroll-up + next-line before redisplay).
        recorded.borrow_mut().clear();
        eval.eval_str(
            "(let ((noninteractive nil))
               (scroll-up nil)
               (vertical-motion '(20 . 1)))",
        )
        .expect("scroll-up + vertical-motion");
        let up_queries = recorded.borrow().clone();
        let after_up = snap_pos(&mut eval);

        // Phase A2: second scroll-up + vertical-motion starting directly from
        // the carried FullPresentation viewport (zero redisplay in between).
        recorded.borrow_mut().clear();
        eval.eval_str(
            "(let ((noninteractive nil))
               (scroll-up nil)
               (vertical-motion '(20 . 1)))",
        )
        .expect("burst scroll-up + vertical-motion");
        let burst_up_queries = recorded.borrow().clone();
        let after_burst_up = snap_pos(&mut eval);

        display.layout_frame_rust(&mut eval, frame);
        activate_last_engine_presentation(&mut eval, &display, frame);

        // Phase B: scroll-down followed immediately by vertical-motion '(20 . 1).
        recorded.borrow_mut().clear();
        eval.eval_str(
            "(let ((noninteractive nil))
               (scroll-down nil)
               (vertical-motion '(20 . 1)))",
        )
        .expect("scroll-down + vertical-motion");
        let down_queries = recorded.borrow().clone();
        let after_down = snap_pos(&mut eval);

        (
            vec![after_up, after_burst_up, after_down],
            up_queries,
            burst_up_queries,
            down_queries,
        )
    };

    let (want_pos, _, _, _) = run_scenario(true);
    let (got_pos, up_queries, burst_up_queries, down_queries) = run_scenario(false);
    assert_eq!(
        got_pos, want_pos,
        "preserve-x scroll + vertical-motion must match FullPresentation bit-for-bit"
    );

    let scope_start = |scope: WindowLayoutQueryScope| -> Option<LispCharPos1> {
        match scope {
            WindowLayoutQueryScope::Rows { start, .. }
            | WindowLayoutQueryScope::RowGeometry { start, .. }
            | WindowLayoutQueryScope::RowsUntil { start, .. }
            | WindowLayoutQueryScope::RowGeometryUntil { start, .. }
            | WindowLayoutQueryScope::Pixels { start, .. }
            | WindowLayoutQueryScope::PixelsGeometry { start, .. }
            | WindowLayoutQueryScope::PixelsUntil { start, .. }
            | WindowLayoutQueryScope::PixelsGeometryUntil { start, .. } => Some(start),
            WindowLayoutQueryScope::Viewport
            | WindowLayoutQueryScope::CoordinateY { .. }
            | WindowLayoutQueryScope::TextExtent { .. }
            | WindowLayoutQueryScope::TextExtentGeometry { .. }
            | WindowLayoutQueryScope::Position { .. } => None,
        }
    };

    // Neither scroll-up + next-line nor scroll-down + next-line may ever issue a
    // FullPresentation layout walk starting back at point-min (pos 1) when we
    // are > 40 rows deep inside a wrapped line.
    for (phase, queries) in [
        ("scroll-up + vm", &up_queries),
        ("burst scroll-up + vm", &burst_up_queries),
        ("scroll-down + vm", &down_queries),
    ] {
        let full_from_pos1: Vec<_> = queries
            .iter()
            .filter(|q| {
                q.kind == SnapshotContentKind::FullPresentation
                    && scope_start(q.scope) == Some(LispCharPos1::ONE)
            })
            .collect();
        assert!(
            full_from_pos1.is_empty(),
            "{phase} must NOT backtrack to pos 1 for FullPresentation: {full_from_pos1:?}\nall={queries:?}"
        );
    }

    for (phase, queries) in [
        ("scroll-up + vm", &up_queries),
        ("burst scroll-up + vm", &burst_up_queries),
    ] {
        let full_queries = queries
            .iter()
            .filter(|q| q.kind == SnapshotContentKind::FullPresentation)
            .count();
        assert!(
            full_queries <= 2,
            "{phase} on wrapped line should need at most 2 FullPresentation queries (got {full_queries}): {queries:?}"
        );
        let row_queries: Vec<_> = queries
            .iter()
            .filter(|q| {
                matches!(
                    q.scope,
                    WindowLayoutQueryScope::Rows { .. } | WindowLayoutQueryScope::RowsUntil { .. }
                )
            })
            .collect();
        assert!(
            row_queries.is_empty(),
            "{phase} vertical-motion must settle from carried FullPresentation snapshot with 0 row queries: {row_queries:?}\nall={queries:?}"
        );
    }

    let down_full_rows: usize = down_queries
        .iter()
        .filter(|q| q.kind == SnapshotContentKind::FullPresentation)
        .map(|q| q.rows_emitted)
        .sum();
    assert!(
        down_full_rows <= 32,
        "scroll-down + vm FullPresentation row work must stay bounded to viewport (got {down_full_rows} rows): {down_queries:?}"
    );
}

/// GH #840 Wave 3 (W3-3a): `line-move-visual` (`next-line`) calls
/// `vertical-motion` twice per command, moving `window.point` between the two
/// calls while the viewport rows are completely unchanged.
/// Reusing the fresh viewport snapshot across bare `window.point` moves must
/// settle `vertical-motion` with ZERO synchronous layout queries when neither
/// `display-line-numbers` nor static `composition` text properties are active,
/// while still failing closed (re-querying) when either guard is active.
#[test]
fn vertical_motion_after_point_move_reuses_fresh_viewport_snapshot_zero_queries() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (mut eval, frame, _window) = position_query_fixture("", 640, 360);
    eval.eval_str(
        r##"(progn
             (erase-buffer)
             (setq truncate-lines nil
                   mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   display-line-numbers nil)
             (let ((i 0))
               (while (< i 40)
                 (insert (format "line-%02d: The quick brown fox jumps over the lazy dog.\n" i))
                 (setq i (1+ i))))
             (goto-char (point-min))
             (set-window-point nil (point-min))
             (set-window-start nil (point-min) t))"##,
    )
    .expect("setup 40-line viewport buffer");

    let query_count = Arc::new(AtomicUsize::new(0));
    let query_count_cb = Arc::clone(&query_count);
    let mut query_engine = LayoutEngine::new();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        query_count_cb.fetch_add(1, Ordering::Relaxed);
        match query_engine.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install counting gui layout query");

    let mut display = LayoutEngine::new();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    query_count.store(0, Ordering::Relaxed);

    // Simulate 10 `line-move-visual` steps inside the visible viewport:
    // each step moves point (and window-point) and runs `vertical-motion`
    // without a fresh redisplay in between.
    let mut visited_lines = Vec::new();
    for _ in 0..10 {
        let moved = eval
            .eval_str(
                "(let ((noninteractive nil))
                   (vertical-motion 0)
                   (set-window-point nil (point))
                   (let ((n (vertical-motion 1)))
                     (set-window-point nil (point))
                     (list n (line-number-at-pos))))",
            )
            .expect("vertical-motion after point move");
        visited_lines.push(neovm_core::emacs_core::print::print_value(&moved));
    }
    assert_eq!(
        visited_lines,
        (2..=11).map(|n| format!("(1 {n})")).collect::<Vec<_>>(),
        "vertical-motion must advance one line per step"
    );
    assert_eq!(
        query_count.load(Ordering::Relaxed),
        0,
        "vertical-motion inside a fresh viewport after bare window.point changes must run 0 layout queries"
    );

    // Guard 1: when `display-line-numbers` is active, point movement can
    // alter line-number gutter width/height, so we MUST fail closed and re-query.
    eval.eval_str("(set (make-local-variable 'display-line-numbers) 'visual)")
        .expect("enable visual display-line-numbers");
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    query_count.store(0, Ordering::Relaxed);
    eval.eval_str(
        "(let ((noninteractive nil))
           (forward-char 1)
           (set-window-point nil (point))
           (vertical-motion 1))",
    )
    .expect("vertical-motion with display-line-numbers visual");
    assert!(
        query_count.load(Ordering::Relaxed) >= 1,
        "display-line-numbers active must fail closed and re-query after point move"
    );

    // Guard 2: when a static `composition` text property is present anywhere
    // in the buffer, moving point into its interior can uncompose it, so we
    // MUST fail closed and re-query.
    eval.eval_str(
        "(progn
           (set (make-local-variable 'display-line-numbers) nil)
           (goto-char (point-min))
           (compose-region-internal 1 5 \"X\")
           (set-window-point nil (point-min)))",
    )
    .expect("install static composition property");
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    query_count.store(0, Ordering::Relaxed);
    eval.eval_str(
        "(let ((noninteractive nil))
           (goto-char 3)
           (set-window-point nil 3)
           (vertical-motion 1))",
    )
    .expect("vertical-motion with static composition property");
    assert!(
        query_count.load(Ordering::Relaxed) >= 1,
        "buffer with static composition property must fail closed and re-query after point move"
    );
}

/// GH #840 Wave 3 (W3-3c): `line-move-visual` (`next-line`) calls
/// `(line-pixel-height)` after moving point inside the visible viewport.
/// Reusing the fresh viewport snapshot across bare `window.point` moves must
/// answer `(line-pixel-height)` with ZERO layout queries while matching the
/// exact row height (including taller face-styled rows), and must still fail
/// closed (re-query) when `display-line-numbers` or static `composition`
/// text properties are active.
#[test]
fn line_pixel_height_after_point_move_reuses_fresh_viewport_snapshot_zero_queries() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (mut eval, frame, _window) = position_query_fixture("", 640, 360);
    eval.eval_str(
        r##"(progn
             (erase-buffer)
             (setq truncate-lines nil
                   mode-line-format nil
                   header-line-format nil
                   tab-line-format nil
                   display-line-numbers nil)
             (let ((i 0))
               (while (< i 30)
                 (let ((p (point)))
                   (insert (format "line-%02d: sample text\n" i))
                   (if (= (% i 3) 1)
                       (put-text-property p (1- (point)) 'face '(:height 180))))
                 (setq i (1+ i))))
             (goto-char (point-min))
             (set-window-point nil (point-min))
             (set-window-start nil (point-min) t))"##,
    )
    .expect("setup mixed-height viewport buffer");

    let query_count = Arc::new(AtomicUsize::new(0));
    let query_count_cb = Arc::clone(&query_count);
    let mut query_engine = LayoutEngine::new();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        query_count_cb.fetch_add(1, Ordering::Relaxed);
        match query_engine.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install counting gui layout query");

    let mut display = LayoutEngine::new();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    query_count.store(0, Ordering::Relaxed);

    let mut heights = Vec::new();
    for _ in 0..9 {
        let h = eval
            .eval_str(
                "(let ((noninteractive nil))
                   (forward-line 1)
                   (line-pixel-height))",
            )
            .expect("line-pixel-height after forward-line")
            .as_fixnum()
            .expect("fixnum height");
        heights.push(h);
    }
    assert_eq!(
        query_count.load(Ordering::Relaxed),
        0,
        "line-pixel-height inside fresh viewport after bare point moves must run 0 layout queries"
    );
    // Line 1 (heights[0]) has :height 180, line 2 (heights[1]) is normal height.
    assert!(
        heights[0] > heights[1],
        "cached viewport line-pixel-height must preserve per-row face heights: {heights:?}"
    );
    assert_eq!(heights[0], heights[3]);
    assert_eq!(heights[1], heights[4]);

    // Guard 1: `display-line-numbers` active must fail closed and re-query.
    eval.eval_str("(set (make-local-variable 'display-line-numbers) 'visual)")
        .expect("enable visual display-line-numbers");
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    query_count.store(0, Ordering::Relaxed);
    eval.eval_str("(let ((noninteractive nil)) (forward-line 1) (line-pixel-height))")
        .expect("line-pixel-height with display-line-numbers");
    assert!(
        query_count.load(Ordering::Relaxed) >= 1,
        "display-line-numbers active must fail closed and re-query on line-pixel-height"
    );

    // Guard 2: static `composition` property present must fail closed and re-query.
    eval.eval_str(
        "(progn
           (set (make-local-variable 'display-line-numbers) nil)
           (goto-char (point-min))
           (compose-region-internal 1 5 \"X\")
           (set-window-point nil (point-min)))",
    )
    .expect("install static composition");
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    query_count.store(0, Ordering::Relaxed);
    eval.eval_str("(let ((noninteractive nil)) (goto-char 3) (line-pixel-height))")
        .expect("line-pixel-height with static composition");
    assert!(
        query_count.load(Ordering::Relaxed) >= 1,
        "static composition property must fail closed and re-query on line-pixel-height"
    );
}

/// GH #914 RC5: After `scroll-up` or `scroll-down`, the immediately following
/// `posn-at-point`, `vertical-motion`, and `line-pixel-height` (the sequence
/// executed by `next-line` -> `line-move-visual`) must reuse the fresh
/// scroll-carried snapshot (zero body walks / zero motion & line-height
/// layout queries) while still running mode-line chrome evaluation and failing
/// closed for point-dependent `(display (when ...))`, `display-line-numbers`,
/// static `composition`, and height-changing `header-line-format` `:eval`.
#[test]
fn scroll_paging_reuses_carried_snapshots_for_posn_motion_and_line_height() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (mut eval, frame, _window) = position_query_fixture("", 800, 400);
    eval.eval_str(
        r##"(progn
             (erase-buffer)
             (setq truncate-lines nil
                   header-line-format nil
                   tab-line-format nil
                   display-line-numbers nil
                   scroll-preserve-screen-position nil
                   next-screen-context-lines 2)
             (let ((i 0))
               (while (< i 120)
                 (insert (format "line-%03d: sample magit diff content for carried snapshot reuse\n" i))
                 (setq i (1+ i))))
             (goto-char (point-min))
             (set-window-point nil (point-min))
             (set-window-start nil (point-min) t))"##,
    )
    .expect("setup 120-line buffer");

    let query_count = Arc::new(AtomicUsize::new(0));
    let body_walk_count = Arc::new(AtomicUsize::new(0));
    let query_count_cb = Arc::clone(&query_count);
    let body_walk_count_cb = Arc::clone(&body_walk_count);
    let mut query_engine = LayoutEngine::new();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        query_count_cb.fetch_add(1, Ordering::Relaxed);
        match query_engine.query_window_layout(eval, frame, window, scope) {
            Ok(query) => {
                if query_engine.query_body_cache_state != crate::engine::QueryBodyCacheState::Reused
                {
                    body_walk_count_cb.fetch_add(1, Ordering::Relaxed);
                }
                WindowLayoutQueryOutcome::Ready(query)
            }
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install counting gui layout query");

    let mut display = LayoutEngine::new();
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);

    // 1. Scroll up, then run posn-at-point + vertical-motion + line-pixel-height.
    eval.eval_str("(let ((noninteractive nil)) (scroll-up nil))")
        .expect("scroll-up");
    query_count.store(0, Ordering::Relaxed);
    body_walk_count.store(0, Ordering::Relaxed);
    let up_posn = eval
        .eval_str("(let ((noninteractive nil)) (nth 2 (posn-at-point)))")
        .expect("posn-at-point after scroll-up");
    assert_eq!(
        body_walk_count.load(Ordering::Relaxed),
        0,
        "posn-at-point after scroll-up must reuse carried prefix snapshot without a body walk (posn={up_posn:?})"
    );
    query_count.store(0, Ordering::Relaxed);
    let up_vm = eval
        .eval_str("(let ((noninteractive nil)) (vertical-motion (cons 0 1)))")
        .expect("vertical-motion after scroll-up");
    assert_eq!(up_vm, Value::fixnum(1));
    assert_eq!(
        query_count.load(Ordering::Relaxed),
        0,
        "vertical-motion after scroll-up must reuse carried prefix snapshot with 0 queries"
    );
    let up_lph = eval
        .eval_str("(let ((noninteractive nil)) (line-pixel-height))")
        .expect("line-pixel-height after scroll-up");
    assert!(up_lph.as_fixnum().is_some_and(|h| h > 0));
    assert_eq!(
        query_count.load(Ordering::Relaxed),
        0,
        "line-pixel-height after scroll-up + vertical-motion must reuse carried snapshot with 0 queries"
    );

    // Redisplay, then scroll down (point stays at last visible row), then run
    // posn-at-point + vertical-motion + line-pixel-height.
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    eval.eval_str("(let ((noninteractive nil)) (scroll-down nil))")
        .expect("scroll-down");
    query_count.store(0, Ordering::Relaxed);
    body_walk_count.store(0, Ordering::Relaxed);
    let down_posn = eval
        .eval_str("(let ((noninteractive nil)) (nth 2 (posn-at-point)))")
        .expect("posn-at-point after scroll-down");
    assert!(
        down_posn.is_cons(),
        "posn-at-point on last visible row after scroll-down must return (x . y), got {down_posn:?}"
    );
    assert_eq!(
        body_walk_count.load(Ordering::Relaxed),
        0,
        "posn-at-point after scroll-down must reuse carried snapshot without a 38-row body walk"
    );
    query_count.store(0, Ordering::Relaxed);
    let down_vm = eval
        .eval_str("(let ((noninteractive nil)) (vertical-motion (cons 0 1)))")
        .expect("vertical-motion after scroll-down");
    assert_eq!(down_vm, Value::fixnum(1));
    assert_eq!(
        query_count.load(Ordering::Relaxed),
        0,
        "vertical-motion after scroll-down must reuse carried lookahead row with 0 queries"
    );
    let down_lph = eval
        .eval_str("(let ((noninteractive nil)) (line-pixel-height))")
        .expect("line-pixel-height after scroll-down");
    assert!(down_lph.as_fixnum().is_some_and(|h| h > 0));
    assert_eq!(
        query_count.load(Ordering::Relaxed),
        0,
        "line-pixel-height after scroll-down + vertical-motion must reuse carried lookahead row with 0 queries"
    );

    // Negative guard 1: display-line-numbers active must fail closed.
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    eval.eval_str("(set (make-local-variable 'display-line-numbers) t)")
        .expect("enable display-line-numbers");
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    eval.eval_str("(let ((noninteractive nil)) (scroll-up nil))")
        .expect("scroll-up with line numbers");
    body_walk_count.store(0, Ordering::Relaxed);
    eval.eval_str("(let ((noninteractive nil)) (posn-at-point))")
        .expect("posn-at-point with line numbers");
    assert!(
        body_walk_count.load(Ordering::Relaxed) >= 1,
        "display-line-numbers active must fail closed and run a body walk on posn-at-point"
    );

    // Negative guard 2: header-line :eval side effect must still run on posn-at-point.
    eval.eval_str(
        r##"(progn
             (set (make-local-variable 'display-line-numbers) nil)
             (setq b914-hl-evals 0)
             (setq header-line-format '(:eval (progn (setq b914-hl-evals (1+ b914-hl-evals)) "HDR"))))"##,
    )
    .expect("install header-line :eval");
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    eval.eval_str("(let ((noninteractive nil)) (scroll-up nil))")
        .expect("scroll-up with header-line");
    let evals_before = eval
        .eval_str("b914-hl-evals")
        .expect("read b914-hl-evals")
        .as_fixnum()
        .unwrap();
    body_walk_count.store(0, Ordering::Relaxed);
    eval.eval_str("(let ((noninteractive nil)) (posn-at-point))")
        .expect("posn-at-point with header-line");
    let evals_after = eval
        .eval_str("b914-hl-evals")
        .expect("read b914-hl-evals after")
        .as_fixnum()
        .unwrap();
    assert!(
        evals_after > evals_before,
        "header-line :eval side effect must execute during posn-at-point"
    );
    assert!(
        body_walk_count.load(Ordering::Relaxed) >= 1,
        "non-empty header-line must fail closed on carried Position reuse"
    );

    // Negative guard 3: point-dependent `(display (when ...))` property must
    // fail closed (both `vertical-motion` and `line-pixel-height` after a bare
    // point move must re-query rather than reusing a snapshot with HasSitesOrUnknown).
    eval.eval_str(
        r##"(progn
             (setq header-line-format nil)
             (goto-char (point-min))
             (put-text-property 1 10 'display '(when (eq (point) 1) "COND"))
             (set-window-point nil (point-min))
             (set-window-start nil (point-min) t))"##,
    )
    .expect("install point-dependent display-when property");
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    query_count.store(0, Ordering::Relaxed);
    eval.eval_str(
        "(let ((noninteractive nil))
           (goto-char 20)
           (set-window-point nil 20)
           (line-pixel-height))",
    )
    .expect("line-pixel-height with display-when");
    assert!(
        query_count.load(Ordering::Relaxed) >= 1,
        "point-dependent display (when ...) must fail closed and re-query on line-pixel-height"
    );

    // Negative guard 4: static `composition` text property must fail closed.
    eval.eval_str(
        r##"(progn
             (remove-text-properties 1 10 '(display nil))
             (goto-char (point-min))
             (compose-region-internal 1 5 "X")
             (set-window-point nil (point-min))
             (set-window-start nil (point-min) t))"##,
    )
    .expect("install static composition");
    display.layout_frame_rust(&mut eval, frame);
    activate_last_engine_presentation(&mut eval, &display, frame);
    query_count.store(0, Ordering::Relaxed);
    eval.eval_str(
        "(let ((noninteractive nil))
           (goto-char 3)
           (set-window-point nil 3)
           (vertical-motion 1))",
    )
    .expect("vertical-motion with static composition");
    assert!(
        query_count.load(Ordering::Relaxed) >= 1,
        "static composition property must fail closed and re-query on vertical-motion"
    );
}

#[test]
fn rows_until_and_pixels_until_admit_one_continuation_row_past_wrap_boundary_zero_glyph_gap() {
    use neovm_core::{buffer::LispCharPos1, window::WindowLayoutQueryScope};

    let (mut eval, frame, window) = position_query_fixture("", 640, 320);
    // Probe how many `'a'` cells fill row 0 under `truncate-lines = nil`.
    eval.eval_str(
        r#"(progn
             (setq truncate-lines nil word-wrap nil)
             (put 'display-table 'char-table-extra-slots 18)
             (setq buffer-display-table (make-char-table 'display-table nil))
             (aset buffer-display-table 13 [])
             (erase-buffer)
             (insert (make-string 200 ?a) "\n")
             (goto-char 1)
             (set-window-start nil 1 t))"#,
    )
    .expect("setup wrap probe buffer");
    let probe_end = WindowLayoutQueryEngine::new_without_font_metrics()
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .expect("probe viewport")
        .geometry()
        .expect("probe geometry")
        .rows[0]
        .end_buffer_pos
        .expect("probe row0 end")
        .as_i64();

    // Find the exact `'a'` prefix length where row 0 ends right before `\r -> []`
    // and continuation row 1 starts at `'b'` (`cr_pos + 1`), followed by row 2 `"ccc\n"`.
    let mut cr_pos = None;
    for candidate in [probe_end, probe_end - 1, probe_end + 1] {
        if candidate < 2 {
            continue;
        }
        eval.eval_str(&format!(
            r#"(progn
                 (erase-buffer)
                 (insert (make-string {candidate} ?a) "\r" "bbb\nccc\n")
                 (goto-char 1)
                 (set-window-start nil 1 t))"#
        ))
        .expect("populate wrap-gap buffer");
        let full = WindowLayoutQueryEngine::new_without_font_metrics()
            .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
            .expect("full viewport");
        let geom = full.geometry().expect("full geometry");
        let gap = LispCharPos1::new(candidate + 1);
        if geom.rows.len() >= 3
            && geom.rows[0].end_buffer_pos == Some(LispCharPos1::new(candidate))
            && geom.rows[1].start_buffer_pos == Some(LispCharPos1::new(candidate + 2))
        {
            cr_pos = Some(gap);
            break;
        }
    }
    let cr_pos = cr_pos.expect("must construct exact wrap-boundary zero-glyph gap");
    let expected_row0_end = LispCharPos1::new(cr_pos.as_i64() - 1);
    let expected_row1_start = LispCharPos1::new(cr_pos.as_i64() + 1);

    // Every `stop_after`-bounded walk scope must admit continuation row 1 so
    // the uncovered wrap-gap `cr_pos` has its continuation owner, and must stop
    // before row 2 ("ccc\n") so at most one extra row is walked.
    for (label, scope) in [
        (
            "RowsUntil",
            WindowLayoutQueryScope::RowsUntil {
                start: LispCharPos1::ONE,
                count: std::num::NonZeroUsize::new(10).unwrap(),
                stop_after: cr_pos,
            },
        ),
        (
            "RowGeometryUntil",
            WindowLayoutQueryScope::RowGeometryUntil {
                start: LispCharPos1::ONE,
                count: std::num::NonZeroUsize::new(10).unwrap(),
                stop_after: cr_pos,
            },
        ),
        (
            "PixelsUntil",
            WindowLayoutQueryScope::PixelsUntil {
                start: LispCharPos1::ONE,
                height: std::num::NonZeroUsize::new(400).unwrap(),
                stop_after: cr_pos,
            },
        ),
    ] {
        let mut engine = WindowLayoutQueryEngine::new_without_font_metrics();
        let outcome = engine
            .query_window_layout(&mut eval, frame, window, scope)
            .unwrap_or_else(|err| panic!("{label} query must succeed: {err:?}"));
        let geom = outcome
            .geometry()
            .unwrap_or_else(|| panic!("{label} query must carry geometry"));
        assert_eq!(
            geom.rows.len(),
            2,
            "{label} must admit continuation row 1 past wrap-gap stop_after={cr_pos:?} and stop before row 2; rows={:?}",
            geom.rows
                .iter()
                .map(|r| (r.row, r.start_buffer_pos, r.end_buffer_pos))
                .collect::<Vec<_>>()
        );
        assert_eq!(geom.rows[0].end_buffer_pos, Some(expected_row0_end));
        assert_eq!(geom.rows[1].start_buffer_pos, Some(expected_row1_start));
    }

    // ContinuationSnap exemption coverage (`engine.rs:8658`): starting the window
    // at the wrap-gap `\r` triggers a mid-line ContinuationSnap probe with
    // `measurement_stop_after_charpos = Some(cr_pos)`. Re-probe the wrap width
    // with `test_catalog::layout_engine()` so `\r` sits on its exact wrap edge;
    // the probe must admit the continuation row and snap cleanly to its start.
    let mut layout = crate::font::metrics::test_catalog::layout_engine();
    eval.eval_str(
        r#"(progn
             (erase-buffer)
             (insert (make-string 200 ?a) "\n")
             (goto-char 1)
             (set-window-start nil 1 t))"#,
    )
    .expect("setup ContinuationSnap probe");
    layout.layout_frame_rust(&mut eval, frame);
    let win_key = neomacs_display_protocol::types::DisplayWindowId::new(window.0 as i64);
    let layout_probe_end = layout.retained_window_matrices[&win_key]
        .display_snapshot
        .rows[0]
        .end_buffer_pos
        .expect("layout probe row0 end")
        .as_i64();
    let mut snap_cr_pos = None;
    for candidate in [layout_probe_end, layout_probe_end - 1, layout_probe_end + 1] {
        if candidate < 2 {
            continue;
        }
        eval.eval_str(&format!(
            r#"(progn
                 (erase-buffer)
                 (insert (make-string {candidate} ?a) "\r" "bbb\nccc\n")
                 (goto-char 1)
                 (set-window-start nil 1 t))"#
        ))
        .expect("populate ContinuationSnap wrap-gap buffer");
        layout.layout_frame_rust(&mut eval, frame);
        let rows = &layout.retained_window_matrices[&win_key]
            .display_snapshot
            .rows;
        if rows.len() >= 3
            && rows[0].end_buffer_pos == Some(LispCharPos1::new(candidate))
            && rows[1].start_buffer_pos == Some(LispCharPos1::new(candidate + 2))
        {
            snap_cr_pos = Some(LispCharPos1::new(candidate + 1));
            break;
        }
    }
    let snap_cr_pos = snap_cr_pos.expect("must construct ContinuationSnap wrap-gap");
    let snap_cont_start = LispCharPos1::new(snap_cr_pos.as_i64() + 1);
    eval.eval_str(&format!(
        "(set-window-buffer nil (current-buffer)) (goto-char {}) (set-window-point nil {}) (set-window-start nil {} nil)",
        snap_cont_start.as_i64(),
        snap_cont_start.as_i64(),
        snap_cr_pos.as_i64(),
    ))
    .expect("seat window-start on wrap-gap");
    layout.layout_frame_rust(&mut eval, frame);
    let snapped_start = eval
        .eval_str("(window-start)")
        .expect("read window-start")
        .as_fixnum()
        .expect("window-start fixnum");
    assert_eq!(
        snapped_start,
        snap_cont_start.as_i64(),
        "ContinuationSnap on wrap-gap window-start must snap cleanly to continuation row start"
    );
}
