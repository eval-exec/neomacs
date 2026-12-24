//! FreeType/Fontconfig device-metric probe PAL.
//!
//! Real FreeType implementations accompany the Fontconfig adapter on Linux. In
//! particular, macOS must not reopen CoreText selections through FreeType.

#[cfg(any(target_os = "linux", test))]
mod request;

std::cfg_select! {
    target_os = "linux" => {
        mod linux;
        pub use linux::{
            named_instance_variation_coords, named_instance_wght_values, postscript_name,
            probe_device_ascii_advances, probe_font_px_metrics,
        };

        pub(crate) mod crate_api {
            #[cfg(test)]
            pub(crate) use freetype::{Library, face::LoadFlag};
            #[cfg(test)]
            pub(crate) use super::linux::{
                DEVICE_FACE_CACHE_CAP, DEVICE_SIZE_CACHE_CAP, exact_face_opens,
                font_px_metric_probe_load_flags, font_px_metric_probes, probe_device_glyph_advance,
                reset_font_px_metric_probes,
            };
            pub(crate) use super::linux::{
                DeviceFaceCache, DeviceGlyphProbe, probe_device_ascii_advances_for_request,
                probe_font_px_metrics_with_policy,
            };
            #[cfg(test)]
            pub(crate) use super::request::{
                DeviceFontPixelSize, DeviceFontWeight, DeviceGlyphAdvance, FreeTypeFaceSelector,
            };
            pub(crate) use super::request::{
                DeviceFontProbeError, ExactDeviceFontRequest, LinuxDeviceProbeError,
            };
        }
    }
    _ => {
        mod unsupported;
        pub use unsupported::{
            named_instance_variation_coords, named_instance_wght_values, postscript_name,
            probe_device_ascii_advances, probe_font_px_metrics,
        };

        #[cfg(test)]
        pub(crate) mod crate_api {
            pub(crate) use super::request::{
                DeviceFontPixelSize, DeviceFontProbeError, DeviceFontWeight, DeviceGlyphAdvance,
                ExactDeviceFontRequest,
            };
        }
    }
}
