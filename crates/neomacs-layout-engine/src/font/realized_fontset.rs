//! First-class realized fontset state matching GNU `src/fontset.c`.
//!
//! GNU attaches one realized fontset to each realized ASCII face (`face->fontset`),
//! holding per-`FONT-DEF` `RFONT-DEF` entries that cache opened font objects (or an
//! unavailable marker) and resolve non-ASCII characters in two phases
//! (`fontset_find_font`, `src/fontset.c:643-752`):
//!
//! 1. **Phase 1 (`c = -1` / charless):** try `font_find_for_lface(..., spec, -1)`,
//!    open and cache the winner on the `RFONT-DEF`, and check `font_has_char`.
//!    Using the charless `Metadata` listing here guarantees that an ASCII face font
//!    and a non-ASCII lookup against the same family observe the exact same native
//!    entity order (fixing GH #1036's Latin/Cyrillic file split).
//! 2. **Reuse:** for subsequent characters on the same `(realized face, FONT-DEF)`,
//!    scan already-opened fonts in open order via `opened_font_has_char` in O(1).
//! 3. **Phase 2 (`c = ch`):** only when no already-opened font covers `ch`, query
//!    `font_find_for_lface(..., spec, ch)`, open the match, and append it to that
//!    `FONT-DEF`'s realized list.
//!
//! Both canonical main-thread resolution and detached layout-worker resolution share
//! this exact 4-stage walk and realized-fontset state machine.

use super::fallback_order::{
    FaceFontsetId, FallbackAnswerStamp, FallbackEntryKey, FallbackOrderKey, order_fallback_group,
    promote_fallback_with_font,
};
use super::policy::{
    CapturedFontFamilyPolicy, FontPolicySpec, FontsetSpecQueryPolicy, GnuFontPolicy,
};
use super::resolver::{
    CapturedCharacterPolicy, CatalogPass, CharacterResolution, FontResolver,
    fontset_entry_open_size,
};
use crate::font_backend::{
    CharlessDiscovery, FontSelectionSize, PlatformFontMatch, RequiredFontCoverage,
};
use neovm_core::emacs_core::fontset::{
    CapturedFontsetStageGroups, FontSpecEntry, FontsetRenderingEntry, FontsetRenderingGroups,
    FontsetRenderingSpec, OpenedFontsetFonts, RealizedFontGroupScope, StoredFontSpec,
    native_font_name, repertory_charset_matches,
};
use neovm_core::emacs_core::intern::SymId;
use neovm_core::face::{FontSlant, FontWidth};
use rustc_hash::FxHashMap as HashMap;
use std::sync::{Arc, Mutex};

/// Identity of one realized fontset attached to a realized face.
///
/// Mirrors GNU's per-ASCII-face realized fontset (`face->fontset`, freed on face
/// epoch / frame disposal and invalidated by `fontset_generation`).
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub(crate) struct RealizedFontsetKey {
    pub(crate) fontset: FaceFontsetId,
    pub(crate) fontset_name: Option<String>,
    pub(crate) family: String,
    pub(crate) foundry: Option<String>,
    pub(crate) weight: u16,
    pub(crate) slant: u16,
    pub(crate) width: u16,
    pub(crate) size: FontSelectionSize,
    pub(crate) fontset_generation: u64,
}

/// Complete identity of one `FONT-DEF` inside a [`RealizedFontsetKey`].
///
/// Unlike the legacy `OpenedFallbackKey`, every native-selection property
/// (`family`, `registry`, `lang`, `script`, style overrides, `:otf`, `:size`)
/// plus the owning font-group scope is retained so independent groups and
/// distinct fontset entries never collide on opened-font reuse.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub(crate) struct RealizedFontDefKey {
    group: RealizedFontGroupScope,
    repertory_charset: Option<SymId>,
    spec: FontsetRenderingSpec,
}

impl RealizedFontDefKey {
    pub(crate) fn from_rendering_spec(
        group: RealizedFontGroupScope,
        spec: &FontsetRenderingSpec,
        repertory_charset: Option<SymId>,
    ) -> Self {
        Self {
            group,
            repertory_charset,
            spec: spec.clone(),
        }
    }
}

/// One font opened for a `FONT-DEF`, paired with the effective layout pixel
/// size override it was opened at:
/// - Phase 1 (`src/fontset.c:668-669`) passes `FONT_DEF_SPEC` → `Some(spec_px)` when `:size` overrides face height.
/// - Phase 2 (`src/fontset.c:714-715`) passes `Qnil` → `None` (face size for scalable fonts).
#[derive(Clone, Debug)]
pub(crate) struct RealizedOpenedFont {
    pub(crate) matched: PlatformFontMatch,
    pub(crate) open_layout_px: Option<f32>,
}

/// Realized state of one `FONT-DEF` inside a realized fontset.
///
/// Mirrors GNU's per-`FONT-DEF` `RFONT-DEF` slots (`src/fontset.c:643-731`).
#[derive(Clone, Debug, Default)]
pub(crate) enum RealizedFontDefState {
    #[default]
    Unopened,
    /// Phase 1 (`c = None`) proved no candidate exists for this `FONT-DEF`
    /// (GNU `RFONT_DEF_FACE == -1`, `src/fontset.c:662-666`).
    Unavailable,
    /// Fonts opened for this `FONT-DEF` in search order: index 0 is the Phase 1
    /// (`c = None`) primary open when one succeeded, followed by any Phase 2
    /// (`c = Some(ch)`) per-character opens (`src/fontset.c:681-730`). In
    /// fallback groups, the winning font is promoted to index 0 (`src/fontset.c:741-750`).
    Opened(Vec<RealizedOpenedFont>),
}

/// Table of realized fontsets owned by a [`FontResolver`].
#[derive(Default)]
pub(crate) struct RealizedFontsetTable {
    fontsets: Mutex<HashMap<RealizedFontsetKey, HashMap<RealizedFontDefKey, RealizedFontDefState>>>,
}

impl RealizedFontsetTable {
    pub(crate) fn state(
        &self,
        fontset_key: &RealizedFontsetKey,
        def_key: &RealizedFontDefKey,
    ) -> RealizedFontDefState {
        let Ok(guard) = self.fontsets.lock() else {
            return RealizedFontDefState::Unopened;
        };
        guard
            .get(fontset_key)
            .and_then(|defs| defs.get(def_key))
            .cloned()
            .unwrap_or(RealizedFontDefState::Unopened)
    }

    pub(crate) fn record_unavailable(
        &self,
        fontset_key: &RealizedFontsetKey,
        def_key: RealizedFontDefKey,
    ) {
        let Ok(mut guard) = self.fontsets.lock() else {
            return;
        };
        guard
            .entry(fontset_key.clone())
            .or_default()
            .insert(def_key, RealizedFontDefState::Unavailable);
    }

    pub(crate) fn record_phase1_empty_inherited(
        &self,
        fontset_key: &RealizedFontsetKey,
        def_key: RealizedFontDefKey,
    ) {
        let Ok(mut guard) = self.fontsets.lock() else {
            return;
        };
        guard
            .entry(fontset_key.clone())
            .or_default()
            .entry(def_key)
            .or_insert_with(|| RealizedFontDefState::Opened(Vec::new()));
    }

    pub(crate) fn record_opened(
        &self,
        fontset_key: &RealizedFontsetKey,
        def_key: RealizedFontDefKey,
        opened: RealizedOpenedFont,
    ) {
        let Ok(mut guard) = self.fontsets.lock() else {
            return;
        };
        let defs = guard.entry(fontset_key.clone()).or_default();
        match defs.get_mut(&def_key) {
            Some(RealizedFontDefState::Opened(fonts)) => {
                if !fonts
                    .iter()
                    .any(|existing| existing.matched.identity == opened.matched.identity)
                {
                    fonts.push(opened);
                }
            }
            _ => {
                defs.insert(def_key, RealizedFontDefState::Opened(vec![opened]));
            }
        }
    }

    /// GNU `fontset_find_font` (`src/fontset.c:741-750`): in fallback font
    /// groups, move the winning opened font itself to index 0 (shifting prior
    /// entries right, preserving their relative order). Character-specific
    /// groups never call this.
    pub(crate) fn promote_opened_in_fallback(
        &self,
        fontset_key: &RealizedFontsetKey,
        def_key: &RealizedFontDefKey,
        winner: &PlatformFontMatch,
    ) {
        let Ok(mut guard) = self.fontsets.lock() else {
            return;
        };
        let Some(RealizedFontDefState::Opened(fonts)) = guard
            .get_mut(fontset_key)
            .and_then(|defs| defs.get_mut(def_key))
        else {
            return;
        };
        if let Some(pos) = fonts
            .iter()
            .position(|entry| entry.matched.identity == winner.identity)
            && pos > 0
        {
            let promoted = fonts.remove(pos);
            fonts.insert(0, promoted);
        }
    }

    /// The fonts that the realized fontsets of FRAME opened for the entries of
    /// their fontsets, by face and in the order of the search. NAME spells a
    /// font opened at a layout pixel size.
    pub(crate) fn opened_fonts(
        &self,
        frame: u64,
        fontset_generation: u64,
        name: impl Fn(&PlatformFontMatch, f32) -> String,
    ) -> Vec<OpenedFontsetFonts> {
        let Ok(guard) = self.fontsets.lock() else {
            return Vec::new();
        };
        let mut realized: Vec<_> = guard
            .iter()
            .filter(|(key, _)| {
                key.fontset.frame == frame && key.fontset_generation == fontset_generation
            })
            .collect();
        realized.sort_by_key(|(key, _)| {
            (
                key.fontset.face_epoch,
                key.fontset.face,
                key.size.device_px_26_6(),
            )
        });
        let mut opened = Vec::new();
        for (key, defs) in realized {
            for (def, state) in defs {
                let RealizedFontDefState::Opened(fonts) = state else {
                    continue;
                };
                if fonts.is_empty() || def.group == RealizedFontGroupScope::GenericFallback {
                    continue;
                }
                opened.push(OpenedFontsetFonts {
                    fontset: key.fontset_name.clone(),
                    group: def.group,
                    spec: def.spec.clone(),
                    names: fonts
                        .iter()
                        .map(|font| {
                            let size = font.open_layout_px.unwrap_or(key.size.layout_px());
                            name(&font.matched, size)
                        })
                        .collect(),
                });
            }
        }
        opened
    }

    pub(crate) fn clear(&self) {
        if let Ok(mut guard) = self.fontsets.lock() {
            guard.clear();
        }
    }

    pub(crate) fn prune(&mut self, drop_fontset: &impl Fn(&FaceFontsetId) -> bool) {
        self.fontsets
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|key, _| !drop_fontset(&key.fontset));
    }
}

#[derive(Clone, Debug)]
pub(crate) struct FontsetStageFont {
    /// Original `FontSpecEntry` identity used for `fallback_order::promote_fallback`.
    pub(crate) promotion_entry: FontSpecEntry,
    /// Non-lossy rendering spec used for `RealizedFontDefKey` and native discovery.
    pub(crate) spec: FontsetRenderingSpec,
    /// Lightweight `FontRepertory::Charset` symbol from the unstripped fontset
    /// definition (populated for fallback groups so explicit `preferred_charset`
    /// promotion can run AFTER restoring stored fallback order).
    pub(crate) repertory_charset: Option<SymId>,
}

/// One entry in a 4-stage fontset resolution plan, shared verbatim by both
/// canonical main-thread resolution and detached worker resolution.
#[derive(Clone, Debug)]
pub(crate) enum FontsetStageEntry {
    ExplicitNone,
    Font(Box<FontsetStageFont>),
}

impl FontsetStageEntry {
    pub(crate) fn from_stored(entry: FontSpecEntry, repertory_charset: Option<SymId>) -> Self {
        match entry {
            FontSpecEntry::ExplicitNone => Self::ExplicitNone,
            FontSpecEntry::Font(ref spec) => Self::Font(Box::new(FontsetStageFont {
                spec: rendering_spec_from_stored(spec),
                promotion_entry: entry,
                repertory_charset,
            })),
        }
    }

    pub(crate) fn from_captured(
        (promotion_entry, rendering): (FontSpecEntry, FontsetRenderingEntry),
        repertory_charset: Option<SymId>,
    ) -> Self {
        match rendering {
            FontsetRenderingEntry::ExplicitNone => Self::ExplicitNone,
            FontsetRenderingEntry::Font(spec) => Self::Font(Box::new(FontsetStageFont {
                promotion_entry,
                spec,
                repertory_charset,
            })),
        }
    }

    fn as_fallback_entry_key(&self) -> FallbackEntryKey {
        match self {
            Self::ExplicitNone => FallbackEntryKey::new(FontSpecEntry::ExplicitNone, None),
            Self::Font(font) => {
                FallbackEntryKey::new(font.promotion_entry.clone(), font.repertory_charset)
            }
        }
    }
}

/// Complete 4-stage GNU `fontset_font` (`src/fontset.c:759-815`) plan.
pub(crate) struct FontsetStagePlan {
    pub(crate) base_specific: Vec<FontsetStageEntry>,
    pub(crate) base_specific_range: Option<(u32, u32)>,
    pub(crate) default_specific: Vec<FontsetStageEntry>,
    pub(crate) default_specific_range: Option<(u32, u32)>,
    pub(crate) base_fallback: Vec<FontsetStageEntry>,
    pub(crate) default_fallback: Vec<FontsetStageEntry>,
    pub(crate) has_separate_default: bool,
    pub(crate) preferred_charset: Option<SymId>,
}

impl FontsetStagePlan {
    pub(crate) fn from_stored_groups(
        groups: FontsetRenderingGroups<FontSpecEntry>,
        preferred_charset: Option<SymId>,
    ) -> Self {
        let base_reps = groups.base_fallback_repertories;
        let default_reps = groups.default_fallback_repertories;
        Self {
            base_specific: groups
                .base_specific
                .into_iter()
                .map(|entry| FontsetStageEntry::from_stored(entry, None))
                .collect(),
            base_specific_range: groups.base_specific_range,
            default_specific: groups
                .default_specific
                .into_iter()
                .map(|entry| FontsetStageEntry::from_stored(entry, None))
                .collect(),
            default_specific_range: groups.default_specific_range,
            base_fallback: groups
                .base_fallback
                .into_iter()
                .enumerate()
                .map(|(idx, entry)| {
                    FontsetStageEntry::from_stored(entry, base_reps.get(idx).copied().flatten())
                })
                .collect(),
            default_fallback: groups
                .default_fallback
                .into_iter()
                .enumerate()
                .map(|(idx, entry)| {
                    FontsetStageEntry::from_stored(entry, default_reps.get(idx).copied().flatten())
                })
                .collect(),
            has_separate_default: groups.has_separate_default,
            preferred_charset,
        }
    }

    pub(crate) fn from_captured_groups(
        groups: CapturedFontsetStageGroups,
        preferred_charset: Option<SymId>,
    ) -> Self {
        let base_reps = groups.base_fallback_repertories;
        let default_reps = groups.default_fallback_repertories;
        Self {
            base_specific: groups
                .base_specific
                .into_iter()
                .map(|entry| FontsetStageEntry::from_captured(entry, None))
                .collect(),
            base_specific_range: groups.base_specific_range,
            default_specific: groups
                .default_specific
                .into_iter()
                .map(|entry| FontsetStageEntry::from_captured(entry, None))
                .collect(),
            default_specific_range: groups.default_specific_range,
            base_fallback: groups
                .base_fallback
                .into_iter()
                .enumerate()
                .map(|(idx, entry)| {
                    FontsetStageEntry::from_captured(entry, base_reps.get(idx).copied().flatten())
                })
                .collect(),
            default_fallback: groups
                .default_fallback
                .into_iter()
                .enumerate()
                .map(|(idx, entry)| {
                    FontsetStageEntry::from_captured(
                        entry,
                        default_reps.get(idx).copied().flatten(),
                    )
                })
                .collect(),
            has_separate_default: groups.has_separate_default,
            preferred_charset,
        }
    }
}

fn rendering_spec_from_stored(spec: &StoredFontSpec) -> FontsetRenderingSpec {
    FontsetRenderingSpec {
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
    }
}

/// Apply `order_fallback_group` using `(FontSpecEntry, repertory_charset)`
/// keys so repertory-distinct entries preserve their exact stored positions,
/// then apply explicit `preferred_charset` repertory promotion AFTER restoring
/// stored fallback order (matching GNU `src/fontset.c:573-616` without mutating
/// stored fallback promotion state).
fn order_stage_fallback_entries(
    order_key: &FallbackOrderKey,
    entries: Vec<FontsetStageEntry>,
    preferred_charset: Option<SymId>,
) -> Vec<FontsetStageEntry> {
    let base: Vec<FallbackEntryKey> = entries
        .iter()
        .map(FontsetStageEntry::as_fallback_entry_key)
        .collect();
    let ordered_keys = order_fallback_group(order_key, base);
    let mut pool: Vec<Option<FontsetStageEntry>> = entries.into_iter().map(Some).collect();
    let mut ordered: Vec<FontsetStageEntry> = ordered_keys
        .into_iter()
        .filter_map(|wanted| {
            let index = pool.iter().position(|slot| {
                slot.as_ref()
                    .is_some_and(|candidate| candidate.as_fallback_entry_key() == wanted)
            })?;
            pool[index].take()
        })
        .collect();
    if let Some(target) = preferred_charset
        && let Some(index) = ordered
            .iter()
            .take_while(|entry| !matches!(entry, FontsetStageEntry::ExplicitNone))
            .position(|entry| match entry {
                FontsetStageEntry::Font(font) => font
                    .repertory_charset
                    .is_some_and(|repertory| repertory_charset_matches(repertory, target)),
                FontsetStageEntry::ExplicitNone => false,
            })
        && index > 0
    {
        let matched = ordered.remove(index);
        ordered.insert(0, matched);
    }
    ordered
}

fn empty_rendering_spec() -> FontsetRenderingSpec {
    FontsetRenderingSpec {
        family: None,
        registry: None,
        lang: None,
        weight: None,
        slant: None,
        width: None,
        otf: None,
        script: None,
        size: None,
    }
}

impl FontResolver {
    /// Unified 4-stage GNU `fontset_font` + two-phase `fontset_find_font`
    /// engine shared by both canonical main-thread resolution and detached
    /// layout-worker resolution.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn resolve_realized_fontset_stages(
        &self,
        realized_key: &RealizedFontsetKey,
        base_order_key: &FallbackOrderKey,
        inherited_families: &CapturedFontFamilyPolicy,
        ch: char,
        requested_slant: FontSlant,
        requested_width: FontWidth,
        prefer_monospace: bool,
        stages: FontsetStagePlan,
    ) -> CharacterResolution {
        let mut base_allows_fallback = true;
        let mut default_allows_fallback = true;

        // Stage 1: base fontset's character-specific entries.
        let base_specific_scope = RealizedFontGroupScope::BaseSpecific(stages.base_specific_range);
        for entry in stages.base_specific {
            match entry {
                FontsetStageEntry::ExplicitNone => {
                    base_allows_fallback = false;
                    break;
                }
                FontsetStageEntry::Font(font) => {
                    if let Some((font, open_layout_px)) = self.resolve_realized_font_def(
                        realized_key,
                        base_specific_scope,
                        inherited_families,
                        ch,
                        requested_slant,
                        requested_width,
                        prefer_monospace,
                        &font.spec,
                        font.repertory_charset,
                        false,
                    ) {
                        return CharacterResolution {
                            font: Some(font),
                            fallback: None,
                            open_layout_px,
                        };
                    }
                }
            }
        }

        // Stage 2: default fontset's character-specific entries (when base != default).
        if stages.has_separate_default {
            let default_specific_scope =
                RealizedFontGroupScope::DefaultSpecific(stages.default_specific_range);
            for entry in stages.default_specific {
                match entry {
                    FontsetStageEntry::ExplicitNone => {
                        default_allows_fallback = false;
                        break;
                    }
                    FontsetStageEntry::Font(font) => {
                        if let Some((font, open_layout_px)) = self.resolve_realized_font_def(
                            realized_key,
                            default_specific_scope,
                            inherited_families,
                            ch,
                            requested_slant,
                            requested_width,
                            prefer_monospace,
                            &font.spec,
                            font.repertory_charset,
                            false,
                        ) {
                            return CharacterResolution {
                                font: Some(font),
                                fallback: None,
                                open_layout_px,
                            };
                        }
                    }
                }
            }
        }

        // Stage 3: base fontset's fallback group (skipped if stage 1 hit nil).
        if base_allows_fallback {
            let ordered = order_stage_fallback_entries(
                base_order_key,
                stages.base_fallback,
                stages.preferred_charset,
            );
            for entry in ordered {
                match entry {
                    FontsetStageEntry::ExplicitNone => {
                        base_allows_fallback = false;
                        break;
                    }
                    FontsetStageEntry::Font(stage_font) => {
                        let FontsetStageFont {
                            promotion_entry,
                            spec,
                            repertory_charset,
                        } = *stage_font;
                        let winner_key = FallbackEntryKey::new(promotion_entry, repertory_charset);
                        if let Some((font, open_layout_px)) = self.resolve_realized_font_def(
                            realized_key,
                            RealizedFontGroupScope::BaseFallback,
                            inherited_families,
                            ch,
                            requested_slant,
                            requested_width,
                            prefer_monospace,
                            &spec,
                            repertory_charset,
                            true,
                        ) {
                            let generation = promote_fallback_with_font(
                                base_order_key,
                                &winner_key,
                                Some(&font.identity),
                            );
                            let winner_font = Some(font.identity.clone());
                            return CharacterResolution {
                                font: Some(font),
                                fallback: Some(FallbackAnswerStamp {
                                    order_key: base_order_key.clone(),
                                    winner: winner_key,
                                    winner_font,
                                    generation,
                                }),
                                open_layout_px,
                            };
                        }
                    }
                }
            }
        }

        // Stage 4: default fontset's fallback group (when base != default and
        // stage 2 did not hit nil).
        if stages.has_separate_default && default_allows_fallback {
            let default_order_key = FallbackOrderKey {
                default_fallback: true,
                ..base_order_key.clone()
            };
            let ordered = order_stage_fallback_entries(
                &default_order_key,
                stages.default_fallback,
                stages.preferred_charset,
            );
            for entry in ordered {
                match entry {
                    FontsetStageEntry::ExplicitNone => {
                        default_allows_fallback = false;
                        break;
                    }
                    FontsetStageEntry::Font(stage_font) => {
                        let FontsetStageFont {
                            promotion_entry,
                            spec,
                            repertory_charset,
                        } = *stage_font;
                        let winner_key = FallbackEntryKey::new(promotion_entry, repertory_charset);
                        if let Some((font, open_layout_px)) = self.resolve_realized_font_def(
                            realized_key,
                            RealizedFontGroupScope::DefaultFallback,
                            inherited_families,
                            ch,
                            requested_slant,
                            requested_width,
                            prefer_monospace,
                            &spec,
                            repertory_charset,
                            true,
                        ) {
                            let generation = promote_fallback_with_font(
                                &default_order_key,
                                &winner_key,
                                Some(&font.identity),
                            );
                            let winner_font = Some(font.identity.clone());
                            return CharacterResolution {
                                font: Some(font),
                                fallback: Some(FallbackAnswerStamp {
                                    order_key: default_order_key,
                                    winner: winner_key,
                                    winner_font,
                                    generation,
                                }),
                                open_layout_px,
                            };
                        }
                    }
                }
            }
        }

        // Final generic fallback when no stage hit ExplicitNone.
        let allow_generic_fallback = if stages.has_separate_default {
            default_allows_fallback
        } else {
            base_allows_fallback
        };
        if !allow_generic_fallback {
            return CharacterResolution::none();
        }
        let generic_spec = empty_rendering_spec();
        match self.resolve_realized_font_def(
            realized_key,
            RealizedFontGroupScope::GenericFallback,
            inherited_families,
            ch,
            requested_slant,
            requested_width,
            prefer_monospace,
            &generic_spec,
            None,
            false,
        ) {
            Some((font, open_layout_px)) => CharacterResolution {
                font: Some(font),
                fallback: None,
                open_layout_px,
            },
            None => CharacterResolution::none(),
        }
    }

    /// Resolve one `FONT-DEF` inside `realized_key` following GNU
    /// `fontset_find_font` (`src/fontset.c:643-752`):
    ///
    /// 1. If `Unopened`, try Phase 1 (`c = None` / charless discovery), open &
    ///    record the winner with `spec_open_layout_px`, and return it immediately
    ///    if `opened_font_covers(ch)`.
    /// 2. If `Opened`, scan already-opened fonts in order via
    ///    `opened_font_covers(ch)` (O(1), no native catalog query), returning
    ///    each font's stored effective `open_layout_px`.
    /// 3. If none covered `ch`, try Phase 2 (`c = Some(ch)`), open (at face
    ///    size `None` when Phase 1 already opened a font for this `FONT-DEF`,
    ///    matching GNU `src/fontset.c:714-715` `font_open_for_lface(..., Qnil)`),
    ///    and record on this `FONT-DEF`.
    /// 4. In fallback groups (`promote_winner == true`), promote the winning
    ///    font to index 0 (`src/fontset.c:741-750`).
    #[allow(clippy::too_many_arguments)]
    fn resolve_realized_font_def(
        &self,
        realized_key: &RealizedFontsetKey,
        group: RealizedFontGroupScope,
        inherited_families: &CapturedFontFamilyPolicy,
        ch: char,
        requested_slant: FontSlant,
        requested_width: FontWidth,
        prefer_monospace: bool,
        spec: &FontsetRenderingSpec,
        repertory_charset: Option<SymId>,
        promote_winner: bool,
    ) -> Option<(PlatformFontMatch, Option<f32>)> {
        let def_key = RealizedFontDefKey::from_rendering_spec(group, spec, repertory_charset);
        let open_size = fontset_entry_open_size(realized_key.size, spec.size, self.point_dpi());
        let spec_open_layout_px = (open_size != realized_key.size).then_some(open_size.layout_px());

        let state = self.realized_fontsets.state(realized_key, &def_key);
        if matches!(state, RealizedFontDefState::Unavailable) {
            return None;
        }
        let policy_spec = FontPolicySpec::from(spec);
        let constraints = match GnuFontPolicy::constraints_for_fontset_spec(&policy_spec) {
            FontsetSpecQueryPolicy::UnsupportedRegistry => {
                // GNU `ftfont_spec_pattern` (`src/ftfont.c:723-725`),
                // `macfont_create_attributes_with_spec` (`src/macfont.m:2008-2010`),
                // and `w32font_list_internal` (`src/w32font.c:923-933`) return
                // zero candidates for unsupported legacy registries (such as
                // `ethiopic-unicode`, `ksc5601.1987-0`, `iso10646.indian-1`,
                // `muletibetan-2`), marking the `RFONT-DEF` unavailable instead
                // of running an unconstrained catalog search.
                self.realized_fontsets
                    .record_unavailable(realized_key, def_key);
                return None;
            }
            FontsetSpecQueryPolicy::Constraints(constraints) => constraints,
        };
        let build_policy = || {
            let families = match &spec.family {
                Some(family) => CapturedFontFamilyPolicy::Explicit(family.to_string()),
                None => inherited_families.clone(),
            };
            CapturedCharacterPolicy {
                requested_family: realized_key.family.clone(),
                foundry: realized_key.foundry.clone(),
                ch,
                families,
                charset_ranges: constraints.coverage().ranges().to_vec(),
                any_of_chars: constraints.any_of_chars().map(|chars| chars.to_vec()),
                languages: constraints
                    .languages()
                    .iter()
                    .map(|language| language.as_str().to_owned())
                    .collect(),
                weight: spec
                    .weight
                    .map(|weight| weight.css_weight())
                    .unwrap_or(realized_key.weight),
                slant: spec.slant.unwrap_or(requested_slant),
                width: spec.width.unwrap_or(requested_width),
                size: open_size,
                otf: spec.otf.clone(),
            }
        };

        let mut built_policy: Option<CapturedCharacterPolicy> = None;

        match state {
            RealizedFontDefState::Unavailable => return None,
            RealizedFontDefState::Unopened => match self.backend.charless_discovery() {
                CharlessDiscovery::CharacterRequired => {
                    // Synthetic mock backend only supports `Character(ch)` queries;
                    // proceed directly to Phase 2 and reuse any opened fonts thereafter.
                    self.realized_fontsets
                        .record_phase1_empty_inherited(realized_key, def_key.clone());
                }
                discovery @ (CharlessDiscovery::NamedFamilies | CharlessDiscovery::Full) => {
                    let policy = built_policy.insert(build_policy());
                    // Phase 1 (`c = None`): try named families first without
                    // character coverage constraints (`Metadata` projection).
                    if let Some(candidate) = self.resolve_from_policy_with_coverage(
                        policy,
                        prefer_monospace,
                        CatalogPass::NamedFamilies,
                        RequiredFontCoverage::Any,
                    ) {
                        if let Some(opened) = self.finalize_and_enrich(candidate) {
                            self.realized_fontsets.record_opened(
                                realized_key,
                                def_key.clone(),
                                RealizedOpenedFont {
                                    matched: opened.clone(),
                                    open_layout_px: spec_open_layout_px,
                                },
                            );
                            if self.opened_font_covers(&opened, ch) {
                                return Some((opened, spec_open_layout_px));
                            }
                        } else {
                            // GNU `fontset_find_font` (`src/fontset.c:671-680`):
                            // a failed Phase 1 open marks the `RFONT-DEF`
                            // unavailable (`RFONT_DEF_FACE = -1`).
                            self.realized_fontsets
                                .record_unavailable(realized_key, def_key);
                            return None;
                        }
                    } else if matches!(policy.families, CapturedFontFamilyPolicy::Explicit(_)) {
                        // GNU `fontset_find_font` (`src/fontset.c:662-666`): an
                        // explicit fontset family with no matching candidate even
                        // without `ch` is unavailable (`RFONT_DEF_FACE = -1`).
                        self.realized_fontsets
                            .record_unavailable(realized_key, def_key);
                        return None;
                    } else if discovery == CharlessDiscovery::Full {
                        // GNU `fontset_find_font` (`src/fontset.c:660`): on Fontconfig,
                        // `family = nil` works charlessly with the spec's charset/lang.
                        if let Some(candidate) = self.resolve_from_policy_with_coverage(
                            policy,
                            prefer_monospace,
                            CatalogPass::UnconstrainedFallback,
                            RequiredFontCoverage::Any,
                        ) {
                            if let Some(opened) = self.finalize_and_enrich(candidate) {
                                self.realized_fontsets.record_opened(
                                    realized_key,
                                    def_key.clone(),
                                    RealizedOpenedFont {
                                        matched: opened.clone(),
                                        open_layout_px: spec_open_layout_px,
                                    },
                                );
                                if self.opened_font_covers(&opened, ch) {
                                    return Some((opened, spec_open_layout_px));
                                }
                            } else {
                                self.realized_fontsets
                                    .record_unavailable(realized_key, def_key);
                                return None;
                            }
                        } else {
                            self.realized_fontsets
                                .record_unavailable(realized_key, def_key);
                            return None;
                        }
                    } else {
                        // Native fallback requires `ch` (CoreText / DirectWrite);
                        // defer unconstrained lookup to Phase 2.
                        self.realized_fontsets
                            .record_phase1_empty_inherited(realized_key, def_key.clone());
                    }
                }
            },
            RealizedFontDefState::Opened(opened_fonts) => {
                // GNU `fontset.c:684-703`: check already-opened fonts in order.
                if let Some(reused) = opened_fonts
                    .into_iter()
                    .find(|entry| self.opened_font_covers(&entry.matched, ch))
                {
                    if promote_winner {
                        self.realized_fontsets.promote_opened_in_fallback(
                            realized_key,
                            &def_key,
                            &reused.matched,
                        );
                    }
                    return Some((reused.matched, reused.open_layout_px));
                }
            }
        }

        // Phase 2 (`c = Some(ch)`, GNU `src/fontset.c:706-731`): none of the
        // already-opened fonts for this `FONT-DEF` covered `ch`.
        // GNU `src/fontset.c:714-715` always calls `font_open_for_lface(..., Qnil)`
        // in Phase 2, so every scalable Phase 2 open uses the face size (`None`).
        let phase2_open_layout_px = None;
        let policy = built_policy.get_or_insert_with(build_policy);
        let candidate = self
            .resolve_from_policy_with_coverage(
                policy,
                prefer_monospace,
                CatalogPass::NamedFamilies,
                RequiredFontCoverage::Character(ch),
            )
            .or_else(|| {
                self.resolve_from_policy_with_coverage(
                    policy,
                    prefer_monospace,
                    CatalogPass::UnconstrainedFallback,
                    RequiredFontCoverage::Character(ch),
                )
            })?;
        let opened = self.finalize_and_enrich(candidate)?;
        self.realized_fontsets.record_opened(
            realized_key,
            def_key.clone(),
            RealizedOpenedFont {
                matched: opened.clone(),
                open_layout_px: phase2_open_layout_px,
            },
        );
        if promote_winner {
            self.realized_fontsets
                .promote_opened_in_fallback(realized_key, &def_key, &opened);
        }
        Some((opened, phase2_open_layout_px))
    }
}
