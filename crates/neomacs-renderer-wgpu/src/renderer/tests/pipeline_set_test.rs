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
        default_queue: Default::default(),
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

fn plan() -> CompilePlan {
    CompilePlan::new(|slot| slot.program(ImageFragment::Native))
}

/// Every slot is a leader or the follower of exactly one leader, and no two
/// leaders compile the same program.
#[test]
fn the_plan_leads_each_program_once_and_places_every_slot_once() {
    let plan = plan();
    let program = |slot: PipelineSlot| slot.program(ImageFragment::Native);
    let mut placed: Vec<PipelineSlot> = plan.leaders.clone();
    for leader in &plan.leaders {
        for follower in plan.followers_of(*leader) {
            assert_eq!(program(*follower), program(*leader), "{follower:?}");
            placed.push(*follower);
        }
    }
    placed.sort_by_key(|slot| *slot as usize);
    assert_eq!(placed, PipelineSlot::iter().collect::<Vec<_>>());
    for (i, a) in plan.leaders.iter().enumerate() {
        for b in &plan.leaders[i + 1..] {
            assert_ne!(program(*a), program(*b), "{a:?} and {b:?} both lead");
        }
    }
    // The costliest program on DX12 has variants that must wait for it.
    assert_eq!(plan.leaders[0], PipelineSlot::RoundedRect);
    assert!(plan.followers_of(PipelineSlot::RoundedRect).len() >= 6);
}

#[test]
fn every_slot_is_built_once_on_any_thread_count() {
    let plan = plan();
    for threads in 1..=PipelineSlot::COUNT {
        let mut built: Vec<PipelineSlot> = plan
            .run(threads, &|slot| slot)
            .into_iter()
            .map(|(slot, value)| {
                assert_eq!(slot, value);
                slot
            })
            .collect();
        built.sort_by_key(|slot| *slot as usize);
        assert_eq!(
            built,
            PipelineSlot::iter().collect::<Vec<_>>(),
            "{threads} threads"
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BuildEvent {
    Start(PipelineSlot),
    Finish(PipelineSlot),
}

/// A program's other slots start only after its leader has compiled, so
/// a backend that caches compiled stages compiles each shader once. The
/// leader is held until every slot of every other program has compiled:
/// a schedule that let a follower start early has free threads to do it
/// in that window, and the order check fails deterministically.
#[test]
fn a_follower_starts_only_after_its_leader_has_compiled() {
    let plan = plan();
    let program = |slot: PipelineSlot| slot.program(ImageFragment::Native);
    let leader = PipelineSlot::RoundedRect;
    let others = PipelineSlot::iter()
        .filter(|slot| program(*slot) != program(leader))
        .count();
    for threads in [2, 4, 8] {
        let log = std::sync::Mutex::new(Vec::new());
        let others_done = std::sync::Mutex::new(0usize);
        let other_finished = std::sync::Condvar::new();
        plan.run(threads, &|slot| {
            log.lock().unwrap().push(BuildEvent::Start(slot));
            if slot == leader {
                let mut done = others_done.lock().unwrap();
                while *done < others {
                    done = other_finished.wait(done).unwrap();
                }
            }
            log.lock().unwrap().push(BuildEvent::Finish(slot));
            if program(slot) != program(leader) {
                *others_done.lock().unwrap() += 1;
                other_finished.notify_all();
            }
        });
        let log = log.into_inner().unwrap();
        let at = |event: BuildEvent| log.iter().position(|e| *e == event).unwrap();
        for lead in &plan.leaders {
            for follower in plan.followers_of(*lead) {
                assert!(
                    at(BuildEvent::Start(*follower)) > at(BuildEvent::Finish(*lead)),
                    "{threads} threads: {follower:?} started before {lead:?} compiled: {log:?}"
                );
            }
        }
    }
}

/// A build that panics stops the schedule: threads waiting for its
/// followers return, and the panic reaches the caller.
#[test]
fn a_panicking_build_stops_the_schedule_and_reaches_the_caller() {
    let plan = plan();
    for threads in [1, 4] {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            plan.run(threads, &|slot| {
                if slot == PipelineSlot::RoundedRect {
                    panic!("rounded rect failed validation");
                }
                slot
            })
        }));
        let panic = result.expect_err("the build panicked");
        assert_eq!(
            panic.downcast_ref::<&str>(),
            Some(&"rounded rect failed validation"),
            "{threads} threads"
        );
    }
}

/// On non-sRGB targets `NativeCopy` runs `fs_copy` and follows `SurfaceCopy`;
/// on sRGB targets it runs `fs_native` and leads its own program. Both
/// `CompilePlan` and `PipelineInputs::build` consume `PipelineSlot::recipe`.
#[test]
fn native_copy_recipe_switches_program_with_target_format() {
    let linear_plan = CompilePlan::new(|slot| slot.program(ImageFragment::Copy));
    assert_eq!(
        PipelineSlot::NativeCopy
            .recipe(ImageFragment::Copy)
            .program(),
        ShaderProgram::Image(ImageFragment::Copy)
    );
    assert!(
        linear_plan
            .followers_of(PipelineSlot::SurfaceCopy)
            .contains(&PipelineSlot::NativeCopy),
        "non-sRGB NativeCopy must follow SurfaceCopy"
    );

    let srgb_plan = CompilePlan::new(|slot| slot.program(ImageFragment::Native));
    assert_eq!(
        PipelineSlot::NativeCopy
            .recipe(ImageFragment::Native)
            .program(),
        ShaderProgram::Image(ImageFragment::Native)
    );
    assert!(
        srgb_plan.leaders.contains(&PipelineSlot::NativeCopy),
        "sRGB NativeCopy must lead its own fs_native program"
    );
}

#[test]
fn a_compile_nobody_waits_for_leaves_most_cores_to_the_critical_path() {
    for available in [1, 2, 4, 8, 12, 24, 64] {
        let blocking = CompileUrgency::Blocking.threads(available);
        let ahead = CompileUrgency::Ahead.threads(available);
        assert!(
            (1..=available).contains(&blocking),
            "{available}: {blocking}"
        );
        assert!((1..=available).contains(&ahead), "{available}: {ahead}");
        assert!(
            ahead <= blocking,
            "{available}: ahead {ahead} > blocking {blocking}"
        );
    }
    assert_eq!(CompileUrgency::Blocking.threads(24), MAX_COMPILE_THREADS);
    assert_eq!(CompileUrgency::Ahead.threads(24), AHEAD_COMPILE_THREADS);
    assert!(AHEAD_COMPILE_THREADS < MAX_COMPILE_THREADS);
}
