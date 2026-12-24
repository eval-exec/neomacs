//! Linux native font catalog adapter.
//!
//! Fontconfig mechanics stay behind this module. Shared GNU selection policy,
//! candidate scoring, and exact identity transport live in the parent module.

pub mod family_list;

use super::{
    FontBackend, FontCandidate, FontCandidateQuery, FontCandidateScope, FontCoveragePages,
    FontFamilyName, PlatformFontCandidate, PlatformFontCandidateLocator, PlatformFontMatch,
    PlatformFontMetadata,
};
use neomacs_display_protocol::font::{
    FontBackendKind, FontFileAsset, FontFilePath, ResolvedFontIdentity,
};
use neovm_core::face::FontWidth;
use rustc_hash::FxHashMap;
use std::sync::{Arc, Mutex};

impl PlatformFontCandidate {
    fn from_fontconfig(
        matched: crate::font::fontconfig::FontMatch,
        foundry: Option<String>,
        width: Option<FontWidth>,
        spacing: Option<i32>,
    ) -> Option<Self> {
        let file = matched.file.as_deref()?;
        let weight = matched
            .variation_coords
            .iter()
            .find(|coord| coord.tag() == u32::from_be_bytes(*b"wght"))
            .map(|coord| coord.value().round().clamp(1.0, 1000.0) as u16)
            .or(matched.weight);
        let identity =
            neomacs_display_protocol::font::ResolvedFontIdentity::from_file_with_variations(
                file,
                matched.face_index,
                matched.postscript_name.clone(),
                matched.variation_coords,
            );
        let asset = FontFileAsset::from_identity(&identity)?;
        Some(Self {
            identity,
            locator: PlatformFontCandidateLocator::File(asset),
            metadata: PlatformFontMetadata {
                foundry,
                family: matched.family,
                weight,
                slant: matched.slant,
                width,
                spacing,
                design_metrics: None,
                size: matched.size,
            },
        })
    }
}

#[derive(Clone, Debug)]
struct FinalizedFontconfigFace {
    postscript_name: Option<String>,
    named_instance_variation_coords: Vec<neomacs_display_protocol::font::FontVariationCoord>,
}

/// Fontconfig adapter for native Linux font discovery.
#[derive(Debug, Default)]
pub struct FontconfigBackend {
    catalog: FontconfigCatalog,
    /// Per-backend `FcCharSet` page snapshots for opened/inspected fonts, keyed
    /// by `(file_path, freetype_selector)` (coverage does not depend on
    /// variation coordinates) and cleared on every catalog generation bump.
    opened_charsets: Mutex<FxHashMap<(FontFilePath, u32), Option<Arc<FontCoveragePages>>>>,
    /// Per-backend base candidate lists for named-family queries (independent
    /// of the requested character), cleared on every catalog generation bump.
    family_candidates: Mutex<FxHashMap<(String, Vec<String>), Vec<FontCandidate>>>,
    /// Per-backend FreeType postscript-name & named-instance variation coords
    /// probed by `finalize_match`, keyed by `(file_path, freetype_selector)`
    /// and cleared on every catalog generation bump so repeated face queries
    /// never re-run `FT_Init_FreeType` (`dlsym`) + `FT_New_Face`.
    finalized_faces: Mutex<FxHashMap<(FontFilePath, u32), FinalizedFontconfigFace>>,
    /// Lazy per-backend union of `FC_CHARSET` pages across the catalog, built
    /// only after an unconstrained single-character lookup returns empty so
    /// subsequent uncovered characters skip full-catalog `FcFontList` scans.
    catalog_coverage: Mutex<Option<Arc<FontCoveragePages>>>,
}

impl FontconfigBackend {
    fn finalize_fontconfig_cached(
        &self,
        mut candidate: PlatformFontCandidate,
    ) -> PlatformFontCandidate {
        let Some(file) = candidate.identity.file_path.clone() else {
            return candidate;
        };
        let Some(face_selector) = candidate.identity.freetype_selector() else {
            return candidate;
        };
        let needs_named_coords =
            candidate.identity.variation_coords.is_empty() && (face_selector >> 16) & 0x7fff != 0;
        let needs_ps_name = candidate.identity.postscript_name.is_none();
        if !needs_named_coords && !needs_ps_name {
            return candidate;
        }
        let cached = {
            let guard = self
                .finalized_faces
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get(&(file.clone(), face_selector)).cloned()
        };
        let info = match cached {
            Some(info) => info,
            None => {
                let info = FinalizedFontconfigFace {
                    postscript_name: crate::font::probe::postscript_name(&file, face_selector),
                    named_instance_variation_coords: if (face_selector >> 16) & 0x7fff != 0 {
                        crate::font::probe::named_instance_variation_coords(&file, face_selector)
                    } else {
                        Vec::new()
                    },
                };
                self.finalized_faces
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert((file.clone(), face_selector), info.clone());
                info
            }
        };
        let variation_coords = if needs_named_coords {
            info.named_instance_variation_coords
        } else {
            candidate.identity.variation_coords.as_slice().to_vec()
        };
        let postscript_name = candidate
            .identity
            .postscript_name
            .clone()
            .or(info.postscript_name);
        if let Some(weight) = variation_coords
            .iter()
            .find(|coord| coord.tag() == u32::from_be_bytes(*b"wght"))
            .map(|coord| coord.value().round().clamp(1.0, 1000.0) as u16)
        {
            candidate.metadata.weight = Some(weight);
        }
        candidate.identity =
            neomacs_display_protocol::font::ResolvedFontIdentity::from_file_with_variations(
                &file,
                face_selector,
                postscript_name,
                variation_coords,
            );
        candidate
    }
}

/// Where a backend's catalog and its change publications come from.
#[derive(Debug)]
enum FontconfigCatalog {
    /// The process's Fontconfig configuration under the native monitor.
    System(crate::font::catalog::CatalogObserver),
    /// An immutable test catalog. It never changes and never touches the
    /// process's native catalog or its monitor.
    #[cfg(test)]
    Fixture(crate::font::metrics::test_catalog::NativeCatalogAuthority),
}

impl Default for FontconfigCatalog {
    fn default() -> Self {
        Self::System(crate::font::catalog::CatalogObserver::default())
    }
}

#[cfg(test)]
impl FontconfigBackend {
    pub(crate) fn for_test_catalog(
        authority: crate::font::metrics::test_catalog::NativeCatalogAuthority,
    ) -> Self {
        Self {
            catalog: FontconfigCatalog::Fixture(authority),
            opened_charsets: Mutex::new(FxHashMap::default()),
            family_candidates: Mutex::new(FxHashMap::default()),
            finalized_faces: Mutex::new(FxHashMap::default()),
            catalog_coverage: Mutex::new(None),
        }
    }
}

impl FontconfigBackend {
    fn identity_has_char(&self, identity: &ResolvedFontIdentity, ch: char) -> bool {
        let Some((file, selector)) = identity
            .file_path
            .as_ref()
            .zip(identity.freetype_selector())
        else {
            return false;
        };
        let key = (file.clone(), selector);
        if let Some(cached) = self
            .opened_charsets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .cloned()
        {
            return cached.is_some_and(|pages| pages.has_char(ch));
        }

        let pages = crate::font::fontconfig::fc_charset_for_file_index(
            #[cfg(test)]
            match &self.catalog {
                FontconfigCatalog::System(_) => {
                    crate::font::fontconfig::test_config::QueryOwner::System
                }
                FontconfigCatalog::Fixture(authority) => {
                    crate::font::fontconfig::test_config::QueryOwner::Fixture(authority.config())
                }
            },
            file.as_str(),
            selector,
        )
        .map(Arc::new);
        let covered = pages.as_ref().is_some_and(|pages| pages.has_char(ch));
        self.opened_charsets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, pages);
        covered
    }

    fn catalog_covers_char_if_cached(&self, ch: char) -> Option<bool> {
        self.catalog_coverage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(|pages| pages.has_char(ch))
    }

    fn populate_catalog_coverage_union(&self) {
        if self
            .catalog_coverage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
        {
            return;
        }
        if let Some(pages) = crate::font::fontconfig::fc_catalog_coverage_union(
            #[cfg(test)]
            match &self.catalog {
                FontconfigCatalog::System(_) => {
                    crate::font::fontconfig::test_config::QueryOwner::System
                }
                FontconfigCatalog::Fixture(authority) => {
                    crate::font::fontconfig::test_config::QueryOwner::Fixture(authority.config())
                }
            },
        ) {
            *self
                .catalog_coverage
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(pages));
        }
    }

    fn list_family_base_candidates(
        &self,
        family: &str,
        languages: &[String],
    ) -> Vec<FontCandidate> {
        let key = (family.to_owned(), languages.to_vec());
        if let Some(cached) = self
            .family_candidates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .cloned()
        {
            return cached;
        }
        let candidates: Vec<FontCandidate> = crate::font::fontconfig::fc_list_candidates(
            #[cfg(test)]
            match &self.catalog {
                FontconfigCatalog::System(_) => {
                    crate::font::fontconfig::test_config::QueryOwner::System
                }
                FontconfigCatalog::Fixture(authority) => {
                    crate::font::fontconfig::test_config::QueryOwner::Fixture(authority.config())
                }
            },
            Some(family),
            &[],
            None,
            languages,
        )
        .into_iter()
        .filter_map(|candidate| {
            Some(FontCandidate {
                matched: PlatformFontCandidate::from_fontconfig(
                    candidate.matched,
                    candidate.foundry,
                    candidate.width,
                    candidate.spacing,
                )?,
            })
        })
        .collect();
        self.family_candidates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, candidates.clone());
        candidates
    }
}

impl FontBackend for FontconfigBackend {
    #[cfg(test)]
    fn test_catalog(&self) -> crate::font::metrics::test_catalog::TestFontCatalogSource {
        use crate::font::metrics::test_catalog::TestFontCatalogSource;
        match &self.catalog {
            FontconfigCatalog::System(_) => TestFontCatalogSource::System,
            FontconfigCatalog::Fixture(authority) => {
                TestFontCatalogSource::Fixture(authority.catalog().clone())
            }
        }
    }
    fn match_font_spec(&self, query: &FontCandidateQuery) -> super::FontDriverMatch {
        let matched = crate::font::fontconfig::fc_match_candidate(
            #[cfg(test)]
            match &self.catalog {
                FontconfigCatalog::System(_) => {
                    crate::font::fontconfig::test_config::QueryOwner::System
                }
                FontconfigCatalog::Fixture(authority) => {
                    crate::font::fontconfig::test_config::QueryOwner::Fixture(authority.config())
                }
            },
            query.scope.queried_family(),
            &query.charset_ranges,
            &query.languages,
        )
        .and_then(|candidate| {
            Some(FontCandidate {
                matched: PlatformFontCandidate::from_fontconfig(
                    candidate.matched,
                    candidate.foundry,
                    candidate.width,
                    candidate.spacing,
                )?,
            })
        });
        super::FontDriverMatch::Native(matched)
    }

    fn kind(&self) -> FontBackendKind {
        FontBackendKind::Fontconfig
    }

    /// GNU `ftfont_list_family`: one name per Fontconfig font, duplicates
    /// included.  A frame composes it with its other drivers
    /// (`family_list::compose_frame_family_list`).
    fn list_families(&self) -> Vec<FontFamilyName> {
        crate::font::fontconfig::list_families(
            #[cfg(test)]
            match &self.catalog {
                FontconfigCatalog::System(_) => {
                    crate::font::fontconfig::test_config::QueryOwner::System
                }
                FontconfigCatalog::Fixture(authority) => {
                    crate::font::fontconfig::test_config::QueryOwner::Fixture(authority.config())
                }
            },
        )
    }

    fn resolve_family(&self, family: &str) -> String {
        crate::font::fontconfig::resolve_family(
            #[cfg(test)]
            match &self.catalog {
                FontconfigCatalog::System(_) => {
                    crate::font::fontconfig::test_config::QueryOwner::System
                }
                FontconfigCatalog::Fixture(authority) => {
                    crate::font::fontconfig::test_config::QueryOwner::Fixture(authority.config())
                }
            },
            family,
        )
    }

    fn family_prefers_monospace(&self, family: &str) -> bool {
        crate::font::fontconfig::family_prefers_monospace(
            #[cfg(test)]
            match &self.catalog {
                FontconfigCatalog::System(_) => {
                    crate::font::fontconfig::test_config::QueryOwner::System
                }
                FontconfigCatalog::Fixture(authority) => {
                    crate::font::fontconfig::test_config::QueryOwner::Fixture(authority.config())
                }
            },
            family,
        )
    }

    fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
        // If we already snapshotted the catalog-wide coverage union and proved
        // no font anywhere in the catalog covers `ch`, neither a named family
        // nor an unconstrained fallback query can return any candidate for it.
        if let Some(ch) = query.required.single_char()
            && self.catalog_covers_char_if_cached(ch) == Some(false)
        {
            return Vec::new();
        }
        if let FontCandidateScope::Family(family) = &query.scope
            && query.charset_ranges.is_empty()
            && query.any_of_chars.is_none()
            && let Some(ch) = query.required.single_char()
        {
            return self
                .list_family_base_candidates(family.as_str(), &query.languages)
                .into_iter()
                .filter(|candidate| self.identity_has_char(&candidate.matched.identity, ch))
                .collect();
        }
        let unconstrained_single_char = matches!(
            query.scope,
            FontCandidateScope::All | FontCandidateScope::NativeFallback { .. }
        ) && query.required.single_char().is_some();
        let family = match &query.scope {
            FontCandidateScope::Family(family) => Some(family.as_str()),
            FontCandidateScope::All | FontCandidateScope::NativeFallback { .. } => None,
        };
        let mut charset_ranges = query.charset_ranges.clone();
        if query.required.as_text().is_some() {
            charset_ranges.extend(
                query
                    .required
                    .chars()
                    .map(|ch| (u32::from(ch), u32::from(ch))),
            );
        }
        let results: Vec<FontCandidate> = crate::font::fontconfig::fc_list_candidates_with_any_of(
            #[cfg(test)]
            match &self.catalog {
                FontconfigCatalog::System(_) => {
                    crate::font::fontconfig::test_config::QueryOwner::System
                }
                FontconfigCatalog::Fixture(authority) => {
                    crate::font::fontconfig::test_config::QueryOwner::Fixture(authority.config())
                }
            },
            family,
            &charset_ranges,
            query.any_of_chars.as_deref(),
            query.required.single_char().map(u32::from),
            &query.languages,
        )
        .into_iter()
        .filter_map(|candidate| {
            Some(FontCandidate {
                matched: PlatformFontCandidate::from_fontconfig(
                    candidate.matched,
                    candidate.foundry,
                    candidate.width,
                    candidate.spacing,
                )?,
            })
        })
        .collect();
        if unconstrained_single_char && results.is_empty() {
            self.populate_catalog_coverage_union();
        }
        results
    }

    fn equal_score_sort_ranks(
        &self,
        default_family: &str,
        lang: &str,
        candidates: &[FontCandidate],
    ) -> Vec<Option<u32>> {
        let sorted = crate::font::fontconfig::fc_sorted_families(
            #[cfg(test)]
            match &self.catalog {
                FontconfigCatalog::System(_) => {
                    crate::font::fontconfig::test_config::QueryOwner::System
                }
                FontconfigCatalog::Fixture(authority) => {
                    crate::font::fontconfig::test_config::QueryOwner::Fixture(authority.config())
                }
            },
            default_family,
            lang,
        );
        candidates
            .iter()
            .map(|candidate| {
                sorted
                    .iter()
                    .position(|family| family.eq_ignore_ascii_case(candidate.matched.family()))
                    .map(|index| u32::try_from(index).unwrap_or(u32::MAX))
            })
            .collect()
    }

    fn charless_discovery(&self) -> super::CharlessDiscovery {
        super::CharlessDiscovery::Full
    }

    fn opened_font_has_char(&self, matched: &PlatformFontMatch, ch: char) -> bool {
        self.identity_has_char(&matched.identity, ch)
    }

    fn catalog_known_uncovered_char(&self, ch: char) -> bool {
        self.catalog_covers_char_if_cached(ch) == Some(false)
    }

    fn finalize_match(&self, matched: PlatformFontCandidate) -> Option<PlatformFontMatch> {
        self.finalize_fontconfig_cached(matched).into_file_match()
    }

    /// Drop this backend's lookups. The process-wide Fontconfig answers are
    /// not this backend's: they retire when the native catalog publishes, so
    /// a service-local reset (display identity, symbol policy, worker
    /// install) keeps them.
    fn advance_catalog_generation(&mut self) {
        self.opened_charsets
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.family_candidates
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.finalized_faces
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        *self
            .catalog_coverage
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        match &mut self.catalog {
            FontconfigCatalog::System(observer) => observer.poll(),
            #[cfg(test)]
            FontconfigCatalog::Fixture(_) => crate::font::catalog::FontCatalogChange::Unchanged,
        }
    }

    fn force_refresh_catalog(&mut self) -> crate::font::catalog::FontCatalogChange {
        let change = match &mut self.catalog {
            FontconfigCatalog::System(observer) => observer.refresh(),
            // A fixture publishes nothing, so its forced refresh drops its
            // answers directly.
            #[cfg(test)]
            FontconfigCatalog::Fixture(authority) => {
                crate::font::fontconfig::invalidate_catalog_caches(
                    crate::font::fontconfig::test_config::QueryOwner::Fixture(authority.config()),
                );
                crate::font::catalog::FontCatalogChange::Changed
            }
        };
        self.advance_catalog_generation();
        change
    }

    fn published_catalog_generation(&self) -> u64 {
        match &self.catalog {
            FontconfigCatalog::System(observer) => observer.publication().get(),
            // A fixture has no shared counter: each of its changes is its own
            // process-wide event.
            #[cfg(test)]
            FontconfigCatalog::Fixture(_) => 0,
        }
    }
}
