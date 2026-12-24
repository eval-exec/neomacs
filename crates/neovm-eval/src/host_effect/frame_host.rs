//! Typed native payloads for GUI frame native-window changes (S3b.1 class 2).
//!
//! The types live in [`super::contracts`] so the path-included host-effect
//! compile fixtures can name them; this module is the stable import path.

pub use super::contracts::{
    FrameAppearanceMode, FrameFocusActivation, FrameFocusTarget, FrameFullscreenMode,
    FrameHostReply, FrameHostRequest, FrameIconRequest, FrameVisibilityMode,
    GraphicalDisplayIdentityPayload, GuiFrameResize, InitialGuiDefaultsReply,
    PrepareInitialGuiFrameReply, SharedHandle, WindowsStandardIcon,
};
