//! Windows 11 DWM behind-window system backdrop blur (`DWMWA_SYSTEMBACKDROP_TYPE`).

use super::super::controller::BackdropBlurOutcome;
use neomacs_display_protocol::{OsBackdropBlur, OsBackdropMaterial};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::Foundation::E_INVALIDARG;
use windows_sys::Win32::Graphics::Dwm::{
    DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TABBEDWINDOW, DWMSBT_TRANSIENTWINDOW,
    DWMWA_SYSTEMBACKDROP_TYPE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows_sys::Win32::UI::Controls::MARGINS;
use winit::window::Window;

/// Map [`OsBackdropBlur`] to Windows 11 `DWM_SYSTEMBACKDROP_TYPE`.
pub(super) const fn resolve_dwm_backdrop(blur: OsBackdropBlur) -> u32 {
    match blur {
        OsBackdropBlur::Disabled => DWMSBT_NONE as u32,
        OsBackdropBlur::Auto | OsBackdropBlur::Radius(_) => DWMSBT_TRANSIENTWINDOW as u32,
        OsBackdropBlur::Material(material) => match material {
            OsBackdropMaterial::Acrylic | OsBackdropMaterial::Hud | OsBackdropMaterial::Popover => {
                DWMSBT_TRANSIENTWINDOW as u32
            }
            OsBackdropMaterial::Mica | OsBackdropMaterial::UnderWindow => DWMSBT_MAINWINDOW as u32,
            OsBackdropMaterial::Tabbed | OsBackdropMaterial::Sidebar => DWMSBT_TABBEDWINDOW as u32,
        },
    }
}

/// Classify a Win32 `HRESULT` from `DwmSetWindowAttribute(DWMWA_SYSTEMBACKDROP_TYPE)`.
///
/// `E_INVALIDARG` indicates an older Windows build (e.g. Windows 10) where
/// `DWMWA_SYSTEMBACKDROP_TYPE` is permanently unsupported; treat it as settled
/// so the controller does not spam retries on every frame, while transient DWM
/// errors remain retryable.
pub(super) const fn classify_dwm_hresult(hr: i32) -> BackdropBlurOutcome {
    if hr >= 0 || hr == E_INVALIDARG {
        BackdropBlurOutcome::Applied
    } else {
        BackdropBlurOutcome::Retryable
    }
}

pub(super) fn apply_backdrop_blur(
    window: &dyn Window,
    blur: OsBackdropBlur,
) -> BackdropBlurOutcome {
    let Ok(handle) = window.window_handle() else {
        return BackdropBlurOutcome::Retryable;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return BackdropBlurOutcome::Retryable;
    };
    let backdrop_type = resolve_dwm_backdrop(blur);
    let hwnd = handle.hwnd.get() as windows_sys::Win32::Foundation::HWND;
    // Extend DWM glass sheet into the entire client area when enabling a system
    // backdrop so Windows 11 Acrylic/Mica paints behind translucent swapchain
    // pixels (not just behind the non-client titlebar). Reset to zero margins
    // when disabling.
    let margins = if blur.is_enabled() {
        MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        }
    } else {
        MARGINS {
            cxLeftWidth: 0,
            cxRightWidth: 0,
            cyTopHeight: 0,
            cyBottomHeight: 0,
        }
    };
    // SAFETY: `hwnd` comes from winit's borrowed live Win32 handle; `margins`
    // and `backdrop_type` are valid stack structs matching Win32 DWM ABI.
    // Query/set `DWMWA_SYSTEMBACKDROP_TYPE` BEFORE extending client-area glass
    // margins so Windows 10 (`E_INVALIDARG`) never gets stuck with stray `-1`
    // extended margins when system backdrop blur is unsupported.
    unsafe {
        let hr = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE as u32,
            (&raw const backdrop_type).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        if hr < 0 {
            tracing::debug!(
                hresult = format_args!("0x{:08x}", hr as u32),
                ?blur,
                "DwmSetWindowAttribute(DWMWA_SYSTEMBACKDROP_TYPE) unsupported or rejected on this Windows version"
            );
            return classify_dwm_hresult(hr);
        }
        let extend_hr = DwmExtendFrameIntoClientArea(hwnd, &raw const margins);
        if extend_hr < 0 {
            tracing::debug!(
                hresult = format_args!("0x{:08x}", extend_hr as u32),
                ?blur,
                "DwmExtendFrameIntoClientArea rejected"
            );
            return BackdropBlurOutcome::Retryable;
        }
        BackdropBlurOutcome::Applied
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neomacs_display_protocol::OsBlurRadius;

    #[test]
    fn maps_os_backdrop_blur_variants_to_dwm_system_backdrop_types() {
        assert_eq!(
            resolve_dwm_backdrop(OsBackdropBlur::Disabled),
            DWMSBT_NONE as u32
        );
        assert_eq!(
            resolve_dwm_backdrop(OsBackdropBlur::Auto),
            DWMSBT_TRANSIENTWINDOW as u32
        );
        assert_eq!(
            resolve_dwm_backdrop(OsBackdropBlur::Radius(OsBlurRadius::DEFAULT)),
            DWMSBT_TRANSIENTWINDOW as u32
        );
        assert_eq!(
            resolve_dwm_backdrop(OsBackdropBlur::Material(OsBackdropMaterial::Mica)),
            DWMSBT_MAINWINDOW as u32
        );
        assert_eq!(
            resolve_dwm_backdrop(OsBackdropBlur::Material(OsBackdropMaterial::Tabbed)),
            DWMSBT_TABBEDWINDOW as u32
        );
    }

    #[test]
    fn classifies_permanent_unsupported_vs_retryable_dwm_hresults() {
        assert_eq!(classify_dwm_hresult(0), BackdropBlurOutcome::Applied);
        assert_eq!(
            classify_dwm_hresult(E_INVALIDARG),
            BackdropBlurOutcome::Applied
        );
        assert_eq!(
            classify_dwm_hresult(0x8026_3001_u32 as i32), // DWM_E_COMPOSITIONDISABLED
            BackdropBlurOutcome::Retryable
        );
    }
}
