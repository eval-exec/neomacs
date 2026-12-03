use super::*;

fn replacement_rows(prefix_len: usize, fringe_width: i64) -> (u16, Vec<(Option<u16>, String)>) {
    rendered_rows(
        "X\n",
        &format!(
            r#"(put-text-property 1 2 'display (concat (make-string {prefix_len} ?p) "\nx"))"#,
        ),
        fringe_width,
    )
}

fn rendered_rows(
    buffer_text: &str,
    display_setup: &str,
    fringe_width: i64,
) -> (u16, Vec<(Option<u16>, String)>) {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert(buffer_text);
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("right-clipped-replacement", 160, 200, buffer);
    let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
    frame.set_window_system(Some(Value::symbol("neo")));
    frame.set_parameter(Value::symbol("left-fringe"), Value::fixnum(fringe_width));
    frame.set_parameter(Value::symbol("right-fringe"), Value::fixnum(fringe_width));
    let window = frame.selected_window;
    eval.eval_str(&format!(
        r#"(setq truncate-lines t auto-hscroll-mode nil mode-line-format nil)
           {display_setup}
           (goto-char 1) (set-window-start nil 1 t) (set-window-hscroll nil 0)"#,
    ))
    .expect("replacement setup");
    let right_arrow = eval
        .eval_str("(get 'right-arrow 'fringe)")
        .expect("right-arrow property")
        .as_fixnum()
        .expect("right-arrow index") as u16;
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);
    let rows: Vec<_> = engine
        .last_frame_display_state
        .as_ref()
        .expect("display state")
        .window_matrices
        .iter()
        .find(|entry| entry.window_id.get() == window.0 as i64)
        .expect("selected window")
        .matrix
        .rows
        .iter()
        .filter(|row| row.enabled && row.role == GlyphRowRole::Text)
        .take(2)
        .map(|row| {
            let text: String = row.glyphs[GlyphArea::Text.index()]
                .iter()
                .filter_map(|glyph| match glyph.glyph_type {
                    GlyphType::Char { ch } => Some(ch),
                    _ => None,
                })
                .collect();
            (
                row.right_fringe_bitmap.map(|bitmap| bitmap.bitmap_index),
                text,
            )
        })
        .collect();
    assert_eq!(rows.len(), 2, "the string newline must open a second row");
    assert!(rows[0].1.contains('p'), "first replacement row: {rows:?}");
    assert!(rows[1].1.contains('x'), "second replacement row: {rows:?}");
    (right_arrow, rows)
}

#[test]
fn right_clipped_replacement_marks_only_its_truncated_row_with_right_arrow() {
    // GNU display_line sets truncated_on_right_p before advancing the pushed
    // iterator to its next explicit newline (src/xdisp.c:26694-26696).
    let (arrow, short) = replacement_rows(3, 8);
    assert!(short.iter().all(|(bitmap, _)| *bitmap != Some(arrow)));
    let (arrow, long) = replacement_rows(300, 8);
    assert_eq!(
        long[0].0,
        Some(arrow),
        "the clipped row needs its right arrow"
    );
    assert_ne!(
        long[1].0,
        Some(arrow),
        "the following short row is complete"
    );
}

#[test]
fn right_clipped_replacement_marks_only_its_truncated_row_without_fringes() {
    let (_, short) = replacement_rows(3, 0);
    assert!(short.iter().all(|(_, text)| !text.contains('$')));
    let (_, long) = replacement_rows(300, 0);
    assert!(
        long[0].1.contains('$'),
        "the clipped row needs its $ marker: {long:?}"
    );
    assert!(
        !long[1].1.contains('$'),
        "the following short row is complete: {long:?}"
    );
}

#[test]
fn right_clipped_buffer_marks_only_its_truncated_row_without_fringes() {
    let (_, short) = rendered_rows("ppp\nx\n", "", 0);
    assert!(short.iter().all(|(_, text)| !text.contains('$')));
    let (_, long) = rendered_rows(&format!("{}\nx\n", "p".repeat(300)), "", 0);
    assert!(
        long[0].1.contains('$'),
        "the clipped buffer row needs its $ marker: {long:?}"
    );
    assert!(
        !long[1].1.contains('$'),
        "the following short buffer row is complete: {long:?}"
    );
}
