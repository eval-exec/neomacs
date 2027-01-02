use super::*;

/// GNU ftcrfont_draw and font-get-glyphs use the same opened-font extents.
/// A device raster scale must not change the advance used to position glyphs.
#[cfg(target_os = "linux")]
#[test]
fn opened_font_metrics_and_layout_advances_agree_at_two_x_scale() {
    let file = neomacs_test_fonts::dejavu_2_37().mono_regular();
    let catalog = test_catalog::TestFontCatalog::from_files(&[file])
        .expect("pinned DejaVu Sans Mono")
        .to_native_fontconfig();
    let mut service = catalog.metrics_service();
    let selection = RealizedFaceFontSelection::new("DejaVu Sans Mono", 400, false, 16.0);
    let characters = ['x', ' ', '|', 'α'];
    for scale in [1.0, 2.0] {
        service
            .set_device_scale(neomacs_display_protocol::geometry::DeviceScale::new(scale).unwrap());
        let font = service
            .materialized_font_for_realized_face_char('x', selection)
            .expect("exact selected Mono face");
        assert_eq!(font.font.identity.file_path.as_deref(), file.to_str());
        assert_eq!(font.font.pixel_size, 16.0);
        let metrics = service
            .font_glyph_metrics_in_identity(
                &font.font.identity,
                font.font.pixel_size,
                &characters.map(u32::from),
            )
            .expect("opened-font metrics");
        assert_eq!(
            metrics[0].unwrap().extents.advance_px,
            10.0,
            "attested Mono16 x advance, independent of raster scale"
        );
        for (ch, glyph) in characters.into_iter().zip(metrics) {
            let advance = glyph
                .expect("Mono covers the control characters")
                .extents
                .advance_px;
            assert_eq!(
                service.char_width_for_realized_face(ch, selection),
                advance,
                "layout and the opened-font API must share advances: {ch:?}, scale {scale}"
            );
            assert_eq!(
                service.simple_copy_glyph_for_char(&font, ch).unwrap().1,
                advance,
                "emitted glyph positions must use the same advance: {ch:?}, scale {scale}"
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn opened_proportional_font_metrics_and_layout_share_advances_at_two_x_scale() {
    let file = neomacs_test_fonts::noto_sans_variable();
    let catalog = test_catalog::TestFontCatalog::from_files(&[file])
        .expect("pinned proportional Noto Sans")
        .to_native_fontconfig();
    let mut service = catalog.metrics_service();
    let selection = RealizedFaceFontSelection::new("Noto Sans", 400, false, 14.0);
    let characters = ['x', 'M', 'α', ' '];
    for scale in [1.0, 2.0] {
        service
            .set_device_scale(neomacs_display_protocol::geometry::DeviceScale::new(scale).unwrap());
        let font = service
            .materialized_font_for_realized_face_char('x', selection)
            .expect("exact selected proportional face");
        assert_eq!(font.font.identity.file_path.as_deref(), file.to_str());
        assert_eq!(font.font.pixel_size, 14.0);
        assert!(matches!(
            font.font.glyph_advance,
            ResolvedFontAdvance::IntegerPerGlyph
        ));
        let metrics = service
            .font_glyph_metrics_in_identity(
                &font.font.identity,
                font.font.pixel_size,
                &characters.map(u32::from),
            )
            .expect("opened proportional metrics");
        for (ch, glyph) in characters.into_iter().zip(metrics) {
            let advance = glyph
                .expect("Noto Sans covers the control characters")
                .extents
                .advance_px;
            assert_eq!(
                service.char_width_for_realized_face(ch, selection),
                advance,
                "proportional layout uses the opened font's advance: {ch:?}, scale {scale}"
            );
            assert_eq!(
                service.simple_copy_glyph_for_char(&font, ch).unwrap().1,
                advance,
                "proportional glyph positions use the same advance: {ch:?}, scale {scale}"
            );
        }
    }
}

#[test]
fn ordinary_unicode_and_ascii_use_the_same_selected_device_grid() {
    let file = neomacs_test_fonts::jetbrains_mono_nerd_regular_3_4_0();
    let catalog = test_catalog::TestFontCatalog::from_files(&[file]).expect("pinned Nerd face");
    let mut service = catalog.metrics_service();
    for scale in [1.0, 1.75] {
        service
            .set_device_scale(neomacs_display_protocol::geometry::DeviceScale::new(scale).unwrap());
        for size in [14.0, 10.5] {
            for ch in ['\u{25b6}', '\u{f48a}'] {
                let selection =
                    RealizedFaceFontSelection::new("JetBrainsMono Nerd Font", 400, false, size);
                let materialized = service
                    .materialized_font_for_realized_face_char(ch, selection)
                    .expect("exact covering font");
                assert_eq!(
                    materialized.font.identity.file_path.as_deref(),
                    file.to_str(),
                    "device metrics must belong to the selected file"
                );
                let width = service.char_width_for_realized_face(ch, selection);
                let space = service.char_width_for_realized_face(' ', selection);
                assert_eq!(width, space, "{ch:?}, size {size}, scale {scale}");
                let entries = service.realized_face_caches.char_widths.len();
                assert_eq!(service.char_width_for_realized_face(ch, selection), width);
                assert_eq!(
                    service.realized_face_caches.char_widths.len(),
                    entries,
                    "existing cache owns reuse"
                );
                let (_, emitted_width) = service
                    .simple_copy_glyph_for_char(&materialized, ch)
                    .expect("selected ordinary glyph");
                assert_eq!(emitted_width, width, "simple-copy output and layout agree");
            }
        }
    }
}

#[test]
fn device_glyph_character_cache_is_partitioned_by_scale_and_cleared_on_font_refresh() {
    let file = neomacs_test_fonts::jetbrains_mono_nerd_regular_3_4_0();
    let catalog = test_catalog::TestFontCatalog::from_files(&[file]).expect("pinned Nerd face");
    let mut service = catalog.metrics_service();
    let selection = RealizedFaceFontSelection::new("JetBrainsMono Nerd Font", 400, false, 14.0);
    let first = service.char_width_for_realized_face('\u{f48a}', selection);
    assert_eq!(first, 8.0, "GNU pinned 14px font: native glyph advance");
    let original_key = (service.intern_realized_face_key(selection), '\u{f48a}');
    assert_eq!(
        service
            .realized_face_caches
            .char_widths
            .get(&original_key)
            .map(|entry| entry.value),
        Some(first)
    );
    service.set_device_scale(neomacs_display_protocol::geometry::DeviceScale::new(1.75).unwrap());
    let scaled_key = (service.intern_realized_face_key(selection), '\u{f48a}');
    assert_ne!(original_key, scaled_key);
    assert!(
        !service
            .realized_face_caches
            .char_widths
            .contains_key(&scaled_key)
    );
    let scaled = service.char_width_for_realized_face('\u{f48a}', selection);
    assert_eq!(scaled, service.char_width_for_realized_face(' ', selection));
    assert_eq!(
        service
            .realized_face_caches
            .char_widths
            .get(&original_key)
            .map(|entry| entry.value),
        Some(first)
    );
    assert_eq!(
        service
            .realized_face_caches
            .char_widths
            .get(&scaled_key)
            .map(|entry| entry.value),
        Some(scaled)
    );
    service.clear_caches();
    assert!(service.realized_face_caches.char_widths.is_empty());
    assert_eq!(
        service.char_width_for_realized_face('\u{f48a}', selection),
        scaled
    );
}

#[cfg(target_os = "linux")]
#[test]
fn distinct_native_glyph_probes_share_one_face_open() {
    let file = neomacs_test_fonts::noto_sans_variable();
    let catalog = test_catalog::TestFontCatalog::from_files(&[file]).expect("pinned Noto Sans");
    let mut service = catalog.metrics_service();
    let selection = RealizedFaceFontSelection::new("Noto Sans", 400, false, 14.0);
    let font = service
        .materialized_font_for_realized_face_char('α', selection)
        .expect("materialized Greek glyph");
    assert_eq!(font.font.identity.file_path.as_deref(), file.to_str());

    let before = crate::font::probe::exact_face_opens();
    for ch in ['α', 'β', 'γ'] {
        assert!(service.device_glyph_advance(&font, ch).is_some());
    }
    assert_eq!(crate::font::probe::exact_face_opens() - before, 1);

    let width = service.device_glyph_advance(&font, 'α');
    service.clear_local_caches();
    assert_eq!(service.device_glyph_advance(&font, 'α'), width);
    assert_eq!(crate::font::probe::exact_face_opens() - before, 2);
}

#[cfg(target_os = "linux")]
#[test]
fn per_glyph_device_path_remeasures_with_new_flags_after_policy_edge() {
    use crate::font::probe::{
        DeviceGlyphProbe, ExactDeviceFontRequest, probe_device_glyph_advance,
    };
    use neomacs_display_protocol::{
        DesktopFontAntialias, DesktopFontHinting, DesktopFontRenderOptions, GraphicalBackend,
        GraphicalDisplayIdentity, geometry::DeviceScale,
    };

    // Use TrueType-hinted proportional DejaVu Sans so Full/Slight/None produce
    // distinct advances on both FreeType 2.13.2 (bundled / Ubuntu CI) and newer
    // system FreeType builds.
    let file = neomacs_test_fonts::dejavu_2_37().sans_regular();
    let catalog = test_catalog::TestFontCatalog::from_files(&[file])
        .expect("pinned proportional DejaVu Sans")
        .to_native_fontconfig();
    let mut service = catalog.metrics_service();
    let display = GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::Wayland);
    display.observe_font_render_options(DesktopFontRenderOptions {
        antialias: DesktopFontAntialias::Grayscale,
        hinting: DesktopFontHinting::Full,
        ..Default::default()
    });
    service.set_display_identity(display.clone());

    let chars = ['W', 'm', 'i', 'α', 'β'];
    let policies = [
        (DesktopFontAntialias::Grayscale, DesktopFontHinting::Full),
        (DesktopFontAntialias::Grayscale, DesktopFontHinting::Slight),
        (DesktopFontAntialias::Grayscale, DesktopFontHinting::None),
        (DesktopFontAntialias::None, DesktopFontHinting::Full),
        (DesktopFontAntialias::Grayscale, DesktopFontHinting::Full),
    ];
    let mut saw_policy_difference = false;
    let mut first_widths: std::collections::HashMap<(u32, char), f32> =
        std::collections::HashMap::new();

    for (step, (antialias, hinting)) in policies.into_iter().enumerate() {
        if step > 0 {
            display.observe_font_render_options(DesktopFontRenderOptions {
                antialias,
                hinting,
                ..Default::default()
            });
            let update = service.synchronize_font_catalog();
            assert!(
                update.rendering_changed,
                "policy edge step {step} ({antialias:?}/{hinting:?}) must invalidate layout font caches"
            );
        }
        for pixels in 8..=20 {
            let selection =
                RealizedFaceFontSelection::new("DejaVu Sans", 400, false, pixels as f32);
            let font = service
                .materialized_font_for_realized_face_char('α', selection)
                .expect("materialized proportional DejaVu Sans face");
            assert_eq!(font.font.identity.file_path.as_deref(), file.to_str());
            assert!(matches!(
                font.font.glyph_advance,
                ResolvedFontAdvance::IntegerPerGlyph
            ));
            let metric_size = FontMetricsService::opened_font_metric_size(font.font.pixel_size);
            let request = ExactDeviceFontRequest::new(&font.font.identity, metric_size).unwrap();
            let options = service
                .exact_metric_render_options(&font.font.identity, metric_size, &request)
                .unwrap();
            let request = request.with_render_options(options);

            for &ch in &chars {
                let DeviceGlyphProbe::Present(expected_probe) =
                    probe_device_glyph_advance(&request, ch).unwrap()
                else {
                    panic!("Noto Sans must cover {ch:?}");
                };
                let expected = expected_probe.logical_advance(DeviceScale::ONE);
                let direct = service
                    .device_glyph_advance(&font, ch)
                    .expect("per-glyph device advance");
                let layout = service.char_width_for_realized_face(ch, selection);
                let (_, emitted) = service
                    .simple_copy_glyph_for_char(&font, ch)
                    .expect("emitted glyph advance");
                assert_eq!(
                    direct, expected,
                    "device_glyph_advance mismatch at step {step} ({hinting:?}) {pixels}px {ch:?}"
                );
                assert_eq!(
                    layout, expected,
                    "char_width_for_realized_face mismatch at step {step} ({hinting:?}) {pixels}px {ch:?}"
                );
                assert_eq!(
                    emitted, expected,
                    "simple_copy_glyph_for_char mismatch at step {step} ({hinting:?}) {pixels}px {ch:?}"
                );
                if let Some(&first) = first_widths.get(&(pixels, ch)) {
                    if first != layout {
                        saw_policy_difference = true;
                    }
                } else {
                    first_widths.insert((pixels, ch), layout);
                }
            }
        }
    }
    assert!(
        saw_policy_difference,
        "per-glyph device path must observe at least one hinting-dependent advance change across Full/Slight/None"
    );
}

/// #938: an opened font's glyph metrics retain its source and sized face across
/// batches; missing characters must not acquire a fallback font.
#[test]
fn opened_identity_glyph_metrics_preserve_ink_coverage_and_reuse() {
    let file = neomacs_test_fonts::dejavu_2_37().mono_regular();
    let catalog = test_catalog::TestFontCatalog::from_files(&[file])
        .expect("pinned DejaVu Sans Mono")
        .to_native_fontconfig();
    let mut service = catalog.metrics_service();
    let identity = ResolvedFontIdentity::from_file(file.to_str().unwrap(), 0, None);
    let before = crate::font::probe::exact_face_opens();
    let characters = ['x' as u32, ' ' as u32, 'α' as u32, '中' as u32, 0x110000];
    let metrics = service
        .font_glyph_metrics_in_identity(&identity, 16.0, &characters)
        .expect("exact opened-font metrics");
    assert_eq!(metrics.len(), characters.len());
    // Attested #938 exact-string-red x glyph, SHA256 b4a6c3e4...d3c582.
    let x = metrics[0].expect("x glyph");
    assert_eq!(x.code, 91);
    assert_eq!(x.extents.advance_px, 10.0);
    assert_eq!(x.extents.lbearing_px, 0.0);
    assert_eq!(x.extents.rbearing_px, 10.0);
    assert_eq!(x.extents.ascent_px, 9.0);
    assert_eq!(x.extents.descent_px, 0.0);
    let space = metrics[1].expect("space is a present glyph without ink");
    assert!(space.extents.advance_px > 0.0);
    assert_eq!(space.extents.lbearing_px, space.extents.rbearing_px);
    assert_eq!(space.extents.ascent_px, 0.0);
    assert_eq!(space.extents.descent_px, 0.0);
    assert!(metrics[2].is_some(), "the exact font covers Greek alpha");
    assert!(metrics[3].is_none(), "no CJK fallback for an opened font");
    assert!(
        metrics[4].is_none(),
        "Emacs characters beyond Unicode stay missing"
    );
    assert_eq!(crate::font::probe::exact_face_opens() - before, 1);

    assert_eq!(
        service
            .font_glyph_metrics_in_identity(&identity, 16.0, &characters)
            .expect("retained exact face"),
        metrics
    );
    service
        .font_glyph_metrics_in_identity(&identity, 16.0, &['β' as u32, 'γ' as u32])
        .expect("new characters reuse the sized face");
    assert_eq!(crate::font::probe::exact_face_opens() - before, 1);
    service.clear_local_caches();
    assert_eq!(
        service
            .font_glyph_metrics_in_identity(&identity, 16.0, &characters)
            .expect("same metrics after invalidation"),
        metrics
    );
    assert_eq!(crate::font::probe::exact_face_opens() - before, 2);
}

#[test]
fn opened_identity_glyph_metrics_ignore_layout_device_scale() {
    let file = neomacs_test_fonts::dejavu_2_37().mono_regular();
    let catalog = test_catalog::TestFontCatalog::from_files(&[file])
        .expect("pinned DejaVu Sans Mono")
        .to_native_fontconfig();
    let mut service = catalog.metrics_service();
    let identity = ResolvedFontIdentity::from_file(file.to_str().unwrap(), 0, None);
    let characters = ['x' as u32, 'j' as u32, 'α' as u32, ' ' as u32];
    let before = crate::font::probe::exact_face_opens();
    let original = service
        .font_glyph_metrics_in_identity(&identity, 16.0, &characters)
        .expect("original opened-font metrics");
    service.set_device_scale(neomacs_display_protocol::geometry::DeviceScale::new(2.0).unwrap());
    assert_eq!(
        service
            .font_glyph_metrics_in_identity(&identity, 16.0, &characters)
            .expect("same opened font after layout scale change"),
        original,
        "GNU ftcrfont retains the object's pixel-size font matrix and identity CTM"
    );
    assert_eq!(crate::font::probe::exact_face_opens() - before, 1);
}

#[test]
fn opened_identity_glyph_metrics_keep_zero_advance_and_signed_ink() {
    let file = neomacs_test_fonts::free_serif();
    let catalog = test_catalog::TestFontCatalog::from_files(&[file])
        .expect("pinned FreeSerif")
        .to_native_fontconfig();
    let mut service = catalog.metrics_service();
    let identity = ResolvedFontIdentity::from_file(file.to_str().unwrap(), 0, None);
    let metrics = service
        .font_glyph_metrics_in_identity(&identity, 14.0, &[0x0301])
        .expect("combining mark metrics");
    let mark = metrics[0].expect("zero advance does not mean missing");
    // Checked GNU 31.1 direct font-get-glyphs, 14px ftcrhb, with the same
    // target=pattern hintslight rule as TestFontconfig::new. Evidence:
    // tmp/font-get-glyphs/freeserif-pattern-hintslight/results.json.
    // FreeSerif SHA256: 658563c732eafdc851de2b3f38b27d0afcde5674b2f93440971b9693438c6494.
    assert_eq!(mark.code, 708);
    assert_eq!(mark.extents.advance_px, 0.0);
    assert_eq!(mark.extents.lbearing_px, -4.0);
    assert_eq!(mark.extents.rbearing_px, 0.0);
    assert_eq!(mark.extents.ascent_px, 11.0);
    assert_eq!(mark.extents.descent_px, -8.0);
}

#[test]
fn opened_identity_glyph_metrics_refuse_unreplayable_realizations() {
    let file = neomacs_test_fonts::dejavu_2_37().mono_regular();
    let catalog = test_catalog::TestFontCatalog::from_files(&[file])
        .expect("pinned DejaVu Sans Mono")
        .to_native_fontconfig();
    let mut service = catalog.metrics_service();
    let identity = ResolvedFontIdentity::from_file(file.to_str().unwrap(), 0, None);
    for size in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        assert!(
            service
                .font_glyph_metrics_in_identity(&identity, size, &['x' as u32])
                .is_err()
        );
    }
    let mut missing_asset = identity.clone();
    missing_asset.file_path = None;
    assert!(
        service
            .font_glyph_metrics_in_identity(&missing_asset, 16.0, &['x' as u32])
            .is_err(),
        "an unavailable exact asset cannot become a family query"
    );
    let unsupported_axis = ResolvedFontIdentity::from_file_with_variations(
        file.to_str().unwrap(),
        0,
        None,
        vec![
            neomacs_display_protocol::font::FontVariationCoord::try_new(
                u32::from_be_bytes(*b"wdth"),
                90.0,
            )
            .unwrap(),
        ],
    );
    assert!(
        service
            .font_glyph_metrics_in_identity(&unsupported_axis, 16.0, &['x' as u32])
            .is_err(),
        "unsupported instance coordinates cannot silently measure the default"
    );
}
