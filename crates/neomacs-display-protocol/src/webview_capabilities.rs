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
//! in the protocol crate because the renderer, the display runtime, the
//! evaluator, and the webview crate all need to name them.

/// The WebView engine compiled into this build.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WebViewEngineId {
    /// WPE WebKit, Linux.
    Wpe,
    /// WebKitGTK, Linux.
    WebKitGtk,
    /// WKWebView, macOS.
    WkWebView,
    /// WebView2, Windows.
    WebView2,
    /// Chromium Embedded Framework.
    Cef,
}

impl WebViewEngineId {
    /// A stable lower-case name for diagnostics and Lisp.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Wpe => "wpe",
            Self::WebKitGtk => "webkitgtk",
            Self::WkWebView => "wkwebview",
            Self::WebView2 => "webview2",
            Self::Cef => "cef",
        }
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
    /// The engine can only produce CPU pixels; preview tier only.
    CpuSnapshot,
}

impl WebViewPresentationModel {
    /// Whether the host draws the engine's output itself.
    ///
    /// Only a sampled buffer participates in the host scene. A CPU snapshot
    /// reaches the host only through an explicit capture request.
    #[must_use]
    pub const fn is_host_composited(self) -> bool {
        matches!(self, Self::SampledBuffer)
    }

    /// The stacking slot this presentation forces.
    ///
    /// Deriving stacking from the presentation makes the invalid pair
    /// (`NativeView` + `Inline`) unrepresentable: a native view or an OS
    /// composition visual is always above the host's GPU surface, and a CPU
    /// snapshot has no live slot at all.
    #[must_use]
    pub const fn stacking(self) -> Option<WebViewStackingSlot> {
        match self {
            Self::SampledBuffer => Some(WebViewStackingSlot::Inline),
            Self::NativeView | Self::CompositionVisual => {
                Some(WebViewStackingSlot::AboveGpuContent)
            }
            Self::CpuSnapshot => None,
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
    /// The backend is compiled but its runtime is missing (for example a
    /// WebView2 runtime that is not installed).
    MissingRuntime {
        engine: WebViewEngineId,
        remediation: String,
    },
    /// The backend requires GPU features this host does not provide.
    UnsupportedGraphics {
        engine: WebViewEngineId,
        reason: String,
    },
    /// The backend was present but failed to initialize.
    InitializationFailed {
        engine: WebViewEngineId,
        error: String,
    },
}

impl WebViewCapabilities {
    /// An initialized backend with a known presentation.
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

    /// The backend is compiled but its runtime is absent.
    #[must_use]
    pub fn missing_runtime(engine: WebViewEngineId, remediation: impl Into<String>) -> Self {
        Self::MissingRuntime {
            engine,
            remediation: remediation.into(),
        }
    }

    /// The backend needs GPU features this host lacks.
    #[must_use]
    pub fn unsupported_graphics(engine: WebViewEngineId, reason: impl Into<String>) -> Self {
        Self::UnsupportedGraphics {
            engine,
            reason: reason.into(),
        }
    }

    /// The backend failed to initialize.
    #[must_use]
    pub fn initialization_failed(engine: WebViewEngineId, error: impl Into<String>) -> Self {
        Self::InitializationFailed {
            engine,
            error: error.into(),
        }
    }

    /// The engine, when one is compiled in.
    #[must_use]
    pub const fn engine(&self) -> Option<WebViewEngineId> {
        match self {
            Self::Available { engine, .. }
            | Self::MissingRuntime { engine, .. }
            | Self::UnsupportedGraphics { engine, .. }
            | Self::InitializationFailed { engine, .. } => Some(*engine),
            Self::NotBuilt => None,
        }
    }

    /// The presentation model, once the backend is available.
    #[must_use]
    pub const fn presentation(&self) -> Option<WebViewPresentationModel> {
        match self {
            Self::Available { presentation, .. } => Some(*presentation),
            _ => None,
        }
    }

    /// The stacking slot, derived from the presentation model.
    #[must_use]
    pub fn stacking(&self) -> Option<WebViewStackingSlot> {
        self.presentation()
            .and_then(WebViewPresentationModel::stacking)
    }

    /// The input routing, once the backend is available.
    #[must_use]
    pub const fn input(&self) -> Option<WebViewInputRouting> {
        match self {
            Self::Available { input, .. } => Some(*input),
            _ => None,
        }
    }

    /// Whether the backend initialized and can present.
    #[must_use]
    pub const fn is_available(&self) -> bool {
        matches!(self, Self::Available { .. })
    }
}

#[cfg(test)]
#[path = "webview_capabilities/tests/webview_capabilities_test.rs"]
mod tests;
