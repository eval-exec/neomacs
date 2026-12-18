use neomacs_display_protocol::{
    Color, ContentInsets, NativeTitlebarStyle, NativeWindowAppearance, WindowChromePolicy,
};
use winit::dpi::PhysicalSize;
use winit::window::{Window, WindowAttributes};

/// Native state is owned per window, never per renderer or process.
#[derive(Default)]
pub(crate) struct WindowChromeController {
    applied: Option<NativeAppearance>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct NativeAppearance {
    pub policy: WindowChromePolicy,
    pub appearance: NativeWindowAppearance,
    pub background: Option<Color>,
}

impl WindowChromeController {
    pub fn prepare(
        attrs: WindowAttributes,
        decorated: bool,
        transparent_titlebar: Option<bool>,
    ) -> WindowAttributes {
        super::platform::prepare(attrs, Self::policy(decorated, transparent_titlebar))
    }

    pub(super) fn policy(
        decorated: bool,
        transparent_titlebar: Option<bool>,
    ) -> WindowChromePolicy {
        if !decorated {
            return WindowChromePolicy::ClientDecorated;
        }
        WindowChromePolicy::Native(std::cfg_select! {
            target_os = "macos" => {
                match transparent_titlebar {
                    Some(false) => NativeTitlebarStyle::System,
                    None | Some(true) => NativeTitlebarStyle::Overlay,
                }
            }
            _ => {{
                let _ = transparent_titlebar;
                NativeTitlebarStyle::System
            }}
        })
    }

    /// An external native-style operation may invalidate the cached appearance.
    pub fn invalidate(&mut self) {
        self.applied = None;
    }

    pub fn synchronize(
        &mut self,
        window: &dyn Window,
        decorated: bool,
        transparent_titlebar: Option<bool>,
        appearance: NativeWindowAppearance,
        background: Option<Color>,
    ) {
        let desired = NativeAppearance {
            policy: Self::policy(decorated, transparent_titlebar),
            appearance,
            background,
        };
        if let Err(error) = self.apply(desired, |state| {
            super::platform::apply(window, state.policy, state.appearance, state.background)
        }) {
            tracing::error!(?error, "could not apply native frame chrome");
        }
    }

    /// The effect is the OS adapter seam. Only successful native application
    /// acknowledges a request; failure remains retryable on the next event.
    pub(super) fn apply<E>(
        &mut self,
        desired: NativeAppearance,
        native: impl FnOnce(NativeAppearance) -> Result<(), E>,
    ) -> Result<(), E> {
        if self.applied != Some(desired) {
            native(desired)?;
            self.applied = Some(desired);
        }
        Ok(())
    }

    pub fn insets(
        window: &dyn Window,
        decorated: bool,
        transparent_titlebar: Option<bool>,
    ) -> ContentInsets {
        if window.fullscreen().is_some() {
            return ContentInsets::default();
        }
        match Self::policy(decorated, transparent_titlebar) {
            WindowChromePolicy::Native(NativeTitlebarStyle::Overlay) => {
                let insets = window.safe_area();
                ContentInsets::new(insets.left, insets.top, insets.right, insets.bottom)
            }
            _ => ContentInsets::default(),
        }
    }

    /// Native safe areas become available only after window creation. Reserve
    /// them before GPU setup so they do not consume the requested editor area.
    /// A pending native configure remains authoritative when it arrives.
    pub fn request_initial_content_size(
        window: &dyn Window,
        decorated: bool,
        transparent_titlebar: Option<bool>,
        content: PhysicalSize<u32>,
    ) -> PhysicalSize<u32> {
        let insets = Self::insets(window, decorated, transparent_titlebar);
        if insets == ContentInsets::default() {
            return window.surface_size();
        }
        let (width, height) = insets.surface_size(content.width, content.height);
        tracing::info!(
            ?content,
            ?insets,
            width,
            height,
            "reserving initial native content area"
        );
        window
            .request_surface_size(PhysicalSize::new(width, height).into())
            .unwrap_or_else(|| window.surface_size())
    }
}
