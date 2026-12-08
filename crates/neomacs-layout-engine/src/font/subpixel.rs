//! Display subpixel geometry independent of font discovery.

/// Physical color-component order used by LCD mask rasterization.
///
/// The historical name is retained for protocol compatibility, but the type
/// belongs to the display surface and is not a Fontconfig result on macOS or
/// Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontconfigSubpixelOrder {
    Unknown,
    None,
    Rgb,
    Bgr,
    VRgb,
    VBgr,
}

impl FontconfigSubpixelOrder {
    pub fn allows_horizontal_subpixel(self) -> bool {
        matches!(self, Self::Rgb | Self::Bgr | Self::Unknown)
    }
}

pub fn default_subpixel_order() -> FontconfigSubpixelOrder {
    #[cfg(target_os = "linux")]
    {
        crate::font::fontconfig::default_subpixel_order()
    }
    #[cfg(target_os = "macos")]
    {
        // macOS text uses grayscale antialiasing. Unknown is an LCD/RGB
        // fallback elsewhere; using it here enables Swash's three-channel
        // masks even on Retina displays.
        FontconfigSubpixelOrder::None
    }
    #[cfg(target_os = "windows")]
    {
        windows_subpixel_order()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        FontconfigSubpixelOrder::Unknown
    }
}

/// Snapshot of Windows DirectWrite display rendering parameters obtained from
/// a single `IDWriteRenderingParams` (and `IDWriteRenderingParams1`) query.
///
/// Sharing one query between the display subpixel geometry and the DirectWrite
/// outline rasterizer prevents the two from disagreeing after a ClearType
/// configuration change.
#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirectWriteRenderingParams {
    pub subpixel_order: FontconfigSubpixelOrder,
    pub enhanced_contrast: f32,
    pub grayscale_enhanced_contrast: f32,
    pub clear_type_level: f32,
}

/// Map DirectWrite's `DWRITE_PIXEL_GEOMETRY` (`0 = FLAT`, `1 = RGB`, `2 = BGR`)
/// and `clear_type_level` into Neomacs's subpixel geometry enum.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn subpixel_order_from_dwrite_params(
    pixel_geometry: u32,
    clear_type_level: f32,
) -> FontconfigSubpixelOrder {
    const DWRITE_PIXEL_GEOMETRY_FLAT: u32 = 0;
    const DWRITE_PIXEL_GEOMETRY_RGB: u32 = 1;
    const DWRITE_PIXEL_GEOMETRY_BGR: u32 = 2;

    if !clear_type_level.is_finite() || clear_type_level <= 0.0 {
        return FontconfigSubpixelOrder::None;
    }
    match pixel_geometry {
        DWRITE_PIXEL_GEOMETRY_FLAT => FontconfigSubpixelOrder::None,
        DWRITE_PIXEL_GEOMETRY_RGB => FontconfigSubpixelOrder::Rgb,
        DWRITE_PIXEL_GEOMETRY_BGR => FontconfigSubpixelOrder::Bgr,
        _ => FontconfigSubpixelOrder::Rgb,
    }
}

/// Query Windows's primary-monitor DirectWrite rendering parameters once.
#[cfg(target_os = "windows")]
pub fn query_windows_rendering_params() -> DirectWriteRenderingParams {
    use winapi::Interface as _;
    use winapi::shared::winerror::SUCCEEDED;
    use winapi::um::dwrite_1::IDWriteRenderingParams1;

    let params = dwrote::RenderingParams::create_for_primary_monitor();
    // SAFETY: `params` owns a live `IDWriteRenderingParams` COM object.
    unsafe {
        let raw = params.as_ptr();
        let geometry = (*raw).GetPixelGeometry();
        let enhanced_contrast = (*raw).GetEnhancedContrast();
        let clear_type_level = (*raw).GetClearTypeLevel();
        let mut params1: *mut IDWriteRenderingParams1 = std::ptr::null_mut();
        let grayscale_enhanced_contrast = if SUCCEEDED((*raw).QueryInterface(
            &IDWriteRenderingParams1::uuidof(),
            (&mut params1 as *mut *mut IDWriteRenderingParams1).cast(),
        )) && !params1.is_null()
        {
            let value = (*params1).GetGrayscaleEnhancedContrast();
            (*params1).Release();
            value
        } else {
            // Documented DirectWrite default when IDWriteRenderingParams1 is unavailable.
            1.0
        };
        DirectWriteRenderingParams {
            subpixel_order: subpixel_order_from_dwrite_params(geometry, clear_type_level),
            enhanced_contrast,
            grayscale_enhanced_contrast,
            clear_type_level,
        }
    }
}

#[cfg(target_os = "windows")]
fn windows_subpixel_order() -> FontconfigSubpixelOrder {
    query_windows_rendering_params().subpixel_order
}

#[cfg(all(test, target_os = "macos"))]
#[path = "tests/subpixel_test.rs"]
mod subpixel_test;

#[cfg(test)]
mod dwrite_subpixel_tests {
    use super::{FontconfigSubpixelOrder, subpixel_order_from_dwrite_params};

    #[test]
    fn directwrite_rendering_params_map_pixel_geometry_and_cleartype_level() {
        assert_eq!(
            subpixel_order_from_dwrite_params(0, 1.0),
            FontconfigSubpixelOrder::None
        );
        assert_eq!(
            subpixel_order_from_dwrite_params(1, 1.0),
            FontconfigSubpixelOrder::Rgb
        );
        assert_eq!(
            subpixel_order_from_dwrite_params(2, 1.0),
            FontconfigSubpixelOrder::Bgr
        );
        assert_eq!(
            subpixel_order_from_dwrite_params(99, 1.0),
            FontconfigSubpixelOrder::Rgb
        );
        assert_eq!(
            subpixel_order_from_dwrite_params(1, 0.0),
            FontconfigSubpixelOrder::None
        );
        assert_eq!(
            subpixel_order_from_dwrite_params(2, -0.5),
            FontconfigSubpixelOrder::None
        );
        assert_eq!(
            subpixel_order_from_dwrite_params(1, f32::NAN),
            FontconfigSubpixelOrder::None
        );
    }
}
