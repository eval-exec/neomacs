//! Typed native payloads for image host queries and cache operations (S3b.1 class 4).
//!
//! The types live in [`super::contracts`] so the path-included host-effect
//! compile fixtures can name them; this module is the stable import path.

pub use super::contracts::{
    ImageHostReply, ImageHostRequest, ImageInvalidationRequestPayload, ImageLookupPayload,
    ImageResolveRequestPayload, ImageSyncResolutionPayload,
};
