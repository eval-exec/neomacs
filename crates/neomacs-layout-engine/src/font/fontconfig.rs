//! Fontconfig-based font discovery aligned more closely with GNU Emacs.
//!
//! GNU Emacs does not use `fc-match` as its primary font fallback pipeline for
//! character lookup.  Instead, `fontset.c` chooses an ordered font-spec list,
//! `font.c` expands family alternatives and scores style closeness, and
//! `ftfont.c` discovers candidates with `FcFontList`.
//!
//! This module mirrors that shape:
//! - generic family resolution uses Fontconfig directly
//! - candidate discovery uses Fontconfig's `FcFontList`
//! - style selection is scored in Rust instead of delegated to Fontconfig

use crate::font::policy::{
    combined_query_langs, query_charset_ranges, registry_language, representative_char_for_spec,
};
use crate::font::selection::width_distance;
#[cfg(test)]
use crate::font::selection::{CandidateSelectionScore, candidate_selection_score};
pub use crate::font::subpixel::FontconfigSubpixelOrder;
use crate::font_backend::{FontFamilyName, PlatformFontSize};
use fontconfig_sys::constants::{
    FC_RGBA, FC_RGBA_BGR, FC_RGBA_NONE, FC_RGBA_RGB, FC_RGBA_VBGR, FC_RGBA_VRGB,
};
use neomacs_display_protocol::font::FontVariationCoord;
use neomacs_font_materializer::native_catalog::{Publication, native_catalog};
use neovm_core::emacs_core::fontset::StoredFontSpec;
use neovm_core::emacs_core::intern::{intern, resolve_sym};
use neovm_core::face::{FontSlant, FontWeight, FontWidth};
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::ptr;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use {fontconfig::Pattern, fontconfig_sys};

mod candidate_cache;
#[cfg(test)]
pub(crate) mod test_config;

/// Generation-local Fontconfig query results. One owner makes catalog
/// invalidation exhaustive instead of requiring every new query cache to grow
/// another unrelated global reset hook.
///
/// The answers belong to one native catalog publication, the same rule the
/// catalog's discovered snapshots follow
/// (`neomacs_font_materializer::native_catalog`). [`current_answers`] retires
/// them when the monitor publishes, so a font service resetting its own state
/// neither needs nor is able to drop them.
#[derive(Default)]
struct FontconfigCaches {
    generation: AnswerGeneration,
    /// The publication these answers were computed under; `None` for a test
    /// fixture, whose catalog never changes.
    publication: Option<Publication>,
    candidate_queries: candidate_cache::CandidateQueries,
    /// `FcFontSort` families for one `(family, lang)` inside this generation.
    /// Retiring replaces the whole cache, so the generation is the third part
    /// of the key.
    sorted_families: HashMap<(String, String), Vec<String>>,
    aliases: GenericAliases,
    spacing: HashMap<String, Option<i32>>,
    subpixel_order: Option<FontconfigSubpixelOrder>,
    /// Rendering policy of one exact face at one physical size: the
    /// `FcFreeTypeQuery` + `FcFontMatch` answer every service would otherwise
    /// repeat. It depends on the configuration and the file, which are this
    /// publication's.
    render_policies: HashMap<RenderPolicyKey, neomacs_font_materializer::fontconfig::PolicyLookup>,
}

/// Which set of answers a query outside the lock was computed for. Retiring
/// the answers advances it, so a query that raced a publication cannot store
/// the previous catalog's answer into the next one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AnswerGeneration(u64);

impl FontconfigCaches {
    fn retire(&mut self, publication: Option<Publication>) {
        let generation = AnswerGeneration(self.generation.0.wrapping_add(1));
        *self = Self {
            generation,
            publication,
            ..Self::default()
        };
    }

    const fn generation(&self) -> AnswerGeneration {
        self.generation
    }

    /// Store an answer computed outside the lock, only into the generation
    /// it was computed for.
    fn store_into(&mut self, computed_for: AnswerGeneration, store: impl FnOnce(&mut Self)) {
        if self.generation == computed_for {
            store(self);
        }
    }
}

/// The inputs of [`render_policy`]: exact file and selector, physical size and
/// replayed weight. Floats are keyed by their bits, as the resolver's own
/// policy cache keys them.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RenderPolicyKey {
    file: String,
    selector: u32,
    size_bits: u32,
    weight_bits: Option<u32>,
}

/// Native `policy_for_file_with_weight` lookups behind [`render_policy`]. A
/// cache hit must not increment this.
#[cfg(test)]
static RENDER_POLICY_QUERIES: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn render_policy_queries() -> usize {
    RENDER_POLICY_QUERIES.load(Ordering::Relaxed)
}

/// The system configuration's rendering policy for one exact face, shared by
/// every font service in the process. GNU opens a font once per display and
/// keeps its options on the opened font (`ftfont_open`); here each service
/// asks again, so the answer lives with the other answers of the current
/// native catalog publication and retires with them.
pub(crate) fn render_policy(
    #[cfg(test)] owner: test_config::QueryOwner<'_>,
    file: &str,
    selector: u32,
    size: f32,
    weight: Option<f32>,
) -> neomacs_font_materializer::fontconfig::PolicyLookup {
    use neomacs_font_materializer::fontconfig::{FontconfigContext, PolicyLookup};
    let key = RenderPolicyKey {
        file: file.to_owned(),
        selector,
        size_bits: size.to_bits(),
        weight_bits: weight.map(f32::to_bits),
    };
    let generation = {
        let caches = current_answers(
            #[cfg(test)]
            owner,
        );
        if let Some(policy) = caches.render_policies.get(&key) {
            return *policy;
        }
        caches.generation()
    };
    #[cfg(test)]
    RENDER_POLICY_QUERIES.fetch_add(1, Ordering::Relaxed);
    // Query outside the lock: the match scores every installed font.
    let policy = match FontconfigContext::system() {
        Some(context) => {
            context.policy_for_file_with_weight(std::path::Path::new(file), selector, size, weight)
        }
        None => PolicyLookup::Unavailable,
    };
    current_answers(
        #[cfg(test)]
        owner,
    )
    .store_into(generation, |caches| {
        caches.render_policies.insert(key, policy);
    });
    policy
}

static FC_CACHES: OnceLock<Mutex<FontconfigCaches>> = OnceLock::new();

/// Native `FcFontSort` calls. A cache hit must not increment this.
#[cfg(test)]
static FC_SORT_QUERIES: AtomicUsize = AtomicUsize::new(0);

/// Native `FcFontMatch` calls inside `fc_query_candidates_uncached`. A cache
/// hit must not increment this.
#[cfg(test)]
static FC_MATCH_QUERIES: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn fc_match_queries() -> usize {
    FC_MATCH_QUERIES.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn reset_fc_match_queries() {
    FC_MATCH_QUERIES.store(0, Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn reset_sort_queries_for_test() {
    FC_SORT_QUERIES.store(0, Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn sort_query_count() -> usize {
    FC_SORT_QUERIES.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn reset_list_queries_for_test() {
    NATIVE_CANDIDATE_QUERIES.with(|count| count.set(0));
}

#[cfg(test)]
pub(crate) fn list_query_count() -> usize {
    NATIVE_CANDIDATE_QUERIES.with(|count| count.get())
}
static FC_HANDLE: OnceLock<Option<fontconfig::Fontconfig>> = OnceLock::new();

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontMatch {
    pub family: String,
    pub file: Option<String>,
    /// Fontconfig's exact `FC_INDEX`, including the named-instance bits for
    /// variable fonts (for example Noto Sans Bold is `7 << 16`).
    pub face_index: u32,
    /// Exact variable-font coordinates selected by Fontconfig.
    pub variation_coords: Vec<FontVariationCoord>,
    pub postscript_name: Option<String>,
    pub weight: Option<u16>,
    pub slant: FontSlant,
    pub size: PlatformFontSize,
}

fn fontconfig_caches() -> &'static Mutex<FontconfigCaches> {
    FC_CACHES.get_or_init(|| Mutex::new(FontconfigCaches::default()))
}

#[cfg(test)]
fn caches_for<'a>(owner: test_config::QueryOwner<'a>) -> &'a Mutex<FontconfigCaches> {
    owner.caches()
}

#[cfg(not(test))]
fn caches_for() -> &'static Mutex<FontconfigCaches> {
    fontconfig_caches()
}

/// The publication OWNER's answers must belong to: the process's native
/// catalog, or none for a fixture.
fn current_publication(#[cfg(test)] owner: test_config::QueryOwner<'_>) -> Option<Publication> {
    #[cfg(test)]
    if let test_config::QueryOwner::Fixture(_) = owner {
        return None;
    }
    Some(native_catalog().publication())
}

/// OWNER's answers for the current native catalog publication. Answers from
/// an earlier publication are retired first.
#[cfg(test)]
fn current_answers(
    owner: test_config::QueryOwner<'_>,
) -> std::sync::MutexGuard<'_, FontconfigCaches> {
    answers_for(current_publication(owner), caches_for(owner))
}

/// The process's answers for the current native catalog publication.
/// Answers from an earlier publication are retired first.
#[cfg(not(test))]
fn current_answers() -> std::sync::MutexGuard<'static, FontconfigCaches> {
    answers_for(current_publication(), caches_for())
}

fn answers_for(
    publication: Option<Publication>,
    answers: &Mutex<FontconfigCaches>,
) -> std::sync::MutexGuard<'_, FontconfigCaches> {
    let mut caches = answers
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if caches.publication != publication {
        caches.retire(publication);
    }
    caches
}

/// Drop every answer OWNER holds. The system answers retire on their own
/// when the native catalog publishes; a fixture's catalog publishes nothing,
/// so its tests change it through this.
#[cfg(test)]
pub(crate) fn invalidate_catalog_caches(owner: test_config::QueryOwner<'_>) {
    let publication = current_publication(owner);
    caches_for(owner)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .retire(publication);
}

impl FontMatch {
    pub fn is_italic(&self) -> bool {
        self.slant.is_italic()
    }

    pub fn is_oblique(&self) -> bool {
        matches!(self.slant, FontSlant::Oblique | FontSlant::ReverseOblique)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpecFontMatch {
    pub family: String,
    pub foundry: Option<String>,
    pub registry: Option<String>,
    pub file: Option<String>,
    pub face_index: u32,
    pub variation_coords: Vec<FontVariationCoord>,
    pub weight: Option<u16>,
    pub slant: FontSlant,
    pub width: Option<FontWidth>,
    pub spacing: Option<i32>,
    pub postscript_name: Option<String>,
}

/// Enumerate Fontconfig families using GNU `ftfont_list_family`'s projection:
/// an empty pattern and an object set containing only `FC_FAMILY`.
pub(crate) fn list_families(
    #[cfg(test)] owner: test_config::QueryOwner<'_>,
) -> Vec<FontFamilyName> {
    #[cfg(test)]
    let access = owner.acquire();
    #[cfg(test)]
    let native_config = match access.borrow().native_ptr() {
        Ok(pointer) => pointer,
        Err(test_config::ConfigAccessError::SystemUnavailable) => return Vec::new(),
    };
    #[cfg(not(test))]
    let native_config = ptr::null_mut();
    #[cfg(not(test))]
    if fontconfig_handle().is_none() {
        return Vec::new();
    }
    let pattern = unsafe { fontconfig_sys::FcPatternCreate() };
    if pattern.is_null() {
        return Vec::new();
    }
    let pattern = FcPatternGuard(pattern);
    let object_set = unsafe { fontconfig_sys::FcObjectSetCreate() };
    if object_set.is_null() {
        return Vec::new();
    }
    let object_set = FcObjectSetGuard(object_set);
    if unsafe { fontconfig_sys::FcObjectSetAdd(object_set.0, fontconfig::FC_FAMILY.as_ptr()) } == 0
    {
        return Vec::new();
    }
    // SAFETY: native_config is either the initialized process configuration or
    // an immutable test owner held under its mutex for the query; both guards
    // below remain live until the returned set has been read.
    let fontset = unsafe {
        FcFontSetGuard(fontconfig_sys::FcFontList(
            native_config,
            pattern.0,
            object_set.0,
        ))
    };
    fontset
        .patterns()
        .filter_map(|pattern| raw_pattern_string(pattern, fontconfig::FC_FAMILY))
        .filter_map(FontFamilyName::listed)
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ListedFont {
    pub(crate) matched: FontMatch,
    style: String,
    weight_css: Option<u16>,
    pub(crate) width: Option<FontWidth>,
    pub(crate) spacing: Option<i32>,
    /// FC_FOUNDRY (e.g. "GOOG"); GNU carries it on font entities
    /// (src/ftfont.c ftfont_pattern_entity reads FC_FOUNDRY).
    pub(crate) foundry: Option<String>,
}

#[cfg(test)]
const FONT_SPACING_PROPORTIONAL: i32 = 0;
#[cfg(test)]
const FONT_SPACING_DUAL: i32 = 90;
#[cfg(test)]
const FONT_SPACING_MONO: i32 = 100;
#[cfg(test)]
const FONT_SPACING_CHARCELL: i32 = 110;
#[cfg(test)]
const FONT_SPACING_MONO_MAX: i32 = FONT_SPACING_CHARCELL - 1;

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SpacingClass {
    Proportional,
    Dual,
    Mono,
    Charcell,
}

/// A generic family GNU resolves through Fontconfig before listing:
/// `ftfont_generic_family_list` (`src/ftfont.c:3220-3222`) holds `monospace`
/// and `sans-serif`, and `ftfont_resolve_generic_family` folds `mono`, `sans`
/// and `sans serif` into them. `serif` is added here for Fontconfig alias
/// rules.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GenericFamily {
    Monospace,
    SansSerif,
    Serif,
}

impl GenericFamily {
    fn parse(family: &str) -> Option<Self> {
        match family.trim().to_ascii_lowercase().as_str() {
            "mono" | "monospace" => Some(Self::Monospace),
            "sans" | "sans serif" | "sans-serif" => Some(Self::SansSerif),
            "serif" => Some(Self::Serif),
            _ => None,
        }
    }

    const fn fontconfig_name(self) -> &'static str {
        match self {
            Self::Monospace => "monospace",
            Self::SansSerif => "sans-serif",
            Self::Serif => "serif",
        }
    }
}

/// One generic family's resolved slot. GNU stores the matched family, or nil
/// when nothing matched, and never asks again (`XSETCDR (slot, family)`).
#[derive(Clone, Debug, Eq, PartialEq)]
enum GenericAlias {
    Family(String),
    Unmatched,
}

impl GenericAlias {
    fn resolve(&self, requested: &str) -> String {
        match self {
            Self::Family(family) => family.clone(),
            Self::Unmatched => requested.to_owned(),
        }
    }
}

/// Per-generic slots, each resolved on its first query, as GNU resolves one
/// `ftfont_generic_family_list` entry at a time.
#[derive(Debug, Default)]
struct GenericAliases {
    monospace: Option<GenericAlias>,
    sans_serif: Option<GenericAlias>,
    serif: Option<GenericAlias>,
}

impl GenericAliases {
    fn get(&self, generic: GenericFamily) -> Option<&GenericAlias> {
        match generic {
            GenericFamily::Monospace => self.monospace.as_ref(),
            GenericFamily::SansSerif => self.sans_serif.as_ref(),
            GenericFamily::Serif => self.serif.as_ref(),
        }
    }

    fn slot(&mut self, generic: GenericFamily) -> &mut Option<GenericAlias> {
        match generic {
            GenericFamily::Monospace => &mut self.monospace,
            GenericFamily::SansSerif => &mut self.sans_serif,
            GenericFamily::Serif => &mut self.serif,
        }
    }
}

/// Native generic-family matches behind [`resolve_family`]. A cache hit must
/// not increment this.
#[cfg(test)]
static GENERIC_FAMILY_QUERIES: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn generic_family_queries() -> usize {
    GENERIC_FAMILY_QUERIES.load(Ordering::Relaxed)
}

/// Resolve a generic font family name through fontconfig.
///
/// For generic names and their GNU Emacs aliases (`"Mono"`, `"Monospace"`,
/// `"Serif"`, `"Sans"`, `"Sans Serif"`, `"Sans-Serif"`), queries fontconfig
/// using the canonical Fontconfig family name (`"monospace"`, `"serif"`,
/// `"sans-serif"`) and `FC_LANG = "en"` (`src/ftfont.c:323-357`). Only the
/// requested generic is matched, once per catalog publication. Returns the
/// original name unchanged for non-generic families or when Fontconfig
/// matches nothing.
pub fn resolve_family(
    #[cfg(test)] owner: test_config::QueryOwner<'_>,
    generic_name: &str,
) -> String {
    let Some(generic) = GenericFamily::parse(generic_name) else {
        return generic_name.to_owned();
    };
    #[cfg(test)]
    let access = owner.acquire();
    let generation = {
        let caches = current_answers(
            #[cfg(test)]
            owner,
        );
        if let Some(alias) = caches.aliases.get(generic) {
            return alias.resolve(generic_name);
        }
        caches.generation()
    };

    #[cfg(test)]
    GENERIC_FAMILY_QUERIES.fetch_add(1, Ordering::Relaxed);
    let matched = {
        #[cfg(test)]
        {
            access.borrow().match_family(generic.fontconfig_name())
        }
        #[cfg(not(test))]
        {
            fc_match_family(generic.fontconfig_name())
        }
    };
    let alias = match matched {
        Some(concrete) => {
            // Resolver detail, not an event a user acts on (#883).
            tracing::debug!("fontconfig: {} -> {}", generic.fontconfig_name(), concrete);
            GenericAlias::Family(concrete)
        }
        None => GenericAlias::Unmatched,
    };
    let resolved = alias.resolve(generic_name);
    current_answers(
        #[cfg(test)]
        owner,
    )
    .store_into(generation, |caches| {
        caches.aliases.slot(generic).get_or_insert(alias);
    });
    resolved
}

/// Return true when FAMILY should prefer a monospace fallback for uncovered
/// characters, matching GNU Emacs' fontset behavior more closely than
/// cosmic-text's generic fallback.
pub fn family_prefers_monospace(
    #[cfg(test)] owner: test_config::QueryOwner<'_>,
    family: &str,
) -> bool {
    let lower = family.to_lowercase();
    if matches!(lower.as_str(), "" | "mono" | "monospace")
        || lower.contains(" mono")
        || lower.ends_with("mono")
    {
        return true;
    }

    family_spacing(
        #[cfg(test)]
        owner,
        family,
    ) == Some(100)
}

pub fn find_font_for_spec(
    #[cfg(test)] owner: test_config::QueryOwner<'_>,
    family: Option<&str>,
    registry: Option<&str>,
    lang: Option<&str>,
    weight: Option<FontWeight>,
    slant: Option<FontSlant>,
    width: Option<FontWidth>,
) -> Option<SpecFontMatch> {
    let resolved_family = family
        .map(str::trim)
        .filter(|family| !family.is_empty())
        .map(
            #[cfg(test)]
            |family| resolve_family(owner, family),
            #[cfg(not(test))]
            resolve_family,
        )
        .map(|family| intern(&family));
    let spec = StoredFontSpec {
        size: None,
        family: resolved_family,
        registry: registry.map(|registry| intern(&registry.to_ascii_lowercase())),
        lang: lang.map(|lang| intern(&lang.to_ascii_lowercase())),
        weight,
        slant,
        width,
        otf: None,
        definition: None,
        ascii_match: Default::default(),
    };
    let representative = representative_char_for_spec(&spec);
    let query_charset_ranges = query_charset_ranges(&spec, representative);
    let registry_lang = spec.registry.map(resolve_sym).and_then(registry_language);
    let query_langs = combined_query_langs(registry_lang, spec.lang.map(resolve_sym));
    let candidates = fc_list_candidates(
        #[cfg(test)]
        owner,
        spec.family.map(resolve_sym),
        &query_charset_ranges,
        None,
        &query_langs,
    );

    select_find_font_candidate(candidates, &spec).map(|mut candidate| {
        enrich_selected_font_match(&mut candidate.matched);
        SpecFontMatch {
            family: candidate.matched.family,
            foundry: candidate.foundry,
            registry: Some("iso10646-1".to_string()),
            file: candidate.matched.file,
            face_index: candidate.matched.face_index,
            variation_coords: candidate.matched.variation_coords,
            weight: candidate
                .weight_css
                .or_else(|| style_weight(&candidate.style)),
            slant: candidate.matched.slant,
            width: candidate.width,
            spacing: candidate.spacing,
            postscript_name: candidate.matched.postscript_name,
        }
    })
}

fn enrich_selected_font_match(matched: &mut FontMatch) {
    let Some(file) = matched.file.as_deref() else {
        return;
    };
    if matched.variation_coords.is_empty() && (matched.face_index >> 16) & 0x7fff != 0 {
        matched.variation_coords =
            crate::font::probe::named_instance_variation_coords(file, matched.face_index);
    }
    if matched.postscript_name.is_none() {
        matched.postscript_name = crate::font::probe::postscript_name(file, matched.face_index);
    }
}

fn select_find_font_candidate(
    candidates: Vec<ListedFont>,
    spec: &StoredFontSpec,
) -> Option<ListedFont> {
    let requested_family = spec.family.map(resolve_sym);
    candidates
        .into_iter()
        .enumerate()
        .filter(|(_, candidate)| candidate_matches_find_font_spec(candidate, spec))
        .min_by_key(|(ordinal, candidate)| {
            (
                family_affinity_score(requested_family, &candidate.matched.family),
                width_distance(spec.width, candidate.width),
                *ordinal,
            )
        })
        .map(|(_, candidate)| candidate)
}

fn candidate_matches_find_font_spec(candidate: &ListedFont, spec: &StoredFontSpec) -> bool {
    if let Some(weight) = spec.weight
        && candidate
            .weight_css
            .or_else(|| style_weight(&candidate.style))
            != Some(weight.css_weight())
    {
        return false;
    }

    if let Some(slant) = spec.slant
        && candidate.matched.slant != slant
    {
        return false;
    }

    true
}

#[cfg(test)]
fn best_candidate_for_pass(
    candidates: Vec<ListedFont>,
    requested_weight: u16,
    italic: bool,
    requested_slant: Option<neovm_core::face::FontSlant>,
    requested_spacing: Option<i32>,
    prefer_monospace: bool,
    queried_family: Option<&str>,
) -> Option<FontMatch> {
    candidates
        .into_iter()
        .enumerate()
        .map(|(ordinal, candidate)| {
            let score = candidate_score(
                &candidate,
                requested_weight,
                italic,
                requested_slant,
                requested_spacing,
                prefer_monospace,
                queried_family,
            );
            (ordinal, score, candidate.matched)
        })
        .min_by_key(|(ordinal, score, _)| (*score, *ordinal))
        .map(|(_, _, matched)| matched)
}

#[cfg(test)]
fn family_search_order(
    owner: test_config::QueryOwner<'_>,
    requested_family: &str,
    spec: &StoredFontSpec,
) -> Vec<Option<String>> {
    crate::font::policy::FontFamilySource::for_spec(requested_family, spec)
        .capture()
        .search_order(|family| resolve_family(owner, family))
        .map(Option::<String>::from)
        .collect()
}

#[cfg(test)]
fn candidate_score(
    candidate: &ListedFont,
    requested_weight: u16,
    italic: bool,
    requested_slant: Option<neovm_core::face::FontSlant>,
    requested_spacing: Option<i32>,
    prefer_monospace: bool,
    queried_family: Option<&str>,
) -> CandidateSelectionScore {
    let style = candidate.style.to_ascii_lowercase();
    let candidate_weight = candidate
        .weight_css
        .or_else(|| style_weight(&style))
        .unwrap_or(400);
    let candidate_slant = style_slant(&style);
    let requested_slant = requested_slant.unwrap_or(if italic {
        neovm_core::face::FontSlant::Italic
    } else {
        neovm_core::face::FontSlant::Normal
    });

    let compatibility = spacing_score(requested_spacing, candidate.spacing, prefer_monospace)
        + family_affinity_score(queried_family, &candidate.matched.family);
    candidate_selection_score(
        compatibility,
        0,
        FontWeight::from_css_weight(requested_weight),
        requested_slant,
        None,
        FontWeight::from_css_weight(candidate_weight),
        candidate_slant,
        candidate.width,
        PlatformFontSize::Scalable,
    )
    .expect("this legacy listing path scores only scalable candidates")
}

#[cfg(test)]
fn spacing_score(
    requested_spacing: Option<i32>,
    candidate_spacing: Option<i32>,
    prefer_monospace: bool,
) -> u32 {
    let requested = requested_spacing.and_then(normalize_spacing);
    let candidate = candidate_spacing.and_then(normalize_spacing);

    match (requested, candidate) {
        (Some(requested), Some(candidate)) if requested == candidate => 0,
        (Some(SpacingClass::Mono | SpacingClass::Charcell), Some(SpacingClass::Dual))
            if prefer_monospace =>
        {
            25
        }
        (Some(SpacingClass::Dual), Some(SpacingClass::Mono | SpacingClass::Charcell))
            if prefer_monospace =>
        {
            25
        }
        (Some(_), None) if prefer_monospace => 800,
        (Some(requested), Some(candidate)) => spacing_distance(requested, candidate),
        _ => 0,
    }
}

fn family_affinity_score(queried_family: Option<&str>, candidate_family: &str) -> u32 {
    let Some(queried_family) = queried_family.filter(|family| !family.is_empty()) else {
        return 0;
    };

    let queried = queried_family.to_ascii_lowercase();
    let candidate = candidate_family.to_ascii_lowercase();

    if candidate == queried {
        return 0;
    }

    if candidate.starts_with(&queried) || queried.starts_with(&candidate) {
        return 5;
    }

    if candidate.contains(&queried) || queried.contains(&candidate) {
        return 15;
    }

    80
}

#[cfg(test)]
fn normalize_spacing(spacing: i32) -> Option<SpacingClass> {
    match spacing {
        i32::MIN..=-1 => None,
        FONT_SPACING_PROPORTIONAL..=89 => Some(SpacingClass::Proportional),
        FONT_SPACING_DUAL..=99 => Some(SpacingClass::Dual),
        FONT_SPACING_MONO..=FONT_SPACING_MONO_MAX => Some(SpacingClass::Mono),
        _ => Some(SpacingClass::Charcell),
    }
}

#[cfg(test)]
fn spacing_distance(requested: SpacingClass, candidate: SpacingClass) -> u32 {
    use SpacingClass::{Charcell, Dual, Mono, Proportional};

    match (requested, candidate) {
        (Proportional, Dual) | (Dual, Proportional) => 500,
        (Proportional, Mono) | (Mono, Proportional) => 800,
        (Proportional, Charcell) | (Charcell, Proportional) => 1_000,
        (Dual, Mono) | (Mono, Dual) => 200,
        (Dual, Charcell) | (Charcell, Dual) => 250,
        (Mono, Charcell) | (Charcell, Mono) => 100,
        _ => 0,
    }
}

fn style_weight(style: &str) -> Option<u16> {
    let normalized = style.to_ascii_lowercase().replace([' ', '-'], "");
    for (needle, weight) in [
        ("thin", 100u16),
        ("ultralight", 100),
        ("extralight", 200),
        ("light", 300),
        ("semibold", 600),
        ("demibold", 600),
        ("bold", 700),
        ("extrabold", 800),
        ("ultrabold", 800),
        ("regular", 400),
        ("book", 400),
        ("medium", 500),
        ("black", 900),
        ("heavy", 900),
    ] {
        if normalized.contains(needle) {
            return Some(weight);
        }
    }
    None
}

fn style_slant(style: &str) -> neovm_core::face::FontSlant {
    if style.contains("oblique") {
        FontSlant::Oblique
    } else if style.contains("italic") {
        FontSlant::Italic
    } else {
        FontSlant::Normal
    }
}

fn fontconfig_handle() -> Option<&'static fontconfig::Fontconfig> {
    FC_HANDLE.get_or_init(fontconfig::Fontconfig::new).as_ref()
}

struct FcObjectSetGuard(*mut fontconfig_sys::FcObjectSet);

impl Drop for FcObjectSetGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { fontconfig_sys::FcObjectSetDestroy(self.0) };
        }
    }
}

#[derive(Clone, Copy)]
struct PatternRef<'a> {
    ptr: ptr::NonNull<fontconfig_sys::FcPattern>,
    _owner: std::marker::PhantomData<&'a fontconfig_sys::FcPattern>,
}

impl<'a> PatternRef<'a> {
    /// # Safety
    /// If non-null, `ptr` must point to a live `FcPattern` that remains valid
    /// and is not mutated or destroyed for the lifetime `'a`.
    unsafe fn from_raw(ptr: *mut fontconfig_sys::FcPattern) -> Option<Self> {
        ptr::NonNull::new(ptr).map(|ptr| Self {
            ptr,
            _owner: std::marker::PhantomData,
        })
    }

    fn as_ptr(self) -> *mut fontconfig_sys::FcPattern {
        self.ptr.as_ptr()
    }
}

struct FcPatternGuard(*mut fontconfig_sys::FcPattern);

impl FcPatternGuard {
    fn as_ref(&self) -> Option<PatternRef<'_>> {
        // SAFETY: `self.0` is owned by this guard and remains live for `'_`.
        unsafe { PatternRef::from_raw(self.0) }
    }
}

impl Drop for FcPatternGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { fontconfig_sys::FcPatternDestroy(self.0) };
        }
    }
}

struct FcFontSetGuard(*mut fontconfig_sys::FcFontSet);

impl FcFontSetGuard {
    fn patterns(&self) -> impl Iterator<Item = PatternRef<'_>> {
        let slice: &[*mut fontconfig_sys::FcPattern] = if self.0.is_null() {
            &[]
        } else {
            // SAFETY: `self.0` is owned by this guard until drop.
            let nfont = unsafe { (*self.0).nfont };
            if nfont <= 0 {
                &[]
            } else {
                let fonts = unsafe { (*self.0).fonts };
                if fonts.is_null() {
                    &[]
                } else {
                    // SAFETY: Fontconfig owns this aligned `nfont`-element
                    // array inside the live `FcFontSet` for the borrow `'_`.
                    unsafe { std::slice::from_raw_parts(fonts, nfont as usize) }
                }
            }
        };
        slice.iter().filter_map(|&ptr| {
            // SAFETY: every non-null element is owned by `self` and lives for `'_`.
            unsafe { PatternRef::from_raw(ptr) }
        })
    }
}

impl Drop for FcFontSetGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { fontconfig_sys::FcFontSetDestroy(self.0) };
        }
    }
}

fn add_string_property(pattern: &mut Pattern<'_>, key: &std::ffi::CStr, value: &str) -> Option<()> {
    let value = CString::new(value).ok()?;
    pattern.add_string(key, &value).ok()
}

fn with_matched_family_pattern<T>(
    fc: &fontconfig::Fontconfig,
    family: &str,
    read: impl FnOnce(&Pattern<'_>) -> Option<T>,
) -> Option<T> {
    let mut pattern = Pattern::new(fc).ok()?;
    add_string_property(&mut pattern, fontconfig::FC_FAMILY, family)?;
    let matched = pattern.font_match().ok()?;
    read(&matched)
}

struct FcLangSetGuard(*mut fontconfig_sys::FcLangSet);

impl Drop for FcLangSetGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { fontconfig_sys::FcLangSetDestroy(self.0) };
        }
    }
}

struct FcCharSetGuard(*mut fontconfig_sys::FcCharSet);

impl Drop for FcCharSetGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { fontconfig_sys::FcCharSetDestroy(self.0) };
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GnuEntityProjection {
    Metadata,
    MetadataAndCharset,
}

fn build_candidate_object_set(projection: GnuEntityProjection) -> Option<FcObjectSetGuard> {
    let object_set = unsafe { fontconfig_sys::FcObjectSetCreate() };
    if object_set.is_null() {
        return None;
    }
    let guard = FcObjectSetGuard(object_set);
    // Keep this projection identical to GNU Emacs `ftfont_list`.  Fontconfig
    // uses the object set while uniquifying/listing patterns, so asking for
    // renderer-enrichment fields here changes entity order and therefore
    // changes GNU's equal-score tie behavior.  Exact variation coordinates
    // are enriched from the named-instance face index after selection.
    let keys: [&CStr; 15] = [
        fontconfig::FC_FOUNDRY,
        fontconfig::FC_FAMILY,
        fontconfig::FC_WEIGHT,
        fontconfig::FC_SLANT,
        fontconfig::FC_WIDTH,
        fontconfig::FC_PIXEL_SIZE,
        fontconfig::FC_SPACING,
        fontconfig::FC_SCALABLE,
        fontconfig::FC_STYLE,
        fontconfig::FC_FILE,
        fontconfig::FC_INDEX,
        fontconfig_sys::constants::FC_CAPABILITY,
        fontconfig::FC_FONTFORMAT,
        fontconfig::FC_COLOR,
        fontconfig::FC_VARIABLE,
    ];
    for key in keys {
        let ok = unsafe { fontconfig_sys::FcObjectSetAdd(object_set, key.as_ptr()) };
        if ok == 0 {
            return None;
        }
    }
    if projection == GnuEntityProjection::MetadataAndCharset {
        let ok =
            unsafe { fontconfig_sys::FcObjectSetAdd(object_set, fontconfig::FC_CHARSET.as_ptr()) };
        if ok == 0 {
            return None;
        }
    }
    Some(guard)
}

fn raw_pattern_string(pattern: PatternRef<'_>, key: &CStr) -> Option<String> {
    let mut raw_value: *mut fontconfig_sys::FcChar8 = ptr::null_mut();
    // SAFETY: `pattern` borrows a live `FcPattern` and `key` is NUL-terminated.
    let result = unsafe {
        fontconfig_sys::FcPatternGetString(pattern.as_ptr(), key.as_ptr(), 0, &mut raw_value)
    };
    if result != fontconfig_sys::FcResultMatch || raw_value.is_null() {
        return None;
    }
    // SAFETY: Fontconfig returned `FcResultMatch` with a non-null NUL-terminated
    // string owned by `pattern`, which stays live for this call.
    // Keep the raw Fontconfig bytes verbatim (do not trim): GNU's `ftfont.c`
    // interns raw `FcPatternGetString` strings, so 4-byte OpenType vendor IDs
    // with trailing spaces like FreeSerif's `"GNU "` survive intact.
    unsafe { CStr::from_ptr(raw_value.cast()) }
        .to_str()
        .ok()
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn raw_pattern_int(pattern: PatternRef<'_>, key: &CStr) -> Option<i32> {
    let mut value = 0;
    // SAFETY: `pattern` borrows a live `FcPattern` and `key` is NUL-terminated.
    let result = unsafe {
        fontconfig_sys::FcPatternGetInteger(pattern.as_ptr(), key.as_ptr(), 0, &mut value)
    };
    (result == fontconfig_sys::FcResultMatch).then_some(value)
}

fn parse_font_variations(value: &str) -> Vec<FontVariationCoord> {
    value
        .split(',')
        .filter_map(|assignment| {
            let (tag, value) = assignment.trim().split_once('=')?;
            let tag: [u8; 4] = tag.trim().as_bytes().try_into().ok()?;
            let value = value.trim().parse::<f32>().ok()?;
            FontVariationCoord::try_new(u32::from_be_bytes(tag), value)
        })
        .collect()
}

fn raw_pattern_bool(pattern: PatternRef<'_>, key: &CStr) -> Option<bool> {
    let mut value = 0;
    // SAFETY: `pattern` borrows a live `FcPattern` and `key` is NUL-terminated.
    let result =
        unsafe { fontconfig_sys::FcPatternGetBool(pattern.as_ptr(), key.as_ptr(), 0, &mut value) };
    (result == fontconfig_sys::FcResultMatch).then_some(value != 0)
}

fn raw_pattern_double(pattern: PatternRef<'_>, key: &CStr) -> Option<f64> {
    let mut value = 0.0;
    // SAFETY: `pattern` borrows a live `FcPattern` and `key` is NUL-terminated.
    let result = unsafe {
        fontconfig_sys::FcPatternGetDouble(pattern.as_ptr(), key.as_ptr(), 0, &mut value)
    };
    (result == fontconfig_sys::FcResultMatch && value.is_finite()).then_some(value)
}

fn raw_pattern_supports_any_char(pattern: PatternRef<'_>, query_chars: &[u32]) -> bool {
    if query_chars.is_empty() {
        return true;
    }
    let mut charset: *mut fontconfig_sys::FcCharSet = ptr::null_mut();
    // SAFETY: `pattern` borrows a live `FcPattern`.
    let result = unsafe {
        fontconfig_sys::FcPatternGetCharSet(
            pattern.as_ptr(),
            fontconfig::FC_CHARSET.as_ptr(),
            0,
            &mut charset,
        )
    };
    if result != fontconfig_sys::FcResultMatch || charset.is_null() {
        return false;
    }
    query_chars.iter().any(|&codepoint| {
        // SAFETY: `charset` is non-null and owned by `pattern`, which stays live.
        unsafe {
            fontconfig_sys::FcCharSetHasChar(charset, codepoint as fontconfig_sys::FcChar32) != 0
        }
    })
}

fn listed_font_from_raw_pattern(pattern: PatternRef<'_>) -> Option<ListedFont> {
    let file = raw_pattern_string(pattern, fontconfig::FC_FILE)?;
    let face_index = u32::try_from(raw_pattern_int(pattern, fontconfig::FC_INDEX)?).ok()?;
    let variation_coords =
        raw_pattern_string(pattern, fontconfig_sys::constants::FC_FONT_VARIATIONS)
            .map(|value| parse_font_variations(&value))
            .unwrap_or_default();
    if raw_pattern_bool(pattern, fontconfig::FC_VARIABLE).unwrap_or(false)
        && raw_pattern_int(pattern, fontconfig::FC_WEIGHT).is_none()
    {
        return None;
    }
    let style = raw_pattern_string(pattern, fontconfig::FC_STYLE).unwrap_or_default();
    let weight_css = raw_pattern_int(pattern, fontconfig::FC_WEIGHT).map(map_fontconfig_weight_raw);
    let spacing = raw_pattern_int(pattern, fontconfig::FC_SPACING);
    let matched_family = raw_pattern_string(pattern, fontconfig::FC_FAMILY)?;
    Some(ListedFont {
        matched: FontMatch {
            family: matched_family,
            file: Some(file),
            face_index,
            variation_coords,
            postscript_name: raw_pattern_string(pattern, fontconfig::FC_POSTSCRIPT_NAME),
            weight: weight_css,
            slant: raw_pattern_int(pattern, fontconfig::FC_SLANT)
                .map(map_fontconfig_slant_raw)
                .unwrap_or_else(|| style_slant(&style)),
            size: match raw_pattern_bool(pattern, fontconfig::FC_SCALABLE) {
                Some(true) => PlatformFontSize::Scalable,
                Some(false) => raw_pattern_double(pattern, fontconfig::FC_PIXEL_SIZE)
                    .map(|size| PlatformFontSize::Fixed {
                        device_ppem_26_6: (size * 64.0).round().clamp(1.0, u32::MAX as f64) as u32,
                    })
                    .unwrap_or(PlatformFontSize::Unknown),
                None => PlatformFontSize::Unknown,
            },
        },
        style,
        weight_css,
        width: raw_pattern_int(pattern, fontconfig::FC_WIDTH).map(map_fontconfig_width_raw),
        spacing,
        foundry: raw_pattern_string(pattern, fontconfig::FC_FOUNDRY),
    })
}

fn map_fontconfig_weight_raw(weight: i32) -> u16 {
    // FONT_SET_STYLE in ftfont_pattern_entity uses font_style_to_value's
    // nearest GNU weight-table category, with equal distances rounded down.
    let mut closest = FontWeight::Thin;
    for candidate in [
        FontWeight::ExtraLight,
        FontWeight::Light,
        FontWeight::SemiLight,
        FontWeight::Normal,
        FontWeight::Medium,
        FontWeight::SemiBold,
        FontWeight::Bold,
        FontWeight::ExtraBold,
        FontWeight::Black,
        FontWeight::UltraHeavy,
    ] {
        if i64::from(weight).abs_diff(i64::from(candidate.gnu_numeric()))
            < i64::from(weight).abs_diff(i64::from(closest.gnu_numeric()))
        {
            closest = candidate;
        }
    }
    closest.css_weight()
}

fn map_fontconfig_slant_raw(slant: i32) -> FontSlant {
    match slant {
        fontconfig::FC_SLANT_ITALIC => FontSlant::Italic,
        fontconfig::FC_SLANT_OBLIQUE => FontSlant::Oblique,
        _ => FontSlant::Normal,
    }
}

fn map_fontconfig_width_raw(width: i32) -> FontWidth {
    match width {
        i32::MIN..=56 => FontWidth::UltraCondensed,
        57..=69 => FontWidth::ExtraCondensed,
        70..=81 => FontWidth::Condensed,
        82..=93 => FontWidth::SemiCondensed,
        94..=106 => FontWidth::Normal,
        107..=119 => FontWidth::SemiExpanded,
        120..=137 => FontWidth::Expanded,
        138..=175 => FontWidth::ExtraExpanded,
        _ => FontWidth::UltraExpanded,
    }
}

/// FC_FOUNDRY for a concrete font file (e.g. "GOOG" for Noto), as GNU
/// carries on font entities/objects. Queried once per file and cached.
pub fn foundry_for_file(file: &str) -> Option<String> {
    static CACHE: OnceLock<Mutex<std::collections::HashMap<String, Option<String>>>> =
        OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    if let Ok(cache) = cache.lock()
        && let Some(cached) = cache.get(file)
    {
        return cached.clone();
    }
    let found = foundry_for_file_uncached(
        #[cfg(test)]
        test_config::ConfigBorrow::System,
        file,
    );
    if let Ok(mut cache) = cache.lock() {
        cache.insert(file.to_string(), found.clone());
    }
    found
}

fn foundry_for_file_uncached(
    #[cfg(test)] config: test_config::ConfigBorrow<'_>,
    file: &str,
) -> Option<String> {
    #[cfg(test)]
    let native_config = match config.native_ptr() {
        Ok(pointer) => pointer,
        Err(test_config::ConfigAccessError::SystemUnavailable) => return None,
    };
    #[cfg(not(test))]
    let native_config = ptr::null_mut();
    #[cfg(not(test))]
    fontconfig_handle()?;
    let pattern = unsafe { fontconfig_sys::FcPatternCreate() };
    if pattern.is_null() {
        return None;
    }
    let pattern = FcPatternGuard(pattern);
    let value = CString::new(file).ok()?;
    let ok = unsafe {
        fontconfig_sys::FcPatternAddString(
            pattern.0,
            fontconfig::FC_FILE.as_ptr(),
            value.as_ptr().cast(),
        )
    };
    if ok == 0 {
        return None;
    }
    let object_set = unsafe { fontconfig_sys::FcObjectSetCreate() };
    if object_set.is_null() {
        return None;
    }
    let object_set = FcObjectSetGuard(object_set);
    let ok =
        unsafe { fontconfig_sys::FcObjectSetAdd(object_set.0, fontconfig::FC_FOUNDRY.as_ptr()) };
    if ok == 0 {
        return None;
    }
    // SAFETY: native_config is either the initialized process configuration or
    // an immutable test owner held under its mutex for the query; both guards
    // below remain live until the returned set has been read.
    let fontset = unsafe {
        FcFontSetGuard(fontconfig_sys::FcFontList(
            native_config,
            pattern.0,
            object_set.0,
        ))
    };
    for candidate in fontset.patterns() {
        if let Some(foundry) = raw_pattern_string(candidate, fontconfig::FC_FOUNDRY) {
            return Some(foundry);
        }
    }
    None
}

/// Snapshot Fontconfig's `FC_CHARSET` pages for one exact `(file, face_index)`
/// face without enumerating the full system catalog.
///
/// Mirrors the `listed_font_from_raw_pattern` filter (`FC_VARIABLE &&
/// FC_WEIGHT.is_none()` excluded) so coverage matches `fc_list_candidates`
/// bit-for-bit across outline, variable, and bitmap fonts. Callers cache the
/// returned pages on their own backend instance (no global cache here).
pub(crate) fn fc_charset_for_file_index(
    #[cfg(test)] owner: test_config::QueryOwner<'_>,
    file: &str,
    face_index: u32,
) -> Option<crate::font_backend::FontCoveragePages> {
    #[cfg(test)]
    let access = owner.acquire();
    #[cfg(test)]
    let native_config = match access.borrow().native_ptr() {
        Ok(pointer) => pointer,
        Err(test_config::ConfigAccessError::SystemUnavailable) => return None,
    };
    #[cfg(not(test))]
    let native_config = ptr::null_mut();
    #[cfg(not(test))]
    fontconfig_handle()?;

    let face_index_i32 = i32::try_from(face_index).ok()?;
    let file_cstr = CString::new(file).ok()?;
    let pattern = FcPatternGuard(unsafe { fontconfig_sys::FcPatternCreate() });
    if pattern.0.is_null() {
        return None;
    }
    // SAFETY: `pattern.0` is an exclusively owned live `FcPattern`.
    if unsafe {
        fontconfig_sys::FcPatternAddString(
            pattern.0,
            fontconfig::FC_FILE.as_ptr(),
            file_cstr.as_ptr().cast(),
        )
    } == 0
        || unsafe {
            fontconfig_sys::FcPatternAddInteger(
                pattern.0,
                fontconfig::FC_INDEX.as_ptr(),
                face_index_i32,
            )
        } == 0
    {
        return None;
    }

    let object_set = FcObjectSetGuard(unsafe { fontconfig_sys::FcObjectSetCreate() });
    if object_set.0.is_null() {
        return None;
    }
    for prop in [
        fontconfig::FC_FILE,
        fontconfig::FC_INDEX,
        fontconfig::FC_VARIABLE,
        fontconfig::FC_WEIGHT,
        fontconfig::FC_CHARSET,
    ] {
        // SAFETY: `object_set.0` is a live owned `FcObjectSet` and `prop` is a NUL-terminated static CStr.
        if unsafe { fontconfig_sys::FcObjectSetAdd(object_set.0, prop.as_ptr()) } == 0 {
            return None;
        }
    }

    // SAFETY: `native_config` is either the initialized process config or an
    // immutable test fixture held under its mutex; guards own `pattern` and
    // `object_set` until `FcFontList` finishes.
    #[cfg(test)]
    NATIVE_CANDIDATE_QUERIES.with(|count| count.set(count.get() + 1));
    let fontset = FcFontSetGuard(unsafe {
        fontconfig_sys::FcFontList(native_config, pattern.0, object_set.0)
    });

    let mut pages = crate::font_backend::FontCoveragePages::default();
    let mut matched_any = false;
    for candidate in fontset.patterns() {
        if raw_pattern_bool(candidate, fontconfig::FC_VARIABLE).unwrap_or(false)
            && raw_pattern_int(candidate, fontconfig::FC_WEIGHT).is_none()
        {
            continue;
        }
        let mut charset: *mut fontconfig_sys::FcCharSet = ptr::null_mut();
        // SAFETY: `candidate` borrows a live `FcPattern` in `fontset`.
        let status = unsafe {
            fontconfig_sys::FcPatternGetCharSet(
                candidate.as_ptr(),
                fontconfig::FC_CHARSET.as_ptr(),
                0,
                &mut charset,
            )
        };
        if status != fontconfig_sys::FcResultMatch || charset.is_null() {
            continue;
        }
        matched_any = true;
        let mut map = [0u32; 8];
        let mut next: fontconfig_sys::FcChar32 = 0;
        // SAFETY: `charset` is live while `fontset` is alive; `map` holds FC_CHARSET_MAP_SIZE (8) u32s.
        let mut base =
            unsafe { fontconfig_sys::FcCharSetFirstPage(charset, map.as_mut_ptr(), &mut next) };
        while base != fontconfig_sys::constants::FC_CHARSET_DONE {
            pages.merge_page(base, map);
            base =
                unsafe { fontconfig_sys::FcCharSetNextPage(charset, map.as_mut_ptr(), &mut next) };
        }
    }
    matched_any.then_some(pages)
}

/// Snapshot the bitwise union of `FC_CHARSET` pages across every valid pattern
/// in the Fontconfig catalog (excluding variable master patterns without
/// `FC_WEIGHT`, matching `listed_font_from_raw_pattern`).
///
/// Built lazily on the first unconstrained character lookup that finds no
/// covering font, so subsequent uncovered characters (e.g. missing CJK glyphs
/// in minimal font setups or PUA/unassigned codepoints) return empty in O(1)
/// instead of repeating full-catalog `FcFontList` scans. Callers own and clear
/// this snapshot on their backend instance.
pub(crate) fn fc_catalog_coverage_union(
    #[cfg(test)] owner: test_config::QueryOwner<'_>,
) -> Option<crate::font_backend::FontCoveragePages> {
    #[cfg(test)]
    let access = owner.acquire();
    #[cfg(test)]
    let native_config = match access.borrow().native_ptr() {
        Ok(pointer) => pointer,
        Err(test_config::ConfigAccessError::SystemUnavailable) => return None,
    };
    #[cfg(not(test))]
    let native_config = ptr::null_mut();
    #[cfg(not(test))]
    fontconfig_handle()?;

    let pattern = FcPatternGuard(unsafe { fontconfig_sys::FcPatternCreate() });
    if pattern.0.is_null() {
        return None;
    }
    let object_set = FcObjectSetGuard(unsafe { fontconfig_sys::FcObjectSetCreate() });
    if object_set.0.is_null() {
        return None;
    }
    for prop in [
        fontconfig::FC_VARIABLE,
        fontconfig::FC_WEIGHT,
        fontconfig::FC_CHARSET,
    ] {
        if unsafe { fontconfig_sys::FcObjectSetAdd(object_set.0, prop.as_ptr()) } == 0 {
            return None;
        }
    }

    // SAFETY: `native_config` is either the initialized process config or an
    // immutable test fixture held under its mutex; guards own `pattern` and
    // `object_set` until `FcFontList` finishes.
    #[cfg(test)]
    NATIVE_CANDIDATE_QUERIES.with(|count| count.set(count.get() + 1));
    let fontset = FcFontSetGuard(unsafe {
        fontconfig_sys::FcFontList(native_config, pattern.0, object_set.0)
    });
    let mut pages = crate::font_backend::FontCoveragePages::default();
    for candidate in fontset.patterns() {
        if raw_pattern_bool(candidate, fontconfig::FC_VARIABLE).unwrap_or(false)
            && raw_pattern_int(candidate, fontconfig::FC_WEIGHT).is_none()
        {
            continue;
        }
        let mut charset: *mut fontconfig_sys::FcCharSet = ptr::null_mut();
        // SAFETY: `candidate` borrows a live `FcPattern` in `fontset`.
        let status = unsafe {
            fontconfig_sys::FcPatternGetCharSet(
                candidate.as_ptr(),
                fontconfig::FC_CHARSET.as_ptr(),
                0,
                &mut charset,
            )
        };
        if status != fontconfig_sys::FcResultMatch || charset.is_null() {
            continue;
        }
        let mut map = [0u32; 8];
        let mut next: fontconfig_sys::FcChar32 = 0;
        // SAFETY: `charset` is live while `fontset` is alive; `map` holds 8 u32s.
        let mut base =
            unsafe { fontconfig_sys::FcCharSetFirstPage(charset, map.as_mut_ptr(), &mut next) };
        while base != fontconfig_sys::constants::FC_CHARSET_DONE {
            pages.merge_page(base, map);
            base =
                unsafe { fontconfig_sys::FcCharSetNextPage(charset, map.as_mut_ptr(), &mut next) };
        }
    }
    Some(pages)
}

pub(crate) fn fc_list_candidates(
    #[cfg(test)] owner: test_config::QueryOwner<'_>,
    family: Option<&str>,
    query_charset_ranges: &[(u32, u32)],
    required_char: Option<u32>,
    langs: &[String],
) -> Vec<ListedFont> {
    fc_list_candidates_with_any_of(
        #[cfg(test)]
        owner,
        family,
        query_charset_ranges,
        None,
        required_char,
        langs,
    )
}

/// Enumerate candidates matching `family`, all codepoints in
/// `query_charset_ranges` plus `required_char` (pushed into `FcPattern`'s
/// `FC_CHARSET`, keeping GNU's `Metadata` `FcObjectSet` projection so
/// Fontconfig's list order stays identical to ASCII face discovery), and
/// optionally at least one codepoint in `any_of_chars` (GNU vector
/// `script-representative-chars`, `src/ftfont.c:889-899`, `:937-938`,
/// `:1043-1056`, the only case that adds `FC_CHARSET` to `FcObjectSet`).
pub(crate) fn fc_list_candidates_with_any_of(
    #[cfg(test)] owner: test_config::QueryOwner<'_>,
    family: Option<&str>,
    query_charset_ranges: &[(u32, u32)],
    any_of_chars: Option<&[u32]>,
    required_char: Option<u32>,
    langs: &[String],
) -> Vec<ListedFont> {
    fc_query_candidates(
        #[cfg(test)]
        owner,
        family,
        query_charset_ranges,
        any_of_chars,
        required_char,
        langs,
        FcQueryKind::List,
    )
}

pub(crate) fn fc_match_candidate(
    #[cfg(test)] owner: test_config::QueryOwner<'_>,
    family: Option<&str>,
    query_charset_ranges: &[(u32, u32)],
    langs: &[String],
) -> Option<ListedFont> {
    fc_query_candidates(
        #[cfg(test)]
        owner,
        family,
        query_charset_ranges,
        None,
        None,
        langs,
        FcQueryKind::Match,
    )
    .into_iter()
    // Like GNU ftfont_match, do not silently substitute a missing family.
    .find(|candidate| {
        family.is_none_or(|family| candidate.matched.family.eq_ignore_ascii_case(family))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FcQueryKind {
    List,
    Match,
}

#[cfg(test)]
thread_local! {
    static NATIVE_CANDIDATE_QUERIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static NATIVE_UNSUPPORTED_PATTERNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn fc_query_candidates(
    #[cfg(test)] owner: test_config::QueryOwner<'_>,
    family: Option<&str>,
    query_charset_ranges: &[(u32, u32)],
    any_of_chars: Option<&[u32]>,
    required_char: Option<u32>,
    langs: &[String],
    kind: FcQueryKind,
) -> Vec<ListedFont> {
    #[cfg(test)]
    let access = owner.acquire();
    let Some(query) = candidate_cache::Query::new(
        family,
        query_charset_ranges,
        any_of_chars,
        required_char,
        langs,
        kind,
    ) else {
        return fc_query_candidates_uncached(
            #[cfg(test)]
            access.borrow(),
            family,
            query_charset_ranges,
            any_of_chars,
            required_char,
            langs,
            kind,
        );
    };
    let generation = {
        let mut caches = current_answers(
            #[cfg(test)]
            owner,
        );
        if let Some(answer) = caches.candidate_queries.get(&query) {
            return answer;
        }
        caches.generation()
    };
    // Native enumeration stays outside the cache lock. A catalog change during
    // discovery prevents its old answer from entering the new generation.
    let answer = fc_query_candidates_uncached(
        #[cfg(test)]
        access.borrow(),
        family,
        query_charset_ranges,
        any_of_chars,
        required_char,
        langs,
        kind,
    );
    current_answers(
        #[cfg(test)]
        owner,
    )
    .store_into(generation, |caches| {
        caches.candidate_queries.insert(query, &answer);
    });
    answer
}

fn fc_query_candidates_uncached(
    #[cfg(test)] config: test_config::ConfigBorrow<'_>,
    family: Option<&str>,
    query_charset_ranges: &[(u32, u32)],
    any_of_chars: Option<&[u32]>,
    required_char: Option<u32>,
    langs: &[String],
    kind: FcQueryKind,
) -> Vec<ListedFont> {
    #[cfg(test)]
    NATIVE_CANDIDATE_QUERIES.with(|count| count.set(count.get() + 1));
    #[cfg(test)]
    let native_config = match config.native_ptr() {
        Ok(pointer) => pointer,
        Err(test_config::ConfigAccessError::SystemUnavailable) => return Vec::new(),
    };
    #[cfg(not(test))]
    let native_config = ptr::null_mut();
    #[cfg(not(test))]
    if fontconfig_handle().is_none() {
        return Vec::new();
    }
    let mut candidates = Vec::new();
    let query_langs = if langs.is_empty() {
        vec![None]
    } else {
        langs.iter().map(|lang| Some(lang.as_str())).collect()
    };

    for lang in query_langs {
        let pattern = unsafe { fontconfig_sys::FcPatternCreate() };
        if pattern.is_null() {
            continue;
        }
        let pattern = FcPatternGuard(pattern);
        if let Some(family) = family.filter(|family| !family.is_empty()) {
            let Ok(value) = CString::new(family) else {
                continue;
            };
            let ok = unsafe {
                fontconfig_sys::FcPatternAddString(
                    pattern.0,
                    fontconfig::FC_FAMILY.as_ptr(),
                    value.as_ptr().cast(),
                )
            };
            if ok == 0 {
                continue;
            }
        }
        // Always push `required_char` into `FcPattern`'s `FC_CHARSET` (alongside
        // any registry/script ranges) so Fontconfig filters in C without adding
        // `FC_CHARSET` to `FcObjectSet`. Adding `FC_CHARSET` to `FcObjectSet`
        // changes Fontconfig's `FcListPatternHash` bucket layout and scrambles
        // tie-break order across equal-scoring files in the same family
        // (GH #1036). Only vector `script-representative-chars` (`any_of_chars`)
        // projects `FC_CHARSET` into `FcObjectSet`, matching GNU `ftfont.c:937-938`.
        if let Some(any_of) = any_of_chars
            && any_of.is_empty()
        {
            return Vec::new();
        }
        let required_range = required_char
            .filter(|_| matches!(kind, FcQueryKind::List))
            .map(|ch| (ch, ch));
        let query_charset = if query_charset_ranges.is_empty() && required_range.is_none() {
            None
        } else {
            let charset = unsafe { fontconfig_sys::FcCharSetCreate() };
            if charset.is_null() {
                continue;
            }
            let charset = FcCharSetGuard(charset);
            let mut ok = true;
            for (from, to) in query_charset_ranges.iter().copied().chain(required_range) {
                for codepoint in from.min(to)..=from.max(to) {
                    let added = unsafe {
                        fontconfig_sys::FcCharSetAddChar(
                            charset.0,
                            codepoint as fontconfig_sys::FcChar32,
                        )
                    };
                    if added == 0 {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    break;
                }
            }
            if !ok {
                continue;
            }
            let added = unsafe {
                fontconfig_sys::FcPatternAddCharSet(
                    pattern.0,
                    fontconfig::FC_CHARSET.as_ptr(),
                    charset.0,
                )
            };
            if added == 0 {
                continue;
            }
            Some(charset)
        };
        let query_langset = if let Some(lang) = lang.filter(|lang| !lang.is_empty()) {
            let Ok(lang) = CString::new(lang) else {
                continue;
            };
            let langset = unsafe { fontconfig_sys::FcLangSetCreate() };
            if langset.is_null() {
                continue;
            }
            let langset = FcLangSetGuard(langset);
            let added = unsafe { fontconfig_sys::FcLangSetAdd(langset.0, lang.as_ptr().cast()) };
            if added == 0 {
                continue;
            }
            let added = unsafe {
                fontconfig_sys::FcPatternAddLangSet(
                    pattern.0,
                    fontconfig::FC_LANG.as_ptr(),
                    langset.0,
                )
            };
            if added == 0 {
                continue;
            }
            Some(langset)
        } else {
            None
        };
        let _keep_charset_alive = query_charset;
        let _keep_langset_alive = query_langset;
        if matches!(kind, FcQueryKind::Match) {
            #[cfg(test)]
            if config.apply_defaults(&pattern).is_err() {
                continue;
            }

            // GNU ftfont_match uses this pattern without weight/slant/width
            // fields; Fontconfig supplies its native defaults. Enumeration
            // below deliberately keeps the unsubstituted FcFontList path.
            // SAFETY: live owned pattern and initialized native configuration;
            // a test configuration remains borrowed under its owner mutex.
            if unsafe {
                fontconfig_sys::FcConfigSubstitute(
                    native_config,
                    pattern.0,
                    fontconfig_sys::FcMatchPattern,
                )
            } == 0
            {
                continue;
            }
            unsafe { fontconfig_sys::FcDefaultSubstitute(pattern.0) };
            let mut result = fontconfig_sys::FcResultNoMatch;
            #[cfg(test)]
            FC_MATCH_QUERIES.fetch_add(1, Ordering::Relaxed);
            // SAFETY: configuration and pattern remain live; result is a
            // writable scalar and the returned match is immediately guarded.
            let matched = FcPatternGuard(unsafe {
                fontconfig_sys::FcFontMatch(native_config, pattern.0, &mut result)
            });
            if let Some(candidate) = matched.as_ref().and_then(listed_font_from_raw_pattern) {
                candidates.push(candidate);
            }
            continue;
        }
        // GNU `src/ftfont.c:919-938`: keep the `Metadata`-only `FcObjectSet`
        // unless vector `script-representative-chars` (`any_of_chars`) needs
        // per-pattern `FC_CHARSET` inspection.
        let projection = if any_of_chars.is_some() {
            GnuEntityProjection::MetadataAndCharset
        } else {
            GnuEntityProjection::Metadata
        };
        let Some(object_set) = build_candidate_object_set(projection) else {
            continue;
        };
        // SAFETY: the native configuration, pattern and projection are live;
        // the returned set is immediately owned until all patterns are copied.
        let fontset = unsafe {
            FcFontSetGuard(fontconfig_sys::FcFontList(
                native_config,
                pattern.0,
                object_set.0,
            ))
        };
        let nfont = if fontset.0.is_null() {
            0
        } else {
            // SAFETY: `fontset` owns this non-null `FcFontSet` returned by
            // `FcFontList` until `fontset` drops at the end of this iteration.
            unsafe { (*fontset.0).nfont }
        };
        tracing::trace!(
            family = family.unwrap_or(""),
            lang = lang.unwrap_or(""),
            query_charset_ranges = ?query_charset_ranges,
            required_char,
            nfont,
            "fontconfig raw candidate list"
        );
        let before = candidates.len();

        for candidate_pattern in fontset.patterns() {
            if let Some(any_of) = any_of_chars
                && !raw_pattern_supports_any_char(candidate_pattern, any_of)
            {
                #[cfg(test)]
                NATIVE_UNSUPPORTED_PATTERNS.with(|count| count.set(count.get() + 1));
                continue;
            }
            let Some(candidate) = listed_font_from_raw_pattern(candidate_pattern) else {
                continue;
            };
            candidates.push(candidate);
        }
        tracing::trace!(
            family = family.unwrap_or(""),
            lang = lang.unwrap_or(""),
            query_charset_ranges = ?query_charset_ranges,
            required_char,
            added = candidates.len().saturating_sub(before),
            total = candidates.len(),
            "fontconfig filtered candidate list"
        );
    }
    candidates
}

/// Families in `FcFontSort` order for `family:lang=lang`.
///
/// This is the order `fc-match -s` reports. It is a tie-break only: discovery
/// stays on `FcFontList`, and a missing sort leaves the caller unranked.
pub(crate) fn fc_sorted_families(
    #[cfg(test)] owner: test_config::QueryOwner<'_>,
    family: &str,
    lang: &str,
) -> Vec<String> {
    if family.is_empty() || lang.is_empty() {
        return Vec::new();
    }
    let cache_key = (family.to_owned(), lang.to_owned());
    let generation = {
        let caches = current_answers(
            #[cfg(test)]
            owner,
        );
        if let Some(cached) = caches.sorted_families.get(&cache_key) {
            return cached.clone();
        }
        caches.generation()
    };
    #[cfg(test)]
    let access = owner.acquire();
    #[cfg(test)]
    let config = access.borrow();
    #[cfg(test)]
    let native_config = match config.native_ptr() {
        Ok(pointer) => pointer,
        Err(test_config::ConfigAccessError::SystemUnavailable) => return Vec::new(),
    };
    #[cfg(not(test))]
    let native_config = ptr::null_mut();
    #[cfg(not(test))]
    if fontconfig_handle().is_none() {
        return Vec::new();
    }
    let pattern = unsafe { fontconfig_sys::FcPatternCreate() };
    if pattern.is_null() {
        return Vec::new();
    }
    let pattern = FcPatternGuard(pattern);
    let Ok(family_value) = CString::new(family) else {
        return Vec::new();
    };
    let Ok(lang_value) = CString::new(lang) else {
        return Vec::new();
    };
    let family_ok = unsafe {
        fontconfig_sys::FcPatternAddString(
            pattern.0,
            fontconfig::FC_FAMILY.as_ptr(),
            family_value.as_ptr().cast(),
        )
    };
    if family_ok == 0 {
        return Vec::new();
    }
    // `FC_LANG` is a langset. A string property is rejected, and the sort
    // would then ignore the language the caller asked for.
    let langset = unsafe { fontconfig_sys::FcLangSetCreate() };
    if langset.is_null() {
        return Vec::new();
    }
    let langset = FcLangSetGuard(langset);
    let lang_added = unsafe { fontconfig_sys::FcLangSetAdd(langset.0, lang_value.as_ptr().cast()) };
    if lang_added == 0 {
        return Vec::new();
    }
    let lang_ok = unsafe {
        fontconfig_sys::FcPatternAddLangSet(pattern.0, fontconfig::FC_LANG.as_ptr(), langset.0)
    };
    if lang_ok == 0 {
        return Vec::new();
    }
    #[cfg(test)]
    if config.apply_defaults(&pattern).is_err() {
        return Vec::new();
    }
    if unsafe {
        fontconfig_sys::FcConfigSubstitute(native_config, pattern.0, fontconfig_sys::FcMatchPattern)
    } == 0
    {
        return Vec::new();
    }
    unsafe { fontconfig_sys::FcDefaultSubstitute(pattern.0) };
    let mut result = fontconfig_sys::FcResultNoMatch;
    // SAFETY: the pattern and configuration stay live. A null charset out-param
    // asks Fontconfig not to build the coverage union. trim is false so every
    // family remains in the order `fc-match -s` would print.
    #[cfg(test)]
    FC_SORT_QUERIES.fetch_add(1, Ordering::Relaxed);
    let fontset = unsafe {
        FcFontSetGuard(fontconfig_sys::FcFontSort(
            native_config,
            pattern.0,
            0,
            ptr::null_mut(),
            &mut result,
        ))
    };
    let mut families = Vec::new();
    for pattern in fontset.patterns() {
        let Some(name) = raw_pattern_string(pattern, fontconfig::FC_FAMILY) else {
            continue;
        };
        if families
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(&name))
        {
            continue;
        }
        families.push(name);
    }
    current_answers(
        #[cfg(test)]
        owner,
    )
    .store_into(generation, |caches| {
        caches.sorted_families.insert(cache_key, families.clone());
    });
    families
}

/// Query Fontconfig for the concrete family name matching a canonical generic
/// family, mirroring GNU `ftfont_resolve_generic_family` (`src/ftfont.c:333-364`):
/// sets `FC_FAMILY` and `FC_LANG = "en"` (to avoid locale-dependent generic
/// family drift), then runs `FcConfigSubstitute`, `FcDefaultSubstitute`, and
/// `FcFontMatch`.
fn fc_match_family(generic: &str) -> Option<String> {
    let _fc = fontconfig_handle()?;
    let family = CString::new(generic).ok()?;
    // SAFETY: FcPatternCreate returns an owned pattern released by FcPatternGuard.
    let pattern = FcPatternGuard(unsafe { fontconfig_sys::FcPatternCreate() });
    if pattern.0.is_null() {
        return None;
    }
    // SAFETY: pattern.0 is an exclusively owned live FcPattern and family is NUL-terminated.
    if unsafe {
        fontconfig_sys::FcPatternAddString(
            pattern.0,
            fontconfig::FC_FAMILY.as_ptr(),
            family.as_ptr().cast(),
        )
    } == 0
    {
        return None;
    }
    // SAFETY: FcLangSetCreate returns an owned langset released by FcLangSetGuard.
    let langset = FcLangSetGuard(unsafe { fontconfig_sys::FcLangSetCreate() });
    if langset.0.is_null() {
        return None;
    }
    // SAFETY: langset.0 and pattern.0 are live exclusively owned Fontconfig objects.
    if unsafe { fontconfig_sys::FcLangSetAdd(langset.0, c"en".as_ptr().cast()) } == 0
        || unsafe {
            fontconfig_sys::FcPatternAddLangSet(pattern.0, fontconfig::FC_LANG.as_ptr(), langset.0)
        } == 0
    {
        return None;
    }
    // SAFETY: Fontconfig is initialized via `fontconfig_handle()` and pattern.0 is live.
    if unsafe {
        fontconfig_sys::FcConfigSubstitute(
            ptr::null_mut(),
            pattern.0,
            fontconfig_sys::FcMatchPattern,
        )
    } == 0
    {
        return None;
    }
    unsafe { fontconfig_sys::FcDefaultSubstitute(pattern.0) };
    let mut result = fontconfig_sys::FcResultNoMatch;
    // SAFETY: Fontconfig is initialized, pattern.0 is live, and the returned pattern is guarded.
    let matched = FcPatternGuard(unsafe {
        fontconfig_sys::FcFontMatch(ptr::null_mut(), pattern.0, &mut result)
    });
    let matched = matched.as_ref()?;
    let concrete = raw_pattern_string(matched, fontconfig::FC_FAMILY)?;
    let concrete = concrete.trim();
    (!concrete.is_empty()).then(|| concrete.to_owned())
}

fn family_spacing(#[cfg(test)] owner: test_config::QueryOwner<'_>, family: &str) -> Option<i32> {
    #[cfg(test)]
    let access = owner.acquire();
    let generation = {
        let caches = current_answers(
            #[cfg(test)]
            owner,
        );
        if let Some(cached) = caches.spacing.get(family) {
            return *cached;
        }
        caches.generation()
    };

    #[cfg(test)]
    let spacing = access.borrow().match_spacing(family);
    #[cfg(not(test))]
    let spacing = fontconfig_handle().and_then(|fc| {
        with_matched_family_pattern(fc, family, |matched| {
            matched.get_int(fontconfig::FC_SPACING).ok()
        })
    });

    current_answers(
        #[cfg(test)]
        owner,
    )
    .store_into(generation, |caches| {
        caches.spacing.insert(family.to_string(), spacing);
    });

    spacing
}

pub fn default_subpixel_order() -> FontconfigSubpixelOrder {
    let generation = {
        let caches = current_answers(
            #[cfg(test)]
            test_config::QueryOwner::System,
        );
        if let Some(order) = caches.subpixel_order {
            return order;
        }
        caches.generation()
    };
    let order = query_default_subpixel_order();
    current_answers(
        #[cfg(test)]
        test_config::QueryOwner::System,
    )
    .store_into(generation, |caches| caches.subpixel_order = Some(order));
    order
}

fn query_default_subpixel_order() -> FontconfigSubpixelOrder {
    let Some(fc) = fontconfig_handle() else {
        return FontconfigSubpixelOrder::Unknown;
    };

    let rgba =
        with_matched_family_pattern(fc, "Monospace", |matched| matched.get_int(FC_RGBA).ok());
    match rgba {
        Some(FC_RGBA_NONE) => FontconfigSubpixelOrder::None,
        Some(FC_RGBA_RGB) => FontconfigSubpixelOrder::Rgb,
        Some(FC_RGBA_BGR) => FontconfigSubpixelOrder::Bgr,
        Some(FC_RGBA_VRGB) => FontconfigSubpixelOrder::VRgb,
        Some(FC_RGBA_VBGR) => FontconfigSubpixelOrder::VBgr,
        _ => FontconfigSubpixelOrder::Unknown,
    }
}

#[cfg(test)]
#[path = "fontconfig/tests/fontconfig_test.rs"]
mod tests;
