use super::*;

fn real_device() -> wgpu::Device {
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .expect("the styled-border tests require a real wgpu adapter");
    let (device, _queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("styled-borders-test"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: Default::default(),
        experimental_features: wgpu::ExperimentalFeatures::disabled(),
        trace: wgpu::Trace::Off,
    }))
    .expect("styled-borders test device");
    device
}

fn inputs(device: &wgpu::Device) -> StyledBorderInputs {
    super::super::RenderPipelineSet::compile(device, wgpu::TextureFormat::Bgra8UnormSrgb)
        .styled_borders
}

/// Both styled pipelines compile with every border style and validate
/// against the layout the startup pipelines share.
#[test]
fn styled_border_pipelines_compile_and_validate() {
    let device = real_device();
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
    let device = real_device();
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

    borders.request();
    assert!(matches!(borders, StyledBorders::Compiling(_)));
    borders.request();
    assert!(matches!(borders, StyledBorders::Compiling(_)));
    // Still compiling or just arrived: a styled batch draws solid until polled.
    assert!(std::ptr::eq(
        borders.batch_pipeline(solid, true, BorderClip::Unclipped),
        solid
    ));

    borders.wait();
    assert!(matches!(borders, StyledBorders::Ready(_)));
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
    let device = real_device();
    let solid_set =
        super::super::RenderPipelineSet::compile(&device, wgpu::TextureFormat::Bgra8UnormSrgb);
    let solid = &solid_set.pipelines.rounded_rect;
    let (sender, receiver) = std::sync::mpsc::sync_channel::<StyledBorderPipelines>(1);
    drop(sender);
    let mut borders = StyledBorders::Compiling(receiver);
    borders.poll();
    assert!(matches!(borders, StyledBorders::Unavailable));
    borders.request();
    assert!(matches!(borders, StyledBorders::Unavailable));
    assert!(std::ptr::eq(
        borders.batch_pipeline(solid, true, BorderClip::Unclipped),
        solid
    ));
}
