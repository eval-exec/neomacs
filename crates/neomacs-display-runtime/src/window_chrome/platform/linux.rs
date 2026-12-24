//! Linux X11 / Wayland behind-window compositor blur integration.
//!
//! - **X11**: sets or deletes the KDE/KWin/picom standard window property
//!   `_KDE_NET_WM_BLUR_BEHIND_REGION` (empty `CARDINAL[32]` = blur full client
//!   area behind transparent windows).
//! - **Wayland**: Neomacs creates transparent surfaces (`with_transparent(true)`),
//!   integrating natively with compositor-side blur rules (Hyprland, Wayfire,
//!   SwayFX).

use super::super::controller::BackdropBlurOutcome;
use neomacs_display_protocol::OsBackdropBlur;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, PropMode};

/// Pure X11 property action derived from [`OsBackdropBlur`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum X11BlurAction {
    DeleteProperty,
    SetFullWindowBlur,
}

impl X11BlurAction {
    pub(super) const fn from_blur(blur: OsBackdropBlur) -> Self {
        match blur {
            OsBackdropBlur::Disabled => Self::DeleteProperty,
            OsBackdropBlur::Auto | OsBackdropBlur::Material(_) | OsBackdropBlur::Radius(_) => {
                Self::SetFullWindowBlur
            }
        }
    }
}

pub(super) fn apply_backdrop_blur(
    window: &dyn Window,
    blur: OsBackdropBlur,
) -> BackdropBlurOutcome {
    let Ok(handle) = window.window_handle() else {
        return BackdropBlurOutcome::Retryable;
    };
    match handle.as_raw() {
        RawWindowHandle::Xlib(handle) => match u32::try_from(handle.window) {
            Ok(win_id) => apply_x11_blur_property(win_id, X11BlurAction::from_blur(blur)),
            Err(_) => BackdropBlurOutcome::Retryable,
        },
        RawWindowHandle::Xcb(handle) => {
            apply_x11_blur_property(handle.window.get(), X11BlurAction::from_blur(blur))
        }
        RawWindowHandle::Wayland(_) => {
            if blur.is_enabled() {
                tracing::debug!(
                    ?blur,
                    "Wayland transparent surface active; compositor blur rules apply when alpha-background < 100"
                );
            }
            BackdropBlurOutcome::Applied
        }
        _ => BackdropBlurOutcome::Applied,
    }
}

fn apply_x11_blur_property(window_id: u32, action: X11BlurAction) -> BackdropBlurOutcome {
    let Ok((conn, _screen)) = x11rb::connect(None) else {
        tracing::debug!("X11 display unavailable while updating _KDE_NET_WM_BLUR_BEHIND_REGION");
        return BackdropBlurOutcome::Retryable;
    };
    let only_if_exists = matches!(action, X11BlurAction::DeleteProperty);
    let Ok(cookie) = conn.intern_atom(only_if_exists, b"_KDE_NET_WM_BLUR_BEHIND_REGION") else {
        return BackdropBlurOutcome::Retryable;
    };
    let Ok(reply) = cookie.reply() else {
        return BackdropBlurOutcome::Retryable;
    };
    let atom = reply.atom;
    if atom == 0 {
        return if only_if_exists {
            BackdropBlurOutcome::Applied
        } else {
            BackdropBlurOutcome::Retryable
        };
    }
    let update = match action {
        X11BlurAction::SetFullWindowBlur => conn.change_property(
            PropMode::REPLACE,
            window_id,
            atom,
            AtomEnum::CARDINAL,
            32,
            0,
            &[],
        ),
        X11BlurAction::DeleteProperty => conn.delete_property(window_id, atom),
    };
    if update.is_err() || conn.flush().is_err() {
        return BackdropBlurOutcome::Retryable;
    }
    BackdropBlurOutcome::Applied
}

#[cfg(test)]
mod tests {
    use super::*;
    use neomacs_display_protocol::{OsBackdropMaterial, OsBlurRadius};

    #[test]
    fn x11_blur_action_maps_all_os_backdrop_variants() {
        assert_eq!(
            X11BlurAction::from_blur(OsBackdropBlur::Disabled),
            X11BlurAction::DeleteProperty
        );
        assert_eq!(
            X11BlurAction::from_blur(OsBackdropBlur::Auto),
            X11BlurAction::SetFullWindowBlur
        );
        assert_eq!(
            X11BlurAction::from_blur(OsBackdropBlur::Material(OsBackdropMaterial::Acrylic)),
            X11BlurAction::SetFullWindowBlur
        );
        assert_eq!(
            X11BlurAction::from_blur(OsBackdropBlur::Radius(OsBlurRadius::DEFAULT)),
            X11BlurAction::SetFullWindowBlur
        );
    }
}
