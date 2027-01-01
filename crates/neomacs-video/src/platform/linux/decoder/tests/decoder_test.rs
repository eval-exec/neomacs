use super::{
    DmaBufMemoryLayout, DmaDrmNegotiation, LinuxDmaBufSupport, NativeVideoFormatSupport,
    ParsedDrmFormat, PipelineDrmIdentity, PipelineDrmTopology, advertise_required_video_meta,
    classify_pipeline_error, decoder_kind_from_factory_class, dma_buf_compositor_import,
    frame_format_from_fourcc, missing_video_plugin, preferred_sink_caps,
    reject_incomplete_fallback_at_eos, rejected_dma_drm_format, request_linear_fallback,
    retain_unready_decoder_writes, rotation_from_gstreamer_tag,
};
use crate::backend::{DecoderOutputGeneration, DecoderReconfiguration};
use crate::sampling::LinuxDrmDevice;
use crate::{
    FrameImportPolicy, LoopMode, MissingVideoPlugin, MissingVideoPlugins, VideoCommandError,
    VideoCompositorImport, VideoDecoderKind, VideoInstallerHint, VideoRotation,
};
use std::num::NonZeroU32;
use std::sync::atomic::AtomicBool;

#[test]
fn gstreamer_factory_classification_requires_explicit_hardware_evidence() {
    assert_eq!(
        decoder_kind_from_factory_class("Codec/Decoder/Video/Hardware"),
        VideoDecoderKind::Hardware
    );
    assert_eq!(
        decoder_kind_from_factory_class("Codec/Decoder/Video"),
        VideoDecoderKind::Software
    );
    assert_eq!(
        decoder_kind_from_factory_class("Codec/Parser/Video"),
        VideoDecoderKind::Unknown
    );
}

#[test]
fn appsink_allocation_query_advertises_required_video_metadata() {
    gstreamer::init().unwrap();
    let mut query = gstreamer::query::Allocation::new(None, true);

    advertise_required_video_meta(&mut query);

    assert!(
        query
            .find_allocation_meta::<gstreamer_video::VideoMeta>()
            .is_some()
    );
}

#[test]
fn finite_loop_count_means_additional_replays() {
    let mut mode = LoopMode::Count(NonZeroU32::new(2).unwrap());
    assert!(mode.consume_replay());
    assert_eq!(mode, LoopMode::Count(NonZeroU32::new(1).unwrap()));
    assert!(mode.consume_replay());
    assert_eq!(mode, LoopMode::Off);
    assert!(!mode.consume_replay());
}

#[test]
fn missing_plugin_diagnostics_win_over_the_generic_pipeline_error() {
    let plugins = MissingVideoPlugins::new(MissingVideoPlugin::new(
        "H.264 decoder",
        Some(VideoInstallerHint::gstreamer(
            "gstreamer|1.0|neomacs|H.264 decoder|decoder-video/x-h264",
        )),
    ));

    assert_eq!(
        classify_pipeline_error(
            Some(plugins.clone()),
            "streaming stopped, reason not-linked"
        ),
        VideoCommandError::MissingPlugins { plugins }
    );
}

#[test]
fn gstreamer_missing_plugin_messages_preserve_the_installer_token() {
    gstreamer::init().unwrap();
    let caps = gstreamer::Caps::builder("video/x-neomacs-test-codec").build();
    let source = gstreamer::ElementFactory::make("fakesrc").build().unwrap();
    let message = gstreamer_pbutils::MissingPluginMessage::builder_for_decoder(&caps)
        .src(&source)
        .build();

    let plugin = missing_video_plugin(&message).expect("recognize GStreamer pbutils message");
    assert!(!plugin.description().is_empty());
    assert!(matches!(
        plugin.installer_hint(),
        Some(VideoInstallerHint::GStreamer { detail })
            if detail.contains("video/x-neomacs-test-codec")
    ));
}

#[test]
fn dmabuf_plane_memory_layout_accepts_shared_or_complete_descriptors_only() {
    let shared = DmaBufMemoryLayout::classify(1, 3).unwrap();
    assert_eq!(shared.memory_index(0), 0);
    assert_eq!(shared.memory_index(2), 0);

    let per_plane = DmaBufMemoryLayout::classify(3, 3).unwrap();
    assert_eq!(per_plane.memory_index(0), 0);
    assert_eq!(per_plane.memory_index(2), 2);

    assert!(DmaBufMemoryLayout::classify(2, 3).is_err());
}

#[test]
fn dmabuf_wait_requires_every_memory_object_to_finish() {
    let mut pending = vec![
        libc::pollfd {
            fd: 11,
            events: libc::POLLIN,
            revents: libc::POLLIN,
        },
        libc::pollfd {
            fd: 12,
            events: libc::POLLIN,
            revents: 0,
        },
    ];

    assert!(!retain_unready_decoder_writes(&mut pending).unwrap());
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].fd, 12);

    pending[0].revents = libc::POLLIN;
    assert!(retain_unready_decoder_writes(&mut pending).unwrap());
    assert!(pending.is_empty());
}

#[test]
fn packed_dmabuf_fallback_retains_its_srgb_contract() {
    gstreamer::init().unwrap();
    let caps = preferred_sink_caps(
        FrameImportPolicy::AllowCpuUpload,
        LinuxDmaBufSupport::Available(NativeVideoFormatSupport {
            nv12: true,
            p010: true,
        }),
        None,
        DmaDrmNegotiation::Preferred,
    );

    assert_eq!(caps.size(), 4);
    assert!(
        caps.structure(0)
            .unwrap()
            .get::<String>("colorimetry")
            .is_err()
    );
    assert_eq!(
        caps.structure(2)
            .unwrap()
            .get::<String>("colorimetry")
            .unwrap(),
        "sRGB"
    );
    assert_eq!(
        caps.structure(3)
            .unwrap()
            .get::<String>("colorimetry")
            .unwrap(),
        "sRGB"
    );
}

#[test]
fn sink_caps_accept_modifier_bearing_dma_drm_then_validate_the_sample() {
    gstreamer::init().unwrap();
    let caps = preferred_sink_caps(
        FrameImportPolicy::AllowGpuBlit,
        LinuxDmaBufSupport::Available(NativeVideoFormatSupport {
            nv12: true,
            p010: false,
        }),
        None,
        DmaDrmNegotiation::Preferred,
    );
    assert_eq!(
        caps.structure(0).unwrap().get::<String>("format").unwrap(),
        "DMA_DRM"
    );
    let legacy_formats = caps
        .structure(1)
        .unwrap()
        .get::<gstreamer::List>("format")
        .unwrap();
    let legacy_formats: Vec<_> = legacy_formats
        .iter()
        .map(|format| format.get::<String>().unwrap())
        .collect();

    assert_eq!(legacy_formats, ["NV12"]);
    assert_eq!(caps.size(), 3);

    let fallback_caps = preferred_sink_caps(
        FrameImportPolicy::AllowGpuBlit,
        LinuxDmaBufSupport::Available(NativeVideoFormatSupport {
            nv12: true,
            p010: false,
        }),
        None,
        DmaDrmNegotiation::LinearFallback,
    );
    assert_eq!(fallback_caps.size(), 2);
    assert!(
        fallback_caps
            .iter()
            .all(|structure| structure.get::<String>("format").as_deref() != Ok("DMA_DRM"))
    );

    let all_native_formats = preferred_sink_caps(
        FrameImportPolicy::AllowGpuBlit,
        LinuxDmaBufSupport::Available(NativeVideoFormatSupport {
            nv12: true,
            p010: true,
        }),
        None,
        DmaDrmNegotiation::Preferred,
    );
    assert_eq!(
        all_native_formats
            .structure(0)
            .unwrap()
            .get::<String>("format")
            .unwrap(),
        "DMA_DRM"
    );
    assert!(
        all_native_formats
            .structure(0)
            .unwrap()
            .get::<String>("drm-format")
            .is_err()
    );
    assert_eq!(all_native_formats.size(), 3);

    let packed_only = preferred_sink_caps(
        FrameImportPolicy::AllowGpuBlit,
        LinuxDmaBufSupport::Available(NativeVideoFormatSupport {
            nv12: false,
            p010: false,
        }),
        None,
        DmaDrmNegotiation::Preferred,
    );
    assert_eq!(packed_only.size(), 1);
    assert_eq!(
        packed_only
            .structure(0)
            .unwrap()
            .get::<String>("colorimetry")
            .unwrap(),
        "sRGB"
    );

    let unavailable_playback = preferred_sink_caps(
        FrameImportPolicy::PLAYBACK_DEFAULT,
        LinuxDmaBufSupport::Unavailable,
        None,
        DmaDrmNegotiation::Preferred,
    );
    assert_eq!(unavailable_playback.size(), 1);
    assert!(
        !unavailable_playback
            .features(0)
            .is_some_and(|features| features.contains("memory:DMABuf")),
        "software renderers without DMA-BUF support must negotiate system memory directly"
    );
    assert_eq!(
        unavailable_playback
            .structure(0)
            .unwrap()
            .get::<String>("colorimetry")
            .unwrap(),
        "sRGB"
    );

    let playback_fallback = preferred_sink_caps(
        FrameImportPolicy::PLAYBACK_DEFAULT,
        LinuxDmaBufSupport::Available(NativeVideoFormatSupport {
            nv12: true,
            p010: false,
        }),
        None,
        DmaDrmNegotiation::LinearFallback,
    );
    assert_eq!(playback_fallback.size(), 1);
    assert!(
        !playback_fallback
            .features(0)
            .is_some_and(|features| features.contains("memory:DMABuf")),
        "PLAYBACK_DEFAULT fallback after DMA_DRM rejection must drop cleanly to system memory"
    );
}

#[test]
fn modifier_caps_reject_unsupported_fourcc_for_one_bounded_renegotiation() {
    gstreamer::init().unwrap();
    let caps = |drm_format: &str| {
        gstreamer::Caps::builder("video/x-raw")
            .features(["memory:DMABuf"])
            .field("format", "DMA_DRM")
            .field("drm-format", drm_format)
            .build()
    };
    let nv12_only = NativeVideoFormatSupport {
        nv12: true,
        p010: false,
    };

    assert_eq!(
        rejected_dma_drm_format(&caps("NV12:0x0100000000000002"), nv12_only).unwrap(),
        None
    );
    assert_eq!(
        rejected_dma_drm_format(&caps("P010:0x0100000000000002"), nv12_only).unwrap(),
        Some("P010:0x0100000000000002".to_owned())
    );
    assert_eq!(
        rejected_dma_drm_format(&caps("YUYV:0x0100000000000002"), nv12_only).unwrap(),
        Some("YUYV:0x0100000000000002".to_owned())
    );
}

#[test]
fn import_rejection_has_one_generation_checked_fallback() {
    let requested = AtomicBool::new(false);

    assert_eq!(
        request_linear_fallback(&requested, DecoderOutputGeneration::INITIAL),
        DecoderReconfiguration::Applied {
            generation: DecoderOutputGeneration::INITIAL.next(),
        }
    );
    assert_eq!(
        request_linear_fallback(&requested, DecoderOutputGeneration::INITIAL),
        DecoderReconfiguration::Superseded,
        "a queued frame from the old output generation must not consume another retry"
    );
    assert_eq!(
        request_linear_fallback(&requested, DecoderOutputGeneration::INITIAL.next()),
        DecoderReconfiguration::Unsupported,
        "failure of the explicit fallback tier is terminal"
    );
}

#[test]
fn end_of_stream_cannot_bypass_an_incomplete_fallback() {
    let pending = Some(std::time::Instant::now() + std::time::Duration::from_secs(2));

    assert!(reject_incomplete_fallback_at_eos(false, pending).is_ok());
    assert!(reject_incomplete_fallback_at_eos(true, None).is_ok());
    assert!(reject_incomplete_fallback_at_eos(true, pending).is_err());
}

#[test]
fn dma_drm_caps_parser_accepts_linear_and_modified_supported_formats() {
    assert_eq!(
        ParsedDrmFormat::parse("NV12").unwrap(),
        ParsedDrmFormat {
            fourcc: 0x3231_564e,
            modifier: 0,
        }
    );
    assert_eq!(
        ParsedDrmFormat::parse("P010:0x0100000000000002").unwrap(),
        ParsedDrmFormat {
            fourcc: 0x3031_3050,
            modifier: 0x0100_0000_0000_0002,
        }
    );
    assert!(ParsedDrmFormat::parse("YUYV").is_err());
    assert!(ParsedDrmFormat::parse("NV12:not-hex").is_err());
}

#[test]
fn gstreamer_orientation_tag_enters_the_common_sampling_transform() {
    assert_eq!(
        rotation_from_gstreamer_tag("rotate-90"),
        VideoRotation::Clockwise90
    );
    assert_eq!(
        rotation_from_gstreamer_tag("rotate-270"),
        VideoRotation::Clockwise270
    );
    assert_eq!(
        rotation_from_gstreamer_tag("flip-rotate-90"),
        VideoRotation::None,
        "mirrored orientation must not be mislabeled as a pure rotation"
    );
}

#[test]
fn dmabuf_import_is_direct_when_adapter_topology_has_no_known_conflict() {
    let renderer = LinuxDrmDevice::from_device_numbers(226, 128);
    let same_decoder = LinuxDrmDevice::from_device_numbers(226, 128);
    let other_decoder = LinuxDrmDevice::from_device_numbers(226, 129);

    assert_eq!(
        dma_buf_compositor_import(
            Some(renderer),
            PipelineDrmTopology {
                decoder: PipelineDrmIdentity::Single(same_decoder),
                surface_path: PipelineDrmIdentity::Single(same_decoder),
                inspection_failed: false,
            },
        )
        .unwrap(),
        VideoCompositorImport::BorrowedNativeSurface,
        "upstream processing does not turn a direct DMA-BUF import into a compositor blit"
    );
    assert!(
        dma_buf_compositor_import(
            Some(renderer),
            PipelineDrmTopology {
                decoder: PipelineDrmIdentity::Single(other_decoder),
                surface_path: PipelineDrmIdentity::Single(other_decoder),
                inspection_failed: false,
            },
        )
        .is_err(),
        "a proven cross-adapter DMA-BUF must not be imported by the renderer"
    );
    assert!(
        dma_buf_compositor_import(
            Some(renderer),
            PipelineDrmTopology {
                decoder: PipelineDrmIdentity::Conflict,
                surface_path: PipelineDrmIdentity::Conflict,
                inspection_failed: false,
            },
        )
        .is_err(),
        "a pipeline that reports multiple DRM devices is a proven conflict"
    );
    assert_eq!(
        dma_buf_compositor_import(Some(renderer), PipelineDrmTopology::UNKNOWN).unwrap(),
        VideoCompositorImport::BorrowedNativeSurface,
        "unknown decoder provenance does not invent a compositor blit"
    );
    assert_eq!(
        dma_buf_compositor_import(
            None,
            PipelineDrmTopology {
                decoder: PipelineDrmIdentity::Single(same_decoder),
                surface_path: PipelineDrmIdentity::Single(same_decoder),
                inspection_failed: false,
            },
        )
        .unwrap(),
        VideoCompositorImport::BorrowedNativeSurface,
        "the importer must report the operation it actually completes"
    );

    assert!(
        dma_buf_compositor_import(
            Some(renderer),
            PipelineDrmTopology {
                decoder: PipelineDrmIdentity::Single(same_decoder),
                surface_path: PipelineDrmIdentity::Conflict,
                inspection_failed: false,
            },
        )
        .is_err(),
        "a same-GPU decoder cannot hide a cross-GPU packed-surface producer"
    );
    assert!(
        dma_buf_compositor_import(
            Some(renderer),
            PipelineDrmTopology {
                decoder: PipelineDrmIdentity::Single(same_decoder),
                surface_path: PipelineDrmIdentity::Single(same_decoder),
                inspection_failed: true,
            },
        )
        .is_err(),
        "an incomplete topology inspection must fail closed"
    );
}

#[test]
fn non_drm_character_devices_are_not_physical_gpu_identities() {
    assert!(LinuxDrmDevice::from_path(std::path::Path::new("/dev/null")).is_none());
}

#[test]
fn opaque_xrgb_dmabufs_do_not_enter_the_alpha_sampling_pipeline() {
    assert_eq!(
        frame_format_from_fourcc(0x3432_5241).unwrap(),
        crate::VideoFrameFormat::Packed(crate::PackedVideoFormat::Bgra8)
    );
    assert_eq!(
        frame_format_from_fourcc(0x3432_4241).unwrap(),
        crate::VideoFrameFormat::Packed(crate::PackedVideoFormat::Rgba8)
    );
    assert_eq!(
        frame_format_from_fourcc(0x3231_564e).unwrap(),
        crate::VideoFrameFormat::BiPlanar420(crate::BiPlanarVideoFormat::Nv12)
    );
    assert_eq!(
        frame_format_from_fourcc(0x3031_3050).unwrap(),
        crate::VideoFrameFormat::BiPlanar420(crate::BiPlanarVideoFormat::P010)
    );
    assert!(frame_format_from_fourcc(0x3432_5258).is_err());
    assert!(frame_format_from_fourcc(0x3432_4258).is_err());
}

#[test]
fn frame_pts_follows_stream_time_at_open_and_after_seek() {
    use gstreamer::{ClockTime, FormattedSegment};

    gstreamer::init().unwrap();
    let mut segment = FormattedSegment::<ClockTime>::new();
    // Two frames of composition offset at 25 fps are not playback delay.
    segment.set_start(ClockTime::from_mseconds(80));
    let caps = gstreamer::Caps::builder("video/x-raw")
        .field("format", "RGBA")
        .field("width", 2i32)
        .field("height", 2i32)
        .field("framerate", gstreamer::Fraction::new(25, 1))
        .build();
    let pts = |segment: &FormattedSegment<ClockTime>, ms| {
        let mut buffer = gstreamer::Buffer::with_size(16).unwrap();
        buffer
            .get_mut()
            .unwrap()
            .set_pts(ClockTime::from_mseconds(ms));
        let sample = gstreamer::Sample::builder()
            .buffer(&buffer)
            .caps(&caps)
            .segment(segment)
            .build();
        let super::DecodeSampleOutcome::Frame(frame) = super::decode_sample(
            &mut None,
            sample,
            &std::sync::atomic::AtomicBool::new(false),
            crate::PlaybackEpoch::INITIAL,
            DecoderOutputGeneration::INITIAL,
            VideoRotation::None,
            FrameImportPolicy::AllowCpuUpload,
            None,
            PipelineDrmTopology::UNKNOWN,
            VideoDecoderKind::Software,
        )
        .unwrap() else {
            panic!("expected decoded RGBA frame");
        };
        assert!(
            frame.lease._sample.is_none(),
            "CPU copy must release the GStreamer sample immediately"
        );
        frame.timing.pts.as_nanos()
    };
    assert_eq!(pts(&segment, 80), 0);
    assert_eq!(pts(&segment, 120), 40_000_000);

    // Stream time, unlike running time, retains the seek position.
    segment.set_start(ClockTime::from_mseconds(2080));
    segment.set_time(ClockTime::from_seconds(2));
    assert_eq!(pts(&segment, 2080), 2_000_000_000);
}

#[test]
fn h264_mp4_opens_and_decodes_on_linux_gstreamer() {
    use super::GstreamerDecoder;
    use crate::backend::{BackendEvent, DecoderBackend};
    use crate::{InitialPlayback, VideoCommand, VideoServiceRequest, VideoSource, VideoWake};
    use gstreamer::prelude::*;
    use neomacs_display_protocol::types::VideoId;
    use std::time::{Duration, Instant};

    gstreamer::init().unwrap();
    if gstreamer::ElementFactory::find("x264enc").is_none()
        || gstreamer::ElementFactory::find("mp4mux").is_none()
    {
        return;
    }

    let tmp_path = std::env::temp_dir().join(format!(
        "neomacs-video-h264-regression-{}.mp4",
        std::process::id()
    ));
    // Disable B-frame composition offsets so raw PTS and the seek target
    // share a timeline. Keep inter frames to detect key-unit seeks.
    let pipeline = gstreamer::parse::launch(&format!(
        "videotestsrc num-buffers=15 ! video/x-raw,width=320,height=240,framerate=30/1,format=I420 ! x264enc bframes=0 ! mp4mux ! filesink location={}",
        tmp_path.display()
    ))
    .unwrap();
    pipeline.set_state(gstreamer::State::Playing).unwrap();
    let bus = pipeline.bus().unwrap();
    for msg in bus.iter_timed(gstreamer::ClockTime::from_seconds(5)) {
        match msg.view() {
            gstreamer::MessageView::Eos(..) => break,
            gstreamer::MessageView::Error(err) => panic!("generate h264 clip failed: {err:?}"),
            _ => {}
        }
    }
    pipeline.set_state(gstreamer::State::Null).unwrap();

    // Ensure cleanup even if an assertion panics.
    struct TempFileGuard(std::path::PathBuf);
    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = TempFileGuard(tmp_path.clone());

    let run_decode = |policy: FrameImportPolicy, dmabuf_support: LinuxDmaBufSupport| {
        let mut decoder = GstreamerDecoder::new(
            VideoWake::new(|| {}),
            policy,
            None,
            dmabuf_support,
            super::super::cuda_vulkan::LinuxCudaVulkanSupport::Unavailable,
        )
        .unwrap();
        let id = VideoId::new(1);
        decoder
            .command(VideoCommand::Open {
                id,
                source: VideoSource::File(tmp_path.clone()),
                initial_playback: InitialPlayback::Playing,
                loop_mode: LoopMode::Off,
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut opened = false;
        let mut frames = 0usize;
        let mut failure = None;
        while Instant::now() < deadline && frames == 0 && failure.is_none() {
            let events = decoder.service(&VideoServiceRequest::new(Instant::now()));
            for event in events {
                match event {
                    BackendEvent::Opened { .. } => opened = true,
                    BackendEvent::Frame { .. } => frames += 1,
                    BackendEvent::Failed { error, .. } => failure = Some(error),
                    _ => {}
                }
            }
            if frames == 0 && failure.is_none() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        if frames > 0 {
            // Seek within this half-second clip's first GOP. A key-unit seek
            // returns to the start, behind the restored playback clock.
            let target = crate::MediaTime::from_nanos(300_000_000);
            decoder
                .command(VideoCommand::Playback {
                    id,
                    action: crate::PlaybackAction::Seek(target),
                })
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            'seek: loop {
                assert!(Instant::now() < deadline, "no frame after seek");
                for event in decoder.service(&VideoServiceRequest::new(Instant::now())) {
                    match event {
                        BackendEvent::Frame { frame, .. }
                            if frame.timing.epoch > crate::PlaybackEpoch::INITIAL =>
                        {
                            assert!(
                                frame.timing.pts.as_nanos().abs_diff(target.as_nanos())
                                    <= 33_333_334,
                                "seek to {target:?} resumed at {:?}",
                                frame.timing.pts
                            );
                            break 'seek;
                        }
                        BackendEvent::Failed { error, .. } => panic!("seek failed: {error}"),
                        _ => {}
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let _ = decoder.command(VideoCommand::Close { id });
        (opened, frames, failure)
    };

    // Regression for #1422: on software renderers (e.g. llvmpipe, where no DRM
    // DMA-BUF import is available), PERFORMANCE_DEFAULT (AllowGpuBlit) fails
    // negotiation, while PLAYBACK_DEFAULT (AllowCpuUpload) negotiates system
    // memory directly and decodes H.264 cleanly.
    let (perf_opened, perf_frames, perf_failure) = run_decode(
        FrameImportPolicy::PERFORMANCE_DEFAULT,
        LinuxDmaBufSupport::Unavailable,
    );
    assert!(
        !perf_opened && perf_frames == 0 && perf_failure.is_some(),
        "PERFORMANCE_DEFAULT should reject CPU-only software renderer negotiation"
    );

    let (sw_opened, sw_frames, sw_failure) = run_decode(
        FrameImportPolicy::PLAYBACK_DEFAULT,
        LinuxDmaBufSupport::Unavailable,
    );
    assert!(
        sw_opened && sw_frames > 0 && sw_failure.is_none(),
        "PLAYBACK_DEFAULT must open and decode H.264 when DMA-BUF import is unavailable; got opened={sw_opened} frames={sw_frames} failure={sw_failure:?}"
    );

    // Hardware-capable caps under PLAYBACK_DEFAULT must also open and decode
    // cleanly (preferring DMA-BUF when a hardware decoder is available, and
    // falling back to system memory when only a software decoder is usable).
    let (hw_opened, hw_frames, hw_failure) = run_decode(
        FrameImportPolicy::PLAYBACK_DEFAULT,
        LinuxDmaBufSupport::Available(NativeVideoFormatSupport::new(true, true)),
    );
    assert!(
        hw_opened && hw_frames > 0 && hw_failure.is_none(),
        "PLAYBACK_DEFAULT must open and decode H.264 with hardware-capable caps; got opened={hw_opened} frames={hw_frames} failure={hw_failure:?}"
    );
}

#[test]
fn sink_caps_order_dmabuf_then_cuda_memory_then_system_memory_by_policy() {
    gstreamer::init().unwrap();
    let cuda_both = Some(NativeVideoFormatSupport::new(true, true));
    let dmabuf_both = LinuxDmaBufSupport::Available(NativeVideoFormatSupport::new(true, true));

    // AllowCpuUpload with CUDA-Vulkan: 3 DMA-BUF tiers, 2 CUDAMemory tiers, 1 CPU tier.
    let caps = preferred_sink_caps(
        FrameImportPolicy::AllowCpuUpload,
        dmabuf_both,
        cuda_both,
        DmaDrmNegotiation::Preferred,
    );
    assert_eq!(caps.size(), 6);
    assert!(
        caps.features(0)
            .is_some_and(|f| f.contains("memory:DMABuf")),
        "zero-copy DMA-BUF must remain higher priority than CUDA-Vulkan"
    );
    assert!(
        caps.features(3)
            .is_some_and(|f| f.contains("memory:CUDAMemory")),
        "bi-planar CUDAMemory tier must follow DMA-BUF"
    );
    let cuda_biplanar: Vec<_> = caps
        .structure(3)
        .unwrap()
        .get::<gstreamer::List>("format")
        .unwrap()
        .iter()
        .map(|v| v.get::<String>().unwrap())
        .collect();
    assert_eq!(cuda_biplanar, ["P010_10LE", "NV12"]);
    assert!(
        caps.features(4)
            .is_some_and(|f| f.contains("memory:CUDAMemory"))
    );
    assert_eq!(
        caps.structure(4)
            .unwrap()
            .get::<String>("colorimetry")
            .unwrap(),
        "sRGB"
    );
    assert!(
        !caps
            .features(5)
            .is_some_and(|f| f.contains("memory:CUDAMemory") || f.contains("memory:DMABuf")),
        "system memory must remain lowest priority"
    );

    // RequireDirectSurface forbids GpuBlit, so CUDAMemory must never be advertised.
    let strict = preferred_sink_caps(
        FrameImportPolicy::RequireDirectSurface,
        dmabuf_both,
        cuda_both,
        DmaDrmNegotiation::Preferred,
    );
    assert_eq!(strict.size(), 3);
    assert!(
        (0..strict.size()).all(|idx| {
            !strict
                .features(idx)
                .is_some_and(|f| f.contains("memory:CUDAMemory"))
        }),
        "RequireDirectSurface must not advertise memory:CUDAMemory"
    );

    // LinearFallback under AllowCpuUpload drops both DMA-BUF and CUDAMemory to system memory.
    let fallback = preferred_sink_caps(
        FrameImportPolicy::AllowCpuUpload,
        dmabuf_both,
        cuda_both,
        DmaDrmNegotiation::LinearFallback,
    );
    assert_eq!(fallback.size(), 1);
    assert!(
        !fallback
            .features(0)
            .is_some_and(|f| f.contains("memory:CUDAMemory") || f.contains("memory:DMABuf"))
    );
}

#[test]
fn cuda_memory_sample_respects_import_policy_and_cpu_fallback() {
    gstreamer::init().unwrap();
    let caps = gstreamer::Caps::builder("video/x-raw")
        .features(["memory:CUDAMemory"])
        .field("format", "NV12")
        .field("width", 64i32)
        .field("height", 32i32)
        .field("framerate", gstreamer::Fraction::new(30, 1))
        .build();
    let make_sample = || {
        let buffer = gstreamer::Buffer::with_size(64 * 32 * 3 / 2).unwrap();
        gstreamer::Sample::builder()
            .buffer(&buffer)
            .caps(&caps)
            .build()
    };

    // Strict RequireDirectSurface rejects CUDAMemory outright.
    let err = super::decode_sample(
        &mut None,
        make_sample(),
        &std::sync::atomic::AtomicBool::new(false),
        crate::PlaybackEpoch::INITIAL,
        DecoderOutputGeneration::INITIAL,
        VideoRotation::None,
        FrameImportPolicy::RequireDirectSurface,
        None,
        PipelineDrmTopology::UNKNOWN,
        VideoDecoderKind::Hardware,
    );
    assert!(err.is_err());

    // AllowCpuUpload with no active CUDA bridge requests clean CPU fallback.
    let outcome = super::decode_sample(
        &mut None,
        make_sample(),
        &std::sync::atomic::AtomicBool::new(false),
        crate::PlaybackEpoch::INITIAL,
        DecoderOutputGeneration::INITIAL,
        VideoRotation::None,
        FrameImportPolicy::AllowCpuUpload,
        None,
        PipelineDrmTopology::UNKNOWN,
        VideoDecoderKind::Hardware,
    )
    .unwrap();
    assert!(matches!(
        outcome,
        super::DecodeSampleOutcome::RequestCpuFallback(_)
    ));

    // AllowGpuBlit with no active CUDA bridge fails instead of silently falling back to CPU.
    let err = super::decode_sample(
        &mut None,
        make_sample(),
        &std::sync::atomic::AtomicBool::new(false),
        crate::PlaybackEpoch::INITIAL,
        DecoderOutputGeneration::INITIAL,
        VideoRotation::None,
        FrameImportPolicy::AllowGpuBlit,
        None,
        PipelineDrmTopology::UNKNOWN,
        VideoDecoderKind::Hardware,
    );
    assert!(err.is_err());
}
