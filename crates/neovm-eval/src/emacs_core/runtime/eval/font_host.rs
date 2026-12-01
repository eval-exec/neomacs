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
