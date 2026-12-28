//! Platform window identity helpers.

#[cfg(target_os = "windows")]
mod windows_taskbar;

#[cfg(target_os = "windows")]
pub(crate) use windows_taskbar::WindowsTaskbarIdentityGuard;

use winit::window::WindowAttributes;

/// Wayland application IDs and icon-theme names are both strings at the
/// protocol boundary, but they are not interchangeable concepts.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ApplicationId(&'static str);

#[cfg(target_os = "linux")]
impl ApplicationId {
    pub(crate) const fn as_str(self) -> &'static str {
        self.0
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct IconName(&'static str);

#[cfg(target_os = "linux")]
impl IconName {
    pub(crate) const fn as_str(self) -> &'static str {
        self.0
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DesktopFileId(&'static str);

#[cfg(target_os = "linux")]
impl DesktopFileId {
    pub(crate) const fn as_str(self) -> &'static str {
        self.0
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ApplicationIdentity {
    app_id: ApplicationId,
    desktop_file_id: DesktopFileId,
    icon_name: IconName,
}

#[cfg(target_os = "linux")]
impl ApplicationIdentity {
    pub(crate) const fn app_id(self) -> ApplicationId {
        self.app_id
    }

    pub(crate) const fn desktop_file_id(self) -> DesktopFileId {
        self.desktop_file_id
    }

    pub(crate) const fn icon_name(self) -> IconName {
        self.icon_name
    }
}

#[cfg(target_os = "linux")]
pub(crate) const NEOMACS_APPLICATION: ApplicationIdentity = ApplicationIdentity {
    app_id: ApplicationId(env!("NEOMACS_GENERATED_APP_ID")),
    desktop_file_id: DesktopFileId(env!("NEOMACS_GENERATED_DESKTOP_FILE_ID")),
    icon_name: IconName(env!("NEOMACS_GENERATED_ICON_NAME")),
};

/// Session-level graphical window identity derived from GNU's
/// `x-resource-name` (`--name`/`-name`, defaulting to the packaged app ID
/// `"neomacs"`) and `x-resource-class` (defaulting to `"Emacs"`).
///
/// Matches GNU Emacs 31.1 (`src/xterm.c:30687-30719`,
/// `src/pgtkterm.c:7115-7141`, `src/xfns.c:4329-4331, 4550-4552`,
/// `src/frame.c:7396-7418`):
/// - Wayland: `instance` becomes `xdg_toplevel.app_id`.
/// - X11: `WM_CLASS(STRING) = "<instance>", "<class>"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowIdentity {
    pub instance: String,
    pub class: String,
}

impl WindowIdentity {
    pub fn new(instance: impl Into<String>, class: impl Into<String>) -> Self {
        Self {
            instance: instance.into(),
            class: class.into(),
        }
    }
}

impl Default for WindowIdentity {
    fn default() -> Self {
        #[cfg(target_os = "linux")]
        let instance = NEOMACS_APPLICATION.app_id().as_str().to_owned();
        #[cfg(not(target_os = "linux"))]
        let instance = "neomacs".to_owned();
        Self {
            instance,
            class: "Emacs".to_owned(),
        }
    }
}

/// Add the platform's window attributes.
///
/// `ime_on_create` is the IME state the frame starts with. Windows creates the
/// window with it; elsewhere the request is sent after creation
/// (`NativeTextInputPolicy::apply_to_window`).
#[cfg(target_os = "linux")]
pub(crate) fn apply_platform_window_identity(
    attrs: WindowAttributes,
    event_loop: &dyn winit::event_loop::ActiveEventLoop,
    identity: &WindowIdentity,
    override_redirect: bool,
    _ime_on_create: winit::window::ImeEnableRequest,
) -> WindowAttributes {
    use winit::platform::wayland::ActiveEventLoopExtWayland;
    linux_window_identity(attrs, event_loop.is_wayland(), identity, override_redirect)
}

#[cfg(target_os = "linux")]
fn linux_window_identity(
    attrs: WindowAttributes,
    wayland: bool,
    identity: &WindowIdentity,
    override_redirect: bool,
) -> WindowAttributes {
    if wayland {
        // winit-wayland passes `general` to `xdg_toplevel.set_app_id`.
        attrs.with_platform_attributes(Box::new(
            winit::platform::wayland::WindowAttributesWayland::default()
                .with_name(identity.instance.clone(), identity.instance.clone()),
        ))
    } else {
        // winit-x11 writes `WM_CLASS(STRING) = "<instance>", "<general>"`.
        attrs.with_platform_attributes(Box::new(
            winit::platform::x11::WindowAttributesX11::default()
                .with_name(identity.class.clone(), identity.instance.clone())
                .with_override_redirect(override_redirect),
        ))
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn apply_platform_window_identity(
    attrs: WindowAttributes,
    _event_loop: &dyn winit::event_loop::ActiveEventLoop,
    _identity: &WindowIdentity,
    _override_redirect: bool,
    ime_on_create: winit::window::ImeEnableRequest,
) -> WindowAttributes {
    // Lisp's mouse-wheel-scroll-amount owns lines per detent. Request wheel
    // units so a system multiplier is not applied a second time by mwheel.el.
    attrs.with_platform_attributes(Box::new(
        winit::platform::windows::WindowAttributesWindows::default()
            .with_use_system_scroll_speed(false)
            .with_precision_touchpad(true)
            // Created with the IME enabled, the window keeps its default
            // input context instead of attaching it again after creation.
            .with_ime(ime_on_create),
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub(crate) fn apply_platform_window_identity(
    attrs: WindowAttributes,
    _event_loop: &dyn winit::event_loop::ActiveEventLoop,
    _identity: &WindowIdentity,
    _override_redirect: bool,
    _ime_on_create: winit::window::ImeEnableRequest,
) -> WindowAttributes {
    attrs
}

#[cfg(all(test, target_os = "linux"))]
#[path = "tests/window_identity_test.rs"]
mod tests;
