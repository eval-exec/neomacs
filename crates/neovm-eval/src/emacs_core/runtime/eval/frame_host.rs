//! GUI frame native-window changes from any owner (S3b.1 class 2).
//!
//! GNU runs `set-frame-position`, `make-frame-visible`, `x-focus-frame`,
//! frame parameter changes and the rest on whichever thread calls them
//! (frame.c, xfns.c, xterm.c have no thread test). The Lisp frame model is
//! World state and every owner updates it as main does; only the native
//! window call needs the display host, which main holds:
//!
//! - an owner holding the display host (main) calls it directly;
//! - a Green worker in a hosted session sends a typed [`FrameHostRequest`]
//!   over the C4b host-service hop, which main serves even while parked;
//! - an owner with no host and no hosted session has no native window to
//!   change (unchanged: the model-only behaviour of an unhosted session).
//!
//! The host half is a plain function of `&mut dyn DisplayHost` and the
//! request (a signature guard below keeps a `Context`, Lisp and `Value`
//! out of it). A host refusal is the direct body's `(error MESSAGE)`.

use super::Context;
use super::green::ThreadKey;
use super::protocol::{
    DisplayHost, GuiFrameFocusActivation, GuiFrameFocusTarget, OpeningGuiFrameClaim,
    OpeningGuiFrameToken,
};
pub use crate::host_effect::frame_host::{
    FrameAppearanceMode, FrameFocusActivation, FrameFocusTarget, FrameFullscreenMode,
    FrameHostReply, FrameHostRequest, FrameIconRequest, FrameVisibilityMode,
    GraphicalDisplayIdentityPayload, GuiFrameResize, InitialGuiDefaultsReply,
    PrepareInitialGuiFrameReply, SharedHandle, WindowsStandardIcon,
};
use neovm_value::display_vocab::{FrameFullscreen, FrameId, FrameVisibility};
use neovm_value::error::{Flow, signal};
use neovm_value::value::Value;

/// Non-borrowing host-routing classification of the current [`Context`]
/// (`PARALLEL-IN-HOSTED-r6` §2.3).
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostRouteTier {
    /// Main thread with local `DisplayHost` (accessed via `with_local_display_host`
    /// or `local_display_host_ref`).
    LocalMain,
    /// Hosted Green Baton worker routing through Main's `DisplayHost`.
    RoutedGreen(ThreadKey),
    /// Hosted parallel owner (holding a `SerialTurn`) routing through Main's
    /// `DisplayHost`.
    RoutedParallel(ThreadKey),
    /// Batch / non-hosted session with no display host.
    NoHost,
}

impl HostRouteTier {
    /// True when the local `DisplayHost` lives on this OS thread (Main).
    #[inline]
    pub const fn is_local(self) -> bool {
        matches!(self, Self::LocalMain)
    }

    /// True when host operations from this owner route across the host-service
    /// hop to Main (either a Green Baton worker or a parallel owner).
    #[inline]
    pub const fn is_routed(self) -> bool {
        matches!(self, Self::RoutedGreen(_) | Self::RoutedParallel(_))
    }

    /// True when a `DisplayHost` exists in this session (locally or routed).
    #[inline]
    pub const fn has_host(self) -> bool {
        !matches!(self, Self::NoHost)
    }
}

/// Host-side frame error surfaced when a frame targeted by a routed request is
/// deleted between request mint and Main-thread service (`PARALLEL-IN-HOSTED-r6`
/// §2.5.2; distinct from VM's `EngineFault::StaleFrame`).
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostFrameError {
    /// Frame `id` was destroyed before Main served the host request.
    StaleFrame(u64),
}

impl std::fmt::Display for HostFrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StaleFrame(id) => {
                write!(f, "Frame {id} was deleted before host service ran")
            }
        }
    }
}

impl std::error::Error for HostFrameError {}

/// RAII guard restoring `Context::display_host` after a scoped
/// [`Context::with_local_display_host`] call (including across Rust panics).
struct LocalDisplayHostGuard<'a> {
    ctx: &'a mut Context,
    host: Option<Box<dyn DisplayHost>>,
}

impl Drop for LocalDisplayHostGuard<'_> {
    fn drop(&mut self) {
        if let Some(host) = self.host.take() {
            debug_assert!(
                self.ctx.display_host.is_none(),
                "display_host replaced while LocalDisplayHostGuard was active"
            );
            self.ctx.display_host = Some(host);
        }
    }
}

/// The host half: exactly the host call the direct body makes.
pub(crate) fn perform_frame_host(
    host: &mut dyn DisplayHost,
    request: FrameHostRequest,
) -> FrameHostReply {
    if let Some(frame) = request.live_target_frame_id()
        && host.is_gui_frame_destroyed(FrameId(frame))
    {
        return FrameHostReply::StaleFrame(frame);
    }
    let result = match request {
        FrameHostRequest::Position { frame, placement } => {
            host.set_gui_frame_position(FrameId(frame), placement)
        }
        FrameHostRequest::Undecorated { frame, undecorated } => {
            host.set_gui_frame_undecorated(FrameId(frame), undecorated)
        }
        FrameHostRequest::Appearance { frame, appearance } => {
            host.set_gui_frame_appearance(FrameId(frame), appearance.into())
        }
        FrameHostRequest::TransparentTitlebar { frame, transparent } => {
            host.set_gui_frame_transparent_titlebar(FrameId(frame), transparent)
        }
        FrameHostRequest::PointerVisible { frame, visible } => {
            host.set_gui_frame_pointer_visible(FrameId(frame), visible)
        }
        FrameHostRequest::RingBell { frame, style } => host.ring_gui_bell(FrameId(frame), style),
        FrameHostRequest::SetNsSettings(snapshot) => host.set_ns_settings(snapshot),
        FrameHostRequest::Fullscreen {
            frame,
            fullscreen,
            style,
        } => host.set_gui_frame_fullscreen(FrameId(frame), fullscreen_from_mode(fullscreen), style),
        FrameHostRequest::Visibility { frame, visibility } => {
            host.set_gui_frame_visibility(FrameId(frame), visibility_from_mode(visibility))
        }
        FrameHostRequest::ShowChild { frame } => host.show_gui_child_frame(FrameId(frame)),
        FrameHostRequest::RemoveChild { frame } => host.remove_gui_child_frame(FrameId(frame)),
        FrameHostRequest::Focus { target, activation } => host.focus_gui_frame(
            match target {
                FrameFocusTarget::TopLevel { frame } => {
                    GuiFrameFocusTarget::TopLevel(FrameId(frame))
                }
                FrameFocusTarget::Child {
                    root_frame,
                    child_frame,
                } => GuiFrameFocusTarget::Child {
                    root_frame: FrameId(root_frame),
                    child_frame: FrameId(child_frame),
                },
            },
            match activation {
                FrameFocusActivation::Activate => GuiFrameFocusActivation::Activate,
                FrameFocusActivation::ActivateNoRaise => GuiFrameFocusActivation::ActivateNoRaise,
                FrameFocusActivation::KeyWindowOnly => GuiFrameFocusActivation::KeyWindowOnly,
                FrameFocusActivation::LogicalOnly => GuiFrameFocusActivation::LogicalOnly,
            },
        ),
        FrameHostRequest::FocusRedirects(redirects) => host.set_gui_frame_focus_redirects(
            redirects
                .into_iter()
                .map(|(frame, target)| (FrameId(frame), target.map(FrameId)))
                .collect(),
        ),
        FrameHostRequest::Alpha {
            frame,
            alpha_bits,
            limit_bits,
        } => host.set_gui_frame_alpha(
            FrameId(frame),
            alpha_bits.map(f32::from_bits),
            f32::from_bits(limit_bits),
        ),
        FrameHostRequest::Resize(resize) => host.resize_gui_frame(gui_frame_request(resize)),
        FrameHostRequest::RetireAlpha { frame } => host.retire_gui_frame_alpha(FrameId(frame)),
        FrameHostRequest::Destroy { frame } => host.destroy_gui_frame(FrameId(frame)),
        FrameHostRequest::SetResourceDatabase(resources) => {
            host.set_gui_resource_database(&resources);
            Ok(())
        }
        FrameHostRequest::SetWindowIdentity { name, class } => {
            host.set_gui_window_identity(&name, &class);
            Ok(())
        }
        FrameHostRequest::SetTitle {
            frame,
            title_multibyte,
            title,
        } => {
            let title = if title_multibyte {
                neovm_value::heap_types::LispString::from_emacs_bytes(title)
            } else {
                neovm_value::heap_types::LispString::from_unibyte(title)
            };
            host.set_gui_frame_title(
                FrameId(frame),
                title,
                crate::emacs_core::eval::TitleBarFile::Unchanged,
            )
        }
        FrameHostRequest::SetIcon { frame, icon } => host.set_gui_frame_icon(FrameId(frame), icon),
        FrameHostRequest::Realize(resize) => {
            let claim = resize.opening_claim.map(OpeningGuiFrameToken::new);
            host.realize_gui_frame_with_claim(gui_frame_request(resize), claim)
        }
        FrameHostRequest::FinishGuiFrameCreation(resize) => {
            let claim = resize.opening_claim.map(OpeningGuiFrameToken::new);
            host.finish_gui_frame_creation_with_claim(gui_frame_request(resize), claim)
        }
        FrameHostRequest::GeometryHints { frame, hints } => {
            host.set_gui_frame_geometry_hints(FrameId(frame), geometry_hints_from(hints))
        }
        FrameHostRequest::NativeWindowIds { frame } => {
            return FrameHostReply::NativeWindowIds(host.native_x11_window_ids(FrameId(frame)));
        }
        FrameHostRequest::FrameMonitor { frame } => {
            return FrameHostReply::FrameMonitor(host.gui_frame_monitor(FrameId(frame)));
        }
        FrameHostRequest::OpeningFramePending => {
            return FrameHostReply::Pending(host.opening_gui_frame_pending());
        }
        FrameHostRequest::WaitForInitialWindowReady { map_timeout } => {
            return FrameHostReply::InitialWindowReady(
                host.wait_for_initial_window_ready(map_timeout),
            );
        }
        FrameHostRequest::PrimaryWindowSize => {
            return FrameHostReply::Size(
                host.current_primary_window_size()
                    .map(|size| (size.width, size.height)),
            );
        }
        FrameHostRequest::GraphicalConnectionIdentity { display } => {
            return match host.graphical_connection_identity(display.as_deref()) {
                Ok(identity) => FrameHostReply::ConnectionIdentity(
                    identity.map(crate::host_effect::encoded::encode_shared_handle),
                ),
                Err(message) => FrameHostReply::HostError(message),
            };
        }
        FrameHostRequest::PrepareInitialGuiFrame {
            claim_opening,
            need_defaults_if_not_claimed,
        } => {
            let encode_defaults =
                |defaults: Option<super::protocol::InitialGuiFrameDefaults>| -> Result<Option<InitialGuiDefaultsReply>, String> {
                    match defaults {
                        Some(defaults) => {
                            let wire =
                                super::font_host::FrameFontMatchWire::from_resolved(&defaults.font);
                            let font = crate::host_effect::encoded::encode(&wire)?;
                            Ok(Some(InitialGuiDefaultsReply {
                                display: crate::host_effect::encoded::encode_shared_handle(
                                    defaults.display,
                                ),
                                font,
                                width: defaults.size.width,
                                height: defaults.size.height,
                            }))
                        }
                        None => Ok(None),
                    }
                };
            return match host
                .prepare_or_claim_initial_gui_frame(claim_opening, need_defaults_if_not_claimed)
            {
                Ok(OpeningGuiFrameClaim::Claimed {
                    token,
                    defaults,
                    primary_size,
                }) => match encode_defaults(defaults) {
                    Ok(defaults) => FrameHostReply::InitialGuiFramePrepared(
                        PrepareInitialGuiFrameReply::Claimed {
                            token: token.raw(),
                            defaults,
                            primary_size: primary_size.map(|s| (s.width, s.height)),
                        },
                    ),
                    Err(message) => {
                        host.release_opening_gui_frame_claim(token);
                        FrameHostReply::HostError(message)
                    }
                },
                Ok(OpeningGuiFrameClaim::NotClaimed {
                    defaults,
                    primary_size,
                }) => match encode_defaults(defaults) {
                    Ok(defaults) => FrameHostReply::InitialGuiFramePrepared(
                        PrepareInitialGuiFrameReply::NotClaimed {
                            defaults,
                            primary_size: primary_size.map(|s| (s.width, s.height)),
                        },
                    ),
                    Err(message) => FrameHostReply::HostError(message),
                },
                Err(message) => FrameHostReply::HostError(message),
            };
        }
        FrameHostRequest::ReleaseOpeningGuiFrameClaim { token } => {
            host.release_opening_gui_frame_claim(OpeningGuiFrameToken::new(token));
            Ok(())
        }
        FrameHostRequest::SetVisualConfig(encoded) => crate::host_effect::encoded::decode(&encoded)
            .and_then(|config| host.set_visual_config(config)),
        FrameHostRequest::SetScrollIndicators(enabled) => host.set_scroll_indicators(enabled),
        FrameHostRequest::SetExtraSpacing {
            line_spacing_bits,
            letter_spacing_bits,
        } => host.set_extra_spacing(
            f32::from_bits(line_spacing_bits),
            f32::from_bits(letter_spacing_bits),
        ),
        FrameHostRequest::SetModifierPolicy(encoded) => {
            crate::host_effect::encoded::decode(&encoded)
                .and_then(|policy| host.set_modifier_policy(policy))
        }
        FrameHostRequest::CreateShaderSurface(encoded) => {
            return match crate::host_effect::encoded::decode(&encoded)
                .and_then(|request| host.create_shader_surface(request))
            {
                Ok(id) => FrameHostReply::SurfaceId(id),
                Err(message) => FrameHostReply::HostError(message),
            };
        }
        FrameHostRequest::SetShaderSurfaceUniform {
            id,
            name,
            value_bits,
        } => host.set_shader_surface_uniform(id, &name, value_bits.map(f32::from_bits)),
        FrameHostRequest::DestroyShaderSurface(id) => host.destroy_shader_surface(id),
    };
    match result {
        Ok(()) => FrameHostReply::Done,
        Err(message) => FrameHostReply::HostError(message),
    }
}

/// Signature guard (S3b.1 note b): the host half names only the host and the
/// plain request; a `Context`, Lisp callback or `Value` fails to compile.
const _: fn(&mut dyn DisplayHost, FrameHostRequest) -> FrameHostReply = perform_frame_host;

static_assertions::assert_impl_all!(FrameHostRequest: Send, Clone);
static_assertions::assert_impl_all!(FrameHostReply: Send, Clone);

pub fn fullscreen_mode(fullscreen: FrameFullscreen) -> FrameFullscreenMode {
    match fullscreen {
        FrameFullscreen::Windowed => FrameFullscreenMode::Windowed,
        FrameFullscreen::Fullboth => FrameFullscreenMode::Fullboth,
        FrameFullscreen::Fullscreen => FrameFullscreenMode::Fullscreen,
        FrameFullscreen::Fullwidth => FrameFullscreenMode::Fullwidth,
        FrameFullscreen::Fullheight => FrameFullscreenMode::Fullheight,
        FrameFullscreen::Maximized => FrameFullscreenMode::Maximized,
    }
}

fn fullscreen_from_mode(mode: FrameFullscreenMode) -> FrameFullscreen {
    match mode {
        FrameFullscreenMode::Windowed => FrameFullscreen::Windowed,
        FrameFullscreenMode::Fullboth => FrameFullscreen::Fullboth,
        FrameFullscreenMode::Fullscreen => FrameFullscreen::Fullscreen,
        FrameFullscreenMode::Fullwidth => FrameFullscreen::Fullwidth,
        FrameFullscreenMode::Fullheight => FrameFullscreen::Fullheight,
        FrameFullscreenMode::Maximized => FrameFullscreen::Maximized,
    }
}

pub fn visibility_mode(visibility: FrameVisibility) -> FrameVisibilityMode {
    match visibility {
        FrameVisibility::Visible => FrameVisibilityMode::Visible,
        FrameVisibility::Iconified => FrameVisibilityMode::Iconified,
        FrameVisibility::Invisible => FrameVisibilityMode::Invisible,
    }
}

impl From<neomacs_display_protocol::NativeWindowAppearance> for FrameAppearanceMode {
    fn from(appearance: neomacs_display_protocol::NativeWindowAppearance) -> Self {
        match appearance {
            neomacs_display_protocol::NativeWindowAppearance::System => Self::System,
            neomacs_display_protocol::NativeWindowAppearance::Light => Self::Light,
            neomacs_display_protocol::NativeWindowAppearance::Dark => Self::Dark,
        }
    }
}

impl From<FrameAppearanceMode> for neomacs_display_protocol::NativeWindowAppearance {
    fn from(mode: FrameAppearanceMode) -> Self {
        match mode {
            FrameAppearanceMode::System => Self::System,
            FrameAppearanceMode::Light => Self::Light,
            FrameAppearanceMode::Dark => Self::Dark,
        }
    }
}

fn visibility_from_mode(mode: FrameVisibilityMode) -> FrameVisibility {
    match mode {
        FrameVisibilityMode::Visible => FrameVisibility::Visible,
        FrameVisibilityMode::Iconified => FrameVisibility::Iconified,
        FrameVisibilityMode::Invisible => FrameVisibility::Invisible,
    }
}

/// The plain image of REQUEST for the host-service boundary.
pub fn resize_request(request: super::GuiFrameHostRequest) -> FrameHostRequest {
    FrameHostRequest::Resize(gui_frame_resize(request))
}

/// REQUEST as a new frame's realization (S3b.1 class 3b).
pub fn realize_request(
    request: super::GuiFrameHostRequest,
    opening_claim: Option<OpeningGuiFrameToken>,
) -> FrameHostRequest {
    FrameHostRequest::Realize(gui_frame_resize_with_claim(request, opening_claim))
}

/// FRAME's native window TITLE as a host request (GNU `x_set_name` / `x_set_title`).
pub fn set_title_request(
    frame: FrameId,
    title: neovm_value::heap_types::LispString,
) -> FrameHostRequest {
    FrameHostRequest::SetTitle {
        frame: frame.0,
        title_multibyte: title.is_multibyte(),
        title: title.as_bytes().to_vec(),
    }
}

/// FRAME's native window icon as a host request (GNU `x_set_icon_type`).
pub fn set_icon_request(frame: FrameId, icon: FrameIconRequest) -> FrameHostRequest {
    FrameHostRequest::SetIcon {
        frame: frame.0,
        icon,
    }
}

/// A `VisualConfig` snapshot as a host request (S3b.1 class 7b).
pub fn set_visual_config_request(
    config: &neomacs_display_protocol::VisualConfig,
) -> Result<FrameHostRequest, String> {
    crate::host_effect::encoded::encode(config).map(FrameHostRequest::SetVisualConfig)
}

/// Scroll-indicator toggle as a host request (S3b.1 class 7b).
pub fn set_scroll_indicators_request(enabled: bool) -> FrameHostRequest {
    FrameHostRequest::SetScrollIndicators(enabled)
}

/// Extra line/letter spacing as a host request (S3b.1 class 7b).
pub fn set_extra_spacing_request(line_spacing: f32, letter_spacing: f32) -> FrameHostRequest {
    FrameHostRequest::SetExtraSpacing {
        line_spacing_bits: line_spacing.to_bits(),
        letter_spacing_bits: letter_spacing.to_bits(),
    }
}

/// A compiled `ModifierPolicy` as a host request (S3b.1 class 7b).
pub fn set_modifier_policy_request(
    policy: &neomacs_display_protocol::ModifierPolicy,
) -> Result<FrameHostRequest, String> {
    crate::host_effect::encoded::encode(policy).map(FrameHostRequest::SetModifierPolicy)
}

/// A shader-surface uniform update as a host request (S3b.1 class 7b).
pub fn set_shader_surface_uniform_request(
    id: u32,
    name: String,
    value: [f32; 4],
) -> FrameHostRequest {
    FrameHostRequest::SetShaderSurfaceUniform {
        id,
        name,
        value_bits: value.map(f32::to_bits),
    }
}

/// A shader-surface destruction as a host request (S3b.1 class 7b).
pub fn destroy_shader_surface_request(id: u32) -> FrameHostRequest {
    FrameHostRequest::DestroyShaderSurface(id)
}

/// FRAME's size HINTS as a host request (S3b.1 class 3b).
pub fn geometry_hints_request(
    frame: FrameId,
    hints: neovm_edit::emacs_core::display_metrics::GuiFrameGeometryHints,
) -> FrameHostRequest {
    FrameHostRequest::GeometryHints {
        frame: frame.0,
        hints: geometry_hints_repr(hints),
    }
}

fn geometry_hints_repr(
    hints: neovm_edit::emacs_core::display_metrics::GuiFrameGeometryHints,
) -> [u32; 6] {
    [
        hints.base_width,
        hints.base_height,
        hints.min_width,
        hints.min_height,
        hints.width_inc,
        hints.height_inc,
    ]
}

fn geometry_hints_from(
    [
        base_width,
        base_height,
        min_width,
        min_height,
        width_inc,
        height_inc,
    ]: [u32; 6],
) -> neovm_edit::emacs_core::display_metrics::GuiFrameGeometryHints {
    neovm_edit::emacs_core::display_metrics::GuiFrameGeometryHints {
        base_width,
        base_height,
        min_width,
        min_height,
        width_inc,
        height_inc,
    }
}

fn gui_frame_resize(request: super::GuiFrameHostRequest) -> GuiFrameResize {
    gui_frame_resize_with_claim(request, None)
}

fn gui_frame_resize_with_claim(
    request: super::GuiFrameHostRequest,
    opening_claim: Option<OpeningGuiFrameToken>,
) -> GuiFrameResize {
    let hints = request.geometry_hints;
    GuiFrameResize {
        frame: request.frame_id.0,
        resize_request_id: request.resize_request_id.map(|id| id.get()),
        width: request.width,
        height: request.height,
        title_multibyte: request.title.is_multibyte(),
        title: request.title.as_bytes().to_vec(),
        geometry_hints: [
            hints.base_width,
            hints.base_height,
            hints.min_width,
            hints.min_height,
            hints.width_inc,
            hints.height_inc,
        ],
        visibility: visibility_mode(request.visibility),
        decorated: request.decorated,
        override_redirect: request.override_redirect,
        fullscreen: request.fullscreen.map(fullscreen_mode),
        fullscreen_style: request.fullscreen_style,
        background: request
            .background
            .map(super::InitialFrameBackground::to_rgba_bytes),
        opening_claim: opening_claim.map(OpeningGuiFrameToken::raw),
    }
}

fn gui_frame_request(resize: GuiFrameResize) -> super::GuiFrameHostRequest {
    let [
        base_width,
        base_height,
        min_width,
        min_height,
        width_inc,
        height_inc,
    ] = resize.geometry_hints;
    super::GuiFrameHostRequest {
        frame_id: FrameId(resize.frame),
        resize_request_id: resize
            .resize_request_id
            .and_then(neovm_value::display_vocab::GuiResizeRequestId::new),
        width: resize.width,
        height: resize.height,
        title: if resize.title_multibyte {
            neovm_value::heap_types::LispString::from_emacs_bytes(resize.title)
        } else {
            neovm_value::heap_types::LispString::from_unibyte(resize.title)
        },
        geometry_hints: neovm_edit::emacs_core::display_metrics::GuiFrameGeometryHints {
            base_width,
            base_height,
            min_width,
            min_height,
            width_inc,
            height_inc,
        },
        visibility: visibility_from_mode(resize.visibility),
        decorated: resize.decorated,
        override_redirect: resize.override_redirect,
        fullscreen: resize.fullscreen.map(fullscreen_from_mode),
        fullscreen_style: resize.fullscreen_style,
        background: resize
            .background
            .map(super::InitialFrameBackground::from_rgba_bytes),
    }
}

/// What the display host says about a graphical connection name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionAdmission {
    /// The host has that connection, carrying its shared native identity handle.
    Admitted(neomacs_display_protocol::GraphicalDisplayIdentity),
    /// The host hosts no graphical connection.
    NoConnection,
    /// The host refuses the name.
    Refused(String),
    /// No display host and no hosted session.
    NoHost,
}

/// Where a frame host call ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameHostOutcome {
    /// The host method ran (directly or over the hop) and succeeded.
    Ran,
    /// No display host and no hosted session: no native window to change.
    NoHost,
}

impl Context {
    /// Send the current NS window variables with a monotonic publication
    /// revision (`src/nsterm.m:8958`).
    pub fn publish_ns_settings(&mut self) -> Result<(), Flow> {
        use crate::platform_surface::{PlatformSurface, platform_surface};
        if platform_surface() == PlatformSurface::Ns {
            let snapshot =
                neomacs_display_protocol::NsSettingsSnapshot::capture(self.ns_settings());
            self.frame_host(FrameHostRequest::SetNsSettings(snapshot))?;
        }
        Ok(())
    }

    /// Classify how this owner reaches the session's `DisplayHost` without
    /// borrowing `self` (`PARALLEL-IN-HOSTED-r6` §2.3).
    #[doc(hidden)]
    #[inline]
    pub fn host_route_tier(&self) -> HostRouteTier {
        if self.display_host.is_some() {
            HostRouteTier::LocalMain
        } else if self.in_hosted_green_session() {
            if let Some(owner) = super::parallel_entry::thread_control::active_serial_park_key(self)
            {
                HostRouteTier::RoutedParallel(owner)
            } else if let Some(key) = self.green_key()
                && key != ThreadKey::Main
            {
                HostRouteTier::RoutedGreen(key)
            } else {
                HostRouteTier::NoHost
            }
        } else {
            HostRouteTier::NoHost
        }
    }

    /// True when this session has a live `DisplayHost` (locally on Main, or
    /// routed from a Green worker or parallel owner).
    #[doc(hidden)]
    #[inline]
    pub fn has_hosted_display_session(&self) -> bool {
        self.host_route_tier().has_host()
    }

    /// Scoped access to Main's local `&mut dyn DisplayHost` alongside `&mut Self`
    /// (`PARALLEL-IN-HOSTED-r6` §2.3). Temporarily takes the private
    /// `display_host` and restores it via a drop guard, returning `None` off-Main
    /// or in unhosted sessions.
    #[doc(hidden)]
    pub fn with_local_display_host<R>(
        &mut self,
        f: impl FnOnce(&mut Self, &mut (dyn DisplayHost + 'static)) -> R,
    ) -> Option<R> {
        let host = self.display_host.take()?;
        let mut guard = LocalDisplayHostGuard {
            ctx: self,
            host: Some(host),
        };
        let host_ref = guard.host.as_deref_mut().expect("host present in guard");
        Some(f(guard.ctx, host_ref))
    }

    /// Central F6 blocking-wait RAII wrapper for `DisplayHost` calls on
    /// `HostRouteTier::LocalMain` that may block on the GUI/renderer/platform
    /// thread (`wait_for_initial_window_ready`, `resolve_image_sync`,
    /// clipboard replies, macOS file panels).
    ///
    /// Disjointly borrows `self.reclaim_participant` (suspending to
    /// `EPOCH_INACTIVE` with RAII restore across unwind) and
    /// `self.display_host` without exposing `&mut Context` to the unpinned
    /// closure. Returns `None` when no local `DisplayHost` is installed.
    #[doc(hidden)]
    #[inline]
    pub fn with_reclaim_suspended_for_display_host<R>(
        &mut self,
        site: &'static str,
        f: impl FnOnce(&mut (dyn DisplayHost + 'static)) -> R,
    ) -> Option<R> {
        if self.display_host.is_none() {
            return None;
        }
        let saved_depth = self.suspend_reclaim_for_park();
        self.assert_reclaim_inactive_for_park(site);
        let _guard = super::ReclaimSlotWaitGuard::new(&mut self.reclaim_participant, saved_depth);
        let host = self.display_host.as_deref_mut()?;
        Some(f(host))
    }

    /// Scoped access to Main's local `Option<&mut dyn DisplayHost>` alongside
    /// `&mut Self`. Runs `f` with `Some(host)` on `LocalMain` and `None`
    /// otherwise, restoring any taken host via an RAII drop guard.
    #[doc(hidden)]
    pub fn with_local_display_host_opt<R>(
        &mut self,
        f: impl FnOnce(&mut Self, Option<&mut (dyn DisplayHost + 'static)>) -> R,
    ) -> R {
        let host = self.display_host.take();
        let mut guard = LocalDisplayHostGuard { ctx: self, host };
        let host_ref = guard.host.as_deref_mut();
        f(guard.ctx, host_ref)
    }

    /// Read-only Main-local `&dyn DisplayHost` reference for layout/capture
    /// passes that run strictly on Main (`None` off-Main or when unhosted).
    #[doc(hidden)]
    #[inline]
    pub fn local_display_host_ref(&self) -> Option<&(dyn DisplayHost + 'static)> {
        self.display_host.as_deref()
    }

    /// Detach and return Main's local `DisplayHost`, if installed.
    #[doc(hidden)]
    #[inline]
    pub fn take_display_host(&mut self) -> Option<Box<dyn DisplayHost>> {
        self.display_host.take()
    }

    /// Drop Main's local `DisplayHost`, if installed.
    #[doc(hidden)]
    #[inline]
    pub fn clear_display_host(&mut self) {
        super::data::face::bump_font_cache_generation();
        self.display_host = None;
    }

    /// Finish native GUI frame creation (`frame-after-make-frame` /
    /// `x-create-frame`) wherever the display host lives (`PARALLEL-IN-HOSTED-r6`
    /// §2.3 M3).
    #[doc(hidden)]
    pub fn finish_gui_frame_creation_where_hosted(
        &mut self,
        request: super::GuiFrameHostRequest,
    ) -> Result<FrameHostOutcome, Flow> {
        self.finish_gui_frame_creation_with_claim_where_hosted(request, None)
    }

    /// Finish native GUI frame creation with an explicit opening-frame claim
    /// token (S3b.3 class 3b).
    #[doc(hidden)]
    pub fn finish_gui_frame_creation_with_claim_where_hosted(
        &mut self,
        request: super::GuiFrameHostRequest,
        opening_claim: Option<OpeningGuiFrameToken>,
    ) -> Result<FrameHostOutcome, Flow> {
        self.frame_host(FrameHostRequest::FinishGuiFrameCreation(
            gui_frame_resize_with_claim(request, opening_claim),
        ))
    }

    /// Run one GUI frame native-window change where the display host is.
    /// A host refusal is `(error MESSAGE)`, as the direct bodies signal it.
    pub fn frame_host(&mut self, request: FrameHostRequest) -> Result<FrameHostOutcome, Flow> {
        let reply = match self.host_route_tier() {
            HostRouteTier::LocalMain => self
                .with_reclaim_suspended_for_display_host("frame_host::perform_frame_host", |host| {
                    perform_frame_host(host, request)
                })
                .expect("LocalMain has host"),
            HostRouteTier::RoutedGreen(_) | HostRouteTier::RoutedParallel(_) => {
                self.green_host_frame(request)?
            }
            HostRouteTier::NoHost => return Ok(FrameHostOutcome::NoHost),
        };
        match reply {
            FrameHostReply::Done => Ok(FrameHostOutcome::Ran),
            FrameHostReply::StaleFrame(frame) => Err(signal(
                "error",
                vec![Value::string(HostFrameError::StaleFrame(frame).to_string())],
            )),
            FrameHostReply::HostError(message) => {
                Err(signal("error", vec![Value::string(message)]))
            }
            FrameHostReply::ConnectionIdentity(_)
            | FrameHostReply::InitialWindowReady(_)
            | FrameHostReply::InitialGuiFramePrepared(_)
            | FrameHostReply::NativeWindowIds(_)
            | FrameHostReply::FrameMonitor(_)
            | FrameHostReply::Pending(_)
            | FrameHostReply::Size(_)
            | FrameHostReply::SurfaceId(_) => Err(signal(
                "error",
                vec![Value::string("unexpected frame host reply")],
            )),
        }
    }

    /// Like [`Self::frame_host`], prefixing any host refusal with
    /// `"FUNCTION: "` to match Neomacs setter error formatting (S3b.1 class 7b).
    pub fn frame_host_for_function(
        &mut self,
        function: &str,
        request: FrameHostRequest,
    ) -> Result<FrameHostOutcome, Flow> {
        let reply = match self.host_route_tier() {
            HostRouteTier::LocalMain => self
                .with_reclaim_suspended_for_display_host(
                    "frame_host::perform_frame_host_for_function",
                    |host| perform_frame_host(host, request),
                )
                .expect("LocalMain has host"),
            HostRouteTier::RoutedGreen(_) | HostRouteTier::RoutedParallel(_) => {
                self.green_host_frame(request)?
            }
            HostRouteTier::NoHost => return Ok(FrameHostOutcome::NoHost),
        };
        match reply {
            FrameHostReply::Done => Ok(FrameHostOutcome::Ran),
            FrameHostReply::StaleFrame(frame) => Err(signal(
                "error",
                vec![Value::string(format!(
                    "{function}: {}",
                    HostFrameError::StaleFrame(frame)
                ))],
            )),
            FrameHostReply::HostError(message) => Err(signal(
                "error",
                vec![Value::string(format!("{function}: {message}"))],
            )),
            FrameHostReply::ConnectionIdentity(_)
            | FrameHostReply::InitialWindowReady(_)
            | FrameHostReply::InitialGuiFramePrepared(_)
            | FrameHostReply::NativeWindowIds(_)
            | FrameHostReply::FrameMonitor(_)
            | FrameHostReply::Pending(_)
            | FrameHostReply::Size(_)
            | FrameHostReply::SurfaceId(_) => Err(signal(
                "error",
                vec![Value::string(format!(
                    "{function}: unexpected frame host reply"
                ))],
            )),
        }
    }

    /// Create a shader surface wherever the display host lives (S3b.1 class
    /// 7b). Returns `Ok(None)` when unhosted; a host refusal propagates as
    /// `(error MESSAGE)` verbatim (preserving naga diagnostics).
    pub fn create_shader_surface_where_hosted(
        &mut self,
        request: super::ShaderSurfaceCreateRequest,
    ) -> Result<Option<u32>, Flow> {
        match self.host_route_tier() {
            HostRouteTier::LocalMain => {
                let host = self.display_host.as_deref().expect("LocalMain has host");
                return host
                    .create_shader_surface(request)
                    .map(Some)
                    .map_err(|message| signal("error", vec![Value::string(message)]));
            }
            HostRouteTier::NoHost => return Ok(None),
            HostRouteTier::RoutedGreen(_) | HostRouteTier::RoutedParallel(_) => {}
        }
        let encoded = crate::host_effect::encoded::encode(&request)
            .map_err(|message| signal("error", vec![Value::string(message)]))?;
        match self.green_host_frame(FrameHostRequest::CreateShaderSurface(encoded))? {
            FrameHostReply::SurfaceId(id) => Ok(Some(id)),
            FrameHostReply::StaleFrame(frame) => Err(signal(
                "error",
                vec![Value::string(HostFrameError::StaleFrame(frame).to_string())],
            )),
            FrameHostReply::HostError(message) => {
                Err(signal("error", vec![Value::string(message)]))
            }
            FrameHostReply::Done
            | FrameHostReply::InitialWindowReady(_)
            | FrameHostReply::ConnectionIdentity(_)
            | FrameHostReply::InitialGuiFramePrepared(_)
            | FrameHostReply::NativeWindowIds(_)
            | FrameHostReply::FrameMonitor(_)
            | FrameHostReply::Pending(_)
            | FrameHostReply::Size(_) => Err(signal(
                "error",
                vec![Value::string("unexpected frame host reply")],
            )),
        }
    }

    /// Whether the host's opening GUI frame is still to be adopted, wherever
    /// the host is (S3b.1 class 3b); no host: false.
    /// Native X11 window ids `(window-id, outer-window-id)` for FRAME,
    /// routed through Main's display host when called from a hosted worker.
    pub fn native_x11_window_ids_where_hosted(
        &mut self,
        frame: FrameId,
    ) -> Result<Option<(u64, u64)>, Flow> {
        let reply = match self.host_route_tier() {
            HostRouteTier::LocalMain => self
                .with_reclaim_suspended_for_display_host(
                    "frame_host::native_x11_window_ids",
                    |host| {
                        perform_frame_host(
                            host,
                            FrameHostRequest::NativeWindowIds { frame: frame.0 },
                        )
                    },
                )
                .expect("LocalMain has host"),
            HostRouteTier::RoutedGreen(_) | HostRouteTier::RoutedParallel(_) => {
                self.green_host_frame(FrameHostRequest::NativeWindowIds { frame: frame.0 })?
            }
            HostRouteTier::NoHost => return Ok(None),
        };
        match reply {
            FrameHostReply::NativeWindowIds(ids) => Ok(ids),
            FrameHostReply::StaleFrame(_) => Ok(None),
            FrameHostReply::HostError(message) => {
                Err(signal("error", vec![Value::string(message)]))
            }
            FrameHostReply::Done
            | FrameHostReply::InitialWindowReady(_)
            | FrameHostReply::FrameMonitor(_)
            | FrameHostReply::ConnectionIdentity(_)
            | FrameHostReply::InitialGuiFramePrepared(_)
            | FrameHostReply::Pending(_)
            | FrameHostReply::Size(_)
            | FrameHostReply::SurfaceId(_) => Err(signal(
                "error",
                vec![Value::string("unexpected frame host reply")],
            )),
        }
    }

    /// The monitor that shows FRAME's window, where the window system reports
    /// it, routed through Main's display host when called from a hosted worker.
    pub fn gui_frame_monitor_where_hosted(
        &mut self,
        frame: FrameId,
    ) -> Result<Option<neomacs_display_protocol::monitor::MonitorId>, Flow> {
        let reply = match self.host_route_tier() {
            HostRouteTier::LocalMain => self
                .with_reclaim_suspended_for_display_host("frame_host::gui_frame_monitor", |host| {
                    perform_frame_host(host, FrameHostRequest::FrameMonitor { frame: frame.0 })
                })
                .expect("LocalMain has host"),
            HostRouteTier::RoutedGreen(_) | HostRouteTier::RoutedParallel(_) => {
                self.green_host_frame(FrameHostRequest::FrameMonitor { frame: frame.0 })?
            }
            HostRouteTier::NoHost => return Ok(None),
        };
        match reply {
            FrameHostReply::FrameMonitor(monitor) => Ok(monitor),
            FrameHostReply::StaleFrame(_) => Ok(None),
            FrameHostReply::HostError(message) => {
                Err(signal("error", vec![Value::string(message)]))
            }
            FrameHostReply::Done
            | FrameHostReply::InitialWindowReady(_)
            | FrameHostReply::NativeWindowIds(_)
            | FrameHostReply::ConnectionIdentity(_)
            | FrameHostReply::InitialGuiFramePrepared(_)
            | FrameHostReply::Pending(_)
            | FrameHostReply::Size(_)
            | FrameHostReply::SurfaceId(_) => Err(signal(
                "error",
                vec![Value::string("unexpected frame host reply")],
            )),
        }
    }

    pub fn opening_gui_frame_pending_where_hosted(&mut self) -> Result<bool, Flow> {
        match self.host_route_tier() {
            HostRouteTier::LocalMain => {
                let host = self.display_host.as_deref().expect("LocalMain has host");
                return Ok(host.opening_gui_frame_pending());
            }
            HostRouteTier::NoHost => return Ok(false),
            HostRouteTier::RoutedGreen(_) | HostRouteTier::RoutedParallel(_) => {}
        }
        match self.green_host_frame(FrameHostRequest::OpeningFramePending)? {
            FrameHostReply::Pending(pending) => Ok(pending),
            FrameHostReply::HostError(message) => {
                Err(signal("error", vec![Value::string(message)]))
            }
            _ => Err(signal(
                "error",
                vec![Value::string("unexpected frame host reply")],
            )),
        }
    }

    /// Wait until the host's one-time initial GUI window / GPU startup has
    /// finished, wherever the host is; returns `Ready` without a host.
    pub fn wait_for_initial_window_ready_where_hosted(
        &mut self,
        map_timeout: std::time::Duration,
    ) -> Result<crate::host_effect::contracts::InitialWindowReadyOutcome, Flow> {
        match self.host_route_tier() {
            HostRouteTier::LocalMain => {
                let outcome = self
                    .with_reclaim_suspended_for_display_host(
                        "frame_host::wait_for_initial_window_ready",
                        |host| host.wait_for_initial_window_ready(map_timeout),
                    )
                    .expect("LocalMain has host");
                return Ok(outcome);
            }
            HostRouteTier::NoHost => {
                return Ok(crate::host_effect::contracts::InitialWindowReadyOutcome::Ready);
            }
            HostRouteTier::RoutedGreen(_) | HostRouteTier::RoutedParallel(_) => {}
        }
        match self.green_host_frame(FrameHostRequest::WaitForInitialWindowReady { map_timeout })? {
            FrameHostReply::InitialWindowReady(outcome) => Ok(outcome),
            FrameHostReply::HostError(message) => {
                Err(signal("error", vec![Value::string(message)]))
            }
            _ => Err(signal(
                "error",
                vec![Value::string("unexpected frame host reply")],
            )),
        }
    }

    /// The host's primary window size, wherever the host is (S3b.1 class
    /// 3b); no host: none.
    pub fn primary_window_size_where_hosted(
        &mut self,
    ) -> Result<Option<super::GuiFrameHostSize>, Flow> {
        match self.host_route_tier() {
            HostRouteTier::LocalMain => {
                let host = self.display_host.as_deref().expect("LocalMain has host");
                return Ok(host.current_primary_window_size());
            }
            HostRouteTier::NoHost => return Ok(None),
            HostRouteTier::RoutedGreen(_) | HostRouteTier::RoutedParallel(_) => {}
        }
        match self.green_host_frame(FrameHostRequest::PrimaryWindowSize)? {
            FrameHostReply::Size(size) => {
                Ok(size.map(|(width, height)| super::GuiFrameHostSize { width, height }))
            }
            FrameHostReply::HostError(message) => {
                Err(signal("error", vec![Value::string(message)]))
            }
            _ => Err(signal(
                "error",
                vec![Value::string("unexpected frame host reply")],
            )),
        }
    }

    /// Run `f`, a body that makes routed host calls, with `held` rooted across
    /// every park/detach boundary via the single [`EscapeRoots`] trait
    /// (PARALLEL-IN-HOSTED-r6 §2.2 X1/S5, replacing the deleted
    /// `with_host_hop_roots`).
    ///
    /// A routed host call from a hosted Green worker OR a hosted parallel
    /// owner parks this owner and releases World access: other threads run,
    /// and an exact GC collection can run, before the owner resumes. Every
    /// live `Value` held only in Rust locals across a hop MUST be passed in
    /// `held: &H` (`H: EscapeRoots + ?Sized`). Values are pinned onto
    /// `specpdl` roots before `f` runs (so both Green Baton parks and parallel
    /// `detach_owner_for_collect` publish them into `TransportRootTable`) and
    /// popped when `f` returns, on success or error. On Main / non-hosted
    /// sessions where host calls never park, `f` runs directly.
    pub fn routed_host_hop<H, T>(
        &mut self,
        held: &H,
        f: impl FnOnce(&mut Self) -> Result<T, Flow>,
    ) -> Result<T, Flow>
    where
        H: super::parallel_entry::owner_local::EscapeRoots + ?Sized,
    {
        if !self.host_route_tier().is_routed() {
            return f(self);
        }
        let mut values = Vec::new();
        held.escape_roots(&mut values);
        let scope = self.save_specpdl_roots();
        for value in values {
            self.push_specpdl_root(value);
        }
        let result = f(self);
        self.restore_specpdl_roots(scope);
        result
    }

    /// Resolve the display host's shared `GraphicalDisplayIdentity` for DISPLAY
    /// (S3b.3 class 3a), wherever the host lives (Main, Green worker, or
    /// parallel owner). Preserves exact `Arc<GraphicalConnection>` pointer
    /// identity via [`SharedHandle<GraphicalDisplayIdentityPayload>`].
    pub fn graphical_connection_admission(
        &mut self,
        display: Option<&str>,
    ) -> Result<ConnectionAdmission, Flow> {
        match self.host_route_tier() {
            HostRouteTier::LocalMain => {
                let host = self.display_host.as_deref().expect("LocalMain has host");
                return Ok(match host.graphical_connection_identity(display) {
                    Ok(Some(identity)) => ConnectionAdmission::Admitted(identity),
                    Ok(None) => ConnectionAdmission::NoConnection,
                    Err(reason) => ConnectionAdmission::Refused(reason),
                });
            }
            HostRouteTier::NoHost => return Ok(ConnectionAdmission::NoHost),
            HostRouteTier::RoutedGreen(_) | HostRouteTier::RoutedParallel(_) => {}
        }
        Ok(
            match self.green_host_frame(FrameHostRequest::GraphicalConnectionIdentity {
                display: display.map(str::to_owned),
            })? {
                FrameHostReply::ConnectionIdentity(Some(handle)) => {
                    match crate::host_effect::encoded::decode_shared_handle(&handle) {
                        Ok(identity) => ConnectionAdmission::Admitted(identity),
                        Err(reason) => ConnectionAdmission::Refused(reason),
                    }
                }
                FrameHostReply::ConnectionIdentity(None) => ConnectionAdmission::NoConnection,
                FrameHostReply::StaleFrame(frame) => {
                    ConnectionAdmission::Refused(HostFrameError::StaleFrame(frame).to_string())
                }
                FrameHostReply::HostError(reason) => ConnectionAdmission::Refused(reason),
                FrameHostReply::Done
                | FrameHostReply::InitialWindowReady(_)
                | FrameHostReply::InitialGuiFramePrepared(_)
                | FrameHostReply::NativeWindowIds(_)
                | FrameHostReply::FrameMonitor(_)
                | FrameHostReply::Pending(_)
                | FrameHostReply::Size(_)
                | FrameHostReply::SurfaceId(_) => {
                    ConnectionAdmission::Refused("unexpected frame host reply".to_owned())
                }
            },
        )
    }

    /// Atomically arbitrate the display host's single opening-frame slot and
    /// resolve initial GUI frame defaults (`display`, startup `font`, default
    /// `size`, and optional primary window size), wherever the host lives
    /// (S3b.3 class 3b: Main, Green worker, or parallel owner).
    pub fn prepare_or_claim_initial_gui_frame_where_hosted(
        &mut self,
        claim_opening: bool,
        need_defaults_if_not_claimed: bool,
    ) -> Result<OpeningGuiFrameClaim, Flow> {
        match self.host_route_tier() {
            HostRouteTier::LocalMain => {
                let host = self
                    .display_host
                    .as_deref_mut()
                    .expect("LocalMain has host");
                return host
                    .prepare_or_claim_initial_gui_frame(claim_opening, need_defaults_if_not_claimed)
                    .map_err(|message| signal("error", vec![Value::string(message)]));
            }
            HostRouteTier::NoHost => {
                return Ok(OpeningGuiFrameClaim::NotClaimed {
                    defaults: None,
                    primary_size: None,
                });
            }
            HostRouteTier::RoutedGreen(_) | HostRouteTier::RoutedParallel(_) => {}
        }
        let decode_defaults = |reply: Option<InitialGuiDefaultsReply>| -> Result<
            Option<super::protocol::InitialGuiFrameDefaults>,
            Flow,
        > {
            match reply {
                Some(reply) => {
                    let display = crate::host_effect::encoded::decode_shared_handle(&reply.display)
                        .map_err(|message| signal("error", vec![Value::string(message)]))?;
                    let wire = crate::host_effect::encoded::decode(&reply.font)
                        .map_err(|message| signal("error", vec![Value::string(message)]))?;
                    let font = wire.into_resolved().ok_or_else(|| {
                        signal(
                            "error",
                            vec![Value::string(
                                "host protocol error: damaged initial GUI frame font payload",
                            )],
                        )
                    })?;
                    Ok(Some(super::protocol::InitialGuiFrameDefaults {
                        display,
                        font,
                        size: super::GuiFrameHostSize {
                            width: reply.width,
                            height: reply.height,
                        },
                    }))
                }
                None => Ok(None),
            }
        };
        match self.green_host_frame(FrameHostRequest::PrepareInitialGuiFrame {
            claim_opening,
            need_defaults_if_not_claimed,
        })? {
            FrameHostReply::InitialGuiFramePrepared(PrepareInitialGuiFrameReply::Claimed {
                token,
                defaults,
                primary_size,
            }) => {
                let token = OpeningGuiFrameToken::new(token);
                let defaults = match decode_defaults(defaults) {
                    Ok(defaults) => defaults,
                    Err(err) => {
                        let _ = self.release_opening_gui_frame_claim_where_hosted(token);
                        return Err(err);
                    }
                };
                Ok(OpeningGuiFrameClaim::Claimed {
                    token,
                    defaults,
                    primary_size: primary_size
                        .map(|(width, height)| super::GuiFrameHostSize { width, height }),
                })
            }
            FrameHostReply::InitialGuiFramePrepared(PrepareInitialGuiFrameReply::NotClaimed {
                defaults,
                primary_size,
            }) => Ok(OpeningGuiFrameClaim::NotClaimed {
                defaults: decode_defaults(defaults)?,
                primary_size: primary_size
                    .map(|(width, height)| super::GuiFrameHostSize { width, height }),
            }),
            FrameHostReply::StaleFrame(frame) => Err(signal(
                "error",
                vec![Value::string(HostFrameError::StaleFrame(frame).to_string())],
            )),
            FrameHostReply::HostError(message) => {
                Err(signal("error", vec![Value::string(message)]))
            }
            FrameHostReply::Done
            | FrameHostReply::InitialWindowReady(_)
            | FrameHostReply::ConnectionIdentity(_)
            | FrameHostReply::NativeWindowIds(_)
            | FrameHostReply::FrameMonitor(_)
            | FrameHostReply::Pending(_)
            | FrameHostReply::Size(_)
            | FrameHostReply::SurfaceId(_) => Err(signal(
                "error",
                vec![Value::string("unexpected frame host reply")],
            )),
        }
    }

    /// Release an opening-frame claim token if frame creation aborts before
    /// realizing the frame (S3b.3 class 3b).
    pub fn release_opening_gui_frame_claim_where_hosted(
        &mut self,
        token: OpeningGuiFrameToken,
    ) -> Result<(), Flow> {
        let _ =
            self.frame_host(FrameHostRequest::ReleaseOpeningGuiFrameClaim { token: token.raw() })?;
        Ok(())
    }

    /// Refresh platform-live monitor workareas from the active display host
    /// (no-op when unhosted or on backends without live workarea queries).
    pub fn refresh_monitor_workareas(
        &mut self,
        monitors: &mut [crate::emacs_core::builtins::NeomacsMonitorInfo],
    ) {
        if let Some(host) = self.display_host.as_deref_mut() {
            host.refresh_monitor_workareas(monitors);
        }
    }

    /// Whether a frame host call from this owner reaches a native window
    /// (directly or routed). Callers that build a request only to discard
    /// it can skip the work when this is false.
    pub fn has_frame_host_route(&self) -> bool {
        self.has_hosted_display_session()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neovm_edit::emacs_core::display_metrics::GuiFrameGeometryHints;
    use neovm_value::heap_types::LispString;

    #[test]
    fn realize_round_trip_preserves_override_redirect() {
        let request = super::super::GuiFrameHostRequest {
            frame_id: neovm_value::display_vocab::FrameId(7),
            resize_request_id: None,
            width: 640,
            height: 480,
            title: LispString::from_unibyte(b"frame".to_vec()),
            geometry_hints: GuiFrameGeometryHints {
                base_width: 0,
                base_height: 0,
                min_width: 0,
                min_height: 0,
                width_inc: 0,
                height_inc: 0,
            },
            visibility: FrameVisibility::Visible,
            decorated: true,
            fullscreen: None,
            fullscreen_style: neomacs_display_protocol::NsFullscreenStyle::InPlace,
            override_redirect: true,
            background: Some(super::super::InitialFrameBackground {
                r: 0x28,
                g: 0x2c,
                b: 0x34,
                alpha: 255,
            }),
        };
        let encoded = realize_request(request.clone(), None);
        match encoded {
            FrameHostRequest::Realize(resize) => {
                assert!(resize.override_redirect);
                let decoded = gui_frame_request(resize);
                assert!(decoded.override_redirect);
                assert_eq!(decoded, request);
            }
            other => panic!("expected Realize, got {other:?}"),
        }
    }

    #[test]
    fn initial_frame_background_matches_from_pixel_lut_and_preserves_alpha() {
        let bg = super::super::InitialFrameBackground {
            r: 0x28,
            g: 0x2c,
            b: 0x34,
            alpha: 255,
        };
        assert_eq!(
            bg.to_linear_color(),
            neomacs_display_protocol::Color::from_pixel(0x0028_2c34)
        );
        let transparent = super::super::InitialFrameBackground {
            r: 0x28,
            g: 0x2c,
            b: 0x34,
            alpha: 0,
        };
        assert_eq!(transparent.to_linear_color().a, 0.0);
        let translucent = super::super::InitialFrameBackground {
            r: 0x28,
            g: 0x2c,
            b: 0x34,
            alpha: 204,
        };
        assert!((translucent.to_linear_color().a - (204.0 / 255.0)).abs() < 1e-6);
    }
}
