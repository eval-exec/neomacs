//! What the compiled WebView backend can present, and how it stacks.
//!
//! Neomacs has three fundamentally different WebView presentations: a leased
//! GPU buffer imported into the host scene (WPE), a native view owned by the
//! OS compositor (WKWebView), and an OS composition visual (WebView2). A
//! caller that assumes one of these can silently draw in the wrong layer: a
//! popup or child frame rendered into the host scene cannot appear over a
//! native view, and a scene that treats a native view as a texture has no
//! pixels to sample.
//!
//! These types make the difference reportable instead of assumed. They live
//! in the protocol crate because the display runtime and the evaluator will
//! consume the report alongside the webview crate; today only the webview
//! crate constructs it.
//!
//! The report is a property of the build. Runtime failures are reported when
//! the backend is constructed and, per view, as `WebViewEvent::Failed`.

/// The WebView engine compiled into this build.
///
/// New engines add a variant here together with their backend; the capability
/// match in `neomacs-webview` then fails to compile until it is handled.
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    Hash,
    PartialEq,
    strum::IntoStaticStr,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum WebViewEngineId {
    /// WPE WebKit, Linux.
    Wpe,
    /// WKWebView, macOS.
    WkWebView,
    /// WebView2, Windows.
    WebView2,
}

impl WebViewEngineId {
    /// A stable lower-case name for diagnostics and Lisp.
    #[must_use]
    pub fn name(self) -> &'static str {
        self.into()
    }
}

/// Where the engine's pixels live.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WebViewPresentationModel {
    /// The engine exports frames the host imports and draws in its scene.
    SampledBuffer,
    /// The engine renders into a native view owned by the OS compositor.
    NativeView,
    /// The engine renders into an OS composition visual (WebView2 hosting).
    CompositionVisual,
}

impl WebViewPresentationModel {
    /// The stacking slot this presentation forces.
    ///
    /// Deriving stacking from the presentation makes the invalid pair
    /// (`NativeView` + `Inline`) unrepresentable: a native view or an OS
    /// composition visual is always above the host's GPU surface.
    #[must_use]
    pub const fn stacking(self) -> WebViewStackingSlot {
        match self {
            Self::SampledBuffer => WebViewStackingSlot::Inline,
            Self::NativeView | Self::CompositionVisual => WebViewStackingSlot::AboveGpuContent,
        }
    }
}

/// Whether host-rendered content can cover the web content.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WebViewStackingSlot {
    /// Web content is an ordinary scene layer: clipping, effects, and
    /// host-drawn overlays behave as they do for any other texture.
    Inline,
    /// Web content is drawn above the host's GPU surface by the OS and cannot
    /// be covered by host-rendered UI. Popups and child frames that must
    /// appear over it need native windows.
    AboveGpuContent,
}

/// Who routes input to the engine.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WebViewInputRouting {
    /// The host translates semantic input and forwards it.
    HostForwarded,
    /// The OS delivers input through the native view/responder chain.
    Native,
    /// Some input is forwarded and some is native.
    Mixed,
}

/// The compiled backend's presentation capability.
///
/// `Available` is the only state that names a presentation; a build with no
/// backend cannot accidentally claim one.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case", tag = "state")]
pub enum WebViewCapabilities {
    Available {
        engine: WebViewEngineId,
        presentation: WebViewPresentationModel,
        input: WebViewInputRouting,
    },
    /// No WebView backend is compiled into this build.
    NotBuilt,
}

impl WebViewCapabilities {
    /// A compiled backend with a known presentation.
    #[must_use]
    pub const fn available(
        engine: WebViewEngineId,
        presentation: WebViewPresentationModel,
        input: WebViewInputRouting,
    ) -> Self {
        Self::Available {
            engine,
            presentation,
            input,
        }
    }

    /// This build has no WebView backend.
    #[must_use]
    pub const fn not_built() -> Self {
        Self::NotBuilt
    }

    /// The engine, when one is compiled in.
    #[must_use]
    pub const fn engine(&self) -> Option<WebViewEngineId> {
        match self {
            Self::Available { engine, .. } => Some(*engine),
            Self::NotBuilt => None,
        }
    }

    /// The presentation model, once the backend is available.
    #[must_use]
    pub const fn presentation(&self) -> Option<WebViewPresentationModel> {
        match self {
            Self::Available { presentation, .. } => Some(*presentation),
            Self::NotBuilt => None,
        }
    }

    /// The stacking slot, derived from the presentation model.
    #[must_use]
    pub fn stacking(&self) -> Option<WebViewStackingSlot> {
        self.presentation().map(WebViewPresentationModel::stacking)
    }

    /// The input routing, once the backend is available.
    #[must_use]
    pub const fn input(&self) -> Option<WebViewInputRouting> {
        match self {
            Self::Available { input, .. } => Some(*input),
            Self::NotBuilt => None,
        }
    }

    /// Whether this build has a usable backend.
    #[must_use]
    pub const fn is_available(&self) -> bool {
        matches!(self, Self::Available { .. })
    }
}

#[cfg(test)]
#[path = "webview_capabilities/tests/webview_capabilities_test.rs"]
mod tests;
