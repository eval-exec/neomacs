use super::startup::{
    self, InitialWindow, InitialWindowPreparation, InitialWindowReceiver, InitialWindowSize,
    QueuedPrimaryResize, ReadySizePublication, RenderLoopError,
};
use super::{RenderApp, SharedImageRenderState, SharedMonitorInfo, surface_readback};
use crate::render_thread::frame_windows::{FrameLifecycle, GuiFrameNativeWindowState};
use crate::render_thread::gpu_startup::{
    ActiveStage, LostSurfaceFormat, PendingBackendStages, PreparedDevice, StartupStageOps,
};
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

/// A device the render thread owns, watched for a loss.
struct AdoptedDevice {
    gpu: RenderGpuContext,
    backend_profile: super::render_quality::RenderBackendProfile,
}

/// What a new renderer draws on first. Each frame sets its own extent before
/// it draws.
#[derive(Clone, Copy)]
struct RendererExtent {
    width: u32,
    height: u32,
    scale_factor: f32,
}

impl RendererExtent {
    const NO_WINDOW: Self = Self {
        width: 1,
        height: 1,
        scale_factor: 1.0,
    };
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

    pub(super) fn init_wgpu(&mut self, event_loop: &dyn ActiveEventLoop, window: Arc<dyn Window>) {
        tracing::info!("Initializing wgpu for render thread");

        let instance_descriptor =
            crate::wgpu_instance_descriptor_with_display(event_loop.owned_display_handle());
        let stages = PendingBackendStages::from_descriptor(instance_descriptor);
        let mut ops = super::gpu_startup::WgpuStageOps::new(window.clone());
        let Some((active, device, queue)) = self.acquire_gpu(stages, &mut ops) else {
            return;
        };
        let format =
            super::gpu_startup::surface_format(&active.surface.get_capabilities(&active.adapter));
        let pipelines = super::gpu_startup::compile_pipeline_set(
            &device,
            format,
            neomacs_renderer_wgpu::CompileUrgency::Blocking,
        );
        self.install_wgpu(
            super::gpu_startup::PreparedGpu {
                window,
                instance: active.instance,
                surface: active.surface,
                adapter: active.adapter,
                device,
                queue,
            },
            pipelines,
        );
    }

    /// Replace a lost device while the primary frame has no window. The next
    /// window that opens finds the renderer ready. PROBE is a window the
    /// device has to serve, if there is one.
    fn init_wgpu_without_primary(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        probe: Option<Arc<dyn Window>>,
    ) {
        tracing::info!(
            other_window = probe.is_some(),
            "Initializing wgpu without the primary window"
        );

        let stages = PendingBackendStages::from_descriptor(
            crate::wgpu_instance_descriptor_with_display(event_loop.owned_display_handle()),
        );
        let (instance, adapter, device, queue, format) = match probe {
            Some(window) => {
                let mut ops = super::gpu_startup::WgpuStageOps::new(window);
                let Some((active, device, queue)) = self.acquire_gpu(stages, &mut ops) else {
                    return;
                };
                let format = super::gpu_startup::surface_format(
                    &active.surface.get_capabilities(&active.adapter),
                );
                // The window gets its own surface with the others.
                drop(active.surface);
                (active.instance, active.adapter, device, queue, format)
            }
            None => {
                let mut ops = super::gpu_startup::WindowlessStageOps::new(&stages);
                let Some((active, device, queue)) = self.acquire_gpu(stages, &mut ops) else {
                    return;
                };
                let format = super::gpu_startup::windowless_surface_format(
                    self.lost_surface_format,
                    active.adapter.get_info().backend,
                );
                (active.instance, active.adapter, device, queue, format)
            }
        };
        let pipelines = super::gpu_startup::compile_pipeline_set(
            &device,
            format,
            neomacs_renderer_wgpu::CompileUrgency::Blocking,
        );
        let adopted = self.adopt_device(PreparedDevice {
            instance,
            adapter,
            device,
            queue,
        });
        self.install_renderer(adopted.gpu, pipelines, RendererExtent::NO_WINDOW);
        self.install_renderer_services(adopted.backend_profile);
    }

    /// Run the startup stages until one gives a device, and remember which
    /// adapters failed.
    fn acquire_gpu<O>(
        &mut self,
        stages: PendingBackendStages,
        ops: &mut O,
    ) -> Option<(ActiveStage<O>, wgpu::Device, wgpu::Queue)>
    where
        O: StartupStageOps<
                Instance = wgpu::Instance,
                Adapter = wgpu::Adapter,
                Stages = PendingBackendStages,
            >,
    {
        match super::gpu_startup::run_sync_staged_startup(
            stages,
            self.startup_adapter_choice.clone(),
            ops,
            |stages, choice| stages.open_next(choice),
            |adapter| {
                pollster::block_on(neomacs_renderer_wgpu::request_renderer_device(
                    adapter,
                    "Neomacs Render Thread Device",
                ))
                .map_err(|error| {
                    if super::frame_stats::SURFACE_SUBMISSIONS
                        .load(std::sync::atomic::Ordering::Relaxed)
                        != 0
                    {
                        super::gpu_startup::SyncDeviceError::PostPresent(error.to_string())
                    } else {
                        let failed =
                            super::gpu_startup::AdapterIdentity::from_info(&adapter.get_info());
                        tracing::error!(
                            adapter = %failed.name,
                            %error,
                            "renderer device request failed before the first present"
                        );
                        super::gpu_startup::SyncDeviceError::PrePresent(error.to_string())
                    }
                })
            },
        ) {
            Ok((active, (device, queue), choice)) => {
                self.startup_adapter_choice = choice;
                Some((active, device, queue))
            }
            Err(failure) => {
                self.startup_adapter_choice = failure.choice;
                if failure.disposition == super::gpu_startup::StartupFailureDisposition::Exhausted {
                    self.startup_adapter_exhausted = true;
                }
                tracing::error!(
                    error = %failure.error,
                    "Failed to initialize wgpu render thread"
                );
                None
            }
        }
    }

    /// Share DEVICE with the renderer and watch it for a loss.
    fn adopt_device(&self, prepared: PreparedDevice) -> AdoptedDevice {
        let PreparedDevice {
            instance,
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

        AdoptedDevice {
            gpu: RenderGpuContext {
                instance,
                adapter,
                device,
                queue,
            },
            backend_profile,
        }
    }

    /// Build the renderer from PIPELINES, and give it back the media a lost
    /// one had.
    fn install_renderer(
        &mut self,
        gpu: RenderGpuContext,
        pipelines: neomacs_renderer_wgpu::RenderPipelineSet,
        extent: RendererExtent,
    ) {
        let format = pipelines.surface_format();
        let image_decoder = self.comms.image_decoder.take().unwrap_or_default();
        #[cfg(feature = "video")]
        let renderer = WgpuRenderer::with_pipelines_and_video_runtime_and_image_decoder(
            gpu.device.clone(),
            gpu.queue.clone(),
            pipelines,
            extent.width,
            extent.height,
            extent.scale_factor,
            self.video_gpu_generation,
            self.video_wake.clone(),
            image_decoder,
        );
        #[cfg(not(feature = "video"))]
        let renderer = WgpuRenderer::with_pipelines_and_image_decoder(
            gpu.device.clone(),
            gpu.queue.clone(),
            pipelines,
            extent.width,
            extent.height,
            extent.scale_factor,
            image_decoder,
        );

        tracing::info!(
            "wgpu initialized: {}x{}, format: {:?}",
            extent.width,
            extent.height,
            format
        );
        neomacs_display_protocol::startup_timeline::record(
            neomacs_display_protocol::startup_timeline::StartupMilestone::RendererReady,
        );

        self.gpu = Some(gpu);
        let mut renderer = renderer;
        if let Some(max_bytes) = super::state::media_budget_env_limit() {
            renderer.set_media_budget_limit(max_bytes);
        }
        self.renderer = Some(renderer);
        self.lost_surface_format = None;
        self.publish_image_cache_usage();
        #[cfg(feature = "video")]
        if !self.pending_video_recovery.is_empty() {
            if let Some(renderer) = self.renderer.as_mut() {
                renderer.restore_videos_after_device_loss(std::mem::take(
                    &mut self.pending_video_recovery,
                ));
            }
            self.flush_video_failures();
        }
    }

    /// What follows the renderer, with or without a window.
    fn install_renderer_services(
        &mut self,
        backend_profile: super::render_quality::RenderBackendProfile,
    ) {
        // From here the renderer has its GPU, and every window there is has its
        // surface. `process_commands()` runs next on this tick. Wake any
        // startup resize or cache waiters now.
        self.image_metadata.mark_renderer_ready();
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
                        #[cfg(target_os = "macos")]
                        if let Some(system) = self.webview_system.as_mut() {
                            system.set_key_policy(self.webview_key_policy);
                        }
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

    /// Install a device, the renderer assembled from PIPELINES, compiled
    /// for that device and the surface's format, and the primary window.
    pub(super) fn install_wgpu(
        &mut self,
        prepared: super::gpu_startup::PreparedGpu,
        pipelines: neomacs_renderer_wgpu::RenderPipelineSet,
    ) {
        let super::gpu_startup::PreparedGpu {
            window,
            instance,
            surface,
            adapter,
            device,
            queue,
        } = prepared;
        let AdoptedDevice {
            gpu,
            backend_profile,
        } = self.adopt_device(PreparedDevice {
            instance,
            adapter,
            device,
            queue,
        });
        let device = gpu.device.clone();
        let surface_backend = gpu.adapter.get_info().backend;

        let phys = window.surface_size();
        let raw_scale_factor =
            super::surface_resize::observe_live_window_scale(window.as_ref()).raw_scale;
        let effective_scale = super::state::effective_window_scale_factor(raw_scale_factor);

        let caps = surface.get_capabilities(&gpu.adapter);
        let format = pipelines.surface_format();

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
        // SAFETY: this surface and device share the renderer instance; configure follows immediately.
        unsafe {
            neomacs_renderer_wgpu::native_presentation::prepare_surface(&device, &surface);
        }
        surface.configure(&device, &config);

        self.install_renderer(
            gpu,
            pipelines,
            RendererExtent {
                width: pending_width,
                height: pending_height,
                scale_factor: pending_scale_factor as f32,
            },
        );

        self.frame_windows
            .populate_primary_native(GuiFrameNativeWindowState {
                window_chrome: self
                    .pending_primary_window_chrome
                    .take()
                    .unwrap_or_default(),
                content_insets: Default::default(),
                // `populate_primary_native` preserves the existing guard across
                // GPU recovery when reusing the same HWND, or applies a fresh
                // guard for a newly realized window.
                #[cfg(target_os = "windows")]
                windows_taskbar_identity: None,
                window,
                surface,
                surface_generation: super::frame_windows::next_surface_generation(),
                surface_backend,
                surface_config: config,
                surface_config_sync: super::frame_windows::SurfaceConfigSync::Configured,
                width: pending_width,
                height: pending_height,
                scale_factor: pending_scale_factor,
                chrome: {
                    let primary = self.frame_windows.primary_window().unwrap();
                    primary.lifecycle.chrome().clone()
                },
                last_reported_outer_position: None,
                pending_outer_position_targets:
                    super::frame_windows::PendingOuterPositionTargets::default(),
                last_reported_fullscreen: None,
                last_reported_frame_insets: None,
                last_swapchain_background: None,
                resize_tracker: super::frame_windows::NativeResizeTracker::default(),
                move_gate: super::frame_windows::ProgrammaticMoveGate::host_default(),
                #[cfg(target_os = "macos")]
                macos_tool_bar: None,
                #[cfg(target_os = "macos")]
                placement_before_tool_bar: None,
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
            // GNU `xg_frame_resized` publishes a configured size that differs
            // from the size Emacs assumes (`src/gtkutil.c` 1144-1171; PGTK
            // `size_allocate`, `src/pgtkterm.c` 5118-5131). A queued primary
            // resize is that pending request: publishing the size Emacs already
            // assumes would retire it early. After `requested_content_size` is
            // consumed, a later ready (device-loss `init_wgpu`) keeps the old
            // suppression whenever a resize is still queued.
            let emacs_frame_id = state.render.emacs_frame_id;
            let queued = if self.startup_commands.iter().any(|command| {
                matches!(
                    command,
                    RenderCommand::Window(WindowCommand::ResizeWindow { frame, .. })
                        if *frame == FrameRef::Primary
                            || (emacs_frame_id != 0 && frame.raw_id() == emacs_frame_id)
                )
            }) {
                QueuedPrimaryResize::Queued
            } else {
                QueuedPrimaryResize::Absent
            };
            let (width, height) = native.content_size();
            let (width, height) =
                super::state::emacs_pixels_from_window_size(width, height, native.scale_factor);
            // Consumed here. A later re-creation records its own size; a ready
            // with `None` is the device-loss path.
            match startup::ready_size_publication(
                self.requested_content_size.take(),
                queued,
                (width, height),
            ) {
                ReadySizePublication::Publish => {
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
                }
                ReadySizePublication::SupersededByQueuedResize => {
                    native.seed_published_content_size(emacs_frame_id);
                }
            }
            native.observe_and_publish_initial_outer_position(&self.comms, emacs_frame_id);
            native.seed_or_publish_initial_fullscreen(&self.comms, emacs_frame_id);
            native.observe_and_publish_frame_insets(&self.comms, emacs_frame_id);
        }
        self.frame_windows
            .primary_window_mut()
            .unwrap()
            .render
            .populate_glyph_atlas(&device, pending_scale_factor);
        self.install_renderer_services(backend_profile);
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
        if let Some((gpu, renderer)) = self.gpu.as_ref().zip(self.renderer.as_ref()) {
            self.lost_surface_format = Some(LostSurfaceFormat {
                backend: gpu.adapter.get_info().backend,
                format: renderer.surface_format(),
            });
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

        let primary_window = self
            .frame_windows
            .primary_window()
            .and_then(|window_state| window_state.window())
            .cloned();

        // New instance/adapter/device/queue + primary surface + renderer;
        // also re-registers the device-lost callback and repopulates the
        // primary glyph atlas (cleared above). populate_primary_native is
        // replace-safe: it re-keys the same winit window id and preserves
        // the Active lifecycle's IME/mouse state. The primary frame can be
        // without a window, hidden or deleted: then the other windows and the
        // next one need the device no less.
        self.startup_adapter_exhausted = false;
        match primary_window {
            Some(window) => self.init_wgpu(event_loop, window),
            None => {
                let refused = self.recovery_window.take();
                let probe = self.frame_windows.any_native_window().or(refused);
                self.init_wgpu_without_primary(event_loop, probe);
            }
        }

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
        if let Some((gpu, renderer)) = self.gpu.as_ref().zip(self.renderer.as_ref()) {
            self.frame_windows.recreate_secondary_native_surfaces(
                &gpu.instance,
                &gpu.device,
                &gpu.adapter,
                renderer.surface_format(),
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

fn build_render_event_loop_impl(
    allow_any_thread: bool,
    explicit_display: Option<&crate::display_identity::ExplicitDisplayRequest>,
) -> Result<EventLoop, String> {
    #[cfg(target_os = "linux")]
    {
        use crate::display_identity::{
            LinuxDisplayBackend, LinuxDisplayEnv, plan_linux_event_loop,
            resolve_linux_event_loop_backend,
        };

        let env = LinuxDisplayEnv::capture();
        let plan = plan_linux_event_loop(explicit_display, &env);
        let resolved = resolve_linux_event_loop_backend(
            &plan,
            &env,
            || probe_wayland_connection(&env),
            validate_x11_display_before_winit,
        )?;

        if let Some(wayland_err) = resolved.fallback_from_wayland.as_deref() {
            let x11_display = env.x11_display.as_deref().unwrap_or("<unknown>");
            // Single fallback notice on stderr (mirroring GNU dispnew.c:7258).
            eprintln!(
                "neomacs: Wayland display unavailable ({wayland_err}); falling back to X11 display {x11_display}"
            );
        }

        tracing::info!(
            "Building winit event loop (allow_any_thread={} backend={:?} explicit={})",
            allow_any_thread,
            resolved.backend,
            explicit_display.is_some(),
        );
        let mut builder = EventLoop::builder();
        match resolved.backend {
            LinuxDisplayBackend::Wayland => {
                EventLoopBuilderExtWayland::with_wayland(&mut builder);
                if allow_any_thread {
                    EventLoopBuilderExtWayland::with_any_thread(&mut builder, true);
                }
            }
            LinuxDisplayBackend::X11 => {
                EventLoopBuilderExtX11::with_x11(&mut builder);
                if allow_any_thread {
                    EventLoopBuilderExtX11::with_any_thread(&mut builder, true);
                }
            }
        }
        let event_loop = builder
            .build()
            .map_err(|err| format!("Failed to create {:?} event loop: {err}", resolved.backend))?;
        tracing::info!("Built winit event loop (backend={:?})", resolved.backend);
        Ok(event_loop)
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = (allow_any_thread, explicit_display);
        EventLoop::builder()
            .build()
            .map_err(|err| format!("Failed to create event loop: {err}"))
    }
}

#[cfg(target_os = "linux")]
fn probe_wayland_connection(env: &crate::display_identity::LinuxDisplayEnv) -> Result<(), String> {
    if let Some(socket) = env.wayland_socket.as_deref() {
        // Never call `Connection::connect_to_env()` when WAYLAND_SOCKET is set:
        // wayland-client takes ownership of and unsets WAYLAND_SOCKET.
        return if crate::display_identity::is_valid_wayland_socket_fd(socket) {
            Ok(())
        } else {
            Err(format!(
                "invalid WAYLAND_SOCKET '{socket}'; expected an open socket descriptor"
            ))
        };
    }

    let display_label = env
        .wayland_display
        .as_deref()
        .unwrap_or("<unset>")
        .to_owned();
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::Builder::new()
        .name("wayland-display-probe".to_string())
        .spawn(move || {
            let result = probe_wayland_named_socket();
            let _ = tx.send(result);
        })
        .map_err(|err| format!("Failed to spawn Wayland display probe thread: {err}"))?;

    // 1 s matches `validate_x11_display_before_winit`: far above local Wayland
    // Unix-socket registry roundtrips (~1 ms) while bounding stalls on hung
    // compositors.
    match rx.recv_timeout(std::time::Duration::from_secs(1)) {
        Ok(result) => {
            let _ = handle.join();
            result
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "Wayland display {display_label} did not respond within 1s (slow or unresponsive compositor)"
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(format!(
            "Wayland display probe for {display_label} exited without a result"
        )),
    }
}

#[cfg(target_os = "linux")]
fn probe_wayland_named_socket() -> Result<(), String> {
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::wl_registry;
    use wayland_client::{Connection, Dispatch, QueueHandle};

    struct ProbeState;
    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for ProbeState {
        fn event(
            _state: &mut Self,
            _proxy: &wl_registry::WlRegistry,
            _event: wl_registry::Event,
            _data: &GlobalListContents,
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
        }
    }

    let conn = Connection::connect_to_env()
        .map_err(|err| format!("Wayland connect_to_env failed: {err}"))?;
    let _ = registry_queue_init::<ProbeState>(&conn)
        .map_err(|err| format!("Wayland registry roundtrip failed: {err}"))?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn validate_x11_display_before_winit(display: &str) -> Result<(), String> {
    if display.is_empty() {
        return Ok(());
    }

    let display_for_error = display.to_owned();
    let display_for_probe = display.to_owned();
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("x11-display-probe".to_string())
        .spawn(move || {
            let result = x11_display_responds(&display_for_probe);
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
fn x11_display_responds(display_name: &str) -> bool {
    let Ok(xlib) = xlib::Xlib::open() else {
        return false;
    };
    let Ok(c_display) = std::ffi::CString::new(display_name) else {
        return false;
    };
    let display = unsafe { (xlib.XOpenDisplay)(c_display.as_ptr()) };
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
    build_render_event_loop_impl(false, None).map(super::RenderEventLoop)
}

/// Build a render event loop for the current OS thread with an optional
/// explicit CLI display request.
pub(crate) fn build_render_event_loop_with_display(
    explicit_display: Option<&crate::display_identity::ExplicitDisplayRequest>,
) -> Result<super::RenderEventLoop, String> {
    build_render_event_loop_impl(false, explicit_display).map(super::RenderEventLoop)
}

/// Build a render event loop for a thread that is not the process main thread.
pub(crate) fn build_render_event_loop_any_thread() -> Result<super::RenderEventLoop, String> {
    build_render_event_loop_impl(true, None).map(super::RenderEventLoop)
}

/// Build a render event loop for a non-main thread with an optional explicit
/// display target.
pub(crate) fn build_render_event_loop_any_thread_with_display(
    explicit_display: Option<&crate::display_identity::ExplicitDisplayRequest>,
) -> Result<super::RenderEventLoop, String> {
    build_render_event_loop_impl(true, explicit_display).map(super::RenderEventLoop)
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
                override_redirect: false,
                window_identity: crate::window_identity::WindowIdentity::default(),
                title: None,
                position: None,
                geometry_hints: None,
                appearance: neomacs_display_protocol::NativeWindowAppearance::System,
                transparent_titlebar: None,
                background: None,
            },
            evaluator: None,
        },
        title,
        image_metadata,
        shared_monitors,
        poll_when_idle,
        #[cfg(feature = "neo-term")]
        shared_terminals,
        None,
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
    startup_execution_speed: Option<crate::startup_execution_speed::StartupExecutionSpeed>,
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
    #[cfg(target_os = "macos")]
    super::macos_quit_redirect::install_delegate(&comms.input_tx, event_loop.create_proxy());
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
            app.startup_execution_speed = startup_execution_speed;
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

    // Notify Emacs that the graphical display connection has closed (render
    // loop exited, e.g. Wayland connection reset / ExitFailure(1)). This is
    // distinct from a window-manager close request (`WindowClose`): Emacs
    // retires only this display's graphical frames and terminal with `noelisp`
    // rather than dispatching `handle-delete-frame` onto another terminal.
    tracing::info!("Render thread exiting, sending DisplayDisconnected to Emacs");
    let _ = exit_input.send(InputEvent::DisplayDisconnected);

    result
}

/// Opaque terminal registry shared between the GUI display host and the render
/// loop.
///
/// Always a distinct `Clone` (non-`Copy`) type whether or not `neo-term` is
/// enabled, so callers cannot pass arbitrary unit values and host/render-loop
/// cloning works identically across feature configurations.
#[derive(Clone)]
pub struct RenderLoopTerminals {
    #[cfg(feature = "neo-term")]
    inner: crate::terminal::SharedTerminals,
}

impl RenderLoopTerminals {
    /// Create a fresh terminal registry to share between the evaluator host
    /// and the render loop.
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "neo-term")]
            inner: crate::terminal::new_shared_terminals(),
        }
    }

    /// Extract the underlying [`SharedTerminals`](crate::terminal::SharedTerminals)
    /// handle when `neo-term` is enabled.
    #[cfg(feature = "neo-term")]
    pub fn into_shared(self) -> crate::terminal::SharedTerminals {
        self.inner
    }
}

impl Default for RenderLoopTerminals {
    fn default() -> Self {
        Self::new()
    }
}

/// Run the render loop on the current OS thread. Product GUI startup and late
/// daemon GUI hosting both use this path; the caller supplies
/// `shared_terminals` from the same connection state handed to the evaluator so
/// host and renderer cannot diverge onto separate terminal registries.
pub fn run_render_loop_current_thread(
    event_loop: super::RenderEventLoop,
    comms: RenderComms,
    initial: InitialWindowReceiver,
    title: String,
    image_metadata: SharedImageRenderState,
    shared_monitors: SharedMonitorInfo,
    shared_terminals: RenderLoopTerminals,
    startup_execution_speed: Option<crate::startup_execution_speed::StartupExecutionSpeed>,
) -> Result<super::RenderLoopExit, RenderLoopError> {
    #[cfg(not(feature = "neo-term"))]
    let _ = shared_terminals;
    run_render_loop_with_startup(
        event_loop.0,
        comms,
        InitialWindow::Waiting(initial),
        title,
        image_metadata,
        shared_monitors,
        false,
        #[cfg(feature = "neo-term")]
        shared_terminals.into_shared(),
        startup_execution_speed,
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
