//! Bounded admitted queries over owner-shared, immutable native font policy.
use super::*;
use neovm_core::emacs_core::font::{
    FontFamilyCaptureError, FrozenFontFamilies, capture_alternative_font_families,
};
use neovm_core::emacs_core::fontset::{
    CapturedFontsetChain, FontSelectionRevision, FontsetCaptureError, FontsetRenderingEntry,
    FontsetRenderingSpec, capture_fontset_chain,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FrozenCharacterPolicies {
    pub(super) generation: FontSelectionRevision,
    queries: HashMap<CharCacheKey, FrozenCharacterQuery>,
    /// Evaluator-captured alternative-family lists for face primary resolution
    /// on worker threads, so background layout never reads live
    /// `ALTERNATIVE_FONT_FAMILY_ALIST`.
    primary_families: HashMap<String, FrozenFontFamilies>,
    bytes: usize,
}

/// Chain and inherited-family storage belong to the mutation authority. A page
/// keeps references, and native resolution visits only the necessary prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FrozenCharacterQuery {
    chain: CapturedFontsetChain,
    inherited: FrozenFontFamilies,
}

pub(super) struct WorkerPolicy {
    pub policies: Arc<FrozenCharacterPolicies>,
    missing: AtomicBool,
    pub(super) admitted_queries: HashSet<CharCacheKey>,
}

impl WorkerPolicy {
    pub(super) fn mark_missing(&self) {
        self.missing.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FontPolicyCaptureError {
    Unsupported,
    Budget,
    Changed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FontPolicyMergeError {
    Changed,
    Budget,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct WorkerFontsetPolicyRequest<'a> {
    pub(crate) family: &'a str,
    pub(crate) foundry: Option<&'a str>,
    pub(crate) fontset_name: Option<&'a str>,
    pub(crate) ch: char,
    pub(crate) weight: u16,
    pub(crate) slant: FontSlant,
    pub(crate) width: FontWidth,
    pub(crate) size: FontSelectionSize,
    pub(crate) fontset: crate::font::fallback_order::FaceFontsetId,
}

impl FrozenCharacterPolicies {
    /// Join only policies captured under the same authority. Duplicate queries
    /// must carry identical owner references; the worker never consults Lisp.
    pub(crate) fn merged(
        &self,
        other: &Self,
        query_limit: usize,
    ) -> Result<Self, FontPolicyMergeError> {
        if self.generation != other.generation {
            return Err(FontPolicyMergeError::Changed);
        }
        let mut queries = self.queries.clone();
        for (key, query) in &other.queries {
            match queries.entry(key.clone()) {
                std::collections::hash_map::Entry::Occupied(entry) => {
                    if entry.get() != query {
                        return Err(FontPolicyMergeError::Changed);
                    }
                }
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(query.clone());
                }
            }
            if queries.len() > query_limit {
                return Err(FontPolicyMergeError::Budget);
            }
        }
        if queries.len() > query_limit {
            return Err(FontPolicyMergeError::Budget);
        }
        let mut primary_families = self.primary_families.clone();
        for (family, inherited) in &other.primary_families {
            match primary_families.entry(family.clone()) {
                std::collections::hash_map::Entry::Occupied(entry) => {
                    if entry.get() != inherited {
                        return Err(FontPolicyMergeError::Changed);
                    }
                }
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(inherited.clone());
                }
            }
        }
        let bytes = queries
            .keys()
            .try_fold(std::mem::size_of::<Self>(), |bytes, key| {
                bytes.checked_add(Self::query_bytes(
                    &key.family,
                    key.foundry.as_deref(),
                    key.fontset_name.as_deref(),
                )?)
            })
            .and_then(|bytes| {
                primary_families.keys().try_fold(bytes, |bytes, family| {
                    bytes.checked_add(Self::primary_family_bytes(family)?)
                })
            })
            .ok_or(FontPolicyMergeError::Budget)?;
        Ok(Self {
            generation: self.generation,
            queries,
            primary_families,
            bytes,
        })
    }

    #[cfg(test)]
    pub(crate) fn capture(
        requests: &[(&str, char, u16, bool, FontSelectionSize)],
        max_bytes: usize,
    ) -> Result<Self, FontPolicyCaptureError> {
        let stamped: Vec<_> = requests
            .iter()
            .copied()
            .map(|(family, ch, weight, italic, size)| {
                (
                    family,
                    ch,
                    weight,
                    italic,
                    size,
                    crate::font::fallback_order::FaceFontsetId::default(),
                )
            })
            .collect();
        Self::capture_for_fontsets(&stamped, max_bytes)
    }

    #[cfg(test)]
    pub(crate) fn capture_for_fontsets(
        requests: &[(
            &str,
            char,
            u16,
            bool,
            FontSelectionSize,
            crate::font::fallback_order::FaceFontsetId,
        )],
        max_bytes: usize,
    ) -> Result<Self, FontPolicyCaptureError> {
        let styled: Vec<_> = requests
            .iter()
            .map(|&(family, ch, weight, italic, size, fontset)| {
                let slant = if italic {
                    FontSlant::Italic
                } else {
                    FontSlant::Normal
                };
                WorkerFontsetPolicyRequest {
                    family,
                    foundry: None,
                    fontset_name: None,
                    ch,
                    weight,
                    slant,
                    width: FontWidth::Normal,
                    size,
                    fontset,
                }
            })
            .collect();
        Self::capture_for_fontsets_and_primary_families(&[], &styled, max_bytes)
    }

    pub(crate) fn capture_for_fontsets_and_primary_families(
        face_families: &[&str],
        requests: &[WorkerFontsetPolicyRequest<'_>],
        max_bytes: usize,
    ) -> Result<Self, FontPolicyCaptureError> {
        let generation = FontSelectionRevision::try_from(fontset_generation())
            .map_err(map_fontset_capture_error)?;
        let mut snapshot = Self {
            generation,
            queries: HashMap::default(),
            primary_families: HashMap::default(),
            bytes: std::mem::size_of::<Self>(),
        };
        for &family in face_families {
            if snapshot.primary_families.contains_key(family) {
                continue;
            }
            let family_bytes =
                Self::primary_family_bytes(family).ok_or(FontPolicyCaptureError::Budget)?;
            let bytes = snapshot
                .bytes
                .checked_add(family_bytes)
                .ok_or(FontPolicyCaptureError::Budget)?;
            if bytes > max_bytes {
                return Err(FontPolicyCaptureError::Budget);
            }
            let inherited =
                capture_alternative_font_families(family).map_err(|error| match error {
                    FontFamilyCaptureError::Unavailable => FontPolicyCaptureError::Unsupported,
                })?;
            snapshot.bytes = bytes;
            snapshot
                .primary_families
                .insert(family.to_owned(), inherited);
        }
        for &WorkerFontsetPolicyRequest {
            family,
            foundry,
            fontset_name,
            ch,
            weight,
            slant,
            width,
            size,
            fontset,
        } in requests
        {
            if ch.is_ascii() {
                continue;
            }
            let foundry = foundry.filter(|value| !value.is_empty());
            let fontset_name = normalize_fontset_name(fontset_name);
            let query_bytes = Self::query_bytes(family, foundry, fontset_name)
                .ok_or(FontPolicyCaptureError::Budget)?;
            if std::mem::size_of::<Self>()
                .checked_add(query_bytes)
                .ok_or(FontPolicyCaptureError::Budget)?
                > max_bytes
            {
                return Err(FontPolicyCaptureError::Budget);
            }
            let key = CharCacheKey {
                fontset,
                fontset_name: fontset_name.map(str::to_owned),
                family: family.to_owned(),
                foundry: foundry.map(str::to_owned),
                ch,
                weight,
                slant: slant.gnu_numeric(),
                width: width.gnu_numeric(),
                fontset_generation: generation.get(),
                size,
            };
            if snapshot.queries.contains_key(&key) {
                continue;
            }
            if snapshot.queries.len() >= 128 {
                return Err(FontPolicyCaptureError::Budget);
            }
            let bytes = snapshot
                .bytes
                .checked_add(query_bytes)
                .ok_or(FontPolicyCaptureError::Budget)?;
            if bytes > max_bytes {
                return Err(FontPolicyCaptureError::Budget);
            }
            let chain =
                capture_fontset_chain(fontset_name, ch).map_err(map_fontset_capture_error)?;
            if chain.revision() != generation {
                return Err(FontPolicyCaptureError::Changed);
            }
            let inherited =
                capture_alternative_font_families(family).map_err(|error| match error {
                    FontFamilyCaptureError::Unavailable => FontPolicyCaptureError::Unsupported,
                })?;
            snapshot.bytes = bytes;
            snapshot
                .queries
                .insert(key, FrozenCharacterQuery { chain, inherited });
        }
        if fontset_generation() != generation.get() {
            return Err(FontPolicyCaptureError::Changed);
        }
        if snapshot.bytes > max_bytes {
            return Err(FontPolicyCaptureError::Budget);
        }
        Ok(snapshot)
    }

    /// Charge page-owned query headers and spelling storage. Shared fontset and
    /// family-alternative chains are allocated/accounted at their owning policy,
    /// rather than copied and charged again for each character/page admission.
    fn query_bytes(
        family: &str,
        foundry: Option<&str>,
        fontset_name: Option<&str>,
    ) -> Option<usize> {
        std::mem::size_of::<CharCacheKey>()
            .checked_add(std::mem::size_of::<FrozenCharacterQuery>())?
            .checked_add(std::mem::size_of::<Arc<str>>())?
            // Conservatively reserve a second request-family spelling for its
            // transient native-query materialization at resolution time.
            .checked_add(family.len().checked_mul(2)?)?
            .checked_add(foundry.map_or(0, str::len))?
            .checked_add(fontset_name.map_or(0, str::len))
    }

    fn primary_family_bytes(family: &str) -> Option<usize> {
        std::mem::size_of::<String>()
            .checked_add(std::mem::size_of::<FrozenFontFamilies>())?
            .checked_add(family.len())
    }

    pub(super) fn primary_family(&self, family: &str) -> Option<&FrozenFontFamilies> {
        self.primary_families.get(family)
    }

    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }
    pub(crate) fn query_count(&self) -> usize {
        self.queries.len()
    }
}

fn map_fontset_capture_error(error: FontsetCaptureError) -> FontPolicyCaptureError {
    match error {
        FontsetCaptureError::Unavailable | FontsetCaptureError::MissingDefault => {
            FontPolicyCaptureError::Unsupported
        }
        FontsetCaptureError::InvalidRevision => FontPolicyCaptureError::Changed,
    }
}

/// Validate the legacy numeric cache-key boundary once per native resolution.
struct WorkerFontStyle {
    slant: FontSlant,
    width: FontWidth,
}

impl WorkerFontStyle {
    fn from_key(key: &CharCacheKey) -> Option<Self> {
        Some(Self {
            slant: FontSlant::from_gnu_numeric(key.slant)?,
            width: FontWidth::from_gnu_numeric(key.width)?,
        })
    }
}

impl CapturedCharacterPolicy {
    /// Canonical per-visited-entry materialization, also used for the final
    /// unconstrained native fallback. No symbol/evaluator lookup is permitted.
    fn from_rendering_spec(
        key: &CharCacheKey,
        inherited: &FrozenFontFamilies,
        style: &WorkerFontStyle,
        spec: &FontsetRenderingSpec,
        point_dpi: f32,
    ) -> Self {
        let families = match &spec.family {
            Some(family) => CapturedFontFamilyPolicy::Explicit(family.to_string()),
            None => CapturedFontFamilyPolicy::Inherited(inherited.clone()),
        };
        let mut policy = Self {
            requested_family: key.family.clone(),
            foundry: key.foundry.clone(),
            ch: key.ch,
            families,
            charset_ranges: Vec::new(),
            languages: Vec::new(),
            weight: key.weight,
            slant: style.slant,
            width: style.width,
            size: key.size,
            otf: None,
        }
        .with_spec(spec.into());
        policy.size = super::fontset_entry_open_size(key.size, spec.size, point_dpi);
        policy
    }
}

impl FontResolver {
    /// Bound distinct admitted queries, including primary-font selections
    /// that populate measurement caches without entering native fallback.
    /// Repeated requests consume no additional working-set capacity.
    pub(crate) fn worker_policy_fits_cache(
        &self,
        policy: &FrozenCharacterPolicies,
        limit: usize,
    ) -> bool {
        let Some(current) = &self.worker_policy else {
            return policy.queries.len() <= limit;
        };
        current.admitted_queries.len().saturating_add(
            policy
                .queries
                .keys()
                .filter(|key| !current.admitted_queries.contains(*key))
                .count(),
        ) <= limit
    }

    pub(crate) fn install_worker_policy(&mut self, policies: Arc<FrozenCharacterPolicies>) {
        let mut admitted_queries = self
            .worker_policy
            .take()
            .map(|previous| previous.admitted_queries)
            .unwrap_or_default();
        admitted_queries.extend(policies.queries.keys().cloned());
        self.worker_policy = Some(WorkerPolicy {
            policies,
            missing: AtomicBool::new(false),
            admitted_queries,
        });
    }
    pub(crate) fn worker_policy_missing(&self) -> bool {
        self.worker_policy
            .as_ref()
            .is_some_and(|policy| policy.missing.load(Ordering::Relaxed))
    }
    pub(super) fn resolve_worker_character(
        &self,
        mut key: CharCacheKey,
    ) -> super::CharacterResolution {
        let Some(state) = self.worker_policy.as_ref() else {
            return super::CharacterResolution::none();
        };
        key.fontset_generation = state.policies.generation.get();
        let Some(query) = state.policies.queries.get(&key) else {
            state.missing.store(true, Ordering::Relaxed);
            return super::CharacterResolution::none();
        };
        let Some(style) = WorkerFontStyle::from_key(&key) else {
            return super::CharacterResolution::none();
        };
        let base_order_key = crate::font::fallback_order::FallbackOrderKey {
            fontset: key.fontset,
            fontset_name: key.fontset_name.clone(),
            default_fallback: false,
            family: key.family.clone(),
            weight: key.weight,
            slant: key.slant,
            width: key.width,
            size: Some(key.size),
            fontset_generation: key.fontset_generation,
        };
        if let Some(cached) = self.cached_character(&key) {
            return cached;
        }
        let (selected, fallback, opened_px) =
            self.resolve_frozen_query(&key, query, &style, &base_order_key);
        let open_layout_px = selected.as_ref().and(opened_px);
        self.store_character(key, fallback.clone(), selected.clone(), opened_px);
        super::CharacterResolution {
            font: selected,
            fallback,
            open_layout_px,
        }
    }

    /// Four-stage GNU `fontset_font` resolution over the captured chain,
    /// reordering only each fallback group on a successful open.
    fn resolve_frozen_query(
        &self,
        key: &CharCacheKey,
        query: &FrozenCharacterQuery,
        style: &WorkerFontStyle,
        base_order_key: &crate::font::fallback_order::FallbackOrderKey,
    ) -> (
        Option<PlatformFontMatch>,
        Option<crate::font::fallback_order::FallbackAnswerStamp>,
        Option<f32>,
    ) {
        let prefer_monospace = self.family_prefers_monospace(&key.family);
        // Apply the exact same GNU `reorder_font_vector` ASCII-font promotion
        // as canonical `resolve_character`, gated on whether any captured stage
        // has a penalized entry that promotion can move.
        let groups = if query.chain.needs_ascii_font_for_reordering() {
            let ascii_font = self.resolve_face_policy(
                &CapturedFontFamilyPolicy::Inherited(query.inherited.clone()),
                key.foundry.as_deref(),
                key.weight,
                style.slant,
                style.width,
                key.size,
            );
            if let Some(ascii) = ascii_font.as_ref() {
                query.chain.rendering_stage_groups_matching(&|spec| {
                    self.ascii_font_matches_stored_spec(ascii, key.size, spec)
                })
            } else {
                query.chain.rendering_stage_groups()
            }
        } else {
            query.chain.rendering_stage_groups()
        };
        let mut base_allows_fallback = true;
        let mut default_allows_fallback = true;

        for (_, entry) in groups.base_specific {
            match entry {
                FontsetRenderingEntry::ExplicitNone => {
                    base_allows_fallback = false;
                    break;
                }
                FontsetRenderingEntry::Font(spec) => {
                    if let Some((font, opened_px)) =
                        self.open_rendering_entry(key, query, style, &spec, prefer_monospace)
                    {
                        return (Some(font), None, opened_px);
                    }
                }
            }
        }
        if groups.has_separate_default {
            for (_, entry) in groups.default_specific {
                match entry {
                    FontsetRenderingEntry::ExplicitNone => {
                        default_allows_fallback = false;
                        break;
                    }
                    FontsetRenderingEntry::Font(spec) => {
                        if let Some((font, opened_px)) =
                            self.open_rendering_entry(key, query, style, &spec, prefer_monospace)
                        {
                            return (Some(font), None, opened_px);
                        }
                    }
                }
            }
        }
        if base_allows_fallback {
            let ordered = order_fallback_pairs(base_order_key, groups.base_fallback);
            for (spec, entry) in ordered {
                match entry {
                    FontsetRenderingEntry::ExplicitNone => {
                        base_allows_fallback = false;
                        break;
                    }
                    FontsetRenderingEntry::Font(rendering) => {
                        if let Some((font, opened_px)) = self.open_rendering_entry(
                            key,
                            query,
                            style,
                            &rendering,
                            prefer_monospace,
                        ) {
                            let generation = crate::font::fallback_order::promote_fallback(
                                base_order_key,
                                &spec,
                            );
                            return (
                                Some(font),
                                Some(crate::font::fallback_order::FallbackAnswerStamp {
                                    order_key: base_order_key.clone(),
                                    winner: spec,
                                    generation,
                                }),
                                opened_px,
                            );
                        }
                    }
                }
            }
        }
        if groups.has_separate_default && default_allows_fallback {
            let default_order_key = crate::font::fallback_order::FallbackOrderKey {
                default_fallback: true,
                ..base_order_key.clone()
            };
            let ordered = order_fallback_pairs(&default_order_key, groups.default_fallback);
            for (spec, entry) in ordered {
                match entry {
                    FontsetRenderingEntry::ExplicitNone => {
                        default_allows_fallback = false;
                        break;
                    }
                    FontsetRenderingEntry::Font(rendering) => {
                        if let Some((font, opened_px)) = self.open_rendering_entry(
                            key,
                            query,
                            style,
                            &rendering,
                            prefer_monospace,
                        ) {
                            let generation = crate::font::fallback_order::promote_fallback(
                                &default_order_key,
                                &spec,
                            );
                            return (
                                Some(font),
                                Some(crate::font::fallback_order::FallbackAnswerStamp {
                                    order_key: default_order_key,
                                    winner: spec,
                                    generation,
                                }),
                                opened_px,
                            );
                        }
                    }
                }
            }
        }
        let allow_generic_fallback = if groups.has_separate_default {
            default_allows_fallback
        } else {
            base_allows_fallback
        };
        if !allow_generic_fallback {
            return (None, None, None);
        }
        let fallback = FontsetRenderingSpec {
            size: None,
            family: None,
            registry: None,
            lang: None,
            weight: None,
            slant: None,
            width: None,
            otf: None,
        };
        match self.open_rendering_entry(key, query, style, &fallback, prefer_monospace) {
            Some((font, opened_px)) => (Some(font), None, opened_px),
            None => (None, None, None),
        }
    }

    fn open_rendering_entry(
        &self,
        key: &CharCacheKey,
        query: &FrozenCharacterQuery,
        style: &WorkerFontStyle,
        spec: &FontsetRenderingSpec,
        prefer_monospace: bool,
    ) -> Option<(PlatformFontMatch, Option<f32>)> {
        let policy = CapturedCharacterPolicy::from_rendering_spec(
            key,
            &query.inherited,
            style,
            spec,
            self.point_dpi(),
        );
        let opened_px = (policy.size != key.size).then_some(policy.size.layout_px());
        self.resolve_spec(policy, prefer_monospace, key.fontset_generation)
            .and_then(|resolution| self.finish_character_resolution(Some(resolution)))
            .map(|font| (font, opened_px))
    }
}

fn order_fallback_pairs(
    key: &crate::font::fallback_order::FallbackOrderKey,
    pairs: Vec<(FontSpecEntry, FontsetRenderingEntry)>,
) -> Vec<(FontSpecEntry, FontsetRenderingEntry)> {
    let specs = pairs.iter().map(|(spec, _)| spec.clone()).collect();
    let ordered = crate::font::fallback_order::order_fallback_group(key, specs);
    let mut remaining = pairs;
    let mut out = Vec::with_capacity(ordered.len());
    for spec in ordered {
        if let Some(index) = remaining.iter().position(|(entry, _)| entry == &spec) {
            out.push(remaining.remove(index));
        }
    }
    out
}

#[cfg(test)]
#[path = "tests/worker_policy_cache_budget_test.rs"]
mod cache_budget_tests;

#[cfg(test)]
#[path = "tests/worker_policy_shared_chain_test.rs"]
mod shared_chain_tests;

#[cfg(test)]
#[path = "tests/worker_policy_chain_test.rs"]
mod chain_tests;
