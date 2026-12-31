use std::sync::Arc;

use super::*;

fn real_device() -> (Arc<wgpu::Device>, Arc<wgpu::Queue>) {
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .expect("the styled-border tests require a real wgpu adapter");
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("styled-borders-test"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: Default::default(),
        experimental_features: wgpu::ExperimentalFeatures::disabled(),
        trace: wgpu::Trace::Off,
        default_queue: Default::default(),
    }))
    .expect("styled-borders test device");
    (Arc::new(device), Arc::new(queue))
}

fn inputs(device: &wgpu::Device) -> StyledBorderInputs {
    super::super::RenderPipelineSet::compile(device, wgpu::TextureFormat::Bgra8UnormSrgb)
        .styled_borders
}

/// Both styled pipelines compile with every border style and validate
/// against the layout the startup pipelines share.
#[test]
fn styled_border_pipelines_compile_and_validate() {
    let (device, _queue) = real_device();
    let inputs = inputs(&device);
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let _pipelines = inputs.compile();
    let error = pollster::block_on(scope.pop());
    assert!(error.is_none(), "{error:?}");
}

/// Nothing compiles until a styled border is drawn. The first request
/// starts one worker; a second request while it runs starts none. Once the
/// pipelines arrive a styled batch draws with them, and an all-solid batch
/// keeps the startup pipeline.
#[test]
fn styled_pipelines_compile_on_first_request_and_then_draw_styled_batches() {
    let (device, _queue) = real_device();
    let solid_set =
        super::super::RenderPipelineSet::compile(&device, wgpu::TextureFormat::Bgra8UnormSrgb);
    let solid = &solid_set.pipelines.rounded_rect;
    let mut borders = StyledBorders::new(inputs(&device));
    assert!(matches!(borders, StyledBorders::Idle(_)));
    for clip in [BorderClip::Unclipped, BorderClip::CornerStencil] {
        assert!(std::ptr::eq(
            borders.batch_pipeline(solid, true, clip),
            solid
        ));
    }

    assert_eq!(borders.request(), StyledAvailability::Pending);
    assert!(matches!(borders, StyledBorders::Compiling(_)));
    assert_eq!(borders.request(), StyledAvailability::Pending);
    assert!(matches!(borders, StyledBorders::Compiling(_)));
    // Still compiling or just arrived: a styled batch draws solid until polled.
    assert!(std::ptr::eq(
        borders.batch_pipeline(solid, true, BorderClip::Unclipped),
        solid
    ));

    borders.wait();
    assert!(matches!(borders, StyledBorders::Ready(_)));
    assert_eq!(borders.request(), StyledAvailability::Ready);
    let unclipped = borders.batch_pipeline(solid, true, BorderClip::Unclipped);
    let stencil = borders.batch_pipeline(solid, true, BorderClip::CornerStencil);
    assert!(!std::ptr::eq(unclipped, solid));
    assert!(!std::ptr::eq(stencil, solid));
    assert!(!std::ptr::eq(unclipped, stencil));
    assert!(std::ptr::eq(
        borders.batch_pipeline(solid, false, BorderClip::Unclipped),
        solid
    ));
}

/// A worker that stops without pipelines (a validation panic) leaves styled
/// borders solid for good: no second worker is started.
#[test]
fn a_worker_that_stops_without_pipelines_leaves_borders_solid() {
    let (device, _queue) = real_device();
    let solid_set =
        super::super::RenderPipelineSet::compile(&device, wgpu::TextureFormat::Bgra8UnormSrgb);
    let solid = &solid_set.pipelines.rounded_rect;
    let (sender, receiver) = std::sync::mpsc::sync_channel::<StyledBorderPipelines>(1);
    drop(sender);
    let mut borders = StyledBorders::Compiling(receiver);
    borders.poll();
    assert!(matches!(borders, StyledBorders::Unavailable));
    assert_eq!(borders.request(), StyledAvailability::Unavailable);
    assert!(matches!(borders, StyledBorders::Unavailable));
    assert!(std::ptr::eq(
        borders.batch_pipeline(solid, true, BorderClip::Unclipped),
        solid
    ));
}

/// A styled batch asks for another frame while its pipelines compile (that
/// frame swaps the solid stand-in for the style) and once they are compiled
/// (the style animates). When they can never exist it asks for nothing, so a
/// failed compile cannot keep the renderer drawing frames forever. A solid
/// batch never asks.
#[test]
fn a_styled_batch_asks_for_frames_unless_its_pipelines_are_unavailable() {
    let (device, queue) = real_device();
    let set =
        super::super::RenderPipelineSet::compile(&device, wgpu::TextureFormat::Rgba8UnormSrgb);
    let mut renderer = super::super::WgpuRenderer::with_pipelines_and_image_decoder(
        Arc::clone(&device),
        queue,
        set,
        64,
        32,
        1.0,
        crate::ImageDecoder::new(),
    );

    renderer.prepare_box_border_batch(false);
    assert!(
        !renderer.fx.has_animated_borders,
        "a solid batch asks for nothing"
    );
    assert!(matches!(renderer.styled_borders, StyledBorders::Idle(_)));

    renderer.prepare_box_border_batch(true);
    assert!(
        renderer.fx.has_animated_borders,
        "a styled batch drawn solid must ask for the frame that draws its style"
    );

    renderer.wait_for_pending_pipelines();
    renderer.fx.has_animated_borders = false;
    renderer.prepare_box_border_batch(true);
    assert!(
        renderer.fx.has_animated_borders,
        "a compiled styled border animates"
    );

    renderer.fx.has_animated_borders = false;
    renderer.styled_borders = StyledBorders::Unavailable;
    renderer.prepare_box_border_batch(true);
    assert!(
        !renderer.fx.has_animated_borders,
        "unavailable pipelines must not keep the renderer drawing frames"
    );
}

/// `prepare_box_border_batch` decides whether a box border asks for another
/// frame, so the decision can depend on the styled pipelines' availability.
/// A draw path that set `has_animated_borders` itself would ask for frames
/// even when they can never exist, so no other renderer code sets it.
#[test]
fn only_prepare_box_border_batch_asks_for_frames_for_box_borders() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/renderer");
    let mut setters = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("renderer sources") {
        let path = entry.expect("renderer source entry").path();
        if path.extension().is_none_or(|extension| extension != "rs") {
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("renderer source");
        for (index, line) in source.lines().enumerate() {
            let code = line.split("//").next().unwrap_or_default();
            if code.contains("has_animated_borders = true")
                || code.contains("has_animated_borders |=")
            {
                let file = path.file_name().expect("file name").to_string_lossy();
                setters.push(format!("{file}:{}", index + 1));
            }
        }
    }
    assert_eq!(
        setters.len(),
        1,
        "only prepare_box_border_batch (renderer/mod.rs) may set has_animated_borders: {setters:?}"
    );
    assert!(setters[0].starts_with("mod.rs:"), "{setters:?}");
}
