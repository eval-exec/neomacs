//! The evaluator side of [`Encoded`](super::contracts::Encoded) host replies
//! (S3b.1 class 1b).
//!
//! Each contract marker names exactly one value type here, so encoding a
//! reply and decoding it on the requesting owner are typed by the request
//! variant that carries the marker; no caller handles raw bytes. The codec
//! is serde (the resolved-font types derive it). A decode failure is the
//! same `(error MESSAGE)` as a host refusal, never nil.

use super::contracts::{
    CharFontMatchPayload, CharFontRequestPayload, CoverageRequestPayload, Encoded,
    EntityMetricsPayload, EntityMetricsRequestPayload, FontListRequestPayload,
    FontSpecMatchPayload, FontSpecRequestPayload, FrameFontMatchPayload, FrameFontRequestPayload,
    GlyphMetricsRequestPayload, GraphicalDisplayIdentityPayload, ImageInvalidationRequestPayload,
    ImageLookupPayload, ImageResolveRequestPayload, ImageSyncResolutionPayload, ListedFontsPayload,
    ModifierPolicyPayload, OpenedEntityPayload, PopupMenuRequestPayload, ResolvedFontPayload,
    ShaderSurfaceCreatePayload, SharedHandle, ShowTooltipRequestPayload, VisualConfigPayload,
};

/// The value type behind a contract marker. `PartialEq` lets the encoder
/// prove the round trip exact before anything crosses.
pub trait EncodedPayload {
    type Value: serde::Serialize + serde::de::DeserializeOwned + PartialEq;
}

impl EncodedPayload for ResolvedFontPayload {
    type Value = neomacs_display_protocol::font::ResolvedFont;
}

impl EncodedPayload for FontSpecRequestPayload {
    type Value = crate::emacs_core::eval::font_host::FontSpecRequestWire;
}

impl EncodedPayload for FontSpecMatchPayload {
    type Value = crate::emacs_core::eval::font_host::FontSpecMatchWire;
}

impl EncodedPayload for EntityMetricsRequestPayload {
    type Value = crate::emacs_core::eval::font_host::EntityMetricsRequestWire;
}

impl EncodedPayload for EntityMetricsPayload {
    type Value = crate::emacs_core::eval::font_host::EntityMetricsWire;
}

impl EncodedPayload for CoverageRequestPayload {
    type Value = crate::emacs_core::eval::font_host::CoverageRequestWire;
}

impl EncodedPayload for GlyphMetricsRequestPayload {
    type Value = crate::emacs_core::eval::font_host::GlyphMetricsRequestWire;
}

impl EncodedPayload for CharFontRequestPayload {
    type Value = crate::emacs_core::eval::font_host::CharFontRequestWire;
}

impl EncodedPayload for CharFontMatchPayload {
    type Value = crate::emacs_core::eval::font_host::CharFontMatchWire;
}

impl EncodedPayload for FrameFontRequestPayload {
    type Value = crate::emacs_core::eval::font_host::FrameFontRequestWire;
}

impl EncodedPayload for FrameFontMatchPayload {
    type Value = crate::emacs_core::eval::font_host::FrameFontMatchWire;
}

impl EncodedPayload for OpenedEntityPayload {
    type Value = crate::emacs_core::eval::font_host::OpenedEntityWire;
}

impl EncodedPayload for FontListRequestPayload {
    type Value = crate::emacs_core::eval::font_host::FontListRequestWire;
}

impl EncodedPayload for ListedFontsPayload {
    type Value = crate::emacs_core::eval::font_host::ListedFontsWire;
}

impl EncodedPayload for ImageResolveRequestPayload {
    type Value = crate::emacs_core::eval::image_host::ImageResolveRequestWire;
}

impl EncodedPayload for ImageSyncResolutionPayload {
    type Value = crate::emacs_core::eval::image_host::ImageSyncResolutionWire;
}

impl EncodedPayload for ImageLookupPayload {
    type Value = crate::emacs_core::eval::protocol::image_catalog::ImageLookup;
}

impl EncodedPayload for ImageInvalidationRequestPayload {
    type Value = crate::emacs_core::eval::image_host::ImageInvalidationRequestWire;
}

impl EncodedPayload for PopupMenuRequestPayload {
    type Value = crate::emacs_core::eval::popup_host::PopupMenuRequestWire;
}

impl EncodedPayload for ShowTooltipRequestPayload {
    type Value = crate::emacs_core::eval::popup_host::ShowTooltipRequestWire;
}

impl EncodedPayload for VisualConfigPayload {
    type Value = neomacs_display_protocol::VisualConfig;
}

impl EncodedPayload for ModifierPolicyPayload {
    type Value = neomacs_display_protocol::ModifierPolicy;
}

impl EncodedPayload for ShaderSurfaceCreatePayload {
    type Value = crate::emacs_core::eval::ShaderSurfaceCreateRequest;
}
/// Encode VALUE on the host side. The encoding is checked by decoding it
/// back: a value JSON cannot carry exactly (a NaN or infinite float, which
/// serde_json writes as `null`) is refused with an error, never rounded or
/// turned into a default. The value types hold no hash maps, so the bytes
/// are a deterministic function of the value (struct fields in declaration
/// order, sequences in order).
pub fn encode<P: EncodedPayload>(value: &P::Value) -> Result<Encoded<P>, String> {
    let bytes = serde_json::to_vec(value)
        .map_err(|error| format!("host reply encoding failed: {error}"))?;
    let exact = serde_json::from_slice::<P::Value>(&bytes).is_ok_and(|back| back == *value);
    if !exact {
        return Err("host reply holds a value the encoding cannot carry exactly".to_owned());
    }
    Ok(Encoded::from_encoded_bytes(bytes))
}

/// Decode ENCODED on the requesting owner.
pub fn decode<P: EncodedPayload>(encoded: &Encoded<P>) -> Result<P::Value, String> {
    serde_json::from_slice(encoded.encoded_bytes())
        .map_err(|error| format!("host reply decoding failed: {error}"))
}

/// The shared `Send + Sync` handle type behind a [`SharedHandle`] marker
/// (S3b.3 3a/3b).
pub trait SharedHandlePayload {
    type Value: std::any::Any + Clone + Eq + Send + Sync + 'static;
}

impl SharedHandlePayload for GraphicalDisplayIdentityPayload {
    type Value = neomacs_display_protocol::GraphicalDisplayIdentity;
}

static_assertions::assert_impl_all!(
    neomacs_display_protocol::GraphicalDisplayIdentity: Send,
    Sync,
    Clone
);
static_assertions::assert_impl_all!(
    SharedHandle<GraphicalDisplayIdentityPayload>: Send,
    Sync,
    Clone
);

/// Wrap a shared handle on the host side, preserving its exact `Arc` identity.
pub fn encode_shared_handle<P: SharedHandlePayload>(value: P::Value) -> SharedHandle<P> {
    SharedHandle::from_typed(value)
}

/// Downcast a [`SharedHandle<P>`] on the requesting owner.
///
/// A downcast failure indicates a host-protocol bug (mismatched marker/type)
/// and returns a typed `Err(String)` rather than panicking in production.
pub fn decode_shared_handle<P: SharedHandlePayload>(
    handle: &SharedHandle<P>,
) -> Result<P::Value, String> {
    handle.downcast_ref::<P::Value>().cloned().ok_or_else(|| {
        format!(
            "host protocol error: shared handle payload mismatch for {}",
            std::any::type_name::<P>()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use neomacs_display_protocol::font::{
        FontFileAsset, FontOutlineAsset, FontReplay, FontSlantKind, ResolvedFont, ResolvedFontId,
        ResolvedFontIdentity,
    };

    fn sample_font() -> ResolvedFont {
        let asset = FontFileAsset::new("/usr/share/fonts/TTF/DejaVuSansMono.ttf", 0)
            .expect("valid font file asset");
        ResolvedFont {
            id: ResolvedFontId(7),
            identity: ResolvedFontIdentity::from_file(
                "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
                0,
                Some("DejaVuSansMono".to_string()),
            ),
            replay: FontReplay::Swash {
                asset: FontOutlineAsset::File(asset),
            },
            family: "DejaVu Sans Mono".to_string(),
            full_name: Some("DejaVu Sans Mono Book".to_string()),
            postscript_name: Some("DejaVuSansMono".to_string()),
            weight: 700,
            slant: FontSlantKind::Normal,
            width: 5,
            pixel_size: 15.5,
            ascent_px: 12.25,
            descent_px: 3.0,
            space_advance_px: 8.0,
            glyph_advance: Default::default(),
            spacing: Some(100),
            raster_policy: neomacs_display_protocol::FaceRasterPolicy::Fontconfig(
                neomacs_display_protocol::FontconfigPatternPolicy {
                    hint_style: neomacs_display_protocol::PatternHintStyle::Medium,
                    antialias: false,
                    autohint: true,
                    lcd_layout: neomacs_display_protocol::PatternLcdLayout::Vertical,
                    lcd_filter: neomacs_display_protocol::PatternLcdFilter::Legacy,
                },
            ),
        }
    }

    /// Lead requirement: a ResolvedFont round-trips through the carrier
    /// equal, and re-encoding the decoded value gives the same bytes.
    #[test]
    fn a_resolved_font_round_trips_byte_equal_through_the_carrier() {
        let font = sample_font();
        let encoded: Encoded<ResolvedFontPayload> = encode(&font).expect("encode");
        let decoded = decode(&encoded).expect("decode");
        assert_eq!(decoded, font);
        let again: Encoded<ResolvedFontPayload> = encode(&decoded).expect("re-encode");
        assert_eq!(again.encoded_bytes(), encoded.encoded_bytes());
    }

    /// Lead check (a): fractional metrics round-trip exactly; a value JSON
    /// cannot carry (NaN, infinity) is refused at encoding, never rounded.
    #[test]
    fn inexact_floats_are_refused_and_fractional_ones_are_exact() {
        let mut font = sample_font();
        font.pixel_size = 13.333_333;
        font.ascent_px = 0.1;
        let encoded: Encoded<ResolvedFontPayload> = encode(&font).expect("fractional");
        assert_eq!(decode(&encoded).expect("decode").pixel_size, 13.333_333);
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut font = sample_font();
            font.descent_px = bad;
            assert!(
                encode::<ResolvedFontPayload>(&font).is_err(),
                "{bad} must be refused"
            );
        }
    }

    /// Lead check (b): encoding is deterministic across fresh encodes of
    /// equal values (no map iteration order in the value types).
    #[test]
    fn equal_values_encode_to_the_same_bytes() {
        let first: Encoded<ResolvedFontPayload> = encode(&sample_font()).expect("first");
        for _ in 0..16 {
            let again: Encoded<ResolvedFontPayload> = encode(&sample_font()).expect("again");
            assert_eq!(again.encoded_bytes(), first.encoded_bytes());
        }
    }

    #[test]
    fn a_damaged_payload_is_an_error_not_a_value() {
        let damaged: Encoded<ResolvedFontPayload> = Encoded::from_encoded_bytes(b"{".to_vec());
        assert!(decode(&damaged).is_err());
    }

    #[test]
    fn shared_handle_preserves_exact_graphical_connection_arc_identity() {
        use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};

        let host_identity =
            GraphicalDisplayIdentity::named(GraphicalBackend::Wayland, "wayland-s3b3")
                .expect("valid display name");
        let handle = encode_shared_handle::<GraphicalDisplayIdentityPayload>(host_identity.clone());
        let handle_again =
            encode_shared_handle::<GraphicalDisplayIdentityPayload>(host_identity.clone());
        // Two separate SharedHandle wrappers around clones of the same
        // GraphicalDisplayIdentity must compare equal (inner-identity PartialEq).
        assert_eq!(handle, handle_again);
        let other_identity =
            GraphicalDisplayIdentity::named(GraphicalBackend::Wayland, "wayland-other")
                .expect("valid display name");
        let other_handle = encode_shared_handle::<GraphicalDisplayIdentityPayload>(other_identity);
        assert_ne!(handle, other_handle);
        let decoded = decode_shared_handle(&handle).expect("decode shared identity");
        assert_eq!(decoded, host_identity);
        // Mutating shared atomic font-height state via the decoded handle must
        // be observed immediately on the host's handle (same Arc<GraphicalConnection>).
        assert!(decoded.observe_opened_font_metrics(10, 4));
        assert_eq!(host_identity.smallest_opened_font_height(), 14);
        assert!(decoded.observe_opened_font_metrics(6, 3));
        assert_eq!(host_identity.smallest_opened_font_height(), 9);
    }

    #[test]
    fn shared_handle_downcast_mismatch_returns_typed_error_without_panicking() {
        let wrong_payload: SharedHandle<GraphicalDisplayIdentityPayload> =
            SharedHandle::from_typed(42_u64);
        let err = decode_shared_handle(&wrong_payload)
            .expect_err("mismatched payload must return typed error, never panic");
        assert!(
            err.contains("host protocol error: shared handle payload mismatch"),
            "unexpected error: {err}"
        );
    }
}
