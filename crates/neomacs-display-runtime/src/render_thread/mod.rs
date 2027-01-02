//! Render thread implementation.
//!
//! Owns winit event loop, wgpu, GLib/WebKit. Runs at native VSync.

mod app_handler;
#[cfg(any(target_os = "macos", test))]
mod application_quit;
mod asset_commands;
mod bell_flash;
mod bootstrap;
pub(crate) mod child_frames;
mod command_processing;
mod cursor;
mod cursor_runtime;
mod device_loss;
mod file_drop;
mod frame_compositor;
mod frame_ingest;
mod frame_preparation;
mod frame_sched;
mod frame_state;
pub(crate) mod frame_stats;
pub(crate) mod frame_windows;
mod gpu_prelude;
mod gpu_startup;
mod input;
#[cfg(test)]
#[path = "tests/input_backpressure_test.rs"]
mod input_backpressure_test;
pub(crate) mod lifecycle;
#[cfg(target_os = "macos")]
pub mod macos_main_thread;
#[cfg(target_os = "macos")]
mod macos_menu_bar;
#[cfg(any(target_os = "macos", test))]
mod macos_menu_bar_slots;
#[cfg(any(target_os = "macos", test))]
mod macos_monitors;
#[cfg(target_os = "macos")]
mod macos_quit_redirect;
#[cfg(target_os = "macos")]
pub(crate) mod macos_services;
#[cfg(target_os = "macos")]
mod macos_tool_bar;
mod media;
#[cfg(test)]
#[path = "tests/modifier_policy_cooking_test.rs"]
mod modifier_policy_cooking_test;
mod modifier_sides;
mod monitor_tracker;
mod native_size_move;
pub(crate) mod native_visibility;
mod pinch_input;
mod pointer_events;
pub(in crate::render_thread) mod render_pass;
mod render_quality;
pub(crate) mod resting_pointer;
mod scroll_bar_grab;
mod scroll_input;
mod startup;
mod state;
mod window_position;
#[cfg(target_os = "windows")]
pub(crate) use state::effective_window_scale_factor;
mod surface_readback;
mod terminal_commands;
#[cfg(feature = "neo-term")]
mod terminal_expansion;
#[cfg(test)]
#[path = "tests/render_thread_test.rs"]
mod tests;
#[cfg(test)]
#[path = "tests/texture_discipline_test.rs"]
mod texture_discipline_test;

mod geometry_hints;
pub(crate) mod surface_resize;
mod thread_handle;
#[cfg(test)]
#[path = "tests/time_discipline_test.rs"]
mod time_discipline_test;
mod toolbar;
mod transitions;
mod ui_commands;
mod vulkan_drivers;
#[cfg(any(target_os = "linux", test))]
mod wayland_monitors;
mod window_commands;
mod window_events;
#[cfg(any(target_os = "linux", test))]
mod x11_monitors;

pub use crate::window_identity::WindowIdentity;
#[cfg(test)]
pub(crate) use bootstrap::RenderExitCancellation;
pub(crate) use bootstrap::build_render_event_loop_any_thread_with_display;
pub use bootstrap::{
    RenderLoopTerminals, build_render_event_loop, run_render_loop, run_render_loop_current_thread,
};
pub use gpu_startup::{
    GpuStartupError, GpuStartupKind, ProbedLoader, StartupOs, StartupWorkerPhase,
};
pub(crate) use lifecycle::PopupCommit;
pub use startup::{
    InitialWindowLifetime, InitialWindowPreparation, InitialWindowReceiver, InitialWindowReply,
    InitialWindowSize, RenderLoopError, RenderLoopExit, StartupInterrupt,
};
use state::{FpsCounter, ImeCursorArea, RenderApp};
pub use state::{
    ImageDecodeTerminal, ImageRenderState, ImageTerminalProbe, ImageTerminalPublication,
    MonitorInfo, RendererPhase, SharedImageRenderState, SharedMonitorInfo,
};
pub use thread_handle::RenderThread;
#[cfg(target_os = "linux")]
pub use x11_monitors::X11MonitorTracker;

/// Header-only image geometry, for placing an image whose pixels have not been
/// decoded yet (see `neomacs_renderer_wgpu::image_probe`).
pub use neomacs_renderer_wgpu::image_probe::{
    ImageProbeSource, probe_image_layout, probe_image_layout_for_frame,
};

/// Rows of an image whose decode is still running, as published by
/// `ImageDecodeTerminal::Band`.
pub use neomacs_renderer_wgpu::{
    DecodedTerminal, ImageAdmissionTicket, ImageDecodeClient, ImageDecoder,
    ImageReconciliationEvent, ImageUsageReconciliation, RowRange, SvgResourceContext,
};

/// Native event loop owned by the display startup family.
///
/// Only the display bootstrap can construct this value. Frontends may create
/// an owned wake capability and return the loop to the display runner; the
/// native event loop itself never escapes through a raw getter.
#[repr(transparent)]
pub struct RenderEventLoop(winit::event_loop::EventLoop);

impl RenderEventLoop {
    #[inline(always)]
    pub fn create_proxy(&self) -> RenderEventLoopProxy {
        RenderEventLoopProxy(self.0.create_proxy())
    }

    /// Resolve owned connection identity inside the native display owner.
    #[inline(always)]
    pub fn display_identity(
        &self,
        resolver: crate::display_identity::DisplayIdentityResolver,
        system_name: &str,
    ) -> Result<
        neomacs_display_protocol::GraphicalDisplayIdentity,
        crate::display_identity::DisplayIdentityError,
    > {
        resolver.resolve(&self.0, system_name)
    }

    /// Observe owned display facts without exposing the native event loop.
    #[must_use]
    #[inline(always)]
    pub fn display_observation(&self) -> neomacs_display_protocol::DisplayObservation {
        crate::display_scale::observe_event_loop_display(&self.0)
    }
}

/// Opaque native host for a display-connected startup.
///
/// `main` asks the render thread to open this. The event loop stays inside
/// the owner until `take_gui_event_loop`, which is the same capability as
/// `build_render_event_loop`.
pub struct NativeGuiHost {
    event_loop: RenderEventLoop,
    observation: neomacs_display_protocol::DisplayObservation,
    identity: neomacs_display_protocol::GraphicalDisplayIdentity,
}

impl NativeGuiHost {
    #[must_use]
    pub fn observation(&self) -> neomacs_display_protocol::DisplayObservation {
        self.observation
    }

    #[must_use]
    pub fn identity(&self) -> &neomacs_display_protocol::GraphicalDisplayIdentity {
        &self.identity
    }
}

/// Open the native connection and resolve its identity. `system_name` is the
/// caller's hostname; font scale and bootstrap config stay with the caller.
pub fn open_gui_connection_host(system_name: &str) -> Result<NativeGuiHost, String> {
    open_gui_connection_host_with_display(system_name, None)
}

/// Open the native connection with an optional explicit CLI display target
/// (already applied to the startup environment before worker threads spawned).
pub fn open_gui_connection_host_with_display(
    system_name: &str,
    explicit_display: Option<&crate::display_identity::ExplicitDisplayRequest>,
) -> Result<NativeGuiHost, String> {
    open_gui_connection_host_with(system_name, || {
        bootstrap::build_render_event_loop_with_display(explicit_display)
    })
}

/// Open the native connection from a thread that is not the process main
/// thread, optionally forcing a specific backend/display resolved from the
/// environment.
///
/// A daemon that acquires a display after startup opens its connection from a
/// thread of its own, because the winit event loop cannot leave the thread that
/// built it. winit refuses an off-main-thread loop unless the builder opts in,
/// which is what this selects.
pub fn open_gui_connection_host_any_thread(
    system_name: &str,
    explicit_display: Option<&crate::display_identity::ExplicitDisplayRequest>,
) -> Result<NativeGuiHost, String> {
    open_gui_connection_host_with(system_name, || {
        build_render_event_loop_any_thread_with_display(explicit_display)
    })
}

fn open_gui_connection_host_with(
    system_name: &str,
    build_event_loop: impl FnOnce() -> Result<RenderEventLoop, String>,
) -> Result<NativeGuiHost, String> {
    // Wayland can consume WAYLAND_SOCKET while opening the connection.
    let resolver = crate::display_identity::DisplayIdentityResolver::capture_environment();
    let event_loop =
        build_event_loop().map_err(|error| format!("failed to build GUI event loop: {error}"))?;
    let observation = event_loop.display_observation();
    let identity = event_loop
        .display_identity(resolver, system_name)
        .map_err(|error| format!("failed to resolve graphical display identity: {error:?}"))?;
    Ok(NativeGuiHost {
        event_loop,
        observation,
        identity,
    })
}

/// Hand the opened loop to an anchor that already owns GUI startup.
#[must_use]
pub fn take_gui_event_loop(host: NativeGuiHost) -> RenderEventLoop {
    host.event_loop
}

/// Owned native-loop wake capability, without access to the native proxy.
#[repr(transparent)]
#[derive(Clone)]
pub struct RenderEventLoopProxy(winit::event_loop::EventLoopProxy);

static_assertions::assert_eq_size!(RenderEventLoop, winit::event_loop::EventLoop);
static_assertions::assert_eq_align!(RenderEventLoop, winit::event_loop::EventLoop);
static_assertions::assert_eq_size!(RenderEventLoopProxy, winit::event_loop::EventLoopProxy);
static_assertions::assert_eq_align!(RenderEventLoopProxy, winit::event_loop::EventLoopProxy);

impl RenderEventLoopProxy {
    #[inline(always)]
    pub fn wake_up(&self) {
        self.0.wake_up();
    }
}

// All GPU caches (image, video, webkit) are managed by WgpuRenderer

/// Publish the evaluator's completed native quit-policy write.
#[cfg(target_os = "macos")]
pub fn set_ns_confirm_quit(enabled: bool) {
    macos_quit_redirect::set_confirm_quit(enabled);
}

/// Publish the selected GUI frame (which may be a child frame) and its native
/// top-level root frame for menu-action and menu-key routing.
#[cfg(target_os = "macos")]
pub fn set_selected_gui_frame(selected_frame: Option<u64>, selected_root: Option<u64>) {
    macos_quit_redirect::set_selected_gui_frame(selected_frame, selected_root);
}
