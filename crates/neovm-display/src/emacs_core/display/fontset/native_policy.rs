//! Immutable rendering authority retained by detached native font workers.
//!
//! The fontset owner resolves symbol spellings at mutation/restore. Capturing a
//! character clones two shared slices; it neither copies nor limits the chain.

use super::{
    DEFAULT_FONTSET_NAME, FontRepertory, FontSpecEntry, FontSpecEntryExt, FontsetData,
    StoredFontSpec, fontset_name_spelling, registry,
};
use crate::emacs_core::fontset::StoredFontSpecExt;
use crate::face::{FontSlant, FontWeight, FontWidth};
use neovm_text::emacs_core::charset::charset_canonical_name;
use neovm_value::intern::{SymId, resolve_sym_lisp_string};
use std::borrow::Cow;
use std::num::NonZeroU64;
use std::ops::Deref;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

/// Native spelling of a Lisp font name, without exposing storage sentinels.
///
/// Exact Lisp bytes remain in the informational fontset owner. Native APIs
/// accept Unicode text, so non-Unicode Emacs characters use the canonical
/// lossy conversion at this one boundary. Ordinary UTF-8 names are borrowed.
pub fn native_font_name(symbol: SymId) -> Cow<'static, str> {
    let name = resolve_sym_lisp_string(symbol);
    match name.as_utf8_str() {
        Some(text) => Cow::Borrowed(text),
        None => Cow::Owned(neovm_value::emacs_char::to_utf8_lossy(name.as_bytes())),
    }
}

/// Revision of the complete font-selection policy, including family aliases.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FontSelectionRevision(NonZeroU64);

/// Four-stage GNU `fontset_font` (`src/fontset.c:759-815`) rendering groups
/// paired with their detached worker rendering views.
pub type CapturedFontsetStageGroups =
    super::FontsetRenderingGroups<(FontSpecEntry, FontsetRenderingEntry)>;

impl FontSelectionRevision {
    /// Legacy query-cache keys store this authority as its numeric generation.
    pub fn get(self) -> u64 {
        self.0.get()
    }
}

impl TryFrom<u64> for FontSelectionRevision {
    type Error = FontsetCaptureError;

    fn try_from(generation: u64) -> Result<Self, Self::Error> {
        NonZeroU64::new(generation)
            .map(Self)
            .ok_or(FontsetCaptureError::InvalidRevision)
    }
}

/// Acquisition failure is independent of the number of font alternatives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FontsetCaptureError {
    #[error("fontset selection authority is unavailable")]
    Unavailable,
    #[error("the default fontset is missing")]
    MissingDefault,
    #[error("fontset selection authority has no initialized revision")]
    InvalidRevision,
}

/// Rendering fields only: encoding/repertory remain informational owner data.
/// Spellings are owned before detachment; workers never resolve Lisp symbols.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontsetRenderingSpec {
    pub family: Option<Arc<str>>,
    pub registry: Option<Arc<str>>,
    pub lang: Option<Arc<str>>,
    pub weight: Option<FontWeight>,
    pub slant: Option<FontSlant>,
    pub width: Option<FontWidth>,
    /// GNU `:otf` requirement; a detached worker must reject fonts that fail it.
    pub otf: Option<super::StoredOtfSpec>,
    /// GNU `:script` requirement with its `script-representative-chars` entry
    /// (`src/ftfont.c:785-799`, `:889-899`).
    pub script: Option<super::StoredFontScript>,
    /// GNU `:size` carried to the detached opener. Integer pixels and point
    /// sizes stay distinct until the resolver applies `font_pixel_size`.
    pub size: Option<super::StoredFontSize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontsetRenderingEntry {
    Font(FontsetRenderingSpec),
    ExplicitNone,
}

/// The original and detached views can only be constructed together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StoredFontsetEntry {
    original: FontSpecEntry,
    rendering: FontsetRenderingEntry,
    /// Canonical `FontRepertory::Charset` symbol captured on the owner thread
    /// when the entry was stored, so detached workers compare canonical
    /// charset identities without consulting thread-local `CHARSET_REGISTRY`.
    canonical_repertory: Option<SymId>,
}

impl From<FontSpecEntry> for StoredFontsetEntry {
    fn from(original: FontSpecEntry) -> Self {
        let canonical_repertory = entry_repertory_charset(&original).map(charset_canonical_name);
        let rendering = match &original {
            FontSpecEntry::Font(spec) => {
                let spec = spec.for_rendering();
                FontsetRenderingEntry::Font(FontsetRenderingSpec {
                    family: spec
                        .family
                        .map(|name| Arc::from(native_font_name(name).as_ref())),
                    registry: spec
                        .registry
                        .map(|name| Arc::from(native_font_name(name).as_ref())),
                    lang: spec
                        .lang
                        .map(|name| Arc::from(native_font_name(name).as_ref())),
                    weight: spec.weight,
                    slant: spec.slant,
                    width: spec.width,
                    otf: spec.otf.clone(),
                    script: spec.ascii_match.script.clone(),
                    size: spec.size,
                })
            }
            FontSpecEntry::ExplicitNone => FontsetRenderingEntry::ExplicitNone,
        };
        Self {
            original,
            rendering,
            canonical_repertory,
        }
    }
}

impl StoredFontsetEntry {
    pub(super) fn original(&self) -> &FontSpecEntry {
        &self.original
    }

    fn rendering(&self) -> &FontsetRenderingEntry {
        &self.rendering
    }

    fn canonical_repertory(&self) -> Option<SymId> {
        self.canonical_repertory
    }
}

/// Immutable storage: split ranges and worker captures share an owner's chain.
#[derive(Clone, Debug, Default)]
pub(super) struct SharedFontsetEntries(Arc<FontsetChain>);

#[derive(Debug, Default)]
pub(super) struct FontsetChain {
    entries: Box<[StoredFontsetEntry]>,
    /// The chain in charset-priority order for one preference revision, so
    /// every range and capture that shares this chain shares one ordering.
    /// `None` inside means the entries are already in that order.
    ordered: Mutex<Option<(u64, Option<SharedFontsetEntries>)>>,
}

impl PartialEq for SharedFontsetEntries {
    fn eq(&self, other: &Self) -> bool {
        // Ranges split from one chain, and every piece one update rewrote
        // from the same chain, share it; only distinct chains compare entries.
        Arc::ptr_eq(&self.0, &other.0) || self.0.entries == other.0.entries
    }
}

impl Eq for SharedFontsetEntries {}

/// Which chain allocation a [`SharedFontsetEntries`] holds. Two holders of
/// one chain have the same identity; an identity names a chain only while
/// some holder keeps it alive, since a freed address can be reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct ChainIdentity(*const FontsetChain);

impl SharedFontsetEntries {
    pub(super) fn identity(&self) -> ChainIdentity {
        ChainIdentity(Arc::as_ptr(&self.0))
    }
}

/// The preferred charsets by canonical name: GNU's `Vcharset_ordered_list`
/// up to `Vcharset_non_preferred_head`, published by the charset registry
/// whenever its order changes (GNU bumps `charset_ordered_list_tick` there).
/// Fontset encodings are canonicalized when the entry is defined, as GNU
/// stores a charset id, so names compare directly.  Kept outside the fontset
/// registry so a fontset restore cannot drop it, and process-wide like that
/// registry so detached native workers read the same order.
#[derive(Default)]
struct CharsetPreference {
    revision: u64,
    charsets: Vec<SymId>,
}

static CHARSET_PREFERENCE: RwLock<CharsetPreference> = RwLock::new(CharsetPreference {
    revision: 0,
    charsets: Vec::new(),
});

/// GNU `Vcurrent_iso639_language` (`src/charset.c:2438`): the ISO639 symbols
/// the current language environment accepts. `reorder_font_vector` reads it
/// for a spec that names `:lang` without a charset definition, so this is
/// process-wide like the charset preference (detached native workers read it
/// too).
static CURRENT_ISO639_LANGUAGES: RwLock<Vec<SymId>> = RwLock::new(Vec::new());

#[cfg(test)]
pub(crate) fn publish_current_iso639_languages(languages: Vec<SymId>) -> bool {
    publish_current_iso639_languages_slice(&languages)
}

/// Record `current-iso639-language`. The value is a symbol or a list of
/// symbols; an empty slice means GNU's `nil` (nothing is accepted).
///
/// GNU caches the reordered group under `charset_ordered_list_tick`, which
/// moves when the charset priorities move with a language environment. Bump
/// the same revision so a language-only change recomputes cached chain orders.
///
/// Takes a read lock first so unchanged `current-iso639-language` values avoid
/// write-lock contention and `Vec` allocations.
pub(crate) fn publish_current_iso639_languages_slice(languages: &[SymId]) -> bool {
    {
        let slot = CURRENT_ISO639_LANGUAGES
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        if slot.as_slice() == languages {
            return false;
        }
    }
    let mut slot = CURRENT_ISO639_LANGUAGES
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    if slot.as_slice() == languages {
        return false;
    }
    slot.clear();
    slot.extend_from_slice(languages);
    drop(slot);
    let mut preference = CHARSET_PREFERENCE
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    preference.revision = preference.revision.wrapping_add(1);
    true
}

/// GNU's `EQ (lang, Vcurrent_iso639_language)` / `Fmemq` test. A poisoned
/// lock accepts every language: never penalize on a broken read.
fn current_language_accepts(lang: SymId) -> bool {
    CURRENT_ISO639_LANGUAGES
        .read()
        .map(|languages| languages.iter().any(|current| *current == lang))
        .unwrap_or(true)
}

/// Record a new charset preference.  The preference and the font-selection
/// revision change under one fontset-registry write lock, so a capture, which
/// holds the registry read lock, never pairs the new order with the old
/// revision.  Lock order: registry, then preference.
pub(crate) fn publish_charset_preference(preferred: Vec<SymId>) {
    // Both values are always complete, so a poisoned lock still holds usable
    // ones.
    let mut registry = registry().write().unwrap_or_else(PoisonError::into_inner);
    let mut preference = CHARSET_PREFERENCE
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    if preference.charsets == preferred {
        return;
    }
    preference.charsets = preferred;
    preference.revision = preference.revision.wrapping_add(1);
    registry.generation = registry.generation.wrapping_add(1);
}

impl SharedFontsetEntries {
    pub(super) fn from_stored_entries(entries: Vec<StoredFontsetEntry>) -> Self {
        Self(Arc::new(FontsetChain {
            entries: entries.into(),
            ordered: Mutex::new(None),
        }))
    }

    /// The entries in the order GNU's `reorder_font_vector` (src/fontset.c)
    /// tries them: an entry whose encoding charset comes earlier among the
    /// preferred charsets goes first, every non-preferred encoding ranks after
    /// all preferred ones, and ties keep their definition order.
    ///
    /// GNU's `:otf` exemption is applied (a spec with `:otf` takes no
    /// charset-rank penalty). A spec with no encoding keeps its definition
    /// order unless it names a `:lang` the current language environment does
    /// not accept, which sets the `0x100` non-preferred bit
    /// (`src/fontset.c:418-439`); [`Self::in_charset_order_matching`] removes
    /// that penalty when `font_match_p (spec, face->ascii_face->font)`
    /// succeeds. An `ExplicitNone` ends the chain, so only the entries before
    /// it are reordered. The no-match order is computed once per preference
    /// revision and shared by every holder of this chain.
    pub(super) fn in_charset_order(&self) -> Self {
        let preference = CHARSET_PREFERENCE
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let mut cache = self
            .0
            .ordered
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((revision, ordered)) = cache.as_ref()
            && *revision == preference.revision
        {
            return ordered.clone().unwrap_or_else(|| self.clone());
        }
        let ordered = self.sorted_by(&preference.charsets, &|_| false);
        *cache = Some((preference.revision, ordered.clone()));
        ordered.unwrap_or_else(|| self.clone())
    }

    /// Same order as [`Self::in_charset_order`], except a penalized spec for
    /// which `matches` is true takes rank 0, as GNU does when
    /// `font_match_p (spec, face->ascii_face->font)` succeeds
    /// (`src/fontset.c:419`).
    pub(super) fn in_charset_order_matching(
        &self,
        matches: &dyn Fn(&StoredFontSpec) -> bool,
    ) -> Self {
        let preference = CHARSET_PREFERENCE
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        self.sorted_by(&preference.charsets, matches)
            .unwrap_or_else(|| self.clone())
    }

    /// Whether an ASCII font match could change this chain's order (i.e. at
    /// least two entries precede `ExplicitNone` and some entry takes a
    /// non-zero penalty). Chains where this is false skip the ASCII-font
    /// lookup completely.
    pub(super) fn needs_ascii_font_for_reordering(&self) -> bool {
        let entries = &self.0.entries;
        let end = entries
            .iter()
            .position(|entry| matches!(entry.original(), FontSpecEntry::ExplicitNone))
            .unwrap_or(entries.len());
        if end <= 1 {
            return false;
        }
        let preference = CHARSET_PREFERENCE
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let preferred = &preference.charsets;
        let mut saw_nonzero = false;
        for entry in &entries[..end] {
            let base = entry_base_rank(entry.original(), preferred);
            if base > 0 {
                saw_nonzero = true;
                break;
            }
        }
        saw_nonzero
    }

    /// A copy sorted by GNU `reorder_font_vector` rank, or `None` when
    /// already in that order.
    fn sorted_by(
        &self,
        preferred: &[SymId],
        matches: &dyn Fn(&StoredFontSpec) -> bool,
    ) -> Option<Self> {
        let entries = &self.0.entries;
        let end = entries
            .iter()
            .position(|entry| matches!(entry.original(), FontSpecEntry::ExplicitNone))
            .unwrap_or(entries.len());
        if end <= 1 {
            return None;
        }
        let ranks: Vec<usize> = entries[..end]
            .iter()
            .map(|entry| {
                let base = entry_base_rank(entry.original(), preferred);
                if base == 0 {
                    return 0;
                }
                match entry.original() {
                    FontSpecEntry::Font(spec) if matches(spec) => 0,
                    _ => base,
                }
            })
            .collect();
        if ranks.is_sorted() {
            return None;
        }
        let mut ordered: Vec<_> = ranks.into_iter().zip(entries[..end].iter()).collect();
        ordered.sort_by_key(|(rank, _)| *rank);
        let mut ordered: Vec<_> = ordered
            .into_iter()
            .map(|(_, entry)| entry.clone())
            .collect();
        ordered.extend_from_slice(&entries[end..]);
        Some(Self::from_stored_entries(ordered))
    }

    /// GNU `fontset_find_font` (`src/fontset.c:573-615`, `:984-1003`):
    /// when the text at `pos` carries an explicit `charset` text property
    /// (`preferred_charset = Some(sym)`), scan up to the first `nil`
    /// (`ExplicitNone`) sentinel for the first reordered spec whose
    /// `FONT_DEF_REPERTORY` equals that charset and try it first while
    /// preserving the order of the remaining entries.
    ///
    /// When `preferred_charset` is `None` (GNU `charset_id == -1`, the case
    /// for all ordinary text without a `charset` text property), this is a
    /// no-op so charset-priority / ASCII-font reordering is preserved intact.
    pub(super) fn with_preferred_charset(&self, preferred_charset: Option<SymId>) -> Self {
        self.with_preferred_charset_canonical(preferred_charset.map(charset_canonical_name))
    }

    /// Detached-safe variant of [`Self::with_preferred_charset`] that compares
    /// already-canonicalized owner-thread charset symbols without consulting
    /// thread-local `CHARSET_REGISTRY`.
    pub(super) fn with_preferred_charset_canonical(&self, canonical_target: Option<SymId>) -> Self {
        let Some(target) = canonical_target else {
            return self.clone();
        };
        let index = self
            .0
            .entries
            .iter()
            .take_while(|entry| !matches!(entry.original(), FontSpecEntry::ExplicitNone))
            .position(|entry| entry.canonical_repertory() == Some(target));
        let Some(index) = index else {
            return self.clone();
        };
        if index == 0 {
            return self.clone();
        }
        let mut entries = self.0.entries.to_vec();
        let matched = entries.remove(index);
        entries.insert(0, matched);
        Self::from_stored_entries(entries)
    }

    pub(super) fn as_slice(&self) -> &[StoredFontsetEntry] {
        &self.0.entries
    }
}

/// Return the `FontRepertory::Charset` symbol recorded on `entry`, if any.
pub fn entry_repertory_charset(entry: &FontSpecEntry) -> Option<SymId> {
    match entry {
        FontSpecEntry::Font(spec) => spec
            .definition
            .as_ref()
            .and_then(|definition| definition.repertory.as_ref())
            .and_then(|repertory| match repertory {
                FontRepertory::Charset(name) => Some(*name),
                FontRepertory::CharTableRanges(_) => None,
            }),
        FontSpecEntry::ExplicitNone => None,
    }
}

/// Whether `repertory` matches `preferred_charset` (either directly or via
/// canonical charset name, matching GNU `fontset_find_font`'s `EQ (repertory,
/// lcsetid)` check at `src/fontset.c:573-592`).
pub fn repertory_charset_matches(repertory: SymId, preferred_charset: SymId) -> bool {
    repertory == preferred_charset
        || charset_canonical_name(repertory) == charset_canonical_name(preferred_charset)
}

/// Whether `entry`'s fontset definition repertory matches `preferred_charset`
/// (matching GNU `fontset_find_font`'s `EQ (repertory, lcsetid)` check at
/// `src/fontset.c:573-592`).
pub fn entry_matches_preferred_charset(entry: &FontSpecEntry, preferred_charset: SymId) -> bool {
    entry_repertory_charset(entry)
        .is_some_and(|repertory| repertory_charset_matches(repertory, preferred_charset))
}

impl SharedFontsetEntries {
    pub(super) fn to_original_entries(&self) -> Vec<FontSpecEntry> {
        self.0
            .entries
            .iter()
            .map(|entry| entry.original.clone())
            .collect()
    }
}

impl From<Vec<FontSpecEntry>> for SharedFontsetEntries {
    fn from(entries: Vec<FontSpecEntry>) -> Self {
        Self::from_stored_entries(entries.into_iter().map(StoredFontsetEntry::from).collect())
    }
}

impl Deref for SharedFontsetEntries {
    type Target = [StoredFontsetEntry];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

/// A character's ordered alternatives and the revision that owns their data.
/// No live registry or evaluator is consulted by this object's iterator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedFontsetChain {
    revision: FontSelectionRevision,
    specific: SharedFontsetEntries,
    default_specific: SharedFontsetEntries,
    fallback: SharedFontsetEntries,
    default_fallback: SharedFontsetEntries,
    /// Original definition-order entries retained only when charset/repertory
    /// reordering produced a distinct slice, so `rendering_stage_groups_matching`
    /// can recompute `reorder_font_vector` without bumping `Arc` strong counts
    /// in the common already-ordered case.
    raw_specific: Option<SharedFontsetEntries>,
    raw_default_specific: Option<SharedFontsetEntries>,
    raw_fallback: Option<SharedFontsetEntries>,
    raw_default_fallback: Option<SharedFontsetEntries>,
    base_specific_range: Option<(u32, u32)>,
    default_specific_range: Option<(u32, u32)>,
    has_separate_default: bool,
}

fn capture_stage(
    raw: SharedFontsetEntries,
) -> (SharedFontsetEntries, Option<SharedFontsetEntries>) {
    let ordered = raw.in_charset_order();
    let kept_raw = (!Arc::ptr_eq(&raw.0, &ordered.0)).then_some(raw);
    (ordered, kept_raw)
}

impl CapturedFontsetChain {
    fn from_data(revision: FontSelectionRevision, data: &FontsetData, ch: char) -> Self {
        Self::from_base_and_default(revision, data, None, ch)
    }

    fn from_base_and_default(
        revision: FontSelectionRevision,
        data: &FontsetData,
        separate_default: Option<&FontsetData>,
        ch: char,
    ) -> Self {
        let code = ch as u32;
        let (specific, raw_specific) = capture_stage(data.raw_specific_entries(code));
        let base_specific_range = data.specific_range_bounds(code);
        let (fallback, raw_fallback) = capture_stage(data.raw_fallback_entries());
        let (
            default_specific,
            raw_default_specific,
            default_specific_range,
            default_fallback,
            raw_default_fallback,
            has_separate_default,
        ) = match separate_default {
            Some(default_data) => {
                let (ds, raw_ds) = capture_stage(default_data.raw_specific_entries(code));
                let ds_range = default_data.specific_range_bounds(code);
                let (df, raw_df) = capture_stage(default_data.raw_fallback_entries());
                (ds, raw_ds, ds_range, df, raw_df, true)
            }
            None => (
                SharedFontsetEntries::default(),
                None,
                None,
                SharedFontsetEntries::default(),
                None,
                false,
            ),
        };
        Self {
            revision,
            specific,
            default_specific,
            fallback,
            default_fallback,
            raw_specific,
            raw_default_specific,
            raw_fallback,
            raw_default_fallback,
            base_specific_range,
            default_specific_range,
            has_separate_default,
        }
    }

    fn raw_specific(&self) -> &SharedFontsetEntries {
        self.raw_specific.as_ref().unwrap_or(&self.specific)
    }

    fn raw_default_specific(&self) -> &SharedFontsetEntries {
        self.raw_default_specific
            .as_ref()
            .unwrap_or(&self.default_specific)
    }

    fn raw_fallback(&self) -> &SharedFontsetEntries {
        self.raw_fallback.as_ref().unwrap_or(&self.fallback)
    }

    fn raw_default_fallback(&self) -> &SharedFontsetEntries {
        self.raw_default_fallback
            .as_ref()
            .unwrap_or(&self.default_fallback)
    }

    pub fn revision(&self) -> FontSelectionRevision {
        self.revision
    }

    /// Whether an ASCII font match can change the ordering of any captured stage.
    pub fn needs_ascii_font_for_reordering(&self) -> bool {
        self.raw_specific().needs_ascii_font_for_reordering()
            || self
                .raw_default_specific()
                .needs_ascii_font_for_reordering()
            || self.raw_fallback().needs_ascii_font_for_reordering()
            || self
                .raw_default_fallback()
                .needs_ascii_font_for_reordering()
    }

    /// Four-stage rendering groups matching GNU `fontset_font`
    /// (`src/fontset.c:759-815`) for worker-thread character resolution.
    pub fn rendering_stage_groups(&self) -> CapturedFontsetStageGroups {
        self.rendering_stage_groups_for_charset(None)
    }

    /// Four-stage rendering groups with optional GNU `charset` text-property
    /// repertory promotion (`src/fontset.c:573-615`, `:984-1003`) applied to
    /// the character-specific stages (while fallback stages preserve their
    /// repertory symbols so `RealizedFontset` promotes `preferred_charset`
    /// after `order_fallback_group`, matching canonical resolution).
    pub fn rendering_stage_groups_for_charset(
        &self,
        preferred_charset: Option<SymId>,
    ) -> CapturedFontsetStageGroups {
        self.rendering_stage_groups_for_canonical_charset(
            preferred_charset.map(charset_canonical_name),
        )
    }

    /// Detached-safe variant of [`Self::rendering_stage_groups_for_charset`]
    /// taking a charset symbol already canonicalized on the evaluator thread,
    /// so worker threads never read their private `CHARSET_REGISTRY`.
    pub fn rendering_stage_groups_for_canonical_charset(
        &self,
        canonical_preferred_charset: Option<SymId>,
    ) -> CapturedFontsetStageGroups {
        super::FontsetRenderingGroups {
            base_specific: rendering_view(
                &self
                    .specific
                    .with_preferred_charset_canonical(canonical_preferred_charset),
            ),
            base_specific_range: self.base_specific_range,
            default_specific: rendering_view(
                &self
                    .default_specific
                    .with_preferred_charset_canonical(canonical_preferred_charset),
            ),
            default_specific_range: self.default_specific_range,
            base_fallback: rendering_view(&self.fallback),
            base_fallback_repertories: repertory_charsets_view(&self.fallback),
            default_fallback: rendering_view(&self.default_fallback),
            default_fallback_repertories: repertory_charsets_view(&self.default_fallback),
            has_separate_default: self.has_separate_default,
        }
    }

    /// Same four-stage groups as [`Self::rendering_stage_groups`], with GNU
    /// `reorder_font_vector`'s `font_match_p (spec, face->ascii_face->font)`
    /// promotion applied identically to the canonical path.
    pub fn rendering_stage_groups_matching(
        &self,
        matches: &dyn Fn(&StoredFontSpec) -> bool,
    ) -> CapturedFontsetStageGroups {
        self.rendering_stage_groups_matching_for_canonical_charset(None, matches)
    }

    /// Same four-stage groups as [`Self::rendering_stage_groups_matching`],
    /// with GNU `charset` text-property repertory promotion applied identically
    /// to canonical `rendering_groups_for_fontset_char_matching_with_charset`.
    pub fn rendering_stage_groups_matching_for_charset(
        &self,
        preferred_charset: Option<SymId>,
        matches: &dyn Fn(&StoredFontSpec) -> bool,
    ) -> CapturedFontsetStageGroups {
        self.rendering_stage_groups_matching_for_canonical_charset(
            preferred_charset.map(charset_canonical_name),
            matches,
        )
    }

    /// Detached-safe variant of [`Self::rendering_stage_groups_matching_for_charset`]
    /// taking a charset symbol already canonicalized on the evaluator thread.
    pub fn rendering_stage_groups_matching_for_canonical_charset(
        &self,
        canonical_preferred_charset: Option<SymId>,
        matches: &dyn Fn(&StoredFontSpec) -> bool,
    ) -> CapturedFontsetStageGroups {
        let reorder = |entries: &SharedFontsetEntries| entries.in_charset_order_matching(matches);
        let base_fallback = reorder(self.raw_fallback());
        let default_fallback = if self.has_separate_default {
            Some(reorder(self.raw_default_fallback()))
        } else {
            None
        };
        super::FontsetRenderingGroups {
            base_specific: rendering_view(
                &reorder(self.raw_specific())
                    .with_preferred_charset_canonical(canonical_preferred_charset),
            ),
            base_specific_range: self.base_specific_range,
            default_specific: if self.has_separate_default {
                rendering_view(
                    &reorder(self.raw_default_specific())
                        .with_preferred_charset_canonical(canonical_preferred_charset),
                )
            } else {
                Vec::new()
            },
            default_specific_range: if self.has_separate_default {
                self.default_specific_range
            } else {
                None
            },
            base_fallback: rendering_view(&base_fallback),
            base_fallback_repertories: repertory_charsets_view(&base_fallback),
            default_fallback: default_fallback
                .as_ref()
                .map(rendering_view)
                .unwrap_or_default(),
            default_fallback_repertories: default_fallback
                .as_ref()
                .map(repertory_charsets_view)
                .unwrap_or_default(),
            has_separate_default: self.has_separate_default,
        }
    }

    /// Flat diagnostic/test view concatenating all four captured stage groups
    /// in order (`specific`, `default_specific`, `fallback`, `default_fallback`)
    /// with `ExplicitNone` sentinels left visible.
    ///
    /// Because stage-1 `ExplicitNone` skips only stage 3 (and still consults
    /// stage 2) while stage-2 `ExplicitNone` skips only stage 4, rendering
    /// callers must use [`Self::rendering_stage_groups`] rather than stopping
    /// at the first `ExplicitNone` in this flat iterator.
    pub fn iter(&self) -> impl Iterator<Item = &FontsetRenderingEntry> {
        self.specific
            .iter()
            .chain(self.default_specific.iter())
            .chain(self.fallback.iter())
            .chain(self.default_fallback.iter())
            .map(StoredFontsetEntry::rendering)
    }
}

fn rendering_view(entries: &SharedFontsetEntries) -> Vec<(FontSpecEntry, FontsetRenderingEntry)> {
    entries
        .iter()
        .filter_map(|entry| {
            let spec = entry
                .original()
                .for_lookup(0, super::FontsetLookupPurpose::Rendering)?;
            Some((spec, entry.rendering().clone()))
        })
        .collect()
}

fn repertory_charsets_view(entries: &SharedFontsetEntries) -> Vec<Option<SymId>> {
    entries
        .iter()
        .filter_map(|entry| {
            entry
                .original()
                .for_lookup(0, super::FontsetLookupPurpose::Rendering)?;
            Some(entry.canonical_repertory())
        })
        .collect()
}

/// GNU `reorder_font_vector` base penalty (`src/fontset.c:413-451`) before
/// applying the `font_match_p` exemption.
fn entry_base_rank(entry: &FontSpecEntry, preferred: &[SymId]) -> usize {
    match entry {
        // `:otf` is preferable regardless of encoding and language.
        FontSpecEntry::Font(spec) if spec.otf.is_some() => 0,
        FontSpecEntry::Font(spec) => match spec.definition.as_ref() {
            Some(definition) => preferred
                .iter()
                .position(|charset| *charset == definition.encoding)
                .unwrap_or(preferred.len()),
            None => match spec.lang {
                Some(lang) if !current_language_accepts(lang) => 1,
                _ => 0,
            },
        },
        FontSpecEntry::ExplicitNone => 0,
    }
}

/// The opened ASCII font (`face->ascii_face->font`) as `font_match_p` sees it
/// (`src/font.c:2439-2518`).
pub struct AsciiFontProbe<'a> {
    pub family: &'a str,
    pub foundry: Option<&'a str>,
    pub weight_css: Option<u16>,
    pub slant: FontSlant,
    pub width: Option<FontWidth>,
    /// Realized pixel size. A spec `:size` must score 0 against it.
    pub pixel_size: Option<u32>,
    /// Frame resolution (DPI) for converting float point `:size` via GNU
    /// `font_pixel_size` (`POINT_TO_PIXEL`, `src/font.c:2445-2452`).
    pub frame_dpi: Option<f64>,
    pub covers: &'a dyn Fn(u32) -> bool,
}

/// GNU `font_match_p` (`src/font.c:2433-2537`) for the properties a fontset
/// spec stores, used to drop the charset/language penalty in
/// `reorder_font_vector`.
pub fn stored_spec_matches_ascii_font(spec: &StoredFontSpec, ascii: &AsciiFontProbe<'_>) -> bool {
    // GNU `EQ (AREF (spec, i), AREF (font, i))` on interned symbols
    // (`src/font.c:2439-2443`) is case-sensitive.
    if let Some(family) = spec.family
        && native_font_name(family) != ascii.family
    {
        return false;
    }
    if let Some(registry) = spec.registry
        && native_font_name(registry) != "iso10646-1"
    {
        return false;
    }
    if let Some(spec_foundry) = spec.ascii_match.foundry
        && let Some(font_foundry) = ascii.foundry
        && native_font_name(spec_foundry) != font_foundry
    {
        return false;
    }
    if let Some(spec_weight) = spec.weight
        && let Some(font_css) = ascii.weight_css
    {
        let font_code = FontWeight::from_css_weight(font_css).gnu_numeric();
        if reorder_weight_code(spec_weight) != font_code {
            return false;
        }
    }
    if let Some(slant) = spec.slant
        && slant.gnu_numeric() != ascii.slant.gnu_numeric()
    {
        return false;
    }
    if let Some(width) = spec.width
        && let Some(font_width) = ascii.width
        && width.gnu_numeric() != font_width.gnu_numeric()
    {
        return false;
    }
    // Opened ASCII fonts carry no `:lang` extra, so a requested language
    // fails `assq_no_quit (QClang, font_extra)` (`src/font.c:2463-2467`).
    if spec.lang.is_some() {
        return false;
    }
    if let Some(size) = spec.size {
        let Some(pixel_size) = ascii.pixel_size else {
            return false;
        };
        let spec_px = match size {
            super::StoredFontSize::Pixels(pixels) => pixels,
            super::StoredFontSize::Points { bits, dpi } => {
                let Some(res) = dpi.map(|d| d as f64).or(ascii.frame_dpi) else {
                    return false;
                };
                if res <= 0.0 {
                    return false;
                }
                let pt = f64::from_bits(bits);
                // GNU `POINT_TO_PIXEL` (`src/font.h:572`): `(pt * res / 72.27 + 0.5)`.
                ((pt * res / 72.27) + 0.5).floor() as i64
            }
        };
        if spec_px != i64::from(pixel_size) {
            return false;
        }
    }
    match spec
        .ascii_match
        .script
        .as_ref()
        .map(|script| &script.representative)
    {
        None | Some(super::ScriptRepresentativeChars::Unconstrained) => true,
        Some(super::ScriptRepresentativeChars::All(chars)) => {
            chars.iter().all(|ch| (ascii.covers)(*ch))
        }
        Some(super::ScriptRepresentativeChars::Any(chars)) => {
            !chars.is_empty() && chars.iter().any(|ch| (ascii.covers)(*ch))
        }
    }
}

/// GNU weight code after `>> 8`. `book` is 75 and `normal` is 80
/// (`src/font.c` `weight_table`); [`FontWeight::gnu_numeric`] maps both to 80.
fn reorder_weight_code(weight: FontWeight) -> u16 {
    match weight {
        FontWeight::Book => 75,
        other => other.gnu_numeric(),
    }
}

static_assertions::assert_impl_all!(CapturedFontsetChain: Send, Sync, Clone, std::fmt::Debug);
static_assertions::assert_impl_all!(FontsetRenderingEntry: Send, Sync, Clone, std::fmt::Debug);

/// Acquire the default fontset's character-specific and fallback chain by
/// reference. A long configured chain is valid policy, never Unsupported.
pub fn capture_default_fontset_chain(
    ch: char,
) -> Result<CapturedFontsetChain, FontsetCaptureError> {
    capture_fontset_chain(None, ch)
}

/// Acquire `fontset`'s 4-stage rendering chain (falling back to the default
/// fontset per GNU `fontset_font`, `src/fontset.c:759-815`) by reference.
pub fn capture_fontset_chain(
    fontset: Option<&str>,
    ch: char,
) -> Result<CapturedFontsetChain, FontsetCaptureError> {
    let slot = registry()
        .read()
        .map_err(|_| FontsetCaptureError::Unavailable)?;
    let revision = FontSelectionRevision::try_from(slot.generation)?;
    let default_data = slot
        .fontsets
        .get(&fontset_name_spelling(DEFAULT_FONTSET_NAME))
        .ok_or(FontsetCaptureError::MissingDefault)?;
    if let Some(base_name) = slot.resolve_rendering_base(fontset)
        && let Some(base_data) = slot.fontsets.get(&base_name)
    {
        return Ok(CapturedFontsetChain::from_base_and_default(
            revision,
            base_data,
            Some(default_data),
            ch,
        ));
    }
    Ok(CapturedFontsetChain::from_data(revision, default_data, ch))
}

#[cfg(test)]
#[path = "tests/native_policy_test.rs"]
mod tests;
