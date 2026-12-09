use super::startup::{
    self, InitialWindow, InitialWindowPreparation, InitialWindowReceiver, InitialWindowSize,
    RenderLoopError,
};
use super::{RenderApp, SharedImageRenderState, SharedMonitorInfo, surface_readback};
use crate::render_thread::frame_windows::{FrameLifecycle, GuiFrameNativeWindowState};
use crate::render_thread::state::RenderGpuContext;
use crate::thread_comm::{FrameRef, InputEvent, RenderCommand, RenderComms, WindowCommand};
use neomacs_renderer_wgpu::WgpuRenderer;
use std::sync::Arc;
use winit::event_loop::{ActiveEventLoop, EventLoop};
#[cfg(target_os = "linux")]
use winit::platform::wayland::EventLoopBuilderExtWayland;
#[cfg(target_os = "linux")]
use winit::platform::x11::EventLoopBuilderExtX11;
use winit::window::Window;
#[cfg(target_os = "linux")]
use x11_dl::xlib;

enum StartupDeviceOutcome {
    Ready(wgpu::Adapter, wgpu::Device, wgpu::Queue),
    AdvanceStage {
        preserve_software: super::gpu_startup::PreservedSoftwareTier,
    },
    UseSoftwareFallback,
    Exhausted,
}

impl RenderApp {
    /// Record the installed adapter when it fails with no surface submission yet.
    /// A later loss keeps the same adapter so a shader-surface TDR can rebuild it.
    pub(super) fn note_pre_present_adapter_failure(&mut self) {
        if super::frame_stats::SURFACE_SUBMISSIONS.load(std::sync::atomic::Ordering::Relaxed) != 0 {
            return;
        }
        let Some(gpu) = self.gpu.as_ref() else {
            return;
        };
        let identity = super::gpu_startup::AdapterIdentity::from_info(&gpu.adapter.get_info());
        tracing::warn!(
            adapter = %identity.name,
            "adapter failed before the first present; the next startup skips it"
        );
        self.startup_adapter_choice.record_failure(identity);
    }

    fn request_startup_device(
        &mut self,
        adapters: &[wgpu::Adapter],
        surface: &wgpu::Surface<'_>,
        window: &Arc<dyn Window>,
        adapter: wgpu::Adapter,
        has_remaining_stages: bool,
        preserved_software: super::gpu_startup::PreservedSoftwareTier,
    ) -> StartupDeviceOutcome {
        let mut adapter = adapter;
        let display_is_x11 = super::gpu_startup::is_x11(window.as_ref());
        loop {
            match pollster::block_on(neomacs_renderer_wgpu::request_renderer_device(
                &adapter,
                "Neomacs Render Thread Device",
            )) {
                Ok((device, queue)) => return StartupDeviceOutcome::Ready(adapter, device, queue),
                Err(error) => {
                    if super::frame_stats::SURFACE_SUBMISSIONS
                        .load(std::sync::atomic::Ordering::Relaxed)
                        != 0
                    {
                        tracing::error!("Failed to create wgpu device: {error}");
                        return StartupDeviceOutcome::Exhausted;
                    }
                    let failed =
                        super::gpu_startup::AdapterIdentity::from_info(&adapter.get_info());
                    tracing::error!(
                        adapter = %failed.name,
                        %error,
                        "renderer device request failed before the first present"
                    );
                    self.startup_adapter_choice.record_failure(failed.clone());
                    let selected = if adapters.iter().all(|candidate| {
                        self.startup_adapter_choice.excludes(
                            &super::gpu_startup::AdapterIdentity::from_info(&candidate.get_info()),
                        )
                    }) {
                        None
                    } else {
                        let choice = self.startup_adapter_choice.clone();
                        super::gpu_startup::select_adapter(
                            adapters.to_vec(),
                            surface,
                            window.as_ref(),
                            &choice,
                        )
                        .filter(|next| {
                            super::gpu_startup::AdapterIdentity::from_info(&next.get_info())
                                != failed
                        })
                    };
                    let action = super::gpu_startup::decide_stage_fallback(
                        selected.as_ref().map(|next| {
                            (
                                0,
                                super::gpu_startup::adapter_tier_for_info(
                                    &next.get_info(),
                                    display_is_x11,
                                ),
                            )
                        }),
                        has_remaining_stages,
                        preserved_software,
                    );
                    match action {
                        super::gpu_startup::StageFallbackAction::UseAdapter(_) => {
                            adapter = selected.expect("UseAdapter requires a selected adapter");
                        }
                        super::gpu_startup::StageFallbackAction::ProbeRemainingStages {
                            preserve_software,
                        } => {
                            return StartupDeviceOutcome::AdvanceStage { preserve_software };
                        }
                        super::gpu_startup::StageFallbackAction::UseSoftwareFallback => {
                            return StartupDeviceOutcome::UseSoftwareFallback;
                        }
                        super::gpu_startup::StageFallbackAction::Exhausted => {
                            self.startup_adapter_exhausted = true;
                            tracing::error!(
                                "device request failed and no alternate adapter remains"
                            );
                            return StartupDeviceOutcome::Exhausted;
                        }
                    }
                }
            }
        }
    }

    pub(super) fn init_wgpu(&mut self, event_loop: &dyn ActiveEventLoop, window: Arc<dyn Window>) {
        tracing::info!("Initializing wgpu for render thread");

        let instance_descriptor =
            crate::wgpu_instance_descriptor_with_display(event_loop.owned_display_handle());
        let mut stages =
            super::gpu_startup::PendingBackendStages::from_descriptor(instance_descriptor);
        let mut software_fallback: Option<super::gpu_startup::PreservedSoftwareStage> = None;
        let mut pending_stage: Option<(wgpu::Instance, Vec<wgpu::Adapter>)> = None;
        let display_is_x11 = super::gpu_startup::is_x11(window.as_ref());

        loop {
            let (instance, adapters) = if let Some(stage) = pending_stage.take() {
                stage
            } else if !stages.is_empty() {
                let current_stages = std::mem::replace(
                    &mut stages,
                    super::gpu_startup::PendingBackendStages::empty(),
                );
                match current_stages.open_next(&self.startup_adapter_choice) {
                    Ok(opened) => {
                        stages = opened.remaining;
                        (opened.instance, opened.adapters)
                    }
                    Err(e) => {
                        if let Some(fb) = software_fallback.take() {
                            tracing::warn!(
                                "Fallback wgpu startup instance failed ({e}); using preserved software adapter"
                            );
                            (fb.instance, fb.adapters)
                        } else {
                            tracing::error!("Failed to initialize wgpu startup instance: {e}");
                            if matches!(
                                self.startup_adapter_choice,
                                super::gpu_startup::StartupAdapterChoice::SkipFailed { .. }
                            ) {
                                self.startup_adapter_exhausted = true;
                            }
                            return;
                        }
                    }
                }
            } else if let Some(fb) = software_fallback.take() {
                (fb.instance, fb.adapters)
            } else {
                if matches!(
                    self.startup_adapter_choice,
                    super::gpu_startup::StartupAdapterChoice::SkipFailed { .. }
                ) {
                    self.startup_adapter_exhausted = true;
                }
                return;
            };

            let surface = match instance.create_surface(window.clone()) {
                Ok(s) => s,
                Err(e) => {
                    tracing::error!("Failed to create wgpu surface: {:?}", e);
                    if !stages.is_empty() {
                        continue;
                    }
                    if let Some(fb) = software_fallback.take() {
                        pending_stage = Some((fb.instance, fb.adapters));
                        continue;
                    }
                    return;
                }
            };
            let selected = super::gpu_startup::select_adapter(
                adapters.clone(),
                &surface,
                window.as_ref(),
                &self.startup_adapter_choice,
            );
            let preserved_tier = software_fallback
                .as_ref()
                .map_or(super::gpu_startup::PreservedSoftwareTier::None, |fb| {
                    fb.tier
                });
            let action = super::gpu_startup::decide_stage_fallback(
                selected.as_ref().map(|adapter| {
                    (
                        0,
                        super::gpu_startup::adapter_tier_for_info(
                            &adapter.get_info(),
                            display_is_x11,
                        ),
                    )
                }),
                !stages.is_empty(),
                preserved_tier,
            );
            let adapter = match action {
                super::gpu_startup::StageFallbackAction::UseAdapter(_) => {
                    selected.expect("UseAdapter requires a selected adapter")
                }
                super::gpu_startup::StageFallbackAction::ProbeRemainingStages {
                    preserve_software,
                } => {
                    drop(surface);
                    if preserve_software != super::gpu_startup::PreservedSoftwareTier::None
                        && software_fallback.is_none()
                    {
                        software_fallback = Some(super::gpu_startup::PreservedSoftwareStage {
                            instance,
                            adapters,
                            tier: preserve_software,
                        });
                    }
                    tracing::warn!(
                        "current startup backend stage has no usable hardware adapter for the native surface; probing fallback backend stage"
                    );
                    continue;
                }
                super::gpu_startup::StageFallbackAction::UseSoftwareFallback => {
                    drop(surface);
                    pending_stage = software_fallback
                        .take()
                        .map(|fb| (fb.instance, fb.adapters));
                    continue;
                }
                super::gpu_startup::StageFallbackAction::Exhausted => {
                    tracing::error!(
                        "Failed to find suitable GPU adapter: none supports the native surface"
                    );
                    if matches!(
                        self.startup_adapter_choice,
                        super::gpu_startup::StartupAdapterChoice::SkipFailed { .. }
                    ) {
                        self.startup_adapter_exhausted = true;
                    }
                    return;
                }
            };

            match self.request_startup_device(
                &adapters,
                &surface,
                &window,
                adapter,
                !stages.is_empty(),
                preserved_tier,
            ) {
                StartupDeviceOutcome::Ready(adapter, device, queue) => {
                    self.install_wgpu(super::gpu_startup::PreparedGpu {
                        window,
                        instance,
                        surface,
                        adapter,
                        device,
                        queue,
                    });
                    return;
                }
                StartupDeviceOutcome::AdvanceStage { preserve_software } => {
                    drop(surface);
                    if preserve_software != super::gpu_startup::PreservedSoftwareTier::None
                        && software_fallback.is_none()
                    {
                        software_fallback = Some(super::gpu_startup::PreservedSoftwareStage {
                            instance,
                            adapters,
                            tier: preserve_software,
                        });
                    }
                    tracing::warn!(
                        "current startup backend stage exhausted; probing fallback backend stage"
                    );
                    continue;
                }
                StartupDeviceOutcome::UseSoftwareFallback => {
                    drop(surface);
                    pending_stage = software_fallback
                        .take()
                        .map(|fb| (fb.instance, fb.adapters));
                    continue;
                }
                StartupDeviceOutcome::Exhausted => return,
            }
        }
    }

    pub(super) fn install_wgpu(&mut self, prepared: super::gpu_startup::PreparedGpu) {
        let super::gpu_startup::PreparedGpu {
            window,
            instance,
            surface,
            adapter,
            device,
            queue,
        } = prepared;
        let adapter_info = adapter.get_info();
        let backend_profile =
            super::render_quality::RenderBackendProfile::from_device_type(adapter_info.device_type);
        tracing::info!(
            "wgpu adapter: {} (vendor={:04x}, device={:04x}, type={:?}, backend={:?}, driver={}, driver_info={})",
            adapter_info.name,
            adapter_info.vendor,
            adapter_info.device,
            adapter_info.device_type,
            adapter_info.backend,
            adapter_info.driver,
            adapter_info.driver_info
        );
        let device = Arc::new(device);
        let queue = Arc::new(queue);

        // Device-loss detection (docs/display-engine/SHADER_SURFACES.md): a
        // user shader with an infinite loop can hang the GPU; the driver
        // resets (TDR) and this device is lost. Latch the loss and let
        // handle_about_to_wait rebuild the GPU state. The callback may fire
        // on any thread from inside wgpu's maintain paths. `Destroyed` is an
        // intentional teardown (shutdown or a recovery rebuild), never a
        // loss.
        let lost_flag = self.device_lost.shared_flag();
        device.set_device_lost_callback(move |reason, message| {
            if matches!(reason, wgpu::DeviceLostReason::Destroyed) {
                return;
            }
            tracing::error!(?reason, message, "wgpu device lost");
            lost_flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });

        let phys = window.surface_size();
        let raw_scale_factor = window.scale_factor();
        let effective_scale = super::state::effective_window_scale_factor(raw_scale_factor);

        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| f.is_srgb())
            .unwrap_or(caps.formats[0]);

        let alpha_mode = if caps
            .alpha_modes
            .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
        {
            wgpu::CompositeAlphaMode::PreMultiplied
        } else {
            caps.alpha_modes[0]
        };
        let surface_usage = surface_readback::surface_usage_for_debug_readback(
            caps.usages,
            &mut self.debug_first_frame_readback_pending,
            &mut self.debug_surface_readback_frames_remaining,
        );

        {
            let primary = self.frame_windows.primary_window_mut().unwrap();
            if let FrameLifecycle::Pending {
                width: pw,
                height: ph,
                scale_factor: sf,
                ..
            } = &mut primary.lifecycle
            {
                *pw = phys.width;
                *ph = phys.height;
                *sf = effective_scale;
            }
        }

        let (pending_width, pending_height) = self
            .frame_windows
            .primary_window()
            .unwrap()
            .lifecycle
            .native_size();
        let pending_scale_factor = self
            .frame_windows
            .primary_window()
            .unwrap()
            .lifecycle
            .scale_factor();

        let config = wgpu::SurfaceConfiguration {
            usage: surface_usage,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: pending_width,
            height: pending_height,
            present_mode: crate::presentation::pacing::present_mode(&caps.present_modes),
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: crate::presentation::pacing::MAXIMUM_FRAME_LATENCY,
        };
        #[cfg(target_os = "linux")]
        // SAFETY: this surface and device share the renderer instance; configure follows immediately.
        unsafe {
            neomacs_renderer_wgpu::native_presentation::prepare_surface(&device, &surface);
        }
        surface.configure(&device, &config);

        let image_decoder = self.comms.image_decoder.take().unwrap_or_default();
        #[cfg(feature = "video")]
        let renderer = WgpuRenderer::with_device_and_video_runtime_and_image_decoder(
            device.clone(),
            queue.clone(),
            pending_width,
            pending_height,
            format,
            pending_scale_factor as f32,
            self.video_gpu_generation,
            self.video_wake.clone(),
            image_decoder,
        );
        #[cfg(not(feature = "video"))]
        let renderer = WgpuRenderer::with_device_and_image_decoder(
            device.clone(),
            queue.clone(),
            pending_width,
            pending_height,
            format,
            pending_scale_factor as f32,
            image_decoder,
        );

        tracing::info!(
            "wgpu initialized: {}x{}, format: {:?}",
            pending_width,
            pending_height,
            format
        );

        self.gpu = Some(RenderGpuContext {
            instance,
            adapter,
            device: device.clone(),
            queue: queue.clone(),
        });
        let mut renderer = renderer;
        if let Some(max_bytes) = super::state::media_budget_env_limit() {
            renderer.set_media_budget_limit(max_bytes);
        }
        self.renderer = Some(renderer);
        self.publish_image_cache_usage();
        #[cfg(feature = "video")]
        if !self.pending_video_recovery.is_empty()
            && let Some(renderer) = self.renderer.as_mut()
        {
            renderer
                .restore_videos_after_device_loss(std::mem::take(&mut self.pending_video_recovery));
        }

        self.frame_windows
            .populate_primary_native(GuiFrameNativeWindowState {
                window_chrome: Default::default(),
                content_insets: Default::default(),
                window,
                surface,
                surface_generation: super::frame_windows::next_surface_generation(),
                surface_backend: adapter_info.backend,
                surface_config: config,
                width: pending_width,
                height: pending_height,
                scale_factor: pending_scale_factor,
                chrome: {
                    let primary = self.frame_windows.primary_window().unwrap();
                    primary.lifecycle.chrome().clone()
                },
                last_reported_outer_position: None,
                last_reported_fullscreen: None,
                last_reported_frame_insets: None,
                resize_tracker: super::frame_windows::NativeResizeTracker::default(),
                move_gate: super::frame_windows::ProgrammaticMoveGate::host_default(),
                #[cfg(target_os = "macos")]
                macos_tool_bar: None,
            });

        // Pull any commands already queued during async GPU startup into
        // `startup_commands` in FIFO order so we know whether Lisp already
        // requested a resize for the primary window.
        while let Ok(command) = self.comms.cmd_rx.try_recv() {
            self.startup_commands.push_back(command);
        }

        if let Some(state) = self.frame_windows.primary_window_mut()
            && let FrameLifecycle::Active { native, .. } = &mut state.lifecycle
        {
            // Reconcile native resize/scale changes received while adapter or
            // device acquisition was pending, including default-inset windows.
            // Skip emitting the initial creation size when a queued resize
            // command for the primary frame is about to run in
            // `process_commands()`, so that stale creation geometry cannot
            // prematurely retire the newer pending resize request.
            let emacs_frame_id = state.render.emacs_frame_id;
            let has_queued_primary_resize = self.startup_commands.iter().any(|command| {
                matches!(
                    command,
                    RenderCommand::Window(WindowCommand::ResizeWindow { frame, .. })
                        if *frame == FrameRef::Primary
                            || (emacs_frame_id != 0 && frame.raw_id() == emacs_frame_id)
                ) || matches!(
                    command,
                    RenderCommand::Window(WindowCommand::SetWindowSize { .. })
                )
            });
            if !has_queued_primary_resize {
                let (width, height) = native.content_size();
                let (width, height) =
                    super::state::emacs_pixels_from_window_size(width, height, native.scale_factor);
                native.note_published_content_size(
                    emacs_frame_id,
                    width,
                    height,
                    native.scale_factor,
                );
                self.comms.send_input(InputEvent::WindowResize {
                    width,
                    height,
                    scale_factor: native.scale_factor,
                    emacs_frame_id,
                });
            } else {
                native.seed_published_content_size(emacs_frame_id);
            }
            native.observe_and_publish_initial_outer_position(&self.comms, emacs_frame_id);
            native.seed_or_publish_initial_fullscreen(&self.comms, emacs_frame_id);
            native.observe_and_publish_frame_insets(&self.comms, emacs_frame_id);
        }
        // From here the renderer has both its GPU and its active primary
        // native window, and `process_commands()` runs immediately next on
        // this tick. Wake any startup resize or cache waiters now.
        self.image_metadata.mark_renderer_ready();
        self.frame_windows
            .primary_window_mut()
            .unwrap()
            .render
            .populate_glyph_atlas(&device, pending_scale_factor);
        self.install_backend_profile(backend_profile);

        self.synchronize_toolbar_resources();

        #[cfg(feature = "webview")]
        {
            #[allow(unused_mut)]
            let mut config = neomacs_webview::WebViewSystemConfig::default();
            #[cfg(target_os = "linux")]
            if let Some(renderer) = self.renderer.as_ref() {
                config.dma_buf_import_formats = renderer.webview_import_formats();
            }
            if let Some(system) = self.webview_system.as_mut() {
                if let Err(error) = system.set_dma_buf_import_formats(config.dma_buf_import_formats)
                {
                    tracing::warn!(%error, "failed to update WebView renderer capabilities");
                }
            } else {
                match neomacs_webview::WebViewSystem::new(config, self.webview_wake.clone()) {
                    Ok(system) => {
                        self.webview_system = Some(system);
                        // GNU re-claims SIGCHLD after WebKit/Glib touch it
                        // (src/xwidget.c:382, :3128, :4281, :4303); the WPE
                        // stack is Neo's corresponding claim point.
                        neovm_core::emacs_core::reclaim_child_signal();
                    }
                    Err(error) => {
                        tracing::warn!(?error, "failed to initialize the WebView system");
                    }
                }
            }
        }

        #[cfg(feature = "video")]
        tracing::info!("Video cache initialized");
    }

    /// Rebuild the entire GPU stack after the wgpu device was lost (a user
    /// shader hang / TDR, or a simulated loss via
    /// `AssetCommand::DebugSimulateDeviceLoss`).
    ///
    /// Everything renderer-owned (pipelines and the image/video/webkit/
    /// shader-surface caches) dies with the old device and is recreated
    /// empty; each window's committed `current_frame` is CPU data and is
    /// kept, so the next redraw re-renders the same scene (media quads stay
    /// blank for a moment while the native video system reopens its retained
    /// GPU-independent recovery manifests; other media is re-resolved after
    /// `InputEvent::DisplayReset`.
    pub(super) fn recover_from_device_loss(&mut self, event_loop: &dyn ActiveEventLoop) {
        tracing::error!(
            "wgpu device lost — rebuilding GPU state and asking the evaluator to re-resolve media"
        );

        // Renderer first: pipelines and every media cache (image, video,
        // webkit, shader surfaces, frame post shader) hold old-device
        // objects.
        self.comms.capabilities.begin_renderer_reset();
        #[cfg(feature = "video")]
        if let Some(renderer) = self.renderer.as_ref() {
            self.pending_video_recovery = renderer.video_recovery_manifests();
        }
        let disposition = super::device_loss::gpu_recovery_disposition();
        if let Some(renderer) = self.renderer.take() {
            // CPU decoding and pending pixels belong to the image pipeline,
            // whose metadata client outlives this device and its textures.
            debug_assert!(self.comms.image_decoder.is_none());
            self.comms.image_decoder = Some(match disposition {
                super::device_loss::GpuExitDisposition::Abandon => {
                    renderer.abandon_keeping_decoder()
                }
                super::device_loss::GpuExitDisposition::Release => renderer.into_image_decoder(),
            });
        }
        self.publish_image_cache_usage();
        #[cfg(feature = "video")]
        {
            self.video_gpu_generation = self.video_gpu_generation.next();
            self.frame_coordinator
                .reconcile_video_service_deadline(None);
        }

        // Per-window GPU-resident compositor state. `current_frame` /
        // `current_row_damage` (CPU glyph data) are deliberately kept.
        self.frame_windows.clear_gpu_resident_state();

        // Toolbar icon ids point into the dropped renderer's image cache;
        // clear them so synchronize_toolbar_resources (run by init_wgpu below)
        // re-uploads the icons into the new renderer.
        self.toolbar.forget_after_device_loss();

        // Old instance/adapter/device/queue handles. A lost device must not
        // be dropped into the wedged driver. Live release is the other arm
        // of the same helper. Per-window surfaces are replaced below.
        match disposition {
            super::device_loss::GpuExitDisposition::Abandon => {
                if let Some(gpu) = self.gpu.take() {
                    std::mem::forget(gpu);
                }
            }
            super::device_loss::GpuExitDisposition::Release => {
                self.gpu = None;
            }
        }

        let Some(primary_window) = self
            .frame_windows
            .primary_window()
            .and_then(|window_state| window_state.window())
            .cloned()
        else {
            tracing::error!("device-loss recovery: no active primary window, cannot rebuild wgpu");
            return;
        };

        // New instance/adapter/device/queue + primary surface + renderer;
        // also re-registers the device-lost callback and repopulates the
        // primary glyph atlas (cleared above). populate_primary_native is
        // replace-safe: it re-keys the same winit window id and preserves
        // the Active lifecycle's IME/mouse state.
        self.startup_adapter_exhausted = false;
        self.init_wgpu(event_loop, primary_window);

        if self.gpu.is_none() {
            if self.startup_adapter_exhausted {
                tracing::error!(
                    "device-loss recovery: no alternate adapter remains; not rearming the loss latch"
                );
                return;
            }
            // The driver may still be resetting. Leave the latch set so the
            // next event-loop pass retries; no explicit wake, so this cannot
            // busy-spin.
            tracing::error!(
                "device-loss recovery: wgpu re-initialization failed; will retry on the next wake"
            );
            self.device_lost.mark_lost_now();
            return;
        }

        // Secondary top-level windows: their surfaces belong to the dropped
        // instance and can never be configured against the new device;
        // recreate them on the new instance and rebuild their glyph atlases.
        if let Some(gpu) = self.gpu.as_ref() {
            self.frame_windows.recreate_secondary_native_surfaces(
                &gpu.instance,
                &gpu.device,
                &gpu.adapter,
            );
        }

        // Everything re-renders from the kept CPU frames on the next pass.
        self.frame_windows.mark_top_level_dirty();
        self.frame_windows
            .for_each_top_level_window(|window_state| window_state.request_redraw());

        // Tell the evaluator: declarative surfaces/webkits re-create on the
        // next redisplay walk, video memo IDs remain stable for the restored
        // native sessions, the frame shader/images are re-uploaded, and a
        // full redisplay is forced.
        self.comms.send_input(InputEvent::DisplayReset);
    }
}

fn build_render_event_loop_impl(allow_any_thread: bool) -> Result<EventLoop, String> {
    #[cfg(target_os = "linux")]
    {
        validate_linux_display_before_winit()?;
        tracing::info!(
            "Building winit event loop (allow_any_thread={} wayland_display_present={})",
            allow_any_thread,
            std::env::var("WAYLAND_DISPLAY").is_ok(),
        );
        let mut builder = EventLoop::builder();
        // Try Wayland first, fall back to X11.
        if allow_any_thread {
            if std::env::var("WAYLAND_DISPLAY").is_ok() {
                EventLoopBuilderExtWayland::with_any_thread(&mut builder, true);
            } else {
                EventLoopBuilderExtX11::with_any_thread(&mut builder, true);
            }
        }
        let event_loop = builder
            .build()
            .map_err(|err| format!("Failed to create event loop: {err}"))?;
        tracing::info!("Built winit event loop");
        Ok(event_loop)
    }

    #[cfg(not(target_os = "linux"))]
    {
        EventLoop::builder()
            .build()
            .map_err(|err| format!("Failed to create event loop: {err}"))
    }
}

#[cfg(target_os = "linux")]
fn validate_linux_display_before_winit() -> Result<(), String> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return Ok(());
    }
    let Some(display) = std::env::var_os("DISPLAY") else {
        return Ok(());
    };
    if display.is_empty() {
        return Ok(());
    }

    let display_for_error = display.to_string_lossy().into_owned();
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("x11-display-probe".to_string())
        .spawn(move || {
            let result = x11_display_responds();
            let _ = tx.send(result);
        });

    match rx.recv_timeout(std::time::Duration::from_secs(1)) {
        Ok(true) => Ok(()),
        Ok(false) => Err(format!("Cannot open X display {display_for_error}")),
        Err(_) => Err(format!(
            "Cannot open X display {display_for_error}: connection timed out"
        )),
    }
}

#[cfg(target_os = "linux")]
fn x11_display_responds() -> bool {
    let Ok(xlib) = xlib::Xlib::open() else {
        return false;
    };
    let display = unsafe { (xlib.XOpenDisplay)(std::ptr::null()) };
    if display.is_null() {
        return false;
    }
    unsafe {
        (xlib.XCloseDisplay)(display);
    }
    true
}

/// Build a render event loop for the current OS thread.
pub fn build_render_event_loop() -> Result<super::RenderEventLoop, String> {
    build_render_event_loop_impl(false).map(super::RenderEventLoop)
}

/// Build a render event loop for the legacy render-thread helper.
pub(crate) fn build_render_event_loop_any_thread() -> Result<super::RenderEventLoop, String> {
    build_render_event_loop_impl(true).map(super::RenderEventLoop)
}

/// Run the render loop with an already-created event loop.
pub(crate) fn run_render_loop_with_event_loop(
    event_loop: super::RenderEventLoop,
    comms: RenderComms,
    width: u32,
    height: u32,
    title: String,
    image_metadata: SharedImageRenderState,
    shared_monitors: SharedMonitorInfo,
    poll_when_idle: bool,
    #[cfg(feature = "neo-term")] shared_terminals: crate::terminal::SharedTerminals,
) -> Result<(), String> {
    run_render_loop_with_startup(
        event_loop.0,
        comms,
        InitialWindow::Ready {
            preparation: InitialWindowPreparation {
                size: InitialWindowSize { width, height },
                visibility: crate::thread_comm::WindowVisibility::Visible,
                decorated: true,
                window_identity: crate::window_identity::WindowIdentity::default(),
            },
            evaluator: None,
        },
        title,
        image_metadata,
        shared_monitors,
        poll_when_idle,
        #[cfg(feature = "neo-term")]
        shared_terminals,
    )
    .map(|_| ())
    .map_err(|error| error.to_string())
}

/// Retire the renderer's admitted command obligations on every exit path.
///
/// A command that carries an acknowledgement (`PublishImageCacheUsage`) is
/// answered only if the renderer executes it. When the renderer exits with
/// such a command still buffered, crossbeam keeps the message (and its ack
/// sender) alive for as long as the evaluator's `RenderCommandSender` clones
/// exist, so dropping the receiver alone would let a waiter block forever.
/// Dropping on exit: publish the exit to waiters first (they abort on their
/// next poll), then drain the raw channel so every buffered ack sender drops.
/// Runs via RAII so an unwind from the event loop is covered too.
pub(crate) struct RenderExitCancellation {
    pub(crate) image_metadata: SharedImageRenderState,
    pub(crate) commands: crossbeam_channel::Receiver<crate::thread_comm::RenderCommand>,
}

impl Drop for RenderExitCancellation {
    fn drop(&mut self) {
        retire_render_command_obligations(&self.image_metadata, &self.commands);
    }
}

/// The single retirement routine shared by the event-loop exit guard and
/// `RenderApp::handle_exiting`: publish the exit (waiters abort on their next
/// poll), then drop every buffered command so each queued ack sender drops.
pub(crate) fn retire_render_command_obligations(
    image_metadata: &SharedImageRenderState,
    commands: &crossbeam_channel::Receiver<crate::thread_comm::RenderCommand>,
) {
    image_metadata.mark_renderer_exited();
    while let Ok(command) = commands.try_recv() {
        drop(command);
    }
}

fn run_render_loop_with_startup(
    event_loop: EventLoop,
    comms: RenderComms,
    initial: InitialWindow,
    title: String,
    image_metadata: SharedImageRenderState,
    shared_monitors: SharedMonitorInfo,
    poll_when_idle: bool,
    #[cfg(feature = "neo-term")] shared_terminals: crate::terminal::SharedTerminals,
) -> Result<super::RenderLoopExit, RenderLoopError> {
    tracing::info!("Render thread starting");

    #[cfg(feature = "video")]
    let video_wake = {
        let proxy = event_loop.create_proxy();
        neomacs_video::VideoWake::new(move || {
            proxy.wake_up();
        })
    };
    #[cfg(feature = "webview")]
    let webview_wake = {
        let proxy = event_loop.create_proxy();
        neomacs_webview::WebViewWake::new(move || {
            proxy.wake_up();
        })
    };

    tracing::info!("Render thread entering winit event loop");
    let font_raster_options = crate::display_scale::observe_font_raster_options(&event_loop);
    let preparation_proxy = event_loop.create_proxy();
    let exit_input = comms.input_tx.clone();
    let command_rx = comms.cmd_rx.clone();
    // Retires admitted ack-bearing commands and publishes the exit to any
    // waiter before the loop's own notice and before teardown can block.
    let exit_cancellation = RenderExitCancellation {
        image_metadata: Arc::clone(&image_metadata),
        commands: command_rx.clone(),
    };
    let result = startup::run(
        event_loop,
        initial,
        shared_monitors.clone(),
        command_rx,
        move |size| {
            let app = RenderApp::new(
                comms,
                size.width,
                size.height,
                title,
                image_metadata,
                shared_monitors,
                poll_when_idle,
                #[cfg(feature = "neo-term")]
                shared_terminals,
            );
            let mut app = app;
            app.font_raster_options = font_raster_options;
            app.frame_windows
                .set_font_raster_options(font_raster_options);
            app.tooltips.set_font_raster_options(font_raster_options);
            match super::frame_preparation::FramePreparation::spawn(
                app.comms.frame_rx.clone(),
                move || preparation_proxy.wake_up(),
            ) {
                Ok(worker) => app.frame_preparation = Some(worker),
                Err(error) => tracing::warn!(%error, "frame preparation worker unavailable"),
            }
            #[cfg(feature = "video")]
            {
                app.video_wake = video_wake;
            }
            #[cfg(feature = "webview")]
            {
                app.webview_wake = webview_wake;
            }
            app
        },
    );
    drop(exit_cancellation);
    if let Err(ref e) = result {
        tracing::error!("Event loop error: {:?}", e);
    }

    // Notify Emacs that the render thread is exiting so it can shut down gracefully.
    // This handles cases like Wayland connection loss (ExitFailure(1)) where the
    // window disappears without an explicit close request.
    tracing::info!("Render thread exiting, sending WindowClose to Emacs");
    let _ = exit_input.send(InputEvent::WindowClose { emacs_frame_id: 0 });

    result
}

/// Run the render loop on the current OS thread. Product GUI startup uses
/// this path so winit/AppKit/Windows ownership stays on the process main
/// thread; evaluator-to-render traffic must wake it via EventLoopProxy.
pub fn run_render_loop_current_thread(
    event_loop: super::RenderEventLoop,
    comms: RenderComms,
    initial: InitialWindowReceiver,
    title: String,
    image_metadata: SharedImageRenderState,
    shared_monitors: SharedMonitorInfo,
) -> Result<super::RenderLoopExit, RenderLoopError> {
    #[cfg(feature = "neo-term")]
    let shared_terminals = crate::terminal::new_shared_terminals();
    #[cfg(feature = "neo-term")]
    return run_render_loop_current_thread_with_terminals(
        event_loop,
        comms,
        initial,
        title,
        image_metadata,
        shared_monitors,
        shared_terminals,
    );
    #[cfg(not(feature = "neo-term"))]
    run_render_loop_with_startup(
        event_loop.0,
        comms,
        InitialWindow::Waiting(initial),
        title,
        image_metadata,
        shared_monitors,
        false,
        #[cfg(feature = "neo-term")]
        shared_terminals,
    )
}

/// Run the product render loop with a caller-owned terminal registry so the
/// evaluator can synchronously inspect terminal text while the renderer owns
/// PTYs and VT state.
#[cfg(feature = "neo-term")]
pub fn run_render_loop_current_thread_with_terminals(
    event_loop: super::RenderEventLoop,
    comms: RenderComms,
    initial: InitialWindowReceiver,
    title: String,
    image_metadata: SharedImageRenderState,
    shared_monitors: SharedMonitorInfo,
    shared_terminals: crate::terminal::SharedTerminals,
) -> Result<super::RenderLoopExit, RenderLoopError> {
    run_render_loop_with_startup(
        event_loop.0,
        comms,
        InitialWindow::Waiting(initial),
        title,
        image_metadata,
        shared_monitors,
        false,
        shared_terminals,
    )
}

/// Build the render event loop and run it on the render thread.
pub fn run_render_loop(
    comms: RenderComms,
    width: u32,
    height: u32,
    title: String,
    image_metadata: SharedImageRenderState,
    shared_monitors: SharedMonitorInfo,
) -> Result<(), String> {
    #[cfg(feature = "neo-term")]
    let shared_terminals = crate::terminal::new_shared_terminals();
    let event_loop = build_render_event_loop()?;
    run_render_loop_with_event_loop(
        event_loop,
        comms,
        width,
        height,
        title,
        image_metadata,
        shared_monitors,
        false,
        #[cfg(feature = "neo-term")]
        shared_terminals,
    )
}
