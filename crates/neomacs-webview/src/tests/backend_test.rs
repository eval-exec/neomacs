use neomacs_display_protocol::WebViewId;

use crate::backend::NavigationMilestone;
use crate::{LoadPhase, WebViewEvent, WebViewGeneration};

/// Every milestone a native delegate can report maps to the GNU-visible
/// `load-changed` phase (src/xwidget.c:2427-2447 spells the four strings),
/// and the two ends of a load also pin the progress the frontend would
/// otherwise have to guess.
#[test]
fn navigation_milestones_have_total_normalized_event_semantics() {
    let id = WebViewId::new(7);
    let generation = WebViewGeneration::new(11);

    assert_eq!(
        NavigationMilestone::Started.normalized_events(id, generation),
        vec![
            WebViewEvent::LoadProgressChanged {
                id,
                generation,
                progress: 0.0,
            },
            WebViewEvent::LoadChanged {
                id,
                generation,
                phase: LoadPhase::Started,
            },
        ]
    );
    assert_eq!(
        NavigationMilestone::Redirected.normalized_events(id, generation),
        vec![WebViewEvent::LoadChanged {
            id,
            generation,
            phase: LoadPhase::Redirected,
        }]
    );
    assert_eq!(
        NavigationMilestone::Committed.normalized_events(id, generation),
        vec![WebViewEvent::LoadChanged {
            id,
            generation,
            phase: LoadPhase::Committed,
        }]
    );
    assert_eq!(
        NavigationMilestone::Finished.normalized_events(id, generation),
        vec![
            WebViewEvent::LoadProgressChanged {
                id,
                generation,
                progress: 1.0,
            },
            WebViewEvent::LoadChanged {
                id,
                generation,
                phase: LoadPhase::Finished,
            },
            WebViewEvent::LoadFinished {
                id,
                generation,
                navigation: None,
            },
        ]
    );
}

/// The strings are GNU's, verbatim: `xwidget-webkit-callback' compares
/// `(nth 3 last-input-event)' against "load-finished".
#[test]
fn load_phases_spell_gnus_event_strings() {
    assert_eq!(LoadPhase::Started.gnu_name(), "load-started");
    assert_eq!(LoadPhase::Redirected.gnu_name(), "load-redirected");
    assert_eq!(LoadPhase::Committed.gnu_name(), "load-committed");
    assert_eq!(LoadPhase::Finished.gnu_name(), "load-finished");
}

/// Every event names the browser instance and generation it belongs to; the
/// Linux reactor keys per-view delivery on it, and the match lives in shared
/// code so it is compiled -- and kept exhaustive -- on every platform.
#[test]
fn every_event_reports_its_view_and_generation() {
    let id = WebViewId::new(7);
    let generation = WebViewGeneration::new(11);
    assert_eq!(
        WebViewEvent::LoadChanged {
            id,
            generation,
            phase: LoadPhase::Committed,
        }
        .identity(),
        (id, generation)
    );
    assert_eq!(
        WebViewEvent::ScriptFinished {
            view: id,
            generation,
            request: crate::ScriptRequestId::new(3),
            result: Ok(crate::WebValue::Null),
        }
        .identity(),
        (id, generation)
    );
}

/// Each compiled backend reports its full presentation matrix before any view
/// exists. A build with no backend must answer `NotBuilt` rather than
/// pretending a platform default.
#[test]
fn compiled_backend_reports_its_full_presentation_matrix() {
    use crate::WebViewCapabilities;
    #[cfg(all(
        feature = "webview",
        any(target_os = "linux", target_os = "macos", target_os = "windows")
    ))]
    use crate::{
        WebViewEngineId, WebViewInputRouting, WebViewPresentationModel, WebViewStackingSlot,
    };

    let capabilities = crate::WebViewSystem::compiled_capabilities();

    #[cfg(all(feature = "webview", target_os = "linux"))]
    {
        assert_eq!(
            capabilities,
            WebViewCapabilities::available(
                WebViewEngineId::Wpe,
                WebViewPresentationModel::SampledBuffer,
                WebViewInputRouting::HostForwarded,
            )
        );
        assert_eq!(capabilities.stacking(), Some(WebViewStackingSlot::Inline));
    }

    #[cfg(all(feature = "webview", target_os = "macos"))]
    {
        assert_eq!(
            capabilities,
            WebViewCapabilities::available(
                WebViewEngineId::WkWebView,
                WebViewPresentationModel::NativeView,
                WebViewInputRouting::Native,
            )
        );
        assert_eq!(
            capabilities.stacking(),
            Some(WebViewStackingSlot::AboveGpuContent)
        );
    }

    #[cfg(all(feature = "webview", target_os = "windows"))]
    {
        assert_eq!(
            capabilities,
            WebViewCapabilities::available(
                WebViewEngineId::WebView2,
                WebViewPresentationModel::CompositionVisual,
                WebViewInputRouting::Mixed,
            )
        );
        assert_eq!(
            capabilities.stacking(),
            Some(WebViewStackingSlot::AboveGpuContent)
        );
    }

    #[cfg(not(any(
        all(feature = "webview", target_os = "linux"),
        all(feature = "webview", target_os = "macos"),
        all(feature = "webview", target_os = "windows")
    )))]
    assert_eq!(capabilities, WebViewCapabilities::not_built());
}
