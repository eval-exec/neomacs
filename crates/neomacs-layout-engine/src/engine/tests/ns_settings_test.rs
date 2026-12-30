use super::*;
use neomacs_display_protocol::NsSettings;

/// Each variable reaches the frame, and only the NS surface publishes them.
#[test]
fn ns_window_variables_are_published_with_frames_on_the_ns_surface() {
    let defaults = NsSettings::default();
    let changed = [
        (
            "ns-use-native-fullscreen nil",
            NsSettings {
                native_fullscreen: false,
                ..defaults
            },
        ),
        (
            "ns-auto-hide-menu-bar 'yes",
            NsSettings {
                auto_hide_menu_bar: true,
                ..defaults
            },
        ),
        (
            "ns-click-through nil",
            NsSettings {
                click_through: false,
                ..defaults
            },
        ),
        (
            "ns-antialias-text nil",
            NsSettings {
                antialias_text: false,
                ..defaults
            },
        ),
    ];
    for surface in ["ns", "x11"] {
        neovm_eval::test_support::authority::with_platform_surface_for_test(surface, &mut || {
            let (mut eval, frame, _, _) = incr_editing_frame("alpha\nbeta\n", 800, 240);
            realize_test_gui_frame(&mut eval, frame);
            let mut engine = crate::font::metrics::test_catalog::layout_engine();
            crate::font::metrics::test_catalog::enable_metrics(&mut engine);
            for (assignment, ns_settings) in changed {
                eval.eval_str(&format!(
                    "(setq ns-use-native-fullscreen t ns-auto-hide-menu-bar nil
                           ns-click-through t ns-antialias-text t {assignment})"
                ))
                .unwrap();
                let FrameLayoutAttempt::Prepared(output) =
                    engine.redisplay_frame_attempt(&mut eval, frame)
                else {
                    panic!("viewport must prepare")
                };
                let expected = if surface == "ns" {
                    ns_settings
                } else {
                    defaults
                };
                assert_eq!(output.ns_settings, expected, "{surface}: {assignment}");
                assert_eq!(
                    output.materialize().ns_settings,
                    expected,
                    "{surface}: materialized {assignment}"
                );
            }
        });
    }
}
