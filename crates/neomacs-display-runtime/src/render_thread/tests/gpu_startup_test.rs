use super::*;
use neomacs_display_protocol::frame_time::observe_platform_now;
use std::time::Duration;
use winit::{
    event::{Ime, Modifiers, MouseScrollDelta, TouchPhase},
    keyboard::ModifiersState,
};

#[test]
fn startup_input_preserves_focus_modifier_and_ime_order() {
    let mut input = StartupInputReplay::new(WindowId::from_raw(1));
    let events = vec![
        WindowEvent::Focused(true),
        WindowEvent::ModifiersChanged(ModifiersState::SHIFT.into()),
        WindowEvent::Ime(Ime::Enabled),
        WindowEvent::Ime(Ime::Commit("A".into())),
        WindowEvent::ModifiersChanged(Modifiers::default()),
        WindowEvent::Focused(false),
    ];
    for event in &events {
        input.defer_input(event.clone()).unwrap();
    }
    let mut replayed = Vec::new();
    while let Some(event) = input.pop_front() {
        replayed.push(event);
    }
    assert_eq!(replayed, events);
    assert!(input.is_empty());
}

#[test]
fn startup_input_keeps_pointer_and_newer_keyboard_in_native_order() {
    let mut input = StartupInputReplay::new(WindowId::from_raw(1));
    input.defer_input(WindowEvent::Focused(true)).unwrap();
    let wheel = WindowEvent::MouseWheel {
        device_id: None,
        delta: MouseScrollDelta::LineDelta(0.0, -1.0),
        phase: TouchPhase::Moved,
        timestamp: None,
    };
    input.defer_input(wheel.clone()).unwrap();
    let commit = WindowEvent::Ime(Ime::Commit("after wheel".into()));
    input.defer_input(commit.clone()).unwrap();

    assert_eq!(input.pop_front(), Some(WindowEvent::Focused(true)));
    // Input arriving after GPU completion cannot overtake the wheel.
    let release = WindowEvent::ModifiersChanged(Modifiers::default());
    input.defer_input(release.clone()).unwrap();
    assert_eq!(input.pop_front(), Some(wheel));
    assert_eq!(input.pop_front(), Some(commit));
    assert_eq!(input.pop_front(), Some(release));
    assert!(input.is_empty());
}

#[test]
fn startup_input_replays_default_quit_chord_before_first_scene() {
    use winit::{
        event::{ElementState, KeyEvent},
        keyboard::{Key, KeyCode, KeyLocation, PhysicalKey},
    };

    let mut input = StartupInputReplay::new(WindowId::from_raw(1));
    let events = vec![
        WindowEvent::Focused(true),
        WindowEvent::MouseWheel {
            device_id: None,
            delta: MouseScrollDelta::LineDelta(0.0, -1.0),
            phase: TouchPhase::Moved,
            timestamp: None,
        },
        WindowEvent::ModifiersChanged(ModifiersState::CONTROL.into()),
        WindowEvent::KeyboardInput {
            device_id: None,
            event: KeyEvent {
                physical_key: PhysicalKey::Code(KeyCode::KeyG),
                logical_key: Key::Character("g".into()),
                text: Some("g".into()),
                location: KeyLocation::Standard,
                state: ElementState::Pressed,
                repeat: false,
                text_with_all_modifiers: Some("\u{7}".into()),
                key_without_modifiers: Key::Character("g".into()),
            },
            is_synthetic: false,
            timestamp: None,
        },
        WindowEvent::ModifiersChanged(Modifiers::default()),
        WindowEvent::Focused(false),
    ];
    for event in &events {
        input.defer_input(event.clone()).unwrap();
    }

    // Native identity is ready; no scene has arrived. Ordinary pointer
    // delivery has an explicit Unpresented fallback, so it must not hold
    // the later Ctrl-G away from the input bridge's quit-request path.
    // Replaying the whole FIFO also cooks G after its actual Ctrl state
    // and preserves the subsequent release and focus transition.
    let mut replayed = Vec::new();
    while let Some(event) = input.pop_front() {
        replayed.push(event);
    }
    assert_eq!(replayed, events);
    assert!(input.is_empty());
}

#[test]
fn startup_input_keeps_lifecycle_events_synchronous() {
    let mut input = StartupInputReplay::new(WindowId::from_raw(1));
    let commit = WindowEvent::Ime(Ime::Commit("owned input".into()));
    input.defer_input(commit.clone()).unwrap();
    for event in [
        WindowEvent::CloseRequested,
        WindowEvent::Destroyed,
        WindowEvent::SurfaceResized(winit::dpi::PhysicalSize::new(0, 0)),
        WindowEvent::RedrawRequested,
    ] {
        assert_eq!(input.defer_input(event.clone()), Err(event));
    }
    assert_eq!(input.pop_front(), Some(commit));
    assert!(input.is_empty());
}

#[test]
fn startup_input_defers_pointer_entered_before_mouse_wheel() {
    use winit::{dpi::PhysicalPosition, event::PointerKind};

    let mut input = StartupInputReplay::new(WindowId::from_raw(1));
    let entered = WindowEvent::PointerEntered {
        device_id: None,
        position: PhysicalPosition::new(200.0, 200.0),
        primary: true,
        kind: PointerKind::Mouse,
    };
    let wheel = WindowEvent::MouseWheel {
        device_id: None,
        delta: MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -4.0)),
        phase: TouchPhase::Moved,
        timestamp: None,
    };
    input.defer_input(entered.clone()).unwrap();
    input.defer_input(wheel.clone()).unwrap();

    assert_eq!(input.pop_front(), Some(entered));
    assert_eq!(input.pop_front(), Some(wheel));
    assert!(input.is_empty());
}

fn adapter_info(backend: wgpu::Backend, driver: &str, driver_info: &str) -> wgpu::AdapterInfo {
    let mut info = wgpu::AdapterInfo::new(wgpu::DeviceType::Cpu, backend);
    info.driver = driver.into();
    info.driver_info = driver_info.into();
    info
}

#[test]
fn mesa_version_reads_distribution_and_devel_strings() {
    assert_eq!(
        mesa_version("Mesa 23.2.1-1ubuntu3.1~22.04.4 (LLVM 15.0.7)"),
        Some((23, 2, 1))
    );
    assert_eq!(
        mesa_version("Mesa 24.1.0-devel (git-1a2b3c4d)"),
        Some((24, 1, 0))
    );
    assert_eq!(mesa_version("Mesa 24.0"), None);
    assert_eq!(mesa_version("NVIDIA 550.54.14"), None);
}

#[test]
fn lavapipe_drops_x11_frames_before_mesa_24_0_2() {
    use wgpu::Backend::{Gl, Vulkan};
    const UBUNTU_22_04: &str = "Mesa 23.2.1-1ubuntu3.1~22.04.4 (LLVM 15.0.7)";
    for (backend, driver, driver_info, drops) in [
        (Vulkan, "llvmpipe", UBUNTU_22_04, true),
        (Vulkan, "llvmpipe", "Mesa 24.0.1", true),
        (Vulkan, "llvmpipe", "Mesa 24.0.2", false),
        (Vulkan, "llvmpipe", "Mesa 25.1.4", false),
        // GL llvmpipe presents through GLX/EGL, the fallback this rule selects.
        (Gl, "llvmpipe", UBUNTU_22_04, false),
        // Hardware Mesa drivers present through DRI3, not the software path.
        (Vulkan, "Intel open-source Mesa driver", UBUNTU_22_04, false),
        // An unreadable version keeps the adapter.
        (Vulkan, "llvmpipe", "", false),
    ] {
        let info = adapter_info(backend, driver, driver_info);
        assert_eq!(
            lavapipe_drops_x11_frames(&info),
            drops,
            "{backend:?} {driver} {driver_info:?}"
        );
    }
}

fn candidate(
    name: &str,
    vendor: u32,
    device: u32,
    device_type: wgpu::DeviceType,
) -> StartupAdapterCandidate {
    StartupAdapterCandidate {
        identity: AdapterIdentity {
            backend: wgpu::Backend::Vulkan,
            vendor,
            device,
            name: name.to_string(),
        },
        device_type,
        surface_compatible: true,
    }
}

fn high_performance() -> wgpu::PowerPreference {
    wgpu::PowerPreference::HighPerformance
}

#[test]
fn excluded_discrete_yields_the_integrated_adapter() {
    let adapters = [
        candidate("Quadro P620", 0x10de, 0x1cb6, wgpu::DeviceType::DiscreteGpu),
        candidate("Intel UHD", 0x8086, 0x3e92, wgpu::DeviceType::IntegratedGpu),
    ];
    let pick = choose_startup_adapter(
        &adapters,
        high_performance(),
        &StartupAdapterChoice::SkipFailed {
            excluded: vec![adapters[0].identity.clone()],
        },
    )
    .expect("an integrated adapter remains");
    assert_eq!(pick.index, 1);
    assert!(!pick.software);
    assert!(pick.warning.is_none());
}

#[test]
fn excluded_sole_discrete_yields_none() {
    let adapters = [candidate(
        "Quadro P620",
        0x10de,
        0x1cb6,
        wgpu::DeviceType::DiscreteGpu,
    )];
    let pick = choose_startup_adapter(
        &adapters,
        high_performance(),
        &StartupAdapterChoice::SkipFailed {
            excluded: vec![adapters[0].identity.clone()],
        },
    );
    assert!(
        pick.is_none(),
        "the only adapter already failed; do not select it again"
    );
}

#[test]
fn no_hardware_left_yields_cpu_with_a_warning() {
    let adapters = [
        candidate("Quadro P620", 0x10de, 0x1cb6, wgpu::DeviceType::DiscreteGpu),
        candidate("llvmpipe", 0x10005, 0, wgpu::DeviceType::Cpu),
    ];
    let pick = choose_startup_adapter(
        &adapters,
        high_performance(),
        &StartupAdapterChoice::SkipFailed {
            excluded: vec![adapters[0].identity.clone()],
        },
    )
    .expect("a software adapter remains");
    assert_eq!(pick.index, 1);
    assert!(pick.software);
    let warning = pick.warning.expect("software fallback warns");
    assert!(
        warning.contains("llvmpipe"),
        "warning should name the software adapter, got {warning}"
    );
}

#[test]
fn cpu_is_not_chosen_while_hardware_remains() {
    let adapters = [
        candidate("Quadro P620", 0x10de, 0x1cb6, wgpu::DeviceType::DiscreteGpu),
        candidate("Intel UHD", 0x8086, 0x3e92, wgpu::DeviceType::IntegratedGpu),
        candidate("llvmpipe", 0x10005, 0, wgpu::DeviceType::Cpu),
    ];
    let pick = choose_startup_adapter(&adapters, high_performance(), &StartupAdapterChoice::Ranked)
        .expect("hardware remains");
    assert_eq!(pick.index, 0);
    assert!(!pick.software);
    assert!(pick.warning.is_none());
}

fn intel(
    name: &str,
    backend: wgpu::Backend,
    device_type: wgpu::DeviceType,
) -> StartupAdapterCandidate {
    let mut adapter = candidate("placeholder", 0x8086, 0x8a52, device_type);
    adapter.identity.backend = backend;
    adapter.identity.name = name.to_string();
    adapter
}

#[test]
fn windows_prefers_dx12_over_vulkan_for_the_same_intel_device() {
    let adapters = [
        intel(
            "Intel Iris Plus (Vulkan)",
            wgpu::Backend::Vulkan,
            wgpu::DeviceType::IntegratedGpu,
        ),
        intel(
            "Microsoft Basic Render Driver",
            wgpu::Backend::Dx12,
            wgpu::DeviceType::Cpu,
        ),
        intel(
            "Intel Iris Plus (DX12)",
            wgpu::Backend::Dx12,
            wgpu::DeviceType::IntegratedGpu,
        ),
    ];
    let pick = choose_startup_adapter_on(
        &adapters,
        high_performance(),
        &StartupAdapterChoice::Ranked,
        StartupOs::Windows,
        StartupBackendPolicy::Default,
    )
    .expect("DX12 hardware remains");
    assert_eq!(pick.index, 2, "DX12 wins over Vulkan for the same device");
    assert!(!pick.software);
    assert!(pick.warning.is_none());
}

#[test]
fn windows_default_startup_instance_is_dx12_only() {
    let plan = instance_backend_plan(
        StartupOs::Windows,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    assert_eq!(plan[0].backends, wgpu::Backends::DX12);
    assert!(
        !plan[0].backends.contains(wgpu::Backends::GL),
        "GL stays off the default Windows instance"
    );
    assert!(
        !plan[0].backends.contains(wgpu::Backends::VULKAN),
        "Vulkan stays off the default Windows instance"
    );
    assert!(!plan[0].fallback);
    assert_eq!(
        startup_display_slot(plan[0].backends),
        StartupDisplaySlot::Omit
    );
}

#[test]
fn windows_startup_instance_honors_wgpu_backend() {
    let vulkan = instance_backend_plan(
        StartupOs::Windows,
        StartupBackendPolicy::Explicit(wgpu::Backend::Vulkan),
        wgpu::Backends::all(),
    );
    assert_eq!(
        vulkan,
        vec![InstanceBackendAttempt {
            backends: wgpu::Backends::VULKAN,
            fallback: false,
        }]
    );

    let gl = instance_backend_plan(
        StartupOs::Windows,
        StartupBackendPolicy::Explicit(wgpu::Backend::Gl),
        wgpu::Backends::all(),
    );
    assert_eq!(
        gl,
        vec![InstanceBackendAttempt {
            backends: wgpu::Backends::GL,
            fallback: false,
        }]
    );
    assert_eq!(
        startup_display_slot(gl[0].backends),
        StartupDisplaySlot::Attach
    );

    let limited = instance_backend_plan(
        StartupOs::Windows,
        StartupBackendPolicy::Limited(wgpu::Backends::DX12 | wgpu::Backends::VULKAN),
        wgpu::Backends::all(),
    );
    assert_eq!(
        limited,
        vec![InstanceBackendAttempt {
            backends: wgpu::Backends::DX12 | wgpu::Backends::VULKAN,
            fallback: false,
        }]
    );
}

#[test]
fn windows_startup_instance_falls_back_gl_then_vulkan() {
    let plan = instance_backend_plan(
        StartupOs::Windows,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    assert_eq!(
        plan,
        vec![
            InstanceBackendAttempt {
                backends: wgpu::Backends::DX12,
                fallback: false,
            },
            InstanceBackendAttempt {
                backends: wgpu::Backends::GL,
                fallback: true,
            },
            InstanceBackendAttempt {
                backends: wgpu::Backends::VULKAN,
                fallback: true,
            },
        ]
    );
    assert_eq!(
        startup_display_slot(plan[1].backends),
        StartupDisplaySlot::Attach
    );
    assert_eq!(
        startup_display_slot(plan[2].backends),
        StartupDisplaySlot::Omit
    );

    // Microsoft Basic Render is Cpu (Software). It is not hardware, so GL is next.
    assert_eq!(
        choose_startup_instance_tier(&[
            StartupAttemptTier::Software,
            StartupAttemptTier::Hardware,
            StartupAttemptTier::Hardware,
        ]),
        Some(1)
    );
    assert_eq!(
        choose_startup_instance_tier(&[
            StartupAttemptTier::Empty,
            StartupAttemptTier::Empty,
            StartupAttemptTier::Hardware,
        ]),
        Some(2)
    );
    assert_eq!(
        choose_startup_instance_tier(
            &[StartupAttemptTier::Hardware, StartupAttemptTier::Hardware,]
        ),
        Some(0)
    );
    // No hardware anywhere: keep the first usable software adapter.
    assert_eq!(
        choose_startup_instance_tier(&[
            StartupAttemptTier::Software,
            StartupAttemptTier::Empty,
            StartupAttemptTier::Software,
        ]),
        Some(0)
    );
    assert_eq!(
        choose_startup_instance_tier(&[
            StartupAttemptTier::Empty,
            StartupAttemptTier::Empty,
            StartupAttemptTier::Empty,
        ]),
        None
    );
}

#[test]
fn linux_default_startup_instance_stages_vulkan_before_gl_fallback() {
    let plan = instance_backend_plan(
        StartupOs::Other,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    assert_eq!(
        plan,
        vec![
            InstanceBackendAttempt {
                backends: wgpu::Backends::VULKAN,
                fallback: false,
            },
            InstanceBackendAttempt {
                backends: wgpu::Backends::GL,
                fallback: true,
            },
        ]
    );
}

#[test]
fn linux_explicit_and_limited_wgpu_backend_keep_requested_set() {
    assert_eq!(
        instance_backend_plan(
            StartupOs::Other,
            StartupBackendPolicy::Explicit(wgpu::Backend::Gl),
            wgpu::Backends::all(),
        ),
        vec![InstanceBackendAttempt {
            backends: wgpu::Backends::GL,
            fallback: false,
        }]
    );
    assert_eq!(
        instance_backend_plan(
            StartupOs::Other,
            StartupBackendPolicy::Explicit(wgpu::Backend::Vulkan),
            wgpu::Backends::all(),
        ),
        vec![InstanceBackendAttempt {
            backends: wgpu::Backends::VULKAN,
            fallback: false,
        }]
    );
    let limited = wgpu::Backends::VULKAN | wgpu::Backends::GL;
    assert_eq!(
        instance_backend_plan(
            StartupOs::Other,
            StartupBackendPolicy::Limited(limited),
            wgpu::Backends::all(),
        ),
        vec![InstanceBackendAttempt {
            backends: limited,
            fallback: false,
        }]
    );
}

#[test]
fn macos_startup_instance_keeps_descriptor_backends() {
    let backends = wgpu::Backends::all();
    let plan = instance_backend_plan(StartupOs::MacOs, StartupBackendPolicy::Default, backends);
    assert_eq!(
        plan,
        vec![InstanceBackendAttempt {
            backends,
            fallback: false,
        }]
    );
}

fn full_adapter_info(
    name: &str,
    vendor: u32,
    device: u32,
    device_type: wgpu::DeviceType,
    backend: wgpu::Backend,
    driver: &str,
    driver_info: &str,
) -> wgpu::AdapterInfo {
    wgpu::AdapterInfo {
        name: name.to_string(),
        vendor,
        device,
        device_type,
        driver: driver.to_string(),
        driver_info: driver_info.to_string(),
        backend,
        ..wgpu::AdapterInfo::new(device_type, backend)
    }
}

#[test]
fn classify_startup_attempt_infos_distinguishes_hardware_software_degraded_and_excluded() {
    let ranked = StartupAdapterChoice::Ranked;
    let hw_vk = full_adapter_info(
        "Quadro P620",
        0x10de,
        0x1cb6,
        wgpu::DeviceType::DiscreteGpu,
        wgpu::Backend::Vulkan,
        "NVK",
        "Mesa 25.0.0",
    );
    let old_lvp = full_adapter_info(
        "llvmpipe (LLVM 15.0.7, 256 bits)",
        0x10005,
        0,
        wgpu::DeviceType::Cpu,
        wgpu::Backend::Vulkan,
        "llvmpipe",
        "Mesa 23.2.1-1ubuntu3.1~22.04.4 (LLVM 15.0.7)",
    );
    let fixed_lvp = full_adapter_info(
        "llvmpipe (LLVM 19.1.0, 256 bits)",
        0x10005,
        0,
        wgpu::DeviceType::Cpu,
        wgpu::Backend::Vulkan,
        "llvmpipe",
        "Mesa 24.0.2 (LLVM 19.1.0)",
    );

    assert_eq!(
        classify_startup_attempt_infos(&[], true, &ranked),
        StartupAttemptTier::Empty
    );
    assert_eq!(
        classify_startup_attempt_infos(&[hw_vk.clone()], true, &ranked),
        StartupAttemptTier::Hardware
    );
    assert_eq!(
        classify_startup_attempt_infos(&[old_lvp.clone()], true, &ranked),
        StartupAttemptTier::DegradedSoftware,
        "lavapipe before Mesa 24.0.2 on X11 must classify as DegradedSoftware"
    );
    assert_eq!(
        classify_startup_attempt_infos(&[old_lvp.clone()], false, &ranked),
        StartupAttemptTier::Software,
        "lavapipe before Mesa 24.0.2 on Wayland is usable Software"
    );
    assert_eq!(
        classify_startup_attempt_infos(&[fixed_lvp.clone()], true, &ranked),
        StartupAttemptTier::Software,
        "lavapipe >= Mesa 24.0.2 on X11 is usable Software"
    );

    let mut skip_hw = StartupAdapterChoice::Ranked;
    skip_hw.record_failure(AdapterIdentity::from_info(&hw_vk));
    assert_eq!(
        classify_startup_attempt_infos(&[hw_vk.clone()], false, &skip_hw),
        StartupAttemptTier::Empty,
        "excluded hardware Vulkan adapter must not classify the Vulkan stage as Hardware"
    );
    assert_eq!(
        classify_startup_attempt_infos(&[hw_vk, fixed_lvp], false, &skip_hw),
        StartupAttemptTier::Software,
        "when hardware Vulkan is excluded and llvmpipe remains, tier drops to Software so GL is probed"
    );
}

#[test]
fn linux_hardware_vulkan_never_probes_gl_or_takes_display_handle() {
    let plan = instance_backend_plan(
        StartupOs::Other,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    let mut probed = Vec::new();
    let opened = run_startup_backend_plan(
        plan,
        Some("display-handle"),
        |backends, display| {
            probed.push((backends, display));
            (backends, vec![StartupAttemptTier::Hardware])
        },
        |tiers| tiers[0],
    )
    .expect("hardware Vulkan succeeds");
    assert_eq!(opened.instance, wgpu::Backends::VULKAN);
    assert_eq!(opened.adapters, vec![StartupAttemptTier::Hardware]);
    assert_eq!(
        opened.remaining,
        RemainingStartupPlan {
            attempts: vec![InstanceBackendAttempt {
                backends: wgpu::Backends::GL,
                fallback: true,
            }],
            display: Some("display-handle"),
        },
        "GL fallback stage and untouched display handle must remain available for lazy fallback"
    );
    assert_eq!(
        probed,
        vec![(wgpu::Backends::VULKAN, None)],
        "GL/EGL must not be probed once Vulkan enumerates a hardware adapter"
    );
}

#[test]
fn linux_surface_incompatible_or_failed_device_vulkan_advances_lazily_to_same_gpu_gl() {
    let plan = instance_backend_plan(
        StartupOs::Other,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    let vk_gpu = full_adapter_info(
        "Quadro P620",
        0x10de,
        0x1cb6,
        wgpu::DeviceType::DiscreteGpu,
        wgpu::Backend::Vulkan,
        "NVK",
        "Mesa 25.0.0",
    );
    let gl_gpu = full_adapter_info(
        "Quadro P620",
        0x10de,
        0x1cb6,
        wgpu::DeviceType::Other,
        wgpu::Backend::Gl,
        "nouveau",
        "Mesa 25.0.0",
    );
    let mut choice = StartupAdapterChoice::Ranked;
    let mut probed = Vec::new();

    // Stage 0: Vulkan enumerates hardware NVK and stops before probing GL.
    let stage0 = run_startup_backend_plan(
        plan,
        Some("display-handle"),
        |backends, display| {
            probed.push((backends, display));
            let infos = if backends == wgpu::Backends::VULKAN {
                vec![vk_gpu.clone()]
            } else {
                vec![gl_gpu.clone()]
            };
            (backends, infos)
        },
        |infos| classify_startup_attempt_infos(infos, false, &choice),
    )
    .expect("stage 0 opens Vulkan");
    assert_eq!(stage0.instance, wgpu::Backends::VULKAN);
    assert_eq!(probed, vec![(wgpu::Backends::VULKAN, None)]);

    // Subcase A1: Vulkan adapter has no surface support -> select_adapter yields None.
    let surface_candidates = [StartupAdapterCandidate {
        identity: AdapterIdentity::from_info(&vk_gpu),
        device_type: vk_gpu.device_type,
        surface_compatible: false,
    }];
    let surface_pick = choose_startup_adapter_on(
        &surface_candidates,
        high_performance(),
        &choice,
        StartupOs::Other,
        StartupBackendPolicy::Default,
    );
    assert_eq!(
        decide_stage_fallback(
            surface_pick.map(|p| (p.index, adapter_tier_for_info(&vk_gpu, false))),
            !stage0.remaining.attempts.is_empty(),
            PreservedSoftwareTier::None,
        ),
        StageFallbackAction::ProbeRemainingStages {
            preserve_software: PreservedSoftwareTier::None,
        }
    );

    // Subcase A2: Vulkan adapter supports surface, fails request_renderer_device
    // (NVK/hasvk), and gets recorded in choice -> no adapter remains in stage 0,
    // so startup advances lazily into stage0.remaining (GL with preserved display).
    choice.record_failure(AdapterIdentity::from_info(&vk_gpu));
    let retry_candidates = [StartupAdapterCandidate {
        identity: AdapterIdentity::from_info(&vk_gpu),
        device_type: vk_gpu.device_type,
        surface_compatible: true,
    }];
    let retry_pick = choose_startup_adapter_on(
        &retry_candidates,
        high_performance(),
        &choice,
        StartupOs::Other,
        StartupBackendPolicy::Default,
    );
    assert_eq!(
        decide_stage_fallback(
            retry_pick.map(|p| (p.index, adapter_tier_for_info(&vk_gpu, false))),
            !stage0.remaining.attempts.is_empty(),
            PreservedSoftwareTier::None,
        ),
        StageFallbackAction::ProbeRemainingStages {
            preserve_software: PreservedSoftwareTier::None,
        }
    );

    let stage1 = run_startup_backend_plan(
        stage0.remaining.attempts,
        stage0.remaining.display,
        |backends, display| {
            probed.push((backends, display));
            (backends, vec![gl_gpu.clone()])
        },
        |infos| classify_startup_attempt_infos(infos, false, &choice),
    )
    .expect("lazy GL fallback stage succeeds");
    assert_eq!(stage1.instance, wgpu::Backends::GL);
    assert!(stage1.remaining.attempts.is_empty());
    assert_eq!(
        probed,
        vec![
            (wgpu::Backends::VULKAN, None),
            (wgpu::Backends::GL, Some("display-handle")),
        ]
    );
    let gl_candidates = [StartupAdapterCandidate {
        identity: AdapterIdentity::from_info(&gl_gpu),
        device_type: gl_gpu.device_type,
        surface_compatible: true,
    }];
    let gl_pick = choose_startup_adapter_on(
        &gl_candidates,
        high_performance(),
        &choice,
        StartupOs::Other,
        StartupBackendPolicy::Default,
    )
    .expect("same-GPU GL adapter is NOT excluded by Vulkan failure");
    assert_eq!(
        decide_stage_fallback(
            Some((gl_pick.index, adapter_tier_for_info(&gl_gpu, false))),
            false,
            PreservedSoftwareTier::None,
        ),
        StageFallbackAction::UseAdapter(0)
    );
}

#[test]
fn linux_failed_vulkan_hardware_probes_gl_and_preserves_software_fallback() {
    let vk_hw = full_adapter_info(
        "Quadro P620",
        0x10de,
        0x1cb6,
        wgpu::DeviceType::DiscreteGpu,
        wgpu::Backend::Vulkan,
        "NVK",
        "Mesa 25.0.0",
    );
    let vk_sw = full_adapter_info(
        "llvmpipe",
        0x10005,
        0,
        wgpu::DeviceType::Cpu,
        wgpu::Backend::Vulkan,
        "llvmpipe",
        "Mesa 25.0.0",
    );
    let mut choice = StartupAdapterChoice::Ranked;
    choice.record_failure(AdapterIdentity::from_info(&vk_hw));

    // After NVK fails inside stage 0, only llvmpipe remains while GL is unprobed:
    // probe GL first while preserving the Vulkan software stage as Usable.
    let stage0_candidates = [
        StartupAdapterCandidate {
            identity: AdapterIdentity::from_info(&vk_hw),
            device_type: vk_hw.device_type,
            surface_compatible: true,
        },
        StartupAdapterCandidate {
            identity: AdapterIdentity::from_info(&vk_sw),
            device_type: vk_sw.device_type,
            surface_compatible: true,
        },
    ];
    let sw_pick = choose_startup_adapter_on(
        &stage0_candidates,
        high_performance(),
        &choice,
        StartupOs::Other,
        StartupBackendPolicy::Default,
    )
    .expect("llvmpipe remains");
    assert_eq!(
        decide_stage_fallback(
            Some((sw_pick.index, adapter_tier_for_info(&vk_sw, false))),
            true,
            PreservedSoftwareTier::None,
        ),
        StageFallbackAction::ProbeRemainingStages {
            preserve_software: PreservedSoftwareTier::Usable,
        }
    );

    // Subcase 1: GL stage has hardware -> GL hardware beats preserved Vulkan software.
    assert_eq!(
        decide_stage_fallback(
            Some((0, StartupAttemptTier::Hardware)),
            false,
            PreservedSoftwareTier::Usable,
        ),
        StageFallbackAction::UseAdapter(0)
    );

    // Subcase 2: GL stage has only software (e.g. Weston pixman + RADV where
    // RADV lacked surface support and GL only found llvmpipe) -> preserved
    // Vulkan llvmpipe beats GL llvmpipe (preserving Vulkan COPY_SRC readback).
    assert_eq!(
        decide_stage_fallback(
            Some((0, StartupAttemptTier::Software)),
            false,
            PreservedSoftwareTier::Usable,
        ),
        StageFallbackAction::UseSoftwareFallback
    );

    // Subcase 3: Preserved stage was degraded pre-24.0.2 X11 lavapipe and GL
    // stage has usable software -> usable GL software wins.
    assert_eq!(
        decide_stage_fallback(
            Some((0, StartupAttemptTier::Software)),
            false,
            PreservedSoftwareTier::Degraded,
        ),
        StageFallbackAction::UseAdapter(0)
    );

    // Subcase 4: GL stage has no usable adapter (or panics) -> fall back to
    // the preserved Vulkan software stage instead of exhausting.
    assert_eq!(
        decide_stage_fallback(None, false, PreservedSoftwareTier::Usable),
        StageFallbackAction::UseSoftwareFallback
    );
    assert_eq!(
        decide_stage_fallback(None, false, PreservedSoftwareTier::Degraded),
        StageFallbackAction::UseSoftwareFallback
    );

    // Once on the preserved software stage (no remaining stages, no fallback),
    // the software adapter is selected directly.
    let sw_pick_again = choose_startup_adapter_on(
        &stage0_candidates,
        high_performance(),
        &choice,
        StartupOs::Other,
        StartupBackendPolicy::Default,
    )
    .expect("llvmpipe remains");
    assert_eq!(
        decide_stage_fallback(
            Some((sw_pick_again.index, adapter_tier_for_info(&vk_sw, false))),
            false,
            PreservedSoftwareTier::None,
        ),
        StageFallbackAction::UseAdapter(1)
    );
}

#[test]
fn linux_pre_present_vulkan_failure_reopens_into_same_gpu_gl_then_exhausts() {
    let plan = instance_backend_plan(
        StartupOs::Other,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    let vk_gpu = full_adapter_info(
        "Intel HD Graphics 4000",
        0x8086,
        0x0166,
        wgpu::DeviceType::IntegratedGpu,
        wgpu::Backend::Vulkan,
        "Intel open-source Mesa driver",
        "Mesa 25.0.0",
    );
    let gl_gpu = full_adapter_info(
        "Intel HD Graphics 4000",
        0x8086,
        0x0166,
        wgpu::DeviceType::IntegratedGpu,
        wgpu::Backend::Gl,
        "crocus",
        "Mesa 25.0.0",
    );

    // Pre-present failure recorded the Vulkan adapter in SkipFailed.
    let mut choice = StartupAdapterChoice::Ranked;
    choice.record_failure(AdapterIdentity::from_info(&vk_gpu));

    // Reopening the plan classifies stage 0 (excluded Vulkan GPU) as Empty and
    // proceeds immediately to stage 1 (same-GPU GL) with the display handle.
    let mut probed = Vec::new();
    let reopened = run_startup_backend_plan(
        plan.clone(),
        Some("display-handle"),
        |backends, display| {
            probed.push((backends, display));
            let infos = if backends == wgpu::Backends::VULKAN {
                vec![vk_gpu.clone()]
            } else {
                vec![gl_gpu.clone()]
            };
            (backends, infos)
        },
        |infos| classify_startup_attempt_infos(infos, false, &choice),
    )
    .expect("reopen after Vulkan pre-present failure must select same-GPU GL");
    assert_eq!(reopened.instance, wgpu::Backends::GL);
    assert_eq!(
        probed,
        vec![
            (wgpu::Backends::VULKAN, None),
            (wgpu::Backends::GL, Some("display-handle")),
        ]
    );

    // If the GL adapter also fails before first present, both backends are
    // excluded and reopening leaves no eligible adapter (clean exhaustion).
    choice.record_failure(AdapterIdentity::from_info(&gl_gpu));
    let exhausted = run_startup_backend_plan(
        plan,
        Some("display-handle"),
        |backends, _display| {
            let infos = if backends == wgpu::Backends::VULKAN {
                vec![vk_gpu.clone()]
            } else {
                vec![gl_gpu.clone()]
            };
            (backends, infos)
        },
        |infos| classify_startup_attempt_infos(infos, false, &choice),
    )
    .expect("probe itself still returns last instance for adapter filtering");
    let final_candidates: Vec<StartupAdapterCandidate> = exhausted
        .adapters
        .iter()
        .map(|info| StartupAdapterCandidate {
            identity: AdapterIdentity::from_info(info),
            device_type: info.device_type,
            surface_compatible: true,
        })
        .collect();
    let final_pick = choose_startup_adapter_on(
        &final_candidates,
        high_performance(),
        &choice,
        StartupOs::Other,
        StartupBackendPolicy::Default,
    );
    assert_eq!(
        decide_stage_fallback(
            final_pick.map(|p| (p.index, adapter_tier_for_info(&gl_gpu, false))),
            !exhausted.remaining.attempts.is_empty(),
            PreservedSoftwareTier::None,
        ),
        StageFallbackAction::Exhausted
    );
}

#[test]
fn panicking_backend_probe_falls_through_to_next_stage() {
    let plan = instance_backend_plan(
        StartupOs::Other,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    let mut probed = Vec::new();
    let opened = run_startup_backend_plan(
        plan,
        Some("display-handle"),
        |backends, display| {
            probed.push((backends, display));
            if backends == wgpu::Backends::VULKAN {
                panic!("simulated Vulkan loader panic");
            }
            (backends, vec![StartupAttemptTier::Hardware])
        },
        |tiers| tiers[0],
    )
    .expect("fallback stage must succeed after primary stage panics");
    assert_eq!(opened.instance, wgpu::Backends::GL);
    assert_eq!(opened.adapters, vec![StartupAttemptTier::Hardware]);
    assert_eq!(
        probed,
        vec![
            (wgpu::Backends::VULKAN, None),
            (wgpu::Backends::GL, Some("display-handle")),
        ]
    );
}

#[test]
fn software_vulkan_falls_through_to_gl_and_survives_panicking_egl() {
    let plan = instance_backend_plan(
        StartupOs::Other,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );

    // Subcase 1: Vulkan software-only + GL hardware -> GL hardware wins.
    let opened_hw = run_startup_backend_plan(
        plan.clone(),
        Some("display-handle"),
        |backends, _display| {
            let tier = if backends == wgpu::Backends::VULKAN {
                StartupAttemptTier::Software
            } else {
                StartupAttemptTier::Hardware
            };
            (backends, vec![tier])
        },
        |tiers| tiers[0],
    )
    .expect("GL hardware must beat Vulkan CPU");
    assert_eq!(opened_hw.instance, wgpu::Backends::GL);

    // Subcase 2: Vulkan software-only + panicking EGL -> Vulkan software survives.
    let opened_sw = run_startup_backend_plan(
        plan.clone(),
        Some("display-handle"),
        |backends, _display| {
            if backends == wgpu::Backends::GL {
                panic!("simulated khronos-egl EGL_NO_DISPLAY panic");
            }
            (backends, vec![StartupAttemptTier::Software])
        },
        |tiers| tiers[0],
    )
    .expect("Vulkan software must survive a panicking EGL fallback");
    assert_eq!(opened_sw.instance, wgpu::Backends::VULKAN);

    // Subcase 3: Degraded Vulkan lavapipe (< Mesa 24.0.2 on X11) + GL software -> GL software wins.
    let opened_gl_sw = run_startup_backend_plan(
        plan.clone(),
        Some("display-handle"),
        |backends, _display| {
            let tier = if backends == wgpu::Backends::VULKAN {
                StartupAttemptTier::DegradedSoftware
            } else {
                StartupAttemptTier::Software
            };
            (backends, vec![tier])
        },
        |tiers| tiers[0],
    )
    .expect("usable GL software must beat degraded X11 lavapipe");
    assert_eq!(opened_gl_sw.instance, wgpu::Backends::GL);

    // Subcase 4: Every stage panics -> clean Err instead of aborting the worker thread.
    let err = run_startup_backend_plan::<wgpu::Backends, StartupAttemptTier, &str, _, _>(
        plan,
        Some("display-handle"),
        |backends, _display| panic!("boom in {backends:?}"),
        |tiers| tiers[0],
    )
    .expect_err("all-panicking stages must return Err");
    assert!(err.contains("boom in"), "{err}");
}

#[test]
fn startup_watch_is_silent_before_ten_seconds() {
    let phase = StartupWatchPhase::Device {
        name: "Quadro P620".to_string(),
        driver: "NVK".to_string(),
    };
    assert!(startup_watch_warning(Duration::from_millis(9_900), false, &phase).is_none());
}

#[test]
fn startup_watch_warns_once_at_ten_seconds() {
    let phase = StartupWatchPhase::Device {
        name: "Quadro P620".to_string(),
        driver: "NVK".to_string(),
    };
    let warning =
        startup_watch_warning(Duration::from_secs(10), false, &phase).expect("one warning at 10s");
    assert!(warning.contains("Quadro P620"), "{warning}");
    assert!(warning.contains("NVK"), "{warning}");
    assert!(warning.contains("WGPU_BACKEND=gl"), "{warning}");
    assert!(warning.contains("NEOMACS_GPU=integrated"), "{warning}");
    assert!(startup_watch_warning(Duration::from_secs(30), true, &phase).is_none());
}

#[test]
fn startup_watch_names_enumeration_before_an_adapter_exists() {
    let warning = startup_watch_warning(
        Duration::from_secs(10),
        false,
        &StartupWatchPhase::Enumeration,
    )
    .expect("enumeration warning at 10s");
    assert!(warning.contains("enumeration"), "{warning}");
    assert!(warning.contains("WGPU_BACKEND=gl"), "{warning}");
    assert!(warning.contains("NEOMACS_GPU=integrated"), "{warning}");
}

#[test]
fn enumeration_warning_names_vk_driver_files() {
    let warning = startup_watch_warning(
        Duration::from_secs(10),
        false,
        &StartupWatchPhase::Enumeration,
    )
    .expect("enumeration warning");
    assert!(warning.contains("WGPU_BACKEND=gl"), "{warning}");
    assert!(warning.contains("VK_DRIVER_FILES"), "{warning}");
}

#[test]
fn device_line_names_the_adapter_after_enumeration_warned() {
    assert!(
        startup_device_watch_line(Duration::from_millis(9_900), false, "Quadro P620", "NVK")
            .is_none()
    );
    let line = startup_device_watch_line(Duration::from_secs(65), false, "Quadro P620", "NVK")
        .expect("device line after the enumeration warning");
    assert!(line.contains("Quadro P620"), "{line}");
    assert!(line.contains("NVK"), "{line}");
    assert!(
        startup_device_watch_line(Duration::from_secs(65), true, "Quadro P620", "NVK").is_none()
    );
}

#[test]
fn integrated_scope_drops_discrete_quadro_and_keeps_intel() {
    let adapters = [
        candidate("Quadro P620", 0x10de, 0x1cb6, wgpu::DeviceType::DiscreteGpu),
        candidate("Intel UHD", 0x8086, 0x3e92, wgpu::DeviceType::IntegratedGpu),
    ];
    let decision = integrated_startup_scope(&adapters, StartupGpuScope::Integrated);
    assert_eq!(decision.indexes, vec![1]);
    assert_eq!(decision.skipped_names, vec!["Quadro P620".to_string()]);
    assert!(!decision.restored_discrete);
}

#[test]
fn integrated_scope_restores_discrete_when_nothing_else_supports_the_surface() {
    let mut adapters = [
        candidate("Quadro P620", 0x10de, 0x1cb6, wgpu::DeviceType::DiscreteGpu),
        candidate("Intel UHD", 0x8086, 0x3e92, wgpu::DeviceType::IntegratedGpu),
    ];
    adapters[1].surface_compatible = false;
    let decision = integrated_startup_scope(&adapters, StartupGpuScope::Integrated);
    assert!(decision.restored_discrete);
    assert_eq!(decision.indexes, vec![0, 1]);
    assert_eq!(decision.skipped_names, vec!["Quadro P620".to_string()]);
}

#[test]
fn any_scope_keeps_discrete_and_integrated() {
    let adapters = [
        candidate("Quadro P620", 0x10de, 0x1cb6, wgpu::DeviceType::DiscreteGpu),
        candidate("Intel UHD", 0x8086, 0x3e92, wgpu::DeviceType::IntegratedGpu),
    ];
    let decision = integrated_startup_scope(&adapters, StartupGpuScope::Any);
    assert_eq!(decision.indexes, vec![0, 1]);
    assert!(decision.skipped_names.is_empty());
    assert!(!decision.restored_discrete);
}

#[test]
fn startup_watch_arms_a_deadline_until_the_empty_poll_warns() {
    let started = observe_platform_now();
    let phase = StartupWatchPhase::Enumeration;
    assert_eq!(
        watch_deadline_for(started, false),
        Some(started.plus(Duration::from_secs(10)))
    );
    assert!(watch_deadline_for(started, true).is_none());
    let early = drive_startup_watch(
        started,
        false,
        started.plus(Duration::from_millis(9_900)),
        StartupWorkerPoll::Empty,
        &phase,
    );
    assert!(early.warning.is_none());
    assert!(!early.warned);
    assert_eq!(early.deadline, watch_deadline_for(started, early.warned));

    let due = drive_startup_watch(
        started,
        false,
        started.plus(Duration::from_secs(10)),
        StartupWorkerPoll::Empty,
        &phase,
    );
    let warning = due.warning.expect("empty poll at 10s warns");
    assert!(warning.contains("enumeration"), "{warning}");
    assert!(warning.contains("WGPU_BACKEND=gl"), "{warning}");
    assert!(warning.contains("NEOMACS_GPU=integrated"), "{warning}");
    assert!(due.warned);
    assert!(due.deadline.is_none());

    let again = drive_startup_watch(
        started,
        true,
        started.plus(Duration::from_secs(30)),
        StartupWorkerPoll::Empty,
        &phase,
    );
    assert!(again.warning.is_none());
    assert!(again.deadline.is_none());
}

#[test]
fn finished_startup_does_not_warn_that_it_is_still_running() {
    let started = observe_platform_now();
    let phase = StartupWatchPhase::Device {
        name: "Quadro P620".to_string(),
        driver: "NVK".to_string(),
    };
    let step = drive_startup_watch(
        started,
        false,
        started.plus(Duration::from_secs(65)),
        StartupWorkerPoll::Finished,
        &phase,
    );
    assert!(
        step.warning.is_none(),
        "a finished worker is not still running: {:?}",
        step.warning
    );
    assert!(step.deadline.is_none());
}

#[test]
fn two_failed_adapters_stay_excluded() {
    let adapters = [
        candidate("Quadro P620", 0x10de, 0x1cb6, wgpu::DeviceType::DiscreteGpu),
        candidate("Intel UHD", 0x8086, 0x3e92, wgpu::DeviceType::IntegratedGpu),
    ];
    let mut choice = StartupAdapterChoice::Ranked;
    choice.record_failure(adapters[0].identity.clone());
    let second = choose_startup_adapter(&adapters, high_performance(), &choice)
        .expect("the integrated adapter is still eligible");
    assert_eq!(second.index, 1);
    choice.record_failure(adapters[1].identity.clone());
    assert!(
        choose_startup_adapter(&adapters, high_performance(), &choice).is_none(),
        "both hardware adapters failed; do not return to the first"
    );
}

#[test]
fn two_failed_hardware_adapters_fall_back_to_cpu_then_exhaust() {
    let adapters = [
        candidate("Quadro P620", 0x10de, 0x1cb6, wgpu::DeviceType::DiscreteGpu),
        candidate("Intel UHD", 0x8086, 0x3e92, wgpu::DeviceType::IntegratedGpu),
        candidate("llvmpipe", 0x10005, 0, wgpu::DeviceType::Cpu),
    ];
    let mut choice = StartupAdapterChoice::Ranked;
    choice.record_failure(adapters[0].identity.clone());
    choice.record_failure(adapters[1].identity.clone());
    let software = choose_startup_adapter(&adapters, high_performance(), &choice)
        .expect("software remains after both hardware adapters fail");
    assert_eq!(software.index, 2);
    assert!(software.software);
    choice.record_failure(adapters[2].identity.clone());
    assert!(choose_startup_adapter(&adapters, high_performance(), &choice).is_none());
}

#[test]
fn explicit_vulkan_backend_keeps_vulkan_on_windows() {
    let adapters = [
        intel(
            "Intel Iris Plus (DX12)",
            wgpu::Backend::Dx12,
            wgpu::DeviceType::IntegratedGpu,
        ),
        intel(
            "Intel Iris Plus (Vulkan)",
            wgpu::Backend::Vulkan,
            wgpu::DeviceType::IntegratedGpu,
        ),
    ];
    let pick = choose_startup_adapter_on(
        &adapters,
        high_performance(),
        &StartupAdapterChoice::Ranked,
        StartupOs::Windows,
        StartupBackendPolicy::Explicit(wgpu::Backend::Vulkan),
    )
    .expect("explicit Vulkan remains");
    assert_eq!(pick.index, 1);
    assert_eq!(adapters[pick.index].identity.backend, wgpu::Backend::Vulkan);
}
