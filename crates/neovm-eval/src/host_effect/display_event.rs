//! Typed native payloads for host-affine frontend events (S3b.1 class 8).
//!
//! The types live in [`super::contracts`] so the path-included host-effect
//! compile fixtures can name them; this module is the stable import path.

pub use super::contracts::{DisplayEventReply, DisplayEventRequest};
