//! Driver discovery and device acquisition without worker-owned native surfaces.

use crossbeam_channel::{Receiver, Sender, TryRecvError};
use neomacs_display_protocol::frame_time::EventTime;
use neomacs_renderer_wgpu::{CompileUrgency, GpuRequest, RenderPipelineSet};
use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use std::{collections::VecDeque, sync::Arc, time::Duration};
use winit::{
    event::WindowEvent,
    event_loop::EventLoopProxy,
    window::{Window, WindowId},
};

type Reply<T, E> = Receiver<Result<T, E>>;

use super::vulkan_drivers::AttemptDrivers;

use super::gpu_prelude::{
    DetachableReply, DeviceAdoption, DeviceGrant, FormatBuild, GpuPrelude, PipelineBuild,
    PipelinePlan, PreludeStage, SpeculativeDevice, adopt_speculative, predicted_surface_format,
};

struct WorkerReply<T, E> {
    sender: Option<Sender<Result<T, E>>>,
    proxy: EventLoopProxy,
}

impl<T, E> Drop for WorkerReply<T, E> {
    fn drop(&mut self) {
        // Panic/disconnection must become visible before the native-loop wake.
        drop(self.sender.take());
        self.proxy.wake_up();
    }
}

pub(super) fn spawn<T, E>(
    name: &str,
    proxy: EventLoopProxy,
    work: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> Result<Reply<T, E>, GpuStartupKind>
where
    T: Send + 'static,
    E: Send + 'static,
{
    let (sender, receiver) = crossbeam_channel::bounded(1);
    let reply = WorkerReply {
        sender: Some(sender),
        proxy,
    };
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let result = work();
            let _ = reply.sender.as_ref().unwrap().send(result);
            drop(reply);
        })
        .map_err(|error| GpuStartupKind::WorkerSpawnFailed {
            name: name.to_string(),
            detail: error.to_string(),
        })?;
    Ok(receiver)
}

/// A device the renderer can be built on. It needs no window.
pub(super) struct PreparedDevice {
    pub(super) instance: wgpu::Instance,
    pub(super) adapter: wgpu::Adapter,
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
}

pub(super) struct PreparedGpu {
    pub(super) window: Arc<dyn Window>,
    pub(super) instance: wgpu::Instance,
    pub(super) surface: wgpu::Surface<'static>,
    pub(super) adapter: wgpu::Adapter,
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
}

/// Only replayable input may outlive the native dispatch callback. In
/// particular, lifecycle and surface-size-writer events stay synchronous.
struct PendingNativeInput(WindowEvent);

impl TryFrom<WindowEvent> for PendingNativeInput {
    type Error = WindowEvent;

    fn try_from(event: WindowEvent) -> Result<Self, Self::Error> {
        match event {
            event @ (WindowEvent::KeyboardInput { .. }
            | WindowEvent::ModifiersChanged(_)
            | WindowEvent::Focused(_)
            | WindowEvent::Ime(_)
            | WindowEvent::PointerEntered { .. }
            | WindowEvent::PointerMoved { .. }
            | WindowEvent::PointerLeft { .. }
            | WindowEvent::PointerButton { .. }
            | WindowEvent::MouseWheel { .. }
            | WindowEvent::PinchGesture { .. }
            | WindowEvent::Occluded(_)) => Ok(Self(event)),
            other => Err(other),
        }
    }
}

/// Input belongs to one native window creation attempt. Moving this owner
/// through GPU acquisition and native owner installation preserves event order.
pub(super) struct StartupInputReplay {
    window_id: WindowId,
    events: VecDeque<PendingNativeInput>,
}

impl StartupInputReplay {
    fn new(window_id: WindowId) -> Self {
        Self {
            window_id,
            events: VecDeque::new(),
        }
    }

    pub(super) fn window_id(&self) -> WindowId {
        self.window_id
    }

    pub(super) fn defer_input(&mut self, event: WindowEvent) -> Result<(), WindowEvent> {
        self.events.push_back(PendingNativeInput::try_from(event)?);
        Ok(())
    }

    pub(super) fn pop_front(&mut self) -> Option<WindowEvent> {
        self.events.pop_front().map(|input| input.0)
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}

pub(super) struct PendingGpuAttempt {
    stage: AttemptStage,
    input: StartupInputReplay,
}

/// Where one window's GPU startup is.
enum AttemptStage {
    /// Opening a backend and requesting a device, with adapter fallback.
    Acquiring(PendingGpu),
    /// The device is acquired and the renderer's pipelines compile for it on
    /// a worker, so the render thread keeps serving its event loop and the
    /// commands that need no GPU.
    Compiling {
        gpu: PreparedGpu,
        choice: StartupAdapterChoice,
        pipelines: Reply<RenderPipelineSet, std::convert::Infallible>,
    },
}

/// The surface format a renderer for CAPS targets; see
/// [`preferred_surface_format`].
pub(super) fn surface_format(caps: &wgpu::SurfaceCapabilities) -> wgpu::TextureFormat {
    preferred_surface_format(&caps.formats)
}

/// The format a renderer picks from a surface's FORMATS, in the surface's
/// preference order: the first sRGB format, else the preferred one.
pub(super) fn preferred_surface_format(formats: &[wgpu::TextureFormat]) -> wgpu::TextureFormat {
    formats
        .iter()
        .copied()
        .find(|format| format.has_srgb_suffix())
        .unwrap_or(formats[0])
}

/// The renderer's pipelines for GPU's device and surface: the build
/// `early` started on that device before the window existed, when it targets
/// this surface's format, else a compile on a worker now.
fn start_pipelines(
    gpu: &PreparedGpu,
    early: Option<PipelineBuild>,
    proxy: &EventLoopProxy,
) -> Result<Reply<RenderPipelineSet, std::convert::Infallible>, GpuStartupKind> {
    let format = surface_format(&gpu.surface.get_capabilities(&gpu.adapter));
    match early.map(|build| build.for_format(format)) {
        Some(Ok(reply)) => {
            tracing::debug!(
                ?format,
                "using the pipelines built before the window existed"
            );
            return Ok(reply);
        }
        Some(Err(predicted)) => tracing::info!(
            ?predicted,
            actual = ?format,
            "rebuilding the renderer's pipelines: the surface's format is not the predicted one"
        ),
        None => {}
    }
    spawn_pipeline_compile(
        gpu.device.clone(),
        format,
        CompileUrgency::Blocking,
        proxy.clone(),
    )
}

/// Compile the renderer's pipelines for DEVICE and FORMAT on a worker.
fn spawn_pipeline_compile(
    device: wgpu::Device,
    format: wgpu::TextureFormat,
    urgency: CompileUrgency,
    proxy: EventLoopProxy,
) -> Result<Reply<RenderPipelineSet, std::convert::Infallible>, GpuStartupKind> {
    spawn("gpu-pipelines", proxy, move || {
        Ok(compile_pipeline_set(&device, format, urgency))
    })
}

/// Compile the renderer's pipeline set on DEVICE, keeping its compiled
/// shaders in the shader blob cache where the backend needs one (DX12).
pub(super) fn compile_pipeline_set(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    urgency: CompileUrgency,
) -> RenderPipelineSet {
    let started = std::time::Instant::now();
    let cache = neomacs_renderer_wgpu::shader_blob_cache::attach(device);
    let set = RenderPipelineSet::compile_with(device, format, urgency);
    let elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    match &cache {
        neomacs_renderer_wgpu::shader_blob_cache::Attach::Attached(blobs) => tracing::debug!(
            ?urgency,
            elapsed_us,
            dir = %blobs.dir().display(),
            stats = ?blobs.stats(),
            "pipeline set compiled with the shader blob cache"
        ),
        neomacs_renderer_wgpu::shader_blob_cache::Attach::NotDx12
        | neomacs_renderer_wgpu::shader_blob_cache::Attach::Disabled
        | neomacs_renderer_wgpu::shader_blob_cache::Attach::NoLocation
        | neomacs_renderer_wgpu::shader_blob_cache::Attach::AlreadyAttached => {
            tracing::debug!(?urgency, elapsed_us, "pipeline set compiled")
        }
    }
    set
}

/// A backend the startup plan actually opened. The list is the probes that
/// ran, not a constant catalogue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbedLoader {
    /// Linux GL. wgpu-hal opens `libEGL.so.1` and resolves entry points with
    /// `eglGetProcAddress`. It does not dlopen `libGLESv2.so.2`.
    Egl,
    Vulkan,
    Dx12,
    Metal,
    /// GL on a platform that does not use the Linux EGL sonames.
    Gl,
    WebGpu,
}

/// Which worker stopped without a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupWorkerPhase {
    Adapter,
    Device,
    Sync,
}

/// Why GPU startup stopped. The user-facing sentence is rendered from the
/// variant. Downstream code does not match on wgpu's or our own error text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuStartupKind {
    /// No `wgpu-hal` backend initialized. `tried` is what this plan probed.
    NoBackendLoaded {
        os: StartupOs,
        tried: Vec<ProbedLoader>,
        detail: String,
    },
    /// Every staged backend probe panicked. The driver was present.
    ProbesPanicked {
        os: StartupOs,
        tried: Vec<ProbedLoader>,
        panics: String,
    },
    /// `create_surface` failed after a HAL backend had initialized.
    SurfaceCreateFailed { detail: String },
    /// The plan enumerated adapters and none can use the native surface.
    NoAdapterSupportsSurface,
    /// A worker thread disconnected before sending a result.
    WorkerExited { phase: StartupWorkerPhase },
    /// The pipeline compile worker disconnected before sending its set: a
    /// pipeline failed wgpu validation and panicked the worker.
    PipelineWorkerExited,
    /// A device request finished but the machine had no active stage.
    NoActiveStage { phase: StartupWorkerPhase },
    /// The OS refused to spawn a startup worker.
    WorkerSpawnFailed { name: String, detail: String },
    /// `request_device` failed. `detail` is the renderer error.
    DeviceRequestFailed { detail: String },
    /// A frame had already been presented, then the device failed.
    PostPresentFailed { detail: String },
    /// The chosen plan slot was empty. That is an internal invariant break.
    EmptyInstanceSlot,
    /// The native window could not be created.
    WindowCreateFailed { detail: String },
}

impl GpuStartupKind {
    #[cfg(test)]
    pub(super) fn user_message(&self) -> String {
        self.to_string()
    }
}

impl std::fmt::Display for GpuStartupKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoBackendLoaded { os, tried, detail } => {
                formatter.write_str(&render_no_backend(*os, tried, detail))
            }
            Self::ProbesPanicked { os, tried, panics } => {
                formatter.write_str(&render_probes_panicked(*os, tried, panics))
            }
            Self::SurfaceCreateFailed { detail }
            | Self::DeviceRequestFailed { detail }
            | Self::PostPresentFailed { detail }
            | Self::WindowCreateFailed { detail } => formatter.write_str(detail),
            Self::NoAdapterSupportsSurface => {
                formatter.write_str("no GPU adapter supports the native surface")
            }
            Self::PipelineWorkerExited => {
                formatter.write_str("GPU pipeline compile worker exited without a result")
            }
            Self::WorkerExited { phase } => formatter.write_str(match phase {
                StartupWorkerPhase::Adapter => "GPU adapter worker exited without a result",
                StartupWorkerPhase::Device => "GPU device worker exited without a result",
                StartupWorkerPhase::Sync => "GPU sync worker exited without a result",
            }),
            Self::NoActiveStage { phase } => formatter.write_str(match phase {
                StartupWorkerPhase::Adapter => {
                    "GPU adapter worker completed without an active stage"
                }
                StartupWorkerPhase::Device => "GPU device worker completed without an active stage",
                StartupWorkerPhase::Sync => "sync device request completed without an active stage",
            }),
            Self::WorkerSpawnFailed { name, detail } => {
                write!(formatter, "failed to spawn {name}: {detail}")
            }
            Self::EmptyInstanceSlot => {
                formatter.write_str("chosen startup GPU instance slot was unexpectedly empty")
            }
        }
    }
}

fn loader_label(os: StartupOs, loader: ProbedLoader) -> &'static str {
    match (os, loader) {
        (StartupOs::Other, ProbedLoader::Egl) => "libEGL.so.1",
        (StartupOs::Other, ProbedLoader::Vulkan) => "libvulkan.so.1",
        (_, ProbedLoader::Vulkan) => "Vulkan",
        (_, ProbedLoader::Egl | ProbedLoader::Gl) => "OpenGL",
        (_, ProbedLoader::Dx12) => "DX12",
        (_, ProbedLoader::Metal) => "Metal",
        (_, ProbedLoader::WebGpu) => "WebGPU",
    }
}

fn tried_names(os: StartupOs, tried: &[ProbedLoader]) -> String {
    if tried.is_empty() {
        return "no backend".to_string();
    }
    tried
        .iter()
        .copied()
        .map(|loader| loader_label(os, loader))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Linux missing-loader sentence. Debian package names appear only here.
fn render_no_backend(os: StartupOs, tried: &[ProbedLoader], detail: &str) -> String {
    let names = tried_names(os, tried);
    match os {
        StartupOs::Other => format!(
            "no GPU backend loaded. Tried {names}. \
             Install one loader (libegl1 | libvulkan1) and a software driver \
             (libgl1-mesa-dri or mesa-vulkan-drivers). \
             A terminal session works without them: neomacs -nw. ({detail})"
        ),
        StartupOs::Windows | StartupOs::MacOs => {
            format!("no GPU backend loaded. Tried {names}. ({detail})")
        }
    }
}

/// A probe panic means the driver loaded and then failed. No loader advice.
fn render_probes_panicked(os: StartupOs, tried: &[ProbedLoader], panics: &str) -> String {
    let names = tried_names(os, tried);
    format!(
        "the GPU driver is present but broken. Every startup probe panicked. \
         Tried {names}. ({panics})"
    )
}

/// Map one plan attempt's backend bits to the loaders that attempt opens.
pub(super) fn loaders_for_backends(os: StartupOs, backends: wgpu::Backends) -> Vec<ProbedLoader> {
    let mut tried = Vec::new();
    let mut push = |loader: ProbedLoader| {
        if !tried.contains(&loader) {
            tried.push(loader);
        }
    };
    if backends.contains(wgpu::Backends::VULKAN) {
        push(ProbedLoader::Vulkan);
    }
    if backends.contains(wgpu::Backends::GL) {
        push(if os == StartupOs::Other {
            ProbedLoader::Egl
        } else {
            ProbedLoader::Gl
        });
    }
    if backends.contains(wgpu::Backends::DX12) {
        push(ProbedLoader::Dx12);
    }
    if backends.contains(wgpu::Backends::METAL) {
        push(ProbedLoader::Metal);
    }
    if backends.contains(wgpu::Backends::BROWSER_WEBGPU) {
        push(ProbedLoader::WebGpu);
    }
    tried
}

fn record_probed(into: &mut Vec<ProbedLoader>, more: &[ProbedLoader]) {
    for loader in more {
        if !into.contains(loader) {
            into.push(*loader);
        }
    }
}

/// Plan-level failure. `tried` is the probes that ran. The wording of the
/// detail is not what selects the variant.
pub(super) fn backend_plan_exhausted(
    os: StartupOs,
    tried: Vec<ProbedLoader>,
    panic_messages: &[String],
) -> GpuStartupKind {
    if panic_messages.is_empty() {
        GpuStartupKind::NoBackendLoaded {
            os,
            tried,
            detail: "no startup GPU backend attempt succeeded".to_string(),
        }
    } else {
        GpuStartupKind::ProbesPanicked {
            os,
            tried,
            panics: panic_messages.join("; "),
        }
    }
}

/// `create_surface` failed. A missing loader is "no HAL backend was
/// initialized", not a sentence in wgpu's `Display`. wgpu 30 keeps
/// `CreateSurfaceErrorKind` private, so the caller asks `Instance::as_hal`.
pub(super) fn classify_surface_failure(
    os: StartupOs,
    tried: Vec<ProbedLoader>,
    hal_backend_loaded: bool,
    detail: String,
) -> GpuStartupKind {
    if hal_backend_loaded {
        GpuStartupKind::SurfaceCreateFailed { detail }
    } else {
        GpuStartupKind::NoBackendLoaded { os, tried, detail }
    }
}

fn classify_create_surface_error(
    instance: &wgpu::Instance,
    tried: Vec<ProbedLoader>,
    error: wgpu::CreateSurfaceError,
) -> GpuStartupKind {
    classify_surface_failure(
        host_startup_os(),
        tried,
        hal_backend_loaded(instance),
        error.to_string(),
    )
}

/// True when this instance initialized a real HAL backend.
///
/// On non-Linux the check is skipped: Debian loader packages are Linux-only,
/// so a surface failure there stays [`GpuStartupKind::SurfaceCreateFailed`].
pub(super) fn hal_backend_loaded(instance: &wgpu::Instance) -> bool {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `Instance::as_hal` returns `Option<&A::Instance>`, a
        // borrowed reference, not an owned guard. The reference is used only
        // for `is_some`. It is not dereferenced, and the HAL instance is not
        // destroyed.
        unsafe {
            instance.as_hal::<wgpu_hal::api::Vulkan>().is_some()
                || instance.as_hal::<wgpu_hal::api::Gles>().is_some()
                || instance.as_hal::<wgpu_hal::api::Noop>().is_some()
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = instance;
        true
    }
}

#[derive(Debug, Clone)]
pub struct GpuStartupError {
    pub kind: GpuStartupKind,
    pub(super) choice: StartupAdapterChoice,
}

impl std::fmt::Display for GpuStartupError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.kind, formatter)
    }
}

impl std::error::Error for GpuStartupError {}

fn startup_err(choice: StartupAdapterChoice, kind: GpuStartupKind) -> GpuStartupError {
    GpuStartupError { kind, choice }
}

pub(super) enum GpuAttemptPoll {
    Pending(PendingGpuAttempt),
    Ready {
        gpu: PreparedGpu,
        pipelines: RenderPipelineSet,
        input: StartupInputReplay,
        choice: StartupAdapterChoice,
    },
}

impl PendingGpuAttempt {
    pub(super) fn start(
        window: Arc<dyn Window>,
        source: GpuStartupSource,
        proxy: EventLoopProxy,
        started: EventTime,
    ) -> Result<Self, GpuStartupKind> {
        let input = StartupInputReplay::new(window.id());
        Ok(Self {
            stage: AttemptStage::Acquiring(PendingGpu::start(window, source, proxy, started)?),
            input,
        })
    }

    pub(super) fn window_id(&self) -> WindowId {
        self.input.window_id()
    }

    pub(super) fn window(&self) -> &dyn Window {
        match &self.stage {
            AttemptStage::Acquiring(gpu) => gpu.window(),
            AttemptStage::Compiling { gpu, .. } => gpu.window.as_ref(),
        }
    }

    pub(super) fn retain_input(&mut self, event: WindowEvent) {
        // Other events have synchronous pending-startup policies at the caller.
        let _ = self.input.defer_input(event);
    }

    pub(super) fn poll(
        self,
        proxy: &EventLoopProxy,
        now: EventTime,
    ) -> Result<GpuAttemptPoll, GpuStartupError> {
        let Self { stage, input } = self;
        let stage = match stage {
            AttemptStage::Acquiring(gpu) => match gpu.poll(proxy, now)? {
                GpuPoll::Pending(gpu) => AttemptStage::Acquiring(gpu),
                GpuPoll::Ready {
                    gpu,
                    choice,
                    pipelines,
                } => match start_pipelines(&gpu, pipelines, proxy) {
                    Ok(pipelines) => AttemptStage::Compiling {
                        gpu,
                        choice,
                        pipelines,
                    },
                    Err(kind) => return Err(startup_err(choice, kind)),
                },
            },
            AttemptStage::Compiling {
                gpu,
                choice,
                pipelines,
            } => match pipelines.try_recv() {
                Ok(Ok(pipelines)) => {
                    return Ok(GpuAttemptPoll::Ready {
                        gpu,
                        pipelines,
                        input,
                        choice,
                    });
                }
                Ok(Err(never)) => match never {},
                Err(TryRecvError::Empty) => AttemptStage::Compiling {
                    gpu,
                    choice,
                    pipelines,
                },
                Err(TryRecvError::Disconnected) => {
                    return Err(startup_err(choice, GpuStartupKind::PipelineWorkerExited));
                }
            },
        };
        Ok(GpuAttemptPoll::Pending(Self { stage, input }))
    }

    pub(super) fn watch_deadline(&self) -> Option<EventTime> {
        match &self.stage {
            AttemptStage::Acquiring(gpu) => gpu.watch_deadline(),
            // Compiling has no driver-enumeration hang to warn about.
            AttemptStage::Compiling { .. } => None,
        }
    }

    pub(super) fn adapter_choice(&self) -> &StartupAdapterChoice {
        match &self.stage {
            AttemptStage::Acquiring(gpu) => gpu.adapter_choice(),
            AttemptStage::Compiling { choice, .. } => choice,
        }
    }
}

/// Where a window's startup attempt gets its first backend stage.
pub(super) enum GpuStartupSource {
    /// Opened (or still opening) before the window existed.
    Prelude(GpuPrelude),
    /// Open it now for this window.
    Cold(Box<wgpu::InstanceDescriptor>),
}

/// The reply carrying the attempt's next opened backend stage.
pub(super) enum StageReply {
    Cold(Reply<OpenedStartupStage, GpuStartupKind>),
    /// The prelude's first stage, with the device it speculated.
    Prelude(DetachableReply<PreludeStage, GpuStartupKind>),
}

/// An opened stage and, for the prelude's, the device it speculated.
type StageAnswer = Result<(OpenedStartupStage, Option<SpeculativeDevice>), GpuStartupKind>;

impl StageReply {
    /// The opened stage, or this reply back with why there is none yet.
    fn try_recv(self) -> Result<StageAnswer, (Self, TryRecvError)> {
        match self {
            Self::Cold(reply) => match reply.try_recv() {
                Ok(answer) => Ok(answer.map(|opened| (opened, None))),
                Err(error) => Err((Self::Cold(reply), error)),
            },
            Self::Prelude(reply) => match reply.try_recv() {
                Ok(answer) => Ok(answer.map(|stage| (stage.opened, stage.speculative))),
                Err((reply, error)) => Err((Self::Prelude(reply), error)),
            },
        }
    }
}

pub(super) enum PendingGpu {
    SurfaceSize {
        prepared: PreparedGpu,
        choice: StartupAdapterChoice,
        /// Building on `prepared`'s device since before the window existed.
        pipelines: Option<PipelineBuild>,
    },
    Adapters {
        window: Arc<dyn Window>,
        machine: StagedFallbackMachine<WgpuStageOps>,
        reply: StageReply,
        /// One 10s budget from [`PendingGpu::start`], shared with the device phase.
        watch_started: EventTime,
        watch_warned: bool,
    },
    Device {
        window: Arc<dyn Window>,
        machine: StagedFallbackMachine<WgpuStageOps>,
        reply: Reply<DeviceGrant, String>,
        watch_started: EventTime,
        watch_warned: bool,
        /// The device-phase line already named this adapter. Enumeration may
        /// have spent the 10s warning before this becomes true.
        device_named: bool,
    },
}

pub(super) enum GpuPoll {
    Pending(PendingGpu),
    Ready {
        gpu: PreparedGpu,
        choice: StartupAdapterChoice,
        /// Building on `gpu`'s device since before the window existed.
        pipelines: Option<PipelineBuild>,
    },
}

impl PendingGpu {
    /// The 10s watch runs from when the stage started opening: the
    /// prelude's start, or `started` for a cold attempt.
    pub(super) fn start(
        window: Arc<dyn Window>,
        source: GpuStartupSource,
        proxy: EventLoopProxy,
        started: EventTime,
    ) -> Result<Self, GpuStartupKind> {
        let machine = StagedFallbackMachine::new(StartupAdapterChoice::Ranked);
        let (reply, watch_started) = match source {
            GpuStartupSource::Prelude(prelude) => {
                (StageReply::Prelude(prelude.stage), prelude.started)
            }
            GpuStartupSource::Cold(descriptor) => {
                let stages = PendingBackendStages::from_descriptor(*descriptor);
                let worker_choice = machine.choice().clone();
                let reply = spawn("gpu-adapters", proxy, move || {
                    stages.open_next(&worker_choice)
                })?;
                (StageReply::Cold(reply), started)
            }
        };
        Ok(Self::Adapters {
            window,
            machine,
            reply,
            watch_started,
            watch_warned: false,
        })
    }

    pub(super) fn adapter_choice(&self) -> &StartupAdapterChoice {
        match self {
            Self::SurfaceSize { choice, .. } => choice,
            Self::Adapters { machine, .. } | Self::Device { machine, .. } => machine.choice(),
        }
    }

    /// `Some(start + 10s)` until the one startup warning has been sent.
    pub(super) fn watch_deadline(&self) -> Option<EventTime> {
        let (started, warned) = match self {
            Self::SurfaceSize { .. } => return None,
            Self::Adapters {
                watch_started,
                watch_warned,
                ..
            }
            | Self::Device {
                watch_started,
                watch_warned,
                ..
            } => (*watch_started, *watch_warned),
        };
        watch_deadline_for(started, warned)
    }

    pub(super) fn window(&self) -> &dyn Window {
        match self {
            Self::SurfaceSize { prepared, .. } => prepared.window.as_ref(),
            Self::Adapters { window, .. } | Self::Device { window, .. } => window.as_ref(),
        }
    }

    pub(super) fn poll(
        self,
        proxy: &EventLoopProxy,
        now: EventTime,
    ) -> Result<GpuPoll, GpuStartupError> {
        match self {
            Self::SurfaceSize {
                prepared,
                choice,
                pipelines,
            } => Ok(Self::when_sized(prepared, choice, pipelines)),
            Self::Adapters {
                reply,
                window,
                mut machine,
                watch_started,
                watch_warned,
            } => {
                let result = match reply.try_recv() {
                    Ok(result) => result,
                    Err((reply, TryRecvError::Empty)) => {
                        let step = drive_startup_watch(
                            watch_started,
                            watch_warned,
                            now,
                            StartupWorkerPoll::Empty,
                            &StartupWatchPhase::Enumeration,
                        );
                        warn_if_startup_still_running(&step);
                        return Ok(GpuPoll::Pending(Self::Adapters {
                            window,
                            machine,
                            reply,
                            watch_started,
                            watch_warned: step.warned,
                        }));
                    }
                    Err((_, TryRecvError::Disconnected)) => {
                        return Err(startup_err(
                            machine.into_choice(),
                            GpuStartupKind::WorkerExited {
                                phase: StartupWorkerPhase::Adapter,
                            },
                        ));
                    }
                };
                let (result, speculative) = match result {
                    Ok((opened, speculative)) => (Ok(opened), speculative),
                    Err(error) => (Err(error), None),
                };
                let mut ops = WgpuStageOps::new(window.clone());
                let action = advance_async_adapters_reply(&mut machine, result, &mut ops);
                Self::apply_action(
                    proxy,
                    now,
                    window,
                    machine,
                    action,
                    speculative,
                    StartupWatch {
                        started: watch_started,
                        warned: watch_warned,
                        device_named: false,
                    },
                )
            }
            Self::Device {
                reply,
                window,
                mut machine,
                watch_started,
                mut watch_warned,
                mut device_named,
            } => {
                let ready = match reply.try_recv() {
                    Ok(Ok(ready)) => ready,
                    Ok(Err(error)) => {
                        let mut ops = WgpuStageOps::new(window.clone());
                        let action = advance_async_device_error(&mut machine, error, &mut ops);
                        return Self::apply_action(
                            proxy,
                            now,
                            window,
                            machine,
                            action,
                            None,
                            StartupWatch {
                                started: watch_started,
                                warned: watch_warned,
                                device_named,
                            },
                        );
                    }
                    Err(TryRecvError::Empty) => {
                        if let Some(adapter) = machine.active_adapter() {
                            let info = adapter.get_info();
                            if watch_warned {
                                if let Some(line) = startup_device_watch_line(
                                    now.saturating_since(watch_started),
                                    device_named,
                                    &info.name,
                                    &info.driver,
                                ) {
                                    tracing::warn!("{line}");
                                    device_named = true;
                                }
                            }
                            let step = drive_startup_watch(
                                watch_started,
                                watch_warned,
                                now,
                                StartupWorkerPoll::Empty,
                                &StartupWatchPhase::Device {
                                    name: info.name,
                                    driver: info.driver,
                                },
                            );
                            warn_if_startup_still_running(&step);
                            if step.warning.is_some() {
                                device_named = true;
                            }
                            watch_warned = step.warned;
                        }
                        return Ok(GpuPoll::Pending(Self::Device {
                            window,
                            machine,
                            reply,
                            watch_started,
                            watch_warned,
                            device_named,
                        }));
                    }
                    Err(TryRecvError::Disconnected) => {
                        return Err(startup_err(
                            machine.into_choice(),
                            GpuStartupKind::WorkerExited {
                                phase: StartupWorkerPhase::Device,
                            },
                        ));
                    }
                };
                let DeviceGrant {
                    device,
                    queue,
                    pipelines,
                } = ready;
                neomacs_display_protocol::startup_timeline::record(
                    neomacs_display_protocol::startup_timeline::StartupMilestone::GpuDeviceReady,
                );
                let (active, choice) = match machine.finish_active() {
                    Ok(active) => active,
                    Err((choice, _)) => {
                        return Err(startup_err(
                            choice,
                            GpuStartupKind::NoActiveStage {
                                phase: StartupWorkerPhase::Device,
                            },
                        ));
                    }
                };
                Ok(Self::when_sized(
                    PreparedGpu {
                        window,
                        instance: active.instance,
                        surface: active.surface,
                        adapter: active.adapter,
                        device,
                        queue,
                    },
                    choice,
                    pipelines,
                ))
            }
        }
    }

    fn apply_action(
        proxy: &EventLoopProxy,
        now: EventTime,
        window: Arc<dyn Window>,
        machine: StagedFallbackMachine<WgpuStageOps>,
        action: AsyncStepAction<WgpuStageOps>,
        speculative: Option<SpeculativeDevice>,
        watch: StartupWatch,
    ) -> Result<GpuPoll, GpuStartupError> {
        match action {
            AsyncStepAction::SpawnAdapters { stages, choice } => {
                if let Some(speculative) = speculative {
                    tracing::info!(
                        predicted = %speculative.adapter.get_info().name,
                        "discarding the GPU device requested before the window: its backend stage cannot present"
                    );
                }
                let reply = match spawn("gpu-adapters", proxy.clone(), move || {
                    stages.open_next(&choice)
                }) {
                    Ok(reply) => reply,
                    Err(kind) => return Err(startup_err(machine.into_choice(), kind)),
                };
                Ok(GpuPoll::Pending(Self::Adapters {
                    window,
                    machine,
                    reply: StageReply::Cold(reply),
                    watch_started: watch.started,
                    watch_warned: watch.warned,
                }))
            }
            AsyncStepAction::SpawnDevice { adapter } => {
                let (reply, adopted) = match adopt_speculative(speculative, &adapter) {
                    DeviceAdoption::Adopted(device) => {
                        tracing::info!(
                            adapter = %adapter.get_info().name,
                            "adopting the GPU device requested before the window existed"
                        );
                        (device.into_reply(), true)
                    }
                    DeviceAdoption::Discarded { predicted } => {
                        tracing::info!(
                            predicted = %predicted.get_info().name,
                            selected = %adapter.get_info().name,
                            "discarding the GPU device requested before the window: the surface selected another adapter"
                        );
                        (Self::request_device(proxy, &machine, adapter)?, false)
                    }
                    DeviceAdoption::NotSpeculated => {
                        (Self::request_device(proxy, &machine, adapter)?, false)
                    }
                };
                let pending = Self::Device {
                    window,
                    machine,
                    reply,
                    watch_started: watch.started,
                    watch_warned: watch.warned,
                    device_named: watch.device_named,
                };
                if adopted {
                    // The adopted worker may have answered long ago, and its
                    // one wake was spent then: look now rather than wait.
                    pending.poll(proxy, now)
                } else {
                    Ok(GpuPoll::Pending(pending))
                }
            }
            AsyncStepAction::Fail { error, choice } => Err(startup_err(choice, error)),
        }
    }

    fn request_device(
        proxy: &EventLoopProxy,
        machine: &StagedFallbackMachine<WgpuStageOps>,
        adapter: wgpu::Adapter,
    ) -> Result<Reply<DeviceGrant, String>, GpuStartupError> {
        spawn_device_request(proxy.clone(), adapter, PipelinePlan::AfterSurface)
            .map_err(|kind| startup_err(machine.choice().clone(), kind))
    }

    fn when_sized(
        prepared: PreparedGpu,
        choice: StartupAdapterChoice,
        pipelines: Option<PipelineBuild>,
    ) -> GpuPoll {
        let size = prepared.window.surface_size();
        if size.width == 0 || size.height == 0 {
            GpuPoll::Pending(Self::SurfaceSize {
                prepared,
                choice,
                pipelines,
            })
        } else {
            GpuPoll::Ready {
                gpu: prepared,
                choice,
                pipelines,
            }
        }
    }
}

/// The startup watch state carried from one pending phase to the next.
#[derive(Debug, Clone, Copy)]
struct StartupWatch {
    started: EventTime,
    warned: bool,
    device_named: bool,
}

/// Request the renderer's device from `adapter` on a `gpu-device` worker,
/// then do what `plan` says with it.
pub(super) fn spawn_device_request(
    proxy: EventLoopProxy,
    adapter: wgpu::Adapter,
    plan: PipelinePlan,
) -> Result<Reply<DeviceGrant, String>, GpuStartupKind> {
    let pipelines_proxy = proxy.clone();
    spawn("gpu-device", proxy, move || {
        let (device, queue) = pollster::block_on(neomacs_renderer_wgpu::request_renderer_device(
            &adapter,
            "Neomacs Render Thread Device",
        ))
        .map_err(|error| error.to_string())?;
        let pipelines = match plan {
            PipelinePlan::AfterSurface => None,
            PipelinePlan::Predicted { cancelled } => {
                let format = predicted_surface_format(adapter.get_info().backend);
                match spawn_pipeline_compile(
                    device.clone(),
                    format,
                    CompileUrgency::Ahead,
                    pipelines_proxy,
                ) {
                    Ok(reply) => Some(FormatBuild::new(
                        format,
                        DetachableReply::new(reply, cancelled),
                    )),
                    Err(kind) => {
                        tracing::warn!(
                            %kind,
                            "cannot build the renderer's pipelines before the window exists; the window's attempt will"
                        );
                        None
                    }
                }
            }
        };
        Ok(DeviceGrant {
            device,
            queue,
            pipelines,
        })
    })
}

/// The adapter `request_adapter` would pick for `surface`, except that an
/// adapter known to present nothing to this window gives way to the next one.
/// The pinned desktop HALs do not use enumeration's surface hint, so this
/// preserves wgpu-core's stable preference ranking, then applies its same
/// surface-capability filter.
pub(super) fn select_adapter(
    adapters: Vec<wgpu::Adapter>,
    surface: &wgpu::Surface<'_>,
    window: &dyn Window,
    choice: &StartupAdapterChoice,
) -> Option<wgpu::Adapter> {
    let infos: Vec<wgpu::AdapterInfo> = adapters.iter().map(wgpu::Adapter::get_info).collect();
    let compatible: Vec<bool> = adapters
        .iter()
        .map(|adapter| adapter.is_surface_supported(surface))
        .collect();
    let os = host_startup_os();
    let backends = startup_backend_policy();
    let decision = decide_startup_adapter(
        &infos,
        &compatible,
        is_x11(window),
        choice,
        StartupSelectionPolicy::current(os, backends),
    );
    if decision.scope.restored_discrete {
        tracing::warn!(
            skipped = ?decision.scope.skipped_names,
            "NEOMACS_GPU=integrated left no surface-capable adapter; restoring discrete adapters"
        );
    } else {
        for name in &decision.scope.skipped_names {
            tracing::info!(
                adapter = %name,
                "NEOMACS_GPU=integrated skipping discrete adapter"
            );
        }
    }
    let Some(chosen) = decision.chosen else {
        if let StartupAdapterChoice::SkipFailed { excluded } = choice {
            tracing::error!(
                adapters = %excluded.iter().map(|id| id.name.as_str()).collect::<Vec<_>>().join(", "),
                "excluded adapters are the only surface-compatible choices; not selecting them again"
            );
        }
        return None;
    };
    match chosen.x11_lavapipe {
        X11LavapipeRule::NotApplicable => {}
        X11LavapipeRule::Swapped { from } => {
            let from = &infos[from];
            let to = &infos[chosen.index];
            tracing::warn!(
                "skipping {} ({}): it presents nothing to X11 windows before Mesa 24.0.2; using {} ({:?})",
                from.name,
                from.driver_info,
                to.name,
                to.backend
            );
        }
        X11LavapipeRule::NoAlternative => {
            let info = &infos[chosen.index];
            tracing::warn!(
                "{} ({}) presents nothing to X11 windows before Mesa 24.0.2, and no other adapter supports the window",
                info.name,
                info.driver_info
            );
        }
    }
    if let Some(warning) = &chosen.software_warning {
        tracing::warn!("{warning}");
    }
    if let StartupAdapterChoice::SkipFailed { excluded } = choice {
        tracing::warn!(
            skipped = %excluded.iter().map(|id| id.name.as_str()).collect::<Vec<_>>().join(", "),
            using = %infos[chosen.index].name,
            "skipping adapters that failed before the first present"
        );
    }
    let chosen_info = &infos[chosen.index];
    let why = match (os, backends) {
        (_, StartupBackendPolicy::Explicit(backend)) => {
            format!("WGPU_BACKEND={}", backend.to_str())
        }
        (StartupOs::Windows, StartupBackendPolicy::Default) => {
            "Windows default instance is DX12; GL then Vulkan are later instances".to_string()
        }
        (StartupOs::Windows, StartupBackendPolicy::Limited(_)) => {
            "Windows rank inside WGPU_BACKEND is DX12, then Vulkan, then GL".to_string()
        }
        (StartupOs::Other, StartupBackendPolicy::Default) => {
            "Linux/Unix default instance is Vulkan; GL is a later fallback instance".to_string()
        }
        _ => "device-type rank".to_string(),
    };
    tracing::info!(
        backend = chosen_info.backend.to_str(),
        adapter = %chosen_info.name,
        "{why}"
    );
    Some(adapters[chosen.index].clone())
}

/// The adapter [`select_adapter`] picks when the surface supports every
/// enumerated adapter: the same [`decide_startup_adapter`], with the one
/// window-dependent input assumed. Silent, because the real selection logs.
///
/// The prediction only lets device creation start before the window exists;
/// the real selection still decides, and a different pick discards it.
pub(super) fn predict_startup_adapter(
    adapters: &[wgpu::Adapter],
    display_is_x11: bool,
    choice: &StartupAdapterChoice,
) -> Option<wgpu::Adapter> {
    let infos: Vec<wgpu::AdapterInfo> = adapters.iter().map(wgpu::Adapter::get_info).collect();
    let compatible = vec![true; adapters.len()];
    let policy = StartupSelectionPolicy::current(host_startup_os(), startup_backend_policy());
    decide_startup_adapter(&infos, &compatible, display_is_x11, choice, policy)
        .chosen
        .map(|chosen| adapters[chosen.index].clone())
}

/// The environment-derived inputs of adapter selection, read once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StartupSelectionPolicy {
    pub preference: wgpu::PowerPreference,
    pub scope: StartupGpuScope,
    pub os: StartupOs,
    pub backends: StartupBackendPolicy,
}

impl StartupSelectionPolicy {
    fn current(os: StartupOs, backends: StartupBackendPolicy) -> Self {
        let request = GpuRequest::from_env();
        Self {
            preference: request.power_preference(),
            scope: StartupGpuScope::for_request(request),
            os,
            backends,
        }
    }
}

/// How the X11 lavapipe rule changed the ranked pick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum X11LavapipeRule {
    NotApplicable,
    /// The ranked pick `from` presents nothing to X11; `index` replaced it.
    Swapped {
        from: usize,
    },
    /// The ranked pick presents nothing to X11 and nothing else qualifies.
    NoAlternative,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StartupAdapterChosen {
    pub index: usize,
    pub x11_lavapipe: X11LavapipeRule,
    /// The software-last-resort warning, when the ranked pick survived.
    pub software_warning: Option<String>,
}

/// Every decision [`select_adapter`] makes, as data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StartupAdapterDecision {
    pub scope: IntegratedScopeDecision,
    pub chosen: Option<StartupAdapterChosen>,
}

/// Adapter selection without wgpu objects or logging: `compatible[i]` is
/// whether adapter `i` supports the window's surface.
pub(super) fn decide_startup_adapter(
    infos: &[wgpu::AdapterInfo],
    compatible: &[bool],
    is_x11: bool,
    choice: &StartupAdapterChoice,
    policy: StartupSelectionPolicy,
) -> StartupAdapterDecision {
    let mut candidates: Vec<StartupAdapterCandidate> = infos
        .iter()
        .zip(compatible)
        .map(|(info, &surface_compatible)| StartupAdapterCandidate {
            identity: AdapterIdentity::from_info(info),
            device_type: info.device_type,
            surface_compatible,
        })
        .collect();
    let scope = integrated_startup_scope(&candidates, policy.scope);
    let mut allowed = vec![false; candidates.len()];
    for &index in &scope.indexes {
        allowed[index] = true;
    }
    for (index, candidate) in candidates.iter_mut().enumerate() {
        if !allowed[index] {
            candidate.surface_compatible = false;
        }
    }
    let Some(pick) = choose_startup_adapter_on(
        &candidates,
        policy.preference,
        choice,
        policy.os,
        policy.backends,
    ) else {
        return StartupAdapterDecision {
            scope,
            chosen: None,
        };
    };
    let (index, x11_lavapipe) = if is_x11 && lavapipe_drops_x11_frames(&infos[pick.index]) {
        match (0..infos.len()).find(|&index| {
            index != pick.index
                && candidates[index].surface_compatible
                && backend_allowed(policy.backends, candidates[index].identity.backend)
                && !choice.excludes(&candidates[index].identity)
                && !lavapipe_drops_x11_frames(&infos[index])
        }) {
            Some(other) => (other, X11LavapipeRule::Swapped { from: pick.index }),
            None => (pick.index, X11LavapipeRule::NoAlternative),
        }
    } else {
        (pick.index, X11LavapipeRule::NotApplicable)
    };
    let software_warning = if index == pick.index {
        pick.warning
    } else {
        None
    };
    StartupAdapterDecision {
        scope,
        chosen: Some(StartupAdapterChosen {
            index,
            x11_lavapipe,
            software_warning,
        }),
    }
}

pub(super) fn is_x11(window: &dyn Window) -> bool {
    window.display_handle().is_ok_and(|handle| {
        matches!(
            handle.as_raw(),
            RawDisplayHandle::Xlib(_) | RawDisplayHandle::Xcb(_)
        )
    })
}

/// Mesa's lavapipe before 24.0.2 sends frames to an X11 server without DRI3
/// through a core `PutImage` hardcoded to depth 24 (`x11_present_to_x11_sw` in
/// `src/vulkan/wsi/wsi_common_x11.c`). Neomacs windows use a depth-32 visual
/// with alpha, as GNU's `select_visual` picks, so the server rejects every
/// frame with `BadMatch` and the window shows nothing.
// ponytail: also skips lavapipe on X servers with DRI3, where Mesa's MIT-SHM
// path works; query the DRI3 extension if software Vulkan there matters.
fn lavapipe_drops_x11_frames(info: &wgpu::AdapterInfo) -> bool {
    info.backend == wgpu::Backend::Vulkan
        && info.driver == "llvmpipe"
        && mesa_version(&info.driver_info).is_some_and(|version| version < (24, 0, 2))
}

/// `"Mesa 23.2.1-1ubuntu3.1~22.04.4 (LLVM 15.0.7)"` is `(23, 2, 1)`.
fn mesa_version(driver_info: &str) -> Option<(u32, u32, u32)> {
    let mut numbers = driver_info
        .strip_prefix("Mesa ")?
        .split(|c: char| !c.is_ascii_digit());
    let mut next = || numbers.next()?.parse().ok();
    Some((next()?, next()?, next()?))
}

/// Identity of one enumerated adapter. A pre-present failure records this
/// and the next startup skips that adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AdapterIdentity {
    pub backend: wgpu::Backend,
    pub vendor: u32,
    pub device: u32,
    pub name: String,
}

impl AdapterIdentity {
    pub(super) fn from_info(info: &wgpu::AdapterInfo) -> Self {
        Self {
            backend: info.backend,
            vendor: info.vendor,
            device: info.device,
            name: info.name.clone(),
        }
    }
}

/// How startup picks among the enumerated adapters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum StartupAdapterChoice {
    /// Highest `adapter_rank`, then the surface filter.
    Ranked,
    /// Adapters that failed before the first present. The set should grow.
    /// Replacing it retries an adapter that already failed.
    SkipFailed { excluded: Vec<AdapterIdentity> },
}

impl StartupAdapterChoice {
    /// Append one failure. Replacing the list would retry an adapter that already failed.
    pub(super) fn record_failure(&mut self, failed: AdapterIdentity) {
        match self {
            Self::Ranked => {
                *self = Self::SkipFailed {
                    excluded: vec![failed],
                };
            }
            Self::SkipFailed { excluded } => {
                if !excluded.contains(&failed) {
                    excluded.push(failed);
                }
            }
        }
    }

    pub(super) fn exclusion_len(&self) -> usize {
        match self {
            Self::Ranked => 0,
            Self::SkipFailed { excluded } => excluded.len(),
        }
    }

    pub(super) fn excludes(&self, identity: &AdapterIdentity) -> bool {
        match self {
            Self::Ranked => false,
            Self::SkipFailed { excluded } => excluded.iter().any(|id| id == identity),
        }
    }
}

/// One enumerated adapter reduced to the fields the pure choice uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StartupAdapterCandidate {
    pub identity: AdapterIdentity,
    pub device_type: wgpu::DeviceType,
    pub surface_compatible: bool,
}

/// The adapter startup will request a device from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StartupAdapterPick {
    pub index: usize,
    /// `DeviceType::Cpu` chosen only after every hardware adapter is gone.
    pub software: bool,
    /// Set when the pick is the software last resort.
    pub warning: Option<String>,
}

/// Host used to stage and rank backends. Tests pass `Windows`, `MacOs`, or
/// `Other` (Linux and other Unix) on Linux.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupOs {
    Windows,
    MacOs,
    Other,
}

/// `WGPU_BACKEND` when set, otherwise the platform default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartupBackendPolicy {
    Default,
    /// One backend, for example `WGPU_BACKEND=vulkan`.
    Explicit(wgpu::Backend),
    /// Several backends named together. Windows still ranks inside this set.
    Limited(wgpu::Backends),
}

/// Rank surface-compatible adapters and apply a pre-present failure skip.
///
/// A `DeviceType::Cpu` adapter is chosen only when every hardware adapter is
/// gone, and that pick carries a warning. Hardware that is still eligible
/// wins even when power preference gives every device the same rank.
#[cfg(test)]
pub(super) fn choose_startup_adapter(
    candidates: &[StartupAdapterCandidate],
    preference: wgpu::PowerPreference,
    choice: &StartupAdapterChoice,
) -> Option<StartupAdapterPick> {
    choose_startup_adapter_on(
        candidates,
        preference,
        choice,
        StartupOs::Other,
        StartupBackendPolicy::Default,
    )
}

/// Same choice as [`choose_startup_adapter`], plus a platform backend policy.
///
/// On Windows, with no single `WGPU_BACKEND`, DX12 ranks ahead of Vulkan and
/// GL after the device-type rank. `DeviceType::Cpu` stays last. An explicit
/// backend drops every other backend before that rank.
pub(super) fn choose_startup_adapter_on(
    candidates: &[StartupAdapterCandidate],
    preference: wgpu::PowerPreference,
    choice: &StartupAdapterChoice,
    os: StartupOs,
    backends: StartupBackendPolicy,
) -> Option<StartupAdapterPick> {
    let eligible: Vec<usize> = (0..candidates.len())
        .filter(|&index| candidates[index].surface_compatible)
        .filter(|&index| backend_allowed(backends, candidates[index].identity.backend))
        .filter(|&index| !choice.excludes(&candidates[index].identity))
        .collect();
    let hardware: Vec<usize> = eligible
        .iter()
        .copied()
        .filter(|&index| candidates[index].device_type != wgpu::DeviceType::Cpu)
        .collect();
    let pool = if hardware.is_empty() {
        &eligible
    } else {
        &hardware
    };
    let mut ranked = pool.clone();
    ranked.sort_by_key(|&index| {
        (
            adapter_rank(candidates[index].device_type, preference),
            windows_backend_rank(os, backends, candidates[index].identity.backend),
        )
    });
    let index = *ranked.first()?;
    let software = candidates[index].device_type == wgpu::DeviceType::Cpu;
    let warning = software.then(|| {
        format!(
            "no hardware adapter left; using software adapter {}",
            candidates[index].identity.name
        )
    });
    Some(StartupAdapterPick {
        index,
        software,
        warning,
    })
}

fn backend_allowed(policy: StartupBackendPolicy, backend: wgpu::Backend) -> bool {
    match policy {
        StartupBackendPolicy::Default => true,
        StartupBackendPolicy::Explicit(required) => backend == required,
        StartupBackendPolicy::Limited(allowed) => allowed.contains(wgpu::Backends::from(backend)),
    }
}

/// DX12, then Vulkan, then GL. Other policies do not reorder backends.
fn windows_backend_rank(os: StartupOs, policy: StartupBackendPolicy, backend: wgpu::Backend) -> u8 {
    let rank_backends = matches!(
        (os, policy),
        (
            StartupOs::Windows,
            StartupBackendPolicy::Default | StartupBackendPolicy::Limited(_)
        )
    );
    if !rank_backends {
        return 0;
    }
    match backend {
        wgpu::Backend::Dx12 => 0,
        wgpu::Backend::Vulkan => 1,
        wgpu::Backend::Gl => 2,
        _ => 3,
    }
}

/// `WGPU_BACKEND` when set. A single name is [`StartupBackendPolicy::Explicit`].
pub(super) fn startup_backend_policy() -> StartupBackendPolicy {
    let Ok(raw) = std::env::var("WGPU_BACKEND") else {
        return StartupBackendPolicy::Default;
    };
    if raw.trim().is_empty() {
        return StartupBackendPolicy::Default;
    }
    let set = wgpu::Backends::from_comma_list(&raw);
    if set.is_empty() {
        tracing::warn!("WGPU_BACKEND={raw}: no known backend, using the platform default");
        return StartupBackendPolicy::Default;
    }
    let singles = [
        (wgpu::Backends::DX12, wgpu::Backend::Dx12),
        (wgpu::Backends::VULKAN, wgpu::Backend::Vulkan),
        (wgpu::Backends::GL, wgpu::Backend::Gl),
        (wgpu::Backends::METAL, wgpu::Backend::Metal),
        (wgpu::Backends::BROWSER_WEBGPU, wgpu::Backend::BrowserWebGpu),
        (wgpu::Backends::NOOP, wgpu::Backend::Noop),
    ];
    for (bits, backend) in singles {
        if set == bits {
            return StartupBackendPolicy::Explicit(backend);
        }
    }
    StartupBackendPolicy::Limited(set)
}

fn host_startup_os() -> StartupOs {
    if cfg!(target_os = "windows") {
        StartupOs::Windows
    } else if cfg!(target_os = "macos") {
        StartupOs::MacOs
    } else {
        StartupOs::Other
    }
}

/// One `Instance` to open, in order. A fallback runs only after the previous
/// instance enumerated no hardware adapter, or none the window could use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct InstanceBackendAttempt {
    pub backends: wgpu::Backends,
    pub fallback: bool,
    pub drivers: AttemptDrivers,
}

/// GLES present needs the display handle. DX12 and Vulkan ignore it, so the
/// owned handle stays available for a later GL instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartupDisplaySlot {
    Attach,
    Omit,
}

/// Adapter quality tier produced by one staged startup backend attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartupAttemptTier {
    /// At least one non-CPU adapter (discrete, integrated, virtual, other).
    Hardware,
    /// Only CPU/software adapters, at least one usable for presentation.
    Software,
    /// Only software Vulkan lavapipe < Mesa 24.0.2 on X11, which drops frames
    /// without DRI3; a later GL software adapter should win over this.
    DegradedSoftware,
    /// No adapters enumerated (or the backend probe panicked).
    Empty,
}

/// Windows default opens DX12 only; GL, then Vulkan, are later instances.
/// Linux/other Unix default opens Vulkan only; GL is a later fallback instance
/// so broken EGL vendors never run when Vulkan enumerates a hardware adapter.
/// Explicit `WGPU_BACKEND` opens that set alone. macOS keeps
/// `descriptor_backends` (Metal).
pub(super) fn instance_backend_plan(
    os: StartupOs,
    policy: StartupBackendPolicy,
    descriptor_backends: wgpu::Backends,
) -> Vec<InstanceBackendAttempt> {
    match (os, policy) {
        (StartupOs::Windows, StartupBackendPolicy::Default) => vec![
            InstanceBackendAttempt {
                backends: wgpu::Backends::DX12,
                fallback: false,
                drivers: AttemptDrivers::Installed,
            },
            InstanceBackendAttempt {
                backends: wgpu::Backends::GL,
                fallback: true,
                drivers: AttemptDrivers::Installed,
            },
            InstanceBackendAttempt {
                backends: wgpu::Backends::VULKAN,
                fallback: true,
                drivers: AttemptDrivers::Installed,
            },
        ],
        (StartupOs::Other, StartupBackendPolicy::Default) => vec![
            InstanceBackendAttempt {
                backends: wgpu::Backends::VULKAN,
                fallback: false,
                drivers: AttemptDrivers::Installed,
            },
            InstanceBackendAttempt {
                backends: wgpu::Backends::GL,
                fallback: true,
                drivers: AttemptDrivers::Installed,
            },
        ],
        (StartupOs::Windows | StartupOs::Other, StartupBackendPolicy::Explicit(backend)) => {
            vec![InstanceBackendAttempt {
                backends: wgpu::Backends::from(backend),
                fallback: false,
                drivers: AttemptDrivers::Installed,
            }]
        }
        (StartupOs::Windows | StartupOs::Other, StartupBackendPolicy::Limited(backends)) => {
            vec![InstanceBackendAttempt {
                backends,
                fallback: false,
                drivers: AttemptDrivers::Installed,
            }]
        }
        (StartupOs::MacOs, _) => vec![InstanceBackendAttempt {
            backends: descriptor_backends,
            fallback: false,
            drivers: AttemptDrivers::Installed,
        }],
    }
}

pub(super) fn startup_display_slot(backends: wgpu::Backends) -> StartupDisplaySlot {
    if backends.contains(wgpu::Backends::GL) {
        StartupDisplaySlot::Attach
    } else {
        StartupDisplaySlot::Omit
    }
}

pub(super) fn adapter_tier_for_info(
    info: &wgpu::AdapterInfo,
    display_is_x11: bool,
) -> StartupAttemptTier {
    if info.device_type != wgpu::DeviceType::Cpu {
        StartupAttemptTier::Hardware
    } else if display_is_x11 && lavapipe_drops_x11_frames(info) {
        StartupAttemptTier::DegradedSoftware
    } else {
        StartupAttemptTier::Software
    }
}

/// Pure adapter-tier classifier over `AdapterInfo`, skipping any adapter
/// already excluded by `choice`.
pub(super) fn classify_startup_attempt_infos(
    infos: &[wgpu::AdapterInfo],
    display_is_x11: bool,
    choice: &StartupAdapterChoice,
) -> StartupAttemptTier {
    let mut has_usable_software = false;
    let mut has_degraded_software = false;
    for info in infos {
        if choice.excludes(&AdapterIdentity::from_info(info)) {
            continue;
        }
        match adapter_tier_for_info(info, display_is_x11) {
            StartupAttemptTier::Hardware => return StartupAttemptTier::Hardware,
            StartupAttemptTier::Software => has_usable_software = true,
            StartupAttemptTier::DegradedSoftware => has_degraded_software = true,
            StartupAttemptTier::Empty => {}
        }
    }
    if has_usable_software {
        StartupAttemptTier::Software
    } else if has_degraded_software {
        StartupAttemptTier::DegradedSoftware
    } else {
        StartupAttemptTier::Empty
    }
}

/// Classify a staged attempt's enumerated adapters into a selection tier.
pub(super) fn classify_startup_attempt(
    adapters: &[wgpu::Adapter],
    display_is_x11: bool,
    choice: &StartupAdapterChoice,
) -> StartupAttemptTier {
    let infos: Vec<wgpu::AdapterInfo> = adapters.iter().map(wgpu::Adapter::get_info).collect();
    classify_startup_attempt_infos(&infos, display_is_x11, choice)
}

/// Pick the best staged attempt by tier: first `Hardware`, else first usable
/// `Software`, else first `DegradedSoftware`.
pub(super) fn choose_startup_instance_tier(tiers: &[StartupAttemptTier]) -> Option<usize> {
    for wanted in [
        StartupAttemptTier::Hardware,
        StartupAttemptTier::Software,
        StartupAttemptTier::DegradedSoftware,
    ] {
        if let Some(index) = tiers.iter().position(|tier| *tier == wanted) {
            return Some(index);
        }
    }
    None
}

/// Quality of a preserved software-capable stage (never absent: presence is
/// represented by `Option<PreservedSoftware<I, A>>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SoftwareFallbackQuality {
    Usable,
    Degraded,
}

/// Priority rank of a preserved software fallback stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PreservedSoftwareRank {
    /// Preserved from an earlier (higher-priority) backend attempt in the
    /// startup plan — either from a previous lazy stage (e.g. Stage 1 Vulkan
    /// `llvmpipe` while probing Stage 2 GL) or an earlier attempt in the same
    /// probe (e.g. DX12 WARP when GL hardware won in Stage 1). Beats an
    /// equal-tier software adapter in a later stage.
    EarlierStage(SoftwareFallbackQuality),
    /// Preserved from a lower-priority later attempt in the same probe (e.g.
    /// GL `llvmpipe` kept as backup behind chosen Vulkan `lavapipe`). Does not
    /// preempt an equal-tier chosen adapter, and serves as backup if the
    /// chosen stage fails.
    SecondaryAttempt(SoftwareFallbackQuality),
}

impl PreservedSoftwareRank {
    fn priority(self) -> u8 {
        match self {
            Self::EarlierStage(SoftwareFallbackQuality::Usable) => 4,
            Self::SecondaryAttempt(SoftwareFallbackQuality::Usable) => 3,
            Self::EarlierStage(SoftwareFallbackQuality::Degraded) => 2,
            Self::SecondaryAttempt(SoftwareFallbackQuality::Degraded) => 1,
        }
    }

    fn beats_current_stage(self, current: StartupAttemptTier) -> bool {
        match (self, current) {
            (
                Self::EarlierStage(SoftwareFallbackQuality::Usable),
                StartupAttemptTier::Software | StartupAttemptTier::DegradedSoftware,
            ) => true,
            (
                Self::EarlierStage(SoftwareFallbackQuality::Degraded),
                StartupAttemptTier::DegradedSoftware,
            ) => true,
            (
                Self::SecondaryAttempt(SoftwareFallbackQuality::Usable),
                StartupAttemptTier::DegradedSoftware,
            ) => true,
            _ => false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct PreservedSoftware<I, A> {
    pub instance: I,
    pub adapters: Vec<A>,
    pub rank: PreservedSoftwareRank,
    /// Loaders the preserved stage actually probed.
    pub probed: Vec<ProbedLoader>,
}

/// Next action after picking (or failing to pick) an adapter within the
/// current startup backend stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StageFallbackAction<A> {
    /// Request a device from this adapter in the current stage.
    UseAdapter(A),
    /// No non-excluded hardware adapter remains usable in this stage, and
    /// later backend stages (e.g. Linux GL fallback after Vulkan, or Windows
    /// GL/Vulkan after DX12) are still unprobed. `preserve_software` records
    /// whether the current stage has a software adapter to preserve before
    /// probing the later stage.
    ProbeRemainingStages {
        preserve_software: Option<SoftwareFallbackQuality>,
    },
    /// All backend stages have been probed and the preserved software stage is
    /// preferred over (or backs up) the current stage.
    UseSoftwareFallback,
    /// Every stage and fallback adapter is exhausted.
    Exhausted,
}

pub(super) fn decide_stage_fallback<A>(
    pick: Option<(A, StartupAttemptTier)>,
    has_remaining_stages: bool,
    preserved_software: Option<PreservedSoftwareRank>,
) -> StageFallbackAction<A> {
    match pick {
        Some((adapter, StartupAttemptTier::Hardware)) => StageFallbackAction::UseAdapter(adapter),
        Some((_, StartupAttemptTier::Software)) if has_remaining_stages => {
            StageFallbackAction::ProbeRemainingStages {
                preserve_software: Some(SoftwareFallbackQuality::Usable),
            }
        }
        Some((_, StartupAttemptTier::DegradedSoftware)) if has_remaining_stages => {
            StageFallbackAction::ProbeRemainingStages {
                preserve_software: Some(SoftwareFallbackQuality::Degraded),
            }
        }
        Some((_, tier))
            if preserved_software.is_some_and(|preserved| preserved.beats_current_stage(tier)) =>
        {
            StageFallbackAction::UseSoftwareFallback
        }
        Some((adapter, _)) => StageFallbackAction::UseAdapter(adapter),
        None if has_remaining_stages => StageFallbackAction::ProbeRemainingStages {
            preserve_software: None,
        },
        None if preserved_software.is_some() => StageFallbackAction::UseSoftwareFallback,
        None => StageFallbackAction::Exhausted,
    }
}

/// Whether a terminal startup failure represents permanent adapter exhaustion
/// (so device-loss recovery must not rearm) or a retryable failure (such as a
/// post-present TDR error or a transient `create_surface` failure).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartupFailureDisposition {
    Exhausted,
    Retryable,
}

/// Operations supplied by a concrete GPU startup backend (real wgpu or a
/// deterministic test double) to drive the shared staged fallback machine.
pub(super) trait StartupStageOps {
    type Instance;
    type Surface;
    type Adapter: Clone;
    type Stages;

    fn stages_empty(stages: &Self::Stages) -> bool;
    fn empty_stages() -> Self::Stages;
    fn create_surface(
        &mut self,
        instance: &Self::Instance,
        probed: &[ProbedLoader],
    ) -> Result<Self::Surface, GpuStartupKind>;
    fn select_adapter(
        &mut self,
        adapters: &[Self::Adapter],
        surface: &Self::Surface,
        choice: &StartupAdapterChoice,
    ) -> Option<(Self::Adapter, StartupAttemptTier)>;
    fn adapter_identity(&self, adapter: &Self::Adapter) -> AdapterIdentity;
}

pub(super) struct OpenedStageData<O: StartupStageOps> {
    pub instance: O::Instance,
    pub adapters: Vec<O::Adapter>,
    pub remaining: O::Stages,
    pub preserved_software: Option<PreservedSoftware<O::Instance, O::Adapter>>,
    /// Loaders the chosen stage actually probed.
    pub probed: Vec<ProbedLoader>,
}

pub(super) struct ActiveStage<O: StartupStageOps> {
    pub instance: O::Instance,
    pub surface: O::Surface,
    pub adapters: Vec<O::Adapter>,
    pub adapter: O::Adapter,
}

pub(super) enum StageStep<O: StartupStageOps> {
    /// Open the next unprobed backend stage(s) (`open_next(stages, &choice)`).
    ProbeStages {
        stages: O::Stages,
        choice: StartupAdapterChoice,
    },
    /// Request a renderer device from `adapter`.
    RequestDevice { adapter: O::Adapter },
    /// No further stage can proceed right now.
    Failed {
        error: GpuStartupKind,
        choice: StartupAdapterChoice,
        disposition: StartupFailureDisposition,
    },
}

/// Pure async worker action mapped from [`StageStep`] and consumed by
/// `PendingGpu::apply_action`.
pub(super) enum AsyncStepAction<O: StartupStageOps> {
    SpawnAdapters {
        stages: O::Stages,
        choice: StartupAdapterChoice,
    },
    SpawnDevice {
        adapter: O::Adapter,
    },
    Fail {
        error: GpuStartupKind,
        choice: StartupAdapterChoice,
    },
}

pub(super) fn map_stage_step_to_async_action<O: StartupStageOps>(
    step: StageStep<O>,
) -> AsyncStepAction<O> {
    match step {
        StageStep::ProbeStages { stages, choice } => {
            AsyncStepAction::SpawnAdapters { stages, choice }
        }
        StageStep::RequestDevice { adapter } => AsyncStepAction::SpawnDevice { adapter },
        StageStep::Failed { error, choice, .. } => AsyncStepAction::Fail { error, choice },
    }
}

pub(super) fn advance_async_adapters_reply<O: StartupStageOps>(
    machine: &mut StagedFallbackMachine<O>,
    reply: Result<OpenedStageData<O>, GpuStartupKind>,
    ops: &mut O,
) -> AsyncStepAction<O> {
    map_stage_step_to_async_action(machine.on_stage_opened(reply, ops))
}

pub(super) fn advance_async_device_error<O: StartupStageOps>(
    machine: &mut StagedFallbackMachine<O>,
    error: String,
    ops: &mut O,
) -> AsyncStepAction<O> {
    map_stage_step_to_async_action(machine.on_device_failed(error, ops))
}

/// Shared state machine for both async (`PendingGpu`) and sync (`init_wgpu`)
/// staged backend/adapter fallback.
pub(super) struct StagedFallbackMachine<O: StartupStageOps> {
    choice: StartupAdapterChoice,
    remaining: O::Stages,
    software_fallback: Option<PreservedSoftware<O::Instance, O::Adapter>>,
    active: Option<ActiveStage<O>>,
    /// Set when any stage in this startup pass hit a transient `create_surface`
    /// failure, so a terminal failure remains `Retryable` under `SkipFailed`
    /// rather than marking adapters permanently exhausted.
    saw_surface_failure: bool,
    /// Loaders probed by the stage currently being entered.
    probed: Vec<ProbedLoader>,
}

impl<O: StartupStageOps> StagedFallbackMachine<O> {
    pub(super) fn new(choice: StartupAdapterChoice) -> Self {
        Self {
            choice,
            remaining: O::empty_stages(),
            software_fallback: None,
            active: None,
            saw_surface_failure: false,
            probed: Vec::new(),
        }
    }

    pub(super) fn choice(&self) -> &StartupAdapterChoice {
        &self.choice
    }

    pub(super) fn into_choice(self) -> StartupAdapterChoice {
        self.choice
    }

    pub(super) fn active_adapter(&self) -> Option<&O::Adapter> {
        self.active.as_ref().map(|active| &active.adapter)
    }

    pub(super) fn finish_active(
        self,
    ) -> Result<
        (ActiveStage<O>, StartupAdapterChoice),
        (StartupAdapterChoice, StartupFailureDisposition),
    > {
        let disposition = self.exhaustion_disposition();
        match self.active {
            Some(active) => Ok((active, self.choice)),
            None => Err((self.choice, disposition)),
        }
    }

    fn preserved_rank(&self) -> Option<PreservedSoftwareRank> {
        self.software_fallback.as_ref().map(|fb| fb.rank)
    }

    fn exhaustion_disposition(&self) -> StartupFailureDisposition {
        if self.saw_surface_failure {
            StartupFailureDisposition::Retryable
        } else if matches!(self.choice, StartupAdapterChoice::SkipFailed { .. }) {
            StartupFailureDisposition::Exhausted
        } else {
            StartupFailureDisposition::Retryable
        }
    }

    fn merge_software_fallback(
        &mut self,
        candidate: Option<PreservedSoftware<O::Instance, O::Adapter>>,
    ) {
        let Some(candidate) = candidate else {
            return;
        };
        let replace = match self.software_fallback.as_ref() {
            None => true,
            Some(existing) => candidate.rank.priority() > existing.rank.priority(),
        };
        if replace {
            self.software_fallback = Some(candidate);
        }
    }

    pub(super) fn on_stage_opened(
        &mut self,
        result: Result<OpenedStageData<O>, GpuStartupKind>,
        ops: &mut O,
    ) -> StageStep<O> {
        match result {
            Ok(opened) => {
                self.remaining = opened.remaining;
                self.probed = opened.probed;
                self.merge_software_fallback(opened.preserved_software);
                self.enter_stage(opened.instance, opened.adapters, ops)
            }
            Err(error) => {
                if let Some(fb) = self.software_fallback.take() {
                    tracing::warn!(
                        error = %error,
                        "fallback GPU backend stage failed; using preserved software adapter"
                    );
                    self.remaining = O::empty_stages();
                    self.probed = fb.probed.clone();
                    self.enter_stage(fb.instance, fb.adapters, ops)
                } else {
                    StageStep::Failed {
                        error,
                        choice: self.choice.clone(),
                        disposition: self.exhaustion_disposition(),
                    }
                }
            }
        }
    }

    fn enter_stage(
        &mut self,
        instance: O::Instance,
        adapters: Vec<O::Adapter>,
        ops: &mut O,
    ) -> StageStep<O> {
        let surface = match ops.create_surface(&instance, &self.probed) {
            Ok(surface) => surface,
            Err(error) => {
                self.saw_surface_failure = true;
                return self.advance_after_stage_failure(None, error, ops);
            }
        };
        let selected = ops.select_adapter(&adapters, &surface, &self.choice);
        let action = decide_stage_fallback(
            selected,
            !O::stages_empty(&self.remaining),
            self.preserved_rank(),
        );
        match action {
            StageFallbackAction::UseAdapter(adapter) => {
                let request_adapter = adapter.clone();
                self.active = Some(ActiveStage {
                    instance,
                    surface,
                    adapters,
                    adapter,
                });
                StageStep::RequestDevice {
                    adapter: request_adapter,
                }
            }
            StageFallbackAction::ProbeRemainingStages { preserve_software } => {
                drop(surface);
                if let Some(quality) = preserve_software {
                    self.merge_software_fallback(Some(PreservedSoftware {
                        instance,
                        adapters,
                        rank: PreservedSoftwareRank::EarlierStage(quality),
                        probed: self.probed.clone(),
                    }));
                }
                tracing::warn!(
                    "current startup backend stage has no usable hardware adapter for the native surface; probing fallback backend stage"
                );
                let stages = std::mem::replace(&mut self.remaining, O::empty_stages());
                StageStep::ProbeStages {
                    stages,
                    choice: self.choice.clone(),
                }
            }
            StageFallbackAction::UseSoftwareFallback => {
                drop(surface);
                if let Some(fb) = self.software_fallback.take() {
                    tracing::warn!(
                        "fallback backend stage had no hardware adapter; using preserved software stage"
                    );
                    self.remaining = O::empty_stages();
                    self.probed = fb.probed.clone();
                    self.enter_stage(fb.instance, fb.adapters, ops)
                } else {
                    StageStep::Failed {
                        error: GpuStartupKind::NoAdapterSupportsSurface,
                        choice: self.choice.clone(),
                        disposition: self.exhaustion_disposition(),
                    }
                }
            }
            StageFallbackAction::Exhausted => StageStep::Failed {
                error: GpuStartupKind::NoAdapterSupportsSurface,
                choice: self.choice.clone(),
                disposition: self.exhaustion_disposition(),
            },
        }
    }

    fn advance_after_stage_failure(
        &mut self,
        preserved: Option<PreservedSoftware<O::Instance, O::Adapter>>,
        error: GpuStartupKind,
        ops: &mut O,
    ) -> StageStep<O> {
        self.merge_software_fallback(preserved);
        if !O::stages_empty(&self.remaining) {
            tracing::warn!(
                %error,
                "current startup backend stage exhausted; probing fallback backend stage"
            );
            let stages = std::mem::replace(&mut self.remaining, O::empty_stages());
            return StageStep::ProbeStages {
                stages,
                choice: self.choice.clone(),
            };
        }
        if let Some(fb) = self.software_fallback.take() {
            tracing::warn!(
                %error,
                "fallback backend stage failed; using preserved software stage"
            );
            self.probed = fb.probed.clone();
            return self.enter_stage(fb.instance, fb.adapters, ops);
        }
        StageStep::Failed {
            error,
            choice: self.choice.clone(),
            disposition: self.exhaustion_disposition(),
        }
    }

    pub(super) fn on_device_failed(&mut self, error: String, ops: &mut O) -> StageStep<O> {
        let error = GpuStartupKind::DeviceRequestFailed { detail: error };
        let Some(active) = self.active.take() else {
            return StageStep::Failed {
                error,
                choice: self.choice.clone(),
                disposition: self.exhaustion_disposition(),
            };
        };
        let failed = ops.adapter_identity(&active.adapter);
        self.choice.record_failure(failed.clone());
        let selected = if active
            .adapters
            .iter()
            .all(|candidate| self.choice.excludes(&ops.adapter_identity(candidate)))
        {
            None
        } else {
            ops.select_adapter(&active.adapters, &active.surface, &self.choice)
                .filter(|(next, _)| ops.adapter_identity(next) != failed)
        };
        let action = decide_stage_fallback(
            selected,
            !O::stages_empty(&self.remaining),
            self.preserved_rank(),
        );
        match action {
            StageFallbackAction::UseAdapter(next) => {
                let request_adapter = next.clone();
                self.active = Some(ActiveStage {
                    adapter: next,
                    ..active
                });
                StageStep::RequestDevice {
                    adapter: request_adapter,
                }
            }
            StageFallbackAction::ProbeRemainingStages { preserve_software } => {
                drop(active.surface);
                let preserved = preserve_software.map(|quality| PreservedSoftware {
                    instance: active.instance,
                    adapters: active.adapters,
                    rank: PreservedSoftwareRank::EarlierStage(quality),
                    probed: self.probed.clone(),
                });
                self.advance_after_stage_failure(preserved, error, ops)
            }
            StageFallbackAction::UseSoftwareFallback => {
                drop(active.surface);
                self.remaining = O::empty_stages();
                self.advance_after_stage_failure(None, error, ops)
            }
            StageFallbackAction::Exhausted => {
                tracing::error!(
                    %error,
                    adapter = %failed.name,
                    "device request failed and no alternate adapter remains"
                );
                StageStep::Failed {
                    error,
                    choice: self.choice.clone(),
                    disposition: self.exhaustion_disposition(),
                }
            }
        }
    }
}

pub(super) enum SyncDeviceError {
    /// Failure before any frame was presented: exclude adapter and try fallback.
    PrePresent(String),
    /// Failure after a frame was already presented: stop without excluding so
    /// TDR recovery can rebuild the same adapter.
    PostPresent(String),
}

#[derive(Debug)]
pub(super) struct SyncStartupFailure {
    pub error: GpuStartupKind,
    pub choice: StartupAdapterChoice,
    pub disposition: StartupFailureDisposition,
}

/// Synchronous staged startup loop shared by `RenderApp::init_wgpu` and unit
/// tests.
pub(super) fn run_sync_staged_startup<O, D, Open, Req>(
    initial_stages: O::Stages,
    initial_choice: StartupAdapterChoice,
    ops: &mut O,
    mut open_stages: Open,
    mut request_device: Req,
) -> Result<(ActiveStage<O>, D, StartupAdapterChoice), SyncStartupFailure>
where
    O: StartupStageOps,
    Open: FnMut(O::Stages, &StartupAdapterChoice) -> Result<OpenedStageData<O>, GpuStartupKind>,
    Req: FnMut(&O::Adapter) -> Result<D, SyncDeviceError>,
{
    let mut machine = StagedFallbackMachine::new(initial_choice);
    let mut step = StageStep::ProbeStages {
        stages: initial_stages,
        choice: machine.choice().clone(),
    };
    loop {
        match step {
            StageStep::ProbeStages { stages, choice } => {
                let opened = open_stages(stages, &choice);
                step = machine.on_stage_opened(opened, ops);
            }
            StageStep::RequestDevice { adapter } => match request_device(&adapter) {
                Ok(device) => {
                    return match machine.finish_active() {
                        Ok((active, choice)) => Ok((active, device, choice)),
                        Err((choice, disposition)) => Err(SyncStartupFailure {
                            error: GpuStartupKind::NoActiveStage {
                                phase: StartupWorkerPhase::Sync,
                            },
                            disposition,
                            choice,
                        }),
                    };
                }
                Err(SyncDeviceError::PrePresent(error)) => {
                    step = machine.on_device_failed(error, ops);
                }
                Err(SyncDeviceError::PostPresent(error)) => {
                    return Err(SyncStartupFailure {
                        error: GpuStartupKind::PostPresentFailed { detail: error },
                        choice: machine.into_choice(),
                        disposition: StartupFailureDisposition::Retryable,
                    });
                }
            },
            StageStep::Failed {
                error,
                choice,
                disposition,
            } => {
                return Err(SyncStartupFailure {
                    error,
                    choice,
                    disposition,
                });
            }
        }
    }
}

pub(super) struct WgpuStageOps {
    window: Arc<dyn Window>,
}

impl WgpuStageOps {
    pub(super) fn new(window: Arc<dyn Window>) -> Self {
        Self { window }
    }
}

impl StartupStageOps for WgpuStageOps {
    type Instance = wgpu::Instance;
    type Surface = wgpu::Surface<'static>;
    type Adapter = wgpu::Adapter;
    type Stages = PendingBackendStages;

    fn stages_empty(stages: &Self::Stages) -> bool {
        stages.is_empty()
    }

    fn empty_stages() -> Self::Stages {
        PendingBackendStages::empty()
    }

    fn create_surface(
        &mut self,
        instance: &Self::Instance,
        probed: &[ProbedLoader],
    ) -> Result<Self::Surface, GpuStartupKind> {
        instance
            .create_surface(self.window.clone())
            .map_err(|error| classify_create_surface_error(instance, probed.to_vec(), error))
    }

    fn select_adapter(
        &mut self,
        adapters: &[Self::Adapter],
        surface: &Self::Surface,
        choice: &StartupAdapterChoice,
    ) -> Option<(Self::Adapter, StartupAttemptTier)> {
        let display_is_x11 = is_x11(self.window.as_ref());
        select_adapter(adapters.to_vec(), surface, self.window.as_ref(), choice).map(|adapter| {
            let tier = adapter_tier_for_info(&adapter.get_info(), display_is_x11);
            (adapter, tier)
        })
    }

    fn adapter_identity(&self, adapter: &Self::Adapter) -> AdapterIdentity {
        AdapterIdentity::from_info(&adapter.get_info())
    }
}

/// GPU startup while no frame has a window: a lost device is replaced also
/// then, so that the next window finds one. Every adapter qualifies, as in
/// [`predict_startup_adapter`].
pub(super) struct WindowlessStageOps {
    display_is_x11: bool,
}

impl WindowlessStageOps {
    pub(super) fn new(stages: &PendingBackendStages) -> Self {
        Self {
            display_is_x11: stages.display_is_x11(),
        }
    }
}

impl StartupStageOps for WindowlessStageOps {
    type Instance = wgpu::Instance;
    type Surface = ();
    type Adapter = wgpu::Adapter;
    type Stages = PendingBackendStages;

    fn stages_empty(stages: &Self::Stages) -> bool {
        stages.is_empty()
    }

    fn empty_stages() -> Self::Stages {
        PendingBackendStages::empty()
    }

    fn create_surface(
        &mut self,
        _instance: &Self::Instance,
        _probed: &[ProbedLoader],
    ) -> Result<Self::Surface, GpuStartupKind> {
        Ok(())
    }

    fn select_adapter(
        &mut self,
        adapters: &[Self::Adapter],
        _surface: &Self::Surface,
        choice: &StartupAdapterChoice,
    ) -> Option<(Self::Adapter, StartupAttemptTier)> {
        predict_startup_adapter(adapters, self.display_is_x11, choice).map(|adapter| {
            let tier = adapter_tier_for_info(&adapter.get_info(), self.display_is_x11);
            (adapter, tier)
        })
    }

    fn adapter_identity(&self, adapter: &Self::Adapter) -> AdapterIdentity {
        AdapterIdentity::from_info(&adapter.get_info())
    }
}

/// The surface format a lost renderer drew in, and the backend that gave it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LostSurfaceFormat {
    pub(super) backend: wgpu::Backend,
    pub(super) format: wgpu::TextureFormat,
}

/// The format of a renderer built while there is no surface to ask: the one
/// the windows had on the same backend, else the one BACKEND usually gives.
pub(super) fn windowless_surface_format(
    lost: Option<LostSurfaceFormat>,
    backend: wgpu::Backend,
) -> wgpu::TextureFormat {
    lost.filter(|lost| lost.backend == backend)
        .map_or_else(|| predicted_surface_format(backend), |lost| lost.format)
}

/// Unprobed fallback stages left when an earlier stage stopped on `Hardware`.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct RemainingStartupPlan<D> {
    pub attempts: Vec<InstanceBackendAttempt>,
    pub display: Option<D>,
}

/// Result of probing a staged backend plan, retaining any unprobed fallback
/// stages AND the best non-chosen software stage (e.g. Vulkan `llvmpipe` when
/// GL hardware won on Stage 1) so later surface/device failures can still fall
/// back cleanly.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct OpenedStartupInstance<I, A, D> {
    pub instance: I,
    pub adapters: Vec<A>,
    pub remaining: RemainingStartupPlan<D>,
    pub preserved_software: Option<PreservedSoftware<I, A>>,
    /// Loaders the chosen attempt actually probed.
    pub probed: Vec<ProbedLoader>,
}

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

/// Execute a staged backend plan, containing any panic inside a backend probe
/// so a broken driver (e.g. a panicking EGL vendor) degrades to a logged
/// failure and the next stage still runs.
pub(super) fn run_startup_backend_plan<I, A, D, Probe, Classify>(
    os: StartupOs,
    plan: Vec<InstanceBackendAttempt>,
    mut display: Option<D>,
    mut probe: Probe,
    mut classify: Classify,
) -> Result<OpenedStartupInstance<I, A, D>, GpuStartupKind>
where
    Probe: FnMut(&InstanceBackendAttempt, Option<D>) -> (I, Vec<A>),
    Classify: FnMut(&[A]) -> StartupAttemptTier,
{
    let plan_len = plan.len();
    let mut opened: Vec<Option<(I, Vec<A>)>> = Vec::with_capacity(plan_len);
    let mut tiers: Vec<StartupAttemptTier> = Vec::with_capacity(plan_len);
    let mut probed_for_slot: Vec<Vec<ProbedLoader>> = Vec::with_capacity(plan_len);
    let mut probed_all: Vec<ProbedLoader> = Vec::new();
    let mut panic_messages: Vec<String> = Vec::new();
    let mut attempts = plan.into_iter();

    while let Some(attempt) = attempts.next() {
        if attempt.fallback {
            tracing::warn!(
                backends = ?attempt.backends,
                "no hardware adapter on the previous startup instance; opening a fallback instance"
            );
        }
        let attach_display = plan_len == 1
            || matches!(
                startup_display_slot(attempt.backends),
                StartupDisplaySlot::Attach
            );
        let attempt_display = if attach_display { display.take() } else { None };
        let attempt_probed = loaders_for_backends(os, attempt.backends);
        record_probed(&mut probed_all, &attempt_probed);
        let probed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            probe(&attempt, attempt_display)
        }));
        match probed {
            Ok((instance, adapters)) => {
                neomacs_display_protocol::startup_timeline::record(
                    neomacs_display_protocol::startup_timeline::StartupMilestone::GpuAdaptersEnumerated,
                );
                let tier = classify(&adapters);
                match tier {
                    StartupAttemptTier::Hardware => {
                        tracing::info!(
                            backends = ?attempt.backends,
                            adapters = adapters.len(),
                            "startup instance has a hardware adapter"
                        );
                    }
                    StartupAttemptTier::Software | StartupAttemptTier::DegradedSoftware => {
                        tracing::info!(
                            backends = ?attempt.backends,
                            "startup instance enumerated only a software adapter"
                        );
                    }
                    StartupAttemptTier::Empty => {}
                }
                tiers.push(tier);
                probed_for_slot.push(attempt_probed);
                opened.push(Some((instance, adapters)));
                if tier == StartupAttemptTier::Hardware {
                    break;
                }
            }
            Err(payload) => {
                let message = panic_payload_message(payload.as_ref());
                tracing::warn!(
                    backends = ?attempt.backends,
                    panic = %message,
                    "startup GPU backend probe panicked; skipping backend"
                );
                panic_messages.push(format!("{:?}: {message}", attempt.backends));
                tiers.push(StartupAttemptTier::Empty);
                probed_for_slot.push(attempt_probed);
                opened.push(None);
            }
        }
    }

    let remaining = RemainingStartupPlan {
        attempts: attempts.collect(),
        display,
    };

    let Some(index) = choose_startup_instance_tier(&tiers) else {
        tracing::error!("no adapter enumerated on any startup instance");
        if let Some((_slot, (instance, adapters))) = opened
            .into_iter()
            .enumerate()
            .rev()
            .find_map(|(slot, opened)| opened.map(|value| (slot, value)))
        {
            // Every attempt was Empty or panicked. The last opened slot is
            // only one of them. `tried` has to name each loader this plan
            // opened, or a default Linux plan that misses both loaders
            // reports only libEGL.so.1.
            return Ok(OpenedStartupInstance {
                instance,
                adapters,
                remaining,
                preserved_software: None,
                probed: probed_all.clone(),
            });
        }
        return Err(backend_plan_exhausted(os, probed_all, &panic_messages));
    };
    if matches!(
        tiers[index],
        StartupAttemptTier::Software | StartupAttemptTier::DegradedSoftware
    ) {
        tracing::warn!("no hardware adapter on any startup instance; keeping the software adapter");
    }
    let preserved_software = [
        (
            StartupAttemptTier::Software,
            SoftwareFallbackQuality::Usable,
        ),
        (
            StartupAttemptTier::DegradedSoftware,
            SoftwareFallbackQuality::Degraded,
        ),
    ]
    .into_iter()
    .find_map(|(wanted_tier, quality)| {
        let sw_index = tiers
            .iter()
            .enumerate()
            .position(|(i, tier)| i != index && *tier == wanted_tier && opened[i].is_some())?;
        let rank = if sw_index < index {
            PreservedSoftwareRank::EarlierStage(quality)
        } else {
            PreservedSoftwareRank::SecondaryAttempt(quality)
        };
        opened[sw_index]
            .take()
            .map(|(instance, adapters)| PreservedSoftware {
                instance,
                adapters,
                rank,
                probed: probed_for_slot[sw_index].clone(),
            })
    });
    let Some((instance, adapters)) = opened[index].take() else {
        return Err(GpuStartupKind::EmptyInstanceSlot);
    };
    Ok(OpenedStartupInstance {
        instance,
        adapters,
        remaining,
        preserved_software,
        probed: probed_for_slot[index].clone(),
    })
}

/// Concrete staged backend plan carrying the descriptor and untouched display
/// handle across lazy fallback stages.
pub(super) struct PendingBackendStages {
    attempts: Vec<InstanceBackendAttempt>,
    descriptor: wgpu::InstanceDescriptor,
    display_is_x11: bool,
}

pub(super) type OpenedStartupStage = OpenedStageData<WgpuStageOps>;

impl PendingBackendStages {
    pub(super) fn from_descriptor(descriptor: wgpu::InstanceDescriptor) -> Self {
        let attempts = super::vulkan_drivers::scope_startup_plan(
            instance_backend_plan(
                host_startup_os(),
                startup_backend_policy(),
                descriptor.backends,
            ),
            descriptor.flags,
        );
        tracing::info!(
            attempts = ?attempts
                .iter()
                .map(|attempt| (attempt.backends, &attempt.drivers))
                .collect::<Vec<_>>(),
            "startup instance backend plan"
        );
        let display_is_x11 = descriptor.display.as_ref().is_some_and(|handle| {
            handle.display_handle().is_ok_and(|raw| {
                matches!(
                    raw.as_raw(),
                    RawDisplayHandle::Xlib(_) | RawDisplayHandle::Xcb(_)
                )
            })
        });
        Self {
            attempts,
            descriptor,
            display_is_x11,
        }
    }

    pub(super) fn empty() -> Self {
        Self {
            attempts: Vec::new(),
            descriptor: wgpu::InstanceDescriptor::new_without_display_handle(),
            display_is_x11: false,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.attempts.is_empty()
    }

    pub(super) fn display_is_x11(&self) -> bool {
        self.display_is_x11
    }

    /// Open the next stage(s) in the plan, skipping any adapters already
    /// excluded by `choice`.
    pub(super) fn open_next<O>(
        self,
        choice: &StartupAdapterChoice,
    ) -> Result<OpenedStageData<O>, GpuStartupKind>
    where
        O: StartupStageOps<Instance = wgpu::Instance, Adapter = wgpu::Adapter, Stages = Self>,
    {
        let Self {
            attempts,
            descriptor,
            display_is_x11,
        } = self;
        let orig_backends = descriptor.backends;
        let flags = descriptor.flags;
        let memory_budget_thresholds = descriptor.memory_budget_thresholds;
        let backend_options = descriptor.backend_options;
        let probe_options = backend_options.clone();
        let opened = run_startup_backend_plan(
            host_startup_os(),
            attempts,
            descriptor.display,
            move |attempt, attempt_display| {
                let descriptor = wgpu::InstanceDescriptor {
                    backends: attempt.backends,
                    flags,
                    memory_budget_thresholds,
                    backend_options: probe_options.clone(),
                    display: attempt_display,
                };
                super::vulkan_drivers::open_stage_instance(&attempt.drivers, descriptor)
            },
            move |adapters| classify_startup_attempt(adapters, display_is_x11, choice),
        )?;
        Ok(OpenedStageData {
            instance: opened.instance,
            adapters: opened.adapters,
            remaining: Self {
                attempts: opened.remaining.attempts,
                descriptor: wgpu::InstanceDescriptor {
                    backends: orig_backends,
                    flags,
                    memory_budget_thresholds,
                    backend_options,
                    display: opened.remaining.display,
                },
                display_is_x11,
            },
            preserved_software: opened.preserved_software,
            probed: opened.probed,
        })
    }
}

/// Where the 10s startup budget is waiting. Enumeration has no adapter yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum StartupWatchPhase {
    Enumeration,
    Device { name: String, driver: String },
}

/// One warning at 10s. Enumeration has no adapter name yet. The device phase
/// names the adapter and driver, including NVK when that is the driver.
pub(super) fn startup_watch_warning(
    elapsed: Duration,
    already_warned: bool,
    phase: &StartupWatchPhase,
) -> Option<String> {
    if already_warned || elapsed < Duration::from_secs(10) {
        return None;
    }
    Some(match phase {
        StartupWatchPhase::Enumeration => format!(
            "GPU enumeration still running after {}s; try WGPU_BACKEND=gl or VK_DRIVER_FILES. NEOMACS_GPU=integrated applies after enumeration",
            elapsed.as_secs()
        ),
        StartupWatchPhase::Device { name, driver } => format!(
            "GPU startup still running after {}s on adapter {name} ({driver}); try WGPU_BACKEND=gl or NEOMACS_GPU=integrated",
            elapsed.as_secs()
        ),
    })
}

/// Device-phase line after enumeration already spent the 10s warning.
/// `device_named` keeps the line from printing on every later poll.
pub(super) fn startup_device_watch_line(
    elapsed: Duration,
    device_named: bool,
    name: &str,
    driver: &str,
) -> Option<String> {
    if device_named || elapsed < Duration::from_secs(10) {
        return None;
    }
    Some(format!(
        "GPU startup still running after {}s on adapter {name} ({driver}); try WGPU_BACKEND=gl or NEOMACS_GPU=integrated",
        elapsed.as_secs()
    ))
}

fn warn_if_startup_still_running(step: &StartupWatchStep) {
    if let Some(warning) = &step.warning {
        tracing::warn!("{warning}");
    }
}

/// Whether the worker has produced a result on this poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartupWorkerPoll {
    /// `try_recv` returned empty. The request is still running.
    Empty,
    /// The worker returned. Do not describe that work as still running.
    Finished,
}

/// One step of the startup watch: the warning, the latch, and the next wake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StartupWatchStep {
    pub warned: bool,
    pub warning: Option<String>,
    /// `WaitUntil` this moment while the warning has not been sent.
    pub deadline: Option<EventTime>,
}

/// Warn only while the worker is still empty. A finished worker is not
/// "still running". Arm `start + 10s` until that warning has been sent.
pub(super) fn drive_startup_watch(
    started: EventTime,
    already_warned: bool,
    now: EventTime,
    worker: StartupWorkerPoll,
    phase: &StartupWatchPhase,
) -> StartupWatchStep {
    if worker == StartupWorkerPoll::Finished {
        return StartupWatchStep {
            warned: already_warned,
            warning: None,
            deadline: None,
        };
    }
    let elapsed = now.saturating_since(started);
    let warning = startup_watch_warning(elapsed, already_warned, phase);
    let warned = already_warned || warning.is_some();
    StartupWatchStep {
        warned,
        warning,
        deadline: watch_deadline_for(started, warned),
    }
}

/// Moment `watch_deadline` waits until. One formula for the event loop and the row.
pub(super) fn watch_deadline_for(started: EventTime, warned: bool) -> Option<EventTime> {
    if warned {
        None
    } else {
        Some(started.plus(Duration::from_secs(10)))
    }
}

/// `NEOMACS_GPU=integrated` drops discrete adapters before ranking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartupGpuScope {
    Any,
    Integrated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct IntegratedScopeDecision {
    pub indexes: Vec<usize>,
    pub skipped_names: Vec<String>,
    pub restored_discrete: bool,
}

impl StartupGpuScope {
    /// `NEOMACS_GPU=integrated` or `low`. Other requests keep every adapter.
    pub(super) fn for_request(request: GpuRequest) -> Self {
        match request {
            GpuRequest::Integrated => Self::Integrated,
            GpuRequest::Default | GpuRequest::Discrete => Self::Any,
        }
    }
}

/// Drop `DeviceType::DiscreteGpu` before ranking. If nothing left supports
/// the surface, restore the full list and say so.
pub(super) fn integrated_startup_scope(
    candidates: &[StartupAdapterCandidate],
    scope: StartupGpuScope,
) -> IntegratedScopeDecision {
    let all: Vec<usize> = (0..candidates.len()).collect();
    if scope != StartupGpuScope::Integrated {
        return IntegratedScopeDecision {
            indexes: all,
            skipped_names: Vec::new(),
            restored_discrete: false,
        };
    }
    let skipped_names: Vec<String> = candidates
        .iter()
        .filter(|candidate| candidate.device_type == wgpu::DeviceType::DiscreteGpu)
        .map(|candidate| candidate.identity.name.clone())
        .collect();
    let kept: Vec<usize> = candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| candidate.device_type != wgpu::DeviceType::DiscreteGpu)
        .map(|(index, _)| index)
        .collect();
    let kept_supports_surface = kept
        .iter()
        .any(|&index| candidates[index].surface_compatible);
    if kept_supports_surface || skipped_names.is_empty() {
        IntegratedScopeDecision {
            indexes: kept,
            skipped_names,
            restored_discrete: false,
        }
    } else {
        IntegratedScopeDecision {
            indexes: all,
            skipped_names,
            restored_discrete: true,
        }
    }
}

fn adapter_rank(kind: wgpu::DeviceType, preference: wgpu::PowerPreference) -> u8 {
    use wgpu::{DeviceType, PowerPreference};
    match (preference, kind) {
        (PowerPreference::None, _) => 0,
        (PowerPreference::LowPower, DeviceType::IntegratedGpu)
        | (PowerPreference::HighPerformance, DeviceType::DiscreteGpu) => 0,
        (_, DeviceType::IntegratedGpu | DeviceType::DiscreteGpu) => 1,
        (_, DeviceType::Other) => 2,
        (_, DeviceType::VirtualGpu) => 3,
        (_, DeviceType::Cpu) => 4,
    }
}

#[cfg(test)]
#[path = "tests/gpu_startup_test.rs"]
mod gpu_startup_test;
