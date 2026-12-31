//! GNU `face-font-rescale-alist` applied at the one sizing seam.
//!
//! GNU computes one ratio per candidate entity (`font_rescale_ratio`,
//! `src/font.c`), multiplies the requested pixel size by it while scoring
//! entities (`font_score`) and again while opening the selected entity
//! (`font_open_for_lface`).  Neomacs resolves both layout and `font-at`
//! through [`crate::font::resolver::FontResolver`], so this module renders the
//! same entity view GNU's `Ffont_xlfd_name`/`font-match-p` see and applies the
//! captured rules in both places.
//!
//! The entity view is derived from [`PlatformFontMetadata`], which every
//! platform adapter already fills with the GNU entity's family, foundry,
//! style, spacing and size.  `font_unparse_xlfd` is reproduced field for
//! field, including the driver's fixed `iso10646-1` registry: ftfont sets it
//! unconditionally (`src/ftfont.c`), nsfont does the same (`src/nsfont.m`),
//! and w32font's default-charset TrueType path maps to it (`w32_registry`).
//! Fields the entity model does not carry (adstyle/avgwidth on non-scalable
//! bitmaps, an explicit FC_DPI) stay wildcards, exactly as GNU renders a nil
//! slot; a rule that matches one of those fields therefore cannot fire until
//! the adapter records it.

use crate::font_backend::{PlatformFontMetadata, PlatformFontSize};
use neomacs_display_protocol::font::FontBackendKind;
use neovm_core::emacs_core::fontset::{
    FontRescaleMatcher, FontRescaleRules, FontRescaleSpec, StoredFontSize, rescale_pattern_string,
};
use neovm_core::emacs_core::intern::resolve_sym;
use neovm_core::face::{FontSlant, FontWeight, FontWidth};

/// The GNU entity fields `font_unparse_xlfd` and `font-match-p` read.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FontEntityView<'a> {
    pub foundry: Option<&'a str>,
    pub family: &'a str,
    /// GNU weight-table numeric, not this adapter's CSS weight.
    pub gnu_weight: Option<u16>,
    pub slant: FontSlant,
    pub width: Option<FontWidth>,
    pub spacing: Option<i32>,
    pub size: PlatformFontSize,
    pub registry: Option<&'a str>,
    pub dpi: Option<u32>,
    pub adstyle: Option<&'a str>,
    pub avgwidth: Option<i32>,
}

/// GNU `font_entity` view of one adapter candidate.
pub(crate) fn entity_view<'a>(
    metadata: &'a PlatformFontMetadata,
    kind: FontBackendKind,
) -> FontEntityView<'a> {
    let gnu_weight = metadata
        .weight
        .map(|css| FontWeight::from_css_weight(css).gnu_numeric());
    // ftfont sets FONT_AVGWIDTH_INDEX 0 for scalable fonts and reads the BDF
    // AVERAGE_WIDTH property for bitmap fonts, which this adapter does not
    // record yet.
    let avgwidth = matches!(metadata.size, PlatformFontSize::Scalable).then_some(0);
    let registry = match kind {
        FontBackendKind::Fontconfig | FontBackendKind::CoreText => Some("iso10646-1"),
        // w32font maps the default charset of an outline font to iso10646-1
        // (`w32_registry`); DirectWrite entities are outline faces.
        FontBackendKind::DirectWrite => Some("iso10646-1"),
        // A future driver without this driver-contract keeps the slot
        // wildcard, which `font_unparse_xlfd` renders for a nil registry.
        _ => None,
    };
    FontEntityView {
        foundry: metadata
            .foundry
            .as_deref()
            .filter(|value| !value.is_empty()),
        family: &metadata.family,
        gnu_weight,
        slant: metadata.slant,
        width: metadata.width,
        spacing: metadata.spacing,
        size: metadata.size,
        registry,
        dpi: None,
        adstyle: None,
        avgwidth,
    }
}

/// `Ffont_xlfd_name (entity, nil, Qt)`: the entity's XLFD with folded
/// wildcards.  `for_face` is false, so style slots use the XLFD spelling from
/// GNU's `font_style_symbolic` (for example weight 80 renders `normal`, not
/// `regular`).
pub(crate) fn entity_xlfd(view: &FontEntityView<'_>) -> String {
    // `font_unparse_xlfd`: a scalable entity stores size 0, and the entity
    // case passes pixel_size 0, so the field is `*-*`.
    let pixel = match view.size {
        PlatformFontSize::Fixed { device_ppem_26_6 } => Some(i64::from(device_ppem_26_6 / 64)),
        PlatformFontSize::Scalable | PlatformFontSize::Unknown => None,
    };
    fold_xlfd_wildcards(unparse_xlfd(view, pixel))
}

/// `Ffont_xlfd_name (font-object)`: the name of the font as it was opened, with
/// every field. REQUESTED_PX is the layout size before the rescale rules.
pub(crate) fn opened_xlfd(
    view: &FontEntityView<'_>,
    requested_px: f32,
    rules: &FontRescaleRules,
) -> String {
    let pixel = match view.size {
        PlatformFontSize::Fixed { device_ppem_26_6 } => i64::from(device_ppem_26_6 / 64),
        // `font_open_for_lface` rounds the size of the face to an integer and
        // truncates its product with the ratio.
        PlatformFontSize::Scalable | PlatformFontSize::Unknown => {
            (f64::from(requested_px.round()) * font_rescale_ratio(view, rules)) as i64
        }
    };
    unparse_xlfd(view, Some(pixel.max(1)))
}

/// GNU `font_unparse_xlfd` without the folding of `Ffont_xlfd_name`.
fn unparse_xlfd(view: &FontEntityView<'_>, pixel: Option<i64>) -> String {
    let foundry = view.foundry.unwrap_or("*");
    let family = if view.family.is_empty() {
        "*"
    } else {
        view.family
    };
    let weight = view.gnu_weight.map(weight_xlfd_name).unwrap_or("*");
    let slant = slant_xlfd_name(view.slant.gnu_numeric());
    let width = view
        .width
        .map(|width| width_xlfd_name(width.gnu_numeric()))
        .unwrap_or("*");
    let adstyle = view.adstyle.unwrap_or("*");
    let pixel = pixel
        .map(|pixel| format!("{pixel}-*"))
        .unwrap_or_else(|| "*-*".to_string());
    let res = view
        .dpi
        .map(|dpi| format!("{dpi}-{dpi}"))
        .unwrap_or_else(|| "*-*".to_string());
    let spacing = match view.spacing {
        Some(spacing) if spacing <= 0 => "p",
        Some(spacing) if spacing <= 90 => "d",
        Some(spacing) if spacing <= 100 => "m",
        Some(_) => "c",
        None => "*",
    };
    let avgwidth = view
        .avgwidth
        .map(|value| value.to_string())
        .unwrap_or_else(|| "*".to_string());
    // `font_unparse_xlfd` appends `-*` when a registry has no `-`.
    let registry = match view.registry {
        Some(registry) if registry.contains('-') => registry.to_string(),
        Some(registry) => format!("{registry}-*"),
        None => "*-*".to_string(),
    };
    format!(
        "-{foundry}-{family}-{weight}-{slant}-{width}-{adstyle}-{pixel}-{res}-{spacing}-{avgwidth}-{registry}"
    )
}

/// GNU's `for (p1 = strstr (p0, "-*-*")) memmove (p1, p1 + 2, ...)`.
fn fold_xlfd_wildcards(mut name: String) -> String {
    while let Some(position) = name.find("-*-*") {
        name.replace_range(position..position + 4, "-*");
    }
    name
}

/// Face-table spelling of a GNU weight numeric.
///
/// `FONT_SET_STYLE` packs a driver numeric with name index 0, and
/// `font_style_symbolic` returns `names[0]` for that packed value, so an
/// entity's XLFD carries the face spelling (`regular`), not the XLFD alias
/// (`normal`) reserved for a name index the driver never sets.
fn weight_xlfd_name(numeric: u16) -> &'static str {
    match numeric {
        0 => "thin",
        40 => "ultra-light",
        50 => "light",
        55 => "semi-light",
        80 => "regular",
        100 => "medium",
        180 => "semi-bold",
        200 => "bold",
        205 => "extra-bold",
        210 => "black",
        _ => "ultra-heavy",
    }
}

fn slant_xlfd_name(numeric: u16) -> &'static str {
    match numeric {
        0 => "reverse-oblique",
        10 => "reverse-italic",
        200 => "italic",
        210 => "oblique",
        _ => "normal",
    }
}

fn width_xlfd_name(numeric: u16) -> &'static str {
    match numeric {
        50 => "ultra-condensed",
        63 => "extra-condensed",
        75 => "condensed",
        87 => "semi-condensed",
        113 => "semi-expanded",
        125 => "expanded",
        150 => "extra-expanded",
        200 => "ultra-expanded",
        _ => "normal",
    }
}

/// GNU `font_rescale_ratio`: the first matching alist entry, or 1.0.
pub(crate) fn font_rescale_ratio(view: &FontEntityView<'_>, rules: &FontRescaleRules) -> f64 {
    if rules.rules().is_empty() {
        return 1.0;
    }
    let mut xlfd = None;
    for rule in rules.rules() {
        let matched = match &rule.matcher {
            FontRescaleMatcher::Pattern { bytes, multibyte } => {
                let name = xlfd.get_or_insert_with(|| entity_xlfd(view));
                neovm_core::emacs_core::regex::predicate_match_ignore_case(
                    &rescale_pattern_string(bytes, *multibyte),
                    name,
                )
                .unwrap_or(false)
            }
            FontRescaleMatcher::Spec(spec) => entity_matches_spec(view, spec),
        };
        if matched {
            return rule.ratio;
        }
    }
    1.0
}

/// GNU `font_match_p (spec, entity)` for the fields an entity exposes.
///
/// Name slots compare `eq` on interned, downcased names, and a nil entity
/// slot does not reject the spec.  `font_score` must be zero: every style and
/// size slot the spec names must equal the entity's.  `:otf`, `:script` and
/// `:lang` need an opened font object or entity extra this view does not
/// carry, and GNU's `font_match_p` rejects an entity for them.
fn entity_matches_spec(view: &FontEntityView<'_>, spec: &FontRescaleSpec) -> bool {
    // GNU `font_match_p` (`src/font.c:2483-2518`): `:lang`, `:script` and
    // `:otf` are answered by an opened font object. `font_rescale_ratio`
    // passes an entity, so a key carrying one of them never matches.
    if spec.lang || spec.script || spec.otf {
        return false;
    }
    let name_matches = |requested: Option<neovm_core::emacs_core::intern::SymId>,
                        actual: Option<&str>| {
        match (requested, actual) {
            // `font_match_p` compares interned name slots with `eq`; font
            // names (including foundries like `"GNU "`) are interned verbatim.
            (Some(sym), Some(actual)) => resolve_sym(sym) == actual,
            // Unspecified, or a nil entity slot, does not reject the spec.
            _ => true,
        }
    };
    if !name_matches(spec.family, Some(view.family))
        || !name_matches(spec.registry, view.registry)
        || !name_matches(spec.foundry, view.foundry)
        || !name_matches(spec.adstyle, view.adstyle)
    {
        return false;
    }
    // `font_score`: a style slot the spec sets must equal the entity's.
    if let Some(weight) = spec.weight
        && view
            .gnu_weight
            .is_some_and(|entity| entity != weight.gnu_numeric())
    {
        return false;
    }
    if let Some(slant) = spec.slant
        && view.slant.gnu_numeric() != slant.gnu_numeric()
    {
        return false;
    }
    if let Some(width) = spec.width
        && view
            .width
            .is_some_and(|entity| entity.gnu_numeric() != width.gnu_numeric())
    {
        return false;
    }
    // `font_score` scores the size only for a fixed entity; a scalable entity
    // accepts any requested size. The dpi/avgwidth diff bits live in the same
    // block, so they matter only for a sized fixed entity.
    match &spec.size {
        Some(StoredFontSize::Pixels(pixels)) if *pixels > 0 => {
            if let PlatformFontSize::Fixed { device_ppem_26_6 } = view.size {
                if i64::from(device_ppem_26_6 / 64) != *pixels {
                    return false;
                }
                if let Some(dpi) = spec.dpi
                    && view.dpi.map(i64::from) != Some(dpi)
                {
                    return false;
                }
                if let Some(avgwidth) = spec.avgwidth
                    && view
                        .avgwidth
                        .is_some_and(|entity| i64::from(entity) != avgwidth)
                {
                    return false;
                }
            }
        }
        Some(StoredFontSize::Points { dpi: Some(dpi), .. }) => {
            if view.dpi.map(i64::from) != Some(*dpi) {
                return false;
            }
        }
        Some(StoredFontSize::Pixels(_)) | Some(StoredFontSize::Points { dpi: None, .. }) | None => {
        }
    }
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RescaleRatioKey {
    foundry: Option<String>,
    family: String,
    weight: Option<u16>,
    slant: FontSlant,
    width: Option<FontWidth>,
    spacing: Option<i32>,
    size: PlatformFontSize,
    backend: FontBackendKind,
}

impl RescaleRatioKey {
    fn from_metadata(metadata: &PlatformFontMetadata, backend: FontBackendKind) -> Self {
        Self {
            foundry: metadata
                .foundry
                .as_deref()
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            family: metadata.family.clone(),
            weight: metadata.weight,
            slant: metadata.slant,
            width: metadata.width,
            spacing: metadata.spacing,
            size: metadata.size,
            backend,
        }
    }
}

const RESCALE_RATIO_CACHE_CAP: usize = 256;

/// Per-service memoization of GNU `font_rescale_ratio`, pinned to the exact
/// `Arc<FontRescaleRules>` snapshot that produced the cached ratios.
///
/// Holding the `Arc` prevents ABA pointer reuse across queries; when a fresh
/// `Arc` carries equal rules, the pinned `Arc` advances so subsequent lookups
/// within the same pass hit `Arc::ptr_eq` in O(1).
#[derive(Default)]
pub(crate) struct RescaleRatioCache {
    rules: Option<std::sync::Arc<FontRescaleRules>>,
    entries: rustc_hash::FxHashMap<RescaleRatioKey, f64>,
    #[cfg(test)]
    misses: usize,
}

impl RescaleRatioCache {
    pub(crate) fn clear(&mut self) {
        self.rules = None;
        self.entries.clear();
    }

    pub(crate) fn ratio_for(
        &mut self,
        metadata: &PlatformFontMetadata,
        backend: FontBackendKind,
        rules: &std::sync::Arc<FontRescaleRules>,
    ) -> f64 {
        if rules.is_empty() {
            return 1.0;
        }
        match &self.rules {
            Some(cached) if std::sync::Arc::ptr_eq(cached, rules) => {}
            Some(cached) if **cached == **rules => {
                self.rules = Some(std::sync::Arc::clone(rules));
            }
            _ => {
                self.rules = Some(std::sync::Arc::clone(rules));
                self.entries.clear();
            }
        }
        let key = RescaleRatioKey::from_metadata(metadata, backend);
        if let Some(&ratio) = self.entries.get(&key) {
            return ratio;
        }
        #[cfg(test)]
        {
            self.misses += 1;
        }
        let view = entity_view(metadata, backend);
        let ratio = font_rescale_ratio(&view, rules);
        if self.entries.len() >= RESCALE_RATIO_CACHE_CAP {
            self.entries.clear();
        }
        self.entries.insert(key, ratio);
        ratio
    }

    #[cfg(test)]
    pub(crate) fn misses(&self) -> usize {
        self.misses
    }
}

/// GNU applies the ratio to the integer DEVICE pixel size before opening
/// (`size *= font_rescale_ratio (entity)`). The requested layout size becomes
/// device pixels, the product truncates, and the result returns to layout
/// pixels, so a 19 px open at 1.5 requests 28 px, not 28.5.
#[cfg(test)]
pub(crate) fn rescaled_layout_px(
    requested_px: f32,
    scale: neomacs_display_protocol::geometry::DeviceScale,
    view: &FontEntityView<'_>,
    rules: &FontRescaleRules,
) -> f32 {
    rescaled_layout_px_with_ratio(requested_px, scale, font_rescale_ratio(view, rules))
}

pub(crate) fn rescaled_layout_px_cached(
    requested_px: f32,
    scale: neomacs_display_protocol::geometry::DeviceScale,
    metadata: &PlatformFontMetadata,
    backend: FontBackendKind,
    rules: &std::sync::Arc<FontRescaleRules>,
    cache: &mut RescaleRatioCache,
) -> f32 {
    let ratio = cache.ratio_for(metadata, backend, rules);
    rescaled_layout_px_with_ratio(requested_px, scale, ratio)
}

fn rescaled_layout_px_with_ratio(
    requested_px: f32,
    scale: neomacs_display_protocol::geometry::DeviceScale,
    ratio: f64,
) -> f32 {
    let min_logical_px = 1.0 / scale.get();
    if ratio == 1.0 {
        return requested_px.max(min_logical_px);
    }
    let factor = f64::from(scale.get());
    let device_px = (f64::from(requested_px) * factor).round() as i64;
    // `font_open_entity` increments until the font is usable; the first
    // usable size is at least one pixel.
    let scaled = ((device_px as f64 * ratio) as i64).max(1);
    (scaled as f32) / scale.get()
}

/// The same truncation for entity scoring, whose requested size is 26.6:
/// GNU's `font_score` multiplies the spec's integer pixel size.
pub(crate) fn rescaled_device_px_26_6(
    requested_26_6: u32,
    view: &FontEntityView<'_>,
    rules: &FontRescaleRules,
) -> u32 {
    let ratio = font_rescale_ratio(view, rules);
    if ratio == 1.0 {
        return requested_26_6;
    }
    let requested_px = requested_26_6 / 64;
    ((requested_px as f64 * ratio) as u32) * 64
}

#[cfg(test)]
#[path = "rescale/tests/rescale_test.rs"]
mod tests;
