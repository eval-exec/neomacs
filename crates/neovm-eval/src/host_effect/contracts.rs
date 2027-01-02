//! Dormant host-effect boundary contracts; this module activates no host service.
//!
//! A registered reference names a control-owner record. The Green owner registry
//! retains its RootBatch; this vocabulary owns no heap or materialization API.
//! Family envelopes do not implement DisplayHost methods or activate routing.

use std::marker::PhantomData;
use std::num::NonZeroU64;
use std::rc::Rc;
use std::time::Instant;

/// Evaluator-host confinement, distinct from process-main toolkit ownership.
///
/// There is deliberately no production constructor. An arbitrary Context,
/// publisher, host trait object, or numeric thread identity is not mint proof.
/// Future activation must supply the approved primary-owner provenance seam.
pub struct HostAffinity {
    _local: PhantomData<Rc<()>>,
}

impl std::fmt::Debug for HostAffinity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HostAffinity")
            .finish_non_exhaustive()
    }
}

static_assertions::assert_not_impl_any!(HostAffinity: Send, Sync, Clone, Copy, Default);
static_assertions::assert_impl_all!(HostAffinity: std::fmt::Debug);

macro_rules! identity {
    ($($name:ident),+ $(,)?) => {$(
        #[doc = "Opaque correlation identity; construction is reserved to its owner."]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(NonZeroU64);

    )+};
}

identity!(
    HostSessionId,
    HostRequestId,
    HostRequestGeneration,
    RootRecordId,
    OwnerContinuationId
);

macro_rules! owner_identity_constructor {
    ($($name:ident),+ $(,)?) => {$(
        impl $name {
            /// Metadata issuance only; live record authority stays in its registry.
            pub(crate) const fn from_owner_id(id: NonZeroU64) -> Self { Self(id) }
        }
    )+};
}
owner_identity_constructor!(
    HostSessionId,
    HostRequestId,
    HostRequestGeneration,
    RootRecordId
);

/// Metadata correlation for a parked host call, never execution or root authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct HostRequestKey {
    session: HostSessionId,
    request: HostRequestId,
    generation: HostRequestGeneration,
}

impl HostRequestKey {
    pub(crate) const fn from_owner_identity(
        session: HostSessionId,
        request: HostRequestId,
        generation: HostRequestGeneration,
    ) -> Self {
        Self {
            session,
            request,
            generation,
        }
    }

    #[cfg(test)]
    pub(crate) const fn for_test(request: NonZeroU64) -> Self {
        Self::from_owner_identity(
            HostSessionId::from_owner_id(NonZeroU64::MIN),
            HostRequestId::from_owner_id(request),
            HostRequestGeneration::from_owner_id(NonZeroU64::MIN),
        )
    }
}

mod sealed {
    use super::{HostRequestGeneration, HostRequestId, HostSessionId};

    /// Private-module identity shared by registered records and reply authority.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct RequestIdentity {
        pub(super) session: HostSessionId,
        pub(super) request: HostRequestId,
        pub(super) generation: HostRequestGeneration,
    }

    pub trait Record {
        const KIND: super::RecordKind;
    }
    pub trait Plan {}
    pub trait Reply {
        fn identity(&self) -> RequestIdentity;
    }
}

use sealed::RequestIdentity;

/// Closed record kinds; downstream code cannot admit arbitrary payload types.
pub trait RegisteredRecord: sealed::Record + Send + Sync + 'static {}

/// An opaque reference to an already registered, session-owned root record.
///
/// The invariant lifetime prevents references from escaping a scoped fixture
/// or being reassociated with another session. This key is not root ownership:
/// the control owner retains roots/backing until owner acknowledgement.
pub struct RegisteredRootRef<'session, K: RegisteredRecord> {
    binding: RequestIdentity,
    record: RootRecordId,
    _kind: PhantomData<fn() -> K>,
    _session: PhantomData<fn(&'session ()) -> &'session ()>,
}

impl<K: RegisteredRecord> RegisteredRootRef<'_, K> {
    pub fn session(&self) -> HostSessionId {
        self.binding.session
    }

    pub fn request(&self) -> HostRequestId {
        self.binding.request
    }

    pub fn record(&self) -> RootRecordId {
        self.record
    }

    /// Only a registry holding the published batch may issue its metadata.
    ///
    /// # Safety
    /// The owner must retain the matching record of kind K until restored-owner
    /// acknowledgement, and validate all metadata before materialization.
    pub(crate) unsafe fn from_registered(key: HostRequestKey, record: RootRecordId) -> Self {
        Self {
            binding: RequestIdentity {
                session: key.session,
                request: key.request,
                generation: key.generation,
            },
            record,
            _kind: PhantomData,
            _session: PhantomData,
        }
    }

    pub(crate) fn matches(&self, key: HostRequestKey) -> bool {
        self.binding.session == key.session
            && self.binding.request == key.request
            && self.binding.generation == key.generation
    }

    #[doc(hidden)]
    pub fn kind(&self) -> RecordKind {
        K::KIND
    }
}

// Selection native vocabulary. It lives in this path-included file rather
// than in the sibling `selection` module because the host-effect compile
// fixtures include `contracts.rs` as a standalone crate, where a
// `crate::host_effect` path does not resolve. `host_effect::selection`
// re-exports these names for the production call sites.

/// One selection host request, already converted from Lisp on the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionRequest {
    /// `neomacs-clipboard-set`; `None` clears the clipboard.
    ClipboardSet(Option<String>),
    /// `neomacs-clipboard-get`.
    ClipboardGet,
    /// `neomacs-primary-selection-set`; `None` clears the selection.
    PrimarySet(Option<String>),
    /// `neomacs-primary-selection-get`.
    PrimaryGet,
    /// `neomacs-primary-selection-owner`.
    PrimaryOwner,
    /// Target-aware selection read (`neomacs-selection-get`).
    SelectionGet {
        selection: SelectionNameReply,
        query: SelectionQueryReply,
    },
    /// Target-aware selection store/disown (`neomacs-selection-set`).
    SelectionSet {
        selection: SelectionNameReply,
        offer: Option<SelectionOfferReply>,
    },
    /// Target-aware selection existence (`neomacs-selection-exists-p`).
    SelectionExists { selection: SelectionNameReply },
    /// Target-aware ownership query (`neomacs-selection-owner`).
    SelectionOwner { selection: SelectionNameReply },
}

/// Selection name crossing the host-effect boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionNameReply {
    Primary,
    Clipboard,
    Secondary,
    Named(String),
}

/// What a target-aware selection read asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionQueryReply {
    Targets,
    Timestamp,
    Target(String),
}

/// One validated wire value crossing the host-effect boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionDataReply {
    Bytes(Vec<u8>),
    Atom(String),
    Atoms(Vec<String>),
    Int16(i16),
    UInt16(u16),
    Int16List(Vec<i16>),
    UInt16List(Vec<u16>),
    Int32(i32),
    UInt32(u32),
    Int32List(Vec<i32>),
    UInt32List(Vec<u32>),
    Null,
}

/// One advertised target in an owned selection offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionOfferEntryReply {
    pub advertised: String,
    pub wire_type: Option<String>,
    pub data: SelectionDataReply,
}

/// A complete validated target snapshot crossing the host-effect boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionOfferReply {
    pub entries: Vec<SelectionOfferEntryReply>,
    /// Decoded producer text for legacy text-typed adapters, when supplied.
    pub decoded_text: Option<String>,
    /// The stored Lisp value is dynamic and must be reconverted when an
    /// external request is served.
    pub request_time: bool,
    /// Monotonic Lisp ownership generation; zero when unspecified.
    pub generation: u64,
}

/// Reply payload for target-aware selection queries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionQueryHostReply {
    Targets(Vec<String>),
    Data(SelectionValueReply),
    Absent,
}

/// The host's answer, converted back to Lisp by the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionHostReply {
    /// Both set primitives return nil.
    Set,
    /// `neomacs-clipboard-get`: nil when the host has no text.
    Clipboard(Option<SelectionValueReply>),
    /// `neomacs-primary-selection-get`: nil when the host has no text.
    Primary(Option<SelectionValueReply>),
    /// `neomacs-primary-selection-owner`: one of four symbols.
    Owner(SelectionOwnerReply),
    /// Target-aware selection read result.
    Selection(SelectionQueryHostReply),
    /// Target-aware selection existence result.
    Exists(bool),
    /// The host refused; the caller signals `(error MESSAGE)` exactly as the
    /// direct body does.
    HostError(String),
}

/// Wire encoding of foreign selection bytes carried across the host-effect
/// boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForeignSelectionEncodingReply {
    Utf8,
    CompoundText,
    String,
}

/// One selection value returned across the host-effect boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionValueReply {
    Decoded(String),
    ForeignBytes {
        bytes: Vec<u8>,
        encoding: ForeignSelectionEncodingReply,
    },
    LocalData(SelectionDataReply),
    ForeignData {
        data: SelectionDataReply,
        encoding: ForeignSelectionEncodingReply,
    },
}

/// The four owner symbols `neomacs-primary-selection-owner` can return.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionOwnerReply {
    ThisProcess,
    OtherProcess,
    None,
    Unknown,
}

/// The host half of a host-affine frontend event that a Green worker drained
/// from the World's keyboard queue (S3b.1 class 8). The worker services the
/// event in queue order and keeps its Lisp half (special-event handlers,
/// redisplay marks); only this plain owned data crosses to the owner that
/// holds the display host, which runs the host method and nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayEventRequest {
    /// `SystemFontsChanged`: the already-validated font names, as text.
    SystemFonts {
        monospace: Option<String>,
        application: Option<String>,
    },
    /// `DisplayReset`: re-resolve renderer-resident media.
    DisplayReset,
    /// `ImageStateChanged` decode completion: image id and load attempt.
    ImageDecodeCompleted { image: u32, attempt: u64 },
    /// `ImageStateChanged` eviction: image id.
    ImageEvicted { image: u32 },
}

/// The host's answer to a [`DisplayEventRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayEventReply {
    /// Which system font roles changed (compared before the update).
    SystemFontsChanged { monospace: bool, application: bool },
    /// The host method ran.
    Done,
}

/// Windows standard system icons recognized by GNU `w32_bitmap_icon`
/// (`src/w32term.c`). Carried typed from Lisp decode through to Win32
/// `LoadIconW` so invalid codes are unrepresentable (F5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsStandardIcon {
    Application,
    Hand,
    Question,
    Exclamation,
    Asterisk,
    Winlogo,
}

/// What `icon-type` asks the native window to show.
///
/// X11 `nil` keeps the existing `_NET_WM_ICON` (`x_wm_set_icon_pixmap (f, 0)`
/// returns immediately, attested on linux-gtk3) and produces no host request
/// (`None`), so there is no `Clear` variant on any backend (F1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameIconRequest {
    Default,
    File(String),
    WindowsStandard(WindowsStandardIcon),
}

/// Native window appearance carried on the host-service hop.
///
/// Plain variants only. This module is compiled into the standalone
/// `host-service-transport` harness, which must not depend on display crates.
/// Converted exhaustively to/from `neomacs_display_protocol::NativeWindowAppearance`
/// at the eval frame-host boundary (`eval/frame_host.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameAppearanceMode {
    System,
    Light,
    Dark,
}

/// A GUI frame's native-window property change from a Green worker (S3b.1
/// class 2). The worker updates the Lisp frame model as main does; only
/// this plain owned request crosses to the owner holding the display host,
/// which runs the one host method. Frame ids are raw `FrameId` numbers; the
/// alpha values travel as `f32::to_bits` so the vocabulary stays `Eq`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameHostRequest {
    Position {
        frame: u64,
        placement: neomacs_display_protocol::WindowPlacement,
    },
    Undecorated {
        frame: u64,
        undecorated: bool,
    },
    Appearance {
        frame: u64,
        appearance: FrameAppearanceMode,
    },
    TransparentTitlebar {
        frame: u64,
        transparent: bool,
    },
    PointerVisible {
        frame: u64,
        visible: bool,
    },
    /// Ring the bell for a top-level frame.
    RingBell {
        frame: u64,
        style: neomacs_display_protocol::bell::BellStyle,
    },
    /// The NS window variables, stamped with a monotonic publication revision.
    SetNsSettings(neomacs_display_protocol::NsSettingsSnapshot),
    Fullscreen {
        frame: u64,
        fullscreen: FrameFullscreenMode,
        style: neomacs_display_protocol::NsFullscreenStyle,
    },
    Visibility {
        frame: u64,
        visibility: FrameVisibilityMode,
    },
    ShowChild {
        frame: u64,
    },
    RemoveChild {
        frame: u64,
    },
    Focus {
        target: FrameFocusTarget,
        activation: FrameFocusActivation,
    },
    FocusRedirects(Vec<(u64, Option<u64>)>),
    Alpha {
        frame: u64,
        alpha_bits: [u32; 2],
        limit_bits: u32,
    },
    /// A native resize (class 2b): the plain image of `GuiFrameHostRequest`.
    Resize(GuiFrameResize),
    /// `delete-frame`: release the frame's opacity state (class 3a).
    RetireAlpha {
        frame: u64,
    },
    /// `delete-frame`: destroy a top-level frame's native window.
    Destroy {
        frame: u64,
    },
    /// `x-open-connection`'s XRM-STRING.
    SetResourceDatabase(String),
    /// The toolkit instance NAME and CLASS for new native windows
    /// (`x-resource-name` / `x-resource-class` at connection open).
    SetWindowIdentity {
        name: String,
        class: String,
    },
    /// `modify-frame-parameters` `title` / `name`: set a top-level GUI frame's
    /// native window title (GNU `src/xfns.c:2309-2390` `x_set_name` / `x_set_title`).
    SetTitle {
        frame: u64,
        title_multibyte: bool,
        title: Vec<u8>,
    },
    /// `modify-frame-parameters` `icon-type`: update a top-level GUI frame's
    /// native window icon (GNU `src/xfns.c` `x_set_icon_type`, `src/w32fns.c`
    /// `w32_set_icon_type`, `src/nsfns.m` `ns_set_icon_type`).
    SetIcon {
        frame: u64,
        icon: FrameIconRequest,
    },
    /// Resolve the host's graphical connection identity for DISPLAY (`None`:
    /// its default); a refusal of the name is the host error (S3b.3 class 3a).
    GraphicalConnectionIdentity {
        display: Option<String>,
    },
    /// Atomically claim the host's single opening-frame slot (when
    /// `claim_opening` is true and no other creator has claimed or adopted it)
    /// and/or resolve initial GUI frame defaults (`GraphicalDisplayIdentity`,
    /// startup font, default window dimensions) for opening or daemon
    /// TTY-reopen frames (S3b.3 class 3b).
    PrepareInitialGuiFrame {
        claim_opening: bool,
        need_defaults_if_not_claimed: bool,
    },
    /// Release a previously claimed opening-frame token if frame creation
    /// aborts before realization (S3b.3 class 3b).
    ReleaseOpeningGuiFrameClaim {
        token: u64,
    },
    /// `x-create-frame`: realize a new top-level frame's native window
    /// (class 3b).
    Realize(GuiFrameResize),
    /// `frame-after-make-frame` / `x-create-frame`: finish native GUI frame
    /// creation on the display host (P1 M3/§2.3).
    FinishGuiFrameCreation(GuiFrameResize),
    /// A frame's size hints after its font changed.
    GeometryHints {
        frame: u64,
        hints: [u32; 6],
    },
    /// Native X11 window ids `(window-id, outer-window-id)` for FRAME.
    NativeWindowIds {
        frame: u64,
    },
    /// The monitor that shows a frame's window, where the window system says so.
    FrameMonitor {
        frame: u64,
    },
    /// Whether the host's opening GUI frame is still to be adopted.
    OpeningFramePending,
    /// Wait until the initial native window / renderer startup has finished
    /// before starting a bounded `x-wait-for-event-timeout` resize wait.
    WaitForInitialWindowReady {
        map_timeout: std::time::Duration,
    },
    /// The host's primary window size, if it has one.
    PrimaryWindowSize,
    /// `neomacs--effect-set` / `neomacs--effects-apply`: publish the updated
    /// renderer `VisualConfig` snapshot to the display host (S3b.1 class 7b).
    SetVisualConfig(Encoded<VisualConfigPayload>),
    /// `neomacs-set-scroll-indicators`: toggle renderer scroll indicators
    /// (S3b.1 class 7b).
    SetScrollIndicators(bool),
    /// `neomacs-set-extra-spacing`: set renderer extra line/letter spacing
    /// (`f32::to_bits`, S3b.1 class 7b).
    SetExtraSpacing {
        line_spacing_bits: u32,
        letter_spacing_bits: u32,
    },
    /// `neomacs-set-modifier-policy`: publish compiled NS modifier policy
    /// (S3b.1 class 7b).
    SetModifierPolicy(Encoded<ModifierPolicyPayload>),
    /// `neomacs-surface-create`: allocate a GPU shader/pixel surface on the
    /// display host (S3b.1 class 7b).
    CreateShaderSurface(Encoded<ShaderSurfaceCreatePayload>),
    /// `neomacs-surface-set-uniform`: update one uniform slot on a surface
    /// (`f32::to_bits`, S3b.1 class 7b).
    SetShaderSurfaceUniform {
        id: u32,
        name: String,
        value_bits: [u32; 4],
    },
    /// `neomacs-surface-destroy`: free a surface's GPU objects on the display
    /// host (e.g. from `neomacs-surface-attach`'s `kill-buffer-hook`, S3b.1
    /// class 7b).
    DestroyShaderSurface(u32),
}

impl FrameHostRequest {
    /// Frame targeted by a mutation request, if any (excluding `Realize`,
    /// `Destroy`, `RetireAlpha`, and `RemoveChild`, which either create or
    /// tear down a frame). Used to detect frames deleted between mint and serve.
    pub fn live_target_frame_id(&self) -> Option<u64> {
        match self {
            Self::Position { frame, .. }
            | Self::Undecorated { frame, .. }
            | Self::Appearance { frame, .. }
            | Self::TransparentTitlebar { frame, .. }
            | Self::PointerVisible { frame, .. }
            | Self::RingBell { frame, .. }
            | Self::Fullscreen { frame, .. }
            | Self::Visibility { frame, .. }
            | Self::ShowChild { frame }
            | Self::Alpha { frame, .. }
            | Self::SetTitle { frame, .. }
            | Self::SetIcon { frame, .. }
            | Self::GeometryHints { frame, .. }
            | Self::NativeWindowIds { frame }
            | Self::FrameMonitor { frame } => Some(*frame),
            Self::Focus { target, .. } => Some(target.frame_id()),
            Self::Resize(resize) | Self::FinishGuiFrameCreation(resize) => Some(resize.frame),
            Self::Realize(_)
            | Self::Destroy { .. }
            | Self::RetireAlpha { .. }
            | Self::RemoveChild { .. }
            | Self::FocusRedirects(_)
            | Self::SetResourceDatabase(_)
            | Self::SetWindowIdentity { .. }
            | Self::GraphicalConnectionIdentity { .. }
            | Self::PrepareInitialGuiFrame { .. }
            | Self::ReleaseOpeningGuiFrameClaim { .. }
            | Self::OpeningFramePending
            | Self::WaitForInitialWindowReady { .. }
            | Self::PrimaryWindowSize
            | Self::SetVisualConfig(_)
            | Self::SetScrollIndicators(_)
            | Self::SetExtraSpacing { .. }
            | Self::SetModifierPolicy(_)
            | Self::SetNsSettings(_)
            | Self::CreateShaderSurface(_)
            | Self::SetShaderSurfaceUniform { .. }
            | Self::DestroyShaderSurface(_) => None,
        }
    }

    /// See [`OwnedNativeData::defers_cancellation`].
    pub fn defers_cancellation(&self) -> bool {
        matches!(
            self,
            Self::RetireAlpha { .. }
                | Self::Destroy { .. }
                | Self::RemoveChild { .. }
                | Self::Focus {
                    activation: FrameFocusActivation::KeyWindowOnly,
                    ..
                }
                | Self::FocusRedirects(_)
                | Self::DestroyShaderSurface(_)
                | Self::ReleaseOpeningGuiFrameClaim { .. }
        )
    }
}

/// Logical target of a GUI frame focus request (`x-focus-frame`).
///
/// Child frames in Neomacs are composited inside their owning top-level
/// native window rather than creating separate OS windows. Carrying the
/// owning top-level root frame alongside a child frame lets the display
/// host route keyboard input and focus-in/focus-out events to the child
/// even before the child's first frame payload has been presented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameFocusTarget {
    /// Focus a top-level GUI frame directly.
    TopLevel { frame: u64 },
    /// Focus a child frame composited inside `root_frame`'s native window.
    Child { root_frame: u64, child_frame: u64 },
}

impl FrameFocusTarget {
    pub const fn frame_id(self) -> u64 {
        match self {
            Self::TopLevel { frame } => frame,
            Self::Child { child_frame, .. } => child_frame,
        }
    }

    pub const fn root_frame_id(self) -> u64 {
        match self {
            Self::TopLevel { frame } => frame,
            Self::Child { root_frame, .. } => root_frame,
        }
    }
}

/// Native window activation policy for a GUI frame focus request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameFocusActivation {
    /// Request OS-level window activation/focus (GNU `NOACTIVATE` nil).
    Activate,
    /// GNU `NOACTIVATE` non-nil on a backend where host activation is
    /// still used (e.g. Windows/macOS/Wayland).
    ActivateNoRaise,
    /// Make the native window the key window without activating the application
    /// or raising the window (GNU `ns_make_frame_key_window`, `src/nsfns.m:690`).
    KeyWindowOnly,
    /// Update logical input focus inside the owning native window only,
    /// without issuing an OS activation request (`_NET_ACTIVE_WINDOW` on X11).
    LogicalOnly,
}

/// The plain image of a native GUI frame resize request: the title as its
/// Emacs bytes and multibyteness, the geometry hints as
/// `[base_width, base_height, min_width, min_height, width_inc,
/// height_inc]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuiFrameResize {
    pub frame: u64,
    pub resize_request_id: Option<u64>,
    pub width: u32,
    pub height: u32,
    pub title: Vec<u8>,
    pub title_multibyte: bool,
    pub geometry_hints: [u32; 6],
    pub visibility: FrameVisibilityMode,
    pub decorated: bool,
    /// Create the window override-redirect (GNU's `x-no-window-manager`).
    /// Only meaningful for creation (`Realize`/`FinishGuiFrameCreation`).
    pub override_redirect: bool,
    pub fullscreen: Option<FrameFullscreenMode>,
    pub fullscreen_style: neomacs_display_protocol::NsFullscreenStyle,
    /// Optional initial sRGB RGBA background carried on realization requests.
    pub background: Option<[u8; 4]>,
    /// Opening-frame claim token proving this creator won the host's single
    /// opening-frame slot (S3b.3 class 3b). `None` for ordinary new frames
    /// and resizes.
    pub opening_claim: Option<u64>,
}

/// GNU's fullscreen states, mirrored as plain data for the boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameFullscreenMode {
    Windowed,
    Fullboth,
    Fullscreen,
    Fullwidth,
    Fullheight,
    Maximized,
}

/// GNU's frame visibility states, mirrored as plain data for the boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameVisibilityMode {
    Visible,
    Iconified,
    Invisible,
}

/// The host's initial GUI frame defaults crossing from Main's `DisplayHost`
/// to a routed worker or parallel owner (S3b.3 class 3b).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitialGuiDefaultsReply {
    pub display: SharedHandle<GraphicalDisplayIdentityPayload>,
    pub font: Encoded<FrameFontMatchPayload>,
    pub width: u32,
    pub height: u32,
}

/// The host's single-arbiter answer to [`FrameHostRequest::PrepareInitialGuiFrame`]
/// (S3b.3 class 3b).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrepareInitialGuiFrameReply {
    /// This creator atomically claimed the host's single opening-frame slot.
    Claimed {
        token: u64,
        defaults: Option<InitialGuiDefaultsReply>,
        primary_size: Option<(u32, u32)>,
    },
    /// Another creator already claimed or adopted the opening frame (or the
    /// caller did not request a claim). `defaults` is populated only when
    /// requested for a daemon TTY-reopen frame.
    NotClaimed {
        defaults: Option<InitialGuiDefaultsReply>,
        primary_size: Option<(u32, u32)>,
    },
}

/// Outcome of waiting for one-time initial GUI window / GPU startup before
/// measuring a bounded `x-wait-for-event-timeout` configure wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitialWindowReadyOutcome {
    /// Renderer is ready (or exited, or no primary window startup wait was
    /// needed); callers may proceed to their bounded configure wait.
    Ready,
    /// The primary window did not map within `map_timeout` (e.g. a compositor
    /// that waits for Lisp placement first); callers should return without
    /// starting a second blocking configure wait.
    MapTimedOut,
    /// The primary window mapped, but GPU startup exceeded its readiness
    /// budget; callers retain their bounded configure wait.
    ReadinessTimedOut,
}

/// The host's answer: done, or the host's error message, which the caller
/// signals as `(error MESSAGE)` exactly as the direct body does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameHostReply {
    Done,
    /// The answer to `WaitForInitialWindowReady`.
    InitialWindowReady(InitialWindowReadyOutcome),
    /// The answer to `GraphicalConnectionIdentity`: the connection's shared
    /// native identity handle, or `None` when no connection is hosted.
    ConnectionIdentity(Option<SharedHandle<GraphicalDisplayIdentityPayload>>),
    /// The answer to `PrepareInitialGuiFrame`: whether this creator won the
    /// single opening-frame claim plus any initial defaults.
    InitialGuiFramePrepared(PrepareInitialGuiFrameReply),
    /// The answer to `NativeWindowIds`.
    NativeWindowIds(Option<(u64, u64)>),
    /// The answer to `FrameMonitor`.
    FrameMonitor(Option<neomacs_display_protocol::monitor::MonitorId>),
    /// The answer to `OpeningFramePending`.
    Pending(bool),
    /// The answer to `PrimaryWindowSize`: (width, height).
    Size(Option<(u32, u32)>),
    /// The answer to `CreateShaderSurface`: allocated surface id.
    SurfaceId(u32),
    /// The target frame was deleted between request mint and host service
    /// (`PARALLEL-IN-HOSTED-r6` §2.5.2).
    StaleFrame(u64),
    HostError(String),
}

/// A typed, encoded payload for host replies whose values the std-only
/// contract cannot name (S3b.1 class 1b: resolved fonts). The transport
/// carries opaque bytes; the type parameter is a contract-local MARKER whose
/// concrete value type and serde codec live in the evaluator
/// (`host_effect::encoded`), so a request/reply mismatch fails to compile
/// and no caller touches raw bytes. Construction and access are hidden.
pub struct Encoded<P> {
    bytes: Vec<u8>,
    _payload: PhantomData<fn() -> P>,
}

impl<P> Encoded<P> {
    #[doc(hidden)]
    pub fn from_encoded_bytes(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            _payload: PhantomData,
        }
    }

    #[doc(hidden)]
    pub fn encoded_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl<P> Clone for Encoded<P> {
    fn clone(&self) -> Self {
        Self::from_encoded_bytes(self.bytes.clone())
    }
}

impl<P> PartialEq for Encoded<P> {
    fn eq(&self, other: &Self) -> bool {
        self.bytes == other.bytes
    }
}

impl<P> Eq for Encoded<P> {}

impl<P> std::fmt::Debug for Encoded<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Encoded")
            .field("payload", &std::any::type_name::<P>())
            .field("len", &self.bytes.len())
            .finish()
    }
}

trait ErasedSharedHandle: std::any::Any + Send + Sync {
    fn as_any(&self) -> &dyn std::any::Any;
    fn dyn_eq(&self, other: &dyn std::any::Any) -> bool;
}

impl<T: std::any::Any + Eq + Send + Sync + 'static> ErasedSharedHandle for T {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn dyn_eq(&self, other: &dyn std::any::Any) -> bool {
        other.downcast_ref::<T>().is_some_and(|rhs| self == rhs)
    }
}

/// A typed, opaque `Send + Sync` carrier for shared native identity handles
/// (`Arc<...>`) that the std-only contract cannot name directly (S3b.3 3a/3b:
/// `GraphicalDisplayIdentity`).
///
/// Unlike [`Encoded<P>`], which serde-serializes plain value snapshots,
/// [`SharedHandle<P>`] preserves exact `Arc` pointer identity across the
/// host-service boundary without allocating a global registry or copying
/// shared atomic/lock state. Both constructor and downcast are `pub(super)`
/// and restricted to the typed codec in `host_effect::encoded`, so external
/// crates (and other `neovm-eval` modules) cannot forge handles, `!Send`/`!Sync`
/// values fail to compile, `PartialEq` compares the inner identity value rather
/// than the outer carrier `Arc`, and a downcast failure is surfaced as a typed
/// host-protocol error rather than panicking in production.
pub struct SharedHandle<P> {
    inner: std::sync::Arc<dyn ErasedSharedHandle>,
    _payload: PhantomData<fn() -> P>,
}

impl<P> SharedHandle<P> {
    pub(super) fn from_typed<T: std::any::Any + Eq + Send + Sync + 'static>(value: T) -> Self {
        Self {
            inner: std::sync::Arc::new(value),
            _payload: PhantomData,
        }
    }

    pub(super) fn downcast_ref<T: std::any::Any + Send + Sync + 'static>(&self) -> Option<&T> {
        self.inner.as_any().downcast_ref::<T>()
    }
}

impl<P> Clone for SharedHandle<P> {
    fn clone(&self) -> Self {
        Self {
            inner: std::sync::Arc::clone(&self.inner),
            _payload: PhantomData,
        }
    }
}

impl<P> PartialEq for SharedHandle<P> {
    fn eq(&self, other: &Self) -> bool {
        self.inner.dyn_eq(other.inner.as_any())
    }
}

impl<P> Eq for SharedHandle<P> {}

impl<P> std::fmt::Debug for SharedHandle<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedHandle")
            .field("payload", &std::any::type_name::<P>())
            .finish()
    }
}

/// Marker: a [`SharedHandle`] carrying `GraphicalDisplayIdentity` (S3b.3 3a/3b).
#[derive(Debug)]
pub enum GraphicalDisplayIdentityPayload {}

/// Marker: an `Encoded` resolved font (`neomacs_display_protocol::font::
/// ResolvedFont`).
#[derive(Debug)]
pub enum ResolvedFontPayload {}

/// Marker: an `Encoded` `find-font`/`font-spec` match request.
#[derive(Debug)]
pub enum FontSpecRequestPayload {}

/// Marker: an `Encoded` `find-font`/`font-spec` match.
#[derive(Debug)]
pub enum FontSpecMatchPayload {}

/// Marker: an `Encoded` `font-info` entity metrics request.
#[derive(Debug)]
pub enum EntityMetricsRequestPayload {}

/// Marker: `Encoded` `font-info` entity metrics.
#[derive(Debug)]
pub enum EntityMetricsPayload {}

/// Marker: an `Encoded` character coverage request (one font).
#[derive(Debug)]
pub enum CoverageRequestPayload {}

/// Marker: an exact opened font's unshaped glyph metrics request.
#[derive(Debug)]
pub enum GlyphMetricsRequestPayload {}

/// Marker: an `Encoded` character font request (`font-at`,
/// `internal-char-font`, `face-font`).
#[derive(Debug)]
pub enum CharFontRequestPayload {}

/// Marker: an `Encoded` character font match.
#[derive(Debug)]
pub enum CharFontMatchPayload {}

/// Marker: an `Encoded` frame-font request (`set-frame-font`, a face's
/// `:font`, class 1b-iv).
#[derive(Debug)]
pub enum FrameFontRequestPayload {}

/// Marker: an `Encoded` resolved frame font.
#[derive(Debug)]
pub enum FrameFontMatchPayload {}

/// Marker: an `Encoded` opened font entity (`open-font`, class 1b-v).
#[derive(Debug)]
pub enum OpenedEntityPayload {}

/// Marker: an `Encoded` font listing request (`list-fonts`, class 1c).
#[derive(Debug)]
pub enum FontListRequestPayload {}

/// Marker: an `Encoded` font listing, unfiltered and untruncated.
#[derive(Debug)]
pub enum ListedFontsPayload {}

/// Marker: an `Encoded` image resolve/lookup request plus size limit (S3b.1 class 4).
#[derive(Debug)]
pub enum ImageResolveRequestPayload {}

/// Marker: an `Encoded` synchronous image resolution plus drained diagnostics (S3b.1 class 4).
#[derive(Debug)]
pub enum ImageSyncResolutionPayload {}

/// Marker: an `Encoded` nonblocking image catalog lookup result (S3b.1 class 4).
#[derive(Debug)]
pub enum ImageLookupPayload {}

/// Marker: an `Encoded` image cache/animation invalidation request (S3b.1 class 4).
#[derive(Debug)]
pub enum ImageInvalidationRequestPayload {}

/// Marker: an `Encoded` popup menu presentation request (S3b.1 class 5).
#[derive(Debug)]
pub enum PopupMenuRequestPayload {}

/// Marker: an `Encoded` tooltip presentation request (S3b.1 class 5).
#[derive(Debug)]
pub enum ShowTooltipRequestPayload {}

/// Marker: an `Encoded` `VisualConfig` snapshot (S3b.1 class 7b).
#[derive(Debug)]
pub enum VisualConfigPayload {}

/// Marker: an `Encoded` `ModifierPolicy` snapshot (S3b.1 class 7b).
#[derive(Debug)]
pub enum ModifierPolicyPayload {}

/// Marker: an `Encoded` `ShaderSurfaceCreateRequest` (S3b.1 class 7b).
#[derive(Debug)]
pub enum ShaderSurfaceCreatePayload {}
/// One GSUB/GPOS side of an OpenType capability: per script, langsyses
/// (`None` = default) with their feature tags.
pub type OtfSideRepr = Vec<(String, Vec<(Option<String>, Vec<String>)>)>;

/// A renderer-owned face feature (`GraphicalFaceAttribute`) as plain data;
/// an underline carries its GNU style code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphicalFaceAttributeRepr {
    Foreground,
    Background,
    DistantForeground,
    Stipple,
    Underline(u8),
    Overline,
    StrikeThrough,
    Box,
    InverseVideo,
    Extend,
}

/// A font's character coverage, as plain data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontCoverageRepr {
    Present,
    Absent,
    NeedsOpening,
}

/// One encoded glyph and its integer logical-pixel driver metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FontGlyphMetricsRepr {
    pub code: u32,
    pub width: i64,
    pub lbearing: i64,
    pub rbearing: i64,
    pub ascent: i64,
    pub descent: i64,
}

/// Font driver kind carried on the host-service hop.
///
/// Plain variants only. This module is compiled into the standalone
/// `host-service-transport` harness, which must not depend on `neovm-value`.
/// Converted exhaustively to/from `neovm_value::font_driver::FontDriverKind`
/// at the eval font-host boundary (`eval/font_host.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontDriverKindRepr {
    FtCr,
    FtCrHb,
    X,
    MacCt,
    Harfbuzz,
    Uniscribe,
    Gdi,
}

/// A font catalog query from a Green worker (S3b.1 class 1a): plain owned
/// data; the host answers from its font catalog and nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontHostRequest {
    /// `font-get-system-font` (monospace) / `font-get-system-normal-font`.
    SystemFont { monospace: bool },
    /// `font-family-list` for frame FRAME, whose `font_driver_list` is
    /// DRIVERS in list order.
    ListFontFamilies {
        frame: u64,
        drivers: Vec<FontDriverKindRepr>,
    },
    /// `clear-font-cache`'s host half.
    ClearFontCache,
    /// The pixel size the host opens SIZE at (`font-match-p` float sizes).
    OpeningPixelSize(FontOpeningSizeRepr),
    /// `find-font`/`font-spec` matching (class 1b).
    ResolveForSpec(Encoded<FontSpecRequestPayload>),
    /// `font-info` on an entity (class 1b-ii).
    EntityMetrics(Encoded<EntityMetricsRequestPayload>),
    /// The OpenType capability of font FILE, face INDEX.
    OtfCapability { file: String, index: u32 },
    /// Whether one font covers one character.
    Coverage(Encoded<CoverageRequestPayload>),
    /// `font-get-glyphs`: one batch on the exact opened font, without fallback.
    GlyphMetrics(Encoded<GlyphMetricsRequestPayload>),
    /// The font for one character of one face (class 1b-iii).
    ResolveForChar(Encoded<CharFontRequestPayload>),
    /// The font a frame or face font request opens (class 1b-iv).
    ResolveFrameFont(Encoded<FrameFontRequestPayload>),
    /// `open-font`'s point size as the frame's pixel operand (class 1b-v).
    PointPixels { points_bits: u64 },
    /// Whether the renderer supports every one of these face features
    /// (`display-supports-face-attributes-p`).
    SupportsFaceAttributes(Vec<GraphicalFaceAttributeRepr>),
    /// `list-fonts` / `x-list-fonts`: every matching entity, sorted by the
    /// request's PREFER; the caller filters and truncates (class 1c).
    ListFonts(Encoded<FontListRequestPayload>),
    /// `open-font`: open entity HANDLE at SIZE (class 1b-v).
    OpenEntity {
        frame: u64,
        handle: Option<u32>,
        size: FontOpeningSizeRepr,
        reported_size: Option<i64>,
    },
}

/// `FontOpeningSize` as plain data; scalars as `f64::to_bits`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontOpeningSizeRepr {
    /// A non-positive pixel size for the native driver to interpret.
    DriverChosen(i32),
    Pixels(u32),
    NamedDefault {
        frame_fontsize_bits: Option<u64>,
    },
    Points {
        size_bits: u64,
        dpi: Option<u32>,
    },
}

/// The host's answer to a [`FontHostRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontHostReply {
    SystemFont(Option<String>),
    /// Family names as Emacs bytes plus multibyteness.
    Families(Vec<(Vec<u8>, bool)>),
    Done,
    PixelSize(Option<u32>),
    /// The match for a `ResolveForSpec` request, if any.
    SpecMatch(Option<Encoded<FontSpecMatchPayload>>),
    /// The metrics for an `EntityMetrics` request, if any.
    EntityMetrics(Option<Encoded<EntityMetricsPayload>>),
    /// GSUB and GPOS, if the file has an OpenType capability.
    Otf(Option<(OtfSideRepr, OtfSideRepr)>),
    Coverage(FontCoverageRepr),
    /// A missing glyph is a nil entry, distinct from a present zero-width glyph.
    GlyphMetrics(Vec<Option<FontGlyphMetricsRepr>>),
    /// The match for a `ResolveForChar` request, if any.
    CharMatch(Option<Encoded<CharFontMatchPayload>>),
    /// The font for a `ResolveFrameFont` request, if any.
    FrameFont(Option<Encoded<FrameFontMatchPayload>>),
    /// The pixel operand for a `PointPixels` request, if the frame has one.
    PointPixels(Option<i64>),
    /// The answer to `SupportsFaceAttributes`.
    Supported(bool),
    /// The entities for a `ListFonts` request.
    Listed(Encoded<ListedFontsPayload>),
    /// What an `OpenEntity` request opened, if anything.
    OpenedEntity(Option<Encoded<OpenedEntityPayload>>),
    HostError(String),
}

/// Application-level hide/unhide/activate action (`ns-hide-emacs` /
/// `ns-hide-others`), mirrored as plain data for the host-service boundary.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NsHideActionRepr {
    Hide,
    Unhide,
    Activate,
    ActivateFront,
    HideOthers,
}

/// Kind of macOS native file panel (`ns-read-file-name`), mirrored as plain data.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NsFilePanelKindRepr {
    Save,
    OpenFile,
    OpenDirectory,
}

/// Plain-data request payload for `ns-read-file-name`.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NsFilePanelRequestRepr {
    pub kind: NsFilePanelKindRepr,
    pub prompt: Option<String>,
    pub directory: Option<String>,
    pub initial_name: Option<String>,
}

/// Kind of modeless macOS panel (`ns-popup-color-panel`, `ns-show-character-palette`),
/// mirrored as plain data.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NsPanelKindRepr {
    ColorPanel,
    CharacterPalette,
}

/// The font `x-select-font` shows first, mirrored as plain data.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NsFontRequestRepr {
    pub family: String,
    pub size_bits: u64,
    pub weight: neomacs_display_protocol::NsFontWeight,
    pub slant: neomacs_display_protocol::NsFontSlant,
    pub width: neomacs_display_protocol::NsFontWidth,
}

/// The font selected for `x-select-font`, mirrored as plain data.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NsFontChoiceRepr {
    pub family: Option<String>,
    pub size_bits: u64,
    pub bold: bool,
    pub italic: bool,
    pub condensed: bool,
    pub expanded: bool,
    pub weight_bits: Option<u32>,
    pub slant_bits: Option<u32>,
    pub width_bits: Option<u32>,
}

/// How insistently the Dock icon bounces, mirrored as plain data.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NsAttentionUrgencyRepr {
    Informational,
    Critical,
}

/// One change to the macOS Dock icon, mirrored as plain data.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NsDockRequestRepr {
    Badge(Option<String>),
    Attention(Option<NsAttentionUrgencyRepr>),
    /// The bits of the `f64` fraction, which keeps the request `Eq`.
    Progress(Option<u64>),
}

/// Result of `ns-perform-service`, mirrored as plain data.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NsServiceResultRepr {
    Unavailable,
    Text(String),
    NoText,
}

/// Result of `ns-do-applescript`, mirrored as plain data.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NsAppleScriptValueRepr {
    Nothing,
    Text(String),
    Number(i32),
    Other,
}

/// A platform resource or macOS AppKit query/action from a Green worker
/// (S3b.1 class 6): plain owned data; the host runs the single platform method
/// and nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformHostRequest {
    /// `x-get-resource` (`GuiResourceQuery`).
    GuiResource {
        name: String,
        class: String,
        inhibit_native: bool,
    },
    /// Enumerate platform logical system colors once per display connection open
    /// (Win32 `Control Panel\Colors` `"System*"` entries, GNU `src/w32fns.c:883-927`).
    PlatformLogicalColors,
    /// Enumerate macOS `NSColorList` entries (`[NSColorList availableColorLists]`,
    /// GNU `src/nsterm.m:2280-2294`) once per Cocoa connection open.
    NsColorListEntries,
    /// Query the live OS pointer position in Emacs display coordinates relative
    /// to `frame_id`'s display/screen (`(0, 0)` at top-left), matching GNU
    /// `ns-mouse-absolute-pixel-position` (`src/nsfns.m:3726-3743`).
    MouseAbsolutePixelPosition { frame_id: u64 },
    /// Warp the live OS pointer to Emacs display coordinates `(x, y)` relative
    /// to `frame_id`'s display/screen, matching GNU
    /// `ns-set-mouse-absolute-pixel-position` (`src/nsfns.m:3684-3724`).
    SetMouseAbsolutePixelPosition { frame_id: u64, x: i64, y: i64 },
    /// `ns-get-resource` (macOS defaults database read).
    #[cfg(target_os = "macos")]
    NsGetResource { name: String },
    /// `ns-set-resource` (macOS defaults database write/remove).
    #[cfg(target_os = "macos")]
    NsSetResource { name: String, value: Option<String> },
    /// `ns-hide-others` / `ns-hide-emacs`.
    #[cfg(target_os = "macos")]
    NsHideApplication(NsHideActionRepr),
    /// `ns-read-file-name`.
    #[cfg(target_os = "macos")]
    NsReadFileName(NsFilePanelRequestRepr),
    /// `ns-popup-color-panel` / `ns-show-character-palette`.
    #[cfg(target_os = "macos")]
    NsShowPanel(NsPanelKindRepr),
    /// `x-server-version` AppKit release number (`NSAppKitVersionNumber`, GNU `src/nsfns.m:1970-1982`).
    #[cfg(target_os = "macos")]
    NsAppKitVersion,
    /// `x-select-font`.
    #[cfg(target_os = "macos")]
    NsSelectFont(NsFontRequestRepr),
    /// `ns-badge` / `ns-request-user-attention` / `ns-progress-indicator`.
    #[cfg(target_os = "macos")]
    NsDock(NsDockRequestRepr),
    /// `ns-do-applescript`.
    #[cfg(target_os = "macos")]
    NsRunAppleScript { source: String },
    /// `ns-perform-service`.
    #[cfg(target_os = "macos")]
    NsPerformService {
        service: String,
        text: Option<String>,
    },
    /// Top-level frames in stacking order (`frame-list-z-order`,
    /// `ns-frame-list-z-order`, `x-frame-list-z-order`, `w32-frame-list-z-order`).
    FrameStackingOrder,
    /// Move `frame`'s window directly above or below `sibling`'s
    /// (`frame-restack`, `ns-frame-restack`, `x-frame-restack`,
    /// `w32-frame-restack`).
    RestackFrame {
        frame: u64,
        sibling: u64,
        above: bool,
    },
    /// Move `frame`'s window in front of the others (`raise-frame`) and, with
    /// `focus`, give it the keyboard.
    RaiseFrame { frame: u64, focus: bool },
    /// Move `frame`'s window behind the others (`lower-frame`).
    LowerFrame { frame: u64 },
}

/// One macOS `NSColorList` row carried on the host-service hop.
///
/// Plain fields only. This module is compiled into the standalone
/// `host-service-transport` harness, which must not depend on display crates.
/// `neomacs_display_protocol::NsColorEntry` is converted at the eval
/// platform-host boundary (`eval/platform_host.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NsColorListEntry {
    pub name: String,
    pub xw_rgb16: (u16, u16, u16),
    pub defined_rgb16: (u16, u16, u16),
}

/// The host's answer to a [`PlatformHostRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformHostReply {
    /// Resource value for `x-get-resource` or `ns-get-resource`.
    Resource(Option<String>),
    /// Platform logical color entries `(name, (r, g, b))` for `x-open-connection`.
    LogicalColors(Vec<(String, (u8, u8, u8))>),
    /// macOS `NSColorList` entries for Cocoa `x-open-connection`.
    NsColorListEntries(Vec<NsColorListEntry>),
    /// Live OS pointer position in Emacs display coordinates, or `None` when
    /// the host does not provide a live OS pointer query.
    AbsolutePointerPosition(Option<(i64, i64)>),
    /// Whether the host performed a native cursor warp.
    AbsolutePointerWarped(bool),
    /// Selected path (or `None` on cancel) for `ns-read-file-name`.
    #[cfg(target_os = "macos")]
    FileName(Option<String>),
    /// The host command completed.
    Done,
    /// The host refused; the caller signals `(error MESSAGE)` exactly as the
    /// direct body does.
    HostError(String),
    /// Result of `x-select-font`.
    #[cfg(target_os = "macos")]
    SelectedFont(Option<NsFontChoiceRepr>),
    /// macOS AppKit release number (`NSAppKitVersionNumber`), or `None` when
    /// no Cocoa display host is attached.
    #[cfg(target_os = "macos")]
    AppKitVersion(Option<i64>),
    /// Result of `ns-do-applescript`.
    #[cfg(target_os = "macos")]
    AppleScript(NsAppleScriptValueRepr),
    /// Result of `ns-perform-service`.
    #[cfg(target_os = "macos")]
    Service(NsServiceResultRepr),
    /// Top-level frame ids, topmost first, or `None` when the active platform
    /// backend does not expose global top-level Z-order (e.g. Wayland).
    FrameStackingOrder(Option<Vec<u64>>),
}

/// An image host query or cache invalidation from a Green worker (S3b.1 class 4):
/// plain owned data; the host answers from its `DisplayHost` / `ImageCatalog`
/// and nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageHostRequest {
    /// Synchronous image resolve (`image-size`, `image-mask-p`, `image-metadata`,
    /// `neomacs-image-extent`) plus atomic drain of pending image diagnostics.
    ResolveSync(Encoded<ImageResolveRequestPayload>),
    /// Nonblocking image catalog lookup (`image_element_extent` in `xdisp`).
    LookupCatalog(Encoded<ImageResolveRequestPayload>),
    /// Side-effect-free cache residency check (`search_image_cache`) so callers
    /// skip GNU `ENCODE_FILE` coding hooks on resident/pending/failed entries.
    HasCachedEntry(Encoded<ImageResolveRequestPayload>),
    /// Atomic image cache and/or animation-cache invalidation (`image-flush`,
    /// `clear-image-cache`).
    InvalidateCache(Encoded<ImageInvalidationRequestPayload>),
    /// Resident image cache bytes (`image-cache-size`).
    CacheSizeBytes,
}

/// The host's answer to an [`ImageHostRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageHostReply {
    /// Result of `ResolveSync`: the resolution plus any diagnostics drained from
    /// the image catalog immediately after `resolve_image_sync`.
    ResolvedSync(Encoded<ImageSyncResolutionPayload>),
    /// Result of `LookupCatalog`: `None` when the display host has no image
    /// catalog, or `Some(lookup)` when it answered.
    CatalogLookup(Option<Encoded<ImageLookupPayload>>),
    /// Result of `HasCachedEntry`: whether the catalog already holds a
    /// non-evicted entry for the request.
    HasCachedEntry(bool),
    /// Result of `InvalidateCache`: whether the display host had an image
    /// catalog and whether any cache entry changed.
    Invalidated { has_catalog: bool, changed: bool },
    /// Result of `CacheSizeBytes`.
    CacheSizeBytes(i64),
    /// Host-side refusal or wire-codec error; mapped on the requesting owner to
    /// `(error MESSAGE)`.
    HostError(String),
}

/// A popup, dialog, or tooltip host call from a Green worker (S3b.1 class 5):
/// plain owned data; the host runs its non-blocking popup/tooltip method and
/// nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopupHostRequest {
    /// `popup_menu_visible_rows`: viewport row cap for popup at `(x, y)`.
    PopupMenuVisibleRows {
        x_bits: u32,
        y_bits: u32,
        entry_count: usize,
    },
    /// `owns_native_menu_tooltips`: whether the host renders native menu tooltips.
    OwnsNativeMenuTooltips,
    /// `show_popup_menu`: present or update a native popup menu / dialog.
    ShowPopupMenu(Encoded<PopupMenuRequestPayload>),
    /// `hide_popup_menu`: dismiss a native popup menu / dialog revision.
    HidePopupMenu { session: u64, revision: u64 },
    /// `show_tooltip`: present a tooltip on frame `frame`.
    ShowTooltip {
        frame: u64,
        request: Encoded<ShowTooltipRequestPayload>,
    },
    /// `hide_tooltip`: dismiss any active tooltip.
    HideTooltip,
    /// `tooltip_generation`: current native tooltip invalidation generation.
    TooltipGeneration,
}

/// The host's answer to a [`PopupHostRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopupHostReply {
    VisibleRows(Option<usize>),
    OwnsNativeMenuTooltips(bool),
    Done,
    Hidden(bool),
    TooltipGeneration(Option<u64>),
    HostError(String),
}

/// Navigation target for `xwidget-webkit-goto-history`.
///
/// Offset 0 is represented as [`Self::Reload`]; non-zero offsets use
/// [`std::num::NonZeroI32`] so `Relative(0)` is unrepresentable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebkitHistoryNav {
    Reload,
    Relative(std::num::NonZeroI32),
}

/// Finite additive zoom delta for `xwidget-webkit-zoom`.
///
/// Non-finite (`NaN`/`inf`) values are unrepresentable; `-0.0` normalizes to
/// `+0.0` so `Eq` over bit representation is sound.
#[derive(Debug, Clone, Copy)]
pub struct XwidgetZoomDelta(f64);

impl XwidgetZoomDelta {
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

impl PartialEq for XwidgetZoomDelta {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for XwidgetZoomDelta {}

/// Incremental-search command for `xwidget-webkit-search` and siblings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XwidgetFindAction {
    Search {
        query: String,
        case_insensitive: bool,
        backwards: bool,
        wrap_around: bool,
    },
    Next,
    Previous,
    Finish,
}

/// Decoded synthetic keyboard event for `xwidget-perform-lispy-event`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XwidgetSyntheticKey {
    pub key_value: u32,
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub meta: bool,
    pub super_key: bool,
}

/// A webkit xwidget lifecycle or interaction host call from a Green worker
/// (S3b.1 xwidget routing): plain owned data; the host runs the single
/// xwidget method and nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XwidgetHostRequest {
    CreateWebkit {
        id: u32,
        width: u32,
        height: u32,
    },
    DestroyWebkit {
        id: u32,
    },
    ResizeWebkit {
        id: u32,
        width: u32,
        height: u32,
    },
    LoadWebkitUri {
        id: u32,
        uri: Vec<u8>,
        uri_multibyte: bool,
    },
    LoadWebkitHtml {
        id: u32,
        html: Vec<u8>,
        html_multibyte: bool,
        base_uri: Vec<u8>,
        base_uri_multibyte: bool,
    },
    GotoWebkitHistory {
        id: u32,
        nav: WebkitHistoryNav,
    },
    ZoomWebkit {
        id: u32,
        delta: XwidgetZoomDelta,
    },
    StopWebkitLoading {
        id: u32,
    },
    FindWebkit {
        id: u32,
        action: XwidgetFindAction,
    },
    SetWebkitCookieStorageFile {
        id: u32,
        file: Vec<u8>,
        file_multibyte: bool,
    },
    PerformLispyEvent {
        id: u32,
        key: XwidgetSyntheticKey,
    },
    ExecuteWebkitScript {
        id: u32,
        request: u64,
        script: Vec<u8>,
        script_multibyte: bool,
    },
}

impl XwidgetHostRequest {
    /// GNU `Fkill_xwidget` runs `block_input (); kill_xwidget (xw); unblock_input ();`
    /// with no `QUIT` (`src/xwidget.c:3714-3731`). Deferring cancellation ensures
    /// the native webview release runs once instead of leaking on a concurrent
    /// quit or `thread-signal`.
    pub fn defers_cancellation(&self) -> bool {
        matches!(self, Self::DestroyWebkit { .. })
    }
}

/// The host's answer to an [`XwidgetHostRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XwidgetHostReply {
    Done,
    HostError(String),
}

mod sealed_native_main_job {
    pub trait Sealed {}
}

/// Sealed marker trait for closed native-only main-Context jobs
/// (`#21549` Condition 4, `PVM-ARCHITECTURE` r7 §4.1(3)).
///
/// Compile-time enforcement: only the closed enum [`NativeMainJob`] implements
/// this trait, so no external module or crate can add an open job or closure,
/// and production execution funnels through the private
/// `perform_native_main_job` seam.
///
/// Runtime audit boundary: [`NativeMainJob::OpenTty`] delegates via
/// `lifecycle::open_tty_main_job` (`&mut Context`) to `neovm-display`'s
/// `open_tty_main_job_on_main`, which also runs a deferred
/// `Box<dyn FnOnce(&mut Context)>` batch-redisplay installer. Because `&mut Context`
/// crosses that crate hook, the zero-Lisp / zero-Lisp-mutex invariant for
/// `OpenTty` is enforced by `run_within_main_job_guard`'s runtime no-Lisp
/// assertion (`forbid_lisp = true`, asserting zero `eval_sub`/`apply` entry)
/// and code audit rather than purely by Rust's type system.
pub trait ClosedNativeMainJob: sealed_native_main_job::Sealed + Send + 'static {}

/// Closed enum of production native-only main-Context jobs (`#21549` Condition 4).
///
/// Every variant carries plain `Send` data only (no Lisp `Value`, no closure,
/// no escape hatch) and executes under `run_within_main_job_guard`'s no-Lisp
/// guard so a parallel requester holding any Lisp mutex `M` cannot deadlock
/// against main.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeMainJob {
    /// S3b.3 case 3c: open a new TTY terminal host on main with its restored
    /// Context, allocate a fresh monotonic terminal ID, install the terminal
    /// into the World-carried terminal manager, and run any deferred batch
    /// redisplay installer.
    OpenTty {
        frame_id: u64,
        device: String,
        terminal_type: String,
    },
}

impl sealed_native_main_job::Sealed for NativeMainJob {}
impl ClosedNativeMainJob for NativeMainJob {}

/// Closed main-Context job request (S3b.3 + Step 11 P4).
///
/// Unlike a host hop (served before owner restoration with only
/// `&mut dyn DisplayHost`), a `MainJobRequest` runs on main AFTER main restores
/// its owner (`&mut Context`) at its next restorable park turn. Every
/// production variant lowers exclusively to [`NativeMainJob`] (`ClosedNativeMainJob`,
/// `#21549` Condition 4) with plain `Send` data only and one fixed native
/// main-side executor function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MainJobRequest {
    /// S3b.3 case 3c: open a new TTY terminal host on main.
    OpenTty {
        frame_id: u64,
        device: String,
        terminal_type: String,
    },
    /// Test-only job for S3b.3 / Step 11 P4 mechanism rows; never compiled into
    /// production binaries.
    #[cfg(any(test, feature = "test-support"))]
    TestProbe(MainJobTestProbe),
}

impl MainJobRequest {
    /// True when this request is a production [`NativeMainJob`] variant
    /// (executed under `run_within_main_job_guard`'s `forbid_lisp = true`
    /// runtime guard).
    pub const fn is_production_native(&self) -> bool {
        match self {
            Self::OpenTty { .. } => true,
            #[cfg(any(test, feature = "test-support"))]
            Self::TestProbe(_) => false,
        }
    }

    /// Unconditional production lowering for non-probe `MainJobRequest`
    /// variants. Compiled and exercised in both production and test builds
    /// (`into_native_job` and `into_native_or_probe` both delegate here).
    pub fn try_into_native_job(self) -> Result<NativeMainJob, Self> {
        match self {
            Self::OpenTty {
                frame_id,
                device,
                terminal_type,
            } => Ok(NativeMainJob::OpenTty {
                frame_id,
                device,
                terminal_type,
            }),
            #[cfg(any(test, feature = "test-support"))]
            probe @ Self::TestProbe(_) => Err(probe),
        }
    }

    /// Lower a production `MainJobRequest` into its closed [`NativeMainJob`].
    #[cfg(not(any(test, feature = "test-support")))]
    pub fn into_native_job(self) -> NativeMainJob {
        let Ok(job) = self.try_into_native_job() else {
            unreachable!("production MainJobRequest has only NativeMainJob variants");
        };
        job
    }

    /// Lower a `MainJobRequest` into its closed [`NativeMainJob`] or a
    /// test-only [`MainJobTestProbe`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn into_native_or_probe(self) -> Result<NativeMainJob, MainJobTestProbe> {
        match self.try_into_native_job() {
            Ok(job) => Ok(job),
            Err(Self::TestProbe(probe)) => Err(probe),
            Err(Self::OpenTty { .. }) => {
                unreachable!("try_into_native_job lowers every production variant")
            }
        }
    }
}

/// Outcome of [`MainJobRequest::OpenTty`] on main's restored Context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenTtyMainJobOutcome {
    /// Opened and installed a new TTY host on `terminal_id` (allocated
    /// monotonically on main inside the job, matching GNU `create_terminal`).
    ///
    /// Carries `erase_char` back so the requesting thread publishes
    /// `tty-erase-char` in its own dynamic binding environment (F9: never
    /// mutates main's active `let` bindings while serving a worker's job).
    Opened {
        terminal_id: u64,
        columns: u32,
        rows: u32,
        erase_char: u8,
    },
    /// Main's terminal manager already had an active termcap terminal for
    /// `device` (GNU `get_named_terminal`); caller should discard its unused
    /// draft frame and create a frame on `terminal_id` instead.
    ExistingTerminal { terminal_id: u64 },
}

/// Opaque test-only wrapper around a crate-private [`HostRequestKey`] so
/// [`MainJobTestProbe`] does not leak `HostRequestKey` into the public surface.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeForeignKey(HostRequestKey);

#[cfg(any(test, feature = "test-support"))]
impl ProbeForeignKey {
    #[cfg(test)]
    pub(crate) const fn new(key: HostRequestKey) -> Self {
        Self(key)
    }

    pub(crate) const fn into_key(self) -> HostRequestKey {
        self.0
    }
}

/// Test-only probe requests for S3b.3 Step 1 mechanism verification.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MainJobTestProbe {
    /// Set a Lisp flag on main's restored Context and return its tag.
    SetFlag { tag: u64 },
    /// Append a tag string to main's `neovm--main-job-order` Lisp list.
    RecordOrder { tag: String },
    /// Allocate a fresh heap Lisp value on main's Context, register it in the
    /// World host-call root slot keyed by this job, and return its handle.
    AllocateRootedValue { payload: String },
    /// Probe `inhibit-quit` binding and confirm `maybe_quit()` does not
    /// consume main's pending `quit-flag` inside a `MainJob` body (N2).
    ProbeInhibitQuit,
    /// Attempt to park via both `green_yield` and `park_world_seat_with_roots`
    /// inside a `MainJob` body and report whether both were refused (N6).
    ProbeParkRefusal,
    /// Run `gc_collect_exact_flow()` AND an allocation loop past `gc-cons-threshold`
    /// inside a `MainJob` body (F1 — verifies GC works with an open parallel era).
    ProbeEraGc,
    /// Exercise `ActiveWorldSeat::from_active_green_seat` -> `try_switch_out` ->
    /// `try_exit` AND `ParkedWorldSeat::park_seated` inside a `MainJob` body
    /// under an open parallel era (D8 — verifies every seat-switch refusal arm
    /// returns `WorldSeatRefusal::MainJobActive` without aborting).
    ProbeWorldSeatRefusals,
    /// Attempt `Context::register_main_job_result` against another owner's live
    /// `Published` host record key while this `MainJob` is active (F7).
    ProbeForeignKeyRegistration { foreign_key: ProbeForeignKey },
    /// Pin main's `ReturnMainJob` re-park (`finish_retained_parked_roots`) so
    /// `green_park_impl` hits `abort_main_job_repark!` cleanly (F6 / N1).
    FailRepark,
    /// While executing on main (`ServicePhase::Serving`), call
    /// `(thread-signal neovm--f8-target 'error '("during-serving"))` and then
    /// complete normally with `FlagSet` (F8 in-flight `Serving` contract).
    SignalTargetDuringServing { tag: u64 },
}

/// Closed reply to a [`MainJobRequest`] (S3b.3).
#[derive(Debug, PartialEq, Eq)]
pub enum MainJobReply {
    OpenTty(Result<OpenTtyMainJobOutcome, String>),
    #[cfg(any(test, feature = "test-support"))]
    TestProbe(MainJobTestReply),
}

/// Test-only probe replies for S3b.3 Step 1 mechanism verification.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, PartialEq, Eq)]
pub enum MainJobTestReply {
    FlagSet {
        tag: u64,
        on_main_thread: bool,
    },
    OrderRecorded,
    RootedValue {
        result: RootedMainJobResult,
    },
    InhibitQuitProbed {
        inhibit_quit_t: bool,
        maybe_quit_ok: bool,
        quit_flag_still_t: bool,
    },
    ParkRefusalProbed {
        green_park_refused: bool,
        world_seat_park_refused: bool,
    },
    EraGcProbed {
        exact_gc_ok: bool,
        alloc_loop_ok: bool,
        gcs_done_before: i64,
        gcs_done_after: i64,
    },
    WorldSeatRefusalsProbed {
        try_switch_out_refused: bool,
        try_exit_refused: bool,
        park_seated_refused: bool,
        park_roots_refused: bool,
        green_park_refused: bool,
    },
    ForeignKeyRegistrationProbed {
        foreign_refused: bool,
    },
    ReparkPinned,
}

/// Small closed native-owned vocabulary, without a generic Send escape hatch.
///
/// Method-specific units and validation belong to the later owned adapters;
/// these envelopes make no claim that arbitrary bytes implement a host method.
#[derive(Debug, PartialEq, Eq)]
pub enum OwnedNativeData {
    None,
    Text(String),
    Bytes(Vec<u8>),
    Truth(NativeTruth),
    /// A selection request, already converted by the calling Lisp thread.
    SelectionRequest(SelectionRequest),
    /// A selection reply, converted back by the requesting Lisp thread.
    SelectionReply(SelectionHostReply),
    /// A host-affine frontend event's host half (S3b.1 class 8).
    DisplayEventRequest(DisplayEventRequest),
    /// Its reply.
    DisplayEventReply(DisplayEventReply),
    /// A frame native-window change (S3b.1 class 2).
    FrameHostRequest(FrameHostRequest),
    /// Its reply.
    FrameHostReply(FrameHostReply),
    /// A font catalog query (S3b.1 class 1).
    FontHostRequest(FontHostRequest),
    /// Its reply.
    FontHostReply(FontHostReply),
    /// A platform resource or macOS AppKit query/action (S3b.1 class 6).
    PlatformHostRequest(PlatformHostRequest),
    /// Its reply.
    PlatformHostReply(PlatformHostReply),
    /// An image host query or cache invalidation (S3b.1 class 4).
    ImageHostRequest(ImageHostRequest),
    /// Its reply.
    ImageHostReply(ImageHostReply),
    /// A popup, dialog, or tooltip host call (S3b.1 class 5).
    PopupHostRequest(PopupHostRequest),
    /// Its reply.
    PopupHostReply(PopupHostReply),
    /// A webkit xwidget lifecycle or interaction host call (S3b.1 xwidget follow-up).
    XwidgetHostRequest(XwidgetHostRequest),
    /// Its reply.
    XwidgetHostReply(XwidgetHostReply),
    /// A main-Context job request (S3b.3).
    MainJobRequest(MainJobRequest),
    /// Its reply.
    MainJobReply(MainJobReply),
}

impl OwnedNativeData {
    /// Whether this request is uncancellable for live-owner Lisp cancellations
    /// (`CancelReason::TargetQuit` and `CancelReason::TargetSignal`): a quit or
    /// `thread-signal` that arrives before it is served does not suppress it;
    /// the native / main-Context work runs exactly once, settles
    /// `CompletedAfterCancellation { outcome, cancellation }`, and the
    /// requester delivers the quit or signal afterward.
    ///
    /// GNU runs these native releases with no `QUIT` and under the global lock
    /// (`delete_frame`'s native release and focus-redirect sync in `frame.c`;
    /// `kill-xwidget`'s native release in `xwidget.c`). Every `MainJobRequest`
    /// (S3b.3 §2.4) also defers cancellation so neither a half-opened tty nor a
    /// half-initialized terminal is ever left behind.
    pub fn defers_cancellation(&self) -> bool {
        matches!(self, Self::FrameHostRequest(request) if request.defers_cancellation())
            || matches!(self, Self::XwidgetHostRequest(request) if request.defers_cancellation())
            || matches!(self, Self::MainJobRequest(_))
    }

    /// Whether this payload is a main-Context job (S3b.3) that must run on
    /// main AFTER owner restoration rather than inside a native ServiceTurn.
    pub fn is_main_job(&self) -> bool {
        matches!(self, Self::MainJobRequest(_))
    }
}

/// A native truth result has explicit meaning at the owned boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeTruth {
    False,
    True,
}

/// One absolute deadline survives every service/owner transport hop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadDeadline {
    Immediate,
    At(Instant),
    Unbounded,
}

/// Only the declared family plans implement this request/reply association.
pub trait HostPlan<'session>: sealed::Plan + Send + 'session {
    type Reply: HostReply<'session>;
}

/// Only closed reply families can inhabit reply ports and terminal results.
pub trait HostReply<'session>: sealed::Reply + Send + 'session {}

macro_rules! families {
    ($(($family:ident, $plan:ident, $reply:ident, $input:ident, $output:ident)),+ $(,)?) => {
        /// Closed record vocabulary shared with the root-retaining owner.
        mod record_kind {
            #[derive(Debug, Clone, Copy, PartialEq, Eq)]
            pub enum RecordKind {
                $($input, $output,)+ Condition, ThreadSignal,
                RedisplayStepArguments, RedisplayStepResult,
                DisplayQueryStepArguments, DisplayQueryStepResult,
                FontStepArguments, FontStepResult,
                SelectionStepArguments, SelectionStepResult,
                CallbackStepArguments, CallbackStepResult,
                RestoreStepArguments, RestoreStepResult,
                OwnerExecutionFrame, OwnerRestoreFrame,
                OwnerSignalFlow, OwnerThrowFlow, OwnerBlockedFlow, OwnerShutdownFlow,
                MainJobResult,
            }
        }
        pub(crate) use record_kind::RecordKind;
        $(
            #[doc = "Registered owner-prepared argument record kind."]
            pub enum $input {}
            impl sealed::Record for $input { const KIND: RecordKind = RecordKind::$input; }
            impl RegisteredRecord for $input {}

            #[doc = "Registered owner-completed result record kind."]
            pub enum $output {}
            impl sealed::Record for $output { const KIND: RecordKind = RecordKind::$output; }
            impl RegisteredRecord for $output {}

            #[doc = "Dormant family envelope, not an implementation of its host methods."]
            pub struct $plan<'session> {
                native: OwnedNativeData,
                record: RegisteredRootRef<'session, $input>,
            }

            impl<'session> $plan<'session> {
                pub fn native(&self) -> &OwnedNativeData { &self.native }
                pub fn record(&self) -> &RegisteredRootRef<'session, $input> { &self.record }
                // Constructed by #[path]-included contract/transport harnesses and unit tests.
                #[allow(dead_code)]
                pub(crate) fn from_registered(native: OwnedNativeData, record: RegisteredRootRef<'session, $input>) -> Self { Self { native, record } }
                #[doc(hidden)]
                pub fn submit(self) -> Submitted<'session, Self> {
                    let binding = self.record.binding;
                    Submitted { plan: self, port: ReplyPort { binding, _reply: PhantomData, _session: PhantomData } }
                }
            }

            impl sealed::Plan for $plan<'_> {}
            impl<'session> HostPlan<'session> for $plan<'session> {
                type Reply = $reply<'session>;
            }

            #[doc = "Owned native reply plus an opaque registered owner-result reference."]
            pub struct $reply<'session> {
                native: OwnedNativeData,
                record: RegisteredRootRef<'session, $output>,
            }

            impl<'session> $reply<'session> {
                pub fn native(&self) -> &OwnedNativeData { &self.native }
                pub fn record(&self) -> &RegisteredRootRef<'session, $output> { &self.record }
                // Constructed by #[path]-included contract/transport harnesses and unit tests.
                #[allow(dead_code)]
                pub(crate) fn from_registered(native: OwnedNativeData, record: RegisteredRootRef<'session, $output>) -> Self { Self { native, record } }
            }

            impl sealed::Reply for $reply<'_> {
                fn identity(&self) -> RequestIdentity { self.record.binding }
            }
            impl<'session> HostReply<'session> for $reply<'session> {}
        )+

        /// Closed effect-family vocabulary; individual native adapters are not activated.
        pub enum HostRequest<'session> {
            $($family(Submitted<'session, $plan<'session>>),)+
        }

        /// The response family is determined by the matching sealed request plan.
        pub enum HostResponse<'session> {
            $($family(TerminalResponse<'session, $reply<'session>>),)+
        }
    };
}

families!(
    (
        Message,
        MessagePlan,
        MessageReply,
        MessageArguments,
        MessageResult
    ),
    (
        Redisplay,
        RedisplayPlan,
        RedisplayReply,
        RedisplayArguments,
        RedisplayResult
    ),
    (
        GuiFrame,
        GuiFramePlan,
        GuiFrameReply,
        GuiFrameArguments,
        GuiFrameResult
    ),
    (
        DisplayQuery,
        DisplayQueryPlan,
        DisplayQueryReply,
        DisplayQueryArguments,
        DisplayQueryResult
    ),
    (Font, FontPlan, FontReply, FontArguments, FontResult),
    (Image, ImagePlan, ImageReply, ImageArguments, ImageResult),
    (
        Selection,
        SelectionPlan,
        SelectionReply,
        SelectionArguments,
        SelectionResult
    ),
    (Input, InputPlan, InputReply, InputArguments, InputResult),
    (
        Terminal,
        TerminalPlan,
        TerminalReply,
        TerminalArguments,
        TerminalResult
    ),
    (
        NativeResource,
        NativeResourcePlan,
        NativeResourceReply,
        NativeResourceArguments,
        NativeResourceResult
    ),
    (Menu, MenuPlan, MenuReply, MenuArguments, MenuResult),
    (Video, VideoPlan, VideoReply, VideoArguments, VideoResult),
    (
        WebKit,
        WebKitPlan,
        WebKitReply,
        WebKitArguments,
        WebKitResult
    ),
    (
        Shader,
        ShaderPlan,
        ShaderReply,
        ShaderArguments,
        ShaderResult
    ),
    (
        VisualConfig,
        VisualConfigPlan,
        VisualConfigReply,
        VisualConfigArguments,
        VisualConfigResult
    ),
    (
        Callback,
        CallbackPlan,
        CallbackReply,
        CallbackArguments,
        CallbackResult
    ),
);

// Intermediate records belong to the existing parent request. They neither
// create a terminal callback RPC nor grant native code heap access.
macro_rules! owner_step_records {
    ($(($record:ident, $kind:ident)),+ $(,)?) => {$ (
        #[doc = "Sealed registered owner-continuation payload; no public root mint."]
        pub enum $record {}
        impl sealed::Record for $record {
            const KIND: RecordKind = RecordKind::$kind;
        }
        impl RegisteredRecord for $record {}
    )+};
}

owner_step_records!(
    (RedisplayStepArguments, RedisplayStepArguments),
    (RedisplayStepResult, RedisplayStepResult),
    (DisplayQueryStepArguments, DisplayQueryStepArguments),
    (DisplayQueryStepResult, DisplayQueryStepResult),
    (FontStepArguments, FontStepArguments),
    (FontStepResult, FontStepResult),
    (SelectionStepArguments, SelectionStepArguments),
    (SelectionStepResult, SelectionStepResult),
    (CallbackStepArguments, CallbackStepArguments),
    (CallbackStepResult, CallbackStepResult),
    (RestoreStepArguments, RestoreStepArguments),
    (RestoreStepResult, RestoreStepResult),
    (OwnerExecutionFrameRecord, OwnerExecutionFrame),
    (OwnerRestoreFrameRecord, OwnerRestoreFrame),
    (OwnerSignalFlowRecord, OwnerSignalFlow),
    (OwnerThrowFlowRecord, OwnerThrowFlow),
    (OwnerBlockedFlowRecord, OwnerBlockedFlow),
    (OwnerShutdownFlowRecord, OwnerShutdownFlow),
);

/// Error payload identity; the symbol/data remain in the registered control record.
pub enum ConditionRecord {}
impl sealed::Record for ConditionRecord {
    const KIND: RecordKind = RecordKind::Condition;
}
impl RegisteredRecord for ConditionRecord {}

/// Target-local thread signal identity, not a cross-thread Flow or raw Value.
pub enum ThreadSignalRecord {}
impl sealed::Record for ThreadSignalRecord {
    const KIND: RecordKind = RecordKind::ThreadSignal;
}
impl RegisteredRecord for ThreadSignalRecord {}

/// Result value(s) allocated on main's restored Context for a MainJob (S3b.3).
pub enum MainJobResultRecord {}
impl sealed::Record for MainJobResultRecord {
    const KIND: RecordKind = RecordKind::MainJobResult;
}
impl RegisteredRecord for MainJobResultRecord {}

pub struct RootedCondition<'session>(RegisteredRootRef<'session, ConditionRecord>);
pub struct RootedThreadSignal<'session>(RegisteredRootRef<'session, ThreadSignalRecord>);

/// World-rooted handle for a Value result produced by a main-Context job.
/// Carries metadata only (`Send`, `!Copy`, `!Clone`); only `HostRegistry`
/// can mint it and only the restored requesting owner can read it before
/// acknowledging and retiring the slot.
pub struct RootedMainJobResult(RegisteredRootRef<'static, MainJobResultRecord>);

impl std::fmt::Debug for RootedMainJobResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RootedMainJobResult")
            .field("session", &self.0.session())
            .field("request", &self.0.request())
            .field("record", &self.0.record())
            .finish()
    }
}

impl PartialEq for RootedMainJobResult {
    fn eq(&self, other: &Self) -> bool {
        self.0.binding == other.0.binding && self.0.record == other.0.record
    }
}

impl Eq for RootedMainJobResult {}

impl RootedMainJobResult {
    pub(crate) fn from_registered(record: RegisteredRootRef<'static, MainJobResultRecord>) -> Self {
        Self(record)
    }

    pub fn record(&self) -> &RegisteredRootRef<'static, MainJobResultRecord> {
        &self.0
    }
}

impl<'session> RootedCondition<'session> {
    // Constructed by #[path]-included contract/transport harnesses and unit tests.
    #[allow(dead_code)]
    pub(crate) fn from_registered(record: RegisteredRootRef<'session, ConditionRecord>) -> Self {
        Self(record)
    }
    pub fn record(&self) -> &RegisteredRootRef<'session, ConditionRecord> {
        &self.0
    }
}

impl<'session> RootedThreadSignal<'session> {
    // Constructed by #[path]-included contract/transport harnesses and unit tests.
    #[allow(dead_code)]
    pub(crate) fn from_registered(record: RegisteredRootRef<'session, ThreadSignalRecord>) -> Self {
        Self(record)
    }
    pub fn record(&self) -> &RegisteredRootRef<'session, ThreadSignalRecord> {
        &self.0
    }
}

/// Recoverable closure is distinct from process shutdown and native effect rollback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostClosure {
    Closed,
    Replaced,
}

pub enum HostResult<'session, R: HostReply<'session>> {
    Returned(R),
    LispError(RootedCondition<'session>),
    Interrupted(RootedThreadSignal<'session>),
    Closed(HostClosure),
}

impl<'session, R: HostReply<'session>> HostResult<'session, R> {
    #[doc(hidden)]
    pub fn binding(&self) -> Option<RequestIdentity> {
        match self {
            Self::Returned(reply) => Some(sealed::Reply::identity(reply)),
            Self::LispError(error) => Some(error.0.binding),
            Self::Interrupted(signal) => Some(signal.0.binding),
            Self::Closed(_) => None,
        }
    }
}

/// A published envelope cannot be constructed from arbitrary IDs or payloads.
pub struct Submitted<'session, P: HostPlan<'session>> {
    plan: P,
    port: ReplyPort<'session, P::Reply>,
}

impl<'session, P: HostPlan<'session>> Submitted<'session, P> {
    pub fn into_parts(self) -> (P, ReplyPort<'session, P::Reply>) {
        (self.plan, self.port)
    }
}

/// Linear terminal-reply authority, privately bound to one session/request.
///
/// No channel or Drop-side action is hidden here. Terminal settlement is not
/// owner acknowledgement, so consuming this port cannot retire root records.
#[must_use = "a reply authority must be settled by its service/lifecycle owner"]
pub struct ReplyPort<'session, R: HostReply<'session>> {
    binding: RequestIdentity,
    _reply: PhantomData<fn(R) -> R>,
    _session: PhantomData<fn(&'session ()) -> &'session ()>,
}

impl<'session, R: HostReply<'session>> ReplyPort<'session, R> {
    /// Validate erased transport correlation before accepting terminal settlement.
    /// A rejection retains both obligations so neither port nor payload is lost.
    #[cold]
    #[inline(never)]
    pub fn complete(
        self,
        result: HostResult<'session, R>,
    ) -> Result<TerminalResponse<'session, R>, RejectedReply<'session, R>> {
        if let Some(binding) = result.binding()
            && binding != self.binding
        {
            return Err(RejectedReply { port: self, result });
        }
        Ok(TerminalResponse {
            binding: self.binding,
            result,
        })
    }
}

/// A mismatched reply retains its original identity and the unconsumed port.
#[must_use = "recover both the reply authority and rejected payload"]
pub struct RejectedReply<'session, R: HostReply<'session>> {
    port: ReplyPort<'session, R>,
    result: HostResult<'session, R>,
}

impl<'session, R: HostReply<'session>> RejectedReply<'session, R> {
    pub fn into_parts(self) -> (ReplyPort<'session, R>, HostResult<'session, R>) {
        (self.port, self.result)
    }
}

impl<'session, R: HostReply<'session>> std::fmt::Debug for RejectedReply<'session, R> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RejectedReply")
            .finish_non_exhaustive()
    }
}

/// Owned terminal result; no conversion to a local Lisp value is exposed.
#[must_use = "terminal settlement must reach its owner acknowledgement boundary"]
pub struct TerminalResponse<'session, R: HostReply<'session>> {
    binding: RequestIdentity,
    result: HostResult<'session, R>,
}

impl<'session, R: HostReply<'session>> TerminalResponse<'session, R> {
    pub fn session(&self) -> HostSessionId {
        self.binding.session
    }

    pub fn request(&self) -> HostRequestId {
        self.binding.request
    }

    /// Inspecting/consuming this result does not mint owner acknowledgement.
    pub fn into_result(self) -> HostResult<'session, R> {
        self.result
    }
}

/// The lifecycle milestones remain distinct; no runtime transition is implemented here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionMilestone {
    ServiceTerminal,
    OwnerAcknowledged,
    RootsRetired,
}

static_assertions::assert_impl_all!(HostRequest<'static>: Send);
static_assertions::assert_impl_all!(HostResponse<'static>: Send);
static_assertions::assert_impl_all!(RegisteredRootRef<'static, MessageArguments>: Send, Sync);
static_assertions::assert_not_impl_any!(ReplyPort<'static, MessageReply<'static>>: Clone, Copy);
static_assertions::assert_not_impl_any!(Submitted<'static, MessagePlan<'static>>: Clone, Copy);

/// Isolated compiler-contract setup, never production owner provenance.
///
/// It lends affinity and invariantly branded synthetic record references only
/// inside the callback. No heap is installed, no roots are registered, and no
/// host/registry can be attached. The fixture cannot mint a production session.
#[cfg(feature = "contract-fixtures")]
#[doc(hidden)]
pub mod contract_fixture {
    use super::*;
    use std::cell::Cell;

    pub struct Fixture<'session> {
        affinity: &'session mut HostAffinity,
        session: HostSessionId,
        next_request: Cell<NonZeroU64>,
        _session: PhantomData<fn(&'session ()) -> &'session ()>,
    }

    pub fn with_fixture<R>(body: impl for<'session> FnOnce(Fixture<'session>) -> R) -> R {
        let mut affinity = HostAffinity {
            _local: PhantomData,
        };
        body(Fixture {
            affinity: &mut affinity,
            session: HostSessionId(NonZeroU64::MAX),
            next_request: Cell::new(NonZeroU64::MIN),
            _session: PhantomData,
        })
    }

    impl<'session> Fixture<'session> {
        pub fn affinity(&mut self) -> &mut HostAffinity {
            self.affinity
        }

        pub(crate) fn next_binding(&self) -> RequestIdentity {
            let request = self.next_request.get();
            self.next_request
                .set(request.checked_add(1).expect("finite contract fixture"));
            RequestIdentity {
                session: self.session,
                request: HostRequestId(request),
                generation: HostRequestGeneration(NonZeroU64::MIN),
            }
        }

        #[doc(hidden)]
        pub fn record<K: RegisteredRecord>(
            &self,
            binding: RequestIdentity,
        ) -> RegisteredRootRef<'session, K> {
            RegisteredRootRef {
                binding,
                record: RootRecordId(binding.request.0),
                _kind: PhantomData,
                _session: PhantomData,
            }
        }

        pub fn message(
            &self,
            native: OwnedNativeData,
        ) -> Submitted<'session, MessagePlan<'session>> {
            let binding = self.next_binding();
            Submitted {
                plan: MessagePlan {
                    native,
                    record: self.record(binding),
                },
                port: ReplyPort {
                    binding,
                    _reply: PhantomData,
                    _session: PhantomData,
                },
            }
        }

        pub fn message_reply_for(
            &self,
            plan: &MessagePlan<'session>,
            native: OwnedNativeData,
        ) -> MessageReply<'session> {
            MessageReply {
                native,
                record: self.record(plan.record.binding),
            }
        }

        pub fn font(&self, native: OwnedNativeData) -> Submitted<'session, FontPlan<'session>> {
            let binding = self.next_binding();
            Submitted {
                plan: FontPlan {
                    native,
                    record: self.record(binding),
                },
                port: ReplyPort {
                    binding,
                    _reply: PhantomData,
                    _session: PhantomData,
                },
            }
        }

        pub fn font_reply_for(
            &self,
            plan: &FontPlan<'session>,
            native: OwnedNativeData,
        ) -> FontReply<'session> {
            FontReply {
                native,
                record: self.record(plan.record.binding),
            }
        }

        pub fn message_error_for(&self, plan: &MessagePlan<'session>) -> RootedCondition<'session> {
            RootedCondition(self.record(plan.record.binding))
        }

        pub fn message_signal_for(
            &self,
            plan: &MessagePlan<'session>,
        ) -> RootedThreadSignal<'session> {
            RootedThreadSignal(self.record(plan.record.binding))
        }
    }
}
