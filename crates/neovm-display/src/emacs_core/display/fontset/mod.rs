use super::font::FontNameSpelling;
use crate::face::{FontSlant, FontWeight, FontWidth};
pub use neovm_eval::emacs_core::eval::data::fontset_state::{
    FontDefinitionMetadata, FontRepertory, FontSpecEntry, ScriptRepresentativeChars,
    StoredFontMatchProps, StoredFontScript, StoredFontSize, StoredFontSpec, StoredOtfFeatures,
    StoredOtfLangsys, StoredOtfSpec,
};
use neovm_eval::emacs_core::eval::data::fontset_state::{
    FontsetDataSnapshot, FontsetRangeEntrySnapshot, FontsetRegistrySnapshot,
};
use neovm_eval::emacs_core::eval::data::window_state::{AutoFontsetKey, FrameFontset};
use neovm_text::emacs_core::charset::{
    charset_canonical_name, charset_contains_char, charset_exists, charset_target_ranges,
};
use neovm_text::emacs_core::chartable::{for_each_non_nil_char_table_run, is_char_table};
use neovm_value::error::LispCondition;
use neovm_value::error::{Flow, signal};
use neovm_value::heap_types::LispString;
use neovm_value::intern::{SymId, intern, resolve_sym, resolve_sym_lisp_string};
use neovm_value::value::*;
use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

mod native_policy;
mod rescale;
pub(crate) use native_policy::publish_charset_preference;
pub use native_policy::{
    AsciiFontProbe, CapturedFontsetChain, CapturedFontsetStageGroups, FontSelectionRevision,
    FontsetCaptureError, FontsetRenderingEntry, FontsetRenderingSpec,
    capture_default_fontset_chain, capture_fontset_chain, entry_matches_preferred_charset,
    entry_repertory_charset, native_font_name, repertory_charset_matches,
    stored_spec_matches_ascii_font,
};
use native_policy::{SharedFontsetEntries, StoredFontsetEntry};
pub use rescale::{
    FontRescaleMatcher, FontRescaleRule, FontRescaleRules, FontRescaleSpec,
    capture_face_font_rescale_rules, capture_face_font_rescale_rules_arc, rescale_pattern_string,
};
use strum::{EnumString, IntoStaticStr};

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const DEFAULT_FONTSET_NAME: &str = "-*-*-*-*-*-*-*-*-*-*-*-*-fontset-default";
pub(crate) const DEFAULT_FONTSET_ALIAS: &str = "fontset-default";

fn fontset_string_text(value: &Value) -> Option<String> {
    // Issue #131: read the value's real Emacs bytes (lossy UTF-8 view) rather than
    // the PUA-sentinel storage form. The remaining callers handle ASCII content
    // (XLFD fontset names, registry/lang/style codes), where this is exact; raw
    // font-family names are interned faithfully via intern_font_name_value.
    value
        .as_lisp_string()
        .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
}

fn fontset_name_lisp_string(name: &str) -> LispString {
    LispString::from_utf8(name)
}

fn fontset_name_spelling(name: &str) -> FontNameSpelling {
    FontNameSpelling::from_utf8(name)
}

fn fontset_name_runtime(name: &FontNameSpelling) -> String {
    neovm_value::emacs_char::to_utf8_lossy(name.as_bytes())
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum FontsetLookupPurpose {
    /// Rendering tries the configured font and tests its native glyph coverage.
    Rendering,
    /// `fontset-font` reports patterns admitted by encoding/repertory metadata.
    Patterns,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum FontsetTarget {
    Range(u32, u32),
    Fallback,
}

#[derive(Clone, Debug)]
struct RangeEntry {
    from: u32,
    to: u32,
    entries: SharedFontsetEntries,
}

#[derive(Clone, Debug, Default)]
struct FontsetData {
    ranges: Vec<RangeEntry>,
    fallback: Option<SharedFontsetEntries>,
    /// GNU `FONTSET_ASCII` (char-table extras[2]): the fontset's ASCII font
    /// name. `new-fontset` derives it from the XLFD with registry
    /// `iso8859-1`; `fontset_from_font` stores the opened font's name; and
    /// `set-fontset-font` stores the spec's `Ffont_xlfd_name` when the
    /// ASCII font changes (`src/fontset.c:1742`, `1846`, `1666`).
    ascii: Option<FontNameSpelling>,
}

#[derive(Clone, Debug)]
struct FontsetRegistry {
    ordered_names: Vec<FontNameSpelling>,
    alias_to_name: HashMap<FontNameSpelling, FontNameSpelling>,
    fontsets: HashMap<FontNameSpelling, FontsetData>,
    generation: u64,
    /// GNU `auto_fontset_alist`, keyed by the typed `copy_font_spec` key of the
    /// opened font (including `:user-spec`). Reusing the key leaves
    /// `set-fontset-font` entries in place when the same font spec is opened
    /// again, while distinct selector spellings create distinct auto fontsets.
    auto_by_font: HashMap<AutoFontsetKey, FontNameSpelling>,
    /// GNU `num_auto_fontsets`. Zero names the next fontset `fontset-startup`;
    /// later values name `fontset-autoN`. Not restored from a dump: the frame
    /// still points at the fontset name, and a missing name is installed again.
    next_auto: u32,
}

static_assertions::assert_impl_all!(FontsetRegistry: Send, Sync, Clone, std::fmt::Debug);

impl FontsetRegistry {
    // Only name bytes and their multibyte distinction belong to this global
    // cache. Lisp strings are reconstructed at its mutator-facing edges.
    fn with_defaults() -> Self {
        let mut alias_to_name = HashMap::new();
        let default_alias = fontset_name_spelling(DEFAULT_FONTSET_ALIAS);
        let default_name = fontset_name_spelling(DEFAULT_FONTSET_NAME);
        alias_to_name.insert(default_alias, default_name.clone());
        let mut fontsets = HashMap::new();
        fontsets.insert(default_name.clone(), FontsetData::default());
        Self {
            ordered_names: vec![default_name],
            alias_to_name,
            fontsets,
            generation: 1,
            auto_by_font: HashMap::new(),
            next_auto: 0,
        }
    }

    fn resolve_literal(&self, name: &str) -> Option<FontNameSpelling> {
        let wanted = fontset_name_spelling(name);
        if self
            .ordered_names
            .iter()
            .any(|candidate| candidate == &wanted)
        {
            Some(wanted)
        } else {
            self.alias_to_name.get(&wanted).cloned()
        }
    }

    fn ensure_fontset(&mut self, name: &FontNameSpelling) {
        self.fontsets.entry(name.clone()).or_default();
        if !self.ordered_names.iter().any(|candidate| candidate == name) {
            self.ordered_names.push(name.clone());
        }
    }

    fn register_fontset(
        &mut self,
        name: FontNameSpelling,
        alias: Option<FontNameSpelling>,
    ) -> FontNameSpelling {
        self.ensure_fontset(&name);
        if let Some(alias_name) = alias {
            self.alias_to_name.insert(alias_name, name.clone());
        }
        name
    }

    /// GNU `set_fontset_ascii` (`src/fontset.c:209-212`).
    fn set_ascii(&mut self, name: &FontNameSpelling, ascii: Option<FontNameSpelling>) {
        if let Some(data) = self.fontsets.get_mut(name) {
            data.ascii = ascii;
        }
    }

    /// GNU `update_auto_fontset_alist` (`src/fontset.c`): a changed ASCII
    /// font removes the fontset from `auto_fontset_alist`, so
    /// `fontset_from_font` never reuses it for the old font again.
    fn detach_auto_fontset(&mut self, name: &FontNameSpelling) {
        self.auto_by_font.retain(|_, fontset| fontset != name);
    }

    fn replace_rules(
        &mut self,
        name: &FontNameSpelling,
        rules: Vec<(FontsetTarget, Vec<FontSpecEntry>)>,
    ) {
        self.ensure_fontset(name);
        let mut data = FontsetData::default();
        // GNU's existing-fontset arm clears the rules but leaves extras[2].
        data.ascii = self.fontsets.get(name).and_then(|data| data.ascii.clone());
        for (target, entries) in rules {
            for entry in entries {
                data.update_target(target.clone(), entry, FontsetAddMode::Append);
            }
        }
        self.fontsets.insert(name.clone(), data);
        self.generation = self.generation.wrapping_add(1);
    }

    /// One `set-fontset-font` call: every target gets ENTRY, and the
    /// generation moves once so cached font selections are redone.
    fn update_targets(
        &mut self,
        name: &FontNameSpelling,
        targets: Vec<FontsetTarget>,
        entry: FontSpecEntry,
        add: FontsetAddMode,
    ) {
        self.ensure_fontset(name);
        let data = self.fontsets.entry(name.clone()).or_default();
        data.update_targets(targets, entry, add);
        self.generation = self.generation.wrapping_add(1);
    }

    /// GNU `fontset_from_font` (`src/fontset.c`): the first automatic fontset
    /// is `fontset-startup`, later ones are `fontset-autoN`, and each is named
    /// `Ffont_xlfd_name` of the font's spec with the alias as its registry.
    /// The same font identity returns the existing fontset and does not
    /// replace its rules.
    fn install_auto_fontset(
        &mut self,
        key: &AutoFontsetKey,
        font_name: &str,
        xlfd_for_alias: impl FnOnce(&str) -> Option<String>,
        entry: &FontSpecEntry,
        specific: &[FontsetTarget],
    ) -> Option<String> {
        if let Some(existing) = self.auto_by_font.get(key)
            && self.fontsets.contains_key(existing)
        {
            return Some(fontset_name_runtime(existing));
        }
        let alias = if self.next_auto == 0 {
            "fontset-startup".to_string()
        } else {
            format!("fontset-auto{}", self.next_auto)
        };
        let xlfd = xlfd_for_alias(&alias)?;
        self.next_auto = self.next_auto.saturating_add(1);
        let registered = self.register_fontset(
            fontset_name_spelling(&xlfd),
            Some(fontset_name_spelling(&alias)),
        );
        // GNU `fontset_from_font` ends with `set_fontset_ascii (fontset,
        // font_get_name (font_object))`.
        if let Some(data) = self.fontsets.get_mut(&registered) {
            data.ascii = Some(FontNameSpelling::from_utf8(font_name));
        }
        // GNU `fontset_from_font` pushes the downcased font name alias
        // unconditionally (`src/fontset.c:1825-1829`); it is not filtered by
        // whether the name looks like a fontset.
        let lowered_font = font_name.to_ascii_lowercase();
        if !lowered_font.is_empty() {
            self.alias_to_name
                .insert(fontset_name_spelling(&lowered_font), registered.clone());
        }
        self.auto_by_font.insert(key.clone(), registered.clone());
        self.update_targets(
            &registered,
            specific.to_vec(),
            entry.clone(),
            FontsetAddMode::Overwrite,
        );
        self.update_targets(
            &registered,
            vec![FontsetTarget::Fallback],
            entry.clone(),
            FontsetAddMode::Overwrite,
        );
        Some(fontset_name_runtime(&registered))
    }

    fn list_value(&self) -> Value {
        Value::list(
            self.ordered_names
                .iter()
                .map(FontNameSpelling::to_lisp_string)
                .map(Value::heap_string)
                .collect(),
        )
    }

    fn alias_alist_value(&self) -> Value {
        let mut entries = Vec::new();
        for name in &self.ordered_names {
            for (alias, canonical) in &self.alias_to_name {
                if canonical == name {
                    entries.push(Value::cons(
                        Value::heap_string(name.to_lisp_string()),
                        Value::heap_string(alias.to_lisp_string()),
                    ));
                }
            }
        }
        Value::list(entries)
    }

    fn resolve_rendering_base(&self, name: Option<&str>) -> Option<FontNameSpelling> {
        let requested = name.map(str::trim).filter(|value| !value.is_empty())?;
        let resolved = self.resolve_literal(requested)?;
        if resolved == fontset_name_spelling(DEFAULT_FONTSET_NAME) {
            return None;
        }
        self.fontsets.contains_key(&resolved).then_some(resolved)
    }

    fn rendering_groups_for_fontset_char(
        &self,
        fontset: Option<&str>,
        ch: char,
    ) -> FontsetRenderingGroups {
        self.rendering_groups_for_fontset_char_matching(fontset, ch, &|_| false)
    }

    fn rendering_groups_for_fontset_char_matching(
        &self,
        fontset: Option<&str>,
        ch: char,
        matches: &dyn Fn(&StoredFontSpec) -> bool,
    ) -> FontsetRenderingGroups {
        self.rendering_groups_for_fontset_char_matching_charset(fontset, ch, None, matches)
    }

    fn rendering_groups_for_fontset_char_matching_charset(
        &self,
        fontset: Option<&str>,
        ch: char,
        preferred_charset: Option<SymId>,
        matches: &dyn Fn(&StoredFontSpec) -> bool,
    ) -> FontsetRenderingGroups {
        let code = ch as u32;
        let default_name = fontset_name_spelling(DEFAULT_FONTSET_NAME);
        let default_data = self.fontsets.get(&default_name);
        if let Some(base_name) = self.resolve_rendering_base(fontset)
            && let Some(base_data) = self.fontsets.get(&base_name)
        {
            let (base_specific, base_fallback, base_fallback_repertories) = base_data
                .rendering_groups_for_char_matching_charset(code, preferred_charset, matches);
            let base_specific_range = base_data.specific_range_bounds(code);
            let (default_specific, default_fallback, default_fallback_repertories) = default_data
                .map(|data| {
                    data.rendering_groups_for_char_matching_charset(
                        code,
                        preferred_charset,
                        matches,
                    )
                })
                .unwrap_or_default();
            let default_specific_range =
                default_data.and_then(|data| data.specific_range_bounds(code));
            return FontsetRenderingGroups {
                base_specific,
                base_specific_range,
                default_specific,
                default_specific_range,
                base_fallback,
                base_fallback_repertories,
                default_fallback,
                default_fallback_repertories,
                has_separate_default: true,
            };
        }
        let (base_specific, base_fallback, base_fallback_repertories) = default_data
            .map(|data| {
                data.rendering_groups_for_char_matching_charset(code, preferred_charset, matches)
            })
            .unwrap_or_default();
        let base_specific_range = default_data.and_then(|data| data.specific_range_bounds(code));
        FontsetRenderingGroups {
            base_specific,
            base_specific_range,
            default_specific: Vec::new(),
            default_specific_range: None,
            base_fallback,
            base_fallback_repertories,
            default_fallback: Vec::new(),
            default_fallback_repertories: Vec::new(),
            has_separate_default: false,
        }
    }

    fn fontset_char_needs_ascii_font_for_reordering(
        &self,
        fontset: Option<&str>,
        ch: char,
    ) -> bool {
        let code = ch as u32;
        let default_name = fontset_name_spelling(DEFAULT_FONTSET_NAME);
        let default_data = self.fontsets.get(&default_name);
        if let Some(base_name) = self.resolve_rendering_base(fontset)
            && let Some(base_data) = self.fontsets.get(&base_name)
            && base_data.needs_ascii_font_for_reordering(code)
        {
            return true;
        }
        default_data.is_some_and(|data| data.needs_ascii_font_for_reordering(code))
    }

    /// Flat char lookup used by pattern/inspection queries (`matching_entries_for_fontset`).
    ///
    /// For `FontsetLookupPurpose::Rendering` on a non-default fontset, this
    /// concatenates all four GNU stages without applying per-stage
    /// `ExplicitNone` short-circuiting. Actual font rendering must use
    /// `rendering_groups_for_fontset_char` (or `CapturedFontsetChain::rendering_stage_groups`)
    /// so stage-1 `ExplicitNone` skips only stage 3 and stage-2 `ExplicitNone` skips only stage 4.
    fn matching_entries_for_char(
        &self,
        name: &FontNameSpelling,
        ch: char,
        purpose: FontsetLookupPurpose,
    ) -> Vec<FontSpecEntry> {
        let code = ch as u32;
        let Some(data) = self.fontsets.get(name) else {
            return Vec::new();
        };

        if matches!(purpose, FontsetLookupPurpose::Rendering)
            && *name != fontset_name_spelling(DEFAULT_FONTSET_NAME)
            && let Some(default) = self
                .fontsets
                .get(&fontset_name_spelling(DEFAULT_FONTSET_NAME))
        {
            // Match GNU `fontset_font` (`src/fontset.c:759-815`) 4-stage order:
            // base specific -> default specific -> base fallback -> default fallback.
            let (mut entries, base_fallback) = data.groups_for_char(code, purpose);
            let (default_specific, default_fallback) = default.groups_for_char(code, purpose);
            entries.extend(default_specific);
            entries.extend(base_fallback);
            entries.extend(default_fallback);
            return entries;
        }

        let mut entries = data.entries_for_char(code, purpose);
        if entries.is_empty()
            && *name != fontset_name_spelling(DEFAULT_FONTSET_NAME)
            && let Some(default) = self
                .fontsets
                .get(&fontset_name_spelling(DEFAULT_FONTSET_NAME))
        {
            entries = default.entries_for_char(code, purpose);
        }
        entries
    }
}

impl FontsetData {
    /// Raw (definition-order) character-specific entries for `code`.
    fn raw_specific_entries(&self, code: u32) -> SharedFontsetEntries {
        self.find_range(code)
            .map(|range| range.entries.clone())
            .unwrap_or_default()
    }

    /// Inclusive `(from, to)` bounds of the character-specific font group covering `code`.
    fn specific_range_bounds(&self, code: u32) -> Option<(u32, u32)> {
        self.find_range(code).map(|range| (range.from, range.to))
    }

    /// Raw (definition-order) fallback entries.
    fn raw_fallback_entries(&self) -> SharedFontsetEntries {
        self.fallback.clone().unwrap_or_default()
    }

    fn needs_ascii_font_for_reordering(&self, code: u32) -> bool {
        self.find_range(code)
            .is_some_and(|range| range.entries.needs_ascii_font_for_reordering())
            || self
                .fallback
                .as_ref()
                .is_some_and(SharedFontsetEntries::needs_ascii_font_for_reordering)
    }

    /// The entries rendering tries for `code`, in GNU's charset-priority order
    /// (with optional `charset` text-property repertory preference when
    /// `preferred_charset` is `Some`, matching GNU `fontset_find_font`
    /// `src/fontset.c:573-592`, `:984-1003`).
    fn specific_in_charset_order(&self, code: u32) -> SharedFontsetEntries {
        self.find_range(code)
            .map(|range| range.entries.in_charset_order())
            .unwrap_or_default()
    }

    /// The fallback entries in GNU's charset-priority order.
    fn fallback_in_charset_order(&self) -> SharedFontsetEntries {
        self.fallback
            .as_ref()
            .map(SharedFontsetEntries::in_charset_order)
            .unwrap_or_default()
    }

    #[cfg(test)]
    fn rendering_groups_for_char_matching(
        &self,
        code: u32,
        matches: &dyn Fn(&StoredFontSpec) -> bool,
    ) -> (Vec<FontSpecEntry>, Vec<FontSpecEntry>) {
        let (specific, fallback, _) =
            self.rendering_groups_for_char_matching_charset(code, None, matches);
        (specific, fallback)
    }

    fn rendering_groups_for_char_matching_charset(
        &self,
        code: u32,
        preferred_charset: Option<SymId>,
        matches: &dyn Fn(&StoredFontSpec) -> bool,
    ) -> (Vec<FontSpecEntry>, Vec<FontSpecEntry>, Vec<Option<SymId>>) {
        let specific = self
            .find_range(code)
            .map(|range| {
                range
                    .entries
                    .in_charset_order_matching(matches)
                    .with_preferred_charset(preferred_charset)
            })
            .unwrap_or_default();
        // Fallback groups keep their pure charset-priority order here so
        // `order_fallback_group` never pollutes stored fallback promotion state
        // with a per-lookup `charset` text property; explicit `preferred_charset`
        // preference is applied AFTER restoring stored fallback order (GNU
        // `src/fontset.c:573-616`), using the lightweight `repertory` charset
        // symbols captured alongside each fallback entry before `for_rendering`
        // strips definition metadata.
        let fallback = self
            .fallback
            .as_ref()
            .map(|entries| entries.in_charset_order_matching(matches))
            .unwrap_or_default();
        let fallback_repertories = fallback
            .as_slice()
            .iter()
            .map(|entry| entry_repertory_charset(entry.original()))
            .collect();
        (
            lookup_group(&specific, code, FontsetLookupPurpose::Rendering),
            lookup_group(&fallback, code, FontsetLookupPurpose::Rendering),
            fallback_repertories,
        )
    }

    fn entries_for_char(&self, code: u32, purpose: FontsetLookupPurpose) -> Vec<FontSpecEntry> {
        // `fontset-font` reports entries in definition order, as GNU does.
        let (mut specific, fallback) = self.groups_for_char(code, purpose);
        specific.extend(fallback);
        specific
    }

    /// Character-specific entries and the fallback group, each already filtered
    /// for `purpose`. Rendering keeps them separate so a found fallback can
    /// move to the front of its own group without disturbing the specific one.
    fn groups_for_char(
        &self,
        code: u32,
        purpose: FontsetLookupPurpose,
    ) -> (Vec<FontSpecEntry>, Vec<FontSpecEntry>) {
        let (specific, fallback) = match purpose {
            FontsetLookupPurpose::Rendering => (
                self.specific_in_charset_order(code),
                self.fallback_in_charset_order(),
            ),
            FontsetLookupPurpose::Patterns => (
                self.find_range(code)
                    .map(|range| range.entries.clone())
                    .unwrap_or_default(),
                self.fallback.clone().unwrap_or_default(),
            ),
        };
        (
            lookup_group(&specific, code, purpose),
            lookup_group(&fallback, code, purpose),
        )
    }

    fn update_target(&mut self, target: FontsetTarget, entry: FontSpecEntry, add: FontsetAddMode) {
        let entry = StoredFontsetEntry::from(entry);
        match target {
            FontsetTarget::Fallback => self.update_fallback(entry, add),
            FontsetTarget::Range(from, to) => self.update_range(from, to, entry, add),
        }
    }

    fn update_targets(
        &mut self,
        targets: Vec<FontsetTarget>,
        entry: FontSpecEntry,
        add: FontsetAddMode,
    ) {
        let entry = StoredFontsetEntry::from(entry);
        let mut new_ranges = Vec::new();
        for target in targets {
            match target {
                FontsetTarget::Fallback => self.update_fallback(entry.clone(), add),
                FontsetTarget::Range(from, to) => {
                    if from <= to {
                        new_ranges.push((from, to));
                    }
                }
            }
        }
        if !new_ranges.is_empty() {
            self.update_ranges(new_ranges, entry, add);
        }
    }

    fn update_ranges(
        &mut self,
        mut new_ranges: Vec<(u32, u32)>,
        entry: StoredFontsetEntry,
        add: FontsetAddMode,
    ) {
        if new_ranges.is_empty() {
            return;
        }

        new_ranges.sort_unstable_by_key(|&(from, _)| from);
        // GNU `set-fontset-font` calls `fontset_add` once per target range,
        // so a character that two targets cover gets an `append`ed or
        // `prepend`ed entry twice.  Only `overwrite` is idempotent, so only it
        // may merge overlapping targets.  Merging targets that merely touch
        // is exact in every mode.  Sorted by start, any overlap shows up
        // between neighbours.
        let overlapping = new_ranges.windows(2).any(|pair| pair[1].0 <= pair[0].1);
        match add {
            FontsetAddMode::Append | FontsetAddMode::Prepend if overlapping => {
                // The repeated entry is the same one, so the order of the
                // per-target updates does not change the result.
                for (from, to) in new_ranges {
                    self.update_range(from, to, entry.clone(), add);
                }
                return;
            }
            FontsetAddMode::Overwrite | FontsetAddMode::Append | FontsetAddMode::Prepend => {}
        }

        let mut coalesced: Vec<(u32, u32)> = Vec::with_capacity(new_ranges.len());
        for (from, to) in new_ranges {
            if let Some(last) = coalesced.last_mut() {
                if from <= last.1.saturating_add(1) {
                    last.1 = last.1.max(to);
                } else {
                    coalesced.push((from, to));
                }
            } else {
                coalesced.push((from, to));
            }
        }

        let mut next = Vec::with_capacity(self.ranges.len() + coalesced.len() * 2);
        let mut old_iter = std::mem::take(&mut self.ranges).into_iter().peekable();
        let mut new_iter = coalesced.into_iter().peekable();

        while let Some(&(n_from, n_to)) = new_iter.peek() {
            let mut cursor = n_from;
            while let Some(mut old) = old_iter.peek().cloned() {
                if old.to < cursor {
                    old_iter.next();
                    push_range_entry(&mut next, old);
                    continue;
                }
                if old.from > n_to {
                    break;
                }

                // old overlaps with [cursor, n_to]
                if old.from < cursor {
                    push_range_entry(
                        &mut next,
                        RangeEntry {
                            from: old.from,
                            to: cursor - 1,
                            entries: old.entries.clone(),
                        },
                    );
                    old.from = cursor;
                }

                if cursor < old.from {
                    push_range_entry(
                        &mut next,
                        RangeEntry {
                            from: cursor,
                            to: old.from - 1,
                            entries: apply_fontset_add(None, entry.clone(), add),
                        },
                    );
                    cursor = old.from;
                }

                let overlap_to = old.to.min(n_to);
                push_range_entry(
                    &mut next,
                    RangeEntry {
                        from: cursor,
                        to: overlap_to,
                        entries: apply_fontset_add(Some(&old.entries), entry.clone(), add),
                    },
                );
                cursor = overlap_to.saturating_add(1);

                if old.to > n_to {
                    // The rest of OLD lies past this target; a later target
                    // or the final copy loop takes it.
                    if let Some(rest) = old_iter.peek_mut() {
                        rest.from = n_to + 1;
                    }
                    break;
                }
                old_iter.next();
            }

            if cursor <= n_to {
                push_range_entry(
                    &mut next,
                    RangeEntry {
                        from: cursor,
                        to: n_to,
                        entries: apply_fontset_add(None, entry.clone(), add),
                    },
                );
            }
            new_iter.next();
        }

        for old in old_iter {
            push_range_entry(&mut next, old);
        }

        self.ranges = next;
    }

    #[cfg(test)]
    fn specific_entries_for_char(&self, code: u32) -> Vec<FontSpecEntry> {
        self.find_range(code)
            .map(|range| range.entries.to_original_entries())
            .unwrap_or_default()
    }

    /// GNU `CHAR_TABLE_REF (fontset, 0)` is non-nil once any rule covers
    /// character 0. The value is a one-element vector even for a nil
    /// font-spec, so presence, not the entry kind, is the test.
    fn has_entry_at(&self, code: u32) -> bool {
        self.find_range(code).is_some()
    }

    fn find_range(&self, code: u32) -> Option<&RangeEntry> {
        let mut low = 0usize;
        let mut high = self.ranges.len();
        while low < high {
            let mid = low + (high - low) / 2;
            let range = &self.ranges[mid];
            if code < range.from {
                high = mid;
            } else if code > range.to {
                low = mid + 1;
            } else {
                return Some(range);
            }
        }
        None
    }

    fn update_fallback(&mut self, entry: StoredFontsetEntry, add: FontsetAddMode) {
        self.fallback = Some(apply_fontset_add(self.fallback.as_deref(), entry, add));
    }

    fn update_range(&mut self, from: u32, to: u32, entry: StoredFontsetEntry, add: FontsetAddMode) {
        let mut next = Vec::with_capacity(self.ranges.len() + 2);
        let mut cursor = from;

        for range in &self.ranges {
            if range.to < from {
                push_range_entry(&mut next, range.clone());
                continue;
            }
            if range.from > to {
                if cursor <= to {
                    push_range_entry(
                        &mut next,
                        RangeEntry {
                            from: cursor,
                            to,
                            entries: apply_fontset_add(None, entry.clone(), add),
                        },
                    );
                    cursor = to.saturating_add(1);
                }
                push_range_entry(&mut next, range.clone());
                continue;
            }

            if range.from < from {
                push_range_entry(
                    &mut next,
                    RangeEntry {
                        from: range.from,
                        to: from - 1,
                        entries: range.entries.clone(),
                    },
                );
            }

            if cursor < range.from {
                push_range_entry(
                    &mut next,
                    RangeEntry {
                        from: cursor,
                        to: range.from - 1,
                        entries: apply_fontset_add(None, entry.clone(), add),
                    },
                );
            }

            let overlap_from = range.from.max(from);
            let overlap_to = range.to.min(to);
            push_range_entry(
                &mut next,
                RangeEntry {
                    from: overlap_from,
                    to: overlap_to,
                    entries: apply_fontset_add(Some(&range.entries), entry.clone(), add),
                },
            );
            cursor = overlap_to.saturating_add(1);

            if range.to > to {
                push_range_entry(
                    &mut next,
                    RangeEntry {
                        from: to + 1,
                        to: range.to,
                        entries: range.entries.clone(),
                    },
                );
            }
        }

        if cursor <= to {
            push_range_entry(
                &mut next,
                RangeEntry {
                    from: cursor,
                    to,
                    entries: apply_fontset_add(None, entry, add),
                },
            );
        }

        self.ranges = next;
    }
}

/// Stage-4 W5/E13 upper extension trait over the eval-owned type.
#[doc(hidden)]
pub trait StoredFontSpecExt {
    fn for_rendering(&self) -> Self;

    fn matches_char(&self, code: u32) -> bool;
}

impl StoredFontSpecExt for StoredFontSpec {
    /// Rendering owns native glyph coverage; informational definition metadata
    /// is never copied into a rendering request.
    fn for_rendering(&self) -> Self {
        Self {
            family: self.family,
            registry: self.registry,
            lang: self.lang,
            weight: self.weight,
            slant: self.slant,
            width: self.width,
            // The :otf requirement is a matching constraint, not informational
            // metadata: rendering must keep rejecting fonts that fail it.
            otf: self.otf.clone(),
            size: self.size,
            definition: None,
            // Preserve `:script` representative-char constraints for native
            // candidate discovery (GNU `ftfont_spec_pattern` `src/ftfont.c:785-799`).
            ascii_match: StoredFontMatchProps {
                foundry: None,
                adstyle: None,
                script: self.ascii_match.script.clone(),
            },
        }
    }

    fn matches_char(&self, code: u32) -> bool {
        // GNU fontset-font checks FONT_DEF_ENCODING (slot 1), not the
        // separate FONT_DEF_REPERTORY. Rendering never calls this filter.
        self.definition.as_ref().is_none_or(|definition| {
            charset_contains_char(resolve_sym(definition.encoding), code).unwrap_or(true)
        })
    }
}

// The default bodies above are the implementation; this binds them to the
// upper-layer type that owns the state.

/// Stage-4 W5/E13 upper extension trait over the eval-owned type.
///
/// Crate-local: the only caller is this module's lookup pass, and its
/// `purpose` parameter is a crate-private enum.
pub(crate) trait FontSpecEntryExt: Sized {
    fn for_lookup(&self, code: u32, purpose: FontsetLookupPurpose) -> Option<Self>;
}

impl FontSpecEntryExt for FontSpecEntry {
    fn for_lookup(&self, code: u32, purpose: FontsetLookupPurpose) -> Option<Self> {
        match (self, purpose) {
            (Self::ExplicitNone, _) => Some(Self::ExplicitNone),
            (Self::Font(spec), FontsetLookupPurpose::Patterns) => {
                spec.matches_char(code).then(|| self.clone())
            }
            (Self::Font(spec), FontsetLookupPurpose::Rendering) => {
                // GNU fontset_find_font uses actual font_has_char, not the
                // font definition's encoding/repertory. Exclude that metadata
                // from native rendering requests without cloning large tables.
                Some(Self::Font(spec.for_rendering()))
            }
        }
    }
}

// The default bodies above are the implementation; this binds them to the
// upper-layer type that owns the state.

fn apply_fontset_add(
    existing: Option<&[StoredFontsetEntry]>,
    entry: StoredFontsetEntry,
    add: FontsetAddMode,
) -> SharedFontsetEntries {
    let entries = match add {
        FontsetAddMode::Overwrite => vec![entry],
        FontsetAddMode::Append => {
            let mut entries = existing.map(ToOwned::to_owned).unwrap_or_default();
            entries.push(entry);
            entries
        }
        FontsetAddMode::Prepend => {
            let mut entries = vec![entry];
            if let Some(existing) = existing {
                entries.extend_from_slice(existing);
            }
            entries
        }
    };
    SharedFontsetEntries::from_stored_entries(entries)
}

fn push_range_entry(ranges: &mut Vec<RangeEntry>, entry: RangeEntry) {
    if entry.from > entry.to {
        return;
    }
    if let Some(last) = ranges.last_mut()
        && last.entries == entry.entries
        && last.to.checked_add(1) == Some(entry.from)
    {
        last.to = entry.to;
        return;
    }
    ranges.push(entry);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
enum FontsetAddMode {
    #[strum(to_string = "overwrite")]
    Overwrite,
    #[strum(to_string = "append", serialize = ":append")]
    Append,
    #[strum(to_string = "prepend", serialize = ":prepend")]
    Prepend,
}

impl FontsetAddMode {
    fn from_lisp_value(add: Option<&Value>) -> Self {
        add.and_then(|value| value.as_bare_symbol_name())
            .and_then(|name| name.parse().ok())
            .unwrap_or(Self::Overwrite)
    }
}

static FONTSET_REGISTRY: OnceLock<RwLock<FontsetRegistry>> = OnceLock::new();

fn registry() -> &'static RwLock<FontsetRegistry> {
    FONTSET_REGISTRY.get_or_init(|| RwLock::new(FontsetRegistry::with_defaults()))
}

#[doc(hidden)]
pub fn reset_fontset_registry() {
    // The charset registry lives below display after the split; the charset
    // layer publishes the preferred identities through this hook whenever the
    // order changes (`set-charset-priority`, dump restore). Every Context
    // construction runs this reset, so the hook is installed before any change.
    neovm_text::emacs_core::substrate_hooks::install_charset_preference(publish_charset_preference);
    if let Ok(mut slot) = registry().write() {
        *slot = FontsetRegistry::with_defaults();
    }
}

#[doc(hidden)]
pub fn snapshot_fontset_registry() -> FontsetRegistrySnapshot {
    registry()
        .read()
        .map(|slot| {
            let mut alias_to_name: Vec<_> = slot
                .alias_to_name
                .iter()
                .map(|(alias, name)| (alias.to_lisp_string(), name.to_lisp_string()))
                .collect();
            alias_to_name.sort_by(|(left_alias, left_name), (right_alias, right_name)| {
                left_alias
                    .as_bytes()
                    .cmp(right_alias.as_bytes())
                    .then_with(|| left_name.as_bytes().cmp(right_name.as_bytes()))
            });

            let mut fontsets: Vec<_> = slot
                .fontsets
                .iter()
                .map(|(name, data)| {
                    (
                        name.to_lisp_string(),
                        FontsetDataSnapshot {
                            ranges: data
                                .ranges
                                .iter()
                                .map(|range| FontsetRangeEntrySnapshot {
                                    from: range.from,
                                    to: range.to,
                                    entries: range.entries.to_original_entries(),
                                })
                                .collect(),
                            fallback: data
                                .fallback
                                .as_ref()
                                .map(SharedFontsetEntries::to_original_entries),
                            ascii: data.ascii.as_ref().map(FontNameSpelling::to_lisp_string),
                        },
                    )
                })
                .collect();
            fontsets.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));

            FontsetRegistrySnapshot {
                ordered_names: slot
                    .ordered_names
                    .iter()
                    .map(FontNameSpelling::to_lisp_string)
                    .collect(),
                alias_to_name,
                fontsets,
                generation: slot.generation,
            }
        })
        .unwrap_or_else(|_| FontsetRegistrySnapshot {
            ordered_names: vec![fontset_name_lisp_string(DEFAULT_FONTSET_NAME)],
            alias_to_name: vec![(
                fontset_name_lisp_string(DEFAULT_FONTSET_ALIAS),
                fontset_name_lisp_string(DEFAULT_FONTSET_NAME),
            )],
            fontsets: vec![(
                fontset_name_lisp_string(DEFAULT_FONTSET_NAME),
                FontsetDataSnapshot::default(),
            )],
            generation: 1,
        })
}

#[doc(hidden)]
pub fn restore_fontset_registry(snapshot: FontsetRegistrySnapshot) {
    let alias_to_name = snapshot
        .alias_to_name
        .into_iter()
        .map(|(alias, name)| {
            (
                FontNameSpelling::from(&alias),
                FontNameSpelling::from(&name),
            )
        })
        .collect();
    let fontsets = snapshot
        .fontsets
        .into_iter()
        .map(|(name, data)| {
            (
                FontNameSpelling::from(&name),
                FontsetData {
                    ranges: data
                        .ranges
                        .into_iter()
                        .map(|range| RangeEntry {
                            from: range.from,
                            to: range.to,
                            entries: range.entries.into(),
                        })
                        .collect(),
                    fallback: data.fallback.map(SharedFontsetEntries::from),
                    ascii: data.ascii.map(|ascii| FontNameSpelling::from(&ascii)),
                },
            )
        })
        .collect();
    let restored = FontsetRegistry {
        ordered_names: snapshot
            .ordered_names
            .iter()
            .map(FontNameSpelling::from)
            .collect(),
        alias_to_name,
        fontsets,
        generation: snapshot.generation.max(1),
        auto_by_font: HashMap::new(),
        next_auto: 0,
    };
    if let Ok(mut slot) = registry().write() {
        *slot = restored;
    }
}

/// Font selection revision, including family/registry alternatives used while
/// resolving fontset entries. Captured rows and query caches share this edge.
pub fn fontset_generation() -> u64 {
    registry().read().map(|slot| slot.generation).unwrap_or(0)
}

/// Alternative selection policy changed without replacing a fontset rule.
/// Family-policy publishers bump this revision while holding their owner
/// write lock. Readers acquire the two owners separately and revalidate the
/// revision; no fontset lock may be held while acquiring the family owner.
pub(crate) fn invalidate_font_selection_policy() {
    if let Ok(mut slot) = registry().write() {
        slot.generation = slot.generation.wrapping_add(1);
    }
}

/// Mutation generation for `char-script-table` snapshots consumed outside
/// neovm-core. GNU's `face_for_char` consults that live table before fontset
/// fallback, so cached layout-side classifiers must observe its mutations.
pub fn char_script_table_generation() -> u64 {
    neovm_text::emacs_core::chartable::char_table_write_tick()
}

/// Effective ranges whose `char-script-table` value is `symbol`.
///
/// Owned numeric ranges keep the layout/font service independent of Lisp heap
/// lifetimes while preserving user changes to the live table.
pub fn symbol_script_ranges(char_script_table: Option<&Value>) -> Vec<(u32, u32)> {
    expand_script_symbol("symbol", char_script_table)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|target| match target {
            FontsetTarget::Range(from, to) => Some((from, to)),
            FontsetTarget::Fallback => None,
        })
        .collect()
}

#[doc(hidden)]
pub fn fontset_alias_alist_startup_value() -> Value {
    registry()
        .read()
        .map(|slot| slot.alias_alist_value())
        .unwrap_or(Value::NIL)
}

#[doc(hidden)]
pub fn fontset_list_value() -> Value {
    registry()
        .read()
        .map(|slot| slot.list_value())
        .unwrap_or(Value::NIL)
}

pub(crate) fn normalize_fontset_name(name: &str) -> String {
    name.to_ascii_lowercase()
}

pub(crate) fn fontset_registry_alias_from_xlfd(name: &str) -> Option<String> {
    let parts: Vec<&str> = name.split('-').collect();
    if parts.len() < 15 || parts.first().copied() != Some("") {
        return None;
    }
    let registry = parts.get(parts.len() - 2)?;
    let encoding = parts.last()?;
    let alias = format!(
        "{}-{}",
        registry.to_ascii_lowercase(),
        encoding.to_ascii_lowercase()
    );
    if alias.starts_with("fontset-") && alias.len() >= 9 {
        Some(alias)
    } else {
        None
    }
}

fn wildcard_fontset_pattern_to_regexp(pattern: &str) -> LispString {
    let full_xlfd = pattern.bytes().filter(|byte| *byte == b'-').count() >= 14;
    let mut regexp = String::with_capacity(pattern.len() + 3);
    regexp.push('^');
    for ch in pattern.chars() {
        match ch {
            '*' if full_xlfd => regexp.push_str("[^-]*"),
            '*' => regexp.push_str(".*"),
            '?' => regexp.push('.'),
            '[' | '.' | '\\' | '+' | '^' | '$' => {
                regexp.push('\\');
                regexp.push(ch);
            }
            _ => regexp.push(ch),
        }
    }
    regexp.push('$');
    LispString::from_utf8(&regexp)
}

#[doc(hidden)]
pub fn query_fontset_registry(pattern: &str, regexpp: bool) -> Option<String> {
    let pattern = normalize_fontset_name(pattern);
    registry().read().ok().and_then(|registry| {
        if regexpp || pattern.contains('*') || pattern.contains('?') {
            let regexp = if regexpp {
                LispString::from_utf8(&pattern)
            } else {
                wildcard_fontset_pattern_to_regexp(&pattern)
            };
            for name in &registry.ordered_names {
                let rendered = fontset_name_runtime(name);
                if neovm_text::emacs_core::regex::predicate_match_ignore_case(&regexp, &rendered)
                    .ok()?
                {
                    return Some(rendered);
                }
            }
            for (alias, name) in &registry.alias_to_name {
                let rendered_alias = fontset_name_runtime(alias);
                if neovm_text::emacs_core::regex::predicate_match_ignore_case(
                    &regexp,
                    &rendered_alias,
                )
                .ok()?
                {
                    return Some(fontset_name_runtime(name));
                }
            }
            return None;
        }

        if !pattern.contains('*') && !pattern.contains('?') {
            return registry
                .resolve_literal(&pattern)
                .map(|name| fontset_name_runtime(&name));
        }

        None
    })
}

pub(crate) fn resolve_fontset_name_arg(
    value: &Value,
    quoting: neovm_text::emacs_core::coding::TextQuotingStyle,
) -> Result<String, Flow> {
    match value.kind() {
        // Lisp `set-fontset-font` rewrites nil to the frame fontset before
        // calling here. A nil that still arrives is the default fontset, which
        // is also what `t` means. A direct Rust call with nil keeps that
        // mapping so batch tests do not require a GUI frame fontset.
        ValueKind::Nil | ValueKind::T => Ok(DEFAULT_FONTSET_NAME.to_string()),
        ValueKind::String => {
            let original = fontset_string_text(value).expect("checked string");
            let requested = normalize_fontset_name(&original);
            // GNU `check_fontset_name` (`src/fontset.c:1364-1391`) tries the
            // name as a literal and then as a pattern; both miss is an error.
            // The classic `(set-fontset-font (frame-parameter nil 'font) ...)`
            // idiom is served by the alias `fontset_from_font` records for
            // that XLFD, which the query above resolves.
            query_fontset_registry(&requested, false).ok_or_else(|| {
                // GNU's `error("Fontset `%s' does not exist")` passes the
                // message through `format-message`, so the quoting style is
                // part of the signal data.
                let message = neovm_text::emacs_core::coding::requote_c_error_message(
                    &format!("Fontset `{original}' does not exist"),
                    quoting,
                );
                signal("error", vec![Value::string(message)])
            })
        }
        ValueKind::Symbol(_) => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), *value],
        )),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), *value],
        )),
    }
}

pub fn matching_entries_for_char(ch: char) -> Vec<FontSpecEntry> {
    matching_entries_for_fontset(DEFAULT_FONTSET_NAME, ch)
}

/// Four-stage rendering groups matching GNU `fontset_font`
/// (`src/fontset.c:759-815`):
/// 1. `base_specific` (the face's base fontset specific char/range entries)
/// 2. `default_specific` (`Vdefault_fontset` specific entries, when `has_separate_default`)
/// 3. `base_fallback` (the face's base fontset fallback entries, unless stage 1 hit `nil`)
/// 4. `default_fallback` (`Vdefault_fontset` fallback entries, when `has_separate_default` and stage 2 did not hit `nil`)
#[derive(Clone, Debug)]
pub struct FontsetRenderingGroups<T = FontSpecEntry> {
    pub base_specific: Vec<T>,
    pub base_specific_range: Option<(u32, u32)>,
    pub default_specific: Vec<T>,
    pub default_specific_range: Option<(u32, u32)>,
    pub base_fallback: Vec<T>,
    pub base_fallback_repertories: Vec<Option<SymId>>,
    pub default_fallback: Vec<T>,
    pub default_fallback_repertories: Vec<Option<SymId>>,
    pub has_separate_default: bool,
}

impl<T> Default for FontsetRenderingGroups<T> {
    fn default() -> Self {
        Self {
            base_specific: Vec::new(),
            base_specific_range: None,
            default_specific: Vec::new(),
            default_specific_range: None,
            base_fallback: Vec::new(),
            base_fallback_repertories: Vec::new(),
            default_fallback: Vec::new(),
            default_fallback_repertories: Vec::new(),
            has_separate_default: false,
        }
    }
}

/// Rendering groups for `fontset` (`None` or default fontset name uses the
/// default fontset directly) following GNU `fontset_font`'s 4-stage priority.
pub fn rendering_groups_for_fontset_char(
    fontset: Option<&str>,
    ch: char,
) -> FontsetRenderingGroups {
    registry()
        .read()
        .map(|slot| slot.rendering_groups_for_fontset_char(fontset, ch))
        .unwrap_or_default()
}

/// Same four-stage groups as [`rendering_groups_for_fontset_char`], with GNU
/// `reorder_font_vector`'s `font_match_p (spec, face->ascii_face->font)`
/// exemption applied when `matches` returns true.
pub fn rendering_groups_for_fontset_char_matching(
    fontset: Option<&str>,
    ch: char,
    matches: &dyn Fn(&StoredFontSpec) -> bool,
) -> FontsetRenderingGroups {
    rendering_groups_for_fontset_char_matching_charset(fontset, ch, None, matches)
}

/// Same four-stage groups as [`rendering_groups_for_fontset_char_matching`],
/// plus GNU `fontset_find_font`'s optional `charset` text-property repertory
/// promotion (`src/fontset.c:573-592`, `:984-1003`, `:1050-1065`).
pub fn rendering_groups_for_fontset_char_matching_charset(
    fontset: Option<&str>,
    ch: char,
    preferred_charset: Option<SymId>,
    matches: &dyn Fn(&StoredFontSpec) -> bool,
) -> FontsetRenderingGroups {
    registry()
        .read()
        .map(|slot| {
            slot.rendering_groups_for_fontset_char_matching_charset(
                fontset,
                ch,
                preferred_charset,
                matches,
            )
        })
        .unwrap_or_default()
}

/// Resolve an explicit `charset` text/overlay property value to a canonical
/// preferred fontset repertory charset, remapping through the provided
/// `font-encoding-charset-alist` Lisp value exactly like GNU
/// `face_for_char` / `font_for_char` (`src/fontset.c:991-1003`, `:1058-1070`).
///
/// Uses Floyd's tortoise-and-hare cycle detection so a circular outer alist
/// terminates in finite time while preserving exact `assq_no_quit`
/// first-entry-wins semantics for finite lists.
pub fn preferred_charset_from_property_with_alist(prop: Value, alist: Value) -> Option<SymId> {
    let mut charset = prop.as_bare_symbol_id()?;
    if !charset_exists(resolve_sym(charset)) {
        return None;
    }
    let mut slow = alist;
    let mut fast = alist;
    let mut advance_slow = false;
    while fast.is_cons() {
        let entry = fast.cons_car();
        // Match GNU `assq_no_quit (charset, Vfont_encoding_charset_alist)`:
        // stop at the first entry whose key matches and validate only its cdr.
        if entry.is_cons() && entry.cons_car().as_bare_symbol_id() == Some(charset) {
            if let Some(mapped) = entry.cons_cdr().as_bare_symbol_id()
                && charset_exists(resolve_sym(mapped))
            {
                charset = mapped;
            }
            break;
        }
        fast = fast.cons_cdr();
        if advance_slow {
            slow = slow.cons_cdr();
        }
        advance_slow = !advance_slow;
        if fast.is_cons() && fast.bits() == slow.bits() {
            break;
        }
    }
    // Match GNU `CHARSET_SYMBOL_ID (charset)` (`src/fontset.c:999`): resolve
    // any charset alias to its canonical charset symbol on the evaluator thread.
    Some(charset_canonical_name(charset))
}

/// Snapshot `font-encoding-charset-alist` into GC-free `(source, mapped)` pairs
/// preserving GNU `assq_no_quit` first-entry-wins semantics (including entries
/// whose cdr is not a valid charset, stored as `(source, None)` so later
/// entries for the same key cannot shadow them).
///
/// Uses Floyd's tortoise-and-hare cycle detection on outer cons cells so a
/// circular `font-encoding-charset-alist` terminates immediately rather than
/// freezing redisplay.
pub fn parse_font_encoding_charset_alist(alist: Value) -> Vec<(SymId, Option<SymId>)> {
    let mut pairs: Vec<(SymId, Option<SymId>)> = Vec::new();
    let mut slow = alist;
    let mut fast = alist;
    let mut advance_slow = false;
    while fast.is_cons() {
        let entry = fast.cons_car();
        if entry.is_cons()
            && let Some(key) = entry.cons_car().as_bare_symbol_id()
            && !pairs.iter().any(|(existing, _)| *existing == key)
        {
            let target = entry
                .cons_cdr()
                .as_bare_symbol_id()
                .filter(|mapped| charset_exists(resolve_sym(*mapped)));
            pairs.push((key, target));
        }
        fast = fast.cons_cdr();
        if advance_slow {
            slow = slow.cons_cdr();
        }
        advance_slow = !advance_slow;
        if fast.is_cons() && fast.bits() == slow.bits() {
            break;
        }
    }
    pairs
}

/// Compare a live `font-encoding-charset-alist` value against a previously
/// parsed [`parse_font_encoding_charset_alist`] snapshot without allocating.
///
/// Mirrors [`parse_font_encoding_charset_alist`] exactly: first-entry-wins per
/// source symbol (including invalid targets recorded as `None`), with Floyd's
/// tortoise-and-hare cycle detection on the outer list spine.
pub fn font_encoding_charset_alist_matches_pairs(
    alist: Value,
    pairs: &[(SymId, Option<SymId>)],
) -> bool {
    let mut matched = 0usize;
    let mut slow = alist;
    let mut fast = alist;
    let mut advance_slow = false;
    while fast.is_cons() {
        let entry = fast.cons_car();
        if entry.is_cons()
            && let Some(key) = entry.cons_car().as_bare_symbol_id()
            && !pairs[..matched]
                .iter()
                .any(|(existing, _)| *existing == key)
        {
            let Some(&(expected_key, expected_target)) = pairs.get(matched) else {
                return false;
            };
            if expected_key != key {
                return false;
            }
            let target = entry
                .cons_cdr()
                .as_bare_symbol_id()
                .filter(|mapped| charset_exists(resolve_sym(*mapped)));
            if expected_target != target {
                return false;
            }
            matched += 1;
        }
        fast = fast.cons_cdr();
        if advance_slow {
            slow = slow.cons_cdr();
        }
        advance_slow = !advance_slow;
        if fast.is_cons() && fast.bits() == slow.bits() {
            break;
        }
    }
    matched == pairs.len()
}

/// Resolve an explicit `charset` text/overlay property value using a
/// pre-parsed [`parse_font_encoding_charset_alist`] snapshot.
pub fn preferred_charset_from_property_with_pairs(
    prop: Value,
    pairs: &[(SymId, Option<SymId>)],
) -> Option<SymId> {
    let mut charset = prop.as_bare_symbol_id()?;
    if !charset_exists(resolve_sym(charset)) {
        return None;
    }
    if let Some((_, Some(mapped))) = pairs.iter().find(|(key, _)| *key == charset) {
        charset = *mapped;
    }
    Some(charset_canonical_name(charset))
}

/// Resolve an explicit `charset` text/overlay property value to a preferred
/// fontset repertory charset, remapping through `font-encoding-charset-alist`
/// exactly like GNU `face_for_char` / `font_for_char`
/// (`src/fontset.c:991-1003`, `:1058-1070`).
pub fn preferred_charset_from_property(
    eval: &neovm_eval::emacs_core::eval::Context,
    prop: Value,
) -> Option<SymId> {
    let alist = eval.visible_variable_value_or_nil("font-encoding-charset-alist");
    preferred_charset_from_property_with_alist(prop, alist)
}

/// Whether `fontset`'s chains for `ch` contain a penalized entry whose order
/// an ASCII-font match could change.
pub fn fontset_char_needs_ascii_font_for_reordering(fontset: Option<&str>, ch: char) -> bool {
    registry()
        .read()
        .map(|slot| slot.fontset_char_needs_ascii_font_for_reordering(fontset, ch))
        .unwrap_or(false)
}

/// Publish GNU `current-iso639-language` from the live evaluator so
/// `reorder_font_vector`'s `:lang` penalty matches the active language
/// environment on both canonical and detached-worker lookups.
pub fn refresh_current_iso639_language(eval: &neovm_eval::emacs_core::eval::Context) -> bool {
    let Some(value) = eval.builtin_var_value_by_name("current-iso639-language") else {
        return native_policy::publish_current_iso639_languages_slice(&[]);
    };
    if value.is_nil() {
        return native_policy::publish_current_iso639_languages_slice(&[]);
    }
    if let Some(id) = value.as_bare_symbol_id() {
        return native_policy::publish_current_iso639_languages_slice(&[id]);
    }
    let mut languages = Vec::new();
    if value.is_cons() {
        for item in list_to_vec(&value) {
            if let Some(id) = item.as_bare_symbol_id() {
                languages.push(id);
            }
        }
    }
    native_policy::publish_current_iso639_languages_slice(&languages)
}

fn lookup_group(
    entries: &SharedFontsetEntries,
    code: u32,
    purpose: FontsetLookupPurpose,
) -> Vec<FontSpecEntry> {
    entries
        .iter()
        .filter_map(|entry| entry.original().for_lookup(code, purpose))
        .collect()
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn matching_entries_for_fontset(name: &str, ch: char) -> Vec<FontSpecEntry> {
    let name = fontset_name_spelling(name);
    registry()
        .read()
        .map(|slot| slot.matching_entries_for_char(&name, ch, FontsetLookupPurpose::Rendering))
        .unwrap_or_default()
}

#[doc(hidden)]
pub fn fontset_font(
    name: &Value,
    ch: char,
    all: bool,
    quoting: neovm_text::emacs_core::coding::TextQuotingStyle,
) -> Result<Value, Flow> {
    let fontset_name = resolve_fontset_name_arg(name, quoting)?;
    let name = fontset_name_spelling(&fontset_name);
    let entries = registry()
        .read()
        .map(|slot| slot.matching_entries_for_char(&name, ch, FontsetLookupPurpose::Patterns))
        .unwrap_or_default();

    let mut patterns = Vec::new();
    for entry in entries {
        match entry {
            FontSpecEntry::ExplicitNone => return Ok(Value::NIL),
            FontSpecEntry::Font(spec) => {
                let family = spec
                    .family
                    .map(|sym| Value::string(resolve_sym(sym)))
                    .unwrap_or(Value::NIL);
                let registry = spec
                    .registry
                    .map(|sym| Value::string(resolve_sym(sym)))
                    .unwrap_or(Value::NIL);
                let pattern = Value::cons(family, registry);
                if !all {
                    return Ok(pattern);
                }
                patterns.push(pattern);
            }
        }
    }

    if all {
        Ok(Value::list(patterns))
    } else {
        Ok(Value::NIL)
    }
}

#[doc(hidden)]
pub fn new_fontset(
    name: &str,
    fontlist: &Value,
    char_script_table: Option<&Value>,
    charset_script_alist: Option<&Value>,
    font_encoding_alist: Option<&Value>,
) -> Result<String, Flow> {
    new_fontset_with_scripts(
        name,
        fontlist,
        char_script_table,
        charset_script_alist,
        font_encoding_alist,
        None,
    )
}

#[doc(hidden)]
pub fn new_fontset_with_scripts(
    name: &str,
    fontlist: &Value,
    char_script_table: Option<&Value>,
    charset_script_alist: Option<&Value>,
    font_encoding_alist: Option<&Value>,
    script_representative_chars: Option<&Value>,
) -> Result<String, Flow> {
    let requested_name = normalize_fontset_name(name);
    let canonical_name =
        query_fontset_registry(&requested_name, false).unwrap_or_else(|| requested_name.clone());
    let alias = if canonical_name != requested_name {
        None
    } else {
        Some(
            fontset_registry_alias_from_xlfd(&canonical_name).ok_or_else(|| {
                signal(
                    "error",
                    vec![Value::string("Fontset name must be in XLFD format")],
                )
            })?,
        )
    };

    let mut rules = Vec::new();
    for entry in list_to_vec(fontlist) {
        let parts = list_to_vec(&entry);
        if parts.is_empty() {
            continue;
        }
        let targets = expand_target(&parts[0], char_script_table, charset_script_alist, false)?;
        let mut entries = Vec::new();
        for spec in parts.iter().skip(1) {
            entries.push(parse_font_spec_entry_with_scripts(
                spec,
                font_encoding_alist,
                script_representative_chars,
            )?);
        }
        for target in targets {
            rules.push((target, entries.clone()));
        }
    }

    // GNU `Fnew_fontset` (`src/fontset.c:1740-1749`) derives the ASCII font
    // from the XLFD with `FONT_REGISTRY_INDEX` replaced by `iso8859-1`.
    let existed = query_fontset_registry(&requested_name, false).is_some();
    let ascii = fontset_ascii_xlfd_for_new_fontset(&canonical_name);
    let mut slot = registry().write().map_err(|_| {
        signal(
            "error",
            vec![Value::string("Fontset registry lock poisoned")],
        )
    })?;
    let registered = slot.register_fontset(
        fontset_name_spelling(&canonical_name),
        alias.as_deref().map(fontset_name_spelling),
    );
    slot.replace_rules(&registered, rules);
    if !existed {
        slot.set_ascii(&registered, ascii);
    }
    Ok(fontset_name_runtime(&registered))
}

/// The frame-visible effect of a `set-fontset-font` that changed a fontset's
/// ASCII font (`src/fontset.c:1662-1700`).
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct FontsetAsciiChange {
    /// The fontset's canonical `FONTSET_NAME`, what `FRAME_FONTSET` stores.
    pub fontset: String,
    /// The font spec GNU opens with `font_load_for_lface` for each frame whose
    /// fontset this is.
    pub font_spec: Value,
}

/// Test and worker entry point: the default `grave` quoting style.
#[doc(hidden)]
pub fn set_fontset_font(
    fontset: &Value,
    characters: &Value,
    font_spec: &Value,
    add: Option<&Value>,
    char_script_table: Option<&Value>,
    charset_script_alist: Option<&Value>,
    font_encoding_alist: Option<&Value>,
) -> Result<Option<FontsetAsciiChange>, Flow> {
    set_fontset_font_quoted(
        fontset,
        characters,
        font_spec,
        add,
        char_script_table,
        charset_script_alist,
        font_encoding_alist,
        neovm_text::emacs_core::coding::TextQuotingStyle::Grave,
    )
}

/// The Lisp entry point, with the caller's `text-quoting-style`.
#[doc(hidden)]
pub fn set_fontset_font_quoted(
    fontset: &Value,
    characters: &Value,
    font_spec: &Value,
    add: Option<&Value>,
    char_script_table: Option<&Value>,
    charset_script_alist: Option<&Value>,
    font_encoding_alist: Option<&Value>,
    quoting: neovm_text::emacs_core::coding::TextQuotingStyle,
) -> Result<Option<FontsetAsciiChange>, Flow> {
    set_fontset_font_quoted_with_scripts(
        fontset,
        characters,
        font_spec,
        add,
        char_script_table,
        charset_script_alist,
        font_encoding_alist,
        None,
        quoting,
    )
}

/// The Lisp entry point, carrying `script-representative-chars` for GNU
/// `font_match_p` (`src/font.c:2483-2518`) in `reorder_font_vector`.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn set_fontset_font_quoted_with_scripts(
    fontset: &Value,
    characters: &Value,
    font_spec: &Value,
    add: Option<&Value>,
    char_script_table: Option<&Value>,
    charset_script_alist: Option<&Value>,
    font_encoding_alist: Option<&Value>,
    script_representative_chars: Option<&Value>,
    quoting: neovm_text::emacs_core::coding::TextQuotingStyle,
) -> Result<Option<FontsetAsciiChange>, Flow> {
    let fontset_name = resolve_fontset_name_arg(fontset, quoting)?;
    let add_mode = FontsetAddMode::from_lisp_value(add);
    let ascii_changed = ascii_font_changed(characters);
    // GNU sorts these checks before FONTSET_ADD: the ASCII font must exist,
    // and an `append` only adds another font when ASCII already has one.
    let ascii_append_only = ascii_changed
        && matches!(add_mode, FontsetAddMode::Append)
        && fontset_has_ascii_entry(&fontset_name);
    let ascii_changed = ascii_changed && !ascii_append_only;
    if ascii_changed && font_spec.is_nil() {
        return Err(signal(
            "error",
            vec![Value::string("Can't set ASCII font to nil")],
        ));
    }
    let entry = parse_font_spec_entry_with_scripts(
        font_spec,
        font_encoding_alist,
        script_representative_chars,
    )?;
    let targets = expand_target(characters, char_script_table, charset_script_alist, true)?;

    let mut slot = registry().write().map_err(|_| {
        signal(
            "error",
            vec![Value::string("Fontset registry lock poisoned")],
        )
    })?;
    let canonical = slot.register_fontset(fontset_name_spelling(&fontset_name), None);
    slot.update_targets(&canonical, targets, entry, add_mode);
    if !ascii_changed {
        return Ok(None);
    }
    // `set_fontset_ascii (fontset_obj, fontname)`, then
    // `update_auto_fontset_alist` drops the fontset from `auto_fontset_alist`.
    slot.set_ascii(&canonical, ascii_fontname_for_spec(font_spec));
    slot.detach_auto_fontset(&canonical);
    Ok(Some(FontsetAsciiChange {
        fontset: fontset_name_runtime(&canonical),
        font_spec: ascii_open_spec(font_spec),
    }))
}

/// GNU `Fset_fontset_font`'s `ascii_changed` (`src/fontset.c:1607-1622`):
/// a character below 0x80 (only the full 0..0x7F range is allowed there), the
/// `latin` script, or a charset whose `ascii_compatible_p` is set.
fn ascii_font_changed(characters: &Value) -> bool {
    match characters.kind() {
        ValueKind::Fixnum(_) => false,
        ValueKind::Cons => {
            let from = characters.cons_car().as_fixnum().unwrap_or(-1);
            let to = characters.cons_cdr().as_fixnum().unwrap_or(-1);
            from == 0 && to >= 0x7F
        }
        ValueKind::Symbol(id) => {
            let name = resolve_sym(id);
            name == "latin" || neovm_text::emacs_core::charset::charset_ascii_compatible(name)
        }
        _ => false,
    }
}

fn fontset_has_ascii_entry(fontset_name: &str) -> bool {
    registry()
        .read()
        .ok()
        .and_then(|slot| {
            let canonical = slot.resolve_literal(&normalize_fontset_name(fontset_name))?;
            slot.fontsets
                .get(&canonical)
                .map(|data| data.has_entry_at(0))
        })
        .unwrap_or(false)
}

/// GNU `fontname` for a font-spec argument: the XLFD a font-spec renders to,
/// or the string itself.
fn ascii_fontname_for_spec(font_spec: &Value) -> Option<FontNameSpelling> {
    match font_spec.kind() {
        ValueKind::String => font_spec.as_lisp_string().map(FontNameSpelling::from),
        ValueKind::Veclike(VecLikeType::Vector) => {
            let rendered = crate::emacs_core::font::font_xlfd_name(vec![*font_spec, Value::NIL])
                .ok()
                .filter(|value| value.is_string())
                .and_then(|value| crate::emacs_core::font::font_string_text(&value))?;
            Some(FontNameSpelling::from_utf8(&rendered))
        }
        ValueKind::Cons => {
            let spec = font_spec_vector_from_cons(font_spec);
            let rendered = crate::emacs_core::font::font_xlfd_name(vec![spec, Value::NIL])
                .ok()
                .filter(|value| value.is_string())
                .and_then(|value| crate::emacs_core::font::font_string_text(&value))?;
            Some(FontNameSpelling::from_utf8(&rendered))
        }
        _ => None,
    }
}

/// The opening request for the frame's default face. A cons spec is
/// `(FAMILY . REGISTRY)`; `font_load_for_lface` cannot open it directly.
fn ascii_open_spec(font_spec: &Value) -> Value {
    if font_spec.is_cons() {
        font_spec_vector_from_cons(font_spec)
    } else {
        *font_spec
    }
}

fn font_spec_vector_from_cons(font_spec: &Value) -> Value {
    let mut elems = vec![Value::keyword(crate::emacs_core::font::FONT_SPEC_TAG)];
    if let Some(family) = crate::emacs_core::font::font_string_text(&font_spec.cons_car()) {
        elems.push(Value::keyword("family"));
        elems.push(Value::string(family));
    }
    if let Some(registry) = crate::emacs_core::font::font_string_text(&font_spec.cons_cdr()) {
        elems.push(Value::keyword("registry"));
        elems.push(Value::string(registry));
    }
    Value::vector(elems)
}

/// GNU `Fnew_fontset`'s ASCII font: the XLFD with registry `iso8859-1`.
fn fontset_ascii_xlfd_for_new_fontset(name: &str) -> Option<FontNameSpelling> {
    let mut elems = vec![Value::keyword(crate::emacs_core::font::FONT_SPEC_TAG)];
    if !crate::emacs_core::font::font_parse_name_value(&mut elems, &Value::string(name)).ok()? {
        return None;
    }
    let xlfd = super::font::fontset_xlfd_with_registry(&Value::vector(elems), "iso8859-1")?;
    Some(FontNameSpelling::from_utf8(&xlfd))
}

fn parse_font_spec_entry(
    value: &Value,
    font_encoding_alist: Option<&Value>,
) -> Result<FontSpecEntry, Flow> {
    parse_font_spec_entry_with_scripts(value, font_encoding_alist, None)
}

fn parse_font_spec_entry_with_scripts(
    value: &Value,
    font_encoding_alist: Option<&Value>,
    script_representative_chars: Option<&Value>,
) -> Result<FontSpecEntry, Flow> {
    match value.kind() {
        ValueKind::Nil => Ok(FontSpecEntry::ExplicitNone),
        ValueKind::Cons => {
            let pair_car = value.cons_car();
            let pair_cdr = value.cons_cdr();
            let mut spec = StoredFontSpec {
                family: intern_font_name_value(&pair_car),
                registry: value_text(&pair_cdr)
                    .map(|registry| intern(&registry.to_ascii_lowercase())),
                lang: None,
                weight: None,
                slant: None,
                width: None,
                otf: None,
                size: None,
                definition: None,
                ascii_match: StoredFontMatchProps::default(),
            };
            spec.definition = Some(resolve_font_definition(&spec, font_encoding_alist));
            Ok(FontSpecEntry::Font(spec))
        }
        // GNU `Fset_fontset_font`: `font_spec = Ffont_spec (:name FONTNAME)`.
        // The name goes through the one font-name parser, so "Family-9"
        // and ":pixelsize=13" name a size, not one family called "Family-9".
        ValueKind::String => {
            let mut elems = vec![Value::keyword(crate::emacs_core::font::FONT_SPEC_TAG)];
            if !crate::emacs_core::font::font_parse_name_value(&mut elems, value)? {
                // `Ffont_spec` signals a plain error for a name it cannot parse.
                return Err(signal(
                    "error",
                    vec![Value::string(format!(
                        "Invalid font name: {}",
                        crate::emacs_core::font::font_string_text(value).unwrap_or_default()
                    ))],
                ));
            }
            let mut spec = parse_font_vector(&elems, script_representative_chars);
            spec.definition = Some(resolve_font_definition(&spec, font_encoding_alist));
            Ok(FontSpecEntry::Font(spec))
        }
        ValueKind::Veclike(VecLikeType::Vector) => {
            let items = value.as_vector_data().unwrap().clone();
            let mut spec = parse_font_vector(&items, script_representative_chars);
            spec.definition = Some(resolve_font_definition(&spec, font_encoding_alist));
            Ok(FontSpecEntry::Font(spec))
        }
        _ => Err(signal(
            "font",
            vec![Value::string("Invalid font-spec"), *value],
        )),
    }
}

fn parse_font_vector(
    items: &[Value],
    script_representative_chars: Option<&Value>,
) -> StoredFontSpec {
    // GNU reads the spec's slots (`AREF (font_spec, FONT_FAMILY_INDEX)` and
    // the like). A `:name` extra property is not re-read here: `font-spec`
    // has already parsed it into the slots.
    let family =
        font_vector_get_flexible(items, "family").and_then(|value| intern_font_name_value(&value));
    let registry = font_vector_get_flexible(items, "registry")
        .and_then(|value| value_text(&value))
        .map(|registry| intern(&registry.to_ascii_lowercase()));
    let lang = font_vector_get_flexible(items, "lang")
        .and_then(|value| value_text(&value))
        .map(|lang| intern(&lang.to_ascii_lowercase()));
    let weight = font_vector_get_flexible(items, "weight")
        .and_then(|value| value_text(&value))
        .and_then(|weight| FontWeight::from_symbol(&weight));
    let slant = font_vector_get_flexible(items, "slant")
        .and_then(|value| value_text(&value))
        .and_then(|slant| FontSlant::from_symbol(&slant));
    let width = font_vector_get_flexible(items, "width")
        .and_then(|value| value_text(&value))
        .and_then(|width| FontWidth::from_symbol(&width));
    let otf =
        font_vector_get_flexible(items, "otf").and_then(|value| parse_stored_otf_spec(&value));
    let size = parse_stored_font_size(items);
    let ascii_match = StoredFontMatchProps {
        foundry: font_vector_get_flexible(items, "foundry")
            .and_then(|value| intern_font_name_value(&value)),
        adstyle: font_vector_get_flexible(items, "adstyle")
            .and_then(|value| intern_font_name_value(&value)),
        script: font_vector_get_flexible(items, "script").and_then(|value| match value.kind() {
            ValueKind::Symbol(name) if !value.is_nil() => Some(StoredFontScript {
                name,
                representative: script_representative_chars_for(
                    &value,
                    script_representative_chars,
                ),
            }),
            _ => None,
        }),
    };

    StoredFontSpec {
        family,
        registry,
        lang,
        weight,
        slant,
        width,
        otf,
        size,
        definition: None,
        ascii_match,
    }
}

/// `(assq SCRIPT script-representative-chars)` as GNU `font_match_p` reads it
/// (`src/font.c:2485-2518`): a list entry needs every character, a vector
/// entry at least one; non-characters are skipped; any other entry, or none,
/// does not constrain the match.
fn script_representative_chars_for(
    script: &Value,
    table: Option<&Value>,
) -> ScriptRepresentativeChars {
    let Some(entry) = table
        .into_iter()
        .flat_map(list_to_vec)
        .find(|entry| entry.is_cons() && entry.cons_car().bits() == script.bits())
    else {
        return ScriptRepresentativeChars::Unconstrained;
    };
    let chars = entry.cons_cdr();
    let characters = |items: Vec<Value>| -> Vec<u32> {
        items
            .into_iter()
            .filter_map(|item| item.as_fixnum())
            .filter(|code| (0..=0x3F_FFFF).contains(code))
            .map(|code| code as u32)
            .collect()
    };
    if chars.is_cons() {
        ScriptRepresentativeChars::All(characters(list_to_vec(&chars)))
    } else if let Some(items) = chars.as_vector_data() {
        ScriptRepresentativeChars::Any(characters(items.to_vec()))
    } else {
        ScriptRepresentativeChars::Unconstrained
    }
}

/// GNU `font_pixel_size` (`src/font.c`): a fixnum is already pixels, nil is
/// absent, and a float is points. DPI is recorded only for the point form;
/// the frame resolution supplies it at open time when the spec has none.
fn parse_stored_font_size(items: &[Value]) -> Option<StoredFontSize> {
    let size = font_vector_get_flexible(items, "size")?;
    if size.is_nil() {
        return None;
    }
    if let Some(pixels) = size.as_fixnum() {
        return Some(StoredFontSize::Pixels(pixels));
    }
    let points = size.as_float()?;
    let dpi = font_vector_get_flexible(items, "dpi").and_then(|value| value.as_fixnum());
    Some(StoredFontSize::Points {
        bits: points.to_bits(),
        dpi,
    })
}

/// GNU `font_prop_validate_otf` value shape -> the stored requirement.
///
/// `font-spec` rejects a malformed `:otf` (see `normalize_font_prop_value`), so
/// a well-formed value is `(SCRIPT [LANGSYS [GSUB [GPOS]]])` with symbol tags.
/// A raw fontset entry that still carries a malformed value stores no
/// requirement rather than failing the lookup.
pub(crate) fn parse_stored_otf_spec(value: &Value) -> Option<StoredOtfSpec> {
    if !value.is_cons() {
        return None;
    }
    let script = value_text(&value.cons_car())?;
    let mut rest = value.cons_cdr();
    let mut slot = 0;
    let mut langsys = StoredOtfLangsys::Default;
    let mut gsub = None;
    let mut gpos = None;
    while !rest.is_nil() && slot < 3 {
        if !rest.is_cons() {
            return None;
        }
        let item = rest.cons_car();
        match slot {
            0 => {
                // GNU's second-slot validator check re-tests XCAR(val), so any
                // non-nil value reaches font_check_otf; a non-symbol can never
                // `eq` a langsys tag and therefore rejects every font.
                langsys = if item.is_nil() {
                    StoredOtfLangsys::Default
                } else if let Some(text) = value_symbol_text(&item) {
                    StoredOtfLangsys::Named(text)
                } else {
                    // GNU compares LANGSYS with `eq` against the tag symbols
                    // read from the font, so a non-symbol never matches.
                    StoredOtfLangsys::Unmatchable
                };
            }
            1 => gsub = parse_stored_otf_features(&item),
            _ => gpos = parse_stored_otf_features(&item),
        }
        rest = rest.cons_cdr();
        slot += 1;
    }
    Some(StoredOtfSpec {
        script,
        langsys,
        gsub,
        gpos,
    })
}

/// `(FEATURE ... [nil FEATURE ...])`: before `nil` the features are required,
/// after it they are forbidden (`src/font.c` `font_check_otf_features`).
fn parse_stored_otf_features(value: &Value) -> Option<StoredOtfFeatures> {
    if value.is_nil() {
        return None;
    }
    let mut features = StoredOtfFeatures::default();
    let mut negative = false;
    let mut tail = *value;
    while tail.is_cons() {
        let item = tail.cons_car();
        if item.is_nil() {
            negative = true;
        } else {
            let tag = value_text(&item)?;
            if negative {
                features.forbidden.push(tag);
            } else {
                features.required.push(tag);
            }
        }
        tail = tail.cons_cdr();
    }
    if !tail.is_nil() {
        return None;
    }
    Some(features)
}

/// Issue #131: intern a font family/name Value faithfully. String values keep
/// their real Emacs bytes (`intern_lisp_string`); symbol values are already
/// interned, so reuse their id. Avoids the PUA-sentinel storage round-trip.
fn intern_font_name_value(value: &Value) -> Option<neovm_value::intern::SymId> {
    match value.kind() {
        ValueKind::String => value
            .as_lisp_string()
            .map(neovm_value::intern::intern_lisp_string),
        ValueKind::Symbol(id) => Some(id),
        _ => None,
    }
}

fn resolve_font_definition(
    spec: &StoredFontSpec,
    font_encoding_alist: Option<&Value>,
) -> FontDefinitionMetadata {
    let symbol_utf8 = |symbol: Option<SymId>| {
        symbol
            .map(resolve_sym_lisp_string)
            .map(|name| name.as_utf8_str())
            .unwrap_or(Some(""))
    };
    let (Some(family), Some(registry)) = (symbol_utf8(spec.family), symbol_utf8(spec.registry))
    else {
        return default_ascii_definition();
    };
    let font_name = format!("{family}-{registry}");
    font_encoding_alist
        .and_then(|alist| lookup_font_encoding(alist, &font_name))
        // GNU defaults both slots to Qascii when no encoding pattern matches.
        .unwrap_or_else(default_ascii_definition)
}

fn default_ascii_definition() -> FontDefinitionMetadata {
    let encoding = intern("ascii");
    FontDefinitionMetadata {
        encoding,
        repertory: Some(FontRepertory::Charset(encoding)),
    }
}

fn lookup_font_encoding(
    font_encoding_alist: &Value,
    font_name: &str,
) -> Option<FontDefinitionMetadata> {
    for entry in list_to_vec(font_encoding_alist) {
        if !entry.is_cons() {
            continue;
        }
        let pair_car = entry.cons_car();
        let pair_cdr = entry.cons_cdr();
        let Some(pattern) = pair_car.as_lisp_string() else {
            continue;
        };
        if neovm_text::emacs_core::regex::predicate_match_ignore_case(pattern, font_name)
            .unwrap_or(false)
            && let Some(definition) = font_encoding_definition(&pair_cdr)
        {
            return Some(definition);
        }
    }
    None
}

fn font_encoding_definition(value: &Value) -> Option<FontDefinitionMetadata> {
    match value.kind() {
        // GNU stores the encoding as a charset id (`CHARSET_SYMBOL_ID`), so an
        // alias is resolved here, once, rather than at every lookup.
        ValueKind::Symbol(encoding) => {
            charset_exists(resolve_sym(encoding)).then(|| FontDefinitionMetadata {
                encoding: charset_canonical_name(encoding),
                repertory: Some(FontRepertory::Charset(encoding)),
            })
        }
        ValueKind::Cons => {
            let encoding = value.cons_car().as_bare_symbol_id()?;
            if !charset_exists(resolve_sym(encoding)) {
                return None;
            }
            let encoding = charset_canonical_name(encoding);
            let repertory = value.cons_cdr();
            Some(FontDefinitionMetadata {
                encoding,
                repertory: if repertory.is_nil() {
                    None
                } else {
                    Some(font_repertory_value(&repertory)?)
                },
            })
        }
        _ => None,
    }
}

fn font_repertory_value(value: &Value) -> Option<FontRepertory> {
    match value.kind() {
        ValueKind::Symbol(id) => {
            charset_exists(resolve_sym(id)).then_some(FontRepertory::Charset(id))
        }
        ValueKind::Veclike(_) if is_char_table(value) => {
            let mut ranges = Vec::new();
            for_each_non_nil_char_table_run(value, |key, _| {
                if let Some((from, to)) = value_to_range(&key) {
                    ranges.push((from, to));
                }
            });
            Some(FontRepertory::CharTableRanges(ranges))
        }
        _ => None,
    }
}

fn expand_target(
    target: &Value,
    char_script_table: Option<&Value>,
    charset_script_alist: Option<&Value>,
    enforce_ascii_rules: bool,
) -> Result<Vec<FontsetTarget>, Flow> {
    match target.kind() {
        ValueKind::Nil => Ok(vec![FontsetTarget::Fallback]),
        ValueKind::Fixnum(ch) => {
            let code = ch as u32;
            if enforce_ascii_rules && code < 0x80 {
                return Err(signal(
                    "error",
                    vec![Value::string("Can't set a font for partial ASCII range")],
                ));
            }
            Ok(vec![FontsetTarget::Range(code, code)])
        }
        ValueKind::Cons => {
            let pair_car = target.cons_car();
            let pair_cdr = target.cons_cdr();
            let from = expect_target_char(&pair_car)?;
            let to = expect_target_char(&pair_cdr)?;
            if from > to {
                return Ok(vec![FontsetTarget::Range(to, from)]);
            }
            if enforce_ascii_rules && from < 0x80 && !(from == 0 && to >= 0x7F) {
                return Err(signal(
                    "error",
                    vec![Value::string("Can't set a font for partial ASCII range")],
                ));
            }
            Ok(vec![FontsetTarget::Range(from, to)])
        }
        ValueKind::Symbol(id) => {
            let symbol_name = resolve_sym(id).to_string();
            let targets = expand_script_symbol(&symbol_name, char_script_table)
                .or_else(|| {
                    charset_target_ranges(resolve_sym(id)).map(|ranges| {
                        ranges
                            .into_iter()
                            .map(|(from, to)| FontsetTarget::Range(from, to))
                            .collect()
                    })
                })
                .or_else(|| {
                    charset_script_alist
                        .and_then(|alist| lookup_charset_script(alist, &symbol_name))
                        .and_then(|script| expand_script_symbol(&script, char_script_table))
                })
                .unwrap_or_default();
            if targets.is_empty() {
                return Err(signal(
                    "error",
                    vec![Value::string(format!(
                        "Invalid script or charset name: {symbol_name}"
                    ))],
                ));
            }
            Ok(targets)
        }
        _ => Err(signal(
            "error",
            vec![Value::string(
                "Invalid second argument for setting a font in a fontset",
            )],
        )),
    }
}

fn expand_script_symbol(
    name: &str,
    char_script_table: Option<&Value>,
) -> Option<Vec<FontsetTarget>> {
    let table = char_script_table?;
    let target = Value::from_sym_id(intern(name));
    let mut ranges = Vec::new();
    for_each_non_nil_char_table_run(table, |key, value| {
        if value != target {
            return;
        }
        if let Some((from, to)) = value_to_range(&key) {
            ranges.push(FontsetTarget::Range(from, to));
        }
    });
    (!ranges.is_empty()).then_some(ranges)
}

fn lookup_charset_script(alist: &Value, charset_name: &str) -> Option<String> {
    let target = Value::from_sym_id(intern(charset_name));
    let mut cursor = *alist;
    loop {
        match cursor.kind() {
            ValueKind::Nil => return None,
            ValueKind::Cons => {
                let pair_car = cursor.cons_car();
                let pair_cdr = cursor.cons_cdr();
                if pair_car.is_cons() {
                    let entry_car = pair_car.cons_car();
                    let entry_cdr = pair_car.cons_cdr();
                    if entry_car == target {
                        return value_text(&entry_cdr);
                    }
                }
                cursor = pair_cdr;
            }
            _ => return None,
        }
    }
}

fn value_to_range(value: &Value) -> Option<(u32, u32)> {
    match value.kind() {
        ValueKind::Fixnum(ch) => Some((ch as u32, ch as u32)),
        ValueKind::Cons => {
            let pair_car = value.cons_car();
            let pair_cdr = value.cons_cdr();
            let from = expect_target_char(&pair_car).ok()?;
            let to = expect_target_char(&pair_cdr).ok()?;
            Some((from.min(to), from.max(to)))
        }
        _ => None,
    }
}

fn expect_target_char(value: &Value) -> Result<u32, Flow> {
    match value.kind() {
        ValueKind::Fixnum(ch) => Ok(ch as u32),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("characterp"), *value],
        )),
    }
}

fn list_to_vec(value: &Value) -> Vec<Value> {
    let mut cursor = *value;
    let mut items = Vec::new();
    loop {
        match cursor.kind() {
            ValueKind::Nil => return items,
            ValueKind::Cons => {
                let pair_car = cursor.cons_car();
                let pair_cdr = cursor.cons_cdr();
                items.push(pair_car);
                cursor = pair_cdr;
            }
            _ => {
                items.push(cursor);
                return items;
            }
        }
    }
}

fn value_text(value: &Value) -> Option<String> {
    match value.kind() {
        ValueKind::String => fontset_string_text(value),
        ValueKind::Symbol(id) => Some(resolve_sym(id).to_string()),
        _ => None,
    }
}

/// Only a symbol can `eq` an OpenType tag symbol in GNU's matcher.
fn value_symbol_text(value: &Value) -> Option<String> {
    match value.kind() {
        ValueKind::Symbol(id) => Some(resolve_sym(id).to_string()),
        _ => None,
    }
}

fn font_vector_get_flexible(items: &[Value], prop: &str) -> Option<Value> {
    let prop_norm = prop.trim_start_matches(':');
    let mut index = 1usize;
    while index + 1 < items.len() {
        let key_norm = match items[index].kind() {
            ValueKind::Symbol(id) => resolve_sym(id).trim_start_matches(':'),
            _ => {
                index += 2;
                continue;
            }
        };
        if key_norm == prop_norm {
            return Some(items[index + 1]);
        }
        index += 2;
    }
    None
}

/// GNU `fontset_from_font` target (`src/fontset.c`).
///
/// `find_font_encoding` (`src/font.c`) matches `font-encoding-alist` against
/// the registry name. A cons value uses its CDR. A CDR that is not a charset,
/// including nil, becomes `latin`, which is why `iso10646-1` does not steal
/// characters outside the latin script from a sized `t` entry. A charset
/// symbol is used as itself. No match is `latin`.
fn fontset_from_font_target(registry: &str, font_encoding_alist: Option<&Value>) -> String {
    let Some(alist) = font_encoding_alist else {
        return "latin".to_string();
    };
    for entry in list_to_vec(alist) {
        if !entry.is_cons() {
            continue;
        }
        let pattern_value = entry.cons_car();
        let Some(pattern) = pattern_value.as_lisp_string() else {
            continue;
        };
        if !neovm_text::emacs_core::regex::predicate_match_ignore_case(pattern, registry)
            .unwrap_or(false)
        {
            continue;
        }
        let value = entry.cons_cdr();
        let target = match value.kind() {
            ValueKind::Symbol(id) if charset_exists(resolve_sym(id)) => {
                Some(resolve_sym(id).to_string())
            }
            ValueKind::Cons => {
                let Some(encoding) = value.cons_car().as_bare_symbol_id() else {
                    continue;
                };
                if !charset_exists(resolve_sym(encoding)) {
                    continue;
                }
                let repertory = value.cons_cdr();
                if repertory.is_nil() {
                    Some("latin".to_string())
                } else if let Some(id) = repertory.as_bare_symbol_id() {
                    if charset_exists(resolve_sym(id)) {
                        Some(resolve_sym(id).to_string())
                    } else {
                        Some("latin".to_string())
                    }
                } else {
                    Some("latin".to_string())
                }
            }
            _ => continue,
        };
        if let Some(name) = target {
            return name;
        }
    }
    "latin".to_string()
}

/// The opened font `fontset_from_font` describes: its registry (the fontset's
/// target), its full name (the ascii font), and the typed `copy_font_spec` key
/// GNU's `auto_fontset_alist` is keyed by (`src/font.c:4149-4179`,
/// `src/fontset.c:1801-1807`).
struct OpenedFontForFontset {
    font_name: String,
    registry: String,
    key: AutoFontsetKey,
}

fn opened_font_for_fontset(font: &Value) -> Option<OpenedFontForFontset> {
    let fields = crate::emacs_core::font::font_value_fields(font)?;
    let get_text = |prop: &str| {
        crate::emacs_core::font::font_vector_get_flexible(fields, prop)
            .and_then(|value| crate::emacs_core::font::font_value_text(&value))
            .filter(|text| !text.is_empty())
    };
    let get_int = |prop: &str| {
        crate::emacs_core::font::font_vector_get_flexible(fields, prop)
            .and_then(|value| value.as_fixnum())
    };
    let registry = get_text("registry")?;
    let font_name = get_text("name").unwrap_or_default();
    let user_spec = crate::emacs_core::font::font_vector_get_flexible(fields, "user-spec")
        .and_then(|value| crate::emacs_core::font::font_string_text(&value));
    let key = AutoFontsetKey {
        foundry: get_text("foundry"),
        family: get_text("family"),
        adstyle: get_text("adstyle"),
        registry: registry.clone(),
        weight: get_text("weight"),
        slant: get_text("slant"),
        width: get_text("width"),
        size: get_int("size"),
        dpi: get_int("dpi"),
        spacing: get_int("spacing"),
        avgwidth: get_int("avgwidth"),
        user_spec,
    };
    Some(OpenedFontForFontset {
        font_name,
        registry,
        key,
    })
}

/// GNU `fontset_from_font` (`src/fontset.c`) for one opened FONT.
///
/// Returns `None` when the script or charset target cannot be expanded yet,
/// which is what happens before `char-script-table` is loaded. That miss is
/// not cached, so a later realization retries. Targets are expanded before
/// the registry write lock is taken and before `next_auto` advances.
#[doc(hidden)]
pub fn install_frame_fontset_for_font(
    font: &Value,
    char_script_table: Option<&Value>,
    charset_script_alist: Option<&Value>,
    font_encoding_alist: Option<&Value>,
) -> Option<String> {
    let opened = opened_font_for_fontset(font)?;
    let target_name = fontset_from_font_target(&opened.registry, font_encoding_alist);
    let specific = expand_target(
        &Value::from_sym_id(intern(&target_name)),
        char_script_table,
        charset_script_alist,
        false,
    )
    .ok()?;
    if specific.is_empty() {
        return None;
    }
    let spec = Value::vector(vec![
        Value::keyword("font-spec"),
        Value::keyword("registry"),
        Value::string(opened.registry.clone()),
    ]);
    let entry = parse_font_spec_entry(&spec, font_encoding_alist).ok()?;
    let mut slot = registry().write().ok()?;
    slot.install_auto_fontset(
        &opened.key,
        &opened.font_name,
        // `name = Ffont_xlfd_name (fontset_spec, Qnil, Qt)` for the copied
        // spec whose registry is the alias.
        |alias| crate::emacs_core::font::fontset_xlfd_with_registry(font, alias),
        &entry,
        &specific,
    )
}

/// A frame's fontset while the registry still holds it.
fn live_frame_fontset(cached: &Option<FrameFontset>) -> Option<&FrameFontset> {
    cached
        .as_ref()
        .filter(|cached| query_fontset_registry(&cached.name, false).is_some())
}

/// GNU `gui_set_font` (`src/frame.c:5657-5672`): when installing a font-object
/// on a frame that already has a live `FRAME_FONTSET`, keep that fontset if
/// `font_match_p (font_spec_from_name (fontset_ascii (fontset)), font_object)`
/// succeeds.
fn current_frame_fontset_matches_font(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fontset_name: &str,
    font: &Value,
) -> bool {
    let ascii = registry().read().ok().and_then(|slot| {
        slot.fontsets
            .get(&fontset_name_spelling(fontset_name))
            .and_then(|data| data.ascii.as_ref())
            .map(fontset_name_runtime)
    });
    let Some(ascii) = ascii else {
        return false;
    };
    let Ok(Some(spec)) = crate::emacs_core::font::font_spec_from_name(&ascii) else {
        return false;
    };
    crate::emacs_core::font::font_spec_matches_font(eval, &spec, font).unwrap_or(false)
}

/// The live `FRAME_FONT` installed on `frame_id`, for bootstrapping
/// `FRAME_FONTSET` if `x_new_font` ran before `char-script-table` was loaded.
fn frame_font_object_for_fontset(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: crate::window::FrameId,
) -> Option<Value> {
    eval.frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.frame_font)
        .filter(crate::emacs_core::font::is_font_object)
}

/// Read `FRAME_FONTSET` for `frame_id` (`src/xfaces.c:6030`,
/// `src/fontset.c:1372-1376`).
///
/// GNU only creates a frame fontset inside `x_new_font` (`fontset_from_font`);
/// `realize_default_face` and `check_fontset_name (nil)` only read
/// `FRAME_FONTSET`. When a frame already owns a live fontset, return it
/// directly without inspecting `font-parameter` or allocating another fontset.
/// Only if `FRAME_FONTSET` is still `None` (e.g. `x_new_font` ran before
/// `char-script-table` was loaded) and `FRAME_FONT` exists, finish installing
/// it once.
pub(crate) fn ensure_frame_fontset(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: crate::window::FrameId,
) -> Option<String> {
    let cached = {
        let frame = eval.frame_manager().get(frame_id)?;
        if frame.effective_window_system().is_none() {
            return None;
        }
        frame.frame_fontset.clone()
    };
    if let Some(cached) = live_frame_fontset(&cached) {
        return Some(cached.name.clone());
    }
    let font = frame_font_object_for_fontset(eval, frame_id)?;
    ensure_frame_fontset_for_font(eval, frame_id, &font)
}

/// GNU `gui_set_font` (`src/frame.c:5657-5672`) + `x_new_font` ->
/// `fontset_from_font` (`src/xterm.c:27143-27145`) for the font just opened.
pub(crate) fn ensure_frame_fontset_for_font(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: crate::window::FrameId,
    font: &Value,
) -> Option<String> {
    let cached = {
        let frame = eval.frame_manager().get(frame_id)?;
        if frame.effective_window_system().is_none() {
            return None;
        }
        frame.frame_fontset.clone()
    };
    let Some(opened) = opened_font_for_fontset(font) else {
        return live_frame_fontset(&cached).map(|cached| cached.name.clone());
    };
    let key = opened.key;
    // GNU `gui_set_font` (`src/frame.c:5657-5672`): if the frame's current
    // fontset's ASCII font matches `font_object` via `font_match_p`, keep that
    // fontset without consulting `auto_fontset_alist` or allocating a new one.
    if let Some(cached) = live_frame_fontset(&cached)
        && (cached.font == key || current_frame_fontset_matches_font(eval, &cached.name, font))
    {
        if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
            frame.frame_fontset = Some(FrameFontset {
                name: cached.name.clone(),
                font: key,
            });
        }
        return Some(cached.name.clone());
    }
    let char_script_table = eval.builtin_var_value_by_name("char-script-table");
    let charset_script_alist = eval.builtin_var_value_by_name("charset-script-alist");
    let font_encoding_alist = eval.builtin_var_value_by_name("font-encoding-alist");
    let Some(installed) = install_frame_fontset_for_font(
        font,
        char_script_table.as_ref(),
        charset_script_alist.as_ref(),
        font_encoding_alist.as_ref(),
    ) else {
        // The script table may still be unloaded. Keep the previous frame
        // fontset and try this font again on the next realization.
        return live_frame_fontset(&cached).map(|cached| cached.name.clone());
    };
    // GNU `fontset_from_font` records the new fontset's aliases on
    // `Vfontset_alias_alist` (`src/fontset.c`), the variable `fontset-name-p`
    // and `mule-diag` read. The registry is the single owner of those aliases;
    // project its live value onto the Lisp variable at this boundary so the
    // two cannot disagree. A reused fontset (early return above) leaves the
    // variable alone, as GNU's `auto_fontset_alist` hit does.
    let saved = neovm_eval::emacs_core::eval::save_scratch_gc_roots();
    let alias_alist = fontset_alias_alist_startup_value();
    neovm_eval::emacs_core::eval::push_scratch_gc_root(alias_alist);
    eval.set_variable("fontset-alias-alist", alias_alist);
    neovm_eval::emacs_core::eval::restore_scratch_gc_roots(saved);
    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
        frame.frame_fontset = Some(FrameFontset {
            name: installed.clone(),
            font: key,
        });
    }
    Some(installed)
}

/// GNU `gui_set_font` after `x_new_font`: `recompute_basic_faces` realizes
/// the default face, which writes `fontset_name (FRAME_FONTSET (f))` on it
/// (`src/xfaces.c`). With that, `(face-attribute 'default :fontset)` and
/// `query-fontset` of the frame font answer as soon as `set-frame-font`
/// returns, before any redisplay. A frame whose fontset cannot be installed
/// yet keeps its current name for the next realization.
pub(crate) fn sync_frame_fontset_after_font_change(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: crate::window::FrameId,
    font: &Value,
) {
    let Some(name) = ensure_frame_fontset_for_font(eval, frame_id, font) else {
        return;
    };
    if let Some(vector) = super::xfaces::lookup_frame_lisp_face_vector(eval, frame_id, "default") {
        super::xfaces::set_lisp_face_vector_attr(
            vector,
            neovm_value::display_vocab::LFaceAttr::Fontset,
            Value::string(name),
        );
    }
}

/// The typed `auto_fontset_alist` key of an opened FONT, for a frame whose
/// `FRAME_FONTSET` was kept across a font change.
pub(crate) fn fontset_identity_for_font(font: &Value) -> Option<AutoFontsetKey> {
    opened_font_for_fontset(font).map(|opened| opened.key)
}

/// Write a fontset name on the frame's default face, as
/// `recompute_basic_faces` does after `gui_set_font`.
pub(crate) fn set_default_face_fontset_name(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: crate::window::FrameId,
    name: &str,
) {
    if let Some(vector) = super::xfaces::lookup_frame_lisp_face_vector(eval, frame_id, "default") {
        super::xfaces::set_lisp_face_vector_attr(
            vector,
            neovm_value::display_vocab::LFaceAttr::Fontset,
            Value::string(name),
        );
    }
}

/// GNU `Fset_fontset_font`'s ASCII arm (`src/fontset.c:1662-1700`): for every
/// graphical frame whose `FRAME_FONTSET` is CHANGE's fontset, open the new
/// spec on the default face and install it while keeping that fontset.
pub fn apply_fontset_ascii_change(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    change: &FontsetAsciiChange,
) -> Result<(), Flow> {
    let frame_ids: Vec<crate::window::FrameId> = eval
        .frame_manager()
        .frames
        .iter()
        .filter(|(_, frame)| frame.effective_window_system().is_some())
        .filter(|(_, frame)| {
            frame
                .frame_fontset
                .as_ref()
                .is_some_and(|fontset| fontset.name == change.fontset)
        })
        .map(|(id, _)| *id)
        .collect();
    for frame_id in frame_ids {
        // GNU `font_load_for_lface (f, face->lface, font_spec)` with the
        // realized default face: the spec's nil slots and its absent size come
        // from that lface (src/fontset.c:1676-1683).
        let lface = super::xfaces::lookup_frame_lisp_face_vector(eval, frame_id, "default")
            .map(|vector| super::xfaces::runtime_face_from_lisp_face_vector("default", vector));
        let resolution = match super::font::try_resolve_live_frame_font_request_with_lface(
            eval,
            frame_id,
            &change.font_spec,
            lface.as_ref(),
        )? {
            Ok(resolution) => resolution,
            // `font_load_for_lface` returned nil: this frame keeps its font.
            Err(_) => continue,
        };
        if !super::font::is_font_object(&resolution.font_value) {
            continue;
        }
        super::font::sync_live_frame_font_state_keeping_fontset(
            eval,
            frame_id,
            &resolution,
            &change.fontset,
        )?;
        super::font::seed_live_frame_default_face_from_font(eval, frame_id, resolution.font_value);
        super::window_cmds::adjust_frame_glyph_matrices(eval, frame_id);
    }
    Ok(())
}

/// GNU `fs_query_fontset` (`src/fontset.c`) for a name or alias: the canonical
/// fontset name and its `FONTSET_ASCII`.
#[doc(hidden)]
pub struct FontsetAsciiMatch {
    pub name: String,
    pub ascii: Option<String>,
}

/// Resolve NAME as a fontset and return its ASCII font name. `None` means no
/// fontset has that name or alias, which is when GNU treats the string as a
/// plain font name.
#[doc(hidden)]
pub fn query_fontset_ascii(name: &str) -> Option<FontsetAsciiMatch> {
    // `fs_query_fontset` resolves an alias or a literal first and falls back
    // to a wildcard pattern; the returned name is the canonical `FONTSET_NAME`.
    let canonical = query_fontset_registry(name, false)?;
    registry().read().ok().and_then(|slot| {
        let key = slot.resolve_literal(&canonical)?;
        let ascii = slot
            .fontsets
            .get(&key)
            .and_then(|data| data.ascii.clone())
            .map(|ascii| fontset_name_runtime(&ascii));
        Some(FontsetAsciiMatch {
            name: canonical,
            ascii,
        })
    })
}

/// Resolve the fontset argument of Lisp `set-fontset-font`.
///
/// `nil` is the selected frame's automatic fontset when that frame has an
/// opened GUI font. `t` and every other argument are unchanged. A TTY frame,
/// or a GUI frame whose font is not open yet, leaves `nil` in place so
/// [`resolve_fontset_name_arg`] still maps it to the default fontset. GNU
/// signals "Can't use fontsets in non-GUI frames"; batch callers depend on
/// the default mapping, so this function does not start signaling that error.
pub fn fontset_arg_for_set_fontset_font(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fontset: &Value,
    frame: Option<&Value>,
) -> Result<Value, Flow> {
    if !fontset.is_nil() {
        return Ok(*fontset);
    }
    let frame_id = crate::emacs_core::window_cmds::resolve_frame_id(
        eval,
        frame,
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    // GNU `check_fontset_name` (`src/fontset.c:1372-1376`): nil means the
    // frame's own fontset, and a frame without a window system has none.
    let graphical = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.effective_window_system())
        .is_some();
    if !graphical {
        // GNU reaches this through `error()`, which formats the message
        // with `format-message`, so the literal apostrophe is requoted by
        // the effective `text-quoting-style` before it becomes signal data.
        let quoting = neovm_text::emacs_core::coding::effective_text_quoting_style(
            eval.variables(),
            eval.edit.buffers.current_buffer(),
            eval.symbol_mode(),
        );
        let message = neovm_text::emacs_core::coding::requote_c_error_message(
            "Can't use fontsets in non-GUI frames",
            quoting,
        );
        return Err(signal("error", vec![Value::string(message)]));
    }
    Ok(match ensure_frame_fontset(eval, frame_id) {
        Some(name) => Value::string(name),
        None => Value::NIL,
    })
}

/// The Neomacs counterpart of GNU's `syms_of_fontset` (`src/fontset.c:2155`).
///
/// GNU calls it from every window-system branch of `main` -- X, NS, Haiku, w32,
/// pgtk and Android (`src/emacs.c:2377`, `2403`, `2426`, `2435`, `2447`,
/// `2453`) -- so a fontset variable exists in every GUI-capable build, and
/// `lisp/cus-start.el:942-944` probes exactly that with "any function from
/// fontset.c will do", `(fboundp 'new-fontset)`.

#[cfg(test)]
#[path = "tests/fontset_test.rs"]
mod tests;
