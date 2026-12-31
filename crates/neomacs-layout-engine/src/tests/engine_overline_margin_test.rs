//! Unit tests for GNU `overline-margin` row-height and ascent expansion.
use super::*;
use crate::neovm_bridge::ResolvedFace;
use crate::types::OverlineMargin;
use neomacs_display_protocol::{DeviceScale, GnuPixelUnit};
use neovm_core::window::{FrameId, WindowId};

fn first_two_row_metrics(
    engine: &mut LayoutEngine,
    eval: &mut Context,
    frame: FrameId,
    window: WindowId,
) -> Vec<(f32, f32, f32)> {
    let FrameLayoutAttempt::Prepared(output) = engine.redisplay_frame_attempt(eval, frame) else {
        panic!("frame should prepare");
    };
    output
        .window_matrices
        .iter()
        .find(|entry| entry.window_id.get() == window.0 as i64)
        .unwrap()
        .matrix
        .rows
        .iter()
        .take(2)
        .map(|row| (row.pixel_y, row.height_px, row.ascent_px))
        .collect()
}

#[test]
fn overline_expands_row_ascent_and_height_by_overline_margin_and_invalidates_retained_rows() {
    let (mut eval, frame, _buffer, window) = incr_editing_frame("hello\nworld\n", 800, 240);
    realize_test_gui_frame(&mut eval, frame);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    crate::font::metrics::test_catalog::enable_metrics(&mut engine);

    let plain = first_two_row_metrics(&mut engine, &mut eval, frame, window);
    let base_h = plain[0].1;
    let base_a = plain[0].2;

    eval.eval_str("(put-text-property 1 6 'face '(:overline t))")
        .unwrap();

    // Default `overline-margin` = 2 adds 2 px to ascent and total height only
    // on the overlined row, shifting the row below by +2 px.
    let default_ov = first_two_row_metrics(&mut engine, &mut eval, frame, window);
    assert_eq!(default_ov[0].1, base_h + 2.0);
    assert_eq!(default_ov[0].2, base_a + 2.0);
    assert_eq!(default_ov[1].0, default_ov[0].0 + base_h + 2.0);
    assert_eq!(default_ov[1].1, base_h);

    // Mutating `overline-margin` without touching buffer text must invalidate
    // the retained window matrix and update row height immediately.
    eval.eval_str("(setq overline-margin 5)").unwrap();
    let margin_5 = first_two_row_metrics(&mut engine, &mut eval, frame, window);
    assert_eq!(margin_5[0].1, base_h + 5.0);
    assert_eq!(margin_5[0].2, base_a + 5.0);
    assert_eq!(margin_5[1].0, margin_5[0].0 + base_h + 5.0);

    // Negative `overline-margin` clamps to 0 (GNU `clip_to_bounds (0, overline_margin, 1000000)`).
    eval.eval_str("(setq overline-margin -4)").unwrap();
    let margin_neg = first_two_row_metrics(&mut engine, &mut eval, frame, window);
    assert_eq!(margin_neg[0].1, base_h);
    assert_eq!(margin_neg[0].2, base_a);

    // Buffer-local override takes precedence over global value.
    eval.eval_str("(setq overline-margin 2)").unwrap();
    eval.eval_str("(set (make-local-variable 'overline-margin) 6)")
        .unwrap();
    let local_6 = first_two_row_metrics(&mut engine, &mut eval, frame, window);
    assert_eq!(local_6[0].1, base_h + 6.0);
    assert_eq!(local_6[0].2, base_a + 6.0);
}

#[test]
fn overline_combines_additively_with_positive_box_and_skips_blank_and_tab_rows() {
    let (mut eval, frame, _buffer, window) = incr_editing_frame("hello\nworld\n", 800, 240);
    realize_test_gui_frame(&mut eval, frame);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    crate::font::metrics::test_catalog::enable_metrics(&mut engine);

    let plain = first_two_row_metrics(&mut engine, &mut eval, frame, window);
    let base_h = plain[0].1;
    let base_a = plain[0].2;

    // Positive `:box (:line-width 2)` adds +2 to ascent and +2 to descent (+4 total);
    // `:overline t` adds +2 to ascent (+6 total, +4 ascent).
    eval.eval_str("(put-text-property 1 6 'face '(:overline t :box (:line-width 2)))")
        .unwrap();
    let boxed_ov = first_two_row_metrics(&mut engine, &mut eval, frame, window);
    assert_eq!(boxed_ov[0].1, base_h + 6.0);
    assert_eq!(boxed_ov[0].2, base_a + 4.0);

    // Blank newline-only line with `:overline t` must NOT expand (GNU `xdisp.c:33754-33851`).
    eval.eval_str(
        "(progn (erase-buffer) (insert (propertize \"\\n\" 'face '(:overline t)) \"world\\n\"))",
    )
    .unwrap();
    let blank_ov = first_two_row_metrics(&mut engine, &mut eval, frame, window);
    assert_eq!(blank_ov[0].1, base_h);
    assert_eq!(blank_ov[0].2, base_a);

    // Tab-only line with `:overline t` or `:box (:line-width 2)` must NOT expand
    // (GNU `xdisp.c:33852-33947`).
    eval.eval_str(
        "(progn (erase-buffer) (insert (propertize \"\\t\" 'face '(:overline t :box (:line-width 2))) \"\\nworld\\n\"))",
    )
    .unwrap();
    let tab_ov = first_two_row_metrics(&mut engine, &mut eval, frame, window);
    assert_eq!(tab_ov[0].1, base_h);
    assert_eq!(tab_ov[0].2, base_a);
}

#[test]
fn overline_margin_scales_consistently_with_box_line_width_at_hidpi_scale_2() {
    let scale_2 = DeviceScale::new(2.0).unwrap();
    let device = GnuPixelUnit::DevicePixel(scale_2);
    let two_gnu_px = GnuPixelUnit::on_host(scale_2).to_logical_px(2);
    assert_eq!(OverlineMargin::from_gnu(2).logical_px(device), 1.0);
    assert_eq!(OverlineMargin::from_gnu(-5).logical_px(device), 0.0);
    assert_eq!(
        OverlineMargin::from_gnu(2_000_000).gnu_value(),
        OverlineMargin::MAX_GNU_VALUE as u32
    );

    let (mut eval, frame, _buffer, window) = incr_editing_frame("hello\nworld\n", 800, 240);
    realize_test_gui_frame(&mut eval, frame);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .device_scale_factor = 2.0;

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    crate::font::metrics::test_catalog::enable_metrics(&mut engine);

    let plain = first_two_row_metrics(&mut engine, &mut eval, frame, window);
    let base_h = plain[0].1;
    let base_a = plain[0].2;

    // GNU `overline-margin` = 2 adds the same height as one edge of
    // `:box (:line-width 2)`, whatever a GNU pixel is on this platform.
    eval.eval_str("(put-text-property 1 6 'face '(:overline t))")
        .unwrap();
    let ov_only = first_two_row_metrics(&mut engine, &mut eval, frame, window);
    assert_eq!(ov_only[0].1, base_h + two_gnu_px);
    assert_eq!(ov_only[0].2, base_a + two_gnu_px);

    eval.eval_str("(put-text-property 1 6 'face '(:overline t :box (:line-width 2)))")
        .unwrap();
    let ov_and_box = first_two_row_metrics(&mut engine, &mut eval, frame, window);
    assert_eq!(ov_and_box[0].1, base_h + 3.0 * two_gnu_px);
    assert_eq!(ov_and_box[0].2, base_a + 2.0 * two_gnu_px);
}

#[test]
fn tty_frame_ignores_overline_margin() {
    let (mut eval, frame, _buffer, window) = incr_editing_frame("hello\nworld\n", 80, 24);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .set_window_system(None);
    eval.frame_manager_mut().get_mut(frame).unwrap().char_width = 1.0;
    eval.frame_manager_mut().get_mut(frame).unwrap().char_height = 1.0;
    eval.eval_str("(setq overline-margin 6)").unwrap();
    eval.eval_str("(put-text-property 1 6 'face '(:overline t))")
        .unwrap();

    let mut engine = LayoutEngine::new();
    let rows = first_two_row_metrics(&mut engine, &mut eval, frame, window);
    assert_eq!(rows[0].1, 1.0);
    assert_eq!(rows[1].0, 1.0);
    assert_eq!(rows[1].1, 1.0);
}

#[test]
fn glyphless_acronym_ignores_overline_margin() {
    let (mut eval, frame, _buffer, window) = incr_editing_frame("\u{200b}\nworld\n", 800, 240);
    realize_test_gui_frame(&mut eval, frame);
    eval.eval_str(
        "(let ((tbl (make-char-table 'glyphless-char-display))) \
           (set-char-table-range tbl #x200b \"ZWS\") \
           (set (make-local-variable 'glyphless-char-display) tbl))",
    )
    .unwrap();
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    crate::font::metrics::test_catalog::enable_metrics(&mut engine);

    let plain = first_two_row_metrics(&mut engine, &mut eval, frame, window);
    eval.eval_str("(setq overline-margin 6)").unwrap();
    eval.eval_str("(put-text-property 1 2 'face '(:overline t))")
        .unwrap();
    let overlined = first_two_row_metrics(&mut engine, &mut eval, frame, window);
    assert_eq!(overlined[0].1, plain[0].1);
    assert_eq!(overlined[0].2, plain[0].2);
}

#[test]
fn gui_ascii_segment_fast_path_matches_glyph_measurer_for_overline() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buf_id = eval.buffer_manager().current_buffer_id().unwrap();
    eval.eval_str("(insert \"hello\")").unwrap();
    let buf = eval.buffer_manager().get(buf_id).unwrap();

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    crate::font::metrics::test_catalog::enable_metrics(&mut engine);

    let mut resolved = ResolvedFace::default();
    resolved.overline = true;
    let face_id = FaceId::new(1);
    let margin = OverlineMargin::from_gnu(5);
    let mut realizer = DisplayRowFaceRealizer::new(engine.test_frame_fonts());
    let realized_face = realizer.realize_face(face_id, &resolved, 8.0, 12.0, 16.0);
    let fallback =
        crate::display_row::metrics::DisplayRowMeasuredFaceMetrics::new(8.0, 16.0, 12.0, 8.0);

    let fast = crate::display_row::face_state::measure_gui_ascii_segment(
        buf,
        neovm_core::buffer::EmacsByteRange::new(
            neovm_core::buffer::EmacsBytePos::new(0),
            neovm_core::buffer::EmacsBytePos::new(5),
        ),
        face_id,
        &resolved,
        fallback,
        8.0,
        DisplayRowMeasurementMode::ConcreteFont,
        margin,
        engine.test_frame_fonts(),
        crate::display_row::builder::DisplayRowPosition::new(0.0, 0),
        400.0,
    );
    let crate::display_row::face_state::GuiAsciiSegmentMeasure::Fit {
        metrics: fast_metrics,
        ..
    } = fast
    else {
        panic!("expected printable ASCII segment to fit");
    };

    let faces = [realized_face];
    let mut measurer = DisplayRowGlyphMeasurer::with_mode(
        &faces,
        engine.font_metrics_service_mut(),
        8.0,
        DisplayRowMeasurementMode::ConcreteFont,
        margin,
    );
    let slow_metrics = crate::display_row::builder::DisplayGlyphMeasurer::glyph_vertical_metrics_px(
        &mut measurer,
        'h',
        face_id,
    );
    assert_eq!(fast_metrics, slow_metrics);
    assert!(fast_metrics.is_some());

    // Tab must not receive `overline-margin`, while `space-width` does.
    let tab_metrics = crate::display_row::builder::DisplayGlyphMeasurer::glyph_vertical_metrics_px(
        &mut measurer,
        '\t',
        face_id,
    )
    .unwrap();
    let space_width_metrics =
        crate::display_row::builder::DisplayGlyphMeasurer::space_width_vertical_metrics_px(
            &mut measurer,
            face_id,
        )
        .unwrap();
    assert_eq!(
        fast_metrics.unwrap().height_px() - tab_metrics.height_px(),
        5.0
    );
    assert_eq!(space_width_metrics, fast_metrics.unwrap());
}
