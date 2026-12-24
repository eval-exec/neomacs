use super::RenderApp;
use super::frame_windows::{FrameLifecycle, NativeTextInputPolicy, apply_option_key_policy};
use super::geometry_hints::apply_window_geometry_hints;
use super::state::{
    RenderGpuContext, effective_window_scale_factor, window_position_from_emacs_pixels,
    window_size_from_emacs_pixels,
};
use crate::thread_comm::InputEvent;
use neomacs_display_protocol::frame_time::EventTime;
use std::collections::HashMap;
use std::sync::Arc;
use winit::event_loop::{ActiveEventLoop, ControlFlow};

#[derive(Default)]
struct PhysicalMonitorSizes {
    /// Map from winit `monitor.native_id()` to OS-reported `(width_mm, height_mm)`.
    by_native_id: HashMap<u64, (i32, i32)>,
    /// Whole-screen physical `(width_mm, height_mm)` fallback (e.g. X11
    /// `XDisplayWidthMM`/`XDisplayHeightMM` when an XRandR output such as Xvfb
    /// reports 0 mm, matching GNU `src/xfns.c:5863-5887`).
    screen_fallback: Option<(i32, i32)>,
    /// Primary monitor native ID reported by XRandR (`XRRGetOutputPrimary`).
    #[cfg(target_os = "linux")]
    primary_native_id: Option<u64>,
    /// Active X11 EWMH workarea state (`_GTK_WORKAREAS_D<n>` / `_NET_WORKAREA`).
    #[cfg(target_os = "linux")]
    x11_workareas: Option<super::x11_monitors::X11WorkareaState>,
}

#[cfg(target_os = "linux")]
fn physical_sizes_from_x11_meta(
    meta: super::x11_monitors::X11MonitorMetadata,
) -> PhysicalMonitorSizes {
    PhysicalMonitorSizes {
        by_native_id: meta.by_native_id,
        screen_fallback: meta.screen_fallback,
        primary_native_id: meta.primary_crtc,
        x11_workareas: Some(meta.workareas),
    }
}

#[cfg(all(test, target_os = "linux"))]
fn query_x11_monitor_mm_on(display_name: Option<&std::ffi::CStr>) -> PhysicalMonitorSizes {
    let display_str = display_name.and_then(|name| name.to_str().ok());
    physical_sizes_from_x11_meta(super::x11_monitors::query_x11_monitor_metadata_once(
        display_str,
    ))
}

/// Persistent Linux monitor metadata tracker: exactly one active backend
/// (Wayland or X11), or `Unavailable` if the display provides neither.
///
/// Encoding the four lifecycle states as an enum prevents re-opening
/// throwaway Wayland/X11 connections on every `about_to_wait` wakeup and
/// prevents repeatedly retrying an unavailable backend.
#[cfg(target_os = "linux")]
#[derive(Default)]
pub(super) enum LinuxMonitorTracker {
    #[default]
    Uninitialized,
    Wayland(super::wayland_monitors::WaylandMonitorTracker),
    X11(super::x11_monitors::X11MonitorTracker),
    Unavailable,
}

#[cfg(target_os = "linux")]
impl LinuxMonitorTracker {
    fn connect(event_loop: &dyn ActiveEventLoop) -> Self {
        use winit::platform::wayland::ActiveEventLoopExtWayland;

        if event_loop.is_wayland() {
            super::wayland_monitors::WaylandMonitorTracker::connect()
                .map_or(Self::Unavailable, Self::Wayland)
        } else {
            super::x11_monitors::X11MonitorTracker::connect(None)
                .map_or(Self::Unavailable, Self::X11)
        }
    }

    fn query_physical_sizes(&mut self, event_loop: &dyn ActiveEventLoop) -> PhysicalMonitorSizes {
        if matches!(self, Self::Uninitialized) {
            *self = Self::connect(event_loop);
        }
        match self {
            Self::Wayland(tracker) => PhysicalMonitorSizes {
                by_native_id: tracker.by_native_id(),
                ..Default::default()
            },
            Self::X11(tracker) => physical_sizes_from_x11_meta(tracker.metadata_snapshot()),
            Self::Uninitialized | Self::Unavailable => PhysicalMonitorSizes::default(),
        }
    }

    /// Return the persistent X11 tracker when the caller has verified that the
    /// live winit window is on X11 (never called for Wayland windows).
    pub(super) fn x11_tracker_for_x11_window(
        &mut self,
    ) -> Option<&super::x11_monitors::X11MonitorTracker> {
        if matches!(self, Self::Uninitialized) {
            *self = super::x11_monitors::X11MonitorTracker::connect(None)
                .map_or(Self::Unavailable, Self::X11);
        }
        match self {
            Self::X11(tracker) => Some(tracker),
            Self::Wayland(_) | Self::Uninitialized | Self::Unavailable => None,
        }
    }

    /// Return the persistent X11 tracker only if an X11 session is already active.
    pub(super) fn existing_x11_tracker(&self) -> Option<&super::x11_monitors::X11MonitorTracker> {
        match self {
            Self::X11(tracker) => Some(tracker),
            Self::Wayland(_) | Self::Uninitialized | Self::Unavailable => None,
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) fn query_macos_monitor_mm(native_id: u64) -> Option<(i32, i32)> {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGDisplayScreenSize(display: u32) -> objc2_core_foundation::CGSize;
    }
    let display_id = u32::try_from(native_id).ok()?;
    // SAFETY: `CGDisplayScreenSize` is a pure CoreGraphics query returning
    // physical millimeters (same call as GNU `src/nsfns.m:2003, 2826-2828`);
    // invalid IDs return zero size, which is filtered below. Truncation via
    // `as i32` matches GNU's C `(int)` / `make_fixnum` cast (`598.38 -> 598`,
    // `340.77 -> 340`).
    let size = unsafe { CGDisplayScreenSize(display_id) };
    if size.width.is_finite() && size.height.is_finite() && size.width > 0.0 && size.height > 0.0 {
        Some((size.width as i32, size.height as i32))
    } else {
        None
    }
}

fn query_physical_monitor_sizes(
    event_loop: &dyn ActiveEventLoop,
    #[cfg(target_os = "linux")] tracker: &mut LinuxMonitorTracker,
) -> PhysicalMonitorSizes {
    #[cfg(target_os = "linux")]
    {
        tracker.query_physical_sizes(event_loop)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = event_loop;
        PhysicalMonitorSizes::default()
    }
}

fn resolve_monitor_mm(
    physical: &PhysicalMonitorSizes,
    native_id: u64,
    monitor_count: usize,
    width_px: u32,
    height_px: u32,
    scale: f64,
) -> (i32, i32) {
    if let Some(&(w_mm, h_mm)) = physical.by_native_id.get(&native_id)
        && w_mm > 0
        && h_mm > 0
    {
        return (w_mm, h_mm);
    }
    #[cfg(target_os = "macos")]
    if let Some((w_mm, h_mm)) = query_macos_monitor_mm(native_id) {
        return (w_mm, h_mm);
    }
    if monitor_count == 1
        && let Some((w_mm, h_mm)) = physical.screen_fallback
        && w_mm > 0
        && h_mm > 0
    {
        return (w_mm, h_mm);
    }
    // Last-resort fallback only when every OS query reports 0 mm (e.g. a
    // virtual headless Wayland compositor output without EDID). GNU `pgtkfns.c`
    // returns the compositor's 0 directly, which would make `gamegrid.el`'s
    // `(/ ... (display-mm-height))` divide by zero on headless virtual
    // compositors; synthesizing from `96.0 * scale` avoids that division by
    // zero while real X11, Xvfb, Wayland EDID, and macOS displays always return
    // through the OS queries above.
    if scale > 0.0 && width_px > 0 && height_px > 0 {
        (
            (width_px as f64 * 25.4 / (96.0 * scale)) as i32,
            (height_px as f64 * 25.4 / (96.0 * scale)) as i32,
        )
    } else {
        (0, 0)
    }
}

/// Native popup mutation capability. Only this lifecycle module can construct
/// one in production; input handlers cannot turn an ActiveEventLoop into a
/// popup commit. Shutdown/device loss use explicit terminal teardown instead.
pub(crate) struct PopupCommit<'a> {
    event_loop: &'a dyn ActiveEventLoop,
}

impl<'a> PopupCommit<'a> {
    pub(crate) fn event_loop(&self) -> &'a dyn ActiveEventLoop {
        self.event_loop
    }

    /// The only caller is the opt-in Wayland live menu test, which is
    /// compiled under the same configuration.
    #[cfg(all(test, target_os = "linux", feature = "wayland-live-tests"))]
    pub(crate) fn for_native_test(event_loop: &'a dyn ActiveEventLoop) -> Self {
        Self { event_loop }
    }
}

impl RenderApp {
    /// Display metadata is available from the native event loop independently
    /// of any editor window, surface permission, or GPU allocation.
    pub(super) fn collect_monitor_snapshot_with_tracker(
        event_loop: &dyn ActiveEventLoop,
        #[cfg(target_os = "linux")] tracker: &mut LinuxMonitorTracker,
    ) -> Vec<crate::thread_comm::MonitorInfo> {
        #[cfg(target_os = "macos")]
        {
            let monitors = super::macos_monitors::collect_macos_monitors();
            if !monitors.is_empty() {
                return monitors;
            }
        }
        let handles: Vec<_> = event_loop.available_monitors().collect();
        let monitor_count = handles.len();
        let physical = query_physical_monitor_sizes(
            event_loop,
            #[cfg(target_os = "linux")]
            tracker,
        );
        let winit_primary_id = event_loop.primary_monitor().map(|m| m.native_id());
        #[cfg(target_os = "linux")]
        let preferred_primary_id = winit_primary_id.or(physical.primary_native_id);
        #[cfg(not(target_os = "linux"))]
        let preferred_primary_id = winit_primary_id;

        let mut monitors: Vec<(u64, crate::thread_comm::MonitorInfo)> =
            Vec::with_capacity(monitor_count);
        for monitor in handles {
            let pos = monitor.position().unwrap_or_default();
            let Some(mode) = monitor.current_video_mode() else {
                continue;
            };
            let size = mode.size();
            let scale = monitor.scale_factor();
            let name = monitor.name().map(|name| name.into_owned());
            let native_id = monitor.native_id();
            let (width_mm, height_mm) = resolve_monitor_mm(
                &physical,
                native_id,
                monitor_count,
                size.width,
                size.height,
                scale,
            );
            monitors.push((
                native_id,
                crate::thread_comm::MonitorInfo {
                    x: pos.x,
                    y: pos.y,
                    width: size.width as i32,
                    height: size.height as i32,
                    workarea: None,
                    scale,
                    width_mm,
                    height_mm,
                    name,
                },
            ));
        }

        // Put the primary monitor first, matching GNU Emacs
        // `make_monitor_attribute_list` (`src/frame.c:7176-7183`).
        if let Some(primary_id) = preferred_primary_id
            && let Some(primary_idx) = monitors.iter().position(|(id, _)| *id == primary_id)
            && primary_idx > 0
        {
            let primary = monitors.remove(primary_idx);
            monitors.insert(0, primary);
        }

        let monitors: Vec<crate::thread_comm::MonitorInfo> =
            monitors.into_iter().map(|(_, info)| info).collect();

        #[cfg(target_os = "linux")]
        let monitors = {
            let mut monitors = monitors;
            if let Some(ref workareas) = physical.x11_workareas {
                for (idx, monitor) in monitors.iter_mut().enumerate() {
                    let geom = [monitor.x, monitor.y, monitor.width, monitor.height];
                    monitor.workarea = super::x11_monitors::resolve_x11_monitor_workarea(
                        geom,
                        idx == 0,
                        workareas,
                    );
                }
            }
            monitors
        };

        monitors
    }

    fn refresh_monitor_snapshot(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        now: EventTime,
        emit_change_event: bool,
    ) {
        if !emit_change_event {
            self.monitor_refresh_gate.mark_dirty();
        }
        if !self.monitor_refresh_gate.take_due_refresh(now) {
            return;
        }
        let snapshot = Self::collect_monitor_snapshot_with_tracker(
            event_loop,
            #[cfg(target_os = "linux")]
            &mut self.linux_monitor_tracker,
        );
        let changed = self
            .last_monitor_snapshot
            .as_ref()
            .is_none_or(|previous| previous != &snapshot);

        if !changed {
            return;
        }

        #[cfg(target_os = "linux")]
        let notify_monitors_changed = self.last_monitor_snapshot.as_ref().is_some_and(|previous| {
            super::x11_monitors::monitor_topology_changed(previous, &snapshot)
        });
        #[cfg(not(target_os = "linux"))]
        let notify_monitors_changed = self.last_monitor_snapshot.is_some();

        self.last_monitor_snapshot = Some(snapshot.clone());

        for monitor in &snapshot {
            tracing::info!(
                "Monitor: {:?} pos=({},{}) size={}x{} workarea={:?} scale={} mm={}x{}",
                monitor.name,
                monitor.x,
                monitor.y,
                monitor.width,
                monitor.height,
                monitor.workarea,
                monitor.scale,
                monitor.width_mm,
                monitor.height_mm
            );
        }

        let shared_was_empty = if let Some(ref shared) = self.shared_monitors {
            publish_monitor_snapshot(shared, &snapshot)
        } else {
            false
        };

        if (emit_change_event && notify_monitors_changed)
            || (shared_was_empty && !snapshot.is_empty())
        {
            self.comms
                .send_input(InputEvent::MonitorsChanged { monitors: snapshot });
        }

        if notify_monitors_changed {
            self.reconcile_all_window_scales(
                super::surface_resize::ScaleReconciliationTrigger::MonitorsChanged,
            );
        }
    }

    pub(super) fn handle_resumed(&mut self, event_loop: &dyn ActiveEventLoop) {
        // winit has installed the AppKit application menu by the time
        // surfaces are requested; route its Quit command through Emacs.
        #[cfg(target_os = "macos")]
        {
            super::macos_quit_redirect::install_quit_menu(&self.comms.input_tx);
            self.macos_menu_bar.install(
                &self.comms.input_tx,
                &self.comms.cmd_rx,
                event_loop.create_proxy(),
            );
            self.frame_windows
                .install_macos_tool_bar(&self.comms.input_tx, event_loop.create_proxy());
            self.frame_windows
                .set_macos_tool_bar_modifier_policy(self.modifier_policy);
        }

        if !self.lifecycle_flags.resumed_seen {
            tracing::info!(
                "Render thread resumed: primary_window_exists={} size={}x{} title={:?}",
                self.frame_windows
                    .primary_window()
                    .and_then(|ws| ws.window())
                    .is_some(),
                self.frame_windows
                    .primary_window()
                    .map_or((0, 0), |ws| ws.native_size())
                    .0,
                self.frame_windows
                    .primary_window()
                    .map_or((0, 0), |ws| ws.native_size())
                    .1,
                self.frame_windows
                    .primary_window()
                    .expect("primary window state")
                    .chrome()
                    .title
            );
            self.lifecycle_flags.resumed_seen = true;
        }
        let needs_native = self
            .frame_windows
            .primary_window()
            .is_some_and(|ws| !ws.lifecycle.is_active());
        if needs_native && self.gpu_startup.is_none() {
            let (
                width,
                height,
                title,
                decorations_enabled,
                transparent_titlebar,
                appearance,
                initial_background,
                effective_backdrop_blur,
                pending_position,
                visibility,
            ) = {
                let primary = self.frame_windows.primary_window().unwrap();
                let (w, h) = primary.lifecycle.native_size();
                let chrome = primary.lifecycle.chrome().clone();
                let frame_blur_override = primary.render.compositor.current_frame.as_ref().map_or(
                    neomacs_display_protocol::FrameBackdropBlurOverride::Inherit,
                    |frame| frame.backdrop_blur,
                );
                let effective_backdrop_blur = chrome.effective_backdrop_blur(frame_blur_override);
                let pending_position = primary.pending_position();
                let initial_background =
                    super::frame_windows::GuiFrameWindowState::effective_chrome_background(
                        primary.render.compositor.current_frame.as_ref(),
                        chrome.initial_background,
                        primary.render.applied_frame_alpha,
                    );
                (
                    w,
                    h,
                    chrome.title,
                    chrome.decorations_enabled,
                    chrome.transparent_titlebar,
                    chrome.appearance,
                    initial_background,
                    effective_backdrop_blur,
                    pending_position,
                    primary.visibility,
                )
            };
            let presentation_policy =
                super::frame_windows::InitialWindowPresentationPolicy::for_host();
            let attrs = winit::window::WindowAttributes::default()
                .with_title(&title)
                .with_visible(presentation_policy.create_visible(visibility))
                .with_surface_size(window_size_from_emacs_pixels(width, height))
                .with_decorations(decorations_enabled)
                .with_transparent(true);
            let attrs = match pending_position {
                Some((x, y)) => attrs.with_position(window_position_from_emacs_pixels(x, y)),
                None => attrs,
            };
            let attrs = crate::window_chrome::WindowChromeController::prepare(
                attrs,
                decorations_enabled,
                transparent_titlebar,
            );
            let attrs = crate::window_identity::apply_platform_window_identity(
                attrs,
                event_loop,
                self.frame_windows.window_identity(),
                self.frame_windows.primary_override_redirect(),
                NativeTextInputPolicy::for_gui_frame().enable_request(),
            );

            tracing::info!(
                "Render thread creating primary window: emacs_pixels={}x{} title={:?}",
                width,
                height,
                title
            );
            // Only the first creation records it. A GPU-startup retry
            // recreates the window at the last observed size, which Emacs
            // has not been told about, so Emacs still assumes the first one.
            self.requested_content_size
                .get_or_insert(super::startup::RequestedContentSize::new(width, height));
            tracing::info!("NPROBE create_window start");
            match event_loop.create_window(attrs) {
                Ok(window) => {
                    // Consume the staged outer position only after `create_window`
                    // succeeds so a failed creation/retry preserves it.
                    let _ = self
                        .frame_windows
                        .primary_window_mut()
                        .unwrap()
                        .take_pending_position();
                    tracing::info!("NPROBE create_window returned");
                    // The compositor has configured the window, so a wait for
                    // the GPU now ends without Lisp having to act first.
                    self.image_metadata.mark_primary_window_mapped();
                    let window: Arc<dyn winit::window::Window> = Arc::from(window);
                    tracing::info!("NPROBE minimized/mapped");
                    NativeTextInputPolicy::for_gui_frame().apply_to_window(window.as_ref());
                    tracing::info!("NPROBE text input policy");
                    apply_option_key_policy(window.as_ref(), self.frame_windows.option_as_alt);
                    // Publish the X11 window ids under the pending primary id
                    // (0); AdoptPrimaryFrame rekeys them to the real frame id.
                    crate::native_window_id::record_native_window_ids(
                        &self.comms.native_window_ids,
                        0,
                        window.as_ref(),
                    );

                    tracing::info!("NPROBE native ids");
                    if self.clipboard.is_err() {
                        self.clipboard = crate::clipboard::ClipboardService::for_display(
                            event_loop.owned_display_handle(),
                            crate::clipboard::SelectionRefreshClient::new(
                                self.comms.input_tx.clone(),
                            ),
                        );
                        if let Err(err) = &self.clipboard {
                            tracing::error!("Failed to initialize clipboard service: {err}");
                        }
                    }
                    #[cfg(target_os = "macos")]
                    if let Ok(clipboard) = &self.clipboard {
                        self.macos_menu_bar.set_clipboard_sender(clipboard.sender());
                    }
                    tracing::info!("NPROBE clipboard");
                    self.presentation_observer
                        .attach_display(event_loop.owned_display_handle());
                    tracing::info!("NPROBE presentation observer");

                    let raw_scale_factor =
                        super::surface_resize::observe_live_window_scale(window.as_ref()).raw_scale;
                    let effective_scale = effective_window_scale_factor(raw_scale_factor);
                    {
                        let primary = self.frame_windows.primary_window_mut().unwrap();
                        if let FrameLifecycle::Pending { scale_factor, .. } = &mut primary.lifecycle
                        {
                            *scale_factor = effective_scale;
                        }
                    }
                    tracing::info!(
                        "Display scale factor: raw={} effective={}",
                        raw_scale_factor,
                        effective_scale
                    );

                    tracing::info!("NPROBE scale");
                    let phys =
                        crate::window_chrome::WindowChromeController::request_initial_content_size(
                            window.as_ref(),
                            decorations_enabled,
                            transparent_titlebar,
                            window_size_from_emacs_pixels(width, height)
                                .to_physical(raw_scale_factor),
                        );
                    {
                        let primary = self.frame_windows.primary_window_mut().unwrap();
                        if let FrameLifecycle::Pending {
                            width: pw,
                            height: ph,
                            ..
                        } = &mut primary.lifecycle
                        {
                            *pw = phys.width;
                            *ph = phys.height;
                        }
                    }
                    tracing::info!("NPROBE initial content size");

                    // Configure native chrome (titlebar style, appearance, and
                    // opaque frame background) and hints/icon BEFORE revealing
                    // on macOS so the first visible frame has no transparent or
                    // black flash and no post-map resize animation.
                    let mut window_chrome = crate::window_chrome::WindowChromeController::default();
                    window_chrome.synchronize(
                        window.as_ref(),
                        decorations_enabled,
                        transparent_titlebar,
                        appearance,
                        initial_background,
                        effective_backdrop_blur,
                    );
                    self.pending_primary_window_chrome = Some(window_chrome);

                    if let Some(geometry_hints) = self
                        .frame_windows
                        .primary_window()
                        .unwrap()
                        .lifecycle
                        .geometry_hints()
                    {
                        apply_window_geometry_hints(window.as_ref(), geometry_hints);
                    }

                    self.window_icon.apply(
                        0,
                        window.as_ref(),
                        Some(event_loop.owned_display_handle()),
                    );

                    super::frame_windows::apply_initial_reveal(
                        window.as_ref(),
                        presentation_policy.post_configure_reveal(visibility),
                    );
                    tracing::info!("NPROBE pre-reveal chrome");
                    neomacs_display_protocol::startup_timeline::record(
                        neomacs_display_protocol::startup_timeline::StartupMilestone::NativeWindowCreated,
                    );

                    // Only the first window can use the prelude; a retry or a
                    // recreated window opens its stage cold.
                    let source = match self.gpu_prelude.take() {
                        Some(prelude) => super::gpu_startup::GpuStartupSource::Prelude(prelude),
                        None => super::gpu_startup::GpuStartupSource::Cold(Box::new(
                            crate::wgpu_instance_descriptor_with_display(
                                event_loop.owned_display_handle(),
                            ),
                        )),
                    };
                    let proxy = event_loop.create_proxy();
                    match super::gpu_startup::PendingGpuAttempt::start(
                        window.clone(),
                        source,
                        proxy,
                        neomacs_display_protocol::frame_time::observe_platform_now(),
                    ) {
                        Ok(pending) => {
                            self.gpu_startup = Some(pending);
                            self.observe_pending_content(phys);
                        }
                        Err(kind) => {
                            self.startup_error = Some(super::gpu_startup::GpuStartupError {
                                kind,
                                choice: super::gpu_startup::StartupAdapterChoice::Ranked,
                            });
                        }
                    }

                    tracing::info!(
                        "Render thread: window created (physical {}x{})",
                        phys.width,
                        phys.height
                    );
                }
                Err(e) => {
                    self.startup_error = Some(super::gpu_startup::GpuStartupError {
                        kind: super::gpu_startup::GpuStartupKind::WindowCreateFailed {
                            detail: e.to_string(),
                        },
                        choice: super::gpu_startup::StartupAdapterChoice::Ranked,
                    });
                }
            }
        }

        self.refresh_monitor_snapshot(
            event_loop,
            neomacs_display_protocol::frame_time::observe_platform_now(),
            false,
        );
    }

    fn startup_watch_deadline(&self) -> Option<std::time::Instant> {
        self.gpu_startup
            .as_ref()
            .and_then(|pending| pending.watch_deadline())
            .map(neomacs_display_protocol::frame_time::EventTime::into_instant)
    }

    pub(super) fn handle_about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
        // An application Quit that found a full input queue is retried here
        // rather than dropped or blocked on the AppKit main thread.
        #[cfg(target_os = "macos")]
        super::macos_quit_redirect::deliver_pending_quit(&self.comms.input_tx);

        // One observation for the whole pass. Everything this pass ages,
        // schedules or services is dated to the same instant, so two windows
        // cannot disagree about what time it is and a deadline cannot be
        // serviced against a clock read taken after the work it gates.
        let now = neomacs_display_protocol::frame_time::observe_platform_now();
        super::frame_stats::count(&super::frame_stats::EVENT_LOOP_WAKEUPS);
        super::frame_stats::maybe_log_snapshot(now);
        if !self.lifecycle_flags.about_to_wait_seen {
            tracing::info!(
                "Render thread entered about_to_wait: primary_window_exists={} frame_windows={}",
                self.frame_windows
                    .primary_window()
                    .and_then(|ws| ws.window())
                    .is_some(),
                self.frame_windows.count()
            );
            self.lifecycle_flags.about_to_wait_seen = true;
        }
        if self.lifecycle_flags.is_shutting_down() {
            self.exit_after_webview_shutdown(event_loop);
            return;
        }
        if let Some(pending) = self.gpu_startup.take() {
            match pending.poll(&event_loop.create_proxy(), now) {
                Ok(super::gpu_startup::GpuAttemptPoll::Pending(pending)) => {
                    self.startup_adapter_choice = pending.adapter_choice().clone();
                    self.gpu_startup = Some(pending)
                }
                Ok(super::gpu_startup::GpuAttemptPoll::Ready {
                    gpu,
                    pipelines,
                    input,
                    choice,
                }) => {
                    self.startup_adapter_choice = choice;
                    self.install_wgpu(gpu, pipelines);
                    self.startup_input = Some(input);
                }
                Err(error) => {
                    self.startup_adapter_choice = error.choice.clone();
                    if self.startup_adapter_choice.exclusion_len() > 0 {
                        self.startup_adapter_exhausted = true;
                    }
                    // A missing loader fails closed. Keeping the window would
                    // leave a frame that never paints. main prints this once.
                    self.startup_error = Some(error);
                    event_loop.exit();
                    return;
                }
            }
        }
        if self.gpu.is_none()
            && self
                .frame_windows
                .primary_window()
                .is_some_and(|primary| !primary.lifecycle.is_active())
        {
            // Keep GPU-dependent commands in their original order, and serve
            // the ones that need no GPU now. Shutdown must remain observable
            // even for the legacy render-loop caller that has no evaluator
            // preparation lifetime to monitor.
            let cmd_rx = self.comms.cmd_rx.clone();
            let mut startup_commands = std::mem::take(&mut self.startup_commands);
            let drained = hold_commands_during_gpu_startup(
                &cmd_rx,
                &mut startup_commands,
                &mut |clipboard| self.serve_held_clipboard(clipboard, event_loop, now),
            );
            self.startup_commands = startup_commands;
            if drained == StartupHold::ShutdownRequested {
                self.lifecycle_flags
                    .request_shutdown(super::state::RenderShutdownReason::EvaluatorShutdown);
                self.exit_after_webview_shutdown(event_loop);
                return;
            }
            // Enumeration can outlive this wake. Arm the 10s watch or the
            // warning never runs until the worker itself finishes.
            event_loop.set_control_flow(match self.startup_watch_deadline() {
                Some(deadline) => ControlFlow::WaitUntil(deadline),
                None => ControlFlow::Wait,
            });
            return;
        }
        // Device-loss recovery (SHADER_SURFACES.md: user shader hang → TDR):
        // latched by the wgpu device-lost callback, by a streak of
        // consecutive surface-Lost acquisitions, or by the debug simulation
        // command. Rebuild the whole GPU stack before doing anything else
        // with it.
        if self.device_lost.take() {
            self.note_pre_present_adapter_failure();
            self.comms.tooltip_context.invalidate();
            self.tooltips.shutdown();
            self.menus.cancel();
            self.menus.shutdown();
            self.monitor_refresh_gate.mark_dirty();
            self.recover_from_device_loss(event_loop);
        }
        let windows_display_changed =
            super::native_size_move::take_windows_display_change_pending();
        if windows_display_changed {
            self.monitor_refresh_gate.mark_dirty();
        }
        self.refresh_monitor_snapshot(event_loop, now, true);
        if windows_display_changed {
            self.reconcile_all_window_scales(
                super::surface_resize::ScaleReconciliationTrigger::WindowsDisplayChange,
            );
        }
        self.complete_pending_scale_changes();
        self.presentation_observer.dispatch_pending(
            self.renderer
                .as_ref()
                .map(|renderer| renderer.device().as_ref()),
            |frame| {
                self.frame_windows
                    .get(frame)?
                    .lifecycle
                    .native()
                    .map(|native| (&native.surface, native.surface_generation))
            },
        );
        if self.process_commands(event_loop, now) {
            self.exit_after_webview_shutdown(event_loop);
            return;
        }
        #[cfg(target_os = "linux")]
        self.flush_pending_wayland_selections(event_loop, now.into_instant());
        #[cfg(target_os = "linux")]
        self.report_wayland_selection_loss(event_loop);
        #[cfg(target_os = "macos")]
        {
            self.macos_menu_bar.service_test_control();
            super::macos_tool_bar::service_test_control(&mut self.frame_windows);
        }

        let popup_commit = PopupCommit { event_loop };
        // Close popup descendants before their owner frame's native/GPU state.
        if self
            .tooltips
            .owner()
            .is_some_and(|id| self.frame_windows.destroy_pending(id))
        {
            self.tooltips.hide();
        }
        if self
            .menus
            .owner()
            .is_some_and(|id| self.frame_windows.destroy_pending(id))
        {
            self.menus.cancel();
        }
        self.tooltips.commit_retirements(&popup_commit);
        self.menus.commit_retirements(&popup_commit);

        if let Some(gpu) = &self.gpu {
            if let Some(renderer) = &self.renderer {
                if let Err(error) = self.tooltips.sync(
                    now.into_instant(),
                    &popup_commit,
                    &gpu.instance,
                    &gpu.adapter,
                    &gpu.device,
                    &gpu.queue,
                    renderer.surface_format(),
                ) {
                    tracing::error!(%error, "native tooltip presentation failed");
                    self.tooltips.shutdown();
                }
                if let Err(error) = self.menus.sync(
                    &popup_commit,
                    &gpu.instance,
                    &gpu.adapter,
                    &gpu.device,
                    &gpu.queue,
                    renderer.surface_format(),
                ) {
                    tracing::error!(%error, "native menu presentation failed");
                    self.menus.cancel();
                    self.menus.commit_retirements(&popup_commit);
                }
            }
            self.frame_windows.process_creates(
                event_loop,
                &self.comms,
                &mut self.window_icon,
                &gpu.instance,
                &gpu.device,
                &gpu.adapter,
            );
        }
        let destroyed = self.frame_windows.process_destroys();
        for frame_id in &destroyed {
            crate::thread_comm::remove_native_window_ids(&self.comms.native_window_ids, *frame_id);
        }
        if self
            .tooltips
            .owner()
            .is_some_and(|owner| destroyed.contains(&owner))
        {
            self.tooltips.hide();
        }
        if self
            .menus
            .owner()
            .is_some_and(|owner| destroyed.contains(&owner))
        {
            self.menus.cancel();
        }
        while let Some(index) = self.menus.take_result() {
            self.comms
                .send_input(crate::thread_comm::InputEvent::MenuSelection {
                    index: index.index(),
                    token: Some(index.token),
                });
        }
        if let Some(renderer) = self.renderer.as_mut() {
            for frame_id in destroyed {
                renderer.forget_gpu_budget_frame_window(frame_id);
            }
        }

        self.poll_frame();
        self.replay_startup_input(event_loop);
        self.synchronize_toolbar_resources();
        #[cfg(feature = "webview")]
        self.synchronize_webview_presentations();

        // Frame ingestion is the ownership edge for image textures. Publish
        // the newest accepted/queued presentation fence before decode uploads,
        // explicit retirements, or LRU pressure may physically release them.
        self.synchronize_image_residency();

        // Decoder workers cannot wake winit directly. Poll their result channel
        // while work is pending so decoded image metadata and pixels become visible.
        self.process_pending_images();

        // Decoder workers wake this loop only after publishing a control
        // event or replacing their bounded latest-frame slot. Service after
        // frame ingestion so visibility routing sees the newest accepted
        // root/child presentation.
        self.process_video_frames(now);

        self.pump_glib();

        self.frame_windows.tick_top_level_cursor_blinks(
            now,
            self.effects.cursor_wake.enabled,
            self.renderer.as_ref(),
        );

        self.frame_windows.tick_top_level_cursor_animations(now);

        self.frame_windows
            .tick_top_level_cursor_size_animations(now);

        if self.effects.idle_dim.enabled {
            let idle_dim_config = self.effects.idle_dim.clone();
            self.frame_windows
                .tick_top_level_idle_dim(&idle_dim_config, now);
        } else {
            self.frame_windows.clear_top_level_idle_dim();
        }

        if self.effects.cursor_pulse.enabled && self.effects.cursor_glow.enabled {
            self.frame_windows.mark_top_level_dirty();
        }

        self.frame_windows.mark_active_top_level_visuals_dirty();

        if self.has_terminal_activity() {
            self.frame_windows.mark_top_level_dirty();
        }

        #[cfg(feature = "webview")]
        if self.has_webkit_needing_redraw() {
            self.frame_windows.mark_top_level_dirty();
        }

        // Stage 2 of the frame scheduling plan: legacy activity latches are
        // reconciled into the persistent frame coordinator, which owns
        // one-shot redraw requests (coalesced per window) and the loop's
        // wake deadline. Continuous activity is paced at the estimated
        // display cadence instead of a 4 ms poll; new-content demand fires
        // immediately on its first frame after idle.
        self.declare_frame_demands(now);
        // Publish per-window active demand for diagnostics (plan:
        // Observability). Runs only on loop wakes that already reconcile
        // demand: a fully idle loop publishes nothing and is never woken by
        // the counters.
        super::frame_stats::publish_window_demand(self.frame_coordinator.window_demand());
        // Service the schedule before arming the wait. A deadline that has
        // come due is work, not a timeout: GNU's timer_check runs every ripe
        // timer and only then yields the pselect wait
        // (keyboard.c:4911-4945 -> process.c:5490). Demands whose producer
        // does not re-declare them every pass -- the bounded Expose retry
        // finish_frame arms after a present produces nothing -- have no other
        // path from deadline to frame, and arming an elapsed WaitUntil returns
        // immediately, so the loop would spin at zero wait forever.
        let mut service = self.frame_coordinator.service_deadlines(now);
        if service.video_service_due {
            // A media deadline may become ripe after the unconditional video
            // service pass near the start of this event-loop iteration. Run
            // the producer again before sleeping so the deadline cannot be
            // consumed without selecting its newly due frame. Servicing at
            // the same scheduler timestamp guarantees that the replacement
            // deadline is either absent or in the future.
            self.process_video_frames(now);
            let reconciled = self.frame_coordinator.service_deadlines(now);
            debug_assert!(
                !reconciled.video_service_due,
                "video service must return no deadline at or before its service time"
            );
            service.redraw.extend(reconciled.redraw);
            service.video_service_due = reconciled.video_service_due;
            service.wake = reconciled.wake;
        }
        for id in &service.redraw {
            super::frame_stats::count(&super::frame_stats::DEADLINE_SERVICED_REDRAWS);
            if let Some(window_state) = self.frame_windows.get(id.0) {
                window_state.request_redraw();
            }
        }
        let mut deadline = match service.wake {
            super::frame_sched::LoopWake::At(at) => Some(at.instant()),
            super::frame_sched::LoopWake::Idle => None,
        };
        // Foreign Wayland feedback can be queued without another winit
        // application event. Drain it on a bounded diagnostics-only wake;
        // do not manufacture a redraw to obtain a presentation receipt.
        if let Some(receipt_poll) = self.presentation_observer.dispatch_deadline(now) {
            let receipt_poll = receipt_poll.into_instant();
            deadline = Some(deadline.map_or(receipt_poll, |d| d.min(receipt_poll)));
        }
        if self.has_pending_images() {
            const IMAGE_DECODE_POLL_INTERVAL: std::time::Duration =
                std::time::Duration::from_millis(16);
            let image_poll = now.plus(IMAGE_DECODE_POLL_INTERVAL).into_instant();
            deadline = Some(deadline.map_or(image_poll, |d| d.min(image_poll)));
        }

        if let Some(tooltip_deadline) = self.tooltips.deadline() {
            deadline = Some(deadline.map_or(tooltip_deadline, |d| d.min(tooltip_deadline)));
        }
        if let Some(tooltip_deadline) = self.menus.tooltip_deadline() {
            deadline = Some(deadline.map_or(tooltip_deadline, |d| d.min(tooltip_deadline)));
        }
        if let Some(watch) = self.startup_watch_deadline() {
            deadline = Some(deadline.map_or(watch, |existing| existing.min(watch)));
        }
        #[cfg(target_os = "linux")]
        if let Some(selection_flush) = self.wayland_selections.next_flush_deadline() {
            deadline = Some(deadline.map_or(selection_flush, |d| d.min(selection_flush)));
        }
        // Retry native application requests even when no new event arrives.
        #[cfg(target_os = "macos")]
        {
            let files_pending = super::macos_quit_redirect::deliver_pending_files();
            if files_pending || super::macos_quit_redirect::quit_is_pending() {
                const INPUT_RETRY_INTERVAL: std::time::Duration =
                    std::time::Duration::from_millis(50);
                let retry = now.plus(INPUT_RETRY_INTERVAL).into_instant();
                deadline = Some(deadline.map_or(retry, |d| d.min(retry)));
            }
        }
        match deadline {
            Some(deadline) => event_loop.set_control_flow(ControlFlow::WaitUntil(deadline)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    /// Reconcile the legacy activity latches into the persistent frame
    /// coordinator: declare demand for active signals, retract reasons whose
    /// signals ceased, and execute the coordinator's one-shot redraw
    /// requests. Continuous demand is paced at the estimated display cadence
    /// (the plan's bounded synthetic clock); this replaced the legacy 4 ms
    /// active poll.
    fn declare_frame_demands(&mut self, now: EventTime) {
        use super::frame_sched::{
            Cadence, Damage, DemandReason, FrameDemand, Invalidation, LayerMask, NativeWindowId,
            PacingAction,
        };
        const LEGACY_IDLE_POLL: std::time::Duration = std::time::Duration::from_millis(16);
        /// Loop-global demands (idle poll) with no specific frame window.
        /// Compat-only; deleted when poll_when_idle's owners migrate.
        const LOOP_WINDOW: NativeWindowId = NativeWindowId(u64::MAX);

        // The coordinator is keyed by the event frame id: 0 for the primary
        // window before Emacs adopts it, the Emacs frame id afterwards
        // (matching RedrawRequested dispatch).
        let native_window_id = |key: &super::frame_windows::FrameKey| match key {
            super::frame_windows::FrameKey::Pending => NativeWindowId(0),
            super::frame_windows::FrameKey::Adopted(id) => NativeWindowId(*id),
        };
        let legacy_repaint = Invalidation::RepaintLayers {
            layers: LayerMask::all(),
            damage: Damage::FullLayer,
        };

        // WebKit and shader-surface signals remain process-wide. Video is
        // presentation-indexed below and never wakes unrelated windows.
        let webkit_active = self.has_webkit_needing_redraw();
        let surfaces_active = self.has_active_shader_surfaces();
        let frame_shader_installed = self
            .renderer
            .as_ref()
            .is_some_and(|renderer| renderer.has_frame_post());
        // Destroyed windows must not keep waking the loop.
        let live: std::collections::HashSet<NativeWindowId> = self
            .frame_windows
            .windows
            .keys()
            .map(&native_window_id)
            .collect();
        self.frame_coordinator
            .prune_windows(|id| id == LOOP_WINDOW || live.contains(&id));

        for (key, window_state) in &self.frame_windows.windows {
            let id = native_window_id(key);
            if window_state.window().is_none() {
                // A window with no native surface cannot render; drop any
                // scheduling state so a stale outstanding-request token or
                // deadline cannot survive to its activation.
                self.frame_coordinator.remove_window(id);
                continue;
            }
            let max_rate = Self::window_max_rate(window_state);
            let dynamic_animation_rate = self.render_policy.dynamic_animation_rate(max_rate);
            let dynamic_effects_allowed = dynamic_animation_rate.is_some();
            let dynamic_animation_rate = dynamic_animation_rate.unwrap_or(max_rate);
            let frame_shader_active = self.render_policy.frame_post_scheduler_active(
                frame_shader_installed,
                window_state.render.compositor.current_frame.is_some()
                    && window_state.render.present_mapping().is_some(),
            );

            // Stage 6: each active render-effect family (and dirty content,
            // cursor animation, and transitions) submits its own typed demand
            // so diagnostics can attribute the demand, rather than one opaque
            // catch-all. All use the same repaint invalidation and cadence, so
            // aggregate behavior is unchanged; only the reason differs.
            let fx = &window_state.render.compositor.renderer_effects;
            let effect_demands = [
                (
                    window_state.has_presentable_dirty_content_at(now),
                    DemandReason::Redisplay,
                    max_rate,
                ),
                (
                    dynamic_effects_allowed && fx.cursor_effects_active(),
                    DemandReason::CursorEffect,
                    dynamic_animation_rate,
                ),
                (
                    dynamic_effects_allowed && fx.window_effects_active(),
                    DemandReason::WindowEffect,
                    dynamic_animation_rate,
                ),
                (
                    dynamic_effects_allowed && fx.text_effects_active(),
                    DemandReason::TextEffect,
                    dynamic_animation_rate,
                ),
                (
                    dynamic_effects_allowed && fx.scroll_effects_active(),
                    DemandReason::ScrollEffect,
                    dynamic_animation_rate,
                ),
                (
                    dynamic_effects_allowed && fx.decorative_effects_active(),
                    DemandReason::DecorativeEffect,
                    dynamic_animation_rate,
                ),
                (
                    dynamic_effects_allowed && fx.transient_effects_active(),
                    DemandReason::TransientEffect,
                    dynamic_animation_rate,
                ),
                (
                    dynamic_effects_allowed
                        && window_state.render.compositor.transitions.has_active(),
                    DemandReason::Transition,
                    dynamic_animation_rate,
                ),
                // A morph is the one animation whose state lives entirely in
                // the compositor rather than in a renderer effect list, so it
                // is invisible to every demand above. Without a standing demand
                // of its own the panes advance only on frames some *other*
                // activity happened to schedule — a cursor blink, an incoming
                // commit — so a `split-window` on an idle frame simply arrives,
                // with a burst of motion in the middle if the cursor happened
                // to blink during it.
                (
                    dynamic_effects_allowed && window_state.render.compositor.layout.wants_frames(),
                    DemandReason::PaneMotion,
                    dynamic_animation_rate,
                ),
                // Child-frame lifecycle animation is the same shape: its state
                // lives in the child-frame manager, invisible to every demand
                // above. Unlike the ambient families it is not gated on
                // dynamic quality -- a fade is a finite burst the user asked
                // for, not standing ambient demand, and it draws the popup's
                // own pixels onto the retained root scene. Sampled at the
                // observed now rather than a presentation tick: a demand check
                // only answers "is it still running", and sampling is
                // monotonic in `now`, so an early sample can at worst retract
                // one poll early -- never report a dead animation alive or
                // extend one that finished.
                (
                    window_state
                        .render
                        .compositor
                        .child_frames
                        .has_active_animation(
                            neomacs_display_protocol::frame_time::FrameSample::new(
                                now,
                                std::time::Duration::ZERO,
                            ),
                        ),
                    DemandReason::ChildFrameMotion,
                    max_rate,
                ),
            ];
            let mut action = PacingAction::Sleep;
            for (active, reason, rate) in effect_demands {
                if active {
                    let a = self.frame_coordinator.submit_demand(
                        id,
                        FrameDemand {
                            invalidation: legacy_repaint,
                            cadence: Cadence::MaxRate(rate),
                            reason,
                        },
                        now,
                    );
                    if a == PacingAction::RequestRedraw {
                        action = PacingAction::RequestRedraw;
                    }
                } else {
                    self.frame_coordinator.retract(id, reason);
                }
            }

            // A withheld native resize is normally answered by the relaid
            // presentation, whose ingestion submits a Redisplay demand. If
            // the evaluator cannot reproduce the requested extent (a
            // minimum-size clamp, for example), the bounded wait is the only
            // thing that can release the retained scene; schedule that wake
            // so the loop cannot sleep past it.
            if let Some(deadline) = window_state.render.native_resize_withhold_deadline_at(now) {
                let _ = self.frame_coordinator.submit_demand(
                    id,
                    FrameDemand {
                        invalidation: legacy_repaint,
                        cadence: Cadence::At(deadline),
                        reason: DemandReason::Redisplay,
                    },
                    now,
                );
            }

            // Cursor geometry is compositor state, not editor content. Keep
            // its cadence independent of the blink deadline below (#607).
            let cursor_motion_action = Self::reconcile_cursor_motion_demand(
                &mut self.frame_coordinator,
                id,
                &window_state.render,
                dynamic_effects_allowed,
                dynamic_animation_rate,
                now,
            );
            if cursor_motion_action == PacingAction::RequestRedraw {
                action = PacingAction::RequestRedraw;
            }

            // Shader surfaces may cap their animation rate (`:fps`): when they
            // are the demand, throttle the compositor cadence to the max of
            // their caps so an ambient background shader lets the frame idle
            // instead of pinning it at display refresh (battery).
            let surface_rate = if surfaces_active {
                let capped = self.shader_surface_demand_rate(u32::from(max_rate.get()));
                std::num::NonZeroU16::new(capped.min(u32::from(max_rate.get())) as u16)
                    .unwrap_or(max_rate)
            } else {
                max_rate
            };

            for (active, reason, rate) in [
                (webkit_active, DemandReason::Webkit, max_rate),
                (surfaces_active, DemandReason::ShaderSurface, surface_rate),
            ] {
                if active {
                    let media_action = self.frame_coordinator.submit_demand(
                        id,
                        FrameDemand {
                            invalidation: legacy_repaint,
                            cadence: Cadence::MaxRate(rate),
                            reason,
                        },
                        now,
                    );
                    if media_action == PacingAction::RequestRedraw {
                        action = PacingAction::RequestRedraw;
                    }
                } else {
                    self.frame_coordinator.retract(id, reason);
                }
            }

            // A full-frame shader samples the retained scene at a new
            // presentation time; editor content and glyph geometry have not
            // changed. Keep that demand compositor-only so animated post
            // processing never rebuilds the scene at display cadence.
            if frame_shader_active {
                let shader_action = self.frame_coordinator.submit_demand(
                    id,
                    FrameDemand {
                        invalidation: Invalidation::CompositeOnly {
                            layers: LayerMask::FRAME_POST,
                        },
                        cadence: Cadence::MaxRate(max_rate),
                        reason: DemandReason::FrameShader,
                    },
                    now,
                );
                if shader_action == PacingAction::RequestRedraw {
                    action = PacingAction::RequestRedraw;
                }
            } else {
                self.frame_coordinator
                    .retract(id, DemandReason::FrameShader);
            }

            // Infinite ambient effect: cursor color cycle animates whenever a
            // cursor exists in a committed frame. Its configured cadence is
            // non-zero in the control-plane type and capped to the display rate
            // at this scheduling boundary; the draw path no longer latches
            // continuation. Policy (Stage 7): unfocused windows and blinked-off
            // cursors pause ambient demand, while hollow cursor visuals do not
            // contribute to the aggregate rate because the cycle cannot change
            // their pixels. Color remains a function of elapsed presentation
            // time, not the number of ticks.
            // A nil `neomacs-visual-effects-mode` withdraws the standing color-cycle
            // clock even when a buffer-local cursor profile would keep it.
            let cycle_frame = if dynamic_effects_allowed
                && self
                    .render_policy
                    .effective_visual_config()
                    .visual_effects
                    .enabled
            {
                window_state.render.compositor.current_frame.as_ref()
            } else {
                None
            };
            let cycle_action = Self::reconcile_cursor_color_cycle_demand(
                &mut self.frame_coordinator,
                id,
                cycle_frame,
                &self.effects,
                dynamic_animation_rate,
                window_state.render.cursor.blink_on,
                now,
            );
            if cycle_action == PacingAction::RequestRedraw {
                action = PacingAction::RequestRedraw;
            }

            let cursor_anim_action = Self::reconcile_cursor_animation_demand(
                &mut self.frame_coordinator,
                id,
                &window_state.render,
                now,
            );
            if cursor_anim_action == PacingAction::RequestRedraw {
                action = PacingAction::RequestRedraw;
            }

            if action == PacingAction::RequestRedraw {
                window_state.request_redraw();
            }
        }

        if self.lifecycle_flags.poll_when_idle {
            self.frame_coordinator.submit_demand(
                LOOP_WINDOW,
                FrameDemand {
                    invalidation: legacy_repaint,
                    cadence: Cadence::At(now.plus(LEGACY_IDLE_POLL)),
                    reason: DemandReason::Redisplay,
                },
                now,
            );
        }
    }

    /// Convert a monitor-reported refresh rate into the scheduler's display
    /// limit. A real, low refresh rate is preserved: the limit must never make
    /// an effect run faster than the display can present. Missing or zero
    /// reports fall back to 60 Hz, and implausibly high reports are bounded.
    pub(super) fn display_rate_limit(refresh_rate_millihertz: Option<u32>) -> std::num::NonZeroU16 {
        let hz = refresh_rate_millihertz
            .filter(|millihertz| *millihertz != 0)
            .map(|millihertz| {
                (u64::from(millihertz) / 1_000)
                    .clamp(1, 240)
                    .try_into()
                    .expect("the display-rate bound fits u16")
            })
            .unwrap_or(60);
        std::num::NonZeroU16::new(hz).expect("the display-rate limit is non-zero")
    }

    /// Estimated maximum presentation cadence for a window, derived from the
    /// current monitor and defaulting to 60 Hz when it is unavailable.
    pub(super) fn window_max_rate(
        window_state: &super::frame_windows::GuiFrameWindowState,
    ) -> std::num::NonZeroU16 {
        let reported_millihertz = window_state
            .window()
            .and_then(|window| window.current_monitor())
            .and_then(|monitor| monitor.current_video_mode())
            .and_then(|mode| mode.refresh_rate_millihertz().map(|rate| rate.get()));
        Self::display_rate_limit(reported_millihertz)
    }

    /// Convert the user-facing integer rate into the scheduler's valid rate
    /// domain, never scheduling faster than the target display can present.
    pub(super) fn cursor_color_cycle_rate(
        configured_fps: neomacs_display_protocol::FrameRate,
        display_max_rate: std::num::NonZeroU16,
    ) -> std::num::NonZeroU16 {
        let display_hz = u32::from(display_max_rate.get());
        let effective_hz = configured_fps.get().min(display_hz);
        std::num::NonZeroU16::new(effective_hz as u16)
            .expect("a non-zero frame rate capped to a non-zero display rate stays non-zero")
    }

    /// Derive standing cursor-cycle demand from every cursor visual the
    /// renderer will color-cycle. `None` represents no visible cycle work;
    /// otherwise the fastest enabled profile wins and is display-capped.
    pub(super) fn cursor_color_cycle_cadence(
        frame: &crate::core::frame_glyphs::FrameGlyphBuffer,
        global_effects: &neomacs_display_protocol::EffectsConfig,
        display_max_rate: std::num::NonZeroU16,
        cursor_visible: bool,
    ) -> Option<std::num::NonZeroU16> {
        if !cursor_visible {
            return None;
        }
        frame
            .window_cursors
            .iter()
            .filter(|cursor| !cursor.style.is_hollow())
            .filter_map(|cursor| {
                let cycle = &frame
                    .effective_window_cursor_effects(cursor.window_id, global_effects)
                    .cursor_color_cycle;
                cycle
                    .enabled
                    .then(|| Self::cursor_color_cycle_rate(cycle.fps, display_max_rate))
            })
            .max_by_key(|rate| rate.get())
    }

    /// Translate renderer-visible cursor state into one typed standing demand.
    /// This is the policy seam between visual configuration and the generic
    /// frame coordinator: lifecycle code does not reconstruct the cadence,
    /// invalidation, or diagnostic reason independently.
    pub(super) fn cursor_color_cycle_demand(
        frame: &crate::core::frame_glyphs::FrameGlyphBuffer,
        global_effects: &neomacs_display_protocol::EffectsConfig,
        display_max_rate: std::num::NonZeroU16,
        cursor_visible: bool,
        window_focused: bool,
    ) -> Option<super::frame_sched::FrameDemand> {
        use super::frame_sched::{Cadence, DemandReason, FrameDemand, Invalidation, LayerMask};

        if !window_focused {
            return None;
        }
        let rate = Self::cursor_color_cycle_cadence(
            frame,
            global_effects,
            display_max_rate,
            cursor_visible,
        )?;
        Some(FrameDemand {
            invalidation: Invalidation::CompositeOnly {
                layers: LayerMask::CURSOR_EFFECTS,
            },
            cadence: Cadence::MaxRate(rate),
            reason: DemandReason::CursorColorCycle,
        })
    }

    /// Reconcile continuous cursor motion/size interpolation demand at a paced
    /// display rate, keeping it independent of blink deadlines (#607).
    pub(super) fn reconcile_cursor_motion_demand(
        coordinator: &mut super::frame_sched::FrameCoordinator,
        id: super::frame_sched::NativeWindowId,
        render: &super::frame_windows::GuiFrameRenderState,
        dynamic_effects_allowed: bool,
        dynamic_animation_rate: std::num::NonZeroU16,
        now: EventTime,
    ) -> super::frame_sched::PacingAction {
        use super::frame_sched::{Cadence, DemandReason, FrameDemand, Invalidation, LayerMask};

        if dynamic_effects_allowed && render.cursor.is_animating() {
            coordinator.submit_demand(
                id,
                FrameDemand {
                    invalidation: Invalidation::CompositeOnly {
                        layers: LayerMask::CURSOR_EFFECTS,
                    },
                    cadence: Cadence::MaxRate(dynamic_animation_rate),
                    reason: DemandReason::CursorMotion,
                },
                now,
            )
        } else {
            coordinator.retract(id, DemandReason::CursorMotion);
            super::frame_sched::PacingAction::Sleep
        }
    }

    /// Reconcile discrete cursor animation demand (blink toggle, forced blink
    /// on, or final settled cursor sample) plus the next blink deadline.
    pub(super) fn reconcile_cursor_animation_demand(
        coordinator: &mut super::frame_sched::FrameCoordinator,
        id: super::frame_sched::NativeWindowId,
        render: &super::frame_windows::GuiFrameRenderState,
        now: EventTime,
    ) -> super::frame_sched::PacingAction {
        use super::frame_sched::{
            Cadence, DemandReason, FrameDemand, Invalidation, LayerMask, PacingAction,
        };

        let mut action = PacingAction::Sleep;
        if render.has_immediate_cursor_change_at(now) {
            let cursor_action = coordinator.submit_demand(
                id,
                FrameDemand {
                    invalidation: Invalidation::CompositeOnly {
                        layers: LayerMask::CURSOR_EFFECTS,
                    },
                    cadence: Cadence::NextPresentation,
                    reason: DemandReason::CursorAnimation,
                },
                now,
            );
            if cursor_action == PacingAction::RequestRedraw {
                action = PacingAction::RequestRedraw;
            }
        }

        match render.cursor.next_blink_deadline() {
            Some(blink) => {
                coordinator.submit_demand(
                    id,
                    FrameDemand {
                        invalidation: Invalidation::CompositeOnly {
                            layers: LayerMask::CURSOR_EFFECTS,
                        },
                        cadence: Cadence::At(blink),
                        reason: DemandReason::CursorAnimation,
                    },
                    now,
                );
            }
            None => {
                coordinator.retract(id, DemandReason::CursorAnimation);
            }
        }
        action
    }

    /// Atomically reconcile the cursor-cycle producer's standing demand with
    /// the generic coordinator. This is the runtime integration seam: absent,
    /// blinked-off, hollow, disabled, or unfocused cursor state withdraws the
    /// producer; visible cycling state submits its exact typed demand.
    pub(super) fn reconcile_cursor_color_cycle_demand(
        coordinator: &mut super::frame_sched::FrameCoordinator,
        id: super::frame_sched::NativeWindowId,
        frame: Option<&crate::core::frame_glyphs::FrameGlyphBuffer>,
        global_effects: &neomacs_display_protocol::EffectsConfig,
        display_max_rate: std::num::NonZeroU16,
        cursor_visible: bool,
        now: EventTime,
    ) -> super::frame_sched::PacingAction {
        use super::frame_sched::{DemandReason, PacingAction};

        let demand = frame.and_then(|frame| {
            Self::cursor_color_cycle_demand(
                frame,
                global_effects,
                display_max_rate,
                cursor_visible,
                coordinator.is_focused(id),
            )
        });
        match demand {
            Some(demand) => coordinator.submit_demand(id, demand, now),
            None => {
                coordinator.retract(id, DemandReason::CursorColorCycle);
                PacingAction::Sleep
            }
        }
    }

    pub(super) fn observe_pending_content(&mut self, surface: winit::dpi::PhysicalSize<u32>) {
        if let Some(pending) = &self.gpu_startup {
            let window = pending.window();
            let (decorated, transparent_titlebar) = {
                let chrome = self.frame_windows.primary_window().unwrap().chrome();
                (chrome.decorations_enabled, chrome.transparent_titlebar)
            };
            let insets = crate::window_chrome::WindowChromeController::insets(
                window,
                decorated,
                transparent_titlebar,
            );
            let content = insets.content_size(surface.width, surface.height);
            let (width, height) = super::state::emacs_pixels_from_window_size(
                content.0,
                content.1,
                effective_window_scale_factor(
                    super::surface_resize::observe_live_window_scale(window).raw_scale,
                ),
            );
            self.pending_content_size.observe_content(width, height);
        }
    }

    fn replay_startup_input(&mut self, event_loop: &dyn ActiveEventLoop) {
        let Some(mut input) = self.startup_input.take() else {
            return;
        };
        let window_id = input.window_id();
        if self.frame_windows.get_by_winit(window_id).is_none() {
            // The owning logical/native frame was retired while startup was
            // pending. These events must never reach its replacement.
            return;
        }
        // Ordinary pointer delivery has an Unpresented target before the first
        // scene. Preserve the whole FIFO so a pointer cannot postpone Ctrl-G
        // or separate a keyboard event from its modifier/focus transitions.
        while let Some(event) = input.pop_front() {
            self.handle_window_event(event_loop, window_id, event);
            if self.lifecycle_flags.is_shutting_down()
                || self.frame_windows.get_by_winit(window_id).is_none()
            {
                return;
            }
        }
    }

    pub(super) fn cancel_gpu_startup(&mut self) {
        self.startup_input = None;
        if let Some(pending) = self.gpu_startup.take() {
            // While a native window exists these fields track its observed
            // surface. A new creation consumes editor dimensions instead;
            // restore the last usable observation before dropping the window
            // so retries add the next safe area only once. The native window
            // may already be destroyed; do not query its size during teardown.
            if let Some(primary) = self.frame_windows.primary_window_mut()
                && let FrameLifecycle::Pending { width, height, .. } = &mut primary.lifecycle
            {
                *width = self.pending_content_size.width;
                *height = self.pending_content_size.height;
            }
            // A later successful attempt cannot prove this detached worker
            // finished. Keep the process-finalizer bypass for the whole run.
            self.gpu_startup_cancelled
                .store(true, std::sync::atomic::Ordering::Relaxed);
            drop(pending);
        }
    }

    /// Keep the event loop alive until WebView2 shutdown finishes.
    ///
    /// The platform wakes this loop when a tracked process exits; the loop
    /// then runs `drive_shutdown` on the real pump. The platform's own
    /// deadline is the backstop, not a fixed poll interval. Drop does not
    /// nest a message pump.
    pub(super) fn exit_after_webview_shutdown(&mut self, event_loop: &dyn ActiveEventLoop) -> bool {
        if !self.webview_shutdown_done() {
            event_loop.set_control_flow(self.webview_shutdown_wait());
            return false;
        }
        self.handle_exiting();
        event_loop.exit();
        true
    }

    /// How long the exit path may block while native teardown is in flight.
    fn webview_shutdown_wait(&self) -> ControlFlow {
        #[cfg(feature = "webview")]
        {
            if let Some(deadline) = self
                .webview_system
                .as_ref()
                .and_then(|system| system.shutdown_deadline())
            {
                return ControlFlow::WaitUntil(deadline);
            }
        }
        ControlFlow::Wait
    }

    fn webview_shutdown_done(&mut self) -> bool {
        #[cfg(feature = "webview")]
        {
            match self.webview_system.as_mut() {
                Some(system) => system.drive_shutdown(),
                None => true,
            }
        }
        #[cfg(not(feature = "webview"))]
        {
            true
        }
    }

    pub(super) fn handle_exiting(&mut self) {
        // Retire image-command obligations first: publish the exit so a cache
        // read aborts instead of waiting for an acknowledgement this renderer
        // will never send, then drop every buffered command (and with it each
        // queued ack sender). This must run before any teardown that can block
        // (GPU, clipboard, native window waits below).
        super::bootstrap::retire_render_command_obligations(
            &self.image_metadata,
            &self.comms.cmd_rx,
        );
        // Release pending native surfaces before any display teardown. Workers
        // retain only GPU objects; wgpu-core owns the descriptor's independent
        // OwnedDisplayHandle until its backend instances have been destroyed.
        self.cancel_gpu_startup();
        self.startup_commands.clear();
        self.menus.shutdown();
        self.tooltips.shutdown();
        // Explicitly drop wgpu resources while the Wayland connection is still alive.
        // Without this, RenderApp's implicit drop happens AFTER the event loop's
        // Wayland display is torn down, causing SEGV in eglTerminate → dri2_teardown_wayland.
        //
        // wgpu uses internal Arc reference counting: the Adapter holds Arc<Instance>,
        // and Device/Surface/Texture objects hold indirect Arc references back to it.
        // Even after .take()'ing all Option fields, other RenderApp fields (transition
        // textures, child frames, etc.) may still hold transitive Arc references that
        // keep the EGL Instance alive until the final implicit drop of RenderApp —
        // at which point the Wayland connection is already torn down.
        //
        // Solution: leak the adapter to prevent eglTerminate from ever running.
        // The OS reclaims all GPU resources on process exit anyway.
        tracing::info!("Event loop exiting, cleaning up GPU resources");

        self.window_icon.shutdown();
        self.presentation_observer.shutdown();

        // The Wayland clipboard borrows Winit's wl_display. Stop its worker
        // before dropping any native windows or the event-loop connection.
        drop(std::mem::replace(
            &mut self.clipboard,
            Err("display is shutting down".to_owned()),
        ));

        // A lost device's Drop waits inside the wedged driver (the NVK exit
        // spent about 80s here). Forget that graph. A live device still drops
        // device, queue, and instance while the display connection is up, and
        // still forgets the adapter so eglTerminate cannot run after it.
        match super::device_loss::gpu_exit_disposition(self.device_lost.is_latched()) {
            super::device_loss::GpuExitDisposition::Abandon => {
                tracing::warn!(
                    "GPU device is lost; abandoning devices, surfaces, and the renderer instead of dropping them"
                );
                if let Some(renderer) = self.renderer.take() {
                    std::mem::forget(renderer);
                }
                #[cfg(feature = "webview")]
                if let Some(webview) = self.webview_system.take() {
                    std::mem::forget(webview);
                }
                std::mem::forget(std::mem::replace(
                    &mut self.frame_windows,
                    super::frame_windows::GuiFrameWindowManager::new(),
                ));
                if let Some(gpu) = self.gpu.take() {
                    std::mem::forget(gpu);
                }
            }
            super::device_loss::GpuExitDisposition::Release => {
                // Drop the renderer first. Its WebView retirement queue waits for each
                // exact GPU copy submission and releases the corresponding remote WPE
                // lease. The WPE reactor must still be alive to consume those release
                // commands and acknowledge the native buffers.
                drop(self.renderer.take());
                // Now no renderer-owned browser frame can refer back to WPE; stop the
                // WebKit views and their reactor-local EGL/GObject state.
                #[cfg(feature = "webview")]
                {
                    self.webview_system = None;
                }
                // Drop adopted primary state (surface holds wl_surface proxy if on Wayland)
                drop(self.frame_windows.take_primary_window());
                // Drop multi-window state (secondary surfaces)
                self.frame_windows.destroy_all();
                // Leak the adapter to prevent eglTerminate crash on Wayland.
                // The adapter's Drop triggers eglTerminate → dri2_teardown_wayland which
                // SEGVs if the Wayland connection is already gone. Since we're exiting,
                // the OS will reclaim all GPU/EGL resources.
                if let Some(gpu) = self.gpu.take() {
                    let RenderGpuContext {
                        instance,
                        adapter,
                        device,
                        queue,
                    } = gpu;
                    drop(device);
                    drop(queue);
                    drop(instance);
                    std::mem::forget(adapter);
                }
            }
        }

        tracing::info!("GPU resources cleaned up");
    }
}

/// Wake evaluator-side startup metadata readers without requiring a frame.
/// Returns `true` if the previously stored snapshot was empty.
pub(super) fn publish_monitor_snapshot(
    shared: &super::SharedMonitorInfo,
    snapshot: &[crate::thread_comm::MonitorInfo],
) -> bool {
    let (lock, ready) = &**shared;
    if let Ok(mut monitors) = lock.lock() {
        let was_empty = monitors.is_empty();
        *monitors = snapshot.to_vec();
        ready.notify_all();
        was_empty
    } else {
        false
    }
}

/// How [`hold_commands_during_gpu_startup`] left the command channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StartupHold {
    /// Every queued command was served or deferred.
    Drained,
    /// The evaluator asked the render thread to shut down.
    ShutdownRequested,
}

/// Take every command queued on CMD_RX while GPU startup holds command
/// processing. Clipboard commands need no GPU and go to SERVE_CLIPBOARD now
/// (Lisp's first redisplay asks for the selection owner); every other command
/// is pushed on DEFERRED in arrival order. A shutdown stops the drain.
pub(super) fn hold_commands_during_gpu_startup(
    cmd_rx: &crossbeam_channel::Receiver<crate::thread_comm::RenderCommand>,
    deferred: &mut std::collections::VecDeque<crate::thread_comm::RenderCommand>,
    serve_clipboard: &mut dyn FnMut(crate::thread_comm::ClipboardCommand),
) -> StartupHold {
    use crate::thread_comm::{HeldCommandClass, LifecycleCommand, RenderCommand};
    while let Ok(command) = cmd_rx.try_recv() {
        if matches!(
            command,
            RenderCommand::Lifecycle(LifecycleCommand::Shutdown)
        ) {
            return StartupHold::ShutdownRequested;
        }
        match command.classify_while_held() {
            HeldCommandClass::Serviced(clipboard) => serve_clipboard(clipboard),
            HeldCommandClass::Deferred(command) => deferred.push_back(command),
        }
    }
    StartupHold::Drained
}

#[cfg(test)]
#[path = "tests/startup_hold_test.rs"]
mod startup_hold_tests;

#[cfg(test)]
mod monitor_mm_tests {
    use super::*;

    #[test]
    fn resolve_monitor_mm_prefers_native_id_then_screen_fallback() {
        let mut physical = PhysicalMonitorSizes {
            by_native_id: HashMap::from([(42, (527, 296))]),
            screen_fallback: Some((325, 203)),
            ..Default::default()
        };

        // Per-monitor OS size takes precedence over screen fallback and DPI estimate.
        assert_eq!(
            resolve_monitor_mm(&physical, 42, 2, 1920, 1080, 1.0),
            (527, 296)
        );

        // Single monitor without per-output mm uses real screen mm (e.g. Xvfb -dpi 100).
        assert_eq!(
            resolve_monitor_mm(&physical, 99, 1, 1280, 800, 1.0),
            (325, 203)
        );

        // Virtual headless compositor reporting no physical dimensions falls back cleanly.
        physical.by_native_id.clear();
        physical.screen_fallback = None;
        assert_eq!(
            resolve_monitor_mm(&physical, 99, 1, 1280, 800, 1.0),
            (338, 211)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn x11_monitor_mm_query_reads_real_xvfb_physical_dimensions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let session = neomacs_infra::display::start_xvfb_with_dpi(dir.path(), 1280, 800, 100)
            .expect("Xvfb must start cleanly to verify real X11 physical monitor mm dimensions");
        let Some((_, display_str)) = session.env().iter().find(|(k, _)| k == "DISPLAY") else {
            panic!("start_xvfb_with_dpi must populate DISPLAY");
        };
        let prev_xauth = std::env::var_os("XAUTHORITY");
        // SAFETY: nextest runs each unit test in an isolated process.
        unsafe {
            match session.env().iter().find(|(k, _)| k == "XAUTHORITY") {
                Some((_, xauth)) => std::env::set_var("XAUTHORITY", xauth),
                None => std::env::remove_var("XAUTHORITY"),
            }
        }
        let display_name = std::ffi::CString::new(display_str.as_str()).expect("DISPLAY cstring");
        let physical = query_x11_monitor_mm_on(Some(&display_name));
        // SAFETY: restore XAUTHORITY before returning.
        unsafe {
            match prev_xauth {
                Some(val) => std::env::set_var("XAUTHORITY", val),
                None => std::env::remove_var("XAUTHORITY"),
            }
        }
        assert_eq!(physical.screen_fallback, Some((325, 203)));
        let (w_mm, h_mm) = resolve_monitor_mm(&physical, 0, 1, 1280, 800, 1.0);
        // Xvfb 1280x800 @ 100 DPI reports 325 x 203 mm (same as GNU xfns.c),
        // distinct from a hardcoded 96 DPI calculation (338 x 211 mm).
        assert_eq!((w_mm, h_mm), (325, 203));
    }
}
