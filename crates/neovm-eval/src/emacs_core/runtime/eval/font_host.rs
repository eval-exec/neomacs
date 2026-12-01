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
use super::protocol::{DisplayHost, FontOpeningSize, PositiveFontScalar, SystemFontRole};
pub use crate::host_effect::font_host::{FontHostReply, FontHostRequest, FontOpeningSizeRepr};
use neovm_value::display_vocab::FrameId;
use neovm_value::error::{Flow, signal};
use neovm_value::value::Value;
use std::num::NonZeroU32;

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
        FontHostRequest::ListFontFamilies { frame } => {
            match host.list_font_families(FrameId(frame)) {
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

pub fn opening_size_repr(size: FontOpeningSize) -> FontOpeningSizeRepr {
    match size {
        FontOpeningSize::SmallestUsable => FontOpeningSizeRepr::SmallestUsable,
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
        FontOpeningSizeRepr::SmallestUsable => FontOpeningSize::SmallestUsable,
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
        if let Some(host) = self.display_host.as_deref_mut() {
            return Ok(Some(perform_font_host(host, request)));
        }
        if self.is_green_worker_owner() && self.in_hosted_green_session() {
            return self.green_host_font(request).map(Some);
        }
        Ok(None)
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
    family: Option<WireText>,
    registry: Option<WireText>,
    lang: Option<WireText>,
    weight: Option<u16>,
    slant: Option<u16>,
    width: Option<u16>,
    otf: Option<super::data::fontset_state::StoredOtfSpec>,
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
            family: wire_text(&request.family),
            registry: wire_text(&request.registry),
            lang: wire_text(&request.lang),
            weight: request.weight.map(|weight| weight.dump_code()),
            slant: request.slant.map(|slant| slant.gnu_numeric()),
            width: request.width.map(|width| width.gnu_numeric()),
            otf: request.otf.clone(),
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
            family: self.family.map(WireText::into_lisp),
            registry: self.registry.map(WireText::into_lisp),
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
        })
    }
}

/// `ResolvedFontSpecMatch` on the encoded wire (class 1b).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FontSpecMatchWire {
    coverage_handle: Option<u32>,
    family: WireText,
    foundry: Option<WireText>,
    registry: Option<WireText>,
    file: Option<WireText>,
    weight: Option<u16>,
    slant: Option<u16>,
    width: Option<u16>,
    spacing: Option<i32>,
    postscript_name: Option<WireText>,
}

impl FontSpecMatchWire {
    fn from_match(matched: &super::ResolvedFontSpecMatch) -> Self {
        Self {
            coverage_handle: matched.coverage_handle.map(|handle| handle.get()),
            family: WireText::from_lisp(&matched.family),
            foundry: wire_text(&matched.foundry),
            registry: wire_text(&matched.registry),
            file: wire_text(&matched.file),
            weight: matched.weight.map(|weight| weight.dump_code()),
            slant: matched.slant.map(|slant| slant.gnu_numeric()),
            width: matched.width.map(|width| width.gnu_numeric()),
            spacing: matched.spacing,
            postscript_name: wire_text(&matched.postscript_name),
        }
    }

    /// The match on the requesting owner; `None` for a damaged payload.
    pub fn into_match(self) -> Option<super::ResolvedFontSpecMatch> {
        Some(super::ResolvedFontSpecMatch {
            coverage_handle: match self.coverage_handle {
                Some(raw) => Some(neovm_value::display_vocab::FontEntityHandle::new(raw)?),
                None => None,
            },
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
        })
    }
}
