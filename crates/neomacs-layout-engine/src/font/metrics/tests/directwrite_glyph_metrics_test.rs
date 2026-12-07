//! Windows DirectWrite exact opened-font glyph metrics tests (#938 follow-up C 2/2).
//!
//! GNU Emacs 31.1 Windows comparison is UNATTESTED (no Windows oracle profile exists
//! in `scripts/ci/`). Every assertion below is explicitly non-tautological:
//! - (a) Structural, sign, coverage, cache, and refusal assertions (missing CJK /
//!   astral / out-of-Unicode -> `None`, inkless space, zero-advance combining mark
//!   with signed negative descent, `wght` 700 != 400, 32-entry LRU reuse/eviction,
//!   and strict failure on unreplayable realizations).
//! - (b) Independent SFNT provenance via `ttf_parser::Face::parse` on the raw pinned
//!   font bytes (independent of DirectWrite): exact cmap glyph indices and GNU's
//!   `round(advance * font_size / designUnitsPerEm)` formula (`src/w32dwrite.c:764-846`).

use super::*;
use crate::font_backend::exact_directwrite_face_opens;
use neomacs_display_protocol::font::{FontBackendKind, FontVariationCoord, ResolvedFontIdentity};

fn sfnt_glyph_index(path: &std::path::Path, ch: char) -> u32 {
    let bytes = std::fs::read(path).expect("read pinned SFNT bytes");
    let face = ttf_parser::Face::parse(&bytes, 0).expect("parse pinned SFNT");
    u32::from(
        face.glyph_index(ch)
            .unwrap_or_else(|| panic!("pinned SFNT missing {ch:?}"))
            .0,
    )
}

fn sfnt_expected_rounded_advance(path: &std::path::Path, ch: char, font_size: f32) -> f32 {
    let bytes = std::fs::read(path).expect("read pinned SFNT bytes");
    let face = ttf_parser::Face::parse(&bytes, 0).expect("parse pinned SFNT");
    let gid = face
        .glyph_index(ch)
        .unwrap_or_else(|| panic!("pinned SFNT missing {ch:?}"));
    let hor_advance = face
        .glyph_hor_advance(gid)
        .unwrap_or_else(|| panic!("pinned SFNT missing hor_advance for {ch:?}"));
    let upem = f32::from(face.units_per_em());
    (f32::from(hor_advance) * font_size / upem).round()
}

fn directwrite_file_identity(
    path: &std::path::Path,
    face_index: u32,
    postscript_name: Option<String>,
    variation_coords: Vec<FontVariationCoord>,
) -> ResolvedFontIdentity {
    ResolvedFontIdentity::from_platform_file_with_variations(
        FontBackendKind::DirectWrite,
        path.to_str().expect("UTF-8 fixture font path"),
        face_index,
        postscript_name,
        variation_coords,
    )
}

#[test]
fn directwrite_opened_identity_glyph_metrics_preserve_ink_coverage_and_reuse() {
    let file = neomacs_test_fonts::dejavu_2_37().mono_regular();
    let catalog = test_catalog::TestFontCatalog::from_files(&[file]).expect("pinned DejaVu Mono");
    let mut service = catalog.metrics_service();
    let identity = directwrite_file_identity(file, 0, None, Vec::new());

    let before = exact_directwrite_face_opens();
    let characters = ['x' as u32, ' ' as u32, 'α' as u32, '中' as u32, 0x110000];
    let metrics = service
        .font_glyph_metrics_in_identity(&identity, 16.0, &characters)
        .expect("exact DirectWrite opened-font metrics");
    assert_eq!(metrics.len(), characters.len());

    let x = metrics[0].expect("x glyph");
    assert_eq!(x.code, sfnt_glyph_index(file, 'x'));
    assert_eq!(x.code, 91, "DejaVu Sans Mono SFNT cmap glyph index for 'x'");
    assert_eq!(
        x.extents.advance_px,
        sfnt_expected_rounded_advance(file, 'x', 16.0),
        "GNU w32dwrite.c:824-846 rounded advance from independent SFNT design metrics"
    );
    assert!(x.extents.rbearing_px > x.extents.lbearing_px);
    assert!(x.extents.ascent_px > 0.0);
    assert!(x.extents.descent_px >= 0.0);

    let space = metrics[1].expect("space is a present glyph without ink");
    assert_eq!(space.code, sfnt_glyph_index(file, ' '));
    assert_eq!(
        space.extents.advance_px,
        sfnt_expected_rounded_advance(file, ' ', 16.0),
        "space advance from independent SFNT design metrics"
    );
    assert_eq!(space.extents.lbearing_px, space.extents.rbearing_px);
    assert_eq!(space.extents.ascent_px, 0.0);
    assert_eq!(space.extents.descent_px, 0.0);

    assert!(metrics[2].is_some(), "the exact font covers Greek alpha");
    assert!(metrics[3].is_none(), "no CJK fallback for an opened font");
    assert!(
        metrics[4].is_none(),
        "Emacs characters beyond Unicode stay missing"
    );
    assert_eq!(exact_directwrite_face_opens() - before, 1);

    // Repeating and querying new characters must reuse the retained IDWriteFontFace.
    assert_eq!(
        service
            .font_glyph_metrics_in_identity(&identity, 16.0, &characters)
            .expect("retained exact DirectWrite face"),
        metrics
    );
    service
        .font_glyph_metrics_in_identity(&identity, 16.0, &['β' as u32, 'γ' as u32])
        .expect("new characters reuse the retained DirectWrite face");
    assert_eq!(exact_directwrite_face_opens() - before, 1);

    // Clearing measurement caches drops retained COM faces and re-opens cleanly.
    service.clear_local_caches();
    assert_eq!(
        service
            .font_glyph_metrics_in_identity(&identity, 16.0, &characters)
            .expect("same metrics after cache invalidation"),
        metrics
    );
    assert_eq!(exact_directwrite_face_opens() - before, 2);
}

#[test]
fn directwrite_opened_identity_glyph_metrics_ignore_layout_device_scale() {
    let file = neomacs_test_fonts::dejavu_2_37().mono_regular();
    let catalog = test_catalog::TestFontCatalog::from_files(&[file]).expect("pinned DejaVu Mono");
    let mut service = catalog.metrics_service();
    let identity = directwrite_file_identity(file, 0, None, Vec::new());
    let characters = ['x' as u32, 'j' as u32, 'α' as u32, ' ' as u32];

    let before = exact_directwrite_face_opens();
    let original = service
        .font_glyph_metrics_in_identity(&identity, 16.0, &characters)
        .expect("original DirectWrite opened-font metrics");
    service.set_device_scale(neomacs_display_protocol::geometry::DeviceScale::new(2.0).unwrap());
    assert_eq!(
        service
            .font_glyph_metrics_in_identity(&identity, 16.0, &characters)
            .expect("same opened font after layout scale change"),
        original,
        "DirectWrite opened-font metrics use identity pixelsPerDip=1.0 independently of device scale"
    );
    assert_eq!(exact_directwrite_face_opens() - before, 1);
}

#[test]
fn directwrite_opened_identity_glyph_metrics_keep_zero_advance_signed_ink_and_astral() {
    let file = neomacs_test_fonts::free_serif();
    let catalog = test_catalog::TestFontCatalog::from_files(&[file]).expect("pinned FreeSerif");
    let mut service = catalog.metrics_service();
    let identity = directwrite_file_identity(file, 0, None, Vec::new());

    let metrics = service
        .font_glyph_metrics_in_identity(&identity, 14.0, &[0x0301])
        .expect("combining mark metrics");
    let mark = metrics[0].expect("zero advance does not mean missing");
    assert_eq!(mark.code, sfnt_glyph_index(file, '\u{0301}'));
    assert_eq!(mark.code, 708, "FreeSerif SFNT cmap glyph index for U+0301");
    assert_eq!(mark.extents.advance_px, 0.0);
    assert!(
        mark.extents.lbearing_px < 0.0,
        "combining acute projects left of origin: {:?}",
        mark.extents
    );
    assert!(
        mark.extents.ascent_px > 0.0,
        "combining acute sits above baseline: {:?}",
        mark.extents
    );
    assert!(
        mark.extents.descent_px < 0.0,
        "signed descent must stay negative for an above-baseline accent: {:?}",
        mark.extents
    );

    let astral = service
        .font_glyph_metrics_in_identity(&identity, 14.0, &[0x1D400, 0x1F9FF])
        .expect("astral scalar metrics");
    let math_a = astral[0].expect("FreeSerif covers astral U+1D400");
    assert_eq!(math_a.code, sfnt_glyph_index(file, '\u{1D400}'));
    assert_eq!(
        math_a.code, 6950,
        "FreeSerif SFNT cmap glyph index for U+1D400"
    );
    assert_eq!(
        math_a.extents.advance_px,
        sfnt_expected_rounded_advance(file, '\u{1D400}', 14.0),
        "astral U+1D400 advance from independent SFNT design metrics"
    );
    assert!(math_a.extents.ascent_px > 0.0);
    assert!(
        astral[1].is_none(),
        "missing astral scalar must not trigger DirectWrite fallback"
    );
}

#[test]
fn directwrite_opened_identity_replays_variations() {
    let var_file = neomacs_test_fonts::noto_sans_variable();
    let catalog = test_catalog::TestFontCatalog::from_files(&[var_file]).expect("catalog");
    let mut service = catalog.metrics_service();
    let wght_tag = u32::from_be_bytes(*b"wght");
    let regular = directwrite_file_identity(
        var_file,
        0,
        None,
        vec![FontVariationCoord::try_new(wght_tag, 400.0).unwrap()],
    );
    let bold = directwrite_file_identity(
        var_file,
        0,
        None,
        vec![FontVariationCoord::try_new(wght_tag, 700.0).unwrap()],
    );

    let before = exact_directwrite_face_opens();
    let regular_w = service
        .font_glyph_metrics_in_identity(&regular, 24.0, &['W' as u32])
        .expect("variable regular")[0]
        .expect("regular W");
    let bold_w = service
        .font_glyph_metrics_in_identity(&bold, 24.0, &['W' as u32])
        .expect("variable bold")[0]
        .expect("bold W");
    assert_eq!(exact_directwrite_face_opens() - before, 2);
    assert!(
        bold_w.extents.advance_px >= regular_w.extents.advance_px
            && bold_w.extents != regular_w.extents,
        "weight 700 realization must differ from weight 400: regular={:?}, bold={:?}",
        regular_w.extents,
        bold_w.extents
    );

    // LRU eviction: cap is 32 faces; opening 33 distinct variation instances evicts the oldest.
    service.clear_local_caches();
    let lru_before = exact_directwrite_face_opens();
    let instance = |step: usize| {
        directwrite_file_identity(
            var_file,
            0,
            None,
            vec![FontVariationCoord::try_new(wght_tag, 100.0 + (step as f32) * 10.0).unwrap()],
        )
    };
    for step in 0..32 {
        service
            .font_glyph_metrics_in_identity(&instance(step), 16.0, &['W' as u32])
            .expect("fill 32-entry DirectWrite LRU");
    }
    assert_eq!(exact_directwrite_face_opens() - lru_before, 32);
    service
        .font_glyph_metrics_in_identity(&instance(32), 16.0, &['W' as u32])
        .expect("33rd distinct variation instance triggers LRU eviction");
    assert_eq!(exact_directwrite_face_opens() - lru_before, 33);
    service
        .font_glyph_metrics_in_identity(&instance(31), 16.0, &['W' as u32])
        .expect("recent variation instance stays cached");
    assert_eq!(exact_directwrite_face_opens() - lru_before, 33);
    service
        .font_glyph_metrics_in_identity(&instance(0), 16.0, &['W' as u32])
        .expect("evicted oldest variation instance re-opens cleanly");
    assert_eq!(exact_directwrite_face_opens() - lru_before, 34);
}

#[test]
fn directwrite_opened_identity_glyph_metrics_refuse_unreplayable_realizations() {
    let file = neomacs_test_fonts::dejavu_2_37().mono_regular();
    let catalog = test_catalog::TestFontCatalog::from_files(&[file]).expect("pinned DejaVu Mono");
    let mut service = catalog.metrics_service();
    let identity = directwrite_file_identity(file, 0, None, Vec::new());

    for size in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        assert!(
            service
                .font_glyph_metrics_in_identity(&identity, size, &['x' as u32])
                .is_err(),
            "invalid size {size:?} must fail"
        );
    }

    let wrong_backend = ResolvedFontIdentity::from_file(file.to_str().unwrap(), 0, None);
    assert!(
        service
            .font_glyph_metrics_in_identity(&wrong_backend, 16.0, &['x' as u32])
            .is_err(),
        "Fontconfig backend identity must be refused on DirectWrite"
    );

    let missing_file = ResolvedFontIdentity::from_platform_file_with_variations(
        FontBackendKind::DirectWrite,
        "C:\\nonexistent\\neomacs-directwrite-missing-font.ttf",
        0,
        None,
        Vec::new(),
    );
    assert!(
        service
            .font_glyph_metrics_in_identity(&missing_file, 16.0, &['x' as u32])
            .is_err(),
        "missing font file must fail honestly"
    );

    let missing_native = ResolvedFontIdentity::from_native_with_variations(
        FontBackendKind::DirectWrite,
        "directwrite:postscript:35:NeomacsDefinitelyMissingFontPSName#0".to_owned(),
        0,
        Some("NeomacsDefinitelyMissingFontPSName".to_owned()),
        Vec::new(),
    );
    assert!(
        service
            .font_glyph_metrics_in_identity(&missing_native, 16.0, &['x' as u32])
            .is_err(),
        "missing native DirectWrite identity must fail honestly"
    );

    let unsupported_axis = directwrite_file_identity(
        file,
        0,
        None,
        vec![FontVariationCoord::try_new(u32::from_be_bytes(*b"wdth"), 90.0).unwrap()],
    );
    assert!(
        service
            .font_glyph_metrics_in_identity(&unsupported_axis, 16.0, &['x' as u32])
            .is_err(),
        "unsupported variation axis cannot silently measure the default instance"
    );
}
