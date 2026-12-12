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
fn unavailable_backends_keep_the_engine_but_no_presentation() {
    let missing = WebViewCapabilities::missing_runtime(WebViewEngineId::WebView2, "install Edge");
    assert_eq!(missing.engine(), Some(WebViewEngineId::WebView2));
    assert_eq!(missing.presentation(), None);
    assert_eq!(missing.stacking(), None);
    assert!(!missing.is_available());

    let graphics =
        WebViewCapabilities::unsupported_graphics(WebViewEngineId::Wpe, "no DMA-BUF import");
    assert_eq!(graphics.engine(), Some(WebViewEngineId::Wpe));
    assert_eq!(graphics.presentation(), None);

    let failed =
        WebViewCapabilities::initialization_failed(WebViewEngineId::WkWebView, "main thread");
    assert_eq!(failed.engine(), Some(WebViewEngineId::WkWebView));
    assert_eq!(failed.presentation(), None);
}

#[test]
fn stacking_is_derived_from_the_presentation_model() {
    assert_eq!(
        WebViewPresentationModel::SampledBuffer.stacking(),
        Some(WebViewStackingSlot::Inline)
    );
    assert_eq!(
        WebViewPresentationModel::NativeView.stacking(),
        Some(WebViewStackingSlot::AboveGpuContent)
    );
    assert_eq!(
        WebViewPresentationModel::CompositionVisual.stacking(),
        Some(WebViewStackingSlot::AboveGpuContent)
    );
    assert_eq!(WebViewPresentationModel::CpuSnapshot.stacking(), None);
}

#[test]
fn only_a_sampled_buffer_is_host_composited() {
    assert!(WebViewPresentationModel::SampledBuffer.is_host_composited());
    assert!(!WebViewPresentationModel::NativeView.is_host_composited());
    assert!(!WebViewPresentationModel::CompositionVisual.is_host_composited());
    assert!(!WebViewPresentationModel::CpuSnapshot.is_host_composited());
}

#[test]
fn engine_names_are_stable_diagnostic_strings() {
    assert_eq!(WebViewEngineId::Wpe.name(), "wpe");
    assert_eq!(WebViewEngineId::WebKitGtk.name(), "webkitgtk");
    assert_eq!(WebViewEngineId::WkWebView.name(), "wkwebview");
    assert_eq!(WebViewEngineId::WebView2.name(), "webview2");
    assert_eq!(WebViewEngineId::Cef.name(), "cef");
}
