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

/// The compiled backend names itself before any view exists. A build with no
/// backend must answer `NotBuilt` rather than pretending a platform default.
#[test]
fn compiled_backend_names_its_engine() {
    let capabilities = crate::WebViewSystem::capabilities();

    #[cfg(all(feature = "webview", target_os = "linux"))]
    assert_eq!(capabilities.engine(), Some(crate::WebViewEngineId::Wpe));
    #[cfg(all(feature = "webview", target_os = "macos"))]
    assert_eq!(
        capabilities.engine(),
        Some(crate::WebViewEngineId::WkWebView)
    );
    #[cfg(all(feature = "webview", target_os = "windows"))]
    assert_eq!(
        capabilities.engine(),
        Some(crate::WebViewEngineId::WebView2)
    );
    #[cfg(not(any(
        all(feature = "webview", target_os = "linux"),
        all(feature = "webview", target_os = "macos"),
        all(feature = "webview", target_os = "windows")
    )))]
    assert_eq!(capabilities, crate::WebViewCapabilities::not_built());
}

/// A native view or composition visual is drawn above the host's GPU surface;
/// only a sampled buffer may claim to participate in the host scene. This is
/// the invariant popup and child-frame routing depends on.
#[test]
fn compiled_backend_reports_a_consistent_stacking_slot() {
    use crate::{WebViewPresentationModel, WebViewStackingSlot};

    let capabilities = crate::WebViewSystem::capabilities();
    let Some(presentation) = capabilities.presentation() else {
        assert!(!capabilities.is_available());
        return;
    };
    let stacking = capabilities
        .stacking()
        .expect("an available backend names a stacking slot");
    match presentation {
        WebViewPresentationModel::SampledBuffer => {
            assert_eq!(stacking, WebViewStackingSlot::Inline);
        }
        WebViewPresentationModel::NativeView | WebViewPresentationModel::CompositionVisual => {
            assert_eq!(stacking, WebViewStackingSlot::AboveGpuContent);
        }
        WebViewPresentationModel::CpuSnapshot => {}
    }
}
