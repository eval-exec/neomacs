use std::mem::{offset_of, size_of};
use std::os::fd::AsRawFd;
use std::sync::Arc;

use ash::vk;
use cudarc::driver::sys as cu;

use super::{
    ExternalPlanesRelease, GST_MAP_READ_CUDA, GstCudaMemoryHeader, LinuxCudaVulkanSupport,
    PlaneLayout, acquire_external_planes, create_exported_vulkan_plane, plane_layout_for_format,
    probe_cuda_vulkan_support, query_vulkan_external_memory_identity,
};
use crate::sampling::{GpuFrameRelease, GpuVideoContext, VideoSamplingResources};
use crate::{
    BiPlanarVideoFormat, GpuGeneration, PackedVideoFormat, VideoColorimetry, VideoFrameFormat,
    VideoGeometry, VideoWake,
};

#[test]
fn cuda_and_gst_cuda_abi_constants_match_linux_headers() {
    assert_eq!(GST_MAP_READ_CUDA, 131_073);
    assert_eq!(cu::CUDA_EXTERNAL_MEMORY_DEDICATED, 1);

    assert_eq!(size_of::<cu::CUDA_EXTERNAL_MEMORY_HANDLE_DESC>(), 104);
    assert_eq!(offset_of!(cu::CUDA_EXTERNAL_MEMORY_HANDLE_DESC, type_), 0);
    assert_eq!(offset_of!(cu::CUDA_EXTERNAL_MEMORY_HANDLE_DESC, handle), 8);
    assert_eq!(offset_of!(cu::CUDA_EXTERNAL_MEMORY_HANDLE_DESC, size), 24);
    assert_eq!(offset_of!(cu::CUDA_EXTERNAL_MEMORY_HANDLE_DESC, flags), 32);
    assert_eq!(
        offset_of!(cu::CUDA_EXTERNAL_MEMORY_HANDLE_DESC, reserved),
        36
    );

    assert_eq!(size_of::<cu::CUDA_ARRAY3D_DESCRIPTOR>(), 40);
    assert_eq!(offset_of!(cu::CUDA_ARRAY3D_DESCRIPTOR, Width), 0);
    assert_eq!(offset_of!(cu::CUDA_ARRAY3D_DESCRIPTOR, Height), 8);
    assert_eq!(offset_of!(cu::CUDA_ARRAY3D_DESCRIPTOR, Depth), 16);
    assert_eq!(offset_of!(cu::CUDA_ARRAY3D_DESCRIPTOR, Format), 24);
    assert_eq!(offset_of!(cu::CUDA_ARRAY3D_DESCRIPTOR, NumChannels), 28);
    assert_eq!(offset_of!(cu::CUDA_ARRAY3D_DESCRIPTOR, Flags), 32);

    assert_eq!(
        size_of::<cu::CUDA_EXTERNAL_MEMORY_MIPMAPPED_ARRAY_DESC>(),
        120
    );
    assert_eq!(
        offset_of!(cu::CUDA_EXTERNAL_MEMORY_MIPMAPPED_ARRAY_DESC, offset),
        0
    );
    assert_eq!(
        offset_of!(cu::CUDA_EXTERNAL_MEMORY_MIPMAPPED_ARRAY_DESC, arrayDesc),
        8
    );
    assert_eq!(
        offset_of!(cu::CUDA_EXTERNAL_MEMORY_MIPMAPPED_ARRAY_DESC, numLevels),
        48
    );
    assert_eq!(
        offset_of!(cu::CUDA_EXTERNAL_MEMORY_MIPMAPPED_ARRAY_DESC, reserved),
        52
    );

    assert_eq!(size_of::<cu::CUDA_MEMCPY2D>(), 128);
    assert_eq!(offset_of!(cu::CUDA_MEMCPY2D, srcXInBytes), 0);
    assert_eq!(offset_of!(cu::CUDA_MEMCPY2D, srcY), 8);
    assert_eq!(offset_of!(cu::CUDA_MEMCPY2D, srcMemoryType), 16);
    assert_eq!(offset_of!(cu::CUDA_MEMCPY2D, srcDevice), 32);
    assert_eq!(offset_of!(cu::CUDA_MEMCPY2D, srcPitch), 48);
    assert_eq!(offset_of!(cu::CUDA_MEMCPY2D, dstXInBytes), 56);
    assert_eq!(offset_of!(cu::CUDA_MEMCPY2D, dstMemoryType), 72);
    assert_eq!(offset_of!(cu::CUDA_MEMCPY2D, dstArray), 96);
    assert_eq!(offset_of!(cu::CUDA_MEMCPY2D, WidthInBytes), 112);
    assert_eq!(offset_of!(cu::CUDA_MEMCPY2D, Height), 120);

    assert_eq!(
        offset_of!(GstCudaMemoryHeader, context),
        size_of::<gstreamer::ffi::GstMemory>()
    );
}

#[test]
fn plane_layout_derives_exact_biplanar_and_packed_specs() {
    let PlaneLayout::BiPlanar {
        luma,
        chroma,
        format,
    } = plane_layout_for_format(
        VideoFrameFormat::BiPlanar420(BiPlanarVideoFormat::Nv12),
        1920,
        1080,
    )
    .unwrap()
    else {
        panic!("NV12 must yield bi-planar layout");
    };
    assert_eq!(format, BiPlanarVideoFormat::Nv12);
    assert_eq!(
        (luma.width, luma.height, luma.width_in_bytes),
        (1920, 1080, 1920)
    );
    assert_eq!(luma.vk_format, vk::Format::R8_UNORM);
    assert_eq!(
        luma.cuda_format,
        cu::CUarray_format::CU_AD_FORMAT_UNSIGNED_INT8
    );
    assert_eq!(luma.cuda_channels, 1);
    assert_eq!(
        (chroma.width, chroma.height, chroma.width_in_bytes),
        (960, 540, 1920)
    );
    assert_eq!(chroma.vk_format, vk::Format::R8G8_UNORM);
    assert_eq!(chroma.cuda_channels, 2);

    let PlaneLayout::BiPlanar {
        luma,
        chroma,
        format,
    } = plane_layout_for_format(
        VideoFrameFormat::BiPlanar420(BiPlanarVideoFormat::P010),
        3840,
        2160,
    )
    .unwrap()
    else {
        panic!("P010 must yield bi-planar layout");
    };
    assert_eq!(format, BiPlanarVideoFormat::P010);
    assert_eq!(
        (luma.width, luma.height, luma.width_in_bytes),
        (3840, 2160, 7680)
    );
    assert_eq!(luma.vk_format, vk::Format::R16_UNORM);
    assert_eq!(
        luma.cuda_format,
        cu::CUarray_format::CU_AD_FORMAT_UNSIGNED_INT16
    );
    assert_eq!(
        (chroma.width, chroma.height, chroma.width_in_bytes),
        (1920, 1080, 7680)
    );
    assert_eq!(chroma.vk_format, vk::Format::R16G16_UNORM);

    let PlaneLayout::Packed(rgba) =
        plane_layout_for_format(VideoFrameFormat::Packed(PackedVideoFormat::Rgba8), 63, 31)
            .unwrap()
    else {
        panic!("RGBA8 must yield packed layout");
    };
    assert_eq!(
        (rgba.width, rgba.height, rgba.width_in_bytes),
        (63, 31, 252)
    );
    assert_eq!(rgba.vk_format, vk::Format::R8G8B8A8_SRGB);
    assert_eq!(rgba.cuda_channels, 4);

    // Zero and odd 4:2:0 dimensions must be rejected before touching Vulkan/CUDA.
    assert!(
        plane_layout_for_format(
            VideoFrameFormat::BiPlanar420(BiPlanarVideoFormat::Nv12),
            63,
            32
        )
        .is_err()
    );
    assert!(
        plane_layout_for_format(
            VideoFrameFormat::BiPlanar420(BiPlanarVideoFormat::P010),
            64,
            31
        )
        .is_err()
    );
    assert!(
        plane_layout_for_format(VideoFrameFormat::Packed(PackedVideoFormat::Bgra8), 0, 32).is_err()
    );
}

fn open_test_vulkan_external_memory_device(
    label: &'static str,
) -> Option<(wgpu::Instance, wgpu::Adapter, wgpu::Device, wgpu::Queue)> {
    let mut instance_desc = wgpu::InstanceDescriptor::new_without_display_handle();
    instance_desc.backends = wgpu::Backends::VULKAN;
    let instance = wgpu::Instance::new(instance_desc);
    let adapter =
        block_on_simple(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
    let descriptor = wgpu::DeviceDescriptor {
        label: Some(label),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::downlevel_defaults(),
        ..Default::default()
    };
    let (device, queue) = unsafe {
        let hal = adapter.as_hal::<wgpu::hal::api::Vulkan>()?;
        let ext_fd = ash::khr::external_memory_fd::NAME;
        if !hal
            .physical_device_capabilities()
            .supports_extension(ext_fd)
        {
            return None;
        }
        let opened = hal
            .open_with_callback(
                descriptor.required_features,
                &descriptor.required_limits,
                &descriptor.memory_hints,
                Some(Box::new(move |args| {
                    if !args.extensions.contains(&ext_fd) {
                        args.extensions.push(ext_fd);
                    }
                })),
            )
            .ok()?;
        adapter.create_device_from_hal(opened, &descriptor).ok()?
    };
    Some((instance, adapter, device, queue))
}

fn block_on_simple<F: std::future::Future>(future: F) -> F::Output {
    use std::task::{Context, Poll, Waker};
    let mut cx = Context::from_waker(Waker::noop());
    let mut future = std::pin::pin!(future);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }
        std::thread::yield_now();
    }
}

#[test]
fn vulkan_opaque_fd_plane_export_and_external_barriers_work_on_real_vulkan_device() {
    let Some((instance, adapter, device, queue)) =
        open_test_vulkan_external_memory_device("cuda-vulkan-opaque-fd-test")
    else {
        assert!(
            !crate::platform::linux::require_gpu_video_tests(),
            "NEOMACS_REQUIRE_GPU_VIDEO_TESTS is set, but no headless Vulkan adapter with VK_KHR_external_memory_fd is available"
        );
        eprintln!(
            "skipping CUDA-Vulkan OPAQUE_FD test: no headless Vulkan adapter with VK_KHR_external_memory_fd"
        );
        return;
    };

    let (vendor_id, _uuid) = query_vulkan_external_memory_identity(&device)
        .expect("VK_KHR_external_memory_fd test device must expose Vulkan 1.1 UUID");
    if vendor_id != super::NVIDIA_PCI_VENDOR_ID {
        assert!(
            matches!(
                probe_cuda_vulkan_support(&device, &queue),
                LinuxCudaVulkanSupport::Unavailable
            ),
            "non-NVIDIA Vulkan adapters must return Unavailable without loading CUDA"
        );
    }

    let PlaneLayout::BiPlanar {
        luma: luma_spec,
        chroma: chroma_spec,
        format,
    } = plane_layout_for_format(
        VideoFrameFormat::BiPlanar420(BiPlanarVideoFormat::Nv12),
        64,
        32,
    )
    .unwrap()
    else {
        unreachable!()
    };

    let (luma_tex, luma_res, luma_fd, luma_size) =
        create_exported_vulkan_plane(&device, &queue, luma_spec)
            .expect("exporting NV12 luma plane via OPAQUE_FD must succeed");
    let (chroma_tex, chroma_res, chroma_fd, chroma_size) =
        create_exported_vulkan_plane(&device, &queue, chroma_spec)
            .expect("exporting NV12 chroma plane via OPAQUE_FD must succeed");

    assert!(luma_size >= 64 * 32);
    assert!(chroma_size >= 32 * 16 * 2);
    assert!(unsafe { libc::fcntl(luma_fd.as_raw_fd(), libc::F_GETFD) } >= 0);
    assert!(unsafe { libc::fcntl(chroma_fd.as_raw_fd(), libc::F_GETFD) } >= 0);

    // Prepare bi-planar wgpu views/bind-group using the exact production path.
    let packed_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("test packed layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor::default());
    let resources = VideoSamplingResources::new(&device, &packed_layout, &sampler);
    let gpu = GpuVideoContext::with_sampling_resources(
        device.clone(),
        queue.clone(),
        resources,
        GpuGeneration::INITIAL,
        VideoWake::noop(),
    );
    let prepared = gpu
        .prepare_bi_planar_textures(
            luma_tex,
            chroma_tex,
            format,
            VideoColorimetry::BT709_LIMITED,
            VideoGeometry::packed(64, 32),
        )
        .expect("prepare_bi_planar_textures must accept OPAQUE_FD-backed NV12 planes");

    // Exercise EXTERNAL -> graphics acquire and graphics -> EXTERNAL release.
    let planes = vec![Arc::clone(&luma_res), Arc::clone(&chroma_res)];
    let luma_weak = Arc::downgrade(&luma_res);
    let chroma_weak = Arc::downgrade(&chroma_res);
    acquire_external_planes(planes.clone(), &queue)
        .expect("VK_QUEUE_FAMILY_EXTERNAL acquire must succeed");

    let release = ExternalPlanesRelease(planes);
    let mut release_encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("test CUDA-Vulkan release"),
    });
    release.record(&device, &mut release_encoder);
    queue.submit(std::iter::once(release_encoder.finish()));

    drop(release);
    drop(prepared);
    drop(gpu);
    drop(luma_res);
    drop(chroma_res);
    drop(luma_fd);
    drop(chroma_fd);

    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    assert!(luma_weak.upgrade().is_none());
    assert!(chroma_weak.upgrade().is_none());

    drop(queue);
    drop(device);
    drop(adapter);
    drop(instance);
    eprintln!("GPU_TEST_RAN: cuda_vulkan_opaque_fd_export_and_external_barriers");
}
