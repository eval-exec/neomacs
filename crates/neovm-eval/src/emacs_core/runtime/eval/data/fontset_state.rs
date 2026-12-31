//! Plain fontset registry snapshot data (stage-4 K2 display).
//!
//! These records are pure data over symbol ids, Lisp strings and font
//! attributes.  They live below the evaluator so pdump can name the snapshot
//! without importing the display fontset module; the registry itself and the
//! snapshot/restore bodies stay display-side and are published through the
//! eval lifecycle FontsetHooks group.

use neovm_value::display_vocab::{FontSlant, FontWeight, FontWidth};
use neovm_value::heap_types::LispString;
use neovm_value::intern::SymId;
use std::sync::Arc;

/// `:size` as `font-spec` stored it.
///
/// GNU `font_pixel_size` (`src/font.c`) returns a fixnum unchanged (pixels,
/// including zero) and keeps a float as points. The point value is the
/// `f64` bit pattern so this record stays `Eq` without a NaN hole.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum StoredFontSize {
    Pixels(i64),
    Points {
        bits: u64,
        /// Explicit integer `:dpi` on the same spec. `None` means the frame
        /// resolution, which is what `font_pixel_size` uses when `FONT_DPI_INDEX`
        /// is not a fixnum.
        dpi: Option<i64>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredFontSpec {
    pub family: Option<SymId>,
    pub registry: Option<SymId>,
    pub lang: Option<SymId>,
    pub weight: Option<FontWeight>,
    pub slant: Option<FontSlant>,
    pub width: Option<FontWidth>,
    /// GNU `FONT_SIZE_INDEX`. Absent and nil leave the face height in charge.
    /// A fixnum 0 and a float whose `POINT_TO_PIXEL` truncates to 0 are stored
    /// here and open at 1 px: `font_open_entity` increments from that zero
    /// until the font has a positive width and height. That is not the
    /// `pixel_size == 0` arm of `font_find_for_lface`, which only selects the
    /// entity. A negative size stays on the face.
    pub size: Option<StoredFontSize>,
    /// GNU `:otf` requirement (`src/font.c` `font_prop_validate_otf` shape):
    /// `(SCRIPT [LANGSYS [GSUB-FEATURES [GPOS-FEATURES]]])`. A font must
    /// advertise the named OpenType script/lang-system features or it does not
    /// match the spec, exactly as GNU's `font_check_otf` decides.
    pub otf: Option<StoredOtfSpec>,
    pub definition: Option<FontDefinitionMetadata>,
    /// Spec properties GNU `font_match_p` also compares (`src/font.c:2439-2518`)
    /// when `reorder_font_vector` asks whether this entry matches the face's
    /// ASCII font (`src/fontset.c:419`). `:size` uses `Self::size` directly.
    pub ascii_match: StoredFontMatchProps,
}

/// The `font_match_p` inputs of a fontset spec beyond family, registry,
/// style, `:size`, `:lang`, and `:otf` (which [`StoredFontSpec`] carries).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoredFontMatchProps {
    /// `:foundry`; compared with `EQ` against the font's foundry
    /// (`src/font.c:2439-2443`).
    pub foundry: Option<SymId>,
    /// `:adstyle`; compared like `:foundry`.
    pub adstyle: Option<SymId>,
    /// `:script` with its `script-representative-chars` entry read when the
    /// spec is defined (`src/font.c:2483-2518`).
    pub script: Option<StoredFontScript>,
}

/// A `:script` symbol and the characters an ASCII font must cover for the
/// spec to match it (`src/font.c:2485-2518`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct StoredFontScript {
    pub name: SymId,
    pub representative: ScriptRepresentativeChars,
}

/// `(assq SCRIPT script-representative-chars)`, as `font_match_p` reads it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ScriptRepresentativeChars {
    /// No entry, or an entry whose cdr is neither a list nor a vector: no
    /// constraint.
    Unconstrained,
    /// A list: every character must be covered (non-characters skipped).
    All(Vec<u32>),
    /// A vector: at least one character must be covered; a vector with no
    /// characters never matches.
    Any(Vec<u32>),
}

/// The OpenType script/lang-system/feature requirement of a `:otf` spec.
///
/// Tags are owned text because the layout engine compares them against the
/// capability it reads from the font file, outside the evaluator.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct StoredOtfSpec {
    pub script: String,
    pub langsys: StoredOtfLangsys,
    pub gsub: Option<StoredOtfFeatures>,
    pub gpos: Option<StoredOtfFeatures>,
}

/// The second element of a `:otf` spec.
///
/// GNU's `font_prop_validate_otf` re-tests `XCAR (val)` for the second slot
/// (`src/font.c:678`), so a non-symbol LANGSYS is accepted by `font-spec`.
/// `font_check_otf_features` then compares it with `eq` against langsys tag
/// symbols, which can never match, so every feature requirement rejects all
/// fonts. `Unmatchable` preserves that observable outcome.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum StoredOtfLangsys {
    /// nil: prefer the default langsys, else the script's first langsys.
    #[default]
    Default,
    Named(String),
    Unmatchable,
}

/// One `:otf` feature list: `(FEATURE ... [nil FEATURE ...])`.
///
/// Features before the `nil` separator must be present; features after it must
/// be absent (`src/font.c` `font_check_otf_features`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct StoredOtfFeatures {
    pub required: Vec<String>,
    pub forbidden: Vec<String>,
}

/// What a font must have to serve an entry of a fontset. Encoding and
/// repertory remain informational owner data. Spellings are owned before
/// detachment; workers never resolve Lisp symbols.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FontsetRenderingSpec {
    pub family: Option<Arc<str>>,
    pub registry: Option<Arc<str>>,
    pub lang: Option<Arc<str>>,
    pub weight: Option<FontWeight>,
    pub slant: Option<FontSlant>,
    pub width: Option<FontWidth>,
    /// GNU `:otf` requirement; a detached worker must reject fonts that fail it.
    pub otf: Option<StoredOtfSpec>,
    /// GNU `:script` requirement with its `script-representative-chars` entry
    /// (`src/ftfont.c:785-799`, `:889-899`).
    pub script: Option<StoredFontScript>,
    /// GNU `:size` carried to the detached opener. Integer pixels and point
    /// sizes stay distinct until the resolver applies `font_pixel_size`.
    pub size: Option<StoredFontSize>,
}

/// Which font group of a realized fontset an entry belongs to: GNU's `vec` of
/// `fontset_find_font` (`src/fontset.c:553, 689-729`), by the range of
/// characters in the char-table or the fallback slot.
///
/// Two disjoint character ranges (or different stages) do not share opened
/// fonts even when their font specs are equal.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum RealizedFontGroupScope {
    BaseSpecific(Option<(u32, u32)>),
    DefaultSpecific(Option<(u32, u32)>),
    BaseFallback,
    DefaultFallback,
    /// The last search of Neomacs, which belongs to no fontset.
    GenericFallback,
}

/// The fonts that one realized fontset opened for one of its entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenedFontsetFonts {
    /// The base fontset, or `None` for the default fontset.
    pub fontset: Option<String>,
    pub group: RealizedFontGroupScope,
    pub spec: FontsetRenderingSpec,
    /// The XLFD names of the fonts, in the order of the search.
    pub names: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontSpecEntry {
    Font(StoredFontSpec),
    ExplicitNone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontRepertory {
    Charset(SymId),
    CharTableRanges(Vec<(u32, u32)>),
}

/// GNU's font definition (`font_def_new`, `src/fontset.c`): the font spec, its
/// encoding and its optional repertory.
///
/// Encoding determines informational pattern queries; neither field proves
/// that an opened font contains a glyph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontDefinitionMetadata {
    /// The XLFD of the spec as it was requested, which `fontset-info` reports.
    /// It keeps what a rendering request does not need: the foundry, the style
    /// under the name the user gave it, the spacing and the average width.
    pub name: SymId,
    pub encoding: SymId,
    pub repertory: Option<FontRepertory>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct FontsetRangeEntrySnapshot {
    pub from: u32,
    pub to: u32,
    pub entries: Vec<FontSpecEntry>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct FontsetDataSnapshot {
    pub ranges: Vec<FontsetRangeEntrySnapshot>,
    pub fallback: Option<Vec<FontSpecEntry>>,
    /// GNU `FONTSET_ASCII` (char-table extras[2]), the ASCII font name.
    pub ascii: Option<LispString>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct FontsetRegistrySnapshot {
    pub ordered_names: Vec<LispString>,
    pub alias_to_name: Vec<(LispString, LispString)>,
    pub fontsets: Vec<(LispString, FontsetDataSnapshot)>,
    pub generation: u64,
}

static_assertions::assert_not_impl_any!(FontsetRegistrySnapshot: Send, Sync);
