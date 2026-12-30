//! Typed native payloads for platform resource and macOS AppKit calls (S3b.1 class 6).
//!
//! The types live in [`super::contracts`] so the path-included host-effect
//! compile fixtures can name them; this module is the stable import path.

#[cfg(target_os = "macos")]
pub use super::contracts::{
    NsAppleScriptValueRepr, NsAttentionUrgencyRepr, NsDockRequestRepr, NsFilePanelKindRepr,
    NsFilePanelRequestRepr, NsFontChoiceRepr, NsFontRequestRepr, NsHideActionRepr, NsPanelKindRepr,
    NsServiceResultRepr,
};
pub use super::contracts::{PlatformHostReply, PlatformHostRequest};
