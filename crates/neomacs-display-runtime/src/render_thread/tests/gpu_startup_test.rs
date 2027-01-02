use super::*;
use neomacs_display_protocol::frame_time::observe_platform_now;
use std::time::Duration;
use winit::{
    event::{Ime, Modifiers, MouseScrollDelta, TouchPhase},
    keyboard::ModifiersState,
};

fn assert_message_row(message: &str, must: &[&str], must_not: &[&str]) {
    for needle in must {
        assert!(message.contains(needle), "missing {needle} in {message}");
    }
    for needle in must_not {
        assert!(
            !message.contains(needle),
            "unexpected {needle} in {message}"
        );
    }
}

/// One row per platform and failure kind. Debian package names appear only
/// on a Linux missing loader. A panic names the driver, not an install hint.
#[test]
fn startup_message_matches_platform_and_cause() {
    let debian = [
        "libegl1",
        "libvulkan1",
        "libgl1-mesa-dri",
        "mesa-vulkan-drivers",
    ];
    let rows: [(StartupOs, &[ProbedLoader], &[&str], &[&str]); 6] = [
        (
            StartupOs::Other,
            &[ProbedLoader::Vulkan, ProbedLoader::Egl],
            &[
                "no GPU backend loaded",
                "Tried libvulkan.so.1, libEGL.so.1",
                "Install one loader (libegl1 | libvulkan1)",
                "libgl1-mesa-dri",
                "mesa-vulkan-drivers",
                "neomacs -nw",
                "driver init returned nothing",
            ],
            &["libgles2", "libGLESv2"],
        ),
        (
            StartupOs::MacOs,
            &[ProbedLoader::Metal],
            &[
                "no GPU backend loaded",
                "Tried Metal",
                "driver init returned nothing",
            ],
            debian.as_slice(),
        ),
        (
            StartupOs::Windows,
            &[ProbedLoader::Dx12, ProbedLoader::Gl, ProbedLoader::Vulkan],
            &[
                "no GPU backend loaded",
                "Tried DX12, OpenGL, Vulkan",
                "driver init returned nothing",
            ],
            debian.as_slice(),
        ),
        (
            StartupOs::Other,
            &[ProbedLoader::Vulkan, ProbedLoader::Egl],
            &[
                "the GPU driver is present but broken",
                "Every startup probe panicked",
                "Tried libvulkan.so.1, libEGL.so.1",
                "boom in Vulkan",
            ],
            &[
                "Install one loader",
                "libegl1",
                "libvulkan1",
                "libgl1-mesa-dri",
                "neomacs -nw",
            ],
        ),
        (
            StartupOs::MacOs,
            &[ProbedLoader::Metal],
            &[
                "the GPU driver is present but broken",
                "Tried Metal",
                "boom in Vulkan",
            ],
            &["Install one loader", "libegl1", "libvulkan1"],
        ),
        (
            StartupOs::Windows,
            &[ProbedLoader::Dx12, ProbedLoader::Gl],
            &[
                "the GPU driver is present but broken",
                "Tried DX12, OpenGL",
                "boom in Vulkan",
            ],
            &["Install one loader", "libegl1", "libvulkan1"],
        ),
    ];
    for (index, (os, tried, must, must_not)) in rows.into_iter().enumerate() {
        let kind = if index < 3 {
            GpuStartupKind::NoBackendLoaded {
                os,
                tried: tried.to_vec(),
                detail: "driver init returned nothing".to_string(),
            }
        } else {
            GpuStartupKind::ProbesPanicked {
                os,
                tried: tried.to_vec(),
                panics: "boom in Vulkan".to_string(),
            }
        };
        assert_message_row(&kind.user_message(), must, must_not);
    }

    let empty = backend_plan_exhausted(StartupOs::Other, Vec::new(), &[]);
    let GpuStartupKind::NoBackendLoaded { tried, detail, .. } = &empty else {
        panic!("an empty panic list is NoBackendLoaded, got {empty:?}");
    };
    assert!(tried.is_empty());
    assert_eq!(detail, "no startup GPU backend attempt succeeded");
    assert_message_row(
        &empty.user_message(),
        &[
            "Tried no backend",
            "Install one loader (libegl1 | libvulkan1)",
        ],
        &["libGLESv2"],
    );
}

#[test]
fn surface_failure_kind_follows_hal_presence_not_error_text() {
    let sentence = "Failed to create surface for any enabled backend: {}".to_string();
    let tried = vec![ProbedLoader::Vulkan];
    let missing = classify_surface_failure(
        StartupOs::Other,
        tried.clone(),
        false,
        "driver init returned nothing".to_string(),
    );
    assert!(
        matches!(
            missing,
            GpuStartupKind::NoBackendLoaded {
                os: StartupOs::Other,
                ..
            }
        ),
        "a sentence is not required to select NoBackendLoaded: {missing:?}"
    );
    let missing_text = missing.user_message();
    assert!(
        missing_text.contains("Install one loader (libegl1 | libvulkan1)"),
        "{missing_text}"
    );
    assert!(missing_text.contains("libvulkan.so.1"), "{missing_text}");
    assert!(
        !missing_text.contains("libEGL.so.1"),
        "an unprobed loader is not listed as tried: {missing_text}"
    );
    let loaded = classify_surface_failure(StartupOs::Windows, tried, true, sentence.clone());
    assert_eq!(
        loaded,
        GpuStartupKind::SurfaceCreateFailed { detail: sentence },
        "a loaded HAL keeps wgpu's text, including the empty-map sentence"
    );
    assert!(
        !loaded.user_message().contains("libegl1"),
        "a Windows surface failure must not name a Debian package"
    );
    assert_eq!(
        GpuStartupKind::WorkerExited {
            phase: StartupWorkerPhase::Device
        }
        .user_message(),
        "GPU device worker exited without a result"
    );
}

#[test]
fn first_present_probe_is_opt_in() {
    use std::ffi::OsStr;
    assert!(super::super::frame_stats::report_first_present(Some(
        OsStr::new("1")
    )));
    assert!(!super::super::frame_stats::report_first_present(None));
    assert!(!super::super::frame_stats::report_first_present(Some(
        OsStr::new("0")
    )));
    assert!(!super::super::frame_stats::report_first_present(Some(
        OsStr::new("true")
    )));
}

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
        source: winit::event::ScrollSource::Unknown,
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
            source: winit::event::ScrollSource::Unknown,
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
        source: winit::event::ScrollSource::Unknown,
        timestamp: None,
    };
    input.defer_input(entered.clone()).unwrap();
    input.defer_input(wheel.clone()).unwrap();

    assert_eq!(input.pop_front(), Some(entered));
    assert_eq!(input.pop_front(), Some(wheel));
    assert!(input.is_empty());
}

#[test]
fn pending_native_input_defers_and_replays_pinch_gesture_in_order() {
    use winit::{dpi::PhysicalPosition, event::PointerKind};

    let mut input = StartupInputReplay::new(WindowId::from_raw(1));
    let events = vec![
        WindowEvent::PointerEntered {
            device_id: None,
            position: PhysicalPosition::new(100.0, 120.0),
            primary: true,
            kind: PointerKind::Mouse,
        },
        WindowEvent::PinchGesture {
            device_id: None,
            delta: 0.1,
            phase: TouchPhase::Started,
        },
        WindowEvent::PinchGesture {
            device_id: None,
            delta: 0.2,
            phase: TouchPhase::Moved,
        },
        WindowEvent::PinchGesture {
            device_id: None,
            delta: 0.0,
            phase: TouchPhase::Ended,
        },
        WindowEvent::ModifiersChanged(Modifiers::default()),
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
            drivers: AttemptDrivers::Installed,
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
            drivers: AttemptDrivers::Installed,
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
            drivers: AttemptDrivers::Installed,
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
                drivers: AttemptDrivers::Installed,
            },
            InstanceBackendAttempt {
                backends: wgpu::Backends::GL,
                fallback: true,
                drivers: AttemptDrivers::Installed,
            },
            InstanceBackendAttempt {
                backends: wgpu::Backends::VULKAN,
                fallback: true,
                drivers: AttemptDrivers::Installed,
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
                drivers: AttemptDrivers::Installed,
            },
            InstanceBackendAttempt {
                backends: wgpu::Backends::GL,
                fallback: true,
                drivers: AttemptDrivers::Installed,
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
            drivers: AttemptDrivers::Installed,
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
            drivers: AttemptDrivers::Installed,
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
            drivers: AttemptDrivers::Installed,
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
            drivers: AttemptDrivers::Installed,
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
        StartupOs::Other,
        plan,
        Some("display-handle"),
        by_backends(|backends, display| {
            probed.push((backends, display));
            (backends, vec![StartupAttemptTier::Hardware])
        }),
        |tiers| tiers[0],
    )
    .expect("hardware Vulkan succeeds");
    assert_eq!(opened.instance, wgpu::Backends::VULKAN);
    assert_eq!(opened.adapters, vec![StartupAttemptTier::Hardware]);
    assert_eq!(
        opened.probed,
        vec![ProbedLoader::Vulkan],
        "a Vulkan hardware hit must not record the GL loader that was not opened"
    );
    assert_eq!(
        opened.remaining,
        RemainingStartupPlan {
            attempts: vec![InstanceBackendAttempt {
                backends: wgpu::Backends::GL,
                fallback: true,
                drivers: AttemptDrivers::Installed,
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
        StartupOs::Other,
        plan,
        Some("display-handle"),
        by_backends(|backends, display| {
            probed.push((backends, display));
            let infos = if backends == wgpu::Backends::VULKAN {
                vec![vk_gpu.clone()]
            } else {
                vec![gl_gpu.clone()]
            };
            (backends, infos)
        }),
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
            None,
        ),
        StageFallbackAction::ProbeRemainingStages {
            preserve_software: None,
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
            None,
        ),
        StageFallbackAction::ProbeRemainingStages {
            preserve_software: None,
        }
    );

    let stage1 = run_startup_backend_plan(
        StartupOs::Other,
        stage0.remaining.attempts,
        stage0.remaining.display,
        by_backends(|backends, display| {
            probed.push((backends, display));
            (backends, vec![gl_gpu.clone()])
        }),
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
            None,
        ),
        StageFallbackAction::UseAdapter(0)
    );
}

#[derive(Clone)]
struct FakeAdapter {
    info: wgpu::AdapterInfo,
    surface_compatible: bool,
}

struct FakeStageOps {
    os: StartupOs,
    display_is_x11: bool,
    fail_surface_backends: Vec<wgpu::Backends>,
    missing_loader_backends: Vec<wgpu::Backends>,
}

impl StartupStageOps for FakeStageOps {
    type Instance = wgpu::Backends;
    type Surface = wgpu::Backends;
    type Adapter = FakeAdapter;
    type Stages = RemainingStartupPlan<&'static str>;

    fn stages_empty(stages: &Self::Stages) -> bool {
        stages.attempts.is_empty()
    }

    fn empty_stages() -> Self::Stages {
        RemainingStartupPlan {
            attempts: Vec::new(),
            display: None,
        }
    }

    fn create_surface(
        &mut self,
        instance: &Self::Instance,
        probed: &[ProbedLoader],
    ) -> Result<Self::Surface, GpuStartupKind> {
        if self.missing_loader_backends.contains(instance) {
            return Err(classify_surface_failure(
                self.os,
                probed.to_vec(),
                false,
                format!("simulated missing loader on {instance:?}"),
            ));
        }
        if self.fail_surface_backends.contains(instance) {
            Err(GpuStartupKind::SurfaceCreateFailed {
                detail: format!("simulated create_surface failure on {instance:?}"),
            })
        } else {
            Ok(*instance)
        }
    }

    fn select_adapter(
        &mut self,
        adapters: &[Self::Adapter],
        _surface: &Self::Surface,
        choice: &StartupAdapterChoice,
    ) -> Option<(Self::Adapter, StartupAttemptTier)> {
        let candidates: Vec<StartupAdapterCandidate> = adapters
            .iter()
            .map(|a| StartupAdapterCandidate {
                identity: AdapterIdentity::from_info(&a.info),
                device_type: a.info.device_type,
                surface_compatible: a.surface_compatible,
            })
            .collect();
        let pick = choose_startup_adapter_on(
            &candidates,
            high_performance(),
            choice,
            self.os,
            StartupBackendPolicy::Default,
        )?;
        let adapter = adapters[pick.index].clone();
        let tier = adapter_tier_for_info(&adapter.info, self.display_is_x11);
        Some((adapter, tier))
    }

    fn adapter_identity(&self, adapter: &Self::Adapter) -> AdapterIdentity {
        AdapterIdentity::from_info(&adapter.info)
    }
}

/// Drive `StagedFallbackMachine` through the production async `PendingGpu`
/// transition helpers (`advance_async_adapters_reply`,
/// `advance_async_device_error`, `map_stage_step_to_async_action`).
fn run_async_machine_driver<Open, Req>(
    initial_stages: RemainingStartupPlan<&'static str>,
    initial_choice: StartupAdapterChoice,
    ops: &mut FakeStageOps,
    mut open_stages: Open,
    mut request_device: Req,
) -> Result<(ActiveStage<FakeStageOps>, StartupAdapterChoice), (String, StartupAdapterChoice)>
where
    Open: FnMut(
        RemainingStartupPlan<&'static str>,
        &StartupAdapterChoice,
    ) -> Result<OpenedStageData<FakeStageOps>, GpuStartupKind>,
    Req: FnMut(&FakeAdapter) -> Result<(), String>,
{
    let mut machine = StagedFallbackMachine::new(initial_choice);
    let mut action = map_stage_step_to_async_action(StageStep::ProbeStages {
        stages: initial_stages,
        choice: machine.choice().clone(),
    });
    loop {
        match action {
            AsyncStepAction::SpawnAdapters { stages, choice } => {
                let opened = open_stages(stages, &choice);
                action = advance_async_adapters_reply(&mut machine, opened, ops);
            }
            AsyncStepAction::SpawnDevice { adapter } => match request_device(&adapter) {
                Ok(()) => {
                    return machine
                        .finish_active()
                        .map_err(|(choice, _)| ("missing active stage".to_string(), choice));
                }
                Err(error) => {
                    action = advance_async_device_error(&mut machine, error, ops);
                }
            },
            AsyncStepAction::Fail { error, choice } => return Err((error.to_string(), choice)),
        }
    }
}

/// A probe that only looks at an attempt's backends.
fn by_backends<D, R>(
    mut probe: impl FnMut(wgpu::Backends, Option<D>) -> R,
) -> impl FnMut(&InstanceBackendAttempt, Option<D>) -> R {
    move |attempt, display| probe(attempt.backends, display)
}

fn open_fake_stages<Probe>(
    stages: RemainingStartupPlan<&'static str>,
    choice: &StartupAdapterChoice,
    display_is_x11: bool,
    probe: Probe,
) -> Result<OpenedStageData<FakeStageOps>, GpuStartupKind>
where
    Probe: FnMut(wgpu::Backends, Option<&'static str>) -> (wgpu::Backends, Vec<FakeAdapter>),
{
    let opened = run_startup_backend_plan(
        StartupOs::Other,
        stages.attempts,
        stages.display,
        by_backends(probe),
        |adapters| {
            let infos: Vec<wgpu::AdapterInfo> = adapters.iter().map(|a| a.info.clone()).collect();
            classify_startup_attempt_infos(&infos, display_is_x11, choice)
        },
    )?;
    Ok(OpenedStageData {
        instance: opened.instance,
        adapters: opened.adapters,
        remaining: opened.remaining,
        preserved_software: opened.preserved_software,
        probed: opened.probed,
    })
}

#[test]
fn vulkan_software_plus_gl_hardware_falls_back_to_lavapipe_when_gl_fails() {
    let vk_sw = FakeAdapter {
        info: full_adapter_info(
            "llvmpipe",
            0x10005,
            0,
            wgpu::DeviceType::Cpu,
            wgpu::Backend::Vulkan,
            "llvmpipe",
            "Mesa 25.2.0",
        ),
        surface_compatible: true,
    };
    let gl_hw_ok_surface = FakeAdapter {
        info: full_adapter_info(
            "NVIDIA GeForce RTX 4090",
            0x10de,
            0x2684,
            wgpu::DeviceType::Other,
            wgpu::Backend::Gl,
            "NVIDIA",
            "4.6.0 NVIDIA",
        ),
        surface_compatible: true,
    };
    let gl_hw_no_surface = FakeAdapter {
        surface_compatible: false,
        ..gl_hw_ok_surface.clone()
    };

    // First verify `run_startup_backend_plan` preserves Vulkan llvmpipe when GL hardware wins.
    let plan = instance_backend_plan(
        StartupOs::Other,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    let opened = open_fake_stages(
        RemainingStartupPlan {
            attempts: plan.clone(),
            display: Some("display"),
        },
        &StartupAdapterChoice::Ranked,
        false,
        |backends, _| {
            if backends == wgpu::Backends::VULKAN {
                (backends, vec![vk_sw.clone()])
            } else {
                (backends, vec![gl_hw_ok_surface.clone()])
            }
        },
    )
    .expect("GL hardware wins stage 1");
    assert_eq!(opened.instance, wgpu::Backends::GL);
    let preserved = opened
        .preserved_software
        .expect("Vulkan llvmpipe must be preserved when GL hardware wins");
    assert_eq!(preserved.instance, wgpu::Backends::VULKAN);
    assert_eq!(
        preserved.rank,
        PreservedSoftwareRank::EarlierStage(SoftwareFallbackQuality::Usable)
    );

    // Now drive BOTH async (`StagedFallbackMachine`) and sync (`run_sync_staged_startup`)
    // across all 3 GL failure modes: create_surface error, surface-incompatible, device error.
    for (mode, fail_surface, gl_adapter, fail_gl_device) in [
        ("create_surface_err", true, gl_hw_ok_surface.clone(), false),
        ("surface_incompatible", false, gl_hw_no_surface, false),
        ("device_request_err", false, gl_hw_ok_surface, true),
    ] {
        let initial = RemainingStartupPlan {
            attempts: plan.clone(),
            display: Some("display"),
        };
        let mut ops_async = FakeStageOps {
            os: StartupOs::Other,
            display_is_x11: false,
            fail_surface_backends: if fail_surface {
                vec![wgpu::Backends::GL]
            } else {
                vec![]
            },
            missing_loader_backends: vec![],
        };
        let (async_active, _) = run_async_machine_driver(
            initial,
            StartupAdapterChoice::Ranked,
            &mut ops_async,
            |stages, choice| {
                open_fake_stages(stages, choice, false, |backends, _| {
                    if backends == wgpu::Backends::VULKAN {
                        (backends, vec![vk_sw.clone()])
                    } else {
                        (backends, vec![gl_adapter.clone()])
                    }
                })
            },
            |adapter| {
                if fail_gl_device && adapter.info.backend == wgpu::Backend::Gl {
                    Err("GL device request failed".to_string())
                } else {
                    Ok(())
                }
            },
        )
        .unwrap_or_else(|(e, _)| panic!("async fallback to lavapipe failed for {mode}: {e}"));
        assert_eq!(
            async_active.adapter.info.backend,
            wgpu::Backend::Vulkan,
            "async {mode} must fall back to preserved Vulkan llvmpipe"
        );
        assert_eq!(async_active.adapter.info.name, "llvmpipe");

        let mut ops_sync = FakeStageOps {
            os: StartupOs::Other,
            display_is_x11: false,
            fail_surface_backends: if fail_surface {
                vec![wgpu::Backends::GL]
            } else {
                vec![]
            },
            missing_loader_backends: vec![],
        };
        let (sync_active, (), _) = run_sync_staged_startup(
            RemainingStartupPlan {
                attempts: plan.clone(),
                display: Some("display"),
            },
            StartupAdapterChoice::Ranked,
            &mut ops_sync,
            |stages, choice| {
                open_fake_stages(stages, choice, false, |backends, _| {
                    if backends == wgpu::Backends::VULKAN {
                        (backends, vec![vk_sw.clone()])
                    } else {
                        (backends, vec![gl_adapter.clone()])
                    }
                })
            },
            |adapter| {
                if fail_gl_device && adapter.info.backend == wgpu::Backend::Gl {
                    Err(SyncDeviceError::PrePresent(
                        "GL device request failed".to_string(),
                    ))
                } else {
                    Ok(())
                }
            },
        )
        .unwrap_or_else(|e| panic!("sync fallback to lavapipe failed for {mode}: {}", e.error));
        assert_eq!(
            sync_active.adapter.info.backend,
            wgpu::Backend::Vulkan,
            "sync {mode} must fall back to preserved Vulkan llvmpipe"
        );
        assert_eq!(sync_active.adapter.info.name, "llvmpipe");
    }
}

#[test]
fn async_and_sync_drivers_advance_from_failed_vulkan_device_to_same_gpu_gl() {
    let plan = instance_backend_plan(
        StartupOs::Other,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    let vk_nvk = FakeAdapter {
        info: full_adapter_info(
            "Quadro P620",
            0x10de,
            0x1cb6,
            wgpu::DeviceType::DiscreteGpu,
            wgpu::Backend::Vulkan,
            "NVK",
            "Mesa 25.0.0",
        ),
        surface_compatible: true,
    };
    let gl_nouveau = FakeAdapter {
        info: full_adapter_info(
            "Quadro P620",
            0x10de,
            0x1cb6,
            wgpu::DeviceType::Other,
            wgpu::Backend::Gl,
            "nouveau",
            "Mesa 25.0.0",
        ),
        surface_compatible: true,
    };

    // Async driver: fails NVK device -> lazily opens GL with preserved display -> succeeds.
    let mut async_probed = Vec::new();
    let mut ops_async = FakeStageOps {
        os: StartupOs::Other,
        display_is_x11: false,
        fail_surface_backends: vec![],
        missing_loader_backends: vec![],
    };
    let (async_active, async_choice) = run_async_machine_driver(
        RemainingStartupPlan {
            attempts: plan.clone(),
            display: Some("display"),
        },
        StartupAdapterChoice::Ranked,
        &mut ops_async,
        |stages, choice| {
            open_fake_stages(stages, choice, false, |backends, display| {
                async_probed.push((backends, display));
                if backends == wgpu::Backends::VULKAN {
                    (backends, vec![vk_nvk.clone()])
                } else {
                    (backends, vec![gl_nouveau.clone()])
                }
            })
        },
        |adapter| {
            if adapter.info.backend == wgpu::Backend::Vulkan {
                Err("NVK device request failed".to_string())
            } else {
                Ok(())
            }
        },
    )
    .expect("async driver must advance from failed NVK to same-GPU GL");
    assert_eq!(async_active.adapter.info.backend, wgpu::Backend::Gl);
    assert_eq!(
        async_probed,
        vec![
            (wgpu::Backends::VULKAN, None),
            (wgpu::Backends::GL, Some("display")),
        ]
    );
    assert!(async_choice.excludes(&AdapterIdentity::from_info(&vk_nvk.info)));

    // Sync driver (`init_wgpu`): identical fallback from NVK device error -> same-GPU GL.
    let mut sync_probed = Vec::new();
    let mut ops_sync = FakeStageOps {
        os: StartupOs::Other,
        display_is_x11: false,
        fail_surface_backends: vec![],
        missing_loader_backends: vec![],
    };
    let (sync_active, (), sync_choice) = run_sync_staged_startup(
        RemainingStartupPlan {
            attempts: plan,
            display: Some("display"),
        },
        StartupAdapterChoice::Ranked,
        &mut ops_sync,
        |stages, choice| {
            open_fake_stages(stages, choice, false, |backends, display| {
                sync_probed.push((backends, display));
                if backends == wgpu::Backends::VULKAN {
                    (backends, vec![vk_nvk.clone()])
                } else {
                    (backends, vec![gl_nouveau.clone()])
                }
            })
        },
        |adapter| {
            if adapter.info.backend == wgpu::Backend::Vulkan {
                Err(SyncDeviceError::PrePresent(
                    "NVK device request failed".to_string(),
                ))
            } else {
                Ok(())
            }
        },
    )
    .expect("sync driver must advance from failed NVK to same-GPU GL");
    assert_eq!(sync_active.adapter.info.backend, wgpu::Backend::Gl);
    assert_eq!(
        sync_probed,
        vec![
            (wgpu::Backends::VULKAN, None),
            (wgpu::Backends::GL, Some("display")),
        ]
    );
    assert!(sync_choice.excludes(&AdapterIdentity::from_info(&vk_nvk.info)));
}

#[test]
fn async_and_sync_drivers_recover_software_fallback_when_gl_probe_errors() {
    let plan = instance_backend_plan(
        StartupOs::Other,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    let vk_nvk = FakeAdapter {
        info: full_adapter_info(
            "Quadro P620",
            0x10de,
            0x1cb6,
            wgpu::DeviceType::DiscreteGpu,
            wgpu::Backend::Vulkan,
            "NVK",
            "Mesa 25.0.0",
        ),
        surface_compatible: true,
    };
    let vk_sw = FakeAdapter {
        info: full_adapter_info(
            "llvmpipe",
            0x10005,
            0,
            wgpu::DeviceType::Cpu,
            wgpu::Backend::Vulkan,
            "llvmpipe",
            "Mesa 25.0.0",
        ),
        surface_compatible: true,
    };

    // NVK fails device request -> probes GL while preserving Vulkan llvmpipe ->
    // GL probe panics/errors (broken EGL) -> BOTH async and sync recover via
    // `software_fallback.take()` and succeed on Vulkan llvmpipe.
    let mut ops_async = FakeStageOps {
        os: StartupOs::Other,
        display_is_x11: false,
        fail_surface_backends: vec![],
        missing_loader_backends: vec![],
    };
    let (async_active, _) = run_async_machine_driver(
        RemainingStartupPlan {
            attempts: plan.clone(),
            display: Some("display"),
        },
        StartupAdapterChoice::Ranked,
        &mut ops_async,
        |stages, choice| {
            open_fake_stages(stages, choice, false, |backends, _| {
                if backends == wgpu::Backends::GL {
                    panic!("simulated khronos-egl panic");
                }
                (backends, vec![vk_nvk.clone(), vk_sw.clone()])
            })
        },
        |adapter| {
            if adapter.info.device_type == wgpu::DeviceType::DiscreteGpu {
                Err("NVK device failed".to_string())
            } else {
                Ok(())
            }
        },
    )
    .expect("async driver must fall back to preserved Vulkan llvmpipe on GL probe Err");
    assert_eq!(async_active.adapter.info.backend, wgpu::Backend::Vulkan);
    assert_eq!(async_active.adapter.info.name, "llvmpipe");

    let mut ops_sync = FakeStageOps {
        os: StartupOs::Other,
        display_is_x11: false,
        fail_surface_backends: vec![],
        missing_loader_backends: vec![],
    };
    let (sync_active, (), _) = run_sync_staged_startup(
        RemainingStartupPlan {
            attempts: plan,
            display: Some("display"),
        },
        StartupAdapterChoice::Ranked,
        &mut ops_sync,
        |stages, choice| {
            open_fake_stages(stages, choice, false, |backends, _| {
                if backends == wgpu::Backends::GL {
                    panic!("simulated khronos-egl panic");
                }
                (backends, vec![vk_nvk.clone(), vk_sw.clone()])
            })
        },
        |adapter| {
            if adapter.info.device_type == wgpu::DeviceType::DiscreteGpu {
                Err(SyncDeviceError::PrePresent("NVK device failed".to_string()))
            } else {
                Ok(())
            }
        },
    )
    .expect("sync driver must fall back to preserved Vulkan llvmpipe on GL probe Err");
    assert_eq!(sync_active.adapter.info.backend, wgpu::Backend::Vulkan);
    assert_eq!(sync_active.adapter.info.name, "llvmpipe");
}

#[test]
fn weston_pixman_radv_plus_llvmpipe_keeps_vulkan_llvmpipe_over_gl_llvmpipe() {
    let plan = instance_backend_plan(
        StartupOs::Other,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    let vk_radv_no_surface = FakeAdapter {
        info: full_adapter_info(
            "AMD Radeon RX 7900 XTX",
            0x1002,
            0x744c,
            wgpu::DeviceType::DiscreteGpu,
            wgpu::Backend::Vulkan,
            "radv",
            "Mesa 26.2.2",
        ),
        surface_compatible: false,
    };
    let vk_sw = FakeAdapter {
        info: full_adapter_info(
            "llvmpipe",
            0x10005,
            0,
            wgpu::DeviceType::Cpu,
            wgpu::Backend::Vulkan,
            "llvmpipe",
            "Mesa 26.2.2",
        ),
        surface_compatible: true,
    };
    let gl_sw = FakeAdapter {
        info: full_adapter_info(
            "llvmpipe",
            0x10005,
            0,
            wgpu::DeviceType::Cpu,
            wgpu::Backend::Gl,
            "",
            "4.6 (Core Profile) Mesa 26.2.2",
        ),
        surface_compatible: true,
    };

    let mut ops = FakeStageOps {
        os: StartupOs::Other,
        display_is_x11: false,
        fail_surface_backends: vec![],
        missing_loader_backends: vec![],
    };
    let (active, _) = run_async_machine_driver(
        RemainingStartupPlan {
            attempts: plan,
            display: Some("display"),
        },
        StartupAdapterChoice::Ranked,
        &mut ops,
        |stages, choice| {
            open_fake_stages(stages, choice, false, |backends, _| {
                if backends == wgpu::Backends::VULKAN {
                    (backends, vec![vk_radv_no_surface.clone(), vk_sw.clone()])
                } else {
                    (backends, vec![gl_sw.clone()])
                }
            })
        },
        |_| Ok(()),
    )
    .expect("must select Vulkan llvmpipe over GL llvmpipe");
    assert_eq!(active.adapter.info.backend, wgpu::Backend::Vulkan);
    assert_eq!(active.adapter.info.name, "llvmpipe");
}

#[test]
fn windows_three_stage_lazy_fallback_dx12_to_gl_to_vulkan_to_warp() {
    let plan = instance_backend_plan(
        StartupOs::Windows,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    let dx12_hw = FakeAdapter {
        info: full_adapter_info(
            "Intel Iris Plus (DX12)",
            0x8086,
            0x8a52,
            wgpu::DeviceType::IntegratedGpu,
            wgpu::Backend::Dx12,
            "",
            "",
        ),
        surface_compatible: true,
    };
    let dx12_warp = FakeAdapter {
        info: full_adapter_info(
            "Microsoft Basic Render Driver",
            0x1414,
            0x008c,
            wgpu::DeviceType::Cpu,
            wgpu::Backend::Dx12,
            "",
            "",
        ),
        surface_compatible: true,
    };
    let gl_hw = FakeAdapter {
        info: full_adapter_info(
            "Intel Iris Plus (GL)",
            0x8086,
            0x8a52,
            wgpu::DeviceType::IntegratedGpu,
            wgpu::Backend::Gl,
            "",
            "",
        ),
        surface_compatible: true,
    };
    let vk_hw = FakeAdapter {
        info: full_adapter_info(
            "Intel Iris Plus (Vulkan)",
            0x8086,
            0x8a52,
            wgpu::DeviceType::IntegratedGpu,
            wgpu::Backend::Vulkan,
            "",
            "",
        ),
        surface_compatible: true,
    };

    // Subcase A: DX12 hardware fails -> GL hardware fails -> Vulkan hardware succeeds.
    let mut probed = Vec::new();
    let mut ops = FakeStageOps {
        os: StartupOs::Windows,
        display_is_x11: false,
        fail_surface_backends: vec![],
        missing_loader_backends: vec![],
    };
    let (active, _) = run_async_machine_driver(
        RemainingStartupPlan {
            attempts: plan.clone(),
            display: Some("win32-display"),
        },
        StartupAdapterChoice::Ranked,
        &mut ops,
        |stages, choice| {
            open_fake_stages(stages, choice, false, |backends, display| {
                probed.push((backends, display));
                match backends {
                    wgpu::Backends::DX12 => (backends, vec![dx12_hw.clone(), dx12_warp.clone()]),
                    wgpu::Backends::GL => (backends, vec![gl_hw.clone()]),
                    _ => (backends, vec![vk_hw.clone()]),
                }
            })
        },
        |adapter| {
            if adapter.info.backend == wgpu::Backend::Vulkan {
                Ok(())
            } else {
                Err(format!("{:?} device failed", adapter.info.backend))
            }
        },
    )
    .expect("Windows lazy fallback must reach Vulkan after DX12 and GL fail");
    assert_eq!(active.adapter.info.backend, wgpu::Backend::Vulkan);
    assert_eq!(
        probed,
        vec![
            (wgpu::Backends::DX12, None),
            (wgpu::Backends::GL, Some("win32-display")),
            (wgpu::Backends::VULKAN, None),
        ]
    );

    // Subcase B: DX12 hw + GL hw + Vulkan hw all fail -> falls back to preserved DX12 WARP.
    let mut ops_warp = FakeStageOps {
        os: StartupOs::Windows,
        display_is_x11: false,
        fail_surface_backends: vec![],
        missing_loader_backends: vec![],
    };
    let (warp_active, ()) = run_sync_staged_startup(
        RemainingStartupPlan {
            attempts: plan,
            display: Some("win32-display"),
        },
        StartupAdapterChoice::Ranked,
        &mut ops_warp,
        |stages, choice| {
            open_fake_stages(stages, choice, false, |backends, _| match backends {
                wgpu::Backends::DX12 => (backends, vec![dx12_hw.clone(), dx12_warp.clone()]),
                wgpu::Backends::GL => (backends, vec![gl_hw.clone()]),
                _ => (backends, vec![vk_hw.clone()]),
            })
        },
        |adapter| {
            if adapter.info.device_type == wgpu::DeviceType::Cpu {
                Ok(())
            } else {
                Err(SyncDeviceError::PrePresent("hw device failed".to_string()))
            }
        },
    )
    .map(|(active, dev, _)| (active, dev))
    .expect("Windows must fall back to preserved DX12 WARP when all hardware fails");
    assert_eq!(warp_active.adapter.info.backend, wgpu::Backend::Dx12);
    assert_eq!(
        warp_active.adapter.info.name,
        "Microsoft Basic Render Driver"
    );
}

#[test]
fn sync_post_present_device_error_does_not_exclude_adapter_or_mark_exhausted() {
    let plan = instance_backend_plan(
        StartupOs::Other,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    let vk_hw = FakeAdapter {
        info: full_adapter_info(
            "AMD Radeon RX 7900 XTX",
            0x1002,
            0x744c,
            wgpu::DeviceType::DiscreteGpu,
            wgpu::Backend::Vulkan,
            "radv",
            "Mesa 26.2.2",
        ),
        surface_compatible: true,
    };
    let mut ops = FakeStageOps {
        os: StartupOs::Other,
        display_is_x11: false,
        fail_surface_backends: vec![],
        missing_loader_backends: vec![],
    };
    let failure = run_sync_staged_startup::<_, (), _, _>(
        RemainingStartupPlan {
            attempts: plan,
            display: Some("display"),
        },
        StartupAdapterChoice::Ranked,
        &mut ops,
        |stages, choice| {
            open_fake_stages(stages, choice, false, |backends, _| {
                (backends, vec![vk_hw.clone()])
            })
        },
        |_| Err(SyncDeviceError::PostPresent("transient TDR".to_string())),
    )
    .err()
    .expect("post-present error must fail without excluding");
    assert_eq!(failure.choice, StartupAdapterChoice::Ranked);
    assert_eq!(failure.disposition, StartupFailureDisposition::Retryable);
}

#[test]
fn software_vulkan_and_software_gl_falls_back_to_gl_when_vulkan_fails() {
    let plan = instance_backend_plan(
        StartupOs::Other,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    let vk_sw = FakeAdapter {
        info: full_adapter_info(
            "llvmpipe (LLVM 19.1.7, 256 bits)",
            0x10005,
            0,
            wgpu::DeviceType::Cpu,
            wgpu::Backend::Vulkan,
            "llvmpipe",
            "Mesa 26.2.2 (LLVM 19.1.7)",
        ),
        surface_compatible: true,
    };
    let gl_sw = FakeAdapter {
        info: full_adapter_info(
            "llvmpipe (LLVM 19.1.7, 256 bits)",
            0x10005,
            0,
            wgpu::DeviceType::Cpu,
            wgpu::Backend::Gl,
            "llvmpipe",
            "Mesa 26.2.2 (LLVM 19.1.7)",
        ),
        surface_compatible: true,
    };

    // Case 0: When both Vulkan lavapipe and GL llvmpipe succeed, SecondaryAttempt GL
    // backup must NOT preempt the chosen Vulkan lavapipe adapter.
    assert_eq!(
        decide_stage_fallback(
            Some((0, StartupAttemptTier::Software)),
            false,
            Some(PreservedSoftwareRank::SecondaryAttempt(
                SoftwareFallbackQuality::Usable,
            )),
        ),
        StageFallbackAction::UseAdapter(0)
    );
    for is_async in [true, false] {
        let mut ops = FakeStageOps {
            os: StartupOs::Other,
            display_is_x11: false,
            fail_surface_backends: vec![],
            missing_loader_backends: vec![],
        };
        let open = |stages, choice: &StartupAdapterChoice| {
            open_fake_stages(stages, choice, false, |backends, _| {
                if backends == wgpu::Backends::VULKAN {
                    (backends, vec![vk_sw.clone()])
                } else {
                    (backends, vec![gl_sw.clone()])
                }
            })
        };
        let (active, _choice) = if is_async {
            run_async_machine_driver(
                RemainingStartupPlan {
                    attempts: plan.clone(),
                    display: Some("display"),
                },
                StartupAdapterChoice::Ranked,
                &mut ops,
                open,
                |_| Ok(()),
            )
            .expect("async should keep Vulkan lavapipe when both software stages succeed")
        } else {
            let (active, (), choice) = run_sync_staged_startup(
                RemainingStartupPlan {
                    attempts: plan.clone(),
                    display: Some("display"),
                },
                StartupAdapterChoice::Ranked,
                &mut ops,
                open,
                |_| Ok(()),
            )
            .expect("sync should keep Vulkan lavapipe when both software stages succeed");
            (active, choice)
        };
        assert_eq!(
            active.adapter.info.backend,
            wgpu::Backend::Vulkan,
            "SecondaryAttempt GL backup must not preempt healthy Vulkan lavapipe"
        );
    }

    // Case 1: Vulkan lavapipe fails create_surface; must fall back to preserved GL llvmpipe.
    for is_async in [true, false] {
        let mut ops = FakeStageOps {
            os: StartupOs::Other,
            display_is_x11: false,
            fail_surface_backends: vec![wgpu::Backends::VULKAN],
            missing_loader_backends: vec![],
        };
        let open = |stages, choice: &StartupAdapterChoice| {
            open_fake_stages(stages, choice, false, |backends, _| {
                if backends == wgpu::Backends::VULKAN {
                    (backends, vec![vk_sw.clone()])
                } else {
                    (backends, vec![gl_sw.clone()])
                }
            })
        };
        let (active, _choice) = if is_async {
            run_async_machine_driver(
                RemainingStartupPlan {
                    attempts: plan.clone(),
                    display: Some("display"),
                },
                StartupAdapterChoice::Ranked,
                &mut ops,
                open,
                |_| Ok(()),
            )
            .expect("async should fall back from failed Vulkan lavapipe surface to GL llvmpipe")
        } else {
            let (active, (), choice) = run_sync_staged_startup(
                RemainingStartupPlan {
                    attempts: plan.clone(),
                    display: Some("display"),
                },
                StartupAdapterChoice::Ranked,
                &mut ops,
                open,
                |_| Ok(()),
            )
            .expect("sync should fall back from failed Vulkan lavapipe surface to GL llvmpipe");
            (active, choice)
        };
        assert_eq!(active.adapter.info.backend, wgpu::Backend::Gl);
    }

    // Case 2: Vulkan lavapipe fails request_device; must fall back to preserved GL llvmpipe.
    for is_async in [true, false] {
        let mut ops = FakeStageOps {
            os: StartupOs::Other,
            display_is_x11: false,
            fail_surface_backends: vec![],
            missing_loader_backends: vec![],
        };
        let open = |stages, choice: &StartupAdapterChoice| {
            open_fake_stages(stages, choice, false, |backends, _| {
                if backends == wgpu::Backends::VULKAN {
                    (backends, vec![vk_sw.clone()])
                } else {
                    (backends, vec![gl_sw.clone()])
                }
            })
        };
        let (active, _choice) = if is_async {
            run_async_machine_driver(
                RemainingStartupPlan {
                    attempts: plan.clone(),
                    display: Some("display"),
                },
                StartupAdapterChoice::Ranked,
                &mut ops,
                open,
                |adapter| {
                    if adapter.info.backend == wgpu::Backend::Vulkan {
                        Err("lavapipe device init failed".to_string())
                    } else {
                        Ok(())
                    }
                },
            )
            .expect("async should fall back from failed Vulkan lavapipe device to GL llvmpipe")
        } else {
            let (active, (), choice) = run_sync_staged_startup(
                RemainingStartupPlan {
                    attempts: plan.clone(),
                    display: Some("display"),
                },
                StartupAdapterChoice::Ranked,
                &mut ops,
                open,
                |adapter| {
                    if adapter.info.backend == wgpu::Backend::Vulkan {
                        Err(SyncDeviceError::PrePresent(
                            "lavapipe device init failed".to_string(),
                        ))
                    } else {
                        Ok(())
                    }
                },
            )
            .expect("sync should fall back from failed Vulkan lavapipe device to GL llvmpipe");
            (active, choice)
        };
        assert_eq!(active.adapter.info.backend, wgpu::Backend::Gl);
    }

    // Case 3: X11 degraded Vulkan lavapipe (Mesa 23.0) + Software GL llvmpipe:
    // GL Software is chosen first, and degraded Vulkan is preserved as backup if GL fails.
    let vk_degraded = FakeAdapter {
        info: full_adapter_info(
            "llvmpipe (LLVM 15.0.7, 256 bits)",
            0x10005,
            0,
            wgpu::DeviceType::Cpu,
            wgpu::Backend::Vulkan,
            "llvmpipe",
            "Mesa 23.0.4 (LLVM 15.0.7)",
        ),
        surface_compatible: true,
    };
    let mut ops = FakeStageOps {
        os: StartupOs::Other,
        display_is_x11: true,
        fail_surface_backends: vec![wgpu::Backends::GL],
        missing_loader_backends: vec![],
    };
    let (active, (), _choice) = run_sync_staged_startup(
        RemainingStartupPlan {
            attempts: plan,
            display: Some("display"),
        },
        StartupAdapterChoice::Ranked,
        &mut ops,
        |stages, choice| {
            open_fake_stages(stages, choice, true, |backends, _| {
                if backends == wgpu::Backends::VULKAN {
                    (backends, vec![vk_degraded.clone()])
                } else {
                    (backends, vec![gl_sw.clone()])
                }
            })
        },
        |_| Ok(()),
    )
    .expect("failed GL software on X11 should fall back to preserved degraded Vulkan lavapipe");
    assert_eq!(active.adapter.info.backend, wgpu::Backend::Vulkan);
}

#[test]
fn sync_create_surface_failure_under_skip_failed_remains_retryable() {
    let plan = instance_backend_plan(
        StartupOs::Other,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    let vk_hw = FakeAdapter {
        info: full_adapter_info(
            "AMD Radeon RX 7900 XTX",
            0x1002,
            0x744c,
            wgpu::DeviceType::DiscreteGpu,
            wgpu::Backend::Vulkan,
            "radv",
            "Mesa 26.2.2",
        ),
        surface_compatible: true,
    };
    let gl_hw = FakeAdapter {
        info: full_adapter_info(
            "AMD Radeon RX 7900 XTX",
            0x1002,
            0x744c,
            wgpu::DeviceType::DiscreteGpu,
            wgpu::Backend::Gl,
            "radeonsi",
            "Mesa 26.2.2",
        ),
        surface_compatible: true,
    };
    let prior_choice = StartupAdapterChoice::SkipFailed {
        excluded: vec![AdapterIdentity {
            name: "Earlier Failed GPU".to_string(),
            vendor: 0x10de,
            device: 0x1cb6,
            backend: wgpu::Backend::Vulkan,
        }],
    };
    // Subcase A: both stages fail create_surface.
    let mut ops = FakeStageOps {
        os: StartupOs::Other,
        display_is_x11: false,
        fail_surface_backends: vec![wgpu::Backends::VULKAN, wgpu::Backends::GL],
        missing_loader_backends: vec![],
    };
    let failure = run_sync_staged_startup::<_, (), _, _>(
        RemainingStartupPlan {
            attempts: plan.clone(),
            display: Some("display"),
        },
        prior_choice.clone(),
        &mut ops,
        |stages, choice| {
            open_fake_stages(stages, choice, false, |backends, _| {
                if backends == wgpu::Backends::VULKAN {
                    (backends, vec![vk_hw.clone()])
                } else {
                    (backends, vec![gl_hw.clone()])
                }
            })
        },
        |_| Ok(()),
    )
    .err()
    .expect("transient create_surface failure must return Err");
    assert_eq!(failure.choice, prior_choice);
    assert_eq!(
        failure.disposition,
        StartupFailureDisposition::Retryable,
        "transient create_surface failure must not mark adapters permanently exhausted"
    );

    // Subcase B: Stage 0 fails create_surface transiently, Stage 1 has no
    // surface-compatible adapter -> Retryable disposition carries forward.
    let gl_incompat = FakeAdapter {
        surface_compatible: false,
        ..gl_hw
    };
    let mut ops_b = FakeStageOps {
        os: StartupOs::Other,
        display_is_x11: false,
        fail_surface_backends: vec![wgpu::Backends::VULKAN],
        missing_loader_backends: vec![],
    };
    let failure_b = run_sync_staged_startup::<_, (), _, _>(
        RemainingStartupPlan {
            attempts: plan,
            display: Some("display"),
        },
        prior_choice.clone(),
        &mut ops_b,
        |stages, choice| {
            open_fake_stages(stages, choice, false, |backends, _| {
                if backends == wgpu::Backends::VULKAN {
                    (backends, vec![vk_hw.clone()])
                } else {
                    (backends, vec![gl_incompat.clone()])
                }
            })
        },
        |_| Ok(()),
    )
    .err()
    .expect("surface failure followed by incompatible fallback must still return Err");
    assert_eq!(failure_b.choice, prior_choice);
    assert_eq!(
        failure_b.disposition,
        StartupFailureDisposition::Retryable,
        "earlier transient create_surface failure must remain retryable when fallback stage yields no adapter"
    );
}

#[test]
fn windows_warp_preserved_over_later_vulkan_software_after_gl_hardware_fails() {
    let plan = instance_backend_plan(
        StartupOs::Windows,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    let dx12_warp = FakeAdapter {
        info: full_adapter_info(
            "Microsoft Basic Render Driver",
            0x1414,
            0x008c,
            wgpu::DeviceType::Cpu,
            wgpu::Backend::Dx12,
            "warp",
            "10.0",
        ),
        surface_compatible: true,
    };
    let gl_hw = FakeAdapter {
        info: full_adapter_info(
            "Intel UHD Graphics",
            0x8086,
            0x46a6,
            wgpu::DeviceType::IntegratedGpu,
            wgpu::Backend::Gl,
            "intel",
            "31.0",
        ),
        surface_compatible: true,
    };
    let vk_sw = FakeAdapter {
        info: full_adapter_info(
            "llvmpipe",
            0x10005,
            0,
            wgpu::DeviceType::Cpu,
            wgpu::Backend::Vulkan,
            "llvmpipe",
            "Mesa 26.2.2",
        ),
        surface_compatible: true,
    };
    let mut ops = FakeStageOps {
        os: StartupOs::Windows,
        display_is_x11: false,
        fail_surface_backends: vec![],
        missing_loader_backends: vec![],
    };
    let (active, (), _choice) = run_sync_staged_startup(
        RemainingStartupPlan {
            attempts: plan,
            display: Some("display"),
        },
        StartupAdapterChoice::Ranked,
        &mut ops,
        |stages, choice| {
            open_fake_stages(stages, choice, false, |backends, _| {
                if backends == wgpu::Backends::DX12 {
                    (backends, vec![dx12_warp.clone()])
                } else if backends == wgpu::Backends::GL {
                    (backends, vec![gl_hw.clone()])
                } else {
                    (backends, vec![vk_sw.clone()])
                }
            })
        },
        |adapter| {
            if adapter.info.backend == wgpu::Backend::Gl {
                Err(SyncDeviceError::PrePresent(
                    "GL hardware device init failed".to_string(),
                ))
            } else {
                Ok(())
            }
        },
    )
    .expect("earlier DX12 WARP must beat later Vulkan software after GL hardware fails");
    assert_eq!(active.adapter.info.backend, wgpu::Backend::Dx12);
    assert_eq!(active.adapter.info.name, "Microsoft Basic Render Driver");
}

#[test]
fn async_step_action_mapping_and_device_error_routing() {
    let plan = instance_backend_plan(
        StartupOs::Other,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    let vk_hw = FakeAdapter {
        info: full_adapter_info(
            "Quadro P620",
            0x10de,
            0x1cb6,
            wgpu::DeviceType::DiscreteGpu,
            wgpu::Backend::Vulkan,
            "NVK",
            "Mesa 25.0.0",
        ),
        surface_compatible: true,
    };
    let mut ops = FakeStageOps {
        os: StartupOs::Other,
        display_is_x11: false,
        fail_surface_backends: vec![],
        missing_loader_backends: vec![],
    };
    let mut machine = StagedFallbackMachine::new(StartupAdapterChoice::Ranked);

    // Stage 0 opens Vulkan hardware -> maps RequestDevice -> SpawnDevice.
    let opened_stage0 = open_fake_stages(
        RemainingStartupPlan {
            attempts: plan,
            display: Some("display"),
        },
        machine.choice(),
        false,
        |backends, _| (backends, vec![vk_hw.clone()]),
    );
    let action0 = advance_async_adapters_reply(&mut machine, opened_stage0, &mut ops);
    assert!(
        matches!(action0, AsyncStepAction::SpawnDevice { ref adapter } if adapter.info.backend == wgpu::Backend::Vulkan),
        "stage 0 hardware adapter must route to SpawnDevice"
    );

    // Device Ok(Err) on Vulkan hardware -> calls on_device_failed -> maps ProbeStages -> SpawnAdapters for GL.
    let action1 =
        advance_async_device_error(&mut machine, "NVK device failed".to_string(), &mut ops);
    match action1 {
        AsyncStepAction::SpawnAdapters { stages, choice } => {
            assert_eq!(stages.attempts.len(), 1);
            assert_eq!(stages.attempts[0].backends, wgpu::Backends::GL);
            assert!(choice.excludes(&AdapterIdentity::from_info(&vk_hw.info)));
        }
        _ => panic!("device error with remaining GL stage must route to SpawnAdapters"),
    }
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
            None,
        ),
        StageFallbackAction::ProbeRemainingStages {
            preserve_software: Some(SoftwareFallbackQuality::Usable),
        }
    );

    // Subcase 1: GL stage has hardware -> GL hardware beats preserved Vulkan software.
    assert_eq!(
        decide_stage_fallback(
            Some((0, StartupAttemptTier::Hardware)),
            false,
            Some(PreservedSoftwareRank::EarlierStage(
                SoftwareFallbackQuality::Usable
            )),
        ),
        StageFallbackAction::UseAdapter(0)
    );

    // Subcase 2: GL stage has only software (e.g. Weston pixman + RADV where
    // RADV lacked surface support and GL only found llvmpipe) -> preserved
    // earlier-stage Vulkan llvmpipe beats GL llvmpipe (preserving Vulkan COPY_SRC readback).
    assert_eq!(
        decide_stage_fallback(
            Some((0, StartupAttemptTier::Software)),
            false,
            Some(PreservedSoftwareRank::EarlierStage(
                SoftwareFallbackQuality::Usable
            )),
        ),
        StageFallbackAction::UseSoftwareFallback
    );

    // Subcase 3: Preserved stage was degraded pre-24.0.2 X11 lavapipe and GL
    // stage has usable software -> usable GL software wins.
    assert_eq!(
        decide_stage_fallback(
            Some((0, StartupAttemptTier::Software)),
            false,
            Some(PreservedSoftwareRank::EarlierStage(
                SoftwareFallbackQuality::Degraded
            )),
        ),
        StageFallbackAction::UseAdapter(0)
    );

    // Subcase 4: GL stage has no usable adapter (or panics) -> fall back to
    // the preserved Vulkan software stage instead of exhausting.
    assert_eq!(
        decide_stage_fallback::<usize>(
            None,
            false,
            Some(PreservedSoftwareRank::EarlierStage(
                SoftwareFallbackQuality::Usable
            )),
        ),
        StageFallbackAction::UseSoftwareFallback
    );
    assert_eq!(
        decide_stage_fallback::<usize>(
            None,
            false,
            Some(PreservedSoftwareRank::EarlierStage(
                SoftwareFallbackQuality::Degraded
            )),
        ),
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
            None,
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
        StartupOs::Other,
        plan.clone(),
        Some("display-handle"),
        by_backends(|backends, display| {
            probed.push((backends, display));
            let infos = if backends == wgpu::Backends::VULKAN {
                vec![vk_gpu.clone()]
            } else {
                vec![gl_gpu.clone()]
            };
            (backends, infos)
        }),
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
        StartupOs::Other,
        plan,
        Some("display-handle"),
        by_backends(|backends, _display| {
            let infos = if backends == wgpu::Backends::VULKAN {
                vec![vk_gpu.clone()]
            } else {
                vec![gl_gpu.clone()]
            };
            (backends, infos)
        }),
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
            None,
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
        StartupOs::Other,
        plan,
        Some("display-handle"),
        by_backends(|backends, display| {
            probed.push((backends, display));
            if backends == wgpu::Backends::VULKAN {
                panic!("simulated Vulkan loader panic");
            }
            (backends, vec![StartupAttemptTier::Hardware])
        }),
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
        StartupOs::Other,
        plan.clone(),
        Some("display-handle"),
        by_backends(|backends, _display| {
            let tier = if backends == wgpu::Backends::VULKAN {
                StartupAttemptTier::Software
            } else {
                StartupAttemptTier::Hardware
            };
            (backends, vec![tier])
        }),
        |tiers| tiers[0],
    )
    .expect("GL hardware must beat Vulkan CPU");
    assert_eq!(opened_hw.instance, wgpu::Backends::GL);

    // Subcase 2: Vulkan software-only + panicking EGL -> Vulkan software survives.
    let opened_sw = run_startup_backend_plan(
        StartupOs::Other,
        plan.clone(),
        Some("display-handle"),
        by_backends(|backends, _display| {
            if backends == wgpu::Backends::GL {
                panic!("simulated khronos-egl EGL_NO_DISPLAY panic");
            }
            (backends, vec![StartupAttemptTier::Software])
        }),
        |tiers| tiers[0],
    )
    .expect("Vulkan software must survive a panicking EGL fallback");
    assert_eq!(opened_sw.instance, wgpu::Backends::VULKAN);

    // Subcase 3: Degraded Vulkan lavapipe (< Mesa 24.0.2 on X11) + GL software -> GL software wins.
    let opened_gl_sw = run_startup_backend_plan(
        StartupOs::Other,
        plan.clone(),
        Some("display-handle"),
        by_backends(|backends, _display| {
            let tier = if backends == wgpu::Backends::VULKAN {
                StartupAttemptTier::DegradedSoftware
            } else {
                StartupAttemptTier::Software
            };
            (backends, vec![tier])
        }),
        |tiers| tiers[0],
    )
    .expect("usable GL software must beat degraded X11 lavapipe");
    assert_eq!(opened_gl_sw.instance, wgpu::Backends::GL);

    // Subcase 4: Every stage panics -> clean Err instead of aborting the worker thread.
    let err = run_startup_backend_plan::<wgpu::Backends, StartupAttemptTier, &str, _, _>(
        StartupOs::Other,
        plan,
        Some("display-handle"),
        |backends, _display| panic!("boom in {backends:?}"),
        |tiers| tiers[0],
    )
    .expect_err("all-panicking stages must return Err");
    let GpuStartupKind::ProbesPanicked { os, tried, panics } = err else {
        panic!("all-panicking stages must be ProbesPanicked, got {err:?}");
    };
    assert_eq!(os, StartupOs::Other);
    assert_eq!(tried, vec![ProbedLoader::Vulkan, ProbedLoader::Egl]);
    assert!(panics.contains("boom in"), "{panics}");
    let text = GpuStartupKind::ProbesPanicked { os, tried, panics }.user_message();
    assert!(
        text.contains("the GPU driver is present but broken"),
        "{text}"
    );
    assert!(!text.contains("Install one loader"), "{text}");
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

fn panicking_plan(
    os: StartupOs,
    policy: StartupBackendPolicy,
    backends: wgpu::Backends,
) -> GpuStartupKind {
    let plan = instance_backend_plan(os, policy, backends);
    run_startup_backend_plan::<wgpu::Backends, StartupAttemptTier, &str, _, _>(
        os,
        plan,
        Some("display"),
        |attempt_backends, _| panic!("boom {attempt_backends:?}"),
        |tiers| tiers[0],
    )
    .expect_err("every probe panics")
}

#[test]
fn tried_records_only_the_backends_the_plan_opened() {
    let linux_vulkan = panicking_plan(
        StartupOs::Other,
        StartupBackendPolicy::Explicit(wgpu::Backend::Vulkan),
        wgpu::Backends::all(),
    );
    assert!(
        matches!(
            linux_vulkan,
            GpuStartupKind::ProbesPanicked {
                os: StartupOs::Other,
                ref tried,
                ..
            } if tried == &vec![ProbedLoader::Vulkan]
        ),
        "{linux_vulkan:?}"
    );

    let windows = panicking_plan(
        StartupOs::Windows,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    assert!(
        matches!(
            windows,
            GpuStartupKind::ProbesPanicked {
                os: StartupOs::Windows,
                ref tried,
                ..
            } if tried == &vec![ProbedLoader::Dx12, ProbedLoader::Gl, ProbedLoader::Vulkan]
        ),
        "{windows:?}"
    );
    assert!(
        !windows.user_message().contains("libegl1"),
        "{}",
        windows.user_message()
    );

    let macos = panicking_plan(
        StartupOs::MacOs,
        StartupBackendPolicy::Default,
        wgpu::Backends::METAL,
    );
    assert!(
        matches!(
            macos,
            GpuStartupKind::ProbesPanicked {
                os: StartupOs::MacOs,
                ref tried,
                ..
            } if tried == &vec![ProbedLoader::Metal]
        ),
        "{macos:?}"
    );
    assert!(
        !macos.user_message().contains("libegl1"),
        "{}",
        macos.user_message()
    );
}

#[test]
fn hal_backend_loaded_is_false_for_an_empty_backend_set() {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::empty();
    let instance = wgpu::Instance::new(descriptor);
    #[cfg(target_os = "linux")]
    assert!(
        !hal_backend_loaded(&instance),
        "an instance with no backends has not loaded a HAL"
    );
    #[cfg(not(target_os = "linux"))]
    assert!(
        hal_backend_loaded(&instance),
        "non-Linux skips the HAL probe and keeps the surface-failure wording"
    );
}

#[test]
fn missing_loader_fails_the_startup_machine_as_startup_interrupted() {
    let mut ops = FakeStageOps {
        os: StartupOs::Other,
        display_is_x11: false,
        fail_surface_backends: vec![],
        missing_loader_backends: vec![wgpu::Backends::VULKAN],
    };
    let mut machine = StagedFallbackMachine::new(StartupAdapterChoice::Ranked);
    let opened = open_fake_stages(
        RemainingStartupPlan {
            attempts: vec![InstanceBackendAttempt {
                backends: wgpu::Backends::VULKAN,
                fallback: false,
                drivers: AttemptDrivers::Installed,
            }],
            display: None,
        },
        machine.choice(),
        false,
        |backends, _| (backends, Vec::new()),
    )
    .expect("the probe returns an instance");
    assert_eq!(opened.probed, vec![ProbedLoader::Vulkan]);
    let step = machine.on_stage_opened(Ok(opened), &mut ops);
    let StageStep::Failed { error, choice, .. } = step else {
        panic!("missing loader must fail the machine");
    };
    assert!(
        matches!(
            &error,
            GpuStartupKind::NoBackendLoaded {
                os: StartupOs::Other,
                tried,
                ..
            } if tried == &vec![ProbedLoader::Vulkan]
        ),
        "{error:?}"
    );
    let render_error = super::super::startup::render_error_for_gpu_startup(GpuStartupError {
        kind: error,
        choice,
    });
    let text = render_error.to_string();
    assert!(
        text.contains("native event loop closed during GUI preparation"),
        "{text}"
    );
    assert!(text.contains("no GPU backend loaded"), "{text}");
    assert!(
        text.contains("Install one loader (libegl1 | libvulkan1)"),
        "{text}"
    );
    assert!(text.contains("Tried libvulkan.so.1"), "{text}");
    assert!(
        !text.contains("libEGL.so.1"),
        "the unprobed EGL loader is not what this plan tried: {text}"
    );
}

/// Default Linux plan, both loaders missing, every probe returns no adapters.
/// `tried` is both loaders, not only the last slot.
#[test]
fn default_linux_plan_names_every_loader_when_both_are_missing() {
    let plan = instance_backend_plan(
        StartupOs::Other,
        StartupBackendPolicy::Default,
        wgpu::Backends::all(),
    );
    let mut ops = FakeStageOps {
        os: StartupOs::Other,
        display_is_x11: false,
        fail_surface_backends: vec![],
        missing_loader_backends: vec![wgpu::Backends::VULKAN, wgpu::Backends::GL],
    };
    let Err(failure) = run_sync_staged_startup(
        RemainingStartupPlan {
            attempts: plan,
            display: None,
        },
        StartupAdapterChoice::Ranked,
        &mut ops,
        |stages, choice| {
            open_fake_stages(stages, choice, false, |backends, _| (backends, Vec::new()))
        },
        |_| Ok(()),
    ) else {
        panic!("both missing loaders fail startup");
    };
    assert!(
        matches!(
            &failure.error,
            GpuStartupKind::NoBackendLoaded {
                os: StartupOs::Other,
                tried,
                ..
            } if tried == &vec![ProbedLoader::Vulkan, ProbedLoader::Egl]
        ),
        "{:?}",
        failure.error
    );
    let text = failure.error.user_message();
    assert!(text.contains("Tried libvulkan.so.1, libEGL.so.1"), "{text}");
}

#[test]
fn a_renderer_built_without_a_window_draws_in_the_format_the_windows_had() {
    use wgpu::{Backend, TextureFormat};
    let lost = LostSurfaceFormat {
        backend: Backend::Vulkan,
        format: TextureFormat::Rgba8UnormSrgb,
    };
    assert_eq!(
        windowless_surface_format(Some(lost), Backend::Vulkan),
        TextureFormat::Rgba8UnormSrgb
    );
    // Another backend lists other formats, and so does an unknown one.
    for lost in [Some(lost), None] {
        assert_eq!(
            windowless_surface_format(lost, Backend::Dx12),
            TextureFormat::Bgra8UnormSrgb
        );
    }
}
