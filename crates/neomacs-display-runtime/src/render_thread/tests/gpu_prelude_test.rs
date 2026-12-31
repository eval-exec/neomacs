use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use super::*;
use crate::render_thread::gpu_startup::{
    StartupAdapterDecision, StartupBackendPolicy, StartupGpuScope, StartupOs,
    StartupSelectionPolicy, X11LavapipeRule, decide_startup_adapter, preferred_surface_format,
};

struct CountsDrops(Arc<AtomicUsize>);

impl Drop for CountsDrops {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn a_speculative_device_is_adopted_only_for_the_identical_adapter() {
    let drops = Arc::new(AtomicUsize::new(0));
    let speculate = || Speculative {
        adapter: 7_u32,
        device: CountsDrops(drops.clone()),
    };

    assert!(matches!(
        adopt_speculative(Some(speculate()), &7),
        DeviceAdoption::Adopted(_)
    ));
    assert_eq!(
        drops.load(Ordering::Relaxed),
        1,
        "the adopted device is the caller's"
    );

    match adopt_speculative(Some(speculate()), &8) {
        DeviceAdoption::Discarded { predicted } => assert_eq!(predicted, 7),
        _ => panic!("another adapter must discard the speculation"),
    }
    assert_eq!(
        drops.load(Ordering::Relaxed),
        2,
        "a discarded request is dropped at once"
    );

    assert!(matches!(
        adopt_speculative::<u32, CountsDrops>(None, &7),
        DeviceAdoption::NotSpeculated
    ));
}

/// A running worker's sender, the reply it answers, and the bypass flag.
type ReplyPair = (
    crossbeam_channel::Sender<Result<u32, String>>,
    Reply<u32, String>,
    Arc<AtomicBool>,
);

fn reply_pair() -> ReplyPair {
    let (sender, receiver) = crossbeam_channel::bounded(1);
    (sender, receiver, Arc::new(AtomicBool::new(false)))
}

#[test]
fn abandoning_a_reply_whose_worker_still_runs_keeps_the_finalizer_bypass() {
    let (_running_worker, receiver, cancelled) = reply_pair();
    drop(DetachableReply::new(receiver, cancelled.clone()));
    assert!(cancelled.load(Ordering::Relaxed));

    // Still running after a look: the reply comes back armed.
    let (_running_worker, receiver, cancelled) = reply_pair();
    let Err((reply, TryRecvError::Empty)) =
        DetachableReply::new(receiver, cancelled.clone()).try_recv()
    else {
        panic!("no answer yet");
    };
    drop(reply);
    assert!(cancelled.load(Ordering::Relaxed));
}

#[test]
fn an_answered_finished_or_handed_over_reply_leaves_the_bypass_alone() {
    // Answered, even while the worker still holds its sender (the window
    // between `send` and the worker's exit).
    let (worker, receiver, cancelled) = reply_pair();
    worker.send(Ok(3)).expect("send answer");
    let answer = DetachableReply::new(receiver, cancelled.clone()).try_recv();
    assert!(matches!(answer, Ok(Ok(3))));
    drop(worker);
    assert!(!cancelled.load(Ordering::Relaxed));

    // The worker exited without answering (it panicked): nothing detached.
    let (worker, receiver, cancelled) = reply_pair();
    drop(worker);
    drop(DetachableReply::new(receiver, cancelled.clone()));
    assert!(!cancelled.load(Ordering::Relaxed));

    // Handed to an owner that applies the rule itself.
    let (_running_worker, receiver, cancelled) = reply_pair();
    let raw = DetachableReply::new(receiver, cancelled.clone()).into_reply();
    assert!(!cancelled.load(Ordering::Relaxed));
    assert!(matches!(raw.try_recv(), Err(TryRecvError::Empty)));
}

#[test]
fn an_unstarted_or_released_slot_hands_over_nothing() {
    assert!(GpuPreludeSlot::Unstarted.release().is_none());
    let mut slot = GpuPreludeSlot::Released;
    assert!(slot.release().is_none());
    assert!(matches!(slot, GpuPreludeSlot::Released));
}

fn info(
    name: &str,
    device_type: wgpu::DeviceType,
    backend: wgpu::Backend,
    driver: &str,
    driver_info: &str,
) -> wgpu::AdapterInfo {
    wgpu::AdapterInfo {
        name: name.to_string(),
        device_type,
        driver: driver.to_string(),
        driver_info: driver_info.to_string(),
        ..wgpu::AdapterInfo::new(device_type, backend)
    }
}

fn linux_policy(scope: StartupGpuScope) -> StartupSelectionPolicy {
    StartupSelectionPolicy {
        preference: wgpu::PowerPreference::HighPerformance,
        scope,
        os: StartupOs::Other,
        backends: StartupBackendPolicy::Default,
    }
}

fn chosen(decision: &StartupAdapterDecision) -> Option<usize> {
    decision.chosen.as_ref().map(|chosen| chosen.index)
}

fn hybrid_laptop() -> Vec<wgpu::AdapterInfo> {
    vec![
        info(
            "NVIDIA GeForce RTX 4060",
            wgpu::DeviceType::DiscreteGpu,
            wgpu::Backend::Vulkan,
            "NVIDIA",
            "560.35",
        ),
        info(
            "Intel Iris Xe",
            wgpu::DeviceType::IntegratedGpu,
            wgpu::Backend::Vulkan,
            "Intel open-source Mesa driver",
            "Mesa 25.0.1",
        ),
        info(
            "llvmpipe",
            wgpu::DeviceType::Cpu,
            wgpu::Backend::Vulkan,
            "llvmpipe",
            "Mesa 25.0.1 (LLVM 19.1.7)",
        ),
    ]
}

#[test]
fn the_prediction_follows_the_ranking_and_the_scope_when_every_adapter_presents() {
    // `predict_startup_adapter` is this decision with every adapter
    // surface-compatible, so on a window that supports every adapter the
    // prediction is the selection.
    let adapters = hybrid_laptop();
    let all = vec![true; adapters.len()];
    let any = decide_startup_adapter(
        &adapters,
        &all,
        false,
        &StartupAdapterChoice::Ranked,
        linux_policy(StartupGpuScope::Any),
    );
    assert_eq!(
        chosen(&any),
        Some(0),
        "high performance ranks the discrete GPU first"
    );
    let integrated = decide_startup_adapter(
        &adapters,
        &all,
        false,
        &StartupAdapterChoice::Ranked,
        linux_policy(StartupGpuScope::Integrated),
    );
    assert_eq!(
        chosen(&integrated),
        Some(1),
        "NEOMACS_GPU=integrated skips the discrete GPU"
    );
}

#[test]
fn a_surface_the_predicted_adapter_cannot_present_to_changes_the_pick() {
    // A hybrid laptop whose discrete GPU cannot present to this window: the
    // prediction requested the discrete device, the window's selection picks
    // the integrated one, and adoption must discard the speculation.
    let adapters = hybrid_laptop();
    let ranked = StartupAdapterChoice::Ranked;
    let policy = linux_policy(StartupGpuScope::Any);
    let predicted = decide_startup_adapter(&adapters, &[true, true, true], false, &ranked, policy);
    let selected = decide_startup_adapter(&adapters, &[false, true, true], false, &ranked, policy);
    assert_eq!(chosen(&predicted), Some(0));
    assert_eq!(chosen(&selected), Some(1));
    let predicted_index = chosen(&predicted).expect("a prediction");
    assert!(matches!(
        adopt_speculative(
            Some(Speculative {
                adapter: predicted_index,
                device: ()
            }),
            &chosen(&selected).expect("a selection"),
        ),
        DeviceAdoption::Discarded { predicted: 0 }
    ));
}

#[test]
fn the_prediction_applies_the_x11_lavapipe_rule_like_the_selection() {
    let adapters = vec![
        info(
            "llvmpipe",
            wgpu::DeviceType::Cpu,
            wgpu::Backend::Vulkan,
            "llvmpipe",
            "Mesa 23.2.1 (LLVM 15.0.7)",
        ),
        info(
            "llvmpipe",
            wgpu::DeviceType::Cpu,
            wgpu::Backend::Gl,
            "llvmpipe",
            "Mesa 23.2.1 (LLVM 15.0.7)",
        ),
    ];
    let all = vec![true; adapters.len()];
    let ranked = StartupAdapterChoice::Ranked;
    let policy = linux_policy(StartupGpuScope::Any);
    let x11 = decide_startup_adapter(&adapters, &all, true, &ranked, policy);
    assert_eq!(chosen(&x11), Some(1));
    assert_eq!(
        x11.chosen.as_ref().map(|chosen| chosen.x11_lavapipe),
        Some(X11LavapipeRule::Swapped { from: 0 })
    );
    let wayland = decide_startup_adapter(&adapters, &all, false, &ranked, policy);
    assert_eq!(chosen(&wayland), Some(0));
}

#[test]
fn the_predicted_format_is_the_one_each_backend_s_surface_resolves_to() {
    use wgpu::TextureFormat as F;
    // The lists the pinned wgpu-hal reports, in its order: DX12 and Metal
    // report them for every surface; GL for a surface that supports sRGB.
    let reported = [
        (
            wgpu::Backend::Dx12,
            &[
                F::Bgra8UnormSrgb,
                F::Bgra8Unorm,
                F::Rgba8UnormSrgb,
                F::Rgba8Unorm,
                F::Rgb10a2Unorm,
                F::Rgba16Float,
            ][..],
        ),
        (
            wgpu::Backend::Metal,
            &[F::Bgra8Unorm, F::Bgra8UnormSrgb, F::Rgba16Float][..],
        ),
        (
            wgpu::Backend::Gl,
            &[
                F::Rgba8Unorm,
                F::Bgra8Unorm,
                F::Rgba8UnormSrgb,
                F::Bgra8UnormSrgb,
                F::Rgba16Float,
            ][..],
        ),
    ];
    for (backend, formats) in reported {
        assert_eq!(
            predicted_surface_format(backend),
            preferred_surface_format(formats),
            "{backend:?}"
        );
    }
    for backend in [
        wgpu::Backend::Noop,
        wgpu::Backend::Vulkan,
        wgpu::Backend::Metal,
        wgpu::Backend::Dx12,
        wgpu::Backend::Gl,
        wgpu::Backend::BrowserWebGpu,
    ] {
        assert!(
            predicted_surface_format(backend).has_srgb_suffix(),
            "{backend:?}: the renderer always picks an sRGB format when there is one"
        );
    }
}

/// A build worker's sender, the reply it answers, and the bypass flag.
type BuildPair = (
    crossbeam_channel::Sender<Result<u32, std::convert::Infallible>>,
    Reply<u32, std::convert::Infallible>,
    Arc<AtomicBool>,
);

fn build_pair() -> BuildPair {
    let (sender, receiver) = crossbeam_channel::bounded(1);
    (sender, receiver, Arc::new(AtomicBool::new(false)))
}

#[test]
fn a_build_is_used_only_for_the_format_it_targets() {
    use wgpu::TextureFormat as F;

    // The target format: the caller gets the build's own reply, still
    // running, and owns the bypass rule from here on.
    let (worker, receiver, cancelled) = build_pair();
    let build = FormatBuild::new(
        F::Bgra8UnormSrgb,
        DetachableReply::new(receiver, cancelled.clone()),
    );
    let Ok(reply) = build.for_format(F::Bgra8UnormSrgb) else {
        panic!("a build for the surface's format is used");
    };
    worker.send(Ok(7)).unwrap();
    assert!(matches!(reply.try_recv(), Ok(Ok(7))));
    drop(reply);
    assert!(!cancelled.load(Ordering::Relaxed));

    // Another format: the build is dropped; its running worker is detached.
    let (_running_worker, receiver, cancelled) = build_pair();
    let build = FormatBuild::new(
        F::Bgra8UnormSrgb,
        DetachableReply::new(receiver, cancelled.clone()),
    );
    assert_eq!(
        build.for_format(F::Rgba8UnormSrgb).err(),
        Some(F::Bgra8UnormSrgb)
    );
    assert!(
        cancelled.load(Ordering::Relaxed),
        "a dropped build whose worker still runs keeps the finalizer bypass"
    );

    // Another format after the worker finished: nothing is detached.
    let (worker, receiver, cancelled) = build_pair();
    worker.send(Ok(7)).unwrap();
    drop(worker);
    let build = FormatBuild::new(
        F::Bgra8UnormSrgb,
        DetachableReply::new(receiver, cancelled.clone()),
    );
    assert_eq!(
        build.for_format(F::Rgba8UnormSrgb).err(),
        Some(F::Bgra8UnormSrgb)
    );
    assert!(!cancelled.load(Ordering::Relaxed));
}
