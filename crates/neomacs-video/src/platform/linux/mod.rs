mod cuda_vulkan;
mod decoder;
mod dmabuf;
mod frame;
mod importer;

#[cfg(feature = "native-validation-fixtures")]
pub(crate) use dmabuf::assert_native_dmabuf_plane_validation;
#[cfg(test)]
pub(crate) use dmabuf::{
    create_test_foreign_surface_release, open_test_vulkan_foreign_device, require_gpu_video_tests,
};

use crate::backend::{Platform, ProductionPlatform};
use crate::sampling::GpuVideoContext;
use crate::{FrameImportPolicy, GpuVideoFrame, VideoDecodeBackend, VideoInitError, VideoWake};

use cuda_vulkan::probe_cuda_vulkan_support;
use decoder::{GstreamerDecoder, LinuxDmaBufSupport, NativeVideoFormatSupport};
use frame::LinuxFrameLease;
use importer::LinuxFrameImporter;

pub(crate) struct LinuxPlatform;

impl Platform for LinuxPlatform {
    const BACKEND: VideoDecodeBackend = VideoDecodeBackend::GStreamer;
    type Frame = LinuxFrameLease;
    type Sampled = GpuVideoFrame;
    type Decoder = GstreamerDecoder;
    type Importer = LinuxFrameImporter;
}

impl ProductionPlatform for LinuxPlatform {
    fn create(
        gpu: GpuVideoContext,
        policy: FrameImportPolicy,
        wake: VideoWake,
    ) -> Result<(Self::Decoder, Self::Importer), VideoInitError> {
        let renderer_drm_device = gpu.linux_render_device();
        let dmabuf_support =
            if renderer_drm_device.is_some() && dmabuf::supports_dmabuf_import(gpu.device()) {
                let renderer_features = gpu.device().features();
                LinuxDmaBufSupport::Available(NativeVideoFormatSupport::new(
                    renderer_features.contains(wgpu::Features::TEXTURE_FORMAT_NV12),
                    renderer_features.contains(wgpu::Features::TEXTURE_FORMAT_P010),
                ))
            } else {
                LinuxDmaBufSupport::Unavailable
            };
        let cuda_vulkan_support = probe_cuda_vulkan_support(gpu.device(), gpu.queue());
        let decoder = GstreamerDecoder::new(
            wake,
            policy,
            renderer_drm_device,
            dmabuf_support,
            cuda_vulkan_support,
        )
        .map_err(|message| VideoInitError::Backend {
            backend: VideoDecodeBackend::GStreamer,
            message,
        })?;
        Ok((decoder, LinuxFrameImporter::new(gpu)))
    }
}
