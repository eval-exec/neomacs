use super::*;

#[test]
fn width_distance_precedes_weight_distance() {
    let wrong_weight = candidate_selection_score(
        0,
        13 * 64,
        FontWeight::NORMAL,
        FontSlant::Normal,
        Some(FontWidth::Normal),
        FontWeight::BLACK,
        FontSlant::Normal,
        Some(FontWidth::Normal),
        PlatformFontSize::Scalable,
    )
    .expect("scalable candidate");
    let wrong_width = candidate_selection_score(
        0,
        13 * 64,
        FontWeight::NORMAL,
        FontSlant::Normal,
        Some(FontWidth::Normal),
        FontWeight::NORMAL,
        FontSlant::Normal,
        Some(FontWidth::Expanded),
        PlatformFontSize::Scalable,
    )
    .expect("scalable candidate");
    assert!(wrong_weight < wrong_width);
}

#[test]
fn weight_distance_precedes_slant_distance() {
    let wrong_slant = candidate_selection_score(
        0,
        13 * 64,
        FontWeight::NORMAL,
        FontSlant::Normal,
        Some(FontWidth::Normal),
        FontWeight::NORMAL,
        FontSlant::Italic,
        Some(FontWidth::Normal),
        PlatformFontSize::Scalable,
    )
    .expect("scalable candidate");
    let wrong_weight = candidate_selection_score(
        0,
        13 * 64,
        FontWeight::NORMAL,
        FontSlant::Normal,
        Some(FontWidth::Normal),
        FontWeight::MEDIUM,
        FontSlant::Normal,
        Some(FontWidth::Normal),
        PlatformFontSize::Scalable,
    )
    .expect("scalable candidate");
    assert!(wrong_slant < wrong_weight);
}

#[test]
fn fixed_size_distance_uses_integer_pixels_and_the_gnu_seven_bit_cap() {
    assert_eq!(
        size_distance(
            100 * 64,
            PlatformFontSize::Fixed {
                device_ppem_26_6: 164 * 64,
            },
        ),
        Some(PropertyDistance(127))
    );
    assert_eq!(
        size_distance(
            100 * 64,
            PlatformFontSize::Fixed {
                device_ppem_26_6: 200 * 64,
            },
        ),
        Some(PropertyDistance(127))
    );
    assert_eq!(
        size_distance(
            100 * 64,
            PlatformFontSize::Fixed {
                device_ppem_26_6: 201 * 64,
            },
        ),
        None
    );
}

#[test]
fn unknown_size_is_never_scored_as_scalable() {
    assert_eq!(size_distance(13 * 64, PlatformFontSize::Unknown), None);
}

#[test]
fn reverse_slants_prefer_normal_over_italic_per_gnu_font_score() {
    for requested in [FontSlant::ReverseOblique, FontSlant::ReverseItalic] {
        let normal = candidate_style_selection_score(
            FontWeight::BOLD,
            requested,
            Some(FontWidth::Normal),
            FontWeight::BOLD,
            FontSlant::Normal,
            Some(FontWidth::Normal),
        );
        let italic = candidate_style_selection_score(
            FontWeight::BOLD,
            requested,
            Some(FontWidth::Normal),
            FontWeight::BOLD,
            FontSlant::Italic,
            Some(FontWidth::Normal),
        );
        let oblique = candidate_style_selection_score(
            FontWeight::BOLD,
            requested,
            Some(FontWidth::Normal),
            FontWeight::BOLD,
            FontSlant::Oblique,
            Some(FontWidth::Normal),
        );
        assert!(
            normal < italic,
            "GNU slant_table puts normal closer to {requested:?} than italic"
        );
        assert!(
            normal < oblique,
            "GNU slant_table puts normal closer to {requested:?} than oblique"
        );
    }
    assert_eq!(
        candidate_style_selection_score(
            FontWeight::BOLD,
            FontSlant::ReverseOblique,
            None,
            FontWeight::BOLD,
            FontSlant::Normal,
            None,
        )
        .style
        .slant,
        PropertyDistance(100)
    );
    assert_eq!(
        candidate_style_selection_score(
            FontWeight::BOLD,
            FontSlant::ReverseItalic,
            None,
            FontWeight::BOLD,
            FontSlant::Normal,
            None,
        )
        .style
        .slant,
        PropertyDistance(90)
    );
}

#[test]
fn exact_slant_beats_oblique_and_italic_by_gnu_numeric_distance() {
    let score = |requested, candidate| {
        candidate_style_selection_score(
            FontWeight::NORMAL,
            requested,
            Some(FontWidth::Normal),
            FontWeight::NORMAL,
            candidate,
            Some(FontWidth::Normal),
        )
    };

    let exact_italic = score(FontSlant::Italic, FontSlant::Italic);
    let oblique_for_italic = score(FontSlant::Italic, FontSlant::Oblique);
    let normal_for_italic = score(FontSlant::Italic, FontSlant::Normal);
    assert_eq!(exact_italic.style.slant, PropertyDistance(0));
    assert_eq!(oblique_for_italic.style.slant, PropertyDistance(10));
    assert_eq!(normal_for_italic.style.slant, PropertyDistance(100));
    assert!(exact_italic < oblique_for_italic);
    assert!(oblique_for_italic < normal_for_italic);

    let exact_oblique = score(FontSlant::Oblique, FontSlant::Oblique);
    let italic_for_oblique = score(FontSlant::Oblique, FontSlant::Italic);
    assert_eq!(exact_oblique.style.slant, PropertyDistance(0));
    assert_eq!(italic_for_oblique.style.slant, PropertyDistance(10));
    assert!(exact_oblique < italic_for_oblique);

    let exact_rev_oblique = score(FontSlant::ReverseOblique, FontSlant::ReverseOblique);
    let rev_italic_for_rev_oblique = score(FontSlant::ReverseOblique, FontSlant::ReverseItalic);
    assert_eq!(exact_rev_oblique.style.slant, PropertyDistance(0));
    assert_eq!(rev_italic_for_rev_oblique.style.slant, PropertyDistance(10));
    assert!(exact_rev_oblique < rev_italic_for_rev_oblique);
}

#[test]
fn slant_and_width_distances_use_the_gnu_seven_bit_cap() {
    // Slant: |italic(200) - reverse-oblique(0)| = 200 and
    // |oblique(210) - reverse-oblique(0)| = 210 both cap at 127.
    let rev_oblique_vs_italic = candidate_style_selection_score(
        FontWeight::NORMAL,
        FontSlant::ReverseOblique,
        Some(FontWidth::Normal),
        FontWeight::NORMAL,
        FontSlant::Italic,
        Some(FontWidth::Normal),
    );
    let rev_oblique_vs_oblique = candidate_style_selection_score(
        FontWeight::NORMAL,
        FontSlant::ReverseOblique,
        Some(FontWidth::Normal),
        FontWeight::NORMAL,
        FontSlant::Oblique,
        Some(FontWidth::Normal),
    );
    assert_eq!(rev_oblique_vs_italic.style.slant, PropertyDistance(127));
    assert_eq!(rev_oblique_vs_oblique.style.slant, PropertyDistance(127));
    assert_eq!(rev_oblique_vs_italic, rev_oblique_vs_oblique);

    // Width: |ultra-expanded(200) - ultra-condensed(50)| = 150 and
    // |ultra-expanded(200) - extra-condensed(63)| = 137 both cap at 127,
    // while |ultra-expanded(200) - condensed(75)| = 125 stays uncapped.
    let ultra_diff = candidate_style_selection_score(
        FontWeight::NORMAL,
        FontSlant::Normal,
        Some(FontWidth::UltraCondensed),
        FontWeight::NORMAL,
        FontSlant::Normal,
        Some(FontWidth::UltraExpanded),
    );
    let extra_diff = candidate_style_selection_score(
        FontWeight::NORMAL,
        FontSlant::Normal,
        Some(FontWidth::ExtraCondensed),
        FontWeight::NORMAL,
        FontSlant::Normal,
        Some(FontWidth::UltraExpanded),
    );
    let condensed_diff = candidate_style_selection_score(
        FontWeight::NORMAL,
        FontSlant::Normal,
        Some(FontWidth::Condensed),
        FontWeight::NORMAL,
        FontSlant::Normal,
        Some(FontWidth::UltraExpanded),
    );
    assert_eq!(ultra_diff.style.width, PropertyDistance(127));
    assert_eq!(extra_diff.style.width, PropertyDistance(127));
    assert_eq!(condensed_diff.style.width, PropertyDistance(125));
    assert_eq!(ultra_diff, extra_diff);
    assert!(condensed_diff < ultra_diff);
}

#[test]
fn weight_distance_matches_gnu_numeric_distance_and_seven_bit_cap() {
    assert_eq!(weight_distance(None, Some(FontWeight::UltraLight)), 0);
    assert_eq!(
        weight_distance(Some(FontWeight::Light), Some(FontWeight::Light)),
        0
    );
    assert_eq!(
        weight_distance(Some(FontWeight::Light), Some(FontWeight::UltraLight)),
        10
    );
    assert_eq!(
        weight_distance(Some(FontWeight::Light), Some(FontWeight::Normal)),
        30
    );
    assert_eq!(
        weight_distance(Some(FontWeight::Thin), Some(FontWeight::ExtraBold)),
        127
    );
}
