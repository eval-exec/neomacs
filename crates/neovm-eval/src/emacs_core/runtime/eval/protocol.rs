//! Display-host protocol vocabulary owned by the evaluator layer
//! (stage-4 W2 E5, S1 state-down).
//!
//! These are validated boundary values and the one cold display-host trait
//! that cross the evaluator/display-host seam. They name only value/edit
//! vocabulary, display-protocol vocabulary (an allowed leaf), the evaluator's
//! own face data and evaluator types, so the evaluator can hold and return
//! them without naming a display-crate type.

use std::fmt::{Display, Formatter};
use std::num::{NonZeroU16, NonZeroU32};

use neovm_edit::buffer::BufferId;

use super::data::face::{Face, FaceHeight};
use super::{
    FontEntityMetricsRequest, FontListError, FontListFilter, FontOpenEntityRequest,
    FontOtfCapability, FontPxProbeResult, FontSpecListQuery, FontSpecResolveRequest,
    GuiFrameHostRequest, GuiFrameHostSize, ListedFontEntity, OpenedFontEntity, PopupMenuRequest,
    ResolvedFontEntityMetrics, ResolvedFontMatch, ResolvedFontSpecMatch, ResolvedFrameFont,
    ResolvedSurface, ResolvedVideo, ResolvedWebKit, ShaderSurfaceCreateRequest,
    ShaderSurfaceLanguage, ShaderSurfaceUniformInit, SurfaceResolveRequest, VideoResolveRequest,
    WebKitResolveRequest,
};
use neomacs_display_protocol::font::ResolvedFontIdentity;
use neomacs_display_protocol::{
    GraphicalDisplayIdentity, GraphicalFaceAttribute, ImageSizeLimit, ImageStateEvent,
    SelectionError, SelectionExistence, SelectionName, SelectionOfferData, SelectionOwner,
    SelectionReply, SelectionRequest, SelectionValue,
};
pub use neomacs_display_protocol::{MainThreadExecutor, MainThreadPump, MainThreadTask};
use neomacs_display_protocol::{VideoId, WebViewId};
use neomacs_video_model::{PlaybackAction, VideoDiagnostics, VideoOpenRequest};
use neovm_edit::emacs_core::display_metrics::GuiFrameGeometryHints;
use neovm_value::display_vocab::{
    FontEntityHandle, FrameFullscreen, FrameId, FrameVisibility, XwidgetScriptRequestId,
};
use neovm_value::emacs_char::EmacsChar;
use neovm_value::heap_types::LispString;

use crate::host_effect::contracts::FrameIconRequest;

mod system_fonts;
pub use system_fonts::{SystemFontName, SystemFontRole, SystemFonts};

pub mod image_catalog;

mod rows_authority;
pub use rows_authority::InertRowsHostAuthority;
pub(crate) use rows_authority::actual_rows_host_type;
pub mod tty_host;

/// The display object that owns a neo-term instance.
///
/// Window terminals carry their buffer identity in the variant itself, so a
/// detached frame-wide `Window` state cannot be constructed accidentally.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalDisplayTarget {
    Window { buffer: BufferId },
    Inline,
    Floating,
}

/// A live terminal identifier. Zero is reserved as the Lisp failure sentinel,
/// so it cannot cross the typed display-host boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TerminalId(NonZeroU32);

impl TerminalId {
    pub fn new(id: u32) -> Option<Self> {
        NonZeroU32::new(id).map(Self)
    }

    pub fn get(self) -> u32 {
        self.0.get()
    }
}

impl Display for TerminalId {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

/// Non-empty terminal grid dimensions validated at the Lisp boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalGridSize {
    pub cols: NonZeroU16,
    pub rows: NonZeroU16,
}

impl TerminalGridSize {
    pub fn new(cols: u16, rows: u16) -> Option<Self> {
        Some(Self {
            cols: NonZeroU16::new(cols)?,
            rows: NonZeroU16::new(rows)?,
        })
    }
}

/// Validated terminal creation request owned by the evaluator/display-host
/// boundary. Renderer-specific command enums stay outside `neovm-core`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalCreateRequest {
    pub size: TerminalGridSize,
    pub target: TerminalDisplayTarget,
    pub shell: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TerminalFloatPlacement {
    x: f32,
    y: f32,
    opacity: f32,
}

impl TerminalFloatPlacement {
    pub fn new(x: f32, y: f32, opacity: f32) -> Option<Self> {
        (x.is_finite() && y.is_finite() && opacity.is_finite() && (0.0..=1.0).contains(&opacity))
            .then_some(Self { x, y, opacity })
    }

    pub fn x(self) -> f32 {
        self.x
    }

    pub fn y(self) -> f32 {
        self.y
    }

    pub fn opacity(self) -> f32 {
        self.opacity
    }
}

/// Target frame for [`DisplayHost::focus_gui_frame`].
///
/// Child frames share their owning top-level frame's native window, so
/// carrying both IDs makes child-frame focus routing explicit and
/// exhaustive across the host boundary even before the child's first
/// display payload is presented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuiFrameFocusTarget {
    TopLevel(FrameId),
    Child {
        root_frame: FrameId,
        child_frame: FrameId,
    },
}

impl GuiFrameFocusTarget {
    pub const fn frame_id(self) -> FrameId {
        match self {
            Self::TopLevel(frame) => frame,
            Self::Child { child_frame, .. } => child_frame,
        }
    }

    pub const fn root_frame_id(self) -> FrameId {
        match self {
            Self::TopLevel(frame) => frame,
            Self::Child { root_frame, .. } => root_frame,
        }
    }
}

/// Native window activation policy for [`DisplayHost::focus_gui_frame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuiFrameFocusActivation {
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

/// A finite, positive scalar used by point-size and relative-size requests.
///
/// Lisp numbers are validated once when they cross the display-host seam, so
/// native font adapters never need to recover from NaN, infinity, zero, or a
/// negative size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PositiveFontScalar(f64);

impl PositiveFontScalar {
    pub fn new(value: f64) -> Option<Self> {
        (value.is_finite() && value > 0.0).then_some(Self(value))
    }

    pub const fn get(self) -> f64 {
        self.0
    }
}

/// The semantic size attached to a frame-font request.
///
/// GNU keeps integer font-spec sizes in pixels until font realization, while
/// floating sizes are points. Keeping those units in the type prevents a
/// frame-independent conversion from silently assuming one platform DPI.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FrameFontSize {
    Default,
    Pixels(NonZeroU32),
    Points(PositiveFontScalar),
    Relative(PositiveFontScalar),
}

impl FrameFontSize {
    pub fn pixels(value: i64) -> Option<Self> {
        u32::try_from(value)
            .ok()
            .and_then(NonZeroU32::new)
            .map(Self::Pixels)
    }

    pub fn points(value: f64) -> Option<Self> {
        let value = PositiveFontScalar::new(value)?;
        ((1.0..=f64::from(i32::MAX)).contains(&(value.get() * 10.0))).then_some(Self::Points(value))
    }

    pub fn relative(value: f64) -> Option<Self> {
        PositiveFontScalar::new(value).map(Self::Relative)
    }

    pub(crate) fn from_face_height(height: FaceHeight) -> Option<Self> {
        match height {
            FaceHeight::Absolute(tenths) => Self::points(f64::from(tenths) / 10.0),
            FaceHeight::Relative(scale) => Self::relative(scale),
        }
    }
}

/// A pixel size of zero or less, handed to the native font driver unchanged.
///
/// GNU `font_open_entity` (`src/font.c:2935-2985`) passes such a size to the
/// driver's `open_font` as is: 0 when neither the entity nor the request has
/// a size, or a negative `open-font` operand. What it opens is the driver's
/// decision. CoreText opens its default size (`src/macfont.m:2682-2700`),
/// the Cairo driver yields an unusable font that the caller's retry loop
/// grows to the first usable size (`src/ftcrfont.c:150-152`), and w32font
/// gives GDI `lfHeight = -size` (`src/w32font.c:1072-1075`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NonPositivePixelSize(i32);

impl NonPositivePixelSize {
    /// The size GNU passes when nothing names one.
    pub const ZERO: Self = Self(0);

    /// `None` for a positive size. GNU narrows the Lisp operand to C `int`,
    /// so anything below `i32::MIN` saturates.
    pub fn new(pixels: i64) -> Option<Self> {
        (pixels <= 0).then(|| Self(i32::try_from(pixels).unwrap_or(i32::MIN)))
    }

    pub const fn get(self) -> i32 {
        self.0
    }
}

/// The pixel size a driver reports for a font it opened: GNU
/// `font->pixel_size`, which `font-info` and `query-font` return and the
/// opened font's XLFD name carries (`font_unparse_xlfd` writes `*` for a size
/// of zero or less, `src/font.c`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriverPixelSize {
    /// The size the driver actually opened (CoreText, Cairo).
    Opened(NonZeroU32),
    /// The driver repeats the non-positive request although it rendered a
    /// size of its own (w32font, `src/w32font.c:1142`).
    AsRequested(NonPositivePixelSize),
}

impl DriverPixelSize {
    /// The Lisp-visible `font->pixel_size`.
    pub fn lisp_value(self) -> i64 {
        match self {
            Self::Opened(size) => i64::from(size.get()),
            Self::AsRequested(size) => i64::from(size.get()),
        }
    }

    /// A probe that opened a strike of `pixels`; any opened strike is at
    /// least 1px.
    pub fn opened_strike(pixels: u32) -> Self {
        Self::Opened(NonZeroU32::new(pixels).unwrap_or(NonZeroU32::MIN))
    }

    /// The XLFD pixel field, or `None` for GNU's `*`.
    pub fn xlfd_pixels(self) -> Option<NonZeroU32> {
        match self {
            Self::Opened(size) => Some(size),
            Self::AsRequested(_) => None,
        }
    }
}

/// Size used to open a font for a Lisp query, not to resize a frame.
///
/// A named font can request pixels or points. Point conversion belongs to the
/// display host; neither the selected frame's font nor backing scale supplies
/// substitute metrics. An explicit font-spec DPI overrides the display DPI.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FontOpeningSize {
    /// The native driver decides what this size opens (GNU passes it on).
    DriverChosen(NonPositivePixelSize),
    Pixels(NonZeroU32),
    /// An unsized name uses GNU's moderate default, except on Cocoa where
    /// the native frame's `fontsize` parameter supplies the default points.
    NamedDefault {
        frame_fontsize: Option<PositiveFontScalar>,
    },
    Points {
        size: PositiveFontScalar,
        dpi: Option<NonZeroU32>,
    },
}

/// Display and exact opened-font facts for the first graphical frame.
///
/// A terminal frame may be selected while early init runs. Its identity and
/// one-cell metrics cannot supply defaults for the later graphical creation.
#[derive(Clone, Debug, PartialEq)]
pub struct InitialGuiFrameDefaults {
    pub display: GraphicalDisplayIdentity,
    pub font: ResolvedFrameFont,
    pub size: GuiFrameHostSize,
}

/// Opaque token proving a frame creator atomically claimed the host's single
/// opening-frame slot during `prepare_or_claim_initial_gui_frame` (S3b.3 3b).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OpeningGuiFrameToken(u64);

impl OpeningGuiFrameToken {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Result of atomically arbitrating the host's single opening-frame slot
/// and/or resolving initial graphical defaults (S3b.3 3b).
#[derive(Clone, Debug)]
pub enum OpeningGuiFrameClaim {
    /// This creator won the host's single opening-frame slot and holds `token`.
    /// It must either realize with `Some(token)` or release `token` if frame
    /// creation aborts before realization.
    Claimed {
        token: OpeningGuiFrameToken,
        defaults: Option<InitialGuiFrameDefaults>,
        primary_size: Option<GuiFrameHostSize>,
    },
    /// Another creator already claimed/adopted the opening frame, no opening
    /// frame is pending, or the caller did not ask to claim. `defaults` is
    /// populated only when requested for a daemon TTY-reopen frame; `primary_size`
    /// still carries `current_primary_window_size()` when the host provides one
    /// without an active opening-frame claim.
    NotClaimed {
        defaults: Option<InitialGuiFrameDefaults>,
        primary_size: Option<GuiFrameHostSize>,
    },
}

/// A non-empty font-family name crossing from the platform display host into
/// the evaluator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvailableFontFamilyName(LispString);

impl AvailableFontFamilyName {
    /// Any non-empty name.  GNU keeps a driver's family bytes as they are,
    /// including surrounding spaces and raw (unibyte) bytes from an X server.
    pub fn new(name: LispString) -> Option<Self> {
        (!name.as_bytes().is_empty()).then_some(Self(name))
    }

    pub fn from_utf8(name: &str) -> Option<Self> {
        Self::new(LispString::from_utf8(name))
    }

    pub fn into_lisp_string(self) -> LispString {
        self.0
    }
}

/// GNU's symbol-font reuse inputs, read on the calling Lisp thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolFontPolicyInputs {
    pub use_primary_font: bool,
    pub char_script_table_identity: Option<usize>,
    pub char_script_table_generation: u64,
    pub symbol_ranges: Vec<(u32, u32)>,
}

/// A character font query with the face's font attributes read (no Lisp
/// values): what `resolve_font_for_char` reads from its `Face`.
#[derive(Clone, Debug, PartialEq)]
pub struct CharFontQuery {
    pub frame_id: FrameId,
    /// The requesting frame's backing scale; the host opens strikes for it.
    pub device_scale: neomacs_display_protocol::geometry::DeviceScale,
    pub character: EmacsChar,
    /// The `face-font-rescale-alist` binding captured for this open.
    pub rescale_rules: std::sync::Arc<super::data::font_rescale::FontRescaleRules>,
    pub family: Option<String>,
    pub foundry: Option<String>,
    pub fontset: Option<String>,
    pub weight: Option<neovm_value::display_vocab::FontWeight>,
    pub slant: Option<neovm_value::display_vocab::FontSlant>,
    pub width: Option<neovm_value::display_vocab::FontWidth>,
    pub height: Option<FaceHeight>,
    pub realized_face_id: Option<u32>,
    pub realized_face_epoch: Option<u64>,
    /// The sealed face uses FRAME_FONT (`realize_default_face`).
    pub frame_font: bool,
    /// Optional explicit `charset` text/overlay property remapped via
    /// `font-encoding-charset-alist` (GNU `src/fontset.c:984-1003, 1050-1065`).
    pub preferred_charset: Option<neovm_value::intern::SymId>,
}

impl CharFontQuery {
    /// The query REQUEST's face asks.
    pub fn from_request(request: &FontResolveRequest) -> Self {
        Self {
            frame_id: request.frame_id,
            device_scale: request.device_scale,
            character: request.character,
            rescale_rules: std::sync::Arc::clone(&request.rescale_rules),
            family: request.face.family_runtime_string_owned(),
            foundry: request.face.foundry_runtime_string_owned(),
            fontset: request.face.fontset_runtime_string_owned(),
            weight: request.face.weight,
            slant: request.face.slant,
            width: request.face.width,
            height: request.face.height.clone(),
            realized_face_id: request.realized_face_id,
            realized_face_epoch: request.realized_face_epoch,
            frame_font: request.frame_font,
            preferred_charset: request.preferred_charset,
        }
    }
}

/// A frame-font request with the face's font attributes read (no Lisp
/// values): what `resolve_frame_font` reads from its `FrameFontRequest`.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameFontQuery {
    pub frame_id: FrameId,
    /// The requesting frame's backing scale; the host opens strikes for it.
    pub device_scale: neomacs_display_protocol::geometry::DeviceScale,
    /// The `face-font-rescale-alist` binding captured for this open.
    pub rescale_rules: std::sync::Arc<super::data::font_rescale::FontRescaleRules>,
    pub family: Option<String>,
    pub foundry: Option<String>,
    pub weight: Option<neovm_value::display_vocab::FontWeight>,
    pub slant: Option<neovm_value::display_vocab::FontSlant>,
    pub width: Option<neovm_value::display_vocab::FontWidth>,
    pub size: FrameFontSize,
    /// Positive `fontsize` frame parameter, consulted by frontends (GNU
    /// Cocoa/NS) when a font specification leaves the size open.
    pub frame_fontsize: Option<PositiveFontScalar>,
    pub selection: FrameFontSelection,
}

impl FrameFontQuery {
    /// The query REQUEST for FRAME_ID, whose backing scale is DEVICE_SCALE,
    /// asks. The scale is required: every dispatch path reads it from the
    /// frame it resolves for, so routed and direct paths cannot disagree.
    pub fn from_request(
        frame_id: FrameId,
        device_scale: neomacs_display_protocol::geometry::DeviceScale,
        request: &FrameFontRequest,
    ) -> Self {
        let face = request.face();
        Self {
            frame_id,
            device_scale,
            rescale_rules: std::sync::Arc::clone(&request.rescale_rules),
            family: face.family_runtime_string_owned(),
            foundry: face.foundry_runtime_string_owned(),
            weight: face.weight,
            slant: face.slant,
            width: face.width,
            size: request.size(),
            frame_fontsize: request.frame_fontsize(),
            selection: request.selection(),
        }
    }
}

/// Coverage queries inspect one font, never a fontset or fallback chain.
#[derive(Clone, Debug)]
pub enum FontCoverageTarget {
    Entity(FontEntityHandle),
    Opened(ResolvedFontIdentity),
}

/// GNU font drivers can defer entity coverage until opening the font.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontCoverage {
    Present,
    Absent,
    NeedsOpening,
}

#[derive(Clone, Debug)]
pub struct FontCoverageRequest {
    pub frame_id: FrameId,
    pub target: FontCoverageTarget,
    pub character: EmacsChar,
}

/// All characters are measured on this retained opened identity and size.
#[derive(Clone, Debug)]
pub struct FontGlyphMetricsRequest {
    pub identity: ResolvedFontIdentity,
    pub pixel_size: std::num::NonZeroU32,
    pub characters: Vec<EmacsChar>,
}

/// Fully qualified GNU resource keys. Native backends own their database
/// precedence, including whether explicit resources bypass inhibition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuiResourceQuery {
    pub name: String,
    pub class: String,
    pub inhibit_native: bool,
}

impl GuiResourceQuery {
    /// GNU `Fx_open_connection` on Windows (`src/w32fns.c:7205-7213`): strip
    /// from the last `.` onward (`strrchr(basename, '.')`) so an `.exe`
    /// suffix does not remain in `invocation-name` or turn into `"-exe"` in
    /// `x-resource-name`.
    pub fn strip_windows_invocation_extension(name: &str) -> &str {
        match name.rfind('.') {
            Some(dot) => &name[..dot],
            None => name,
        }
    }

    pub fn normalize_instance_name(name: &str) -> String {
        let valid = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_';
        if name.bytes().all(valid) {
            return name.into();
        }
        if name.bytes().filter(|byte| valid(*byte)).count() < 2 {
            return "emacs".into();
        }
        name.bytes()
            .map(|byte| if valid(byte) { char::from(byte) } else { '_' })
            .collect()
    }
}

/// Typed request crossing from GNU-compatible face realization into the
/// platform font host. Keeping it here makes the host boundary—not the Lisp
/// evaluator—the owner of native font selection.
#[derive(Clone, Debug)]
pub struct FontResolveRequest {
    pub frame_id: FrameId,
    /// Backing-store scale of `frame_id` so the display host selects the
    /// same bitmap/HiDPI strike as layout.
    pub device_scale: neomacs_display_protocol::geometry::DeviceScale,
    /// Full GNU Emacs character domain, including raw-byte and non-Unicode
    /// codes. Backends explicitly decide which subset they can encode.
    pub character: EmacsChar,
    /// Fully merged face attributes; family-less fontset rules inherit this family.
    pub face: Face,
    /// Face id redisplay sealed for this buffer position. `None` when the
    /// position has no sealed face, or the caller has no buffer position
    /// (string `font-at`, named `face-font`).
    pub realized_face_id: Option<u32>,
    /// Arena epoch that keys `realized_face_id`. Absent together with the id.
    pub realized_face_epoch: Option<u64>,
    /// The `face-font-rescale-alist` binding at this open, captured at the
    /// evaluator boundary. GNU reads the variable live per open; this is that
    /// value, never a process-global snapshot.
    pub rescale_rules: std::sync::Arc<super::data::font_rescale::FontRescaleRules>,
    /// The sealed face's font is FRAME_FONT (`realize_default_face`), so its
    /// opened size is final.
    pub frame_font: bool,
    /// Optional explicit `charset` text/overlay property remapped via
    /// `font-encoding-charset-alist` (GNU `src/fontset.c:984-1003, 1050-1065`).
    pub preferred_charset: Option<neovm_value::intern::SymId>,
}

/// A graphical connection opened after startup.
///
/// `install` runs on the Lisp thread with the evaluator the connection is for,
/// and installs the host that owns it. Returning `Err` aborts installation
/// without committing a partial host.
///
/// The installation is a callback because it belongs to the frontend. The GUI
/// host type and the Lisp it needs sit above this crate's dependents, so the
/// admission path can ask for a connection but cannot finish installing one.
pub struct OpenedGraphicalConnection {
    pub identity: neomacs_display_protocol::GraphicalDisplayIdentity,
    pub install: Box<dyn FnOnce(&mut crate::emacs_core::eval::Context) -> Result<(), String>>,
}

/// Opens a graphical connection for a frontend that starts without one.
///
/// A daemon refuses graphical frames unless it hosted a display connection at
/// startup, because `graphical_connection_identity` is a read-only query and
/// nothing establishes a connection through it. A compositor hosted in the same
/// process inverts that: Emacs starts on a TTY and boots the compositor
/// afterwards, so the display exists only once the first graphical frame is
/// asked for. Such a frontend installs an establisher on [`Context`], and the
/// admission path asks it on `NoConnection`/`NoHost`.
pub trait GraphicalConnectionEstablisher {
    /// `Ok(None)` keeps the refusal, which is what a frontend that cannot reach
    /// a display at all reports.
    fn open(&mut self, display: Option<&str>) -> Result<Option<OpenedGraphicalConnection>, String>;
}

/// Typed ownership slot for a late graphical-connection establisher on
/// [`Context`].
///
/// Enforces single-open and re-entrancy safety via the type system without
/// `thread_local!` or `RefCell` borrows across `open()`.
#[derive(Default)]
pub enum GraphicalConnectionEstablisherSlot {
    /// No late establisher installed (ordinary GUI/TTY/batch sessions).
    #[default]
    Unconfigured,
    /// Ready to attempt opening a late graphical connection.
    Available(Box<dyn GraphicalConnectionEstablisher>),
    /// Currently inside `GraphicalConnectionEstablisher::open`; re-entrant
    /// calls refuse instead of opening a second event loop.
    InProgress,
    /// A late graphical connection was opened and installed; subsequent
    /// admissions go through `Context::display_host`.
    Established,
    /// Post-open installation failed; do not attempt to open again.
    Exhausted,
}

/// The file whose icon goes with a new title in the title bar
/// (`ns-use-proxy-icon`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TitleBarFile {
    /// Leave the icon as it is.
    #[default]
    Unchanged,
    /// Show the icon of this file, or none for a buffer without one.
    Show(Option<LispString>),
}

pub trait DisplayHost {
    /// Concrete host identity for the closed numeric Rows authority check.
    ///
    /// The return type is public only to make this provided method a valid
    /// public interface. Its module is private and it is not re-exported, so
    /// external host implementations cannot name the return type to override
    /// this method or forward another host's identity. They inherit this
    /// default, whose `Self` is their actual concrete implementor even when
    /// called through a stored `dyn DisplayHost`.
    ///
    /// Keep the return type and its constructor sealed. Implementations in
    /// this trusted module subtree must preserve the same concrete-`Self`
    /// identity invariant. This identity grants no geometry, lifetime or
    /// cache authority by itself; Rows still requires the audited host-type
    /// contract and every producer, owner and freshness check.
    #[doc(hidden)]
    fn __rows_host_identity(&self) -> rows_authority::ActualHostType
    where
        Self: 'static,
    {
        rows_authority::ActualHostType::of::<Self>()
    }

    #[cfg(target_os = "macos")]
    fn ns_resource(&self, _name: &str) -> Option<String> {
        None
    }

    #[cfg(target_os = "macos")]
    fn set_ns_resource(&mut self, _name: &str, _value: Option<&str>) {}

    #[cfg(target_os = "macos")]
    fn ns_hide_application(&mut self, _action: neomacs_display_protocol::NsApplicationHideAction) {}

    #[cfg(target_os = "macos")]
    fn ns_read_file_name(
        &mut self,
        _request: &neomacs_display_protocol::NsFilePanelRequest,
    ) -> Result<Option<String>, String> {
        Ok(None)
    }

    #[cfg(target_os = "macos")]
    fn ns_show_panel(&mut self, _panel: neomacs_display_protocol::NsPanelKind) {}

    /// macOS AppKit release number (`NSAppKitVersionNumber`) for GNU's NS
    /// `x-server-version` (`src/nsfns.m:1970-1982`).
    #[cfg(target_os = "macos")]
    fn ns_app_kit_version(&self) -> Option<i64> {
        None
    }

    /// Let the user select a font; `None` when they cancel.
    #[cfg(target_os = "macos")]
    fn ns_select_font(
        &mut self,
        _font: neomacs_display_protocol::NsFontRequest,
    ) -> Result<Option<neomacs_display_protocol::NsFontChoice>, String> {
        Ok(None)
    }

    /// Change the application's Dock icon.
    #[cfg(target_os = "macos")]
    fn ns_dock(&mut self, _request: neomacs_display_protocol::NsDockRequest) {}

    /// Perform a macOS service on TEXT and wait for its result.
    #[cfg(target_os = "macos")]
    fn ns_perform_service(
        &mut self,
        _service: &str,
        _text: Option<&str>,
    ) -> Result<neomacs_display_protocol::NsServiceResult, String> {
        Ok(neomacs_display_protocol::NsServiceResult::Unavailable)
    }

    /// Run an AppleScript and wait for its result.
    #[cfg(target_os = "macos")]
    fn ns_run_applescript(
        &mut self,
        _source: &str,
    ) -> Result<neomacs_display_protocol::NsAppleScriptValue, String> {
        Err(neomacs_display_protocol::NS_APPLESCRIPT_ERROR.to_owned())
    }

    /// Top-level frames in stacking order, topmost first. Frames whose
    /// windows are not on screen come last. Returns `Ok(None)` when the active
    /// platform backend does not expose global top-level Z-order (e.g.
    /// Wayland).
    fn frame_stacking_order(&mut self) -> Result<Option<Vec<FrameId>>, String> {
        Ok(Some(Vec::new()))
    }

    /// Put FRAME's window directly above or below SIBLING's.
    fn restack_frame(
        &mut self,
        _frame: FrameId,
        _sibling: FrameId,
        _above: bool,
    ) -> Result<(), String> {
        Ok(())
    }

    /// Move FRAME's window in front of the others and, with FOCUS, give it
    /// the keyboard.
    fn raise_frame(&mut self, _frame: FrameId, _focus: bool) -> Result<(), String> {
        Ok(())
    }

    /// Move FRAME's window behind the others.
    fn lower_frame(&mut self, _frame: FrameId) -> Result<(), String> {
        Ok(())
    }

    /// Query the live OS pointer position in Emacs display coordinates relative
    /// to `frame_id`'s display/screen (`(0, 0)` at top-left), matching GNU
    /// `ns-mouse-absolute-pixel-position` (`src/nsfns.m:3726-3743`).
    ///
    /// Returning `None` asks the caller to fall back to the frame-local pointer
    /// snapshot plus the frame's native origin.
    fn mouse_absolute_pixel_position(&mut self, _frame_id: FrameId) -> Option<(i64, i64)> {
        None
    }

    /// Warp the live OS pointer to Emacs display coordinates `(x, y)` relative
    /// to `frame_id`'s display/screen, matching GNU
    /// `ns-set-mouse-absolute-pixel-position` (`src/nsfns.m:3684-3724`).
    fn set_mouse_absolute_pixel_position(&mut self, _frame_id: FrameId, _x: i64, _y: i64) -> bool {
        false
    }
    fn set_gui_resource_database(&mut self, _resources: &str) {}

    /// Record the session's graphical window identity (`x-resource-name` /
    /// `x-resource-class`) established by `x-open-connection` (GNU
    /// `x_term_init` / `pgtk_term_init`).
    fn set_gui_window_identity(&mut self, _instance: &str, _class: &str) {}

    /// Return the identity of the graphical connection hosted by this process.
    /// `Ok(None)` means no graphical connection is hosted, so a daemon refuses
    /// graphical frame requests. An error rejects an unsupported display name.
    /// An explicit display must name that connection; None selects the host default.
    fn graphical_connection_identity(
        &self,
        _display: Option<&str>,
    ) -> Result<Option<neomacs_display_protocol::GraphicalDisplayIdentity>, String> {
        Ok(None)
    }

    /// Refresh platform-live monitor workareas (e.g. X11 EWMH `_NET_WORKAREA`
    /// / `_GTK_WORKAREAS_D<n>`) from the host's persistent display connection.
    fn refresh_monitor_workareas(
        &mut self,
        _monitors: &mut [crate::emacs_core::builtins::NeomacsMonitorInfo],
    ) {
    }

    fn gui_resource(&self, _query: &GuiResourceQuery) -> Option<String> {
        None
    }

    /// Enumerate platform logical system colors once per display connection open
    /// (Win32 `Control Panel\Colors` -> `"System*"` names, GNU `src/w32fns.c:883-927`).
    fn platform_logical_colors(&self) -> Vec<(String, (u8, u8, u8))> {
        Vec::new()
    }

    /// Enumerate macOS `[NSColorList availableColorLists]` entries once per
    /// Cocoa connection open (GNU `src/nsterm.m:2280-2294`).
    fn ns_color_list_entries(&self) -> Vec<neomacs_display_protocol::NsColorEntry> {
        Vec::new()
    }

    /// Refresh native preferences independently of Lisp's font adoption policy.
    fn update_system_fonts(&mut self, _fonts: SystemFonts) {}

    fn system_font(&self, _role: SystemFontRole) -> Option<&SystemFontName> {
        None
    }

    fn realize_gui_frame(&mut self, request: GuiFrameHostRequest) -> Result<(), String>;
    fn resize_gui_frame(&mut self, request: GuiFrameHostRequest) -> Result<(), String>;
    /// Whether this concrete graphical backend can represent ATTRIBUTE.
    ///
    /// The conservative default keeps test/dummy hosts from accidentally
    /// claiming rendering support.  Real graphical hosts must opt in.
    fn supports_graphical_face_attribute(&self, _attribute: GraphicalFaceAttribute) -> bool {
        false
    }

    /// Optional cloneable executor for running main-thread-affine dynamic
    /// module entry points on the OS GUI main thread (Thread 0 on macOS).
    ///
    /// Returning `None` (the default for TTY/batch/test hosts) executes module
    /// functions directly on the evaluator thread.
    fn main_thread_executor(
        &self,
    ) -> Option<std::sync::Arc<dyn neomacs_display_protocol::MainThreadExecutor>> {
        None
    }
    fn set_clipboard_text(&mut self, _text: Option<&str>) -> Result<(), String> {
        Err("clipboard is unsupported by this display host".to_owned())
    }
    fn clipboard_text(&mut self) -> Result<Option<SelectionValue>, String> {
        Err("clipboard is unsupported by this display host".to_owned())
    }
    fn set_primary_selection_text(&mut self, _text: Option<&str>) -> Result<(), String> {
        Err("PRIMARY selection is unsupported by this display host".to_owned())
    }
    fn primary_selection_text(&mut self) -> Result<Option<SelectionValue>, String> {
        Err("PRIMARY selection is unsupported by this display host".to_owned())
    }
    fn primary_selection_owner(&mut self) -> Result<SelectionOwner, String> {
        Err("PRIMARY selection ownership is unsupported by this display host".to_owned())
    }

    /// Target-aware selection read. `SelectionRequest::Targets` returns a
    /// target list; other requests return typed wire data or a typed absence.
    fn selection_get(
        &mut self,
        _selection: SelectionName,
        _request: SelectionRequest,
    ) -> Result<SelectionReply, SelectionError> {
        Err(SelectionError::Unsupported(
            neomacs_display_protocol::SelectionCapability::NamedSelections,
        ))
    }

    /// Store or disown a selection from a validated multi-target offer.
    fn selection_set(
        &mut self,
        _selection: SelectionName,
        _offer: Option<std::sync::Arc<SelectionOfferData>>,
    ) -> Result<(), SelectionError> {
        Err(SelectionError::Unsupported(
            neomacs_display_protocol::SelectionCapability::NamedSelections,
        ))
    }

    /// Whether SELECTION currently has an owner/offer.
    fn selection_exists(
        &mut self,
        _selection: SelectionName,
    ) -> Result<SelectionExistence, SelectionError> {
        Err(SelectionError::Unsupported(
            neomacs_display_protocol::SelectionCapability::NamedSelections,
        ))
    }

    /// Ownership query for any selection name.
    fn selection_owner(
        &mut self,
        _selection: SelectionName,
    ) -> Result<SelectionOwner, SelectionError> {
        Err(SelectionError::Unsupported(
            neomacs_display_protocol::SelectionCapability::NamedSelections,
        ))
    }
    fn set_gui_frame_geometry_hints(
        &mut self,
        _frame_id: FrameId,
        _geometry_hints: GuiFrameGeometryHints,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Publish the NS window variables with a monotonic publication revision.
    fn set_ns_settings(
        &mut self,
        _snapshot: neomacs_display_protocol::NsSettingsSnapshot,
    ) -> Result<(), String> {
        Ok(())
    }
    fn set_gui_frame_fullscreen(
        &mut self,
        _frame_id: FrameId,
        _fullscreen: FrameFullscreen,
        _style: neomacs_display_protocol::NsFullscreenStyle,
    ) -> Result<(), String> {
        Ok(())
    }
    fn set_gui_frame_visibility(
        &mut self,
        _frame_id: FrameId,
        _visibility: FrameVisibility,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Activate a GUI frame's native window, the host half of
    /// `x-focus-frame`.
    ///
    /// GNU dispatches this to the toolkit's `focus_frame_hook`
    /// (`src/frame.c:3767`); the win32 hook calls `SetForegroundWindow`
    /// (`src/w32term.c:7386`). `target` distinguishes top-level frames from
    /// child frames composited inside an ancestor's native window, and
    /// `activation` carries GNU's `NOACTIVATE` policy.
    fn focus_gui_frame(
        &mut self,
        _target: GuiFrameFocusTarget,
        _activation: GuiFrameFocusActivation,
    ) -> Result<(), String> {
        Ok(())
    }
    fn set_gui_frame_title(
        &mut self,
        _frame_id: FrameId,
        _title: LispString,
        _file: TitleBarFile,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Apply GNU `icon-type` to a top-level GUI frame's native window.
    ///
    /// The caller stores the Lisp value before this runs. A refusal is
    /// `(error MESSAGE)` and does not roll that store back, matching
    /// `gui_set_frame_parameters_1` (`src/frame.c`).
    fn set_gui_frame_icon(
        &mut self,
        _frame_id: FrameId,
        _icon: FrameIconRequest,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Move a top-level GUI frame's outer window, in the same pixel units as
    /// the frame's size.  The host resolves offsets from the far edges.
    fn set_gui_frame_position(
        &mut self,
        _frame_id: FrameId,
        _placement: neomacs_display_protocol::WindowPlacement,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Update the native macOS global screen menu bar (`[NSApp setMainMenu:]`).
    ///
    /// No-op on platforms that render their menu bar inside the frame window.
    fn update_native_menu_bar(
        &mut self,
        _snapshot: neomacs_display_protocol::menu::NativeMenuBarSnapshot,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Update a macOS top-level window's native external `NSToolbar`.
    ///
    /// No-op on platforms that render their tool bar inside the frame window.
    fn update_native_tool_bar(
        &mut self,
        _snapshot: neomacs_display_protocol::tool_bar::NativeToolBarSnapshot,
    ) -> Result<(), String> {
        Ok(())
    }

    /// Apply the `undecorated` frame parameter to the platform window.
    ///
    /// GNU dispatches each frame parameter to a backend setter through
    /// `frame_parms[]` (src/frame.c); a parameter the backend cannot honour is
    /// still STORED, so `frame-parameter` reads back what Lisp set. Keep that
    /// split: the caller records the value regardless of what this returns.
    fn set_gui_frame_undecorated(
        &mut self,
        _frame_id: FrameId,
        _undecorated: bool,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Apply the `ns-appearance` frame parameter (`light`, `dark`, or system
    /// default) to the platform window (GNU `src/nsterm.m` `ns_set_appearance`).
    fn set_gui_frame_appearance(
        &mut self,
        _frame_id: FrameId,
        _appearance: neomacs_display_protocol::NativeWindowAppearance,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Apply the `ns-transparent-titlebar` frame parameter to the platform
    /// window (GNU `src/nsterm.m` `ns_set_transparent_titlebar`).
    fn set_gui_frame_transparent_titlebar(
        &mut self,
        _frame_id: FrameId,
        _transparent: bool,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Show or hide the platform window's mouse pointer for `FRAME`
    /// (`frame_make_pointer_invisible` / `frame_make_pointer_visible`,
    /// GNU `src/frame.c:6973-6998`).
    fn set_gui_frame_pointer_visible(
        &mut self,
        _frame_id: FrameId,
        _visible: bool,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Ring the bell for the top-level frame `FRAME` (GNU `ring_bell_hook`).
    fn ring_gui_bell(
        &mut self,
        _frame_id: FrameId,
        _style: neomacs_display_protocol::bell::BellStyle,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Apply each accepted legacy alpha operation synchronously, independently
    /// of replaceable scene transport. Negative components mean retain.
    fn set_gui_frame_alpha(
        &mut self,
        _frame: FrameId,
        _alpha: [f32; 2],
        _limit: f32,
    ) -> Result<(), String> {
        Ok(())
    }
    fn set_gui_frame_focus_redirects(
        &mut self,
        _redirects: Vec<(FrameId, Option<FrameId>)>,
    ) -> Result<(), String> {
        Ok(())
    }
    fn retire_gui_frame_alpha(&mut self, _frame: FrameId) -> Result<(), String> {
        Ok(())
    }
    /// The World's `frame-alpha-lower-limit` cell (`f32::to_bits`), handed
    /// to the host when it attaches; the host reads it whenever it applies
    /// frame alpha, as GNU reads the variable in `x_set_frame_alpha`.
    fn attach_frame_alpha_lower_limit(
        &mut self,
        _cell: std::sync::Arc<std::sync::atomic::AtomicU32>,
    ) {
    }

    /// Resolve graphical defaults only when Lisp requests its opening frame.
    fn prepare_initial_gui_frame(&mut self) -> Result<Option<InitialGuiFrameDefaults>, String> {
        Ok(None)
    }

    /// Atomically arbitrate the host's single opening-frame slot and resolve
    /// initial graphical defaults in one host operation (S3b.3 3b).
    ///
    /// Hosts that track a single opening primary window must override this
    /// together with `release_opening_gui_frame_claim`,
    /// `realize_gui_frame_with_claim`, and `finish_gui_frame_creation_with_claim`
    /// so concurrent creators never both claim the opening frame.
    fn prepare_or_claim_initial_gui_frame(
        &mut self,
        claim_opening: bool,
        need_defaults_if_not_claimed: bool,
    ) -> Result<OpeningGuiFrameClaim, String> {
        if claim_opening && self.opening_gui_frame_pending() {
            let defaults = self.prepare_initial_gui_frame()?;
            let primary_size = self.current_primary_window_size();
            return Ok(OpeningGuiFrameClaim::Claimed {
                token: OpeningGuiFrameToken::new(1),
                defaults,
                primary_size,
            });
        }
        let defaults = if need_defaults_if_not_claimed {
            self.prepare_initial_gui_frame()?
        } else {
            None
        };
        let primary_size = self.current_primary_window_size();
        Ok(OpeningGuiFrameClaim::NotClaimed {
            defaults,
            primary_size,
        })
    }

    /// Release an opening-frame claim token if the claiming creator aborts
    /// before realizing its frame.
    fn release_opening_gui_frame_claim(&mut self, _token: OpeningGuiFrameToken) {}

    /// Realize a newly built GUI frame, adopting the primary window iff
    /// `opening_claim` matches this host's active opening claim.
    fn realize_gui_frame_with_claim(
        &mut self,
        request: GuiFrameHostRequest,
        _opening_claim: Option<OpeningGuiFrameToken>,
    ) -> Result<(), String> {
        self.realize_gui_frame(request)
    }

    /// Complete creation after GNU Lisp has applied faces and delayed font
    /// parameters, before user `after-make-frame-functions` run.
    fn finish_gui_frame_creation(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    /// Complete creation for a frame carrying an explicit opening-frame claim
    /// token (S3b.3 3b).
    fn finish_gui_frame_creation_with_claim(
        &mut self,
        request: GuiFrameHostRequest,
        _opening_claim: Option<OpeningGuiFrameToken>,
    ) -> Result<(), String> {
        self.finish_gui_frame_creation(request)
    }
    /// True if `frame_id` was explicitly destroyed on this display host (used
    /// to surface `HostFrameError::StaleFrame` when a frame is deleted between
    /// routed request mint and Main-thread service).
    fn is_gui_frame_destroyed(&self, _frame_id: FrameId) -> bool {
        false
    }

    /// Retire a display-free GUI startup after an uncaught top-level error.
    /// Recoverable errors inside Lisp must leave the pending startup intact.
    fn fail_pending_gui_startup(&mut self, _error: String) -> bool {
        false
    }

    fn opening_gui_frame_pending(&self) -> bool {
        false
    }
    /// Wait until one-time initial GUI window / GPU startup finishes so a
    /// startup resize's `x-wait-for-event-timeout` measures only the native
    /// ConfigureNotify roundtrip rather than one-time device initialization.
    ///
    /// `map_timeout` bounds how long to wait for an unmapped primary window to
    /// be configured by the compositor (matching GNU's
    /// `pgtk-wait-for-event-timeout` / `x-wait-for-event-timeout`).
    fn wait_for_initial_window_ready(
        &self,
        _map_timeout: std::time::Duration,
    ) -> crate::host_effect::contracts::InitialWindowReadyOutcome {
        crate::host_effect::contracts::InitialWindowReadyOutcome::Ready
    }

    /// Native X11 window ids `(window-id, outer-window-id)` for `frame_id`.
    ///
    /// Only the X11 GUI host knows these; every other host answers `None`, so
    /// the `window-id` / `outer-window-id` frame parameters stay nil.
    fn native_x11_window_ids(&self, _frame_id: FrameId) -> Option<(u64, u64)> {
        None
    }

    /// The monitor that shows the window of `frame_id`, where the window
    /// system reports it. `None` means that the frame's position decides.
    fn gui_frame_monitor(
        &self,
        _frame_id: FrameId,
    ) -> Option<neomacs_display_protocol::monitor::MonitorId> {
        None
    }
    fn destroy_gui_frame(&mut self, _frame_id: FrameId) -> Result<(), String> {
        Ok(())
    }
    fn show_gui_child_frame(&mut self, _frame_id: FrameId) -> Result<(), String> {
        Ok(())
    }
    fn remove_gui_child_frame(&mut self, _frame_id: FrameId) -> Result<(), String> {
        Ok(())
    }
    fn show_popup_menu(&mut self, _menu: PopupMenuRequest) -> Result<(), String> {
        Ok(())
    }
    fn owns_native_menu_tooltips(&self) -> bool {
        false
    }
    fn show_tooltip(
        &mut self,
        _frame: FrameId,
        _request: neomacs_display_protocol::tooltip::TooltipRequest,
    ) -> Result<(), String> {
        Err("native tooltips are not supported by this display host".into())
    }
    fn hide_tooltip(&mut self) -> Result<bool, String> {
        Ok(false)
    }
    fn tooltip_generation(&self) -> Option<neomacs_display_protocol::tooltip::TooltipGeneration> {
        None
    }
    fn popup_menu_visible_rows(&self, _x: f32, _y: f32, _entry_count: usize) -> Option<usize> {
        None
    }
    fn hide_popup_menu(
        &mut self,
        _token: neomacs_display_protocol::menu::MenuToken,
    ) -> Result<(), String> {
        Ok(())
    }
    fn current_primary_window_size(&self) -> Option<GuiFrameHostSize> {
        None
    }
    fn list_font_families(
        &mut self,
        _frame_id: FrameId,
        _drivers: &[neovm_value::font_driver::FontDriverKind],
    ) -> Result<Vec<AvailableFontFamilyName>, String> {
        Ok(Vec::new())
    }
    /// Publish the live inputs of GNU's symbol-font reuse rule so host-side
    /// character font selection applies it before fontset fallback.
    ///
    /// GNU `face_for_char` reads `use-default-font-for-symbols` and
    /// `char-script-table` on every character lookup (src/fontset.c:930-948
    /// at a360712c9d272d950d8d8255ef74570f7e90b7d9) and keeps the ASCII
    /// face's font when the rule fires, opening nothing. The evaluator owns
    /// those globals and the host owns font selection, so the evaluator
    /// publishes them at the same point GNU reads them. Steady state inside
    /// the host is an identity/generation check, as with the layout engine's
    /// copy of the same policy. `None` marks an unreadable table.
    fn synchronize_symbol_font_policy(
        &mut self,
        _use_primary_font: bool,
        _char_script_table: Option<neovm_value::value::Value>,
    ) {
    }
    /// [`Self::synchronize_symbol_font_policy`] with the table already read
    /// by the calling Lisp thread (S3b.1 class 1b-iii): its identity, the
    /// char-table write generation and the `symbol` ranges. A routed request
    /// carries no Lisp value, so a worker computes these before the hop.
    fn synchronize_symbol_font_policy_ranges(&mut self, _policy: SymbolFontPolicyInputs) {}
    /// [`Self::resolve_font_for_char`] with the face's font attributes
    /// already read (S3b.1 class 1b-iii); a routed request carries no face
    /// `Value`. Hosts that implement one implement both.
    fn resolve_font_for_char_query(
        &mut self,
        _query: CharFontQuery,
    ) -> Result<Option<ResolvedFontMatch>, String> {
        Ok(None)
    }
    fn resolve_font_for_char(
        &mut self,
        _request: FontResolveRequest,
    ) -> Result<Option<ResolvedFontMatch>, String> {
        Ok(None)
    }
    /// `device_scale` is FRAME_ID's backing scale, read by the caller from
    /// the frame it resolves for (there is no default).
    fn resolve_frame_font(
        &mut self,
        _frame_id: FrameId,
        _device_scale: neomacs_display_protocol::geometry::DeviceScale,
        _request: FrameFontRequest,
    ) -> Result<Option<ResolvedFrameFont>, String> {
        Ok(None)
    }
    /// [`Self::resolve_frame_font`] with the face's font attributes already
    /// read (S3b.1 class 1b-iv); a routed request carries no face `Value`.
    /// Hosts that implement one implement both.
    fn resolve_frame_font_query(
        &mut self,
        _query: FrameFontQuery,
    ) -> Result<Option<ResolvedFrameFont>, String> {
        Ok(None)
    }
    /// Invalidate host-side face/font selection caches on GNU `(clear-face-cache)`
    /// (`src/xfaces.c:794`).
    fn clear_face_cache(&mut self, _thoroughly: bool) {}
    fn resolve_font_for_spec(
        &mut self,
        _request: FontSpecResolveRequest,
    ) -> Result<Option<ResolvedFontSpecMatch>, String> {
        Ok(None)
    }
    fn list_fonts_for_spec(
        &mut self,
        _query: FontSpecListQuery,
        _prefer: Option<FontSpecListQuery>,
        _maximum: Option<usize>,
        _filter: Option<&mut FontListFilter<'_>>,
    ) -> Result<Vec<ListedFontEntity>, FontListError> {
        Ok(Vec::new())
    }
    fn font_character_coverage(
        &mut self,
        _request: FontCoverageRequest,
    ) -> Result<FontCoverage, String> {
        Ok(FontCoverage::NeedsOpening)
    }
    fn font_glyph_metrics(
        &mut self,
        _request: FontGlyphMetricsRequest,
    ) -> Result<Vec<Option<crate::host_effect::font_host::FontGlyphMetricsRepr>>, String> {
        Err("opened-font glyph metrics are unavailable".to_owned())
    }
    /// GNU `font_pixel_size` for a point size on the selected frame: the
    /// frame's resolution converts points to pixels. `None` when the host has
    /// no window frame (GNU returns 1 for a non-window frame).
    fn font_opening_pixel_size(&mut self, _size: FontOpeningSize) -> Result<Option<u32>, String> {
        Ok(None)
    }
    /// GNU `font_open_entity`: open the exact entity published by the font
    /// catalog at `request.size` and return what it opened. The calling Lisp
    /// thread builds the font object (S3b.1 class 1b-v), so a routed open
    /// carries no `Value`. `None` when the host is not graphical, the handle
    /// is stale, or the driver cannot open that face.
    fn open_font_entity(
        &mut self,
        _request: FontOpenEntityRequest,
    ) -> Result<Option<OpenedFontEntity>, String> {
        Ok(None)
    }
    /// GNU `POINT_TO_PIXEL` for `open-font`'s float size argument: the frame
    /// resolution turns points into an `intmax_t` pixel operand *before* the
    /// zero-to-120 rule.  `None` when the host has no frame resolution.
    fn font_open_point_pixels(&mut self, _points: f64) -> Result<Option<i64>, String> {
        Ok(None)
    }
    fn probe_font_px_metrics(
        &mut self,
        _file: &str,
        _face_index: u32,
        _pixel_size: u32,
        _wght: Option<f32>,
    ) -> Result<Option<FontPxProbeResult>, String> {
        Ok(None)
    }
    fn probe_font_entity_metrics(
        &mut self,
        request: FontEntityMetricsRequest,
    ) -> Result<Option<ResolvedFontEntityMetrics>, String> {
        let Some(file) = request.file.as_ref().and_then(LispString::as_utf8_str) else {
            return Ok(None);
        };
        let weight = request.weight.map(|weight| f32::from(weight.css_weight()));
        let pixel_size = match request.size {
            // No native driver decides here; the file probe opens its
            // smallest size.
            FontOpeningSize::DriverChosen(_) => 0,
            FontOpeningSize::Pixels(size) => size.get(),
            // A file-only adapter has no display resolution. Native hosts
            // must resolve point requests using their own font-sizing policy.
            FontOpeningSize::Points { .. } | FontOpeningSize::NamedDefault { .. } => {
                return Ok(None);
            }
        };
        let metrics = self.probe_font_px_metrics(file, 0, pixel_size, weight)?;
        Ok(metrics.map(|metrics| ResolvedFontEntityMetrics {
            driver_pixel_size: DriverPixelSize::opened_strike(metrics.pixel_size),
            metrics,
            file: request.file,
            capability: None,
        }))
    }
    fn font_otf_capability(
        &mut self,
        _file: &str,
        _face_index: u32,
    ) -> Result<Option<std::sync::Arc<FontOtfCapability>>, String> {
        Ok(None)
    }
    /// Clear host-side font resolution and opened-font metric caches for GNU
    /// `(clear-font-cache)` (`src/font.c:4576`).
    fn clear_font_cache(&mut self) {}
    /// GNU-compatible synchronous image query used by explicit Lisp
    /// primitives such as `image-size`. This may wait for metadata.
    ///
    /// A redisplay walk does not call this while it holds Lisp values. After
    /// the walk returns, redisplay calls it under the F6 reclaim suspension
    /// with short `timeout` slices so the row is kept with the decoded size,
    /// matching GNU `lookup_image`, and quit is polled between slices. A host
    /// with no decoder returns [`image_catalog::ImageSyncResolution::Unsupported`]
    /// and the row keeps the placeholder extent.
    ///
    /// `limit` is the querying frame's resolved `max-image-size`, for the same
    /// reason [`image_catalog::ImageCatalog::lookup`] takes it: GNU
    /// checks the bound in the loader, so a synchronous query must refuse the
    /// same images redisplay refuses.
    fn resolve_image_sync(
        &self,
        _request: &image_catalog::ImageResolveRequest,
        _limit: ImageSizeLimit,
        _timeout: std::time::Duration,
    ) -> image_catalog::ImageSyncResolution {
        image_catalog::ImageSyncResolution::Unsupported
    }
    /// Nonblocking image catalog used by the redisplay walk. After the walk
    /// returns, redisplay sizes cold images through
    /// [`Self::resolve_image_sync`].
    fn image_catalog(&self) -> Option<&dyn image_catalog::ImageCatalog> {
        None
    }
    /// The same catalog as [`Self::image_catalog`], as a shared handle.
    ///
    /// Layout needs to resolve `(image …)` operands inside `(space :align-to …)`
    /// expressions (GNU does this inline with `lookup_image`), but the layout
    /// engine's pixel arithmetic must not hold a borrow of the host. Hosts with
    /// a catalog should return it here as well.
    fn image_catalog_shared(&self) -> Option<std::rc::Rc<dyn image_catalog::ImageCatalog>> {
        None
    }
    /// Called when renderer image-cache state changes, before retained layout
    /// matrices are invalidated. Hosts reconcile decode completion and lost
    /// residency so the rebuild observes one authoritative catalog state.
    fn reconcile_image_catalog_for_media_rebuild(&self, _event: ImageStateEvent) {}
    fn request_video(
        &self,
        _request: VideoResolveRequest,
    ) -> Result<Option<ResolvedVideo>, String> {
        Ok(None)
    }
    /// Create a Lisp-managed video session and return its stable protocol id.
    fn create_video(&self, _request: VideoOpenRequest) -> Result<VideoId, String> {
        Err("video sessions are unsupported by this display host".to_owned())
    }
    /// Apply one typed playback action to a Lisp-managed video session.
    fn control_video(&self, _id: VideoId, _action: PlaybackAction) -> Result<(), String> {
        Err("video sessions are unsupported by this display host".to_owned())
    }
    /// Close a Lisp-managed video session and release its renderer resources.
    fn destroy_video(&self, _id: VideoId) -> Result<(), String> {
        Ok(())
    }
    /// Return one coherent renderer-owned native-video snapshot.
    fn video_diagnostics(&self) -> Result<VideoDiagnostics, String> {
        Err("video diagnostics are unsupported by this display host".to_owned())
    }
    /// Begin a coherent video diagnostics epoch and return only after the
    /// render thread has reset every participating counter. Return the
    /// zero-point snapshot captured by that same render-thread command.
    fn begin_video_measurement_epoch(&self) -> Result<VideoDiagnostics, String> {
        Err("video diagnostics are unsupported by this display host".to_owned())
    }
    fn request_webkit(
        &self,
        _request: WebKitResolveRequest,
    ) -> Result<Option<ResolvedWebKit>, String> {
        Ok(None)
    }
    /// Nonblocking declarative shader-surface resolution used by redisplay
    /// for `(surface :shader …)` display specs. Memoized by request content;
    /// a WGSL validation failure logs and returns `Ok(None)` (redisplay can
    /// not signal), unlike `create_shader_surface` which reports errors to
    /// Lisp synchronously.
    fn request_surface(
        &self,
        _request: SurfaceResolveRequest,
    ) -> Result<Option<ResolvedSurface>, String> {
        Ok(None)
    }
    fn create_webkit_xwidget(
        &self,
        _id: WebViewId,
        _width: u32,
        _height: u32,
    ) -> Result<(), String> {
        Ok(())
    }
    fn load_webkit_xwidget_uri(&self, _id: WebViewId, _uri: LispString) -> Result<(), String> {
        Ok(())
    }
    fn load_webkit_xwidget_html(
        &self,
        _id: WebViewId,
        _html: LispString,
        _base_uri: LispString,
    ) -> Result<(), String> {
        Ok(())
    }
    fn goto_webkit_xwidget_history(
        &self,
        _id: WebViewId,
        _nav: crate::host_effect::xwidget_host::WebkitHistoryNav,
    ) -> Result<(), String> {
        Ok(())
    }
    fn zoom_webkit_xwidget(
        &self,
        _id: WebViewId,
        _delta: crate::host_effect::xwidget_host::XwidgetZoomDelta,
    ) -> Result<(), String> {
        Ok(())
    }
    fn stop_webkit_xwidget_loading(&self, _id: WebViewId) -> Result<(), String> {
        Ok(())
    }
    fn find_webkit_xwidget(
        &self,
        _id: WebViewId,
        _action: crate::host_effect::xwidget_host::XwidgetFindAction,
    ) -> Result<(), String> {
        Ok(())
    }
    fn set_webkit_xwidget_cookie_storage_file(
        &self,
        _id: WebViewId,
        _file: LispString,
    ) -> Result<(), String> {
        Ok(())
    }
    fn perform_xwidget_lispy_event(
        &self,
        _id: WebViewId,
        _key: crate::host_effect::xwidget_host::XwidgetSyntheticKey,
    ) -> Result<(), String> {
        Ok(())
    }
    fn execute_webkit_xwidget_script(
        &self,
        _id: WebViewId,
        _request: XwidgetScriptRequestId,
        _script: LispString,
    ) -> Result<(), String> {
        Ok(())
    }
    fn resize_webkit_xwidget(
        &self,
        _id: WebViewId,
        _width: u32,
        _height: u32,
    ) -> Result<(), String> {
        Ok(())
    }
    fn destroy_webkit_xwidget(&self, _id: WebViewId) -> Result<(), String> {
        Ok(())
    }
    /// Validate and create a shader surface, returning its host-allocated id.
    /// WGSL validation happens synchronously so `neomacs-surface-create` can
    /// signal compile errors as Lisp errors.
    fn create_shader_surface(&self, _request: ShaderSurfaceCreateRequest) -> Result<u32, String> {
        Err("shader surfaces are unsupported by this display host".to_owned())
    }
    fn set_shader_surface_uniform(
        &self,
        _id: u32,
        _name: &str,
        _value: [f32; 4],
    ) -> Result<(), String> {
        Ok(())
    }
    /// Install (Some source with its user uniforms in slot order, validated
    /// synchronously) or remove (None) the full-frame post shader.
    fn set_frame_shader(
        &self,
        _source: Option<(String, ShaderSurfaceLanguage, Vec<ShaderSurfaceUniformInit>)>,
    ) -> Result<(), String> {
        Err("frame shaders are unsupported by this display host".to_owned())
    }
    /// Update one named uniform on the installed full-frame post shader
    /// (cheap; no recompile). Errors when no frame shader is installed.
    fn set_frame_shader_uniform(&self, _name: &str, _value: [f32; 4]) -> Result<(), String> {
        Err("frame shaders are unsupported by this display host".to_owned())
    }
    fn destroy_shader_surface(&self, _id: u32) -> Result<(), String> {
        Ok(())
    }
    fn create_terminal(&self, _request: TerminalCreateRequest) -> Result<TerminalId, String> {
        Err("neo-term is unsupported by this display host".to_owned())
    }
    fn write_terminal(&self, _id: TerminalId, _data: Vec<u8>) -> Result<(), String> {
        Err("neo-term is unsupported by this display host".to_owned())
    }
    fn resize_terminal(&self, _id: TerminalId, _size: TerminalGridSize) -> Result<(), String> {
        Err("neo-term is unsupported by this display host".to_owned())
    }
    fn destroy_terminal(&self, _id: TerminalId) -> Result<(), String> {
        Err("neo-term is unsupported by this display host".to_owned())
    }
    fn set_floating_terminal(
        &self,
        _id: TerminalId,
        _placement: TerminalFloatPlacement,
    ) -> Result<(), String> {
        Err("neo-term is unsupported by this display host".to_owned())
    }
    fn terminal_text(&self, _id: TerminalId) -> Result<Option<String>, String> {
        Err("neo-term is unsupported by this display host".to_owned())
    }
    fn set_visual_config(
        &mut self,
        _config: neomacs_display_protocol::VisualConfig,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Toggle the render thread's scroll-position indicators and
    /// active-window focus ring.
    fn set_scroll_indicators(&mut self, _enabled: bool) -> Result<(), String> {
        Ok(())
    }
    /// Set the renderer's extra line and letter spacing in logical pixels.
    fn set_extra_spacing(
        &mut self,
        _line_spacing: f32,
        _letter_spacing: f32,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Mirror GNU's live `ns-confirm-quit` value to the native application.
    /// This scalar crosses threads; native callbacks must never read Lisp state.
    fn set_ns_confirm_quit(&mut self, _enabled: bool) {}

    /// Publish the compiled NS modifier policy to the display backend.
    ///
    /// GNU's `nsterm.m` reads `ns-command-modifier' and friends at every
    /// `keyDown:'; a winit backend cannot read Lisp per event, so Lisp
    /// compiles the policy once per change (`add-variable-watcher' in
    /// `lisp/term/neo-win.el') and ships it here.  The conservative default
    /// keeps test and TTY hosts honest: they carry no modifier policy, and
    /// the render thread keeps cooking with GNU's compiled-in defaults.
    fn set_modifier_policy(
        &mut self,
        _policy: neomacs_display_protocol::modifier_policy::ModifierPolicy,
    ) -> Result<(), String> {
        Ok(())
    }
    /// The display rebuilt its GPU state after a device loss
    /// (`keyboard::InputEvent::DisplayReset`). Hosts drop every memo of
    /// renderer-resident media (so redisplay re-creates it), re-upload
    /// images, and re-send the frame shader. The caller then forces a full
    /// redisplay.
    fn display_reset(&self) {}
    /// Debug-only hook behind the hidden `neomacs--debug-lose-device`
    /// builtin: ask the display to simulate a GPU device loss so the whole
    /// recovery path can be exercised against a healthy device.
    fn debug_lose_device(&self) {}
    /// Capture the render thread's live last-presented display/cursor debug
    /// state as serialized JSON without forcing a fresh redisplay.
    fn capture_display_debug_state(&self) -> Result<String, String> {
        Err("live GUI display debug capture is unavailable on this display host".to_owned())
    }
}

/// Typed request crossing from frame-local face state into native font
/// selection. The embedded face carries style; `size` is its sole sizing
/// authority and therefore cannot disagree with `Face::height`.
#[derive(Clone, Debug)]
pub struct FrameFontRequest {
    face: Face,
    size: FrameFontSize,
    frame_fontsize: Option<PositiveFontScalar>,
    selection: FrameFontSelection,
    /// The `face-font-rescale-alist` binding at this open.
    rescale_rules: std::sync::Arc<super::data::font_rescale::FontRescaleRules>,
}

/// Face attributes are preferences; an explicit font specification constrains
/// native discovery. GNU only permits an unconstrained family pass for the
/// former (`font_find_for_lface`, font.c).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameFontSelection {
    FacePreferences,
    FontSpecification,
}

impl FrameFontRequest {
    /// Attach the live `face-font-rescale-alist` binding captured at the
    /// caller's Lisp boundary.
    pub fn with_rescale_rules(
        mut self,
        rules: std::sync::Arc<super::data::font_rescale::FontRescaleRules>,
    ) -> Self {
        self.rescale_rules = rules;
        self
    }

    pub fn rescale_rules(&self) -> &std::sync::Arc<super::data::font_rescale::FontRescaleRules> {
        &self.rescale_rules
    }

    pub fn from_face(mut face: Face) -> Self {
        let size = face
            .height
            .take()
            .and_then(FrameFontSize::from_face_height)
            .unwrap_or(FrameFontSize::Default);
        Self {
            face,
            size,
            frame_fontsize: None,
            selection: FrameFontSelection::FacePreferences,
            rescale_rules: std::sync::Arc::new(Default::default()),
        }
    }

    pub fn with_size(mut face: Face, size: FrameFontSize) -> Self {
        face.height = None;
        Self {
            face,
            size,
            frame_fontsize: None,
            selection: FrameFontSelection::FacePreferences,
            rescale_rules: std::sync::Arc::new(Default::default()),
        }
    }

    /// Attach the frame's positive `fontsize` parameter for frontends (GNU
    /// Cocoa/NS) whose unsized font specifications fall back to it.
    pub fn with_frame_fontsize(mut self, frame_fontsize: Option<PositiveFontScalar>) -> Self {
        self.frame_fontsize = frame_fontsize;
        self
    }

    /// GNU `font_load_for_lface (f, LFACE, spec)` (`src/font.c:3384-3427`):
    /// every slot SPEC leaves unspecified comes from LFACE, and a spec
    /// without a size uses LFACE's `:height`. The request is built from the
    /// spec alone, so this fills the lface context the frame op
    /// ([`FrameFontRequest::from_face`]) turns into `FrameFontSize`.
    pub fn with_lface(mut self, lface: &Face) -> Self {
        if self.face.family.is_none() {
            self.face.family = lface.family;
        }
        if self.face.foundry.is_none() {
            self.face.foundry = lface.foundry;
        }
        if self.face.weight.is_none() {
            self.face.weight = lface.weight;
        }
        if self.face.slant.is_none() {
            self.face.slant = lface.slant;
        }
        if self.face.width.is_none() {
            self.face.width = lface.width;
        }
        if matches!(self.size, FrameFontSize::Default) {
            if let Some(size) = lface
                .height
                .clone()
                .and_then(FrameFontSize::from_face_height)
            {
                self.size = size;
            }
        }
        self
    }

    pub fn for_font_specification(mut self) -> Self {
        self.selection = FrameFontSelection::FontSpecification;
        self
    }

    pub const fn selection(&self) -> FrameFontSelection {
        self.selection
    }

    pub const fn face(&self) -> &Face {
        &self.face
    }

    pub const fn size(&self) -> FrameFontSize {
        self.size
    }

    pub const fn frame_fontsize(&self) -> Option<PositiveFontScalar> {
        self.frame_fontsize
    }
}
