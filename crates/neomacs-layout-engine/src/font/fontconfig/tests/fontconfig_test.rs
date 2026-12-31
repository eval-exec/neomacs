use super::{
    FONT_SPACING_MONO, FONT_SPACING_PROPORTIONAL, FcCharSetGuard, FcFontSetGuard, FcLangSetGuard,
    FcPatternGuard, GnuEntityProjection, ListedFont, SpacingClass, build_candidate_object_set,
    candidate_score, family_affinity_score, family_search_order, listed_font_from_raw_pattern,
    normalize_spacing, select_find_font_candidate, spacing_score, style_weight,
};
use crate::font::policy::{
    combined_query_langs, query_charset_ranges, registry_hint, registry_query_chars,
    representative_char_for_spec, wildcard_casefold_match,
};
use crate::font::sizing::{fallback_frame_res_y, points_to_layout_pixels};
use crate::font_backend::PlatformFontSize;
use neovm_core::emacs_core::fontset::{FontRepertory, StoredFontSpec};
use neovm_core::emacs_core::intern::{intern, resolve_sym};
use neovm_core::face::{FontSlant, FontWeight, FontWidth};
use std::ffi::CString;

fn native_fixture() -> super::test_config::TestFontconfig {
    crate::font::metrics::test_catalog::standard_catalog()
        .native_fontconfig()
        .fresh_cache_view()
}

#[derive(Clone, Copy)]
enum ReferenceSelection {
    FirstEightMetadata,
    Covering(char),
}

fn native_reference_candidates(
    config: &super::test_config::TestFontconfig,
    pattern: &FcPatternGuard,
    selection: ReferenceSelection,
) -> Vec<ListedFont> {
    config.with_reference_config(|borrow| {
        // GNU `ftfont_list` (`src/ftfont.c:919-938`) keeps `Metadata`-only
        // `FcObjectSet` for character/registry queries (pushing required chars
        // into `FcPattern`'s `FC_CHARSET` instead of projecting `FC_CHARSET`
        // into `FcObjectSet`, which would scramble `FcListPatternHash` order).
        let objects = build_candidate_object_set(GnuEntityProjection::Metadata)
            .expect("native reference object set");
        let query_pattern = match selection {
            ReferenceSelection::FirstEightMetadata => {
                FcPatternGuard(unsafe { fontconfig_sys::FcPatternDuplicate(pattern.0) })
            }
            ReferenceSelection::Covering(ch) => {
                let dup = FcPatternGuard(unsafe { fontconfig_sys::FcPatternDuplicate(pattern.0) });
                assert!(!dup.0.is_null());
                let mut existing: *mut fontconfig_sys::FcCharSet = std::ptr::null_mut();
                let charset = if unsafe {
                    fontconfig_sys::FcPatternGetCharSet(
                        dup.0,
                        fontconfig::FC_CHARSET.as_ptr(),
                        0,
                        &mut existing,
                    )
                } == fontconfig_sys::FcResultMatch
                    && !existing.is_null()
                {
                    FcCharSetGuard(unsafe { fontconfig_sys::FcCharSetCopy(existing) })
                } else {
                    FcCharSetGuard(unsafe { fontconfig_sys::FcCharSetCreate() })
                };
                assert!(!charset.0.is_null());
                assert_ne!(
                    unsafe { fontconfig_sys::FcCharSetAddChar(charset.0, ch as u32) },
                    0
                );
                unsafe {
                    fontconfig_sys::FcPatternDel(dup.0, fontconfig::FC_CHARSET.as_ptr());
                }
                assert_ne!(
                    unsafe {
                        fontconfig_sys::FcPatternAddCharSet(
                            dup.0,
                            fontconfig::FC_CHARSET.as_ptr(),
                            charset.0,
                        )
                    },
                    0
                );
                dup
            }
        };
        assert!(!query_pattern.0.is_null());
        // SAFETY: the borrowed owner holds its native mutex for this entire
        // query; pattern and object-set guards remain live until its font set
        // has been converted to owned Rust metadata.
        let fonts = FcFontSetGuard(unsafe {
            fontconfig_sys::FcFontList(
                borrow.native_ptr().expect("validated native fixture"),
                query_pattern.0,
                objects.0,
            )
        });
        assert!(!fonts.0.is_null());
        match selection {
            ReferenceSelection::FirstEightMetadata => fonts
                .patterns()
                .take(8)
                .filter_map(listed_font_from_raw_pattern)
                .collect(),
            ReferenceSelection::Covering(_) => fonts
                .patterns()
                .filter_map(listed_font_from_raw_pattern)
                .collect(),
        }
    })
}

#[test]
fn identical_native_candidate_queries_are_reused_until_catalog_changes() {
    let config = native_fixture();
    config.clear_caches();
    super::NATIVE_CANDIDATE_QUERIES.with(|count| count.set(0));
    let first = config.list_candidates(Some("DejaVu Sans Mono"), &[], None, &[]);
    let second = config.list_candidates(Some("DejaVu Sans Mono"), &[], None, &[]);
    assert_eq!(first, second);
    assert_eq!(super::NATIVE_CANDIDATE_QUERIES.with(|count| count.get()), 1);
    config.clear_caches();
    assert_eq!(
        first,
        config.list_candidates(Some("DejaVu Sans Mono"), &[], None, &[])
    );
    assert_eq!(super::NATIVE_CANDIDATE_QUERIES.with(|count| count.get()), 2);
}

fn font_sym(name: &str) -> neovm_core::emacs_core::SymId {
    intern(name)
}

#[test]
fn registry_hint_matches_wildcard_patterns() {
    let hint = registry_hint("JISX0208*").expect("jisx0208 wildcard");
    assert_eq!(hint.lang, Some("ja"));
    assert_eq!(hint.uniquifiers, &[0x4E55]);
}

#[test]
fn registry_hint_matches_case_insensitively() {
    let hint = registry_hint("GB2312.1980-0").expect("gb2312");
    assert_eq!(hint.lang, Some("zh-cn"));
    assert_eq!(hint.uniquifiers, &[0x4E13]);
}

#[test]
fn registry_query_chars_use_gnu_uniquifiers() {
    assert_eq!(
        registry_query_chars(Some("gb2312.1980-0"), '好'),
        vec![0x4E13]
    );
    assert_eq!(
        registry_query_chars(Some("cns11643.1992-2"), '好'),
        vec![0x4E33, 0x7934]
    );
    assert_eq!(registry_query_chars(None, '好'), vec!['好' as u32]);
}

#[test]
fn query_charset_ranges_follow_gnu_registry_uniquifiers_when_registry_is_present() {
    let spec = StoredFontSpec {
        size: None,
        family: None,
        registry: Some(font_sym("gb2312.1980-0")),
        lang: None,
        weight: None,
        slant: None,
        width: None,
        otf: None,
        definition: Some(neovm_core::emacs_core::fontset::FontDefinitionMetadata {
            name: font_sym("test-font"),
            encoding: font_sym("unicode"),
            repertory: Some(FontRepertory::CharTableRanges(vec![(0x4E00, 0x9FFF)])),
        }),
        ascii_match: Default::default(),
    };

    assert_eq!(
        query_charset_ranges(&spec, '好'),
        vec![(0x4E13, 0x4E13), ('好' as u32, '好' as u32)]
    );
}

#[test]
fn query_charset_ranges_do_not_treat_repertory_metadata_as_glyph_coverage() {
    let spec = StoredFontSpec {
        size: None,
        family: None,
        registry: None,
        lang: None,
        weight: None,
        slant: None,
        width: None,
        otf: None,
        definition: Some(neovm_core::emacs_core::fontset::FontDefinitionMetadata {
            name: font_sym("test-font"),
            encoding: font_sym("unicode"),
            repertory: Some(FontRepertory::CharTableRanges(vec![(0x4E00, 0x9FFF)])),
        }),
        ascii_match: Default::default(),
    };

    assert!(query_charset_ranges(&spec, '好').is_empty());
}

#[test]
fn query_charset_ranges_skip_generic_gnu_registries() {
    for registry in ["ascii-0", "iso10646-1", "unicode-bmp"] {
        let spec = StoredFontSpec {
            size: None,
            family: None,
            registry: Some(font_sym(registry)),
            lang: None,
            weight: None,
            slant: None,
            width: None,
            otf: None,
            definition: None,
            ascii_match: Default::default(),
        };
        assert!(query_charset_ranges(&spec, '好').is_empty(), "{registry}");
    }
}

fn gb2312_registry_pattern() -> (
    FcPatternGuard,
    FcCharSetGuard,
    FcLangSetGuard,
    Vec<String>,
    Vec<(u32, u32)>,
) {
    let spec = StoredFontSpec {
        size: None,
        family: None,
        registry: Some(font_sym("gb2312.1980-0")),
        lang: None,
        weight: None,
        slant: None,
        width: None,
        otf: None,
        definition: None,
        ascii_match: Default::default(),
    };
    let representative = representative_char_for_spec(&spec);
    let ranges = query_charset_ranges(&spec, representative);
    let langs = combined_query_langs(
        spec.registry
            .map(resolve_sym)
            .and_then(crate::font::policy::registry_language),
        spec.lang.map(resolve_sym),
    );

    let pattern = unsafe { fontconfig_sys::FcPatternCreate() };
    assert!(!pattern.is_null());
    let pattern = FcPatternGuard(pattern);
    let charset = unsafe { fontconfig_sys::FcCharSetCreate() };
    assert!(!charset.is_null());
    let charset = FcCharSetGuard(charset);
    let langset = unsafe { fontconfig_sys::FcLangSetCreate() };
    assert!(!langset.is_null());
    let langset = FcLangSetGuard(langset);
    assert_ne!(
        unsafe { fontconfig_sys::FcCharSetAddChar(charset.0, 0x4E13) },
        0
    );
    let lang = CString::new("zh-cn").unwrap();
    assert_ne!(
        unsafe { fontconfig_sys::FcLangSetAdd(langset.0, lang.as_ptr().cast()) },
        0
    );
    assert_ne!(
        unsafe {
            fontconfig_sys::FcPatternAddCharSet(
                pattern.0,
                fontconfig::FC_CHARSET.as_ptr(),
                charset.0,
            )
        },
        0
    );
    assert_ne!(
        unsafe {
            fontconfig_sys::FcPatternAddLangSet(pattern.0, fontconfig::FC_LANG.as_ptr(), langset.0)
        },
        0
    );
    (pattern, charset, langset, langs, ranges)
}

#[test]
fn registry_charset_queries_keep_gnu_fontconfig_candidate_order() {
    let (pattern, _charset, _langset, langs, ranges) = gb2312_registry_pattern();
    let config = native_fixture();
    let expected: Vec<(String, String)> =
        native_reference_candidates(&config, &pattern, ReferenceSelection::FirstEightMetadata)
            .into_iter()
            .map(|candidate| (candidate.matched.family, candidate.style))
            .collect();
    assert!(
        !expected.is_empty(),
        "raw GNU-shaped fontconfig query should yield candidates"
    );

    let actual: Vec<(String, String)> = config
        .list_candidates(None, &ranges, None, &langs)
        .into_iter()
        .take(expected.len())
        .map(|candidate| (candidate.matched.family, candidate.style))
        .collect();

    assert_eq!(actual, expected);
}

#[test]
fn spacing_score_is_neutral_without_requested_spacing() {
    assert_eq!(
        spacing_score(None, Some(FONT_SPACING_PROPORTIONAL), true),
        0
    );
    assert_eq!(spacing_score(None, Some(FONT_SPACING_MONO), true), 0);
}

#[test]
fn registry_candidates_preserve_coverage_for_required_character_filtering() {
    let (pattern, _charset, _langset, langs, ranges) = gb2312_registry_pattern();
    let config = native_fixture();
    for ch in ['好', '\u{10ffff}'] {
        let expected =
            native_reference_candidates(&config, &pattern, ReferenceSelection::Covering(ch));
        if ch == '好' {
            assert!(!expected.is_empty(), "installed CJK fallback required");
        } else {
            assert!(expected.is_empty());
        }
        let actual = config.query_uncached(
            None,
            &ranges,
            Some(ch as u32),
            &langs,
            super::FcQueryKind::List,
        );
        assert_eq!(actual, expected, "registry query for {ch:?}");
    }
}

#[test]
fn registry_and_spec_langs_are_deduplicated() {
    assert_eq!(
        combined_query_langs(Some("zh-cn"), Some("zh-cn")),
        vec!["zh-cn"]
    );
    assert_eq!(
        combined_query_langs(Some("zh-cn"), Some("zh")),
        vec!["zh-cn", "zh"]
    );
}

#[test]
fn wildcard_match_handles_star_and_question() {
    assert!(wildcard_casefold_match("jisx0208*", "jisx0208.1983-0"));
    assert!(wildcard_casefold_match("gb?-0", "gbk-0"));
    assert!(!wildcard_casefold_match("big5-0", "gbk-0"));
}

#[test]
fn registry_only_fontset_specs_try_requested_family_before_unspecified_fallback() {
    let spec = StoredFontSpec {
        size: None,
        family: None,
        registry: Some(font_sym("gb2312.1980-0")),
        lang: None,
        weight: None,
        slant: None,
        width: None,
        otf: None,
        definition: None,
        ascii_match: Default::default(),
    };
    let config = native_fixture();
    let order = family_search_order(
        super::test_config::QueryOwner::Fixture(&config),
        "monospace",
        &spec,
    );
    assert!(matches!(order.first(), Some(Some(_))));
    assert!(matches!(order.last(), Some(None)));
}

#[test]
fn constrained_fontset_specs_without_family_try_requested_family_first() {
    let spec = StoredFontSpec {
        size: None,
        family: None,
        registry: None,
        lang: Some(font_sym("zh-cn")),
        weight: Some(FontWeight::SEMI_BOLD),
        slant: None,
        width: None,
        otf: None,
        definition: None,
        ascii_match: Default::default(),
    };
    let config = native_fixture();
    let order = family_search_order(
        super::test_config::QueryOwner::Fixture(&config),
        "monospace",
        &spec,
    );
    assert!(matches!(order.first(), Some(Some(_))));
    assert!(matches!(order.last(), Some(None)));
}

#[test]
fn points_to_pixels_rounds_like_gnu_point_to_pixel() {
    assert_eq!(points_to_layout_pixels(10.0, 100.0), 14.0);
    assert_eq!(points_to_layout_pixels(12.0, 100.0), 17.0);
    assert_eq!(points_to_layout_pixels(16.0, 100.0), 22.0);
    // 22pt @ 100dpi: GNU PT_PER_INCH=72.27 gives 30, not the 31 that a
    // 72.0 divisor would (the font-selection oracle's h220 case).
    assert_eq!(points_to_layout_pixels(22.0, 100.0), 30.0);
}

#[test]
fn frame_res_fallback_uses_display_height_and_mm() {
    let dpi = fallback_frame_res_y(1080, 274);
    assert!((dpi - 100.14).abs() < 0.1);
    assert_eq!(fallback_frame_res_y(1080, 0), 100.0);
}

#[test]
fn style_weight_prefers_semibold_over_regular_alias() {
    assert_eq!(style_weight("SemiBold,Regular"), Some(600));
    assert_eq!(style_weight("SemiBold Italic,Italic"), Some(600));
}

#[test]
fn font_variations_parse_as_exact_opentype_coordinates() {
    let coords = super::parse_font_variations("wght=650,wdth=90.5,broken,toolong=1");

    assert_eq!(coords.len(), 2);
    assert_eq!(coords[0].tag(), u32::from_be_bytes(*b"wght"));
    assert_eq!(coords[0].value(), 650.0);
    assert_eq!(coords[1].tag(), u32::from_be_bytes(*b"wdth"));
    assert_eq!(coords[1].value(), 90.5);
}

#[test]
fn spacing_categories_follow_gnu_numeric_ranges() {
    assert_eq!(normalize_spacing(0), Some(SpacingClass::Proportional));
    assert_eq!(normalize_spacing(90), Some(SpacingClass::Dual));
    assert_eq!(normalize_spacing(100), Some(SpacingClass::Mono));
    assert_eq!(normalize_spacing(110), Some(SpacingClass::Charcell));
}

#[test]
fn monospace_preference_penalizes_proportional_candidates() {
    let mono_candidate = ListedFont {
        foundry: None,
        matched: super::FontMatch {
            family: "Noto Sans Mono CJK SC".to_string(),
            file: None,
            face_index: 0,
            variation_coords: Vec::new(),
            postscript_name: None,
            weight: Some(700),
            slant: FontSlant::Normal,
            size: PlatformFontSize::Scalable,
        },
        style: "Bold".to_string(),
        weight_css: Some(700),
        width: Some(FontWidth::Normal),
        spacing: Some(FONT_SPACING_MONO),
    };
    let proportional_candidate = ListedFont {
        foundry: None,
        matched: super::FontMatch {
            family: "Noto Sans CJK SC".to_string(),
            file: None,
            face_index: 0,
            variation_coords: Vec::new(),
            postscript_name: None,
            weight: Some(700),
            slant: FontSlant::Normal,
            size: PlatformFontSize::Scalable,
        },
        style: "Bold".to_string(),
        weight_css: Some(700),
        width: Some(FontWidth::Normal),
        spacing: Some(FONT_SPACING_PROPORTIONAL),
    };

    let mono_score = candidate_score(
        &mono_candidate,
        800,
        false,
        None,
        Some(FONT_SPACING_MONO),
        true,
        Some("Noto Sans Mono"),
    );
    let proportional_score = candidate_score(
        &proportional_candidate,
        800,
        false,
        None,
        Some(FONT_SPACING_MONO),
        true,
        Some("Noto Sans Mono"),
    );

    assert!(
        mono_score < proportional_score,
        "expected mono candidate to outrank proportional candidate: mono={mono_score:?} proportional={proportional_score:?}"
    );
}

#[test]
fn family_affinity_prefers_requested_family_over_unrelated_fixed_pitch_fallback() {
    let requested_family_candidate = ListedFont {
        foundry: None,
        matched: super::FontMatch {
            family: "Noto Sans Mono CJK SC".to_string(),
            file: None,
            face_index: 0,
            variation_coords: Vec::new(),
            postscript_name: None,
            weight: Some(400),
            slant: FontSlant::Normal,
            size: PlatformFontSize::Scalable,
        },
        style: "Regular".to_string(),
        weight_css: Some(400),
        width: Some(FontWidth::Normal),
        spacing: None,
    };
    let unrelated_fixed_candidate = ListedFont {
        foundry: None,
        matched: super::FontMatch {
            family: "Sarasa Fixed Slab SC".to_string(),
            file: None,
            face_index: 0,
            variation_coords: Vec::new(),
            postscript_name: None,
            weight: Some(400),
            slant: FontSlant::Normal,
            size: PlatformFontSize::Scalable,
        },
        style: "Regular".to_string(),
        weight_css: Some(400),
        width: Some(FontWidth::Normal),
        spacing: Some(90),
    };

    let requested_score = candidate_score(
        &requested_family_candidate,
        400,
        false,
        None,
        None,
        true,
        Some("Noto Sans Mono"),
    );
    let fallback_score = candidate_score(
        &unrelated_fixed_candidate,
        400,
        false,
        None,
        None,
        true,
        Some("Noto Sans Mono"),
    );

    assert!(
        requested_score < fallback_score,
        "expected requested-family CJK companion to outrank unrelated fixed fallback: requested={requested_score:?} fallback={fallback_score:?}"
    );
}

#[test]
fn family_affinity_treats_cjk_companion_as_close_match() {
    assert_eq!(
        family_affinity_score(Some("Noto Sans Mono"), "Noto Sans Mono CJK SC"),
        5
    );
    assert_eq!(
        family_affinity_score(Some("Noto Sans Mono"), "Sarasa Fixed SC"),
        80
    );
}

#[test]
fn find_font_candidate_prefers_the_requested_family_over_an_earlier_fallback() {
    let candidate = |family: &str, file: &str| ListedFont {
        foundry: None,
        matched: super::FontMatch {
            family: family.to_string(),
            file: Some(file.to_string()),
            face_index: 0,
            variation_coords: Vec::new(),
            postscript_name: None,
            weight: Some(400),
            slant: FontSlant::Normal,
            size: PlatformFontSize::Scalable,
        },
        style: "Regular".to_string(),
        weight_css: Some(400),
        width: Some(FontWidth::Normal),
        spacing: None,
    };
    let spec = StoredFontSpec {
        size: None,
        family: Some(font_sym("Symbols Nerd Font Mono")),
        registry: None,
        lang: None,
        weight: Some(FontWeight::Normal),
        slant: Some(FontSlant::Normal),
        width: None,
        otf: None,
        definition: None,
        ascii_match: Default::default(),
    };

    let selected = select_find_font_candidate(
        vec![
            candidate("Noto Sans", "noto.ttf"),
            candidate("Symbols Nerd Font Mono", "symbols.ttf"),
        ],
        &spec,
    )
    .expect("matching candidate");

    assert_eq!(selected.matched.file.as_deref(), Some("symbols.ttf"));
}

#[test]
fn find_font_candidate_prefers_requested_width_over_candidate_order() {
    let candidate = |file: &str, width: FontWidth| ListedFont {
        foundry: None,
        matched: super::FontMatch {
            family: "Iosevka".to_string(),
            file: Some(file.to_string()),
            face_index: 0,
            variation_coords: Vec::new(),
            postscript_name: None,
            weight: Some(700),
            slant: FontSlant::Normal,
            size: PlatformFontSize::Scalable,
        },
        style: "Bold".to_string(),
        weight_css: Some(700),
        width: Some(width),
        spacing: None,
    };
    let spec = StoredFontSpec {
        size: None,
        family: Some(font_sym("Iosevka")),
        registry: None,
        lang: None,
        weight: Some(FontWeight::Bold),
        slant: Some(FontSlant::Normal),
        width: Some(FontWidth::Normal),
        otf: None,
        definition: None,
        ascii_match: Default::default(),
    };

    let selected = select_find_font_candidate(
        vec![
            candidate("Iosevka-ExtendedBold.ttf", FontWidth::Expanded),
            candidate("Iosevka-Bold.ttf", FontWidth::Normal),
        ],
        &spec,
    )
    .expect("matching candidate");

    assert_eq!(selected.matched.file.as_deref(), Some("Iosevka-Bold.ttf"));
}

#[test]
fn best_candidate_for_pass_preserves_each_equal_score_entity_ordinal() {
    let candidates = vec![
        ListedFont {
            foundry: None,
            matched: super::FontMatch {
                family: "Noto Sans Mono CJK SC".to_string(),
                file: Some("mono.ttc".to_string()),
                face_index: 0,
                variation_coords: Vec::new(),
                postscript_name: Some("Mono-Medium".to_string()),
                weight: Some(500),
                slant: FontSlant::Normal,
                size: PlatformFontSize::Scalable,
            },
            style: "Medium".to_string(),
            weight_css: Some(500),
            width: Some(FontWidth::Normal),
            spacing: None,
        },
        ListedFont {
            foundry: None,
            matched: super::FontMatch {
                family: "Noto Sans CJK JP".to_string(),
                file: Some("sans.ttc".to_string()),
                face_index: 0,
                variation_coords: Vec::new(),
                postscript_name: Some("Sans-Regular".to_string()),
                weight: Some(400),
                slant: FontSlant::Normal,
                size: PlatformFontSize::Scalable,
            },
            style: "Regular".to_string(),
            weight_css: Some(400),
            width: Some(FontWidth::Normal),
            spacing: None,
        },
        ListedFont {
            foundry: None,
            matched: super::FontMatch {
                family: "Noto Sans Mono CJK SC".to_string(),
                file: Some("mono.ttc".to_string()),
                face_index: 0,
                variation_coords: Vec::new(),
                postscript_name: Some("Mono-Regular".to_string()),
                weight: Some(400),
                slant: FontSlant::Normal,
                size: PlatformFontSize::Scalable,
            },
            style: "Regular".to_string(),
            weight_css: Some(400),
            width: Some(FontWidth::Normal),
            spacing: None,
        },
    ];

    let matched = super::best_candidate_for_pass(candidates, 400, false, None, None, true, None)
        .expect("best candidate");
    assert_eq!(matched.family, "Noto Sans CJK JP");
    assert_eq!(matched.postscript_name.as_deref(), Some("Sans-Regular"));
}

#[test]
fn fc_list_candidates_tolerates_empty_fontsets() {
    let config = native_fixture();
    let _ = config.list_candidates(
        Some("definitely-missing-neomacs-font-family"),
        &[(0x10FFFF, 0x10FFFF)],
        Some(0x10FFFF),
        &[String::from("zz-zz")],
    );
}

#[test]
fn fontconfig_handle_initializes() {
    assert!(super::fontconfig_handle().is_some(), "fontconfig handle");
}

#[test]
fn invalid_fontconfig_family_is_not_classified_as_monospace() {
    assert!(!super::family_prefers_monospace(
        super::test_config::QueryOwner::Fixture(&native_fixture()),
        "invalid\0family"
    ));
}

#[test]
fn default_subpixel_order_resolves_to_known_variant() {
    assert!(matches!(
        super::default_subpixel_order(),
        super::FontconfigSubpixelOrder::Unknown
            | super::FontconfigSubpixelOrder::None
            | super::FontconfigSubpixelOrder::Rgb
            | super::FontconfigSubpixelOrder::Bgr
            | super::FontconfigSubpixelOrder::VRgb
            | super::FontconfigSubpixelOrder::VBgr
    ));
}

#[test]
fn required_character_filters_native_enumeration_before_returning_patterns() {
    let config = native_fixture();
    super::NATIVE_UNSUPPORTED_PATTERNS.with(|count| count.set(0));
    let candidates =
        config.query_uncached(None, &[], Some('好' as u32), &[], super::FcQueryKind::List);
    assert!(!candidates.is_empty(), "installed CJK fallback required");
    assert_eq!(
        super::NATIVE_UNSUPPORTED_PATTERNS.with(|count| count.get()),
        0,
        "unrelated font patterns must be rejected by native discovery"
    );
}

#[test]
fn required_character_discovery_preserves_postfiltered_candidate_order() {
    let config = native_fixture();
    for family in [None, Some("DejaVu Sans Mono"), Some("DejaVu Serif")] {
        let pattern = FcPatternGuard(unsafe { fontconfig_sys::FcPatternCreate() });
        assert!(!pattern.0.is_null());
        if let Some(family) = family {
            let name = CString::new(family).unwrap();
            assert_ne!(
                unsafe {
                    fontconfig_sys::FcPatternAddString(
                        pattern.0,
                        fontconfig::FC_FAMILY.as_ptr(),
                        name.as_ptr().cast(),
                    )
                },
                0
            );
        }
        for ch in ['a', 'é', '\u{301}', '好', 'ש', 'س', '👩', '\u{10ffff}'] {
            let expected =
                native_reference_candidates(&config, &pattern, ReferenceSelection::Covering(ch));
            let actual =
                config.query_uncached(family, &[], Some(ch as u32), &[], super::FcQueryKind::List);
            assert_eq!(
                actual.len(),
                expected.len(),
                "family={family:?} char={ch:?}"
            );
            for (actual, expected) in actual.iter().zip(&expected) {
                assert_eq!(actual, expected, "family={family:?} char={ch:?}");
            }
        }
    }
}

#[test]
fn isolated_native_defaults_preserve_explicit_language_and_dpi() {
    let config = native_fixture();
    config.with_reference_config(|owner| {
        // SAFETY: the returned pattern is owned immediately by its guard.
        let pattern = FcPatternGuard(unsafe { fontconfig_sys::FcPatternCreate() });
        assert!(!pattern.0.is_null());
        // SAFETY: live exclusive pattern; Fontconfig copies these input values.
        assert_ne!(
            unsafe {
                fontconfig_sys::FcPatternAddString(
                    pattern.0,
                    fontconfig::FC_LANG.as_ptr(),
                    c"zh-cn".as_ptr().cast(),
                )
            },
            0
        );
        // SAFETY: live exclusive pattern and the scalar is copied.
        assert_ne!(
            unsafe {
                fontconfig_sys::FcPatternAddDouble(
                    pattern.0,
                    fontconfig_sys::constants::FC_DPI.as_ptr(),
                    168.0,
                )
            },
            0
        );
        owner.apply_defaults(&pattern).expect("fixture defaults");
        let borrowed = pattern.as_ref().expect("live pattern guard");
        assert_eq!(
            super::raw_pattern_string(borrowed, fontconfig::FC_LANG).as_deref(),
            Some("zh-cn")
        );
        assert_eq!(
            super::raw_pattern_double(borrowed, fontconfig_sys::constants::FC_DPI),
            Some(168.0)
        );
        // Verify no duplicate fallback entries were appended at slot 1.
        let mut ignored: std::ffi::c_int = 0;
        assert_eq!(
            unsafe {
                fontconfig_sys::FcPatternGetInteger(
                    pattern.0,
                    fontconfig::FC_LANG.as_ptr(),
                    1,
                    &mut ignored,
                )
            },
            fontconfig_sys::FcResultNoId
        );
        assert_eq!(
            unsafe {
                fontconfig_sys::FcPatternGetInteger(
                    pattern.0,
                    fontconfig_sys::constants::FC_DPI.as_ptr(),
                    1,
                    &mut ignored,
                )
            },
            fontconfig_sys::FcResultNoId
        );
        assert!(FcPatternGuard(std::ptr::null_mut()).as_ref().is_none());
        assert_eq!(FcFontSetGuard(std::ptr::null_mut()).patterns().count(), 0);
    });
}

#[test]
fn isolated_native_defaults_preserve_langset_and_integer_dpi_and_fill_absent() {
    let config = native_fixture();
    config.with_reference_config(|owner| {
        // 1. Pre-existing `FcLangSet` language and `c_int` DPI must be preserved
        //    without appending default `"en"` / `96.0` entries or overflowing the stack.
        // SAFETY: the returned pattern and langset are owned immediately by guards.
        let pattern = FcPatternGuard(unsafe { fontconfig_sys::FcPatternCreate() });
        assert!(!pattern.0.is_null());
        let langset = FcLangSetGuard(unsafe { fontconfig_sys::FcLangSetCreate() });
        assert!(!langset.0.is_null());
        assert_ne!(
            unsafe { fontconfig_sys::FcLangSetAdd(langset.0, c"ja".as_ptr().cast()) },
            0
        );
        assert_ne!(
            unsafe {
                fontconfig_sys::FcPatternAddLangSet(
                    pattern.0,
                    fontconfig::FC_LANG.as_ptr(),
                    langset.0,
                )
            },
            0
        );
        assert_ne!(
            unsafe {
                fontconfig_sys::FcPatternAddInteger(
                    pattern.0,
                    fontconfig_sys::constants::FC_DPI.as_ptr(),
                    144,
                )
            },
            0
        );
        owner.apply_defaults(&pattern).expect("fixture defaults");

        let mut stored_langset = std::ptr::null_mut();
        assert_eq!(
            unsafe {
                fontconfig_sys::FcPatternGetLangSet(
                    pattern.0,
                    fontconfig::FC_LANG.as_ptr(),
                    0,
                    &mut stored_langset,
                )
            },
            fontconfig_sys::FcResultMatch
        );
        assert!(!stored_langset.is_null());
        assert_eq!(
            unsafe { fontconfig_sys::FcLangSetHasLang(stored_langset, c"ja".as_ptr().cast()) },
            fontconfig_sys::FcLangEqual
        );
        let mut ignored: std::ffi::c_int = 0;
        assert_eq!(
            unsafe {
                fontconfig_sys::FcPatternGetInteger(
                    pattern.0,
                    fontconfig::FC_LANG.as_ptr(),
                    1,
                    &mut ignored,
                )
            },
            fontconfig_sys::FcResultNoId,
            "apply_defaults must not append default \"en\" when a LangSet is already set"
        );
        let borrowed = pattern.as_ref().expect("live pattern guard");
        assert_eq!(
            super::raw_pattern_int(borrowed, fontconfig_sys::constants::FC_DPI),
            Some(144)
        );
        assert_eq!(
            unsafe {
                fontconfig_sys::FcPatternGetInteger(
                    pattern.0,
                    fontconfig_sys::constants::FC_DPI.as_ptr(),
                    1,
                    &mut ignored,
                )
            },
            fontconfig_sys::FcResultNoId,
            "apply_defaults must not append default 96.0 when an integer DPI is already set"
        );

        // 2. Absent language and DPI must receive the fixture defaults (`"en"` and `96.0`).
        let empty = FcPatternGuard(unsafe { fontconfig_sys::FcPatternCreate() });
        assert!(!empty.0.is_null());
        owner
            .apply_defaults(&empty)
            .expect("fixture defaults on empty pattern");
        let empty_ref = empty.as_ref().expect("live empty pattern guard");
        assert_eq!(
            super::raw_pattern_string(empty_ref, fontconfig::FC_LANG).as_deref(),
            Some("en")
        );
        assert_eq!(
            super::raw_pattern_double(empty_ref, fontconfig_sys::constants::FC_DPI),
            Some(96.0)
        );
    });
}

#[test]
fn isolated_native_catalogues_keep_query_and_foundry_caches_with_their_owner() {
    let first = native_fixture();
    let second = native_fixture();
    let query = || {
        (
            Some("DejaVu Sans Mono"),
            Vec::<(u32, u32)>::new(),
            Vec::<String>::new(),
        )
    };
    first.clear_caches();
    second.clear_caches();
    super::NATIVE_CANDIDATE_QUERIES.with(|n| n.set(0));
    let (family, ranges, langs) = query();
    let expected = first.list_candidates(family, &ranges, None, &langs);
    assert!(
        !expected.is_empty(),
        "pinned native candidates are mandatory"
    );
    assert_eq!(super::NATIVE_CANDIDATE_QUERIES.with(|n| n.get()), 1);
    assert_eq!(
        second.list_candidates(family, &ranges, None, &langs),
        expected
    );
    assert_eq!(
        super::NATIVE_CANDIDATE_QUERIES.with(|n| n.get()),
        2,
        "an independent owner has an independent cache"
    );
    let file = expected[0]
        .matched
        .file
        .as_deref()
        .expect("file-backed native candidate");
    assert!(
        first.foundry_for_file(file).is_some(),
        "pinned DejaVu exposes its real foundry"
    );
    assert_eq!(first.foundry_for_file(file), second.foundry_for_file(file));
    first.clear_caches();
    assert_eq!(
        second.list_candidates(family, &ranges, None, &langs),
        expected
    );
    assert_eq!(
        super::NATIVE_CANDIDATE_QUERIES.with(|n| n.get()),
        2,
        "clearing one owner cannot invalidate another"
    );
}

#[test]
fn named_listing_native_weight_projection_matches_gnu_nearest_table_and_lower_ties() {
    // font.c:font_style_to_value rounds a native numeric value to the
    // nearest weight-table row, choosing the lower row on an equal distance.
    for (native, css) in [
        (0, 100),
        (40, 200),
        (50, 300),
        (52, 300),
        (53, 350),
        (55, 350),
        (67, 350),
        (68, 400),
        (80, 400),
        (100, 500),
        (140, 500),
        (141, 600),
        (180, 600),
        (190, 600),
        (191, 700),
        (200, 700),
        (205, 800),
        (210, 900),
        (250, 950),
    ] {
        assert_eq!(
            super::map_fontconfig_weight_raw(native),
            css,
            "native weight {native}"
        );
    }
}

#[test]
fn fontconfig_pattern_readers_do_not_accept_raw_pointers_safely() {
    let source = include_str!("../../fontconfig.rs");
    let mut offenders = Vec::new();
    let lines: Vec<&str> = source.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        let is_safe_fn = trimmed.starts_with("fn ")
            || trimmed.starts_with("pub fn ")
            || trimmed.starts_with("pub(crate) fn ")
            || trimmed.starts_with("pub(super) fn ");
        if !is_safe_fn {
            continue;
        }
        let mut sig = String::new();
        for next in &lines[idx..] {
            sig.push_str(next.trim());
            sig.push(' ');
            if next.contains('{') || next.contains(';') {
                break;
            }
        }
        let params = sig
            .split_once('(')
            .and_then(|(_, rest)| rest.split_once(')'))
            .map(|(p, _)| p)
            .unwrap_or("");
        if params.contains("*mut fontconfig_sys::FcPattern")
            || params.contains("*const fontconfig_sys::FcPattern")
        {
            offenders.push(format!("line {}: {}", idx + 1, trimmed));
        }
    }
    assert!(
        offenders.is_empty(),
        "safe Fontconfig helper functions must not accept raw FcPattern pointers (B3):\n{}",
        offenders.join("\n")
    );
}

#[test]
fn pattern_ref_borrows_live_guards_and_rejects_null_guards() {
    // Null guards hand out no PatternRef and empty iteration.
    assert!(FcPatternGuard(std::ptr::null_mut()).as_ref().is_none());
    assert_eq!(FcFontSetGuard(std::ptr::null_mut()).patterns().count(), 0);

    // Live FcPatternGuard exposes a PatternRef that reads all typed fields.
    // SAFETY: FcPatternCreate returns an owned pattern freed by FcPatternGuard.
    let pattern = FcPatternGuard(unsafe { fontconfig_sys::FcPatternCreate() });
    assert!(!pattern.0.is_null());
    // SAFETY: `pattern.0` is an exclusively owned live FcPattern; all values are copied.
    unsafe {
        assert_ne!(
            fontconfig_sys::FcPatternAddString(
                pattern.0,
                fontconfig::FC_FAMILY.as_ptr(),
                c"DejaVu Sans Mono".as_ptr().cast(),
            ),
            0
        );
        assert_ne!(
            fontconfig_sys::FcPatternAddInteger(pattern.0, fontconfig::FC_WEIGHT.as_ptr(), 200),
            0
        );
        assert_ne!(
            fontconfig_sys::FcPatternAddBool(pattern.0, fontconfig::FC_SCALABLE.as_ptr(), 1),
            0
        );
        assert_ne!(
            fontconfig_sys::FcPatternAddDouble(pattern.0, fontconfig::FC_PIXEL_SIZE.as_ptr(), 14.5),
            0
        );
    }
    let borrowed = pattern.as_ref().expect("non-null FcPatternGuard");
    assert_eq!(
        super::raw_pattern_string(borrowed, fontconfig::FC_FAMILY).as_deref(),
        Some("DejaVu Sans Mono")
    );
    assert_eq!(
        super::raw_pattern_int(borrowed, fontconfig::FC_WEIGHT),
        Some(200)
    );
    assert_eq!(
        super::raw_pattern_bool(borrowed, fontconfig::FC_SCALABLE),
        Some(true)
    );
    assert_eq!(
        super::raw_pattern_double(borrowed, fontconfig::FC_PIXEL_SIZE),
        Some(14.5)
    );
    assert!(super::raw_pattern_supports_any_char(borrowed, &[]));
    assert!(!super::raw_pattern_supports_any_char(
        borrowed,
        &['A' as u32]
    ));
}

#[test]
fn generic_family_aliases_resolve_through_canonical_fontconfig_names() {
    let config = native_fixture();
    config.clear_caches();
    let owner = super::test_config::QueryOwner::Fixture(&config);
    let expected_mono = super::resolve_family(owner, "monospace");
    let expected_sans = super::resolve_family(owner, "sans-serif");
    let expected_serif = super::resolve_family(owner, "serif");

    assert_ne!(
        expected_sans, expected_mono,
        "fixture must distinguish sans-serif from monospace"
    );
    assert_eq!(super::resolve_family(owner, "Mono"), expected_mono);
    assert_eq!(super::resolve_family(owner, "Monospace"), expected_mono);
    assert_eq!(super::resolve_family(owner, "Sans"), expected_sans);
    assert_eq!(super::resolve_family(owner, "Sans Serif"), expected_sans);
    assert_eq!(super::resolve_family(owner, "sans serif"), expected_sans);
    assert_eq!(super::resolve_family(owner, "SANS-SERIF"), expected_sans);
    assert_eq!(super::resolve_family(owner, "Serif"), expected_serif);
    assert_eq!(super::resolve_family(owner, "DejaVu Sans"), "DejaVu Sans");
}

/// GNU resolves one `ftfont_generic_family_list` slot at a time, when a spec
/// first names it (`ftfont_resolve_generic_family`); spellings of one generic
/// share its slot, and other families never query.
#[test]
fn generic_families_resolve_one_at_a_time_on_first_query() {
    let config = native_fixture();
    config.clear_caches();
    let owner = super::test_config::QueryOwner::Fixture(&config);
    let queries = {
        let before = super::generic_family_queries();
        move || super::generic_family_queries() - before
    };

    let mono = super::resolve_family(owner, "Mono");
    assert_eq!(queries(), 1, "only the requested generic is matched");
    assert_eq!(super::resolve_family(owner, "monospace"), mono);
    assert_eq!(super::resolve_family(owner, "Monospace"), mono);
    assert_eq!(queries(), 1, "spellings of one generic share its slot");

    super::resolve_family(owner, "Sans");
    super::resolve_family(owner, "sans-serif");
    assert_eq!(queries(), 2);
    assert_eq!(super::resolve_family(owner, "DejaVu Sans"), "DejaVu Sans");
    assert_eq!(queries(), 2, "a concrete family never queries");
    super::resolve_family(owner, "serif");
    assert_eq!(queries(), 3);

    // A catalog change retires every slot.
    config.clear_caches();
    assert_eq!(super::resolve_family(owner, "monospace"), mono);
    assert_eq!(queries(), 4);
}

/// GNU stores nil in a slot nothing matched and does not ask again; the
/// requested name is kept.
#[test]
fn an_unmatched_generic_is_remembered() {
    use crate::font_backend::FontFamilyName;
    let family = FontFamilyName::new("Absent").unwrap();
    let config = super::test_config::TestFontconfig::new(&[], &family, &family, &family).unwrap();
    let owner = super::test_config::QueryOwner::Fixture(&config);
    let before = super::generic_family_queries();
    for _ in 0..3 {
        assert_eq!(super::resolve_family(owner, "Monospace"), "Monospace");
    }
    assert_eq!(super::generic_family_queries() - before, 1);
}

/// One exact face's rendering policy is matched once per native catalog
/// publication, however many services ask and reset.
#[test]
fn render_policy_matches_once_per_catalog_publication() {
    use super::test_config::QueryOwner;
    use crate::font_backend::FontBackend;
    let file = neomacs_test_fonts::dejavu_2_37()
        .mono_regular()
        .to_str()
        .unwrap();
    let before = super::render_policy_queries();
    // `FontRenderOptions` has no `PartialEq`; its `Debug` names every field.
    let policy = |size, weight| {
        format!(
            "{:?}",
            super::render_policy(QueryOwner::System, file, 0, size, weight).into_options()
        )
    };
    let first = policy(14.0, None);
    for _ in 0..3 {
        assert_eq!(policy(14.0, None), first);
    }
    assert_eq!(super::render_policy_queries() - before, 1);

    // Size and weight are part of the policy's inputs.
    policy(15.0, None);
    policy(14.0, Some(700.0));
    assert_eq!(super::render_policy_queries() - before, 3);

    // A service-local reset (display identity, symbol policy, worker
    // install) is no catalog change: every service keeps the answer.
    let mut backend = crate::font_backend::FontconfigBackend::default();
    backend.advance_catalog_generation();
    assert_eq!(policy(14.0, None), first);
    assert_eq!(super::render_policy_queries() - before, 3);

    // A native publication retires it.
    let _ = backend.force_refresh_catalog();
    assert_eq!(policy(14.0, None), first);
    assert_eq!(super::render_policy_queries() - before, 4);
}

/// A query that ran outside the lock while the answers retired keeps its
/// answer out of the next publication's set.
#[test]
fn an_answer_raced_by_a_retirement_is_not_stored() {
    let mut caches = super::FontconfigCaches::default();
    let computed_for = caches.generation();
    caches.retire(None);
    caches.store_into(computed_for, |caches| {
        caches.spacing.insert("Raced".into(), Some(100));
    });
    assert!(caches.spacing.is_empty());

    let current = caches.generation();
    caches.store_into(current, |caches| {
        caches.spacing.insert("Current".into(), Some(100));
    });
    assert_eq!(caches.spacing.get("Current"), Some(&Some(100)));
}
