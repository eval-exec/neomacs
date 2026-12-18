//! Platform-specific native swapchain presentation configuration.
//!
//! - On Linux (Vulkan): opt-in `VK_EXT_present_timing` observations. No target
//!   times or pacing changes; native first-pixel output is distinct from
//!   physical display visibility.
//! - On Windows (DX12): configures HWND swapchains for `DXGI_SCALING_NONE` and
//!   syncs `IDXGISwapChain1::SetBackgroundColor` so DWM never stretches the
//!   previous front buffer across a resized client rect.
#[cfg(target_os = "linux")]
mod abi;
#[cfg(target_os = "linux")]
mod clock;
#[cfg(target_os = "linux")]
mod query;

#[cfg(target_os = "linux")]
use ash::vk;
#[cfg(target_os = "linux")]
pub use clock::Calibration;
#[cfg(target_os = "linux")]
pub use query::{Observation, SwapchainTiming};
#[cfg(target_os = "linux")]
use wgpu::hal::{api::Vulkan, vulkan};

#[cfg(target_os = "linux")]
pub fn requested() -> bool {
    std::env::var_os("NEOMACS_GUI_PRESENTATION_RECEIPT").is_some()
        || std::env::var_os("NEOMACS_INPUT_LATENCY_FILE").is_some()
}

#[cfg(target_os = "linux")]
pub(crate) struct DeviceFeatures {
    timing: abi::TimingFeatures,
    ids: abi::IdFeatures,
}
#[cfg(target_os = "linux")]
impl DeviceFeatures {
    pub(crate) fn query(adapter: &vulkan::Adapter) -> Option<Self> {
        if adapter.shared_instance().instance_api_version() < vk::API_VERSION_1_1 {
            return None;
        }
        if !requested()
            || ![abi::TIMING, abi::ID2, ash::khr::calibrated_timestamps::NAME]
                .iter()
                .all(|ext| {
                    adapter
                        .physical_device_capabilities()
                        .supports_extension(ext)
                })
            || !adapter
                .shared_instance()
                .extensions()
                .contains(&ash::khr::get_surface_capabilities2::NAME)
        {
            return None;
        }
        let mut this = Self {
            timing: Default::default(),
            ids: Default::default(),
        };
        this.timing.p_next = (&mut this.ids as *mut abi::IdFeatures).cast();
        let mut features = vk::PhysicalDeviceFeatures2::default();
        features.p_next = (&mut this.timing as *mut abi::TimingFeatures).cast();
        // SAFETY: both extension structs and output feature storage remain live
        // during this query on the adapter's own physical device.
        unsafe {
            adapter
                .shared_instance()
                .raw_instance()
                .get_physical_device_features2(adapter.raw_physical_device(), &mut features);
        }
        if this.timing.present_timing == 0 || this.ids.present_id2 == 0 {
            return None;
        }
        this.timing.absolute = 0;
        this.timing.relative = 0;
        this.timing.p_next = std::ptr::null_mut();
        Some(this)
    }

    /// Storage must outlive vkCreateDevice, not just its setup callback.
    pub(crate) fn enable(&mut self, args: &mut vulkan::CreateDeviceCallbackArgs<'_, '_, '_>) {
        for extension in [abi::TIMING, abi::ID2, ash::khr::calibrated_timestamps::NAME] {
            if !args.extensions.contains(&extension) {
                args.extensions.push(extension);
            }
        }
        self.ids.p_next = args.create_info.p_next.cast_mut();
        self.timing.p_next = (&mut self.ids as *mut abi::IdFeatures).cast();
        args.create_info.p_next = (&self.timing as *const abi::TimingFeatures).cast();
    }
}

#[cfg(target_os = "linux")]
fn enabled(device: &vulkan::Device) -> bool {
    [abi::TIMING, abi::ID2, ash::khr::calibrated_timestamps::NAME]
        .iter()
        .all(|extension| device.enabled_device_extensions().contains(extension))
}

/// Convert a linear frame background color into the sRGB RGBA tuple expected by
/// DXGI `IDXGISwapChain1::SetBackgroundColor` on an opaque sRGB HWND swapchain.
/// Returns `None` if any RGB component is non-finite.
pub fn swapchain_background_srgb(color: neomacs_display_protocol::Color) -> Option<[f32; 4]> {
    if !color.r.is_finite() || !color.g.is_finite() || !color.b.is_finite() {
        return None;
    }
    let srgb = color.linear_to_srgb();
    let normalize = |linear: f32, encoded: f32| {
        if linear <= 0.0 {
            0.0
        } else if linear >= 1.0 {
            1.0
        } else {
            encoded.clamp(0.0, 1.0)
        }
    };
    Some([
        normalize(color.r, srgb.r),
        normalize(color.g, srgb.g),
        normalize(color.b, srgb.b),
        1.0,
    ])
}

/// Update the native swapchain background fill color used when the client area
/// temporarily exceeds the last presented back buffer (`DXGI_SCALING_NONE`).
///
/// No-op returning `false` off Windows or on non-DX12 surfaces.
pub fn set_surface_background_color(
    surface: &wgpu::Surface<'_>,
    color: neomacs_display_protocol::Color,
) -> bool {
    let Some(rgba) = swapchain_background_srgb(color) else {
        return false;
    };
    #[cfg(target_os = "windows")]
    {
        // SAFETY: `surface.as_hal::<Dx12>()` borrows the live surface for the
        // duration of this call; no raw handle escapes the guard.
        unsafe {
            let Some(hal_surface) = surface.as_hal::<wgpu::hal::api::Dx12>() else {
                return false;
            };
            hal_surface.set_background_color(rgba)
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (surface, rgba);
        false
    }
}

/// Call before each surface configure.
///
/// - On Linux (Vulkan): enables opt-in `VK_EXT_present_timing` when supported.
/// - On Windows (DX12): selects `DXGI_SCALING_NONE` for HWND swapchains so DWM
///   never stretches the last presented buffer during native window resizing.
/// - On other platforms: no-op returning `false`.
///
/// # Safety
/// Device and surface must originate from the same wgpu instance, and the
/// device must be the one used for the subsequent configure. Neither may be
/// reconfigured or destroyed concurrently with this call.
pub unsafe fn prepare_surface(device: &wgpu::Device, surface: &wgpu::Surface<'_>) -> bool {
    #[cfg(target_os = "linux")]
    {
        if !requested() {
            return false;
        }
        // SAFETY: immutable HAL guards borrow this live device/surface. No handle is
        // retained; native capability queries finish before either guard is dropped.
        unsafe {
            let Some(device) = device.as_hal::<Vulkan>() else {
                return false;
            };
            let Some(surface) = surface.as_hal::<Vulkan>() else {
                return false;
            };
            let _ = surface.set_present_timing_ext_enabled(false);
            if !enabled(&device) {
                return false;
            }
            let shared = device.shared_instance();
            if !shared
                .extensions()
                .contains(&ash::khr::get_surface_capabilities2::NAME)
            {
                return false;
            }
            let Some(raw_surface) = surface.raw_native_handle() else {
                return false;
            };
            let mut ids = abi::IdCapabilities::default();
            let mut timing = abi::TimingCapabilities::default();
            timing.p_next = (&mut ids as *mut abi::IdCapabilities).cast();
            let mut caps = vk::SurfaceCapabilities2KHR::default();
            caps.p_next = (&mut timing as *mut abi::TimingCapabilities).cast();
            let info = vk::PhysicalDeviceSurfaceInfo2KHR::default().surface(raw_surface);
            let query = ash::khr::get_surface_capabilities2::Instance::new(
                shared.entry(),
                shared.raw_instance(),
            );
            if query
                .get_physical_device_surface_capabilities2(
                    device.raw_physical_device(),
                    &info,
                    &mut caps,
                )
                .is_err()
                || timing.timing == 0
                || ids.supported == 0
                || timing.stages & abi::FIRST_PIXEL_OUT == 0
            {
                return false;
            }
            surface.set_present_timing_ext_enabled(true)
        }
    }
    #[cfg(target_os = "windows")]
    {
        let _ = device;
        // SAFETY: `surface.as_hal::<Dx12>()` borrows the live surface for the
        // duration of this call; no raw handle escapes the guard.
        unsafe {
            let Some(hal_surface) = surface.as_hal::<wgpu::hal::api::Dx12>() else {
                return false;
            };
            hal_surface.set_hwnd_scaling(wgpu::hal::dx12::HwndSwapchainScaling::None)
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = (device, surface);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::swapchain_background_srgb;
    use neomacs_display_protocol::Color;

    #[test]
    fn swapchain_background_srgb_preserves_black_and_white_with_opaque_alpha() {
        assert_eq!(
            swapchain_background_srgb(Color::new(0.0, 0.0, 0.0, 0.25)),
            Some([0.0, 0.0, 0.0, 1.0])
        );
        assert_eq!(
            swapchain_background_srgb(Color::new(1.0, 1.0, 1.0, 0.5)),
            Some([1.0, 1.0, 1.0, 1.0])
        );
    }

    #[test]
    fn swapchain_background_srgb_encodes_linear_midtones_and_clamps_range() {
        let mid = swapchain_background_srgb(Color::rgb(0.214_041_14, 0.5, 0.0)).expect("valid");
        assert!((mid[0] - 0.5).abs() < 1e-3, "got {}", mid[0]);
        assert!((mid[1] - 0.735_356_9).abs() < 1e-3, "got {}", mid[1]);
        assert_eq!(mid[2], 0.0);
        assert_eq!(mid[3], 1.0);

        let clamped = swapchain_background_srgb(Color::rgb(-0.2, 1.5, 0.0)).expect("clamped");
        assert_eq!(clamped, [0.0, 1.0, 0.0, 1.0]);
    }

    #[test]
    fn swapchain_background_srgb_rejects_non_finite_channels() {
        assert_eq!(
            swapchain_background_srgb(Color::rgb(f32::NAN, 0.0, 0.0)),
            None
        );
        assert_eq!(
            swapchain_background_srgb(Color::rgb(0.0, f32::INFINITY, 0.0)),
            None
        );
        assert_eq!(
            swapchain_background_srgb(Color::rgb(0.0, 0.0, f32::NEG_INFINITY)),
            None
        );
    }
}
