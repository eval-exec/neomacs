use super::*;
use crate::font_backend::FontSelectionSize;
use neomacs_display_protocol::font::{FontBackendKind, FontVariationCoord, ResolvedFontIdentity};
use neomacs_display_protocol::geometry::DeviceScale;

fn size(logical_px: f32, scale: f32) -> FontSelectionSize {
    FontSelectionSize::new(logical_px, DeviceScale::new(scale).expect("fixture scale"))
}

#[test]
fn exact_device_request_uses_realized_size_and_preserves_selector() {
    let identity = ResolvedFontIdentity::from_file("/fixture/font.ttf", 0x0002_0003, None);
    let request = ExactDeviceFontRequest::new(&identity, size(10.5, 1.0)).unwrap();
    assert_eq!(request.file, "/fixture/font.ttf");
    assert_eq!(request.selector.0, 0x0002_0003);
    assert_eq!(request.size, DeviceFontPixelSize::new(11).unwrap());
    assert_eq!(request.size.get(), 11);
    assert_eq!(request.weight, DeviceFontWeight::Default);
    assert!(!request.has_render_options());
    let scaled = ExactDeviceFontRequest::new(&identity, size(10.5, 1.75)).unwrap();
    assert_eq!(scaled.size, DeviceFontPixelSize::new(18).unwrap());
}

#[test]
fn exact_device_request_refuses_foreign_backend_and_unreplayed_axis() {
    let identity = ResolvedFontIdentity::from_platform_file_with_variations(
        FontBackendKind::CoreText,
        "/fixture/font.ttf",
        0,
        None,
        vec![],
    );
    assert!(matches!(
        ExactDeviceFontRequest::new(&identity, size(14.0, 1.0)),
        Err(DeviceFontProbeError::UnsupportedBackend(
            FontBackendKind::CoreText
        ))
    ));
    let coordinate = FontVariationCoord::try_new(u32::from_be_bytes(*b"wdth"), 75.0).unwrap();
    let identity = ResolvedFontIdentity::from_file_with_variations(
        "/fixture/font.ttf",
        0,
        None,
        vec![coordinate],
    );
    assert!(
        matches!(ExactDeviceFontRequest::new(&identity, size(14.0, 1.0)),
        Err(DeviceFontProbeError::UnsupportedVariation(value)) if value == coordinate)
    );
}

#[test]
fn device_glyph_zero_advance_is_present_and_device_conversion_occurs_once() {
    let zero = DeviceGlyphAdvance {
        device_pixel_size: DeviceFontPixelSize::new(18).unwrap(),
        advance_px: 0,
    };
    assert_eq!(zero.device_pixel_size.get(), 18);
    assert_eq!(zero.logical_advance(DeviceScale::new(1.75).unwrap()), 0.0);
    let measured = DeviceGlyphAdvance {
        device_pixel_size: DeviceFontPixelSize::new(18).unwrap(),
        advance_px: 11,
    };
    assert_eq!(measured.device_pixel_size.get(), 18);
    assert_eq!(
        measured.logical_advance(DeviceScale::new(1.75).unwrap()),
        11.0 / 1.75
    );
}

#[cfg(target_os = "linux")]
#[test]
fn selected_nerd_icon_and_ascii_share_native_grid_at_explicit_realized_sizes() {
    let file = neomacs_test_fonts::jetbrains_mono_nerd_regular_3_4_0()
        .to_str()
        .unwrap();
    let identity = ResolvedFontIdentity::from_file(file, 0, None);
    // GNU explicit native size controls: pixel-size14 gives8; pixel-size11 gives7.
    // This does not assert how GNU rounds a relative face height before opening.
    for (logical_size, expected) in [(14.0, 8.0), (11.0, 7.0)] {
        let request = ExactDeviceFontRequest::new(&identity, size(logical_size, 1.0)).unwrap();
        let ascii = probe_device_ascii_advances_for_request(&request).unwrap();
        let DeviceGlyphProbe::Present(icon) =
            probe_device_glyph_advance(&request, '\u{f48a}').unwrap()
        else {
            panic!("pinned Nerd fixture must contain the icon")
        };
        assert_eq!(
            icon.logical_advance(DeviceScale::new(1.0).unwrap()),
            expected
        );
        assert_eq!(
            icon.logical_advance(DeviceScale::new(1.0).unwrap()),
            ascii
                .logical_advance(' ', DeviceScale::new(1.0).unwrap())
                .unwrap()
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn missing_unicode_glyph_is_not_ascii_glyph_zero_fallback() {
    let file = neomacs_test_fonts::jetbrains_mono_nerd_regular_3_4_0()
        .to_str()
        .unwrap();
    let identity = ResolvedFontIdentity::from_file(file, 0, None);
    let request = ExactDeviceFontRequest::new(&identity, size(14.0, 1.0)).unwrap();
    assert_eq!(
        probe_device_glyph_advance(&request, '\u{10ffff}').unwrap(),
        DeviceGlyphProbe::MissingGlyph
    );
}

#[cfg(target_os = "linux")]
#[test]
fn selected_device_probe_propagates_font_open_failure() {
    let identity = ResolvedFontIdentity::from_file("/no-such-font-cont47/font.ttf", 0, None);
    let request = ExactDeviceFontRequest::new(&identity, size(14.0, 1.0)).unwrap();
    assert!(matches!(
        probe_device_glyph_advance(&request, 'x'),
        Err(DeviceFontProbeError::FreeType(_))
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn native_combining_mark_zero_advance_remains_present() {
    let file = neomacs_test_fonts::noto_sans_variable().to_str().unwrap();
    let identity = ResolvedFontIdentity::from_file(file, 0, None);
    let request = ExactDeviceFontRequest::new(&identity, size(14.0, 1.0)).unwrap();
    let DeviceGlyphProbe::Present(mark) = probe_device_glyph_advance(&request, '\u{0301}').unwrap()
    else {
        panic!("pinned Noto fixture must contain combining acute")
    };
    assert_eq!(mark.logical_advance(DeviceScale::new(1.0).unwrap()), 0.0);
}

#[test]
fn ascii_identity_adapter_preserves_weight_only_best_effort_replay() {
    let width = FontVariationCoord::try_new(u32::from_be_bytes(*b"wdth"), 75.0).unwrap();
    let weight = FontVariationCoord::try_new(u32::from_be_bytes(*b"wght"), 500.0).unwrap();
    let identity = ResolvedFontIdentity::from_file_with_variations(
        "/fixture/font.ttf",
        0x0002_0003,
        None,
        vec![width, weight],
    );
    let request = ExactDeviceFontRequest::for_ascii(&identity, size(14.0, 1.0)).unwrap();
    assert_eq!(request.selector.0, 0x0002_0003);
    assert!(matches!(request.weight, DeviceFontWeight::LegacyBestEffort(value) if value == 500.0));
    assert!(
        matches!(ExactDeviceFontRequest::new(&identity, size(14.0, 1.0)),
        Err(DeviceFontProbeError::UnsupportedVariation(value)) if value == width)
    );
}

#[test]
fn device_font_size_rejects_zero_at_the_single_validation_boundary() {
    assert!(matches!(
        DeviceFontPixelSize::new(0),
        Err(DeviceFontProbeError::InvalidSize)
    ));
    assert_eq!(DeviceFontPixelSize::new(1).unwrap().get(), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn sized_device_face_reuse_preserves_hinted_advances() {
    let file = neomacs_test_fonts::noto_sans_variable().to_str().unwrap();
    let mut cache = DeviceFaceCache::default();
    for weight in [400.0, 700.0] {
        let identity = ResolvedFontIdentity::from_file_with_variations(
            file,
            0,
            None,
            vec![FontVariationCoord::try_new(u32::from_be_bytes(*b"wght"), weight).unwrap()],
        );
        for (logical, scale) in [(14.0, 1.0), (10.5, 1.75), (11.0, 1.0), (14.0, 1.0)] {
            let request = ExactDeviceFontRequest::new(&identity, size(logical, scale)).unwrap();
            for ch in ['α', 'β', '\u{10ffff}'] {
                assert_eq!(
                    cache.glyph_advance(&request, ch).unwrap(),
                    probe_device_glyph_advance(&request, ch).unwrap(),
                    "{weight} weight at {logical}px and {scale} scale for {ch:?}",
                );
            }
        }
    }
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.total_cached_sizes(), 6);
    assert_eq!(cache.size_creates, 6);
}

#[cfg(target_os = "linux")]
#[test]
fn sized_device_face_reuse_across_load_flags_matches_fresh_probes() {
    use freetype::face::LoadFlag;
    use neomacs_display_protocol::{
        DesktopFontAntialias, DesktopFontHinting, DesktopFontRenderOptions,
    };
    use neomacs_font_materializer::fontconfig::SurfaceFontOptions;

    // Use TrueType-hinted DejaVu Sans so None/Full/Slight produce distinct
    // advances on both FreeType 2.13.2 (bundled / Ubuntu CI) and newer system
    // FreeType builds.
    let file = neomacs_test_fonts::dejavu_2_37()
        .sans_regular()
        .to_str()
        .unwrap();
    let identity = ResolvedFontIdentity::from_file(file, 0, None);
    let policy_sequence = [
        (
            DesktopFontAntialias::Grayscale,
            DesktopFontHinting::None,
            LoadFlag::NO_HINTING,
        ),
        (
            DesktopFontAntialias::Grayscale,
            DesktopFontHinting::Full,
            LoadFlag::TARGET_NORMAL,
        ),
        (
            DesktopFontAntialias::Grayscale,
            DesktopFontHinting::Slight,
            LoadFlag::TARGET_LIGHT,
        ),
        (
            DesktopFontAntialias::None,
            DesktopFontHinting::Full,
            LoadFlag::TARGET_MONO | LoadFlag::MONOCHROME,
        ),
        (
            DesktopFontAntialias::Grayscale,
            DesktopFontHinting::Full,
            LoadFlag::TARGET_NORMAL,
        ),
    ];
    let chars = ['W', 'm', 'i', 'α', 'β', 'x'];
    let mut cache = DeviceFaceCache::default();
    let mut saw_policy_difference = false;
    let mut total_cache_face_opens = 0usize;

    for pixels in 8..=20 {
        let base_request =
            ExactDeviceFontRequest::new(&identity, size(pixels as f32, 1.0)).unwrap();
        let base_options = base_request
            .system_render_policy()
            .into_options()
            .expect("pinned DejaVu Sans system render policy");
        let mut expected_by_policy = Vec::with_capacity(policy_sequence.len());
        for (antialias, hinting, expected_flag) in policy_sequence {
            let options = base_options.for_pgtk(SurfaceFontOptions::from_desktop_options(
                DesktopFontRenderOptions {
                    antialias,
                    hinting,
                    ..Default::default()
                },
            ));
            assert_eq!(
                options.metrics_load_flags().bits(),
                expected_flag.bits(),
                "fixture must exercise {antialias:?}/{hinting:?} load flags"
            );
            let req = base_request.with_render_options(options);
            let expected: Vec<_> = chars
                .iter()
                .map(|&ch| probe_device_glyph_advance(&req, ch).unwrap())
                .collect();
            expected_by_policy.push((antialias, hinting, req, expected));
        }

        // Measure all load-flag policies through ONE shared unscaled
        // FT_Face and ONE cached FT_Size per pixel size.
        let opens_before = exact_face_opens();
        let sizes_before = cache.size_creates;
        let mut observed_by_char: [Option<DeviceGlyphProbe>; 6] = [None; 6];
        for (antialias, hinting, req, expected) in &expected_by_policy {
            for (index, (&ch, &fresh)) in chars.iter().zip(expected.iter()).enumerate() {
                let cached = cache.glyph_advance(req, ch).unwrap();
                assert_eq!(
                    cached, fresh,
                    "reused face must match fresh probe at {pixels}px {antialias:?}/{hinting:?} for {ch:?}"
                );
                if let Some(prev) = observed_by_char[index] {
                    if prev != cached {
                        saw_policy_difference = true;
                    }
                } else {
                    observed_by_char[index] = Some(cached);
                }
            }
        }
        total_cache_face_opens += exact_face_opens() - opens_before;
        assert_eq!(
            cache.size_creates - sizes_before,
            1,
            "all load-flag transitions at {pixels}px must reuse one cached FT_Size"
        );
    }
    assert_eq!(
        total_cache_face_opens, 1,
        "all 13 pixel sizes of the same unscaled face must share one FT_Face open"
    );
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.total_cached_sizes(), 13);
    assert_eq!(cache.size_creates, 13);
    assert!(
        saw_policy_difference,
        "test must observe at least one hinting-dependent advance change across None/Full/Slight"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn sized_device_face_cache_evicts_the_least_recently_used_size() {
    let file = neomacs_test_fonts::noto_sans_variable().to_str().unwrap();
    let identity = ResolvedFontIdentity::from_file(file, 0, None);
    let request = |pixels| ExactDeviceFontRequest::new(&identity, size(pixels, 1.0)).unwrap();
    let mut cache = DeviceFaceCache::default();
    let start = exact_face_opens();
    for pixels in 8..8 + DEVICE_SIZE_CACHE_CAP {
        cache.glyph_advance(&request(pixels as f32), 'α').unwrap();
    }

    // Touch the oldest size before inserting another size on the same face.
    let old = request(8.0);
    cache.glyph_advance(&old, 'β').unwrap();
    cache
        .glyph_advance(&request((8 + DEVICE_SIZE_CACHE_CAP) as f32), 'α')
        .unwrap();
    let kept_advance = cache.glyph_advance(&old, 'γ').unwrap();
    assert_eq!(exact_face_opens() - start, 1);
    assert_eq!(cache.size_creates, DEVICE_SIZE_CACHE_CAP + 1);

    // The next oldest size needs a fresh FT_Size on the same FT_Face and must
    // match a fresh probe.
    let evicted = request(9.0);
    let reopened_advance = cache.glyph_advance(&evicted, 'α').unwrap();
    assert_eq!(exact_face_opens() - start, 1);
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.total_cached_sizes(), DEVICE_SIZE_CACHE_CAP);
    assert_eq!(cache.size_creates, DEVICE_SIZE_CACHE_CAP + 2);
    assert_eq!(
        kept_advance,
        probe_device_glyph_advance(&old, 'γ').unwrap(),
        "retained FT_Size advance must match a fresh probe"
    );
    assert_eq!(
        reopened_advance,
        probe_device_glyph_advance(&evicted, 'α').unwrap(),
        "recreated FT_Size advance after LRU eviction must match a fresh probe"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn sized_device_face_cache_evicts_the_least_recently_used_face() {
    let file = neomacs_test_fonts::noto_sans_variable().to_str().unwrap();
    let identity_for = |weight: f32| {
        ResolvedFontIdentity::from_file_with_variations(
            file,
            0,
            None,
            vec![FontVariationCoord::try_new(u32::from_be_bytes(*b"wght"), weight).unwrap()],
        )
    };
    let mut cache = DeviceFaceCache::default();
    let start = exact_face_opens();
    for step in 0..DEVICE_FACE_CACHE_CAP {
        let identity = identity_for(100.0 + (step as f32) * 20.0);
        let req = ExactDeviceFontRequest::new(&identity, size(14.0, 1.0)).unwrap();
        cache.glyph_advance(&req, 'α').unwrap();
    }

    // Touch the oldest unscaled face before inserting a 33rd distinct weight.
    let old_identity = identity_for(100.0);
    let old = ExactDeviceFontRequest::new(&old_identity, size(14.0, 1.0)).unwrap();
    cache.glyph_advance(&old, 'β').unwrap();
    let extra_identity = identity_for(100.0 + (DEVICE_FACE_CACHE_CAP as f32) * 20.0);
    let extra = ExactDeviceFontRequest::new(&extra_identity, size(14.0, 1.0)).unwrap();
    cache.glyph_advance(&extra, 'α').unwrap();
    let kept_advance = cache.glyph_advance(&old, 'γ').unwrap();
    assert_eq!(exact_face_opens() - start, DEVICE_FACE_CACHE_CAP + 1);

    // The next oldest unscaled face needs to be reopened and must match a fresh probe.
    let evicted_identity = identity_for(120.0);
    let evicted = ExactDeviceFontRequest::new(&evicted_identity, size(14.0, 1.0)).unwrap();
    let reopened_advance = cache.glyph_advance(&evicted, 'α').unwrap();
    assert_eq!(exact_face_opens() - start, DEVICE_FACE_CACHE_CAP + 2);
    assert_eq!(cache.len(), DEVICE_FACE_CACHE_CAP);
    assert_eq!(
        kept_advance,
        probe_device_glyph_advance(&old, 'γ').unwrap(),
        "retained face advance must match a fresh probe"
    );
    assert_eq!(
        reopened_advance,
        probe_device_glyph_advance(&evicted, 'α').unwrap(),
        "reopened face advance after LRU eviction must match a fresh probe"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn thirty_two_sizes_of_one_face_hold_at_most_one_font_file_descriptor() {
    let file = neomacs_test_fonts::noto_sans_variable();
    let canonical = std::fs::canonicalize(file).unwrap();
    let count_font_fds = || -> usize {
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| std::fs::read_link(entry.path()).ok())
            .filter(|target| target == &canonical)
            .count()
    };

    let identity = ResolvedFontIdentity::from_file(file.to_str().unwrap(), 0, None);
    let mut cache = DeviceFaceCache::default();
    let before_fds = count_font_fds();
    let start_opens = exact_face_opens();

    for pixels in 8..8 + DEVICE_SIZE_CACHE_CAP {
        let req = ExactDeviceFontRequest::new(&identity, size(pixels as f32, 1.0)).unwrap();
        let probe = cache.glyph_advance(&req, 'α').unwrap();
        assert!(matches!(probe, DeviceGlyphProbe::Present(_)));
    }

    let after_fds = count_font_fds();
    assert_eq!(exact_face_opens() - start_opens, 1);
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.total_cached_sizes(), DEVICE_SIZE_CACHE_CAP);
    // System POSIX FreeType unmaps/closes the fd immediately (0 fds); bundled
    // stdio FreeType holds 1 FILE* per open FT_Face (1 fd, never 32).
    assert!(
        after_fds.saturating_sub(before_fds) <= 1,
        "32 pixel sizes on one unscaled face must hold at most 1 open fd for the font file \
         (before={before_fds}, after={after_fds})"
    );

    cache.clear();
    assert_eq!(
        count_font_fds(),
        before_fds,
        "clearing DeviceFaceCache must release every held font file descriptor"
    );
}
