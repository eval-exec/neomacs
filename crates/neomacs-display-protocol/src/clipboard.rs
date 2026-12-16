//! Clipboard and selection vocabulary shared across runtime layers.
//!
//! The model mirrors GNU Emacs's selection contract (`lisp/select.el`,
//! `src/pgtkselect.c`, `src/xselect.c`) rather than a text clipboard: a
//! selection is an atom name, a target is an arbitrary atom/MIME string with a
//! small closed vocabulary for protocol targets, and a wire value is a typed
//! format-8/format-16/format-32 datum.

use std::fmt;
use std::sync::Arc;
use strum::{EnumString, IntoStaticStr};

/// Hard upper bound on one selection payload (64 MiB).
pub const MAX_SELECTION_BYTES: usize = 64 * 1024 * 1024;

/// What the native selection backend knows about the current owner.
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

/// Error constructing a validated atom or offer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NameError {
    Empty,
    ContainsNul,
    DuplicateTarget,
    TooLarge,
}

impl fmt::Display for NameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("selection name is empty"),
            Self::ContainsNul => f.write_str("selection name contains NUL"),
            Self::DuplicateTarget => f.write_str("selection offer repeats a target"),
            Self::TooLarge => f.write_str("selection offer exceeds the size limit"),
        }
    }
}

impl std::error::Error for NameError {}

/// Open, case-sensitive atom/MIME name. Unknown targets survive losslessly.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Ord, PartialOrd)]
pub struct AtomName(Arc<str>);

impl AtomName {
    pub fn new(raw: impl Into<Arc<str>>) -> Result<Self, NameError> {
        let raw = raw.into();
        if raw.is_empty() {
            return Err(NameError::Empty);
        }
        if raw.as_bytes().contains(&0) {
            return Err(NameError::ContainsNul);
        }
        Ok(Self(raw))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_arc(self) -> Arc<str> {
        self.0
    }
}

impl AsRef<str> for AtomName {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for AtomName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Closed GNU selection-target vocabulary with protocol meaning.
///
/// Unknown targets are represented by an opaque `SelectionTarget`; this enum
/// is only for names where Neomacs branches on the target itself.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Ord, PartialOrd, EnumString, IntoStaticStr)]
pub enum KnownTarget {
    #[strum(serialize = "TARGETS")]
    Targets,
    #[strum(serialize = "TIMESTAMP")]
    Timestamp,
    #[strum(serialize = "MULTIPLE")]
    Multiple,
    #[strum(serialize = "SAVE_TARGETS")]
    SaveTargets,
    #[strum(serialize = "UTF8_STRING")]
    Utf8String,
    #[strum(serialize = "COMPOUND_TEXT")]
    CompoundText,
    #[strum(serialize = "STRING")]
    String,
    #[strum(serialize = "TEXT")]
    Text,
    #[strum(serialize = "C_STRING")]
    CString,
    #[strum(serialize = "text/plain;charset=utf-8")]
    TextPlainUtf8,
    #[strum(serialize = "text/plain")]
    TextPlain,
    #[strum(serialize = "text/uri-list")]
    TextUriList,
    #[strum(serialize = "DELETE")]
    Delete,
    #[strum(serialize = "LENGTH")]
    Length,
    #[strum(serialize = "FILE_NAME")]
    FileName,
    #[strum(serialize = "CHARACTER_POSITION")]
    CharacterPosition,
    #[strum(serialize = "LINE_NUMBER")]
    LineNumber,
    #[strum(serialize = "COLUMN_NUMBER")]
    ColumnNumber,
    #[strum(serialize = "OWNER_OS")]
    OwnerOs,
    #[strum(serialize = "HOST_NAME")]
    HostName,
    #[strum(serialize = "USER")]
    User,
    #[strum(serialize = "CLASS")]
    Class,
    #[strum(serialize = "NAME")]
    Name,
    #[strum(serialize = "ATOM")]
    Atom,
    #[strum(serialize = "INTEGER")]
    Integer,
}

impl KnownTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Targets => "TARGETS",
            Self::Timestamp => "TIMESTAMP",
            Self::Multiple => "MULTIPLE",
            Self::SaveTargets => "SAVE_TARGETS",
            Self::Utf8String => "UTF8_STRING",
            Self::CompoundText => "COMPOUND_TEXT",
            Self::String => "STRING",
            Self::Text => "TEXT",
            Self::CString => "C_STRING",
            Self::TextPlainUtf8 => "text/plain;charset=utf-8",
            Self::TextPlain => "text/plain",
            Self::TextUriList => "text/uri-list",
            Self::Delete => "DELETE",
            Self::Length => "LENGTH",
            Self::FileName => "FILE_NAME",
            Self::CharacterPosition => "CHARACTER_POSITION",
            Self::LineNumber => "LINE_NUMBER",
            Self::ColumnNumber => "COLUMN_NUMBER",
            Self::OwnerOs => "OWNER_OS",
            Self::HostName => "HOST_NAME",
            Self::User => "USER",
            Self::Class => "CLASS",
            Self::Name => "NAME",
            Self::Atom => "ATOM",
            Self::Integer => "INTEGER",
        }
    }
}

/// One selection target: a canonicalized known protocol target or arbitrary atom.
///
/// The representation is private: every value is produced by [`Self::new`],
/// [`Self::parse`], or [`Self::from_known`], so a known spelling can never be
/// stored as an unclassified atom that compares unequal to its known variant.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Ord, PartialOrd)]
pub struct SelectionTarget(TargetRepr);

#[derive(Clone, Debug, Eq, Hash, PartialEq, Ord, PartialOrd)]
enum TargetRepr {
    Known(KnownTarget),
    Other(AtomName),
}

impl SelectionTarget {
    /// Canonicalizing constructor: `Other("TARGETS")` is unrepresentable.
    pub fn parse(atom: AtomName) -> Self {
        match atom.as_str().parse::<KnownTarget>() {
            Ok(known) => Self::from_known(known),
            Err(_) => Self(TargetRepr::Other(atom)),
        }
    }

    /// Build a target directly from a closed-vocabulary known target.
    pub const fn from_known(known: KnownTarget) -> Self {
        Self(TargetRepr::Known(known))
    }

    pub fn new(name: &str) -> Result<Self, NameError> {
        Ok(Self::parse(AtomName::new(name.to_owned())?))
    }

    pub fn as_str(&self) -> &str {
        match &self.0 {
            TargetRepr::Known(known) => known.as_str(),
            TargetRepr::Other(atom) => atom.as_str(),
        }
    }

    pub const fn known(&self) -> Option<KnownTarget> {
        match &self.0 {
            TargetRepr::Known(known) => Some(*known),
            TargetRepr::Other(_) => None,
        }
    }
}

impl AsRef<str> for SelectionTarget {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for SelectionTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Selection name. GNU accepts arbitrary selection symbols; the three ICCCM
/// names are canonicalized and everything else is a validated custom atom.
///
/// The representation is private so `PRIMARY`, `CLIPBOARD`, and `SECONDARY`
/// can never be stored as a custom name that compares unequal to the known
/// choice despite having the same symbol spelling.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct SelectionName(SelectionNameRepr);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum SelectionNameRepr {
    Primary,
    Clipboard,
    Secondary,
    Named(AtomName),
}

impl SelectionName {
    /// Canonical ICCCM selection constants for expression and pattern use.
    #[allow(non_upper_case_globals)]
    pub const Primary: Self = Self(SelectionNameRepr::Primary);
    #[allow(non_upper_case_globals)]
    pub const Clipboard: Self = Self(SelectionNameRepr::Clipboard);
    #[allow(non_upper_case_globals)]
    pub const Secondary: Self = Self(SelectionNameRepr::Secondary);

    pub const fn primary() -> Self {
        Self::Primary
    }

    pub const fn clipboard() -> Self {
        Self::Clipboard
    }

    pub const fn secondary() -> Self {
        Self::Secondary
    }

    pub fn from_symbol_name(name: &str) -> Result<Self, NameError> {
        Ok(match name {
            "PRIMARY" => Self::primary(),
            "CLIPBOARD" => Self::clipboard(),
            "SECONDARY" => Self::secondary(),
            _ => Self(SelectionNameRepr::Named(AtomName::new(name.to_owned())?)),
        })
    }

    pub fn symbol_name(&self) -> &str {
        match &self.0 {
            SelectionNameRepr::Primary => "PRIMARY",
            SelectionNameRepr::Clipboard => "CLIPBOARD",
            SelectionNameRepr::Secondary => "SECONDARY",
            SelectionNameRepr::Named(atom) => atom.as_str(),
        }
    }

    pub const fn is_primary(&self) -> bool {
        matches!(self.0, SelectionNameRepr::Primary)
    }

    pub const fn is_clipboard(&self) -> bool {
        matches!(self.0, SelectionNameRepr::Clipboard)
    }

    pub const fn is_secondary(&self) -> bool {
        matches!(self.0, SelectionNameRepr::Secondary)
    }

    pub fn named_atom(&self) -> Option<&AtomName> {
        match &self.0 {
            SelectionNameRepr::Named(atom) => Some(atom),
            SelectionNameRepr::Primary
            | SelectionNameRepr::Clipboard
            | SelectionNameRepr::Secondary => None,
        }
    }
}

/// Ordered, duplicate-free target list. GNU `TARGETS` always returns a vector.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetList(Vec<SelectionTarget>);

impl TargetList {
    /// Preserve first-occurrence order and drop duplicates (`delete-dups`).
    pub fn new(targets: impl IntoIterator<Item = SelectionTarget>) -> Self {
        let mut out: Vec<SelectionTarget> = Vec::new();
        for target in targets {
            if !out.contains(&target) {
                out.push(target);
            }
        }
        Self(out)
    }

    pub fn as_slice(&self) -> &[SelectionTarget] {
        &self.0
    }

    pub fn into_vec(self) -> Vec<SelectionTarget> {
        self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Bounded raw bytes without any UTF-8 assumption.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct SelectionBytes(Arc<[u8]>);

impl SelectionBytes {
    pub fn new(bytes: impl Into<Arc<[u8]>>) -> Self {
        Self(bytes.into())
    }

    pub fn from_vec(bytes: Vec<u8>) -> Self {
        Self(Arc::from(bytes))
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn into_arc(self) -> Arc<[u8]> {
        self.0
    }
}

/// Typed wire value matching GNU's `selection_data_to_lisp_data` table.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SelectionData {
    /// format 8: arbitrary bytes (unibyte Lisp string)
    Bytes(SelectionBytes),
    /// format 32 ATOM: single symbol
    Atom(AtomName),
    /// format 32 ATOM: vector of symbols
    Atoms(Vec<AtomName>),
    /// format 16 signed/unsigned integer(s)
    Int16(i16),
    UInt16(u16),
    Int16List(Vec<i16>),
    UInt16List(Vec<u16>),
    /// format 32 signed/unsigned integer(s)
    Int32(i32),
    UInt32(u32),
    Int32List(Vec<i32>),
    UInt32List(Vec<u32>),
    /// GNU's `NULL` sentinel (e.g. SAVE_TARGETS)
    Null,
}

impl SelectionData {
    pub fn byte_len(&self) -> usize {
        match self {
            Self::Bytes(bytes) => bytes.len(),
            Self::Atom(_) => std::mem::size_of::<u32>(),
            Self::Atoms(atoms) => atoms.len().saturating_mul(std::mem::size_of::<u32>()),
            Self::Int16(_) | Self::UInt16(_) => 2,
            Self::Int32(_) | Self::UInt32(_) => 4,
            Self::Int16List(values) => values.len().saturating_mul(2),
            Self::UInt16List(values) => values.len().saturating_mul(2),
            Self::Int32List(values) => values.len().saturating_mul(4),
            Self::UInt32List(values) => values.len().saturating_mul(4),
            Self::Null => 0,
        }
    }
}

/// GNU `foreign-selection` text-property tag for wire bytes.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ForeignSelectionEncoding {
    Utf8,
    CompoundText,
    String,
}

impl ForeignSelectionEncoding {
    /// Mirrors `pgtkselect.c:1283-1292` / `xselect.c:2169-2177`.
    pub fn from_wire_type(wire_type: &str) -> Self {
        match wire_type {
            "UTF8_STRING" => Self::Utf8,
            "COMPOUND_TEXT" => Self::CompoundText,
            _ => Self::String,
        }
    }

    pub const fn lisp_symbol_name(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF8_STRING",
            Self::CompoundText => "COMPOUND_TEXT",
            Self::String => "STRING",
        }
    }
}

/// One selection value returned by a native selection backend.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SelectionValue {
    /// Already-decoded text (own Linux text value or platform pasteboard text).
    Decoded(String),
    /// Structured local/platform value (own selection data).
    Data(SelectionData),
    /// Foreign wire data plus its GNU `foreign-selection` tag.
    Foreign {
        data: SelectionData,
        encoding: ForeignSelectionEncoding,
    },
}

impl SelectionValue {
    pub fn decoded(text: impl Into<String>) -> Self {
        Self::Decoded(text.into())
    }

    pub fn foreign_bytes(bytes: impl Into<Vec<u8>>, encoding: ForeignSelectionEncoding) -> Self {
        Self::Foreign {
            data: SelectionData::Bytes(SelectionBytes::from_vec(bytes.into())),
            encoding,
        }
    }

    pub fn foreign_utf8(bytes: impl Into<Vec<u8>>) -> Self {
        Self::foreign_bytes(bytes, ForeignSelectionEncoding::Utf8)
    }

    pub fn foreign_string(bytes: impl Into<Vec<u8>>) -> Self {
        Self::foreign_bytes(bytes, ForeignSelectionEncoding::String)
    }
}

/// Whether a selection currently has an owner/offer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectionExistence {
    Present,
    Absent,
    Unknown,
}

/// Why a successful backend query returned no value. Kept distinct internally
/// and collapsed to `nil` only at the Lisp boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectionAbsence {
    NoSelection,
    TargetUnavailable,
    NotObservable,
    Indeterminate,
}

/// What a selection query asks for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SelectionRequest {
    Targets,
    Timestamp,
    Target(SelectionTarget),
}

impl SelectionRequest {
    pub fn from_target(target: SelectionTarget) -> Self {
        match target.known() {
            Some(KnownTarget::Targets) => Self::Targets,
            Some(KnownTarget::Timestamp) => Self::Timestamp,
            _ => Self::Target(target),
        }
    }
}

/// Typed successful answer to a `SelectionRequest`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SelectionReply {
    Targets(TargetList),
    Data(SelectionValue),
    Absent(SelectionAbsence),
}

/// Platform capability named by `SelectionError::Unsupported`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectionCapability {
    TargetListing,
    BinaryTargets,
    MultipleSelection,
    SaveTargets,
    PrimarySelection,
    NamedSelections,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectionOperation {
    Set,
    Clear,
    Get,
    Targets,
    Exists,
    Owner,
}

/// Typed selection backend error; `Display` supplies the legacy Lisp message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SelectionError {
    Unsupported(SelectionCapability),
    TimedOut {
        timeout_ms: u64,
    },
    TooLarge {
        limit: usize,
    },
    InvalidName(NameError),
    Transport {
        operation: SelectionOperation,
        detail: String,
    },
}

impl fmt::Display for SelectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(capability) => {
                write!(f, "selection capability unsupported: {capability:?}")
            }
            Self::TimedOut { timeout_ms } => {
                write!(f, "selection request timed out after {timeout_ms} ms")
            }
            Self::TooLarge { limit } => {
                write!(f, "selection payload exceeds the {limit} byte limit")
            }
            Self::InvalidName(error) => write!(f, "{error}"),
            Self::Transport { operation, detail } => {
                write!(f, "selection {operation:?} failed: {detail}")
            }
        }
    }
}

impl std::error::Error for SelectionError {}

/// One advertised target in an owned selection offer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelectionOfferEntry {
    advertised: SelectionTarget,
    wire_type: Option<AtomName>,
    data: SelectionData,
}

impl SelectionOfferEntry {
    /// `wire_type` overrides the property type of GNU's `(TYPE . DATA)` form.
    pub fn new(
        advertised: SelectionTarget,
        wire_type: Option<AtomName>,
        data: SelectionData,
    ) -> Self {
        Self {
            advertised,
            wire_type,
            data,
        }
    }

    pub fn advertised(&self) -> &SelectionTarget {
        &self.advertised
    }

    pub fn wire_type(&self) -> Option<&AtomName> {
        self.wire_type.as_ref()
    }

    /// Actual wire type used when serving: override if present, else target name.
    pub fn effective_wire_type(&self) -> Result<AtomName, NameError> {
        match &self.wire_type {
            Some(wire_type) => Ok(wire_type.clone()),
            None => Ok(AtomName::new(self.advertised.as_str().to_owned())?),
        }
    }

    pub fn data(&self) -> &SelectionData {
        &self.data
    }
}

/// Decode a byte-valued offer entry using its effective wire type, matching
/// GNU `xselect--encode-string` defaults: UTF-8 for UTF-8/plain text, Latin-1
/// for `STRING`, and UTF-8 fallback for the polymorphic `TEXT` target when no
/// concrete wire type override is present.
fn decode_offer_text(entry: &SelectionOfferEntry) -> Option<String> {
    let SelectionData::Bytes(bytes) = entry.data() else {
        return None;
    };
    let wire = entry.effective_wire_type().ok()?;
    match wire.as_str() {
        "STRING" => Some(
            bytes
                .as_slice()
                .iter()
                .map(|&byte| char::from(byte))
                .collect(),
        ),
        "UTF8_STRING" | "text/plain;charset=utf-8" | "text/plain" | "TEXT" => {
            String::from_utf8(bytes.as_slice().to_vec()).ok()
        }
        _ => String::from_utf8(bytes.as_slice().to_vec()).ok(),
    }
}

/// Monotonic ownership generation for a stored selection value.
///
/// Zero means the producer did not supply a generation (direct host callers
/// and tests). A stale selection-loss or refresh event carrying an older
/// generation must not clear a newer local selection.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct SelectionGeneration(u64);

impl SelectionGeneration {
    pub const UNSPECIFIED: Self = Self(0);

    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn value(self) -> u64 {
        self.0
    }

    pub const fn is_unspecified(self) -> bool {
        self.0 == 0
    }
}

/// Immutable, validated multi-target snapshot of an owned selection.
#[derive(Clone, Debug)]
pub struct SelectionOfferData {
    entries: Vec<SelectionOfferEntry>,
    /// Decoded plain text supplied by the producer when the selection has a
    /// text representation (independent of any wire charset encoding).
    decoded_text: Option<String>,
    /// True when the stored Lisp value is dynamic (marker pair, overlay,
    /// buffer, or a vector containing one). Serving an external request for
    /// such a selection must ask the owner to convert again at request time.
    request_time: bool,
    /// Lifecycle identity of this stored selection value, not offer content.
    generation: SelectionGeneration,
}

impl PartialEq for SelectionOfferData {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
            && self.decoded_text == other.decoded_text
            && self.request_time == other.request_time
    }
}

impl Eq for SelectionOfferData {}

impl SelectionOfferData {
    pub fn new(entries: Vec<SelectionOfferEntry>) -> Result<Self, SelectionError> {
        Self::new_with_decoded_text(entries, None)
    }

    pub fn new_with_decoded_text(
        entries: Vec<SelectionOfferEntry>,
        decoded_text: Option<String>,
    ) -> Result<Self, SelectionError> {
        let mut seen = Vec::with_capacity(entries.len());
        for entry in &entries {
            if seen.contains(entry.advertised()) {
                return Err(SelectionError::InvalidName(NameError::DuplicateTarget));
            }
            seen.push(entry.advertised().clone());
            if entry.data().byte_len() > MAX_SELECTION_BYTES {
                return Err(SelectionError::TooLarge {
                    limit: MAX_SELECTION_BYTES,
                });
            }
        }
        if decoded_text
            .as_ref()
            .is_some_and(|text| text.len() > MAX_SELECTION_BYTES)
        {
            return Err(SelectionError::TooLarge {
                limit: MAX_SELECTION_BYTES,
            });
        }
        Ok(Self {
            entries,
            decoded_text,
            request_time: false,
            generation: SelectionGeneration::UNSPECIFIED,
        })
    }

    /// Mark whether this offer's Lisp value must be converted again when an
    /// external selection request is served.
    pub fn with_request_time(mut self, request_time: bool) -> Self {
        self.request_time = request_time;
        self
    }

    pub const fn request_time(&self) -> bool {
        self.request_time
    }

    /// Tag this offer with its Lisp ownership generation.
    pub fn with_generation(mut self, generation: SelectionGeneration) -> Self {
        self.generation = generation;
        self
    }

    pub const fn generation(&self) -> SelectionGeneration {
        self.generation
    }

    pub fn decoded_text(&self) -> Option<&str> {
        self.decoded_text.as_deref()
    }

    /// Build the legacy single-string text offer with GNU's text MIME spellings.
    pub fn text(text: &str) -> Result<Self, SelectionError> {
        let bytes = SelectionData::Bytes(SelectionBytes::new(Arc::<[u8]>::from(text.as_bytes())));
        let mut entries = Vec::new();
        for target in [
            KnownTarget::Utf8String,
            KnownTarget::TextPlainUtf8,
            KnownTarget::TextPlain,
            KnownTarget::String,
            KnownTarget::Text,
        ] {
            entries.push(SelectionOfferEntry::new(
                SelectionTarget::from_known(target),
                None,
                bytes.clone(),
            ));
        }
        Self::new_with_decoded_text(entries, Some(text.to_owned()))
    }

    pub fn entries(&self) -> &[SelectionOfferEntry] {
        &self.entries
    }

    /// Best text payload for legacy text-typed host adapters, if this offer has one.
    pub fn text_payload(&self) -> Option<String> {
        if let Some(text) = &self.decoded_text {
            return Some(text.clone());
        }
        for preferred in [
            KnownTarget::Utf8String,
            KnownTarget::TextPlainUtf8,
            KnownTarget::TextPlain,
            KnownTarget::String,
            KnownTarget::Text,
        ] {
            for entry in &self.entries {
                if entry.advertised().known() == Some(preferred)
                    && let Some(text) = decode_offer_text(entry)
                {
                    return Some(text);
                }
            }
        }
        None
    }

    pub fn entry_for(&self, target: &SelectionTarget) -> Option<&SelectionOfferEntry> {
        self.entries
            .iter()
            .find(|entry| entry.advertised() == target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_targets_parse_and_round_trip_exactly() {
        let known = [
            KnownTarget::Targets,
            KnownTarget::Timestamp,
            KnownTarget::Multiple,
            KnownTarget::SaveTargets,
            KnownTarget::Utf8String,
            KnownTarget::CompoundText,
            KnownTarget::String,
            KnownTarget::Text,
            KnownTarget::CString,
            KnownTarget::TextPlainUtf8,
            KnownTarget::TextPlain,
            KnownTarget::TextUriList,
            KnownTarget::Delete,
            KnownTarget::Length,
            KnownTarget::FileName,
            KnownTarget::CharacterPosition,
            KnownTarget::LineNumber,
            KnownTarget::ColumnNumber,
            KnownTarget::OwnerOs,
            KnownTarget::HostName,
            KnownTarget::User,
            KnownTarget::Class,
            KnownTarget::Name,
            KnownTarget::Atom,
            KnownTarget::Integer,
        ];
        let mut seen = std::collections::HashSet::new();
        for target in known {
            let text = target.as_str();
            assert!(seen.insert(text), "duplicate target spelling {text}");
            assert_eq!(text.parse::<KnownTarget>(), Ok(target));
            assert_eq!(
                SelectionTarget::parse(AtomName::new(text).unwrap()),
                SelectionTarget::from_known(target)
            );
        }
    }

    #[test]
    fn selection_target_canonicalizes_known_names_and_preserves_arbitrary_mimes() {
        let targets = SelectionTarget::parse(AtomName::new("TARGETS").unwrap());
        assert_eq!(targets, SelectionTarget::from_known(KnownTarget::Targets));
        assert_eq!(targets.as_str(), "TARGETS");

        let png = SelectionTarget::parse(AtomName::new("image/png").unwrap());
        assert_eq!(png.known(), None);
        assert_eq!(png.as_str(), "image/png");
        // Case and exact MIME spelling survive losslessly.
        assert_eq!(png.as_str(), "image/png");
        let utf8 = SelectionTarget::parse(AtomName::new("UTF8_STRING").unwrap());
        assert_eq!(utf8, SelectionTarget::from_known(KnownTarget::Utf8String));
        assert_eq!(utf8.as_str(), "UTF8_STRING");
        assert_eq!(
            SelectionTarget::parse(AtomName::new("text/plain;charset=utf-8").unwrap()),
            SelectionTarget::from_known(KnownTarget::TextPlainUtf8)
        );
    }

    #[test]
    fn atom_name_validation_rejects_empty_and_nul() {
        assert_eq!(AtomName::new(""), Err(NameError::Empty));
        assert_eq!(AtomName::new("a\0b"), Err(NameError::ContainsNul));
        assert_eq!(AtomName::new("a\0b").unwrap_err(), NameError::ContainsNul);
    }

    #[test]
    fn target_list_deduplicates_preserving_first_order() {
        let list = TargetList::new([
            SelectionTarget::new("image/png").unwrap(),
            SelectionTarget::new("UTF8_STRING").unwrap(),
            SelectionTarget::new("image/png").unwrap(),
            SelectionTarget::new("TARGETS").unwrap(),
        ]);
        assert_eq!(
            list.as_slice(),
            &[
                SelectionTarget::new("image/png").unwrap(),
                SelectionTarget::from_known(KnownTarget::Utf8String),
                SelectionTarget::from_known(KnownTarget::Targets),
            ]
        );
    }

    #[test]
    fn offer_data_rejects_duplicates_and_oversized_payloads() {
        let duplicate = SelectionOfferData::new(vec![
            SelectionOfferEntry::new(
                SelectionTarget::from_known(KnownTarget::Utf8String),
                None,
                SelectionData::Bytes(SelectionBytes::new(&b"a"[..])),
            ),
            SelectionOfferEntry::new(
                SelectionTarget::from_known(KnownTarget::Utf8String),
                None,
                SelectionData::Bytes(SelectionBytes::new(&b"b"[..])),
            ),
        ]);
        assert_eq!(
            duplicate,
            Err(SelectionError::InvalidName(NameError::DuplicateTarget))
        );

        let oversized = SelectionOfferData::new(vec![SelectionOfferEntry::new(
            SelectionTarget::new("image/png").unwrap(),
            None,
            SelectionData::Bytes(SelectionBytes::new(vec![0u8; MAX_SELECTION_BYTES + 1])),
        )]);
        assert_eq!(
            oversized,
            Err(SelectionError::TooLarge {
                limit: MAX_SELECTION_BYTES
            })
        );
    }

    #[test]
    fn selection_data_preserves_binary_bytes_and_wire_forms() {
        let bytes = SelectionData::Bytes(SelectionBytes::new(vec![0, 137, 255]));
        assert_eq!(bytes.byte_len(), 3);
        assert!(matches!(bytes, SelectionData::Bytes(_)));
        assert_eq!(
            SelectionData::Atoms(vec![AtomName::new("image/png").unwrap()]).byte_len(),
            4
        );
        assert_eq!(SelectionData::Null.byte_len(), 0);
        assert_eq!(SelectionData::Int16(-2), SelectionData::Int16(-2));
        assert_eq!(SelectionData::UInt32(u32::MAX).byte_len(), 4);
    }

    #[test]
    fn foreign_selection_tags_follow_gnu_wire_type_rules() {
        assert_eq!(
            ForeignSelectionEncoding::from_wire_type("UTF8_STRING"),
            ForeignSelectionEncoding::Utf8
        );
        assert_eq!(
            ForeignSelectionEncoding::from_wire_type("COMPOUND_TEXT"),
            ForeignSelectionEncoding::CompoundText
        );
        assert_eq!(
            ForeignSelectionEncoding::from_wire_type("image/png"),
            ForeignSelectionEncoding::String
        );
        assert_eq!(
            ForeignSelectionEncoding::from_wire_type("STRING"),
            ForeignSelectionEncoding::String
        );
        assert_eq!(
            ForeignSelectionEncoding::Utf8.lisp_symbol_name(),
            "UTF8_STRING"
        );
        assert_eq!(
            ForeignSelectionEncoding::CompoundText.lisp_symbol_name(),
            "COMPOUND_TEXT"
        );
        assert_eq!(
            ForeignSelectionEncoding::String.lisp_symbol_name(),
            "STRING"
        );
    }

    #[test]
    fn selection_request_classifies_timestamp_and_targets() {
        assert_eq!(
            SelectionRequest::from_target(SelectionTarget::from_known(KnownTarget::Timestamp)),
            SelectionRequest::Timestamp
        );
        assert_eq!(
            SelectionRequest::from_target(SelectionTarget::from_known(KnownTarget::Targets)),
            SelectionRequest::Targets
        );
        assert_eq!(
            SelectionRequest::from_target(SelectionTarget::from_known(KnownTarget::Utf8String)),
            SelectionRequest::Target(SelectionTarget::from_known(KnownTarget::Utf8String))
        );
    }

    #[test]
    fn text_payload_skips_decoding_failures_for_lower_preference_targets() {
        let offer = SelectionOfferData::new(vec![
            SelectionOfferEntry::new(
                SelectionTarget::from_known(KnownTarget::Utf8String),
                None,
                SelectionData::Bytes(SelectionBytes::from_vec(vec![0xff, 0xfe])),
            ),
            SelectionOfferEntry::new(
                SelectionTarget::from_known(KnownTarget::String),
                None,
                SelectionData::Bytes(SelectionBytes::from_vec(b"fallback".to_vec())),
            ),
        ])
        .unwrap();
        assert_eq!(offer.text_payload().as_deref(), Some("fallback"));
    }

    #[test]
    fn text_payload_prefers_explicit_producer_text() {
        let offer = SelectionOfferData::new_with_decoded_text(
            vec![SelectionOfferEntry::new(
                SelectionTarget::from_known(KnownTarget::String),
                None,
                SelectionData::Bytes(SelectionBytes::from_vec(vec![0xa1])),
            )],
            Some("ą".to_owned()),
        )
        .unwrap();
        assert_eq!(offer.text_payload().as_deref(), Some("ą"));
    }

    #[test]
    fn text_payload_decodes_string_entries_as_latin1() {
        let offer = SelectionOfferData::new(vec![SelectionOfferEntry::new(
            SelectionTarget::from_known(KnownTarget::String),
            None,
            SelectionData::Bytes(SelectionBytes::from_vec(vec![b'c', 0xe9])),
        )])
        .unwrap();
        assert_eq!(offer.text_payload().as_deref(), Some("c\u{e9}"));
    }

    #[test]
    fn offer_request_time_is_opt_in_and_survives_validation() {
        let offer = SelectionOfferData::text("snapshot").unwrap();
        assert!(!offer.request_time());
        let dynamic = offer.clone().with_request_time(true);
        assert!(dynamic.request_time());
        assert_eq!(dynamic.entries().len(), 5);
        assert_eq!(dynamic.generation(), SelectionGeneration::UNSPECIFIED);
        let tagged = dynamic.with_generation(SelectionGeneration::new(42));
        assert_eq!(tagged.generation(), SelectionGeneration::new(42));
        assert_eq!(tagged, offer.with_request_time(true));
    }

    #[test]
    fn selection_names_round_trip_core_names_and_named_atoms() {
        assert_eq!(
            SelectionName::from_symbol_name("CLIPBOARD"),
            Ok(SelectionName::clipboard())
        );
        assert_eq!(
            SelectionName::from_symbol_name("PRIMARY"),
            Ok(SelectionName::primary())
        );
        assert_eq!(
            SelectionName::from_symbol_name("SECONDARY"),
            Ok(SelectionName::secondary())
        );
        assert_eq!(
            SelectionName::from_symbol_name("X-CUSTOM")
                .unwrap()
                .symbol_name(),
            "X-CUSTOM"
        );
    }
}
