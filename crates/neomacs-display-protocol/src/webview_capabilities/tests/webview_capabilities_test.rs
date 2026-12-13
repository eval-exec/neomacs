use crate::{
    WebViewCapabilities, WebViewEngineId, WebViewInputRouting, WebViewPresentationModel,
    WebViewStackingSlot,
};

#[test]
fn available_reports_every_dimension() {
    let capabilities = WebViewCapabilities::available(
        WebViewEngineId::Wpe,
        WebViewPresentationModel::SampledBuffer,
        WebViewInputRouting::HostForwarded,
    );
    assert!(capabilities.is_available());
    assert_eq!(capabilities.engine(), Some(WebViewEngineId::Wpe));
    assert_eq!(
        capabilities.presentation(),
        Some(WebViewPresentationModel::SampledBuffer)
    );
    assert_eq!(capabilities.stacking(), Some(WebViewStackingSlot::Inline));
    assert_eq!(
        capabilities.input(),
        Some(WebViewInputRouting::HostForwarded)
    );
}

#[test]
fn not_built_names_no_engine_or_presentation() {
    let capabilities = WebViewCapabilities::not_built();
    assert!(!capabilities.is_available());
    assert_eq!(capabilities.engine(), None);
    assert_eq!(capabilities.presentation(), None);
    assert_eq!(capabilities.stacking(), None);
    assert_eq!(capabilities.input(), None);
}

#[test]
fn stacking_is_derived_from_the_presentation_model() {
    assert_eq!(
        WebViewPresentationModel::SampledBuffer.stacking(),
        WebViewStackingSlot::Inline
    );
    assert_eq!(
        WebViewPresentationModel::NativeView.stacking(),
        WebViewStackingSlot::AboveGpuContent
    );
    assert_eq!(
        WebViewPresentationModel::CompositionVisual.stacking(),
        WebViewStackingSlot::AboveGpuContent
    );
}

#[test]
fn engine_names_are_stable_diagnostic_strings() {
    assert_eq!(WebViewEngineId::Wpe.name(), "wpe");
    assert_eq!(WebViewEngineId::WkWebView.name(), "wkwebview");
    assert_eq!(WebViewEngineId::WebView2.name(), "webview2");
}
