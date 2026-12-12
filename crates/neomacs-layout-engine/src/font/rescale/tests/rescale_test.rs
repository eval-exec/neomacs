//! GNU `font_rescale_ratio` over the engine's entity view.
use super::*;
use crate::font_backend::PlatformFontSize;
use neomacs_display_protocol::geometry::DeviceScale;
use neovm_core::emacs_core::fontset::{FontRescaleMatcher, FontRescaleRule, FontRescaleRules};
use neovm_core::face::{FontSlant, FontWeight, FontWidth};

fn dejavu<'a>() -> FontEntityView<'a> {
    FontEntityView {
        foundry: None,
        family: "DejaVu Sans Mono",
        gnu_weight: Some(80),
        slant: FontSlant::Normal,
        width: Some(FontWidth::Normal),
        spacing: Some(100),
        size: PlatformFontSize::Scalable,
        registry: Some("iso10646-1"),
        dpi: None,
        adstyle: None,
        avgwidth: Some(0),
    }
}

fn noto<'a>() -> FontEntityView<'a> {
    FontEntityView {
        family: "Noto Sans CJK SC",
        spacing: Some(0),
        ..dejavu()
    }
}

fn pattern(pattern: &str, ratio: f32) -> FontRescaleRule {
    FontRescaleRule {
        matcher: FontRescaleMatcher::Pattern {
            bytes: pattern.as_bytes().to_vec(),
            multibyte: false,
        },
        ratio,
    }
}

fn stored_spec(
    family: Option<&str>,
    weight: Option<FontWeight>,
    size: Option<StoredFontSize>,
) -> StoredFontSpec {
    StoredFontSpec {
        family: family.map(neovm_core::emacs_core::intern::intern),
        registry: None,
        lang: None,
        weight,
        slant: None,
        width: None,
        size,
        otf: None,
        definition: None,
    }
}

fn spec(family: &str, ratio: f32) -> FontRescaleRule {
    FontRescaleRule {
        matcher: FontRescaleMatcher::Spec(stored_spec(Some(family), None, None)),
        ratio,
    }
}

fn rules(rules: Vec<FontRescaleRule>) -> FontRescaleRules {
    FontRescaleRules::new(7, rules)
}

/// GNU folds wildcard runs in `Ffont_xlfd_name (entity, nil, Qt)`, so the
/// entity's style words are separated by one wildcard per absent field and
/// the family survives verbatim for a string rule.
#[test]
fn entity_xlfd_renders_the_gnu_entity_fields_and_folds_wildcards() {
    let name = entity_xlfd(&dejavu());
    // FONT_SET_STYLE packs a driver numeric with name index 0, so the entity
    // XLFD carries the face spellings: regular/normal/normal.
    assert!(
        name.starts_with("-*-DejaVu Sans Mono-regular-normal-normal-"),
        "{name}"
    );
    assert!(name.ends_with("-m-0-iso10646-1"), "{name}");
    assert!(!name.contains("-*-*"), "wildcards must be folded: {name}");
    // A fixed entity carries its strike size in the pixel field.
    let fixed = FontEntityView {
        size: PlatformFontSize::Fixed {
            device_ppem_26_6: 16 * 64,
        },
        ..dejavu()
    };
    assert!(
        entity_xlfd(&fixed).contains("-16-*"),
        "{}",
        entity_xlfd(&fixed)
    );
}

/// `font_rescale_ratio` walks the alist in order; the first matching entry
/// wins, a non-matching family keeps GNU's 1.0, and both key shapes (string
/// regexp and font-spec) match.
#[test]
fn rescale_ratio_takes_the_first_matching_rule_and_supports_both_key_shapes() {
    let rules = rules(vec![
        pattern("Noto Sans CJK", 1.5),
        spec("DejaVu Sans Mono", 2.0),
    ]);
    assert_eq!(font_rescale_ratio(&dejavu(), &rules), 2.0);
    assert_eq!(font_rescale_ratio(&noto(), &rules), 1.5);
    let other = FontEntityView {
        family: "Liberation Mono",
        ..dejavu()
    };
    assert_eq!(font_rescale_ratio(&other, &rules), 1.0);
    assert_eq!(
        font_rescale_ratio(&dejavu(), &FontRescaleRules::default()),
        1.0
    );
}

/// A spec key follows `font-match-p`: a nil entity slot does not reject the
/// spec, a conflicting style or fixed size does, and a scalable entity
/// accepts any requested size (GNU scores the size only for a fixed entity).
#[test]
fn spec_rule_matches_like_font_match_p() {
    assert!(entity_matches_spec(
        &dejavu(),
        &spec_for("DejaVu Sans Mono")
    ));
    assert!(!entity_matches_spec(
        &dejavu(),
        &spec_for("Noto Sans CJK SC")
    ));
    let bold = stored_spec(
        Some("DejaVu Sans Mono"),
        Some(neovm_core::face::FontWeight::Bold),
        None,
    );
    assert!(!entity_matches_spec(&dejavu(), &bold));
    let sized = stored_spec(
        Some("DejaVu Sans Mono"),
        None,
        Some(StoredFontSize::Pixels(20)),
    );
    assert!(
        entity_matches_spec(&dejavu(), &sized),
        "a scalable entity accepts any requested size"
    );
    let fixed = FontEntityView {
        size: PlatformFontSize::Fixed {
            device_ppem_26_6: 16 * 64,
        },
        ..dejavu()
    };
    assert!(!entity_matches_spec(&fixed, &sized), "fixed 16 != spec 20");
}

fn spec_for(family: &str) -> StoredFontSpec {
    stored_spec(Some(family), None, None)
}

/// GNU multiplies the integer requested pixel size and truncates
/// (`size *= font_rescale_ratio (entity)`); 19 px at 1.5 opens at 28, and a
/// :size 20 entry at 1.5 at 30.
#[test]
fn rescaled_sizes_use_gnu_truncation() {
    let rules = rules(vec![pattern("DejaVu Sans Mono", 1.5)]);
    assert_eq!(
        rescaled_layout_px(20.0, DeviceScale::ONE, &dejavu(), &rules),
        30.0,
    );
    assert_eq!(
        rescaled_layout_px(19.0, DeviceScale::ONE, &dejavu(), &rules),
        28.0
    );
    assert_eq!(rescaled_device_px_26_6(20 * 64, &dejavu(), &rules), 30 * 64);
    // The ratio is an entity property: the same request for another family
    // keeps its size.
    assert_eq!(
        rescaled_layout_px(20.0, DeviceScale::ONE, &noto(), &rules),
        20.0
    );
}
