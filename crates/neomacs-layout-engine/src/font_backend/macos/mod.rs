//! Safe macOS catalog adapter.
//!
//! GNU-compatible selection remains in the shared resolver. CoreText calls and
//! ownership contracts are isolated in `core_text_calls`; this module sees only
//! owned Rust data and exposes no Apple framework type.

mod catalog;
mod core_text_calls;
pub(crate) use core_text_calls::CoreTextFaceCache;
#[cfg(test)]
pub(crate) use core_text_calls::exact_coretext_face_opens;
#[cfg(test)]
pub(crate) use core_text_calls::{
    candidate_enumerations_for_test, family_font_enumerations_for_test,
    reset_font_enumerations_for_test,
};
#[cfg(test)]
mod test_registration;
#[cfg(test)]
pub(crate) use test_registration::ProcessFontRegistration;

use super::native_asset_cache::NativeFontAssetCache;
use super::{
    CoreTextCoverageBitmap, FontBackend, FontCandidate, FontCandidateQuery, FontCandidateScope,
    FontFamilyName, PlatformFontCandidate, PlatformFontCandidateLocator, PlatformFontDesignMetrics,
    PlatformFontMatch, PlatformFontMetadata, RequiredFontCoverage,
};
use crate::lru_cache::BoundedLruCache;
use neomacs_display_protocol::font::{FontBackendKind, ResolvedFontIdentity};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Coverage cache key for CoreText fonts. Character coverage is determined by
/// the exact file/face/PostScript identity and does not depend on variation
/// coordinates.
type CoreTextCoverageKey = (Option<String>, u32, Option<String>);

const MAX_ANY_CANDIDATE_CACHE_ENTRIES: usize = 256;
const MAX_CANDIDATE_CACHE_ENTRIES: usize = 2048;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum CandidateScopeKey {
    Family(String),
    All,
    NativeFallback { base_family: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum CandidateRequiredKey {
    Any,
    Character(char),
    Text(String),
}

impl CandidateRequiredKey {
    pub(super) fn chars(&self) -> impl Iterator<Item = char> + '_ {
        enum RequiredKeyChars<'a> {
            Character(Option<char>),
            Text(std::str::Chars<'a>),
        }
        impl Iterator for RequiredKeyChars<'_> {
            type Item = char;
            fn next(&mut self) -> Option<Self::Item> {
                match self {
                    Self::Character(ch) => ch.take(),
                    Self::Text(chars) => chars.next(),
                }
            }
        }
        let chars = match self {
            Self::Any => None,
            Self::Character(ch) => Some(RequiredKeyChars::Character(Some(*ch))),
            Self::Text(text) => Some(RequiredKeyChars::Text(text.chars())),
        };
        chars.into_iter().flatten()
    }
}

/// Owned key for the built-candidate cache and CoreText enumeration leaf.
/// `FontCandidateQuery` carries layout/scoring fields (`requested_weight`,
/// `requested_slant`, `requested_width`, `direction`) that CoreText enumeration
/// never reads; passing this narrower key directly into `core_text_calls`
/// guarantees by construction that enumeration cannot depend on unkeyed fields.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct CandidateQueryKey {
    pub(super) scope: CandidateScopeKey,
    pub(super) required: CandidateRequiredKey,
    pub(super) charset_ranges: Vec<(u32, u32)>,
    pub(super) any_of_chars: Option<Vec<u32>>,
    pub(super) languages: Vec<String>,
}

impl CandidateQueryKey {
    fn of(query: &FontCandidateQuery) -> Self {
        // Destructure all fields so any future `FontCandidateQuery` field
        // addition requires an explicit decision here.
        let FontCandidateQuery {
            scope,
            required,
            charset_ranges,
            any_of_chars,
            languages,
            requested_weight: _,
            requested_slant: _,
            requested_width: _,
            direction: _,
        } = query;
        let scope = match scope {
            FontCandidateScope::Family(family) => {
                CandidateScopeKey::Family(family.as_str().to_owned())
            }
            FontCandidateScope::All => CandidateScopeKey::All,
            FontCandidateScope::NativeFallback { base_family } => {
                CandidateScopeKey::NativeFallback {
                    base_family: base_family.as_str().to_owned(),
                }
            }
        };
        Self {
            scope,
            required: match required {
                RequiredFontCoverage::Any => CandidateRequiredKey::Any,
                RequiredFontCoverage::Character(ch) => CandidateRequiredKey::Character(*ch),
                RequiredFontCoverage::Text(text) => {
                    CandidateRequiredKey::Text(text.as_str().to_owned())
                }
            },
            charset_ranges: charset_ranges.clone(),
            any_of_chars: any_of_chars.clone(),
            languages: languages.clone(),
        }
    }

    pub(super) fn languages_are_satisfied_by(
        &self,
        mut supports: impl FnMut(&str) -> bool,
    ) -> bool {
        self.languages.is_empty() || self.languages.iter().any(|language| supports(language))
    }
}

/// Generation-scoped cache for built CoreText candidate slices.
///
/// Whole-catalog / face-policy (`RequiredFontCoverage::Any`) entries are
/// bounded independently (`MAX_ANY_CANDIDATE_CACHE_ENTRIES`) from high-churn
/// per-character fallback queries (`MAX_CANDIDATE_CACHE_ENTRIES`), both using
/// O(1) LRU eviction via [`BoundedLruCache`], so per-character churn cannot
/// displace expensive `Any` entries while synthetic language lists remain
/// bounded.
#[derive(Debug)]
struct CandidateCache {
    any: BoundedLruCache<CandidateQueryKey, Arc<[FontCandidate]>>,
    specific: BoundedLruCache<CandidateQueryKey, Arc<[FontCandidate]>>,
}

impl Default for CandidateCache {
    fn default() -> Self {
        Self {
            any: BoundedLruCache::new(MAX_ANY_CANDIDATE_CACHE_ENTRIES),
            specific: BoundedLruCache::new(MAX_CANDIDATE_CACHE_ENTRIES),
        }
    }
}

impl CandidateCache {
    fn get(&mut self, key: &CandidateQueryKey) -> Option<&Arc<[FontCandidate]>> {
        match key.required {
            CandidateRequiredKey::Any => self.any.get(key),
            CandidateRequiredKey::Character(_) | CandidateRequiredKey::Text(_) => {
                self.specific.get(key)
            }
        }
    }

    fn insert(&mut self, key: CandidateQueryKey, value: Arc<[FontCandidate]>) {
        match key.required {
            CandidateRequiredKey::Any => {
                self.any.insert(key, value);
            }
            CandidateRequiredKey::Character(_) | CandidateRequiredKey::Text(_) => {
                self.specific.insert(key, value);
            }
        }
    }

    fn clear(&mut self) {
        self.any.clear();
        self.specific.clear();
    }
}

/// Cached face-index table for a local font file read by `CoreTextBackend`.
///
/// A single-face file (including single-file variable fonts like `Skia.ttf`
/// whose named instances have distinct PostScript names) always maps every
/// instance to face index `0`, independent of which PostScript name was queried
/// first. Multi-face collections map each face's PostScript name to its index.
#[derive(Debug)]
enum CachedFileFaces {
    SingleFace,
    Collection(HashMap<String, u32>),
}

/// CoreText adapter for native macOS family matching and cascade fallback.
#[derive(Debug, Default)]
pub struct CoreTextBackend {
    catalog: catalog::CoreTextCatalogMonitor,
    native_assets: NativeFontAssetCache,
    file_faces: Mutex<HashMap<PathBuf, CachedFileFaces>>,
    /// Per-backend `CFCharacterSet` bitmap snapshots for opened fonts, keyed by
    /// `(file_path, file_face_index, postscript_name)` (without variation
    /// coords) and cleared on every catalog generation bump.
    opened_charsets: Mutex<HashMap<CoreTextCoverageKey, Option<Arc<CoreTextCoverageBitmap>>>>,
    /// Per-backend base candidate lists for named-family queries (independent
    /// of the requested character), cleared on every catalog generation bump.
    family_candidates: Mutex<HashMap<(String, Vec<String>), Vec<FontCandidate>>>,
    /// `family_prefers_monospace` answers keyed by the family as queried;
    /// computing one costs a CoreText family enumeration (an XPC round trip
    /// to the font daemon), so it must not run per resolved character.
    /// Cleared on every catalog generation bump.
    monospace_families: Mutex<HashMap<String, bool>>,
    /// Built candidate slices keyed by the narrower query fields that CoreText
    /// enumeration reads (`CandidateQueryKey`: scope, required coverage,
    /// charset ranges, languages). Only unfiltered (`identity == None`)
    /// enumerations are stored: `Any` entries are bounded at
    /// `MAX_ANY_CANDIDATE_CACHE_ENTRIES` and `Character`/`Text` entries at
    /// `MAX_CANDIDATE_CACHE_ENTRIES` via independent LRU caches. Identity
    /// queries filter a cached `Arc<[FontCandidate]>` on hit and keep the
    /// prefilter path on miss. Cleared on every catalog generation bump.
    candidate_cache: Mutex<CandidateCache>,
}

impl FontBackend for CoreTextBackend {
    fn kind(&self) -> FontBackendKind {
        FontBackendKind::CoreText
    }

    fn list_families(&self) -> Vec<FontFamilyName> {
        core_text_calls::available_family_names()
            .into_iter()
            .filter_map(FontFamilyName::new)
            .collect()
    }

    fn resolve_family(&self, family: &str) -> String {
        core_text_calls::resolve_generic_family(family).unwrap_or_else(|| family.to_string())
    }

    fn family_prefers_monospace(&self, family: &str) -> bool {
        if let Some(cached) = self
            .monospace_families
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(family)
            .copied()
        {
            return cached;
        }
        let value = core_text_calls::family_prefers_monospace(&self.resolve_family(family));
        self.monospace_families
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(family.to_owned(), value);
        value
    }

    fn charless_discovery(&self) -> super::CharlessDiscovery {
        super::CharlessDiscovery::NamedFamilies
    }

    fn open_driver_chosen(
        &self,
        matched: &PlatformFontMatch,
        requested: neovm_core::emacs_core::display_host::NonPositivePixelSize,
    ) -> super::DriverChosenOpen {
        match core_text_calls::driver_chosen_point_size(&matched.identity, requested) {
            Some(size) => super::DriverChosenOpen::NativeSize(size),
            // `macfont_open` returns nil when CoreText opens nothing.
            None => super::DriverChosenOpen::Unopenable,
        }
    }

    fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
        if let FontCandidateScope::Family(family) = &query.scope
            && query.charset_ranges.is_empty()
            && query.any_of_chars.is_none()
            && let Some(ch) = query.required.single_char()
        {
            return self
                .list_family_base_candidates(family, &query.languages)
                .into_iter()
                .filter(|candidate| self.identity_has_char(&candidate.matched.identity, ch))
                .collect();
        }
        self.candidates_for_identity(query, None)
    }

    fn list_candidates_for_identity(
        &self,
        query: &FontCandidateQuery,
        identity: &ResolvedFontIdentity,
    ) -> Vec<FontCandidate> {
        self.candidates_for_identity(query, Some(identity))
            .into_iter()
            .filter(|candidate| candidate.matched.identity == *identity)
            .collect()
    }

    fn opened_font_has_char(&self, matched: &PlatformFontMatch, ch: char) -> bool {
        if matched.identity.file_path.is_some() || matched.identity.postscript_name.is_some() {
            return self.identity_has_char(&matched.identity, ch);
        }
        self.list_candidates_for_identity(
            &FontCandidateQuery {
                scope: FontCandidateScope::All,
                required: super::RequiredFontCoverage::Character(ch),
                charset_ranges: Vec::new(),
                any_of_chars: None,
                languages: Vec::new(),
                requested_weight: matched.weight().unwrap_or(400),
                requested_slant: matched.slant(),
                requested_width: neovm_core::face::FontWidth::Normal,
                direction: super::TextDirection::for_char(ch),
            },
            &matched.identity,
        )
        .iter()
        .any(|candidate| candidate.matched.identity == matched.identity)
    }

    fn finalize_match(&self, matched: PlatformFontCandidate) -> Option<PlatformFontMatch> {
        if matches!(&matched.locator, PlatformFontCandidateLocator::File(_)) {
            return matched.into_file_match();
        }
        let postscript_name = matched.identity.postscript_name.as_deref()?;
        let asset = self
            .native_assets
            .get_or_materialize(&matched.identity, || {
                core_text_calls::standalone_font_bytes(
                    postscript_name,
                    &matched.identity.variation_coords,
                )
            })?;
        matched.into_memory_match(asset)
    }

    fn design_metrics(&self, matched: &PlatformFontMatch) -> Option<PlatformFontDesignMetrics> {
        core_text_calls::design_metrics(
            matched.identity.postscript_name.as_deref()?,
            &matched.identity.variation_coords,
        )
    }

    fn advance_catalog_generation(&mut self) {
        self.native_assets.clear();
        self.file_faces
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.opened_charsets
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.family_candidates
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.monospace_families
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.candidate_cache
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        self.catalog.poll()
    }

    fn force_refresh_catalog(&mut self) -> crate::font::catalog::FontCatalogChange {
        let change = self.catalog.force_refresh();
        self.advance_catalog_generation();
        change
    }

    fn published_catalog_generation(&self) -> u64 {
        self.catalog.published_generation()
    }
}

impl CoreTextBackend {
    fn identity_has_char(&self, identity: &ResolvedFontIdentity, ch: char) -> bool {
        let key: CoreTextCoverageKey = (
            identity.file_path.clone(),
            identity.file_face_index(),
            identity.postscript_name.clone(),
        );
        if let Some(cached) = self
            .opened_charsets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .cloned()
        {
            return cached.is_some_and(|bitmap| bitmap.has_char(ch));
        }
        // Coverage does not depend on variation coordinates; omit them so
        // `open_exact_coretext_font` avoids creating a varied CTFont instance.
        let mut base_identity = identity.clone();
        base_identity.variation_coords = Default::default();
        let bitmap = core_text_calls::font_coverage_bitmap(&base_identity).map(Arc::new);
        let covered = bitmap.as_ref().is_some_and(|bitmap| bitmap.has_char(ch));
        self.opened_charsets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, bitmap);
        covered
    }

    fn list_family_base_candidates(
        &self,
        family: &FontFamilyName,
        languages: &[String],
    ) -> Vec<FontCandidate> {
        let key = (family.as_str().to_owned(), languages.to_vec());
        if let Some(cached) = self
            .family_candidates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .cloned()
        {
            return cached;
        }
        let base_query = CandidateQueryKey {
            scope: CandidateScopeKey::Family(family.as_str().to_owned()),
            required: CandidateRequiredKey::Any,
            charset_ranges: Vec::new(),
            any_of_chars: None,
            languages: languages.to_vec(),
        };
        let mut candidates = Vec::new();
        let mut coverage_entries = Vec::new();
        for (raw, bitmap) in core_text_calls::candidates_with_coverage(&base_query) {
            if let Some(built) = self.build_font_candidate(raw) {
                let coverage_key: CoreTextCoverageKey = (
                    built.matched.identity.file_path.clone(),
                    built.matched.identity.file_face_index(),
                    built.matched.identity.postscript_name.clone(),
                );
                coverage_entries.push((coverage_key, bitmap.map(Arc::new)));
                candidates.push(built);
            }
        }
        {
            let mut opened = self
                .opened_charsets
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (coverage_key, bitmap) in coverage_entries {
                opened.entry(coverage_key).or_insert(bitmap);
            }
        }
        self.family_candidates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, candidates.clone());
        candidates
    }

    #[cfg(test)]
    pub(crate) fn candidates_for_query_uncached(
        &self,
        query: &FontCandidateQuery,
    ) -> Vec<FontCandidate> {
        self.enumerate_candidates(&CandidateQueryKey::of(query), None)
    }

    fn build_font_candidate(&self, candidate: core_text_calls::Candidate) -> Option<FontCandidate> {
        let metadata = PlatformFontMetadata {
            foundry: None,
            family: candidate.family,
            weight: Some(candidate.weight),
            slant: candidate.slant,
            width: Some(candidate.width),
            spacing: Some(candidate.spacing),
            design_metrics: None,
            // CoreText is the authority for the macOS catalog. Every
            // candidate it exposes is replayed as an outline/color
            // font through its file or copied SFNT tables; unsupported
            // legacy bitmap files never enter the candidate set.
            size: super::PlatformFontSize::Scalable,
        };
        let file_face = candidate.path.as_ref().and_then(|path| {
            self.file_face_index_for_postscript_name(path, &candidate.postscript_name)
                .map(|face_index| (path.clone(), face_index))
        });
        let matched = if let Some((path, face_index)) = file_face {
            PlatformFontCandidate::from_platform_file(
                FontBackendKind::CoreText,
                &path,
                face_index,
                Some(candidate.postscript_name),
                candidate.variation_coords,
                metadata,
            )?
        } else {
            // A CoreText URL is only a usable cross-thread identity
            // when its exact collection face can be proven. If the
            // container is opaque to ttf-parser, retain the native
            // identity and copy the selected face's SFNT tables after
            // shared policy chooses it.
            let stable_key = format!("coretext:{}#0", candidate.postscript_name);
            PlatformFontCandidate {
                identity: ResolvedFontIdentity::from_native_with_variations(
                    FontBackendKind::CoreText,
                    stable_key,
                    0,
                    Some(candidate.postscript_name),
                    candidate.variation_coords,
                ),
                locator: PlatformFontCandidateLocator::Native,
                metadata,
            }
        };
        Some(FontCandidate { matched })
    }

    fn enumerate_candidates(
        &self,
        key: &CandidateQueryKey,
        identity: Option<&ResolvedFontIdentity>,
    ) -> Vec<FontCandidate> {
        core_text_calls::candidates(key)
            .into_iter()
            .filter(|candidate| {
                identity
                    .is_none_or(|identity| Self::candidate_may_match_identity(candidate, identity))
            })
            .filter_map(|candidate| self.build_font_candidate(candidate))
            .collect()
    }

    /// Enumerate candidates that can produce the requested stable key before
    /// opening font files. PostScript metadata on the caller's identity is not
    /// authoritative: fontdb and CoreText can name the same file differently.
    fn candidates_for_identity(
        &self,
        query: &FontCandidateQuery,
        identity: Option<&ResolvedFontIdentity>,
    ) -> Vec<FontCandidate> {
        let key = CandidateQueryKey::of(query);
        let cached = {
            let mut cache = self
                .candidate_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            cache.get(&key).cloned()
        };
        if let Some(cached) = cached {
            return match identity {
                None => cached.to_vec(),
                Some(identity) => cached
                    .iter()
                    .filter(|candidate| candidate.matched.identity == *identity)
                    .cloned()
                    .collect(),
            };
        }
        let candidates = self.enumerate_candidates(&key, identity);
        if identity.is_none() {
            let shared: Arc<[FontCandidate]> = Arc::from(candidates.as_slice());
            self.candidate_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(key, shared);
        }
        candidates
    }

    /// Conservatively retain every candidate that could have the same stable
    /// key. File keys begin with the exact path followed by '#'; the face and
    /// variations are checked after reading that file. Even a URL-backed
    /// candidate may fall back to a native key if its container is opaque.
    fn candidate_may_match_identity(
        candidate: &core_text_calls::Candidate,
        identity: &ResolvedFontIdentity,
    ) -> bool {
        if candidate
            .path
            .as_deref()
            .and_then(Path::to_str)
            .is_some_and(|path| {
                identity
                    .stable_key
                    .strip_prefix(path)
                    .is_some_and(|suffix| suffix.starts_with('#'))
            })
        {
            return true;
        }
        identity.stable_key.starts_with("coretext:")
            && ResolvedFontIdentity::from_native_with_variations(
                FontBackendKind::CoreText,
                format!("coretext:{}#0", candidate.postscript_name),
                0,
                Some(candidate.postscript_name.clone()),
                candidate.variation_coords.clone(),
            ) == *identity
    }

    fn file_face_index_for_postscript_name(
        &self,
        path: &Path,
        postscript_name: &str,
    ) -> Option<u32> {
        {
            let cache = self
                .file_faces
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = cache.get(path) {
                return match cached {
                    CachedFileFaces::SingleFace => Some(0),
                    CachedFileFaces::Collection(faces) => faces.get(postscript_name).copied(),
                };
            }
        }

        let data = std::fs::read(path).ok()?;
        let face_count = ttf_parser::fonts_in_collection(&data).unwrap_or(1);
        let (cached, selected) = if face_count == 1 {
            ttf_parser::Face::parse(&data, 0).ok()?;
            (CachedFileFaces::SingleFace, Some(0))
        } else {
            let mut faces = HashMap::new();
            for face_index in 0..face_count {
                let name = ttf_parser::Face::parse(&data, face_index)
                    .ok()
                    .and_then(|face| {
                        face.names()
                            .into_iter()
                            .find(|name| {
                                name.name_id == ttf_parser::name_id::POST_SCRIPT_NAME
                                    && name.is_unicode()
                            })
                            .and_then(|name| name.to_string())
                    });
                if let Some(name) = name {
                    faces.insert(name, face_index);
                }
            }
            let selected = faces.get(postscript_name).copied();
            (CachedFileFaces::Collection(faces), selected)
        };
        self.file_faces
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(path.to_path_buf(), cached);
        selected
    }
}

#[cfg(test)]
#[path = "tests/coretext_fixture_test.rs"]
mod tests;
