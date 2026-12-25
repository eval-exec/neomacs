//! WPEPlatform display integration for GPU-accelerated web rendering.
//!
//! This module uses the WPE Platform API (wpe-platform-2.0) loaded dynamically
//! at runtime instead of legacy wpebackend-fdo.

use std::ffi::CString;
use tracing::{debug, info, warn};

use super::error::{DisplayError, DisplayResult};
use super::glib_error::GlibErrorSlot;
use super::native;
use super::sys::{self, WPEBuffer, WPEBufferDMABuf, WPEDisplay};

/// Whether WPE's headless display succeeded in initializing EGL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DisplayEglStatus {
    Available,
    Unavailable { reason: String },
}

/// Whether `wpe_buffer_import_to_pixels()` may be called safely on a
/// `WPEBufferDMABuf` belonging to this display.
///
/// WPE WebKit 2.50/2.52 (before upstream commit `09b2052e33` / WebKit bug
/// 329711) writes `priv->device = std::optional<gbm_device*>(nullptr)` inside
/// `wpeBufferDMABufTryEnsureGBMDevice()` before calling `open()` /
/// `gbm_create_device()`. When no DRM device or GBM backend is available,
/// `priv->device` remains engaged with `nullptr` and `wpeBufferDMABufDispose()`
/// later calls `gbm_device_destroy(nullptr)` -> `SIGSEGV` (issue #1414).
///
/// Checking that the display has both a DRM device and a live GBM-backed EGL
/// display before ever calling `wpe_buffer_import_to_pixels()` on a
/// `WPEBufferDMABuf` leaves `priv->device` disengaged (`std::nullopt`) whenever
/// GBM is unavailable. `WPEBufferSHM` does not use GBM and remains unaffected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DmaBufPixelImportCapability {
    Available,
    Unavailable { reason: String },
}

/// Coarse native buffer classification used to guard GBM-dependent pixel import.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WpeBufferKind {
    DmaBuf,
    NonDmaBuf,
}

/// Classify a live `WPEBuffer` as DMA-BUF vs non-DMA-BUF (e.g. `WPEBufferSHM`).
///
/// # Safety
/// If non-null, `buffer` must point to a live GObject (`GTypeInstance`) valid
/// on the calling thread for the duration of this call.
pub(crate) unsafe fn classify_buffer(buffer: *mut WPEBuffer) -> WpeBufferKind {
    if buffer.is_null() {
        return WpeBufferKind::NonDmaBuf;
    }
    let Ok(api) = sys::api() else {
        return WpeBufferKind::NonDmaBuf;
    };
    let dmabuf_type = (api.wpe_buffer_dma_buf_get_type)();
    if (api.g_type_check_instance_is_a)(buffer.cast(), dmabuf_type) != 0 {
        WpeBufferKind::DmaBuf
    } else {
        WpeBufferKind::NonDmaBuf
    }
}

/// WPE Platform Display wrapper
///
/// Uses headless mode for embedding - doesn't require a Wayland compositor
pub struct WpePlatformDisplay {
    display: *mut WPEDisplay,
    egl_status: DisplayEglStatus,
    dmabuf_pixel_import: DmaBufPixelImportCapability,
}

impl WpePlatformDisplay {
    /// Create a new headless WPE Platform display
    pub fn new_headless() -> DisplayResult<Self> {
        Self::new_headless_internal(None)
    }

    /// Create a new headless WPE Platform display for a specific DRM device.
    ///
    /// This allows WPE to use the same GPU as wgpu for zero-copy DMA-BUF sharing.
    ///
    /// # Arguments
    /// * `device_path` - The DRM render node path (e.g., "/dev/dri/renderD128")
    pub fn new_headless_for_device(device_path: &str) -> DisplayResult<Self> {
        Self::new_headless_internal(Some(device_path))
    }

    /// Internal implementation for headless display creation.
    fn new_headless_internal(device_path: Option<&str>) -> DisplayResult<Self> {
        let api = sys::api().map_err(|err| DisplayError::WebKit(err.to_string()))?;
        unsafe {
            if let Some(path) = device_path {
                info!(
                    "WpePlatformDisplay: Creating headless display for device: {}",
                    path
                );
            } else {
                info!("WpePlatformDisplay: Creating headless display (default device)...");
            }

            // WPE's stock headless display supplies EGL/DRM capabilities. A
            // Neomacs display adapter delegates those capabilities while its
            // `create_view` vfunc returns the frame-acknowledging view owned by
            // our reactor.
            let delegate = if let Some(path) = device_path {
                let c_path = CString::new(path)
                    .map_err(|_| DisplayError::WebKit("Invalid device path".into()))?;
                let mut error = GlibErrorSlot::new();
                let d = (api.wpe_display_headless_new_for_device)(c_path.as_ptr(), error.out_ptr());
                if d.is_null() {
                    let error_msg = error.into_message("Unknown error");
                    return Err(DisplayError::WebKit(format!(
                        "Failed to create WPE headless display for device {}: {}",
                        path, error_msg
                    )));
                }
                d
            } else {
                (api.wpe_display_headless_new)()
            };

            if delegate.is_null() {
                return Err(DisplayError::WebKit(
                    "Failed to create WPE headless display".into(),
                ));
            }
            let display = native::new_display(delegate);
            (api.g_object_unref)(delegate.cast());
            if display.is_null() {
                return Err(DisplayError::WebKit(
                    "Failed to create Neomacs WPE display adapter".into(),
                ));
            }
            let display_ptr = display;
            info!(
                "WpePlatformDisplay: Headless display created: {:?}",
                display_ptr
            );

            // Connect the display
            let mut error = GlibErrorSlot::new();
            let connected = (api.wpe_display_connect)(display, error.out_ptr());
            if connected == 0 {
                let error_msg = error.into_message("Unknown error");
                (api.g_object_unref)(display.cast());
                return Err(DisplayError::WebKit(format!(
                    "Failed to connect WPE display: {}",
                    error_msg
                )));
            }
            info!("WpePlatformDisplay: Display connected");

            // Get EGL display from WPE Platform
            let mut error = GlibErrorSlot::new();
            let egl_display = (api.wpe_display_get_egl_display)(display, error.out_ptr());
            let drm_device = (api.wpe_display_get_drm_device)(display);
            let (egl_status, dmabuf_pixel_import) = if egl_display.is_null() {
                let reason = error.into_message("Unknown error");
                warn!("WpePlatformDisplay: Failed to get EGL display: {}", reason);
                (
                    DisplayEglStatus::Unavailable {
                        reason: reason.clone(),
                    },
                    DmaBufPixelImportCapability::Unavailable { reason },
                )
            } else if drm_device.is_null() {
                // Surfaceless EGL succeeded without a DRM render node; WPE's
                // DMA-BUF pixel importer still needs a DRM device to create a
                // GBM device, and attempting it on WPE 2.50/2.52 poisons
                // `priv->device = std::optional(nullptr)`.
                info!(
                    "WpePlatformDisplay: EGL display {:?} is surfaceless (no DRM device); disabling DMA-BUF GBM pixel import",
                    egl_display
                );
                (
                    DisplayEglStatus::Available,
                    DmaBufPixelImportCapability::Unavailable {
                        reason: "WPE display has no DRM device for GBM pixel import".to_owned(),
                    },
                )
            } else {
                info!("WpePlatformDisplay: EGL display: {:?}", egl_display);
                (
                    DisplayEglStatus::Available,
                    DmaBufPixelImportCapability::Available,
                )
            };

            Ok(Self {
                display,
                egl_status,
                dmabuf_pixel_import,
            })
        }
    }

    /// Get the raw WPEDisplay pointer
    pub fn raw(&self) -> *mut WPEDisplay {
        self.display
    }

    /// Check if EGL is available
    pub fn has_egl(&self) -> bool {
        matches!(self.egl_status, DisplayEglStatus::Available)
    }

    /// Whether `WPEBufferDMABuf` software pixel import via GBM is safe on this display.
    pub(crate) fn dmabuf_pixel_import(&self) -> &DmaBufPixelImportCapability {
        &self.dmabuf_pixel_import
    }
}

impl Drop for WpePlatformDisplay {
    fn drop(&mut self) {
        unsafe {
            if !self.display.is_null() {
                (sys::loaded_api().g_object_unref)(self.display.cast());
            }
        }
    }
}

/// Check if a WPEBuffer is a DMA-BUF buffer and return its info.
///
/// Returns `None` if `buffer` is null, is not a `WPEBufferDMABuf`, or reports
/// an invalid plane count.
///
/// # Safety
/// If non-null, `buffer` must point to a live GObject (`GTypeInstance`) valid
/// for the duration of this call; non-`WPEBufferDMABuf` instances are rejected
/// via `g_type_check_instance_is_a` before any DMA-BUF getter runs. When
/// `buffer` is a `WPEBufferDMABuf`, this must be called on the thread that owns
/// the buffer (the WPE reactor thread) so DMA-BUF getters observe valid state.
pub unsafe fn buffer_dmabuf_info(buffer: *mut WPEBuffer) -> Option<DmaBufInfo> {
    if buffer.is_null() {
        return None;
    }
    let api = sys::api().ok()?;
    unsafe {
        // Check if buffer is WPEBufferDMABuf type
        let dmabuf_type = (api.wpe_buffer_dma_buf_get_type)();
        let buffer_type = (api.g_type_check_instance_is_a)(buffer.cast(), dmabuf_type);

        if buffer_type == 0 {
            debug!("buffer_dmabuf_info: buffer is not WPEBufferDMABuf");
            return None;
        }

        let dmabuf = buffer.cast::<WPEBufferDMABuf>();

        let fourcc = (api.wpe_buffer_dma_buf_get_format)(dmabuf);
        let n_planes = (api.wpe_buffer_dma_buf_get_n_planes)(dmabuf);
        let modifier = (api.wpe_buffer_dma_buf_get_modifier)(dmabuf);
        let width = (api.wpe_buffer_get_width)(buffer) as u32;
        let height = (api.wpe_buffer_get_height)(buffer) as u32;

        if n_planes == 0 || n_planes > 4 {
            warn!("buffer_dmabuf_info: invalid plane count: {}", n_planes);
            return None;
        }

        let mut planes = Vec::with_capacity(n_planes as usize);
        for i in 0..n_planes {
            let fd = (api.wpe_buffer_dma_buf_get_fd)(dmabuf, i);
            let stride = (api.wpe_buffer_dma_buf_get_stride)(dmabuf, i);
            let offset = (api.wpe_buffer_dma_buf_get_offset)(dmabuf, i);
            planes.push(DmaBufPlane { fd, stride, offset });
        }

        info!(
            "buffer_dmabuf_info: DMA-BUF buffer {}x{}, fourcc={:08x}, planes={}, modifier={:016x}",
            width, height, fourcc, n_planes, modifier
        );

        Some(DmaBufInfo {
            fourcc,
            n_planes,
            modifier,
            width,
            height,
            planes,
        })
    }
}

/// DMA-BUF buffer information
#[derive(Debug)]
pub struct DmaBufInfo {
    pub fourcc: u32,
    /// Plane count reported by WPE; the per-plane data itself lives in `planes`.
    #[allow(dead_code)]
    pub n_planes: u32,
    pub modifier: u64,
    pub width: u32,
    pub height: u32,
    pub planes: Vec<DmaBufPlane>,
}

/// DMA-BUF plane information
#[derive(Debug)]
pub struct DmaBufPlane {
    pub fd: i32,
    pub stride: u32,
    pub offset: u32,
}

#[cfg(test)]
#[path = "display/tests/display_test.rs"]
mod tests;
