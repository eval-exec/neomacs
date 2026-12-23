use super::controller::BackdropBlurSync;
use neomacs_display_protocol::{
    Color, NativeChromeSupport, NativeWindowAppearance, UnsupportedChrome, WindowChromePolicy,
};
use winit::window::{Window, WindowAttributes};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[derive(Debug, thiserror::Error)]
pub(crate) enum ChromeError {
    #[error("unsupported native chrome: {0:?}")]
    Unsupported(UnsupportedChrome),
    #[cfg(target_os = "macos")]
    #[error("AppKit window is unavailable or called outside the main thread")]
    Unavailable,
}

pub(super) fn prepare(attrs: WindowAttributes, policy: WindowChromePolicy) -> WindowAttributes {
    std::cfg_select! {
        target_os = "macos" => { macos::prepare(attrs, policy) }
        _ => { let _ = policy; attrs }
    }
}

pub(super) fn apply(
    window: &dyn Window,
    policy: WindowChromePolicy,
    appearance: NativeWindowAppearance,
    color: Option<Color>,
    backdrop_blur: BackdropBlurSync,
) -> Result<(), ChromeError> {
    let support = std::cfg_select! {
        target_os = "macos" => { NativeChromeSupport::AppKit }
        _ => { NativeChromeSupport::SystemOnly }
    };
    policy.resolve(support).map_err(ChromeError::Unsupported)?;
    std::cfg_select! {
        target_os = "macos" => { macos::apply(window, policy, appearance, color, backdrop_blur) }
        target_os = "windows" => {
            let _ = (appearance, color);
            if let BackdropBlurSync::Apply(blur) = backdrop_blur {
                windows::apply_backdrop_blur(window, blur);
            }
            Ok(())
        }
        target_os = "linux" => {
            let _ = (appearance, color);
            if let BackdropBlurSync::Apply(blur) = backdrop_blur {
                linux::apply_backdrop_blur(window, blur);
            }
            Ok(())
        }
        _ => { let _ = (window, appearance, color, backdrop_blur); Ok(()) }
    }
}
