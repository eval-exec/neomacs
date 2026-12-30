//! Font catalog queries from any owner (S3b.1 class 1a).
//!
//! GNU answers `font-family-list`, `font-get-system-font`,
//! `clear-font-cache` and font size questions on whichever thread calls them
//! (font.c, xsettings.c: no thread test). The font catalog lives in the
//! display host, which main holds:
//!
//! - an owner holding the display host (main) queries it directly;
//! - a Green worker in a hosted session sends a typed [`FontHostRequest`]
//!   over the C4b host-service hop, which main serves even while parked;
//! - an owner with no host and no hosted session has no catalog (unchanged).
//!
//! The host half is a plain function of `&mut dyn DisplayHost` and the
//! request (a signature guard keeps a `Context`, Lisp and `Value` out). A
//! host refusal is the direct body's `(error MESSAGE)`.

use super::Context;
use super::protocol::{
    DisplayHost, FontOpeningSize, NonPositivePixelSize, PositiveFontScalar, SystemFontRole,
};
pub use crate::host_effect::font_host::{
    FontCoverageRepr, FontDriverKindRepr, FontGlyphMetricsRepr, FontHostReply, FontHostRequest,
    FontOpeningSizeRepr, GraphicalFaceAttributeRepr, OtfSideRepr,
};
use neovm_value::display_vocab::FrameId;
use neovm_value::error::{Flow, signal};
use neovm_value::font_driver::FontDriverKind;
use neovm_value::value::Value;
use std::num::NonZeroU32;

impl From<FontDriverKind> for FontDriverKindRepr {
    fn from(kind: FontDriverKind) -> Self {
        match kind {
            FontDriverKind::FtCr => Self::FtCr,
            FontDriverKind::FtCrHb => Self::FtCrHb,
            FontDriverKind::X => Self::X,
            FontDriverKind::MacCt => Self::MacCt,
            FontDriverKind::Harfbuzz => Self::Harfbuzz,
            FontDriverKind::Uniscribe => Self::Uniscribe,
            FontDriverKind::Gdi => Self::Gdi,
        }
    }
}

impl From<FontDriverKindRepr> for FontDriverKind {
    fn from(repr: FontDriverKindRepr) -> Self {
        match repr {
            FontDriverKindRepr::FtCr => Self::FtCr,
            FontDriverKindRepr::FtCrHb => Self::FtCrHb,
            FontDriverKindRepr::X => Self::X,
            FontDriverKindRepr::MacCt => Self::MacCt,
            FontDriverKindRepr::Harfbuzz => Self::Harfbuzz,
            FontDriverKindRepr::Uniscribe => Self::Uniscribe,
            FontDriverKindRepr::Gdi => Self::Gdi,
        }
    }
}

/// The host half: exactly the catalog call the direct body makes.
pub(crate) fn perform_font_host(
    host: &mut dyn DisplayHost,
    request: FontHostRequest,
) -> FontHostReply {
    match request {
        FontHostRequest::SystemFont { monospace } => {
            let role = if monospace {
                SystemFontRole::Monospace
            } else {
                SystemFontRole::Application
            };
            FontHostReply::SystemFont(host.system_font(role).map(|name| name.as_str().to_owned()))
        }
        FontHostRequest::ListFontFamilies { frame, drivers } => {
            let drivers: Vec<FontDriverKind> = drivers.into_iter().map(Into::into).collect();
            match host.list_font_families(FrameId(frame), &drivers) {
                Ok(families) => FontHostReply::Families(
                    families
                        .into_iter()
                        .map(|family| {
                            let name = family.into_lisp_string();
                            (name.as_bytes().to_vec(), name.is_multibyte())
                        })
                        .collect(),
                ),
                Err(message) => FontHostReply::HostError(message),
            }
        }
        FontHostRequest::ClearFontCache => {
            host.clear_font_cache();
            FontHostReply::Done
        }
        FontHostRequest::ResolveForSpec(encoded) => {
            let request = match crate::host_effect::encoded::decode(&encoded) {
                Ok(wire) => FontSpecRequestWire::into_request(wire),
                Err(message) => return FontHostReply::HostError(message),
            };
            let Some(request) = request else {
                return FontHostReply::HostError("invalid font-spec request".to_owned());
            };
            match host.resolve_font_for_spec(request) {
                Ok(Some(matched)) => {
                    match crate::host_effect::encoded::encode(&FontSpecMatchWire::from_match(
                        &matched,
                    )) {
                        Ok(encoded) => FontHostReply::SpecMatch(Some(encoded)),
                        Err(message) => FontHostReply::HostError(message),
                    }
                }
                Ok(None) => FontHostReply::SpecMatch(None),
                Err(message) => FontHostReply::HostError(message),
            }
        }
        FontHostRequest::EntityMetrics(encoded) => {
            let request = match crate::host_effect::encoded::decode(&encoded) {
                Ok(wire) => EntityMetricsRequestWire::into_request(wire),
                Err(message) => return FontHostReply::HostError(message),
            };
            let Some(request) = request else {
                return FontHostReply::HostError("invalid font-info request".to_owned());
            };
            match host.probe_font_entity_metrics(request) {
                Ok(Some(metrics)) => {
                    match crate::host_effect::encoded::encode(&EntityMetricsWire::from_metrics(
                        &metrics,
                    )) {
                        Ok(encoded) => FontHostReply::EntityMetrics(Some(encoded)),
                        Err(message) => FontHostReply::HostError(message),
                    }
                }
                Ok(None) => FontHostReply::EntityMetrics(None),
                Err(message) => FontHostReply::HostError(message),
            }
        }
        FontHostRequest::OtfCapability { file, index } => {
            match host.font_otf_capability(&file, index) {
                Ok(capability) => FontHostReply::Otf(
                    capability.map(|capability| (capability.gsub.clone(), capability.gpos.clone())),
                ),
                Err(message) => FontHostReply::HostError(message),
            }
        }
        FontHostRequest::Coverage(encoded) => {
            let request = match crate::host_effect::encoded::decode(&encoded) {
                Ok(wire) => wire.into_request(),
                Err(message) => return FontHostReply::HostError(message),
            };
            let Some(request) = request else {
                return FontHostReply::HostError("invalid coverage request".to_owned());
            };
            match host.font_character_coverage(request) {
                Ok(super::protocol::FontCoverage::Present) => {
                    FontHostReply::Coverage(FontCoverageRepr::Present)
                }
                Ok(super::protocol::FontCoverage::Absent) => {
                    FontHostReply::Coverage(FontCoverageRepr::Absent)
                }
                Ok(super::protocol::FontCoverage::NeedsOpening) => {
                    FontHostReply::Coverage(FontCoverageRepr::NeedsOpening)
                }
                Err(message) => FontHostReply::HostError(message),
            }
        }
        FontHostRequest::GlyphMetrics(encoded) => {
            let wire = match crate::host_effect::encoded::decode(&encoded) {
                Ok(wire) => wire,
                Err(message) => return FontHostReply::HostError(message),
            };
            let Some(request) = wire.into_request() else {
                return FontHostReply::HostError("invalid glyph metrics request".to_owned());
            };
            match host.font_glyph_metrics(request) {
                Ok(metrics) => FontHostReply::GlyphMetrics(metrics),
                Err(message) => FontHostReply::HostError(message),
            }
        }
        FontHostRequest::ResolveForChar(encoded) => {
            let wire = match crate::host_effect::encoded::decode(&encoded) {
                Ok(wire) => wire,
                Err(message) => return FontHostReply::HostError(message),
            };
            let Some((policy, query)) = wire.into_parts() else {
                return FontHostReply::HostError("invalid character font request".to_owned());
            };
            // GNU reads the symbol-font policy on every character lookup
            // (fontset.c face_for_char); publish the caller's view first.
            host.synchronize_symbol_font_policy_ranges(policy);
            match host.resolve_font_for_char_query(query) {
                Ok(Some(matched)) => {
                    match crate::host_effect::encoded::encode(&CharFontMatchWire::from_match(
                        &matched,
                    )) {
                        Ok(encoded) => FontHostReply::CharMatch(Some(encoded)),
                        Err(message) => FontHostReply::HostError(message),
                    }
                }
                Ok(None) => FontHostReply::CharMatch(None),
                Err(message) => FontHostReply::HostError(message),
            }
        }
        FontHostRequest::ResolveFrameFont(encoded) => {
            let query = match crate::host_effect::encoded::decode(&encoded) {
                Ok(wire) => wire.into_query(),
                Err(message) => return FontHostReply::HostError(message),
            };
            let Some(query) = query else {
                return FontHostReply::HostError("invalid frame font request".to_owned());
            };
            match host.resolve_frame_font_query(query) {
                Ok(Some(resolved)) => match crate::host_effect::encoded::encode(
                    &FrameFontMatchWire::from_resolved(&resolved),
                ) {
                    Ok(encoded) => FontHostReply::FrameFont(Some(encoded)),
                    Err(message) => FontHostReply::HostError(message),
                },
                Ok(None) => FontHostReply::FrameFont(None),
                Err(message) => FontHostReply::HostError(message),
            }
        }
        FontHostRequest::SupportsFaceAttributes(attributes) => {
            let mut supported = true;
            for attribute in attributes {
                let Some(attribute) = graphical_face_attribute_from_repr(attribute) else {
                    return FontHostReply::HostError("invalid face attribute".to_owned());
                };
                supported &= host.supports_graphical_face_attribute(attribute);
            }
            FontHostReply::Supported(supported)
        }
        FontHostRequest::ListFonts(encoded) => {
            let request = match crate::host_effect::encoded::decode(&encoded) {
                Ok(wire) => wire.into_parts(),
                Err(message) => return FontHostReply::HostError(message),
            };
            let Some((query, prefer)) = request else {
                return FontHostReply::HostError("invalid font listing request".to_owned());
            };
            // No maximum and no filter: GNU filters ignored fonts and then
            // truncates to NUM after sorting, and the filter is Lisp, so the
            // requesting thread does both on the full sorted list.
            match host.list_fonts_for_spec(query, prefer, None, None) {
                Ok(listed) => match crate::host_effect::encoded::encode(&ListedFontsWire(
                    listed.iter().map(ListedFontWire::from_listed).collect(),
                )) {
                    Ok(encoded) => FontHostReply::Listed(encoded),
                    Err(message) => FontHostReply::HostError(message),
                },
                Err(super::FontListError::Backend(message)) => FontHostReply::HostError(message),
                Err(super::FontListError::Filter(_)) => {
                    FontHostReply::HostError("font listing filter without a filter".to_owned())
                }
            }
        }
        FontHostRequest::PointPixels { points_bits } => {
            match host.font_open_point_pixels(f64::from_bits(points_bits)) {
                Ok(pixels) => FontHostReply::PointPixels(pixels),
                Err(message) => FontHostReply::HostError(message),
            }
        }
        FontHostRequest::OpenEntity {
            frame,
            handle,
            size,
            reported_size,
        } => {
            let Some(size) = opening_size_from_repr(size) else {
                return FontHostReply::HostError("invalid font opening size".to_owned());
            };
            let request = super::FontOpenEntityRequest {
                frame_id: FrameId(frame),
                handle: handle.and_then(neovm_value::display_vocab::FontEntityHandle::new),
                size,
                reported_size,
            };
            match host.open_font_entity(request) {
                Ok(Some(opened)) => match crate::host_effect::encoded::encode(
                    &OpenedEntityWire::from_opened(&opened),
                ) {
                    Ok(encoded) => FontHostReply::OpenedEntity(Some(encoded)),
                    Err(message) => FontHostReply::HostError(message),
                },
                Ok(None) => FontHostReply::OpenedEntity(None),
                Err(message) => FontHostReply::HostError(message),
            }
        }
        FontHostRequest::OpeningPixelSize(size) => match opening_size_from_repr(size) {
            Some(size) => match host.font_opening_pixel_size(size) {
                Ok(pixels) => FontHostReply::PixelSize(pixels),
                Err(message) => FontHostReply::HostError(message),
            },
            None => FontHostReply::HostError("invalid font opening size".to_owned()),
        },
    }
}

/// Signature guard (S3b.1 note b): the host half names only the host and the
/// plain request; a `Context`, Lisp callback or `Value` fails to compile.
const _: fn(&mut dyn DisplayHost, FontHostRequest) -> FontHostReply = perform_font_host;

static_assertions::assert_impl_all!(FontHostRequest: Send, Clone);
static_assertions::assert_impl_all!(FontHostReply: Send, Clone);

/// `GraphicalFaceAttribute` as plain data for the font hop.
pub fn graphical_face_attribute_repr(
    attribute: super::GraphicalFaceAttribute,
) -> GraphicalFaceAttributeRepr {
    use super::GraphicalFaceAttribute as A;
    match attribute {
        A::Foreground => GraphicalFaceAttributeRepr::Foreground,
        A::Background => GraphicalFaceAttributeRepr::Background,
        A::DistantForeground => GraphicalFaceAttributeRepr::DistantForeground,
        A::Stipple => GraphicalFaceAttributeRepr::Stipple,
        A::Underline(style) => GraphicalFaceAttributeRepr::Underline(style.gnu_code()),
        A::Overline => GraphicalFaceAttributeRepr::Overline,
        A::StrikeThrough => GraphicalFaceAttributeRepr::StrikeThrough,
        A::Box => GraphicalFaceAttributeRepr::Box,
        A::InverseVideo => GraphicalFaceAttributeRepr::InverseVideo,
        A::Extend => GraphicalFaceAttributeRepr::Extend,
    }
}

fn graphical_face_attribute_from_repr(
    attribute: GraphicalFaceAttributeRepr,
) -> Option<super::GraphicalFaceAttribute> {
    use super::GraphicalFaceAttribute as A;
    Some(match attribute {
        GraphicalFaceAttributeRepr::Foreground => A::Foreground,
        GraphicalFaceAttributeRepr::Background => A::Background,
        GraphicalFaceAttributeRepr::DistantForeground => A::DistantForeground,
        GraphicalFaceAttributeRepr::Stipple => A::Stipple,
        GraphicalFaceAttributeRepr::Underline(code) => A::Underline(
            neomacs_display_protocol::UnderlineStyle::from_gnu_code(code)?,
        ),
        GraphicalFaceAttributeRepr::Overline => A::Overline,
        GraphicalFaceAttributeRepr::StrikeThrough => A::StrikeThrough,
        GraphicalFaceAttributeRepr::Box => A::Box,
        GraphicalFaceAttributeRepr::InverseVideo => A::InverseVideo,
        GraphicalFaceAttributeRepr::Extend => A::Extend,
    })
}

pub fn opening_size_repr(size: FontOpeningSize) -> FontOpeningSizeRepr {
    match size {
        FontOpeningSize::DriverChosen(size) => FontOpeningSizeRepr::DriverChosen(size.get()),
        FontOpeningSize::Pixels(pixels) => FontOpeningSizeRepr::Pixels(pixels.get()),
        FontOpeningSize::NamedDefault { frame_fontsize } => FontOpeningSizeRepr::NamedDefault {
            frame_fontsize_bits: frame_fontsize.map(|size| size.get().to_bits()),
        },
        FontOpeningSize::Points { size, dpi } => FontOpeningSizeRepr::Points {
            size_bits: size.get().to_bits(),
            dpi: dpi.map(NonZeroU32::get),
        },
    }
}

fn opening_size_from_repr(size: FontOpeningSizeRepr) -> Option<FontOpeningSize> {
    Some(match size {
        FontOpeningSizeRepr::DriverChosen(pixels) => {
            FontOpeningSize::DriverChosen(NonPositivePixelSize::new(i64::from(pixels))?)
        }
        FontOpeningSizeRepr::Pixels(pixels) => FontOpeningSize::Pixels(NonZeroU32::new(pixels)?),
        FontOpeningSizeRepr::NamedDefault {
            frame_fontsize_bits,
        } => FontOpeningSize::NamedDefault {
            frame_fontsize: match frame_fontsize_bits {
                Some(bits) => Some(PositiveFontScalar::new(f64::from_bits(bits))?),
                None => None,
            },
        },
        FontOpeningSizeRepr::Points { size_bits, dpi } => FontOpeningSize::Points {
            size: PositiveFontScalar::new(f64::from_bits(size_bits))?,
            dpi: match dpi {
                Some(dpi) => Some(NonZeroU32::new(dpi)?),
                None => None,
            },
        },
    })
}

/// Where a font catalog query ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontHostOutcome {
    /// The catalog answered (directly or over the hop).
    Ran(FontHostReply),
    /// No display host and no hosted session: no catalog.
    NoHost,
}

impl Context {
    /// The catalog's raw reply, a host refusal included (`None`: no host and
    /// no hosted session). Only a hop terminal that is not a reply (quit,
    /// thread signal, closing session) is a Flow. For callers whose direct
    /// body maps a host refusal to a fallback value rather than an error.
    pub fn font_host_reply(
        &mut self,
        request: FontHostRequest,
    ) -> Result<Option<FontHostReply>, Flow> {
        match self.host_route_tier() {
            super::HostRouteTier::LocalMain => {
                let reply = self
                    .with_local_display_host(|_ctx, host| perform_font_host(host, request))
                    .expect("LocalMain has host");
                Ok(Some(reply))
            }
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {
                self.green_host_font(request).map(Some)
            }
            super::HostRouteTier::NoHost => Ok(None),
        }
    }

    /// Run one font catalog query where the display host is. A host
    /// refusal is `(error MESSAGE)`, as the direct bodies signal it.
    pub fn font_host(&mut self, request: FontHostRequest) -> Result<FontHostOutcome, Flow> {
        let Some(reply) = self.font_host_reply(request)? else {
            return Ok(FontHostOutcome::NoHost);
        };
        match reply {
            FontHostReply::HostError(message) => Err(signal("error", vec![Value::string(message)])),
            reply => Ok(FontHostOutcome::Ran(reply)),
        }
    }
}

/// A `LispString` as Emacs bytes plus multibyteness, for the encoded wire.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WireText {
    bytes: Vec<u8>,
    multibyte: bool,
}

impl WireText {
    fn from_lisp(text: &neovm_value::heap_types::LispString) -> Self {
        Self {
            bytes: text.as_bytes().to_vec(),
            multibyte: text.is_multibyte(),
        }
    }

    fn into_lisp(self) -> neovm_value::heap_types::LispString {
        if self.multibyte {
            neovm_value::heap_types::LispString::from_emacs_bytes(self.bytes)
        } else {
            neovm_value::heap_types::LispString::from_unibyte(self.bytes)
        }
    }
}

fn wire_text(text: &Option<neovm_value::heap_types::LispString>) -> Option<WireText> {
    text.as_ref().map(WireText::from_lisp)
}

/// `FontSpecResolveRequest` on the encoded wire (class 1b). Weights travel
/// as their dump codes, slants and widths as GNU numerics.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FontSpecRequestWire {
    selection: u8,
    frame: u64,
    driver: Option<neovm_value::intern::SymId>,
    foundry: Option<WireText>,
    family: Option<WireText>,
    registry: Option<WireText>,
    file: Option<WireText>,
    postscript_name: Option<WireText>,
    lang: Option<WireText>,
    weight: Option<u16>,
    slant: Option<u16>,
    width: Option<u16>,
    otf: Option<super::data::fontset_state::StoredOtfSpec>,
    script: Option<super::data::fontset_state::StoredFontScript>,
}

impl FontSpecRequestWire {
    pub fn from_request(request: &super::FontSpecResolveRequest) -> Self {
        Self {
            selection: match request.selection {
                super::FontSpecSelection::Enumerate => 0,
                super::FontSpecSelection::DriverMatch => 1,
                super::FontSpecSelection::OpenBySpec => 2,
            },
            frame: request.frame_id.0,
            driver: request.driver,
            foundry: wire_text(&request.foundry),
            family: wire_text(&request.family),
            registry: wire_text(&request.registry),
            file: wire_text(&request.file),
            postscript_name: wire_text(&request.postscript_name),
            lang: wire_text(&request.lang),
            weight: request.weight.map(|weight| weight.dump_code()),
            slant: request.slant.map(|slant| slant.gnu_numeric()),
            width: request.width.map(|width| width.gnu_numeric()),
            otf: request.otf.clone(),
            script: request.script.clone(),
        }
    }

    fn into_request(self) -> Option<super::FontSpecResolveRequest> {
        Some(super::FontSpecResolveRequest {
            selection: match self.selection {
                0 => super::FontSpecSelection::Enumerate,
                1 => super::FontSpecSelection::DriverMatch,
                2 => super::FontSpecSelection::OpenBySpec,
                _ => return None,
            },
            frame_id: FrameId(self.frame),
            driver: self.driver,
            foundry: self.foundry.map(WireText::into_lisp),
            family: self.family.map(WireText::into_lisp),
            registry: self.registry.map(WireText::into_lisp),
            file: self.file.map(WireText::into_lisp),
            postscript_name: self.postscript_name.map(WireText::into_lisp),
            lang: self.lang.map(WireText::into_lisp),
            weight: self
                .weight
                .map(neovm_value::display_vocab::FontWeight::from_dump_code),
            slant: match self.slant {
                Some(code) => Some(neovm_value::display_vocab::FontSlant::from_gnu_numeric(
                    code,
                )?),
                None => None,
            },
            width: match self.width {
                Some(code) => Some(neovm_value::display_vocab::FontWidth::from_gnu_numeric(
                    code,
                )?),
                None => None,
            },
            otf: self.otf,
            script: self.script,
        })
    }
}

/// `ResolvedFontSpecMatch` on the encoded wire (class 1b).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FontSpecMatchWire {
    coverage_handle: Option<u32>,
    driver: Option<neovm_value::intern::SymId>,
    family: WireText,
    foundry: Option<WireText>,
    registry: Option<WireText>,
    file: Option<WireText>,
    weight: Option<u16>,
    slant: Option<u16>,
    width: Option<u16>,
    spacing: Option<i32>,
    postscript_name: Option<WireText>,
    size: Option<EntityPixelSizeWire>,
}

/// `EntityPixelSize` on the encoded wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum EntityPixelSizeWire {
    Scalable,
    Fixed(u32),
}

impl EntityPixelSizeWire {
    fn from_size(size: super::EntityPixelSize) -> Self {
        match size {
            super::EntityPixelSize::Scalable => Self::Scalable,
            super::EntityPixelSize::Fixed(pixels) => Self::Fixed(pixels.get()),
        }
    }

    fn into_size(self) -> Option<super::EntityPixelSize> {
        Some(match self {
            Self::Scalable => super::EntityPixelSize::Scalable,
            Self::Fixed(pixels) => super::EntityPixelSize::Fixed(NonZeroU32::new(pixels)?),
        })
    }
}

impl FontSpecMatchWire {
    fn from_match(matched: &super::ResolvedFontSpecMatch) -> Self {
        Self {
            coverage_handle: matched.coverage_handle.map(|handle| handle.get()),
            driver: matched.driver,
            family: WireText::from_lisp(&matched.family),
            foundry: wire_text(&matched.foundry),
            registry: wire_text(&matched.registry),
            file: wire_text(&matched.file),
            weight: matched.weight.map(|weight| weight.dump_code()),
            slant: matched.slant.map(|slant| slant.gnu_numeric()),
            width: matched.width.map(|width| width.gnu_numeric()),
            spacing: matched.spacing,
            postscript_name: wire_text(&matched.postscript_name),
            size: matched.size.map(EntityPixelSizeWire::from_size),
        }
    }

    /// The match on the requesting owner; `None` for a damaged payload.
    pub fn into_match(self) -> Option<super::ResolvedFontSpecMatch> {
        Some(super::ResolvedFontSpecMatch {
            coverage_handle: match self.coverage_handle {
                Some(raw) => Some(neovm_value::display_vocab::FontEntityHandle::new(raw)?),
                None => None,
            },
            driver: self.driver,
            family: self.family.into_lisp(),
            foundry: self.foundry.map(WireText::into_lisp),
            registry: self.registry.map(WireText::into_lisp),
            file: self.file.map(WireText::into_lisp),
            weight: self
                .weight
                .map(neovm_value::display_vocab::FontWeight::from_dump_code),
            slant: match self.slant {
                Some(code) => Some(neovm_value::display_vocab::FontSlant::from_gnu_numeric(
                    code,
                )?),
                None => None,
            },
            width: match self.width {
                Some(code) => Some(neovm_value::display_vocab::FontWidth::from_gnu_numeric(
                    code,
                )?),
                None => None,
            },
            spacing: self.spacing,
            postscript_name: self.postscript_name.map(WireText::into_lisp),
            size: match self.size {
                Some(size) => Some(size.into_size()?),
                None => None,
            },
        })
    }
}

/// `FontOpeningSize` on the encoded wire (scalars as `f64::to_bits`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum OpeningSizeWire {
    DriverChosen(i32),
    Pixels(u32),
    NamedDefault { frame_fontsize_bits: Option<u64> },
    Points { size_bits: u64, dpi: Option<u32> },
}

impl OpeningSizeWire {
    fn from_size(size: FontOpeningSize) -> Self {
        match opening_size_repr(size) {
            FontOpeningSizeRepr::DriverChosen(pixels) => Self::DriverChosen(pixels),
            FontOpeningSizeRepr::Pixels(pixels) => Self::Pixels(pixels),
            FontOpeningSizeRepr::NamedDefault {
                frame_fontsize_bits,
            } => Self::NamedDefault {
                frame_fontsize_bits,
            },
            FontOpeningSizeRepr::Points { size_bits, dpi } => Self::Points { size_bits, dpi },
        }
    }

    fn into_size(self) -> Option<FontOpeningSize> {
        opening_size_from_repr(match self {
            Self::DriverChosen(pixels) => FontOpeningSizeRepr::DriverChosen(pixels),
            Self::Pixels(pixels) => FontOpeningSizeRepr::Pixels(pixels),
            Self::NamedDefault {
                frame_fontsize_bits,
            } => FontOpeningSizeRepr::NamedDefault {
                frame_fontsize_bits,
            },
            Self::Points { size_bits, dpi } => FontOpeningSizeRepr::Points { size_bits, dpi },
        })
    }
}

fn weight_code(weight: Option<neovm_value::display_vocab::FontWeight>) -> Option<u16> {
    weight.map(|weight| weight.dump_code())
}

fn weight_from(code: Option<u16>) -> Option<neovm_value::display_vocab::FontWeight> {
    code.map(neovm_value::display_vocab::FontWeight::from_dump_code)
}

/// A present slant/width code that no longer names a value fails the decode.
fn code_from<T>(code: Option<u16>, from: impl Fn(u16) -> Option<T>) -> Option<Option<T>> {
    match code {
        Some(code) => from(code).map(Some),
        None => Some(None),
    }
}

/// `FontEntityMetricsRequest` (`font-info`) on the encoded wire.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EntityMetricsRequestWire {
    frame: u64,
    handle: Option<u32>,
    family: Option<WireText>,
    registry: Option<WireText>,
    file: Option<WireText>,
    postscript_name: Option<WireText>,
    weight: Option<u16>,
    slant: Option<u16>,
    width: Option<u16>,
    size: OpeningSizeWire,
}

impl EntityMetricsRequestWire {
    pub fn from_request(request: &super::FontEntityMetricsRequest) -> Self {
        Self {
            frame: request.frame_id.0,
            handle: request.handle.map(|handle| handle.get()),
            family: wire_text(&request.family),
            registry: wire_text(&request.registry),
            file: wire_text(&request.file),
            postscript_name: wire_text(&request.postscript_name),
            weight: weight_code(request.weight),
            slant: request.slant.map(|slant| slant.gnu_numeric()),
            width: request.width.map(|width| width.gnu_numeric()),
            size: OpeningSizeWire::from_size(request.size),
        }
    }

    fn into_request(self) -> Option<super::FontEntityMetricsRequest> {
        Some(super::FontEntityMetricsRequest {
            frame_id: FrameId(self.frame),
            handle: match self.handle {
                Some(raw) => Some(neovm_value::display_vocab::FontEntityHandle::new(raw)?),
                None => None,
            },
            family: self.family.map(WireText::into_lisp),
            registry: self.registry.map(WireText::into_lisp),
            file: self.file.map(WireText::into_lisp),
            postscript_name: self.postscript_name.map(WireText::into_lisp),
            weight: weight_from(self.weight),
            slant: code_from(
                self.slant,
                neovm_value::display_vocab::FontSlant::from_gnu_numeric,
            )?,
            width: code_from(
                self.width,
                neovm_value::display_vocab::FontWidth::from_gnu_numeric,
            )?,
            size: self.size.into_size()?,
        })
    }
}

/// `ResolvedFontEntityMetrics` on the encoded wire.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EntityMetricsWire {
    driver_pixel_size: DriverPixelSizeWire,
    pixel_size: u32,
    height: i32,
    ascent: i32,
    descent: i32,
    max_width: i32,
    space_width: i32,
    average_width: i32,
    file: Option<WireText>,
    capability: Option<(OtfSideRepr, OtfSideRepr)>,
}

impl EntityMetricsWire {
    fn from_metrics(metrics: &super::ResolvedFontEntityMetrics) -> Self {
        let probe = &metrics.metrics;
        Self {
            driver_pixel_size: DriverPixelSizeWire::from_size(metrics.driver_pixel_size),
            pixel_size: probe.pixel_size,
            height: probe.height,
            ascent: probe.ascent,
            descent: probe.descent,
            max_width: probe.max_width,
            space_width: probe.space_width,
            average_width: probe.average_width,
            file: wire_text(&metrics.file),
            capability: metrics
                .capability
                .as_ref()
                .map(|capability| (capability.gsub.clone(), capability.gpos.clone())),
        }
    }

    /// The metrics on the requesting owner; `None` for a damaged payload.
    pub fn into_metrics(self) -> Option<super::ResolvedFontEntityMetrics> {
        Some(super::ResolvedFontEntityMetrics {
            metrics: super::FontPxProbeResult {
                pixel_size: self.pixel_size,
                height: self.height,
                ascent: self.ascent,
                descent: self.descent,
                max_width: self.max_width,
                space_width: self.space_width,
                average_width: self.average_width,
            },
            file: self.file.map(WireText::into_lisp),
            capability: self
                .capability
                .map(|(gsub, gpos)| std::sync::Arc::new(super::FontOtfCapability { gsub, gpos })),
            driver_pixel_size: self.driver_pixel_size.into_size()?,
        })
    }
}

/// `DriverPixelSize` on the encoded wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum DriverPixelSizeWire {
    Opened(u32),
    AsRequested(i32),
}

impl DriverPixelSizeWire {
    fn from_size(size: super::DriverPixelSize) -> Self {
        match size {
            super::DriverPixelSize::Opened(pixels) => Self::Opened(pixels.get()),
            super::DriverPixelSize::AsRequested(requested) => Self::AsRequested(requested.get()),
        }
    }

    fn into_size(self) -> Option<super::DriverPixelSize> {
        Some(match self {
            Self::Opened(pixels) => super::DriverPixelSize::Opened(NonZeroU32::new(pixels)?),
            Self::AsRequested(requested) => super::DriverPixelSize::AsRequested(
                NonPositivePixelSize::new(i64::from(requested))?,
            ),
        })
    }
}

/// `FontCoverageRequest` on the encoded wire.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CoverageRequestWire {
    frame: u64,
    entity: Option<u32>,
    opened: Option<neomacs_display_protocol::font::ResolvedFontIdentity>,
    character: u32,
}

impl CoverageRequestWire {
    pub fn from_request(request: &super::protocol::FontCoverageRequest) -> Self {
        let (entity, opened) = match &request.target {
            super::protocol::FontCoverageTarget::Entity(handle) => (Some(handle.get()), None),
            super::protocol::FontCoverageTarget::Opened(identity) => (None, Some(identity.clone())),
        };
        Self {
            frame: request.frame_id.0,
            entity,
            opened,
            character: request.character.code(),
        }
    }

    fn into_request(self) -> Option<super::protocol::FontCoverageRequest> {
        let target = match (self.entity, self.opened) {
            (Some(raw), None) => super::protocol::FontCoverageTarget::Entity(
                neovm_value::display_vocab::FontEntityHandle::new(raw)?,
            ),
            (None, Some(identity)) => super::protocol::FontCoverageTarget::Opened(identity),
            _ => return None,
        };
        Some(super::protocol::FontCoverageRequest {
            frame_id: FrameId(self.frame),
            target,
            character: neovm_value::emacs_char::EmacsChar::from_code(self.character)?,
        })
    }
}

/// The exact opened realization and one batch of Emacs character codes.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GlyphMetricsRequestWire {
    identity: neomacs_display_protocol::font::ResolvedFontIdentity,
    pixel_size: u32,
    characters: Vec<u32>,
}

impl GlyphMetricsRequestWire {
    pub fn from_request(request: &super::protocol::FontGlyphMetricsRequest) -> Self {
        Self {
            identity: request.identity.clone(),
            pixel_size: request.pixel_size.get(),
            characters: request.characters.iter().map(|ch| ch.code()).collect(),
        }
    }

    fn into_request(self) -> Option<super::protocol::FontGlyphMetricsRequest> {
        Some(super::protocol::FontGlyphMetricsRequest {
            identity: self.identity,
            pixel_size: NonZeroU32::new(self.pixel_size)?,
            characters: self
                .characters
                .into_iter()
                .map(neovm_value::emacs_char::EmacsChar::from_code)
                .collect::<Option<Vec<_>>>()?,
        })
    }
}

/// `FaceHeight` on the encoded wire (relative scale as `f64::to_bits`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FaceHeightWire {
    Absolute(i32),
    Relative(u64),
}

/// A character font request (`CharFontQuery` plus the symbol-font policy
/// inputs) on the encoded wire (class 1b-iii).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CharFontRequestWire {
    use_primary_font: bool,
    char_script_table_identity: Option<u64>,
    char_script_table_generation: u64,
    symbol_ranges: Vec<(u32, u32)>,
    frame: u64,
    device_scale_bits: u32,
    character: u32,
    family: Option<String>,
    foundry: Option<String>,
    fontset: Option<String>,
    weight: Option<u16>,
    slant: Option<u16>,
    width: Option<u16>,
    height: Option<FaceHeightWire>,
    realized_face_id: Option<u32>,
    realized_face_epoch: Option<u64>,
    frame_font: bool,
    preferred_charset: Option<String>,
    rescale_rules: super::data::font_rescale::FontRescaleRules,
}

impl CharFontRequestWire {
    pub fn new(policy: &super::SymbolFontPolicyInputs, query: &super::CharFontQuery) -> Self {
        Self {
            use_primary_font: policy.use_primary_font,
            char_script_table_identity: policy
                .char_script_table_identity
                .map(|identity| identity as u64),
            char_script_table_generation: policy.char_script_table_generation,
            symbol_ranges: policy.symbol_ranges.clone(),
            frame: query.frame_id.0,
            device_scale_bits: query.device_scale.get().to_bits(),
            character: query.character.code(),
            family: query.family.clone(),
            foundry: query.foundry.clone(),
            fontset: query.fontset.clone(),
            weight: weight_code(query.weight),
            slant: query.slant.map(|slant| slant.gnu_numeric()),
            width: query.width.map(|width| width.gnu_numeric()),
            height: query.height.as_ref().map(|height| match height {
                super::data::face::FaceHeight::Absolute(tenths) => {
                    FaceHeightWire::Absolute(*tenths)
                }
                super::data::face::FaceHeight::Relative(scale) => {
                    FaceHeightWire::Relative(scale.to_bits())
                }
            }),
            realized_face_id: query.realized_face_id,
            realized_face_epoch: query.realized_face_epoch,
            frame_font: query.frame_font,
            preferred_charset: query
                .preferred_charset
                .map(|sym| neovm_value::intern::resolve_sym(sym).to_owned()),
            rescale_rules: (*query.rescale_rules).clone(),
        }
    }

    fn into_parts(self) -> Option<(super::SymbolFontPolicyInputs, super::CharFontQuery)> {
        Some((
            super::SymbolFontPolicyInputs {
                use_primary_font: self.use_primary_font,
                char_script_table_identity: match self.char_script_table_identity {
                    Some(identity) => Some(usize::try_from(identity).ok()?),
                    None => None,
                },
                char_script_table_generation: self.char_script_table_generation,
                symbol_ranges: self.symbol_ranges,
            },
            super::CharFontQuery {
                frame_id: FrameId(self.frame),
                device_scale: neomacs_display_protocol::geometry::DeviceScale::new(f32::from_bits(
                    self.device_scale_bits,
                ))
                .ok()?,
                character: neovm_value::emacs_char::EmacsChar::from_code(self.character)?,
                family: self.family,
                foundry: self.foundry,
                fontset: self.fontset,
                weight: weight_from(self.weight),
                slant: code_from(
                    self.slant,
                    neovm_value::display_vocab::FontSlant::from_gnu_numeric,
                )?,
                width: code_from(
                    self.width,
                    neovm_value::display_vocab::FontWidth::from_gnu_numeric,
                )?,
                height: self.height.map(|height| match height {
                    FaceHeightWire::Absolute(tenths) => {
                        super::data::face::FaceHeight::Absolute(tenths)
                    }
                    FaceHeightWire::Relative(bits) => {
                        super::data::face::FaceHeight::Relative(f64::from_bits(bits))
                    }
                }),
                realized_face_id: self.realized_face_id,
                realized_face_epoch: self.realized_face_epoch,
                frame_font: self.frame_font,
                preferred_charset: self
                    .preferred_charset
                    .as_deref()
                    .map(neovm_value::intern::intern),
                rescale_rules: std::sync::Arc::new(self.rescale_rules),
            },
        ))
    }
}

/// `ResolvedOpenedFont` on the encoded wire: the resolved font itself
/// (serde) plus the opened-font facts.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct OpenedFontWire {
    resolved: neomacs_display_protocol::font::ResolvedFont,
    foundry: Option<WireText>,
    slant: u16,
    metrics: [i64; 7],
    capability: Option<(OtfSideRepr, OtfSideRepr)>,
}

impl OpenedFontWire {
    fn from_opened(font: &super::ResolvedOpenedFont) -> Self {
        let probe = &font.metrics;
        Self {
            resolved: font.resolved.clone(),
            foundry: wire_text(&font.foundry),
            slant: font.slant.gnu_numeric(),
            metrics: [
                i64::from(probe.pixel_size),
                i64::from(probe.height),
                i64::from(probe.ascent),
                i64::from(probe.descent),
                i64::from(probe.max_width),
                i64::from(probe.space_width),
                i64::from(probe.average_width),
            ],
            capability: font
                .capability
                .as_ref()
                .map(|capability| (capability.gsub.clone(), capability.gpos.clone())),
        }
    }

    fn into_opened(self) -> Option<super::ResolvedOpenedFont> {
        let [
            pixel_size,
            height,
            ascent,
            descent,
            max_width,
            space_width,
            average_width,
        ] = self.metrics;
        Some(super::ResolvedOpenedFont {
            resolved: self.resolved,
            foundry: self.foundry.map(WireText::into_lisp),
            slant: neovm_value::display_vocab::FontSlant::from_gnu_numeric(self.slant)?,
            metrics: super::FontPxProbeResult {
                pixel_size: u32::try_from(pixel_size).ok()?,
                height: i32::try_from(height).ok()?,
                ascent: i32::try_from(ascent).ok()?,
                descent: i32::try_from(descent).ok()?,
                max_width: i32::try_from(max_width).ok()?,
                space_width: i32::try_from(space_width).ok()?,
                average_width: i32::try_from(average_width).ok()?,
            },
            capability: self
                .capability
                .map(|(gsub, gpos)| std::sync::Arc::new(super::FontOtfCapability { gsub, gpos })),
        })
    }
}

/// `ResolvedFontMatch` on the encoded wire.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CharFontMatchWire {
    font: OpenedFontWire,
    glyph_code: Option<u32>,
}

impl CharFontMatchWire {
    fn from_match(matched: &super::ResolvedFontMatch) -> Self {
        Self {
            font: OpenedFontWire::from_opened(&matched.font),
            glyph_code: matched.glyph_code,
        }
    }

    /// The match on the requesting owner; `None` for a damaged payload.
    pub fn into_match(self) -> Option<super::ResolvedFontMatch> {
        Some(super::ResolvedFontMatch {
            font: self.font.into_opened()?,
            glyph_code: self.glyph_code,
        })
    }
}

/// `FrameFontSize` on the encoded wire (scalars as `f64::to_bits`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum FrameFontSizeWire {
    Default,
    Pixels(u32),
    Points(u64),
    Relative(u64),
}

/// A frame-font request (`FrameFontQuery`) on the encoded wire (class 1b-iv).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FrameFontRequestWire {
    frame: u64,
    device_scale_bits: u32,
    family: Option<String>,
    foundry: Option<String>,
    weight: Option<u16>,
    slant: Option<u16>,
    width: Option<u16>,
    size: FrameFontSizeWire,
    frame_fontsize_bits: Option<u64>,
    font_specification: bool,
    rescale_rules: super::data::font_rescale::FontRescaleRules,
}

impl FrameFontRequestWire {
    pub fn new(query: &super::FrameFontQuery) -> Self {
        use super::protocol::FrameFontSize;
        Self {
            frame: query.frame_id.0,
            device_scale_bits: query.device_scale.get().to_bits(),
            family: query.family.clone(),
            foundry: query.foundry.clone(),
            weight: weight_code(query.weight),
            slant: query.slant.map(|slant| slant.gnu_numeric()),
            width: query.width.map(|width| width.gnu_numeric()),
            size: match query.size {
                FrameFontSize::Default => FrameFontSizeWire::Default,
                FrameFontSize::Pixels(pixels) => FrameFontSizeWire::Pixels(pixels.get()),
                FrameFontSize::Points(points) => FrameFontSizeWire::Points(points.get().to_bits()),
                FrameFontSize::Relative(scale) => {
                    FrameFontSizeWire::Relative(scale.get().to_bits())
                }
            },
            frame_fontsize_bits: query.frame_fontsize.map(|size| size.get().to_bits()),
            font_specification: query.selection == super::FrameFontSelection::FontSpecification,
            rescale_rules: (*query.rescale_rules).clone(),
        }
    }

    fn into_query(self) -> Option<super::FrameFontQuery> {
        use super::protocol::FrameFontSize;
        Some(super::FrameFontQuery {
            frame_id: FrameId(self.frame),
            device_scale: neomacs_display_protocol::geometry::DeviceScale::new(f32::from_bits(
                self.device_scale_bits,
            ))
            .ok()?,
            rescale_rules: std::sync::Arc::new(self.rescale_rules),
            family: self.family,
            foundry: self.foundry,
            weight: weight_from(self.weight),
            slant: code_from(
                self.slant,
                neovm_value::display_vocab::FontSlant::from_gnu_numeric,
            )?,
            width: code_from(
                self.width,
                neovm_value::display_vocab::FontWidth::from_gnu_numeric,
            )?,
            size: match self.size {
                FrameFontSizeWire::Default => FrameFontSize::Default,
                FrameFontSizeWire::Pixels(pixels) => {
                    FrameFontSize::Pixels(NonZeroU32::new(pixels)?)
                }
                FrameFontSizeWire::Points(bits) => {
                    FrameFontSize::Points(PositiveFontScalar::new(f64::from_bits(bits))?)
                }
                FrameFontSizeWire::Relative(bits) => {
                    FrameFontSize::Relative(PositiveFontScalar::new(f64::from_bits(bits))?)
                }
            },
            frame_fontsize: match self.frame_fontsize_bits {
                Some(bits) => Some(PositiveFontScalar::new(f64::from_bits(bits))?),
                None => None,
            },
            selection: if self.font_specification {
                super::FrameFontSelection::FontSpecification
            } else {
                super::FrameFontSelection::FacePreferences
            },
        })
    }
}

/// `ResolvedFrameFont` on the encoded wire.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FrameFontMatchWire {
    font: OpenedFontWire,
    height_tenths: i32,
}

impl FrameFontMatchWire {
    pub(crate) fn from_resolved(resolved: &super::ResolvedFrameFont) -> Self {
        Self {
            font: OpenedFontWire::from_opened(&resolved.font),
            height_tenths: resolved.height_tenths,
        }
    }

    /// The frame font on the requesting owner; `None` for a damaged payload.
    pub fn into_resolved(self) -> Option<super::ResolvedFrameFont> {
        Some(super::ResolvedFrameFont {
            font: self.font.into_opened()?,
            height_tenths: self.height_tenths,
        })
    }
}

/// `OpenedFontEntity` on the encoded wire (class 1b-v).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OpenedEntityWire {
    font: OpenedFontWire,
    driver_pixel_size: DriverPixelSizeWire,
    reported_size: i64,
    spacing: Option<i32>,
}

impl OpenedEntityWire {
    fn from_opened(opened: &super::OpenedFontEntity) -> Self {
        Self {
            font: OpenedFontWire::from_opened(&opened.font),
            driver_pixel_size: DriverPixelSizeWire::from_size(opened.driver_pixel_size),
            reported_size: opened.reported_size,
            spacing: opened.spacing,
        }
    }

    /// What was opened, on the requesting owner; `None` for a damaged payload.
    pub fn into_opened(self) -> Option<super::OpenedFontEntity> {
        Some(super::OpenedFontEntity {
            font: self.font.into_opened()?,
            driver_pixel_size: self.driver_pixel_size.into_size()?,
            reported_size: self.reported_size,
            spacing: self.spacing,
        })
    }
}

impl Context {
    /// `open-font`'s point size as the frame's pixel operand, wherever the
    /// display host is (S3b.1 class 1b-v). The inner `Err` is the host's
    /// refusal; a hop terminal is the outer `Err`; no host: `None`.
    pub(crate) fn font_open_point_pixels_where_hosted(
        &mut self,
        points: f64,
    ) -> Result<Result<Option<i64>, String>, Flow> {
        match self.host_route_tier() {
            super::HostRouteTier::LocalMain => {
                return Ok(self
                    .with_local_display_host(|_ctx, host| host.font_open_point_pixels(points))
                    .expect("LocalMain has host"));
            }
            super::HostRouteTier::NoHost => return Ok(Ok(None)),
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {}
        }
        Ok(
            match self.green_host_font(FontHostRequest::PointPixels {
                points_bits: points.to_bits(),
            })? {
                FontHostReply::PointPixels(pixels) => Ok(pixels),
                FontHostReply::HostError(message) => Err(message),
                _ => Err("unexpected font host reply".to_owned()),
            },
        )
    }

    /// `open-font`'s opening, wherever the display host is (S3b.1 class
    /// 1b-v): the opened font comes back as data and this thread builds the
    /// font object. Errors as [`Self::font_open_point_pixels_where_hosted`].
    pub(crate) fn open_font_entity_where_hosted(
        &mut self,
        request: super::FontOpenEntityRequest,
    ) -> Result<Result<Option<super::OpenedFontEntity>, String>, Flow> {
        match self.host_route_tier() {
            super::HostRouteTier::LocalMain => {
                return Ok(self
                    .with_local_display_host(|_ctx, host| host.open_font_entity(request))
                    .expect("LocalMain has host"));
            }
            super::HostRouteTier::NoHost => return Ok(Ok(None)),
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {}
        }
        let reply = self.green_host_font(FontHostRequest::OpenEntity {
            frame: request.frame_id.0,
            handle: request.handle.map(|handle| handle.get()),
            size: opening_size_repr(request.size),
            reported_size: request.reported_size,
        })?;
        Ok(match reply {
            FontHostReply::OpenedEntity(Some(encoded)) => {
                crate::host_effect::encoded::decode(&encoded)
                    .ok()
                    .and_then(OpenedEntityWire::into_opened)
                    .map(Some)
                    .ok_or_else(|| "host reply decoding failed".to_owned())
            }
            FontHostReply::OpenedEntity(None) => Ok(None),
            FontHostReply::HostError(message) => Err(message),
            _ => Err("unexpected font host reply".to_owned()),
        })
    }

    /// Return `entity`'s session-local host handle, lazily re-resolving it from
    /// the entity's saved Lisp slots when `None` (for example after reloading a
    /// portable dump) and caching the fresh handle back onto `entity`.
    pub fn resolve_font_entity_handle_where_hosted(
        &mut self,
        frame_id: neovm_value::display_vocab::FrameId,
        entity: neovm_value::value::Value,
    ) -> Result<Result<Option<neovm_value::display_vocab::FontEntityHandle>, String>, Flow> {
        use neovm_value::display_vocab::{FontEntitySlot, FontSlant, FontWeight, FontWidth};
        use neovm_value::intern::resolve_sym;

        let Some(entity_data) = entity.as_font_entity_data() else {
            return Ok(Ok(None));
        };
        if let Some(handle) = entity_data.internal.handle() {
            return Ok(Ok(Some(handle)));
        }

        let slot_text = |slot: FontEntitySlot| {
            entity
                .font_entity_slot(slot)
                .and_then(|val| match val.kind() {
                    neovm_value::value::ValueKind::String => val.as_lisp_string().cloned(),
                    neovm_value::value::ValueKind::Symbol(id) => {
                        Some(neovm_value::intern::resolve_sym_lisp_string(id).clone())
                    }
                    _ => None,
                })
        };
        let driver = entity
            .font_entity_slot(FontEntitySlot::Type)
            .filter(|val| !val.is_nil())
            .and_then(|val| val.as_bare_symbol_id());
        let foundry = slot_text(FontEntitySlot::Foundry);
        let family = slot_text(FontEntitySlot::Family);
        let registry = slot_text(FontEntitySlot::Registry);
        let file = entity_data.internal.file.clone();
        let postscript_name = entity_data.internal.postscript_name.clone();
        let weight = entity
            .font_entity_slot(FontEntitySlot::Weight)
            .and_then(|val| val.as_bare_symbol_id())
            .and_then(|id| FontWeight::from_symbol(resolve_sym(id)));
        let slant = entity
            .font_entity_slot(FontEntitySlot::Slant)
            .and_then(|val| val.as_bare_symbol_id())
            .and_then(|id| FontSlant::from_symbol(resolve_sym(id)));
        let width = entity
            .font_entity_slot(FontEntitySlot::Width)
            .and_then(|val| val.as_bare_symbol_id())
            .and_then(|id| FontWidth::from_symbol(resolve_sym(id)));

        let request = super::FontSpecResolveRequest {
            selection: super::FontSpecSelection::Enumerate,
            frame_id,
            driver,
            foundry: foundry.clone(),
            family,
            registry,
            file: file.clone(),
            postscript_name: postscript_name.clone(),
            lang: None,
            weight,
            slant,
            width,
            otf: None,
            script: None,
        };

        let matched = match self.host_route_tier() {
            super::HostRouteTier::LocalMain => match self
                .with_local_display_host(|_ctx, host| host.resolve_font_for_spec(request))
                .expect("LocalMain has host")
            {
                Ok(matched) => matched,
                Err(error) => return Ok(Err(error)),
            },
            super::HostRouteTier::NoHost => return Ok(Ok(None)),
            super::HostRouteTier::RoutedGreen(_) | super::HostRouteTier::RoutedParallel(_) => {
                let encoded = match crate::host_effect::encoded::encode(
                    &FontSpecRequestWire::from_request(&request),
                ) {
                    Ok(encoded) => encoded,
                    Err(error) => return Ok(Err(error)),
                };
                let roots = [entity];
                let reply = self.routed_host_hop(roots.as_slice(), |eval| {
                    eval.green_host_font(FontHostRequest::ResolveForSpec(encoded))
                })?;
                match reply {
                    FontHostReply::SpecMatch(Some(bytes)) => {
                        match crate::host_effect::encoded::decode(&bytes)
                            .ok()
                            .and_then(|wire| wire.into_match())
                        {
                            Some(matched) => Some(matched),
                            None => return Ok(Err("host reply decoding failed".to_owned())),
                        }
                    }
                    FontHostReply::SpecMatch(None) => None,
                    FontHostReply::HostError(message) => return Ok(Err(message)),
                    _ => return Ok(Err("unexpected font host reply".to_owned())),
                }
            }
        };

        // Guard against any host returning a sibling face that does not match
        // the saved entity's identity metadata (`file`, `postscript_name`,
        // `foundry`). Leave the handle unset on mismatch rather than caching
        // the wrong face.
        let identity_matches = |candidate: &super::ResolvedFontSpecMatch| -> bool {
            let file_ok = file
                .as_ref()
                .is_none_or(|want| candidate.file.as_ref() == Some(want));
            let ps_ok = postscript_name.as_ref().is_none_or(|want| {
                candidate.postscript_name.as_ref().is_some_and(|got| {
                    match (want.as_utf8_str(), got.as_utf8_str()) {
                        (Some(w), Some(g)) => w.eq_ignore_ascii_case(g),
                        _ => want == got,
                    }
                })
            });
            let foundry_ok = foundry.as_ref().is_none_or(|want| {
                candidate.foundry.as_ref().is_some_and(|got| {
                    match (want.as_utf8_str(), got.as_utf8_str()) {
                        (Some(w), Some(g)) => w.eq_ignore_ascii_case(g),
                        _ => want == got,
                    }
                })
            });
            file_ok && ps_ok && foundry_ok
        };
        let handle = matched
            .filter(identity_matches)
            .and_then(|m| m.coverage_handle);
        if let (Some(handle), Some(entity_data)) = (handle, entity.as_font_entity_data()) {
            entity_data.internal.set_handle(handle);
        }
        Ok(Ok(handle))
    }
}

/// `FontSpecListQuery` on the encoded wire (class 1c). The driver symbol
/// crosses on `specification.driver` as its id: the hop stays inside one
/// process interner, and GNU compares drivers by identity (uninterned symbols
/// included).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct FontSpecListQueryWire {
    specification: FontSpecRequestWire,
    foundry: Option<WireText>,
    adstyle: Option<WireText>,
    spacing: Option<i32>,
    size: Option<OpeningSizeWire>,
    dpi: Option<u32>,
    average_width: Option<i32>,
}

impl FontSpecListQueryWire {
    fn from_query(query: &super::FontSpecListQuery) -> Self {
        Self {
            specification: FontSpecRequestWire::from_request(&query.specification),
            foundry: wire_text(&query.foundry),
            adstyle: wire_text(&query.adstyle),
            spacing: query.spacing,
            size: query.size.map(OpeningSizeWire::from_size),
            dpi: query.dpi,
            average_width: query.average_width,
        }
    }

    fn into_query(self) -> Option<super::FontSpecListQuery> {
        Some(super::FontSpecListQuery {
            specification: self.specification.into_request()?,
            foundry: self.foundry.map(WireText::into_lisp),
            adstyle: self.adstyle.map(WireText::into_lisp),
            spacing: self.spacing,
            size: match self.size {
                Some(size) => Some(size.into_size()?),
                None => None,
            },
            dpi: self.dpi,
            average_width: self.average_width,
        })
    }
}

/// A font listing request: the query and the optional PREFER (class 1c).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FontListRequestWire {
    query: FontSpecListQueryWire,
    prefer: Option<FontSpecListQueryWire>,
}

impl FontListRequestWire {
    pub fn new(
        query: &super::FontSpecListQuery,
        prefer: Option<&super::FontSpecListQuery>,
    ) -> Self {
        Self {
            query: FontSpecListQueryWire::from_query(query),
            prefer: prefer.map(FontSpecListQueryWire::from_query),
        }
    }

    fn into_parts(self) -> Option<(super::FontSpecListQuery, Option<super::FontSpecListQuery>)> {
        Some((
            self.query.into_query()?,
            match self.prefer {
                Some(prefer) => Some(prefer.into_query()?),
                None => None,
            },
        ))
    }
}

/// One `ListedFontEntity` on the encoded wire.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ListedFontWire {
    font: FontSpecMatchWire,
    average_width: Option<i32>,
}

impl ListedFontWire {
    fn from_listed(listed: &super::ListedFontEntity) -> Self {
        Self {
            font: FontSpecMatchWire::from_match(&listed.font),
            average_width: listed.average_width,
        }
    }
}

/// A full font listing, in the host's sorted order.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ListedFontsWire(Vec<ListedFontWire>);

impl ListedFontsWire {
    /// The entities on the requesting owner; `None` for a damaged payload.
    pub fn into_listed(self) -> Option<Vec<super::ListedFontEntity>> {
        self.0
            .into_iter()
            .map(|wire| {
                Some(super::ListedFontEntity {
                    font: wire.font.into_match()?,
                    average_width: wire.average_width,
                })
            })
            .collect()
    }
}
