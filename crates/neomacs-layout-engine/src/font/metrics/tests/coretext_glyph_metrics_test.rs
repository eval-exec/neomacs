use super::*;
use crate::font_backend::{ProcessFontRegistration, exact_coretext_face_opens};
use neomacs_display_protocol::font::{FontBackendKind, FontVariationCoord, ResolvedFontIdentity};

fn coretext_file_identity(
    path: &std::path::Path,
    face_index: u32,
    postscript_name: Option<String>,
    variation_coords: Vec<FontVariationCoord>,
) -> ResolvedFontIdentity {
    ResolvedFontIdentity::from_platform_file_with_variations(
        FontBackendKind::CoreText,
        path.to_str().expect("UTF-8 fixture font path"),
        face_index,
        postscript_name,
        variation_coords,
    )
}

fn assert_glyph(
    actual: Option<neomacs_font_materializer::GlyphTextMetrics>,
    code: u32,
    advance: f32,
    lbearing: f32,
    rbearing: f32,
    ascent: f32,
    descent: f32,
    label: &str,
) {
    let glyph = actual.unwrap_or_else(|| panic!("{label}: expected present glyph"));
    assert_eq!(glyph.code, code, "{label}: glyph code");
    assert_eq!(glyph.extents.advance_px, advance, "{label}: advance");
    assert_eq!(glyph.extents.lbearing_px, lbearing, "{label}: lbearing");
    assert_eq!(glyph.extents.rbearing_px, rbearing, "{label}: rbearing");
    assert_eq!(glyph.extents.ascent_px, ascent, "{label}: ascent");
    assert_eq!(glyph.extents.descent_px, descent, "{label}: descent");
}

/// Expected numbers captured directly from attested GNU Emacs 31.1 `macos-ns`
/// oracle (`a360712c9d27`, `check-gnu-oracle.sh` RC0) on macmini against the
/// same pinned `DejaVuSansMono.ttf` (16px).
#[test]
fn coretext_opened_identity_glyph_metrics_preserve_ink_coverage_and_reuse() {
    let file = neomacs_test_fonts::dejavu_2_37().mono_regular();
    let catalog = test_catalog::TestFontCatalog::from_files(&[file]).expect("pinned DejaVu Mono");
    let mut service = catalog.metrics_service();
    let identity = coretext_file_identity(file, 0, None, Vec::new());

    let before = exact_coretext_face_opens();
    let characters = ['x' as u32, ' ' as u32, 'α' as u32, '中' as u32, 0x110000];
    let metrics = service
        .font_glyph_metrics_in_identity(&identity, 16.0, &characters)
        .expect("exact CoreText opened-font metrics");
    assert_eq!(metrics.len(), characters.len());

    // GNU 31.1 macos-ns:
    // [[0 0 120 91 10 0 10 9 0 nil] [1 1 32 3 10 0 0 0 0 nil]
    //  [2 2 945 767 10 0 10 9 1 nil] nil nil]
    assert_glyph(metrics[0], 91, 10.0, 0.0, 10.0, 9.0, 0.0, "DejaVu 16px 'x'");
    assert_glyph(metrics[1], 3, 10.0, 0.0, 0.0, 0.0, 0.0, "DejaVu 16px ' '");
    assert_glyph(
        metrics[2],
        767,
        10.0,
        0.0,
        10.0,
        9.0,
        1.0,
        "DejaVu 16px 'α'",
    );
    assert!(metrics[3].is_none(), "no CJK fallback for an opened font");
    assert!(
        metrics[4].is_none(),
        "Emacs characters beyond Unicode stay missing"
    );
    assert_eq!(exact_coretext_face_opens() - before, 1);

    // Repeating and querying new characters must reuse the retained CTFont.
    assert_eq!(
        service
            .font_glyph_metrics_in_identity(&identity, 16.0, &characters)
            .expect("retained exact CoreText face"),
        metrics
    );
    // GNU 31.1 macos-ns: [[0 0 106 77 10 1 7 13 4 nil] [1 1 946 768 10 0 10 13 4 nil]]
    let more = service
        .font_glyph_metrics_in_identity(&identity, 16.0, &['j' as u32, 'β' as u32])
        .expect("new characters reuse the sized CTFont");
    assert_glyph(more[0], 77, 10.0, 1.0, 7.0, 13.0, 4.0, "DejaVu 16px 'j'");
    assert_glyph(more[1], 768, 10.0, 0.0, 10.0, 13.0, 4.0, "DejaVu 16px 'β'");
    assert_eq!(exact_coretext_face_opens() - before, 1);

    // Clearing measurement caches drops retained handles and re-opens cleanly.
    service.clear_local_caches();
    assert_eq!(
        service
            .font_glyph_metrics_in_identity(&identity, 16.0, &characters)
            .expect("same metrics after cache invalidation"),
        metrics
    );
    assert_eq!(exact_coretext_face_opens() - before, 2);
}

#[test]
fn coretext_opened_identity_glyph_metrics_ignore_layout_device_scale() {
    let file = neomacs_test_fonts::dejavu_2_37().mono_regular();
    let catalog = test_catalog::TestFontCatalog::from_files(&[file]).expect("pinned DejaVu Mono");
    let mut service = catalog.metrics_service();
    let identity = coretext_file_identity(file, 0, None, Vec::new());
    let characters = ['x' as u32, 'j' as u32, 'α' as u32, ' ' as u32];

    let before = exact_coretext_face_opens();
    let original = service
        .font_glyph_metrics_in_identity(&identity, 16.0, &characters)
        .expect("original CoreText opened-font metrics");
    service.set_device_scale(neomacs_display_protocol::geometry::DeviceScale::new(2.0).unwrap());
    assert_eq!(
        service
            .font_glyph_metrics_in_identity(&identity, 16.0, &characters)
            .expect("same opened font after layout scale change"),
        original,
        "CoreText opened-font metrics use an identity CTM independently of device scale"
    );
    assert_eq!(exact_coretext_face_opens() - before, 1);
}

/// Expected numbers captured directly from attested GNU Emacs 31.1 `macos-ns`
/// oracle (`a360712c9d27`) against `FreeSerif-20120503.ttf` (14px) and system
/// `Helvetica` (16px).
#[test]
fn coretext_opened_identity_glyph_metrics_keep_zero_advance_and_signed_ink() {
    let file = neomacs_test_fonts::free_serif();
    let catalog = test_catalog::TestFontCatalog::from_files(&[file]).expect("pinned FreeSerif");
    let mut service = catalog.metrics_service();
    let identity = coretext_file_identity(file, 0, None, Vec::new());

    // GNU 31.1 macos-ns on FreeSerif 14px:
    // [[0 0 769 708 0 -4 1 10 -7 nil] [1 1 119808 6950 10 -1 10 10 0 nil] nil]
    let metrics = service
        .font_glyph_metrics_in_identity(&identity, 14.0, &[0x0301, 0x1D400, 0x1F9FF])
        .expect("combining mark and astral metrics");
    assert_glyph(
        metrics[0],
        708,
        0.0,
        -4.0,
        1.0,
        10.0,
        -7.0,
        "FreeSerif 14px U+0301",
    );
    assert_glyph(
        metrics[1],
        6950,
        10.0,
        -1.0,
        10.0,
        10.0,
        0.0,
        "FreeSerif 14px U+1D400",
    );
    assert!(
        metrics[2].is_none(),
        "missing astral scalar must not trigger CoreText fallback"
    );

    // GNU 31.1 macos-ns on system Helvetica 16px (proportional, including
    // width_frac shift on zero-size space and negative descent on U+0301).
    // Note: system Helvetica is a macOS-shipped font whose metrics can drift
    // across macOS releases; the pinned fixtures above/below are release-independent.
    // [[0 0 120 91 8 -1 9 9 0 nil] [1 1 32 3 4 -1 0 0 0 nil]
    //  [2 2 87 58 15 -1 16 12 0 nil] [3 3 769 366 0 -7 -2 12 -9 nil]
    //  [4 4 106 77 4 -1 4 12 4 nil]]
    let helv = ResolvedFontIdentity::from_native_with_variations(
        FontBackendKind::CoreText,
        "coretext:Helvetica#0".to_owned(),
        0,
        Some("Helvetica".to_owned()),
        Vec::new(),
    );
    let helv_metrics = service
        .font_glyph_metrics_in_identity(
            &helv,
            16.0,
            &['x' as u32, ' ' as u32, 'W' as u32, 0x0301, 'j' as u32],
        )
        .expect("Helvetica 16px metrics");
    assert_glyph(
        helv_metrics[0],
        91,
        8.0,
        -1.0,
        9.0,
        9.0,
        0.0,
        "Helvetica 16px 'x'",
    );
    assert_glyph(
        helv_metrics[1],
        3,
        4.0,
        -1.0,
        0.0,
        0.0,
        0.0,
        "Helvetica 16px ' '",
    );
    assert_glyph(
        helv_metrics[2],
        58,
        15.0,
        -1.0,
        16.0,
        12.0,
        0.0,
        "Helvetica 16px 'W'",
    );
    assert_glyph(
        helv_metrics[3],
        366,
        0.0,
        -7.0,
        -2.0,
        12.0,
        -9.0,
        "Helvetica 16px U+0301",
    );
    assert_glyph(
        helv_metrics[4],
        77,
        4.0,
        -1.0,
        4.0,
        12.0,
        4.0,
        "Helvetica 16px 'j'",
    );
}

/// Expected Noto Sans Variable 24px numbers captured directly from attested GNU
/// Emacs 31.1 `macos-ns` oracle (`a360712c9d27`) on macmini.
#[test]
fn coretext_opened_identity_supports_native_postscript_and_variations() {
    let thin = neomacs_test_fonts::mplus_1_code_thin();
    let bytes = std::fs::read(thin).expect("pinned Thin bytes");
    let parsed = ttf_parser::Face::parse(&bytes, 0).expect("pinned Thin SFNT");
    let ps_name = parsed
        .names()
        .into_iter()
        .find(|n| n.name_id == ttf_parser::name_id::POST_SCRIPT_NAME && n.is_unicode())
        .and_then(|n| n.to_string())
        .expect("Thin PostScript name");
    let _registration = ProcessFontRegistration::new(thin);

    let catalog = test_catalog::TestFontCatalog::from_files(&[thin]).expect("catalog");
    let mut service = catalog.metrics_service();
    let native_identity = ResolvedFontIdentity::from_native_with_variations(
        FontBackendKind::CoreText,
        format!("coretext:{ps_name}#0"),
        0,
        Some(ps_name),
        Vec::new(),
    );
    let file_identity = coretext_file_identity(thin, 0, None, Vec::new());
    let native_x = service
        .font_glyph_metrics_in_identity(&native_identity, 16.0, &['x' as u32])
        .expect("native PostScript identity metrics");
    let file_x = service
        .font_glyph_metrics_in_identity(&file_identity, 16.0, &['x' as u32])
        .expect("file identity metrics");
    assert_eq!(native_x, file_x);

    // Variable font axis replay: GNU 31.1 macos-ns on NotoSans-variable.ttf 24px:
    // regular (wght 400): [[0 0 87 58 22 -1 23 18 0 nil]]
    // bold    (wght 700): [[0 0 87 58 23 -1 24 18 0 nil]]
    let var_file = neomacs_test_fonts::noto_sans_variable();
    let wght_tag = u32::from_be_bytes(*b"wght");
    let regular = coretext_file_identity(
        var_file,
        0,
        None,
        vec![FontVariationCoord::try_new(wght_tag, 400.0).unwrap()],
    );
    let bold = coretext_file_identity(
        var_file,
        0,
        None,
        vec![FontVariationCoord::try_new(wght_tag, 700.0).unwrap()],
    );
    let before = exact_coretext_face_opens();
    let regular_w = service
        .font_glyph_metrics_in_identity(&regular, 24.0, &['W' as u32])
        .expect("variable regular");
    let bold_w = service
        .font_glyph_metrics_in_identity(&bold, 24.0, &['W' as u32])
        .expect("variable bold");
    assert_eq!(exact_coretext_face_opens() - before, 2);
    assert_glyph(
        regular_w[0],
        58,
        22.0,
        -1.0,
        23.0,
        18.0,
        0.0,
        "Noto Sans 24px wght=400 'W'",
    );
    assert_glyph(
        bold_w[0],
        58,
        23.0,
        -1.0,
        24.0,
        18.0,
        0.0,
        "Noto Sans 24px wght=700 'W'",
    );
}

#[test]
fn coretext_opened_identity_glyph_metrics_refuse_unreplayable_realizations() {
    let file = neomacs_test_fonts::dejavu_2_37().mono_regular();
    let catalog = test_catalog::TestFontCatalog::from_files(&[file]).expect("pinned DejaVu Mono");
    let mut service = catalog.metrics_service();
    let identity = coretext_file_identity(file, 0, None, Vec::new());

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
        "Fontconfig backend identity must be refused on CoreText"
    );

    let missing_file = ResolvedFontIdentity::from_platform_file_with_variations(
        FontBackendKind::CoreText,
        "/nonexistent/neomacs-coretext-missing-font.ttf",
        0,
        None,
        Vec::new(),
    );
    assert!(
        service
            .font_glyph_metrics_in_identity(&missing_file, 16.0, &['x' as u32])
            .is_err(),
        "missing font file must fail rather than falling back to Helvetica"
    );

    let missing_native = ResolvedFontIdentity::from_native_with_variations(
        FontBackendKind::CoreText,
        "coretext:NeomacsDefinitelyMissingFontPSName#0".to_owned(),
        0,
        Some("NeomacsDefinitelyMissingFontPSName".to_owned()),
        Vec::new(),
    );
    assert!(
        service
            .font_glyph_metrics_in_identity(&missing_native, 16.0, &['x' as u32])
            .is_err(),
        "nonexistent PostScript name must fail rather than falling back to Helvetica"
    );

    let no_locator = ResolvedFontIdentity::from_native_with_variations(
        FontBackendKind::CoreText,
        "coretext:anonymous#0".to_owned(),
        0,
        None,
        Vec::new(),
    );
    assert!(
        service
            .font_glyph_metrics_in_identity(&no_locator, 16.0, &['x' as u32])
            .is_err(),
        "identity without file or PostScript name must fail"
    );

    let unsupported_axis = coretext_file_identity(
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

    let mismatched_ps = coretext_file_identity(
        file,
        0,
        Some("NotTheRealPostScriptNameInThisFile".to_owned()),
        Vec::new(),
    );
    assert!(
        service
            .font_glyph_metrics_in_identity(&mismatched_ps, 16.0, &['x' as u32])
            .is_err(),
        "file identity with mismatched PostScript name must fail closed"
    );
}

/// Expected numbers captured directly from attested GNU Emacs 31.1 `macos-ns`
/// oracle (`a360712c9d27`) on macmini for GNU `MACFONT_SPACING_MONO`
/// `macfont_monospace_width_multiplier` (`src/macfont.m:1211-1226, :1272-1293, :1339-1344`).
#[test]
fn coretext_opened_identity_matches_gnu_monospace_width_multiplier() {
    let plemol = neomacs_test_fonts::plemol_jp_console_nf_regular();
    let dejavu = neomacs_test_fonts::dejavu_2_37().mono_regular();
    let catalog =
        test_catalog::TestFontCatalog::from_files(&[plemol, dejavu]).expect("pinned mono fonts");
    let mut service = catalog.metrics_service();

    // DejaVu Sans Mono at 14px: space advance is ~8.4287 -> width_int=8,
    // fractional part > 0. Under MACFONT_SPACING_MONO (multiplier=0), width_frac
    // stays 0 so space lbearing stays 0 (unlike proportional which shifts to -1).
    // GNU 31.1 macos-ns:
    // [[0 0 120 91 8 0 9 8 0 nil] [1 1 32 3 8 0 0 0 0 nil]
    //  [2 2 945 767 8 0 9 8 1 nil] [3 3 106 77 8 0 6 11 3 nil]]
    let dejavu_id = coretext_file_identity(dejavu, 0, None, Vec::new());
    let dv14 = service
        .font_glyph_metrics_in_identity(
            &dejavu_id,
            14.0,
            &['x' as u32, ' ' as u32, 'α' as u32, 'j' as u32],
        )
        .expect("DejaVu Sans Mono 14px");
    assert_glyph(dv14[0], 91, 8.0, 0.0, 9.0, 8.0, 0.0, "DejaVu 14px 'x'");
    assert_glyph(dv14[1], 3, 8.0, 0.0, 0.0, 0.0, 0.0, "DejaVu 14px ' '");
    assert_glyph(dv14[2], 767, 8.0, 0.0, 9.0, 8.0, 1.0, "DejaVu 14px 'α'");
    assert_glyph(dv14[3], 77, 8.0, 0.0, 6.0, 11.0, 3.0, "DejaVu 14px 'j'");

    // PlemolJP Console NF at 15px (spacing=100 MONO): 0.5em space = 7.5 ->
    // space_width=8, 1.0em CJK = 15.0 -> multiplier=2 -> advance=16 (NOT 15)
    // and width_frac=-7 -> origin.x += +0.5 -> lbearing=1, rbearing=15.
    // GNU 31.1 macos-ns:
    // [[0 0 120 91 8 0 8 8 0 nil] [1 1 32 3 8 0 0 0 0 nil]
    //  [2 2 12354 2694 16 1 15 13 1 nil] [3 3 20013 3440 16 1 15 13 2 nil]
    //  [4 4 12288 2657 16 2 14 12 0 nil] [5 5 106 77 8 0 7 11 3 nil]
    //  [6 6 769 367 0 -2 3 12 -8 nil]]
    let plemol_id = coretext_file_identity(plemol, 0, None, Vec::new());
    let pl15 = service
        .font_glyph_metrics_in_identity(
            &plemol_id,
            15.0,
            &[
                'x' as u32,
                ' ' as u32,
                'あ' as u32,
                '中' as u32,
                '\u{3000}' as u32,
                'j' as u32,
                0x0301,
            ],
        )
        .expect("PlemolJP 15px");
    assert_glyph(pl15[0], 91, 8.0, 0.0, 8.0, 8.0, 0.0, "PlemolJP 15px 'x'");
    assert_glyph(pl15[1], 3, 8.0, 0.0, 0.0, 0.0, 0.0, "PlemolJP 15px ' '");
    assert_glyph(
        pl15[2],
        2694,
        16.0,
        1.0,
        15.0,
        13.0,
        1.0,
        "PlemolJP 15px 'あ'",
    );
    assert_glyph(
        pl15[3],
        3440,
        16.0,
        1.0,
        15.0,
        13.0,
        2.0,
        "PlemolJP 15px '中'",
    );
    assert_glyph(
        pl15[4],
        2657,
        16.0,
        2.0,
        14.0,
        12.0,
        0.0,
        "PlemolJP 15px U+3000",
    );
    assert_glyph(pl15[5], 77, 8.0, 0.0, 7.0, 11.0, 3.0, "PlemolJP 15px 'j'");
    assert_glyph(
        pl15[6],
        367,
        0.0,
        -2.0,
        3.0,
        12.0,
        -8.0,
        "PlemolJP 15px U+0301",
    );

    // PlemolJP Console NF at 17px: space 8.5 -> 9, CJK 17.0 -> multiplier=2 -> 18.
    // GNU 31.1 macos-ns:
    // [[0 0 120 91 9 0 9 9 0 nil] [1 1 32 3 9 0 0 0 0 nil]
    //  [2 2 12354 2694 18 1 17 14 1 nil] [3 3 20013 3440 18 1 17 15 2 nil]]
    let pl17 = service
        .font_glyph_metrics_in_identity(
            &plemol_id,
            17.0,
            &['x' as u32, ' ' as u32, 'あ' as u32, '中' as u32],
        )
        .expect("PlemolJP 17px");
    assert_glyph(pl17[0], 91, 9.0, 0.0, 9.0, 9.0, 0.0, "PlemolJP 17px 'x'");
    assert_glyph(pl17[1], 3, 9.0, 0.0, 0.0, 0.0, 0.0, "PlemolJP 17px ' '");
    assert_glyph(
        pl17[2],
        2694,
        18.0,
        1.0,
        17.0,
        14.0,
        1.0,
        "PlemolJP 17px 'あ'",
    );
    assert_glyph(
        pl17[3],
        3440,
        18.0,
        1.0,
        17.0,
        15.0,
        2.0,
        "PlemolJP 17px '中'",
    );
}

/// Verify multi-face `.ttc` resolution matches exact PostScript name (never
/// silently falling back to `ttf_parser` index order) and fails closed on
/// missing/mismatched PostScript names. Expected JP vs SC numbers captured
/// from attested GNU Emacs 31.1 `macos-ns` (`a360712c9d27`) on macmini.
#[test]
fn coretext_opened_identity_resolves_ttc_strictly_by_postscript_name_and_evicts_lru() {
    let ttc = neomacs_test_fonts::noto_sans_cjk_variable();
    let catalog = test_catalog::TestFontCatalog::from_files(&[ttc]).expect("pinned Noto CJK .ttc");
    let mut service = catalog.metrics_service();

    let chars = ['骨' as u32, '直' as u32, '海' as u32];
    let jp_id =
        coretext_file_identity(ttc, 0, Some("NotoSansCJKjp-Regular".to_owned()), Vec::new());
    let sc_id =
        coretext_file_identity(ttc, 0, Some("NotoSansCJKsc-Regular".to_owned()), Vec::new());

    // GNU 31.1 macos-ns on Noto Sans CJK JP 16px:
    // [[0 0 39592 45132 16 0 16 13 2 nil] [1 1 30452 27873 16 0 16 14 2 nil] [2 2 28023 23486 16 0 16 14 2 nil]]
    let jp = service
        .font_glyph_metrics_in_identity(&jp_id, 16.0, &chars)
        .expect("NotoSansCJKjp-Regular in .ttc");
    assert_glyph(jp[0], 45132, 16.0, 0.0, 16.0, 13.0, 2.0, "Noto CJK JP '骨'");
    assert_glyph(jp[1], 27873, 16.0, 0.0, 16.0, 14.0, 2.0, "Noto CJK JP '直'");
    assert_glyph(jp[2], 23486, 16.0, 0.0, 16.0, 14.0, 2.0, "Noto CJK JP '海'");

    // GNU 31.1 macos-ns on Noto Sans CJK SC 16px:
    // [[0 0 39592 45133 16 0 16 13 2 nil] [1 1 30452 27874 16 0 16 14 1 nil] [2 2 28023 23487 16 0 16 14 2 nil]]
    let sc = service
        .font_glyph_metrics_in_identity(&sc_id, 16.0, &chars)
        .expect("NotoSansCJKsc-Regular in .ttc");
    assert_glyph(sc[0], 45133, 16.0, 0.0, 16.0, 13.0, 2.0, "Noto CJK SC '骨'");
    assert_glyph(sc[1], 27874, 16.0, 0.0, 16.0, 14.0, 1.0, "Noto CJK SC '直'");
    assert_glyph(sc[2], 23487, 16.0, 0.0, 16.0, 14.0, 2.0, "Noto CJK SC '海'");

    // Multi-face .ttc without PostScript name or with nonexistent PostScript name must fail closed.
    let ttc_no_ps = coretext_file_identity(ttc, 0, None, Vec::new());
    assert!(
        service
            .font_glyph_metrics_in_identity(&ttc_no_ps, 16.0, &chars)
            .is_err(),
        "multi-face .ttc without PostScript name must fail closed"
    );
    let ttc_bad_ps = coretext_file_identity(
        ttc,
        0,
        Some("NotoSansCJK-DefinitelyMissing".to_owned()),
        Vec::new(),
    );
    assert!(
        service
            .font_glyph_metrics_in_identity(&ttc_bad_ps, 16.0, &chars)
            .is_err(),
        "multi-face .ttc with unknown PostScript name must fail closed rather than falling back by index"
    );

    // LRU eviction: cap is 32 sized faces; opening 33 distinct sizes evicts the oldest.
    let dejavu = neomacs_test_fonts::dejavu_2_37().mono_regular();
    let dv_id = coretext_file_identity(dejavu, 0, None, Vec::new());
    service.clear_local_caches();
    let before = exact_coretext_face_opens();
    for size in 10..42 {
        service
            .font_glyph_metrics_in_identity(&dv_id, size as f32, &['x' as u32])
            .expect("fill 32-entry LRU");
    }
    assert_eq!(exact_coretext_face_opens() - before, 32);
    // Size 11..41 are in the cache; adding size 42 evicts size 10.
    service
        .font_glyph_metrics_in_identity(&dv_id, 42.0, &['x' as u32])
        .expect("33rd distinct size triggers LRU eviction");
    assert_eq!(exact_coretext_face_opens() - before, 33);
    // Size 41 is still cached (no new open).
    service
        .font_glyph_metrics_in_identity(&dv_id, 41.0, &['x' as u32])
        .expect("recent size stays cached");
    assert_eq!(exact_coretext_face_opens() - before, 33);
    // Size 10 was evicted and must re-open.
    service
        .font_glyph_metrics_in_identity(&dv_id, 10.0, &['x' as u32])
        .expect("evicted oldest size re-opens cleanly");
    assert_eq!(exact_coretext_face_opens() - before, 34);
}

/// GNU `src/macfont.m:1290, 1300, 2754, 3229` rounds every macOS glyph advance
/// to integer pixels via `lround` (with monospace multi-cell snapping via
/// `macfont_monospace_width_multiplier`). Layout character widths and emitted
/// simple-copy glyphs must agree with opened CoreText metrics for both
/// monospace and proportional fonts, and non-CoreText file-backed `IntegerPerGlyph`
/// fonts must apply the same integer rounding.
#[test]
fn coretext_layout_and_opened_identity_share_lround_advances() {
    let mut system = FontMetricsService::new();
    for (family, size) in [("Menlo", 13.0_f32), ("Helvetica", 14.0_f32)] {
        let selection = RealizedFaceFontSelection::new(family, 400, false, size);
        let font = system
            .materialized_font_for_realized_face_char('x', selection)
            .unwrap_or_else(|| panic!("system CoreText font {family} must materialize"));
        assert_eq!(font.font.identity.backend, FontBackendKind::CoreText);
        let chars = [' ', 'i', 'W', 'x', 'α'];
        let metrics = system
            .font_glyph_metrics_in_identity(
                &font.font.identity,
                font.font.pixel_size,
                &chars.map(u32::from),
            )
            .expect("opened CoreText metrics");
        for (ch, glyph) in chars.into_iter().zip(metrics) {
            let expected = glyph
                .unwrap_or_else(|| panic!("{family} must cover {ch:?}"))
                .extents
                .advance_px;
            assert_eq!(
                expected,
                expected.round(),
                "{family} {ch:?} advance must be an integer pixel"
            );
            assert_eq!(
                system.char_width_for_realized_face(ch, selection),
                expected,
                "{family} layout char width must match opened CoreText metric for {ch:?}"
            );
            assert_eq!(
                system
                    .simple_copy_glyph_for_char(&font, ch)
                    .expect("simple copy glyph")
                    .1,
                expected,
                "{family} simple-copy advance must match opened CoreText metric for {ch:?}"
            );
        }
    }

    // Variable Noto Sans Mono has `post.isFixedPitch = 0` (`ResolvedFontAdvance::IntegerPerGlyph`),
    // so raw swash advance at 16px is 9.6; macOS rounds it via GNU `lround` to 10.0.
    let mut catalog = test_catalog::metrics_service();
    let selection = RealizedFaceFontSelection::new("Noto Sans Mono", 400, false, 16.0);
    let font = catalog
        .materialized_font_for_realized_face_char('a', selection)
        .expect("catalog Noto Sans Mono");
    for ch in [' ', 'a', 'W', '{'] {
        let w = catalog.char_width_for_realized_face(ch, selection);
        assert_eq!(w, 10.0, "Noto Sans Mono 16px {ch:?} must round 9.6 -> 10.0");
        assert_eq!(
            catalog
                .simple_copy_glyph_for_char(&font, ch)
                .expect("catalog simple copy")
                .1,
            10.0,
            "Noto Sans Mono 16px simple-copy {ch:?} must round 9.6 -> 10.0"
        );
    }
}

/// GNU `macfont_shape` (`src/macfont.m:3225-3229`) rounds every shaped glyph
/// advance to integer pixels via `lround(gl->advance)` (or monospace cell
/// multiples). Proportional ligature and non-ASCII runs must have integer
/// `x_advance` on both `shape_run_for_realized_face` and
/// `resolved_glyphs_for_cluster`.
#[test]
fn coretext_shaped_run_uses_lround_integer_advances() {
    let mut system = FontMetricsService::new();
    let selection = RealizedFaceFontSelection::new("Helvetica", 400, false, 13.0);
    let text = "fi fl café—αβγ";
    let shaped = system.shape_run_for_realized_face(text, selection);
    assert!(
        !shaped.is_empty(),
        "Helvetica 13px must produce shaped glyphs for {text:?}"
    );
    for glyph in &shaped {
        assert_eq!(
            glyph.x_advance,
            glyph.x_advance.round(),
            "shaped glyph {:?} in {text:?} must have integer x_advance on macOS",
            glyph
        );
        assert_eq!(
            glyph.position.pen_x,
            glyph.position.pen_x.round(),
            "shaped glyph {:?} in {text:?} must have integer pen_x on macOS",
            glyph
        );
        assert_eq!(
            glyph.x,
            glyph.x.round(),
            "shaped glyph {:?} in {text:?} must have integer painted x on macOS",
            glyph
        );
    }
    let last_shaped = shaped.last().unwrap();
    let total_shaped_advance: f32 = shaped.iter().map(|glyph| glyph.x_advance).sum();
    assert_eq!(
        last_shaped.position.pen_x + last_shaped.x_advance,
        total_shaped_advance,
        "macOS painted pen extent must match sum of rounded advances"
    );
    let (cluster_glyphs, _) = system
        .resolved_glyphs_for_cluster(text, "Helvetica", 400, false, 13.0)
        .expect("resolved cluster for Helvetica");
    assert!(!cluster_glyphs.is_empty());
    for glyph in &cluster_glyphs {
        assert_eq!(
            glyph.x_advance,
            glyph.x_advance.round(),
            "resolved cluster glyph {:?} in {text:?} must have integer x_advance on macOS",
            glyph
        );
        assert_eq!(
            glyph.x,
            glyph.x.round(),
            "resolved cluster glyph {:?} in {text:?} must have integer painted x on macOS",
            glyph
        );
    }

    // Review #21906: 20 glyphs with 2.89px fractional advances must place
    // their pens at 0, 3, 6, ..., 57 (total extent 60px), not 57.8px.
    let mut glyphs: Vec<ShapedGlyph> = (0..20)
        .map(|i| ShapedGlyph {
            font_id: fontdb::ID::dummy(),
            glyph_id: 1,
            x: (i as f32) * 2.89,
            position: ShapedGlyphPosition {
                pen_x: (i as f32) * 2.89,
                offset_x: 0.0,
                offset_y: 0.0,
            },
            y: 0.0,
            x_advance: 2.89,
            cluster_start: i,
            cluster_end: i + 1,
        })
        .collect();
    normalize_shaped_advances(&mut glyphs, &HashMap::default());
    for (i, glyph) in glyphs.iter().enumerate() {
        assert_eq!(glyph.x_advance, 3.0);
        assert_eq!(glyph.position.pen_x, (i as f32) * 3.0);
        assert_eq!(glyph.x, (i as f32) * 3.0);
    }
}
