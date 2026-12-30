//! Entering, leaving and observing fullscreen on a top-level window.
//!
//! macOS has two kinds. The native one moves the window to a Space of its own.
//! The other fills the screen inside the current Space, and GNU uses it when
//! `ns-use-native-fullscreen` is nil (`src/nsterm.m:8948-9101`). Winit keeps
//! separate state for each, so every reader must ask through this module.

use winit::monitor::Fullscreen;
use winit::window::Window;

/// How a window that is about to become fullscreen covers the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FullscreenStyle {
    /// The window system's own fullscreen state.
    Native,
    /// Cover the screen without leaving the current Space.
    #[cfg(target_os = "macos")]
    InPlace,
}

impl FullscreenStyle {
    /// Convert the evaluator's captured [`neomacs_display_protocol::NsFullscreenStyle`]
    /// into this platform's executable fullscreen style.
    pub(crate) const fn from_ns_style(style: neomacs_display_protocol::NsFullscreenStyle) -> Self {
        match style {
            neomacs_display_protocol::NsFullscreenStyle::Native => Self::Native,
            #[cfg(target_os = "macos")]
            neomacs_display_protocol::NsFullscreenStyle::InPlace => Self::InPlace,
            #[cfg(not(target_os = "macos"))]
            neomacs_display_protocol::NsFullscreenStyle::InPlace => Self::Native,
        }
    }
}

/// Whether WINDOW is fullscreen in either style.
pub(crate) fn is_fullscreen(window: &dyn Window) -> bool {
    window.fullscreen().is_some() || is_in_place(window)
}

/// Make WINDOW fullscreen. STYLE applies only to a window that is not
/// fullscreen yet: GNU also keeps a fullscreen window in the style it entered.
pub(crate) fn enter(window: &dyn Window, style: FullscreenStyle) {
    if is_fullscreen(window) {
        return;
    }
    match style {
        FullscreenStyle::Native => window.set_fullscreen(Some(Fullscreen::Borderless(None))),
        #[cfg(target_os = "macos")]
        FullscreenStyle::InPlace => {
            set_in_place(window, true);
        }
    }
}

/// Return WINDOW from whichever fullscreen style it is in.
pub(crate) fn leave(window: &dyn Window) {
    if is_in_place(window) {
        set_in_place(window, false);
    } else {
        window.set_fullscreen(None);
    }
}

#[cfg(target_os = "macos")]
fn is_in_place(window: &dyn Window) -> bool {
    use winit::platform::macos::WindowExtMacOS;
    window.simple_fullscreen()
}

#[cfg(target_os = "macos")]
fn set_in_place(window: &dyn Window, fullscreen: bool) {
    use winit::platform::macos::WindowExtMacOS;
    window.set_simple_fullscreen(fullscreen);
}

#[cfg(not(target_os = "macos"))]
fn is_in_place(_window: &dyn Window) -> bool {
    false
}

#[cfg(not(target_os = "macos"))]
fn set_in_place(_window: &dyn Window, _fullscreen: bool) {}
