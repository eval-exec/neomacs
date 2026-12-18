//! Built-candidate cache shared by the native catalog backends.
//!
//! CoreText and DirectWrite enumerate their whole catalog for a listing; the
//! slice is keyed by the query fields enumeration reads and cleared on every
//! catalog generation, so repeated listings reuse it as GNU's per-driver font
//! cache does (`font_list_entities`, `src/font.c`).

use super::{FontCandidate, FontCandidateQuery, FontCandidateScope, RequiredFontCoverage};
use crate::lru_cache::BoundedLruCache;
use std::sync::Arc;

pub(super) const MAX_ANY_CANDIDATE_CACHE_ENTRIES: usize = 256;
pub(super) const MAX_CANDIDATE_CACHE_ENTRIES: usize = 2048;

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

/// Owned key for a backend's built-candidate cache and enumeration leaf.
/// `FontCandidateQuery` carries layout/scoring fields (`requested_weight`,
/// `requested_slant`, `requested_width`, `direction`) that catalog enumeration
/// never reads; passing this narrower key into the enumeration leaf guarantees
/// by construction that a cached slice cannot depend on unkeyed fields.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct CandidateQueryKey {
    pub(super) scope: CandidateScopeKey,
    pub(super) required: CandidateRequiredKey,
    pub(super) charset_ranges: Vec<(u32, u32)>,
    pub(super) any_of_chars: Option<Vec<u32>>,
    pub(super) languages: Vec<String>,
}

impl CandidateQueryKey {
    pub(super) fn of(query: &FontCandidateQuery) -> Self {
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

/// Generation-scoped cache for a native backend's built candidate slices.
///
/// Whole-catalog / face-policy (`RequiredFontCoverage::Any`) entries are
/// bounded independently (`MAX_ANY_CANDIDATE_CACHE_ENTRIES`) from high-churn
/// per-character fallback queries (`MAX_CANDIDATE_CACHE_ENTRIES`), both using
/// O(1) LRU eviction via [`BoundedLruCache`], so per-character churn cannot
/// displace expensive `Any` entries while synthetic language lists remain
/// bounded.
#[derive(Debug)]
pub(super) struct CandidateCache {
    pub(super) any: BoundedLruCache<CandidateQueryKey, Arc<[FontCandidate]>>,
    pub(super) specific: BoundedLruCache<CandidateQueryKey, Arc<[FontCandidate]>>,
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
    pub(super) fn get(&mut self, key: &CandidateQueryKey) -> Option<&Arc<[FontCandidate]>> {
        match key.required {
            CandidateRequiredKey::Any => self.any.get(key),
            CandidateRequiredKey::Character(_) | CandidateRequiredKey::Text(_) => {
                self.specific.get(key)
            }
        }
    }

    pub(super) fn insert(&mut self, key: CandidateQueryKey, value: Arc<[FontCandidate]>) {
        match key.required {
            CandidateRequiredKey::Any => {
                self.any.insert(key, value);
            }
            CandidateRequiredKey::Character(_) | CandidateRequiredKey::Text(_) => {
                self.specific.insert(key, value);
            }
        }
    }

    pub(super) fn clear(&mut self) {
        self.any.clear();
        self.specific.clear();
    }
}
