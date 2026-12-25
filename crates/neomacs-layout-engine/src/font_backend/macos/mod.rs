//! Safe macOS catalog adapter.
//!
//! GNU-compatible selection remains in the shared resolver. CoreText calls and
//! ownership contracts are isolated in `core_text_calls`; this module sees only
//! owned Rust data and exposes no Apple framework type.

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

use super::FontSlant;
use super::candidate_cache::{
    CandidateCache, CandidateQueryKey, CandidateRequiredKey, CandidateScopeKey,
};
use super::native_asset_cache::NativeFontAssetCache;
use super::{
    CoreTextCoverageBitmap, FontBackend, FontCandidate, FontCandidateQuery, FontCandidateScope,
    FontFamilyName, PlatformFontCandidate, PlatformFontCandidateLocator, PlatformFontDesignMetrics,
    PlatformFontMatch, PlatformFontMetadata,
};
use neomacs_display_protocol::font::{
    FontBackendKind, FontFilePath, FontSynthesis, ResolvedFontIdentity,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Coverage cache key for CoreText fonts. Character coverage is determined by
/// the exact file/face/PostScript identity and does not depend on variation
/// coordinates.
type CoreTextCoverageKey = (Option<FontFilePath>, u32, Option<String>);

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

/// A real face's italic and bold symbolic traits, as CoreText reports them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StyleTraits {
    italic: bool,
    bold: bool,
}

impl StyleTraits {
    fn of(candidate: &core_text_calls::Candidate) -> Self {
        Self {
            italic: candidate.slant == FontSlant::Italic,
            bold: candidate.bold_trait,
        }
    }

    fn with(self, synthesis: FontSynthesis) -> Self {
        Self {
            italic: self.italic || synthesis.italic(),
            bold: self.bold || synthesis.bold(),
        }
    }

    /// GNU `macfont_traits_distance` (`src/macfont.m:2229-2246`): a bold
    /// difference weighs 1 and an italic difference 2, so synthetic bold of
    /// an italic face beats synthetic italic of a bold face.
    fn distance(self, other: Self) -> u8 {
        u8::from(self.bold != other.bold) | (u8::from(self.italic != other.italic) << 1)
    }
}

/// Each family's real faces followed, per face, by the synthetic italic,
/// bold, and bold-italic entities GNU's driver lists for it
/// (`macfont_list`, `src/macfont.m:2512-2568`). `font_list_entities` blanks
/// the spec's weight and slant before asking the driver (`src/font.c:2820`),
/// so both are always on offer. A synthetic entity is listed only when no
/// other face of the family is strictly closer to its target traits
/// (`macfont_closest_traits_index_p`). Every candidate CoreText exposes is an
/// outline face, so synthetic bold is never refused for a bitmap format.
fn with_synthetic_styles(faces: Vec<(StyleTraits, FontCandidate)>) -> Vec<FontCandidate> {
    let mut families: Vec<(String, Vec<(StyleTraits, FontCandidate)>)> = Vec::new();
    for (traits, candidate) in faces {
        let family = candidate.matched.metadata.family.clone();
        match families.iter_mut().find(|(name, _)| *name == family) {
            Some((_, members)) => members.push((traits, candidate)),
            None => families.push((family, vec![(traits, candidate)])),
        }
    }
    let mut listed = Vec::new();
    for (_, members) in families {
        for (traits, candidate) in &members {
            // GNU steps each mask from the face's own trait to the synthetic
            // one, so only a missing trait is ever synthesized.
            let bolds: &[bool] = if traits.bold {
                &[false]
            } else {
                &[false, true]
            };
            let italics: &[bool] = if traits.italic {
                &[false]
            } else {
                &[false, true]
            };
            for &bold in bolds {
                for &italic in italics {
                    let synthesis = FontSynthesis::from_parts(italic, bold);
                    if synthesis == FontSynthesis::None {
                        listed.push(candidate.clone());
                        continue;
                    }
                    let target = traits.with(synthesis);
                    let distance = target.distance(*traits);
                    let closest = members
                        .iter()
                        .all(|(other, _)| target.distance(*other) >= distance);
                    if closest {
                        listed.push(synthetic_candidate(candidate, synthesis));
                    }
                }
            }
        }
    }
    listed
}

/// The real face `candidate` with `synthesis` applied by the driver: a
/// distinct identity with GNU's synthetic slant and weight.
fn synthetic_candidate(candidate: &FontCandidate, synthesis: FontSynthesis) -> FontCandidate {
    let mut matched = candidate.matched.clone();
    matched.identity = matched.identity.with_synthesis(synthesis);
    if synthesis.italic() {
        matched.metadata.slant = FontSlant::Italic;
    }
    if synthesis.bold() {
        matched.metadata.weight = Some(700);
    }
    FontCandidate { matched }
}

/// CoreText adapter for native macOS family matching and cascade fallback.
#[derive(Debug, Default)]
pub struct CoreTextBackend {
    catalog: crate::font::catalog::CatalogObserver,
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
        super::distinct_families(
            core_text_calls::available_family_names()
                .into_iter()
                .filter_map(FontFamilyName::new),
        )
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

    /// A file face finalizes from its locator. A face CoreText knows only by
    /// PostScript name would copy every table into a standalone SFNT here,
    /// which listing does not need, so it waits until the face is used.
    fn finalize_listed(&self, matched: PlatformFontCandidate) -> Option<super::ListedFace> {
        match &matched.locator {
            PlatformFontCandidateLocator::File(_) => {
                matched.into_file_match().map(super::ListedFace::Finalized)
            }
            PlatformFontCandidateLocator::Native => {
                matched.identity.postscript_name.as_ref()?;
                Some(super::ListedFace::Deferred(matched))
            }
        }
    }

    fn finalize_match(&self, matched: PlatformFontCandidate) -> Option<PlatformFontMatch> {
        if matches!(&matched.locator, PlatformFontCandidateLocator::File(_)) {
            return matched.into_file_match();
        }
        let postscript_name = matched.identity.postscript_name.as_deref()?;
        // A synthetic face draws from its real face's tables.
        let real_face = matched.identity.clone().without_synthesis();
        let asset = self.native_assets.get_or_materialize(&real_face, || {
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
        let change = self.catalog.refresh();
        self.advance_catalog_generation();
        change
    }

    fn published_catalog_generation(&self) -> u64 {
        self.catalog.publication().get()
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
        let mut faces = Vec::new();
        let mut coverage_entries = Vec::new();
        for (raw, bitmap) in core_text_calls::candidates_with_coverage(&base_query) {
            let traits = StyleTraits::of(&raw);
            if let Some(built) = self.build_font_candidate(raw) {
                let coverage_key: CoreTextCoverageKey = (
                    built.matched.identity.file_path.clone(),
                    built.matched.identity.file_face_index(),
                    built.matched.identity.postscript_name.clone(),
                );
                coverage_entries.push((coverage_key, bitmap.map(Arc::new)));
                faces.push((traits, built));
            }
        }
        let candidates = with_synthetic_styles(faces);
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
        // A synthetic identity is drawn from its real face.
        let base_identity = identity.map(|identity| identity.clone().without_synthesis());
        let faces = core_text_calls::candidates(key)
            .into_iter()
            .filter(|candidate| {
                base_identity
                    .as_ref()
                    .is_none_or(|identity| Self::candidate_may_match_identity(candidate, identity))
            })
            .filter_map(|candidate| {
                let traits = StyleTraits::of(&candidate);
                self.build_font_candidate(candidate)
                    .map(|built| (traits, built))
            })
            .collect();
        with_synthetic_styles(faces)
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

        // SAFETY: Installed font files are read-only assets; the mapping lives
        // only for this synchronous PostScript-name table scan.
        let data = unsafe { neomacs_font_materializer::FontBytes::map_file(path) }.ok()?;
        let face_count = ttf_parser::fonts_in_collection(&data).unwrap_or(1);
        let (cached, selected) = if face_count == 1 {
            ttf_parser::Face::parse(&data, 0).ok()?;
            (CachedFileFaces::SingleFace, Some(0))
        } else {
            let mut faces = HashMap::new();
            for face_index in 0..face_count {
                if let Ok(face) = ttf_parser::Face::parse(&data, face_index) {
                    for name in postscript_names_from_face(&face) {
                        faces.entry(name).or_insert(face_index);
                    }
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

/// Decode one OpenType `name` record by `name_id`, preferring Unicode
/// (Windows/Unicode platform) and falling back to Macintosh Roman ASCII
/// (`platform_id == Macintosh`, `encoding_id == 0`).
fn decode_name_id(face: &ttf_parser::Face<'_>, target_name_id: u16) -> Option<String> {
    if let Some(unicode) = face
        .names()
        .into_iter()
        .find(|name| name.name_id == target_name_id && name.is_unicode())
        .and_then(|name| name.to_string())
    {
        return Some(unicode);
    }
    face.names()
        .into_iter()
        .find(|name| {
            name.name_id == target_name_id
                && name.platform_id == ttf_parser::PlatformId::Macintosh
                && name.encoding_id == 0
        })
        .and_then(|name| {
            if name.name.is_ascii() {
                std::str::from_utf8(name.name).ok().map(str::to_owned)
            } else {
                None
            }
        })
}

/// Extract `fvar` named-instance `postScriptNameID` values from a raw OpenType
/// `fvar` table (OpenType spec §`fvar`: 16-byte header, followed by axes and
/// `instanceCount` records of `instanceSize` bytes; optional `postScriptNameID`
/// sits at offset `4 + axisCount * 4` when `instanceSize >= 6 + axisCount * 4`).
fn fvar_instance_postscript_name_ids(fvar: &[u8]) -> Vec<u16> {
    let read_u16 = |offset: usize| -> Option<u16> {
        let bytes: [u8; 2] = fvar.get(offset..offset + 2)?.try_into().ok()?;
        Some(u16::from_be_bytes(bytes))
    };
    let Some(axes_array_offset) = read_u16(4).map(usize::from) else {
        return Vec::new();
    };
    let Some(axis_count) = read_u16(8).map(usize::from) else {
        return Vec::new();
    };
    let Some(axis_size) = read_u16(10).map(usize::from) else {
        return Vec::new();
    };
    let Some(instance_count) = read_u16(12).map(usize::from) else {
        return Vec::new();
    };
    let Some(instance_size) = read_u16(14).map(usize::from) else {
        return Vec::new();
    };
    let Some(ps_id_rel_offset) = axis_count.checked_mul(4).and_then(|n| n.checked_add(4)) else {
        return Vec::new();
    };
    if instance_size < ps_id_rel_offset + 2 {
        return Vec::new();
    }
    let Some(instances_start) = axis_count
        .checked_mul(axis_size)
        .and_then(|bytes| axes_array_offset.checked_add(bytes))
    else {
        return Vec::new();
    };
    let mut ids = Vec::with_capacity(instance_count);
    for idx in 0..instance_count {
        let Some(rec_start) = idx
            .checked_mul(instance_size)
            .and_then(|off| instances_start.checked_add(off))
        else {
            break;
        };
        let Some(ps_name_id) = read_u16(rec_start + ps_id_rel_offset) else {
            break;
        };
        // OpenType spec: 0xFFFF means no PostScript name is specified for this instance.
        if ps_name_id != 0xFFFF {
            ids.push(ps_name_id);
        }
    }
    ids
}

/// Extract every PostScript name identifying `face` inside a `.ttc` collection:
/// its base `POST_SCRIPT_NAME` (`name_id == 6`) plus all `fvar` named-instance
/// PostScript names.
///
/// Apple system font collections use both patterns:
/// - `Apple Color Emoji.ttc` and `STHeiti Light.ttc` store `name_id == 6`
///   exclusively in Macintosh Roman (`platform_id == 1`, `encoding_id == 0`).
/// - Variable collections such as `PingFangUI.ttc` expose named instances like
///   `PingFangSC-Regular` through `fvar` `postScriptNameID` while `name_id == 6`
///   names only the default weight (`PingFangSC-Medium`).
///
/// Missing either form demoted 50–183 MiB on-disk `.ttc` files to
/// `Locator::Native` and copied all of their SFNT tables into permanent heap
/// `FontMemoryAsset` buffers.
fn postscript_names_from_face(face: &ttf_parser::Face<'_>) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(base) = decode_name_id(face, ttf_parser::name_id::POST_SCRIPT_NAME) {
        names.push(base);
    }
    if let Some(fvar) = face.raw_face().table(ttf_parser::Tag::from_bytes(b"fvar")) {
        for name_id in fvar_instance_postscript_name_ids(fvar) {
            if let Some(instance_ps) = decode_name_id(face, name_id) {
                names.push(instance_ps);
            }
        }
    }
    names
}

#[cfg(test)]
#[path = "tests/coretext_fixture_test.rs"]
mod tests;
