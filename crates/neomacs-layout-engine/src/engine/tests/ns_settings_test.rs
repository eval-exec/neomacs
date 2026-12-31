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

/// GNU reads `isearch-mode` in the current buffer when a key reaches an
/// xwidget (`src/nsxwidget.m:246-248`).  The frame carries that answer for
/// the selected window's buffer, and a search in some other buffer, or a
/// void variable, leaves the page in charge.
#[test]
fn isearch_in_the_selected_windows_buffer_is_published_as_the_web_view_key_policy() {
    use neomacs_display_protocol::WebViewKeyPolicy;

    let (mut eval, frame, _, _) = incr_editing_frame("alpha\nbeta\n", 800, 240);
    realize_test_gui_frame(&mut eval, frame);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    crate::font::metrics::test_catalog::enable_metrics(&mut engine);
    let cases = [
        ("(makunbound 'isearch-mode)", WebViewKeyPolicy::AskPage),
        (
            "(save-current-buffer (set-buffer (window-buffer))
               (set (make-local-variable 'isearch-mode) t))",
            WebViewKeyPolicy::EmacsKeepsKeys,
        ),
        (
            "(save-current-buffer (set-buffer (window-buffer))
               (set (make-local-variable 'isearch-mode) nil))",
            WebViewKeyPolicy::AskPage,
        ),
        (
            "(save-current-buffer (set-buffer (get-buffer-create \" *elsewhere*\"))
               (set (make-local-variable 'isearch-mode) t))",
            WebViewKeyPolicy::AskPage,
        ),
        (
            "(save-current-buffer (set-buffer (window-buffer))
               (set (make-local-variable 'isearch-mode) 'word))",
            WebViewKeyPolicy::EmacsKeepsKeys,
        ),
    ];
    for (form, expected) in cases {
        eval.eval_str(form).unwrap();
        let FrameLayoutAttempt::Prepared(output) = engine.redisplay_frame_attempt(&mut eval, frame)
        else {
            panic!("viewport must prepare")
        };
        assert_eq!(output.webview_key_policy, expected, "{form}");
        assert_eq!(
            output.materialize().webview_key_policy,
            expected,
            "materialized {form}"
        );
    }
}
