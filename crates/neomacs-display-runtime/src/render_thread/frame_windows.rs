//! GUI frame window management for the render thread.
//!
//! GNU Emacs treats every top-level GUI frame as a native window. This module
//! owns the render-thread mapping between Emacs frame IDs and winit windows so
//! redraw, input, resize, focus, and destruction can be frame-addressed instead
//! of primary-window-addressed.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use winit::dpi::{PhysicalPosition, PhysicalSize, Position, Size};
use winit::event_loop::ActiveEventLoop;
use winit::window::{
    ImeCapabilities, ImeEnableRequest, ImeHint, ImePurpose, ImeRequest, ImeRequestData, Window,
    WindowId,
};

use super::cursor::{CursorState, CursorTarget};
pub(crate) use super::frame_compositor::{FrameCompositor, RetainedCursorCell, RetainedStatic};
use super::frame_sched::RenderWork;
use super::geometry_hints::apply_window_geometry_hints;
use super::pointer_events::PointerOwner;
use super::resting_pointer::RestingPointer;
use super::state::{
    EmacsPosition, EmacsSize, FpsCounter, GuiChromeInteractionState, IdleDimState, ImeCursorArea,
    PendingPointerDamage, PointerAppearanceState, PresentedInteractionKey, PresentedPointerHit,
    PresentedPressCapture, TypingSpeedState, WindowChrome, effective_window_scale_factor,
    window_size_from_emacs_pixels,
};
#[cfg(feature = "neo-term")]
use super::terminal_expansion::TerminalExpansion;
use super::transitions::clear_frame_transition_textures;
use crate::core::frame_glyphs::{FrameGlyph, FrameGlyphBuffer};
use neomacs_display_protocol::effect_config::IdleDimConfig;
use neomacs_display_protocol::frame_time::{EventTime, observe_platform_now};
use neomacs_display_protocol::{
    DeviceScale, FrameRect, GeometrySize, LogicalPixels, PresentMapping, PresentationExtent,
    PresentationFramePoint, PresentationId, PresentedHit, PresentedHitError, PresentedHitQuery,
    RetainedImageSet, SurfaceState, WindowPlacement,
};
use neomacs_renderer_wgpu::{WgpuGlyphAtlas, WgpuRenderer};
use neovm_core::window::GuiFrameGeometryHints;

use crate::thread_comm::{WindowFullscreenMode, WindowVisibility};
use crate::window_chrome::fullscreen::{self as window_fullscreen, FullscreenStyle};

/// Unique across resize, device loss, destruction and recreation (no handle ABA).
pub(super) fn next_surface_generation() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.try_update(
        std::sync::atomic::Ordering::Relaxed,
        std::sync::atomic::Ordering::Relaxed,
        |id| id.checked_add(1),
    )
    .expect("surface generation exhausted")
}

/// In-flight async configure request (`winit::window::Window::request_surface_size`
/// returned `None`, e.g. X11 `ConfigureWindow` / Wayland `xdg_toplevel::configure`).
///
/// Tracks the latest requested physical surface size and optional evaluator
/// serial so a matching `WindowEvent::SurfaceResized` retires that serial,
/// while a non-matching configure leaves the pending request in flight and a
/// subsequent resize back to the pre-configure size cannot short-circuit as
/// `Unchanged`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PendingConfigureRequest {
    pub resize_request_id: Option<neovm_core::window::GuiResizeRequestId>,
    pub target_size: PhysicalSize<u32>,
}

/// Decision from `NativeResizeTracker::request_inner_size`, before attaching
/// the platform `WindowId`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NativeResizeDecision {
    Applied {
        size: PhysicalSize<u32>,
        resize_request_id: Option<neovm_core::window::GuiResizeRequestId>,
    },
    Unchanged {
        resize_request_id: Option<neovm_core::window::GuiResizeRequestId>,
    },
    AwaitingConfigure,
}

/// Pure resize-publication and in-flight configure state for one native frame
/// window. Separated from the OS window/GPU surface handles so adoption,
/// no-op completion, async configure matching, suspend, and scale-drift
/// transitions can be exercised directly by unit tests without a display server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct NativeResizeTracker {
    /// Last native content size and scale factor published to the evaluator
    /// (Emacs pixels + `scale_factor.to_bits()`). Seeded at adoption and
    /// updated on every published native resize so a no-op or same-size
    /// synchronous resize request retires only its own serial
    /// (`WindowResizeRequestCompleted`) instead of emitting a spurious
    /// untagged `WindowResize`.
    pub(super) last_published_content_size: Option<(u32, u32, u64)>,
    /// Latest async configure request still awaiting `WindowEvent::SurfaceResized`.
    pub(super) pending_configure_request: Option<PendingConfigureRequest>,
}

impl NativeResizeTracker {
    pub(super) fn note_published_content_size(
        &mut self,
        emacs_frame_id: u64,
        width: u32,
        height: u32,
        scale_factor: f64,
    ) {
        if emacs_frame_id != 0 {
            self.last_published_content_size = Some((width, height, scale_factor.to_bits()));
        }
    }

    pub(super) fn seed_at_adoption(
        &mut self,
        emacs_frame_id: u64,
        cached_surface_size: PhysicalSize<u32>,
        configured_surface_size: PhysicalSize<u32>,
        content_insets: neomacs_display_protocol::ContentInsets,
        scale_factor: f64,
    ) {
        if emacs_frame_id != 0
            && cached_surface_size.width > 0
            && cached_surface_size.height > 0
            && configured_surface_size == cached_surface_size
        {
            let (content_w, content_h) =
                content_insets.content_size(cached_surface_size.width, cached_surface_size.height);
            let (width, height) =
                super::state::emacs_pixels_from_window_size(content_w, content_h, scale_factor);
            self.last_published_content_size = Some((width, height, scale_factor.to_bits()));
        } else {
            self.last_published_content_size = None;
        }
    }

    pub(super) fn take_matching_pending_configure_request(
        &mut self,
        size: PhysicalSize<u32>,
    ) -> Option<neovm_core::window::GuiResizeRequestId> {
        if let Some(pending) = self.pending_configure_request
            && pending.target_size == size
        {
            self.pending_configure_request = None;
            return pending.resize_request_id;
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn is_published_surface_unchanged(
        &self,
        actual: PhysicalSize<u32>,
        cached_surface_size: PhysicalSize<u32>,
        current_surface_size: PhysicalSize<u32>,
        configured_surface_size: PhysicalSize<u32>,
        content_insets: neomacs_display_protocol::ContentInsets,
        cached_scale_factor: f64,
        live_scale_factor: f64,
        has_pending_scale: bool,
    ) -> bool {
        let (content_w, content_h) =
            content_insets.content_size(cached_surface_size.width, cached_surface_size.height);
        let content_size_emacs =
            super::state::emacs_pixels_from_window_size(content_w, content_h, cached_scale_factor);
        surface_size_matches_published(
            actual,
            cached_surface_size,
            current_surface_size,
            configured_surface_size,
            has_pending_scale,
            self.pending_configure_request.is_some(),
            content_size_emacs,
            cached_scale_factor,
            live_scale_factor,
            self.last_published_content_size,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn request_inner_size(
        &mut self,
        requested_emacs_size: (u32, u32),
        resize_request_id: Option<neovm_core::window::GuiResizeRequestId>,
        cached_surface_size: PhysicalSize<u32>,
        current_surface_size: PhysicalSize<u32>,
        configured_surface_size: PhysicalSize<u32>,
        content_insets: neomacs_display_protocol::ContentInsets,
        cached_scale_factor: f64,
        raw_live_scale_factor: f64,
        has_pending_scale: bool,
        request_surface_size: impl FnOnce(Size) -> Option<PhysicalSize<u32>>,
    ) -> NativeResizeDecision {
        let live_scale_factor = effective_window_scale_factor(raw_live_scale_factor);
        let content: PhysicalSize<u32> =
            window_size_from_emacs_pixels(requested_emacs_size.0, requested_emacs_size.1)
                .to_physical(raw_live_scale_factor);
        let (width, height) = content_insets.surface_size(content.width, content.height);
        let size = PhysicalSize::new(width, height);
        if current_surface_size == size && self.pending_configure_request.is_none() {
            if self.is_published_surface_unchanged(
                size,
                cached_surface_size,
                current_surface_size,
                configured_surface_size,
                content_insets,
                cached_scale_factor,
                live_scale_factor,
                has_pending_scale,
            ) {
                return NativeResizeDecision::Unchanged { resize_request_id };
            }
            return NativeResizeDecision::Applied {
                size,
                resize_request_id,
            };
        }
        let had_pending_configure = self.pending_configure_request.is_some();
        match request_surface_size(size.into()) {
            Some(actual_size) => {
                self.pending_configure_request = None;
                if !had_pending_configure
                    && self.is_published_surface_unchanged(
                        actual_size,
                        cached_surface_size,
                        current_surface_size,
                        configured_surface_size,
                        content_insets,
                        cached_scale_factor,
                        live_scale_factor,
                        has_pending_scale,
                    )
                {
                    NativeResizeDecision::Unchanged { resize_request_id }
                } else {
                    NativeResizeDecision::Applied {
                        size: actual_size,
                        resize_request_id,
                    }
                }
            }
            None => {
                self.pending_configure_request = Some(PendingConfigureRequest {
                    resize_request_id,
                    target_size: size,
                });
                NativeResizeDecision::AwaitingConfigure
            }
        }
    }
}

/// Platform policy for whether programmatic native geometry changes suppress
/// GNU's `(move-frame (FRAME))` hook dispatch (`move-frame-functions`).
///
/// - On X11 (`src/xterm.c:21660-21684`), every `ConfigureNotify` changing
///   `(left_pos, top_pos)` emits `MOVE_FRAME_EVENT`.
/// - On macOS NS (`src/nsterm.m:8185-8213`, `8832-8839`), `updateFramePosition`
///   and `adjustEmacsFrameRect` always update `left_pos`/`top_pos`, but only
///   queue `MOVE_FRAME_EVENT` when `emacs_event != NULL` (inside `[NSApp run]`),
///   so programmatic moves/maximizes/resizes never fire `move-frame-functions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NativeMovePolicy {
    /// Constructed on non-macOS (`host_default`) and in cross-platform unit tests.
    #[cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
    AlwaysDispatch,
    /// Constructed on macOS (`host_default`) and in cross-platform unit tests.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    SuppressProgrammatic,
}

impl NativeMovePolicy {
    pub(super) const fn host_default() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::SuppressProgrammatic
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::AlwaysDispatch
        }
    }
}

/// Bounded settle window for an in-flight programmatic macOS fullscreen or
/// maximize transition. If AppKit refuses the transition silently (emitting no
/// fullscreen state change or resize), the gate expires so subsequent user
/// drags still dispatch `move-frame-functions`.
const PROGRAMMATIC_FULLSCREEN_SETTLE_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(2);
const PROGRAMMATIC_MOVE_SETTLE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

/// Where a native fullscreen state observation originates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FullscreenObservationContext {
    /// Immediate synchronous check right after issuing `SetWindowFullscreen`
    /// (before deferred AppKit `zoom:` / `toggleFullScreen:` closures run).
    AfterCommand,
    /// Native `WindowEvent::SurfaceResized` settled and re-queried window state.
    AfterNativeResize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingFullscreenTransition {
    from_mode: WindowFullscreenMode,
    target: WindowFullscreenMode,
    armed_at: std::time::Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingProgrammaticMove {
    /// Logical Emacs outer position requested by `SetWindowPosition`.
    requested: EmacsPosition,
    /// Logical Emacs outer position observed on the native window immediately
    /// after issuing `set_outer_position` (e.g. `(180, 31)` after AppKit
    /// clamps `(180, 0)` below the macOS menu bar), if readable.
    settled: Option<EmacsPosition>,
    armed_at: std::time::Instant,
}

/// Disposition for an incoming native `WindowEvent::Moved(x, y)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MovedEventAction {
    /// Ignore a stale pre-clamp intermediate coordinate queued during an
    /// already-settled programmatic move (e.g. AppKit emitting `(180, 0)`
    /// before constraining the frame to `(180, 31)` inside `setFrameOrigin:`).
    DropStaleIntermediate,
    /// Publish the observed outer position using this notification mode.
    Publish(crate::thread_comm::WindowMoveNotify),
}

/// Tracks in-flight programmatic geometry transitions on a native window so
/// macOS AppKit programmatic moves/maximizes/fullscreens sync `(left_pos,
/// top_pos)` via [`WindowMoveNotify::PositionOnly`] without firing
/// `move-frame-functions`, while real user/external moves still dispatch
/// [`WindowMoveNotify::DispatchMoveFrame`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ProgrammaticMoveGate {
    policy: NativeMovePolicy,
    pending_fullscreen: Option<PendingFullscreenTransition>,
    /// FIFO queue of in-flight programmatic `SetWindowPosition` requests,
    /// mirroring AppKit's FIFO `WindowEvent::Moved` queue so back-to-back
    /// programmatic moves in one command drain do not overwrite each other.
    pending_positions: std::collections::VecDeque<PendingProgrammaticMove>,
}

impl ProgrammaticMoveGate {
    pub(super) const fn new(policy: NativeMovePolicy) -> Self {
        Self {
            policy,
            pending_fullscreen: None,
            pending_positions: std::collections::VecDeque::new(),
        }
    }

    pub(super) const fn host_default() -> Self {
        Self::new(NativeMovePolicy::host_default())
    }

    pub(super) const fn suppresses_programmatic(&self) -> bool {
        matches!(self.policy, NativeMovePolicy::SuppressProgrammatic)
    }

    pub(super) const fn initial_position_notify(&self) -> crate::thread_comm::WindowMoveNotify {
        match self.policy {
            NativeMovePolicy::AlwaysDispatch => {
                crate::thread_comm::WindowMoveNotify::DispatchMoveFrame
            }
            NativeMovePolicy::SuppressProgrammatic => {
                crate::thread_comm::WindowMoveNotify::PositionOnly
            }
        }
    }

    pub(super) const fn programmatic_sync_notify(&self) -> crate::thread_comm::WindowMoveNotify {
        match self.policy {
            NativeMovePolicy::AlwaysDispatch => {
                crate::thread_comm::WindowMoveNotify::DispatchMoveFrame
            }
            NativeMovePolicy::SuppressProgrammatic => {
                crate::thread_comm::WindowMoveNotify::PositionOnly
            }
        }
    }

    /// Normalize a requested fullscreen mode to what `observed_fullscreen_mode`
    /// reports (`Fullscreen` and `Fullboth` both observe as `Fullboth`).
    fn normalized_fullscreen_target(mode: WindowFullscreenMode) -> Option<WindowFullscreenMode> {
        match mode {
            WindowFullscreenMode::Fullscreen | WindowFullscreenMode::Fullboth => {
                Some(WindowFullscreenMode::Fullboth)
            }
            WindowFullscreenMode::Maximized => Some(WindowFullscreenMode::Maximized),
            WindowFullscreenMode::None => Some(WindowFullscreenMode::None),
            WindowFullscreenMode::Fullwidth | WindowFullscreenMode::Fullheight => None,
        }
    }

    fn expire_pending_if_stale(&mut self, now: std::time::Instant) {
        if let Some(pending) = self.pending_fullscreen
            && now.saturating_duration_since(pending.armed_at)
                >= PROGRAMMATIC_FULLSCREEN_SETTLE_TIMEOUT
        {
            self.pending_fullscreen = None;
        }
        while let Some(front) = self.pending_positions.front()
            && now.saturating_duration_since(front.armed_at) >= PROGRAMMATIC_MOVE_SETTLE_TIMEOUT
        {
            self.pending_positions.pop_front();
        }
    }

    pub(super) fn on_programmatic_position_request(
        &mut self,
        requested: EmacsPosition,
        settled: Option<EmacsPosition>,
    ) {
        self.on_programmatic_position_request_at(
            requested,
            settled,
            neomacs_display_protocol::frame_time::observe_platform_now().into_instant(),
        );
    }

    pub(super) fn on_programmatic_position_request_at(
        &mut self,
        requested: EmacsPosition,
        settled: Option<EmacsPosition>,
        now: std::time::Instant,
    ) {
        if !self.suppresses_programmatic() {
            return;
        }
        self.expire_pending_if_stale(now);
        self.pending_positions.push_back(PendingProgrammaticMove {
            requested,
            settled,
            armed_at: now,
        });
    }

    pub(super) fn on_programmatic_fullscreen_request(
        &mut self,
        requested: WindowFullscreenMode,
        current_observed: WindowFullscreenMode,
    ) {
        self.on_programmatic_fullscreen_request_at(
            requested,
            current_observed,
            neomacs_display_protocol::frame_time::observe_platform_now().into_instant(),
        );
    }

    pub(super) fn on_programmatic_fullscreen_request_at(
        &mut self,
        requested: WindowFullscreenMode,
        current_observed: WindowFullscreenMode,
        now: std::time::Instant,
    ) {
        if !self.suppresses_programmatic() {
            return;
        }
        let Some(target) = Self::normalized_fullscreen_target(requested) else {
            self.pending_fullscreen = None;
            return;
        };
        if target == current_observed {
            self.pending_fullscreen = None;
        } else {
            self.pending_fullscreen = Some(PendingFullscreenTransition {
                from_mode: current_observed,
                target,
                armed_at: now,
            });
        }
    }

    /// Record an observed native fullscreen state. Clears the pending gate
    /// whenever native state settles away from the request-time state (whether
    /// at the requested target or interrupted into another state), when a
    /// non-fullscreen (`Maximized`/`None`) resize settles without changing
    /// state, or when the settle timeout has elapsed. Returns `true` when the
    /// transition settled in a new state so callers sync the final outer
    /// position as `PositionOnly`.
    pub(super) fn on_observed_fullscreen(
        &mut self,
        observed: WindowFullscreenMode,
        context: FullscreenObservationContext,
    ) -> bool {
        self.on_observed_fullscreen_at(
            observed,
            context,
            neomacs_display_protocol::frame_time::observe_platform_now().into_instant(),
        )
    }

    pub(super) fn on_observed_fullscreen_at(
        &mut self,
        observed: WindowFullscreenMode,
        context: FullscreenObservationContext,
        now: std::time::Instant,
    ) -> bool {
        self.expire_pending_if_stale(now);
        let Some(pending) = self.pending_fullscreen else {
            return false;
        };
        if observed == pending.target || observed != pending.from_mode {
            self.pending_fullscreen = None;
            return true;
        }
        if context == FullscreenObservationContext::AfterNativeResize
            && pending.target != WindowFullscreenMode::Fullboth
        {
            self.pending_fullscreen = None;
        }
        false
    }

    pub(super) fn action_for_moved_event(&mut self, position: EmacsPosition) -> MovedEventAction {
        self.action_for_moved_event_at(
            position,
            neomacs_display_protocol::frame_time::observe_platform_now().into_instant(),
        )
    }

    pub(super) fn action_for_moved_event_at(
        &mut self,
        position: EmacsPosition,
        now: std::time::Instant,
    ) -> MovedEventAction {
        match self.policy {
            NativeMovePolicy::AlwaysDispatch => {
                MovedEventAction::Publish(crate::thread_comm::WindowMoveNotify::DispatchMoveFrame)
            }
            NativeMovePolicy::SuppressProgrammatic => {
                self.expire_pending_if_stale(now);
                if self.pending_fullscreen.is_some() {
                    return MovedEventAction::Publish(
                        crate::thread_comm::WindowMoveNotify::PositionOnly,
                    );
                }
                if let Some((idx, pending)) = self
                    .pending_positions
                    .iter()
                    .copied()
                    .enumerate()
                    .find(|(_, pending)| {
                        position == pending.requested || pending.settled == Some(position)
                    })
                {
                    if position == pending.requested
                        && pending
                            .settled
                            .is_some_and(|settled| settled != pending.requested)
                    {
                        // Discard any earlier no-op moves that never emitted an
                        // event, drop this stale pre-clamp echo, and keep `pending`
                        // armed at the front for its settled echo behind it.
                        self.pending_positions.drain(..idx);
                        return MovedEventAction::DropStaleIntermediate;
                    }
                    // Consume this matched move and any skipped no-op moves before it.
                    self.pending_positions.drain(..=idx);
                    return MovedEventAction::Publish(
                        crate::thread_comm::WindowMoveNotify::PositionOnly,
                    );
                }
                // Any unrecognized coordinate is a real external/user move; clear
                // stale pending requests and dispatch `move-frame-functions`.
                self.pending_positions.clear();
                MovedEventAction::Publish(crate::thread_comm::WindowMoveNotify::DispatchMoveFrame)
            }
        }
    }

    pub(super) fn notify_for_surface_resize(
        &mut self,
        matched_programmatic_resize: bool,
    ) -> crate::thread_comm::WindowMoveNotify {
        self.notify_for_surface_resize_at(
            matched_programmatic_resize,
            neomacs_display_protocol::frame_time::observe_platform_now().into_instant(),
        )
    }

    pub(super) fn notify_for_surface_resize_at(
        &mut self,
        matched_programmatic_resize: bool,
        now: std::time::Instant,
    ) -> crate::thread_comm::WindowMoveNotify {
        match self.policy {
            NativeMovePolicy::AlwaysDispatch => {
                crate::thread_comm::WindowMoveNotify::DispatchMoveFrame
            }
            NativeMovePolicy::SuppressProgrammatic => {
                self.expire_pending_if_stale(now);
                if matched_programmatic_resize || self.pending_fullscreen.is_some() {
                    crate::thread_comm::WindowMoveNotify::PositionOnly
                } else {
                    crate::thread_comm::WindowMoveNotify::DispatchMoveFrame
                }
            }
        }
    }
}

/// Whether a window's native `wgpu::Surface` has been configured for the
/// current [`GuiFrameNativeWindowState::surface_config`] dimensions.
///
/// Deferring `surface.configure` from `WindowEvent::SurfaceResized` to the
/// next actual render pass coalesces bursty Wayland/X11 configure streams so
/// skipped or withheld intermediate sizes never recreate the swapchain (#1317).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SurfaceConfigSync {
    Configured,
    NeedsConfigure,
}

impl SurfaceConfigSync {
    /// The size to configure a surface for before WINDOW's next frame, or
    /// nothing when the surface has that size.
    ///
    /// A frame is drawn at the size the window has now. What changed it may
    /// have recorded the size only, as the request for a tool bar does, whose
    /// resize event comes later.
    fn size_before_draw(
        self,
        configured: PhysicalSize<u32>,
        window: PhysicalSize<u32>,
    ) -> Option<PhysicalSize<u32>> {
        // A window without an area draws nothing, and wgpu rejects its size.
        let size = if window.width == 0 || window.height == 0 {
            configured
        } else {
            window
        };
        match self {
            Self::NeedsConfigure => Some(size),
            Self::Configured => (size != configured).then_some(size),
        }
    }
}

/// Native window/surface state for a top-level GUI frame.
/// FIFO queue of in-flight programmatic outer-position targets `(x, y)` in
/// Emacs pixels.
///
/// When an earlier move's native report arrives while a later programmatic move
/// is still in flight, retiring only up to the matching target preserves the
/// latest target for subsequent `Keep` single-axis moves; an unrelated report
/// (such as a user drag) clears all pending targets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct PendingOuterPositionTargets {
    targets: std::collections::VecDeque<EmacsPosition>,
}

impl PendingOuterPositionTargets {
    const MAX_PENDING: usize = 16;

    pub(super) fn push(&mut self, target: EmacsPosition) {
        if self.targets.back() == Some(&target) {
            return;
        }
        if self.targets.len() >= Self::MAX_PENDING {
            self.targets.pop_front();
        }
        self.targets.push_back(target);
    }

    pub(super) fn latest(&self) -> Option<EmacsPosition> {
        self.targets.back().copied()
    }

    pub(super) fn observe_reported(&mut self, reported: EmacsPosition) {
        if let Some(idx) = self.targets.iter().position(|&target| target == reported) {
            self.targets.drain(..=idx);
        } else {
            self.targets.clear();
        }
    }
}

pub(crate) struct GuiFrameNativeWindowState {
    pub(super) window_chrome: crate::window_chrome::WindowChromeController,
    pub(super) content_insets: neomacs_display_protocol::ContentInsets,
    /// Must stay declared BEFORE `window` and `surface` so Rust drops this
    /// RAII guard and clears the Win32 Shell property store before `DestroyWindow`.
    #[cfg(target_os = "windows")]
    pub(super) windows_taskbar_identity:
        Option<crate::window_identity::WindowsTaskbarIdentityGuard>,
    pub window: Arc<dyn Window>,
    pub surface: wgpu::Surface<'static>,
    pub surface_generation: u64,
    /// Backend of the adapter this surface presents through; wgpu surfaces
    /// do not expose it, and the GL resize quirk needs it.
    pub surface_backend: wgpu::Backend,
    pub surface_config: wgpu::SurfaceConfiguration,
    pub(super) surface_config_sync: SurfaceConfigSync,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
    /// Borderless native-window chrome state for this frame window.
    pub(super) chrome: WindowChrome,
    /// Last outer top-left position reported to the evaluator (Emacs pixels).
    pub(super) last_reported_outer_position: Option<EmacsPosition>,
    /// FIFO queue of in-flight programmatic outer-position targets `(x, y)` in
    /// Emacs pixels so back-to-back single-axis (`Keep`) moves preserve the
    /// latest target even if an earlier move's report publishes first.
    pub(super) pending_outer_position_targets: PendingOuterPositionTargets,
    /// Last native fullscreen/maximized state observed from the OS window.
    pub(super) last_reported_fullscreen: Option<WindowFullscreenMode>,
    /// Last native decoration insets (left, top, right, bottom, tool_bar_height)
    /// in logical Emacs pixels reported to the evaluator.
    pub(super) last_reported_frame_insets: Option<(u32, u32, u32, u32, u32)>,
    /// Last linear frame background synced to the native swapchain fill color
    /// (DX12 `IDXGISwapChain1::SetBackgroundColor` for `DXGI_SCALING_NONE`).
    pub(super) last_swapchain_background: Option<neomacs_display_protocol::Color>,
    /// Resize publication and async configure tracking for this native window.
    pub(super) resize_tracker: NativeResizeTracker,
    /// Programmatic vs external move-frame notification gate.
    pub(super) move_gate: ProgrammaticMoveGate,
    /// Per-window native macOS `NSToolbar` owner (zero TLS).
    #[cfg(target_os = "macos")]
    pub(super) macos_tool_bar: Option<super::macos_tool_bar::WindowToolBarState>,
    /// A far-edge position that was applied before the frame's first redisplay
    /// decided on its tool bar.  GNU attaches the tool bar before it places
    /// the window; here it comes later, grows the window downwards, and the
    /// window has to be adjusted to keep the far edge fixed.
    #[cfg(target_os = "macos")]
    pub(super) placement_before_tool_bar: Option<super::window_position::PlacementBeforeToolBar>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn surface_size_matches_published(
    actual: PhysicalSize<u32>,
    cached_surface_size: PhysicalSize<u32>,
    current_surface_size: PhysicalSize<u32>,
    configured_surface_size: PhysicalSize<u32>,
    has_pending_scale: bool,
    has_pending_configure: bool,
    content_size_emacs: (u32, u32),
    cached_scale_factor: f64,
    live_scale_factor: f64,
    last_published_content_size: Option<(u32, u32, u64)>,
) -> bool {
    !has_pending_scale
        && !has_pending_configure
        && actual.width > 0
        && actual.height > 0
        && actual == cached_surface_size
        && actual == current_surface_size
        && actual == configured_surface_size
        && cached_scale_factor.to_bits() == live_scale_factor.to_bits()
        && last_published_content_size
            == Some((
                content_size_emacs.0,
                content_size_emacs.1,
                live_scale_factor.to_bits(),
            ))
}

impl GuiFrameNativeWindowState {
    pub(super) fn note_published_content_size(
        &mut self,
        emacs_frame_id: u64,
        width: u32,
        height: u32,
        scale_factor: f64,
    ) {
        self.resize_tracker.note_published_content_size(
            emacs_frame_id,
            width,
            height,
            scale_factor,
        );
    }

    pub(super) fn seed_published_content_size(&mut self, emacs_frame_id: u64) {
        self.resize_tracker.seed_at_adoption(
            emacs_frame_id,
            PhysicalSize::new(self.width, self.height),
            PhysicalSize::new(self.surface_config.width, self.surface_config.height),
            self.content_insets,
            self.scale_factor,
        );
    }

    /// Return from fullscreen. AppKit drops the tool bar of a window without a
    /// title bar, which one that fills the screen in place is, so attach it
    /// again before anything measures the window.
    fn leave_fullscreen(
        &mut self,
        #[cfg(target_os = "macos")] tool_bar_host: &mut super::macos_tool_bar::MacosToolBarHost,
    ) {
        window_fullscreen::leave(self.window.as_ref());
        #[cfg(target_os = "macos")]
        tool_bar_host.sync_window_decorations(
            self.window.as_ref(),
            self.chrome.decorations_enabled,
            &mut self.macos_tool_bar,
        );
    }

    pub(super) fn observed_fullscreen_mode(&self) -> WindowFullscreenMode {
        if window_fullscreen::is_fullscreen(self.window.as_ref()) {
            WindowFullscreenMode::Fullboth
        } else if self.window.is_maximized() {
            WindowFullscreenMode::Maximized
        } else {
            WindowFullscreenMode::None
        }
    }

    pub(super) fn publish_moved_position_with_notify(
        &mut self,
        comms: &crate::thread_comm::RenderComms,
        emacs_frame_id: u64,
        position: EmacsPosition,
        notify: crate::thread_comm::WindowMoveNotify,
    ) {
        if self.last_reported_outer_position == Some(position) {
            return;
        }
        self.last_reported_outer_position = Some(position);
        self.pending_outer_position_targets
            .observe_reported(position);
        comms.send_input(crate::thread_comm::InputEvent::WindowMoved {
            x: position.x,
            y: position.y,
            emacs_frame_id,
            notify,
        });
    }

    pub(super) fn publish_moved_position(
        &mut self,
        comms: &crate::thread_comm::RenderComms,
        emacs_frame_id: u64,
        physical: PhysicalPosition<i32>,
    ) {
        // An AppKit move is queued with the scale the window had when it moved.
        // Where the window is now does not depend on that.
        let live = if self.move_gate.suppresses_programmatic() {
            self.emacs_outer_position()
        } else {
            None
        };
        let position =
            live.unwrap_or_else(|| EmacsPosition::from_physical(physical, self.scale_factor));
        match self.move_gate.action_for_moved_event(position) {
            MovedEventAction::DropStaleIntermediate => {}
            MovedEventAction::Publish(notify) => {
                self.publish_moved_position_with_notify(comms, emacs_frame_id, position, notify);
            }
        }
    }

    pub(super) fn observe_and_publish_outer_position_with_notify(
        &mut self,
        comms: &crate::thread_comm::RenderComms,
        emacs_frame_id: u64,
        notify: crate::thread_comm::WindowMoveNotify,
    ) {
        if let Some(position) = self.emacs_outer_position() {
            self.publish_moved_position_with_notify(comms, emacs_frame_id, position, notify);
        }
    }

    /// Where the window is, in Emacs pixels.
    ///
    /// AppKit changes a window's scale as soon as it is on another screen, and
    /// winit converts with that scale. `scale_factor` follows with the resize
    /// event, so it can still be the one of the screen the window left.
    pub(super) fn emacs_outer_position(&self) -> Option<EmacsPosition> {
        EmacsPosition::observe_for_backend(self.window.as_ref(), self.scale_factor)
    }

    pub(super) fn observe_and_publish_initial_outer_position(
        &mut self,
        comms: &crate::thread_comm::RenderComms,
        emacs_frame_id: u64,
    ) {
        let notify = self.move_gate.initial_position_notify();
        self.observe_and_publish_outer_position_with_notify(comms, emacs_frame_id, notify);
    }

    pub(super) fn observe_and_publish_outer_position_for_resize(
        &mut self,
        comms: &crate::thread_comm::RenderComms,
        emacs_frame_id: u64,
        matched_programmatic_resize: bool,
    ) {
        let notify = self
            .move_gate
            .notify_for_surface_resize(matched_programmatic_resize);
        self.observe_and_publish_outer_position_with_notify(comms, emacs_frame_id, notify);
    }

    pub(super) fn observe_and_publish_fullscreen(
        &mut self,
        comms: &crate::thread_comm::RenderComms,
        emacs_frame_id: u64,
        context: FullscreenObservationContext,
    ) {
        let observed = self.observed_fullscreen_mode();
        self.chrome.is_fullscreen = matches!(
            observed,
            WindowFullscreenMode::Fullboth | WindowFullscreenMode::Fullscreen
        );
        if self.move_gate.on_observed_fullscreen(observed, context) {
            let notify = self.move_gate.programmatic_sync_notify();
            self.observe_and_publish_outer_position_with_notify(comms, emacs_frame_id, notify);
        }
        if self.last_reported_fullscreen == Some(observed) {
            return;
        }
        self.last_reported_fullscreen = Some(observed);
        comms.send_input(crate::thread_comm::InputEvent::WindowFullscreenChanged {
            mode: observed,
            emacs_frame_id,
        });
    }

    /// Seed the observed native fullscreen baseline for a newly created or
    /// adopted window. Only emits an event when the WM already placed the
    /// window in a maximized/fullscreen state so a default windowed baseline
    /// cannot race with an initial `fullscreen` frame parameter request.
    pub(super) fn seed_or_publish_initial_fullscreen(
        &mut self,
        comms: &crate::thread_comm::RenderComms,
        emacs_frame_id: u64,
    ) {
        let observed = self.observed_fullscreen_mode();
        self.chrome.is_fullscreen = matches!(
            observed,
            WindowFullscreenMode::Fullboth | WindowFullscreenMode::Fullscreen
        );
        self.last_reported_fullscreen = Some(observed);
        if observed != WindowFullscreenMode::None {
            comms.send_input(crate::thread_comm::InputEvent::WindowFullscreenChanged {
                mode: observed,
                emacs_frame_id,
            });
        }
    }

    pub(super) fn logical_frame_insets(&self) -> (u32, u32, u32, u32, u32) {
        let scale = if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        };
        let to_logical = |px: u32| -> u32 { ((px as f64) / scale).round().max(0.0) as u32 };
        let insets = self.content_insets;
        let left = to_logical(insets.left);
        let top = to_logical(insets.top);
        let right = to_logical(insets.right);
        let bottom = to_logical(insets.bottom);
        #[cfg(target_os = "macos")]
        let (top, tool_bar_height) = {
            if top == 0
                && self.chrome.decorations_enabled
                && !window_fullscreen::is_fullscreen(self.window.as_ref())
            {
                let (title_h, tb_h) = super::macos_tool_bar::measure_window_chrome_heights(
                    self.window.as_ref(),
                    true,
                    None,
                );
                (title_h.saturating_add(tb_h), tb_h)
            } else {
                let (_title_h, tb_h) = super::macos_tool_bar::measure_window_chrome_heights(
                    self.window.as_ref(),
                    self.chrome.decorations_enabled,
                    Some(top.saturating_sub(bottom)),
                );
                (top, tb_h.min(top.saturating_sub(bottom)))
            }
        };
        #[cfg(not(target_os = "macos"))]
        let tool_bar_height = 0;
        (left, top, right, bottom, tool_bar_height)
    }

    pub(super) fn observe_and_publish_frame_insets(
        &mut self,
        comms: &crate::thread_comm::RenderComms,
        emacs_frame_id: u64,
    ) {
        let observed = self.logical_frame_insets();
        if self.last_reported_frame_insets.is_none() && observed == (0, 0, 0, 0, 0) {
            self.last_reported_frame_insets = Some(observed);
            return;
        }
        if self.last_reported_frame_insets == Some(observed) {
            return;
        }
        self.last_reported_frame_insets = Some(observed);
        let (left, top, right, bottom, tool_bar_height) = observed;
        comms.send_input(crate::thread_comm::InputEvent::WindowFrameInsetsChanged {
            left,
            top,
            right,
            bottom,
            tool_bar_height,
            emacs_frame_id,
        });
    }

    pub(super) fn content_insets(&self) -> neomacs_display_protocol::ContentInsets {
        self.content_insets
    }

    pub(super) fn refresh_content_geometry(&mut self) {
        self.content_insets = crate::window_chrome::WindowChromeController::insets(
            self.window.as_ref(),
            self.chrome.decorations_enabled,
            self.chrome.transparent_titlebar,
        );
    }

    pub(super) fn content_size(&self) -> (u32, u32) {
        self.content_insets().content_size(self.width, self.height)
    }

    /// The screen decides the size of the window, not its content.
    fn is_fullscreen_or_maximized(&self) -> bool {
        window_fullscreen::is_fullscreen(self.window.as_ref())
            || self.window.is_maximized()
            || matches!(
                self.last_reported_fullscreen,
                Some(
                    WindowFullscreenMode::Maximized
                        | WindowFullscreenMode::Fullscreen
                        | WindowFullscreenMode::Fullboth
                        | WindowFullscreenMode::Fullheight
                )
            )
    }

    pub(super) fn surface_state(&self) -> SurfaceState {
        match SurfaceState::from_device_size(
            self.width,
            self.height,
            DeviceScale::new(self.scale_factor as f32).expect("validated native scale"),
        )
        .expect("validated native surface")
        {
            SurfaceState::Drawable(surface) => {
                SurfaceState::Drawable(surface.with_content_insets(self.content_insets()))
            }
            SurfaceState::Suspended => SurfaceState::Suspended,
        }
    }

    /// Mark the native swapchain as needing reconfiguration on the next render
    /// pass (deferred so rapid resize bursts coalesce into one configure).
    pub(super) fn mark_surface_needs_configure(&mut self) {
        self.surface_config_sync = SurfaceConfigSync::NeedsConfigure;
    }

    /// Reconfigure or rebuild the native surface once before acquiring a
    /// swapchain texture if the size of the window or its exposure changed.
    pub(super) fn ensure_surface_configured(
        &mut self,
        device: &wgpu::Device,
        instance: &wgpu::Instance,
    ) {
        let configured = PhysicalSize::new(self.surface_config.width, self.surface_config.height);
        let window = PhysicalSize::new(self.width, self.height);
        if let Some(size) = self
            .surface_config_sync
            .size_before_draw(configured, window)
        {
            self.surface_config.width = size.width;
            self.surface_config.height = size.height;
            self.surface_configure_or_rebuild(device, instance);
        }
    }

    /// Bring the present surface to `surface_config`'s geometry after a
    /// window resize, encoding the backend quirk in one place: GL's
    /// emulated swapchain needs a rebuilt window surface, every other
    /// backend reconfigures the existing one.  Returns true when the
    /// surface object was replaced.
    pub(super) fn surface_configure_or_rebuild(
        &mut self,
        device: &wgpu::Device,
        instance: &wgpu::Instance,
    ) -> bool {
        self.surface_generation = next_surface_generation();
        self.surface_config_sync = SurfaceConfigSync::Configured;
        if self.surface_backend == wgpu::Backend::Gl {
            let rebuilt = instance
                .create_surface(self.window.clone())
                .map_err(|error| {
                    tracing::warn!("surface rebuild after resize failed: {error:?}");
                    error
                });
            match rebuilt {
                Ok(surface) => {
                    self.surface = surface;
                    self.last_swapchain_background = None;
                    // SAFETY: the rebuilt surface and device share this renderer instance.
                    unsafe {
                        neomacs_renderer_wgpu::native_presentation::prepare_surface(
                            device,
                            &self.surface,
                        );
                    }
                    self.surface.configure(device, &self.surface_config);
                    return true;
                }
                Err(_) => {
                    // Fall through to the in-place reconfigure: a stale-
                    // geometry surface is still better than losing the
                    // window's present path entirely.
                }
            }
        }
        // SAFETY: this surface and device share the renderer instance; configure follows immediately.
        unsafe {
            neomacs_renderer_wgpu::native_presentation::prepare_surface(device, &self.surface);
        }
        self.surface.configure(device, &self.surface_config);
        false
    }

    /// Keep the native swapchain background fill color in sync with the frame's
    /// linear background so uncovered margins under `DXGI_SCALING_NONE` match
    /// the frame background instead of flashing black.
    pub(super) fn sync_swapchain_background(&mut self, color: neomacs_display_protocol::Color) {
        if self.last_swapchain_background == Some(color) {
            return;
        }
        neomacs_renderer_wgpu::native_presentation::set_surface_background_color(
            &self.surface,
            color,
        );
        self.last_swapchain_background = Some(color);
    }
}

/// The native IME state every GUI frame's window starts with: enabled, as
/// GNU's frame windows keep their thread's default input context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct NativeTextInputPolicy {
    pub(super) initial_cursor_area: ImeCursorArea,
}

impl NativeTextInputPolicy {
    pub(super) fn for_gui_frame() -> Self {
        Self {
            initial_cursor_area: ImeCursorArea {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            },
        }
    }

    /// The request that enables the IME. Enabling declares the capabilities
    /// the IME may drive from here on, so the initial cursor area rides along
    /// with the request that enables the cursor-area capability instead of
    /// trailing it.
    pub(super) fn enable_request(self) -> ImeEnableRequest {
        let capabilities = ImeCapabilities::new()
            .with_hint_and_purpose()
            .with_cursor_area();
        let data = ImeRequestData::default()
            .with_hint_and_purpose(ImeHint::NONE, ImePurpose::Normal)
            .with_cursor_area(
                PhysicalPosition::new(
                    self.initial_cursor_area.x as f64,
                    self.initial_cursor_area.y as f64,
                )
                .into(),
                PhysicalSize::new(
                    self.initial_cursor_area.width as f64,
                    self.initial_cursor_area.height as f64,
                )
                .into(),
            );
        ImeEnableRequest::new(capabilities, data)
            .expect("every requested IME capability carries its initial value")
    }

    /// The request that brings a window whose IME has `current` capabilities
    /// to this policy, or `None` when the platform already created it so
    /// (Windows takes the enable request as a creation attribute).
    pub(super) fn request_for(self, current: Option<ImeCapabilities>) -> Option<ImeRequest> {
        let enable = self.enable_request();
        (current != Some(*enable.capabilities())).then_some(ImeRequest::Enable(enable))
    }

    pub(super) fn apply_to_window(self, window: &dyn Window) {
        if let Some(request) = self.request_for(window.ime_capabilities()) {
            let _ = window.request_ime_update(request);
        }
    }
}

/// Move the IME candidate box, which is what the deprecated
/// `Window::set_ime_cursor_area` did: the update only means something once
/// the IME is enabled with the cursor-area capability, and its outcome is
/// nothing this side can act on.
fn request_ime_cursor_area(window: &dyn Window, position: Position, size: Size) {
    if window
        .ime_capabilities()
        .is_some_and(|capabilities| capabilities.cursor_area())
    {
        let _ = window.request_ime_update(ImeRequest::Update(
            ImeRequestData::default().with_cursor_area(position, size),
        ));
    }
}

/// Make Option a command modifier the way GNU's compiled-in
/// `ns-alternate-modifier` default does, or leave it composing characters
/// when the policy maps Option to `none'.
///
/// macOS composes an Option chord in the window server, so AppKit hands over
/// the composed character: Option+X arrives as `≈`, Option+Shift+, as `¯`.
/// GNU never reads that when a control-like modifier is down.
/// `keyDown:` takes its code from
/// `[theEvent charactersIgnoringModifiers]` (`src/nsterm.m`), which applies
/// Shift but not Option, and re-derives it with `ns_get_shifted_character` --
/// `UCKeyTranslate` with only the shift-like modifier bits -- when a
/// control-like modifier is also down.  With the default
/// `ns-alternate-modifier` of `meta` those two agree, because Option is then
/// never shift-like, so `nil_or_none` is false and only `shiftKey` is passed.
///
/// `OptionAsAlt` is winit's knob for exactly that split: its rewriting shapes
/// make `characters` become `charactersIgnoringModifiers` whenever Option is
/// down and Control and Command are not.  It has to happen here,
/// at the window, rather than while translating a `KeyEvent`, because winit
/// applies it before `interpretKeyEvents` -- so an Option chord that lands on
/// a dead key (Option+E on the US layout) stops opening a preedit and starts
/// arriving as a key event at all.
///
/// The shape is the *policy's* answer (`ModifierPolicy::option_as_alt_shape`),
/// not a constant: `mac-option-modifier nil` (GNU's `none') must keep
/// composing characters, so the knob is driven by the NS modifier policy
/// shipped from Lisp.
#[cfg(target_os = "macos")]
pub(super) fn apply_option_key_policy(
    window: &dyn Window,
    shape: neomacs_display_protocol::OptionAsAltShape,
) {
    use neomacs_display_protocol::OptionAsAltShape as Shape;
    use winit::platform::macos::{OptionAsAlt, WindowExtMacOS};

    window.set_option_as_alt(match shape {
        Shape::None => OptionAsAlt::None,
        Shape::LeftOnly => OptionAsAlt::OnlyLeft,
        Shape::RightOnly => OptionAsAlt::OnlyRight,
        Shape::Both => OptionAsAlt::Both,
    });
}

/// No other window system composes an Option/Alt chord into a different
/// character, so Alt already reaches Emacs as a bare modifier there.
#[cfg(not(target_os = "macos"))]
pub(super) fn apply_option_key_policy(
    _window: &dyn Window,
    _shape: neomacs_display_protocol::OptionAsAltShape,
) {
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ActivePresentationTransition {
    pub activated: neomacs_display_protocol::PresentationId,
    pub replaced: Option<neomacs_display_protocol::PresentationId>,
}

impl ActivePresentationTransition {
    pub(super) fn between(
        previous: Option<neomacs_display_protocol::PresentationId>,
        current: neomacs_display_protocol::PresentationId,
    ) -> Option<Self> {
        if current.get() == 0 || previous == Some(current) {
            return None;
        }
        Some(Self {
            activated: current,
            replaced: previous.filter(|presentation| presentation.get() != 0),
        })
    }
}

/// Frame-owned render, input, overlay, and transient visual state.
pub(crate) struct GuiFrameRenderState {
    pub(in crate::render_thread) font_raster_options: crate::display_raster::DisplayRasterOptions,
    /// The Emacs frame_id that owns this window (used for routing).
    pub emacs_frame_id: u64,
    /// Chromeless glyph composition and rendering state.
    pub compositor: FrameCompositor,
    /// The one resolved relationship between the live root surface and the
    /// immutable root presentation. Updated only at surface/presentation edges.
    present_state: GuiFramePresentState,
    /// GUI chrome (menu bar, tool bar, compact bar) for this frame window.
    pub chrome: ChromeState,
    /// Snapshot-qualified visual state selected from displayed pointer maps.
    pub(super) pointer_appearance: PointerAppearanceState,
    presented_press: Option<PresentedPressCapture>,
    /// Surface-space paint clips invalidated by transient pointer transitions.
    pending_pointer_damage: [Option<PendingPointerDamage>; 2],
    #[cfg(test)]
    pointer_damage_appearance_lookups: usize,
    /// Retirements pinned while a presented interaction still references them.
    deferred_pointer_retirements: Vec<u64>,
    /// Transient renderer-owned overlays (popup, tooltip, bell, fps, typing, idle).
    pub overlays: OverlayState,
    /// Intermediate composition target while a full-frame post shader is
    /// installed: the whole frame renders here, then the post pass shades it
    /// into the swapchain as the final step. Recreated on resize.
    pub(super) frame_post_src: Option<neomacs_renderer_wgpu::SnapshotLease>,
    pub(super) native_content_src: Option<neomacs_renderer_wgpu::SnapshotLease>,
    pub(super) child_opacity_src: Option<neomacs_renderer_wgpu::SnapshotLease>,
    pub(super) child_resize_src: Option<neomacs_renderer_wgpu::SnapshotLease>,
    pub(super) applied_frame_alpha: f32,
    /// The current native input-method composition, if any.
    ///
    /// `Option` is the active-state invariant: a preedit cannot be "active"
    /// while carrying an empty or stale string.  Each native preedit event
    /// atomically replaces this complete value.
    pub(super) input_method: InputMethodState,
    /// Text cursor animation and blink state for this frame window.
    pub(super) cursor: CursorState,
    /// Monotonic count of presented frames for this top-level window.
    pub(in crate::render_thread) presented_frame_seq: u64,
    /// Inline `Copy` summary of the last-presented render-thread state handed
    /// to `queue().present(...)` for on-demand display debug dumps (zero
    /// per-frame heap allocation).
    pub(in crate::render_thread) last_presented_frame:
        Option<neomacs_display_protocol::LastPresentedFrameSummary>,
    /// Last known pointer position in native root-surface logical coordinates.
    pub mouse_pos: (f32, f32),
    pub(super) scroll_input: super::scroll_input::ScrollInput,
    pub(super) pinch_input: super::pinch_input::PinchInput,
    /// Whether the native window currently owns the pointer. The last position
    /// remains useful for input coordinates after leave, but must not reactivate
    /// a visual range on a captured release.
    pub(super) pointer: RestingPointer,
    /// The extent a native size report asked the evaluator for, while the
    /// retained presentation still describes a different one.
    ///
    /// GNU queues the native size in the GTK resize handler
    /// (gtkutil.c:1159, `change_frame_size (..., delay=true)`), and
    /// `change_frame_size_1` records it for the next redisplay to apply
    /// before drawing (dispnew.c:6694-6742); Emacs therefore never draws the
    /// pre-resize layout into the resized surface. Neomacs applies the
    /// surface size here, but the relaid presentation comes back
    /// asynchronously from the evaluator. Until a presentation of the
    /// requested extent is installed, drawing the retained scene would put
    /// the old layout on the resized surface.
    ///
    /// Keyed by extent, not by "any presentation arrived": a no-op native
    /// size report must not withhold, and a presentation already in flight
    /// when the resize was sent still carries the old extent. The deadline
    /// bounds the wait so a size the evaluator clamps (min-size policy,
    /// rounding) cannot freeze the window forever.
    native_resize_awaiting: Option<NativeResizeAwaiting>,
    /// Win32 modal size/move phase. Stays `Outside` where that loop does not exist.
    pub(super) native_size_move: super::native_size_move::NativeSizeMoveWatch,
}

/// How long a requested native extent may withhold a stale *pre-resize*
/// presentation before the retained presentation is drawn anyway. GNU does not
/// face this because its redisplay applies the queued size itself; Neomacs'
/// relayout crosses to the evaluator, so a size it cannot reproduce (for
/// example a window clamped to a minimum width) must not leave the window
/// blank.
const NATIVE_RESIZE_WITHHOLD_LIMIT: Duration = Duration::from_secs(1);

/// Short settle window used when the evaluator has already delivered a freshly
/// relaid presentation whose extent differs from the pre-resize baseline while
/// the native window is still being dragged to newer sizes.
///
/// If a discrete resize completes within ~2 refresh intervals, the exact-size
/// frame lands with zero mismatched edge; if the user keeps dragging, fresh
/// relaid frames present smoothly (~30–60 FPS) instead of freezing for the full
/// `NATIVE_RESIZE_WITHHOLD_LIMIT` (1 s, issue #1317).
const INTERACTIVE_RESIZE_SETTLE_GRACE: Duration = Duration::from_millis(32);

/// Progress of an active native-resize withhold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeResizeProgress {
    /// Still holding the pre-resize (or previously presented) extent; no newer
    /// relaid extent has arrived yet.
    AwaitingFirstRelaid { baseline_extent: Option<(u32, u32)> },
    /// A freshly relaid intermediate extent arrived while the native size kept
    /// advancing; withhold only until `grace_deadline` (capped by `deadline`).
    ChasingIntermediate { grace_deadline: EventTime },
}

/// One outstanding native size report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NativeResizeAwaiting {
    /// Requested frame extent in Emacs pixels, the same units the evaluator
    /// receives in [`crate::thread_comm::InputEvent::WindowResize`].
    width: u32,
    height: u32,
    /// Anchor instant for [`INTERACTIVE_RESIZE_SETTLE_GRACE`] once a freshly
    /// relaid intermediate extent arrives.
    grace_anchor: EventTime,
    /// Outer failsafe deadline anchored to the first unanswered report.
    deadline: EventTime,
    progress: NativeResizeProgress,
}

impl NativeResizeAwaiting {
    fn effective_deadline(&self) -> EventTime {
        match self.progress {
            NativeResizeProgress::AwaitingFirstRelaid { .. } => self.deadline,
            NativeResizeProgress::ChasingIntermediate { grace_deadline } => {
                if grace_deadline < self.deadline {
                    grace_deadline
                } else {
                    self.deadline
                }
            }
        }
    }
}

/// Compile-time separation of a suspended surface from drawable geometry.
/// A drawable surface may await its first presentation, but it can never carry
/// a mapping resolved for a different surface.
#[derive(Clone, Copy, Debug, PartialEq)]
enum GuiFramePresentState {
    Suspended,
    Drawable {
        surface: neomacs_display_protocol::DrawableSurface,
        mapping: Option<PresentMapping>,
    },
}

/// GUI chrome state for a frame window.
#[derive(Default)]
pub(crate) struct ChromeState {
    pub interaction: GuiChromeInteractionState,
}

/// Transient overlay state for a frame window.
pub(crate) struct OverlayState {
    pub bell_flash: super::bell_flash::BellFlashState,
    pub(super) fps: FpsCounter,
    pub(super) typing_speed: TypingSpeedState,
    pub(super) idle_dim: IdleDimState,
}

/// One complete native input-method preedit update.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ImePreedit {
    pub text: String,
    /// UTF-8 byte offsets supplied by winit.  A zero-width range is the IME
    /// caret; a non-empty range is the IME selection.
    pub cursor_range: Option<(usize, usize)>,
}

/// Where active IME preedit text is visually rendered.
///
/// Native candidate-panel anchoring (`set_ime_cursor_area`) and raw keystroke
/// suppression during composition always follow [`InputMethodState::has_preedit`],
/// independent of which renderer draws the preedit glyphs.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum ImePreeditPresentation {
    /// Evaluator + layout engine own inline preedit layout via GNU
    /// `PREEDIT_TEXT_EVENT` (`x-preedit-text` `before-string` overlay),
    /// reflowing following text at the insertion point.
    #[default]
    InlineLayout,
    /// Fallback renderer-drawn floating overlay at the cursor target without
    /// text reflow.
    #[cfg_attr(not(test), allow(dead_code))]
    TransientOverlay,
}

/// Native input-method state, kept separate from renderer-owned overlays.
/// Its methods are the only way to transition between inactive and preedit.
#[derive(Default)]
pub(super) struct InputMethodState {
    preedit: Option<ImePreedit>,
    /// Last `(emacs_frame_id, preedit)` state emitted to the evaluator
    /// (`InputEvent::ImePreedit`), tracked independently of cursor visibility
    /// and keyed by destination frame so `sync_render_cursor` clearing
    /// render-side preedit on a hidden cursor cannot suppress clear delivery
    /// and an intra-window focus change to/from a child frame delivers even an
    /// unchanged preedit string to the newly focused frame.
    evaluator_preedit: Option<(u64, ImePreedit)>,
    presentation: ImePreeditPresentation,
}

impl InputMethodState {
    pub(super) fn replace_preedit(
        &mut self,
        text: String,
        cursor_range: Option<(usize, usize)>,
    ) -> bool {
        let next = (!text.is_empty()).then_some(ImePreedit { text, cursor_range });
        if self.preedit == next {
            return false;
        }
        self.preedit = next;
        true
    }

    pub(super) fn replace_evaluator_preedit(
        &mut self,
        emacs_frame_id: u64,
        text: String,
        cursor_range: Option<(usize, usize)>,
    ) -> bool {
        let next =
            (!text.is_empty()).then_some((emacs_frame_id, ImePreedit { text, cursor_range }));
        if self.evaluator_preedit == next {
            return false;
        }
        self.evaluator_preedit = next;
        true
    }

    pub(super) fn clear_evaluator_preedit(&mut self) -> bool {
        self.evaluator_preedit.take().is_some()
    }

    pub(super) fn clear(&mut self) {
        self.preedit = None;
    }

    #[cfg(test)]
    pub(super) fn preedit(&self) -> Option<&ImePreedit> {
        self.preedit.as_ref()
    }

    #[cfg(test)]
    pub(super) fn presentation(&self) -> ImePreeditPresentation {
        self.presentation
    }

    #[cfg(test)]
    pub(super) fn set_presentation(&mut self, presentation: ImePreeditPresentation) {
        self.presentation = presentation;
    }

    /// Preedit text to paint as a renderer-side transient overlay.
    ///
    /// Returns `None` under [`ImePreeditPresentation::InlineLayout`] so the
    /// render pass never double-draws a floating box over the layout engine's
    /// inline `before-string` preedit.
    pub(super) fn transient_overlay_preedit(&self) -> Option<&ImePreedit> {
        match self.presentation {
            ImePreeditPresentation::InlineLayout => None,
            ImePreeditPresentation::TransientOverlay => self.preedit.as_ref(),
        }
    }

    pub(super) fn draws_transient_overlay(&self) -> bool {
        self.transient_overlay_preedit().is_some()
    }

    pub(super) fn has_preedit(&self) -> bool {
        self.preedit.is_some()
    }
}

impl ChromeState {
    /// Apply a mouse press on a chrome hit during a popup interaction.
    /// Dismisses popup-related state and records the interaction.
    pub fn press_with_popup(&mut self, press: &ChromePress) {
        self.interaction.menu_bar_active = None;
        self.interaction.compact_bar_menu_active = None;
        let ChromePress::ToolBar(idx) = press;
        self.interaction.toolbar_pressed = Some(*idx);
    }
}

/// Result of a chrome interaction press.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ChromePress {
    ToolBar(u32),
}

/// Which Emacs frame currently owns keyboard, IME, and native focus events
/// within a top-level native OS window.
///
/// Child frames in Neomacs are composited inside their owning top-level
/// native window rather than creating separate OS windows. Tracking this
/// explicitly on each [`GuiFrameWindowState`] routes keyboard/IME input and
/// focus-in/focus-out events to a focused child frame instead of the root
/// frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum WindowInputFocus {
    /// Keyboard and focus events target the owning top-level root frame.
    #[default]
    RootFrame,
    /// Keyboard and focus events target this child frame ID within the window.
    ChildFrame(u64),
}

/// An intra-window focus handoff between two Emacs frames hosted in the
/// same native OS window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IntraWindowFocusTransition {
    pub previous_frame_id: u64,
    pub next_frame_id: u64,
}

/// Result of applying [`WindowCommand::FocusWindow`] to [`GuiFrameWindowManager`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FocusWindowOutcome {
    /// Target top-level window is unknown (neither live nor pending creation).
    Unknown,
    /// Target window was found (live or pending) and focus state updated.
    Applied {
        transition: Option<IntraWindowFocusTransition>,
    },
}

pub(super) use super::native_visibility::{
    NativeVisibilityEffects, NativeVisibilityObservation, NativeWindowVisibility, RestoreRefresh,
    SetVisibilityOutcome,
};

/// Metadata for a secondary frame window materialized by
/// [`GuiFrameWindowManager::process_creates`], used to seed `FrameCoordinator`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CreatedFrameWindow {
    pub emacs_frame_id: u64,
    pub visibility: NativeWindowVisibility,
    pub os_focused: bool,
}

/// What one pass of [`GuiFrameWindowManager::process_creates`] made.
#[derive(Default)]
pub(super) struct CreatedWindows {
    pub frames: Vec<CreatedFrameWindow>,
    /// The only window there is, when the renderer cannot draw on it. The GPU
    /// has to be set up again for this window.
    pub unsupported: Option<Arc<dyn Window>>,
}

/// Per-window state for a top-level GUI frame.
///
/// The frame window lifecycle is modeled as an explicit state machine.
/// Before `resumed`, operations queue into [`FrameLifecycle::Pending`].
/// After the winit window is created, they apply directly through
/// [`FrameLifecycle::Active`].
pub(crate) struct GuiFrameWindowState {
    pub(super) lifecycle: FrameLifecycle,
    /// Logical mapping intent survives native-surface suspension/recreation.
    pub(crate) visibility: NativeWindowVisibility,
    /// A scale notification is not yet a size observation. Keep it out of
    /// committed render geometry until the corresponding native size is known.
    pub(super) pending_scale_factor: Option<f64>,
    /// Which Emacs frame within this native window currently owns keyboard focus.
    pub(super) input_focus: WindowInputFocus,
    /// Whether this native OS window currently holds OS input focus.
    pub(super) os_focused: bool,
    pub render: GuiFrameRenderState,
}

/// Native IME session and cursor-area sync state for one top-level window.
///
/// Unifying `ime_enabled` and `last_cursor_area` makes a disabled session with
/// a cached cursor rectangle unrepresentable and prevents repeated platform
/// `reset_ime_cursor_area` calls (such as macOS `invalidateCharacterCoordinates`
/// / `IMKCFRunLoopWakeUpReliable` Mach IPCs) when no area is active.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum ImeSessionState {
    #[default]
    Disabled,
    Enabled {
        last_cursor_area: Option<ImeCursorArea>,
    },
}

/// Platform `Window::request_ime_update` action required after an
/// [`ImeSessionState`] transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ImeCursorAreaAction {
    NoOp,
    Update(ImeCursorArea),
    ResetToOrigin,
}

impl ImeSessionState {
    pub(super) const fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled { .. })
    }

    /// Preserve whether IME is enabled when attaching a newly created native
    /// window, but clear any cached cursor area so the first real update is not
    /// suppressed on the fresh native handle.
    pub(super) const fn on_window_activated(self) -> Self {
        match self {
            Self::Disabled => Self::Disabled,
            Self::Enabled { .. } => Self::Enabled {
                last_cursor_area: None,
            },
        }
    }

    pub(super) fn enable(&mut self) {
        *self = Self::Enabled {
            last_cursor_area: None,
        };
    }

    pub(super) fn disable(&mut self) -> ImeCursorAreaAction {
        match std::mem::replace(self, Self::Disabled) {
            Self::Enabled {
                last_cursor_area: Some(_),
            } => ImeCursorAreaAction::ResetToOrigin,
            Self::Enabled {
                last_cursor_area: None,
            }
            | Self::Disabled => ImeCursorAreaAction::NoOp,
        }
    }

    pub(super) fn reset_cursor_area(&mut self) -> ImeCursorAreaAction {
        match self {
            Self::Enabled { last_cursor_area } => {
                if last_cursor_area.take().is_some() {
                    ImeCursorAreaAction::ResetToOrigin
                } else {
                    ImeCursorAreaAction::NoOp
                }
            }
            Self::Disabled => ImeCursorAreaAction::NoOp,
        }
    }

    pub(super) fn update_cursor_area(
        &mut self,
        area: ImeCursorArea,
        preedit_active: bool,
    ) -> ImeCursorAreaAction {
        match self {
            Self::Enabled { last_cursor_area } => {
                if *last_cursor_area == Some(area) {
                    ImeCursorAreaAction::NoOp
                } else {
                    *last_cursor_area = Some(area);
                    ImeCursorAreaAction::Update(area)
                }
            }
            Self::Disabled if preedit_active => {
                *self = Self::Enabled {
                    last_cursor_area: Some(area),
                };
                ImeCursorAreaAction::Update(area)
            }
            Self::Disabled => ImeCursorAreaAction::NoOp,
        }
    }
}

/// Outer-position state for a `Pending` primary window before GPU activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PendingWindowPlacement {
    /// Requested by Lisp and not yet applied to any native window.
    Unapplied(WindowPlacement),
    /// Already placed during window creation before GPU startup finished.
    AppliedAtStartup(super::window_position::AppliedStartupFarEdge),
}

impl PendingWindowPlacement {
    pub(super) const fn placement(self) -> WindowPlacement {
        match self {
            Self::Unapplied(placement) => placement,
            Self::AppliedAtStartup(applied) => applied.placement,
        }
    }
}

/// Why a frame has no native window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WindowAbsence {
    /// The event loop cannot make windows yet, or is making this one.
    Startup,
    /// The frame is hidden, or was shown and waits for its window.
    Hidden {
        /// When it was shown last, among the other frames without a window.
        shown: ShowOrder,
        /// Activation requested while there is no window to activate.
        focus: Option<DeferredWindowFocus>,
        /// The fullscreen state the next window gets.
        fullscreen: Option<WantedFullscreen>,
    },
}

/// A fullscreen state to apply to a window that does not exist yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WantedFullscreen {
    mode: WindowFullscreenMode,
    style: FullscreenStyle,
}

impl WantedFullscreen {
    fn new(mode: WindowFullscreenMode, style: FullscreenStyle) -> Option<Self> {
        (mode != WindowFullscreenMode::None).then_some(Self { mode, style })
    }
}

/// How often a window that cannot be made is tried again. The frames shown
/// after it wait so long, because their windows open in order.
const WINDOW_OPEN_ATTEMPTS: u8 = 3;

/// The frame whose window could not be made, and how often that was tried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FailedOpen {
    emacs_frame_id: u64,
    attempts: u8,
}

/// Why a surface cannot show what the renderer draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(super) enum SurfaceMismatch {
    #[error("the adapter cannot present to the window")]
    NotPresentable,
    #[error("the window does not support the renderer's format {0:?}")]
    Format(wgpu::TextureFormat),
}

/// The configuration of a window's surface for a renderer that draws in
/// FORMAT.
pub(super) fn surface_configuration(
    caps: &wgpu::SurfaceCapabilities,
    format: wgpu::TextureFormat,
    size: PhysicalSize<u32>,
) -> Result<wgpu::SurfaceConfiguration, SurfaceMismatch> {
    let Some(&first_alpha_mode) = caps.alpha_modes.first() else {
        return Err(SurfaceMismatch::NotPresentable);
    };
    if caps.formats.is_empty() {
        return Err(SurfaceMismatch::NotPresentable);
    }
    if !caps.formats.contains(&format) {
        return Err(SurfaceMismatch::Format(format));
    }
    let alpha_mode = if caps
        .alpha_modes
        .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
    {
        wgpu::CompositeAlphaMode::PreMultiplied
    } else {
        first_alpha_mode
    };
    Ok(wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        color_space: wgpu::SurfaceColorSpace::Auto,
        width: size.width,
        height: size.height,
        present_mode: crate::presentation::pacing::present_mode(&caps.present_modes),
        alpha_mode,
        view_formats: vec![],
        desired_maximum_frame_latency: crate::presentation::pacing::MAXIMUM_FRAME_LATENCY,
    })
}

/// The order in which frames became visible. Windows are made in this order,
/// as GNU makes them: EWM pairs its frames with their surfaces by it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ShowOrder(u64);

impl ShowOrder {
    fn next(&mut self) -> Self {
        self.0 += 1;
        *self
    }
}

/// What the window system keeps of a window that is hidden.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum HiddenWindowPolicy {
    /// The window stays and is not on the screen.
    #[default]
    Unmapped,
    /// Nothing. A Wayland toplevel is on the screen as long as it exists, so
    /// GTK destroys it and GNU's pgtk frames get another one when shown.
    Closed,
}

impl HiddenWindowPolicy {
    pub(super) fn of(event_loop: &dyn ActiveEventLoop) -> Self {
        #[cfg(target_os = "linux")]
        {
            use winit::platform::wayland::ActiveEventLoopExtWayland;
            if event_loop.is_wayland() {
                return Self::Closed;
            }
        }
        let _ = event_loop;
        Self::Unmapped
    }
}

/// Window lifecycle state machine.
///
/// Mirrors GNU Emacs's frame lifecycle: created, mapped (active),
/// unmapped / destroyed.  Operations are deferred until the native
/// window exists, eliminating ad-hoc `if native.is_some()` checks
/// scattered across ~30 methods.
pub(super) enum FrameLifecycle {
    /// Window before `resumed` — all operations queue here.
    Pending {
        width: u32,
        height: u32,
        scale_factor: f64,
        mouse_hidden_for_typing: bool,
        ime: ImeSessionState,
        chrome: WindowChrome,
        geometry_hints: Option<GuiFrameGeometryHints>,
        /// Outer position requested before the native window went active.
        pending_position: Option<PendingWindowPlacement>,
        absence: WindowAbsence,
    },
    /// Window with a live winit native window and wgpu surface.
    Active {
        native: GuiFrameNativeWindowState,
        mouse_hidden_for_typing: bool,
        ime: ImeSessionState,
        /// Last geometry hints applied to the native window so unchanged
        /// hints do not re-issue `set_min_surface_size` (which on Wayland
        /// unconditionally triggers `request_redraw` / `platform_redraw`).
        applied_geometry_hints: Option<GuiFrameGeometryHints>,
    },
}

impl GuiFrameRenderState {
    fn extend_retained_images(&self, retained: &mut RetainedImageSet) {
        retained.extend(self.compositor.current_frame_media.images().iter());
        for entry in self.compositor.child_frames.frames.values() {
            retained.extend(entry.media.images().iter());
        }
    }

    pub(super) fn new(
        emacs_frame_id: u64,
        device: &wgpu::Device,
        scale_factor: f64,
        fps_enabled: bool,
        at: EventTime,
    ) -> Self {
        Self::with_glyph_atlas(
            emacs_frame_id,
            Some(
                crate::display_raster::DisplayRasterOptions::default()
                    .glyph_atlas(device, scale_factor as f32),
            ),
            fps_enabled,
            at,
        )
    }

    /// A frame render state for a window whose wgpu device does not exist yet.
    ///
    /// The render thread builds `RenderApp` before winit reports `resumed`, so
    /// there is no device to make a glyph atlas from at that point; the atlas
    /// is filled in later by `populate_glyph_atlas`. Device loss takes the same
    /// path in reverse (`clear_gpu_resident_state`), so the atlas-less state is
    /// a permanent part of the frame lifecycle, not a test affordance.
    pub(super) fn new_without_device(
        emacs_frame_id: u64,
        fps_enabled: bool,
        at: EventTime,
    ) -> Self {
        Self::with_glyph_atlas(emacs_frame_id, None, fps_enabled, at)
    }

    /// The one construction path shared by the device and device-less
    /// constructors, which differ only in whether a glyph atlas exists.
    fn with_glyph_atlas(
        emacs_frame_id: u64,
        glyph_atlas: Option<WgpuGlyphAtlas>,
        fps_enabled: bool,
        at: EventTime,
    ) -> Self {
        Self {
            emacs_frame_id,
            font_raster_options: Default::default(),
            compositor: FrameCompositor::new(glyph_atlas),
            present_state: GuiFramePresentState::Suspended,
            chrome: ChromeState::default(),
            pointer_appearance: PointerAppearanceState::default(),
            presented_press: None,
            pending_pointer_damage: [None; 2],
            #[cfg(test)]
            pointer_damage_appearance_lookups: 0,
            deferred_pointer_retirements: Vec::new(),
            overlays: OverlayState {
                bell_flash: super::bell_flash::BellFlashState::default(),
                fps: FpsCounter {
                    enabled: fps_enabled,
                    ..FpsCounter::default()
                },
                typing_speed: TypingSpeedState::default(),
                idle_dim: IdleDimState::new(at),
            },
            frame_post_src: None,
            native_content_src: None,
            child_opacity_src: None,
            child_resize_src: None,
            applied_frame_alpha: 1.0,
            input_method: InputMethodState::default(),
            cursor: CursorState::new(at),
            presented_frame_seq: 0,
            last_presented_frame: None,
            mouse_pos: (0.0, 0.0),
            scroll_input: super::scroll_input::ScrollInput::default(),
            pinch_input: super::pinch_input::PinchInput::default(),
            pointer: RestingPointer::default(),
            native_resize_awaiting: None,
            native_size_move: super::native_size_move::NativeSizeMoveWatch::default(),
        }
    }

    pub(super) fn native_size_move(&self) -> super::native_size_move::NativeSizeMove {
        self.native_size_move.phase()
    }

    pub(super) fn bind_native_size_move(&mut self, phase: Arc<std::sync::atomic::AtomicU8>) {
        self.native_size_move.bind_observed(phase);
    }

    pub(super) fn populate_glyph_atlas(&mut self, device: &wgpu::Device, scale_factor: f64) {
        if self.compositor.glyph_atlas.is_none() {
            self.compositor.glyph_atlas = Some(
                self.font_raster_options
                    .glyph_atlas(device, scale_factor as f32),
            );
        }
    }

    fn set_font_raster_options(&mut self, options: crate::display_raster::DisplayRasterOptions) {
        if self.font_raster_options != options {
            self.compositor.retained_scroll = None;
        }
        self.font_raster_options = options;
        if let Some(atlas) = self.compositor.glyph_atlas.as_mut() {
            options.apply(atlas);
        }
    }

    fn mapping_for_current_frame(
        &self,
        surface: neomacs_display_protocol::DrawableSurface,
    ) -> Option<PresentMapping> {
        let frame = self.compositor.current_frame.as_ref()?;
        let logical_size =
            GeometrySize::<LogicalPixels>::from_px(frame.width, frame.height).ok()?;
        Some(PresentMapping::top_left_clip(
            surface,
            PresentationExtent::new(frame.presentation_id, logical_size),
        ))
    }

    pub(super) fn set_surface_state(&mut self, state: SurfaceState) {
        if let GuiFramePresentState::Drawable { surface, .. } = self.present_state {
            let compatible = matches!(state, SurfaceState::Drawable(next)
                if surface.content_surface() == next.content_surface());
            if !compatible {
                // Historical pane UVs describe the old content geometry. Keep
                // motion/interaction CPU state, but use the established missing-
                // history fallback until an acquired frame publishes placement.
                self.compositor.layout.discard_outgoing_picture();
                self.mark_dirty();
            }
        }
        self.present_state = match state {
            SurfaceState::Suspended => GuiFramePresentState::Suspended,
            SurfaceState::Drawable(surface) => GuiFramePresentState::Drawable {
                surface,
                mapping: self.mapping_for_current_frame(surface),
            },
        };
    }

    fn refresh_present_mapping(&mut self) {
        let GuiFramePresentState::Drawable { surface, .. } = self.present_state else {
            return;
        };
        self.present_state = GuiFramePresentState::Drawable {
            surface,
            mapping: self.mapping_for_current_frame(surface),
        };
    }

    pub(super) const fn present_mapping(&self) -> Option<PresentMapping> {
        match self.present_state {
            GuiFramePresentState::Suspended => None,
            GuiFramePresentState::Drawable { mapping, .. } => mapping,
        }
    }

    pub(super) fn root_frame_point_from_surface(&self, x: f32, y: f32) -> Option<(f32, f32)> {
        let surface_point = neomacs_display_protocol::GeometryPoint::<
            neomacs_display_protocol::RootSurfaceSpace,
            LogicalPixels,
        >::from_px(x, y)
        .ok()?;
        self.present_mapping()?
            .frame_from_surface(surface_point)
            .map(|point| (point.x(), point.y()))
    }

    pub(super) fn surface_point_from_frame(&self, x: f32, y: f32) -> Option<(f32, f32)> {
        let point = neomacs_display_protocol::PresentedFramePoint::from_px(x, y).ok()?;
        let point = self.present_mapping()?.surface_from_frame(point).ok()?;
        Some((point.x(), point.y()))
    }

    /// Project already-applied native controls; scenes never replay setters.
    pub(super) fn apply_frame_opacity(
        &mut self,
        controls: &crate::thread_comm::FrameOpacityState,
    ) -> bool {
        let mut changed = false;
        if let Some(alpha) = controls.applied(self.emacs_frame_id)
            && alpha != self.applied_frame_alpha
        {
            self.applied_frame_alpha = alpha;
            changed = true;
        }
        let mut child_changed = false;
        for (&id, entry) in &mut self.compositor.child_frames.frames {
            if let Some(alpha) = controls.applied(id)
                && alpha != entry.applied_frame_alpha
            {
                entry.applied_frame_alpha = alpha;
                child_changed = true;
            }
        }
        if child_changed {
            self.compositor.current_scene_generation =
                crate::render_thread::frame_state::next_scene_generation();
            self.compositor.current_row_damage = None;
        }
        if changed || child_changed {
            self.compositor.dirty = true;
        }
        changed || child_changed
    }

    // Retained for focused render-state tests; production callers inspect the
    // retained frame through narrower accessors.
    #[allow(dead_code)]
    pub(super) fn current_frame_clone(&self) -> Option<FrameGlyphBuffer> {
        let mut frame = self.compositor.current_frame.clone()?;
        #[cfg(feature = "neo-term")]
        self.compositor.terminal_expansion.compose_into(&mut frame);
        Some(frame)
    }

    /// Whether the retained frame carries a theme-transition effect hint —
    /// `None` when there is no retained frame at all, so a caller can use `?`
    /// exactly as it would with [`Self::current_frame_clone`].
    ///
    /// The offscreen-compositing decision needs this single bit, and cloning a
    /// whole `FrameGlyphBuffer` (glyph vector, window info, cursors, hints,
    /// per-window effects map) to read it cost a full copy on every present,
    /// including cursor-only ones that never look at the glyphs.
    ///
    /// Must be consulted BEFORE [`Self::take_current_frame_for_render`], which
    /// drains the hints out of the retained frame.
    /// Whether this frame must render through the transition offscreen because
    /// a theme change is waiting to be drawn.
    ///
    /// Read before the pending observations are drained. If it were read after,
    /// it would always say no, `compose_offscreen` would be false, and
    /// the crossfade would render down a branch that cannot show it — silently.
    /// The `Option` distinguishes "no frame yet" from "no theme change".
    pub(super) fn pending_theme_change(&self) -> Option<bool> {
        self.compositor
            .current_frame
            .as_ref()
            .map(|_| self.compositor.pending.theme.is_some())
    }

    /// Where a frame-local surface point lands in the presentation being shown.
    ///
    /// The only way to obtain the `PresentationFramePoint` a hit query needs.
    /// While the frame is settled this is the identity and the answer equals
    /// the input; while panes are morphing it undoes the transform the layout
    /// pass drew with, so hit testing and rendering agree by construction
    /// rather than by two call sites happening to compute the same thing.
    ///
    /// Returns `None` only when the point is outside representable geometry.
    fn inverse_map(
        &self,
        frame: &FrameGlyphBuffer,
        x: f32,
        y: f32,
    ) -> Option<neomacs_display_protocol::PresentationFramePoint> {
        let point = neomacs_display_protocol::GeometryPoint::<
            neomacs_display_protocol::RootSurfaceSpace,
            neomacs_display_protocol::LogicalPixels,
        >::from_px(x, y)
        .ok()?;
        self.interaction_projection(frame).map(point)
    }

    /// The projection for `frame`.
    ///
    /// `sample_pane_layout` is the single writer of `compositor.interaction`,
    /// and it writes only while a morph is in flight. Everything else — a
    /// settled root frame, a child frame, a presentation installed but not yet
    /// composed — takes the identity projection synthesised here. Writing a
    /// settled projection at install as well would be redundant at best, and
    /// wrong while a morph was running: it would claim the panes were at their
    /// destination when the last frame drawn had them mid-flight.
    fn interaction_projection(
        &self,
        frame: &FrameGlyphBuffer,
    ) -> std::borrow::Cow<'_, neomacs_display_protocol::InteractionProjection> {
        match &self.compositor.interaction {
            Some(projection) if projection.presentation() == frame.presentation_id => {
                std::borrow::Cow::Borrowed(projection)
            }
            _ => std::borrow::Cow::Owned(neomacs_display_protocol::InteractionProjection::settled(
                frame.presentation_id,
            )),
        }
    }

    /// The immutable buffer currently shown for `target_frame_id`.
    ///
    /// The root frame and a child frame are looked up in different places, and
    /// every hit test needs both the buffer and the projection that belongs to
    /// it; resolving the pair in one place is what keeps them from being
    /// fetched from two different frames.
    pub(super) fn frame_for_target(&self, target_frame_id: u64) -> Option<&FrameGlyphBuffer> {
        if target_frame_id == self.emacs_frame_id {
            self.compositor.current_frame.as_ref()
        } else {
            self.compositor
                .child_frames
                .frames
                .get(&target_frame_id)
                .map(|entry| &entry.frame)
        }
    }

    /// The scroll bar the pointer is over in `frame`, if any.
    ///
    /// Resolved here rather than while drawing, because it is a question about
    /// the composition and the renderer is handed the answer. Asking it at the
    /// draw site meant comparing the window's `mouse_pos` — a root-surface
    /// position — against glyph rects that belong to the destination
    /// presentation. Those are the same pixel only while the panes are
    /// settled; for the length of a `split-window` morph a pane's content is
    /// drawn translated away from where its destination rect says it is, so
    /// the highlight would land on whichever bar happened to sit at the
    /// pointer's unprojected coordinates, or on none.
    ///
    /// `frame` is the buffer being drawn rather than a frame id: a retained
    /// cursor cell renders a mini-frame of the same presentation, and the
    /// answer has to be about the presentation, not about whichever buffer the
    /// compositor is currently holding.
    pub(super) fn hovered_scroll_bar(
        &self,
        frame: &FrameGlyphBuffer,
    ) -> Option<neomacs_display_protocol::ScrollBarIdentity> {
        let (x, y) = self.root_frame_point_from_surface(self.mouse_pos.0, self.mouse_pos.1)?;
        let point = self.inverse_map(frame, x, y)?.in_frame_space();
        let (x, y) = (point.x(), point.y());
        // Last glyph first, so the bar drawn on top wins where two overlap.
        // The draw site could not choose: it re-ran the same test per glyph and
        // lit every bar the pointer fell inside.
        frame.glyphs.iter().rev().find_map(|glyph| {
            let FrameGlyph::ScrollBar {
                x: bar_x,
                y: bar_y,
                width,
                height,
                ..
            } = glyph
            else {
                return None;
            };
            // Inclusive at the far edges, which is the extent the highlight has
            // always had. Half-open would be the more usual convention and is
            // what a hit test that decided anything would need; this one only
            // brightens a colour, and narrowing it would change what a user
            // sees for no reason connected to the space bug being fixed.
            if x < *bar_x || x > *bar_x + *width || y < *bar_y || y > *bar_y + *height {
                return None;
            }
            glyph.scroll_bar_identity()
        })
    }

    /// The glyphs on screen for `target_frame_id`, paired with where a pointer
    /// at frame-local `(x, y)` lands among them.
    ///
    /// Returned together because apart is where they go wrong: glyph rects are
    /// in the destination presentation's coordinates, and while a pane is in
    /// motion the pointer's frame-local position is not. A caller given the
    /// pair cannot reach for the raw coordinates instead, because the hit tests
    /// over these glyphs accept nothing but the witnessed point.
    pub(super) fn glyphs_for_target(&self, target_frame_id: u64) -> Option<&[FrameGlyph]> {
        self.frame_for_target(target_frame_id)
            .map(|frame| frame.glyphs.as_slice())
    }

    pub(super) fn glyph_hit_target(
        &self,
        target_frame_id: u64,
        x: f32,
        y: f32,
    ) -> Option<(&[FrameGlyph], PresentationFramePoint)> {
        let frame = self.frame_for_target(target_frame_id)?;
        let point = self.inverse_map(frame, x, y)?;
        Some((frame.glyphs.as_slice(), point))
    }

    /// The scroll bar a press at frame-local `(x, y)` belongs to.
    ///
    /// The presented regions decide first: a resize handle over the edge of a
    /// bar keeps the press.
    pub(super) fn scroll_bar_pressed_at(
        &self,
        target_frame_id: u64,
        x: f32,
        y: f32,
    ) -> Result<Option<super::scroll_bar_grab::PressedTrack>, PresentedHitError> {
        use neomacs_display_protocol::PresentedRegionKind;
        let Some((_, Some(hit))) = self.presented_region_observation(target_frame_id, x, y)? else {
            return Ok(None);
        };
        if !matches!(
            hit.region().kind(),
            PresentedRegionKind::LeftScrollBar
                | PresentedRegionKind::RightScrollBar
                | PresentedRegionKind::HorizontalScrollBar
        ) {
            return Ok(None);
        }
        Ok(self
            .glyph_hit_target(target_frame_id, x, y)
            .and_then(|(glyphs, point)| super::scroll_bar_grab::ScrollBarTrack::at(glyphs, point)))
    }

    /// Hit-tests pointer semantics from the immutable buffer currently shown
    /// for `target_frame_id`. Coordinates are local to that target frame.
    pub(super) fn presented_pointer_hit(
        &self,
        target_frame_id: u64,
        x: f32,
        y: f32,
    ) -> Result<Option<PresentedPointerHit>, PresentedHitError> {
        let Some(frame) = self.frame_for_target(target_frame_id) else {
            return Ok(None);
        };
        let Some(point) = self.inverse_map(frame, x, y) else {
            return Ok(None);
        };
        let Some(hit) = frame.resolve_presented_hit(PresentedHitQuery::new(point))? else {
            return Ok(None);
        };
        Ok(Some(PresentedPointerHit::new(
            target_frame_id,
            frame.presentation_id,
            hit.interaction(),
            hit.appearance(),
        )))
    }

    /// Resolve semantic geometry from the exact immutable frame presentation.
    pub(super) fn presented_region_hit(
        &self,
        target_frame_id: u64,
        presentation: PresentationId,
        x: f32,
        y: f32,
    ) -> Result<Option<PresentedHit>, PresentedHitError> {
        let Some(frame) = self.frame_for_target(target_frame_id) else {
            return Ok(None);
        };
        let Some(point) = self.inverse_map(frame, x, y) else {
            return Ok(None);
        };
        if point.presentation() != presentation {
            return Err(PresentedHitError::StalePresentation {
                expected: point.presentation(),
                requested: presentation,
            });
        }
        if target_frame_id == self.emacs_frame_id
            && let Some(hit) = self.compositor.input_scroll.hit(point)
        {
            return hit;
        }
        frame
            .resolve_presented_hit(PresentedHitQuery::new(point))
            .map(|hit| hit.and_then(|hit| hit.semantic()))
    }

    pub(super) fn presented_region_observation(
        &self,
        target_frame_id: u64,
        x: f32,
        y: f32,
    ) -> Result<Option<(PresentationId, Option<PresentedHit>)>, PresentedHitError> {
        let Some(presentation) = self
            .frame_for_target(target_frame_id)
            .map(|frame| frame.presentation_id)
        else {
            return Ok(None);
        };
        let hit = self.presented_region_hit(target_frame_id, presentation, x, y)?;
        Ok(Some((presentation, hit)))
    }

    fn presented_pointer_appearance_at(
        &self,
        target: Option<(u64, f32, f32)>,
    ) -> Option<super::state::PresentedAppearanceKey> {
        let (target_frame_id, x, y) = target?;
        match self.presented_pointer_hit(target_frame_id, x, y) {
            Ok(hit) => hit.and_then(|hit| hit.appearance_key()),
            Err(error) => {
                tracing::error!(?error, "rejecting incoherent presented pointer hit");
                None
            }
        }
    }

    /// Pointer damage snapshot taken before a child-frame edit, so the
    /// compositor submodule can pair it with `record_pointer_paint_transition`.
    pub(in crate::render_thread) fn active_pointer_damage(
        &mut self,
    ) -> Option<PendingPointerDamage> {
        let active = self.pointer_appearance.active()?;
        let key = active.key();
        let frame_and_offset = if key.frame_id() == 0 || key.frame_id() == self.emacs_frame_id {
            self.compositor
                .current_frame
                .as_ref()
                .map(|frame| (frame, 0.0, 0.0))
        } else {
            self.compositor
                .child_frames
                .frames
                .get(&key.frame_id())
                .map(|entry| (&entry.frame, entry.abs_x, entry.abs_y))
        };
        let (frame, offset_x, offset_y) = frame_and_offset?;
        if frame.presentation_id != active.presentation() {
            return None;
        }
        #[cfg(test)]
        {
            self.pointer_damage_appearance_lookups += 1;
        }
        let bounds = frame
            .presented_pointer()
            .appearance(active.appearance())?
            .damage_bounds();
        let rect = FrameRect::new(
            bounds.x() + offset_x,
            bounds.y() + offset_y,
            bounds.width(),
            bounds.height(),
        )
        .ok()?;
        Some(PendingPointerDamage::new(key, rect))
    }

    fn invalidate_pointer_damage_rows(&mut self, damage: PendingPointerDamage) {
        let key = damage.key();
        if key.frame_id() != 0 && key.frame_id() != self.emacs_frame_id {
            return;
        }
        let (Some(frame), Some(row_damage)) = (
            self.compositor.current_frame.as_ref(),
            self.compositor.current_row_damage.as_mut(),
        ) else {
            return;
        };
        if frame.presentation_id != key.presentation() {
            return;
        }
        if let Some(appearance) = frame.presented_pointer().appearance(key.appearance()) {
            row_damage.invalidate_pointer_rows(appearance.damage_rows());
        }
    }

    /// Records pointer repaint needs after a child-frame edit changed what the
    /// pointer overlaps. Paired with `active_pointer_damage`.
    pub(in crate::render_thread) fn record_pointer_paint_transition(
        &mut self,
        before: Option<PendingPointerDamage>,
    ) {
        let after = self.active_pointer_damage();
        if let Some(damage) = before {
            self.invalidate_pointer_damage_rows(damage);
        }
        if let Some(damage) = after {
            self.invalidate_pointer_damage_rows(damage);
        }

        if self.pending_pointer_damage.iter().all(Option::is_none) {
            self.pending_pointer_damage[0] = before.or(after);
        }
        let initial = self.pending_pointer_damage[0];
        self.pending_pointer_damage[1] = after.filter(|damage| Some(*damage) != initial);
    }

    #[cfg(test)]
    pub(super) fn pointer_paint_damage(&self) -> [Option<FrameRect>; 2] {
        self.pending_pointer_damage
            .map(|damage| damage.map(PendingPointerDamage::rect))
    }

    #[cfg(test)]
    pub(super) const fn pointer_damage_appearance_lookups(&self) -> usize {
        self.pointer_damage_appearance_lookups
    }

    pub(super) fn finish_pointer_paint_render(&mut self) {
        self.pending_pointer_damage = [None; 2];
    }

    pub(super) fn has_pointer_paint_damage(&self) -> bool {
        self.pending_pointer_damage.iter().any(Option::is_some)
    }

    #[cfg(test)]
    pub(super) fn capture_presented(&mut self, target: Option<PresentedInteractionKey>) {
        self.presented_press = Some(PresentedPressCapture::new(target));
    }

    pub(super) fn capture_presented_at(
        &mut self,
        target: PresentedInteractionKey,
        surface_origin: (f32, f32),
    ) {
        self.presented_press = Some(PresentedPressCapture::with_surface_origin(
            target,
            surface_origin,
        ));
    }

    pub(super) const fn presented_capture(&self) -> Option<PresentedPressCapture> {
        self.presented_press
    }

    pub(super) fn take_presented_capture(&mut self) -> Option<PresentedPressCapture> {
        self.presented_press.take()
    }

    pub(super) fn clear_presented_capture(&mut self) {
        self.presented_press = None;
    }

    /// Apply pointer motion to the immutable root or child presentation that
    /// currently owns the hit. Returns whether the selected paint changed.
    pub(super) fn update_presented_pointer_motion(
        &mut self,
        target: Option<(u64, f32, f32)>,
    ) -> bool {
        let appearance = self.presented_pointer_appearance_at(target);
        if !self.pointer_appearance.hover_would_change(appearance) {
            return false;
        }
        let before = self.active_pointer_damage();
        let changed = self.pointer_appearance.hover(appearance);
        if changed {
            self.record_pointer_paint_transition(before);
            self.mark_dirty();
        }
        changed
    }

    /// The frame under a point of the surface, and the point within it.
    pub(super) fn pointer_owner(&self, x: f32, y: f32) -> PointerOwner {
        let Some((frame_x, frame_y)) = self.root_frame_point_from_surface(x, y) else {
            return PointerOwner::Expose {
                frame_id: self.emacs_frame_id,
                x,
                y,
            };
        };
        if let Some(hit) = self.compositor.child_frames.hit_test(frame_x, frame_y) {
            PointerOwner::Child {
                frame_id: hit.frame_id().get(),
                x: hit.local_x(),
                y: hit.local_y(),
            }
        } else {
            PointerOwner::Root {
                frame_id: self.emacs_frame_id,
                x: frame_x,
                y: frame_y,
            }
        }
    }

    /// Highlight what is under the pointer after RETIRED were replaced or
    /// removed. BEFORE is the damage of the highlight that was shown.
    ///
    /// The pointer did not move, but the text under it may have. GNU's
    /// `frame_up_to_date_hook` (`ns_frame_up_to_date`, src/nsterm.m) calls
    /// `note_mouse_highlight` at the last position after every update.
    pub(in crate::render_thread) fn replace_hovered_presentations(
        &mut self,
        retired: impl IntoIterator<Item = PresentationId>,
        before: Option<PendingPointerDamage>,
    ) {
        let mut changed = false;
        for presentation in retired {
            changed |= self.pointer_appearance.retire(presentation);
        }
        if self.pointer.may_hover() {
            let (x, y) = self.mouse_pos;
            let target = self
                .pointer_owner(x, y)
                .target()
                .map(|(x, y, frame_id)| (frame_id, x, y));
            let appearance = self.presented_pointer_appearance_at(target);
            changed |= self.pointer_appearance.hover(appearance);
        }
        if changed {
            self.record_pointer_paint_transition(before);
            self.mark_dirty();
        }
    }

    /// Apply a primary-button phase after resolving hover from the same
    /// displayed snapshot. Input capture remains owned by the interaction
    /// pipeline; this operation changes only renderer-facing appearance.
    pub(super) fn update_presented_pointer_button(
        &mut self,
        target: Option<(u64, f32, f32)>,
        pressed: bool,
    ) -> bool {
        let appearance = self.presented_pointer_appearance_at(target);
        if !self
            .pointer_appearance
            .button_would_change(appearance, pressed)
        {
            return false;
        }
        let before = self.active_pointer_damage();
        let mut changed = self.pointer_appearance.hover(appearance);
        changed |= if pressed {
            self.pointer_appearance.press()
        } else {
            self.pointer_appearance.release()
        };
        if changed {
            self.record_pointer_paint_transition(before);
            self.mark_dirty();
        }
        changed
    }

    /// Resolve the active runtime appearance only when it belongs to this
    /// exact immutable frame snapshot. Renderer entry points use this seam so
    /// stale state can never become an unqualified appearance ID.
    pub(super) fn pointer_selection_for(
        &self,
        frame: &FrameGlyphBuffer,
    ) -> Option<neomacs_display_protocol::PointerAppearanceSelection> {
        // The projected frame owns a newly resolved pointer map. Appearance
        // IDs from the authoritative frame cannot address it; resolve hover
        // against the exact temporary paint geometry instead.
        if self.compositor.input_scroll.active() {
            if !self.pointer.may_hover() || self.presented_press.is_some() {
                return None;
            }
            let (x, y) = self.root_frame_point_from_surface(self.mouse_pos.0, self.mouse_pos.1)?;
            let point = self.inverse_map(frame, x, y)?;
            let appearance = frame
                .resolve_presented_hit(PresentedHitQuery::new(point))
                .ok()??
                .appearance()?;
            return Some(neomacs_display_protocol::PointerAppearanceSelection::new(
                appearance,
                neomacs_display_protocol::PointerAppearancePhase::Hover,
            ));
        }
        self.pointer_appearance.selection_for(frame)
    }

    pub(super) fn font_metrics(&self) -> (f32, f32, f32) {
        self.compositor
            .glyph_atlas
            .as_ref()
            .map_or((13.0, 17.0, 13.0 * 0.6), |atlas| {
                (
                    atlas.default_font_size(),
                    atlas.default_line_height(),
                    atlas.default_char_width(),
                )
            })
    }

    pub(super) fn set_ime_preedit(
        &mut self,
        text: String,
        cursor_range: Option<(usize, usize)>,
    ) -> bool {
        if !self.input_method.replace_preedit(text, cursor_range) {
            return false;
        }
        self.compositor.dirty = true;
        true
    }

    pub(super) fn clear_ime_preedit(&mut self) -> bool {
        // Cursor synchronization calls this on every poll when the selected
        // window hides its cursor. An already-empty composition owes no paint.
        if !self.input_method.has_preedit() {
            return false;
        }
        self.input_method.clear();
        self.compositor.dirty = true;
        true
    }

    pub(super) fn has_ime_preedit(&self) -> bool {
        self.input_method.has_preedit()
    }

    pub(super) fn update_ime_preedit_for_evaluator(
        &mut self,
        emacs_frame_id: u64,
        text: String,
        cursor_range: Option<(usize, usize)>,
    ) -> bool {
        self.input_method
            .replace_evaluator_preedit(emacs_frame_id, text, cursor_range)
    }

    pub(super) fn clear_ime_preedit_for_evaluator(&mut self) -> bool {
        self.input_method.clear_evaluator_preedit()
    }

    pub(super) fn draws_transient_preedit_overlay(&self) -> bool {
        self.input_method.draws_transient_overlay()
    }

    pub(super) fn mark_dirty(&mut self) {
        self.compositor.dirty = true;
    }

    /// Record a native size report for this window.
    ///
    /// A report whose extent the retained presentation already has is not a
    /// change: GNU skips an unchanged native size (gtkutil.c:1146-1150) and
    /// the evaluator publishes a frame only when the root window's bounds
    /// move, so latching on it would leave nothing able to clear the latch.
    pub(super) fn note_native_resize(&mut self, width: u32, height: u32) {
        self.note_native_resize_at(width, height, observe_platform_now());
    }

    /// [`Self::note_native_resize`] observed at the pass instant.
    ///
    /// A repeated report of a changed extent updates the requested target but
    /// keeps the first report's deadline: a continuous drag, or a stream of
    /// state-only reports while the evaluator lags, must not push the bounded
    /// wait forward one second at a time. Only a presentation matching the
    /// target, or a report the retained presentation already matches, ends
    /// the wait.
    ///
    /// An *expired* wait is not a wait. It is what remains when the evaluator
    /// never reproduces the requested extent (the minimum-size clamp the
    /// failsafe exists for), and reusing it would keep its past deadline and
    /// leave every later resize unwithheld, reinstating the #178 staleness.
    fn note_native_resize_at(&mut self, width: u32, height: u32, now: EventTime) {
        if self.retained_extent_matches(width, height) {
            self.native_resize_awaiting = None;
            self.native_size_move.sync_withheld_timer(false);
            return;
        }
        let retained_extent = self.retained_extent();
        match self.native_resize_awaiting {
            Some(ref mut awaiting) if now < awaiting.effective_deadline() => {
                awaiting.width = width;
                awaiting.height = height;
            }
            Some(ref mut awaiting)
                if now < awaiting.deadline
                    && matches!(
                        awaiting.progress,
                        NativeResizeProgress::ChasingIntermediate { .. }
                    ) =>
            {
                // Interactive drag grace already elapsed for a freshly relaid
                // frame (within the outer 1 s bound): retarget without
                // re-arming a fresh 1 s freeze so the pending render presents
                // immediately. Once the outer deadline expires, fall through
                // to start a fresh wait so later resizes never stay permanently
                // unwithheld (#178).
                awaiting.width = width;
                awaiting.height = height;
            }
            _ => {
                self.native_resize_awaiting = Some(NativeResizeAwaiting {
                    width,
                    height,
                    grace_anchor: now,
                    deadline: now.plus(NATIVE_RESIZE_WITHHOLD_LIMIT),
                    progress: NativeResizeProgress::AwaitingFirstRelaid {
                        baseline_extent: retained_extent,
                    },
                });
            }
        }
        self.native_size_move
            .sync_withheld_timer(self.native_resize_withheld_at(now));
    }

    /// Whether drawing the retained presentation would put a layout for a
    /// different extent on the current surface.
    pub(super) fn native_resize_withheld(&self) -> bool {
        self.native_resize_withheld_at(observe_platform_now())
    }

    fn native_resize_withheld_at(&self, now: EventTime) -> bool {
        let Some(awaiting) = self.native_resize_awaiting else {
            return false;
        };
        now < awaiting.effective_deadline()
            && !self.retained_extent_matches(awaiting.width, awaiting.height)
    }

    /// When the bounded wait expires, observed at the pass instant, so the
    /// frame coordinator can schedule the failsafe presentation instead of
    /// relying on an unrelated event to wake the loop. `None` once the wait
    /// has expired or been answered. This must agree with
    /// [`Self::has_presentable_dirty_content_at`] for the same `now`: the
    /// demand declaration retracts the previous schedule and this call
    /// re-arms it, so two clock reads straddling the deadline would drop the
    /// wake entirely.
    pub(super) fn native_resize_withhold_deadline_at(&self, now: EventTime) -> Option<EventTime> {
        let awaiting = self.native_resize_awaiting?;
        let deadline = awaiting.effective_deadline();
        (now < deadline && !self.retained_extent_matches(awaiting.width, awaiting.height))
            .then_some(deadline)
    }

    fn frame_extent(frame: &FrameGlyphBuffer) -> (u32, u32) {
        (
            frame.width.round().max(0.0) as u32,
            frame.height.round().max(0.0) as u32,
        )
    }

    fn retained_extent(&self) -> Option<(u32, u32)> {
        self.compositor
            .current_frame
            .as_ref()
            .map(Self::frame_extent)
    }

    fn retained_extent_matches(&self, width: u32, height: u32) -> bool {
        self.retained_extent() == Some((width, height))
    }

    /// Test convenience: sample the platform clock. Production demand
    /// decisions go through [`Self::has_presentable_dirty_content_at`] so one
    /// pass observes one instant.
    #[cfg(test)]
    pub(super) fn has_presentable_dirty_content(&self) -> bool {
        self.has_presentable_dirty_content_at(observe_platform_now())
    }

    /// [`Self::has_presentable_dirty_content`] observed at the pass instant.
    /// The frame coordinator must use this form: its retract of the Redisplay
    /// reason and [`Self::native_resize_withhold_deadline_at`] must be decided
    /// from the same `now`.
    pub(super) fn has_presentable_dirty_content_at(&self, now: EventTime) -> bool {
        self.compositor.dirty
            && self.compositor.current_frame.is_some()
            && !self.native_resize_withheld_at(now)
    }

    /// Whether only the cursor layer needs to reach the screen. Never true at
    /// the same time as a content repaint is owed: the caller checks
    /// [`Self::has_presentable_dirty_content_at`] first and that wins.
    /// Test convenience: sample the platform clock.
    #[cfg(test)]
    pub(super) fn has_presentable_cursor_change(&self) -> bool {
        self.has_presentable_cursor_change_at(observe_platform_now())
    }

    /// [`Self::has_presentable_cursor_change`] observed at the pass instant.
    #[cfg(test)]
    pub(super) fn has_presentable_cursor_change_at(&self, now: EventTime) -> bool {
        self.compositor.cursor_dirty != super::frame_compositor::CursorDirty::None
            && self.compositor.current_frame.is_some()
            && !self.native_resize_withheld_at(now)
    }

    /// Whether a discrete cursor change (blink toggle, forced blink-on, or
    /// final settled interpolation sample) owes an immediate
    /// `Cadence::NextPresentation` frame. Intermediate motion samples stay
    /// paced by `DemandReason::CursorMotion` (`Cadence::MaxRate`).
    pub(super) fn has_immediate_cursor_change_at(&self, now: EventTime) -> bool {
        self.compositor.cursor_dirty == super::frame_compositor::CursorDirty::Immediate
            && self.compositor.current_frame.is_some()
            && !self.native_resize_withheld_at(now)
    }

    /// Consume only the damage the selected rendering strategy will paint.
    /// A cursor composite cannot satisfy pending scene damage, even if it
    /// reaches the surface before the scene's paced redisplay deadline.
    pub(super) fn begin_presentable_render(&mut self, work: RenderWork) {
        match work {
            RenderWork::None => return,
            RenderWork::CompositeOnly { .. } => {}
            RenderWork::RepaintLayers { .. } | RenderWork::RebuildScene => {
                self.compositor.dirty = false;
            }
        }
        self.compositor.cursor_dirty = super::frame_compositor::CursorDirty::None;
        // The measurement baseline advances here and nowhere else, because this
        // is the first point at which the retained presentation is committed to
        // reaching the screen. Advancing it at install instead would let a
        // presentation that was superseded before any frame drew it become the
        // thing the next commit is measured against — see the note on
        // `FrameCompositor::baseline`.
        let Some(frame) = self.compositor.current_frame.as_ref() else {
            return;
        };
        if matches!(
            work,
            RenderWork::RepaintLayers { .. } | RenderWork::RebuildScene
        ) {
            let presented_extent = Self::frame_extent(frame);
            if let Some(awaiting) = self.native_resize_awaiting
                && ((awaiting.width == presented_extent.0 && awaiting.height == presented_extent.1)
                    || matches!(
                        awaiting.progress,
                        NativeResizeProgress::ChasingIntermediate { .. }
                    ))
            {
                // A freshly relaid frame (exact match or interactive-drag
                // intermediate after grace) is now reaching the surface. Clear
                // the wait so clamped/rounded frames never freeze subsequent
                // edits and any later compositor resize starts cleanly from
                // this newly presented baseline.
                self.native_resize_awaiting = None;
                self.native_size_move.sync_withheld_timer(false);
            }
        }
        let presentation = frame.presentation_id;
        if self
            .compositor
            .baseline
            .as_ref()
            .is_some_and(|baseline| baseline.presentation == presentation)
        {
            // Already the baseline. Composing the same presentation again — a
            // cursor blink, a pointer repaint — must not re-promote, or the
            // staged anchors (now empty, or belonging to a later install) would
            // replace the ones this presentation was measured with.
            return;
        }
        let window_infos = frame.window_infos.clone();
        let background = frame.background;
        self.compositor.baseline = Some(super::frame_compositor::MeasurementBaseline {
            presentation,
            window_infos,
            background,
        });
        self.compositor.scroll_anchors =
            std::mem::take(&mut self.compositor.incoming_scroll_anchors);
        self.compositor.reflow_imprints =
            std::mem::take(&mut self.compositor.incoming_reflow_imprints);
    }

    pub(super) fn set_dirty(&mut self, dirty: bool) {
        self.compositor.dirty = dirty;
        if dirty {
            return;
        }
        // Starting a frame satisfies the cursor layer too: every render path
        // draws the cursor at its current blink state.
        self.compositor.cursor_dirty = super::frame_compositor::CursorDirty::None;
    }

    pub(super) fn clear_all_chrome_pressed(&mut self) {
        self.clear_presented_capture();
        self.chrome.interaction.compact_bar_tool_pressed = None;
        self.chrome.interaction.toolbar_pressed = None;
        self.chrome.interaction.toolbar_press_captured = false;
        self.mark_dirty();
    }

    pub(super) fn set_emacs_frame_id(&mut self, frame_id: u64) {
        self.emacs_frame_id = frame_id;
    }

    pub(super) fn set_mouse_pos(&mut self, pos: (f32, f32)) {
        self.mouse_pos = pos;
        self.pointer.enter();
    }

    pub(super) fn clear_pointer_hover(&mut self) -> bool {
        self.pointer.leave();
        let before = self.active_pointer_damage();
        let changed = self.pointer_appearance.hover(None);
        if changed {
            self.record_pointer_paint_transition(before);
            self.mark_dirty();
        }
        changed
    }

    pub(super) fn route_presentation_retirement(&mut self, presentation: u64) -> Option<u64> {
        let pinned = self
            .presented_capture()
            .and_then(|capture| capture.target())
            .is_some_and(|target| target.presentation().get() == presentation);
        if pinned {
            if !self.deferred_pointer_retirements.contains(&presentation) {
                self.deferred_pointer_retirements.push(presentation);
            }
            None
        } else {
            Some(presentation)
        }
    }

    pub(super) fn take_deferred_pointer_retirements(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.deferred_pointer_retirements)
    }

    pub(super) fn cancel_pointer_interaction(&mut self) -> (bool, Vec<u64>) {
        let previous_chrome = self.chrome.interaction;
        let before = self.active_pointer_damage();
        let visual_changed = self.pointer_appearance.cancel();
        self.pointer.leave();
        self.scroll_input.reset();
        self.pinch_input.reset();
        self.chrome.interaction.clear_menu_bar();
        self.clear_presented_capture();
        self.chrome.interaction.clear_toolbar();
        self.chrome.interaction.toolbar_press_captured = false;
        self.chrome.interaction.clear_compact_bar();
        let changed = visual_changed || self.chrome.interaction != previous_chrome;
        if changed {
            if visual_changed {
                self.record_pointer_paint_transition(before);
            }
            self.mark_dirty();
        }
        (changed, self.take_deferred_pointer_retirements())
    }

    #[cfg(test)]
    pub(super) fn set_current_frame(
        &mut self,
        frame: Option<crate::core::frame_glyphs::FrameGlyphBuffer>,
        row_damage: Option<neomacs_renderer_wgpu::FrameRowDamage>,
        scroll_anchors: super::frame_compositor::ScrollAnchorsByWindow,
        reflow_imprints: super::frame_compositor::ReflowImprintsByWindow,
    ) -> Option<ActivePresentationTransition> {
        let media = frame
            .as_ref()
            .map(neomacs_display_protocol::FrameMediaInventory::from_frame)
            .unwrap_or_default();
        self.set_current_frame_with_media(frame, media, row_damage, scroll_anchors, reflow_imprints)
    }

    pub(super) fn set_current_frame_with_media(
        &mut self,
        frame: Option<crate::core::frame_glyphs::FrameGlyphBuffer>,
        media: neomacs_display_protocol::FrameMediaInventory,
        row_damage: Option<neomacs_renderer_wgpu::FrameRowDamage>,
        scroll_anchors: super::frame_compositor::ScrollAnchorsByWindow,
        reflow_imprints: super::frame_compositor::ReflowImprintsByWindow,
    ) -> Option<ActivePresentationTransition> {
        // One observation for the whole install: every measurement below is
        // about the same moment, so they must not each mint a slightly later
        // time and disagree about when the presentation arrived.
        let installed_at = neomacs_display_protocol::frame_time::observe_platform_now();
        // Selection and theme are observed unconditionally: neither is layout
        // motion, and a theme changed mid-drag must still cross-fade.
        self.observe_selection_change(frame.as_ref());
        self.observe_theme_change(frame.as_ref());
        // Viewport, reflow and pane motion are all measured against the
        // presentation being replaced, while both sets of anchors are still in
        // hand — but only when this presentation is something to travel to.
        super::frame_compositor::layout_continuity::LayoutContinuity::of(
            frame.as_ref(),
            &scroll_anchors,
            &reflow_imprints,
            installed_at,
        )
        .apply(self);
        // Install-or-expire retained coverage before anything consults it: the
        // renewal decision is per publish, and reconcile/push/paint below must
        // all see the same verdict for this presentation.
        if let Some(frame) = frame.as_ref() {
            self.compositor.coverage_retention.refresh(frame);
        }
        if let Some(window) = self
            .compositor
            .input_scroll
            .reconcile(&self.compositor.coverage_retention, frame.as_ref())
        {
            // Projected motion has already been drawn; do not animate it twice.
            self.compositor
                .pending
                .scrolls
                .retain(|scroll| scroll.window != window);
        }
        // Staged, not installed: these describe the incoming presentation, and
        // they become the baseline only if a frame is actually drawn from it.
        self.compositor.incoming_reflow_imprints = reflow_imprints;
        self.compositor.incoming_scroll_anchors = scroll_anchors;
        let before = self.active_pointer_damage();
        let previous_presentation = self
            .compositor
            .current_frame
            .as_ref()
            .map(|frame| frame.presentation_id);
        let next_presentation = frame.as_ref().map(|frame| frame.presentation_id);
        let transition = next_presentation.and_then(|current| {
            ActivePresentationTransition::between(previous_presentation, current)
        });
        self.compositor.child_frames.set_root_frame(frame.as_ref());
        if let Some(frame) = frame.as_ref() {
            // Exact-extent presentations answer the native size report
            // immediately. A presentation already in flight when the resize
            // began (matching `baseline_extent`) keeps the full failsafe
            // withhold; a freshly relaid intermediate extent during an active
            // drag transitions to the short interactive settle grace.
            let extent = Self::frame_extent(frame);
            if let Some(ref mut awaiting) = self.native_resize_awaiting {
                if awaiting.width == extent.0 && awaiting.height == extent.1 {
                    self.native_resize_awaiting = None;
                } else if let NativeResizeProgress::AwaitingFirstRelaid { baseline_extent } =
                    awaiting.progress
                    && baseline_extent != Some(extent)
                {
                    let grace_deadline =
                        awaiting.grace_anchor.plus(INTERACTIVE_RESIZE_SETTLE_GRACE);
                    awaiting.progress = NativeResizeProgress::ChasingIntermediate {
                        grace_deadline: if grace_deadline < awaiting.deadline {
                            grace_deadline
                        } else {
                            awaiting.deadline
                        },
                    };
                }
            }
        }
        let has_frame = frame.is_some();
        self.compositor.current_frame = frame;
        if has_frame {
            self.native_size_move
                .sync_withheld_timer(self.native_resize_withheld());
        }
        self.compositor.current_frame_media = media;
        #[cfg(feature = "neo-term")]
        {
            self.compositor.terminal_expansion = TerminalExpansion::default();
        }
        #[cfg(feature = "video")]
        self.refresh_visible_videos();
        self.refresh_present_mapping();
        self.compositor.current_scene_generation = super::frame_state::next_scene_generation();
        self.compositor.current_row_damage = row_damage;
        self.replace_hovered_presentations(
            previous_presentation.filter(|previous| Some(*previous) != next_presentation),
            before,
        );
        transition
    }

    #[cfg(test)]
    pub(super) fn with_chrome_interaction_mut(
        &mut self,
        f: impl FnOnce(&mut GuiChromeInteractionState),
    ) -> bool {
        let previous = self.chrome.interaction;
        f(&mut self.chrome.interaction);
        let changed = self.chrome.interaction != previous;
        if changed {
            self.compositor.dirty = true;
        }
        changed
    }

    /// Take the retained presentation to draw from.
    ///
    /// Takes the acquisition proof because this drains the frame's one-shot
    /// transition hints: doing it above a surface-loss return would consume
    /// them for a frame that is then abandoned, and they would never be drawn.
    pub(super) fn take_current_frame_for_render(
        &mut self,
        _acquired: &super::render_pass::surface::SurfaceAcquired,
    ) -> Option<FrameGlyphBuffer> {
        let current_frame = self.compositor.current_frame.as_mut()?;
        let mut frame = Self::take_frame_for_render(current_frame);
        self.compositor.input_scroll.paint(&mut frame);
        #[cfg(feature = "neo-term")]
        self.compositor.terminal_expansion.compose_into(&mut frame);
        Some(frame)
    }

    pub(super) fn take_frame_for_render(current_frame: &mut FrameGlyphBuffer) -> FrameGlyphBuffer {
        let transition_hints = current_frame.take_transition_hints();
        let mut frame = current_frame.clone();
        frame.transition_hints = transition_hints;
        frame
    }
}

impl FrameLifecycle {
    pub fn native(&self) -> Option<&GuiFrameNativeWindowState> {
        match self {
            Self::Active { native, .. } => Some(native),
            _ => None,
        }
    }

    pub fn native_mut(&mut self) -> Option<&mut GuiFrameNativeWindowState> {
        match self {
            Self::Active { native, .. } => Some(native),
            _ => None,
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self, Self::Active { .. })
    }

    /// The window that startup makes does not exist yet. A hidden frame does
    /// not wait for one.
    pub(super) fn awaits_startup_window(&self) -> bool {
        matches!(
            self,
            Self::Pending {
                absence: WindowAbsence::Startup,
                ..
            }
        )
    }

    pub fn window(&self) -> Option<&Arc<dyn Window>> {
        self.native().map(|n| &n.window)
    }

    pub fn native_size(&self) -> (u32, u32) {
        match self {
            Self::Active { native, .. } => (native.width, native.height),
            Self::Pending { width, height, .. } => (*width, *height),
        }
    }

    pub fn scale_factor(&self) -> f64 {
        match self {
            Self::Active { native, .. } => native.scale_factor,
            Self::Pending { scale_factor, .. } => *scale_factor,
        }
    }

    pub fn chrome(&self) -> &WindowChrome {
        match self {
            Self::Active { native, .. } => &native.chrome,
            Self::Pending { chrome, .. } => chrome,
        }
    }

    pub fn chrome_mut(&mut self) -> &mut WindowChrome {
        match self {
            Self::Active { native, .. } => &mut native.chrome,
            Self::Pending { chrome, .. } => chrome,
        }
    }

    pub fn ime_state(&self) -> ImeSessionState {
        match self {
            Self::Active { ime, .. } => *ime,
            Self::Pending { ime, .. } => *ime,
        }
    }

    pub fn ime_enabled(&self) -> bool {
        self.ime_state().is_enabled()
    }

    pub fn mouse_hidden_for_typing(&self) -> bool {
        match self {
            Self::Active {
                mouse_hidden_for_typing: m,
                ..
            } => *m,
            Self::Pending {
                mouse_hidden_for_typing: m,
                ..
            } => *m,
        }
    }

    pub fn set_mouse_hidden_for_typing(&mut self, hidden: bool) {
        match self {
            Self::Active {
                mouse_hidden_for_typing: m,
                ..
            } => *m = hidden,
            Self::Pending {
                mouse_hidden_for_typing: m,
                ..
            } => *m = hidden,
        }
    }

    pub fn geometry_hints(&self) -> Option<GuiFrameGeometryHints> {
        match self {
            Self::Pending { geometry_hints, .. } => *geometry_hints,
            _ => None,
        }
    }

    pub fn request_redraw(&self) {
        if let Self::Active { native, .. } = self {
            super::frame_stats::count(&super::frame_stats::REDRAW_REQUESTS);
            native.window.request_redraw();
        }
    }
}

/// Platform policy governing when a newly created native window is mapped.
// Each host target constructs one variant via `for_host()`; both are unit-tested.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InitialWindowPresentationPolicy {
    /// Pass the requested initial visibility directly to `create_window`
    /// (Wayland, X11, Windows: compositor/WM manages initial mapping and
    /// configure-before-commit).
    MapAtCreate,
    /// Create the native window hidden, synchronously apply initial content
    /// size, titlebar/appearance/background chrome, geometry hints, and icon,
    /// then reveal it (macOS AppKit: avoids showing an unconfigured transparent
    /// window and suppresses the post-map resize/style-mask border animation).
    ConfigureHiddenThenReveal,
}

/// Reveal action executed once initial native chrome and geometry are applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InitialRevealAction {
    /// Window stays hidden (`WindowVisibility::Invisible`).
    KeepHidden,
    /// Map the already-configured window (`WindowVisibility::Visible`).
    ShowVisible,
    /// Map and immediately miniaturize (`WindowVisibility::Iconified`).
    ShowIconified,
    /// Window was already mapped at creation; only miniaturize if iconified.
    AlreadyMapped { iconify: bool },
}

impl InitialWindowPresentationPolicy {
    pub(super) const fn for_host() -> Self {
        std::cfg_select! {
            target_os = "macos" => { Self::ConfigureHiddenThenReveal }
            _ => { Self::MapAtCreate }
        }
    }

    pub(super) const fn create_visible(self, visibility: WindowVisibility) -> bool {
        match self {
            Self::MapAtCreate => visibility.is_visible_or_iconified(),
            Self::ConfigureHiddenThenReveal => false,
        }
    }

    pub(super) const fn post_configure_reveal(
        self,
        visibility: WindowVisibility,
    ) -> InitialRevealAction {
        match (self, visibility) {
            (Self::MapAtCreate, WindowVisibility::Iconified) => {
                InitialRevealAction::AlreadyMapped { iconify: true }
            }
            (Self::MapAtCreate, WindowVisibility::Visible | WindowVisibility::Invisible) => {
                InitialRevealAction::AlreadyMapped { iconify: false }
            }
            (Self::ConfigureHiddenThenReveal, WindowVisibility::Visible) => {
                InitialRevealAction::ShowVisible
            }
            (Self::ConfigureHiddenThenReveal, WindowVisibility::Iconified) => {
                InitialRevealAction::ShowIconified
            }
            (Self::ConfigureHiddenThenReveal, WindowVisibility::Invisible) => {
                InitialRevealAction::KeepHidden
            }
        }
    }
}

pub(super) fn apply_initial_reveal(window: &dyn Window, action: InitialRevealAction) {
    match action {
        InitialRevealAction::KeepHidden | InitialRevealAction::AlreadyMapped { iconify: false } => {
        }
        InitialRevealAction::AlreadyMapped { iconify: true } => {
            window.set_minimized(true);
        }
        InitialRevealAction::ShowVisible => {
            window.set_visible(true);
        }
        InitialRevealAction::ShowIconified => {
            window.set_visible(true);
            window.set_minimized(true);
        }
    }
}

pub(super) fn apply_window_visibility(window: &dyn Window, visibility: WindowVisibility) {
    match visibility {
        WindowVisibility::Visible => {
            window.set_visible(true);
            window.set_minimized(false);
        }
        WindowVisibility::Iconified => {
            window.set_visible(true);
            window.set_minimized(true);
        }
        WindowVisibility::Invisible => {
            window.set_minimized(false);
            window.set_visible(false);
        }
    }
}

impl GuiFrameWindowState {
    /// Where an activation waits while the frame is hidden without a window.
    fn hidden_focus_mut(&mut self) -> Option<&mut Option<DeferredWindowFocus>> {
        match &mut self.lifecycle {
            FrameLifecycle::Pending {
                absence: WindowAbsence::Hidden { focus, .. },
                ..
            } => Some(focus),
            FrameLifecycle::Pending {
                absence: WindowAbsence::Startup,
                ..
            }
            | FrameLifecycle::Active { .. } => None,
        }
    }

    /// The state of a frame that is created hidden where that means that it
    /// has no window.
    fn hidden(req: PendingWindow, chrome: WindowChrome, render: GuiFrameRenderState) -> Self {
        // No window tells the scale yet. The window that shows the frame
        // reports it, and the size is in logical pixels until then.
        let scale_factor = 1.0;
        let size =
            window_size_from_emacs_pixels(req.width, req.height).to_physical::<u32>(scale_factor);
        Self {
            visibility: NativeWindowVisibility::Invisible,
            pending_scale_factor: None,
            input_focus: req.input_focus,
            os_focused: false,
            lifecycle: FrameLifecycle::Pending {
                width: size.width,
                height: size.height,
                scale_factor,
                mouse_hidden_for_typing: req.mouse_hidden_for_typing,
                ime: ImeSessionState::Disabled,
                chrome,
                geometry_hints: req.geometry_hints,
                pending_position: req.position.map(PendingWindowPlacement::Unapplied),
                absence: WindowAbsence::Hidden {
                    shown: req.shown,
                    focus: req.pending_focus,
                    fullscreen: req.fullscreen,
                },
            },
            render,
        }
    }

    /// Close the native window of a hidden frame. What the frame shows stays,
    /// and its next window starts from it.
    fn close_native_window(&mut self, shown: ShowOrder) -> Option<WindowId> {
        let FrameLifecycle::Active {
            native,
            mouse_hidden_for_typing,
            applied_geometry_hints,
            ..
        } = &self.lifecycle
        else {
            return None;
        };
        let closed = native.window.id();
        let (width, height) = native.content_size();
        // Closed windows are Wayland's, which has the native style only.
        let fullscreen =
            WantedFullscreen::new(native.observed_fullscreen_mode(), FullscreenStyle::Native);
        let pending = FrameLifecycle::Pending {
            width,
            height,
            scale_factor: native.scale_factor,
            mouse_hidden_for_typing: *mouse_hidden_for_typing,
            ime: ImeSessionState::Disabled,
            chrome: native.chrome.clone(),
            geometry_hints: *applied_geometry_hints,
            pending_position: None,
            absence: WindowAbsence::Hidden {
                shown,
                focus: None,
                fullscreen,
            },
        };
        self.lifecycle = pending;
        self.pending_scale_factor = None;
        self.os_focused = false;
        self.render.set_surface_state(SurfaceState::Suspended);
        Some(closed)
    }

    /// What the next window of a frame is made from, when the frame was hidden
    /// without one and is shown again.
    fn window_to_reopen(&self) -> Option<PendingWindow> {
        let FrameLifecycle::Pending {
            width,
            height,
            scale_factor,
            chrome,
            geometry_hints,
            pending_position,
            mouse_hidden_for_typing,
            absence:
                WindowAbsence::Hidden {
                    shown,
                    focus,
                    fullscreen,
                },
            ..
        } = &self.lifecycle
        else {
            return None;
        };
        let visibility = match self.visibility {
            NativeWindowVisibility::Visible => WindowVisibility::Visible,
            NativeWindowVisibility::Iconified(_) => WindowVisibility::Iconified,
            NativeWindowVisibility::Invisible => return None,
        };
        let (width, height) =
            super::state::emacs_pixels_from_window_size(*width, *height, *scale_factor);
        Some(PendingWindow {
            emacs_frame_id: self.render.emacs_frame_id,
            width,
            height,
            title: chrome.title.clone(),
            geometry_hints: *geometry_hints,
            // Only X11 has such windows, and it keeps a hidden one.
            override_redirect: false,
            visibility,
            position: pending_position.map(PendingWindowPlacement::placement),
            pending_focus: *focus,
            input_focus: self.input_focus,
            appearance: chrome.appearance,
            transparent_titlebar: chrome.transparent_titlebar,
            background: chrome.initial_background,
            decorated: chrome.decorations_enabled,
            shown: *shown,
            mouse_hidden_for_typing: *mouse_hidden_for_typing,
            fullscreen: *fullscreen,
        })
    }

    pub(super) fn set_visibility(
        &mut self,
        visibility: WindowVisibility,
    ) -> NativeVisibilityEffects {
        let (next, effects) = self.visibility.apply_programmatic_request(visibility);
        self.visibility = next;
        if let Some(window) = self.window() {
            apply_window_visibility(window.as_ref(), visibility);
        }
        effects
    }

    pub(super) fn reconcile_native_visibility(
        &mut self,
        observation: NativeVisibilityObservation,
    ) -> NativeVisibilityEffects {
        let (next, effects) = self.visibility.reconcile_observation(observation);
        self.visibility = next;
        effects
    }

    /// Refresh swapchain configuration, dirty render state, fullscreen mode,
    /// and real on-screen outer position when a frame returns to visible
    /// (matching GNU `src/w32term.c:5830-5905` restoring `left_pos`/`top_pos`
    /// and `fullscreen = maximized` after iconification).
    pub(super) fn refresh_surface_and_geometry_after_restore(
        &mut self,
        comms: &crate::thread_comm::RenderComms,
        emacs_frame_id: u64,
        fullscreen_context: FullscreenObservationContext,
        refresh: RestoreRefresh,
    ) {
        if !refresh.needs_surface_refresh() {
            return;
        }
        if let FrameLifecycle::Active { native, .. } = &mut self.lifecycle {
            native.mark_surface_needs_configure();
            native.observe_and_publish_fullscreen(comms, emacs_frame_id, fullscreen_context);
            if refresh.publishes_position()
                && self
                    .visibility
                    .allows_position_publication(native.window.is_minimized())
            {
                native.observe_and_publish_outer_position_with_notify(
                    comms,
                    emacs_frame_id,
                    crate::thread_comm::WindowMoveNotify::PositionOnly,
                );
            }
        }
        self.render.mark_dirty();
    }

    /// Seed pending primary window metadata from [`super::startup::InitialWindowPreparation`]
    /// before native window creation so the first window opens with its final
    /// title, chrome, position, geometry hints, and background color.
    pub(super) fn apply_initial_preparation(
        &mut self,
        preparation: &super::startup::InitialWindowPreparation,
    ) {
        self.set_visibility(preparation.visibility);
        self.set_decorations(preparation.decorated);
        let chrome = self.chrome_mut();
        if let Some(title) = &preparation.title {
            chrome.title = title.clone();
        }
        chrome.appearance = preparation.appearance;
        chrome.transparent_titlebar = preparation.transparent_titlebar;
        chrome.initial_background = preparation.background;
        if let Some(hints) = preparation.geometry_hints {
            self.apply_geometry_hints(hints);
        }
        if let Some(placement) = preparation.position {
            self.set_outer_position(placement);
        }
    }

    /// Inspect any queued outer position on a `Pending` window without consuming it.
    pub(super) fn pending_position(&self) -> Option<WindowPlacement> {
        match &self.lifecycle {
            FrameLifecycle::Pending {
                pending_position, ..
            } => pending_position.map(PendingWindowPlacement::placement),
            FrameLifecycle::Active { .. } => None,
        }
    }

    /// Take a queued outer position from a `Pending` window once applied via
    /// `WindowAttributes::with_position` after `create_window` succeeds.  An
    /// offset from a far edge stays: it is applied when the window is active
    /// and has its final size.
    pub(super) fn take_pending_position(&mut self) -> Option<(i32, i32)> {
        match &mut self.lifecycle {
            FrameLifecycle::Pending {
                pending_position, ..
            } => {
                let fixed = pending_position
                    .map(PendingWindowPlacement::placement)
                    .and_then(WindowPlacement::fixed);
                if fixed.is_some() {
                    *pending_position = None;
                }
                fixed
            }
            FrameLifecycle::Active { .. } => None,
        }
    }

    /// Record that a `Pending` window's non-fixed placement was already applied
    /// during window creation, together with the requested coordinate, outer
    /// size, and post-reveal outer position in Emacs pixels.
    pub(super) fn mark_pending_position_applied_at_startup(
        &mut self,
        requested_emacs_position: EmacsPosition,
        placed_outer_size: EmacsSize,
        placed_emacs_position: Option<EmacsPosition>,
    ) {
        if let FrameLifecycle::Pending {
            pending_position: Some(slot),
            ..
        } = &mut self.lifecycle
        {
            *slot = PendingWindowPlacement::AppliedAtStartup(
                super::window_position::AppliedStartupFarEdge {
                    placement: slot.placement(),
                    requested_emacs_position,
                    placed_outer_size,
                    placed_emacs_position,
                },
            );
        }
    }

    /// Compute the effective background color + opacity handed to native window
    /// chrome, combining a live frame's `background` + `background_alpha`
    /// (`alpha-background`) with whole-frame `applied_frame_alpha` so
    /// translucent frames never mark an `NSWindow` opaque behind a translucent
    /// Metal surface.
    pub(super) fn effective_chrome_background(
        live_frame: Option<&neomacs_display_protocol::FrameGlyphBuffer>,
        initial_background: Option<neomacs_display_protocol::Color>,
        applied_frame_alpha: f32,
    ) -> Option<neomacs_display_protocol::Color> {
        let frame_alpha = if applied_frame_alpha.is_finite() {
            applied_frame_alpha.clamp(0.0, 1.0)
        } else {
            1.0
        };
        live_frame
            .map(neomacs_display_protocol::FrameGlyphBuffer::effective_background)
            .or(initial_background)
            .map(|mut color| {
                let base_alpha = if color.a.is_finite() {
                    color.a.clamp(0.0, 1.0)
                } else {
                    1.0
                };
                color.a = (base_alpha * frame_alpha).clamp(0.0, 1.0);
                color
            })
            .or_else(|| {
                (frame_alpha < 1.0).then_some(neomacs_display_protocol::Color::new(
                    0.0,
                    0.0,
                    0.0,
                    frame_alpha,
                ))
            })
    }

    /// Redraw is also winit's safe-area-change notification. Observe native
    /// chrome here so an inset-only change reaches layout without requiring
    /// a surface resize event.
    pub(super) fn synchronize_window_chrome(&mut self) -> Option<(u32, u32)> {
        let FrameLifecycle::Active { native, .. } = &mut self.lifecycle else {
            return None;
        };
        let previous_size = native.content_size();
        let background = Self::effective_chrome_background(
            self.render.compositor.current_frame.as_ref(),
            native.chrome.initial_background,
            self.render.applied_frame_alpha,
        );
        let frame_blur_override = self.render.compositor.current_frame.as_ref().map_or(
            neomacs_display_protocol::FrameBackdropBlurOverride::Inherit,
            |frame| frame.backdrop_blur,
        );
        let effective_backdrop_blur = native.chrome.effective_backdrop_blur(frame_blur_override);
        native.window_chrome.synchronize(
            native.window.as_ref(),
            native.chrome.decorations_enabled,
            native.chrome.transparent_titlebar,
            native.chrome.appearance,
            background,
            effective_backdrop_blur,
        );
        native.refresh_content_geometry();
        self.render.set_surface_state(native.surface_state());
        let size = native.content_size();
        (size != previous_size).then_some(size)
    }

    /// Re-apply native chrome policy, publish any resulting content-size change
    /// to Lisp, and emit any changed native frame insets.
    pub(super) fn synchronize_window_chrome_and_publish(
        &mut self,
        comms: &crate::thread_comm::RenderComms,
        emacs_frame_id: u64,
    ) {
        if let Some((width, height)) = self.synchronize_window_chrome() {
            let scale_factor = self.scale_factor();
            let (width, height) =
                super::state::emacs_pixels_from_window_size(width, height, scale_factor);
            self.note_published_content_size(emacs_frame_id, width, height, scale_factor);
            comms.send_input(crate::thread_comm::InputEvent::WindowResize {
                emacs_frame_id,
                width,
                height,
                scale_factor,
            });
        }
        self.observe_and_publish_frame_insets(comms, emacs_frame_id);
    }

    #[cfg(target_os = "macos")]
    pub(super) fn apply_macos_tool_bar_snapshot_and_publish(
        &mut self,
        host: &mut super::macos_tool_bar::MacosToolBarHost,
        comms: &crate::thread_comm::RenderComms,
        snapshot: neomacs_display_protocol::tool_bar::NativeToolBarSnapshot,
    ) {
        let old_scale = self.scale_factor();
        let old_content_before_scale = self.content_size();
        let scale_adopted = self.adopt_live_scale();
        let FrameLifecycle::Active { native, .. } = &mut self.lifecycle else {
            host.queue_pending_snapshot(snapshot);
            return;
        };
        // A window that has left the requested place since stays where it is;
        // refresh the saved geometry to the accepted pre-toolbar position and
        // outer size so any intervening resize or move-to-resolved is preserved.
        let before_tool_bar = native
            .placement_before_tool_bar
            .take()
            .and_then(|saved| saved.match_and_refresh(native.window.as_ref()));
        let old_insets = native.content_insets;
        let old_surface = (native.width, native.height);
        let old_content = native.content_size();
        let inhibit_implied_resize = snapshot.inhibit_implied_resize;
        let is_fullscreen_or_maximized = native.is_fullscreen_or_maximized();
        let decorated = native.chrome.decorations_enabled;
        if !host.apply_snapshot(
            native.window.as_ref(),
            decorated,
            &mut native.macos_tool_bar,
            snapshot,
        ) {
            if scale_adopted {
                self.publish_content_size_and_scale_since(
                    old_content_before_scale,
                    old_scale,
                    comms,
                );
            }
            return;
        }
        native.refresh_content_geometry();
        // When attaching/detaching the external `NSToolbar` changes top insets
        // on a windowed frame:
        // - If `frame-inhibit-implied-resize` does NOT inhibit `tool-bar-lines`,
        //   preserve the editor content height (`old_content + new_insets`) and
        //   let the outer window grow/shrink by the toolbar height.
        // - If `frame-inhibit-implied-resize` DOES inhibit `tool-bar-lines`
        //   (`src/nsfns.m:770`, `src/frame.c:200-217`), restore `old_surface`
        //   so AppKit's automatic `setToolbar:` frame resize does not alter the
        //   outer window height and the toolbar height is absorbed by the
        //   content area.
        // On maximized or fullscreen windows the outer frame stays pinned to
        // the screen/workarea.
        let target_surface = if !is_fullscreen_or_maximized && native.content_insets != old_insets {
            Some(if inhibit_implied_resize {
                old_surface
            } else {
                native
                    .content_insets
                    .surface_size(old_content.0, old_content.1)
            })
        } else {
            None
        };
        if let Some((target_w, target_h)) = target_surface {
            self.reconcile_requested_surface_size(target_w, target_h);
        }
        if let Some(saved) = before_tool_bar
            && let FrameLifecycle::Active { native, .. } = &self.lifecycle
            && let Some(position) = saved.post_tool_bar_position(native.window.as_ref())
        {
            self.set_outer_position(WindowPlacement::at(position.x, position.y));
            self.sync_programmatic_outer_position(comms, self.render.emacs_frame_id);
        }
        // Re-synchronize chrome/surface state and compare the resulting content
        // size and scale against the pre-adoption baseline so Lisp always
        // receives `WindowResize` when either early scale adoption or toolbar
        // toggling changes the effective content geometry.
        self.publish_content_size_and_scale_since(old_content_before_scale, old_scale, comms);
    }

    /// Settle the window chrome, and tell Lisp if the content size is no longer
    /// OLD_CONTENT.
    fn publish_content_size_since(
        &mut self,
        old_content: (u32, u32),
        comms: &crate::thread_comm::RenderComms,
    ) {
        let old_scale = self.scale_factor();
        self.publish_content_size_and_scale_since(old_content, old_scale, comms);
    }

    fn publish_content_size_and_scale_since(
        &mut self,
        old_content: (u32, u32),
        old_scale: f64,
        comms: &crate::thread_comm::RenderComms,
    ) {
        let target_fid = self.render.emacs_frame_id;
        let _ = self.synchronize_window_chrome();
        let new_content = self.content_size();
        let scale_factor = self.scale_factor();
        if new_content != old_content || scale_factor != old_scale {
            let (width, height) = super::state::emacs_pixels_from_window_size(
                new_content.0,
                new_content.1,
                scale_factor,
            );
            self.note_published_content_size(target_fid, width, height, scale_factor);
            comms.send_input(crate::thread_comm::InputEvent::WindowResize {
                emacs_frame_id: target_fid,
                width,
                height,
                scale_factor,
            });
        }
        self.observe_and_publish_frame_insets(comms, target_fid);
    }

    #[cfg(target_os = "macos")]
    pub(super) fn sync_macos_tool_bar_decorations(
        &mut self,
        host: &mut super::macos_tool_bar::MacosToolBarHost,
        decorated: bool,
    ) {
        if let FrameLifecycle::Active { native, .. } = &mut self.lifecycle {
            host.sync_window_decorations(
                native.window.as_ref(),
                decorated,
                &mut native.macos_tool_bar,
            );
        }
    }

    pub(super) fn content_size(&self) -> (u32, u32) {
        match &self.lifecycle {
            FrameLifecycle::Active { native, .. } => native.content_size(),
            FrameLifecycle::Pending { width, height, .. } => (*width, *height),
        }
    }

    /// Record every native observation, including suspension, independently
    /// of whether a GPU surface can be configured for it.
    fn observe_surface_size(&mut self, width: u32, height: u32) -> SurfaceState {
        let scale = DeviceScale::new(self.lifecycle.scale_factor() as f32)
            .expect("effective window scale is finite and positive");
        let surface_state = SurfaceState::from_device_size(width, height, scale)
            .expect("wgpu surface dimensions have finite logical extents");
        let surface_state = match &mut self.lifecycle {
            FrameLifecycle::Active { native, .. } => {
                native.width = width;
                native.height = height;
                native.refresh_content_geometry();
                native.surface_state()
            }
            FrameLifecycle::Pending {
                width: pw,
                height: ph,
                ..
            } => {
                *pw = width;
                *ph = height;
                surface_state
            }
        };
        self.render.set_surface_state(surface_state);
        surface_state
    }

    /// Take over the scale of the screen the window is on now. The event for a
    /// move to another screen comes later, and a size measured in between would
    /// mix the pixels of both screens.
    ///
    /// Returns `true` when the live scale differed and was adopted.
    #[cfg(target_os = "macos")]
    fn adopt_live_scale(&mut self) -> bool {
        let FrameLifecycle::Active { native, .. } = &self.lifecycle else {
            return false;
        };
        let raw_scale =
            super::surface_resize::observe_live_window_scale(native.window.as_ref()).raw_scale;
        if effective_window_scale_factor(raw_scale) == native.scale_factor {
            return false;
        }
        let size = native.window.surface_size();
        self.pending_scale_factor = Some(raw_scale);
        self.handle_resize(size.width, size.height);
        true
    }

    pub fn handle_resize(&mut self, width: u32, height: u32) {
        if let Some(scale_factor) = self.pending_scale_factor.take() {
            self.set_scale_factor(scale_factor);
        }
        let was_suspended = matches!(self.render.present_state, GuiFramePresentState::Suspended);
        let SurfaceState::Drawable(surface) = self.observe_surface_size(width, height) else {
            return;
        };
        if let FrameLifecycle::Active { native, .. } = &mut self.lifecycle {
            let next_width = surface.device_width().get();
            let next_height = surface.device_height().get();
            if was_suspended
                || native.surface_config.width != next_width
                || native.surface_config.height != next_height
            {
                native.surface_config.width = next_width;
                native.surface_config.height = next_height;
                // Defer swapchain configure/rebuild until the next actual
                // render pass so bursty Wayland/X11 configure streams coalesce
                // and skipped intermediate drag sizes never recreate the
                // swapchain (#1317). GL still rebuilds inside
                // `ensure_surface_configured` -> `surface_configure_or_rebuild`,
                // and `Suspended -> Drawable` restores always reconfigure even
                // when returning to the prior dimensions.
                native.mark_surface_needs_configure();
            }
            clear_frame_transition_textures(&mut self.render.compositor.transitions);
            self.render.compositor.dirty = true;
        }
    }

    fn set_scale_factor(&mut self, scale_factor: f64) {
        let effective_scale = effective_window_scale_factor(scale_factor);
        match &mut self.lifecycle {
            FrameLifecycle::Active { native, .. } => {
                native.scale_factor = effective_scale;
                native.refresh_content_geometry();
                if let Some(atlas) = self.render.compositor.glyph_atlas.as_mut() {
                    atlas.set_scale_factor(effective_scale as f32);
                }
                self.render.compositor.dirty = true;
            }
            FrameLifecycle::Pending {
                scale_factor: sf, ..
            } => {
                *sf = effective_scale;
            }
        }
        let (width, height) = self.lifecycle.native_size();
        let scale = DeviceScale::new(effective_scale as f32)
            .expect("effective window scale is finite and positive");
        let surface_state = SurfaceState::from_device_size(width, height, scale)
            .expect("native surface dimensions have finite logical extents");
        self.render.set_surface_state(surface_state);
        if let FrameLifecycle::Active { native, .. } = &self.lifecycle {
            self.render.set_surface_state(native.surface_state());
        }
    }

    pub(super) fn set_title(&mut self, title: String) {
        match &mut self.lifecycle {
            FrameLifecycle::Active { native, .. } => {
                native.chrome.title = title.clone();
                native.window.set_title(&title);
                if !native.chrome.decorations_enabled {
                    self.render.mark_dirty();
                }
            }
            FrameLifecycle::Pending { chrome, .. } => {
                chrome.title = title;
                if !chrome.decorations_enabled {
                    self.render.mark_dirty();
                }
            }
        }
    }

    fn set_fullscreen_mode(
        &mut self,
        mode: WindowFullscreenMode,
        style: FullscreenStyle,
        #[cfg(target_os = "macos")] tool_bar_host: &mut super::macos_tool_bar::MacosToolBarHost,
    ) {
        let native = match &mut self.lifecycle {
            FrameLifecycle::Active { native, .. } => native,
            FrameLifecycle::Pending {
                absence: WindowAbsence::Hidden { fullscreen, .. },
                ..
            } => {
                *fullscreen = WantedFullscreen::new(mode, style);
                return;
            }
            FrameLifecycle::Pending {
                absence: WindowAbsence::Startup,
                ..
            } => return,
        };
        let current_observed = native.observed_fullscreen_mode();
        native
            .move_gate
            .on_programmatic_fullscreen_request(mode, current_observed);
        match mode {
            WindowFullscreenMode::Fullscreen | WindowFullscreenMode::Fullboth => {
                window_fullscreen::enter(native.window.as_ref(), style);
                native.chrome.is_fullscreen = true;
            }
            WindowFullscreenMode::Maximized => {
                native.leave_fullscreen(
                    #[cfg(target_os = "macos")]
                    tool_bar_host,
                );
                native.window.set_maximized(true);
                native.chrome.is_fullscreen = false;
            }
            WindowFullscreenMode::None => {
                native.leave_fullscreen(
                    #[cfg(target_os = "macos")]
                    tool_bar_host,
                );
                native.window.set_maximized(false);
                native.chrome.is_fullscreen = false;
            }
            WindowFullscreenMode::Fullwidth | WindowFullscreenMode::Fullheight => {
                tracing::warn!(
                    "partial fullscreen modes are not implemented by the native window backend"
                );
            }
        }
        self.render.compositor.dirty = true;
    }

    pub(super) fn publish_moved_position(
        &mut self,
        comms: &crate::thread_comm::RenderComms,
        emacs_frame_id: u64,
        physical: PhysicalPosition<i32>,
    ) {
        if let FrameLifecycle::Active { native, .. } = &mut self.lifecycle {
            native.publish_moved_position(comms, emacs_frame_id, physical);
        }
    }

    pub(super) fn observe_and_publish_outer_position_for_resize(
        &mut self,
        comms: &crate::thread_comm::RenderComms,
        emacs_frame_id: u64,
        matched_programmatic_resize: bool,
    ) {
        if let FrameLifecycle::Active { native, .. } = &mut self.lifecycle {
            native.observe_and_publish_outer_position_for_resize(
                comms,
                emacs_frame_id,
                matched_programmatic_resize,
            );
        }
    }

    pub(super) fn sync_programmatic_outer_position(
        &mut self,
        comms: &crate::thread_comm::RenderComms,
        emacs_frame_id: u64,
    ) {
        if let FrameLifecycle::Active { native, .. } = &mut self.lifecycle
            && native.move_gate.suppresses_programmatic()
        {
            let notify = native.move_gate.programmatic_sync_notify();
            native.observe_and_publish_outer_position_with_notify(comms, emacs_frame_id, notify);
        }
    }

    pub(super) fn observe_and_publish_fullscreen(
        &mut self,
        comms: &crate::thread_comm::RenderComms,
        emacs_frame_id: u64,
        context: FullscreenObservationContext,
    ) {
        if let FrameLifecycle::Active { native, .. } = &mut self.lifecycle {
            native.observe_and_publish_fullscreen(comms, emacs_frame_id, context);
        }
    }

    pub(super) fn observe_and_publish_frame_insets(
        &mut self,
        comms: &crate::thread_comm::RenderComms,
        emacs_frame_id: u64,
    ) {
        if let FrameLifecycle::Active { native, .. } = &mut self.lifecycle {
            native.observe_and_publish_frame_insets(comms, emacs_frame_id);
        }
    }

    pub(super) fn publish_initial_position_and_fullscreen(
        &mut self,
        comms: &crate::thread_comm::RenderComms,
        emacs_frame_id: u64,
    ) -> NativeVisibilityEffects {
        if let FrameLifecycle::Active { native, .. } = &mut self.lifecycle {
            let live_is_minimized = native.window.is_minimized();
            let (next_visibility, effects) = self.visibility.reconcile_adoption(live_is_minimized);
            self.visibility = next_visibility;
            // Re-publish position and insets on adoption even if an earlier
            // pre-adoption observation ran while emacs_frame_id was still 0.
            // Skip outer-position publication while minimized so Win32's
            // off-screen (-32000, -32000) iconic position does not overwrite
            // Emacs's real frame coordinates.
            native.last_reported_outer_position = None;
            native.last_reported_frame_insets = None;
            native.seed_published_content_size(emacs_frame_id);
            if self
                .visibility
                .allows_position_publication(live_is_minimized)
            {
                native.observe_and_publish_initial_outer_position(comms, emacs_frame_id);
            }
            native.seed_or_publish_initial_fullscreen(comms, emacs_frame_id);
            native.observe_and_publish_frame_insets(comms, emacs_frame_id);
            effects
        } else {
            NativeVisibilityEffects {
                iconify_transition: None,
                scheduler_visible: Some(self.visibility.is_scheduler_visible()),
                restore_refresh: RestoreRefresh::None,
            }
        }
    }

    pub(super) fn note_published_content_size(
        &mut self,
        emacs_frame_id: u64,
        width: u32,
        height: u32,
        scale_factor: f64,
    ) {
        if let FrameLifecycle::Active { native, .. } = &mut self.lifecycle {
            native.note_published_content_size(emacs_frame_id, width, height, scale_factor);
        }
    }

    pub(super) fn take_matching_pending_configure_request(
        &mut self,
        size: PhysicalSize<u32>,
    ) -> Option<neovm_core::window::GuiResizeRequestId> {
        if let FrameLifecycle::Active { native, .. } = &mut self.lifecycle {
            return native
                .resize_tracker
                .take_matching_pending_configure_request(size);
        }
        None
    }

    pub(super) fn request_inner_size(
        &mut self,
        width: u32,
        height: u32,
        resize_request_id: Option<neovm_core::window::GuiResizeRequestId>,
    ) -> super::surface_resize::ResizeRequestOutcome {
        use super::surface_resize::ResizeRequestOutcome;
        let mut has_pending_scale = self.pending_scale_factor.is_some();
        match &mut self.lifecycle {
            FrameLifecycle::Active { native, .. } => {
                let window_id = native.window.id();
                let raw_scale_factor =
                    super::surface_resize::observe_live_window_scale(native.window.as_ref())
                        .raw_scale;
                let current_surface_size = native.window.surface_size();
                let cached_surface_size = PhysicalSize::new(native.width, native.height);
                let configured_surface_size =
                    PhysicalSize::new(native.surface_config.width, native.surface_config.height);
                let insets = native.content_insets();
                let cached_scale_factor = native.scale_factor;
                let baseline_effective = self
                    .pending_scale_factor
                    .map(effective_window_scale_factor)
                    .unwrap_or(cached_scale_factor);
                if matches!(
                    super::surface_resize::reconcile_observed_scale(
                        baseline_effective,
                        raw_scale_factor,
                    ),
                    super::surface_resize::ScaleReconciliation::ApplyScale { .. }
                ) {
                    // Arm `pending_scale_factor` so `handle_resize` applies the
                    // same live scale used to compute the physical request size,
                    // preventing half/double-sized `WindowResize` replies when
                    // `set-frame-size` arrives before DPI reconciliation runs.
                    self.pending_scale_factor = Some(raw_scale_factor);
                    has_pending_scale = true;
                }
                let window = &native.window;
                match native.resize_tracker.request_inner_size(
                    (width, height),
                    resize_request_id,
                    cached_surface_size,
                    current_surface_size,
                    configured_surface_size,
                    insets,
                    cached_scale_factor,
                    raw_scale_factor,
                    has_pending_scale,
                    |req| window.request_surface_size(req),
                ) {
                    NativeResizeDecision::Applied {
                        size,
                        resize_request_id,
                    } => ResizeRequestOutcome::Applied {
                        window: window_id,
                        size,
                        resize_request_id,
                    },
                    NativeResizeDecision::Unchanged { resize_request_id } => {
                        ResizeRequestOutcome::Unchanged {
                            window: window_id,
                            resize_request_id,
                        }
                    }
                    NativeResizeDecision::AwaitingConfigure => {
                        ResizeRequestOutcome::AwaitingConfigure
                    }
                }
            }
            FrameLifecycle::Pending {
                width: pw,
                height: ph,
                scale_factor,
                absence,
                ..
            } => {
                match absence {
                    WindowAbsence::Startup => {
                        *pw = width;
                        *ph = height;
                        ResizeRequestOutcome::PendingRealization
                    }
                    // No window system has a say. "For unmapped windows, we
                    // can set rows/cols" (GNU `xg_frame_set_char_size`,
                    // src/gtkutil.c:1260).
                    WindowAbsence::Hidden { .. } => {
                        // In the pixels of the window it had.
                        (*pw, *ph) = window_size_from_emacs_pixels(width, height)
                            .to_physical::<u32>(*scale_factor)
                            .into();
                        ResizeRequestOutcome::AppliedWithoutWindow {
                            emacs_frame_id: self.render.emacs_frame_id,
                            emacs_size: (width, height),
                            scale_factor: *scale_factor,
                            resize_request_id,
                        }
                    }
                }
            }
        }
    }

    pub(super) fn set_outer_position(&mut self, placement: WindowPlacement) {
        match &mut self.lifecycle {
            FrameLifecycle::Active { native, .. } => {
                // Validate any saved pre-toolbar placement against the live
                // window BEFORE moving so a prior user drag is not overwritten
                // by merging a stale far-edge axis into a single-axis `Keep`.
                #[cfg(target_os = "macos")]
                let retained_before_tool_bar = native
                    .placement_before_tool_bar
                    .take()
                    .filter(|_| native.macos_tool_bar.is_none())
                    .and_then(|prev| prev.match_and_refresh(native.window.as_ref()));
                // While a previous programmatic move is still in flight on an
                // async backend, preserve its latest target on any `Keep` axis.
                let in_flight_current = native.pending_outer_position_targets.latest();
                // Lisp now holds the position it asked for, or its estimate
                // of a far-edge offset.  Report where the window really is,
                // also when that is where it already was.
                native.last_reported_outer_position = None;
                let Some(position) = super::window_position::resolve_with_current(
                    native.window.as_ref(),
                    placement,
                    in_flight_current,
                ) else {
                    tracing::warn!("no display to place the window on: {placement:?}");
                    return;
                };
                native.pending_outer_position_targets.push(position);
                native
                    .window
                    .set_outer_position(position.to_winit_position());
                #[cfg(target_os = "macos")]
                {
                    if native.macos_tool_bar.is_none() {
                        let effective = match retained_before_tool_bar {
                            Some(prev) => prev.placement.merge(placement),
                            None => placement,
                        };
                        native.placement_before_tool_bar = effective.has_far_edge().then(|| {
                            super::window_position::PlacementBeforeToolBar::observe(
                                native.window.as_ref(),
                                effective,
                            )
                        });
                    } else {
                        native.placement_before_tool_bar = None;
                    }
                }
                let settled = native.emacs_outer_position();
                native
                    .move_gate
                    .on_programmatic_position_request(position, settled);
            }
            FrameLifecycle::Pending {
                pending_position, ..
            } => {
                let merged = match *pending_position {
                    Some(prev) => prev.placement().merge(placement),
                    None => placement,
                };
                *pending_position = Some(PendingWindowPlacement::Unapplied(merged));
            }
        }
    }

    pub(super) fn update_geometry_hints_cache(
        slot: &mut Option<GuiFrameGeometryHints>,
        next: GuiFrameGeometryHints,
    ) -> bool {
        if *slot == Some(next) {
            return false;
        }
        *slot = Some(next);
        true
    }

    pub(super) fn apply_geometry_hints(&mut self, geometry_hints: GuiFrameGeometryHints) -> bool {
        match &mut self.lifecycle {
            FrameLifecycle::Active {
                native,
                applied_geometry_hints,
                ..
            } => {
                if !Self::update_geometry_hints_cache(applied_geometry_hints, geometry_hints) {
                    return false;
                }
                apply_window_geometry_hints(native.window.as_ref(), geometry_hints);
                true
            }
            FrameLifecycle::Pending {
                geometry_hints: gh, ..
            } => Self::update_geometry_hints_cache(gh, geometry_hints),
        }
    }

    /// Request a surface size and reconcile the cached native dimensions.
    ///
    /// On macOS, `winit::window::Window::request_surface_size` updates AppKit's
    /// content rect via `setContentSize:` while returning `None`. Updating the
    /// cached dimensions here ensures back-to-back layout changes in one
    /// command batch (such as toggling `undecorated` twice before `Resized`
    /// arrives) measure against the updated content size rather than ratcheting
    /// height from a stale cache.
    fn reconcile_requested_surface_size(&mut self, width: u32, height: u32) {
        let FrameLifecycle::Active { native, .. } = &mut self.lifecycle else {
            return;
        };
        let requested = winit::dpi::PhysicalSize::new(width, height);
        let (next_width, next_height) = match native.window.request_surface_size(requested.into()) {
            Some(applied) => (applied.width, applied.height),
            None => {
                let live = native.window.surface_size();
                if (live.width, live.height) != (native.width, native.height) {
                    (live.width, live.height)
                } else {
                    (width, height)
                }
            }
        };
        native.width = next_width;
        native.height = next_height;
        native.refresh_content_geometry();
        let surface_state = native.surface_state();
        self.render.set_surface_state(surface_state);
    }

    /// Apply the `undecorated` frame parameter. The text keeps its size, and the
    /// window grows or shrinks by the title bar, as in GNU `ns_set_undecorated`
    /// (`src/nsterm.m:1961`).
    fn set_decorations_and_publish(
        &mut self,
        decorated: bool,
        #[cfg(target_os = "macos")] tool_bar_host: &mut super::macos_tool_bar::MacosToolBarHost,
        comms: &crate::thread_comm::RenderComms,
    ) {
        let old_content = self.content_size();
        #[cfg(target_os = "macos")]
        let old_position = self.emacs_outer_position();
        self.set_decorations(decorated);
        #[cfg(target_os = "macos")]
        self.sync_macos_tool_bar_decorations(tool_bar_host, decorated);
        let _ = self.synchronize_window_chrome();
        let target_surface = match &self.lifecycle {
            FrameLifecycle::Active { native, .. }
                if !native.is_fullscreen_or_maximized() && native.content_size() != old_content =>
            {
                Some(
                    native
                        .content_insets
                        .surface_size(old_content.0, old_content.1),
                )
            }
            _ => None,
        };
        if let Some((width, height)) = target_surface {
            self.reconcile_requested_surface_size(width, height);
        }
        // AppKit keeps the top edge of a visible window, but not of a hidden one.
        #[cfg(target_os = "macos")]
        if let Some(position) = old_position
            && self.emacs_outer_position() != Some(position)
            && let FrameLifecycle::Active { native, .. } = &self.lifecycle
        {
            native
                .window
                .set_outer_position(position.to_winit_position());
        }
        self.publish_content_size_since(old_content, comms);
    }

    #[cfg(target_os = "macos")]
    fn emacs_outer_position(&self) -> Option<EmacsPosition> {
        match &self.lifecycle {
            FrameLifecycle::Active { native, .. } => native.emacs_outer_position(),
            FrameLifecycle::Pending { .. } => None,
        }
    }

    pub(super) fn set_decorations(&mut self, decorated: bool) {
        match &mut self.lifecycle {
            FrameLifecycle::Active { native, .. } => {
                native.chrome.decorations_enabled = decorated;
                native.window_chrome.invalidate();
                native.window.set_decorations(decorated);
                self.render.compositor.dirty = true;
                native.window.request_redraw();
            }
            FrameLifecycle::Pending { chrome, .. } => {
                chrome.decorations_enabled = decorated;
            }
        }
    }

    pub(super) fn set_mouse_hidden_for_typing(&mut self, hidden: bool) {
        if let FrameLifecycle::Active {
            native,
            mouse_hidden_for_typing,
            ..
        } = &mut self.lifecycle
            && *mouse_hidden_for_typing != hidden
        {
            native.window.set_cursor_visible(!hidden);
        }
        self.lifecycle.set_mouse_hidden_for_typing(hidden);
        self.render.pointer.set_hidden_for_typing(hidden);
    }

    fn apply_ime_cursor_area_action(window: &dyn Window, action: ImeCursorAreaAction) {
        match action {
            ImeCursorAreaAction::NoOp => {}
            ImeCursorAreaAction::Update(area) => {
                request_ime_cursor_area(
                    window,
                    PhysicalPosition::new(area.x as f64, area.y as f64).into(),
                    PhysicalSize::new(area.width as f64, area.height as f64).into(),
                );
            }
            ImeCursorAreaAction::ResetToOrigin => {
                request_ime_cursor_area(
                    window,
                    PhysicalPosition::new(0.0, 0.0).into(),
                    PhysicalSize::new(1.0, 1.0).into(),
                );
            }
        }
    }

    pub(super) fn enable_ime(&mut self) {
        match &mut self.lifecycle {
            FrameLifecycle::Active { ime, .. } | FrameLifecycle::Pending { ime, .. } => {
                ime.enable();
            }
        }
    }

    pub(super) fn disable_ime(&mut self) {
        let _ = self.render.clear_ime_preedit();
        match &mut self.lifecycle {
            FrameLifecycle::Active { native, ime, .. } => {
                let action = ime.disable();
                Self::apply_ime_cursor_area_action(native.window.as_ref(), action);
            }
            FrameLifecycle::Pending { ime, .. } => {
                let _ = ime.disable();
            }
        }
    }

    pub(super) fn reset_ime_cursor_area(&mut self) {
        match &mut self.lifecycle {
            FrameLifecycle::Active { native, ime, .. } => {
                let action = ime.reset_cursor_area();
                Self::apply_ime_cursor_area_action(native.window.as_ref(), action);
            }
            FrameLifecycle::Pending { ime, .. } => {
                let _ = ime.reset_cursor_area();
            }
        }
    }

    pub(super) fn update_ime_cursor_area(&mut self, area: ImeCursorArea) {
        let preedit_active = self.render.has_ime_preedit();
        match &mut self.lifecycle {
            FrameLifecycle::Active { native, ime, .. } => {
                let action = ime.update_cursor_area(area, preedit_active);
                Self::apply_ime_cursor_area_action(native.window.as_ref(), action);
            }
            FrameLifecycle::Pending { ime, .. } => {
                let _ = ime.update_cursor_area(area, preedit_active);
            }
        }
    }

    pub(super) fn input_focus_frame_id(&self) -> u64 {
        match self.input_focus {
            WindowInputFocus::RootFrame => self.render.emacs_frame_id,
            WindowInputFocus::ChildFrame(child_id) => child_id,
        }
    }

    pub(super) fn set_os_focused(&mut self, focused: bool) {
        self.os_focused = focused;
    }

    pub(super) fn set_input_focus(
        &mut self,
        next: WindowInputFocus,
    ) -> Option<IntraWindowFocusTransition> {
        let next = match next {
            WindowInputFocus::ChildFrame(id)
                if self.render.emacs_frame_id != 0 && id == self.render.emacs_frame_id =>
            {
                WindowInputFocus::RootFrame
            }
            other => other,
        };
        let previous_frame_id = self.input_focus_frame_id();
        self.input_focus = next;
        let next_frame_id = self.input_focus_frame_id();
        if self.os_focused && previous_frame_id != next_frame_id {
            Some(IntraWindowFocusTransition {
                previous_frame_id,
                next_frame_id,
            })
        } else {
            None
        }
    }

    /// Update intra-window keyboard focus in response to a mouse press on
    /// `target_frame_id`.
    ///
    /// Matches GNU Emacs's `no-accept-focus` contract: clicking a child frame
    /// with `no-accept-focus` non-nil leaves input focus where it was, while
    /// clicking a focusable child frame or the root frame moves input focus
    /// there.
    pub(super) fn focus_from_pointer_press(
        &mut self,
        target_frame_id: u64,
    ) -> Option<IntraWindowFocusTransition> {
        let next = if target_frame_id == self.render.emacs_frame_id {
            WindowInputFocus::RootFrame
        } else {
            let entry = self
                .render
                .compositor
                .child_frames
                .frames
                .get(&target_frame_id)?;
            if entry.frame.no_accept_focus {
                return None;
            }
            WindowInputFocus::ChildFrame(target_frame_id)
        };
        self.set_input_focus(next)
    }

    /// Resolve the fallback focus target when `frame_id` (and its subtree) is
    /// removed from this top-level window, walking ancestors like X11's
    /// `RevertToParent` while skipping `no-accept-focus` frames.
    fn fallback_focus_after_child_removal(
        &self,
        focused_child_id: u64,
        removed: &std::collections::HashSet<u64>,
    ) -> WindowInputFocus {
        let mut cursor = Some(focused_child_id);
        let mut hops = 0usize;
        while let Some(current) = cursor {
            if hops > self.render.compositor.child_frames.frames.len() + 1 {
                break;
            }
            hops += 1;
            let parent = self
                .render
                .compositor
                .child_frames
                .frames
                .get(&current)
                .and_then(|entry| entry.frame.frame_placement.parent())
                .map(|parent| parent.get());
            let Some(parent_id) = parent else {
                return WindowInputFocus::RootFrame;
            };
            if parent_id == self.render.emacs_frame_id {
                return WindowInputFocus::RootFrame;
            }
            if !removed.contains(&parent_id)
                && let Some(parent_entry) =
                    self.render.compositor.child_frames.frames.get(&parent_id)
                && !parent_entry.frame.no_accept_focus
            {
                return WindowInputFocus::ChildFrame(parent_id);
            }
            cursor = Some(parent_id);
        }
        WindowInputFocus::RootFrame
    }

    pub(super) fn remove_child_frame(
        &mut self,
        frame_id: u64,
    ) -> (
        bool,
        std::collections::HashSet<u64>,
        Option<IntraWindowFocusTransition>,
    ) {
        let target_was_child = self
            .render
            .cursor
            .target_cloned()
            .is_some_and(|target| target.frame_id == frame_id);
        let removed = self
            .render
            .compositor
            .child_frames
            .subtree_frame_ids(frame_id);
        let focus_transition = match self.input_focus {
            WindowInputFocus::ChildFrame(focused_id) if removed.contains(&focused_id) => {
                let fallback = self.fallback_focus_after_child_removal(focused_id, &removed);
                self.set_input_focus(fallback)
            }
            _ => None,
        };
        let changed = self.render.remove_child_frame(frame_id);
        if target_was_child {
            self.reset_ime_cursor_area();
        }
        (changed, removed, focus_transition)
    }

    pub(super) fn show_child_frame(&mut self, frame_id: u64) -> bool {
        self.render.show_child_frame(frame_id)
    }

    pub(super) fn drag_resize_for_current_edge(&self) -> bool {
        let FrameLifecycle::Active { native, .. } = &self.lifecycle else {
            return false;
        };
        let Some(dir) = native.chrome.resize_edge else {
            return false;
        };
        let _ = native.window.drag_resize_window(dir);
        true
    }

    pub(super) fn drag_window(&self) {
        if let Some(native) = self.lifecycle.native() {
            let _ = native.window.drag_window();
        }
    }

    pub fn native_size(&self) -> (u32, u32) {
        self.lifecycle.native_size()
    }

    pub fn scale_factor(&self) -> f64 {
        self.lifecycle.scale_factor()
    }

    pub(super) fn chrome(&self) -> &WindowChrome {
        self.lifecycle.chrome()
    }

    pub(super) fn chrome_mut(&mut self) -> &mut WindowChrome {
        self.lifecycle.chrome_mut()
    }

    pub fn ime_enabled(&self) -> bool {
        self.lifecycle.ime_enabled()
    }

    pub fn request_redraw(&self) {
        self.lifecycle.request_redraw();
    }

    #[cfg(test)]
    pub(super) fn has_presentable_dirty_content(&self) -> bool {
        self.lifecycle.is_active() && self.render.has_presentable_dirty_content()
    }

    /// [`Self::has_presentable_dirty_content`] observed at the pass instant.
    pub(super) fn has_presentable_dirty_content_at(
        &self,
        now: neomacs_display_protocol::frame_time::EventTime,
    ) -> bool {
        self.lifecycle.is_active() && self.render.has_presentable_dirty_content_at(now)
    }

    pub fn window(&self) -> Option<&Arc<dyn Window>> {
        self.lifecycle.window()
    }
}

/// Key for frame-window lookup in the manager's `windows` HashMap.
///
/// Matches GNU Emacs convention: 0 is never a valid frame ID
/// (`frame_next_id = 1` in GNU Emacs `frame.c:343`).  The primary
/// frame starts under [`FrameKey::Pending`] and is re-keyed to
/// [`FrameKey::Adopted`] once `adopt_primary_frame_id` is called.
#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq)]
pub(crate) enum FrameKey {
    /// Primary frame before Emacs assigns a real frame ID (bootstrap).
    Pending,
    /// Frame with a real Emacs-assigned frame ID.
    Adopted(u64),
}

impl FrameKey {
    pub(super) fn from_primary(emacs_id: Option<u64>) -> Self {
        match emacs_id {
            Some(id) => Self::Adopted(id),
            None => Self::Pending,
        }
    }
}

/// Native focus activation deferred until a frame's OS window is realized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeferredWindowFocus {
    /// Activate the window normally (`window.focus_window()`).
    ActivateNative,
    /// Make the window key without activating/reordering the application
    /// (macOS `NSWindow::makeKeyWindow`, GNU `delete_frame`).
    KeyWindowOnly,
}

impl DeferredWindowFocus {
    pub(crate) const fn from_activation(
        activation: crate::thread_comm::WindowFocusActivation,
    ) -> Option<Self> {
        use crate::thread_comm::WindowFocusActivation;
        match activation {
            WindowFocusActivation::LogicalOnly => None,
            WindowFocusActivation::ActivateNative => Some(Self::ActivateNative),
            WindowFocusActivation::KeyWindowOnly => Some(Self::KeyWindowOnly),
        }
    }

    pub(crate) fn apply(self, window: &dyn winit::window::Window) {
        match self {
            Self::ActivateNative => {
                window.focus_window();
            }
            Self::KeyWindowOnly => {
                #[cfg(target_os = "macos")]
                if let Some(mtm) = objc2::MainThreadMarker::new()
                    && let Some(ns_window) = crate::window_icon::macos_ns_window(window, mtm)
                {
                    ns_window.makeKeyWindow();
                }
                #[cfg(not(target_os = "macos"))]
                let _ = window;
            }
        }
    }
}

/// Summary returned when removing a child frame subtree from top-level windows.
pub(super) struct RemovedChildFrameOutcome {
    pub removed_frame_ids: std::collections::HashSet<u64>,
    pub focus_transitions: Vec<IntraWindowFocusTransition>,
}

/// Manages top-level GUI frame windows in the render thread.
pub(crate) struct GuiFrameWindowManager {
    pub(in crate::render_thread) font_raster_options: crate::display_raster::DisplayRasterOptions,
    /// All top-level frame windows, keyed by [`FrameKey`].
    pub windows: HashMap<FrameKey, GuiFrameWindowState>,
    /// Winit WindowId → Emacs frame_id (reverse mapping for event dispatch)
    pub winit_to_emacs: HashMap<WindowId, u64>,
    /// Emacs frame_id adopted by the primary process window.
    pub primary_emacs_frame_id: Option<u64>,
    /// winit id of the primary process window.
    pub primary_winit_id: Option<WindowId>,
    /// Pending window creation requests (processed in resumed/about_to_wait)
    pub pending_creates: Vec<PendingWindow>,
    /// Pending window destruction requests
    pub pending_destroys: Vec<u64>,
    pub(super) hidden_windows: HiddenWindowPolicy,
    /// The order given to the last frame that became visible.
    last_shown: ShowOrder,
    failed_open: Option<FailedOpen>,
    /// Activation requested for the primary window before native realization.
    /// The primary window lives in `windows` under a pending lifecycle, not in
    /// `pending_creates`.
    pub(super) pending_primary_focus: Option<DeferredWindowFocus>,
    /// Create the primary window override-redirect (GNU `x-no-window-manager`).
    primary_override_redirect: bool,
    /// Native chrome defaults applied to future secondary frame windows.
    pub(super) chrome_defaults: WindowChrome,
    /// Whether future secondary frame windows should start with FPS enabled.
    pub(super) fps_enabled: bool,
    /// The NS modifier policy's Option rewrite shape, applied to every live
    /// window and to windows opened later (issue #442).
    pub(super) option_as_alt: neomacs_display_protocol::OptionAsAltShape,
    /// Session-level graphical window identity (Wayland `app_id`, X11 `WM_CLASS`).
    window_identity: crate::window_identity::WindowIdentity,
    /// Render-thread owner for macOS per-window `NSToolbar` coordination (zero TLS).
    #[cfg(target_os = "macos")]
    pub(super) macos_tool_bar: super::macos_tool_bar::MacosToolBarHost,
}

/// A request to create a new OS window.
pub(crate) struct PendingWindow {
    pub emacs_frame_id: u64,
    pub width: u32,
    pub height: u32,
    pub title: String,
    pub geometry_hints: Option<GuiFrameGeometryHints>,
    /// Create the window override-redirect (GNU's `x-no-window-manager`).
    pub override_redirect: bool,
    pub visibility: WindowVisibility,
    /// Outer position requested before the native window exists.
    pub position: Option<WindowPlacement>,
    /// Activation requested before the native window exists.
    pub pending_focus: Option<DeferredWindowFocus>,
    /// Logical child-frame focus requested before the native window exists.
    pub input_focus: WindowInputFocus,
    /// Native window appearance requested before the window exists.
    pub appearance: neomacs_display_protocol::NativeWindowAppearance,
    /// Explicit transparent titlebar override requested before the window exists.
    pub transparent_titlebar: Option<bool>,
    /// Optional initial linear frame background + alpha for pre-reveal styling.
    pub background: Option<neomacs_display_protocol::Color>,
    /// Whether the window gets the platform's title bar and border.
    pub decorated: bool,
    /// When the frame was shown last.
    pub shown: ShowOrder,
    /// The pointer is hidden until the mouse moves (GNU `make-pointer-invisible`).
    pub mouse_hidden_for_typing: bool,
    /// Fullscreen state requested before the window exists.
    pub fullscreen: Option<WantedFullscreen>,
}

impl GuiFrameWindowManager {
    pub fn new() -> Self {
        Self {
            font_raster_options: Default::default(),
            windows: HashMap::new(),
            winit_to_emacs: HashMap::new(),
            primary_emacs_frame_id: None,
            primary_winit_id: None,
            pending_creates: Vec::new(),
            pending_destroys: Vec::new(),
            hidden_windows: HiddenWindowPolicy::default(),
            last_shown: ShowOrder::default(),
            failed_open: None,
            pending_primary_focus: None,
            primary_override_redirect: false,
            chrome_defaults: WindowChrome::default(),
            fps_enabled: false,
            option_as_alt: neomacs_display_protocol::OptionAsAltShape::Both,
            window_identity: crate::window_identity::WindowIdentity::default(),
            #[cfg(target_os = "macos")]
            macos_tool_bar: super::macos_tool_bar::MacosToolBarHost::default(),
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn install_macos_tool_bar(
        &mut self,
        input_tx: &crossbeam_channel::Sender<crate::thread_comm::InputEvent>,
        proxy: winit::event_loop::EventLoopProxy,
    ) {
        self.macos_tool_bar.install(input_tx, proxy);
    }

    #[cfg(target_os = "macos")]
    pub(super) fn set_macos_tool_bar_modifier_policy(
        &self,
        policy: neomacs_display_protocol::ModifierPolicy,
    ) {
        self.macos_tool_bar.set_modifier_policy(policy);
    }

    #[cfg(target_os = "macos")]
    pub(super) fn apply_macos_tool_bar_snapshot_and_publish(
        &mut self,
        comms: &crate::thread_comm::RenderComms,
        snapshot: neomacs_display_protocol::tool_bar::NativeToolBarSnapshot,
    ) {
        let fid = snapshot.frame_id;
        let key = if self.windows.contains_key(&FrameKey::Adopted(fid)) {
            Some(FrameKey::Adopted(fid))
        } else if self.is_primary_frame_id(fid) {
            Some(self.primary_frame_key())
        } else {
            None
        };
        if let Some(key) = key
            && let Some(window) = self.windows.get_mut(&key)
        {
            window.apply_macos_tool_bar_snapshot_and_publish(
                &mut self.macos_tool_bar,
                comms,
                snapshot,
            );
        } else {
            self.macos_tool_bar.queue_pending_snapshot(snapshot);
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn remove_macos_tool_bar(&mut self, emacs_frame_id: u64) {
        if let Some(window) = self.windows.get_mut(&FrameKey::Adopted(emacs_frame_id))
            && let FrameLifecycle::Active { native, .. } = &mut window.lifecycle
        {
            self.macos_tool_bar.remove_window(
                emacs_frame_id,
                Some(native.window.as_ref()),
                Some(&mut native.macos_tool_bar),
            );
        } else {
            self.macos_tool_bar
                .remove_window(emacs_frame_id, None, None);
        }
    }

    pub(super) fn set_window_identity(&mut self, identity: crate::window_identity::WindowIdentity) {
        self.window_identity = identity;
    }

    pub(super) fn window_identity(&self) -> &crate::window_identity::WindowIdentity {
        &self.window_identity
    }

    pub(super) fn set_font_raster_options(
        &mut self,
        options: crate::display_raster::DisplayRasterOptions,
    ) {
        self.font_raster_options = options;
        self.for_each_top_level_window_mut(|state| state.render.set_font_raster_options(options));
    }

    pub(super) fn cursor_target_for_frame(
        emacs_frame_id: u64,
        frame: &FrameGlyphBuffer,
    ) -> Option<CursorTarget> {
        frame.active_cursor().map(|cursor| {
            // Slide toward the exact rect the static cursor is drawn at -- the
            // validated layout placement -- not the grid-approximate cursor
            // geometry. Under scaled fonts the two diverge and the animated box
            // would strand itself as a second cursor.
            let (x, y, width, height) = frame.resolved_cursor_rect(cursor);
            CursorTarget {
                window_id: cursor.window_id.get(),
                x,
                y,
                width,
                height,
                style: cursor.style,
                frame_id: emacs_frame_id,
            }
        })
    }

    pub fn adopt_primary_frame_id(&mut self, emacs_frame_id: u64) {
        let old_key = FrameKey::from_primary(self.primary_emacs_frame_id);
        self.primary_emacs_frame_id = Some(emacs_frame_id);
        if let Some(window_state) = self.windows.remove(&old_key) {
            self.windows
                .insert(FrameKey::Adopted(emacs_frame_id), window_state);
        }
        if let Some(ws) = self.windows.get_mut(&FrameKey::Adopted(emacs_frame_id)) {
            ws.render.set_emacs_frame_id(emacs_frame_id);
        }
        self.sync_primary_mapping();
        #[cfg(target_os = "macos")]
        super::macos_quit_redirect::refresh_frame_views(self);
    }

    #[allow(dead_code)] // used by the frame-window manager tests
    pub fn primary_frame_id(&self) -> Option<u64> {
        self.primary_emacs_frame_id
    }

    pub fn primary_event_frame_id(&self) -> u64 {
        self.primary_emacs_frame_id.unwrap_or(0)
    }

    pub fn is_primary_frame_id(&self, emacs_frame_id: u64) -> bool {
        emacs_frame_id == 0 || self.primary_emacs_frame_id == Some(emacs_frame_id)
    }

    fn primary_frame_key(&self) -> FrameKey {
        FrameKey::from_primary(self.primary_emacs_frame_id)
    }

    pub(super) fn primary_window(&self) -> Option<&GuiFrameWindowState> {
        self.windows.get(&self.primary_frame_key())
    }

    pub(super) fn primary_window_mut(&mut self) -> Option<&mut GuiFrameWindowState> {
        self.windows.get_mut(&self.primary_frame_key())
    }

    pub(super) fn set_primary_override_redirect(&mut self, override_redirect: bool) {
        self.primary_override_redirect = override_redirect;
    }

    pub(super) fn primary_override_redirect(&self) -> bool {
        self.primary_override_redirect
    }

    pub(super) fn set_primary_pending(&mut self, mut window_state: GuiFrameWindowState) {
        window_state
            .render
            .set_font_raster_options(self.font_raster_options);
        self.windows.insert(FrameKey::Pending, window_state);
        self.sync_primary_mapping();
    }

    pub(super) fn populate_primary_native(&mut self, mut native: GuiFrameNativeWindowState) {
        let pending_focus = std::mem::take(&mut self.pending_primary_focus);
        native.refresh_content_geometry();
        let key = self.primary_frame_key();
        if let Some(window_state) = self.windows.get_mut(&key) {
            let (pending_position, pending_geometry_hints) = match window_state.lifecycle {
                FrameLifecycle::Pending {
                    pending_position,
                    geometry_hints,
                    ..
                } => (pending_position, geometry_hints),
                FrameLifecycle::Active {
                    applied_geometry_hints,
                    ..
                } => (None, applied_geometry_hints),
            };
            let winit_id = native.window.id();
            #[cfg(target_os = "windows")]
            {
                let reused_guard = match &mut window_state.lifecycle {
                    FrameLifecycle::Active {
                        native: existing, ..
                    } if existing.window.id() == winit_id => {
                        existing.windows_taskbar_identity.take()
                    }
                    _ => None,
                };
                if native.windows_taskbar_identity.is_none() {
                    native.windows_taskbar_identity = reused_guard.or_else(|| {
                        crate::window_identity::WindowsTaskbarIdentityGuard::apply_to_window(
                            native.window.as_ref(),
                        )
                    });
                }
            }
            let os_focused = native.window.has_focus();
            let surface_state = native.surface_state();
            self.primary_winit_id = Some(winit_id);
            let mouse_hidden = window_state.lifecycle.mouse_hidden_for_typing();
            let ime = window_state.lifecycle.ime_state().on_window_activated();
            window_state.os_focused = os_focused;
            window_state.lifecycle = FrameLifecycle::Active {
                native,
                mouse_hidden_for_typing: mouse_hidden,
                ime,
                applied_geometry_hints: pending_geometry_hints,
            };
            if mouse_hidden && let Some(window) = window_state.window() {
                window.set_cursor_visible(false);
            }
            match pending_position {
                None => {}
                Some(PendingWindowPlacement::Unapplied(placement)) => {
                    window_state.set_outer_position(placement);
                }
                Some(PendingWindowPlacement::AppliedAtStartup(applied)) => {
                    let decision = window_state.window().map(|window| {
                        super::window_position::activation_decision(window.as_ref(), applied)
                    });
                    match decision {
                        Some(super::window_position::StartupFarEdgeActivation::Reapply) => {
                            window_state.set_outer_position(applied.placement);
                        }
                        Some(super::window_position::StartupFarEdgeActivation::KeepInPlace) =>
                        {
                            #[cfg(target_os = "macos")]
                            if let FrameLifecycle::Active { native, .. } =
                                &mut window_state.lifecycle
                                && native.macos_tool_bar.is_none()
                                && applied.placement.has_far_edge()
                            {
                                native.placement_before_tool_bar =
                                    Some(super::window_position::PlacementBeforeToolBar::observe(
                                        native.window.as_ref(),
                                        applied.placement,
                                    ));
                            }
                        }
                        Some(
                            super::window_position::StartupFarEdgeActivation::LeaveMovedWindowAlone,
                        )
                        | None => {}
                    }
                }
            }
            if let Some(focus) = pending_focus
                && let Some(window) = window_state.window()
            {
                // Activation requested before the primary window existed;
                // GNU's Fx_focus_frame focuses an already-created window.
                focus.apply(window.as_ref());
            }
            window_state.render.set_surface_state(surface_state);
            let native_window = window_state.window().cloned();
            if let Some(native_window) = native_window
                && let Some(phase) = super::native_size_move::install(native_window.as_ref())
            {
                window_state.render.bind_native_size_move(phase);
            }
            self.sync_primary_mapping();
        }
        #[cfg(target_os = "macos")]
        super::macos_quit_redirect::refresh_frame_views(self);
    }

    pub(super) fn take_primary_window(&mut self) -> Option<GuiFrameWindowState> {
        let key = self.primary_frame_key();
        if let Some(winit_id) = self.primary_winit_id.take() {
            self.winit_to_emacs.remove(&winit_id);
        }
        let state = self.windows.remove(&key);
        #[cfg(target_os = "macos")]
        super::macos_quit_redirect::refresh_frame_views(self);
        state
    }

    pub fn is_primary_winit(&self, winit_id: WindowId) -> bool {
        self.primary_winit_id == Some(winit_id)
    }

    pub fn clear_primary_mapping(&mut self) {
        if let Some(winit_id) = self.primary_winit_id.take() {
            self.winit_to_emacs.remove(&winit_id);
        }
        self.primary_emacs_frame_id = None;
    }

    fn sync_primary_mapping(&mut self) {
        if let (Some(winit_id), Some(emacs_frame_id)) =
            (self.primary_winit_id, self.primary_emacs_frame_id)
        {
            self.winit_to_emacs.insert(winit_id, emacs_frame_id);
        }
    }

    /// Schedule a new window to be created on the next event loop iteration.
    #[cfg(test)]
    pub fn request_create(
        &mut self,
        emacs_frame_id: u64,
        width: u32,
        height: u32,
        title: String,
        geometry_hints: GuiFrameGeometryHints,
        override_redirect: bool,
        visibility: WindowVisibility,
    ) {
        self.request_create_with_background(
            emacs_frame_id,
            width,
            height,
            title,
            geometry_hints,
            override_redirect,
            visibility,
            true,
            None,
        );
    }

    /// Retire a frame's queued destroy (and its live window if still present)
    /// when a later `CreateWindow` in the same batch replaces it (e.g.
    /// top-level -> child -> top-level in one render batch).
    ///
    /// Returns `true` when an existing live window entry was retired so the
    /// caller can release scheduler/GPU/overlay state attached to that window.
    pub(super) fn retire_pending_destroy_for_recreate(&mut self, emacs_frame_id: u64) -> bool {
        if !self.pending_destroys.contains(&emacs_frame_id) {
            return false;
        }
        self.pending_destroys.retain(|&id| id != emacs_frame_id);
        self.pending_creates
            .retain(|pending| pending.emacs_frame_id != emacs_frame_id);
        let removed_live = if self.is_primary_frame_id(emacs_frame_id) {
            let had_primary = self.take_primary_window().is_some();
            self.clear_primary_mapping();
            had_primary
        } else if let Some(state) = self.windows.remove(&FrameKey::Adopted(emacs_frame_id)) {
            if let Some(native) = state.lifecycle.native() {
                self.winit_to_emacs.remove(&native.window.id());
            }
            true
        } else {
            false
        };
        #[cfg(target_os = "macos")]
        if removed_live {
            super::macos_quit_redirect::refresh_frame_views(self);
        }
        removed_live
    }

    /// Schedule a new window with an optional initial linear frame background.
    ///
    /// Returns `true` if a queued destroy for `emacs_frame_id` retired an
    /// existing live window to make way for the replacement.
    #[allow(clippy::too_many_arguments)]
    pub fn request_create_with_background(
        &mut self,
        emacs_frame_id: u64,
        width: u32,
        height: u32,
        title: String,
        geometry_hints: GuiFrameGeometryHints,
        override_redirect: bool,
        visibility: WindowVisibility,
        decorated: bool,
        background: Option<neomacs_display_protocol::Color>,
    ) -> bool {
        let retired_existing = self.retire_pending_destroy_for_recreate(emacs_frame_id);
        let shown = self.last_shown.next();
        self.pending_creates.push(PendingWindow {
            emacs_frame_id,
            width,
            height,
            title,
            geometry_hints: Some(geometry_hints),
            override_redirect,
            visibility,
            position: None,
            pending_focus: None,
            input_focus: WindowInputFocus::RootFrame,
            appearance: self.chrome_defaults.appearance,
            transparent_titlebar: self.chrome_defaults.transparent_titlebar,
            background,
            decorated: self.chrome_defaults.decorations_enabled && decorated,
            shown,
            mouse_hidden_for_typing: false,
            fullscreen: None,
        });
        retired_existing
    }

    /// Retain a frame title even while native creation is pending.
    pub(super) fn set_title(&mut self, emacs_frame_id: u64, title: String) -> bool {
        if let Some(window_state) = self.get_mut(emacs_frame_id) {
            window_state.set_title(title);
            return true;
        }
        if self.is_primary_frame_id(emacs_frame_id)
            && let Some(primary) = self.primary_window_mut()
        {
            primary.chrome_mut().title = title;
            return true;
        }
        let mut found = false;
        for pending in self
            .pending_creates
            .iter_mut()
            .filter(|pending| pending.emacs_frame_id == emacs_frame_id)
        {
            pending.title = title.clone();
            found = true;
        }
        found
    }

    /// Retain visibility even while native creation is pending.
    pub(super) fn set_visibility(
        &mut self,
        emacs_frame_id: u64,
        visibility: WindowVisibility,
    ) -> SetVisibilityOutcome {
        let sched_id = if self.is_primary_frame_id(emacs_frame_id) {
            self.primary_event_frame_id()
        } else {
            emacs_frame_id
        };
        let shown = self.last_shown.next();
        if let Some(window) = self.get_mut(emacs_frame_id) {
            let target_fid = window.render.emacs_frame_id;
            if window.visibility == NativeWindowVisibility::Invisible
                && let FrameLifecycle::Pending {
                    absence: WindowAbsence::Hidden { shown: order, .. },
                    ..
                } = &mut window.lifecycle
            {
                *order = shown;
            }
            let effects = window.set_visibility(visibility);
            return SetVisibilityOutcome::Applied {
                target_fid,
                sched_id,
                effects,
            };
        }
        let mut found = false;
        for pending in self
            .pending_creates
            .iter_mut()
            .filter(|pending| pending.emacs_frame_id == emacs_frame_id)
        {
            if pending.visibility == WindowVisibility::Invisible {
                pending.shown = shown;
            }
            pending.visibility = visibility;
            found = true;
        }
        if found {
            SetVisibilityOutcome::PendingCreateUpdated
        } else {
            SetVisibilityOutcome::Unknown
        }
    }

    pub(super) fn set_appearance(
        &mut self,
        emacs_frame_id: u64,
        appearance: neomacs_display_protocol::NativeWindowAppearance,
        comms: &crate::thread_comm::RenderComms,
    ) -> bool {
        if let Some(window) = self.get_mut(emacs_frame_id) {
            window.chrome_mut().appearance = appearance;
            let target_fid = window.render.emacs_frame_id;
            window.synchronize_window_chrome_and_publish(comms, target_fid);
            return true;
        }
        if self.is_primary_frame_id(emacs_frame_id)
            && let Some(primary) = self.primary_window_mut()
        {
            primary.chrome_mut().appearance = appearance;
            let target_fid = primary.render.emacs_frame_id;
            primary.synchronize_window_chrome_and_publish(comms, target_fid);
            return true;
        }
        let mut found = false;
        for pending in self
            .pending_creates
            .iter_mut()
            .filter(|pending| pending.emacs_frame_id == emacs_frame_id)
        {
            pending.appearance = appearance;
            found = true;
        }
        found
    }

    /// Apply the `undecorated` parameter to one frame's window. False if the
    /// frame has none.
    pub(super) fn set_decorations(
        &mut self,
        emacs_frame_id: u64,
        decorated: bool,
        comms: &crate::thread_comm::RenderComms,
    ) -> bool {
        let key = if self.is_primary_frame_id(emacs_frame_id) {
            self.primary_frame_key()
        } else {
            FrameKey::Adopted(emacs_frame_id)
        };
        if let Some(window) = self.windows.get_mut(&key) {
            window.set_decorations_and_publish(
                decorated,
                #[cfg(target_os = "macos")]
                &mut self.macos_tool_bar,
                comms,
            );
            return true;
        }
        let mut found = false;
        for pending in self
            .pending_creates
            .iter_mut()
            .filter(|pending| pending.emacs_frame_id == emacs_frame_id)
        {
            pending.decorated = decorated;
            found = true;
        }
        found
    }

    pub(super) fn set_transparent_titlebar(
        &mut self,
        emacs_frame_id: u64,
        transparent: bool,
        comms: &crate::thread_comm::RenderComms,
    ) -> bool {
        if let Some(window) = self.get_mut(emacs_frame_id) {
            window.chrome_mut().transparent_titlebar = Some(transparent);
            let target_fid = window.render.emacs_frame_id;
            window.synchronize_window_chrome_and_publish(comms, target_fid);
            return true;
        }
        if self.is_primary_frame_id(emacs_frame_id)
            && let Some(primary) = self.primary_window_mut()
        {
            primary.chrome_mut().transparent_titlebar = Some(transparent);
            let target_fid = primary.render.emacs_frame_id;
            primary.synchronize_window_chrome_and_publish(comms, target_fid);
            return true;
        }
        let mut found = false;
        for pending in self
            .pending_creates
            .iter_mut()
            .filter(|pending| pending.emacs_frame_id == emacs_frame_id)
        {
            pending.transparent_titlebar = Some(transparent);
            found = true;
        }
        found
    }

    /// Activate a frame's native window and/or update its logical child-frame
    /// input focus, GNU's `x-focus-frame` host half.
    ///
    /// A child frame resolves to its owning top-level window (even before the
    /// child's first display payload is presented) and switches that window's
    /// [`WindowInputFocus`] to the child frame. When the owning native window
    /// already holds OS focus, an [`IntraWindowFocusTransition`] is returned so
    /// the render thread updates `frame_opacity` and emits paired focus-out /
    /// focus-in events immediately.
    ///
    /// A frame whose native window does not exist yet records the request and
    /// activates the window once it is realized; the primary window lives in
    /// `windows` under a pending lifecycle rather than in `pending_creates`.
    pub(super) fn focus(
        &mut self,
        target: crate::thread_comm::WindowFocusTarget,
        activation: crate::thread_comm::WindowFocusActivation,
    ) -> FocusWindowOutcome {
        use crate::thread_comm::WindowFocusTarget;

        let deferred_focus = DeferredWindowFocus::from_activation(activation);
        let (owner_key, desired_focus, pending_root_id) = match target {
            WindowFocusTarget::TopLevel { frame } => {
                let fid = frame.raw_id();
                if self.is_primary_frame_id(fid) {
                    (
                        Some(self.primary_frame_key()),
                        WindowInputFocus::RootFrame,
                        fid,
                    )
                } else if self.windows.contains_key(&FrameKey::Adopted(fid)) {
                    (
                        Some(FrameKey::Adopted(fid)),
                        WindowInputFocus::RootFrame,
                        fid,
                    )
                } else if let Some(key) = self.owner_key_for_presented_child(fid) {
                    (Some(key), WindowInputFocus::ChildFrame(fid), fid)
                } else {
                    (None, WindowInputFocus::RootFrame, fid)
                }
            }
            WindowFocusTarget::Child {
                root_frame,
                child_frame,
            } => {
                let root_id = root_frame.raw_id();
                let child_id = child_frame.raw_id();
                let key = if self.is_primary_frame_id(root_id) {
                    Some(self.primary_frame_key())
                } else if self.windows.contains_key(&FrameKey::Adopted(root_id)) {
                    Some(FrameKey::Adopted(root_id))
                } else {
                    self.owner_key_for_presented_child(child_id)
                };
                (key, WindowInputFocus::ChildFrame(child_id), root_id)
            }
        };

        if let Some(key) = owner_key
            && let Some(window_state) = self.windows.get_mut(&key)
        {
            let transition = window_state.set_input_focus(desired_focus);
            if let Some(focus) = deferred_focus {
                match window_state.window().cloned() {
                    Some(window) => {
                        focus.apply(window.as_ref());
                        self.clear_deferred_focus();
                    }
                    None => {
                        self.clear_deferred_focus();
                        let hidden = self
                            .windows
                            .get_mut(&key)
                            .and_then(GuiFrameWindowState::hidden_focus_mut);
                        match hidden {
                            Some(slot) => *slot = Some(focus),
                            // The primary frame before `populate_primary_native`.
                            None => self.pending_primary_focus = Some(focus),
                        }
                    }
                }
            }
            return FocusWindowOutcome::Applied { transition };
        }

        if !self
            .pending_creates
            .iter()
            .any(|pending| pending.emacs_frame_id == pending_root_id)
        {
            return FocusWindowOutcome::Unknown;
        }
        if deferred_focus.is_some() {
            self.clear_deferred_focus();
        }
        for pending in self.pending_creates.iter_mut() {
            if pending.emacs_frame_id == pending_root_id {
                pending.input_focus = desired_focus;
                if let Some(focus) = deferred_focus {
                    pending.pending_focus = Some(focus);
                }
            }
        }
        FocusWindowOutcome::Applied { transition: None }
    }

    /// [`Self::focus`], with a warning for a frame that has no window.
    pub(crate) fn focus_or_warn(
        &mut self,
        target: crate::thread_comm::WindowFocusTarget,
        activation: crate::thread_comm::WindowFocusActivation,
    ) -> Option<IntraWindowFocusTransition> {
        match self.focus(target, activation) {
            FocusWindowOutcome::Applied { transition } => transition,
            FocusWindowOutcome::Unknown => {
                tracing::warn!(
                    "FocusWindow requested for unknown frame_id=0x{:x} (root=0x{:x})",
                    target.frame_id(),
                    target.root_frame_id()
                );
                None
            }
        }
    }

    fn owner_key_for_presented_child(&self, child_frame_id: u64) -> Option<FrameKey> {
        self.windows.iter().find_map(|(key, window)| {
            window
                .render
                .compositor
                .child_frames
                .frames
                .contains_key(&child_frame_id)
                .then_some(*key)
        })
    }

    fn clear_deferred_focus(&mut self) {
        self.pending_primary_focus = None;
        for slot in self
            .windows
            .values_mut()
            .filter_map(GuiFrameWindowState::hidden_focus_mut)
        {
            *slot = None;
        }
        self.clear_pending_create_focus();
    }

    fn clear_pending_create_focus(&mut self) {
        for pending in self.pending_creates.iter_mut() {
            pending.pending_focus = None;
        }
    }

    /// Revert queued pending-window logical child focus if the target child
    /// frame was removed before the owning window materialized.
    pub(super) fn clear_pending_create_child_focus(
        &mut self,
        removed_ids: &std::collections::HashSet<u64>,
    ) {
        if removed_ids.is_empty() {
            return;
        }
        for pending in self.pending_creates.iter_mut() {
            if let WindowInputFocus::ChildFrame(child_id) = pending.input_focus
                && removed_ids.contains(&child_id)
            {
                pending.input_focus = WindowInputFocus::RootFrame;
            }
        }
    }

    /// Move a frame's outer window, or keep the position for a window whose
    /// native creation is still pending.  False when the frame is unknown.
    pub(super) fn set_outer_position(
        &mut self,
        emacs_frame_id: u64,
        placement: WindowPlacement,
    ) -> bool {
        if let Some(window) = self.get_mut(emacs_frame_id) {
            window.set_outer_position(placement);
            return true;
        }
        let mut found = false;
        for pending in self
            .pending_creates
            .iter_mut()
            .filter(|pending| pending.emacs_frame_id == emacs_frame_id)
        {
            pending.position = Some(match pending.position {
                Some(prev) => prev.merge(placement),
                None => placement,
            });
            found = true;
        }
        found
    }

    /// Schedule a window for destruction.  A creation still queued for the
    /// frame is dropped: `process_creates` can run after `process_destroys`,
    /// and would otherwise make a window for a frame that no longer exists.
    ///
    /// On Wayland it is made all the same, and destroyed right after. GNU's
    /// pgtk build has made the toplevel of a visible frame when `make-frame`
    /// returns, and a compositor that is driven from Lisp counts on it.
    pub fn request_destroy(&mut self, emacs_frame_id: u64) {
        if self.hidden_windows == HiddenWindowPolicy::Unmapped {
            self.pending_creates
                .retain(|pending| pending.emacs_frame_id != emacs_frame_id);
        }
        self.pending_destroys.push(emacs_frame_id);
    }

    /// Schedule a window for destruction without canceling its queued creation.
    ///
    /// Used when an earlier operation in the same command batch (such as a
    /// macOS `ns-frame-restack` naming this frame) must observe the window
    /// between `process_creates` and `process_destroys`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn request_destroy_preserving_create(&mut self, emacs_frame_id: u64) {
        self.pending_destroys.push(emacs_frame_id);
    }

    pub fn destroy_pending(&self, emacs_frame_id: u64) -> bool {
        self.pending_destroys.contains(&emacs_frame_id)
    }

    /// Whether the native window of the frame is about to go away, because the
    /// frame is deleted or because it is hidden.
    pub(super) fn native_window_closing(&self, emacs_frame_id: u64) -> bool {
        self.destroy_pending(emacs_frame_id)
            || self
                .get(emacs_frame_id)
                .is_some_and(|state| self.hides_by_closing(state))
    }

    fn hides_by_closing(&self, state: &GuiFrameWindowState) -> bool {
        self.hidden_windows == HiddenWindowPolicy::Closed
            && state.visibility == NativeWindowVisibility::Invisible
            && state.lifecycle.is_active()
    }

    /// The native windows that [`Self::close_hidden_windows`] is going to close.
    pub(super) fn windows_to_hide(&self) -> Vec<WindowId> {
        self.windows
            .values()
            .filter(|state| self.hides_by_closing(state))
            .filter_map(|state| state.window().map(|window| window.id()))
            .collect()
    }

    /// Close the native windows of hidden frames where the window system shows
    /// every window it has. Returns the frames.
    pub(super) fn close_hidden_windows(&mut self) -> Vec<u64> {
        let hidden: Vec<FrameKey> = self
            .windows
            .iter()
            .filter(|(_, state)| self.hides_by_closing(state))
            .map(|(key, _)| *key)
            .collect();
        let mut frames = Vec::new();
        for key in hidden {
            let shown = self.last_shown;
            let Some(state) = self.windows.get_mut(&key) else {
                continue;
            };
            let Some(closed) = state.close_native_window(shown) else {
                continue;
            };
            self.winit_to_emacs.remove(&closed);
            self.primary_winit_id.take_if(|primary| *primary == closed);
            tracing::info!(
                "Closed the window of hidden frame {}",
                state.render.emacs_frame_id
            );
            frames.push(state.render.emacs_frame_id);
        }
        frames
    }

    /// The windows to make now, in the order in which their frames were shown.
    fn take_windows_to_open(&mut self) -> Vec<PendingWindow> {
        let mut open = std::mem::take(&mut self.pending_creates);
        open.extend(
            self.windows
                .values()
                .filter_map(GuiFrameWindowState::window_to_reopen),
        );
        open.sort_by_key(|pending| pending.shown);
        open
    }

    /// The window of REQ could not be made. Keep it and the windows AFTER it
    /// for the next try, so that none overtakes it. After the last try it
    /// loses its turn. Lisp still counts the frame as visible, so it has to
    /// hide the frame and show it again to get a window.
    fn keep_for_next_try(
        &mut self,
        req: PendingWindow,
        after: impl Iterator<Item = PendingWindow>,
    ) {
        let emacs_frame_id = req.emacs_frame_id;
        let attempts = self
            .failed_open
            .filter(|failed| failed.emacs_frame_id == emacs_frame_id)
            .map_or(1, |failed| failed.attempts + 1);
        let retried = if attempts < WINDOW_OPEN_ATTEMPTS {
            self.failed_open = Some(FailedOpen {
                emacs_frame_id,
                attempts,
            });
            Some(req)
        } else {
            self.failed_open = None;
            tracing::error!(
                "Giving up on the window of frame {emacs_frame_id} after {attempts} attempts"
            );
            if let Some(state) = self.get_mut(emacs_frame_id) {
                state.visibility = NativeWindowVisibility::Invisible;
            }
            None
        };
        for waiting in retried.into_iter().chain(after) {
            // A frame that had a window asks for the next one by itself.
            if self.get(waiting.emacs_frame_id).is_none() {
                self.pending_creates.push(waiting);
            }
        }
    }

    /// The frames to delete now. Where windows are counted, one that waits for
    /// its window behind a failed one gets it first.
    fn take_due_destroys(&mut self) -> Vec<u64> {
        let requested = std::mem::take(&mut self.pending_destroys);
        if self.hidden_windows == HiddenWindowPolicy::Unmapped || self.failed_open.is_none() {
            return requested;
        }
        let (waiting, due) = requested.into_iter().partition(|frame| {
            self.pending_creates
                .iter()
                .any(|pending| pending.emacs_frame_id == *frame)
        });
        self.pending_destroys = waiting;
        due
    }

    /// A window that exists, for the questions only a window can answer.
    pub(super) fn any_native_window(&self) -> Option<Arc<dyn Window>> {
        self.windows
            .values()
            .find_map(|state| state.window().cloned())
    }

    fn chrome_for(&self, req: &PendingWindow) -> WindowChrome {
        WindowChrome {
            title: req.title.clone(),
            appearance: req.appearance,
            transparent_titlebar: req.transparent_titlebar,
            resize_edge: None,
            initial_background: req.background,
            decorations_enabled: req.decorated,
            ..self.chrome_defaults.clone()
        }
    }

    fn new_render_state(
        &self,
        emacs_frame_id: u64,
        device: &wgpu::Device,
        scale_factor: f64,
    ) -> GuiFrameRenderState {
        let mut render = GuiFrameRenderState::new(
            emacs_frame_id,
            device,
            scale_factor,
            self.fps_enabled,
            neomacs_display_protocol::frame_time::observe_platform_now(),
        );
        render.set_font_raster_options(self.font_raster_options);
        render
    }

    /// Process pending window creations. Must be called from the event loop
    /// (requires ActiveEventLoop for window creation).
    ///
    /// Returns metadata for each materialized window so the caller can seed
    /// `FrameCoordinator` visibility and focus eligibility.
    pub(super) fn process_creates(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        comms: &crate::thread_comm::RenderComms,
        window_icon: &mut crate::window_icon::WindowIconService,
        instance: &wgpu::Instance,
        device: &wgpu::Device,
        adapter: &wgpu::Adapter,
        format: wgpu::TextureFormat,
    ) -> CreatedWindows {
        let pending = self.take_windows_to_open();
        let mut created = CreatedWindows::default();
        #[cfg(target_os = "macos")]
        let refresh_views = !pending.is_empty();
        #[cfg(target_os = "macos")]
        if refresh_views {
            crate::platform::macos::app_presence::apply(
                crate::platform::macos::app_presence::AppPresence::Visible,
            );
        }
        let mut pending = pending.into_iter();
        while let Some(req) = pending.next() {
            let key = FrameKey::Adopted(req.emacs_frame_id);
            if self
                .windows
                .get(&key)
                .is_some_and(|state| state.window_to_reopen().is_none())
            {
                tracing::warn!("Window for frame {} already exists", req.emacs_frame_id);
                continue;
            }
            if self.hidden_windows == HiddenWindowPolicy::Closed
                && req.visibility == WindowVisibility::Invisible
            {
                let chrome = self.chrome_for(&req);
                let render = self.new_render_state(req.emacs_frame_id, device, 1.0);
                self.windows
                    .insert(key, GuiFrameWindowState::hidden(req, chrome, render));
                continue;
            }

            let presentation_policy = InitialWindowPresentationPolicy::for_host();
            let attrs = winit::window::WindowAttributes::default()
                .with_title(&req.title)
                .with_visible(presentation_policy.create_visible(req.visibility))
                .with_surface_size(window_size_from_emacs_pixels(req.width, req.height))
                .with_transparent(true)
                .with_decorations(req.decorated);
            // Place the window where Lisp asked before it first appears.
            let attrs = match req.position.and_then(WindowPlacement::fixed) {
                Some((x, y)) => attrs.with_position(EmacsPosition::new(x, y).to_winit_position()),
                None => attrs,
            };
            let attrs = crate::window_chrome::WindowChromeController::prepare(
                attrs,
                req.decorated,
                req.transparent_titlebar,
            );
            let attrs = crate::window_identity::apply_platform_window_identity(
                attrs,
                event_loop,
                &self.window_identity,
                req.override_redirect,
                NativeTextInputPolicy::for_gui_frame().enable_request(),
            );

            match event_loop.create_window(attrs) {
                Ok(window) => {
                    let window: Arc<dyn winit::window::Window> = Arc::from(window);
                    // AppKit creates every window on the main screen, also when
                    // its position is on another one. Moving it works, and has
                    // to come first: the scale and the size depend on the screen.
                    #[cfg(target_os = "macos")]
                    if let Some((x, y)) = req.position.and_then(WindowPlacement::fixed) {
                        window.set_outer_position(EmacsPosition::new(x, y).to_winit_position());
                    }
                    window_icon.apply(
                        req.emacs_frame_id,
                        window.as_ref(),
                        Some(event_loop.owned_display_handle()),
                    );
                    let raw_scale_factor =
                        super::surface_resize::observe_live_window_scale(window.as_ref()).raw_scale;
                    let scale_factor = effective_window_scale_factor(raw_scale_factor);
                    let phys =
                        crate::window_chrome::WindowChromeController::request_initial_content_size(
                            window.as_ref(),
                            req.decorated,
                            req.transparent_titlebar,
                            window_size_from_emacs_pixels(req.width, req.height)
                                .to_physical(raw_scale_factor),
                        );

                    // Create surface for this window using the primary display-bound instance.
                    let surface = match instance.create_surface(window.clone()) {
                        Ok(s) => s,
                        Err(e) => {
                            tracing::error!(
                                "Failed to create surface for frame {}: {:?}",
                                req.emacs_frame_id,
                                e
                            );
                            self.keep_for_next_try(req, pending);
                            event_loop.create_proxy().wake_up();
                            break;
                        }
                    };

                    // Configure surface
                    let caps = surface.get_capabilities(adapter);
                    let config = match surface_configuration(&caps, format, phys) {
                        Ok(config) => config,
                        Err(error) => {
                            tracing::error!(
                                %error,
                                "Cannot draw on the window of frame {}",
                                req.emacs_frame_id
                            );
                            // The renderer was built without a window. Build
                            // it for this one, unless it serves others.
                            if self.any_native_window().is_none() {
                                created.unsupported = Some(window);
                            }
                            self.keep_for_next_try(req, pending);
                            event_loop.create_proxy().wake_up();
                            break;
                        }
                    };
                    // SAFETY: this surface and device share the renderer instance; configure follows immediately.
                    unsafe {
                        neomacs_renderer_wgpu::native_presentation::prepare_surface(
                            device, &surface,
                        );
                    }
                    surface.configure(device, &config);

                    NativeTextInputPolicy::for_gui_frame().apply_to_window(window.as_ref());
                    apply_option_key_policy(window.as_ref(), self.option_as_alt);
                    if let Some(geometry_hints) = req.geometry_hints {
                        apply_window_geometry_hints(window.as_ref(), geometry_hints);
                    }

                    if req.mouse_hidden_for_typing {
                        window.set_cursor_visible(false);
                    }

                    let winit_id = window.id();
                    // Publish this frame's X11 window ids (if any) before the
                    // window moves into the lifecycle state.
                    crate::native_window_id::record_native_window_ids(
                        &comms.native_window_ids,
                        req.emacs_frame_id,
                        window.as_ref(),
                    );
                    tracing::info!(
                        "Created window for frame {} (winit {:?}, {}x{}, raw_scale={}, effective_scale={})",
                        req.emacs_frame_id,
                        winit_id,
                        phys.width,
                        phys.height,
                        raw_scale_factor,
                        scale_factor
                    );

                    self.failed_open
                        .take_if(|failed| failed.emacs_frame_id == req.emacs_frame_id);
                    self.winit_to_emacs.insert(winit_id, req.emacs_frame_id);
                    if self.primary_emacs_frame_id == Some(req.emacs_frame_id) {
                        self.primary_winit_id = Some(winit_id);
                    }
                    let chrome = self.chrome_for(&req);
                    let mut render = match self.windows.remove(&key) {
                        Some(mut reopened) => {
                            if let Some(atlas) = reopened.render.compositor.glyph_atlas.as_mut() {
                                atlas.set_scale_factor(scale_factor as f32);
                            }
                            // A device lost while the frame was hidden took the atlas.
                            reopened.render.populate_glyph_atlas(device, scale_factor);
                            reopened.render.mark_dirty();
                            reopened.render
                        }
                        None => self.new_render_state(req.emacs_frame_id, device, scale_factor),
                    };
                    if let Some(phase) = super::native_size_move::install(window.as_ref()) {
                        render.bind_native_size_move(phase);
                    }
                    render.set_surface_state(
                        SurfaceState::from_device_size(
                            phys.width,
                            phys.height,
                            DeviceScale::new(scale_factor as f32)
                                .expect("effective window scale is finite and positive"),
                        )
                        .expect("native surface dimensions have finite logical extents"),
                    );
                    let os_focused = window.has_focus();
                    self.windows.insert(
                        key,
                        GuiFrameWindowState {
                            visibility: NativeWindowVisibility::from_requested(req.visibility),
                            pending_scale_factor: None,
                            input_focus: req.input_focus,
                            os_focused,
                            lifecycle: FrameLifecycle::Active {
                                native: GuiFrameNativeWindowState {
                                    window_chrome: Default::default(),
                                    content_insets: Default::default(),
                                    #[cfg(target_os = "windows")]
                                    windows_taskbar_identity:
                                        crate::window_identity::WindowsTaskbarIdentityGuard::apply_to_window(
                                            window.as_ref(),
                                        ),
                                    window,
                                    surface,
                                    surface_generation: next_surface_generation(),
                                    surface_backend: adapter.get_info().backend,
                                    surface_config: config,
                                    surface_config_sync: SurfaceConfigSync::Configured,
                                    width: phys.width,
                                    height: phys.height,
                                    scale_factor,
                                    chrome: chrome.clone(),
                                    last_reported_outer_position: None,
                                    pending_outer_position_targets:
                                        PendingOuterPositionTargets::default(),
                                    last_reported_fullscreen: None,
                                    last_reported_frame_insets: None,
                                    last_swapchain_background: None,
                                    resize_tracker: NativeResizeTracker::default(),
                                    move_gate: ProgrammaticMoveGate::host_default(),
                                    #[cfg(target_os = "macos")]
                                    macos_tool_bar: None,
                                    #[cfg(target_os = "macos")]
                                    placement_before_tool_bar: None,
                                },
                                mouse_hidden_for_typing: req.mouse_hidden_for_typing,
                                ime: ImeSessionState::Disabled,
                                applied_geometry_hints: req.geometry_hints,
                            },
                            render,
                        },
                    );
                    if let Some(WantedFullscreen { mode, style }) = req.fullscreen {
                        self.set_fullscreen_mode(req.emacs_frame_id, mode, style);
                    }
                    if let Some(state) = self.windows.get_mut(&key)
                        && let FrameLifecycle::Active { native, .. } = &mut state.lifecycle
                    {
                        #[cfg(target_os = "macos")]
                        {
                            self.macos_tool_bar.apply_pending_for_window(
                                req.emacs_frame_id,
                                native.window.as_ref(),
                                native.chrome.decorations_enabled,
                                &mut native.macos_tool_bar,
                            );
                        }
                        let frame_blur_override =
                            state.render.compositor.current_frame.as_ref().map_or(
                                neomacs_display_protocol::FrameBackdropBlurOverride::Inherit,
                                |frame| frame.backdrop_blur,
                            );
                        let effective_backdrop_blur =
                            native.chrome.effective_backdrop_blur(frame_blur_override);
                        let initial_background = GuiFrameWindowState::effective_chrome_background(
                            state.render.compositor.current_frame.as_ref(),
                            native.chrome.initial_background,
                            state.render.applied_frame_alpha,
                        );
                        native.window_chrome.synchronize(
                            native.window.as_ref(),
                            native.chrome.decorations_enabled,
                            native.chrome.transparent_titlebar,
                            native.chrome.appearance,
                            initial_background,
                            effective_backdrop_blur,
                        );
                        // The title bar and the tool bar are in place, so the
                        // outer size is final.
                        super::window_position::place_at_far_edge(
                            native.window.as_ref(),
                            req.position,
                        );
                        apply_initial_reveal(
                            native.window.as_ref(),
                            presentation_policy.post_configure_reveal(req.visibility),
                        );
                        #[cfg(target_os = "macos")]
                        if native.macos_tool_bar.is_none()
                            && let Some(placement) = req.position
                            && placement.has_far_edge()
                        {
                            native.placement_before_tool_bar =
                                Some(super::window_position::PlacementBeforeToolBar::observe(
                                    native.window.as_ref(),
                                    placement,
                                ));
                        }
                        if let Some(focus) = req.pending_focus {
                            // Activation requested before the window existed; GNU's
                            // Fx_focus_frame focuses a window that already exists.
                            focus.apply(native.window.as_ref());
                        }
                        state.os_focused = native.window.has_focus();
                        native.refresh_content_geometry();
                        state.render.set_surface_state(native.surface_state());
                        native.seed_published_content_size(req.emacs_frame_id);
                        if native.content_insets != Default::default() {
                            let (width, height) = native.content_size();
                            let (width, height) = super::state::emacs_pixels_from_window_size(
                                width,
                                height,
                                native.scale_factor,
                            );
                            comms.send_input(crate::thread_comm::InputEvent::WindowResize {
                                width,
                                height,
                                scale_factor: native.scale_factor,
                                emacs_frame_id: req.emacs_frame_id,
                            });
                        }
                        if state
                            .visibility
                            .allows_position_publication(native.window.is_minimized())
                        {
                            native.observe_and_publish_initial_outer_position(
                                comms,
                                req.emacs_frame_id,
                            );
                        }
                        native.seed_or_publish_initial_fullscreen(comms, req.emacs_frame_id);
                        native.observe_and_publish_frame_insets(comms, req.emacs_frame_id);
                        created.frames.push(CreatedFrameWindow {
                            emacs_frame_id: req.emacs_frame_id,
                            visibility: state.visibility,
                            os_focused: state.os_focused,
                        });
                    }
                }
                Err(e) => {
                    tracing::error!(
                        "Failed to create window for frame {}: {:?}",
                        req.emacs_frame_id,
                        e
                    );
                    self.keep_for_next_try(req, pending);
                    event_loop.create_proxy().wake_up();
                    break;
                }
            }
        }
        #[cfg(target_os = "macos")]
        if refresh_views {
            super::macos_quit_redirect::refresh_frame_views(self);
            // Every creation may have failed.
            self.hide_application_without_windows();
        }
        created
    }

    /// Process pending window destructions, reporting the frames that went
    /// away so their GPU accounting can be retired with them.
    pub fn process_destroys(&mut self) -> Vec<u64> {
        let pending = self.take_due_destroys();
        #[cfg(target_os = "macos")]
        let requested = !pending.is_empty();
        let mut destroyed = Vec::new();
        for frame_id in pending {
            // If `process_creates` did not run this pass (for instance, while
            // GPU device-loss recovery is pending), drop any preserved pending
            // creation for this frame so a later recovery cannot materialize a
            // window for an already-deleted frame.
            self.pending_creates
                .retain(|pending| pending.emacs_frame_id != frame_id);
            if self.is_primary_frame_id(frame_id) {
                let had_primary = self.take_primary_window().is_some();
                self.clear_primary_mapping();
                if had_primary {
                    destroyed.push(frame_id);
                    tracing::info!("Destroyed primary window for frame {}", frame_id);
                }
            } else if let Some(state) = self.windows.remove(&FrameKey::Adopted(frame_id)) {
                if let Some(native) = state.lifecycle.native() {
                    self.winit_to_emacs.remove(&native.window.id());
                }
                destroyed.push(frame_id);
                tracing::info!("Destroyed window for frame {}", frame_id);
            }
        }
        #[cfg(target_os = "macos")]
        if !destroyed.is_empty() {
            super::macos_quit_redirect::refresh_frame_views(self);
        }
        // A request may only have canceled a queued creation.
        #[cfg(target_os = "macos")]
        if requested {
            self.hide_application_without_windows();
        }
        destroyed
    }

    /// Leave the Dock once a daemon's last window is gone.
    #[cfg(target_os = "macos")]
    pub(super) fn hide_application_without_windows(&self) {
        let has_window = self.windows.values().any(|state| state.window().is_some());
        if !has_window && self.pending_creates.is_empty() {
            crate::platform::macos::app_presence::apply(
                crate::platform::macos::app_presence::AppPresence::Hidden,
            );
        }
    }

    /// Drop all windows and their wgpu surfaces (for clean shutdown).
    pub fn destroy_all(&mut self) {
        self.pending_creates.clear();
        self.pending_destroys.clear();
        self.winit_to_emacs.clear();
        self.primary_winit_id = None;
        self.primary_emacs_frame_id = None;
        self.windows.clear();
        #[cfg(target_os = "macos")]
        super::macos_quit_redirect::refresh_frame_views(self);
    }

    /// Look up the Emacs frame_id for a winit WindowId.
    pub fn emacs_frame_for_winit(&self, winit_id: WindowId) -> Option<u64> {
        self.winit_to_emacs.get(&winit_id).copied()
    }

    pub fn event_frame_for_winit(&self, winit_id: WindowId) -> Option<u64> {
        if self.is_primary_winit(winit_id) {
            Some(self.primary_event_frame_id())
        } else {
            self.emacs_frame_for_winit(winit_id)
        }
    }

    /// Look up the Emacs frame ID that should receive keyboard, IME, and
    /// native focus events arriving on `winit_id`.
    ///
    /// Unlike [`Self::event_frame_for_winit`] (which always identifies the
    /// owning top-level native window for geometry, resize, close, and
    /// scheduling), this honors the window's active [`WindowInputFocus`] so
    /// focused child frames receive keystrokes and focus-in/focus-out events
    /// directly.
    pub fn keyboard_frame_for_winit(&self, winit_id: WindowId) -> Option<u64> {
        let window_state = self.get_by_winit(winit_id)?;
        match window_state.input_focus {
            WindowInputFocus::RootFrame => self.event_frame_for_winit(winit_id),
            WindowInputFocus::ChildFrame(child_id) => Some(child_id),
        }
    }

    /// Get a window state by Emacs frame_id.
    pub fn get(&self, emacs_frame_id: u64) -> Option<&GuiFrameWindowState> {
        if self.is_primary_frame_id(emacs_frame_id) {
            self.primary_window()
        } else {
            self.windows.get(&FrameKey::Adopted(emacs_frame_id))
        }
    }

    /// Keep every frame from highlighting what is under its pointer. GNU's
    /// `note_mouse_highlight` (src/xdisp.c) asks `popup_activated` whichever
    /// frame the menu belongs to.
    pub(super) fn pause_hover(&self) -> Vec<super::resting_pointer::HoverPause> {
        self.windows
            .values()
            .map(|window| window.render.pointer.pause_hover())
            .collect()
    }

    /// Get a mutable window state by Emacs frame_id.
    pub fn get_mut(&mut self, emacs_frame_id: u64) -> Option<&mut GuiFrameWindowState> {
        if self.is_primary_frame_id(emacs_frame_id) {
            self.primary_window_mut()
        } else {
            self.windows.get_mut(&FrameKey::Adopted(emacs_frame_id))
        }
    }

    /// Change the fullscreen state of one frame's window and return the window,
    /// or `None` if the frame has none.
    pub(super) fn set_fullscreen_mode(
        &mut self,
        emacs_frame_id: u64,
        mode: WindowFullscreenMode,
        style: FullscreenStyle,
    ) -> Option<&mut GuiFrameWindowState> {
        let key = if self.is_primary_frame_id(emacs_frame_id) {
            self.primary_frame_key()
        } else {
            FrameKey::Adopted(emacs_frame_id)
        };
        for pending in &mut self.pending_creates {
            if pending.emacs_frame_id == emacs_frame_id {
                pending.fullscreen = WantedFullscreen::new(mode, style);
            }
        }
        let window = self.windows.get_mut(&key)?;
        window.set_fullscreen_mode(
            mode,
            style,
            #[cfg(target_os = "macos")]
            &mut self.macos_tool_bar,
        );
        Some(window)
    }

    /// Resolve the native top-level window that owns a presented frame.
    /// `frame_id` may name the top-level frame itself or any installed child
    /// in its immutable ancestry scene.
    pub(super) fn get_mut_by_presented_frame(
        &mut self,
        frame_id: u64,
    ) -> Option<&mut GuiFrameWindowState> {
        let owner = if self.is_primary_frame_id(frame_id) {
            Some(self.primary_frame_key())
        } else if self.windows.contains_key(&FrameKey::Adopted(frame_id)) {
            Some(FrameKey::Adopted(frame_id))
        } else {
            self.windows.iter().find_map(|(key, window)| {
                window
                    .render
                    .compositor
                    .child_frames
                    .frames
                    .contains_key(&frame_id)
                    .then_some(*key)
            })
        }?;
        self.windows.get_mut(&owner)
    }

    pub(super) fn has_presented_frame(&self, frame_id: u64) -> bool {
        self.windows.values().any(|window| {
            window
                .render
                .compositor
                .current_frame
                .as_ref()
                .is_some_and(|frame| frame.frame_placement.frame().get() == frame_id)
                || window
                    .render
                    .compositor
                    .child_frames
                    .frames
                    .contains_key(&frame_id)
        })
    }

    /// Get a window state by winit WindowId.
    pub fn get_by_winit(&self, winit_id: WindowId) -> Option<&GuiFrameWindowState> {
        if self.primary_winit_id == Some(winit_id) {
            return self.primary_window();
        }
        self.winit_to_emacs
            .get(&winit_id)
            .and_then(|id| self.windows.get(&FrameKey::Adopted(*id)))
    }

    /// Get a mutable window state by winit WindowId.
    pub fn get_by_winit_mut(&mut self, winit_id: WindowId) -> Option<&mut GuiFrameWindowState> {
        if self.primary_winit_id == Some(winit_id) {
            return self.primary_window_mut();
        }
        self.winit_to_emacs
            .get(&winit_id)
            .copied()
            .and_then(move |id| self.windows.get_mut(&FrameKey::Adopted(id)))
    }

    pub(crate) fn for_each_top_level_window(&self, mut f: impl FnMut(&GuiFrameWindowState)) {
        for window_state in self.windows.values() {
            f(window_state);
        }
    }

    /// Complete image residency fence owned by accepted root and child
    /// presentations across every native window.
    pub(super) fn retained_images(&self) -> RetainedImageSet {
        let mut retained = RetainedImageSet::default();
        self.for_each_top_level_window(|window_state| {
            window_state.render.extend_retained_images(&mut retained);
        });
        retained
    }

    pub(super) fn for_each_top_level_window_mut(
        &mut self,
        mut f: impl FnMut(&mut GuiFrameWindowState),
    ) {
        for window_state in self.windows.values_mut() {
            f(window_state);
        }
    }

    pub(super) fn mark_top_level_dirty(&mut self) {
        self.for_each_top_level_window_mut(|window_state| {
            window_state.render.compositor.dirty = true;
        });
    }

    pub(super) fn mark_active_top_level_visuals_dirty(&mut self) -> bool {
        let mut dirty = false;
        self.for_each_top_level_window_mut(|window_state| {
            dirty |= window_state.render.mark_active_visuals_dirty();
        });
        dirty
    }

    pub(super) fn tick_top_level_cursor_blinks(
        &mut self,
        now: neomacs_display_protocol::frame_time::EventTime,
        cursor_wake_enabled: bool,
        renderer: Option<&WgpuRenderer>,
    ) -> bool {
        let primary_winit_id = self.primary_winit_id;
        let mut dirty = false;
        self.for_each_top_level_window_mut(|window_state| {
            let is_primary = window_state
                .lifecycle
                .native()
                .is_some_and(|n| primary_winit_id == Some(n.window.id()));
            dirty |= window_state.render.tick_cursor_blink(
                now,
                cursor_wake_enabled && is_primary,
                renderer,
            );
        });
        dirty
    }

    pub(super) fn tick_top_level_cursor_animations(
        &mut self,
        at: neomacs_display_protocol::frame_time::EventTime,
    ) -> bool {
        let mut dirty = false;
        self.for_each_top_level_window_mut(|window_state| {
            dirty |= window_state.render.tick_cursor_animation(at);
        });
        dirty
    }

    pub(super) fn tick_top_level_cursor_size_animations(
        &mut self,
        at: neomacs_display_protocol::frame_time::EventTime,
    ) -> bool {
        let mut dirty = false;
        self.for_each_top_level_window_mut(|window_state| {
            dirty |= window_state.render.tick_cursor_size_animation(at);
        });
        dirty
    }

    pub(super) fn tick_top_level_idle_dim(
        &mut self,
        config: &IdleDimConfig,
        now: neomacs_display_protocol::frame_time::EventTime,
    ) -> bool {
        let mut dirty = false;
        self.for_each_top_level_window_mut(|window_state| {
            dirty |= window_state.render.tick_idle_dim(config, now);
        });
        dirty
    }

    pub(super) fn clear_top_level_idle_dim(&mut self) {
        self.for_each_top_level_window_mut(|window_state| {
            window_state.render.clear_idle_dim();
        });
    }

    pub(super) fn set_top_level_corner_radius(&mut self, radius: f32) {
        self.chrome_defaults.corner_radius = radius;
        self.for_each_top_level_window_mut(|window_state| {
            window_state.chrome_mut().corner_radius = radius;
            window_state.render.compositor.dirty = true;
        });
    }

    /// Apply the global OS behind-window blur config and master visual-effects
    /// opt-out to every live top-level native window (respecting each frame's
    /// `backdrop-blur` override) and record them as the defaults for newly
    /// opened top-level frames.
    pub(super) fn set_top_level_backdrop_blur(
        &mut self,
        visual_effects_enabled: bool,
        window_backdrop_blur: neomacs_display_protocol::WindowBackdropBlurConfig,
    ) {
        self.chrome_defaults.visual_effects_enabled = visual_effects_enabled;
        self.chrome_defaults.window_backdrop_blur = window_backdrop_blur;
        self.for_each_top_level_window_mut(|window_state| {
            let chrome = window_state.chrome_mut();
            chrome.visual_effects_enabled = visual_effects_enabled;
            chrome.window_backdrop_blur = window_backdrop_blur;
            let _ = window_state.synchronize_window_chrome();
            window_state.render.compositor.dirty = true;
        });
    }

    /// Apply the NS modifier policy's Option rewrite shape to every live
    /// window and remember it for windows opened later.
    pub(super) fn apply_option_key_policy(
        &mut self,
        shape: neomacs_display_protocol::OptionAsAltShape,
    ) {
        self.option_as_alt = shape;
        self.for_each_top_level_window(|window_state| {
            if let Some(window) = window_state.lifecycle.window() {
                apply_option_key_policy(window.as_ref(), shape);
            }
        });
    }

    pub(super) fn set_top_level_fps_enabled(&mut self, enabled: bool) {
        self.fps_enabled = enabled;
        self.for_each_top_level_window_mut(|window_state| {
            window_state.render.overlays.fps.enabled = enabled;
            window_state.render.compositor.dirty = true;
        });
    }

    pub(super) fn remove_child_frame_from_top_level_windows(
        &mut self,
        frame_id: u64,
    ) -> RemovedChildFrameOutcome {
        let mut removed_frame_ids = std::collections::HashSet::from([frame_id]);
        let mut focus_transitions = Vec::new();
        self.for_each_top_level_window_mut(|window_state| {
            let (_, subtree_ids, transition) = window_state.remove_child_frame(frame_id);
            removed_frame_ids.extend(subtree_ids);
            if let Some(transition) = transition {
                focus_transitions.push(transition);
            }
        });
        RemovedChildFrameOutcome {
            removed_frame_ids,
            focus_transitions,
        }
    }

    pub(super) fn show_child_frame_in_top_level_windows(&mut self, frame_id: u64) -> bool {
        let mut changed = false;
        self.for_each_top_level_window_mut(|window_state| {
            changed |= window_state.show_child_frame(frame_id);
        });
        changed
    }

    pub(super) fn sync_top_level_cursor_config(&mut self, defaults: &CursorState, dirty: bool) {
        self.for_each_top_level_window_mut(|window_state| {
            window_state.render.sync_cursor_config(defaults, dirty);
        });
    }

    /// Tick child frame counters. The primary removal path is
    /// `remove_child_frame` triggered by
    /// `set-frame-parameter 'visibility nil` → `set_frame_visibility`
    /// → `notify_gui_child_frame_hidden` → `RemoveChildFrame`.
    ///
    /// `prune_stale` is intentionally NOT called here: it would
    /// incorrectly remove visible-but-idle child frames (e.g. a
    /// static posframe tooltip) that haven't received a
    /// `FrameDisplayState` update in a while. The root-cause fix
    /// ensures explicit removal on every visibility change.
    pub(super) fn tick_top_level_child_frames(&mut self) {
        self.for_each_top_level_window_mut(|window_state| {
            window_state.render.compositor.child_frames.tick();
        });
    }

    pub(super) fn force_top_level_cursor_blink_on(&mut self) -> bool {
        let mut dirty = false;
        self.for_each_top_level_window_mut(|window_state| {
            dirty |= window_state.render.force_cursor_blink_on();
        });
        dirty
    }

    pub(super) fn apply_top_level_transition_policy(
        &mut self,
        policy: neomacs_display_protocol::TransitionPolicy,
    ) {
        self.for_each_top_level_window_mut(|window_state| {
            window_state
                .render
                .compositor
                .transitions
                .apply_policy(policy);
        });
    }

    /// Publish how panes should travel under the current quality policy.
    ///
    /// Only affects morphs measured after this point: one already in flight
    /// finishes on the spec it started with, because retargeting a motion
    /// mid-flight is a separate question (step 11) and stopping it dead would
    /// leave panes wherever the policy change happened to catch them.
    pub(super) fn apply_top_level_pane_motion(
        &mut self,
        spec: crate::render_thread::render_quality::LayoutMotionSpec,
    ) {
        self.for_each_top_level_window_mut(|window_state| {
            window_state.render.compositor.pane_motion = spec;
        });
    }

    /// Publish how child frames should live and die under the current policy.
    ///
    /// Like the pane-motion publication above, this only affects lifecycle
    /// events measured after this point: a fade already in flight finishes on
    /// the spec it started with.
    pub(super) fn apply_top_level_child_frame_motion(
        &mut self,
        specs: crate::render_thread::render_quality::ChildFrameMotionSpecs,
    ) {
        self.for_each_top_level_window_mut(|window_state| {
            window_state.render.compositor.child_frame_motion = specs;
        });
    }

    /// Discard renderer-owned animation timelines for every top-level window.
    ///
    /// A quality-policy downgrade must remove the state that advertises frame
    /// demand, not merely disable the emitters that would eventually drain it.
    pub(super) fn discard_top_level_renderer_effects(&mut self) {
        self.for_each_top_level_window_mut(|window_state| {
            window_state.render.compositor.renderer_effects =
                neomacs_renderer_wgpu::RendererFrameEffects::default();
        });
    }

    /// Drop every GPU-resident object owned by per-window render state after
    /// the wgpu device was lost. CPU state — `current_frame`, row damage,
    /// child frames, overlays, cursors, floating-WebView rects — is kept: the
    /// next redraw re-renders the same scene on the rebuilt device.
    pub(super) fn clear_gpu_resident_state(&mut self) {
        self.for_each_top_level_window_mut(|window_state| {
            let render = &mut window_state.render;
            // Resize crossfades lease snapshot-pool textures; theirs died
            // with the device and the crossfades themselves have no meaning
            // on a rebuilt device. CPU child-frame state is kept.
            render.compositor.child_frames.drop_all_crossfades();
            // Glyph atlas textures (recreated against the new device by
            // populate_glyph_atlas / recreate_secondary_native_surfaces).
            render.compositor.glyph_atlas = None;
            // Retained cursorless scene: texture + view + bind group.
            render.compositor.retained_static = None;
            render.compositor.retained_scroll = None;
            // Composition ring plus every running transition's leased
            // source picture.
            clear_frame_transition_textures(&mut render.compositor.transitions);
            render.compositor.layout.discard_outgoing_picture();
            // Full-frame post shader composition target.
            render.frame_post_src = None;
            render.native_content_src = None;
            render.compositor.dirty = true;
        });
    }

    /// Recreate the wgpu surface of every non-primary Active window on a new
    /// instance/device after device-loss recovery (the primary window is
    /// rebuilt by `init_wgpu` via `populate_primary_native`). Surfaces are
    /// instance-owned, so old ones can never be configured against the new
    /// device. Also repopulates the glyph atlases cleared by
    /// `clear_gpu_resident_state`.
    pub(super) fn recreate_secondary_native_surfaces(
        &mut self,
        instance: &wgpu::Instance,
        device: &wgpu::Device,
        adapter: &wgpu::Adapter,
        format: wgpu::TextureFormat,
    ) {
        let primary_key = self.primary_frame_key();
        for (key, window_state) in self.windows.iter_mut() {
            if *key == primary_key {
                continue;
            }
            let FrameLifecycle::Active { native, .. } = &mut window_state.lifecycle else {
                continue;
            };
            let surface = match instance.create_surface(native.window.clone()) {
                Ok(surface) => surface,
                Err(error) => {
                    tracing::error!(
                        ?key,
                        ?error,
                        "device-loss recovery: failed to recreate window surface"
                    );
                    continue;
                }
            };
            let caps = surface.get_capabilities(adapter);
            let size = PhysicalSize::new(native.width, native.height);
            let config = match surface_configuration(&caps, format, size) {
                Ok(config) => config,
                Err(error) => {
                    tracing::error!(
                        ?key,
                        %error,
                        "device-loss recovery: cannot draw on the window"
                    );
                    continue;
                }
            };
            // SAFETY: this surface and device share the renderer instance; configure follows immediately.
            unsafe {
                neomacs_renderer_wgpu::native_presentation::prepare_surface(device, &surface);
            }
            surface.configure(device, &config);
            native.surface_generation = next_surface_generation();
            // Replacing the fields drops the old-instance surface in place.
            native.surface = surface;
            native.surface_config = config;
            native.surface_config_sync = SurfaceConfigSync::Configured;
            native.last_swapchain_background = None;
            let scale_factor = native.scale_factor;
            window_state
                .render
                .populate_glyph_atlas(device, scale_factor);
            window_state.render.compositor.dirty = true;
        }
    }

    pub(super) fn apply_top_level_visual_cursor_animations(&mut self) {
        self.for_each_top_level_window_mut(|window_state| {
            window_state.render.apply_visual_cursor_animations();
        });
    }

    pub fn count(&self) -> usize {
        self.windows.len()
    }
}

#[cfg(test)]
#[path = "frame_windows/tests/frame_windows_test.rs"]
mod tests;
