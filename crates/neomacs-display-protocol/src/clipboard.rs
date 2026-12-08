//! Clipboard and selection ownership vocabulary shared across runtime layers.

/// What the native selection backend knows about the current owner.
///
/// GNU Emacs keeps ownership distinct from selection contents: X asks the
/// display server, NS compares pasteboard change counts, and w32 owns its
/// process-local PRIMARY while a value is present.  Keeping every state
/// explicit prevents an unobservable native owner from being mistaken for
/// this process.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SelectionOwner {
    /// The current Neomacs process owns the selection.
    ThisProcess,
    /// A different client owns the selection.
    OtherProcess,
    /// The selection currently has no owner.
    None,
    /// The backend cannot determine ownership.
    Unknown,
}

/// Wire encoding tag attached to foreign selection bytes delivered by another
/// process.
///
/// Mirrors the `foreign-selection` text property values attached by GNU
/// `selection_data_to_lisp_data` (`src/xselect.c:2169-2177`,
/// `src/pgtkselect.c:1283-1292`): `UTF8_STRING` / `text/plain;charset=utf-8`
/// carry `Utf8` (`UTF8_STRING`) and bare `text/plain` carries `String`
/// (`STRING`), letting `lisp/select.el` and `lisp/term/neo-win.el` decode the
/// bytes with GNU's coding-system and `decode_eol` rules.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ForeignSelectionEncoding {
    /// UTF-8 (`UTF8_STRING` / `text/plain;charset=utf-8`).
    Utf8,
    /// Untyped/legacy text (`STRING` / bare `text/plain`, matching `pgtkselect.c:1283-1288`).
    String,
}

/// One selection value returned by a native clipboard/selection backend.
///
/// On Linux, own selections return already-decoded plain text verbatim
/// (`Decoded`), and `lisp/term/neo-win.el` pairs that confirmation with its
/// local Lisp selection value (preserving text properties and object
/// identity).  Foreign selections on Linux arrive as raw unibyte wire bytes
/// (`ForeignBytes`) tagged with `foreign-selection` so Lisp runs
/// `decode-coding-string` (honoring `selection-coding-system`,
/// `next-selection-coding-system`, `inhibit-eol-conversion`, and GNU's
/// `decode_eol` detection).  On macOS and Windows, platform pasteboards return
/// already-decoded text (`Decoded`).
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum SelectionValue {
    /// Already-decoded verbatim text (own selection on Linux, or platform-decoded
    /// text on macOS/Windows): returned to Lisp without a `foreign-selection`
    /// property.
    Decoded(String),
    /// Raw wire bytes supplied by another client on Linux: returned to Lisp as a
    /// unibyte string tagged with `foreign-selection` for Lisp decoding.
    ForeignBytes {
        bytes: Vec<u8>,
        encoding: ForeignSelectionEncoding,
    },
}

impl SelectionValue {
    pub fn decoded(text: impl Into<String>) -> Self {
        Self::Decoded(text.into())
    }

    pub fn foreign_utf8(bytes: impl Into<Vec<u8>>) -> Self {
        Self::ForeignBytes {
            bytes: bytes.into(),
            encoding: ForeignSelectionEncoding::Utf8,
        }
    }

    pub fn foreign_string(bytes: impl Into<Vec<u8>>) -> Self {
        Self::ForeignBytes {
            bytes: bytes.into(),
            encoding: ForeignSelectionEncoding::String,
        }
    }
}
