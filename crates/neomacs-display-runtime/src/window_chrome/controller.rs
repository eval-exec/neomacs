use neomacs_display_protocol::{
    Color, ContentInsets, NativeTitlebarStyle, NativeWindowAppearance, OsBackdropBlur,
    WindowChromePolicy,
};
use winit::dpi::PhysicalSize;
use winit::window::{Window, WindowAttributes};

/// Outcome of an OS behind-window blur call.
///
/// Separates transient failures (which should be retried on the next
/// synchronize, e.g. window handle not ready, macOS `windowNumber <= 0`,
/// transient X11/DWM failure) from settled outcomes (applied, compositor-
/// managed Wayland, or permanently unsupported OS builds like Windows 10
/// `E_INVALIDARG`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BackdropBlurOutcome {
    /// Applied or settled; controller may acknowledge this blur state.
    Applied,
    /// Transient failure; controller must retry on the next synchronize.
    Retryable,
}

/// Tracks whether OS behind-window blur has been explicitly programmed on this
/// native window so disabled windows pay zero OS IPC calls across theme/color
/// updates while failed blur calls remain retryable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AppliedBackdropBlur {
    /// OS window is at its default disabled state; no blur call was made.
    #[default]
    UnsetDisabled,
    /// Explicitly applied to the OS window.
    Applied(OsBackdropBlur),
    /// Previously enabled and invalidated by an external native style reset,
    /// or a prior blur attempt returned [`BackdropBlurOutcome::Retryable`].
    RetryPending,
}

impl AppliedBackdropBlur {
    fn sync_action(self, desired: OsBackdropBlur) -> BackdropBlurSync {
        match self {
            Self::UnsetDisabled => {
                if desired.is_enabled() {
                    BackdropBlurSync::Apply(desired)
                } else {
                    BackdropBlurSync::Unchanged(OsBackdropBlur::Disabled)
                }
            }
            Self::Applied(current) => {
                if current == desired {
                    BackdropBlurSync::Unchanged(current)
                } else {
                    BackdropBlurSync::Apply(desired)
                }
            }
            Self::RetryPending => BackdropBlurSync::Apply(desired),
        }
    }

    const fn record_applied(desired: OsBackdropBlur) -> Self {
        if desired.is_enabled() {
            Self::Applied(desired)
        } else {
            Self::UnsetDisabled
        }
    }

    const fn invalidate(self) -> Self {
        match self {
            Self::UnsetDisabled => Self::UnsetDisabled,
            Self::Applied(blur) if !blur.is_enabled() => Self::UnsetDisabled,
            Self::Applied(_) | Self::RetryPending => Self::RetryPending,
        }
    }
}

/// Strongly-typed instruction handed to the platform chrome adapter so OS
/// behind-window blur APIs are invoked only on actual transitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BackdropBlurSync {
    Unchanged(OsBackdropBlur),
    Apply(OsBackdropBlur),
}

impl BackdropBlurSync {
    pub(super) const fn active_blur(self) -> OsBackdropBlur {
        match self {
            Self::Unchanged(blur) | Self::Apply(blur) => blur,
        }
    }
}

/// Desired AppKit `NSWindow` opacity and background fill for a given chrome
/// policy, optional frame background color (linear RGB + alpha), and OS
/// behind-window blur state.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) enum MacosWindowBackground {
    /// Non-opaque clear window (required for behind-window blur or translucent
    /// full-size GPU surfaces so WindowServer does not double-composite).
    TransparentClear,
    /// Opaque window filled with the frame's linear RGB background color (converted
    /// to sRGB when applied to `NSWindow`) so macOS never flashes black or
    /// transparent before the first Metal present, across all chrome policies.
    OpaqueColor(Color),
    /// Non-opaque window tinted with the frame's background color (needed for
    /// translucent `FrameBackground` where AppKit paints the titlebar outside
    /// the GPU content view).
    TranslucentColor(Color),
    /// Preserve the existing native background color, optionally restoring
    /// opacity when behind-window blur is explicitly disabled without a color
    /// override.
    Unchanged { restore_opaque: bool },
}

/// Pure macOS `NSWindow` background policy resolver, unit-tested on all hosts.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn resolve_macos_window_background(
    policy: WindowChromePolicy,
    color: Option<Color>,
    backdrop_blur: BackdropBlurSync,
) -> MacosWindowBackground {
    if backdrop_blur.active_blur().is_enabled() {
        return MacosWindowBackground::TransparentClear;
    }
    match color {
        Some(color) if color.a >= 1.0 => MacosWindowBackground::OpaqueColor(color),
        Some(color)
            if matches!(
                policy,
                WindowChromePolicy::Native(NativeTitlebarStyle::FrameBackground)
            ) =>
        {
            MacosWindowBackground::TranslucentColor(color)
        }
        Some(_) => MacosWindowBackground::TransparentClear,
        None => MacosWindowBackground::Unchanged {
            restore_opaque: matches!(backdrop_blur, BackdropBlurSync::Apply(_)),
        },
    }
}

/// Native state is owned per window, never per renderer or process.
#[derive(Default)]
pub(crate) struct WindowChromeController {
    applied: Option<NativeAppearance>,
    applied_backdrop_blur: AppliedBackdropBlur,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct NativeAppearance {
    pub policy: WindowChromePolicy,
    pub appearance: NativeWindowAppearance,
    pub background: Option<Color>,
    pub backdrop_blur: OsBackdropBlur,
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
        self.applied_backdrop_blur = self.applied_backdrop_blur.invalidate();
    }

    pub fn synchronize(
        &mut self,
        window: &dyn Window,
        decorated: bool,
        transparent_titlebar: Option<bool>,
        appearance: NativeWindowAppearance,
        background: Option<Color>,
        backdrop_blur: OsBackdropBlur,
    ) {
        let desired = NativeAppearance {
            policy: Self::policy(decorated, transparent_titlebar),
            appearance,
            background,
            backdrop_blur,
        };
        if let Err(error) = self.apply_with_blur_sync(desired, |state, blur_sync| {
            super::platform::apply(
                window,
                state.policy,
                state.appearance,
                state.background,
                blur_sync,
            )
        }) {
            tracing::error!(?error, "could not apply native frame chrome");
        }
    }

    /// The effect is the OS adapter seam. Only successful native application
    /// acknowledges a request; failure remains retryable on the next event.
    #[cfg(test)]
    pub(super) fn apply<E>(
        &mut self,
        desired: NativeAppearance,
        native: impl FnOnce(NativeAppearance) -> Result<(), E>,
    ) -> Result<(), E> {
        self.apply_with_blur_sync(desired, |state, _| {
            native(state)?;
            Ok(BackdropBlurOutcome::Applied)
        })
    }

    pub(super) fn apply_with_blur_sync<E>(
        &mut self,
        desired: NativeAppearance,
        native: impl FnOnce(NativeAppearance, BackdropBlurSync) -> Result<BackdropBlurOutcome, E>,
    ) -> Result<(), E> {
        let blur_sync = self
            .applied_backdrop_blur
            .sync_action(desired.backdrop_blur);
        if self.applied != Some(desired) || matches!(blur_sync, BackdropBlurSync::Apply(_)) {
            let outcome = native(desired, blur_sync)?;
            self.applied = Some(desired);
            self.applied_backdrop_blur = match outcome {
                BackdropBlurOutcome::Applied => {
                    AppliedBackdropBlur::record_applied(desired.backdrop_blur)
                }
                BackdropBlurOutcome::Retryable => AppliedBackdropBlur::RetryPending,
            };
        }
        Ok(())
    }

    pub fn insets(
        window: &dyn Window,
        decorated: bool,
        transparent_titlebar: Option<bool>,
    ) -> ContentInsets {
        if super::fullscreen::is_fullscreen(window) {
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
