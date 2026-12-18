use super::*;

#[test]
fn x11_scroll_factor_is_published_with_each_accepted_viewport() {
    let (mut eval, frame, _, _) = incr_editing_frame("alpha\nbeta\n", 800, 240);
    realize_test_gui_frame(&mut eval, frame);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    crate::font::metrics::test_catalog::enable_metrics(&mut engine);
    for (value, expected) in [("0.25", 0.25), ("2", 2.0), ("nil", 1.0)] {
        eval.eval_str(&format!("(setq x-scroll-event-delta-factor {value})"))
            .unwrap();
        let FrameLayoutAttempt::Prepared(output) = engine.redisplay_frame_attempt(&mut eval, frame)
        else {
            panic!("viewport must prepare")
        };
        assert_eq!(output.scroll_input_policy.x11_delta_factor, expected);
        assert_eq!(
            output.materialize().scroll_input_policy.x11_delta_factor,
            expected
        );
    }
}

#[test]
fn ns_scroll_policy_is_published_with_each_accepted_viewport() {
    let (mut eval, frame, _, _) = incr_editing_frame("alpha\nbeta\n", 800, 240);
    realize_test_gui_frame(&mut eval, frame);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    crate::font::metrics::test_catalog::enable_metrics(&mut engine);

    for (value, expected) in [
        ("0.5", 0.5),
        ("2", 2.0),
        ("0.0", 0.0),
        ("-0.5", -0.5),
        ("nil", 1.0),
        ("'bad", 1.0),
        ("0.0e+NaN", 1.0),
        ("1.0e+INF", 1.0),
    ] {
        eval.eval_str(&format!("(setq ns-scroll-event-delta-factor {value})"))
            .unwrap();
        let FrameLayoutAttempt::Prepared(output) = engine.redisplay_frame_attempt(&mut eval, frame)
        else {
            panic!("viewport must prepare")
        };
        assert_eq!(
            output.scroll_input_policy.ns_delta_factor, expected,
            "ns-scroll-event-delta-factor = {value}"
        );
        assert_eq!(
            output.materialize().scroll_input_policy.ns_delta_factor,
            expected,
            "materialized ns-scroll-event-delta-factor = {value}"
        );
    }

    for (value, expected) in [("nil", false), ("t", true), ("1", true)] {
        eval.eval_str(&format!("(setq ns-use-mwheel-momentum {value})"))
            .unwrap();
        let FrameLayoutAttempt::Prepared(output) = engine.redisplay_frame_attempt(&mut eval, frame)
        else {
            panic!("viewport must prepare")
        };
        assert_eq!(
            output.scroll_input_policy.ns_use_mwheel_momentum, expected,
            "ns-use-mwheel-momentum = {value}"
        );
        assert_eq!(
            output
                .materialize()
                .scroll_input_policy
                .ns_use_mwheel_momentum,
            expected,
            "materialized ns-use-mwheel-momentum = {value}"
        );
    }
}
