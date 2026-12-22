use std::sync::Arc;

use super::*;

fn real_device() -> (Arc<wgpu::Device>, Arc<wgpu::Queue>) {
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .expect("the pipeline-set tests require a real wgpu adapter");
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("pipeline-set-test"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: Default::default(),
        experimental_features: wgpu::ExperimentalFeatures::disabled(),
        trace: wgpu::Trace::Off,
    }))
    .expect("pipeline-set test device");
    (Arc::new(device), Arc::new(queue))
}

/// Every slot compiles exactly once and validates, whether one thread or
/// several share the work. Error scopes are per thread, so the scope sees
/// the calling thread's compiles; a helper's validation error reaches
/// wgpu's uncaptured-error handler, which panics, and `compile_all`
/// re-raises that panic here.
#[test]
fn every_pipeline_compiles_and_validates_on_one_thread_or_many() {
    let (device, _queue) = real_device();
    for threads in [1, 4, PipelineSlot::COUNT] {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let inputs = PipelineInputs::new(&device, wgpu::TextureFormat::Bgra8UnormSrgb);
        let compiled = inputs.compile_all(threads);
        assert_eq!(compiled.len(), PipelineSlot::COUNT);
        let missing: Vec<_> = PipelineSlot::iter()
            .filter(|slot| compiled[*slot as usize].is_none())
            .collect();
        assert!(missing.is_empty(), "{threads} threads left {missing:?}");
        let error = pollster::block_on(scope.pop());
        assert!(error.is_none(), "{threads} threads: {error:?}");
    }
}

/// A set compiled on another thread assembles into a renderer on this one.
#[test]
fn a_set_compiled_on_a_worker_assembles_a_renderer() {
    let (device, queue) = real_device();
    let worker_device = Arc::clone(&device);
    let set = std::thread::spawn(move || {
        RenderPipelineSet::compile(&worker_device, wgpu::TextureFormat::Rgba8UnormSrgb)
    })
    .join()
    .expect("compile on a worker");
    assert_eq!(set.surface_format(), wgpu::TextureFormat::Rgba8UnormSrgb);
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let renderer = super::super::WgpuRenderer::with_pipelines_and_image_decoder(
        Arc::clone(&device),
        queue,
        set,
        64,
        32,
        1.0,
        crate::ImageDecoder::new(),
    );
    assert_eq!((renderer.width, renderer.height), (64, 32));
    assert_eq!(renderer.surface_format, wgpu::TextureFormat::Rgba8UnormSrgb);
    assert!(pollster::block_on(scope.pop()).is_none());
}
