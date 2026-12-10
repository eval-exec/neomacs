//! Immutable rendering authority retained by detached native font workers.
//!
//! The fontset owner resolves symbol spellings at mutation/restore. Capturing a
//! character clones two shared slices; it neither copies nor limits the chain.

use super::{
    DEFAULT_FONTSET_NAME, FontSpecEntry, FontSpecEntryExt, FontsetData, fontset_name_spelling,
    registry,
};
use crate::emacs_core::fontset::StoredFontSpecExt;
use crate::face::{FontSlant, FontWeight, FontWidth};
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontsetRenderingEntry {
    Font(FontsetRenderingSpec),
    ExplicitNone,
}

/// Observable properties of `face->ascii_face->font` checked by GNU's
/// `reorder_font_vector` (`src/fontset.c:387-465`) via `font_match_p`
/// (`src/font.c:2433-2537`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AsciiFontMatchRef<'a> {
    pub family: &'a str,
    pub weight: Option<u16>,
    pub slant: FontSlant,
    pub width: Option<FontWidth>,
}

impl AsciiFontMatchRef<'_> {
    /// GNU `font_match_p(font_spec, face->ascii_face->font)` (`src/font.c:2433-2537`)
    /// for the properties retained on a fontset entry.
    pub fn matches_rendering_spec(self, spec: &FontsetRenderingSpec) -> bool {
        if let Some(family) = spec.family.as_deref()
            && !family.eq_ignore_ascii_case(self.family)
        {
            return false;
        }
        // GNU FreeType/Fontconfig/HarfBuzz/CoreText/DirectWrite ASCII fonts
        // carry `FONT_REGISTRY_INDEX == iso10646-1` (`src/ftfont.c:244`).
        if let Some(registry) = spec.registry.as_deref()
            && !registry.eq_ignore_ascii_case("iso10646-1")
        {
            return false;
        }
        if let Some(weight) = spec.weight
            && let Some(actual_weight) = self.weight
            && weight.css_weight() != actual_weight
        {
            return false;
        }
        if let Some(slant) = spec.slant
            && slant.gnu_numeric() != self.slant.gnu_numeric()
        {
            return false;
        }
        if let Some(width) = spec.width
            && let Some(actual_width) = self.width
            && width.gnu_numeric() != actual_width.gnu_numeric()
        {
            return false;
        }
        // GNU `font_match_p` checks `assq_no_quit(QClang, font_extra)`.
        // Opened ASCII fonts carry no `:lang` tag, so a spec requesting
        // `:lang` does not match `face->ascii_face->font`.
        if spec.lang.is_some() {
            return false;
        }
        true
    }
}

/// The original and detached views can only be constructed together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StoredFontsetEntry {
    original: FontSpecEntry,
    rendering: FontsetRenderingEntry,
}

impl From<FontSpecEntry> for StoredFontsetEntry {
    fn from(original: FontSpecEntry) -> Self {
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
                })
            }
            FontSpecEntry::ExplicitNone => FontsetRenderingEntry::ExplicitNone,
        };
        Self {
            original,
            rendering,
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
}

/// Immutable storage: split ranges and worker captures share an owner's chain.
#[derive(Clone, Debug, Default)]
pub(super) struct SharedFontsetEntries(Arc<FontsetChain>);

#[derive(Clone, Debug)]
struct CachedCharsetOrder {
    /// `None` inside means the entries are already in charset-priority order.
    ordered: Option<SharedFontsetEntries>,
    /// Base charset-priority penalty (`0` for `:otf` or no encoding; charset
    /// index in `preferred` otherwise) for each entry before the first
    /// `ExplicitNone`, in original definition order.
    base_ranks: Arc<[usize]>,
}

#[derive(Debug, Default)]
pub(super) struct FontsetChain {
    entries: Box<[StoredFontsetEntry]>,
    /// The chain in charset-priority order plus base ranks for one preference
    /// revision, so every range and capture that shares this chain shares both.
    ordered: Mutex<Option<(u64, CachedCharsetOrder)>>,
}

impl PartialEq for SharedFontsetEntries {
    fn eq(&self, other: &Self) -> bool {
        self.0.entries == other.0.entries
    }
}

impl Eq for SharedFontsetEntries {}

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

    /// The entries in the order GNU's `reorder_font_vector` (`src/fontset.c:387-465`)
    /// tries them without an ASCII-font exemption (charset-priority order plus
    /// GNU's `:otf` exemption), together with the per-entry base penalties in
    /// original definition order for per-face ASCII-font reordering.
    pub(super) fn charset_order_and_ranks(&self) -> (Self, Option<Self>, Arc<[usize]>) {
        let preference = CHARSET_PREFERENCE
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let mut cache = self
            .0
            .ordered
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((revision, cached)) = cache.as_ref()
            && *revision == preference.revision
        {
            return match cached.ordered.as_ref() {
                Some(ordered) => (
                    ordered.clone(),
                    Some(self.clone()),
                    Arc::clone(&cached.base_ranks),
                ),
                None => (self.clone(), None, Arc::clone(&cached.base_ranks)),
            };
        }
        let cached = self.compute_charset_order(&preference.charsets);
        *cache = Some((preference.revision, cached.clone()));
        match cached.ordered {
            Some(ordered) => (ordered, Some(self.clone()), cached.base_ranks),
            None => (self.clone(), None, cached.base_ranks),
        }
    }

    pub(super) fn in_charset_order(&self) -> Self {
        self.charset_order_and_ranks().0
    }

    /// Reorder these original-order entries according to GNU's
    /// `reorder_font_vector(font_group, face->ascii_face->font)`
    /// (`src/fontset.c:387-465`): entries matching `:otf` or `ascii` take no
    /// charset-rank penalty (`effective_rank = 0`), remaining entries before
    /// the first `ExplicitNone` keep their charset-priority penalty, ties keep
    /// their original definition order, and `ExplicitNone` and anything after
    /// it stay in place.
    pub(super) fn reordered_for_ascii_font(
        &self,
        ascii: Option<AsciiFontMatchRef<'_>>,
    ) -> Vec<StoredFontsetEntry> {
        let (in_charset, _raw, base_ranks) = self.charset_order_and_ranks();
        let Some(ascii) = ascii else {
            return in_charset.as_slice().to_vec();
        };
        let order = reorder_indices_for_ascii_font(self, &base_ranks, ascii);
        let entries = self.as_slice();
        order.into_iter().map(|idx| entries[idx].clone()).collect()
    }

    /// Compute charset-rank order and base penalties for `preferred`.
    fn compute_charset_order(&self, preferred: &[SymId]) -> CachedCharsetOrder {
        let entries = &self.0.entries;
        let end = entries
            .iter()
            .position(|entry| matches!(entry.original(), FontSpecEntry::ExplicitNone))
            .unwrap_or(entries.len());
        let ranks: Vec<usize> = entries[..end]
            .iter()
            .map(|entry| match entry.original() {
                // GNU `reorder_font_vector`: a spec with `:otf` is preferable
                // "regardless of encoding and language", so it takes no
                // charset-rank penalty (`src/fontset.c:413-416`). It keeps its
                // definition order ahead of every penalized entry.
                FontSpecEntry::Font(spec) if spec.otf.is_some() => 0,
                FontSpecEntry::Font(spec) => spec.definition.as_ref().map_or(0, |definition| {
                    preferred
                        .iter()
                        .position(|charset| *charset == definition.encoding)
                        .unwrap_or(preferred.len())
                }),
                FontSpecEntry::ExplicitNone => 0,
            })
            .collect();
        let ordered = if ranks.is_sorted() {
            None
        } else {
            let mut sorted: Vec<_> = ranks.iter().copied().zip(entries[..end].iter()).collect();
            sorted.sort_by_key(|(rank, _)| *rank);
            let mut sorted: Vec<_> = sorted.into_iter().map(|(_, entry)| entry.clone()).collect();
            sorted.extend_from_slice(&entries[end..]);
            Some(Self::from_stored_entries(sorted))
        };
        CachedCharsetOrder {
            ordered,
            base_ranks: Arc::from(ranks),
        }
    }

    pub(super) fn as_slice(&self) -> &[StoredFontsetEntry] {
        &self.0.entries
    }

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
    fallback: SharedFontsetEntries,
    /// Original definition order when `specific` was reordered by charset
    /// priority; `None` means `specific` is already in definition order.
    specific_raw: Option<SharedFontsetEntries>,
    specific_ranks: Arc<[usize]>,
    /// Original definition order when `fallback` was reordered by charset
    /// priority; `None` means `fallback` is already in definition order.
    fallback_raw: Option<SharedFontsetEntries>,
    fallback_ranks: Arc<[usize]>,
}

impl CapturedFontsetChain {
    fn from_data(revision: FontSelectionRevision, data: &FontsetData, ch: char) -> Self {
        let (specific, specific_raw, specific_ranks) =
            data.specific_charset_order_and_ranks(ch as u32);
        let (fallback, fallback_raw, fallback_ranks) = data.fallback_charset_order_and_ranks();
        Self {
            revision,
            specific,
            fallback,
            specific_raw,
            specific_ranks,
            fallback_raw,
            fallback_ranks,
        }
    }

    pub fn revision(&self) -> FontSelectionRevision {
        self.revision
    }

    /// Whether GNU `reorder_font_vector`'s ASCII-font match exemption can
    /// change the relative order of either `specific` or `fallback`.
    pub fn needs_ascii_font_for_reordering(&self) -> bool {
        ranks_can_reorder_for_ascii(&self.specific_ranks)
            || ranks_can_reorder_for_ascii(&self.fallback_ranks)
    }

    /// Rendering specs in charset order, split so a caller can reorder only
    /// the fallback group. Each spec is the rendering view (no encoding
    /// metadata), which is the value the live walk stores.
    pub fn rendering_groups(
        &self,
    ) -> (
        Vec<(FontSpecEntry, FontsetRenderingEntry)>,
        Vec<(FontSpecEntry, FontsetRenderingEntry)>,
    ) {
        self.rendering_groups_for_ascii_font(None)
    }

    /// Rendering specs ordered by GNU `reorder_font_vector` (`src/fontset.c:387-465`)
    /// against `ascii` (`face->ascii_face->font`), without consulting Lisp or
    /// the live fontset registry.
    pub fn rendering_groups_for_ascii_font(
        &self,
        ascii: Option<AsciiFontMatchRef<'_>>,
    ) -> (
        Vec<(FontSpecEntry, FontsetRenderingEntry)>,
        Vec<(FontSpecEntry, FontsetRenderingEntry)>,
    ) {
        match ascii {
            None => (
                rendering_view(&self.specific),
                rendering_view(&self.fallback),
            ),
            Some(ascii) => (
                rendering_view_reordered(
                    self.specific_raw.as_ref().unwrap_or(&self.specific),
                    &self.specific_ranks,
                    ascii,
                ),
                rendering_view_reordered(
                    self.fallback_raw.as_ref().unwrap_or(&self.fallback),
                    &self.fallback_ranks,
                    ascii,
                ),
            ),
        }
    }

    /// The terminal ExplicitNone is deliberately visible. Consumers distinguish
    /// that stop from exhaustion before deciding to try generic native fallback.
    pub fn iter(&self) -> impl Iterator<Item = &FontsetRenderingEntry> {
        self.specific
            .iter()
            .chain(self.fallback.iter())
            .map(StoredFontsetEntry::rendering)
    }
}

pub(super) fn ranks_can_reorder_for_ascii(base_ranks: &[usize]) -> bool {
    base_ranks
        .iter()
        .position(|&rank| rank > 0)
        .is_some_and(|first_nonzero| first_nonzero + 1 < base_ranks.len())
}

fn reorder_indices_for_ascii_font(
    raw: &SharedFontsetEntries,
    base_ranks: &[usize],
    ascii: AsciiFontMatchRef<'_>,
) -> Vec<usize> {
    let entries = raw.as_slice();
    let end = base_ranks.len().min(entries.len());
    let mut order: Vec<usize> = (0..end).collect();
    let mut effective_ranks: Vec<usize> = Vec::with_capacity(end);
    for (entry, &base_rank) in entries[..end].iter().zip(base_ranks.iter()) {
        let rank = if base_rank == 0 {
            0
        } else if let FontsetRenderingEntry::Font(spec) = entry.rendering()
            && ascii.matches_rendering_spec(spec)
        {
            0
        } else {
            base_rank
        };
        effective_ranks.push(rank);
    }
    if !effective_ranks.is_sorted() {
        order.sort_by_key(|&idx| effective_ranks[idx]);
    }
    order.extend(end..entries.len());
    order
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

fn rendering_view_reordered(
    raw: &SharedFontsetEntries,
    base_ranks: &[usize],
    ascii: AsciiFontMatchRef<'_>,
) -> Vec<(FontSpecEntry, FontsetRenderingEntry)> {
    let entries = raw.as_slice();
    reorder_indices_for_ascii_font(raw, base_ranks, ascii)
        .into_iter()
        .filter_map(|idx| {
            let entry = &entries[idx];
            let spec = entry
                .original()
                .for_lookup(0, super::FontsetLookupPurpose::Rendering)?;
            Some((spec, entry.rendering().clone()))
        })
        .collect()
}

static_assertions::assert_impl_all!(CapturedFontsetChain: Send, Sync, Clone, std::fmt::Debug);
static_assertions::assert_impl_all!(FontsetRenderingEntry: Send, Sync, Clone, std::fmt::Debug);

/// Acquire the default fontset's character-specific and fallback chain by
/// reference. A long configured chain is valid policy, never Unsupported.
pub fn capture_default_fontset_chain(
    ch: char,
) -> Result<CapturedFontsetChain, FontsetCaptureError> {
    let slot = registry()
        .read()
        .map_err(|_| FontsetCaptureError::Unavailable)?;
    let revision = FontSelectionRevision::try_from(slot.generation)?;
    let data = slot
        .fontsets
        .get(&fontset_name_spelling(DEFAULT_FONTSET_NAME))
        .ok_or(FontsetCaptureError::MissingDefault)?;
    Ok(CapturedFontsetChain::from_data(revision, data, ch))
}

#[cfg(test)]
#[path = "tests/native_policy_test.rs"]
mod tests;
