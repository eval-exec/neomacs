//! Typed native payloads for popup, dialog, and tooltip host calls (S3b.1 class 5).
//!
//! The types live in [`super::contracts`] so the path-included host-effect
//! compile fixtures can name them; this module is the stable import path.

pub use super::contracts::{
    PopupHostReply, PopupHostRequest, PopupMenuRequestPayload, ShowTooltipRequestPayload,
};
