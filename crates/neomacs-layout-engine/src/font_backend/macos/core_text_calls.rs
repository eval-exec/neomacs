//! Audited CoreText leaf for the macOS catalog.
//!
//! Apple and CoreFoundation objects never leave this module.  The rest of the
//! font pipeline consumes owned Rust data through the safe functions below.
//! The released `objc2` bindings still mark calls unsafe when their generated
//! signatures cannot express array element types or non-null relationships;
//! those contracts are checked here once rather than at every resolver call.

use super::super::{CoreTextCoverageBitmap, FontSlant, FontWidth, PlatformFontDesignMetrics};
use super::{CandidateQueryKey, CandidateRequiredKey, CandidateScopeKey};
use neomacs_display_protocol::font::{
    FontBackendKind, FontFilePath, FontVariationCoord, ResolvedFontIdentity,
};
use neovm_core::emacs_core::display_host::NonPositivePixelSize;
use objc2_core_foundation::{
    CFArray, CFAttributedString, CFCharacterSet, CFDictionary, CFMutableCharacterSet, CFNumber,
    CFRange, CFRetained, CFString, CFType, CFURL, CFURLPathStyle, CGRect, CGSize,
};
use objc2_core_text::{
    CTFont, CTFontCollection, CTFontDescriptor, CTFontManagerCopyAvailableFontFamilyNames,
    CTFontManagerCreateFontDescriptorsFromURL, CTFontOrientation, CTFontSymbolicTraits,
    CTFontTableOptions, CTFontUIFontType, CTLine, CTRun, kCTFontAttributeName,
    kCTFontNameAttribute, kCTFontURLAttribute, kCTFontVariationAxisIdentifierKey,
    kCTFontWeightTrait, kCTFontWidthTrait, kCTLanguageAttributeName,
};
use std::collections::{HashMap, VecDeque};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};

#[derive(Clone, Debug)]
pub(super) struct Candidate {
    pub(super) path: Option<PathBuf>,
    pub(super) postscript_name: String,
    pub(super) family: String,
    pub(super) weight: u16,
    pub(super) slant: FontSlant,
    pub(super) width: FontWidth,
    pub(super) spacing: i32,
    pub(super) variation_coords: Vec<FontVariationCoord>,
    /// CoreText's `kCTFontTraitBold` symbolic trait, which GNU's driver uses
    /// (with `kCTFontTraitItalic`) to decide which styles to synthesize.
    pub(super) bold_trait: bool,
}

pub(super) fn available_family_names() -> Vec<String> {
    // SAFETY: CoreText promises an array of CFString values. The typed cast is
    // confined here and every value is retained by `CFArray::get`.
    let families = unsafe {
        let values = CTFontManagerCopyAvailableFontFamilyNames();
        CFRetained::cast_unchecked::<CFArray<CFString>>(values)
    };
    (0..families.len())
        .filter_map(|index| families.get(index))
        .map(|family| family.to_string())
        .collect()
}

pub(super) fn resolve_generic_family(family: &str) -> Option<String> {
    // GNU Emacs 31.1 macos-ns uses `mac-ct` (`src/macfont.m:1119-1160`), which
    // does not alias "Sans Serif" / "sans-serif" / "sans" to Helvetica
    // (`CTFontUIFontType::User`), allowing `face-font-family-alternatives`
    // (`lisp/faces.el:136`) to select Tahoma for `variable-pitch` / `tab-line`.
    let kind = match family.trim().to_ascii_lowercase().as_str() {
        "fixed" | "mono" | "monospace" => CTFontUIFontType::UserFixedPitch,
        _ => return None,
    };
    // SAFETY: `None` is explicitly accepted for the optional language and the
    // generated wrapper owns the Create result with `CFRetained`.
    let font = unsafe { CTFont::new_ui_font_for_language(kind, 0.0, None) }?;
    font_family_name(&font)
}

// `CTFontCopyFamilyName` and `CTFontCopyPostScriptName` are documented to
// return a retained string, but CoreText can return NULL: the #673 backtrace
// on macOS 26.7.2 panicked inside the generated binding for the family name.
// The generated objc2 wrappers mark these results non-null, so the two Copy
// calls are declared here and absence stays an Option, matching GNU's
// `if (family_name)` / `if (name1)` checks in `src/macfont.m:2783` and `:3759`.
#[allow(non_snake_case)]
unsafe extern "C-unwind" {
    fn CTFontCopyFamilyName(font: &CTFont) -> Option<NonNull<CFString>>;
    fn CTFontCopyPostScriptName(font: &CTFont) -> Option<NonNull<CFString>>;
}

pub(super) fn font_family_name(font: &CTFont) -> Option<String> {
    // SAFETY: `font` is a live retained CoreText object, and the Copy result
    // is an owned reference that `CFRetained` takes over.
    let name = unsafe { CTFontCopyFamilyName(font) }?;
    Some(unsafe { CFRetained::from_raw(name) }.to_string())
}

pub(super) fn font_postscript_name(font: &CTFont) -> Option<String> {
    // SAFETY: as in `font_family_name`; the returned reference is owned.
    let name = unsafe { CTFontCopyPostScriptName(font) }?;
    Some(unsafe { CFRetained::from_raw(name) }.to_string())
}

/// GNU accepts a best-matched face when its requested family is catalogued,
/// or when CoreText resolves the request to the same family. A NULL family
/// name cannot prove the CoreText-resolved case, so it is accepted only when
/// the requested family is already catalogued and declined otherwise.
pub(super) fn fallback_family_matches(
    requested: &str,
    is_available: bool,
    resolved: Option<&str>,
) -> bool {
    is_available || resolved.is_some_and(|name| name.eq_ignore_ascii_case(requested))
}

pub(super) fn family_prefers_monospace(family: &str) -> bool {
    family_fonts(family)
        .into_iter()
        .next()
        .is_some_and(|font| unsafe {
            font.symbolic_traits()
                .contains(CTFontSymbolicTraits::TraitMonoSpace)
        })
}

enum FamilyRankPolicy {
    Preserve,
    ByAvailableFamilies {
        families: Vec<String>,
        preferred: Option<String>,
    },
}

fn matching_fonts(
    query: &CandidateQueryKey,
    coverage: &CoverageFilter,
) -> (Vec<CFRetained<CTFont>>, FamilyRankPolicy) {
    let filter_fonts = |fonts: Vec<CFRetained<CTFont>>| -> Vec<CFRetained<CTFont>> {
        fonts
            .into_iter()
            .filter(|font| coverage.accepts(font))
            .filter(|font| font_supports_query_languages(font, query))
            .collect()
    };
    match &query.scope {
        CandidateScopeKey::Family(family) => (
            filter_fonts(family_fonts(family.as_str())),
            FamilyRankPolicy::Preserve,
        ),
        CandidateScopeKey::All => (
            filter_fonts(all_fonts()),
            FamilyRankPolicy::ByAvailableFamilies {
                families: available_family_names(),
                preferred: preferred_family_for_query(query),
            },
        ),
        CandidateScopeKey::NativeFallback { base_family } => {
            let families = available_family_names();
            // GNU `macfont_list` (`src/macfont.m:2347-2385`) only promotes
            // `mac_font_create_preferred_family_for_attributes` when that
            // family exists in `CTFontManagerCopyAvailableFontFamilyNames()`.
            // Hidden system cascade families (e.g., `Noto Sans Myanmar` for
            // Burmese) are absent from `available_family_names()`, so GNU
            // selects the first matching available family (`Myanmar MN`).
            let preferred_available = preferred_family_for_query(query)
                .filter(|pref| families.iter().any(|available| available == pref));
            if let Some(pref) = preferred_available {
                let mut matched = filter_fonts(family_fonts(pref.as_str()));
                if !matched.is_empty() {
                    let extra = filter_fonts(base_fallback_fonts(base_family.as_str(), query))
                        .into_iter()
                        .filter(|font| font_family_name(font).as_deref() != Some(pref.as_str()));
                    matched.extend(extra);
                    return (matched, FamilyRankPolicy::Preserve);
                }
            }
            let available_matches = filter_fonts(all_fonts());
            if !available_matches.is_empty() {
                return (
                    available_matches,
                    FamilyRankPolicy::ByAvailableFamilies {
                        families,
                        preferred: None,
                    },
                );
            }
            (
                filter_fonts(base_fallback_fonts(base_family.as_str(), query)),
                FamilyRankPolicy::Preserve,
            )
        }
    }
}

pub(super) fn candidates(query: &CandidateQueryKey) -> Vec<Candidate> {
    #[cfg(test)]
    CANDIDATE_ENUMERATIONS.with(|count| count.set(count.get() + 1));
    let Some(coverage) = CoverageFilter::new(query) else {
        return Vec::new();
    };
    let (fonts, rank_policy) = matching_fonts(query, &coverage);
    let mut results: Vec<Candidate> = fonts.into_iter().filter_map(candidate_from_font).collect();
    if let FamilyRankPolicy::ByAvailableFamilies {
        families,
        preferred,
    } = rank_policy
        && results.len() > 1
    {
        order_candidates_by_family_rank(
            &mut results,
            |candidate| candidate.family.as_str(),
            &families,
            preferred.as_deref(),
        );
    }
    results
}

/// Like [`candidates`], but also snapshots each listed `CTFont`'s own
/// `CFCharacterSet` bitmap before releasing the CoreText handle.
///
/// Used when caching base named-family candidates so that every listed face —
/// including variable-font named instances whose PostScript names are not
/// returned by `CTFontManagerCreateFontDescriptorsFromURL(url)` — keeps the
/// exact character-set coverage CoreText attached to the listed `CTFont`.
pub(super) fn candidates_with_coverage(
    query: &CandidateQueryKey,
) -> Vec<(Candidate, Option<CoreTextCoverageBitmap>)> {
    #[cfg(test)]
    CANDIDATE_ENUMERATIONS.with(|count| count.set(count.get() + 1));
    let Some(coverage) = CoverageFilter::new(query) else {
        return Vec::new();
    };
    let (fonts, rank_policy) = matching_fonts(query, &coverage);
    let mut results: Vec<(Candidate, Option<CoreTextCoverageBitmap>)> = fonts
        .into_iter()
        .filter_map(|font| {
            let bitmap = font_character_set_bitmap(&font);
            let candidate = candidate_from_font(font)?;
            Some((candidate, bitmap))
        })
        .collect();
    if let FamilyRankPolicy::ByAvailableFamilies {
        families,
        preferred,
    } = rank_policy
        && results.len() > 1
    {
        order_candidates_by_family_rank(
            &mut results,
            |(candidate, _)| candidate.family.as_str(),
            &families,
            preferred.as_deref(),
        );
    }
    results
}

fn font_character_set_bitmap(font: &CTFont) -> Option<CoreTextCoverageBitmap> {
    // SAFETY: `font` is a live retained CTFont; `character_set()` returns a
    // retained immutable CFCharacterSet.
    let charset = unsafe { font.character_set() };
    // SAFETY: `None` selects CoreFoundation's default allocator; `charset` is live.
    let data = unsafe { CFCharacterSet::new_bitmap_representation(None, Some(&charset)) }?;
    Some(CoreTextCoverageBitmap::from_cf_bitmap(&data.to_vec()))
}

/// Snapshot the `CFCharacterSet` bitmap of one already-opened CoreText font
/// (GNU `macfont_has_char`, `src/macfont.m:2849-2875`) without retaining any
/// CoreFoundation object across calls.
///
/// Opens via [`open_exact_coretext_font`] first so that when
/// `identity.file_path` is present, CoreText resolves the descriptor from that
/// exact file URL. If `CTFontManagerCreateFontDescriptorsFromURL` does not list
/// a variable-font named instance's PostScript name, falls back to
/// `CTFont::with_name(postscript_name)` verified against BOTH exact PostScript
/// name AND matching file URL (when `identity.file_path` is present).
/// Variation coordinates do not affect `CFCharacterSet` coverage and are
/// omitted by the caller.
pub(super) fn font_coverage_bitmap(
    identity: &ResolvedFontIdentity,
) -> Option<CoreTextCoverageBitmap> {
    if let Ok(font) = open_exact_coretext_font(identity, 0.0) {
        return font_character_set_bitmap(&font);
    }
    let ps = identity.postscript_name.as_deref()?;
    let name = CFString::from_str(ps);
    // SAFETY: null selects the identity CTM. CoreText silently substitutes a
    // fallback font when `ps` does not exist, so verify exact PostScript name
    // and (when present) matching file URL before accepting the handle.
    let font = unsafe { CTFont::with_name(&name, 0.0, ptr::null()) };
    if font_postscript_name(&font).as_deref() != Some(ps) {
        return None;
    }
    if let Some(expected_path) = identity.file_path.as_deref() {
        let descriptor = unsafe { font.font_descriptor() };
        if descriptor_path(&descriptor).as_deref() != Some(Path::new(expected_path)) {
            return None;
        }
    }
    font_character_set_bitmap(&font)
}

pub(super) fn design_metrics(
    postscript_name: &str,
    coords: &[FontVariationCoord],
) -> Option<PlatformFontDesignMetrics> {
    let name = CFString::from_str(postscript_name);
    // SAFETY: null is the documented identity matrix and Create ownership is
    // represented by `CFRetained`.
    let base = unsafe { CTFont::with_name(&name, 0.0, ptr::null()) };
    let font = font_with_variations(base, coords)?;
    font_design_metrics(&font)
}

/// The size CoreText opens for a requested size of zero or less.
///
/// GNU `macfont_open` hands the request to `CTFontCreateWithName` unchanged
/// and adopts the opened font's `pointSize`, truncated to `int`, as the font's
/// pixel size (`src/macfont.m:2682-2690`). CoreText documents that a size of
/// 0.0 selects its default size; the attested oracle also shows negative
/// requests opening at that default. Ask CoreText rather than assume it.
pub(super) fn driver_chosen_point_size(
    identity: &ResolvedFontIdentity,
    requested: NonPositivePixelSize,
) -> Option<NonZeroU32> {
    let font = open_exact_coretext_font(identity, requested.get() as f32).ok()?;
    // SAFETY: `font` is a live retained CTFont.
    let point_size = unsafe { font.size() };
    NonZeroU32::new(point_size as u32)
}

/// Copy one selected native face into a standalone SFNT owned by safe Rust.
///
/// CoreText returns unboxed table tags in a CFArray, so the two raw calls stay
/// in this audited leaf. The shared materializer owns table normalization,
/// checksums, and SFNT serialization. No CoreText/CF handle crosses threads.
pub(super) fn standalone_font_bytes(
    postscript_name: &str,
    coords: &[FontVariationCoord],
) -> Option<Vec<u8>> {
    let name = CFString::from_str(postscript_name);
    // SAFETY: null is CoreText's documented identity matrix.
    let base = unsafe { CTFont::with_name(&name, 0.0, ptr::null()) };
    let font = font_with_variations(base, coords)?;
    let options = CTFontTableOptions::NoOptions;
    // SAFETY: the retained CTFont is live. CoreText returns an array of
    // unboxed uintptr_t table tags, as documented by CTFontCopyAvailableTables.
    let tags = unsafe { font.available_tables(options) }?;
    let mut tables = Vec::with_capacity(tags.len());
    for index in 0..tags.len() {
        // SAFETY: index is bounded by `tags.len()` and the retained immutable
        // array remains alive. Its values are unboxed CTFontTableTag integers.
        let raw = unsafe { tags.value_at_index(index as isize) } as usize;
        let tag = u32::try_from(raw).ok()?;
        // SAFETY: `tag` came from this font's available-table list and the
        // returned CFData is copied immediately into an owned Vec.
        if let Some(data) = unsafe { font.table(tag, options) } {
            tables.push((tag, data.to_vec()));
        }
    }
    neomacs_font_materializer::FontFileCache::standalone_sfnt_from_tables(tables)
}

fn available_collection() -> CFRetained<CTFontCollection> {
    // SAFETY: no options dictionary is supplied, so there are no untyped
    // generic values for CoreText to interpret.
    unsafe { CTFontCollection::from_available_fonts(None) }
}

fn all_fonts() -> Vec<CFRetained<CTFont>> {
    let collection = available_collection();
    // SAFETY: CoreText documents this result as CTFontDescriptor values.
    let descriptors = unsafe { collection.matching_font_descriptors() }
        .map(|values| unsafe { CFRetained::cast_unchecked::<CFArray<CTFontDescriptor>>(values) });
    descriptors.map_or_else(Vec::new, fonts_from_descriptors)
}

fn family_fonts(family: &str) -> Vec<CFRetained<CTFont>> {
    #[cfg(test)]
    FAMILY_FONT_ENUMERATIONS.with(|count| count.set(count.get() + 1));
    let collection = available_collection();
    let requested_family = family;
    let family = CFString::from_str(requested_family);
    // SAFETY: no options dictionary is supplied and CoreText documents this
    // result as CTFontDescriptor values.
    let descriptors = unsafe { collection.matching_font_descriptors_for_family(&family, None) }
        .map(|values| unsafe { CFRetained::cast_unchecked::<CFArray<CTFontDescriptor>>(values) });
    let mut fonts = descriptors.map_or_else(Vec::new, fonts_from_descriptors);
    if fonts.is_empty() {
        // Apple's generic UI fonts can have hidden family names (for example
        // the result of `UserFixedPitch`) which are valid CTFont names but do
        // not appear in the public collection's family lookup. `with_name`
        // returns a best match even for a missing name, so accept it only when
        // the resulting family proves that the request was exact.
        let font = unsafe { CTFont::with_name(&family, 0.0, ptr::null()) };
        let resolved_family = font_family_name(&font);
        let is_available_family = available_family_names()
            .iter()
            .any(|available| available.eq_ignore_ascii_case(requested_family));
        if fallback_family_matches(
            requested_family,
            is_available_family,
            resolved_family.as_deref(),
        ) {
            fonts.push(font);
        }
    }
    fonts
}

fn cascade_fonts(family: &str, languages: &[String]) -> Vec<CFRetained<CTFont>> {
    let name = CFString::from_str(family);
    // SAFETY: null is the documented identity matrix.
    let base = unsafe { CTFont::with_name(&name, 0.0, ptr::null()) };
    let languages: Vec<CFRetained<CFString>> = languages
        .iter()
        .map(|language| CFString::from_str(language))
        .collect();
    let languages = CFArray::from_retained_objects(&languages);
    // SAFETY: the typed array proves every language is a CFString. CoreText
    // documents the returned array as CTFontDescriptor values.
    let descriptors =
        unsafe { base.default_cascade_list_for_languages(Some(languages.as_opaque())) }.map(
            |values| unsafe { CFRetained::cast_unchecked::<CFArray<CTFontDescriptor>>(values) },
        );
    descriptors.map_or_else(Vec::new, fonts_from_descriptors)
}

/// Maximum number of scalar codepoints expanded from `charset_ranges` into
/// CoreText's preferred-family probe string (`MAC_FONT_CHARACTER_SET_STRING_ATTRIBUTE`
/// in GNU `src/macfont.m:2062-2096`). Representative-char sets (`arabic`,
/// `hebrew`, `thai`, `devanagari`, `tibetan`, etc.) have 1-6 scalars; huge
/// block ranges fall back to `query.required` characters instead.
const MAX_PREFERRED_CHARSET_SCALARS: usize = 64;

pub(super) fn preferred_charset_string(query: &CandidateQueryKey) -> Option<String> {
    if !query.charset_ranges.is_empty() {
        let mut total = 0usize;
        for &(first, second) in &query.charset_ranges {
            let (from, to) = (first.min(second), first.max(second));
            total = total.saturating_add((to - from) as usize + 1);
            if total > MAX_PREFERRED_CHARSET_SCALARS {
                break;
            }
        }
        if total <= MAX_PREFERRED_CHARSET_SCALARS {
            let mut text = String::with_capacity(total * 3);
            for &(first, second) in &query.charset_ranges {
                let (from, to) = (first.min(second), first.max(second));
                for cp in from..=to {
                    if let Some(ch) = char::from_u32(cp) {
                        text.push(ch);
                    }
                }
            }
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    let required: String = query.required.chars().collect();
    (!required.is_empty()).then_some(required)
}

/// Mirror GNU `mac_font_create_preferred_family_for_attributes`
/// (`src/macfont.m:3617-3700`): lay out `charset_string` via CoreText's
/// default system cascade (no `kCTFontAttributeName`, optional
/// `kCTLanguageAttributeName`) and return the resolved family name when every
/// glyph run resolves to the same font (by PostScript name).
pub(super) fn preferred_family_for_charset(
    charset_string: &str,
    languages: &[String],
) -> Option<String> {
    if charset_string.is_empty() {
        return None;
    }
    let text = CFString::from_str(charset_string);
    let attrs: CFRetained<CFDictionary<CFString, CFString>> =
        if let Some(first_lang) = languages.first() {
            let lang = CFString::from_str(first_lang);
            // SAFETY: `kCTLanguageAttributeName` is a CoreText static CFString key.
            let key: &CFString = unsafe { kCTLanguageAttributeName };
            CFDictionary::from_slices(&[key], &[lang.as_ref()])
        } else {
            CFDictionary::from_slices(&[], &[])
        };
    // SAFETY: `None` selects CoreFoundation's default allocator; `text` and `attrs` are live.
    let attr_str = unsafe { CFAttributedString::new(None, Some(&text), Some(attrs.as_opaque())) }?;
    // SAFETY: `attr_str` is a live retained CFAttributedString.
    let line = unsafe { CTLine::with_attributed_string(&attr_str) };
    // SAFETY: `CTLineGetGlyphRuns` returns a CFArray of CTRun objects.
    let runs = unsafe { CFRetained::cast_unchecked::<CFArray<CTRun>>(line.glyph_runs()) };
    if runs.is_empty() {
        return None;
    }
    let mut first_font: Option<CFRetained<CTFont>> = None;
    let mut first_ps: Option<String> = None;
    for index in 0..runs.len() {
        let run = runs.get(index)?;
        // SAFETY: `CTRunGetAttributes` returns a CFDictionary keyed by CFString.
        let run_attrs = unsafe {
            CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(run.attributes())
        };
        // SAFETY: `kCTFontAttributeName` is a CoreText static CFString key.
        let font_val = run_attrs.get(unsafe { kCTFontAttributeName })?;
        let font = font_val.downcast::<CTFont>().ok()?;
        let ps = font_postscript_name(&font)?;
        match &first_ps {
            None => {
                first_ps = Some(ps);
                first_font = Some(font);
            }
            Some(expected) if expected == &ps => {}
            Some(_) => return None,
        }
    }
    first_font.and_then(|font| font_family_name(&font))
}

fn preferred_family_for_query(query: &CandidateQueryKey) -> Option<String> {
    let charset_string = preferred_charset_string(query)?;
    preferred_family_for_charset(&charset_string, &query.languages)
}

/// Mirror GNU `macfont_list` family ordering (`src/macfont.m:2347-2385`):
/// move `preferred_family` (when present) to the front, followed by remaining
/// families in `CTFontManagerCopyAvailableFontFamilyNames()` order, while
/// preserving within-family face order via stable sort.
pub(super) fn order_candidates_by_family_rank<T>(
    items: &mut [T],
    family_of: impl Fn(&T) -> &str,
    available_families: &[String],
    preferred_family: Option<&str>,
) {
    let rank_map: HashMap<&str, usize> = available_families
        .iter()
        .enumerate()
        .map(|(index, family)| (family.as_str(), index))
        .collect();
    items.sort_by_key(|item| {
        let family = family_of(item);
        let is_not_preferred = preferred_family.is_none_or(|preferred| family != preferred);
        let rank = rank_map.get(family).copied().unwrap_or(usize::MAX);
        (is_not_preferred, rank)
    });
}

fn base_fallback_fonts(family: &str, query: &CandidateQueryKey) -> Vec<CFRetained<CTFont>> {
    let name = CFString::from_str(family);
    // SAFETY: null is the documented identity matrix.
    let base = unsafe { CTFont::with_name(&name, 0.0, ptr::null()) };
    let required: String = query.required.chars().collect();
    if required.is_empty() {
        cascade_fonts(family, &query.languages)
    } else {
        let required = CFString::from_str(&required);
        let range = CFRange {
            location: 0,
            length: required.length(),
        };
        let language = query
            .languages
            .first()
            .map(|language| CFString::from_str(language));
        // SAFETY: the range covers the complete live CFString, and the optional
        // language is a retained UTS #35 identifier for the duration of the call.
        vec![unsafe { base.for_string_with_language(&required, range, language.as_deref()) }]
    }
}

fn font_supports_query_languages(font: &CTFont, query: &CandidateQueryKey) -> bool {
    if query.languages.is_empty() {
        return true;
    }
    // SAFETY: CoreText documents this as an array of retained CFString values.
    let languages =
        unsafe { CFRetained::cast_unchecked::<CFArray<CFString>>(font.supported_languages()) };
    let supported: Vec<String> = (0..languages.len())
        .filter_map(|index| languages.get(index))
        .map(|language| language.to_string())
        .collect();
    query.languages_are_satisfied_by(|requested| {
        supported
            .iter()
            .any(|available| language_tags_are_compatible(requested, available))
    })
}

fn language_tags_are_compatible(first: &str, second: &str) -> bool {
    first
        .split('-')
        .next()
        .zip(second.split('-').next())
        .is_some_and(|(first, second)| first.eq_ignore_ascii_case(second))
}

fn fonts_from_descriptors(
    descriptors: CFRetained<CFArray<CTFontDescriptor>>,
) -> Vec<CFRetained<CTFont>> {
    (0..descriptors.len())
        .filter_map(|index| descriptors.get(index))
        .map(|descriptor| unsafe {
            // SAFETY: descriptor is retained and null selects the identity
            // transform; the wrapper owns the Create result.
            CTFont::with_font_descriptor(&descriptor, 0.0, ptr::null())
        })
        .collect()
}

enum CoverageFilter {
    Any,
    Required {
        all_of: Option<CFRetained<CFCharacterSet>>,
        any_of: Option<Vec<u32>>,
    },
}

impl CoverageFilter {
    fn new(query: &CandidateQueryKey) -> Option<Self> {
        let needs_all = !matches!(&query.required, CandidateRequiredKey::Any)
            || !query.charset_ranges.is_empty();
        if !needs_all && query.any_of_chars.is_none() {
            return Some(Self::Any);
        }
        let all_of = if needs_all {
            // SAFETY: `None` requests CoreFoundation's default allocator.
            let required = unsafe { CFMutableCharacterSet::new(None) }?;
            for &(first, second) in &query.charset_ranges {
                add_scalar_range(&required, first, second)?;
            }
            for ch in query.required.chars() {
                add_scalar_range(&required, u32::from(ch), u32::from(ch))?;
            }
            // SAFETY: copying a valid retained mutable set produces an immutable
            // set with independent Create ownership.
            Some(unsafe { CFCharacterSet::new_copy(None, Some(&required)) }?)
        } else {
            None
        };
        Some(Self::Required {
            all_of,
            any_of: query.any_of_chars.clone(),
        })
    }

    fn accepts(&self, font: &CTFont) -> bool {
        let Self::Required { all_of, any_of } = self else {
            return true;
        };
        // SAFETY: `font` is a live retained CoreText object. The generated
        // Copy wrapper returns an independently retained character set.
        let available = unsafe { font.character_set() };
        if let Some(required) = all_of.as_deref() {
            // SAFETY: `Some` proves the argument is non-null and of the exact type.
            if !unsafe { available.is_superset_of_set(Some(required)) } {
                return false;
            }
        }
        if let Some(any_of) = any_of.as_deref() {
            if !any_of.iter().any(|&cp| {
                char::from_u32(cp).is_some_and(|_| available.is_long_character_member(cp))
            }) {
                return false;
            }
        }
        true
    }
}

fn add_scalar_range(set: &CFMutableCharacterSet, first: u32, second: u32) -> Option<()> {
    let from = first.min(second);
    let to = first.max(second);
    if to > 0x10ffff {
        return None;
    }
    for (segment_start, segment_end) in [(from, to.min(0xd7ff)), (from.max(0xe000), to)] {
        if segment_start > segment_end {
            continue;
        }
        let range = CFRange {
            location: segment_start as isize,
            length: (segment_end - segment_start + 1) as isize,
        };
        // SAFETY: set is non-null and retained; the normalized inclusive range
        // is within Unicode scalar bounds and converted to location + length.
        unsafe { CFMutableCharacterSet::add_characters_in_range(Some(set), range) };
    }
    Some(())
}

fn candidate_from_font(font: CFRetained<CTFont>) -> Option<Candidate> {
    let descriptor = unsafe { font.font_descriptor() };
    let path = descriptor_path(&descriptor);
    // A face without either name cannot be matched by the resolver; GNU
    // treats a NULL CoreText name as absent (`src/macfont.m:2783`, `:3759`),
    // so skip the candidate instead of panicking or inventing an identity.
    let postscript_name = font_postscript_name(&font)?;
    let family = font_family_name(&font)?;
    let symbolic = unsafe { font.symbolic_traits() };
    let traits = typed_number_dictionary(unsafe { font.traits() });
    let weight = traits
        .get(unsafe { kCTFontWeightTrait })
        .and_then(|value| value.as_f64())
        .map(core_text_weight_to_css)
        .unwrap_or(400);
    let width = traits
        .get(unsafe { kCTFontWidthTrait })
        .and_then(|value| value.as_f64())
        .map(core_text_width)
        .unwrap_or(FontWidth::Normal);
    Some(Candidate {
        path,
        postscript_name,
        family,
        weight,
        slant: if symbolic.contains(CTFontSymbolicTraits::TraitItalic) {
            FontSlant::Italic
        } else {
            FontSlant::Normal
        },
        width,
        spacing: if symbolic.contains(CTFontSymbolicTraits::TraitMonoSpace) {
            100
        } else {
            0
        },
        variation_coords: realized_variations(&font),
        bold_trait: symbolic.contains(CTFontSymbolicTraits::TraitBold),
    })
}

fn descriptor_path(descriptor: &CTFontDescriptor) -> Option<PathBuf> {
    let value = unsafe { descriptor.attribute(kCTFontURLAttribute) }?;
    let url = value.downcast::<CFURL>().ok()?;
    let path = url.file_system_path(CFURLPathStyle::CFURLPOSIXPathStyle)?;
    Some(PathBuf::from(path.to_string()))
}

fn typed_number_dictionary(
    values: CFRetained<CFDictionary>,
) -> CFRetained<CFDictionary<CFString, CFNumber>> {
    // SAFETY: CoreText's font-traits contract defines CFString keys and
    // CFNumber values. This helper is the only place that assertion is made.
    unsafe { CFRetained::cast_unchecked(values) }
}

fn realized_variations(font: &CTFont) -> Vec<FontVariationCoord> {
    // SAFETY: CoreText defines the variation dictionary as CFNumber axis keys
    // and CFNumber values. A missing dictionary means the default instance.
    let Some(values) = (unsafe { font.variation() }) else {
        return Vec::new();
    };
    let values: CFRetained<CFDictionary<CFNumber, CFNumber>> =
        unsafe { CFRetained::cast_unchecked(values) };
    let (tags, values) = values.to_vecs();
    let mut coords: Vec<_> = tags
        .into_iter()
        .zip(values)
        .filter_map(|(tag, value)| {
            FontVariationCoord::try_new(u32::try_from(tag.as_i64()?).ok()?, value.as_f32()?)
        })
        .collect();
    coords.sort_unstable_by_key(|coord| (coord.tag(), coord.value_bits()));
    coords
}

fn font_with_variations(
    base: CFRetained<CTFont>,
    coords: &[FontVariationCoord],
) -> Option<CFRetained<CTFont>> {
    if coords.is_empty() {
        return Some(base);
    }
    let mut descriptor = unsafe { base.font_descriptor() };
    for coord in coords {
        let axis = CFNumber::new_i64(i64::from(coord.tag()));
        // SAFETY: the axis identifier is a retained CFNumber and the finite
        // value was validated by `FontVariationCoord::try_new`.
        descriptor = unsafe { descriptor.copy_with_variation(&axis, f64::from(coord.value())) };
    }
    Some(unsafe { CTFont::with_font_descriptor(&descriptor, 0.0, ptr::null()) })
}

fn font_design_metrics(font: &CTFont) -> Option<PlatformFontDesignMetrics> {
    let units_per_em = unsafe { font.units_per_em() };
    let point_size = unsafe { font.size() };
    if units_per_em == 0 || point_size <= 0.0 {
        return None;
    }
    let to_design = |value: f64| (value * f64::from(units_per_em) / point_size).round() as i32;
    let mut chars: Vec<u16> = (32_u16..=126).collect();
    let mut glyphs = vec![0_u16; chars.len()];
    let chars_ptr = NonNull::new(chars.as_mut_ptr())?;
    let glyphs_ptr = NonNull::new(glyphs.as_mut_ptr())?;
    // SAFETY: both buffers contain `len` writable/readable elements and remain
    // alive for the duration of the CoreText calls.
    unsafe {
        font.glyphs_for_characters(chars_ptr, glyphs_ptr, chars.len() as isize);
    }
    let mut advances = vec![CGSize::default(); glyphs.len()];
    unsafe {
        font.advances_for_glyphs(
            CTFontOrientation::Horizontal,
            glyphs_ptr,
            advances.as_mut_ptr(),
            glyphs.len() as isize,
        );
    }
    let advances: Vec<i32> = advances
        .into_iter()
        .map(|advance| to_design(advance.width))
        .filter(|advance| *advance > 0)
        .collect();
    let max_advance = advances.iter().copied().max().unwrap_or(0);
    let average_advance = if advances.is_empty() {
        0
    } else {
        advances.iter().sum::<i32>() / advances.len() as i32
    };
    Some(PlatformFontDesignMetrics {
        units_per_em,
        ascent: to_design(unsafe { font.ascent() }),
        descent: to_design(unsafe { font.descent() }),
        line_gap: to_design(unsafe { font.leading() }),
        max_advance,
        space_advance: advances.first().copied().unwrap_or(0),
        average_advance,
    })
}

fn core_text_weight_to_css(weight: f64) -> u16 {
    const MAPPING: [f64; 9] = [-0.7, -0.5, -0.23, 0.0, 0.2, 0.3, 0.4, 0.6, 0.8];
    let upper = MAPPING.partition_point(|candidate| *candidate < weight);
    let index = if upper == 0 {
        0.0
    } else if upper >= MAPPING.len() {
        MAPPING.len() as f64
    } else {
        let lower = upper - 1;
        lower as f64 + (weight - MAPPING[lower]) / (MAPPING[upper] - MAPPING[lower])
    };
    ((index + 1.0) * 100.0).round().clamp(100.0, 900.0) as u16
}

const CORETEXT_FACE_CACHE_CAP: usize = 32;
// GNU `src/macfont.m:1162-1163, :1204-1205`:
// `WIDTH_FRAC_SCALE = 2 * ((1 << (4 - 1)) - 1) = 14`,
// `LCD_FONT_SMOOTHING_{LEFT,RIGHT}_MARGIN = 0.396`.
const MACFONT_WIDTH_FRAC_SCALE: f64 = 14.0;
const MACFONT_LCD_SMOOTHING_LEFT_MARGIN: f64 = 0.396;
const MACFONT_LCD_SMOOTHING_RIGHT_MARGIN: f64 = 0.396;

#[cfg(test)]
thread_local! {
    static EXACT_CORETEXT_FACE_OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static CANDIDATE_ENUMERATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static FAMILY_FONT_ENUMERATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn exact_coretext_face_opens() -> usize {
    EXACT_CORETEXT_FACE_OPENS.get()
}

#[cfg(test)]
pub(crate) fn candidate_enumerations_for_test() -> usize {
    CANDIDATE_ENUMERATIONS.get()
}

#[cfg(test)]
pub(crate) fn family_font_enumerations_for_test() -> usize {
    FAMILY_FONT_ENUMERATIONS.get()
}

#[cfg(test)]
pub(crate) fn reset_font_enumerations_for_test() {
    CANDIDATE_ENUMERATIONS.with(|count| count.set(0));
    FAMILY_FONT_ENUMERATIONS.with(|count| count.set(0));
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CoreTextFaceCacheKey {
    file_path: Option<FontFilePath>,
    file_face_index: u32,
    postscript_name: Option<String>,
    variation_coords: Vec<FontVariationCoord>,
    font_size_bits: u32,
}

impl CoreTextFaceCacheKey {
    fn from_request(identity: &ResolvedFontIdentity, font_size: f32) -> Self {
        Self {
            file_path: identity.file_path.clone(),
            file_face_index: identity.file_face_index(),
            postscript_name: identity.postscript_name.clone(),
            variation_coords: identity.variation_coords.as_slice().to_vec(),
            font_size_bits: font_size.to_bits(),
        }
    }

    fn matches_request(&self, identity: &ResolvedFontIdentity, font_size: f32) -> bool {
        self.font_size_bits == font_size.to_bits()
            && self.file_face_index == identity.file_face_index()
            && self.file_path == identity.file_path
            && self.postscript_name == identity.postscript_name
            && self.variation_coords.as_slice() == identity.variation_coords.as_slice()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CoreTextSpacing {
    Proportional,
    Mono { space_width: i32 },
}

struct SizedCoreTextFace {
    key: CoreTextFaceCacheKey,
    font: CFRetained<CTFont>,
    spacing: CoreTextSpacing,
}

/// Exact sized CoreText faces owned by one layout `FontMetricsService`.
///
/// Retains `CTFont` objects across glyph-metric batches until cache
/// invalidation or LRU eviction; no Apple handle leaves this module.
#[derive(Default)]
pub(crate) struct CoreTextFaceCache {
    faces: VecDeque<SizedCoreTextFace>,
}

impl CoreTextFaceCache {
    pub(crate) fn clear(&mut self) {
        self.faces.clear();
    }

    pub(crate) fn len(&self) -> usize {
        self.faces.len()
    }

    /// Unshaped glyph codes and ink extents from one exact sized CoreText font
    /// at an identity CTM (`src/macfont.m:macfont_encode_char` and
    /// `macfont_glyph_extents`). Missing coverage returns `None`; present
    /// zero-advance glyphs return `Some(...)`.
    pub(crate) fn glyph_text_metrics(
        &mut self,
        identity: &ResolvedFontIdentity,
        font_size: f32,
        characters: &[u32],
    ) -> Result<Vec<Option<neomacs_font_materializer::GlyphTextMetrics>>, String> {
        if !font_size.is_finite() || font_size <= 0.0 {
            return Err("opened font pixel size must be finite and positive".to_owned());
        }
        if identity.backend != FontBackendKind::CoreText {
            return Err(format!(
                "CoreText glyph probe does not support backend {:?}",
                identity.backend
            ));
        }
        let face = self.sized_face(identity, font_size)?;
        Ok(measure_coretext_glyphs(
            &face.font,
            face.spacing,
            characters,
        ))
    }

    /// Single-character rounded advance without allocating a batch `Vec` or
    /// computing ink bounding rects (`src/macfont.m:macfont_glyph_extents`).
    pub(crate) fn glyph_advance_for_char(
        &mut self,
        identity: &ResolvedFontIdentity,
        font_size: f32,
        ch: char,
    ) -> Result<Option<f32>, String> {
        if !font_size.is_finite() || font_size <= 0.0 {
            return Err("opened font pixel size must be finite and positive".to_owned());
        }
        if identity.backend != FontBackendKind::CoreText {
            return Err(format!(
                "CoreText glyph probe does not support backend {:?}",
                identity.backend
            ));
        }
        let face = self.sized_face(identity, font_size)?;
        Ok(measure_single_coretext_advance(
            &face.font,
            face.spacing,
            ch,
        ))
    }

    fn sized_face(
        &mut self,
        identity: &ResolvedFontIdentity,
        font_size: f32,
    ) -> Result<&SizedCoreTextFace, String> {
        if self
            .faces
            .front()
            .is_some_and(|face| face.key.matches_request(identity, font_size))
        {
            return Ok(&self.faces[0]);
        }
        if let Some(offset) = self
            .faces
            .iter()
            .skip(1)
            .position(|face| face.key.matches_request(identity, font_size))
        {
            let face = self
                .faces
                .remove(offset + 1)
                .expect("matched face is present");
            self.faces.push_front(face);
        } else {
            let key = CoreTextFaceCacheKey::from_request(identity, font_size);
            let font = open_exact_coretext_font(identity, font_size)?;
            let spacing = coretext_font_spacing(&font, font_size);
            if self.faces.len() == CORETEXT_FACE_CACHE_CAP {
                self.faces.pop_back();
            }
            self.faces
                .push_front(SizedCoreTextFace { key, font, spacing });
        }
        Ok(&self.faces[0])
    }
}

fn descriptor_postscript_name(descriptor: &CTFontDescriptor) -> Option<String> {
    let value = unsafe { descriptor.attribute(kCTFontNameAttribute) }?;
    let name = value.downcast::<CFString>().ok()?;
    Some(name.to_string())
}

fn supported_variation_axis_tags(font: &CTFont) -> Vec<u32> {
    // SAFETY: CoreText documents `CTFontCopyVariationAxes` as an array of
    // CFDictionary records keyed by `kCTFontVariationAxisIdentifierKey`.
    let Some(axes) = (unsafe { font.variation_axes() }) else {
        return Vec::new();
    };
    let axes = unsafe { CFRetained::cast_unchecked::<CFArray<CFDictionary>>(axes) };
    (0..axes.len())
        .filter_map(|index| axes.get(index))
        .filter_map(|axis| {
            let key: &objc2_core_foundation::CFType = unsafe { kCTFontVariationAxisIdentifierKey };
            let raw = unsafe { axis.value(ptr::from_ref(key).cast()) };
            let raw = NonNull::new(raw.cast_mut())?;
            let value = unsafe { CFRetained::retain(raw.cast::<objc2_core_foundation::CFType>()) };
            let number = value.downcast::<CFNumber>().ok()?;
            u32::try_from(number.as_i64()?).ok()
        })
        .collect()
}

fn is_font_collection_file(path: &str) -> bool {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 4];
    file.read_exact(&mut header).is_ok() && &header == b"ttcf"
}

fn open_exact_coretext_font(
    identity: &ResolvedFontIdentity,
    font_size: f32,
) -> Result<CFRetained<CTFont>, String> {
    let size = f64::from(font_size);
    let base = if let Some(path) = identity.file_path.as_deref() {
        let url = CFURL::from_file_path(Path::new(path))
            .ok_or_else(|| format!("selected font path cannot become a file URL: {path}"))?;
        // SAFETY: `url` is a live retained CFURL; CoreText returns an array of
        // CTFontDescriptor objects or NULL when the file is missing/invalid.
        let descriptors = unsafe { CTFontManagerCreateFontDescriptorsFromURL(&url) }
            .ok_or_else(|| format!("CoreText could not open font file: {path}"))?;
        let descriptors =
            unsafe { CFRetained::cast_unchecked::<CFArray<CTFontDescriptor>>(descriptors) };
        let count = descriptors.len();
        if count == 0 {
            return Err(format!("CoreText found no font faces in file: {path}"));
        }
        let chosen = if let Some(wanted) = identity.postscript_name.as_deref() {
            (0..count)
                .filter_map(|index| descriptors.get(index))
                .find(|descriptor| {
                    descriptor_postscript_name(descriptor).as_deref() == Some(wanted)
                })
                .ok_or_else(|| {
                    format!(
                        "CoreText found no face with PostScript name {wanted:?} in file {path} ({count} faces)"
                    )
                })?
        } else if is_font_collection_file(path) {
            return Err(format!(
                "CoreText multi-face collection {path} ({count} faces) requires a PostScript name to identify the exact face"
            ));
        } else if identity.file_face_index() != 0 {
            return Err(format!(
                "CoreText face index {} out of range for single-face file {path}",
                identity.file_face_index()
            ));
        } else {
            descriptors
                .get(0)
                .ok_or_else(|| format!("CoreText found no font face 0 in file: {path}"))?
        };
        // SAFETY: `chosen` is a retained descriptor; null selects the identity CTM.
        unsafe { CTFont::with_font_descriptor(&chosen, size, ptr::null()) }
    } else if let Some(ps) = identity.postscript_name.as_deref() {
        let name = CFString::from_str(ps);
        // SAFETY: null selects the identity CTM. CoreText silently substitutes
        // a fallback font when `ps` does not exist, so verify the exact
        // PostScript name below before accepting the opened handle.
        let candidate = unsafe { CTFont::with_name(&name, size, ptr::null()) };
        if font_postscript_name(&candidate).as_deref() != Some(ps) {
            return Err(format!(
                "CoreText could not open exact PostScript font: {ps}"
            ));
        }
        candidate
    } else {
        return Err("selected font has no local file or PostScript name".to_owned());
    };

    let coords = identity.variation_coords.as_slice();
    let final_font = if coords.is_empty() {
        base
    } else {
        let supported = supported_variation_axis_tags(&base);
        for coord in coords {
            if !supported.contains(&coord.tag()) {
                return Err(format!(
                    "CoreText font does not support variation coordinate {coord:?}"
                ));
            }
        }
        let mut descriptor = unsafe { base.font_descriptor() };
        for coord in coords {
            let axis = CFNumber::new_i64(i64::from(coord.tag()));
            // SAFETY: `axis` is a retained CFNumber and `coord.value()` is finite.
            descriptor = unsafe { descriptor.copy_with_variation(&axis, f64::from(coord.value())) };
        }
        // SAFETY: null selects the identity CTM at the exact pixel size.
        unsafe { CTFont::with_font_descriptor(&descriptor, size, ptr::null()) }
    };

    #[cfg(test)]
    EXACT_CORETEXT_FACE_OPENS.with(|count| count.set(count.get() + 1));

    Ok(final_font)
}

fn normalize_zero(value: f32) -> f32 {
    if value == 0.0 { 0.0 } else { value }
}

/// Classify spacing and compute `space_width` mirroring GNU `macfont_open`
/// (`src/macfont.m:2725-2757`).
fn coretext_font_spacing(font: &CTFont, font_size: f32) -> CoreTextSpacing {
    let is_mono = unsafe { font.symbolic_traits() }.contains(CTFontSymbolicTraits::TraitMonoSpace);
    if !is_mono {
        return CoreTextSpacing::Proportional;
    }
    let space_unit: u16 = u16::from(b' ');
    let mut space_glyph: u16 = 0;
    // SAFETY: `space_unit` and `space_glyph` both point to 1 initialized u16.
    let mapped = unsafe {
        font.glyphs_for_characters(
            NonNull::new_unchecked(ptr::from_ref(&space_unit).cast_mut()),
            NonNull::from(&mut space_glyph),
            1,
        )
    };
    let space_width = if mapped && space_glyph != 0 {
        // SAFETY: `&space_glyph` points to 1 initialized CGGlyph; null output
        // pointer is documented for single-glyph queries.
        let advance = unsafe {
            font.advances_for_glyphs(
                CTFontOrientation::Default,
                NonNull::from(&space_glyph),
                ptr::null_mut(),
                1,
            )
        };
        advance.round() as i32
    } else {
        font_size.round() as i32
    };
    CoreTextSpacing::Mono { space_width }
}

/// Mirror GNU `macfont_monospace_width_multiplier` (`src/macfont.m:1211-1226`).
fn monospace_width_multiplier(space_width: i32, fwidth: f64) -> i32 {
    if space_width == 0 {
        return 0;
    }
    let space = f64::from(space_width);
    let multiplier = (fwidth / space).round() as i32;
    if multiplier <= 1 || (fwidth / f64::from(multiplier)).round() as i32 != space_width {
        0
    } else {
        multiplier
    }
}

fn coretext_rounded_advance_px(advance_width: f64, spacing: CoreTextSpacing) -> (f64, f64) {
    match spacing {
        CoreTextSpacing::Mono { space_width } => {
            let multiplier = monospace_width_multiplier(space_width, advance_width);
            if multiplier != 0 {
                let width_int = f64::from(space_width * multiplier);
                let width_frac = ((advance_width / f64::from(multiplier) - f64::from(space_width))
                    * MACFONT_WIDTH_FRAC_SCALE)
                    .round();
                (width_int, width_frac)
            } else {
                (advance_width.round(), 0.0)
            }
        }
        CoreTextSpacing::Proportional => {
            let width_int = advance_width.round();
            let width_frac = ((advance_width - width_int) * MACFONT_WIDTH_FRAC_SCALE).round();
            (width_int, width_frac)
        }
    }
}

/// Convert raw CoreText horizontal advance and bounding rect into GNU
/// `macfont_glyph_extents` integer pixel extents (`src/macfont.m:1265-1368`).
fn coretext_glyph_extents_from_raw(
    advance_width: f64,
    bounds: CGRect,
    spacing: CoreTextSpacing,
) -> neomacs_font_materializer::GlyphTextExtents {
    let (width_int, width_frac) = coretext_rounded_advance_px(advance_width, spacing);
    let null_rect = !bounds.origin.x.is_finite()
        || !bounds.origin.y.is_finite()
        || !bounds.size.width.is_finite()
        || !bounds.size.height.is_finite();
    if null_rect {
        return neomacs_font_materializer::GlyphTextExtents {
            advance_px: normalize_zero(width_int as f32),
            lbearing_px: 0.0,
            rbearing_px: 0.0,
            ascent_px: 0.0,
            descent_px: 0.0,
        };
    }

    let mut origin_x = bounds.origin.x;
    let origin_y = bounds.origin.y;
    let mut size_w = bounds.size.width;
    let size_h = bounds.size.height;

    // GNU `src/macfont.m:1333-1357` shifts `bounds.origin.x` before checking
    // `bounds.size.width > 0` (so proportional zero-size space still shifts
    // before `CGRectIntegral`), then adds LCD smoothing margins only when
    // `bounds.size.width > 0`, and finally calls `CGRectIntegral`.
    match spacing {
        CoreTextSpacing::Proportional => {
            origin_x += -(width_frac / (MACFONT_WIDTH_FRAC_SCALE * 2.0));
        }
        CoreTextSpacing::Mono { space_width } => {
            if width_frac != 0.0 && space_width != 0 {
                let mult = f64::from((width_int as i32) / space_width);
                origin_x += -(width_frac / (MACFONT_WIDTH_FRAC_SCALE * 2.0)) * mult;
            }
        }
    }
    if size_w > 0.0 {
        origin_x -= MACFONT_LCD_SMOOTHING_LEFT_MARGIN;
        size_w += MACFONT_LCD_SMOOTHING_LEFT_MARGIN + MACFONT_LCD_SMOOTHING_RIGHT_MARGIN;
    }

    // `CGRectIntegral`: expand outward to integer boundaries.
    let min_x = origin_x.floor();
    let min_y = origin_y.floor();
    let max_x = (origin_x + size_w).ceil();
    let max_y = (origin_y + size_h).ceil();

    neomacs_font_materializer::GlyphTextExtents {
        advance_px: normalize_zero(width_int as f32),
        lbearing_px: normalize_zero(min_x as f32),
        rbearing_px: normalize_zero(max_x as f32),
        ascent_px: normalize_zero(max_y as f32),
        descent_px: normalize_zero((-min_y) as f32),
    }
}

fn measure_single_coretext_advance(
    font: &CTFont,
    spacing: CoreTextSpacing,
    ch: char,
) -> Option<f32> {
    let mut utf16 = [0u16; 2];
    let units = ch.encode_utf16(&mut utf16);
    let mut glyphs = [0u16; 2];
    // SAFETY: `units` and `glyphs` both have at least `units.len()` valid
    // elements for the duration of the CoreText call.
    let mapped = unsafe {
        font.glyphs_for_characters(
            NonNull::new_unchecked(units.as_ptr().cast_mut()),
            NonNull::new_unchecked(glyphs.as_mut_ptr()),
            units.len() as isize,
        )
    };
    let glyph = glyphs[0];
    if !mapped || glyph == 0 {
        return None;
    }
    // SAFETY: `&glyph` points to 1 initialized CGGlyph and null output
    // pointers are documented by CoreText for single-glyph queries.
    let advance = unsafe {
        font.advances_for_glyphs(
            CTFontOrientation::Default,
            NonNull::from(&glyph),
            ptr::null_mut(),
            1,
        )
    };
    let (width_int, _) = coretext_rounded_advance_px(advance, spacing);
    Some(normalize_zero(width_int as f32))
}

fn measure_coretext_glyphs(
    font: &CTFont,
    spacing: CoreTextSpacing,
    characters: &[u32],
) -> Vec<Option<neomacs_font_materializer::GlyphTextMetrics>> {
    characters
        .iter()
        .map(|&character| {
            let ch = char::from_u32(character)?;
            let mut utf16 = [0u16; 2];
            let units = ch.encode_utf16(&mut utf16);
            let mut glyphs = [0u16; 2];
            // SAFETY: `units` and `glyphs` both have at least `units.len()` valid
            // elements for the duration of the CoreText call.
            let mapped = unsafe {
                font.glyphs_for_characters(
                    NonNull::new_unchecked(units.as_ptr().cast_mut()),
                    NonNull::new_unchecked(glyphs.as_mut_ptr()),
                    units.len() as isize,
                )
            };
            let glyph = glyphs[0];
            if !mapped || glyph == 0 {
                return None;
            }
            // SAFETY: `&glyph` points to 1 initialized CGGlyph and null output
            // pointers are documented by CoreText for single-glyph queries.
            let advance = unsafe {
                font.advances_for_glyphs(
                    CTFontOrientation::Default,
                    NonNull::from(&glyph),
                    ptr::null_mut(),
                    1,
                )
            };
            let bounds = unsafe {
                font.bounding_rects_for_glyphs(
                    CTFontOrientation::Default,
                    NonNull::from(&glyph),
                    ptr::null_mut(),
                    1,
                )
            };
            Some(neomacs_font_materializer::GlyphTextMetrics {
                code: u32::from(glyph),
                extents: coretext_glyph_extents_from_raw(advance, bounds, spacing),
            })
        })
        .collect()
}

fn core_text_width(width: f64) -> FontWidth {
    match width {
        ..=-0.75 => FontWidth::UltraCondensed,
        ..=-0.5 => FontWidth::ExtraCondensed,
        ..=-0.25 => FontWidth::Condensed,
        ..=-0.1 => FontWidth::SemiCondensed,
        ..=0.1 => FontWidth::Normal,
        ..=0.25 => FontWidth::SemiExpanded,
        ..=0.5 => FontWidth::Expanded,
        ..=0.75 => FontWidth::ExtraExpanded,
        _ => FontWidth::UltraExpanded,
    }
}
