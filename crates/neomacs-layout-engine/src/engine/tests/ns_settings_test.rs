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
        (
            "ns-use-thin-smoothing t",
            NsSettings {
                use_thin_smoothing: true,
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
                           ns-click-through t ns-antialias-text t
                           ns-use-thin-smoothing nil {assignment})"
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

/// Setting or clearing `isearch-mode` alone (with no other visible change)
/// must still invalidate `RedisplaySignature` so idle redisplay publishes the
/// updated `WebViewKeyPolicy` to the AppKit render thread.
#[test]
fn isearch_mode_changes_invalidate_redisplay_signature() {
    let (mut eval, frame, _, _) = incr_editing_frame("alpha\nbeta\n", 800, 240);
    realize_test_gui_frame(&mut eval, frame);

    let before = eval.redisplay_signature();
    eval.eval_str(
        "(save-current-buffer (set-buffer (window-buffer))
           (set (make-local-variable 'isearch-mode) t))",
    )
    .expect("enable isearch-mode");
    let during = eval.redisplay_signature();
    assert_ne!(
        before, during,
        "enabling isearch-mode in the selected window's buffer must change RedisplaySignature"
    );
    assert!(
        before
            .moved_fields(&during)
            .iter()
            .any(|field| field == "webview_key_policy"),
        "expected webview_key_policy in moved_fields"
    );

    eval.eval_str(
        "(save-current-buffer (set-buffer (window-buffer))
           (set (make-local-variable 'isearch-mode) nil))",
    )
    .expect("disable isearch-mode");
    let after = eval.redisplay_signature();
    assert_ne!(
        during, after,
        "clearing isearch-mode in the selected window's buffer must change RedisplaySignature"
    );
    assert!(
        during
            .moved_fields(&after)
            .iter()
            .any(|field| field == "webview_key_policy"),
        "expected webview_key_policy in moved_fields when clearing isearch-mode"
    );

    // Toggling `isearch-mode` in a non-selected buffer must not affect the policy.
    let before_other = eval.redisplay_signature();
    eval.eval_str(
        "(save-current-buffer (set-buffer (get-buffer-create \" *elsewhere*\"))
           (set (make-local-variable 'isearch-mode) t))",
    )
    .expect("toggle unrelated buffer isearch-mode");
    let after_other = eval.redisplay_signature();
    assert!(
        !before_other
            .moved_fields(&after_other)
            .iter()
            .any(|field| field == "webview_key_policy"),
        "non-selected buffer isearch-mode must not move webview_key_policy"
    );
}
