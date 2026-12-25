use super::*;
use neomacs_atomic_publish::non_publishing::StageDir;
use neomacs_renderer_wgpu::GpuRequest;
use std::{fs, path::Path};

/// A fake `/sys/class/drm` card: its kernel driver and connector states.
struct FakeCard<'a> {
    card: &'a str,
    driver: Option<&'a str>,
    connectors: &'a [(&'a str, &'a str)],
}

/// sysfs names a device's kernel driver and a card's device by symlinks.
fn fixture_symlink(target: &Path, link: &Path) {
    #[expect(
        clippy::disallowed_methods,
        reason = "fixture inside a temporary directory this test owns; nothing is published"
    )]
    std::os::unix::fs::symlink(target, link).unwrap();
}

fn cards(fake: &[FakeCard<'_>]) -> Vec<DrmCard> {
    let root = neomacs_test_env::TestScratchDir::new("vulkan-drivers").unwrap();
    let stage = StageDir::at(root.path()).unwrap();
    for card in fake {
        let card_rel = ::neomacs_test_env::RelativeTestPath::new(card.card).unwrap();
        let device = root.path().join("devices").join(&card_rel);
        fs::create_dir_all(&device).unwrap();
        if let Some(driver) = card.driver {
            let driver_rel = ::neomacs_test_env::RelativeTestPath::new(driver).unwrap();
            let target = root.path().join("drivers").join(driver_rel);
            fs::create_dir_all(&target).unwrap();
            fixture_symlink(&target, &device.join("driver"));
        }
        let card_dir = root.path().join("class").join(&card_rel);
        fs::create_dir_all(&card_dir).unwrap();
        fixture_symlink(&device, &card_dir.join("device"));
        for (connector, status) in card.connectors {
            let status_file = ::neomacs_test_env::RelativeTestPath::new(format!(
                "class/{}-{connector}/status",
                card.card
            ))
            .unwrap();
            stage
                .write(status_file, format!("{status}\n").as_bytes())
                .unwrap();
        }
    }
    stage.write("class/version", b"drm 1.1.0\n").unwrap();
    fs::create_dir_all(root.path().join("class/renderD128")).unwrap();
    read_drm_cards(&root.path().join("class")).unwrap()
}

const INTEL_PANEL: FakeCard<'static> = FakeCard {
    card: "card2",
    driver: Some("i915"),
    connectors: &[("eDP-1", "connected"), ("DP-1", "disconnected")],
};
const NVIDIA_HEADLESS: FakeCard<'static> = FakeCard {
    card: "card1",
    driver: Some("nvidia"),
    connectors: &[],
};

fn default_request() -> ScopeRequest {
    ScopeRequest {
        gpu: GpuRequest::Default,
        vulkan_only: true,
        default_flags: true,
    }
}

fn unset(_: &str) -> bool {
    false
}

fn decide(request: ScopeRequest, fake: &[FakeCard<'_>]) -> DriverScope {
    decide_driver_scope(request, unset, Ok(cards(fake)))
}

#[test]
fn drm_cards_read_driver_and_connected_state_without_prefix_collisions() {
    let read = cards(&[
        INTEL_PANEL,
        NVIDIA_HEADLESS,
        FakeCard {
            card: "card10",
            driver: None,
            connectors: &[("HDMI-A-1", "connected")],
        },
    ]);
    assert_eq!(
        read,
        vec![
            DrmCard {
                name: "card1".into(),
                kernel_driver: Some("nvidia".into()),
                // card10's connected HDMI port is not card1's.
                drives_display: false,
            },
            DrmCard {
                name: "card10".into(),
                kernel_driver: None,
                drives_display: true,
            },
            DrmCard {
                name: "card2".into(),
                kernel_driver: Some("i915".into()),
                drives_display: true,
            },
        ]
    );
}

#[test]
fn hybrid_laptop_loads_only_the_panel_gpu_driver() {
    assert_eq!(
        decide(default_request(), &[INTEL_PANEL, NVIDIA_HEADLESS]),
        DriverScope::DisplayGpus(vec![DriverFamily::Intel])
    );
    let integrated = ScopeRequest {
        gpu: GpuRequest::Integrated,
        ..default_request()
    };
    assert_eq!(
        decide(integrated, &[INTEL_PANEL, NVIDIA_HEADLESS]),
        DriverScope::DisplayGpus(vec![DriverFamily::Intel])
    );
}

#[test]
fn discrete_request_flags_and_backends_keep_every_driver() {
    let hybrid = [INTEL_PANEL, NVIDIA_HEADLESS];
    let discrete = ScopeRequest {
        gpu: GpuRequest::Discrete,
        ..default_request()
    };
    assert_eq!(
        decide(discrete, &hybrid),
        DriverScope::All(AllDriversReason::DiscreteRequested)
    );
    let gl = ScopeRequest {
        vulkan_only: false,
        ..default_request()
    };
    assert_eq!(
        decide(gl, &hybrid),
        DriverScope::All(AllDriversReason::NotVulkan)
    );
    let debug = ScopeRequest {
        default_flags: false,
        ..default_request()
    };
    assert_eq!(
        decide(debug, &hybrid),
        DriverScope::All(AllDriversReason::InstanceFlags)
    );
}

#[test]
fn every_user_driver_choice_variable_keeps_every_driver() {
    for variable in DRIVER_CHOICE_VARIABLES {
        let scope = decide_driver_scope(
            default_request(),
            |name| name == *variable,
            Ok(cards(&[INTEL_PANEL, NVIDIA_HEADLESS])),
        );
        assert_eq!(
            scope,
            DriverScope::All(AllDriversReason::UserChoice(variable)),
            "{variable}"
        );
    }
}

#[test]
fn topologies_with_nothing_to_skip_keep_every_driver() {
    let nvidia_monitor = FakeCard {
        connectors: &[("HDMI-A-1", "connected")],
        ..NVIDIA_HEADLESS
    };
    let intel_dark = FakeCard {
        connectors: &[("eDP-1", "disconnected")],
        ..INTEL_PANEL
    };
    let simpledrm = FakeCard {
        card: "card0",
        driver: Some("simpledrm"),
        connectors: &[("Unknown-1", "connected")],
    };
    let arc_headless = FakeCard {
        card: "card1",
        driver: Some("xe"),
        connectors: &[],
    };
    let unknown_panel = FakeCard {
        driver: Some("vendorgpu"),
        ..INTEL_PANEL
    };
    let cases: [(&[FakeCard<'_>], AllDriversReason); 7] = [
        (&[INTEL_PANEL], AllDriversReason::SingleGpu),
        // A firmware framebuffer is not a second GPU.
        (&[simpledrm, INTEL_PANEL], AllDriversReason::SingleGpu),
        (
            &[intel_dark, NVIDIA_HEADLESS],
            AllDriversReason::NoDisplayGpu,
        ),
        (
            &[INTEL_PANEL, nvidia_monitor],
            AllDriversReason::EveryGpuDrivesADisplay,
        ),
        // The headless GPU uses the display GPU's driver.
        (
            &[INTEL_PANEL, arc_headless],
            AllDriversReason::NoDriverToSkip,
        ),
        (
            &[unknown_panel, NVIDIA_HEADLESS],
            AllDriversReason::UnknownDisplayDriver("vendorgpu".into()),
        ),
        (
            &[
                FakeCard {
                    driver: None,
                    ..INTEL_PANEL
                },
                NVIDIA_HEADLESS,
            ],
            AllDriversReason::UnknownDisplayDriver(String::new()),
        ),
    ];
    for (fake, reason) in cases {
        assert_eq!(
            decide(default_request(), fake),
            DriverScope::All(reason.clone()),
            "{reason:?}"
        );
    }
    assert_eq!(
        decide_driver_scope(
            default_request(),
            unset,
            Err(io::Error::from(io::ErrorKind::NotFound))
        ),
        DriverScope::All(AllDriversReason::NoDrmDevices)
    );
}

#[test]
fn manifest_dirs_follow_the_loader_order_and_defaults() {
    let defaults = icd_manifest_dirs(|name| (name == "HOME").then(|| "/home/u".into()));
    let expected: Vec<PathBuf> = [
        "/home/u/.config",
        "/etc/xdg",
        "/etc",
        "/home/u/.local/share",
        "/usr/local/share",
        "/usr/share",
    ]
    .iter()
    .map(|root| Path::new(root).join("vulkan/icd.d"))
    .collect();
    assert_eq!(defaults, expected);

    let set = icd_manifest_dirs(|name| match name {
        "HOME" => Some("/home/u".into()),
        "XDG_CONFIG_HOME" => Some("/cfg".into()),
        "XDG_CONFIG_DIRS" => Some("/a:/etc".into()),
        "XDG_DATA_HOME" => Some("".into()),
        "XDG_DATA_DIRS" => Some("/run/opengl-driver/share:/usr/share".into()),
        _ => None,
    });
    let expected: Vec<PathBuf> = [
        "/cfg",
        "/a",
        "/etc",
        "/home/u/.local/share",
        "/run/opengl-driver/share",
        "/usr/share",
    ]
    .iter()
    .map(|root| Path::new(root).join("vulkan/icd.d"))
    .collect();
    assert_eq!(set, expected);
}

fn manifest(dir: &Path, file: &str, body: &str) {
    StageDir::create(dir)
        .unwrap()
        .write(file, body.as_bytes())
        .unwrap();
}

#[test]
fn driver_libraries_come_from_matching_manifests_in_search_order() {
    let root = tempfile::tempdir().unwrap();
    let user = root.path().join("user");
    let system = root.path().join("system");
    let arch = if cfg!(target_pointer_width = "64") {
        "64"
    } else {
        "32"
    };
    let other_arch = if arch == "64" { "32" } else { "64" };
    manifest(
        &user,
        "intel_icd.json",
        r#"{"file_format_version":"1.0.1","ICD":{"library_path":"lib/libvulkan_intel.so","api_version":"1.4.0"}}"#,
    );
    manifest(
        &system,
        "intel_icd.json",
        r#"{"ICD":{"library_path":"libvulkan_intel.so"}}"#,
    );
    manifest(
        &system,
        "intel_hasvk_icd.json",
        r#"{"ICD":{"library_path":"libvulkan_intel_hasvk.so"}}"#,
    );
    manifest(
        &system,
        "intel_icd.i686.json",
        &format!(
            r#"{{"ICD":{{"library_path":"/usr/lib32/libvulkan_intel.so","library_arch":"{other_arch}"}}}}"#
        ),
    );
    manifest(
        &system,
        "intel_icd.native.json",
        &format!(
            r#"{{"ICD":{{"library_path":"/usr/lib/libvulkan_intel.so","library_arch":"{arch}"}}}}"#
        ),
    );
    manifest(
        &system,
        "nvidia_icd.json",
        r#"{"ICD":{"library_path":"libGLX_nvidia.so.0"}}"#,
    );
    manifest(&system, "broken.json", "{ not json");
    manifest(
        &system,
        "notes.txt",
        r#"{"ICD":{"library_path":"libvulkan_intel.so"}}"#,
    );
    // The same library through a second directory is listed once.
    manifest(
        &root.path().join("again"),
        "intel_icd.json",
        r#"{"ICD":{"library_path":"libvulkan_intel.so"}}"#,
    );

    let dirs = [
        user.clone(),
        system,
        root.path().join("again"),
        root.path().join("missing"),
    ];
    let intel = find_driver_libraries(&dirs, &[DriverFamily::Intel]).unwrap();
    let libraries: Vec<PathBuf> = intel.iter().map(|found| found.library.clone()).collect();
    assert_eq!(
        libraries,
        vec![
            user.join("lib/libvulkan_intel.so"),
            PathBuf::from("libvulkan_intel_hasvk.so"),
            PathBuf::from("libvulkan_intel.so"),
            PathBuf::from("/usr/lib/libvulkan_intel.so"),
        ]
    );
    assert!(
        intel
            .iter()
            .all(|found| found.family == DriverFamily::Intel)
    );

    assert_eq!(
        find_driver_libraries(&dirs, &[DriverFamily::Intel, DriverFamily::Amd]),
        Err(DriverFamily::Amd)
    );
}

#[test]
fn kernel_drivers_map_to_their_vulkan_driver_families() {
    for (kernel, kind) in [
        ("i915", KernelDriverKind::Gpu(DriverFamily::Intel)),
        ("xe", KernelDriverKind::Gpu(DriverFamily::Intel)),
        ("amdgpu", KernelDriverKind::Gpu(DriverFamily::Amd)),
        ("nvidia", KernelDriverKind::Gpu(DriverFamily::Nvidia)),
        ("nouveau", KernelDriverKind::Gpu(DriverFamily::Nouveau)),
        ("simpledrm", KernelDriverKind::DisplayOnly),
        ("evdi", KernelDriverKind::DisplayOnly),
        ("radeon", KernelDriverKind::Unknown),
    ] {
        assert_eq!(KernelDriverKind::of(kernel), kind, "{kernel}");
    }
    for (family, library) in [
        (DriverFamily::Intel, "/usr/lib/libvulkan_intel_hasvk.so"),
        (DriverFamily::Amd, "libvulkan_radeon.so"),
        (DriverFamily::Amd, "/usr/lib/amdvlk64.so"),
        (DriverFamily::Nvidia, "libGLX_nvidia.so.0"),
        (DriverFamily::Nouveau, "libvulkan_nouveau.so"),
    ] {
        assert!(family.names_library(library), "{family:?} {library}");
    }
    assert!(!DriverFamily::Intel.names_library("/opt/libvulkan_intel/libvulkan_lvp.so"));
}

#[test]
fn gpu_request_parses_neomacs_gpu() {
    assert_eq!(GpuRequest::parse(None), Ok(GpuRequest::Default));
    for value in ["low", "integrated"] {
        assert_eq!(GpuRequest::parse(Some(value)), Ok(GpuRequest::Integrated));
    }
    for value in ["high", "discrete"] {
        assert_eq!(GpuRequest::parse(Some(value)), Ok(GpuRequest::Discrete));
    }
    assert_eq!(GpuRequest::parse(Some("nvidia")), Err("nvidia"));
    assert_eq!(
        GpuRequest::Default.power_preference(),
        wgpu::PowerPreference::LowPower
    );
    assert_eq!(
        GpuRequest::Discrete.power_preference(),
        wgpu::PowerPreference::HighPerformance
    );
}

fn attempt(
    backends: wgpu::Backends,
    fallback: bool,
    drivers: AttemptDrivers,
) -> InstanceBackendAttempt {
    InstanceBackendAttempt {
        backends,
        fallback,
        drivers,
    }
}

#[test]
fn display_gpu_stage_precedes_the_every_driver_vulkan_stage() {
    let drivers = DisplayGpuDrivers {
        families: vec![DriverFamily::Intel],
        libraries: vec![DriverLibrary {
            family: DriverFamily::Intel,
            library: PathBuf::from("libvulkan_intel.so"),
        }],
    };
    let linux_default = vec![
        attempt(wgpu::Backends::VULKAN, false, AttemptDrivers::Installed),
        attempt(wgpu::Backends::GL, true, AttemptDrivers::Installed),
    ];
    assert_eq!(
        with_display_gpu_stage(linux_default, drivers.clone()),
        vec![
            attempt(
                wgpu::Backends::VULKAN,
                false,
                AttemptDrivers::DisplayGpus(drivers.clone())
            ),
            // Opens when the display GPUs offer no hardware adapter, or none
            // that presents to the window, before GL.
            attempt(wgpu::Backends::VULKAN, true, AttemptDrivers::Installed),
            attempt(wgpu::Backends::GL, true, AttemptDrivers::Installed),
        ]
    );
    let gl_only = vec![attempt(
        wgpu::Backends::GL,
        false,
        AttemptDrivers::Installed,
    )];
    assert_eq!(with_display_gpu_stage(gl_only.clone(), drivers), gl_only);
}

#[test]
fn display_gpu_stage_that_cannot_open_its_drivers_is_an_empty_stage() {
    let missing = tempfile::tempdir()
        .unwrap()
        .path()
        .join("libvulkan_intel.so");
    let drivers = AttemptDrivers::DisplayGpus(DisplayGpuDrivers {
        families: vec![DriverFamily::Intel],
        libraries: vec![DriverLibrary {
            family: DriverFamily::Intel,
            library: missing,
        }],
    });
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::VULKAN;
    // No driver opens, so the stage enumerates nothing and the plan moves on
    // to the instance with every driver.
    let (_instance, adapters) = open_stage_instance(&drivers, descriptor);
    assert!(adapters.is_empty());
}
