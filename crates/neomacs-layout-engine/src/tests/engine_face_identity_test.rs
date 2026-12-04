//! Real frame-output regressions for buffer-local face realization.
use super::*;

#[test]
fn scaled_buffer_synthetic_glyphs_have_their_own_realized_default_face() {
    let (mut eval, frame_id, buffer_id, window_id) = incr_editing_frame("abcdef\n", 800, 240);
    realize_test_gui_frame(&mut eval, frame_id);
    eval.buffer_manager_mut()
        .get_mut(buffer_id)
        .unwrap()
        .set_buffer_local(
            "face-remapping-alist",
            Value::list(vec![Value::list(vec![
                Value::symbol("default"),
                Value::list(vec![Value::keyword("height"), Value::make_float(0.75)]),
                Value::symbol("default"),
            ])]),
        );
    let neovm_core::window::Window::Leaf {
        hscroll, display, ..
    } = eval
        .frame_manager_mut()
        .get_mut(frame_id)
        .unwrap()
        .find_window_mut(window_id)
        .unwrap()
    else {
        panic!("text window");
    };
    *hscroll = 3;
    // GNU emits a text truncation marker only without the corresponding
    // fringe (xdisp.c:26717). This test observes that marker's realized face.
    display.left_fringe_width = 0;
    display.right_fringe_width = 0;

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);
    let state = engine
        .last_frame_display_state
        .as_ref()
        .expect("frame output");
    let default = state.faces.get(&FaceId::new(0)).expect("frame default");
    let (marker, body) = marker_and_body(state, window_id);
    assert_ne!(
        marker.face_id,
        FaceId::new(0),
        "a remapped marker must not overwrite the canonical default face"
    );
    assert_eq!(
        marker.face_id, body.face_id,
        "GNU produces the marker with the buffer's remapped default face"
    );
    let marker_face = state
        .faces
        .get(&marker.face_id)
        .expect("published marker face");
    // #873: GNU `merge_face_heights` merges `:height 0.75` against the
    // default face's tenths-of-a-point height before `POINT_TO_PIXEL`
    // conversion, rather than multiplying the rounded pixel `font_size`.
    let font_sizing = crate::font::sizing::FontSizing::native_gui();
    let default_tenths =
        font_sizing.face_height_tenths_for_layout_pixels(default.font_size.round() as u32);
    let expected_size =
        font_sizing.face_height_to_layout_pixels((0.75 * default_tenths as f64) as i32);
    assert_eq!(marker_face.font_size, expected_size);
}

#[test]
fn hscroll_faces_remain_distinct_across_scaled_and_unscaled_windows() {
    let (mut eval, frame_id, _buffer_id, main) = incr_editing_frame("abcdef\n", 800, 240);
    realize_test_gui_frame(&mut eval, frame_id);
    let side_buffer = eval.buffer_manager_mut().create_buffer("*treemacs-scale*");
    let buffer = eval.buffer_manager_mut().get_mut(side_buffer).unwrap();
    buffer.insert("abcdef\n");
    // Treemacs' configured text-scale amount -1.5, using the standard 1.2 step.
    buffer.set_buffer_local(
        "face-remapping-alist",
        Value::list(vec![Value::list(vec![
            Value::symbol("default"),
            Value::list(vec![
                Value::keyword("height"),
                Value::make_float(0.7607257743127308),
            ]),
            Value::symbol("default"),
        ])]),
    );
    let side = eval
        .frame_manager_mut()
        .split_window(
            frame_id,
            main,
            neovm_core::window::SplitDirection::Horizontal,
            side_buffer,
            None,
            neovm_core::window::SplitPlacement::AfterTarget,
        )
        .unwrap();
    for window_id in [main, side] {
        let neovm_core::window::Window::Leaf {
            hscroll, display, ..
        } = eval
            .frame_manager_mut()
            .get_mut(frame_id)
            .unwrap()
            .find_window_mut(window_id)
            .unwrap()
        else {
            panic!("text window");
        };
        *hscroll = 3;
        // Exercise the marker-producing path in both windows explicitly.
        display.left_fringe_width = 0;
        display.right_fringe_width = 0;
    }
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    crate::font::metrics::test_catalog::enable_metrics(&mut engine);
    for _ in 0..2 {
        engine.layout_frame_rust(&mut eval, frame_id);
        let state = engine.last_frame_display_state.as_ref().unwrap();
        let (main_marker, main_body) = marker_and_body(state, main);
        let (side_marker, side_body) = marker_and_body(state, side);
        assert_eq!(main_marker.face_id, FaceId::new(0));
        assert_eq!(
            state.faces[&main_marker.face_id].font_size,
            state.faces[&main_body.face_id].font_size
        );
        assert_ne!(side_marker.face_id, main_marker.face_id);
        assert_eq!(
            state.faces[&side_marker.face_id].font_size,
            state.faces[&side_body.face_id].font_size
        );
        // #873: GNU `merge_face_heights` merges the relative scale in tenths
        // of a point before `POINT_TO_PIXEL` conversion.
        let font_sizing = crate::font::sizing::FontSizing::native_gui();
        let main_tenths = font_sizing.face_height_tenths_for_layout_pixels(
            state.faces[&main_marker.face_id].font_size.round() as u32,
        );
        let expected_side_size = font_sizing
            .face_height_to_layout_pixels((0.7607257743127308 * main_tenths as f64) as i32);
        assert_eq!(
            state.faces[&side_marker.face_id].font_size,
            expected_side_size
        );
        activate_last_engine_presentation(&mut eval, &engine, frame_id);
    }
}

/// A face spec that contains `(make-symbol ":foo-probe-unique")` must not put
/// that name in the obarray. `Value::keyword` interns; the window-start probe
/// looks the name up and must leave `(intern-soft ":foo-probe-unique")` nil.
#[test]
fn layout_of_uninterned_face_keyword_does_not_intern_the_name() {
    let (mut eval, frame, _, window) = incr_editing_frame("probe line\n", 800, 600);
    realize_test_gui_frame(&mut eval, frame);
    let before = eval
        .eval_str(r#"(intern-soft ":foo-probe-unique")"#)
        .unwrap();
    assert!(
        before.is_nil(),
        "name must start uninterned, got {before:?}"
    );
    eval.eval_str(
        r#"(put-text-property (point-min) (point-max) 'face
             (list (make-symbol ":foo-probe-unique") :weight 'bold))"#,
    )
    .unwrap();
    let installed = eval
        .eval_str(r#"(intern-soft ":foo-probe-unique")"#)
        .unwrap();
    assert!(
        installed.is_nil(),
        "installing the face spec interned the name: {installed:?}"
    );
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    crate::font::metrics::test_catalog::enable_metrics(&mut engine);
    engine.layout_frame_rust(&mut eval, frame);
    let state = engine
        .last_frame_display_state
        .as_ref()
        .expect("window-system layout");
    let laid_out = state.window_matrices.iter().any(|entry| {
        entry.window_id.get() == window.0 as i64
            && entry
                .matrix
                .rows
                .iter()
                .any(|row| row.enabled && row.role == GlyphRowRole::Text)
    });
    assert!(laid_out, "selected window must lay out a text row");
    let after = eval
        .eval_str(r#"(intern-soft ":foo-probe-unique")"#)
        .unwrap();
    assert!(
        after.is_nil(),
        "redisplay interned :foo-probe-unique from the face spec: {after:?}"
    );
}

fn marker_and_body(
    state: &neomacs_display_protocol::glyph_matrix::FrameDisplayState,
    window_id: neovm_core::window::WindowId,
) -> (&Glyph, &Glyph) {
    let window = state
        .window_matrices
        .iter()
        .find(|entry| entry.window_id.get() == window_id.0 as i64)
        .expect("scaled window output");
    let glyphs = || {
        window
            .matrix
            .rows
            .iter()
            .filter(|row| row.enabled && row.role == GlyphRowRole::Text)
            .flat_map(|row| row.glyphs[GlyphArea::Text.index()].iter())
    };
    let marker = glyphs()
        .find(|glyph| glyph.provenance == GlyphProvenance::LeftTruncation)
        .expect("horizontal-scroll marker must be present");
    let is_body = |glyph: &&Glyph| {
        matches!(glyph.provenance, GlyphProvenance::Buffer { .. })
            && matches!(glyph.glyph_type, GlyphType::Char { .. })
    };
    let body = glyphs().find(is_body).expect("visible source text");
    assert!(
        glyphs()
            .filter(is_body)
            .all(|glyph| glyph.face_id == body.face_id),
        "all visible unstyled source glyphs must share the realized body face"
    );
    (marker, body)
}
