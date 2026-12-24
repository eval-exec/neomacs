use neomacs_display_protocol::font::FontVariationCoord;

use super::super::{DeviceAsciiAdvances, FontPxMetrics};

/// Target without the Fontconfig/FreeType probe.
pub fn probe_font_px_metrics(
    _file: &str,
    _face_index: u32,
    _pixel_size: u32,
    _wght: Option<f32>,
) -> Option<FontPxMetrics> {
    None
}

pub fn probe_device_ascii_advances(
    _file: &str,
    _face_selector: u32,
    _device_pixel_size: u32,
    _wght: Option<f32>,
) -> Option<DeviceAsciiAdvances> {
    None
}

/// Target without the FreeType probe: no named-instance enumeration.
pub fn named_instance_wght_values(_file: &str, _face_index: u32) -> Vec<u16> {
    Vec::new()
}

pub fn named_instance_variation_coords(
    _file: &str,
    _face_selector: u32,
) -> Vec<FontVariationCoord> {
    Vec::new()
}

pub fn postscript_name(_file: &str, _face_selector: u32) -> Option<String> {
    None
}
