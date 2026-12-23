use neomacs_display_protocol::font::FontBackendKind;

#[test]
fn default_backend_matches_the_build_target() {
    let backend = super::default_font_backend();
    #[cfg(target_os = "linux")]
    assert_eq!(backend.kind(), FontBackendKind::Fontconfig);
    #[cfg(target_os = "macos")]
    assert_eq!(backend.kind(), FontBackendKind::CoreText);
    #[cfg(windows)]
    assert_eq!(backend.kind(), FontBackendKind::DirectWrite);
}

#[cfg(target_os = "macos")]
#[test]
fn core_text_candidates_are_complete_scalable_native_answers() {
    use super::FontBackend as _;

    let backend = super::CoreTextBackend::default();
    let family = super::FontFamilyName::new(backend.resolve_family("monospace"))
        .expect("CoreText generic family");
    let query = super::FontCandidateQuery {
        scope: super::FontCandidateScope::Family(family.clone()),
        required: super::RequiredFontCoverage::Any,
        charset_ranges: Vec::new(),
        any_of_chars: None,
        languages: Vec::new(),
        requested_weight: 400,
        requested_slant: neovm_core::face::FontSlant::Normal,
        requested_width: neovm_core::face::FontWidth::Normal,
        direction: super::TextDirection::LeftToRight,
    };
    let candidates = backend.list_candidates(&query);

    assert!(
        !candidates.is_empty(),
        "CoreText returned no face for resolved family {family:?}"
    );
    assert!(
        candidates.iter().all(|candidate| {
            candidate.matched.metadata.size == super::PlatformFontSize::Scalable
        })
    );

    let matched = candidates
        .into_iter()
        .find_map(|candidate| backend.finalize_match(candidate.matched))
        .expect("CoreText candidate has a replayable outline asset");
    let metrics = backend
        .design_metrics(&matched)
        .expect("CoreText exposes selected-face design metrics");
    assert!(metrics.units_per_em > 0);
    assert!(metrics.ascent > 0);
}

#[test]
fn native_design_metrics_scale_at_the_layout_boundary() {
    let metrics = super::PlatformFontDesignMetrics {
        units_per_em: 1_000,
        ascent: 800,
        descent: 200,
        line_gap: 100,
        max_advance: 700,
        space_advance: 500,
        average_advance: 600,
    }
    .at_pixel_size(20.0)
    .expect("valid design metrics");

    assert_eq!(metrics.ascent, 16);
    assert_eq!(metrics.descent, 4);
    assert_eq!(metrics.height, 22);
    assert_eq!(metrics.max_width, 14);
    assert_eq!(metrics.space_width, 10);
    assert_eq!(metrics.average_width, 12);
}

#[test]
fn gdi_cell_height_excludes_external_leading() {
    let metric = super::GdiTextMetric {
        ascent: 20,
        descent: 6,
        external_leading: 11,
        internal_leading: 4,
        ave_char_width: 8,
        max_char_width: 14,
    };
    let cell = metric.cell(13);
    assert_eq!(cell.pixel_size, 13);
    assert_eq!(cell.ascent, 20);
    assert_eq!(cell.descent, 6);
    assert_eq!(cell.height, 26);
    assert_ne!(cell.height, 26 + metric.external_leading);
    assert_eq!(cell.average_width, 8);
    assert_eq!(cell.space_width, 8);
    assert_eq!(cell.max_width, 14);
    assert_eq!(super::gdi_weight_from_gnu_numeric(80), 400);
    assert_eq!(super::gdi_weight_from_gnu_numeric(200), 700);
    assert_eq!(super::gdi_weight_from_gnu_numeric(0), 0);
}

#[test]
fn gdi_pixel_size_clamps_and_negates_consistently() {
    assert_eq!(super::GdiPixelSize::from_pixel_size(13.0).as_u32(), 13);
    assert_eq!(
        super::GdiPixelSize::from_pixel_size(13.0).negated_lf_height(),
        -13
    );
    assert_eq!(super::GdiPixelSize::from_pixel_size(12.6).as_u32(), 13);
    assert_eq!(super::GdiPixelSize::from_pixel_size(0.0).as_u32(), 1);
    assert_eq!(super::GdiPixelSize::from_pixel_size(-5.0).as_u32(), 1);
    assert_eq!(super::GdiPixelSize::from_pixel_size(f32::NAN).as_u32(), 1);
    assert_eq!(
        super::GdiPixelSize::from_pixel_size(f32::INFINITY).as_u32(),
        1
    );
    assert_eq!(
        super::GdiPixelSize::from_pixel_size(1e20).negated_lf_height(),
        -i32::MAX
    );
}

#[test]
fn gdi_selection_classifiers_enforce_one_file_and_localized_aliases() {
    use super::{
        GdiFinalizationDecision, GdiMetricDecision, GdiRefusalReason, HdcFaceProbe, LogfontOrigin,
        classify_gdi_finalization, classify_gdi_metric_read,
    };

    // Exact file match always succeeds, even if GetTextFaceW returned a
    // different localized spelling.
    assert_eq!(
        classify_gdi_finalization(
            LogfontOrigin::DirectWriteInterop,
            HdcFaceProbe::SameFile,
            &["Microsoft YaHei"],
            Some("微软雅黑".to_owned()),
        ),
        GdiFinalizationDecision::KeepExactFile
    );
    assert_eq!(
        classify_gdi_metric_read(
            LogfontOrigin::DirectWriteInterop,
            HdcFaceProbe::SameFile,
            &["Microsoft YaHei"],
            Some("微软雅黑".to_owned()),
        ),
        GdiMetricDecision::AcceptExactFile
    );

    // Different file with matching lfFaceName (e.g. WindowsApps vs
    // C:\Windows\Fonts CascadiaMono.ttf, or dual-path user font): finalization
    // rebinds to GDI's file, while metric read REFUSES different files so
    // metrics-from-B + outlines-from-A cannot be represented.
    assert_eq!(
        classify_gdi_finalization(
            LogfontOrigin::DirectWriteInterop,
            HdcFaceProbe::DifferentFile,
            &["Cascadia Mono"],
            Some("cascadia mono".to_owned()),
        ),
        GdiFinalizationDecision::RebindToGdiFile {
            realized: "cascadia mono".to_owned(),
        }
    );
    assert_eq!(
        classify_gdi_metric_read(
            LogfontOrigin::DirectWriteInterop,
            HdcFaceProbe::DifferentFile,
            &["Cascadia Mono"],
            Some("Cascadia Mono".to_owned()),
        ),
        GdiMetricDecision::RefuseDifferentFile {
            realized: Some("Cascadia Mono".to_owned()),
        }
    );

    // Localized aliases on the different-file path: lfFaceName in zh-CN while
    // GetTextFaceW returns English (and the reverse).
    assert_eq!(
        classify_gdi_finalization(
            LogfontOrigin::DirectWriteInterop,
            HdcFaceProbe::DifferentFile,
            &["微软雅黑", "Microsoft YaHei"],
            Some("Microsoft YaHei".to_owned()),
        ),
        GdiFinalizationDecision::RebindToGdiFile {
            realized: "Microsoft YaHei".to_owned(),
        }
    );
    assert_eq!(
        classify_gdi_finalization(
            LogfontOrigin::DirectWriteInterop,
            HdcFaceProbe::DifferentFile,
            &["Microsoft YaHei", "微软雅黑"],
            Some("微软雅黑".to_owned()),
        ),
        GdiFinalizationDecision::RebindToGdiFile {
            realized: "微软雅黑".to_owned(),
        }
    );

    // Silent GDI substitution (different file and unrelated face name) is refused.
    assert_eq!(
        classify_gdi_finalization(
            LogfontOrigin::DirectWriteInterop,
            HdcFaceProbe::DifferentFile,
            &["Microsoft YaHei", "微软雅黑"],
            Some("Arial".to_owned()),
        ),
        GdiFinalizationDecision::Refuse {
            reason: GdiRefusalReason::DifferentFile,
            realized: Some("Arial".to_owned()),
        }
    );

    // HdcFaceUnavailable falls back to the accepted-face-name proof only when
    // GetTextFaceW matches; unrelated or missing names are refused with the
    // origin-specific reason.
    assert_eq!(
        classify_gdi_finalization(
            LogfontOrigin::DirectWriteInterop,
            HdcFaceProbe::Unavailable,
            &["SimSun", "宋体"],
            Some("宋体".to_owned()),
        ),
        GdiFinalizationDecision::KeepWhenHdcUnavailable {
            realized: "宋体".to_owned(),
        }
    );
    assert_eq!(
        classify_gdi_metric_read(
            LogfontOrigin::DirectWriteInterop,
            HdcFaceProbe::Unavailable,
            &["SimSun", "宋体"],
            Some("宋体".to_owned()),
        ),
        GdiMetricDecision::AcceptWhenHdcUnavailable {
            realized: "宋体".to_owned(),
        }
    );
    assert_eq!(
        classify_gdi_metric_read(
            LogfontOrigin::DirectWriteInterop,
            HdcFaceProbe::Unavailable,
            &["SimSun", "宋体"],
            Some("Arial".to_owned()),
        ),
        GdiMetricDecision::Refuse {
            reason: GdiRefusalReason::HdcFaceUnavailableOnDirectWriteLogfont,
            realized: Some("Arial".to_owned()),
        }
    );
    assert_eq!(
        classify_gdi_metric_read(
            LogfontOrigin::MatchMetadataFallback,
            HdcFaceProbe::Unavailable,
            &["SimSun"],
            None,
        ),
        GdiMetricDecision::Refuse {
            reason: GdiRefusalReason::UnverifiedFallbackLogfont,
            realized: None,
        }
    );
}

#[test]
fn directwrite_text_width_rounds_the_sum_and_other_backends_keep_the_cell_snap() {
    use neomacs_display_protocol::font::ResolvedFontAdvance;
    use neovm_core::face::FontSlant;

    // 540 + 540 at 10 px / 1000 units: each glyph is 5.4. Per-glyph round
    // sums to 10. GNU rounds the unrounded sum 10.8 once, to 11.
    assert_eq!(super::w32_dwrite_text_width(&[540, 540], 10.0, 1000), 11.0);
    // One glyph whose unrounded advance is 13.4 rounds to 13.
    assert_eq!(super::w32_dwrite_text_width(&[1340], 10.0, 1000), 13.0);
    assert_eq!(super::w32_dwrite_text_width(&[], 13.0, 1000), 0.0);

    let cell = ResolvedFontAdvance::monospace_cells(7.0);
    assert_eq!(cell.resolve(13.0), 14.0);
    assert_eq!(
        super::outline_layout_advance(FontBackendKind::DirectWrite, Some(13.0), cell, 13.0),
        13.0
    );
    assert_eq!(
        super::outline_layout_advance(FontBackendKind::Fontconfig, Some(13.0), cell, 13.0),
        14.0
    );
    assert_eq!(
        super::outline_layout_advance(FontBackendKind::CoreText, Some(13.0), cell, 13.0),
        14.0
    );
    // No DirectWrite measurement: the existing policy still applies.
    assert_eq!(
        super::outline_layout_advance(FontBackendKind::DirectWrite, None, cell, 13.0),
        14.0
    );

    assert!(super::gdi_italic_from_slant(FontSlant::Italic));
    assert!(super::gdi_italic_from_slant(FontSlant::Oblique));
    assert!(!super::gdi_italic_from_slant(FontSlant::Normal));
    assert!(!super::gdi_italic_from_slant(FontSlant::ReverseItalic));
    assert_eq!(
        super::gdi_pitch_from_spacing(None),
        super::GdiPitch::Default
    );
    assert_eq!(
        super::gdi_pitch_from_spacing(Some(0)),
        super::GdiPitch::Variable
    );
    assert_eq!(
        super::gdi_pitch_from_spacing(Some(90)),
        super::GdiPitch::Variable
    );
    assert_eq!(
        super::gdi_pitch_from_spacing(Some(100)),
        super::GdiPitch::Fixed
    );
    assert_eq!(
        super::gdi_pitch_from_spacing(Some(110)),
        super::GdiPitch::Fixed
    );
}

#[test]
fn native_fallback_direction_uses_unicode_bidi_class() {
    assert_eq!(
        super::TextDirection::for_char('א'),
        super::TextDirection::RightToLeft
    );
    assert_eq!(
        super::TextDirection::for_char('م'),
        super::TextDirection::RightToLeft
    );
    assert_eq!(
        super::TextDirection::for_char('好'),
        super::TextDirection::LeftToRight
    );
}

#[test]
fn catalog_coverage_requires_the_character_and_every_normalized_range() {
    let query = super::FontCandidateQuery {
        scope: super::FontCandidateScope::All,
        required: super::RequiredFontCoverage::Character('λ'),
        charset_ranges: vec![(0x43, 0x41)],
        any_of_chars: None,
        languages: Vec::new(),
        requested_weight: 400,
        requested_slant: neovm_core::face::FontSlant::Normal,
        requested_width: neovm_core::face::FontWidth::Normal,
        direction: super::TextDirection::LeftToRight,
    };

    assert!(
        query.coverage_is_satisfied_by(|codepoint| { matches!(codepoint, 0x41..=0x43 | 0x3bb) })
    );
    assert!(
        !query.coverage_is_satisfied_by(|codepoint| { matches!(codepoint, 0x41 | 0x43 | 0x3bb) })
    );
    assert!(!query.coverage_is_satisfied_by(|codepoint| { matches!(codepoint, 0x41..=0x43) }));
}

#[test]
fn native_fallback_text_is_non_empty_and_requires_the_whole_cluster() {
    assert!(super::RequiredFontCoverage::for_text("").is_none());
    let required = super::RequiredFontCoverage::for_text("👩‍💻").unwrap();
    let query = super::FontCandidateQuery {
        scope: super::FontCandidateScope::All,
        required,
        charset_ranges: Vec::new(),
        any_of_chars: None,
        languages: Vec::new(),
        requested_weight: 400,
        requested_slant: neovm_core::face::FontSlant::Normal,
        requested_width: neovm_core::face::FontWidth::Normal,
        direction: super::TextDirection::LeftToRight,
    };

    assert!(
        query.coverage_is_satisfied_by(|codepoint| {
            matches!(codepoint, 0x1f469 | 0x200d | 0x1f4bb)
        })
    );
    assert!(
        !query.coverage_is_satisfied_by(|codepoint| { matches!(codepoint, 0x1f469 | 0x1f4bb) })
    );
}

#[test]
fn catalog_language_hints_are_alternatives() {
    let query = super::FontCandidateQuery {
        scope: super::FontCandidateScope::All,
        required: super::RequiredFontCoverage::Any,
        charset_ranges: Vec::new(),
        any_of_chars: None,
        languages: vec!["ja".into(), "zh-hans".into()],
        requested_weight: 400,
        requested_slant: neovm_core::face::FontSlant::Normal,
        requested_width: neovm_core::face::FontWidth::Normal,
        direction: super::TextDirection::LeftToRight,
    };

    assert!(query.languages_are_satisfied_by(|language| language == "zh-hans"));
    assert!(!query.languages_are_satisfied_by(|language| language == "ko"));
}

#[test]
fn coretext_coverage_bitmap_decodes_bmp_and_astral_planes() {
    let set_bit = |plane_bytes: &mut [u8], offset: u32| {
        let byte_idx = (offset >> 3) as usize;
        plane_bytes[byte_idx] |= 1u8 << (offset & 7);
    };

    // Empty bitmap reports no coverage.
    let empty = super::CoreTextCoverageBitmap::from_cf_bitmap(&[]);
    assert!(!empty.has_char('A'));
    assert!(!empty.has_char('中'));
    assert!(!empty.has_char('😀'));

    // Truncated Plane-0-only bitmap (trailing zero bytes omitted).
    let mut short_bmp = vec![0u8; 64];
    set_bit(&mut short_bmp, u32::from('A'));
    set_bit(&mut short_bmp, u32::from('é'));
    let short_map = super::CoreTextCoverageBitmap::from_cf_bitmap(&short_bmp);
    assert!(short_map.has_char('A'));
    assert!(short_map.has_char('é'));
    assert!(!short_map.has_char('B'));
    assert!(!short_map.has_char('中'));

    // Full Plane 0 + Plane 1 (emoji) + Plane 2 (CJK Ext B) + Plane 16 (PUA).
    let mut plane0 = vec![0u8; 8192];
    let mut plane1 = vec![0u8; 8192];
    let mut plane2 = vec![0u8; 8192];
    let mut plane16 = vec![0u8; 8192];
    for ch in ['A', 'é', '中', '한', '\u{E000}', '\u{FFFD}'] {
        set_bit(&mut plane0, u32::from(ch));
    }
    set_bit(&mut plane1, 0x1F600 & 0xFFFF); // 😀
    set_bit(&mut plane2, 0x20000 & 0xFFFF); // 𠀀
    set_bit(&mut plane16, 0x10FFFD & 0xFFFF);

    let mut raw = Vec::new();
    raw.extend_from_slice(&plane0);
    raw.push(1);
    raw.extend_from_slice(&plane1);
    raw.push(2);
    raw.extend_from_slice(&plane2);
    raw.push(16);
    raw.extend_from_slice(&plane16);

    let map = super::CoreTextCoverageBitmap::from_cf_bitmap(&raw);
    for expected_present in [
        'A',
        'é',
        '中',
        '한',
        '\u{E000}',
        '\u{FFFD}',
        '\u{1F600}',
        '\u{20000}',
        '\u{10FFFD}',
    ] {
        assert!(
            map.has_char(expected_present),
            "expected {expected_present:?} (U+{:04X}) to be covered",
            u32::from(expected_present)
        );
    }
    for expected_absent in [
        'Z',
        'ü',
        '文',
        '글',
        '\u{E001}',
        '\u{0378}',
        '\u{1F601}',
        '\u{20001}',
        '\u{30000}',
    ] {
        assert!(
            !map.has_char(expected_absent),
            "expected {expected_absent:?} (U+{:04X}) to be absent",
            u32::from(expected_absent)
        );
    }
}

#[test]
fn font_coverage_pages_insert_range_covers_bmp_and_astral_bounds() {
    let mut pages = super::FontCoveragePages::default();
    // Single-word range inside page 0.
    pages.insert_range(0x0041, 0x005A);
    // Cross-word and cross-page BMP range (CJK block slice).
    pages.insert_range(0x4DF0, 0x5015);
    // Astral plane range (SIP CJK Extension B slice) + clamped upper bound.
    pages.insert_range(0x20000, 0x2003F);
    pages.insert_range(0x10_FFFC, 0x11_0010);

    assert!(pages.has_char('A'));
    assert!(pages.has_char('Z'));
    assert!(!pages.has_char('@'));
    assert!(!pages.has_char('['));

    assert!(pages.has_char('\u{4DF0}'));
    assert!(pages.has_char('\u{4E00}'));
    assert!(pages.has_char('\u{4FFF}'));
    assert!(pages.has_char('\u{5000}'));
    assert!(pages.has_char('\u{5015}'));
    assert!(!pages.has_char('\u{4DEF}'));
    assert!(!pages.has_char('\u{5016}'));

    assert!(pages.has_char('\u{20000}'));
    assert!(pages.has_char('\u{2003F}'));
    assert!(!pages.has_char('\u{20040}'));
    assert!(pages.has_char('\u{10FFFD}'));
    assert!(!pages.has_char('\u{10FFFB}'));
}

#[cfg(target_os = "linux")]
#[test]
fn opened_font_has_char_matches_list_candidates_for_identity_across_ci_fonts() {
    use super::FontBackend as _;

    let catalog = crate::font::metrics::test_catalog::standard_catalog().to_native_fontconfig();
    catalog.native_fontconfig().clear_caches();
    let authority = crate::font::metrics::test_catalog::NativeCatalogAuthority::new(catalog);
    let mut backend = super::FontconfigBackend::for_test_catalog(authority);

    let all_candidates = backend.list_candidates(&super::FontCandidateQuery {
        scope: super::FontCandidateScope::All,
        required: super::RequiredFontCoverage::Any,
        charset_ranges: Vec::new(),
        any_of_chars: None,
        languages: Vec::new(),
        requested_weight: 400,
        requested_slant: neovm_core::face::FontSlant::Normal,
        requested_width: neovm_core::face::FontWidth::Normal,
        direction: super::TextDirection::LeftToRight,
    });
    assert!(
        !all_candidates.is_empty(),
        "CI font fixture must expose fonts"
    );

    let mut matches: Vec<super::PlatformFontMatch> = Vec::new();
    let mut seen_identities = rustc_hash::FxHashSet::default();
    let mut unique_file_selectors = rustc_hash::FxHashSet::default();
    for candidate in all_candidates {
        if let Some(matched) = backend.finalize_match(candidate.matched)
            && seen_identities.insert(matched.identity.clone())
        {
            if let Some((file, selector)) = matched
                .identity
                .file_path
                .clone()
                .zip(matched.identity.freetype_selector())
            {
                unique_file_selectors.insert((file, selector));
            }
            matches.push(matched);
        }
    }
    assert!(!matches.is_empty(), "fixture must finalize font matches");

    // Representative sample across ASCII, Latin-1, Greek/Cyrillic, Hanzi,
    // Hangul, emoji, astral, PUA, and unassigned codepoints.
    let sample_chars = [
        'A',
        ' ',
        'é',
        'ß',
        'λ',
        'Ж',
        '●',
        '─',
        '中',
        '文',
        '한',
        '글',
        '😀',
        '\u{20000}',
        '\u{E000}',
        '\u{F000}',
        '\u{0378}',   // unassigned
        '\u{10FFFE}', // noncharacter/unassigned
    ];

    // 1. Cold `opened_font_has_char` runs exactly 1 targeted `FC_FILE+FC_INDEX`
    //    `FcFontList` query per unique `(file, selector)`, never one per
    //    `(font, char)`.
    crate::font::fontconfig::reset_list_queries_for_test();
    let mut fast_results = Vec::new();
    for matched in &matches {
        for &ch in &sample_chars {
            fast_results.push((
                matched.identity.clone(),
                ch,
                backend.opened_font_has_char(matched, ch),
            ));
        }
    }
    assert_eq!(
        crate::font::fontconfig::list_query_count(),
        unique_file_selectors.len(),
        "cold opened_font_has_char must execute 1 targeted FcFontList per unique (file, selector)"
    );

    // 2. Warm `opened_font_has_char` pass executes ZERO `FcFontList` calls
    //    (counter includes `fc_charset_for_file_index` and `fc_catalog_coverage_union`).
    crate::font::fontconfig::reset_list_queries_for_test();
    for matched in &matches {
        for &ch in &sample_chars {
            let _ = backend.opened_font_has_char(matched, ch);
        }
    }
    assert_eq!(
        crate::font::fontconfig::list_query_count(),
        0,
        "cached opened_font_has_char must execute 0 FcFontList calls"
    );

    // 3. Compare against a faithful copy of the REAL OLD `list_candidates_for_identity`
    //    logic (WITHOUT `finalize_match`). For non-VF fonts, `opened_font_has_char`
    //    matches char-by-char. For variable-font named instances (which carry
    //    `variation_coords` after `finalize_match`), the old unfinalized comparison
    //    always returned `false`; `opened_font_has_char` now returns `true` for
    //    covered chars (matching GNU `fontset_find_font` + `font_has_char`).
    let mut verified_non_vf = 0usize;
    let mut verified_vf_fix = 0usize;
    for (matched, chunk) in matches.iter().zip(fast_results.chunks(sample_chars.len())) {
        let is_vf_named_instance = !matched.identity.variation_coords.is_empty();
        for &(_, ch, fast) in chunk {
            let query = super::FontCandidateQuery {
                scope: super::FontCandidateScope::All,
                required: super::RequiredFontCoverage::Character(ch),
                charset_ranges: Vec::new(),
                any_of_chars: None,
                languages: Vec::new(),
                requested_weight: matched.weight().unwrap_or(400),
                requested_slant: matched.slant(),
                requested_width: neovm_core::face::FontWidth::Normal,
                direction: super::TextDirection::for_char(ch),
            };
            // Real old `opened_font_covers`: `list_candidates_for_identity`
            // without finalizing candidates.
            let old_unfinalized_path = backend
                .list_candidates_for_identity(&query, &matched.identity)
                .iter()
                .any(|candidate| candidate.matched.identity == matched.identity);
            if !is_vf_named_instance {
                assert_eq!(
                    fast,
                    old_unfinalized_path,
                    "opened_font_has_char disagreed with old list_candidates_for_identity for {} on U+{:04X} ({ch:?})",
                    matched.identity.stable_key,
                    u32::from(ch)
                );
                verified_non_vf += 1;
            } else {
                assert!(
                    !old_unfinalized_path,
                    "expected old unfinalized path to miss finalized VF named instance {}",
                    matched.identity.stable_key
                );
                if fast {
                    verified_vf_fix += 1;
                }
            }
        }
    }
    assert!(verified_non_vf > 0, "expected non-VF fonts in CI catalog");
    assert!(
        verified_vf_fix > 0,
        "expected at least one variable-font named instance in CI catalog to verify VF reuse fix"
    );

    // 4. `advance_catalog_generation` invalidates `opened_charsets`: re-running
    //    re-snapshots each unique `(file, selector)` once, then 0 on repeat.
    backend.advance_catalog_generation();
    crate::font::fontconfig::reset_list_queries_for_test();
    for matched in &matches {
        for &ch in &sample_chars {
            let _ = backend.opened_font_has_char(matched, ch);
        }
    }
    assert_eq!(
        crate::font::fontconfig::list_query_count(),
        unique_file_selectors.len(),
        "advance_catalog_generation must clear opened_charsets so faces are re-snapshotted once"
    );
    crate::font::fontconfig::reset_list_queries_for_test();
    for matched in &matches {
        for &ch in &sample_chars {
            let _ = backend.opened_font_has_char(matched, ch);
        }
    }
    assert_eq!(
        crate::font::fontconfig::list_query_count(),
        0,
        "re-populated opened_charsets must execute 0 FcFontList calls"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn family_single_char_fast_path_preserves_candidate_order_and_uses_zero_extra_scans() {
    use super::FontBackend as _;

    let catalog = crate::font::metrics::test_catalog::standard_catalog().to_native_fontconfig();
    catalog.native_fontconfig().clear_caches();
    let authority = crate::font::metrics::test_catalog::NativeCatalogAuthority::new(catalog);
    let backend = super::FontconfigBackend::for_test_catalog(authority.clone());
    let families = backend.list_families();
    assert!(!families.is_empty(), "CI fixture must list families");

    let sample_chars = ['A', 'é', 'λ', '─', '中'];
    for family in families.iter().take(6) {
        let first_query = super::FontCandidateQuery {
            scope: super::FontCandidateScope::Family(family.clone()),
            required: super::RequiredFontCoverage::Character(sample_chars[0]),
            charset_ranges: Vec::new(),
            any_of_chars: None,
            languages: Vec::new(),
            requested_weight: 400,
            requested_slant: neovm_core::face::FontSlant::Normal,
            requested_width: neovm_core::face::FontWidth::Normal,
            direction: super::TextDirection::LeftToRight,
        };
        let _ = backend.list_candidates(&first_query);

        crate::font::fontconfig::reset_list_queries_for_test();
        let mut fast_per_char = Vec::new();
        for &ch in &sample_chars[1..] {
            let query = super::FontCandidateQuery {
                scope: super::FontCandidateScope::Family(family.clone()),
                required: super::RequiredFontCoverage::Character(ch),
                charset_ranges: Vec::new(),
                any_of_chars: None,
                languages: Vec::new(),
                requested_weight: 400,
                requested_slant: neovm_core::face::FontSlant::Normal,
                requested_width: neovm_core::face::FontWidth::Normal,
                direction: super::TextDirection::for_char(ch),
            };
            fast_per_char.push((ch, backend.list_candidates(&query)));
        }
        assert_eq!(
            crate::font::fontconfig::list_query_count(),
            0,
            "warm family single-char queries for {} must execute 0 FcFontList scans",
            family.as_str()
        );

        for (ch, fast_list) in fast_per_char {
            let owner =
                crate::font::fontconfig::test_config::QueryOwner::Fixture(authority.config());
            let direct_list = crate::font::fontconfig::fc_list_candidates(
                owner,
                Some(family.as_str()),
                &[],
                Some(u32::from(ch)),
                &[],
            );
            let fast_keys: Vec<(Option<&str>, u32)> = fast_list
                .iter()
                .map(|c| {
                    (
                        c.matched.identity.file_path.as_deref(),
                        c.matched.identity.freetype_selector().unwrap_or(0),
                    )
                })
                .collect();
            let direct_keys: Vec<(Option<&str>, u32)> = direct_list
                .iter()
                .map(|c| (c.matched.file.as_deref(), c.matched.face_index))
                .collect();
            assert_eq!(
                fast_keys,
                direct_keys,
                "Family+Character fast path changed candidate set or order for {} on U+{:04X}",
                family.as_str(),
                u32::from(ch)
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn catalog_coverage_short_circuit_avoids_repeated_scans_for_uncovered_chars() {
    use super::FontBackend as _;

    let catalog = crate::font::metrics::test_catalog::standard_catalog().to_native_fontconfig();
    catalog.native_fontconfig().clear_caches();
    let authority = crate::font::metrics::test_catalog::NativeCatalogAuthority::new(catalog);
    let mut backend = super::FontconfigBackend::for_test_catalog(authority);

    let query_for = |ch: char| super::FontCandidateQuery {
        scope: super::FontCandidateScope::All,
        required: super::RequiredFontCoverage::Character(ch),
        charset_ranges: Vec::new(),
        any_of_chars: None,
        languages: Vec::new(),
        requested_weight: 400,
        requested_slant: neovm_core::face::FontSlant::Normal,
        requested_width: neovm_core::face::FontWidth::Normal,
        direction: super::TextDirection::LeftToRight,
    };

    // First uncovered CJK Extension H char in the bundled catalog returns empty
    // and lazily populates `catalog_coverage`.
    assert!(
        backend.list_candidates(&query_for('\u{31350}')).is_empty(),
        "bundled standard fixture should not cover CJK Extension H U+31350"
    );

    // Subsequent uncovered chars must short-circuit with ZERO `FcFontList` calls.
    crate::font::fontconfig::reset_list_queries_for_test();
    for cp in 0x31351u32..=0x31364 {
        let ch = char::from_u32(cp).unwrap();
        assert!(backend.list_candidates(&query_for(ch)).is_empty());
    }
    assert_eq!(
        crate::font::fontconfig::list_query_count(),
        0,
        "uncovered chars must hit catalog_coverage with 0 FcFontList scans"
    );

    // `advance_catalog_generation` clears `catalog_coverage`, so the next miss
    // runs `FcFontList` again to rebuild the snapshot.
    backend.advance_catalog_generation();
    crate::font::fontconfig::reset_list_queries_for_test();
    assert!(backend.list_candidates(&query_for('\u{31370}')).is_empty());
    assert!(
        crate::font::fontconfig::list_query_count() >= 1,
        "advance_catalog_generation must invalidate catalog_coverage"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn coretext_opened_font_has_char_matches_list_candidates_for_identity() {
    use super::FontBackend as _;

    let mut backend = super::CoreTextBackend::default();
    let family = super::FontFamilyName::new(backend.resolve_family("monospace"))
        .expect("resolved macOS monospace family");
    let candidates = backend.list_candidates(&super::FontCandidateQuery {
        scope: super::FontCandidateScope::Family(family),
        required: super::RequiredFontCoverage::Character('A'),
        charset_ranges: Vec::new(),
        any_of_chars: None,
        languages: Vec::new(),
        requested_weight: 400,
        requested_slant: neovm_core::face::FontSlant::Normal,
        requested_width: neovm_core::face::FontWidth::Normal,
        direction: super::TextDirection::LeftToRight,
    });
    let matched = candidates
        .into_iter()
        .find_map(|candidate| backend.finalize_match(candidate.matched))
        .expect("finalized macOS monospace candidate");

    for ch in ['A', ' ', 'é', '中', '\u{0378}'] {
        let fast = backend.opened_font_has_char(&matched, ch);
        let old_path = backend
            .list_candidates_for_identity(
                &super::FontCandidateQuery {
                    scope: super::FontCandidateScope::All,
                    required: super::RequiredFontCoverage::Character(ch),
                    charset_ranges: Vec::new(),
                    any_of_chars: None,
                    languages: Vec::new(),
                    requested_weight: matched.weight().unwrap_or(400),
                    requested_slant: matched.slant(),
                    requested_width: neovm_core::face::FontWidth::Normal,
                    direction: super::TextDirection::for_char(ch),
                },
                &matched.identity,
            )
            .iter()
            .any(|candidate| candidate.matched.identity == matched.identity);
        assert_eq!(
            fast,
            old_path,
            "CoreText opened_font_has_char disagreed on U+{:04X} for {}",
            u32::from(ch),
            matched.identity.stable_key
        );
    }

    backend.advance_catalog_generation();
    assert!(backend.opened_font_has_char(&matched, 'A'));
}

#[cfg(target_os = "macos")]
#[test]
fn coretext_variable_family_single_char_and_opened_has_char_match_unfiltered() {
    use super::FontBackend as _;

    let mut backend = super::CoreTextBackend::default();

    // Find a real macOS system variable-font family (not Menlo): prefer
    // well-known Apple VF families first, then scan available families.
    let probe_families: Vec<super::FontFamilyName> = ["Skia", "SF Pro", "New York", "SF Compact"]
        .into_iter()
        .filter_map(super::FontFamilyName::new)
        .chain(backend.list_families())
        .collect();

    let mut chosen_family = None;
    let mut chosen_vf_candidates = Vec::new();
    for family in probe_families {
        let base_query = super::FontCandidateQuery {
            scope: super::FontCandidateScope::Family(family.clone()),
            required: super::RequiredFontCoverage::Any,
            charset_ranges: Vec::new(),
            any_of_chars: None,
            languages: Vec::new(),
            requested_weight: 400,
            requested_slant: neovm_core::face::FontSlant::Normal,
            requested_width: neovm_core::face::FontWidth::Normal,
            direction: super::TextDirection::LeftToRight,
        };
        let all = backend.candidates_for_query_uncached(&base_query);
        let vf_instances: Vec<_> = all
            .into_iter()
            .filter(|candidate| !candidate.matched.identity.variation_coords.is_empty())
            .collect();
        if !vf_instances.is_empty() {
            chosen_family = Some(family);
            chosen_vf_candidates = vf_instances;
            break;
        }
    }

    let family = chosen_family.expect("expected at least one macOS system variable-font family");
    assert!(
        !chosen_vf_candidates.is_empty(),
        "expected named VF instances for {}",
        family.as_str()
    );

    // 1. `Family + Character` fast path must retain the exact same candidate
    //    identities (including every VF named instance) and order as the
    //    unfiltered `CoverageFilter` path.
    for ch in ['A', 'é', '中', '\u{0378}'] {
        let query = super::FontCandidateQuery {
            scope: super::FontCandidateScope::Family(family.clone()),
            required: super::RequiredFontCoverage::Character(ch),
            charset_ranges: Vec::new(),
            any_of_chars: None,
            languages: Vec::new(),
            requested_weight: 400,
            requested_slant: neovm_core::face::FontSlant::Normal,
            requested_width: neovm_core::face::FontWidth::Normal,
            direction: super::TextDirection::for_char(ch),
        };
        let fast_ids: Vec<_> = backend
            .list_candidates(&query)
            .into_iter()
            .map(|c| c.matched.identity)
            .collect();
        let unfiltered_ids: Vec<_> = backend
            .candidates_for_query_uncached(&query)
            .into_iter()
            .map(|c| c.matched.identity)
            .collect();
        assert_eq!(
            fast_ids,
            unfiltered_ids,
            "CoreText Family+Character fast path diverged from unfiltered CoreText on VF family {} for U+{:04X}",
            family.as_str(),
            u32::from(ch)
        );
    }

    // 2. Clear caches so `opened_font_has_char` must open directly via
    //    `font_coverage_bitmap` (without prior `list_family_base_candidates`
    //    seeding) and verify parity with `list_candidates_for_identity` on a
    //    finalized VF named instance.
    backend.advance_catalog_generation();
    let finalized_vf = chosen_vf_candidates
        .into_iter()
        .find_map(|candidate| backend.finalize_match(candidate.matched))
        .expect("finalized macOS VF named instance");
    for ch in ['A', ' ', 'é', '中', '\u{0378}'] {
        let fast = backend.opened_font_has_char(&finalized_vf, ch);
        let old_path = backend
            .list_candidates_for_identity(
                &super::FontCandidateQuery {
                    scope: super::FontCandidateScope::Family(family.clone()),
                    required: super::RequiredFontCoverage::Character(ch),
                    charset_ranges: Vec::new(),
                    any_of_chars: None,
                    languages: Vec::new(),
                    requested_weight: finalized_vf.weight().unwrap_or(400),
                    requested_slant: finalized_vf.slant(),
                    requested_width: neovm_core::face::FontWidth::Normal,
                    direction: super::TextDirection::for_char(ch),
                },
                &finalized_vf.identity,
            )
            .iter()
            .any(|candidate| candidate.matched.identity == finalized_vf.identity);
        assert_eq!(
            fast,
            old_path,
            "CoreText opened_font_has_char disagreed on VF named instance {} for U+{:04X}",
            finalized_vf.identity.stable_key,
            u32::from(ch)
        );
    }
}

#[cfg(windows)]
#[test]
fn directwrite_opened_font_has_char_matches_list_candidates_for_identity() {
    use super::FontBackend as _;

    let mut backend = super::DirectWriteBackend::default();
    let family = super::FontFamilyName::new(backend.resolve_family("monospace"))
        .expect("resolved Windows monospace family");
    let candidates = backend.list_candidates(&super::FontCandidateQuery {
        scope: super::FontCandidateScope::Family(family),
        required: super::RequiredFontCoverage::Character('A'),
        charset_ranges: Vec::new(),
        any_of_chars: None,
        languages: Vec::new(),
        requested_weight: 400,
        requested_slant: neovm_core::face::FontSlant::Normal,
        requested_width: neovm_core::face::FontWidth::Normal,
        direction: super::TextDirection::LeftToRight,
    });
    let matched = candidates
        .into_iter()
        .find_map(|candidate| backend.finalize_match(candidate.matched))
        .expect("finalized Windows monospace candidate");

    for ch in ['A', ' ', 'é', '中', '\u{0378}'] {
        let fast = backend.opened_font_has_char(&matched, ch);
        let old_path = backend
            .list_candidates_for_identity(
                &super::FontCandidateQuery {
                    scope: super::FontCandidateScope::All,
                    required: super::RequiredFontCoverage::Character(ch),
                    charset_ranges: Vec::new(),
                    any_of_chars: None,
                    languages: Vec::new(),
                    requested_weight: matched.weight().unwrap_or(400),
                    requested_slant: matched.slant(),
                    requested_width: neovm_core::face::FontWidth::Normal,
                    direction: super::TextDirection::for_char(ch),
                },
                &matched.identity,
            )
            .iter()
            .any(|candidate| candidate.matched.identity == matched.identity);
        assert_eq!(
            fast,
            old_path,
            "DirectWrite opened_font_has_char disagreed on U+{:04X} for {}",
            u32::from(ch),
            matched.identity.stable_key
        );
    }

    backend.advance_catalog_generation();
    assert!(backend.opened_font_has_char(&matched, 'A'));
}

#[test]
fn generic_retry_opens_the_first_usable_size_inside_gnu_window() {
    use super::{DriverChosenOpen, NonPositivePixelSize};
    use neovm_core::emacs_core::display_host::DriverPixelSize;
    use std::num::NonZeroU32;
    let size = |pixels| NonPositivePixelSize::new(pixels).expect("non-positive size");
    // GNU `font_open_entity` tries the request through the request plus 16,
    // so 1px stays reachable down to -15 and not below.
    for requested in [0, -1, -15] {
        let opened = DriverChosenOpen::retry_to_first_usable(size(requested));
        assert_eq!(opened, DriverChosenOpen::FirstUsable(NonZeroU32::MIN));
        assert_eq!(opened.render_px(), Some(NonZeroU32::MIN));
        assert_eq!(
            opened.reported(),
            Some(DriverPixelSize::Opened(NonZeroU32::MIN))
        );
    }
    let unopenable = DriverChosenOpen::retry_to_first_usable(size(-16));
    assert_eq!(unopenable, DriverChosenOpen::Unopenable);
    assert_eq!(unopenable.render_px(), None);
    assert_eq!(unopenable.reported(), None);
}

#[test]
fn a_driver_that_reports_the_request_renders_its_own_size() {
    use super::{DriverChosenOpen, NonPositivePixelSize};
    use neovm_core::emacs_core::display_host::DriverPixelSize;
    use std::num::NonZeroU32;
    let requested = NonPositivePixelSize::ZERO;
    let render = NonZeroU32::new(16).unwrap();
    let opened = DriverChosenOpen::ReportsRequest { render, requested };
    assert_eq!(opened.render_px(), Some(render));
    assert_eq!(
        opened.reported(),
        Some(DriverPixelSize::AsRequested(requested))
    );
    assert_eq!(DriverPixelSize::AsRequested(requested).lisp_value(), 0);
    assert_eq!(DriverPixelSize::AsRequested(requested).xlfd_pixels(), None);
}

#[test]
fn non_positive_pixel_size_admits_only_sizes_up_to_zero() {
    use super::NonPositivePixelSize;
    assert_eq!(NonPositivePixelSize::new(1), None);
    assert_eq!(
        NonPositivePixelSize::new(0),
        Some(NonPositivePixelSize::ZERO)
    );
    assert_eq!(
        NonPositivePixelSize::new(-5).map(NonPositivePixelSize::get),
        Some(-5)
    );
    // GNU narrows the operand to C `int`.
    assert_eq!(
        NonPositivePixelSize::new(i64::MIN).map(NonPositivePixelSize::get),
        Some(i32::MIN)
    );
}

/// GNU `macfont_open` hands a size of zero or less to CoreText, which opens
/// its default size; the attested macos-ns oracle shows Menlo at 12 for 0,
/// -1, -5, -15 and -16 (GH #981).
#[cfg(target_os = "macos")]
#[test]
fn coretext_opens_its_own_default_for_sizes_up_to_zero() {
    use super::{
        DriverChosenOpen, FontCandidateQuery, FontCandidateScope, FontFamilyName,
        NonPositivePixelSize, RequiredFontCoverage, TextDirection,
    };
    let backend = super::default_font_backend();
    let query = FontCandidateQuery {
        scope: FontCandidateScope::Family(FontFamilyName::new("Menlo").unwrap()),
        required: RequiredFontCoverage::Any,
        charset_ranges: Vec::new(),
        any_of_chars: None,
        languages: Vec::new(),
        requested_weight: 400,
        requested_slant: neovm_core::face::FontSlant::Normal,
        requested_width: neovm_core::face::FontWidth::Normal,
        direction: TextDirection::LeftToRight,
    };
    let candidate = backend
        .list_candidates(&query)
        .into_iter()
        .next()
        .expect("every macOS install ships Menlo");
    let matched = backend
        .finalize_match(candidate.matched)
        .expect("finalize Menlo");
    for requested in [0, -1, -16] {
        let opened =
            backend.open_driver_chosen(&matched, NonPositivePixelSize::new(requested).unwrap());
        assert_eq!(
            opened,
            DriverChosenOpen::NativeSize(std::num::NonZeroU32::new(12).unwrap()),
            "CoreText at requested size {requested}"
        );
    }
}

#[test]
fn gdi_height_follows_w32font_sign_of_the_requested_size() {
    use super::{GdiLfHeight, GdiPixelSize, GdiTextMetric, NonPositivePixelSize};
    // `logfont.lfHeight = -size` (`src/w32font.c:1075`).
    assert_eq!(
        GdiLfHeight::CharacterEm(GdiPixelSize::from_pixel_size(16.0)).lf_height(),
        -16
    );
    assert_eq!(
        GdiLfHeight::for_driver_chosen(NonPositivePixelSize::ZERO),
        GdiLfHeight::MapperDefault
    );
    assert_eq!(GdiLfHeight::MapperDefault.lf_height(), 0);
    let cell = GdiLfHeight::for_driver_chosen(NonPositivePixelSize::new(-19).unwrap());
    assert_eq!(cell.lf_height(), 19);
    let widest = GdiLfHeight::for_driver_chosen(NonPositivePixelSize::new(i64::MIN).unwrap());
    assert_eq!(widest.lf_height(), i32::MAX);
    // Consolas at 16px: tmHeight 19 = ascent 15 + descent 4, internal 3.
    let metric = GdiTextMetric {
        ascent: 15,
        descent: 4,
        external_leading: 0,
        internal_leading: 3,
        ave_char_width: 9,
        max_char_width: 9,
    };
    assert_eq!(metric.character_em(), std::num::NonZeroU32::new(16));
}

#[test]
fn a_measured_strike_replaces_an_opened_report_but_not_a_repeated_request() {
    use super::{DriverChosenOpen, NonPositivePixelSize, QueryOpening};
    use neovm_core::emacs_core::display_host::DriverPixelSize;
    use std::num::NonZeroU32;
    // GNU font_open_entity can grow a 1px request to the first usable
    // strike, and ftcrfont reports that strike (`src/ftcrfont.c:207`).
    let grown = QueryOpening::exact(NonZeroU32::MIN).reported_for_strike(3);
    assert_eq!(grown, DriverPixelSize::Opened(NonZeroU32::new(3).unwrap()));
    // w32font repeats the request whatever GDI rendered.
    let requested = NonPositivePixelSize::ZERO;
    let repeated = QueryOpening::driver_chosen(DriverChosenOpen::ReportsRequest {
        render: NonZeroU32::new(16).unwrap(),
        requested,
    })
    .expect("opens")
    .reported_for_strike(16);
    assert_eq!(repeated, DriverPixelSize::AsRequested(requested));
}
