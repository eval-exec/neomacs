use std::fs::File;
use std::num::{NonZeroI32, NonZeroU32};
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::time::Duration;
use std::{collections::BTreeMap, fmt};

use neomacs_display_protocol::WebViewId;

macro_rules! webview_id_type {
    ($name:ident, $raw:ty) => {
        #[repr(transparent)]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name($raw);

        impl $name {
            #[must_use]
            pub const fn new(raw: $raw) -> Self {
                Self(raw)
            }

            #[must_use]
            pub const fn get(self) -> $raw {
                self.0
            }
        }
    };
}

webview_id_type!(HostWindowId, u64);
webview_id_type!(WebProfileId, u64);
webview_id_type!(WebViewGeneration, u64);
webview_id_type!(WebViewOccurrenceId, u64);
webview_id_type!(WebViewSceneRevision, u64);
webview_id_type!(ScriptRequestId, u64);
webview_id_type!(NavigationId, u64);
webview_id_type!(PolicyDecisionId, u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WebContentSize {
    width: NonZeroU32,
    height: NonZeroU32,
}

impl WebContentSize {
    pub fn new(width: u32, height: u32) -> Result<Self, WebContentSizeError> {
        Ok(Self {
            width: NonZeroU32::new(width).ok_or(WebContentSizeError::ZeroWidth)?,
            height: NonZeroU32::new(height).ok_or(WebContentSizeError::ZeroHeight)?,
        })
    }

    #[must_use]
    pub const fn width(self) -> u32 {
        self.width.get()
    }

    #[must_use]
    pub const fn height(self) -> u32 {
        self.height.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WebContentSizeError {
    #[error("webview width must be non-zero")]
    ZeroWidth,
    #[error("webview height must be non-zero")]
    ZeroHeight,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoragePartition {
    Persistent(WebProfileId),
    Ephemeral(WebProfileId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowsingRelationship {
    Independent,
    Related(WebViewId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavigationTarget {
    Uri(String),
    Html {
        contents: String,
        base_uri: Option<String>,
    },
    File(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryAction {
    Back,
    Forward,
    Reload,
    /// Navigate to a non-zero offset relative to the current back-forward
    /// list entry (`-1` = back, `+1` = forward, `-2` = two steps back, etc.).
    /// Zero is unrepresentable here because offset 0 is [`Self::Reload`].
    GoToRelative(NonZeroI32),
}

/// One entry in a WebView's back-forward navigation history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebHistoryItem {
    pub title: String,
    pub uri: String,
}

/// Snapshot of a WebView's back-forward navigation history matching GNU
/// `xwidget-webkit-back-forward-list`:
/// - `back[0]` is relative index `-1`, `back[1]` is `-2`, ...
/// - `current` is relative index `0`
/// - `forward[0]` is relative index `+1`, `forward[1]` is `+2`, ...
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WebHistorySnapshot {
    pub back: Vec<WebHistoryItem>,
    pub current: Option<WebHistoryItem>,
    pub forward: Vec<WebHistoryItem>,
}

impl WebHistorySnapshot {
    /// Whether `rel_pos` refers to an existing entry in this snapshot.
    #[must_use]
    pub fn contains_relative(&self, rel_pos: NonZeroI32) -> bool {
        let raw = rel_pos.get();
        if raw < 0 {
            let index = raw.unsigned_abs().saturating_sub(1) as usize;
            index < self.back.len()
        } else {
            let index = (raw as usize).saturating_sub(1);
            index < self.forward.len()
        }
    }
}

/// Finite additive zoom delta (e.g. `+0.1` or `-0.1`).
///
/// Non-finite (`NaN`/`inf`) values are unrepresentable; `-0.0` is normalized
/// to `+0.0` so `Eq` over bit representation is sound.
#[derive(Clone, Copy, Debug)]
pub struct ZoomDelta(f64);

impl ZoomDelta {
    #[must_use]
    pub fn new(delta: f64) -> Option<Self> {
        if !delta.is_finite() {
            return None;
        }
        Some(Self(if delta == 0.0 { 0.0 } else { delta }))
    }

    #[must_use]
    pub const fn get(self) -> f64 {
        self.0
    }
}

impl PartialEq for ZoomDelta {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for ZoomDelta {}

bitflags::bitflags! {
    /// Backend-neutral incremental-search options for `xwidget-webkit-search`.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct WebFindOptions: u8 {
        const CASE_INSENSITIVE = 1 << 0;
        const BACKWARDS = 1 << 1;
        const WRAP_AROUND = 1 << 2;
    }
}

/// One incremental-search operation on a WebView.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FindAction {
    Search {
        query: String,
        options: WebFindOptions,
    },
    Next,
    Previous,
    Finish,
}

/// One programmatic key press+release dispatched via `xwidget-perform-lispy-event`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyntheticKeyPress {
    pub key_value: u32,
    pub modifiers: WebViewModifiers,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptWorld {
    Page,
    Isolated,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptRequest {
    pub request: ScriptRequestId,
    pub view: WebViewId,
    pub source: String,
    pub world: ScriptWorld,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusIntent {
    Focus,
    Blur,
}

bitflags::bitflags! {
    /// Backend-neutral keyboard modifier state.
    ///
    /// These values deliberately do not reuse Emacs, winit, WPE, AppKit, or
    /// Win32 bit assignments. Each frontend/backend boundary must translate
    /// its native representation explicitly.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct WebViewModifiers: u8 {
        const SHIFT = 1 << 0;
        const CONTROL = 1 << 1;
        const ALT = 1 << 2;
        const META = 1 << 3;
        const SUPER = 1 << 4;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WebContentPoint {
    x: f32,
    y: f32,
}

impl WebContentPoint {
    #[must_use]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    #[must_use]
    pub const fn x(self) -> f32 {
        self.x
    }

    #[must_use]
    pub const fn y(self) -> f32 {
        self.y
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonState {
    Pressed,
    Released,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerButton {
    Primary,
    Middle,
    Secondary,
    Back,
    Forward,
    Other(u16),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WebViewScrollDelta {
    Lines { x: f32, y: f32 },
    Pixels { x: f32, y: f32 },
}

/// One backend-neutral input operation whose coordinates are relative to the
/// WebView's full content rectangle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WebViewInput {
    Keyboard {
        key_value: u32,
        hardware_key_code: u32,
        state: ButtonState,
        modifiers: WebViewModifiers,
    },
    PointerMove {
        position: WebContentPoint,
        modifiers: WebViewModifiers,
    },
    PointerButton {
        position: WebContentPoint,
        button: PointerButton,
        state: ButtonState,
        modifiers: WebViewModifiers,
    },
    Scroll {
        position: WebContentPoint,
        delta: WebViewScrollDelta,
        modifiers: WebViewModifiers,
    },
}

/// Identity of one WebView occurrence in one committed host scene.
///
/// Callers obtain this value from `WebViewSystem::presented_target`; private
/// fields prevent synthesizing an unqualified view ID and accidentally
/// delivering input to a replacement presentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WebViewInputTarget {
    host: HostWindowId,
    revision: WebViewSceneRevision,
    view: WebViewId,
    occurrence: WebViewOccurrenceId,
}

impl WebViewInputTarget {
    pub(crate) const fn new(
        host: HostWindowId,
        revision: WebViewSceneRevision,
        view: WebViewId,
        occurrence: WebViewOccurrenceId,
    ) -> Self {
        Self {
            host,
            revision,
            view,
            occurrence,
        }
    }

    #[must_use]
    pub const fn host(self) -> HostWindowId {
        self.host
    }

    #[must_use]
    pub const fn revision(self) -> WebViewSceneRevision {
        self.revision
    }

    #[must_use]
    pub const fn view(self) -> WebViewId {
        self.view
    }

    #[must_use]
    pub const fn occurrence(self) -> WebViewOccurrenceId {
        self.occurrence
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JavaScriptPolicy {
    Enabled,
    Disabled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeveloperToolsPolicy {
    Enabled,
    Disabled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebViewPolicy {
    javascript: JavaScriptPolicy,
    developer_tools: DeveloperToolsPolicy,
}

impl Default for WebViewPolicy {
    fn default() -> Self {
        Self {
            javascript: JavaScriptPolicy::Enabled,
            developer_tools: DeveloperToolsPolicy::Disabled,
        }
    }
}

impl WebViewPolicy {
    #[must_use]
    pub const fn new(javascript: JavaScriptPolicy, developer_tools: DeveloperToolsPolicy) -> Self {
        Self {
            javascript,
            developer_tools,
        }
    }

    #[must_use]
    pub const fn javascript_policy(&self) -> JavaScriptPolicy {
        self.javascript
    }

    #[must_use]
    pub const fn developer_tools_policy(&self) -> DeveloperToolsPolicy {
        self.developer_tools
    }

    #[must_use]
    pub const fn javascript(&self) -> bool {
        matches!(self.javascript, JavaScriptPolicy::Enabled)
    }

    #[must_use]
    pub const fn developer_tools(&self) -> bool {
        matches!(self.developer_tools, DeveloperToolsPolicy::Enabled)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebViewCreate {
    pub id: WebViewId,
    pub storage: StoragePartition,
    pub relationship: BrowsingRelationship,
    pub initial_size: WebContentSize,
    pub policy: WebViewPolicy,
    pub initial_navigation: Option<NavigationTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebViewCommand {
    Create(WebViewCreate),
    Close {
        id: WebViewId,
    },
    SetModelSize {
        id: WebViewId,
        size: WebContentSize,
    },
    Navigate {
        id: WebViewId,
        target: NavigationTarget,
    },
    History {
        id: WebViewId,
        action: HistoryAction,
    },
    StopLoading {
        id: WebViewId,
    },
    AdjustZoom {
        id: WebViewId,
        delta: ZoomDelta,
    },
    Find {
        id: WebViewId,
        action: FindAction,
    },
    SetCookieStorageFile {
        id: WebViewId,
        path: PathBuf,
    },
    SyntheticKeyPress {
        id: WebViewId,
        key: SyntheticKeyPress,
    },
    EvaluateScript(ScriptRequest),
    Focus {
        id: WebViewId,
        intent: FocusIntent,
    },
}

impl WebViewCommand {
    #[must_use]
    pub const fn id(&self) -> WebViewId {
        match self {
            Self::Create(create) => create.id,
            Self::Close { id }
            | Self::SetModelSize { id, .. }
            | Self::Navigate { id, .. }
            | Self::History { id, .. }
            | Self::StopLoading { id }
            | Self::AdjustZoom { id, .. }
            | Self::Find { id, .. }
            | Self::SetCookieStorageFile { id, .. }
            | Self::SyntheticKeyPress { id, .. }
            | Self::Focus { id, .. } => *id,
            Self::EvaluateScript(request) => request.view,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebViewState {
    Waiting,
    Creating,
    Ready,
    Failed,
    Closing,
}

/// The phases of one page load, as GNU Emacs reports them to Lisp.
///
/// GNU's `webkit_view_load_changed_cb` (src/xwidget.c:2427-2447) maps
/// WebKitGTK's `WebKitLoadEvent` onto the strings "load-started",
/// "load-redirected", "load-committed" and "load-finished" of an
/// `(xwidget-event load-changed XWIDGET STRING)` input event, and
/// `lisp/xwidget.el`'s `xwidget-webkit-callback` keys its progress timer and
/// buffer renaming on exactly those strings.  WebKitGTK reports FINISHED
/// after a failed load as well, so a failed navigation ends in `Finished`
/// here too, and GNU has no separate load-failed event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadPhase {
    Started,
    Redirected,
    Committed,
    Finished,
}

impl LoadPhase {
    /// The string GNU stores in the `load-changed` event.
    #[must_use]
    pub const fn gnu_name(self) -> &'static str {
        match self {
            Self::Started => "load-started",
            Self::Redirected => "load-redirected",
            Self::Committed => "load-committed",
            Self::Finished => "load-finished",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum WebViewEvent {
    Ready {
        id: WebViewId,
        generation: WebViewGeneration,
    },
    Failed {
        id: WebViewId,
        generation: WebViewGeneration,
        error: String,
    },
    /// One render frame could not be imported (e.g. missing GBM device or
    /// oversize buffer), while the browser instance itself remains alive and
    /// able to execute scripts and deliver future frames.
    FrameDropped {
        id: WebViewId,
        generation: WebViewGeneration,
        error: String,
    },
    Closed {
        id: WebViewId,
        generation: WebViewGeneration,
    },
    TitleChanged {
        id: WebViewId,
        generation: WebViewGeneration,
        title: String,
    },
    UriChanged {
        id: WebViewId,
        generation: WebViewGeneration,
        uri: String,
    },
    LoadProgressChanged {
        id: WebViewId,
        generation: WebViewGeneration,
        progress: f64,
    },
    /// One GNU-visible phase of a page load; see [`LoadPhase`].
    LoadChanged {
        id: WebViewId,
        generation: WebViewGeneration,
        phase: LoadPhase,
    },
    LoadFinished {
        id: WebViewId,
        generation: WebViewGeneration,
        navigation: Option<NavigationId>,
    },
    /// The browser received a response it cannot display and dropped it. Lisp
    /// decides whether and where to save it.
    DownloadRequested {
        id: WebViewId,
        generation: WebViewGeneration,
        uri: String,
        mime_type: String,
        file_name: String,
    },
    ScriptFinished {
        view: WebViewId,
        generation: WebViewGeneration,
        request: ScriptRequestId,
        result: Result<WebValue, ScriptError>,
    },
    ProcessFailed {
        id: WebViewId,
        generation: WebViewGeneration,
        failure: WebProcessFailure,
    },
    FocusChanged {
        id: WebViewId,
        generation: WebViewGeneration,
        focused: bool,
    },
    HistoryChanged {
        id: WebViewId,
        generation: WebViewGeneration,
        history: WebHistorySnapshot,
    },
}

impl WebViewEvent {
    /// The browser instance and generation this event is about.
    ///
    /// Every variant carries both, so the match is exhaustive here, once,
    /// where every platform compiles it: the Linux reactor keys its
    /// per-view queues on this, and a variant added without an arm fails on
    /// the developer's machine rather than on Linux CI.
    #[must_use]
    pub fn identity(&self) -> (WebViewId, WebViewGeneration) {
        match self {
            Self::Ready { id, generation }
            | Self::Failed { id, generation, .. }
            | Self::FrameDropped { id, generation, .. }
            | Self::Closed { id, generation }
            | Self::TitleChanged { id, generation, .. }
            | Self::UriChanged { id, generation, .. }
            | Self::LoadProgressChanged { id, generation, .. }
            | Self::LoadChanged { id, generation, .. }
            | Self::LoadFinished { id, generation, .. }
            | Self::DownloadRequested { id, generation, .. }
            | Self::ProcessFailed { id, generation, .. }
            | Self::FocusChanged { id, generation, .. }
            | Self::HistoryChanged { id, generation, .. } => (*id, *generation),
            Self::ScriptFinished {
                view, generation, ..
            } => (*view, *generation),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum WebValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<WebValue>),
    Object(BTreeMap<String, WebValue>),
}

impl WebValue {
    pub(crate) fn from_json(value: serde_json::Value) -> Self {
        match value {
            serde_json::Value::Null => Self::Null,
            serde_json::Value::Bool(value) => Self::Bool(value),
            serde_json::Value::Number(value) => Self::Number(value.as_f64().unwrap_or(f64::NAN)),
            serde_json::Value::String(value) => Self::String(value),
            serde_json::Value::Array(values) => {
                Self::Array(values.into_iter().map(Self::from_json).collect())
            }
            serde_json::Value::Object(values) => Self::Object(
                values
                    .into_iter()
                    .map(|(key, value)| (key, Self::from_json(value)))
                    .collect(),
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptError {
    Rejected(String),
    Cancelled,
    ProcessFailed,
}

impl fmt::Display for ScriptError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rejected(message) => formatter.write_str(message),
            Self::Cancelled => formatter.write_str("script evaluation was cancelled"),
            Self::ProcessFailed => {
                formatter.write_str("web process failed during script evaluation")
            }
        }
    }
}

/// Backend-neutral reason that a native web content process stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebProcessFailure {
    Crashed,
    ExceededMemoryLimit,
    Terminated,
    Unresponsive,
    LaunchFailed,
    Other(i32),
}

impl fmt::Display for WebProcessFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Crashed => formatter.write_str("web content process crashed"),
            Self::ExceededMemoryLimit => {
                formatter.write_str("web content process exceeded its memory limit")
            }
            Self::Terminated => formatter.write_str("web content process was terminated"),
            Self::Unresponsive => formatter.write_str("web content process became unresponsive"),
            Self::LaunchFailed => formatter.write_str("web content process failed to launch"),
            Self::Other(code) => write!(formatter, "web content process failed ({code})"),
        }
    }
}

/// One owned plane of a Linux DMA-BUF browser frame.
///
/// `File` gives the descriptor single-owner RAII semantics without exposing a
/// raw fd that callers could accidentally leak or close twice.
#[derive(Debug)]
pub struct DmaBufPlane {
    file: File,
    stride: u32,
    offset: u32,
}

impl DmaBufPlane {
    #[cfg(target_os = "linux")]
    pub(crate) const fn new(file: File, stride: u32, offset: u32) -> Self {
        Self {
            file,
            stride,
            offset,
        }
    }

    #[must_use]
    pub const fn stride(&self) -> u32 {
        self.stride
    }

    #[must_use]
    pub const fn offset(&self) -> u32 {
        self.offset
    }

    #[must_use]
    pub const fn file(&self) -> &File {
        &self.file
    }
}

/// Opaque ownership token for the native browser buffer behind a DMA-BUF.
///
/// The concrete lease is intentionally private to the platform backend. Its
/// destructor keeps the WPE `GObject` reference paired with the exported
/// descriptors, while this type prevents callers from constructing an
/// unleased browser frame.
pub(crate) trait DmaBufLease: Send + 'static {
    fn request_pixels(&self);
}

pub(crate) struct DmaBufFrameLease {
    _lease: Box<dyn DmaBufLease>,
}

impl DmaBufFrameLease {
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn new(lease: impl DmaBufLease) -> Self {
        Self {
            _lease: Box::new(lease),
        }
    }
}

impl fmt::Debug for DmaBufFrameLease {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("DmaBufFrameLease(..)")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DmaBufReadiness {
    Ready,
    TimedOut,
}

#[derive(Debug)]
pub struct DmaBufFrame {
    planes: Vec<DmaBufPlane>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    rendering_fence: Option<File>,
    fourcc: u32,
    modifier: u64,
    width: u32,
    height: u32,
    _lease: DmaBufFrameLease,
}

impl DmaBufFrame {
    /// Return a rejected frame to its native owner for pixel capture. This
    /// consumes the GPU representation, so it cannot also be submitted later.
    pub fn request_pixel_fallback(self) {
        self._lease._lease.request_pixels();
    }

    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn new(
        planes: Vec<DmaBufPlane>,
        rendering_fence: Option<File>,
        fourcc: u32,
        modifier: u64,
        width: u32,
        height: u32,
        lease: DmaBufFrameLease,
    ) -> Self {
        Self {
            planes,
            rendering_fence,
            fourcc,
            modifier,
            width,
            height,
            _lease: lease,
        }
    }

    #[must_use]
    pub fn planes(&self) -> &[DmaBufPlane] {
        &self.planes
    }

    #[must_use]
    pub const fn fourcc(&self) -> u32 {
        self.fourcc
    }

    #[must_use]
    pub const fn modifier(&self) -> u64 {
        self.modifier
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Wait for WPE's producer fence before the GPU imports this frame.
    ///
    /// A missing fence means the producer declared the frame immediately
    /// readable. `TimedOut` is distinct from an I/O error; neither result grants
    /// the consumer permission to read pixels or submit the unfinished buffer.
    #[cfg(target_os = "linux")]
    pub fn wait_until_ready(&self, timeout: Duration) -> std::io::Result<DmaBufReadiness> {
        use std::os::fd::AsRawFd;

        let Some(fence) = &self.rendering_fence else {
            return Ok(DmaBufReadiness::Ready);
        };
        let timeout_ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        let mut descriptor = libc::pollfd {
            fd: fence.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            // SAFETY: `descriptor` points to one live `pollfd`, and `fence`
            // owns its descriptor for the entire call.
            let result = unsafe { libc::poll(&mut descriptor, 1, timeout_ms) };
            if result > 0 {
                return Ok(DmaBufReadiness::Ready);
            }
            if result == 0 {
                return Ok(DmaBufReadiness::TimedOut);
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PixelFrame {
    pixels: Arc<[u8]>,
    width: u32,
    height: u32,
}

impl PixelFrame {
    #[cfg(target_os = "linux")]
    pub(crate) fn new(pixels: Vec<u8>, width: u32, height: u32) -> Self {
        Self {
            pixels: pixels.into(),
            width,
            height,
        }
    }

    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }
}

/// A frame produced by a composited backend. Native-overlay backends never
/// produce this value.
#[derive(Debug)]
pub enum WebViewFrame {
    DmaBuf(DmaBufFrame),
    Pixels(PixelFrame),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WebViewCommandError {
    #[error("webview {0} already exists")]
    AlreadyExists(WebViewId),
    #[error("unknown webview {0}")]
    UnknownView(WebViewId),
    #[error("webview {0} is not ready")]
    NotReady(WebViewId),
    #[error("webview {0} is not present in an active host scene")]
    NotPresented(WebViewId),
    #[error("webview {view} input targets stale scene {received:?}; current scene is {current:?}")]
    StaleInputScene {
        view: WebViewId,
        current: WebViewSceneRevision,
        received: WebViewSceneRevision,
    },
    #[error("webview {view} occurrence {occurrence:?} is no longer presented")]
    StaleInputOccurrence {
        view: WebViewId,
        occurrence: WebViewOccurrenceId,
    },
    #[error("webview {view} refers to missing related webview {related}")]
    MissingRelatedView { view: WebViewId, related: WebViewId },
    #[error("webview {view} and related webview {related} use incompatible storage partitions")]
    IncompatibleRelatedStorage { view: WebViewId, related: WebViewId },
    #[error("webview {id} backend command failed: {error}")]
    Backend { id: WebViewId, error: String },
}

/// Requested transport for frames produced by a native WebView.
///
/// `Auto` lets the platform resolve one concrete transport when the WebView
/// system starts. A running view never produces both representations of the
/// same native frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WebViewFrameTransport {
    #[default]
    Auto,
    SoftwarePixels,
    DmaBuf,
}

fn frame_transport_from_source(value: Option<&str>) -> WebViewFrameTransport {
    match value {
        Some("pixels") | Some("software") | Some("software-pixels") | Some("pixels-first") => {
            WebViewFrameTransport::SoftwarePixels
        }
        Some("dmabuf") | Some("dma-buf") | Some("dmabuf-first") | Some("dma-buf-first") => {
            WebViewFrameTransport::DmaBuf
        }
        Some("auto") | None => WebViewFrameTransport::Auto,
        Some(value) => {
            tracing::warn!(
                value,
                "unrecognized NEOMACS_WEBVIEW_FRAME_TRANSPORT; using automatic selection"
            );
            WebViewFrameTransport::Auto
        }
    }
}

fn configured_frame_transport() -> WebViewFrameTransport {
    let value = std::env::var("NEOMACS_WEBVIEW_FRAME_TRANSPORT")
        .ok()
        // Preserve the pre-neomacs-webview spelling as a compatibility alias.
        .or_else(|| std::env::var("NEOMACS_WEBVIEW_IMPORT").ok())
        .or_else(|| std::env::var("NEOMACS_WEBKIT_IMPORT").ok());
    frame_transport_from_source(value.as_deref())
}

/// How a configured profile root maps to this process's exclusive profile
/// slot. `FirstFree` is the default-root policy: take slot 1 or the next
/// free sibling. `Exclusive` is the policy for an explicitly requested root:
/// the instance either owns that exact directory or fails.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ProfileSlotPolicy {
    #[default]
    FirstFree,
    Exclusive,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebViewSystemConfig {
    pub profile_root: Option<PathBuf>,
    /// The lease policy for `profile_root`; set from the resolved source.
    pub profile_slot_policy: ProfileSlotPolicy,
    pub frame_transport: WebViewFrameTransport,
    /// Formats the receiving renderer can import on its current device.
    /// Unknown support defaults to pixels; exporter support alone is insufficient.
    pub dma_buf_import_formats: neomacs_display_protocol::DmaBufImportFormats,
}

impl Default for WebViewSystemConfig {
    fn default() -> Self {
        Self {
            profile_root: current_user_profile_root(),
            profile_slot_policy: current_user_profile_slot_policy(),
            frame_transport: configured_frame_transport(),
            dma_buf_import_formats: Default::default(),
        }
    }
}

fn profile_root_from_sources(
    explicit: Option<PathBuf>,
    platform_data_home: Option<PathBuf>,
    home: Option<PathBuf>,
    home_relative: &std::path::Path,
) -> Option<PathBuf> {
    explicit
        .filter(|path| path.is_absolute())
        .or_else(|| {
            platform_data_home
                .filter(|path| path.is_absolute())
                .map(|path| path.join("neomacs").join("webview"))
        })
        .or_else(|| {
            home.filter(|path| path.is_absolute())
                .map(|path| path.join(home_relative))
        })
}

/// An explicit, absolute `NEOMACS_WEBVIEW_PROFILE_ROOT` is leased
/// exclusively: two instances must never silently share a requested root.
/// The default root fans out to the first free slot instead.
fn current_user_profile_slot_policy() -> ProfileSlotPolicy {
    let explicit = std::env::var_os("NEOMACS_WEBVIEW_PROFILE_ROOT").map(PathBuf::from);
    if explicit.is_some_and(|path| path.is_absolute()) {
        ProfileSlotPolicy::Exclusive
    } else {
        ProfileSlotPolicy::FirstFree
    }
}

/// The platform's default persistent webview profile root, independent of an
/// explicit `NEOMACS_WEBVIEW_PROFILE_ROOT`.
#[cfg(target_os = "windows")]
pub(crate) fn default_profile_root() -> Option<PathBuf> {
    current_user_profile_root()
}

fn current_user_profile_root() -> Option<PathBuf> {
    let explicit = std::env::var_os("NEOMACS_WEBVIEW_PROFILE_ROOT").map(PathBuf::from);

    #[cfg(target_os = "windows")]
    let sources = (
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
        std::env::var_os("USERPROFILE").map(PathBuf::from),
        std::path::Path::new("AppData/Local/neomacs/webview"),
    );
    #[cfg(target_os = "macos")]
    let sources = (
        None,
        std::env::var_os("HOME").map(PathBuf::from),
        std::path::Path::new("Library/Application Support/Neomacs/WebView"),
    );
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let sources = (
        std::env::var_os("XDG_DATA_HOME").map(PathBuf::from),
        std::env::var_os("HOME").map(PathBuf::from),
        std::path::Path::new(".local/share/neomacs/webview"),
    );

    profile_root_from_sources(explicit, sources.0, sources.1, sources.2)
}

#[cfg(test)]
#[path = "model/tests/config_test.rs"]
mod config_tests;

#[derive(Clone)]
pub struct WebViewWake(Arc<dyn Fn() + Send + Sync>);

impl WebViewWake {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Arc::new(wake))
    }

    #[must_use]
    pub fn noop() -> Self {
        Self::new(|| {})
    }

    pub(crate) fn notify(&self) {
        (self.0)();
    }
}

/// Owned capability for attaching native WebView presentation to one winit
/// window. Platform handles remain private inside the crate.
#[derive(Clone)]
pub struct WebViewHost {
    window: Arc<dyn winit::window::Window>,
}

impl WebViewHost {
    #[must_use]
    pub fn new(window: Arc<dyn winit::window::Window>) -> Self {
        Self { window }
    }

    pub(crate) fn window(&self) -> &Arc<dyn winit::window::Window> {
        &self.window
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WebViewInitError {
    #[error("webview support was not built")]
    NotBuilt,
    #[error("webview initialization failed: {0}")]
    Backend(String),
}

/// Live runtime availability of the compiled WebView backend on this host.
///
/// Distinguishes a build's compiled backend capabilities from whether the
/// host's runtime library (such as `libWPEWebKit-2.0.so.1` on Linux) is
/// actually present and loadable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebViewRuntimeAvailability {
    Available(neomacs_display_protocol::WebViewCapabilities),
    Unavailable {
        compiled: neomacs_display_protocol::WebViewCapabilities,
        reason: String,
    },
}

impl WebViewRuntimeAvailability {
    #[must_use]
    pub const fn is_available(&self) -> bool {
        matches!(self, Self::Available(_))
    }
}
