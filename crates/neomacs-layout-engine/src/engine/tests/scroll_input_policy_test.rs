use super::*;
use neomacs_display_protocol::ScrollInputPolicy;

#[test]
fn x11_scroll_factor_is_published_only_on_x11_surface() {
    neovm_eval::test_support::authority::with_platform_surface_for_test("x11", &mut || {
        let (mut eval, frame, _, _) = incr_editing_frame("alpha\nbeta\n", 800, 240);
        realize_test_gui_frame(&mut eval, frame);
        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        crate::font::metrics::test_catalog::enable_metrics(&mut engine);

        // Even if a shared user init sets NS-only scroll vars on X11, they
        // must not leak into the published X11 scroll policy.
        eval.eval_str("(setq ns-scroll-event-delta-factor 0.25 ns-use-mwheel-momentum nil)")
            .unwrap();

        for (value, expected) in [("0.25", 0.25), ("2", 2.0), ("nil", 1.0)] {
            eval.eval_str(&format!("(setq x-scroll-event-delta-factor {value})"))
                .unwrap();
            let FrameLayoutAttempt::Prepared(output) =
                engine.redisplay_frame_attempt(&mut eval, frame)
            else {
                panic!("viewport must prepare")
            };
            assert_eq!(output.scroll_input_policy, ScrollInputPolicy::x11(expected));
            assert_eq!(output.scroll_input_policy.ns_pixel_delta_factor(), 1.0);
            assert!(
                !output
                    .scroll_input_policy
                    .suppresses_momentum_as_touch_end()
            );
            assert_eq!(
                output.materialize().scroll_input_policy,
                ScrollInputPolicy::x11(expected)
            );
        }
    });
}

#[test]
fn ns_scroll_policy_is_published_only_on_ns_surface() {
    neovm_eval::test_support::authority::with_platform_surface_for_test("ns", &mut || {
        let (mut eval, frame, _, _) = incr_editing_frame("alpha\nbeta\n", 800, 240);
        realize_test_gui_frame(&mut eval, frame);
        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        crate::font::metrics::test_catalog::enable_metrics(&mut engine);

        // Even if a shared init sets X11's factor on macOS, NS stays isolated.
        eval.eval_str("(setq x-scroll-event-delta-factor 0.25)")
            .unwrap();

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
            let FrameLayoutAttempt::Prepared(output) =
                engine.redisplay_frame_attempt(&mut eval, frame)
            else {
                panic!("viewport must prepare")
            };
            let expected_policy = ScrollInputPolicy::ns(expected, true);
            assert_eq!(
                output.scroll_input_policy, expected_policy,
                "ns-scroll-event-delta-factor = {value}"
            );
            assert_eq!(output.scroll_input_policy.x11_delta_factor(), 1.0);
            assert_eq!(
                output.materialize().scroll_input_policy,
                expected_policy,
                "materialized ns-scroll-event-delta-factor = {value}"
            );
        }

        for (value, expected) in [("nil", false), ("t", true), ("1", true)] {
            eval.eval_str(&format!("(setq ns-use-mwheel-momentum {value})"))
                .unwrap();
            let FrameLayoutAttempt::Prepared(output) =
                engine.redisplay_frame_attempt(&mut eval, frame)
            else {
                panic!("viewport must prepare")
            };
            let expected_policy = ScrollInputPolicy::ns(1.0, expected);
            assert_eq!(
                output.scroll_input_policy, expected_policy,
                "ns-use-mwheel-momentum = {value}"
            );
            assert_eq!(
                output.materialize().scroll_input_policy,
                expected_policy,
                "materialized ns-use-mwheel-momentum = {value}"
            );
        }

        eval.eval_str("(setq ns-use-mwheel-momentum t)").unwrap();
        for (value, expected) in [("nil", false), ("t", true), ("1", true)] {
            eval.eval_str(&format!("(setq ns-use-mwheel-acceleration {value})"))
                .unwrap();
            let FrameLayoutAttempt::Prepared(output) =
                engine.redisplay_frame_attempt(&mut eval, frame)
            else {
                panic!("viewport must prepare")
            };
            let expected_policy = ScrollInputPolicy::ns(1.0, true).with_ns_acceleration(expected);
            assert_eq!(
                output.scroll_input_policy, expected_policy,
                "ns-use-mwheel-acceleration = {value}"
            );
            assert_eq!(
                output.materialize().scroll_input_policy,
                expected_policy,
                "materialized ns-use-mwheel-acceleration = {value}"
            );
        }
    });
}

#[test]
fn w32_surface_publishes_generic_scroll_policy_ignoring_x11_and_ns_vars() {
    neovm_eval::test_support::authority::with_platform_surface_for_test("w32", &mut || {
        let (mut eval, frame, _, _) = incr_editing_frame("alpha\nbeta\n", 800, 240);
        realize_test_gui_frame(&mut eval, frame);
        let mut engine = crate::font::metrics::test_catalog::layout_engine();
        crate::font::metrics::test_catalog::enable_metrics(&mut engine);

        eval.eval_str(
            "(setq x-scroll-event-delta-factor 0.25 \
                   ns-scroll-event-delta-factor 0.5 \
                   ns-use-mwheel-momentum nil)",
        )
        .unwrap();
        let FrameLayoutAttempt::Prepared(output) = engine.redisplay_frame_attempt(&mut eval, frame)
        else {
            panic!("viewport must prepare")
        };
        assert_eq!(output.scroll_input_policy, ScrollInputPolicy::generic());
        assert_eq!(output.scroll_input_policy.x11_delta_factor(), 1.0);
        assert_eq!(output.scroll_input_policy.ns_pixel_delta_factor(), 1.0);
        assert!(
            !output
                .scroll_input_policy
                .suppresses_momentum_as_touch_end()
        );
    });
}
