//! Typed native payloads for webkit xwidget host calls (S3b.1 xwidget follow-up).
//!
//! The types live in [`super::contracts`] so the path-included host-effect
//! compile fixtures can name them; this module is the stable import path.

pub use super::contracts::{
    WebkitHistoryNav, XwidgetFindAction, XwidgetHostReply, XwidgetHostRequest, XwidgetSyntheticKey,
    XwidgetZoomDelta,
};
