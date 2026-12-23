//! GPU bring-up that needs no window, started as soon as the event loop can
//! create surfaces instead of after the first native window exists.
//!
//! Instance creation and adapter enumeration need only the display
//! connection. The window's surface matters for exactly one decision: which
//! enumerated adapter can present to it. So the prelude opens the first
//! backend stage, predicts the adapter with the same pure decision
//! [`select_adapter`](super::gpu_startup::select_adapter) makes (assuming the
//! surface supports every adapter), and requests that adapter's device. All
//! of it overlaps Lisp startup.
//!
//! When the window exists, the ordinary staged fallback machine runs over
//! the prelude's opened stage with the real surface. The speculative device
//! is adopted only if that selection returns the *same* adapter object
//! (`wgpu::Adapter` compares by identity); any other outcome discards it and
//! the machine requests a device exactly as it would have without a prelude.
//! A prediction can therefore cost a wasted device, never a different
//! adapter than the cold path.
//!
//! The speculative device also starts building the renderer's pipelines as
//! soon as it exists, for the surface format the window will most likely
//! have ([`predicted_surface_format`]). The window's attempt uses that build
//! only if its real surface format is the same; otherwise it drops the build
//! and compiles as it would have without a prelude.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use crossbeam_channel::{Receiver, TryRecvError};
use neomacs_display_protocol::frame_time::EventTime;
use winit::event_loop::EventLoopProxy;

use super::gpu_startup::{
    GpuStartupKind, OpenedStartupStage, PendingBackendStages, StartupAdapterChoice,
    predict_startup_adapter, spawn, spawn_device_request,
};

type Reply<T, E> = Receiver<Result<T, E>>;

/// A worker reply that may be abandoned while its worker still runs.
///
/// Dropping it before the worker answered detaches the worker, so the drop
/// keeps the process-finalizer bypass on for the rest of the run, the same
/// rule a cancelled startup attempt follows. Taking the answer, or handing
/// the reply to an owner that applies that rule itself, disarms it.
pub(super) struct DetachableReply<T, E> {
    reply: Reply<T, E>,
    guard: DetachGuard<T, E>,
}

/// Sets the bypass flag on drop while armed and the worker has not answered.
struct DetachGuard<T, E> {
    /// A clone of the reply's receiver, used only to see whether the worker
    /// is still running.
    probe: Reply<T, E>,
    cancelled: Option<Arc<AtomicBool>>,
}

impl<T, E> Drop for DetachGuard<T, E> {
    fn drop(&mut self) {
        if let Some(cancelled) = self.cancelled.take()
            && matches!(self.probe.try_recv(), Err(TryRecvError::Empty))
        {
            cancelled.store(true, Ordering::Relaxed);
        }
    }
}

impl<T, E> DetachableReply<T, E> {
    pub(super) fn new(reply: Reply<T, E>, cancelled: Arc<AtomicBool>) -> Self {
        Self {
            guard: DetachGuard {
                probe: reply.clone(),
                cancelled: Some(cancelled),
            },
            reply,
        }
    }

    /// The worker's answer, or this reply back with why there is none yet.
    pub(super) fn try_recv(mut self) -> Result<Result<T, E>, (Self, TryRecvError)> {
        match self.reply.try_recv() {
            Ok(answer) => {
                self.guard.cancelled = None;
                Ok(answer)
            }
            Err(error) => Err((self, error)),
        }
    }

    /// The raw reply, for an owner that applies the bypass rule itself (a
    /// pending startup attempt does, when it is dropped).
    pub(super) fn into_reply(self) -> Reply<T, E> {
        let Self { reply, mut guard } = self;
        guard.cancelled = None;
        reply
    }
}

/// A device requested for a predicted adapter before the window existed.
pub(super) struct Speculative<A, R> {
    pub(super) adapter: A,
    pub(super) device: R,
}

pub(super) type SpeculativeDevice =
    Speculative<wgpu::Adapter, DetachableReply<DeviceGrant, String>>;

/// The surface format a window on `backend` most likely gets from
/// [`surface_format`](super::gpu_startup::surface_format): its first sRGB
/// format.
///
/// DX12 and Metal report fixed lists that start (after any non-sRGB
/// entries) with `Bgra8UnormSrgb`; GL lists `Rgba8UnormSrgb` first. Vulkan's
/// list comes from the driver, where `Bgra8UnormSrgb` is the usual first
/// sRGB format. A wrong guess costs one discarded pipeline build.
pub(super) const fn predicted_surface_format(backend: wgpu::Backend) -> wgpu::TextureFormat {
    match backend {
        wgpu::Backend::Gl => wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::Backend::Dx12
        | wgpu::Backend::Metal
        | wgpu::Backend::Vulkan
        | wgpu::Backend::BrowserWebGpu
        | wgpu::Backend::Noop => wgpu::TextureFormat::Bgra8UnormSrgb,
    }
}

/// A build on a worker, for one surface format.
pub(super) struct FormatBuild<T> {
    format: wgpu::TextureFormat,
    reply: DetachableReply<T, std::convert::Infallible>,
}

/// The renderer's pipelines, building since before the window existed.
pub(super) type PipelineBuild = FormatBuild<neomacs_renderer_wgpu::RenderPipelineSet>;

impl<T> FormatBuild<T> {
    pub(super) fn new(
        format: wgpu::TextureFormat,
        reply: DetachableReply<T, std::convert::Infallible>,
    ) -> Self {
        Self { format, reply }
    }

    /// The build's reply if it targets `format`. Otherwise the build is
    /// dropped (a still-running worker keeps the finalizer bypass on, see
    /// [`DetachableReply`]) and the format it targeted is returned.
    pub(super) fn for_format(
        self,
        format: wgpu::TextureFormat,
    ) -> Result<Reply<T, std::convert::Infallible>, wgpu::TextureFormat> {
        if self.format == format {
            Ok(self.reply.into_reply())
        } else {
            Err(self.format)
        }
    }
}

/// A device, and the pipelines a speculative device started building.
pub(super) struct DeviceGrant {
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
    pub(super) pipelines: Option<PipelineBuild>,
}

/// What a device worker does once its device exists.
pub(super) enum PipelinePlan {
    /// Nothing: the window's attempt compiles for its surface's format.
    AfterSurface,
    /// Start building for [`predicted_surface_format`] of the adapter's
    /// backend. `cancelled` is the run's finalizer-bypass flag.
    Predicted { cancelled: Arc<AtomicBool> },
}

/// What became of a speculative device when the window's selection asked
/// for a device from `selected`.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum DeviceAdoption<A, R> {
    /// The selection chose the predicted adapter: use the request in flight.
    Adopted(R),
    /// The selection chose another adapter; the speculative request was
    /// dropped and the predicted adapter is returned for the log.
    Discarded { predicted: A },
    /// Nothing was speculated.
    NotSpeculated,
}

/// Adopt `speculative` only for the identical adapter.
pub(super) fn adopt_speculative<A: PartialEq, R>(
    speculative: Option<Speculative<A, R>>,
    selected: &A,
) -> DeviceAdoption<A, R> {
    match speculative {
        None => DeviceAdoption::NotSpeculated,
        Some(Speculative { adapter, device }) if adapter == *selected => {
            DeviceAdoption::Adopted(device)
        }
        Some(Speculative { adapter, device }) => {
            drop(device);
            DeviceAdoption::Discarded { predicted: adapter }
        }
    }
}

/// The prelude's first backend stage and the device speculated from it.
pub(super) struct PreludeStage {
    pub(super) opened: OpenedStartupStage,
    pub(super) speculative: Option<SpeculativeDevice>,
}

/// GPU work started before the first native window; see the module docs.
pub(super) struct GpuPrelude {
    pub(super) started: EventTime,
    pub(super) stage: DetachableReply<PreludeStage, GpuStartupKind>,
}

impl GpuPrelude {
    /// Open the first backend stage on a worker and speculate its device.
    ///
    /// The choice is [`StartupAdapterChoice::Ranked`] because the first
    /// asynchronous attempt always is; adapter-skipping retries run through
    /// the synchronous recovery path and never see a prelude.
    pub(super) fn start(
        descriptor: wgpu::InstanceDescriptor,
        proxy: EventLoopProxy,
        cancelled: Arc<AtomicBool>,
        started: EventTime,
    ) -> Result<Self, GpuStartupKind> {
        let stages = PendingBackendStages::from_descriptor(descriptor);
        let display_is_x11 = stages.display_is_x11();
        let worker_proxy = proxy.clone();
        let worker_cancelled = cancelled.clone();
        let pipelines_cancelled = cancelled.clone();
        let reply = spawn("gpu-adapters", proxy, move || {
            let choice = StartupAdapterChoice::Ranked;
            let opened = stages.open_next(&choice)?;
            let speculative = predict_startup_adapter(&opened.adapters, display_is_x11, &choice)
                .and_then(|adapter| {
                    let plan = PipelinePlan::Predicted {
                        cancelled: pipelines_cancelled,
                    };
                    match spawn_device_request(worker_proxy, adapter.clone(), plan) {
                        Ok(reply) => Some(Speculative {
                            adapter,
                            device: DetachableReply::new(reply, worker_cancelled),
                        }),
                        Err(kind) => {
                            tracing::warn!(
                                %kind,
                                "cannot request a GPU device before the window exists; the window's selection will"
                            );
                            None
                        }
                    }
                });
            Ok(PreludeStage {
                opened,
                speculative,
            })
        })?;
        Ok(Self {
            started,
            stage: DetachableReply::new(reply, cancelled),
        })
    }
}

/// Whether the prelude has started, and who owns it.
pub(super) enum GpuPreludeSlot {
    /// The event loop cannot create surfaces yet.
    Unstarted,
    Running(GpuPrelude),
    /// Handed to the render app, or failed to start (the window's attempt
    /// then starts cold and reports any failure itself).
    Released,
}

impl GpuPreludeSlot {
    /// Start once, the first time the event loop can create surfaces.
    pub(super) fn start_once(
        &mut self,
        descriptor: impl FnOnce() -> wgpu::InstanceDescriptor,
        proxy: impl FnOnce() -> EventLoopProxy,
        cancelled: &Arc<AtomicBool>,
        started: EventTime,
    ) {
        if !matches!(self, Self::Unstarted) {
            return;
        }
        *self = match GpuPrelude::start(descriptor(), proxy(), cancelled.clone(), started) {
            Ok(prelude) => Self::Running(prelude),
            Err(kind) => {
                tracing::warn!(%kind, "cannot start GPU bring-up before the window exists");
                Self::Released
            }
        };
    }

    /// The running prelude, leaving the slot released.
    pub(super) fn release(&mut self) -> Option<GpuPrelude> {
        match std::mem::replace(self, Self::Released) {
            Self::Running(prelude) => Some(prelude),
            Self::Unstarted | Self::Released => None,
        }
    }
}

#[cfg(test)]
#[path = "tests/gpu_prelude_test.rs"]
mod gpu_prelude_test;
