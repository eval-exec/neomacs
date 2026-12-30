//! Numeric padding and inherited display-run boundaries. End-user
//! behavior is compared dynamically by the separate live GNU padding oracle.
use super::*;

fn render_numeric_format(setup: &str) -> (Context, ModeLineDisplayOutput) {
    let mut eval = interactive_context();
    let buffer_id = eval.edit.buffers.current_buffer_id().expect("buffer");
    let frame_id = eval.frame_manager_mut().create_frame(
        "numeric-padding-string-boundary",
        800,
        600,
        buffer_id,
    );
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    let format = eval.eval_str(setup).expect("format setup");
    let output = format_mode_line_for_display_with_sources(
        &mut eval,
        format,
        Value::make_window(window_id.0),
        Value::make_buffer(buffer_id),
        80,
    );
    (eval, output)
}

#[test]
fn numeric_padding_following_plain_string_closes_min_width_like_gnu() {
    crate::test_utils::init_test_tracing();
    // These rows come from the live GNU direct-redisplay padding oracle. Its
    // final ordinary string closes the last min-width run; EOF does not.
    for (setup, expected, synthetic_stretch) in [
        (
            r#"'("P[" (:propertize ((5 "") "A")
                 display (min-width (9.0)) help-echo "outer")
                 (:propertize "B" display (min-width (2.0)) help-echo "next") "]")"#,
            "P[     A        B ]",
            17usize,
        ),
        (
            r#"'("P[" (:propertize (5 "")
                 display (min-width (9.0)) help-echo "outer")
                 (:propertize "B" display (min-width (2.0)) help-echo "next") "]")"#,
            "P[     B ]",
            8usize,
        ),
        (
            r#"'("P[" (:propertize (-7 ("A" (3 "") "B" (4 "")))
                 display (min-width (9.0)) help-echo "outer")
                 (:propertize "C" display (min-width (2.0)) help-echo "next") "]")"#,
            "P[A   B    C ]",
            12usize,
        ),
    ] {
        let (_eval, output) = render_numeric_format(setup);
        assert_eq!(output.value().as_utf8_str(), Some(expected));
        let properties =
            get_string_text_properties_table_for_value(output.value()).expect("display properties");
        assert!(
            properties
                .get_property_at_char_pos(
                    CharPos0::new(synthetic_stretch),
                    Value::symbol("display")
                )
                .is_none()
        );
        assert!(
            properties
                .get_property_at_char_pos(
                    CharPos0::new(synthetic_stretch),
                    Value::symbol("help-echo")
                )
                .is_none(),
            "the stretch looks like the text that ends the run"
        );
        // GNU's stretch has the string that ends the run as its object, with
        // the position of the last character drawn before it.
        let stretch = output
            .source_spans()
            .iter()
            .find(|span| span.source_position(synthetic_stretch).is_some())
            .expect("stretch source");
        assert_eq!(stretch.source().as_utf8_str(), Some("]"));
        assert_eq!(stretch.source_position(synthetic_stretch), Some(0));
        let closing = output.source_spans().last().expect("closing string source");
        assert_eq!(closing.source().as_utf8_str(), Some("]"));
        assert_eq!(closing.output_start(), expected.chars().count() - 1);
    }
}

#[test]
fn numeric_padding_terminal_min_width_string_stays_unflushed_like_gnu() {
    crate::test_utils::init_test_tracing();
    let (_eval, output) =
        render_numeric_format(r#"'("P[" (:propertize "B" display (min-width (2.0))))"#);
    assert_eq!(output.value().as_utf8_str(), Some("P[B"));
}

#[test]
fn numeric_padding_synthetic_gap_keeps_min_width_active_until_next_string() {
    crate::test_utils::init_test_tracing();
    let (_eval, output) =
        render_numeric_format(r#"'("P[" (:propertize "B" display (min-width (4.0))) (3 "") "]")"#);
    assert_eq!(output.value().as_utf8_str(), Some("P[B   ]"));
}
