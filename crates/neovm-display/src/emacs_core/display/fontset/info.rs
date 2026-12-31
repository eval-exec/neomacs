//! `fontset-info`: the font requests of a fontset, and the fonts opened for
//! them (GNU `Ffontset_info`, `src/fontset.c`).

use super::*;
use neovm_eval::emacs_core::eval::Context;
use neovm_value::chartab::{
    char_table_set_range_direct, make_char_table_with_extra_slots, set_char_table_extra_slot,
    set_char_table_lisp_slot,
};
use neovm_value::error::EvalResult;
use std::collections::hash_map::Entry;

/// GNU `defalt`, the first Lisp slot of `struct Lisp_Char_Table`.
const CHAR_TABLE_DEFAULT_SLOT: usize = 0;

/// GNU `MAX_CHAR`.
const LAST_CHARACTER: u32 = 0x3F_FFFF;

/// The characters that one list of font requests serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FontGroup {
    Range(u32, u32),
    Fallback,
}

/// The two char-tables of the answer, in GNU's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InfoTable {
    /// The fontset that was asked for.
    Asked,
    /// The default fontset, which serves what the fontset does not.
    Default,
}

/// The names of the opened fonts of one table.
type OpenedNames = HashMap<(FontGroup, FontsetRenderingSpec), Vec<String>>;

/// The table and the group that show OPENED when FONTSET is asked for.
fn place_of(
    opened: &OpenedFontsetFonts,
    fontset: &FontNameSpelling,
    registry: &FontsetRegistry,
) -> Option<(InfoTable, FontGroup)> {
    let default_name = fontset_name_spelling(DEFAULT_FONTSET_NAME);
    let base = registry
        .resolve_rendering_base(opened.fontset.as_deref())
        .unwrap_or_else(|| default_name.clone());
    let (owner_is_base, group) = match opened.group {
        RealizedFontGroupScope::BaseSpecific(Some((from, to))) => {
            (true, FontGroup::Range(from, to))
        }
        RealizedFontGroupScope::DefaultSpecific(Some((from, to))) => {
            (false, FontGroup::Range(from, to))
        }
        RealizedFontGroupScope::BaseFallback => (true, FontGroup::Fallback),
        RealizedFontGroupScope::DefaultFallback => (false, FontGroup::Fallback),
        RealizedFontGroupScope::BaseSpecific(None)
        | RealizedFontGroupScope::DefaultSpecific(None)
        | RealizedFontGroupScope::GenericFallback => return None,
    };
    let table = if *fontset == default_name {
        // Every realized fontset has a part whose base is the default one.
        (base == default_name || !owner_is_base).then_some(InfoTable::Asked)
    } else if base != *fontset {
        None
    } else if owner_is_base {
        Some(InfoTable::Asked)
    } else {
        Some(InfoTable::Default)
    };
    table.map(|table| (table, group))
}

fn opened_names(
    opened: &[OpenedFontsetFonts],
    table: InfoTable,
    fontset: &FontNameSpelling,
    registry: &FontsetRegistry,
) -> OpenedNames {
    let mut names = OpenedNames::new();
    for fonts in opened {
        let Some((owner, group)) = place_of(fonts, fontset, registry) else {
            continue;
        };
        if owner != table {
            continue;
        }
        match names.entry((group, fonts.spec.clone())) {
            Entry::Vacant(slot) => {
                slot.insert(fonts.names.clone());
            }
            Entry::Occupied(mut slot) => {
                for name in &fonts.names {
                    if !slot.get().contains(name) {
                        slot.get_mut().push(name.clone());
                    }
                }
            }
        }
    }
    names
}

/// `((FONT OPENED-FONT ...) ...)` for the requests of one group. An entry that
/// forbids a font for the characters names none, so it is not in the list.
fn group_value(
    entries: &SharedFontsetEntries,
    group: FontGroup,
    opened: &mut OpenedNames,
) -> Value {
    let fonts = entries
        .iter()
        .filter_map(|entry| {
            let FontSpecEntry::Font(spec) = entry.original() else {
                return None;
            };
            let requested = resolve_sym_lisp_string(spec.definition.as_ref()?.name).clone();
            let mut names = vec![Value::heap_string(requested)];
            // Two equal requests share their opened fonts: show them once.
            if let FontsetRenderingEntry::Font(rendering) = entry.rendering()
                && let Some(found) = opened.remove(&(group, rendering.clone()))
            {
                names.extend(found.into_iter().map(Value::string));
            }
            Some(Value::list(names))
        })
        .collect();
    Value::list(fonts)
}

fn fill_table(table: Value, data: &FontsetData, mut opened: OpenedNames) {
    for range in data.ranges.as_slice() {
        let group = FontGroup::Range(range.from, range.to);
        let fonts = group_value(&range.entries, group, &mut opened);
        let to = range.to.min(LAST_CHARACTER);
        if range.from <= to {
            char_table_set_range_direct(
                table,
                i64::from(range.from),
                i64::from(to),
                fonts,
                neovm_value::tagged::SymbolMode::Bare,
            );
        }
    }
    if let Some(fallback) = &data.fallback {
        let fonts = group_value(fallback, FontGroup::Fallback, &mut opened);
        set_char_table_lisp_slot(table, CHAR_TABLE_DEFAULT_SLOT, fonts);
    }
}

/// `(fontset-info FONTSET &optional FRAME)`.
pub fn fontset_info(eval: &mut Context, fontset: Value, frame: Value) -> EvalResult {
    crate::emacs_core::display::DisplayConnection::require(eval)?;
    // GNU `check_fontset_name` decodes the frame before it reads the name.
    let frame_id = crate::emacs_core::window_cmds::resolve_frame_id(
        eval,
        Some(&frame),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let fontset = fontset_arg_for_set_fontset_font(eval, &fontset, Some(&frame))?;
    let quoting = eval.effective_text_quoting_style();
    let name = fontset_name_spelling(&resolve_fontset_name_arg(&fontset, quoting)?);
    let opened = eval
        .with_font_driver(|eval, driver| driver.opened_fontset_fonts(eval, frame_id))
        .unwrap_or_default();

    let default_name = fontset_name_spelling(DEFAULT_FONTSET_NAME);
    let registry = registry().read().map_err(|_| {
        signal(
            LispCondition::Error,
            vec![Value::string("Fontset registry lock poisoned")],
        )
    })?;
    let asked = make_char_table_with_extra_slots(Value::symbol("fontset-info"), Value::NIL, 1);
    if let Some(data) = registry.fontsets.get(&name) {
        let names = opened_names(&opened, InfoTable::Asked, &name, &registry);
        fill_table(asked, data, names);
    }
    if name != default_name {
        let default = make_char_table_with_extra_slots(Value::NIL, Value::NIL, 0);
        set_char_table_extra_slot(&asked, 0, default);
        if let Some(data) = registry.fontsets.get(&default_name) {
            let names = opened_names(&opened, InfoTable::Default, &name, &registry);
            fill_table(default, data, names);
        }
    }
    Ok(asked)
}

#[cfg(test)]
#[path = "tests/info_test.rs"]
mod tests;
