//! Host-side image query and cache-invalidation executor and evaluator
//! dispatch (S3b.1 class 4).
//!
//! `perform_image_host` is the host half on main: plain data in, plain data
//! out, touching only `&mut dyn DisplayHost` (no `Context`, no Lisp, no
//! `Value`). Main's direct path calls `DisplayHost` without encoding; a hosted
//! Green worker routes through [`Context::green_host_image`]; an unhosted
//! owner returns `Ok(None)` so existing batch / non-GUI behavior is unchanged.

use super::Context;
use super::protocol::DisplayHost;
use super::protocol::image_catalog::{
    ImageAnimationInvalidation, ImageInvalidation, ImageLookup, ImageResolveRequest,
    ImageSyncResolution,
};
use crate::host_effect::encoded;
use crate::host_effect::image_host::{
    ImageHostReply, ImageHostRequest, ImageInvalidationRequestPayload, ImageLookupPayload,
    ImageResolveRequestPayload, ImageSyncResolutionPayload,
};
use std::time::Duration;

use neomacs_display_protocol::ImageSizeLimit;
use neovm_value::error::{Flow, signal};
use neovm_value::value::Value;

/// A synchronous resolve's wait bound as carried on the host wire.
///
/// The value is a [`Duration`] end to end; a bare millisecond integer invited
/// callers to invent their own unit. Payloads written before this field decode
/// as the historical one-second bound. Catalog lookup ignores it.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct ImageResolveTimeout(Duration);

impl ImageResolveTimeout {
    #[must_use]
    pub const fn from_duration(timeout: Duration) -> Self {
        Self(timeout)
    }

    #[must_use]
    pub const fn duration(self) -> Duration {
        self.0
    }
}

fn default_image_resolve_timeout() -> ImageResolveTimeout {
    ImageResolveTimeout(Duration::from_secs(1))
}

/// Wire carrier for an image resolve or catalog lookup request plus size limit.
#[doc(hidden)]
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ImageResolveRequestWire {
    pub request: ImageResolveRequest,
    pub limit: ImageSizeLimit,
    /// Wait bound for a synchronous resolve.
    #[serde(default = "default_image_resolve_timeout")]
    pub timeout: ImageResolveTimeout,
}

impl PartialEq for ImageResolveRequestWire {
    fn eq(&self, other: &Self) -> bool {
        self.request == other.request
            && self.request.identity == other.request.identity
            && self.request.file_plan == other.request.file_plan
            && self.request.encoded_base_uri == other.request.encoded_base_uri
            && self.limit == other.limit
            && self.timeout == other.timeout
    }
}

impl Eq for ImageResolveRequestWire {}

/// Wire carrier for a synchronous image resolution plus diagnostics drained
/// atomically from the host catalog right after `resolve_image_sync`.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImageSyncResolutionWire {
    pub resolution: ImageSyncResolution,
    pub diagnostics: Vec<String>,
}

/// Wire carrier for an atomic cache and/or animation invalidation request.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImageInvalidationRequestWire {
    pub invalidation: Option<ImageInvalidation>,
    pub animation: Option<ImageAnimationInvalidation>,
}

/// Result of a host-side image cache invalidation request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageHostInvalidationOutcome {
    pub has_catalog: bool,
    pub changed: bool,
}

/// Execute one image host request on main's [`DisplayHost`].
///
/// Touches only the display host and its image catalog — never a `Context`,
/// Lisp heap, or `Value`.
pub(crate) fn perform_image_host(
    host: &mut dyn DisplayHost,
    request: ImageHostRequest,
) -> ImageHostReply {
    match request {
        ImageHostRequest::ResolveSync(encoded_req) => {
            let wire = match encoded::decode::<ImageResolveRequestPayload>(&encoded_req) {
                Ok(wire) => wire,
                Err(message) => return ImageHostReply::HostError(message),
            };
            let resolution =
                host.resolve_image_sync(&wire.request, wire.limit, wire.timeout.duration());
            let diagnostics = host
                .image_catalog()
                .map(|catalog| catalog.take_pending_diagnostics())
                .unwrap_or_default();
            let reply_wire = ImageSyncResolutionWire {
                resolution,
                diagnostics,
            };
            match encoded::encode::<ImageSyncResolutionPayload>(&reply_wire) {
                Ok(encoded_reply) => ImageHostReply::ResolvedSync(encoded_reply),
                Err(message) => ImageHostReply::HostError(message),
            }
        }
        ImageHostRequest::LookupCatalog(encoded_req) => {
            let wire = match encoded::decode::<ImageResolveRequestPayload>(&encoded_req) {
                Ok(wire) => wire,
                Err(message) => return ImageHostReply::HostError(message),
            };
            let Some(catalog) = host.image_catalog() else {
                return ImageHostReply::CatalogLookup(None);
            };
            let lookup = catalog.lookup(wire.request, wire.limit);
            match encoded::encode::<ImageLookupPayload>(&lookup) {
                Ok(encoded_reply) => ImageHostReply::CatalogLookup(Some(encoded_reply)),
                Err(message) => ImageHostReply::HostError(message),
            }
        }
        ImageHostRequest::HasCachedEntry(encoded_req) => {
            let wire = match encoded::decode::<ImageResolveRequestPayload>(&encoded_req) {
                Ok(wire) => wire,
                Err(message) => return ImageHostReply::HostError(message),
            };
            let cached = host
                .image_catalog()
                .is_some_and(|catalog| catalog.has_cached_entry(&wire.request));
            ImageHostReply::HasCachedEntry(cached)
        }
        ImageHostRequest::InvalidateCache(encoded_req) => {
            let wire = match encoded::decode::<ImageInvalidationRequestPayload>(&encoded_req) {
                Ok(wire) => wire,
                Err(message) => return ImageHostReply::HostError(message),
            };
            let Some(catalog) = host.image_catalog() else {
                return ImageHostReply::Invalidated {
                    has_catalog: false,
                    changed: false,
                };
            };
            let changed = wire
                .invalidation
                .is_some_and(|invalidation| catalog.invalidate(invalidation).changed());
            if let Some(animation) = wire.animation {
                let _ = catalog.invalidate_animation(animation);
            }
            ImageHostReply::Invalidated {
                has_catalog: true,
                changed,
            }
        }
        ImageHostRequest::CacheSizeBytes => {
            let bytes = host
                .image_catalog()
                .map(|catalog| catalog.cached_size_bytes())
                .unwrap_or(0);
            ImageHostReply::CacheSizeBytes(bytes)
        }
    }
}

// Signature and Send+Clone guards required by the S3b.1 host-half contract:
// `perform_image_host` takes only `&mut dyn DisplayHost` and owned request data.
const _: fn(&mut dyn DisplayHost, ImageHostRequest) -> ImageHostReply = perform_image_host;
static_assertions::assert_impl_all!(ImageHostRequest: Send, Clone);
static_assertions::assert_impl_all!(ImageHostReply: Send, Clone);

fn host_error_flow(message: String) -> Flow {
    signal("error", vec![Value::string(message)])
}

impl Context {
    /// Whether this owner has access to a display host for image operations,
    /// either directly on main or via the hosted Green host-service hop.
    #[must_use]
    pub fn has_image_host_access(&self) -> bool {
        self.has_hosted_display_session()
    }

    /// Resolve an image synchronously on the display host, draining any pending
    /// catalog diagnostics atomically with the resolution.
    ///
    /// Returns `Ok(None)` when this owner has no display host access (unhosted).
    pub fn image_host_resolve_sync(
        &mut self,
        request: ImageResolveRequest,
        limit: ImageSizeLimit,
    ) -> Result<Option<(ImageSyncResolution, Vec<String>)>, Flow> {
        self.image_host_resolve_sync_within(&request, limit, Duration::from_secs(1))
    }

    /// [`Self::image_host_resolve_sync`] bounded by `timeout`.
    ///
    /// Redisplay passes short slices so `maybe_quit` can run between them.
    /// `Ok(None)` is an owner with no display host.
    pub fn image_host_resolve_sync_within(
        &mut self,
        request: &ImageResolveRequest,
        limit: ImageSizeLimit,
        timeout: Duration,
    ) -> Result<Option<(ImageSyncResolution, Vec<String>)>, Flow> {
        match self.host_route_tier() {
            super::HostRouteTier::LocalMain => {
                let res = self
                    .with_reclaim_suspended_for_display_host(
                        "image_host::resolve_image_sync",
                        |host| {
                            let resolution = host.resolve_image_sync(request, limit, timeout);
                            let diagnostics = host
                                .image_catalog()
                                .map(|catalog| catalog.take_pending_diagnostics())
                                .unwrap_or_default();
                            (resolution, diagnostics)
                        },
                    )
                    .expect("LocalMain has host");
                return Ok(Some(res));
            }
            super::HostRouteTier::NoHost => return Ok(None),
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {}
        }
        let encoded_req = encoded::encode::<ImageResolveRequestPayload>(&ImageResolveRequestWire {
            // The wire owns the request; only the routed (Green/Parallel)
            // path pays this clone. LocalMain passes the reference through.
            request: request.clone(),
            limit,
            timeout: ImageResolveTimeout::from_duration(timeout),
        })
        .map_err(host_error_flow)?;
        match self.green_host_image(ImageHostRequest::ResolveSync(encoded_req))? {
            ImageHostReply::ResolvedSync(encoded_reply) => {
                let wire = encoded::decode::<ImageSyncResolutionPayload>(&encoded_reply)
                    .map_err(host_error_flow)?;
                Ok(Some((wire.resolution, wire.diagnostics)))
            }
            ImageHostReply::HostError(message) => Err(host_error_flow(message)),
            other => Err(host_error_flow(format!(
                "Display host answered image resolve with unexpected reply: {other:?}"
            ))),
        }
    }

    /// Perform a nonblocking image catalog lookup on the display host.
    ///
    /// Returns `Ok(None)` when this owner is unhosted, `Ok(Some(None))` when
    /// the host has no image catalog, or `Ok(Some(Some(lookup)))` otherwise.
    pub fn image_host_lookup_catalog(
        &mut self,
        request: ImageResolveRequest,
        limit: ImageSizeLimit,
    ) -> Result<Option<Option<ImageLookup>>, Flow> {
        match self.host_route_tier() {
            super::HostRouteTier::LocalMain => {
                let lookup = self
                    .with_local_display_host(|_ctx, host| {
                        host.image_catalog()
                            .map(|catalog| catalog.lookup(request, limit))
                    })
                    .expect("LocalMain has host");
                return Ok(Some(lookup));
            }
            super::HostRouteTier::NoHost => return Ok(None),
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {}
        }
        let encoded_req = encoded::encode::<ImageResolveRequestPayload>(&ImageResolveRequestWire {
            request,
            limit,
            timeout: default_image_resolve_timeout(),
        })
        .map_err(host_error_flow)?;
        match self.green_host_image(ImageHostRequest::LookupCatalog(encoded_req))? {
            ImageHostReply::CatalogLookup(None) => Ok(Some(None)),
            ImageHostReply::CatalogLookup(Some(encoded_reply)) => {
                let lookup = encoded::decode::<ImageLookupPayload>(&encoded_reply)
                    .map_err(host_error_flow)?;
                Ok(Some(Some(lookup)))
            }
            ImageHostReply::HostError(message) => Err(host_error_flow(message)),
            other => Err(host_error_flow(format!(
                "Display host answered image catalog lookup with unexpected reply: {other:?}"
            ))),
        }
    }

    /// Check without side effects whether the display host's image catalog
    /// already holds a non-evicted entry for `request` (GNU
    /// `search_image_cache`).
    pub fn image_host_has_cached_entry(
        &mut self,
        request: &ImageResolveRequest,
    ) -> Result<bool, Flow> {
        match self.host_route_tier() {
            super::HostRouteTier::LocalMain => {
                let cached = self
                    .with_local_display_host(|_ctx, host| {
                        host.image_catalog()
                            .is_some_and(|catalog| catalog.has_cached_entry(request))
                    })
                    .expect("LocalMain has host");
                return Ok(cached);
            }
            super::HostRouteTier::NoHost => return Ok(false),
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {}
        }
        let encoded_req = encoded::encode::<ImageResolveRequestPayload>(&ImageResolveRequestWire {
            request: request.clone(),
            limit: ImageSizeLimit::default(),
            timeout: default_image_resolve_timeout(),
        })
        .map_err(host_error_flow)?;
        match self.green_host_image(ImageHostRequest::HasCachedEntry(encoded_req))? {
            ImageHostReply::HasCachedEntry(cached) => Ok(cached),
            ImageHostReply::HostError(message) => Err(host_error_flow(message)),
            other => Err(host_error_flow(format!(
                "Display host answered image cache probe with unexpected reply: {other:?}"
            ))),
        }
    }

    /// Apply an atomic image-cache and/or animation-cache invalidation on the
    /// display host.
    ///
    /// Returns `Ok(None)` when this owner is unhosted.
    pub fn image_host_invalidate(
        &mut self,
        invalidation: Option<ImageInvalidation>,
        animation: Option<ImageAnimationInvalidation>,
    ) -> Result<Option<ImageHostInvalidationOutcome>, Flow> {
        match self.host_route_tier() {
            super::HostRouteTier::LocalMain => {
                let outcome = self
                    .with_local_display_host(|_ctx, host| {
                        let Some(catalog) = host.image_catalog() else {
                            return ImageHostInvalidationOutcome {
                                has_catalog: false,
                                changed: false,
                            };
                        };
                        let changed =
                            invalidation.is_some_and(|target| catalog.invalidate(target).changed());
                        if let Some(target) = animation {
                            let _ = catalog.invalidate_animation(target);
                        }
                        ImageHostInvalidationOutcome {
                            has_catalog: true,
                            changed,
                        }
                    })
                    .expect("LocalMain has host");
                return Ok(Some(outcome));
            }
            super::HostRouteTier::NoHost => return Ok(None),
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {}
        }
        let encoded_req =
            encoded::encode::<ImageInvalidationRequestPayload>(&ImageInvalidationRequestWire {
                invalidation,
                animation,
            })
            .map_err(host_error_flow)?;
        match self.green_host_image(ImageHostRequest::InvalidateCache(encoded_req))? {
            ImageHostReply::Invalidated {
                has_catalog,
                changed,
            } => Ok(Some(ImageHostInvalidationOutcome {
                has_catalog,
                changed,
            })),
            ImageHostReply::HostError(message) => Err(host_error_flow(message)),
            other => Err(host_error_flow(format!(
                "Display host answered image invalidation with unexpected reply: {other:?}"
            ))),
        }
    }

    /// Read resident image-cache bytes from the display host.
    ///
    /// Returns `Ok(None)` when this owner is unhosted.
    pub fn image_host_cache_size_bytes(&mut self) -> Result<Option<i64>, Flow> {
        match self.host_route_tier() {
            super::HostRouteTier::LocalMain => {
                let bytes = self
                    .local_display_host_ref()
                    .expect("LocalMain has host")
                    .image_catalog()
                    .map(|catalog| catalog.cached_size_bytes())
                    .unwrap_or(0);
                return Ok(Some(bytes));
            }
            super::HostRouteTier::NoHost => return Ok(None),
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {}
        }
        match self.green_host_image(ImageHostRequest::CacheSizeBytes)? {
            ImageHostReply::CacheSizeBytes(bytes) => Ok(Some(bytes)),
            ImageHostReply::HostError(message) => Err(host_error_flow(message)),
            other => Err(host_error_flow(format!(
                "Display host answered image-cache-size with unexpected reply: {other:?}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emacs_core::eval::protocol::image_catalog::{
        ImageDataSource, ImageFileName, ImageResolveSource, PendingImage, ReadyImage,
        ResolvedImageMetadata,
    };
    use neomacs_display_protocol::image::EncodedBytes;
    use neomacs_display_protocol::image_diagnostic::{
        ImageDiagnostic, ImageDiagnosticSubject, ImageFormatName, ImageLoadIdentity,
    };
    use neomacs_display_protocol::{
        AxisSize, FailedImageExtent, ImageAnimationPolicy, ImageColorContext, ImageColorSymbols,
        ImageEmbeddedMetadata, ImageFrameDelay, ImageFrameIndex, ImageId, ImageLayoutExtent,
        ImageLoadAttempt, ImageLoadToken, ImageMaskKind, ImageMaskPolicy, ImageRealization,
        ImageRotation, ImageSizeSpec,
    };
    use neovm_value::image_identity::ImageSpecIdentity;

    fn sample_request() -> ImageResolveRequest {
        let _guard = crate::test_utils::init_test_tracing();
        let spec_val = Value::list(vec![
            Value::symbol("image"),
            Value::keyword("type"),
            Value::symbol("png"),
            Value::keyword("data"),
            Value::string("png-bytes"),
        ]);
        ImageResolveRequest {
            font: neomacs_display_protocol::ImageFontContext::from_face(16.0, "Mono").unwrap(),
            spec: ImageSpecIdentity::from_lisp_spec(&spec_val).expect("valid spec"),
            source: ImageResolveSource::Data(ImageDataSource::Isolated(EncodedBytes::copy_of(
                b"\x89PNG\r\n\x1a\n",
            ))),
            size: ImageSizeSpec::new(AxisSize::Exact(48), AxisSize::AtMost(32)),
            rotation: ImageRotation::Quarter,
            colors: ImageColorContext::from_pixels(0x0011_2233, 0x0044_5566),
            color_symbols: ImageColorSymbols::from_entries(vec![(
                "bg".to_owned(),
                "#ffffff".to_owned(),
            )]),
            platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
            mask: ImageMaskPolicy::Preserve,
            frame: ImageFrameIndex::new(2),
            animation: ImageAnimationPolicy::enabled(Some(30)),
            realization: ImageRealization::new(1.5, 2.0),
            identity: ImageLoadIdentity::new(
                ImageFormatName::Png,
                ImageDiagnosticSubject::Spec("(image :type png)".to_owned()),
            ),
            failed_extent: FailedImageExtent::new(30, 30),
            file_plan: None,
            encoded_base_uri: None,
        }
    }

    #[test]
    fn image_request_cache_identity_includes_opened_font_size_and_family() {
        use neomacs_display_protocol::ImageFontContext;
        let mut request = sample_request();
        request.font = ImageFontContext::from_face(16.0, "Mono").unwrap();
        let mut taller = request.clone();
        taller.font = ImageFontContext::from_face(48.0, "Mono").unwrap();
        let mut other_family = request.clone();
        other_family.font = ImageFontContext::from_face(16.0, "Sans").unwrap();
        let mut entries = std::collections::HashSet::new();
        entries.insert(request.clone());
        entries.insert(request);
        entries.insert(taller);
        entries.insert(other_family);
        assert_eq!(entries.len(), 3);
    }

    #[test]
    fn image_wire_payloads_round_trip_deterministically() {
        let req_wire = ImageResolveRequestWire {
            request: sample_request(),
            limit: ImageSizeLimit::from_axis_pixels(4096),
            timeout: default_image_resolve_timeout(),
        };
        let encoded_req = encoded::encode::<ImageResolveRequestPayload>(&req_wire).expect("encode");
        let decoded_req = encoded::decode::<ImageResolveRequestPayload>(&encoded_req).expect("dec");
        assert_eq!(decoded_req, req_wire);
        let again = encoded::encode::<ImageResolveRequestPayload>(&decoded_req).expect("re-encode");
        assert_eq!(again.encoded_bytes(), encoded_req.encoded_bytes());

        let token = ImageLoadToken::new(ImageId::new(7), ImageLoadAttempt::new(1).unwrap());
        let sync_wire = ImageSyncResolutionWire {
            resolution: ImageSyncResolution::Ready(ReadyImage {
                load: token,
                metadata: ResolvedImageMetadata::layout_is_image_pixels(
                    48,
                    32,
                    0x00aa_bbcc,
                    true,
                    ImageMaskKind::Clipping,
                )
                .with_embedded(ImageEmbeddedMetadata::animation(
                    3,
                    ImageFrameDelay::milliseconds(100, 1).unwrap(),
                )),
            }),
            diagnostics: vec!["Not a PNG image: `x'".to_owned()],
        };
        let enc_sync = encoded::encode::<ImageSyncResolutionPayload>(&sync_wire).expect("encode");
        let dec_sync = encoded::decode::<ImageSyncResolutionPayload>(&enc_sync).expect("decode");
        assert_eq!(dec_sync, sync_wire);

        let failed_lookup = ImageLookup::Failed(
            PendingImage::new(token, ImageLayoutExtent::new(30, 30)).failed_with(
                ImageDiagnostic::InvalidSize,
                FailedImageExtent::new(30, 30),
                ImageEmbeddedMetadata::pages(2),
            ),
        );
        let enc_lookup = encoded::encode::<ImageLookupPayload>(&failed_lookup).expect("encode");
        let dec_lookup = encoded::decode::<ImageLookupPayload>(&enc_lookup).expect("decode");
        assert_eq!(dec_lookup, failed_lookup);

        let inv_wire = ImageInvalidationRequestWire {
            invalidation: Some(ImageInvalidation::Dependency(ImageResolveSource::File(
                ImageFileName::from_utf8("icon.png"),
            ))),
            animation: Some(ImageAnimationInvalidation::All),
        };
        let enc_inv = encoded::encode::<ImageInvalidationRequestPayload>(&inv_wire).expect("enc");
        let dec_inv = encoded::decode::<ImageInvalidationRequestPayload>(&enc_inv).expect("dec");
        assert_eq!(dec_inv, inv_wire);
    }
}
