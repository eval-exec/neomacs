//! Position queries must remeasure point-dependent chrome before answering.
//!
//! GNU `pos_visible_p` evaluates and measures mode/header/tab lines on every
//! call, then walks the body under those measured text-area bounds
//! (src/xdisp.c:1732-1770). Logical `window-end` queries keep the accepted
//! partition instead. These tests exercise the production query path, not a
//! mocked `WindowLayoutQuery`.

use super::*;
use neovm_core::buffer::{EmacsBytePos, LispCharPos1};
use neovm_core::window::{FrameId, Window, WindowId, WindowLayoutQueryScope};

fn move_point(eval: &mut Context, frame: FrameId, buffer: BufferId, window: WindowId, pos: i64) {
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .goto_emacs_byte_pos(EmacsBytePos::new((pos - 1) as usize));
    match eval
        .frame_manager_mut()
        .get_mut(frame)
        .expect("frame")
        .find_window_mut(window)
        .expect("window")
    {
        Window::Leaf { point, .. } => *point = LispCharPos1::new(pos),
        other => panic!("expected leaf window, got {other:?}"),
    }
}

fn query(
    eval: &mut Context,
    engine: &mut LayoutEngine,
    frame: FrameId,
    window: WindowId,
    target: i64,
) -> WindowDisplaySnapshot {
    engine
        .query_window_layout(
            eval,
            frame,
            window,
            WindowLayoutQueryScope::Position {
                target: LispCharPos1::new(target),
            },
        )
        .expect("position query converges")
        .into_geometry()
        .expect("query geometry")
}

#[test]
fn position_query_remeasures_point_dependent_header_height() {
    let text = "line\n".repeat(80);
    let (mut eval, frame, buffer, window) = incr_editing_frame(&text, 800, 600);
    eval.frame_manager_mut()
        .get_mut(frame)
        .expect("frame")
        .set_window_system(Some(neovm_core::emacs_core::Value::symbol("neo")));
    eval.eval_str(
        "(progn
           (setq mode-line-format nil
                 tab-line-format nil
                 header-line-format
                 '(:eval (propertize \"header\" 'face
                                     (list :height (if (= (point) 1) 1.0 4.0)))))
           (goto-char 1))",
    )
    .expect("header format");

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let before = engine
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .expect("viewport query converges")
        .into_geometry()
        .expect("query geometry");
    assert_eq!(
        before.header_line_height,
        before.regions.header_line.expect("header region").height as i64,
        "the short header must be one consistent row"
    );
    let short_header = before.header_line_height;
    assert!(short_header > 0, "header line must be present");
    let short_body_y = before.regions.text_body.y;
    let bottom = before
        .rows
        .iter()
        .rev()
        .find_map(|row| row.start_buffer_pos.filter(|pos| *pos > LispCharPos1::ONE))
        .expect("bottom source row");

    // Move point without redisplay. The header :eval now asks for 4x height.
    move_point(&mut eval, frame, buffer, window, 5);

    // `window-end` walks with the accepted partition; it must not evaluate the
    // chrome Lisp just because the caller asks for a query.
    let end_query = engine
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .expect("window-end query converges")
        .into_geometry()
        .expect("query geometry");
    assert!(
        end_query.header_line_height < short_header * 2,
        "window-end must not evaluate point-dependent chrome \
         (accepted={short_header}, query={})",
        end_query.header_line_height
    );

    // `pos-visible-in-window-p`/`posn-at-point` must measure the new header and
    // relayout the body under it before answering. GNU evaluates the chrome
    // format once per query; the measured-metric retry must not re-evaluate it.
    crate::display_status_line::reset_mode_line_eval_count();
    let after = query(&mut eval, &mut engine, frame, window, 5);
    assert_eq!(
        crate::display_status_line::header_line_eval_count(),
        1,
        "a Position query must evaluate the header format exactly once"
    );
    assert!(
        after.header_line_height >= short_header * 3,
        "position query must report the freshly measured header height \
         (before={short_header}, after={})",
        after.header_line_height
    );
    assert_eq!(
        after.regions.header_line.expect("header region").height as i64,
        after.header_line_height,
        "the published region and metric must describe the same row"
    );
    assert!(
        after.regions.text_body.y > short_body_y,
        "the text area must move down by the measured header growth"
    );
    assert_eq!(
        after.regions.text_body.y as i64,
        after.header_line_height + after.tab_line_height,
        "text-area origin is tab + header height"
    );

    // The bottom-row regression: a source row that was visible under the short
    // header is outside the (shorter) body once the point-dependent header
    // grows, exactly as GNU `pos_visible_p` reports.
    let hidden = query(&mut eval, &mut engine, frame, window, bottom.as_i64());
    assert!(
        hidden.point_for_buffer_pos(bottom).is_none(),
        "the former bottom row must no longer be visible under the grown header"
    );
}

#[test]
fn position_query_remeasures_point_dependent_mode_line_height() {
    let text = "line\n".repeat(80);
    let (mut eval, frame, buffer, window) = incr_editing_frame(&text, 800, 600);
    eval.frame_manager_mut()
        .get_mut(frame)
        .expect("frame")
        .set_window_system(Some(neovm_core::emacs_core::Value::symbol("neo")));
    eval.eval_str(
        "(progn
           (setq header-line-format nil
                 tab-line-format nil
                 mode-line-format
                 '(:eval (propertize \"mode\" 'face
                                     (list :height (if (= (point) 1) 1.0 4.0)))))
           (goto-char 1))",
    )
    .expect("mode-line format");

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let before = engine
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .expect("viewport query converges")
        .into_geometry()
        .expect("query geometry");
    let short_mode = before.mode_line_height;
    assert!(short_mode > 0, "mode line must be present");
    let before_body_height = before.regions.text_body.height;
    let bottom = before
        .rows
        .iter()
        .rev()
        .find_map(|row| row.start_buffer_pos.filter(|pos| *pos > LispCharPos1::ONE))
        .expect("bottom source row");

    move_point(&mut eval, frame, buffer, window, 5);
    let after = query(&mut eval, &mut engine, frame, window, 5);
    assert!(
        after.mode_line_height >= short_mode * 3,
        "position query must report the freshly measured mode-line height \
         (before={short_mode}, after={})",
        after.mode_line_height
    );
    assert!(
        after.regions.text_body.height < before_body_height,
        "a taller mode line must shrink the body without moving its origin"
    );
    assert_eq!(
        after.regions.text_body.y, before.regions.text_body.y,
        "the mode line is below the body; the origin does not move"
    );

    let hidden = query(&mut eval, &mut engine, frame, window, bottom.as_i64());
    assert!(
        hidden.point_for_buffer_pos(bottom).is_none(),
        "the former bottom row must no longer be visible under the grown mode line"
    );
}

#[test]
fn position_query_remeasures_chrome_when_retained_height_leaves_no_body() {
    let (mut eval, frame, buffer, window) = incr_editing_frame("line\nline\n", 800, 600);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    eval.eval_str(
        "(setq mode-line-format nil tab-line-format nil
               header-line-format '(:eval (propertize \"header\" 'face
                 (list :height (if (= (point) 1) 4.0 1.0)))))",
    )
    .unwrap();
    move_point(&mut eval, frame, buffer, window, 1);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let tall = query(&mut eval, &mut engine, frame, window, 1);
    let retained = crate::window_layout::WindowChromeMetrics::from_snapshot(&tall);
    // Reproduce the accepted partition carried by a presentation, then resize
    // the leaf below that height while leaving room for the shorter header.
    engine.retained_window_chrome_metrics.insert(
        neomacs_display_protocol::types::DisplayWindowId::new(window.0 as i64),
        crate::window_layout::SizedChromeMetrics::for_test(retained),
    );
    let leaf = eval
        .frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .find_window_mut(window)
        .unwrap();
    let mut bounds = *leaf.bounds();
    bounds.height = retained.header_line_height;
    leaf.set_bounds(bounds);
    let empty = engine
        .query_window_layout(&mut eval, frame, window, WindowLayoutQueryScope::Viewport)
        .unwrap()
        .into_geometry()
        .unwrap();
    assert_eq!(empty.regions.text_body.height, 0.0);

    move_point(&mut eval, frame, buffer, window, 5);
    crate::display_status_line::reset_mode_line_eval_count();
    let recovered = query(&mut eval, &mut engine, frame, window, 1);
    assert_eq!(crate::display_status_line::header_line_eval_count(), 1);
    assert!(recovered.header_line_height < tall.header_line_height);
    assert!(recovered.regions.text_body.height > 0.0);
    assert!(recovered.point_for_buffer_pos(LispCharPos1::ONE).is_some());
}

#[test]
fn chrome_position_queries_do_not_reenter_chrome_or_signal_layout_busy() {
    use neovm_core::window::WindowLayoutQueryOutcome;

    // Exercise both entry points: a formatter calling a free query adapter,
    // and a query's formatter calling the already-running adapter.
    for outer_is_query in [false, true] {
        let (mut eval, frame, buffer, window) = incr_editing_frame("line\nline\n", 800, 600);
        eval.frame_manager_mut().get_mut(frame).unwrap().initial = false;
        eval.eval_str(
            "(setq mode-line-format nil tab-line-format nil
                   chrome-query-returned nil
                   header-line-format '(:eval (progn
                     (posn-at-point 1)
                     (setq chrome-query-returned t)
                     \"header\")))",
        )
        .unwrap();
        move_point(&mut eval, frame, buffer, window, 1);
        let mut engine = crate::font::metrics::test_catalog::query_engine();
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let observed = calls.clone();
        eval.install_window_layout_query(move |eval, frame, window, scope| {
            observed.set(observed.get() + 1);
            match engine.query_window_layout(eval, frame, window, scope) {
                Ok(query) => WindowLayoutQueryOutcome::Ready(query),
                Err(error) => WindowLayoutQueryOutcome::Failed(error),
            }
        })
        .expect("install the layout-query handler");
        crate::display_status_line::reset_mode_line_eval_count();
        if outer_is_query {
            assert!(!eval.eval_str("(posn-at-point 1)").unwrap().is_nil());
            assert_eq!(crate::display_status_line::header_line_eval_count(), 1);
        } else {
            let format = eval
                .buffer_manager_mut()
                .get(buffer)
                .expect("buffer")
                .buffer_local_value("header-line-format")
                .expect("header format");
            let rendered =
                neovm_core::emacs_core::xdisp::try_format_mode_line_for_display_with_sources(
                    &mut eval,
                    format,
                    Value::make_window(window.0),
                    Value::make_buffer(buffer),
                    80,
                )
                .unwrap();
            assert_eq!(
                rendered.value().as_runtime_string_owned().as_deref(),
                Some("header")
            );
            assert_eq!(crate::display_status_line::header_line_eval_count(), 0);
        }
        assert_eq!(calls.get(), 1);
        assert_eq!(
            eval.default_value_only_by_name("chrome-query-returned"),
            Some(Value::T)
        );
        assert!(!neovm_core::emacs_core::xdisp::mode_line_display_active(
            &eval
        ));
    }
}

#[test]
fn position_query_cache_requires_fresh_chrome_measurement() {
    let (mut eval, frame, _buffer, window) = incr_editing_frame("line\nline\n", 800, 600);
    eval.eval_str("(setq mode-line-format nil header-line-format nil tab-line-format nil)")
        .unwrap();
    let mut engine = LayoutEngine::new_without_font_metrics();
    let position = WindowLayoutQueryScope::Position {
        target: LispCharPos1::ONE,
    };
    engine
        .query_window_layout(&mut eval, frame, window, position)
        .unwrap();
    assert!(
        engine
            .query_cache
            .get(&eval, frame, window, position)
            .is_none(),
        "a Position cache lookup without a measured partition must be refused"
    );
    crate::engine::viewport_retry_depth_probe::reset();
    engine
        .query_window_layout(&mut eval, frame, window, position)
        .unwrap();
    assert_eq!(
        crate::engine::viewport_retry_depth_probe::max_depth(),
        0,
        "the production Position route measures chrome, then reuses the body"
    );

    // The cache still works for the scope that is allowed to read it.
    let viewport = WindowLayoutQueryScope::Viewport;
    engine
        .query_window_layout(&mut eval, frame, window, viewport)
        .unwrap();
    assert!(
        engine
            .query_cache
            .get(&eval, frame, window, viewport)
            .is_some(),
        "window-end observations must still be cached"
    );
}

#[test]
fn position_query_propagates_deferred_chrome_exit_to_lisp() {
    use neovm_core::window::WindowLayoutQueryOutcome;

    let (mut eval, frame, _buffer, _window) = incr_editing_frame("line\nline\n", 800, 600);
    eval.frame_manager_mut().get_mut(frame).unwrap().initial = false;
    eval.eval_str(
        "(progn
           (setq mode-line-format nil tab-line-format nil
                 header-line-format '(:eval (throw 'chrome-exit 42)))
           (goto-char 1))",
    )
    .unwrap();
    let mut engine = crate::font::metrics::test_catalog::query_engine();
    eval.install_window_layout_query(move |eval, frame, window, scope| {
        match engine.query_window_layout(eval, frame, window, scope) {
            Ok(query) => WindowLayoutQueryOutcome::Ready(query),
            Err(error) => WindowLayoutQueryOutcome::Failed(error),
        }
    })
    .expect("install the layout-query handler");

    // Warm a reusable body first. The next query must still execute chrome
    // and propagate its throw rather than returning that observation.
    eval.eval_str("(setq header-line-format \"warm\")").unwrap();
    assert!(!eval.eval_str("(posn-at-point 1)").unwrap().is_nil());
    eval.eval_str("(setq header-line-format '(:eval (throw 'chrome-exit 42)))")
        .unwrap();

    assert_eq!(
        eval.eval_str("(catch 'chrome-exit (posn-at-point 1))")
            .unwrap(),
        Value::fixnum(42),
        "the chrome throw must reach the enclosing Lisp catch"
    );
    assert!(
        !eval.has_mode_line_display_flow(),
        "the deferred flow must be consumed at the position-query boundary"
    );
}

#[test]
fn position_query_reuses_body_only_after_measuring_the_current_partition() {
    use crate::engine::viewport_retry_depth_probe as probe;
    let (mut eval, frame, _buffer, window) = incr_editing_frame(&"line\n".repeat(80), 800, 600);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    eval.eval_str(
        r#"(setq mode-line-format nil tab-line-format nil
        position-chrome-height 1.0 position-chrome-calls 0
        header-line-format '(:eval (progn
          (setq position-chrome-calls (1+ position-chrome-calls))
          (propertize "header" 'face (list :height position-chrome-height)))))"#,
    )
    .unwrap();
    // Measuring a face `:height` 1.0 -> 4.0 change requires real font metrics
    // (same as `position_query_remeasures_point_dependent_header_height` above);
    // `new_without_font_metrics()` only happened to change height 17 -> 18 via
    // a fractional-ascent +1px inflation bug on a second face.
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    crate::font::metrics::test_catalog::enable_metrics(&mut engine);
    probe::reset();
    let first = query(&mut eval, &mut engine, frame, window, 5);
    assert!(probe::max_depth() > 0);
    probe::reset();
    let repeated = query(&mut eval, &mut engine, frame, window, 5);
    assert_eq!(
        probe::max_depth(),
        0,
        "unchanged measured partition rewalked the body"
    );
    assert_eq!(first, repeated);
    assert_eq!(
        eval.default_value_only_by_name("position-chrome-calls"),
        Some(Value::fixnum(2)),
        "GNU pos_visible_p evaluates chrome once on every call, including body hits"
    );
    eval.eval_str("(setq position-chrome-height 4.0)").unwrap();
    probe::reset();
    let taller = query(&mut eval, &mut engine, frame, window, 5);
    assert!(
        probe::max_depth() > 0,
        "a changed measured partition reused the old body"
    );
    assert!(taller.header_line_height > first.header_line_height);
    assert!(taller.regions.text_body.height < first.regions.text_body.height);
    assert_eq!(
        eval.default_value_only_by_name("position-chrome-calls"),
        Some(Value::fixnum(3)),
        "height convergence must not evaluate chrome twice"
    );
    probe::reset();
    let repeated_tall = query(&mut eval, &mut engine, frame, window, 5);
    assert_eq!(probe::max_depth(), 0);
    assert_eq!(taller, repeated_tall);
    assert_eq!(
        eval.default_value_only_by_name("position-chrome-calls"),
        Some(Value::fixnum(4))
    );
    // Each partition owns its own bounded entry; returning to an unchanged
    // short partition must not replace or reuse the tall partition's rows.
    eval.eval_str("(setq position-chrome-height 1.0)").unwrap();
    probe::reset();
    let short_again = query(&mut eval, &mut engine, frame, window, 5);
    assert_eq!(probe::max_depth(), 0);
    assert_eq!(short_again, first);
}

#[test]
fn position_query_chrome_edits_the_body_before_its_only_walk() {
    let (mut eval, frame, buffer, window) = incr_editing_frame("line\nline\n", 800, 600);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    eval.eval_str(
        r#"(setq mode-line-format nil tab-line-format nil
        position-edit-calls 0 header-line-format
        '(:eval (progn (setq position-edit-calls (1+ position-edit-calls))
          (save-excursion (goto-char 1) (insert "x")) "header")))"#,
    )
    .unwrap();
    let mut engine = LayoutEngine::new_without_font_metrics();
    let observed = query(&mut eval, &mut engine, frame, window, 5);
    assert_eq!(
        eval.default_value_only_by_name("position-edit-calls"),
        Some(Value::fixnum(1)),
        "GNU measures chrome once, then walks the resulting source"
    );
    assert_eq!(
        eval.eval_str("(buffer-string)")
            .unwrap()
            .as_runtime_string_owned()
            .as_deref(),
        Some("xline\nline\n")
    );
    assert_eq!(
        observed.layout_freshness,
        eval.window_display_snapshot_freshness(frame, window, buffer),
        "body geometry must carry the post-chrome source owner"
    );
}

#[test]
fn position_query_cache_hits_with_fontified_span_and_live_mode_line_1166() {
    use crate::engine::viewport_retry_depth_probe as probe;

    let text = "line0\nline1\nline2\nline3\n";
    let (mut eval, frame, _buffer, window) = incr_editing_frame(text, 800, 600);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    // Simulate a live mode-line `:eval` that reads and mutates a mode-line-only
    // cons cell on every chrome measurement (as Emacs's default mode-line does),
    // paired with a jit-lock-style `fontification-functions` hook.
    eval.eval_str(
        r#"(progn
             (setq header-line-format nil
                   tab-line-format nil
                   position-ml-scratch (cons 0 nil)
                   mode-line-format
                   '(:eval (progn
                             (setcar position-ml-scratch (1+ (car position-ml-scratch)))
                             (format "ML-%d" (car position-ml-scratch))))
                   position-fontify-calls 0
                   fontification-functions
                   (list (lambda (start)
                           (setq position-fontify-calls (1+ position-fontify-calls))
                           (put-text-property start (min (point-max) (+ start 20)) 'fontified t))))
             (goto-char 1))"#,
    )
    .unwrap();

    let mut engine = crate::font::metrics::test_catalog::layout_engine();

    // First Position query runs fontification once and populates query_cache.
    let first = query(&mut eval, &mut engine, frame, window, 1);
    assert_eq!(
        eval.default_value_only_by_name("position-fontify-calls"),
        Some(Value::fixnum(1)),
        "first Position query must invoke fontification-functions on unfontified row 0"
    );

    // Second and third Position queries must still evaluate mode-line chrome
    // (GNU pos_visible_p) AND hit query_cache for the body without re-walking
    // or re-calling fontification-functions.
    probe::reset();
    let second = query(&mut eval, &mut engine, frame, window, 1);
    assert_eq!(
        probe::max_depth(),
        0,
        "second Position query must reuse cached body when target row is already fontified"
    );
    assert_eq!(second, first);
    assert_eq!(
        eval.default_value_only_by_name("position-fontify-calls"),
        Some(Value::fixnum(1)),
        "fontified span must not re-invoke fontification-functions"
    );
    assert_eq!(
        eval.eval_str("(car position-ml-scratch)").unwrap(),
        Value::fixnum(2),
        "chrome measurement must still run on every Position query"
    );

    // Stripping `fontified` on row 0 (simulating `jit-lock-after-change`) must
    // invalidate reuse and run fontification-functions again; the call after
    // that must hit query_cache again.
    eval.eval_str("(put-text-property 1 6 'fontified nil)")
        .unwrap();
    probe::reset();
    let after_unfontify = query(&mut eval, &mut engine, frame, window, 1);
    assert!(
        probe::max_depth() > 0,
        "unfontifying row 0 must miss query_cache and run the canonical walk"
    );
    assert_eq!(
        eval.default_value_only_by_name("position-fontify-calls"),
        Some(Value::fixnum(2)),
        "unfontified row 0 must re-invoke fontification-functions"
    );
    probe::reset();
    let after_refontify = query(&mut eval, &mut engine, frame, window, 1);
    assert_eq!(
        probe::max_depth(),
        0,
        "subsequent Position query after refontification must hit query_cache again"
    );
    assert_eq!(after_refontify, after_unfontify);
    assert_eq!(
        eval.default_value_only_by_name("position-fontify-calls"),
        Some(Value::fixnum(2))
    );
}

#[test]
fn position_query_cache_invalidates_when_chrome_mutates_body_collection_1166() {
    use crate::engine::viewport_retry_depth_probe as probe;

    let text = "abcde\n";
    let (mut eval, frame, _buffer, window) = incr_editing_frame(text, 800, 600);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    // A display property cons cell read by the body walk; chrome mutates it on
    // the second Position query without bumping buffer ticks.
    eval.eval_str(
        r#"(progn
             (setq position-body-display (list 'space :width 2)
                   position-mutate-body nil
                   header-line-format nil
                   tab-line-format nil
                   mode-line-format
                   '(:eval (progn
                             (if position-mutate-body
                                 (setcar (cdr (cdr position-body-display)) 8))
                             "ML")))
             (put-text-property 1 2 'display position-body-display)
             (goto-char 1))"#,
    )
    .unwrap();

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let narrow = query(&mut eval, &mut engine, frame, window, 3);
    let narrow_x = narrow.point_for_buffer_pos(LispCharPos1::new(3)).unwrap().x;

    // Unchanged body collection hits query_cache.
    probe::reset();
    let repeated = query(&mut eval, &mut engine, frame, window, 3);
    assert_eq!(probe::max_depth(), 0);
    assert_eq!(repeated, narrow);

    // Chrome mutating the body's display cons MUST invalidate query_cache and
    // recompute the wider space.
    eval.eval_str("(setq position-mutate-body t)").unwrap();
    probe::reset();
    let wide = query(&mut eval, &mut engine, frame, window, 3);
    assert!(
        probe::max_depth() > 0,
        "chrome mutating a body-read cons cell must invalidate query_cache"
    );
    let wide_x = wide.point_for_buffer_pos(LispCharPos1::new(3)).unwrap().x;
    assert!(
        wide_x > narrow_x,
        "recomputed body must observe the mutated display width ({wide_x} > {narrow_x})"
    );
}

#[test]
fn query_cache_rows_reuses_fontified_span_under_active_fontification_functions_1166() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use std::num::NonZeroUsize;

    let text = "row0\nrow1\nrow2\nrow3\nrow4\nrow5\nrow6\nrow7\n";
    let (mut eval, frame, _buffer, window) = incr_editing_frame(text, 800, 600);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    eval.eval_str(
        "(progn
           (setq mode-line-format nil header-line-format nil tab-line-format nil
                 fontification-functions (list 'ignore))
           (put-text-property 1 (point-max) 'fontified t)
           (goto-char 1))",
    )
    .unwrap();

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let rows_scope = WindowLayoutQueryScope::Rows {
        start: LispCharPos1::ONE,
        count: NonZeroUsize::new(4).unwrap(),
    };
    let first = engine
        .query_window_layout(&mut eval, frame, window, rows_scope)
        .unwrap();

    // Moving `window-start` routes `Rows` through
    // `placement::absolute_rows_with_cleared_fontification` while
    // `fontification-functions` is non-nil on a fontified span.
    eval.eval_str("(set-window-start nil 6 t)").unwrap();
    probe::reset();
    let reused = engine
        .query_window_layout(&mut eval, frame, window, rows_scope)
        .unwrap();
    assert_eq!(
        probe::max_depth(),
        0,
        "absolute_rows must reuse fontified Rows cache entry while fontification-functions is active"
    );
    assert_eq!(reused.end(), first.end());

    // Stripping `fontified` on the cached span refuses reuse; moreover, once
    // that unfontified span is cached under the unchanged noop hook (`ignore`),
    // a subsequent query with unchanged `props_modified_tick` and unchanged
    // `fontification-functions` must still walk strictly because
    // `snapshot_fontification_status` reports `Pending`.
    eval.eval_str("(put-text-property 1 5 'fontified nil)")
        .unwrap();
    probe::reset();
    let _refreshed = engine
        .query_window_layout(&mut eval, frame, window, rows_scope)
        .unwrap();
    assert!(
        probe::max_depth() > 0,
        "unfontifying the cached span must refuse reuse and run the canonical walk"
    );
    probe::reset();
    let _still_pending = engine
        .query_window_layout(&mut eval, frame, window, rows_scope)
        .unwrap();
    assert!(
        probe::max_depth() > 0,
        "an unfontified cached span with unchanged props_modified_tick must still miss strictly via snapshot_fontification_status"
    );
}

#[test]
fn retained_rows_query_reuses_fontified_gui_rows_after_hook_installed_1166() {
    use std::num::NonZeroUsize;

    let text = "row0\nrow1\nrow2\nrow3\nrow4\nrow5\n";
    let (mut eval, frame, _buffer, window) = incr_editing_frame(text, 800, 600);
    realize_test_gui_frame(&mut eval, frame);
    eval.eval_str(
        "(progn
           (setq mode-line-format nil header-line-format nil tab-line-format nil
                 cursor-type nil fontification-functions nil)
           (put-text-property 1 (point-max) 'fontified t)
           (goto-char 1))",
    )
    .unwrap();

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame);

    // Interior row slice: starts at "row1\n" (pos 6), spans 2 rows, bracketed
    // by "row0\n" before and "row3\n" after.
    let scope = WindowLayoutQueryScope::Rows {
        start: LispCharPos1::new(6),
        count: NonZeroUsize::new(2).unwrap(),
    };
    assert!(
        engine
            .query_published_gui_rows(&eval, frame, window, scope)
            .is_some(),
        "baseline published GUI rows must serve an interior slice"
    );

    // Setting `fontification-functions` post-display on an already-fontified
    // buffer must still allow `query_published_gui_rows` to serve the slice.
    eval.eval_str("(setq fontification-functions (list 'ignore))")
        .unwrap();
    assert!(
        engine
            .query_published_gui_rows(&eval, frame, window, scope)
            .is_some(),
        "published GUI rows must stay reusable after setting fontification-functions on a fontified buffer"
    );

    // Republish an unfontified buffer with `fontification-functions = nil`,
    // then ONLY install `fontification-functions` without touching any text
    // properties. Because `props_modified_tick` is unchanged, `match_for_reuse`
    // succeeds and refusal isolates `snapshot_fontification_status`.
    eval.eval_str(
        "(progn
           (setq fontification-functions nil)
           (put-text-property 6 10 'fontified nil))",
    )
    .unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    assert!(
        engine
            .query_published_gui_rows(&eval, frame, window, scope)
            .is_some(),
        "published unfontified GUI rows must serve while fontification-functions is nil"
    );
    eval.eval_str("(setq fontification-functions (list 'ignore))")
        .unwrap();
    assert!(
        engine
            .query_published_gui_rows(&eval, frame, window, scope)
            .is_none(),
        "installing fontification-functions on an unfontified published buffer must refuse reuse strictly via snapshot_fontification_status"
    );
}

#[test]
fn position_query_reuses_fontified_prefix_when_later_rows_unfontified_1171() {
    use crate::engine::viewport_retry_depth_probe as probe;
    use neovm_core::window::display::{FontificationSpan, WindowDisplayContextExt};

    let text = "row0\nrow1\nrow2\nrow3\n";
    let (mut eval, frame, buffer, window) = incr_editing_frame(text, 800, 600);
    realize_test_gui_frame(&mut eval, frame);
    // Render a retained snapshot while `fontification-functions` is nil, with
    // rows 0..1 (`1..11`) fontified and rows 2..3 (`11..21`) unfontified.
    eval.eval_str(
        "(progn
           (setq mode-line-format nil header-line-format nil tab-line-format nil
                 cursor-type nil fontification-functions nil)
           (put-text-property 1 11 'fontified t)
           (goto-char 1))",
    )
    .unwrap();

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame);

    // Install `fontification-functions` post-display without editing buffer
    // text properties (`props_modified_tick` unchanged).
    eval.eval_str("(setq fontification-functions (list 'ignore))")
        .unwrap();
    let current = eval
        .window_display_snapshot_freshness_at_live_point(frame, window, buffer)
        .unwrap();
    // Retained viewport snapshot must refuse `EntireSnapshot` (rows 2..3 lack
    // `fontified`), accept `PrefixThrough` on fontified rows 0..1, and refuse
    // `PrefixThrough` on unfontified row 2.
    assert!(
        eval.fresh_window_display_snapshot_for_span(
            frame,
            window,
            &current,
            FontificationSpan::EntireSnapshot,
        )
        .is_none()
    );
    assert!(
        eval.fresh_window_display_snapshot_for_span(
            frame,
            window,
            &current,
            FontificationSpan::PrefixThrough(LispCharPos1::new(6)),
        )
        .is_some()
    );
    assert!(
        eval.fresh_window_display_snapshot_for_span(
            frame,
            window,
            &current,
            FontificationSpan::PrefixThrough(LispCharPos1::new(11)),
        )
        .is_none()
    );

    // In `query_cache`, a `Position { target: 6 }` walk stops after row 1, so
    // it never invokes `fontification-functions` on unfontified rows 2..3 and
    // caches cleanly; subsequent `Position` queries on rows 0..1 hit
    // `query_cache` while `Position { target: 11 }` misses and walks.
    let _seed = query(&mut eval, &mut engine, frame, window, 6);
    probe::reset();
    let row0 = query(&mut eval, &mut engine, frame, window, 1);
    assert_eq!(
        probe::max_depth(),
        0,
        "Position query on fontified prefix row 0 must hit query_cache despite unfontified tail rows"
    );
    assert!(row0.point_for_buffer_pos(LispCharPos1::new(1)).is_some());

    probe::reset();
    let _row2 = query(&mut eval, &mut engine, frame, window, 11);
    assert!(
        probe::max_depth() > 0,
        "Position query on unfontified row 2 must refuse prefix reuse and walk"
    );
}

#[test]
fn position_query_fontification_does_not_pollute_observed_envelope_1167() {
    use neovm_value::tagged::collection_reads::{
        CompiledJournalMode, force_compiled_journal_for_test, observed_already_published_for_test,
    };

    struct ObservedModeGuard;
    impl Drop for ObservedModeGuard {
        fn drop(&mut self) {
            force_compiled_journal_for_test(None);
        }
    }
    force_compiled_journal_for_test(Some(CompiledJournalMode::Observed));
    let _mode = ObservedModeGuard;

    let text = "line 0\nline 1\nline 2\n";
    let (mut eval, frame, _buffer, window) = incr_editing_frame(text, 800, 600);
    realize_test_gui_frame(&mut eval, frame);
    eval.eval_str(
        r#"(progn
             (setq mode-line-format nil header-line-format nil tab-line-format nil
                   cursor-type nil
                   neomacs-1167-fontify-cons nil
                   neomacs-1167-fontify-calls 0
                   fontification-functions
                   (list (lambda (pos)
                           (setq neomacs-1167-fontify-calls (1+ neomacs-1167-fontify-calls))
                           (let ((cell (cons pos (vector pos (1+ pos)))))
                             (setq neomacs-1167-fontify-cons cell)
                             (+ (car cell) (aref (cdr cell) 0)))
                           (put-text-property pos (min (point-max) (+ pos 7)) 'fontified t))))
             (put-text-property 1 (point-max) 'fontified nil)
             (goto-char 1))"#,
    )
    .unwrap();

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let snapshot = query(&mut eval, &mut engine, frame, window, 1);
    assert!(
        snapshot
            .point_for_buffer_pos(LispCharPos1::new(1))
            .is_some()
    );

    let calls = eval
        .eval_str("neomacs-1167-fontify-calls")
        .unwrap()
        .as_fixnum()
        .unwrap();
    assert!(calls > 0, "fontification-functions must have executed");

    let fontify_cons = eval.eval_str("neomacs-1167-fontify-cons").unwrap();
    assert!(
        !observed_already_published_for_test(fontify_cons.bits()),
        "transient cons cell created and read inside fontification-functions must not be published into ObservedEnvelope"
    );
    let fontify_vec = eval.eval_str("(cdr neomacs-1167-fontify-cons)").unwrap();
    assert!(
        !observed_already_published_for_test(fontify_vec.bits()),
        "transient vector created and read inside fontification-functions must not be published into ObservedEnvelope"
    );

    // A declining `fontification-functions` hook whose decision depends on an
    // unrecorded Lisp cons cell must STILL re-run on subsequent queries (gated
    // by `snapshot_fontification_status_for_span`), and once the cons cell is
    // flipped to enable fontification it must apply the new text properties.
    eval.eval_str(
        r#"(progn
             (setq neomacs-1167-flag (cons nil nil)
                   neomacs-1167-declining-calls 0
                   fontification-functions
                   (list (lambda (pos)
                           (setq neomacs-1167-declining-calls (1+ neomacs-1167-declining-calls))
                           (if (car neomacs-1167-flag)
                               (progn
                                 (put-text-property pos (min (point-max) (+ pos 7)) 'fontified t)
                                 (put-text-property pos (min (point-max) (+ pos 7)) 'face 'bold))))))
             (put-text-property 1 (point-max) 'fontified nil))"#,
    )
    .unwrap();
    let _first_declined = query(&mut eval, &mut engine, frame, window, 1);
    let calls1 = eval
        .eval_str("neomacs-1167-declining-calls")
        .unwrap()
        .as_fixnum()
        .unwrap();
    assert!(calls1 > 0);
    let flag_cons = eval.eval_str("neomacs-1167-flag").unwrap();
    assert!(
        !observed_already_published_for_test(flag_cons.bits()),
        "cons cell read only inside fontification-functions must not pollute ObservedEnvelope"
    );

    // Mutate only the unrecorded cons cell; next query must still miss cache
    // because the span remains unfontified, run the hook, and fontify it.
    eval.eval_str("(setcar neomacs-1167-flag t)").unwrap();
    let _after_flip = query(&mut eval, &mut engine, frame, window, 1);
    let calls2 = eval
        .eval_str("neomacs-1167-declining-calls")
        .unwrap()
        .as_fixnum()
        .unwrap();
    assert!(
        calls2 > calls1,
        "declining fontification-functions must re-run on subsequent query despite paused observation"
    );
    assert_eq!(
        eval.eval_str("(get-text-property 1 'fontified)").unwrap(),
        Value::T
    );
    assert_eq!(
        eval.eval_str("(get-text-property 1 'face)").unwrap(),
        Value::symbol("bold")
    );
}
