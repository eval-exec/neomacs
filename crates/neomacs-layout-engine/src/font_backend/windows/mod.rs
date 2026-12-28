//! Windows native font catalog adapter.
//!
//! DirectWrite owns installed-font visibility and range fallback. Shared GNU
//! fontset ordering and style scoring remain in the parent module.

mod cell_metrics;
mod family_list;
mod font_places;
mod gdi_order;
pub use family_list::frame_family_list_for as w32_frame_family_list;
mod glyph_metrics;
pub(crate) use glyph_metrics::DirectWriteFaceCache;
#[cfg(test)]
pub(crate) use glyph_metrics::exact_directwrite_face_opens;

use super::candidate_cache::{CandidateCache, CandidateQueryKey};
use super::native_asset_cache::NativeFontAssetCache;
use super::win32_family_names::{Win32FaceSlot, Win32FamilyIndex, Win32FamilyNames};
use super::{
    FontBackend, FontCandidate, FontCandidateQuery, FontCandidateScope, FontCoveragePages,
    FontFamilyName, PlatformFontCandidate, PlatformFontCandidateLocator, PlatformFontDesignMetrics,
    PlatformFontMatch, PlatformFontMetadata, RequiredFontCoverage, TextDirection,
};
use dwrote::{
    DWRITE_FONT_SIMULATIONS_NONE, Font, FontCollection, FontFace, FontFaceType, FontFallback,
    FontFamily, FontFile, FontStretch, FontStyle, FontWeight, InformationalStringId,
    TextAnalysisSource, TextAnalysisSourceMethods,
};
use font_places::{FontPlace, FontPlaces};
use gdi_order::GdiFamilyOrder;
use neomacs_display_protocol::font::{
    FontBackendKind, FontFilePath, FontVariationCoord, PathComparison, ResolvedFontIdentity,
};
use neovm_core::face::{FontSlant, FontWidth};
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, Mutex};
use winapi::Interface;
use winapi::shared::minwindef::{BOOL, FALSE, TRUE};
use winapi::shared::winerror::{
    DWRITE_E_NOFONT, ERROR_INSUFFICIENT_BUFFER, HRESULT_FROM_WIN32, S_OK,
};
use winapi::um::dwrite::{
    DWRITE_INFORMATIONAL_STRING_WIN32_FAMILY_NAMES, IDWriteFontFamily, IDWriteLocalizedStrings,
};
use winapi::um::dwrite_1::{DWRITE_UNICODE_RANGE, IDWriteFontFace1};
use wio::com::ComPtr;

/// Bounded per-font coverage key (character coverage does not depend on
/// variation coordinates).
type DirectWriteCoverageKey = (Option<FontFilePath>, u32, Option<String>);

/// Cached [`Win32FamilyIndex`] bound to the exact DirectWrite
/// `IDWriteFontCollection` object whose family/font indices it recorded.
#[derive(Debug)]
struct CachedWin32FamilyIndex {
    collection_ptr: usize,
    family_count: u32,
    index: Arc<Win32FamilyIndex>,
}

/// DirectWrite adapter for native Windows matching and system fallback.
#[derive(Debug, Default)]
pub struct DirectWriteBackend {
    catalog: crate::font::catalog::CatalogObserver,
    native_assets: NativeFontAssetCache,
    /// Per-backend bounded coverage bitmaps (`FontCoveragePages`) populated
    /// once per opened font via `IDWriteFontFace1::GetUnicodeRanges`, cleared
    /// on every catalog generation bump.
    opened_charsets: Mutex<HashMap<DirectWriteCoverageKey, Option<Arc<FontCoveragePages>>>>,
    /// Built family and whole-catalog candidate slices for the current
    /// catalog generation.
    candidate_cache: Mutex<CandidateCache>,
    /// GDI's family order for whole-catalog searches, captured once per
    /// catalog generation.
    gdi_family_order: Mutex<Option<Arc<GdiFamilyOrder>>>,
    /// Localized Win32/GDI family name index (including GDI subfamilies and
    /// all locales of OpenType name ID 1), lazily built for the active
    /// `IDWriteFontCollection` when `FindFamilyName` misses.
    win32_family_index: Mutex<Option<CachedWin32FamilyIndex>>,
    /// Where the collection holds each matched face, for the current
    /// catalog generation.
    font_places: Mutex<FontPlaces>,
}

impl DirectWriteBackend {
    /// Catalog enumeration for a family or the whole collection, reused until
    /// the catalog generation changes. Enumeration reads only the fields
    /// `CandidateQueryKey` keeps (`required`, `charset_ranges`,
    /// `any_of_chars`).
    fn cached_catalog_candidates(
        &self,
        scope: CatalogScope<'_>,
        query: &FontCandidateQuery,
    ) -> Vec<FontCandidate> {
        let key = CandidateQueryKey::of(query);
        if let Some(cached) = self
            .candidate_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .cloned()
        {
            return cached.to_vec();
        }
        let candidates = self.enumerate_catalog_candidates(scope, query);
        self.candidate_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, Arc::from(candidates.as_slice()));
        candidates
    }

    /// Lazily-built Win32/GDI family index bound to `collection`.
    ///
    /// Rebuilds automatically if DirectWrite replaced the system
    /// `IDWriteFontCollection` object before `advance_catalog_generation()`
    /// ran, so stale slot indices are never applied to a different collection.
    fn win32_family_index_for(&self, collection: &FontCollection) -> Arc<Win32FamilyIndex> {
        // SAFETY: `collection` is a live `IDWriteFontCollection` wrapper; we
        // only read its pointer address as an identity key.
        let collection_ptr = unsafe { collection.as_ptr() } as usize;
        let family_count = collection.get_font_family_count();
        let mut guard = self
            .win32_family_index
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(cached) = guard.as_ref()
            && cached.collection_ptr == collection_ptr
            && cached.family_count == family_count
        {
            return Arc::clone(&cached.index);
        }
        let index = Arc::new(build_win32_family_index(collection));
        *guard = Some(CachedWin32FamilyIndex {
            collection_ptr,
            family_count,
            index: Arc::clone(&index),
        });
        index
    }

    fn rebuild_win32_family_index_for(&self, collection: &FontCollection) -> Arc<Win32FamilyIndex> {
        // SAFETY: `collection` is a live `IDWriteFontCollection` wrapper; we
        // only read its pointer address as an identity key.
        let collection_ptr = unsafe { collection.as_ptr() } as usize;
        let family_count = collection.get_font_family_count();
        let index = Arc::new(build_win32_family_index(collection));
        *self
            .win32_family_index
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(CachedWin32FamilyIndex {
            collection_ptr,
            family_count,
            index: Arc::clone(&index),
        });
        index
    }

    /// Resolve all installed DirectWrite faces whose Win32/GDI family name
    /// (in any locale, or GDI `lfFaceName`) matches `requested`.
    ///
    /// Fast path: ask DirectWrite's typographic `FindFamilyName` first and
    /// filter its faces by their Win32 family aliases (covering both `"LXGW
    /// WenKai Mono"` / `"霞鹜文楷等宽"` and `"Microsoft YaHei"` / `"微软雅黑"`
    /// on any Windows locale without scanning the full collection).
    ///
    /// Fallback path: consult the cached [`Win32FamilyIndex`] bound to this
    /// exact `collection` for Win32 GDI subfamilies (`"Microsoft YaHei Light"`,
    /// `"微软雅黑 Light"`, `"Segoe UI Semibold"`) and faces whose Win32 name
    /// ID 1 differs from DirectWrite's typographic family name ID 16.
    fn fonts_for_win32_family(&self, requested: &str) -> Vec<Font> {
        let collection = FontCollection::system();
        if let Some(dw_family) = collection.font_family_by_name(requested).ok().flatten() {
            let direct: Vec<Font> = (0..dw_family.get_font_count())
                .filter_map(|index| dw_family.font(index).ok())
                .filter(|font| gdi_face_name_is(font, requested))
                .collect();
            if !direct.is_empty() {
                return direct;
            }
        }
        let resolve_slots = |index: &Win32FamilyIndex| -> Option<Vec<Font>> {
            let slots = index.slots(requested);
            let mut fonts = Vec::with_capacity(slots.len());
            for slot in slots {
                let font = collection
                    .font_family(slot.dw_family_index)
                    .ok()?
                    .font(slot.dw_font_index)
                    .ok()?;
                if !gdi_face_name_is(&font, requested) {
                    return None;
                }
                fonts.push(font);
            }
            Some(fonts)
        };
        let index = self.win32_family_index_for(&collection);
        if let Some(fonts) = resolve_slots(&index) {
            return fonts;
        }
        // Defense-in-depth: if COM reused an address after replacing the
        // collection and any slot no longer matches `requested`, rebuild once.
        let rebuilt = self.rebuild_win32_family_index_for(&collection);
        resolve_slots(&rebuilt).unwrap_or_default()
    }

    /// Enumerate DirectWrite's system collection for a family or for every
    /// family.
    fn enumerate_catalog_candidates(
        &self,
        scope: CatalogScope<'_>,
        query: &FontCandidateQuery,
    ) -> Vec<FontCandidate> {
        match scope {
            CatalogScope::Family(family) => self
                .fonts_for_win32_family(family.as_str())
                .into_iter()
                .filter(|font| font_supports_query(font, query))
                .filter_map(font_candidate_from_font)
                .collect(),
            CatalogScope::All(order) => {
                let mut candidates: Vec<FontCandidate> = FontCollection::system()
                    .families_iter()
                    .flat_map(|family| {
                        (0..family.get_font_count())
                            .filter_map(move |index| family.font(index).ok())
                    })
                    .filter(|font| font_supports_query(font, query))
                    .filter_map(font_candidate_from_font)
                    .collect();
                order.sort(&mut candidates);
                candidates
            }
        }
    }

    /// The collection font holding IDENTITY, looked for first in FAMILY
    /// ([`locate_font`]) and located once per catalog generation.
    fn font_of(&self, family: &str, identity: &ResolvedFontIdentity) -> Option<Font> {
        let mut places = self
            .font_places
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let place = places.place_or_locate(family, identity, || locate_font(family, identity))?;
        place.font(family).or_else(|| {
            // The collection changed ahead of the generation that would
            // clear this place. Locate the face again.
            places
                .relocate(family, identity, || locate_font(family, identity))?
                .font(family)
        })
    }

    /// The opened face of MATCHED: its collection font's, or its file's.
    fn open_face_for_match(&self, matched: &PlatformFontMatch) -> Option<FontFace> {
        self.font_of(matched.family(), &matched.identity)
            .map(|font| font.create_font_face())
            .or_else(|| open_font_face_from_identity(&matched.identity))
    }

    /// GDI's family order for the current catalog generation.
    fn gdi_family_order(&self) -> Arc<GdiFamilyOrder> {
        Arc::clone(
            self.gdi_family_order
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get_or_insert_with(|| Arc::new(GdiFamilyOrder::enumerate())),
        )
    }
}

/// The part of DirectWrite's system collection a cached enumeration covers.
#[derive(Clone, Copy)]
enum CatalogScope<'a> {
    Family(&'a FontFamilyName),
    /// Every family, in GNU's family-less order.
    All(&'a GdiFamilyOrder),
}

fn build_win32_family_index(collection: &FontCollection) -> Win32FamilyIndex {
    let mut index = Win32FamilyIndex::default();
    for dw_family_index in 0..collection.get_font_family_count() {
        let Ok(family) = collection.font_family(dw_family_index) else {
            continue;
        };
        for dw_font_index in 0..family.get_font_count() {
            let Ok(font) = family.font(dw_font_index) else {
                continue;
            };
            let names = win32_family_names_for_font(&font);
            index.insert(
                Win32FaceSlot {
                    dw_family_index,
                    dw_font_index,
                },
                &names,
            );
        }
    }
    index
}

impl FontBackend for DirectWriteBackend {
    fn kind(&self) -> FontBackendKind {
        FontBackendKind::DirectWrite
    }

    /// GDI face names from GNU's three w32 frame font drivers
    /// (`family_list`).
    fn list_families(&self) -> Vec<FontFamilyName> {
        family_list::frame_family_list()
    }

    /// GNU's w32 driver gives no family name an alias. `w32_generic_family`
    /// (`src/w32font.c`) only sets `lfPitchAndFamily` for the lowercase
    /// symbols `monospace`, `mono`, `sans`, `sans_serif`, `sansserif`,
    /// `serif`, `decorative` and `script`, and no GDI face carries those
    /// names. A family is therefore matched as written, and
    /// `face-font-family-alternatives` and the family-less pass decide
    /// what a missing one becomes: `Monospace` is Cascadia Code through
    /// its alternatives, `sans` is the family-less font.
    fn resolve_family(&self, family: &str) -> String {
        family.to_string()
    }

    fn family_prefers_monospace(&self, family: &str) -> bool {
        let resolved = self.resolve_family(family);
        self.fonts_for_win32_family(&resolved)
            .into_iter()
            .next()
            .and_then(|font| font.is_monospace())
            .unwrap_or_default()
    }

    fn charless_discovery(&self) -> super::CharlessDiscovery {
        super::CharlessDiscovery::NamedFamilies
    }

    fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
        match &query.scope {
            FontCandidateScope::Family(family) => {
                self.cached_catalog_candidates(CatalogScope::Family(family), query)
            }
            FontCandidateScope::All => {
                let order = self.gdi_family_order();
                self.cached_catalog_candidates(CatalogScope::All(&order), query)
            }
            // System fallback is not keyed by `CandidateQueryKey` (it is not
            // shown to read only keyed fields), so it is never cached.
            FontCandidateScope::NativeFallback { .. } => {
                native_fallback_candidate(query).into_iter().collect()
            }
        }
    }

    /// An exact identity names one file face. For the whole-catalog scope,
    /// DirectWrite places that face (`IDWriteFontCollection::GetFontFromFontFace`)
    /// and only its family is enumerated, so the query costs one family
    /// rather than every installed font. The catalog walk remains for faces
    /// it cannot place: native identities, files it cannot open, and
    /// variable-font instances that DirectWrite lists under another family.
    fn list_candidates_for_identity(
        &self,
        query: &FontCandidateQuery,
        identity: &ResolvedFontIdentity,
    ) -> Vec<FontCandidate> {
        if matches!(query.scope, FontCandidateScope::All) {
            let placed = match place_identity(identity) {
                IdentityPlacement::Static(Some(font)) => {
                    Some(identity_candidates_in_family_of(&font, query, identity))
                }
                IdentityPlacement::Static(None) => Some(Vec::new()),
                IdentityPlacement::Variable(font) => {
                    Some(identity_candidates_in_family_of(&font, query, identity))
                        .filter(|candidates| !candidates.is_empty())
                }
                IdentityPlacement::Unplaced => None,
            };
            if let Some(mut candidates) = placed {
                if candidates.len() > 1 {
                    self.gdi_family_order().sort(&mut candidates);
                }
                return candidates;
            }
        }
        self.list_candidates(query)
            .into_iter()
            .filter(|candidate| candidate.matched.identity == *identity)
            .collect()
    }

    fn opened_font_has_char(&self, matched: &PlatformFontMatch, ch: char) -> bool {
        let key: DirectWriteCoverageKey = (
            matched.identity.file_path.clone(),
            matched.identity.file_face_index(),
            matched.identity.postscript_name.clone(),
        );
        if let Some(cached) = self
            .opened_charsets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .cloned()
        {
            if let Some(pages) = cached {
                return pages.has_char(ch);
            }
            return self
                .open_face_for_match(matched)
                .is_some_and(|face| face_supports_char(&face, ch));
        }
        let Some(face) = self.open_face_for_match(matched) else {
            return false;
        };
        let pages = font_coverage_pages(&face).map(Arc::new);
        let covered = match pages.as_ref() {
            Some(pages) => pages.has_char(ch),
            None => face_supports_char(&face, ch),
        };
        self.opened_charsets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, pages);
        covered
    }

    /// Listing defers the expensive part of finalization to first use: GDI
    /// face authority (and any rebinding to GDI's copy of a file) for a file
    /// face, and reading the font file for a native face. The structural
    /// checks that decide whether a native face can open at all stay here,
    /// so listing still publishes only faces this backend can open.
    fn finalize_listed(&self, matched: PlatformFontCandidate) -> Option<super::ListedFace> {
        if matches!(&matched.locator, PlatformFontCandidateLocator::File(_)) {
            return Some(super::ListedFace::Deferred(matched));
        }
        let font = self.font_of(matched.family(), &matched.identity)?;
        let face = font.create_font_face();
        let files = face.files().ok()?;
        let [_] = files.as_slice() else {
            return None;
        };
        (face.get_index() == matched.identity.file_face_index())
            .then_some(super::ListedFace::Deferred(matched))
    }

    fn finalize_match(&self, matched: PlatformFontCandidate) -> Option<PlatformFontMatch> {
        if matches!(&matched.locator, PlatformFontCandidateLocator::File(_)) {
            if let Some(font) = self.font_of(matched.family(), &matched.identity) {
                match cell_metrics::resolve_gdi_authority(
                    &font,
                    &matched.identity,
                    &matched.metadata,
                ) {
                    cell_metrics::GdiFaceAuthority::ExactFile => {}
                    cell_metrics::GdiFaceAuthority::RebindToFace {
                        face,
                        realized_face_name,
                    } => {
                        if let Some(rebound) =
                            rebind_file_candidate_to_gdi_face(&matched, &face, &realized_face_name)
                        {
                            return Some(rebound);
                        }
                    }
                    cell_metrics::GdiFaceAuthority::HdcUnavailable { realized_face_name } => {
                        tracing::debug!(
                            target: "font_boundary",
                            family = %matched.metadata.family,
                            realized = %realized_face_name,
                            "CreateFontFaceFromHdc was unavailable during finalization; retaining DirectWrite file"
                        );
                    }
                    cell_metrics::GdiFaceAuthority::Refused { reason, realized } => {
                        tracing::debug!(
                            target: "font_boundary",
                            family = %matched.metadata.family,
                            ?reason,
                            realized = realized.as_deref().unwrap_or(""),
                            "GDI selected a substitute face during finalization; retaining DirectWrite file"
                        );
                    }
                }
            }
            return matched.into_file_match();
        }
        let font = self.font_of(matched.family(), &matched.identity)?;
        let face = font.create_font_face();
        let files = face.files().ok()?;
        let [file] = files.as_slice() else {
            return None;
        };
        let face_index = face.get_index();
        if face_index != matched.identity.file_face_index() {
            return None;
        }
        let asset = self
            .native_assets
            .get_or_materialize(&matched.identity, || file.font_file_bytes().ok())?;
        matched.into_memory_match(asset)
    }

    fn design_metrics(&self, matched: &PlatformFontMatch) -> Option<PlatformFontDesignMetrics> {
        self.open_face_for_match(matched)
            .and_then(|face| font_design_metrics(&face))
    }

    /// GNU w32font opens `lfHeight = -size` and still reports the request as
    /// `font->pixel_size` (`src/w32font.c:1072-1142`).
    fn open_driver_chosen(
        &self,
        matched: &PlatformFontMatch,
        requested: neovm_core::emacs_core::display_host::NonPositivePixelSize,
    ) -> super::DriverChosenOpen {
        let font = self.font_of(matched.family(), &matched.identity);
        match cell_metrics::gdi_driver_chosen_em(matched, font, requested) {
            Some(render) => super::DriverChosenOpen::ReportsRequest { render, requested },
            // `w32font_open_internal` returns 0 when GDI creates no font.
            None => super::DriverChosenOpen::Unopenable,
        }
    }

    fn cell_metrics(
        &self,
        matched: &PlatformFontMatch,
        pixel_size: f32,
    ) -> Option<crate::font::probe::FontPxMetrics> {
        // One Windows cell source: GDI TEXTMETRIC via w32font_open_internal.
        // Design-unit scaling remains only when GDI cannot open this face.
        // A localized face name is not that refusal.
        let font = self.font_of(matched.family(), &matched.identity);
        cell_metrics::gdi_cell_metrics(matched, font, pixel_size).or_else(|| {
            tracing::warn!(
                target: "font_boundary",
                family = %matched.metadata.family,
                pixel_size,
                "Windows cell metrics fell back from GDI TEXTMETRIC to design units"
            );
            matched.pixel_metrics(pixel_size)
        })
    }

    fn advance_catalog_generation(&mut self) {
        self.native_assets.clear();
        *self
            .gdi_family_order
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .win32_family_index
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        self.candidate_cache
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.opened_charsets
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.font_places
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

fn font_coverage_pages(face: &FontFace) -> Option<FontCoveragePages> {
    let mut face1_ptr = ptr::null_mut();
    // SAFETY: `face.as_ptr()` is a live COM `IDWriteFontFace`; successful
    // `QueryInterface` transfers one owned reference into `ComPtr`.
    let qi_hr =
        unsafe { (*face.as_ptr()).QueryInterface(&IDWriteFontFace1::uuidof(), &mut face1_ptr) };
    if qi_hr != S_OK || face1_ptr.is_null() {
        return None;
    }
    let face1 = unsafe { ComPtr::from_raw(face1_ptr as *mut IDWriteFontFace1) };
    let mut actual_count: u32 = 0;
    // SAFETY: querying with count=0 and null buffer reports the required count.
    let size_hr = unsafe { face1.GetUnicodeRanges(0, ptr::null_mut(), &mut actual_count) };
    if size_hr != S_OK && size_hr != HRESULT_FROM_WIN32(ERROR_INSUFFICIENT_BUFFER) {
        return None;
    }
    let mut pages = FontCoveragePages::default();
    if actual_count == 0 {
        return Some(pages);
    }
    let mut ranges = vec![DWRITE_UNICODE_RANGE { first: 0, last: 0 }; actual_count as usize];
    let mut filled_count: u32 = 0;
    // SAFETY: `ranges` has length `actual_count` and lives for the call.
    let read_hr =
        unsafe { face1.GetUnicodeRanges(actual_count, ranges.as_mut_ptr(), &mut filled_count) };
    if read_hr != S_OK {
        return None;
    }
    let filled = (filled_count as usize).min(ranges.len());
    for range in &ranges[..filled] {
        pages.insert_range(range.first, range.last);
    }
    Some(pages)
}

fn face_supports_char(face: &FontFace, ch: char) -> bool {
    face.glyph_indices(&[u32::from(ch)])
        .is_ok_and(|glyphs| glyphs.first().copied().unwrap_or(0) != 0)
}

/// Enforce spec-level `charset_ranges` and `any_of_chars` constraints without
/// re-checking `query.required` (used by `NativeFallback`, where DirectWrite
/// `MapCharacters` may map only a prefix of `query.required`).
fn font_supports_spec_constraints(font: &Font, query: &FontCandidateQuery) -> bool {
    let mut required_codepoints: Vec<u32> = Vec::new();
    for &(first, second) in &query.charset_ranges {
        let from = first.min(second);
        let to = first.max(second);
        required_codepoints.extend(from..=to);
    }
    let needs_any = query.any_of_chars.as_deref();
    if required_codepoints.is_empty() && needs_any.is_none() {
        return true;
    }
    let face = font.create_font_face();
    if !required_codepoints.is_empty()
        && !face
            .glyph_indices(&required_codepoints)
            .is_ok_and(|glyphs| glyphs.iter().all(|glyph| *glyph != 0))
    {
        return false;
    }
    if let Some(any_of) = needs_any {
        if any_of.is_empty() {
            return false;
        }
        if !face
            .glyph_indices(any_of)
            .is_ok_and(|glyphs| glyphs.iter().any(|glyph| *glyph != 0))
        {
            return false;
        }
    }
    true
}

fn font_supports_query(font: &Font, query: &FontCandidateQuery) -> bool {
    let required_chars: Vec<u32> = query.required.chars().map(u32::from).collect();
    if !required_chars.is_empty() {
        let face = font.create_font_face();
        if !face
            .glyph_indices(&required_chars)
            .is_ok_and(|glyphs| glyphs.iter().all(|glyph| *glyph != 0))
        {
            return false;
        }
    }
    font_supports_spec_constraints(font, query)
}

fn rebind_file_candidate_to_gdi_face(
    candidate: &PlatformFontCandidate,
    gdi_face: &FontFace,
    realized_face_name: &str,
) -> Option<PlatformFontMatch> {
    let files = gdi_face.files().ok()?;
    let [file] = files.as_slice() else {
        return None;
    };
    let DirectWriteReplaySource::File(path) =
        DirectWriteReplaySource::classify(file.font_file_path().ok(), gdi_face.get_type())?
    else {
        return None;
    };
    let face_index = gdi_face.get_index();
    let variations = font_variations(gdi_face)
        .unwrap_or_else(|| candidate.identity.variation_coords.as_slice().to_vec());
    let rebound = PlatformFontCandidate::from_platform_file(
        FontBackendKind::DirectWrite,
        &path,
        face_index,
        candidate.identity.postscript_name.clone(),
        variations,
        candidate.metadata.clone(),
    )?
    .into_file_match()?;
    tracing::debug!(
        target: "font_boundary",
        family = %candidate.metadata.family,
        realized = %realized_face_name,
        directwrite_path = candidate.file_path().unwrap_or(""),
        gdi_path = %path.display(),
        gdi_index = face_index,
        "rebound Windows font match to GDI-authoritative font file"
    );
    Some(rebound)
}

/// Where DirectWrite's system collection holds the file face an identity
/// names.
enum IdentityPlacement {
    /// A face without variation axes. Every collection font with its
    /// identity is the returned font or a simulated sibling in its family;
    /// `None` means the collection does not hold the face.
    Static(Option<Font>),
    /// A variable face. Its named instances share the file and can sit in
    /// other families, so this font's family is only the first place to
    /// look.
    Variable(Font),
    /// DirectWrite cannot place the face; only a catalog walk can decide.
    Unplaced,
}

fn place_identity(identity: &ResolvedFontIdentity) -> IdentityPlacement {
    // DirectWrite places case spellings of a file but not its verbatim
    // `\\?\` spelling, which the identity's file key equates. Open the
    // face under the native spelling so DirectWrite and the key agree on
    // which collection font is this file.
    let Some(face) = identity
        .file_path
        .as_deref()
        .and_then(|path| FontFile::new_from_path(&*PathComparison::HOST.native_spelling(path)))
        .and_then(|file| {
            file.create_face(identity.file_face_index(), DWRITE_FONT_SIMULATIONS_NONE)
                .ok()
        })
    else {
        return IdentityPlacement::Unplaced;
    };
    let Some(axes) = font_variations(&face) else {
        return IdentityPlacement::Unplaced;
    };
    match (
        FontCollection::system().font_from_face(&face),
        axes.is_empty(),
    ) {
        (Ok(font), true) => IdentityPlacement::Static(Some(font)),
        (Ok(font), false) => IdentityPlacement::Variable(font),
        (Err(DWRITE_E_NOFONT), true) => IdentityPlacement::Static(None),
        (Err(_), _) => IdentityPlacement::Unplaced,
    }
}

/// The candidates with IDENTITY in FONT's family, as the whole-catalog
/// enumeration would list them.
fn identity_candidates_in_family_of(
    font: &Font,
    query: &FontCandidateQuery,
    identity: &ResolvedFontIdentity,
) -> Vec<FontCandidate> {
    let Some(family) = font_family_of(font) else {
        return Vec::new();
    };
    (0..family.get_font_count())
        .filter_map(|index| family.font(index).ok())
        .filter(|font| font_supports_query(font, query))
        .filter_map(font_candidate_from_font)
        .filter(|candidate| candidate.matched.identity == *identity)
        .collect()
}

/// The family object FONT belongs to, which a lookup by name could confuse
/// with another family sharing a localized name.
fn font_family_of(font: &Font) -> Option<FontFamily> {
    let mut family: *mut IDWriteFontFamily = ptr::null_mut();
    // SAFETY: `font` owns a live COM `IDWriteFont`; on `S_OK`, DirectWrite
    // returns an owned `IDWriteFontFamily` reference in `family`.
    let status = unsafe { (*font.as_ptr()).GetFontFamily(&mut family) };
    if status != S_OK || family.is_null() {
        return None;
    }
    // SAFETY: `family` is a newly returned owned `IDWriteFontFamily`.
    Some(FontFamily::take(unsafe { ComPtr::from_raw(family) }))
}

pub(super) fn open_font_face_from_identity(identity: &ResolvedFontIdentity) -> Option<FontFace> {
    let path = identity.file_path.as_deref()?;
    let font_file = FontFile::new_from_path(path)?;
    font_file
        .create_face(identity.file_face_index(), DWRITE_FONT_SIMULATIONS_NONE)
        .ok()
}

fn to_directwrite_weight(weight: u16) -> FontWeight {
    FontWeight::from_u32(u32::from(weight.clamp(1, 999)))
}

fn native_fallback_candidate(query: &FontCandidateQuery) -> Option<FontCandidate> {
    let FontCandidateScope::NativeFallback { base_family } = &query.scope else {
        return None;
    };
    let text: String = query.required.chars().collect();
    if text.is_empty() {
        return None;
    }
    let fallback = FontFallback::get_system_fallback()?;
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let text_len = u32::try_from(utf16.len()).ok()?;
    let locale = query
        .languages
        .first()
        .cloned()
        .or_else(user_default_locale)
        .unwrap_or_else(|| "und".to_string());
    let analysis = TextAnalysisSource::from_text(
        Box::new(SingleLocaleAnalysis {
            text_len,
            locale,
            direction: query.direction,
        }),
        Cow::Owned(utf16),
    );
    let collection = FontCollection::system();
    fallback
        .map_characters(
            &analysis,
            0,
            text_len,
            &collection,
            Some(base_family.as_str()),
            to_directwrite_weight(query.requested_weight),
            if query.requested_slant.is_italic() {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            },
            to_directwrite_stretch(query.requested_width),
        )
        .mapped_font
        .filter(|font| font_supports_spec_constraints(font, query))
        .and_then(font_candidate_from_font)
}

struct LocalizedStrings(ComPtr<IDWriteLocalizedStrings>);

impl LocalizedStrings {
    fn from_family(family: &FontFamily) -> Option<Self> {
        let mut strings = ptr::null_mut();
        // SAFETY: `family` owns this interface for the duration of the call.
        // On success DirectWrite returns a new, non-null COM reference through
        // `strings`; `ComPtr` takes ownership of that reference below.
        let status = unsafe { (*family.as_ptr()).GetFamilyNames(&mut strings) };
        if status != S_OK || strings.is_null() {
            return None;
        }
        // SAFETY: the successful call above returned an owned, non-null
        // `IDWriteLocalizedStrings` reference. `ComPtr` releases it on drop.
        Some(Self(unsafe { ComPtr::from_raw(strings) }))
    }

    fn from_win32_family_names(font: &Font) -> Option<Self> {
        let mut strings = ptr::null_mut();
        let mut exists: BOOL = FALSE;
        // SAFETY: `font` owns a live COM `IDWriteFont`; on success with
        // `exists == TRUE`, DirectWrite returns a new owned reference in `strings`.
        let status = unsafe {
            (*font.as_ptr()).GetInformationalStrings(
                DWRITE_INFORMATIONAL_STRING_WIN32_FAMILY_NAMES,
                &mut strings,
                &mut exists,
            )
        };
        if status != S_OK || exists != TRUE || strings.is_null() {
            return None;
        }
        // SAFETY: `strings` is a newly returned owned `IDWriteLocalizedStrings`.
        Some(Self(unsafe { ComPtr::from_raw(strings) }))
    }

    fn from_font_family(font: &Font) -> Option<Self> {
        let mut family_ptr: *mut IDWriteFontFamily = ptr::null_mut();
        // SAFETY: `font` owns a live COM `IDWriteFont`; on `S_OK`, DirectWrite
        // returns an owned `IDWriteFontFamily` reference in `family_ptr`.
        let status = unsafe { (*font.as_ptr()).GetFontFamily(&mut family_ptr) };
        if status != S_OK || family_ptr.is_null() {
            return None;
        }
        // SAFETY: `family_ptr` is a newly returned owned `IDWriteFontFamily`.
        let family = unsafe { ComPtr::from_raw(family_ptr) };
        let mut strings = ptr::null_mut();
        // SAFETY: `family` owns a live `IDWriteFontFamily`; on `S_OK`,
        // DirectWrite returns an owned `IDWriteLocalizedStrings` in `strings`.
        let status = unsafe { family.GetFamilyNames(&mut strings) };
        if status != S_OK || strings.is_null() {
            return None;
        }
        // SAFETY: `strings` is a newly returned owned `IDWriteLocalizedStrings`.
        Some(Self(unsafe { ComPtr::from_raw(strings) }))
    }

    fn names(&self) -> Vec<String> {
        // SAFETY: `self.0` owns a live DirectWrite localized-strings interface.
        let count = unsafe { self.0.GetCount() };
        (0..count).filter_map(|index| self.name(index)).collect()
    }

    fn name(&self, index: u32) -> Option<String> {
        let mut length = 0;
        // SAFETY: `self.0` is live and DirectWrite validates `index` against
        // the collection. The out-parameter points to initialized storage.
        if unsafe { self.0.GetStringLength(index, &mut length) } != S_OK {
            return None;
        }
        let buffer_len = length.checked_add(1)?;
        let mut buffer = vec![0; usize::try_from(buffer_len).ok()?];
        // SAFETY: the buffer has `buffer_len` UTF-16 code units, including the
        // terminator requested by DirectWrite, and remains live for the call.
        if unsafe { self.0.GetString(index, buffer.as_mut_ptr(), buffer_len) } != S_OK {
            return None;
        }
        String::from_utf16(&buffer[..usize::try_from(length).ok()?]).ok()
    }
}

fn localized_family_names(family: FontFamily) -> Vec<String> {
    LocalizedStrings::from_family(&family)
        .map(|strings| strings.names())
        .unwrap_or_default()
}

/// All localized GDI-level family aliases for `font` (e.g., `"Microsoft YaHei"`
/// and `"微软雅黑"`, `"LXGW WenKai Mono"` and `"霞鹜文楷等宽"`, or
/// `"Microsoft YaHei Light"` and `"微软雅黑 Light"`).
///
/// Prefers `DWRITE_INFORMATIONAL_STRING_WIN32_FAMILY_NAMES` (OpenType name ID 1)
/// so GDI subfamilies like `Light` do not falsely match the base typographic
/// family, falling back to `IDWriteFontFamily::GetFamilyNames` only when Win32
/// family strings are absent.
fn win32_family_names_for_font(font: &Font) -> Win32FamilyNames {
    let gdi_face = cell_metrics::gdi_family_name(font);
    let win32_localized = LocalizedStrings::from_win32_family_names(font)
        .map(|strings| strings.names())
        .unwrap_or_default();
    let typographic_fallback = if win32_localized.is_empty() {
        LocalizedStrings::from_font_family(font)
            .map(|strings| strings.names())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    Win32FamilyNames::collect(gdi_face.as_deref(), &win32_localized, &typographic_fallback)
}

pub(super) fn localized_gdi_aliases_for_font(font: &Font) -> Vec<String> {
    win32_family_names_for_font(font).into_aliases()
}

pub(super) fn localized_gdi_aliases_for_family_name(family_name: &str) -> Vec<String> {
    let collection = FontCollection::system();
    let mut names = Vec::new();
    if let Some(family) = collection.font_family_by_name(family_name).ok().flatten() {
        for index in 0..family.get_font_count() {
            let Ok(font) = family.font(index) else {
                continue;
            };
            if gdi_face_name_is(&font, family_name) {
                names.extend(localized_gdi_aliases_for_font(&font));
            }
        }
        if names.is_empty() {
            names.extend(localized_family_names(family));
        }
        return names;
    }
    for family in collection.families_iter() {
        for index in 0..family.get_font_count() {
            let Ok(font) = family.font(index) else {
                continue;
            };
            let win32_names = win32_family_names_for_font(&font);
            if win32_names.matches(family_name) {
                names.extend(win32_names.into_aliases());
            }
        }
        if !names.is_empty() {
            break;
        }
    }
    names
}

fn gdi_face_name_is(font: &Font, requested: &str) -> bool {
    win32_family_names_for_font(font).matches(requested)
}

fn font_candidate_from_font(font: Font) -> Option<FontCandidate> {
    let face = font.create_font_face();
    let files = face.files().ok()?;
    let [file] = files.as_slice() else {
        return None;
    };
    let face_type = face.get_type();
    let Some(replay) = DirectWriteReplaySource::classify(file.font_file_path().ok(), face_type)
    else {
        tracing::warn!(
            target: "font_boundary",
            family = %font.family_name(),
            ?face_type,
            "URL-less DirectWrite stream format cannot be replayed by the shared font materializer"
        );
        return None;
    };
    let variations = font_variations(&face)?;
    let postscript_name = font.informational_string(InformationalStringId::PostscriptName);
    let spacing = if font.is_monospace().unwrap_or_default() {
        100
    } else {
        0
    };
    let width = from_directwrite_stretch(font.stretch());
    let metadata = PlatformFontMetadata {
        foundry: None,
        // GNU FONT_FAMILY_INDEX is LOGFONT lfFaceName, not the DirectWrite
        // locale family (`w32_enumfont_pattern_entity`).
        family: cell_metrics::gdi_family_name(&font).unwrap_or_else(|| font.family_name()),
        weight: Some(font.weight().to_u32().clamp(1, u32::from(u16::MAX)) as u16),
        slant: match font.style() {
            FontStyle::Italic => FontSlant::Italic,
            FontStyle::Oblique => FontSlant::Oblique,
            FontStyle::Normal => FontSlant::Normal,
        },
        width: Some(width),
        spacing: Some(spacing),
        design_metrics: None,
        size: replay.size(),
    };
    let matched = match replay {
        DirectWriteReplaySource::File(path) => PlatformFontCandidate::from_platform_file(
            FontBackendKind::DirectWrite,
            &path,
            face.get_index(),
            postscript_name,
            variations,
            metadata,
        )?,
        DirectWriteReplaySource::NativeOutline => PlatformFontCandidate {
            identity: directwrite_native_identity(
                &font,
                face.get_index(),
                postscript_name,
                variations,
            ),
            locator: PlatformFontCandidateLocator::Native,
            metadata,
        },
    };
    Some(FontCandidate { matched })
}

#[derive(Debug, Eq, PartialEq)]
enum DirectWriteReplaySource {
    File(PathBuf),
    NativeOutline,
}

impl DirectWriteReplaySource {
    fn classify(file_path: Option<PathBuf>, face_type: FontFaceType) -> Option<Self> {
        if let Some(path) = file_path {
            return Some(Self::File(path));
        }
        match face_type {
            FontFaceType::Cff | FontFaceType::TrueType | FontFaceType::TrueTypeCollection => {
                Some(Self::NativeOutline)
            }
            FontFaceType::Unknown
            | FontFaceType::RawCff
            | FontFaceType::Type1
            | FontFaceType::Vector
            | FontFaceType::Bitmap => None,
        }
    }

    fn size(&self) -> super::PlatformFontSize {
        match self {
            // The shared materializer opens the exact file after discovery so
            // it can distinguish a scalable outline from a fixed strike.
            Self::File(_) => super::PlatformFontSize::Unknown,
            // A native locator is constructed only for replayable outline
            // formats, so it needs no file-based capability probe.
            Self::NativeOutline => super::PlatformFontSize::Scalable,
        }
    }
}

/// The collection font holding IDENTITY, looked for first in the family
/// named FAMILY_NAME, without the backend's memory of earlier answers
/// ([`DirectWriteBackend::font_of`]).
#[cfg(test)]
fn find_font(family_name: &str, identity: &ResolvedFontIdentity) -> Option<Font> {
    locate_font(family_name, identity)?.font(family_name)
}

/// Where the collection holds IDENTITY, looked for first in the family
/// named FAMILY_NAME.
fn locate_font(family_name: &str, identity: &ResolvedFontIdentity) -> Option<FontPlace> {
    let collection = FontCollection::system();
    let font_index_in = |family: &FontFamily| {
        (0..family.get_font_count()).find(|&index| {
            family
                .font(index)
                .is_ok_and(|font| font_matches(&font, identity))
        })
    };
    if let Some(font) = collection
        .font_family_by_name(family_name)
        .ok()
        .flatten()
        .and_then(|family| font_index_in(&family))
    {
        return Some(FontPlace::NamedFamily { font });
    }
    // The stored family is the GDI lfFaceName. When that string is not a
    // DirectWrite family name, the file identity still names the face.
    (0..collection.get_font_family_count()).find_map(|family| {
        let font = font_index_in(&collection.font_family(family).ok()?)?;
        Some(FontPlace::Collection { family, font })
    })
}

fn font_matches(font: &Font, identity: &ResolvedFontIdentity) -> bool {
    if identity.file_path.is_none() {
        return native_identity_from_font(font).as_ref() == Some(identity);
    }
    let face = font.create_font_face();
    if face.get_index() != identity.file_face_index() {
        return false;
    }
    if let Some(expected_name) = identity.postscript_name.as_deref()
        && font
            .informational_string(InformationalStringId::PostscriptName)
            .as_deref()
            != Some(expected_name)
    {
        return false;
    }
    let Some(variations) = font_variations(&face) else {
        return false;
    };
    if variations.as_slice() != identity.variation_coords.as_slice() {
        return false;
    }
    let Some(expected_path) = identity.file_path.as_deref() else {
        return false;
    };
    let Ok(files) = face.files() else {
        return false;
    };
    files.len() == 1
        && files[0].font_file_path().is_ok_and(|path| {
            PathComparison::HOST.same_path(&path.to_string_lossy(), expected_path)
        })
}

fn native_identity_from_font(font: &Font) -> Option<ResolvedFontIdentity> {
    let face = font.create_font_face();
    Some(directwrite_native_identity(
        font,
        face.get_index(),
        font.informational_string(InformationalStringId::PostscriptName),
        font_variations(&face)?,
    ))
}

fn directwrite_native_identity(
    font: &Font,
    face_index: u32,
    postscript_name: Option<String>,
    variations: Vec<FontVariationCoord>,
) -> ResolvedFontIdentity {
    let stable_key = match postscript_name.as_deref() {
        Some(name) => format!("directwrite:postscript:{}:{name}#{face_index}", name.len()),
        None => {
            let family = font.family_name();
            format!(
                "directwrite:family:{}:{family}#{face_index}:{}:{}:{}",
                family.len(),
                font.weight().to_u32(),
                font_style_key(font.style()),
                from_directwrite_stretch(font.stretch()).gnu_numeric(),
            )
        }
    };
    ResolvedFontIdentity::from_native_with_variations(
        FontBackendKind::DirectWrite,
        stable_key,
        face_index,
        postscript_name,
        variations,
    )
}

fn font_variations(face: &dwrote::FontFace) -> Option<Vec<FontVariationCoord>> {
    let mut variations = face
        .variations()
        .ok()?
        .into_iter()
        .filter_map(|axis| FontVariationCoord::try_new(axis.axisTag.swap_bytes(), axis.value))
        .collect::<Vec<_>>();
    variations.sort_unstable_by_key(|coord| (coord.tag(), coord.value_bits()));
    Some(variations)
}

fn font_style_key(style: FontStyle) -> &'static str {
    match style {
        FontStyle::Normal => "normal",
        FontStyle::Oblique => "oblique",
        FontStyle::Italic => "italic",
    }
}

fn font_design_metrics(face: &dwrote::FontFace) -> Option<PlatformFontDesignMetrics> {
    let metrics = face.metrics().metrics0();
    let codepoints: Vec<u32> = (32..=126).collect();
    let glyphs = face.glyph_indices(&codepoints).ok()?;
    let advances: Vec<i32> = face
        .design_glyph_metrics(&glyphs, false)
        .ok()?
        .into_iter()
        .map(|metrics| metrics.advanceWidth as i32)
        .filter(|advance| *advance > 0)
        .collect();
    let max_advance = advances.iter().copied().max().unwrap_or(0);
    let average_advance = if advances.is_empty() {
        0
    } else {
        advances.iter().sum::<i32>() / advances.len() as i32
    };
    Some(PlatformFontDesignMetrics {
        units_per_em: u32::from(metrics.designUnitsPerEm),
        ascent: i32::from(metrics.ascent),
        descent: i32::from(metrics.descent),
        line_gap: i32::from(metrics.lineGap),
        max_advance,
        space_advance: advances.first().copied().unwrap_or(0),
        average_advance,
    })
}

fn to_directwrite_stretch(width: FontWidth) -> FontStretch {
    match width {
        FontWidth::UltraCondensed => FontStretch::UltraCondensed,
        FontWidth::ExtraCondensed => FontStretch::ExtraCondensed,
        FontWidth::Condensed => FontStretch::Condensed,
        FontWidth::SemiCondensed => FontStretch::SemiCondensed,
        FontWidth::Normal => FontStretch::Normal,
        FontWidth::SemiExpanded => FontStretch::SemiExpanded,
        FontWidth::Expanded => FontStretch::Expanded,
        FontWidth::ExtraExpanded => FontStretch::ExtraExpanded,
        FontWidth::UltraExpanded => FontStretch::UltraExpanded,
    }
}

fn from_directwrite_stretch(width: FontStretch) -> FontWidth {
    match width {
        FontStretch::Undefined | FontStretch::Normal => FontWidth::Normal,
        FontStretch::UltraCondensed => FontWidth::UltraCondensed,
        FontStretch::ExtraCondensed => FontWidth::ExtraCondensed,
        FontStretch::Condensed => FontWidth::Condensed,
        FontStretch::SemiCondensed => FontWidth::SemiCondensed,
        FontStretch::SemiExpanded => FontWidth::SemiExpanded,
        FontStretch::Expanded => FontWidth::Expanded,
        FontStretch::ExtraExpanded => FontWidth::ExtraExpanded,
        FontStretch::UltraExpanded => FontWidth::UltraExpanded,
    }
}

fn user_default_locale() -> Option<String> {
    sys_locale::get_locale().filter(|locale| !locale.is_empty())
}

struct SingleLocaleAnalysis {
    text_len: u32,
    locale: String,
    direction: TextDirection,
}

impl TextAnalysisSourceMethods for SingleLocaleAnalysis {
    fn get_locale_name(&self, text_position: u32) -> (Cow<'_, str>, u32) {
        (
            Cow::Borrowed(&self.locale),
            self.text_len.saturating_sub(text_position),
        )
    }

    fn get_paragraph_reading_direction(&self) -> winapi::um::dwrite::DWRITE_READING_DIRECTION {
        match self.direction {
            TextDirection::LeftToRight => {
                winapi::um::dwrite::DWRITE_READING_DIRECTION_LEFT_TO_RIGHT
            }
            TextDirection::RightToLeft => {
                winapi::um::dwrite::DWRITE_READING_DIRECTION_RIGHT_TO_LEFT
            }
        }
    }
}

#[cfg(test)]
pub(crate) use cell_metrics::{read_gdi_text_metric, screen_log_pixels_y};

#[cfg(test)]
#[path = "tests/windows_test.rs"]
mod tests;
