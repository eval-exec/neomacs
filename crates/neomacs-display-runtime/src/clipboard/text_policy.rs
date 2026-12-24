//! The one clipboard text policy: MIME preference, foreign-selection tagging,
//! and absence classification.
//!
//! Three backends can answer a text read — the native Wayland `wl_data_device`
//! / `zwp_primary_selection_device_v1` backend, the `ext-data-control-v1`
//! fallback, and arboard (Linux fallback and non-macOS Unix) — and they must
//! all answer it in one vocabulary (`SelectionValue`):
//!
//! * own selections on Linux return already-decoded verbatim text
//!   (`SelectionValue::Decoded`), paired with `lisp/term/neo-win.el`'s local
//!   selection value;
//! * foreign selections on Linux Wayland and X11 carry raw wire bytes plus
//!   their `foreign-selection` tag (`SelectionValue::ForeignBytes`) so
//!   unmodified `lisp/select.el` (for `UTF8_STRING` / `text/plain;charset=utf-8`)
//!   and `lisp/term/neo-win.el` (for `STRING`) decode them with
//!   `selection-coding-system`, `next-selection-coding-system`,
//!   `inhibit-eol-conversion`, and GNU's `decode_eol` detection (all-CRLF -> LF,
//!   all-CR -> LF, mixed -> verbatim);
//! * which MIME spellings count as text and in what order (`TextMime::choose`,
//!   `TextMime::ALL`);
//! * which arboard errors mean "nothing to paste" rather than failure
//!   (`classify_arboard`);
//! * when the data-control fallback may answer for the native Wayland backend
//!   (`text_or_fallback`, `wayland_read`).

#[cfg(all(test, target_os = "linux"))]
use crate::thread_comm::ClipboardSelection;
#[cfg(target_os = "linux")]
use neomacs_display_protocol::ForeignSelectionEncoding;
use neomacs_display_protocol::{
    SelectionAbsence, SelectionExistence, SelectionReply, SelectionValue,
};

/// Why a backend error produced no text: a recognized absence, not a failure.
///
/// Classifiers answer `Some` for these and `None` for a real error, so the
/// name matches the side of the `Option` it appears on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TextAbsence {
    /// The backend cannot tell "no owner" from "unreadable contents": it
    /// reports one error for both an empty clipboard and contents in a format
    /// it cannot read (arboard's `ContentNotAvailable`).  Guessing either way
    /// would state a fact the backend does not know.
    Indeterminate,
}

impl From<TextAbsence> for TextRead {
    fn from(absence: TextAbsence) -> Self {
        match absence {
            TextAbsence::Indeterminate => Self::Indeterminate,
        }
    }
}

/// What a best-available text read produced.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum TextRead {
    /// An owner published selection data (possibly empty).
    Text(SelectionValue),
    /// No selection owner.
    #[cfg(all(test, target_os = "linux"))]
    NoSelection,
    /// An owner exists, but it offers none of the text MIMEs this backend reads.
    ///
    /// Only a Wayland backend can tell this apart from `NoSelection`, so the
    /// variant exists only on a platform that has one.
    #[cfg(all(test, target_os = "linux"))]
    TargetUnavailable,
    /// This client has not been sent the selection, so it cannot see whether
    /// one exists.  A Wayland compositor sends selection offers only to a
    /// client with seat focus; before Neomacs's first seat event, or while it
    /// is unfocused, the data device has nothing to read (#889).  That is a
    /// normal state at startup, not a failed read, and the data-control
    /// reader, which needs no focus, may still answer.
    #[cfg(all(test, target_os = "linux"))]
    NotObservable,
    /// The backend cannot tell "no owner" from "unreadable contents"; see
    /// `TextAbsence::Indeterminate`.
    Indeterminate,
}

impl TextRead {
    pub(super) fn into_reply(self) -> SelectionReply {
        match self {
            Self::Text(value) => SelectionReply::Data(value),
            #[cfg(all(test, target_os = "linux"))]
            Self::NoSelection => SelectionReply::Absent(SelectionAbsence::NoSelection),
            #[cfg(all(test, target_os = "linux"))]
            Self::TargetUnavailable => SelectionReply::Absent(SelectionAbsence::TargetUnavailable),
            #[cfg(all(test, target_os = "linux"))]
            Self::NotObservable => SelectionReply::Absent(SelectionAbsence::NotObservable),
            Self::Indeterminate => SelectionReply::Absent(SelectionAbsence::Indeterminate),
        }
    }

    pub(super) fn existence(&self) -> SelectionExistence {
        match self {
            Self::Text(_) => SelectionExistence::Present,
            #[cfg(all(test, target_os = "linux"))]
            Self::NoSelection => SelectionExistence::Absent,
            #[cfg(all(test, target_os = "linux"))]
            Self::TargetUnavailable => SelectionExistence::Unknown,
            Self::Indeterminate => SelectionExistence::Unknown,
            #[cfg(all(test, target_os = "linux"))]
            Self::NotObservable => SelectionExistence::Unknown,
        }
    }

    /// The answer the evaluator-facing wire carries: selection value, or
    /// `None` for any absence.  The absence reasons stay distinct inside the
    /// runtime so callers can tell "nothing is selected" from "something is
    /// selected that we cannot read", and can see when the backend does not
    /// know which.
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn into_option(self) -> Option<SelectionValue> {
        match self {
            Self::Text(value) => Some(value),
            Self::NoSelection
            | Self::Indeterminate
            | Self::TargetUnavailable
            | Self::NotObservable => None,
        }
    }
}

/// The text MIME spellings supported by the Wayland selection backends.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::EnumString, strum::IntoStaticStr)]
pub(super) enum TextMime {
    #[strum(serialize = "text/plain;charset=utf-8")]
    TextPlainUtf8,
    #[strum(serialize = "UTF8_STRING")]
    Utf8String,
    #[strum(serialize = "text/plain")]
    TextPlain,
}

#[cfg(target_os = "linux")]
impl TextMime {
    /// Every text MIME, in preference order.
    ///
    /// Winit advertises this set for `TypeHint::Plaintext`; tests use the list
    /// to cover all three spellings.
    #[cfg(test)]
    pub(super) const ALL: [Self; 3] = [Self::TextPlainUtf8, Self::Utf8String, Self::TextPlain];

    pub(super) fn as_str(self) -> &'static str {
        self.into()
    }

    /// The first UTF-8 type offered, else plain text as a fallback.
    pub(super) fn choose(offered: &[String]) -> Option<Self> {
        let mut fallback = None;
        for mime in offered {
            match mime.parse::<Self>() {
                Ok(Self::TextPlainUtf8) => return Some(Self::TextPlainUtf8),
                Ok(Self::Utf8String) => return Some(Self::Utf8String),
                Ok(Self::TextPlain) => fallback = Some(Self::TextPlain),
                Err(_) => {}
            }
        }
        fallback
    }

    /// Wire encoding tag associated with this Wayland text MIME type.
    ///
    /// Mirrors GNU `src/pgtkselect.c:1283-1288`: UTF-8 MIMEs tag `UTF8_STRING`
    /// while bare `text/plain` tags `STRING`.
    pub(super) fn encoding(self) -> ForeignSelectionEncoding {
        match self {
            Self::TextPlainUtf8 | Self::Utf8String => ForeignSelectionEncoding::Utf8,
            Self::TextPlain => ForeignSelectionEncoding::String,
        }
    }

    /// Wrap raw bytes transferred from a foreign Wayland owner without
    /// rewriting line endings or decoding in Rust; Lisp decodes them using
    /// GNU's coding system and `decode_eol` rules (#951).
    #[cfg(test)]
    pub(super) fn into_foreign_value(self, bytes: Vec<u8>) -> SelectionValue {
        SelectionValue::foreign_bytes(bytes, self.encoding())
    }
}

/// Classify an arboard read error.
///
/// arboard's `ContentNotAvailable` covers both "the clipboard is empty" and
/// "the contents have an incompatible format" (`common.rs:19-24`), so it can
/// never name a specific absence and maps to `Indeterminate`.  Every other
/// variant is a real failure.  (`Error` is `#[non_exhaustive]`, so the
/// catch-all is required.)
pub(super) fn classify_arboard(err: &arboard::Error) -> Option<TextAbsence> {
    match err {
        arboard::Error::ContentNotAvailable => Some(TextAbsence::Indeterminate),
        _ => None,
    }
}

/// Consult `fallback` only when the native Wayland read saw no usable text
/// offer.
///
/// A failed fallback is logged and the native absence is kept: absence stays
/// absence, and the caller must not turn it into an error.  A real transport
/// failure (`Err`) is returned without asking the fallback.
#[cfg(all(test, target_os = "linux"))]
pub(super) fn text_or_fallback(
    result: Result<TextRead, String>,
    fallback: impl FnOnce() -> Result<Option<TextRead>, String>,
) -> Result<TextRead, String> {
    let native = match result {
        Ok(TextRead::Text(value)) => return Ok(TextRead::Text(value)),
        Ok(absence) => absence,
        Err(err) => return Err(err),
    };
    match fallback() {
        Ok(Some(read)) => Ok(read),
        Ok(None) => Ok(native),
        Err(err) => {
            tracing::warn!("clipboard data-control read failed: {err}");
            Ok(native)
        }
    }
}

/// The Wayland read policy for one selection: consult the data-control
/// fallback only for CLIPBOARD.
///
/// The data-control reader speaks CLIPBOARD only, so a PRIMARY absence is
/// final.  The native result is passed in rather than read here so the routing
/// is testable without a live display.
#[cfg(all(test, target_os = "linux"))]
pub(super) fn wayland_read(
    selection: ClipboardSelection,
    native: Result<TextRead, String>,
    data_control: impl FnOnce() -> Result<Option<TextRead>, String>,
) -> Result<TextRead, String> {
    if selection.is_clipboard() {
        text_or_fallback(native, data_control)
    } else {
        text_or_fallback(native, || Ok(None))
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "tests/text_policy_test.rs"]
mod tests;
