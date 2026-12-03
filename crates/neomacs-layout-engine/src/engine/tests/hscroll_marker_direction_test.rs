use super::*;
use neomacs_display_protocol::glyph_matrix::GlyphRow;

#[derive(Clone, Copy, Debug)]
enum MarkerDirection {
    Auto,
    RightToLeft,
    LeftToRight,
    Off,
}

impl MarkerDirection {
    fn setup(self) -> &'static str {
        match self {
            Self::Auto => "(setq bidi-display-reordering t bidi-paragraph-direction nil)",
            Self::RightToLeft => {
                "(setq bidi-display-reordering t bidi-paragraph-direction 'right-to-left)"
            }
            Self::LeftToRight => {
                "(setq bidi-display-reordering t bidi-paragraph-direction 'left-to-right)"
            }
            Self::Off => "(setq bidi-display-reordering nil bidi-paragraph-direction nil)",
        }
    }

    fn reversed(self) -> bool {
        matches!(self, Self::Auto | Self::RightToLeft)
    }
}

fn marker_direction_rows(
    letters: usize,
    hscroll: usize,
    width: u32,
    left_fringe: i64,
    right_fringe: i64,
    direction: MarkerDirection,
) -> Vec<GlyphRow> {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().expect("buffer").id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .expect("buffer")
        .insert(&format!("{}\n", "א".repeat(letters)));
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("marker-direction", width, 200, buffer);
    let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
    frame.set_window_system(Some(Value::symbol("neo")));
    frame.set_parameter(Value::symbol("left-fringe"), Value::fixnum(left_fringe));
    frame.set_parameter(Value::symbol("right-fringe"), Value::fixnum(right_fringe));
    let window = frame.selected_window;
    // Hebrew fallback can differ from the frame grid. The final-source-glyph
    // assertion below proves that the retained tail fits without right clipping.
    eval.eval_str(&format!(
        r#"(internal-set-lisp-face-attribute 'default :family "DejaVu Sans Mono" (selected-frame))
           (setq truncate-lines t auto-hscroll-mode nil mode-line-format nil)
           {}
           (goto-char {}) (set-window-start nil 1 t) (set-window-hscroll nil {hscroll})"#,
        direction.setup(),
        hscroll + 1,
    ))
    .expect("marker direction setup");
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);
    engine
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
        .map(|row| row.as_ref().clone())
        .collect()
}

fn marker_row_text(row: &GlyphRow) -> String {
    let mut text = String::new();
    for glyph in &row.glyphs[GlyphArea::Text.index()] {
        if glyph.padding {
            continue;
        }
        match &glyph.glyph_type {
            GlyphType::Char { ch } => text.push(*ch),
            GlyphType::Composite { text: composed }
            | GlyphType::AutomaticComposite { text: composed, .. } => {
                text.push_str(composed.as_ref());
            }
            _ => {}
        }
    }
    text
}

fn assert_text_marker(row: &GlyphRow, expected: bool, physical_left: bool, case: &str) {
    let text = marker_row_text(row);
    let actual = text.chars().filter(|ch| *ch == '$').count();
    assert_eq!(
        actual,
        usize::from(expected),
        "{case}: marker count, {text:?}"
    );
    if expected {
        let edge = if physical_left {
            text.chars().find(|ch| !ch.is_whitespace())
        } else {
            text.chars().rev().find(|ch| !ch.is_whitespace())
        };
        assert_eq!(edge, Some('$'), "{case}: marker physical edge, {text:?}");
    }
}

#[test]
fn hscroll_marker_uses_the_resolved_paragraphs_corresponding_fringe() {
    // GNU xdisp.c26717-26728: for logical left hscroll truncation, reversed
    // rows consult the physical RIGHT fringe; LTR/Off consult LEFT.
    for direction in [
        MarkerDirection::Auto,
        MarkerDirection::RightToLeft,
        MarkerDirection::LeftToRight,
        MarkerDirection::Off,
    ] {
        for (left, right) in [(8, 8), (0, 0), (8, 0), (0, 8)] {
            let case = format!("hscroll180 {direction:?} fringes{left}/{right}");
            let rows = marker_direction_rows(200, 180, 640, left, right, direction);
            let row = rows.first().expect("hscrolled content row");
            assert_eq!(
                row.reversed_p,
                direction.reversed(),
                "{case}: resolved direction"
            );
            assert!(
                row.truncated_left,
                "{case}: fixture must hscroll actual glyphs"
            );
            let text = marker_row_text(row);
            let visible = text.chars().filter(|ch| *ch == 'א').count();
            assert!(
                (2..200).contains(&visible),
                "{case}: short retained tail, {text:?}"
            );
            assert!(
                row.glyphs[GlyphArea::Text.index()]
                    .iter()
                    .any(|glyph| glyph.provenance.buffer_charpos() == Some(199)),
                "{case}: final Alef must fit, excluding logical right truncation"
            );
            let corresponding = if direction.reversed() { right } else { left };
            assert_text_marker(row, corresponding == 0, !direction.reversed(), &case);
        }
    }
}

#[test]
fn right_truncation_marker_uses_the_resolved_paragraphs_corresponding_fringe() {
    // GNU xdisp.c26598-26608: for logical RIGHT truncation, reversed rows
    // consult physical LEFT fringe and put a text marker on physical LEFT.
    for direction in [
        MarkerDirection::Auto,
        MarkerDirection::RightToLeft,
        MarkerDirection::LeftToRight,
        MarkerDirection::Off,
    ] {
        for (left, right) in [(8, 8), (0, 0), (8, 0), (0, 8)] {
            let case = format!("right truncation {direction:?} fringes{left}/{right}");
            let short = marker_direction_rows(3, 0, 160, left, right, direction);
            let short_row = short.first().expect("short content row");
            assert_eq!(
                short_row.reversed_p,
                direction.reversed(),
                "{case}: short direction"
            );
            assert_eq!(
                marker_row_text(short_row)
                    .chars()
                    .filter(|ch| *ch == 'א')
                    .count(),
                3
            );
            assert_text_marker(short_row, false, false, &format!("{case} short control"));

            let long = marker_direction_rows(300, 0, 160, left, right, direction);
            let long_row = long.first().expect("truncated content row");
            assert_eq!(
                long_row.reversed_p,
                direction.reversed(),
                "{case}: long direction"
            );
            assert!(!long_row.truncated_left, "{case}: fixture must not hscroll");
            let text = marker_row_text(long_row);
            let visible = text.chars().filter(|ch| *ch == 'א').count();
            assert!(
                (1..300).contains(&visible),
                "{case}: fixture must clip, {text:?}"
            );
            let corresponding = if direction.reversed() { left } else { right };
            assert_text_marker(long_row, corresponding == 0, direction.reversed(), &case);
        }
    }
}
