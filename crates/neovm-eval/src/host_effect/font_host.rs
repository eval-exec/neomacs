//! Typed native payloads for font catalog queries (S3b.1 class 1).
//!
//! The types live in [`super::contracts`] so the path-included host-effect
//! compile fixtures can name them; this module is the stable import path.

pub use super::contracts::{
    FontCoverageRepr, FontDriverKindRepr, FontGlyphMetricsRepr, FontHostReply, FontHostRequest,
    FontOpeningSizeRepr, GraphicalFaceAttributeRepr, OtfSideRepr,
};
