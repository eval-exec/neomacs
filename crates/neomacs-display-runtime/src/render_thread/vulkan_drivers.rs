//! Which Vulkan drivers a startup instance loads.
//!
//! The Vulkan loader opens every installed driver before an application has
//! chosen a device. On a hybrid laptop the NVIDIA driver powers up its
//! runtime-suspended GPU while the loader negotiates with it (~1.8 s on a
//! GTX 1650 Mobile), and powers it up again when the instance is destroyed,
//! even when Neomacs renders on the integrated GPU. So on Linux, unless
//! `NEOMACS_GPU=discrete` asks for the discrete GPU, the startup plan opens a
//! Vulkan instance that loads only the drivers of the GPUs that drive a
//! connected display, through `VK_LUNARG_direct_driver_loading`, before the
//! instance with every installed driver. That later stage is the ordinary
//! fallback: it opens when the first offers no hardware adapter, or none that
//! presents to the window.

use super::gpu_startup::InstanceBackendAttempt;
#[cfg(target_os = "linux")]
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

/// Which drivers a startup stage's instance loads. Only Vulkan instances
/// choose; other backends always use [`AttemptDrivers::Installed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AttemptDrivers {
    /// Every driver the loader finds.
    Installed,
    /// Only the drivers of the GPUs that drive a display.
    #[cfg(target_os = "linux")]
    DisplayGpus(DisplayGpuDrivers),
}

/// The display GPUs' driver libraries for a Vulkan stage.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DisplayGpuDrivers {
    families: Vec<DriverFamily>,
    libraries: Vec<DriverLibrary>,
}

/// Put a display-GPU Vulkan stage in front of `plan`'s first Vulkan-only
/// stage when this machine has a GPU to leave unloaded. The original stage
/// stays, as that stage's fallback.
pub(super) fn scope_startup_plan(
    plan: Vec<InstanceBackendAttempt>,
    flags: wgpu::InstanceFlags,
) -> Vec<InstanceBackendAttempt> {
    #[cfg(target_os = "linux")]
    {
        let vulkan_only = plan
            .iter()
            .any(|attempt| attempt.backends == wgpu::Backends::VULKAN);
        if let Some(drivers) = linux::display_gpu_drivers(vulkan_only, flags) {
            return with_display_gpu_stage(plan, drivers);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = flags;
    plan
}

/// `plan` with `drivers`' stage before its first Vulkan-only stage, which
/// becomes a fallback.
#[cfg(target_os = "linux")]
pub(super) fn with_display_gpu_stage(
    plan: Vec<InstanceBackendAttempt>,
    drivers: DisplayGpuDrivers,
) -> Vec<InstanceBackendAttempt> {
    let mut drivers = Some(drivers);
    let mut scoped = Vec::with_capacity(plan.len() + 1);
    for attempt in plan {
        if attempt.backends == wgpu::Backends::VULKAN
            && let Some(drivers) = drivers.take()
        {
            scoped.push(InstanceBackendAttempt {
                backends: attempt.backends,
                fallback: attempt.fallback,
                drivers: AttemptDrivers::DisplayGpus(drivers),
            });
            scoped.push(InstanceBackendAttempt {
                fallback: true,
                ..attempt
            });
        } else {
            scoped.push(attempt);
        }
    }
    scoped
}

/// Open the instance one startup stage names and enumerate its adapters.
pub(super) fn open_stage_instance(
    drivers: &AttemptDrivers,
    descriptor: wgpu::InstanceDescriptor,
) -> (wgpu::Instance, Vec<wgpu::Adapter>) {
    let backends = descriptor.backends;
    let instance = match drivers {
        AttemptDrivers::Installed => wgpu::Instance::new(descriptor),
        #[cfg(target_os = "linux")]
        AttemptDrivers::DisplayGpus(drivers) => {
            match linux::create_instance(&descriptor, drivers) {
                Some(instance) => instance,
                // An instance with no backend: an empty stage, so the plan moves
                // on to the instance with every driver.
                None => wgpu::Instance::new(wgpu::InstanceDescriptor {
                    backends: wgpu::Backends::empty(),
                    ..descriptor
                }),
            }
        }
    };
    let adapters = pollster::block_on(instance.enumerate_adapters(backends));
    (instance, adapters)
}

/// A GPU family that has a Vulkan driver, named by its DRM kernel driver.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub(super) enum DriverFamily {
    /// `i915` or `xe`: Mesa ANV and HASVK.
    Intel,
    /// `amdgpu`: Mesa RADV or AMDVLK.
    Amd,
    /// `nvidia`: the proprietary driver.
    Nvidia,
    /// `nouveau`: Mesa NVK.
    Nouveau,
}

/// What a DRM device's kernel driver says about its Vulkan driver.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KernelDriverKind {
    Gpu(DriverFamily),
    /// Scans out only (firmware framebuffers, USB displays): no Vulkan
    /// driver, and the compositor renders its outputs on another GPU.
    DisplayOnly,
    Unknown,
}

#[cfg(target_os = "linux")]
impl KernelDriverKind {
    pub(super) fn of(kernel_driver: &str) -> Self {
        match kernel_driver {
            "i915" | "xe" => Self::Gpu(DriverFamily::Intel),
            "amdgpu" => Self::Gpu(DriverFamily::Amd),
            "nvidia" => Self::Gpu(DriverFamily::Nvidia),
            "nouveau" => Self::Gpu(DriverFamily::Nouveau),
            "simpledrm" | "simple-framebuffer" | "efifb" | "evdi" | "udl" | "gud" => {
                Self::DisplayOnly
            }
            _ => Self::Unknown,
        }
    }
}

#[cfg(target_os = "linux")]
impl DriverFamily {
    /// File-name prefixes of this family's Vulkan driver libraries, as ICD
    /// manifests name them in `library_path`.
    fn library_prefixes(self) -> &'static [&'static str] {
        match self {
            Self::Intel => &["libvulkan_intel"],
            Self::Amd => &["libvulkan_radeon", "amdvlk"],
            Self::Nvidia => &["libGLX_nvidia", "libEGL_nvidia"],
            Self::Nouveau => &["libvulkan_nouveau"],
        }
    }

    fn names_library(self, library_path: &str) -> bool {
        let file_name = library_path.rsplit('/').next().unwrap_or(library_path);
        self.library_prefixes()
            .iter()
            .any(|prefix| file_name.starts_with(prefix))
    }
}

/// One `/sys/class/drm/cardN` device.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DrmCard {
    pub name: String,
    /// The bound kernel driver, `None` when none is bound.
    pub kernel_driver: Option<String>,
    /// At least one connector reports `connected`.
    pub drives_display: bool,
}

/// Read the DRM cards under `drm_root` (`/sys/class/drm`). Reading the
/// connector `status` attribute returns the cached state; it does not probe
/// or wake the device.
#[cfg(target_os = "linux")]
pub(super) fn read_drm_cards(drm_root: &Path) -> io::Result<Vec<DrmCard>> {
    let mut names = Vec::new();
    let mut connectors = Vec::new();
    for entry in std::fs::read_dir(drm_root)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix("card") else {
            continue;
        };
        match rest.split_once('-') {
            None if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) => {
                names.push(name)
            }
            Some((card, _)) if !card.is_empty() => connectors.push(name),
            _ => {}
        }
    }
    names.sort();
    let cards = names
        .into_iter()
        .map(|name| {
            let kernel_driver = std::fs::read_link(drm_root.join(&name).join("device/driver"))
                .ok()
                .and_then(|link| Some(link.file_name()?.to_string_lossy().into_owned()));
            let prefix = format!("{name}-");
            let drives_display = connectors
                .iter()
                .filter(|connector| connector.starts_with(&prefix))
                .any(|connector| {
                    std::fs::read_to_string(drm_root.join(connector).join("status"))
                        .is_ok_and(|status| status.trim() == "connected")
                });
            DrmCard {
                name,
                kernel_driver,
                drives_display,
            }
        })
        .collect();
    Ok(cards)
}

/// Environment variables through which the user already chooses drivers or
/// GPUs. Exclusive direct loading would silently override them.
#[cfg(target_os = "linux")]
pub(super) const DRIVER_CHOICE_VARIABLES: &[&str] = &[
    "VK_DRIVER_FILES",
    "VK_ICD_FILENAMES",
    "VK_ADD_DRIVER_FILES",
    "VK_LOADER_DRIVERS_SELECT",
    "VK_LOADER_DRIVERS_DISABLE",
    "DRI_PRIME",
    "__NV_PRIME_RENDER_OFFLOAD",
    "__VK_LAYER_NV_optimus",
    "MESA_VK_DEVICE_SELECT",
];

/// Why the loader opens every driver.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AllDriversReason {
    /// `NEOMACS_GPU=discrete` wants the discrete GPU's driver.
    DiscreteRequested,
    /// The instance is not Vulkan alone.
    NotVulkan,
    /// `WGPU_*` instance flags differ from the build's defaults; an instance
    /// wrapped from wgpu-hal would not carry them.
    InstanceFlags,
    /// The user chose drivers or a GPU through this variable.
    UserChoice(&'static str),
    /// `/sys/class/drm` is unreadable.
    NoDrmDevices,
    /// Fewer than two GPUs: nothing to leave unloaded.
    SingleGpu,
    /// No GPU reports a connected display.
    NoDisplayGpu,
    /// Every GPU drives a display.
    EveryGpuDrivesADisplay,
    /// A display GPU's kernel driver has no known Vulkan driver.
    UnknownDisplayDriver(String),
    /// The GPUs without a display share their drivers with display GPUs.
    NoDriverToSkip,
    /// No ICD manifest names this family's driver library.
    NoManifest(DriverFamily),
}

/// Which Vulkan drivers a startup instance loads.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DriverScope {
    /// Every driver the loader finds.
    All(AllDriversReason),
    /// Only the drivers of these families: the GPUs that drive a display.
    /// Never empty.
    DisplayGpus(Vec<DriverFamily>),
}

/// The inputs of [`decide_driver_scope`] that do not come from sysfs.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy)]
pub(super) struct ScopeRequest {
    pub gpu: neomacs_renderer_wgpu::GpuRequest,
    pub vulkan_only: bool,
    pub default_flags: bool,
}

#[cfg(target_os = "linux")]
pub(super) fn decide_driver_scope(
    request: ScopeRequest,
    is_set: impl Fn(&str) -> bool,
    cards: io::Result<Vec<DrmCard>>,
) -> DriverScope {
    use neomacs_renderer_wgpu::GpuRequest;
    match request.gpu {
        GpuRequest::Discrete => return DriverScope::All(AllDriversReason::DiscreteRequested),
        GpuRequest::Default | GpuRequest::Integrated => {}
    }
    if !request.vulkan_only {
        return DriverScope::All(AllDriversReason::NotVulkan);
    }
    if !request.default_flags {
        return DriverScope::All(AllDriversReason::InstanceFlags);
    }
    if let Some(variable) = DRIVER_CHOICE_VARIABLES.iter().find(|name| is_set(name)) {
        return DriverScope::All(AllDriversReason::UserChoice(variable));
    }
    let Ok(cards) = cards else {
        return DriverScope::All(AllDriversReason::NoDrmDevices);
    };
    let gpus: Vec<(&DrmCard, KernelDriverKind)> = cards
        .iter()
        .map(|card| {
            let kind = card
                .kernel_driver
                .as_deref()
                .map_or(KernelDriverKind::Unknown, KernelDriverKind::of);
            (card, kind)
        })
        .filter(|(_, kind)| *kind != KernelDriverKind::DisplayOnly)
        .collect();
    if gpus.len() < 2 {
        return DriverScope::All(AllDriversReason::SingleGpu);
    }
    let (display, other): (Vec<_>, Vec<_>) = gpus.iter().partition(|(card, _)| card.drives_display);
    if display.is_empty() {
        return DriverScope::All(AllDriversReason::NoDisplayGpu);
    }
    if other.is_empty() {
        return DriverScope::All(AllDriversReason::EveryGpuDrivesADisplay);
    }
    let mut families = Vec::new();
    for (card, kind) in &display {
        match kind {
            KernelDriverKind::Gpu(family) => {
                if !families.contains(family) {
                    families.push(*family);
                }
            }
            KernelDriverKind::Unknown | KernelDriverKind::DisplayOnly => {
                let driver = card.kernel_driver.clone().unwrap_or_default();
                return DriverScope::All(AllDriversReason::UnknownDisplayDriver(driver));
            }
        }
    }
    let skips_a_driver = other.iter().any(|(_, kind)| match kind {
        KernelDriverKind::Gpu(family) => !families.contains(family),
        KernelDriverKind::Unknown | KernelDriverKind::DisplayOnly => true,
    });
    if !skips_a_driver {
        return DriverScope::All(AllDriversReason::NoDriverToSkip);
    }
    DriverScope::DisplayGpus(families)
}

/// The directories the Linux loader searches for ICD manifests, in its order
/// (Vulkan-Loader `docs/LoaderDriverInterface.md`, "Driver Discovery on
/// Linux"), each with `vulkan/icd.d` appended.
#[cfg(target_os = "linux")]
pub(super) fn icd_manifest_dirs(var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let home = var("HOME").map(PathBuf::from);
    let single = |name: &str, fallback: Option<PathBuf>| {
        var(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or(fallback)
    };
    let list = |name: &str, fallback: &str| {
        let value = var(name)
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| OsString::from(fallback));
        std::env::split_paths(&value)
            .filter(|path| !path.as_os_str().is_empty())
            .collect::<Vec<_>>()
    };
    let mut roots = Vec::new();
    roots.extend(single(
        "XDG_CONFIG_HOME",
        home.as_ref().map(|h| h.join(".config")),
    ));
    roots.extend(list("XDG_CONFIG_DIRS", "/etc/xdg"));
    roots.push(PathBuf::from("/etc"));
    roots.extend(single(
        "XDG_DATA_HOME",
        home.as_ref().map(|h| h.join(".local/share")),
    ));
    roots.extend(list("XDG_DATA_DIRS", "/usr/local/share:/usr/share"));
    let mut dirs: Vec<PathBuf> = Vec::new();
    for root in roots {
        let dir = root.join("vulkan/icd.d");
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// A driver library an ICD manifest names.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DriverLibrary {
    pub family: DriverFamily,
    /// What to `dlopen`: a bare file name, or a path.
    pub library: PathBuf,
}

/// The library one manifest names, for this process's word size.
#[cfg(target_os = "linux")]
fn manifest_library(manifest: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(manifest).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let icd = json.get("ICD")?;
    let arch = if cfg!(target_pointer_width = "64") {
        "64"
    } else {
        "32"
    };
    if icd
        .get("library_arch")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|value| value != arch)
    {
        return None;
    }
    let library = Path::new(icd.get("library_path")?.as_str()?);
    // A bare file name goes to the dynamic linker's search; a relative path
    // is relative to the manifest.
    if library.is_relative() && library.components().count() > 1 {
        Some(manifest.parent()?.join(library))
    } else {
        Some(library.to_path_buf())
    }
}

/// Every library the manifests in `dirs` name for `families`, in search
/// order without duplicates. `Err` names a family no manifest covers.
#[cfg(target_os = "linux")]
pub(super) fn find_driver_libraries(
    dirs: &[PathBuf],
    families: &[DriverFamily],
) -> Result<Vec<DriverLibrary>, DriverFamily> {
    let mut found: Vec<DriverLibrary> = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut manifests: Vec<PathBuf> = entries
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .collect();
        manifests.sort();
        for manifest in manifests {
            let Some(library) = manifest_library(&manifest) else {
                continue;
            };
            let Some(family) = families
                .iter()
                .copied()
                .find(|family| family.names_library(&library.to_string_lossy()))
            else {
                continue;
            };
            if !found.iter().any(|known| known.library == library) {
                found.push(DriverLibrary { family, library });
            }
        }
    }
    match families
        .iter()
        .find(|family| !found.iter().any(|library| library.family == **family))
    {
        Some(missing) => Err(*missing),
        None => Ok(found),
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use raw_window_handle::HasDisplayHandle;
    use wgpu_hal::vulkan::{DirectDriver, DirectDrivers};

    /// The display GPUs' drivers, or `None` when every driver should load.
    pub(super) fn display_gpu_drivers(
        vulkan_only: bool,
        flags: wgpu::InstanceFlags,
    ) -> Option<DisplayGpuDrivers> {
        let request = ScopeRequest {
            gpu: neomacs_renderer_wgpu::GpuRequest::from_env(),
            vulkan_only,
            default_flags: flags == wgpu::InstanceFlags::default(),
        };
        let is_set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
        let scope =
            decide_driver_scope(request, is_set, read_drm_cards(Path::new("/sys/class/drm")));
        let families = match scope {
            DriverScope::DisplayGpus(families) => families,
            DriverScope::All(reason) => {
                tracing::debug!(
                    ?reason,
                    "Vulkan startup instance loads every installed driver"
                );
                return None;
            }
        };
        match find_driver_libraries(&icd_manifest_dirs(|name| std::env::var_os(name)), &families) {
            Ok(libraries) => Some(DisplayGpuDrivers {
                families,
                libraries,
            }),
            Err(missing) => {
                let reason = AllDriversReason::NoManifest(missing);
                tracing::debug!(
                    ?reason,
                    "Vulkan startup instance loads every installed driver"
                );
                None
            }
        }
    }

    /// The instance that loads only `drivers`, or `None` (logged) when it
    /// cannot be created.
    pub(super) fn create_instance(
        descriptor: &wgpu::InstanceDescriptor,
        drivers: &DisplayGpuDrivers,
    ) -> Option<wgpu::Instance> {
        let families: Vec<&'static str> = drivers.families.iter().map(|f| f.into()).collect();
        let opened = open_drivers(drivers)?;
        let display = descriptor
            .display
            .as_ref()
            .and_then(|display| display.display_handle().ok());
        let hal_descriptor = wgpu_hal::InstanceDescriptor {
            name: "wgpu",
            flags: descriptor.flags,
            memory_budget_thresholds: descriptor.memory_budget_thresholds,
            backend_options: descriptor.backend_options.clone(),
            telemetry: None,
            display,
        };
        // SAFETY: `wgpu_hal::vulkan::Instance::init`'s contract; the drivers
        // stay loaded inside the instance until it is destroyed.
        let hal = unsafe {
            wgpu_hal::vulkan::Instance::init_with_direct_drivers(&hal_descriptor, opened)
        };
        match hal {
            Ok(hal) => {
                tracing::info!(
                    ?families,
                    "Vulkan startup instance loads only the drivers of the GPUs that drive a display"
                );
                // SAFETY: `hal` is a valid Vulkan instance that wgpu now owns.
                // Its flags equal `InstanceFlags::default()`, which is what
                // wgpu-core records for an instance it wraps
                // (`decide_driver_scope` requires it).
                Some(unsafe { wgpu::Instance::from_hal::<wgpu_hal::api::Vulkan>(hal) })
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    ?families,
                    "Vulkan instance limited to the display GPUs' drivers failed"
                );
                None
            }
        }
    }

    /// Open every library; each family needs at least one that opens.
    fn open_drivers(drivers: &DisplayGpuDrivers) -> Option<DirectDrivers> {
        let mut opened: Vec<(DriverFamily, DirectDriver)> = Vec::new();
        for library in &drivers.libraries {
            // SAFETY: an ICD manifest names `library` as a Vulkan driver.
            match unsafe { DirectDriver::open(library.library.as_os_str()) } {
                Ok(driver) => opened.push((library.family, driver)),
                Err(error) => tracing::debug!(
                    library = %library.library.display(),
                    %error,
                    "Vulkan driver did not open for direct loading"
                ),
            }
        }
        if let Some(missing) = drivers
            .families
            .iter()
            .find(|family| !opened.iter().any(|(opened, _)| opened == *family))
        {
            let family: &'static str = missing.into();
            tracing::warn!(family, "no Vulkan driver of this display GPU family opened");
            return None;
        }
        let mut opened = opened.into_iter().map(|(_, driver)| driver);
        let first = opened.next()?;
        Some(DirectDrivers::new(first, opened))
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "tests/vulkan_drivers_test.rs"]
mod tests;
