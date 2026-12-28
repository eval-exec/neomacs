use super::*;
use neomacs_display_protocol::font::FontOutlineAsset;

#[test]
fn replay_source_keeps_locator_and_size_capability_consistent() {
    assert_eq!(
        DirectWriteReplaySource::classify(None, FontFaceType::TrueType)
            .expect("URL-less TrueType stream is replayable")
            .size(),
        crate::font_backend::PlatformFontSize::Scalable
    );
    assert!(DirectWriteReplaySource::classify(None, FontFaceType::Bitmap).is_none());

    let file =
        DirectWriteReplaySource::classify(Some("C:/fixture/font.fon".into()), FontFaceType::Bitmap)
            .expect("file-backed bitmap can be classified by the shared materializer");
    assert_eq!(file.size(), crate::font_backend::PlatformFontSize::Unknown);
}

#[test]
fn selected_native_face_replays_from_the_directwrite_stream_without_a_path() {
    let collection = FontCollection::system();
    let (identity, mut candidate) = collection
        .families_iter()
        .find_map(|family| {
            (0..family.get_font_count()).find_map(|index| {
                let identity = native_identity_from_font(&family.font(index).ok()?)?;
                let candidate = font_candidate_from_font(family.font(index).ok()?)?.matched;
                Some((identity, candidate))
            })
        })
        .expect("DirectWrite exposes at least one materializable system font");

    // Force the native-locator path even when this machine's system font has
    // a local URL. The production path reaches the same seam for custom or
    // process fonts whose DirectWrite loader exposes only a stream.
    candidate.identity = identity;
    candidate.locator = PlatformFontCandidateLocator::Native;

    let matched = DirectWriteBackend::default()
        .finalize_match(candidate)
        .expect("selected DirectWrite face can be copied from its loader stream");
    let FontOutlineAsset::Memory(asset) = matched.asset else {
        panic!("native DirectWrite finalization must produce immutable bytes");
    };

    ttf_parser::Face::parse(asset.bytes(), asset.face_index())
        .expect("DirectWrite stream bytes contain the selected collection face");
}

#[test]
fn directwrite_open_by_spec_and_list_entities_open_at_explicit_pixel_size() {
    use crate::font::metrics::FontMetricsService;
    use crate::font::resolver::{FontEntityListConstraints, FontEntityQuery};
    use crate::font_backend::PlatformFontSize;
    use neovm_core::emacs_core::eval::FontSpecSelection;

    let mut svc = FontMetricsService::new();
    let families = svc.list_font_families();
    let family = families
        .iter()
        .find(|name| name.as_str().eq_ignore_ascii_case("Consolas"))
        .or_else(|| families.first())
        .cloned()
        .expect("Windows system collection exposes at least one font family");

    let query = FontEntityQuery::new(Some(family.clone()))
        .with_selection(FontSpecSelection::OpenBySpec)
        .with_weight(400)
        .with_slant(FontSlant::Normal)
        .with_width(FontWidth::Normal)
        .with_selection_size(svc.selection_size(17.0));
    let entity = svc
        .resolve_font_entity(&query)
        .expect("OpenBySpec must resolve an installed DirectWrite family");
    assert_ne!(
        entity.matched.metadata.size,
        PlatformFontSize::Unknown,
        "resolved DirectWrite entity must carry a classified size"
    );
    let opened = svc
        .open_platform_match_font(&entity.matched, 17)
        .expect("open_platform_match_font must open resolved DirectWrite entity at 17px");
    assert_eq!(opened.resolved.identity, entity.matched.identity);
    if entity.matched.metadata.size == PlatformFontSize::Scalable {
        assert_eq!(opened.metrics.pixel_size, 17);
    }

    let list_query = FontEntityQuery::new(Some(family));
    let prefer_constraints = FontEntityListConstraints {
        pixel_size: Some(17),
        ..FontEntityListConstraints::default()
    };
    let listed = svc.list_font_entities(
        &list_query,
        &FontEntityListConstraints::default(),
        Some((&list_query, &prefer_constraints)),
        Some(1),
    );
    assert_eq!(listed.len(), 1);
    assert_ne!(listed[0].matched.metadata.size, PlatformFontSize::Unknown);
    assert!(
        svc.open_platform_match_font(&listed[0].matched, 17)
            .is_some(),
        "listed DirectWrite entity must open at explicit pixel size"
    );
}

#[test]
fn directwrite_find_font_prefers_exact_weight_over_lighter_relaxed_candidate() {
    use crate::font::resolver::{FontEntityQuery, FontResolver};
    use neovm_core::emacs_core::eval::FontSpecSelection;
    use neovm_core::face::FontWeight as FaceFontWeight;

    let backend = DirectWriteBackend::default();
    let multi_weight_family = backend.list_families().into_iter().find_map(|family| {
        let candidates = backend.list_candidates(&FontCandidateQuery {
            scope: FontCandidateScope::Family(family.clone()),
            required: RequiredFontCoverage::Any,
            charset_ranges: Vec::new(),
            any_of_chars: None,
            languages: Vec::new(),
            requested_weight: 400,
            requested_slant: FontSlant::Normal,
            requested_width: FontWidth::Normal,
            direction: TextDirection::LeftToRight,
        });
        let first_gnu = candidates
            .first()
            .and_then(|candidate| candidate.matched.weight())
            .map(|weight| FaceFontWeight::from_css_weight(weight).gnu_numeric())?;
        // Find a family where an exact target weight appears AFTER a distinct
        // candidate still within GNU HAVE_NTGUI's <= 100 relaxed window.
        let target_weight = candidates.iter().skip(1).find_map(|candidate| {
            let weight = candidate.matched.weight()?;
            let gnu = FaceFontWeight::from_css_weight(weight).gnu_numeric();
            (gnu != first_gnu && gnu.abs_diff(first_gnu) <= 100).then_some(weight)
        })?;
        Some((family, target_weight))
    });
    let Some((family, target_weight)) = multi_weight_family else {
        return;
    };

    let resolver = FontResolver::new(Box::new(backend));
    let entity = resolver
        .resolve_entity(
            &FontEntityQuery::new(Some(family.clone()))
                .with_selection(FontSpecSelection::Enumerate)
                .with_weight(target_weight),
        )
        .expect("exact weight in DirectWrite family must resolve");
    assert_eq!(
        entity
            .matched
            .weight()
            .map(|weight| FaceFontWeight::from_css_weight(weight).gnu_numeric()),
        Some(FaceFontWeight::from_css_weight(target_weight).gnu_numeric()),
        "find-font on DirectWrite family {family} must select exact requested weight {target_weight}, not an earlier relaxed candidate"
    );
}

fn regular_face(backend: &DirectWriteBackend, family: &str) -> Option<PlatformFontMatch> {
    let name = FontFamilyName::new(family)?;
    let candidates = backend.list_candidates(&FontCandidateQuery {
        scope: FontCandidateScope::Family(name),
        required: RequiredFontCoverage::Any,
        charset_ranges: Vec::new(),
        any_of_chars: None,
        languages: Vec::new(),
        requested_weight: 400,
        requested_slant: FontSlant::Normal,
        requested_width: FontWidth::Normal,
        direction: TextDirection::LeftToRight,
    });
    let candidate = candidates.into_iter().find(|candidate| {
        candidate.matched.weight() == Some(400) && !candidate.matched.slant().is_italic()
    })?;
    backend.finalize_match(candidate.matched)
}

fn assert_cell_omits_external_leading(
    backend: &DirectWriteBackend,
    matched: &PlatformFontMatch,
    pixel_size: f32,
) {
    let tm = read_gdi_text_metric(matched, pixel_size).unwrap_or_else(|| {
        panic!(
            "GDI TEXTMETRIC for {} at {pixel_size}",
            matched.metadata.family
        )
    });
    let cell = backend
        .cell_metrics(matched, pixel_size)
        .unwrap_or_else(|| panic!("cell for {} at {pixel_size}", matched.metadata.family));
    let opened = pixel_size.round().max(1.0) as u32;
    assert_eq!(cell, tm.cell(opened), "{}", matched.metadata.family);
    assert_eq!(cell.height, tm.ascent.saturating_add(tm.descent));
    assert_eq!(cell.average_width, tm.ave_char_width);
    assert_eq!(cell.space_width, tm.ave_char_width);
    assert_eq!(cell.max_width, tm.max_char_width);
    if tm.external_leading != 0 {
        assert_ne!(
            cell.height,
            tm.ascent
                .saturating_add(tm.descent)
                .saturating_add(tm.external_leading),
            "{} external leading {} must not enter the cell",
            matched.metadata.family,
            tm.external_leading
        );
    }
}

#[test]
fn courier_new_cell_follows_gdi_text_metric_and_gnu_96dpi_height() {
    use crate::font::frame_metrics::FrameFontDomain;
    use crate::font::metrics::{FontMetricsService, FrameCellGeometry};
    use crate::font::resolver::FontEntityQuery;
    use neovm_core::emacs_core::eval::FontSpecSelection;

    let backend = DirectWriteBackend::default();
    let matched = regular_face(&backend, "Courier New").expect("Courier New is a Windows face");
    assert_cell_omits_external_leading(&backend, &matched, 13.0);
    let dpi = screen_log_pixels_y();
    let cell = backend
        .cell_metrics(&matched, 13.0)
        .expect("Courier New cell");
    if dpi == 96 {
        assert_eq!(
            cell.height, 16,
            "Courier New-10 at 96 DPI is the official GNU 31.1 Windows cell (not the pinned oracle); dpi={dpi} cell={cell:?}"
        );
    }

    let mut svc = FontMetricsService::new();
    let family = FontFamilyName::new("Courier New").expect("family");
    let query = FontEntityQuery::new(Some(family))
        .with_selection(FontSpecSelection::OpenBySpec)
        .with_weight(400)
        .with_slant(FontSlant::Normal)
        .with_width(FontWidth::Normal);
    let opened = svc
        .open_font_entity(&query, 13)
        .expect("font-info opens Courier New");
    assert_eq!(opened.metrics.height, cell.height);
    assert_eq!(opened.metrics.ascent, cell.ascent);
    assert_eq!(opened.metrics.descent, cell.descent);
    assert_eq!(opened.metrics.average_width, cell.average_width);
    assert_eq!(opened.metrics.space_width, cell.space_width);
    assert_eq!(opened.metrics.max_width, cell.max_width);

    let selected = svc
        .select_font_for_char('M', "Courier New", 400, false, 13.0)
        .expect("startup selection");
    assert_eq!(selected.metrics.height, cell.height);
    assert_eq!(selected.metrics.average_width, cell.average_width);

    let FrameCellGeometry::Graphic(geometry) = svc.frame_cell_geometry(
        "Courier New",
        400,
        false,
        13.0,
        FrameFontDomain::for_frame(true, 13.0),
    ) else {
        panic!("Courier New frame cell must be graphic");
    };
    assert_eq!(geometry.metrics.line_height, cell.height as f32);
    assert_eq!(geometry.metrics.ascent, cell.ascent as f32);
    assert_eq!(geometry.metrics.descent, cell.descent as f32);
}

#[test]
fn a_face_with_external_leading_keeps_gdi_cell_height() {
    let backend = DirectWriteBackend::default();
    let preferred = [
        "Segoe UI",
        "Calibri",
        "Cambria",
        "Tahoma",
        "Verdana",
        "Georgia",
        "Arial",
        "Times New Roman",
        "Comic Sans MS",
        "Trebuchet MS",
        "Palatino Linotype",
        "Microsoft Sans Serif",
        "Microsoft YaHei",
        "SimSun",
        "NSimSun",
        "MingLiU",
        "MS Gothic",
        "MS Mincho",
        "Malgun Gothic",
        "Yu Gothic",
        "Consolas",
        "Courier",
    ];
    let sizes = [10.0, 12.0, 13.0, 16.0, 18.0, 20.0, 24.0, 32.0, 36.0, 48.0];
    let mut families: Vec<String> = preferred.iter().map(|name| (*name).to_owned()).collect();
    for family in backend.list_families().into_iter().take(40) {
        let name = family.as_str().to_owned();
        if !families
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&name))
        {
            families.push(name);
        }
    }
    for family in &families {
        let Some(matched) = regular_face(&backend, family) else {
            continue;
        };
        for size in sizes {
            let Some(tm) = read_gdi_text_metric(&matched, size) else {
                continue;
            };
            if tm.external_leading >= 2 {
                assert_cell_omits_external_leading(&backend, &matched, size);
                return;
            }
        }
    }
    panic!("no installed DirectWrite face reported tmExternalLeading >= 2");
}

fn assert_family_is_gdi_logfont(matched: &PlatformFontMatch) {
    let font = super::find_font(matched.family(), &matched.identity)
        .or_else(|| {
            FontCollection::system()
                .font_family_by_name(matched.family())
                .ok()
                .flatten()
                .and_then(|family| {
                    (0..family.get_font_count())
                        .filter_map(|index| family.font(index).ok())
                        .find(|font| super::gdi_face_name_is(font, matched.family()))
                })
        })
        .unwrap_or_else(|| {
            panic!(
                "DirectWrite face for GDI family {}",
                matched.metadata.family
            )
        });
    let gdi_name = super::cell_metrics::gdi_family_name(&font)
        .unwrap_or_else(|| panic!("ConvertFontToLOGFONT for {}", matched.metadata.family));
    assert_eq!(
        matched.metadata.family, gdi_name,
        "font-get :family must be LOGFONT lfFaceName"
    );
    let localized = font.family_name();
    if localized != gdi_name {
        assert_ne!(matched.metadata.family, localized);
    }
}

/// Installed CJK faces must keep the GDI cell. A localized DirectWrite family
/// name must not make `read_gdi_text_metric` return `None`.
#[test]
fn installed_cjk_faces_keep_gdi_cell_and_logfont_family() {
    use crate::font::metrics::FontMetricsService;

    let backend = DirectWriteBackend::default();
    let families = [
        "SimSun",
        "Microsoft YaHei",
        "MS Gothic",
        "LXGW WenKai Mono GB",
    ];
    let mut svc = FontMetricsService::new();
    let mut opened = 0usize;
    for family in families {
        let Some(matched) = regular_face(&backend, family) else {
            continue;
        };
        opened += 1;
        let tm = read_gdi_text_metric(&matched, 13.0).unwrap_or_else(|| {
            panic!("{family} is installed but GDI TEXTMETRIC was refused");
        });
        assert_cell_omits_external_leading(&backend, &matched, 13.0);
        assert_family_is_gdi_logfont(&matched);
        let metrics = svc.font_metrics(&matched.metadata.family, 400, false, 13.0);
        let cell = tm.cell(13);
        assert_eq!(
            metrics.line_height, cell.height as f32,
            "{family} line height"
        );
        assert_eq!(metrics.ascent, cell.ascent as f32, "{family} ascent");
        assert_eq!(metrics.descent, cell.descent as f32, "{family} descent");
        assert_eq!(
            metrics.space_width, cell.space_width as f32,
            "{family} space"
        );
        for ch in ['市', '中', 'あ'] {
            let Ok(measured) =
                svc.font_glyph_metrics_in_identity(&matched.identity, 13.0, &[u32::from(ch)])
            else {
                continue;
            };
            let Some(glyph) = measured.first().and_then(|entry| entry.as_ref()) else {
                continue;
            };
            let width = svc.char_width(ch, &matched.metadata.family, 400, false, 13.0);
            assert_eq!(
                width,
                glyph.extents.advance_px,
                "{family} U+{:04X} layout advance must be the DirectWrite round",
                u32::from(ch)
            );
            let snap = neomacs_display_protocol::font::ResolvedFontAdvance::monospace_cells(
                cell.max_width.max(1) as f32,
            )
            .resolve(glyph.extents.advance_px);
            if (snap - glyph.extents.advance_px).abs() > f32::EPSILON {
                assert_ne!(
                    width,
                    snap,
                    "{family} U+{:04X} must not use the monospace cell snap",
                    u32::from(ch)
                );
            }
        }
    }
    assert!(
        opened > 0,
        "no CJK family opened; this test would otherwise pass having measured nothing"
    );
}

/// `font-info` index 7 is `tmMaxCharWidth` and cell metrics must come from the
/// same GDI-selected file that produces glyph advances and outlines.
///
/// Covers stock Windows 11 `Cascadia Mono`, `SimSun`, `Microsoft YaHei`,
/// `Courier New`, and user-installed `#433` faces when present. Never silently
/// skips an installed face whose GDI TEXTMETRIC was refused.
#[test]
fn realized_and_opened_max_width_is_tm_max_char_width() {
    use crate::font::metrics::FontMetricsService;
    use crate::font::resolver::FontEntityQuery;
    use neovm_core::emacs_core::eval::FontSpecSelection;

    let backend = DirectWriteBackend::default();
    let mut svc = FontMetricsService::new();
    let mut saw_cascadia = false;
    let mut saw_simsun = false;
    for family in [
        "Cascadia Mono",
        "SimSun",
        "Microsoft YaHei",
        "Courier New",
        "LXGW WenKai Mono GB",
        "Maple Mono NF CN",
    ] {
        let Some(matched) = regular_face(&backend, family) else {
            continue;
        };
        let tm = read_gdi_text_metric(&matched, 13.0).unwrap_or_else(|| {
            panic!("{family} is installed but GDI TEXTMETRIC was refused");
        });
        let expected_cell = tm.cell(13);
        let name = FontFamilyName::new(family).expect("family");
        let query = FontEntityQuery::new(Some(name))
            .with_selection(FontSpecSelection::OpenBySpec)
            .with_weight(400)
            .with_slant(FontSlant::Normal)
            .with_width(FontWidth::Normal);
        let opened = svc
            .open_font_entity(&query, 13)
            .unwrap_or_else(|| panic!("{family} font-info open"));
        assert_eq!(opened.metrics, expected_cell, "{family} opened cell");
        assert_eq!(
            opened.entity.matched.identity.file_path, matched.identity.file_path,
            "{family} opened identity must stay on the GDI-authoritative file"
        );
        let selected = svc
            .select_font_for_char('A', family, 400, false, 13.0)
            .unwrap_or_else(|| panic!("{family} realized face"));
        assert_eq!(selected.metrics, expected_cell, "{family} realized cell");
        assert_eq!(
            selected.resolved.identity.file_path, matched.identity.file_path,
            "{family} realized identity must stay on the GDI-authoritative file"
        );
        assert!(
            backend.opened_font_has_char(&matched, 'A'),
            "{family} GDI-authoritative face must cover 'A'"
        );
        let glyph_metrics = svc
            .font_glyph_metrics_in_identity(&matched.identity, 13.0, &[u32::from('A')])
            .unwrap_or_else(|err| panic!("{family} glyph metrics failed: {err}"));
        assert!(
            glyph_metrics
                .first()
                .and_then(|entry| entry.as_ref())
                .is_some(),
            "{family} GDI-authoritative face must measure 'A'"
        );
        if family == "Cascadia Mono" {
            saw_cascadia = true;
        }
        if family == "SimSun" {
            saw_simsun = true;
        }
        if tm.max_char_width > tm.ave_char_width {
            assert_ne!(
                selected.metrics.max_width, selected.metrics.average_width,
                "{family} max-width collapsed onto the average"
            );
        }
    }
    assert!(
        saw_cascadia,
        "Cascadia Mono must be measured; skipping it would hide dual-file GDI refusal"
    );
    assert!(
        saw_simsun,
        "SimSun must be measured; skipping it would hide a refused TEXTMETRIC"
    );
}

#[test]
fn localized_gdi_aliases_preserve_win32_subfamily_boundary() {
    let collection = FontCollection::system();
    let yahei = collection
        .font_family_by_name("Microsoft YaHei")
        .ok()
        .flatten()
        .expect("Microsoft YaHei is installed on Windows");
    let mut saw_regular = false;
    let mut saw_light = false;
    for index in 0..yahei.get_font_count() {
        let Ok(font) = yahei.font(index) else {
            continue;
        };
        let Some(gdi_name) = super::cell_metrics::gdi_family_name(&font) else {
            continue;
        };
        let aliases = super::localized_gdi_aliases_for_font(&font);
        assert!(
            aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(&gdi_name)),
            "Win32 aliases for {gdi_name} must include the GDI face name: {aliases:?}"
        );
        if gdi_name.eq_ignore_ascii_case("Microsoft YaHei") {
            saw_regular = true;
            assert!(
                aliases.iter().any(|alias| alias == "微软雅黑"),
                "Microsoft YaHei aliases must include localized zh-CN name: {aliases:?}"
            );
        } else if gdi_name.eq_ignore_ascii_case("Microsoft YaHei Light") {
            saw_light = true;
            assert!(
                !aliases
                    .iter()
                    .any(|alias| alias.eq_ignore_ascii_case("Microsoft YaHei")),
                "Microsoft YaHei Light aliases must not admit base Microsoft YaHei: {aliases:?}"
            );
        }
    }
    assert!(saw_regular, "Microsoft YaHei regular face must be present");
    assert!(
        saw_light,
        "Microsoft YaHei Light face must be present to verify subfamily boundary"
    );
}

#[test]
fn simsun_and_yahei_queries_keep_the_gdi_face_name() {
    let backend = DirectWriteBackend::default();
    for family in ["SimSun", "Microsoft YaHei"] {
        let name = FontFamilyName::new(family).expect("family name");
        let candidates = backend.list_candidates(&FontCandidateQuery {
            scope: FontCandidateScope::Family(name),
            required: RequiredFontCoverage::Any,
            charset_ranges: Vec::new(),
            any_of_chars: None,
            languages: Vec::new(),
            requested_weight: 400,
            requested_slant: FontSlant::Normal,
            requested_width: FontWidth::Normal,
            direction: TextDirection::LeftToRight,
        });
        assert!(
            !candidates.is_empty(),
            "{family} must yield a GDI face; an empty list would hide the Light-face bug"
        );
        for candidate in &candidates {
            assert!(
                candidate
                    .matched
                    .metadata
                    .family
                    .eq_ignore_ascii_case(family),
                "font-get :family for {family} admitted {}",
                candidate.matched.metadata.family
            );
        }
    }
}

#[test]
fn directwrite_gdi_interop_is_one_factory_for_enumerated_fonts() {
    use std::sync::atomic::Ordering;

    let collection = FontCollection::system();
    let mut seen = 0usize;
    let mut named = 0usize;
    for family in collection.families_iter().take(12) {
        let count = family.get_font_count().min(2);
        for index in 0..count {
            let Ok(font) = family.font(index) else {
                continue;
            };
            seen += 1;
            if super::cell_metrics::gdi_family_name(&font).is_some() {
                named += 1;
            }
        }
    }
    assert!(seen > 1, "enumeration must cover more than one font");
    assert!(named > 0, "ConvertFontToLOGFONT named no enumerated font");
    assert_eq!(
        super::cell_metrics::GDI_INTEROP_FACTORY_CREATES.load(Ordering::SeqCst),
        1,
        "DWriteCreateFactory must run once, not once per enumerated font"
    );
}

#[test]
fn courier_new_family_is_the_gdi_logfont_face_name() {
    let backend = DirectWriteBackend::default();
    let matched = regular_face(&backend, "Courier New").expect("Courier New is a Windows face");
    assert_family_is_gdi_logfont(&matched);
}

#[test]
fn native_fallback_enforces_charset_ranges_and_any_of_chars() {
    let backend = DirectWriteBackend::default();
    let base_family = FontFamilyName::new("Consolas").expect("family name");
    let base_query =
        |charset_ranges: Vec<(u32, u32)>, any_of_chars: Option<Vec<u32>>| FontCandidateQuery {
            scope: FontCandidateScope::NativeFallback {
                base_family: base_family.clone(),
            },
            required: RequiredFontCoverage::Character('A'),
            charset_ranges,
            any_of_chars,
            languages: Vec::new(),
            requested_weight: 400,
            requested_slant: FontSlant::Normal,
            requested_width: FontWidth::Normal,
            direction: TextDirection::LeftToRight,
        };

    let unconstrained = backend.list_candidates(&base_query(Vec::new(), None));
    assert!(
        !unconstrained.is_empty(),
        "DirectWrite native fallback for 'A' must find a system font"
    );

    // An unmapped noncharacter codepoint (U+10FFFD) must reject the fallback
    // candidate when required by `charset_ranges` or `any_of_chars`.
    let impossible_range = backend.list_candidates(&base_query(vec![(0x10_FFFD, 0x10_FFFD)], None));
    assert!(
        impossible_range.is_empty(),
        "NativeFallback must reject candidates failing charset_ranges"
    );

    let impossible_any = backend.list_candidates(&base_query(Vec::new(), Some(vec![0x10_FFFD])));
    assert!(
        impossible_any.is_empty(),
        "NativeFallback must reject candidates failing any_of_chars"
    );

    let empty_any = backend.list_candidates(&base_query(Vec::new(), Some(Vec::new())));
    assert!(
        empty_any.is_empty(),
        "NativeFallback must reject empty any_of_chars"
    );

    let matching_any = backend.list_candidates(&base_query(
        Vec::new(),
        Some(vec![0x10_FFFD, u32::from('A')]),
    ));
    assert!(
        !matching_any.is_empty(),
        "NativeFallback must accept a candidate covering at least one any_of_chars codepoint"
    );
}

fn whole_catalog_families(order: &GdiFamilyOrder) -> Vec<String> {
    let query = FontCandidateQuery {
        scope: FontCandidateScope::All,
        required: RequiredFontCoverage::Any,
        charset_ranges: Vec::new(),
        any_of_chars: None,
        languages: Vec::new(),
        requested_weight: 400,
        requested_slant: FontSlant::Normal,
        requested_width: FontWidth::Normal,
        direction: TextDirection::LeftToRight,
    };
    DirectWriteBackend::default()
        .enumerate_catalog_candidates(CatalogScope::All(order), &query)
        .into_iter()
        .map(|candidate| candidate.matched.family().to_owned())
        .collect()
}

/// GNU's `list_all_matching_fonts` lists a family-less spec family by family
/// in GDI order, and the first entity of the best score wins. DirectWrite's
/// own order changes with the collection object: `GetSystemFontCollection
/// (TRUE)` returns the same faces reordered. The whole-catalog list must
/// follow GDI either way.
#[test]
fn whole_catalog_candidates_follow_gdi_family_order_for_every_collection_object() {
    let order = GdiFamilyOrder::enumerate();
    let system_set = whole_catalog_families(&order);
    assert!(!system_set.is_empty(), "the system collection lists faces");
    let ranks: Vec<_> = system_set.iter().map(|family| order.rank(family)).collect();
    if let Some(window) = ranks.windows(2).find(|pair| pair[0] > pair[1]) {
        panic!("candidates leave GDI family order at {window:?}: {system_set:?}");
    }

    // Swap the factory's collection for its reordered, update-checked one.
    let _ = FontCollection::get_system(true);
    assert_eq!(
        whole_catalog_families(&order),
        system_set,
        "another collection object of the same fonts gives the same order"
    );
}

fn whole_catalog_identity_query() -> FontCandidateQuery {
    FontCandidateQuery {
        scope: FontCandidateScope::All,
        required: RequiredFontCoverage::Any,
        charset_ranges: Vec::new(),
        any_of_chars: None,
        languages: Vec::new(),
        requested_weight: 400,
        requested_slant: FontSlant::Normal,
        requested_width: FontWidth::Normal,
        direction: TextDirection::LeftToRight,
    }
}

/// The direct lookup answers what the whole-catalog walk answers, for
/// every face in the catalog: collection faces, simulated siblings and
/// variable-font instances included.
#[test]
fn identity_lookup_lists_what_the_catalog_walk_lists_for_every_face() {
    let backend = DirectWriteBackend::default();
    let query = whole_catalog_identity_query();
    let catalog = backend.list_candidates(&query);
    assert!(!catalog.is_empty(), "DirectWrite lists system fonts");
    let mut placed = 0;
    for candidate in &catalog {
        let identity = &candidate.matched.identity;
        let walked: Vec<_> = catalog
            .iter()
            .filter(|listed| listed.matched.identity == *identity)
            .cloned()
            .collect();
        assert_eq!(
            backend.list_candidates_for_identity(&query, identity),
            walked,
            "{identity:?}"
        );
        if matches!(
            place_identity(identity),
            IdentityPlacement::Static(Some(_)) | IdentityPlacement::Variable(_)
        ) {
            placed += 1;
        }
    }
    assert!(
        placed * 2 > catalog.len(),
        "DirectWrite placed only {placed} of {} faces",
        catalog.len()
    );
}

/// fontdb reads a font file's name from the directory, DirectWrite from
/// the registry, and the two can differ in case ("Fonts\cour.ttf" against
/// "FONTS\COUR.TTF"); a canonicalized path carries the `\\?\` prefix, and
/// a path built with `/` separators names the same file.
/// Every spelling names one face, and DirectWrite places each without a
/// catalog walk.
#[test]
fn an_identity_spelled_as_the_directory_spells_it_is_placed_directly() {
    let backend = DirectWriteBackend::default();
    let mut query = whole_catalog_identity_query();
    query.scope =
        FontCandidateScope::Family(FontFamilyName::new("Courier New").expect("valid family name"));
    let courier = backend
        .list_candidates(&query)
        .into_iter()
        .find(|candidate| candidate.matched.file_path().is_some())
        .expect("Windows ships Courier New as a font file");
    query.scope = FontCandidateScope::All;
    // DirectWrite can list a simulated sibling with the same file face, so
    // the expectation is what the catalog walk lists for the face.
    let walked: Vec<_> = backend
        .list_candidates(&query)
        .into_iter()
        .filter(|candidate| candidate.matched.identity == courier.matched.identity)
        .collect();
    let path = courier.matched.file_path().expect("file face").to_owned();
    for spelling in [
        path.clone(),
        path.to_lowercase(),
        path.to_uppercase(),
        format!(r"\\?\{path}"),
        path.replace('\\', "/"),
    ] {
        let identity = ResolvedFontIdentity::from_file_with_variations(
            &spelling,
            courier.matched.identity.file_face_index(),
            None,
            courier
                .matched
                .identity
                .variation_coords
                .as_slice()
                .to_vec(),
        );
        assert_eq!(identity, courier.matched.identity, "{spelling}");
        assert!(
            matches!(
                place_identity(&identity),
                IdentityPlacement::Static(Some(_))
            ),
            "DirectWrite did not place {spelling}"
        );
        assert_eq!(
            DirectWriteBackend::default().list_candidates_for_identity(&query, &identity),
            walked,
            "{spelling}"
        );
    }
}

/// A copy of a system font outside the collection is a different file.
/// DirectWrite says so for the static face, and nothing is listed.
#[test]
fn a_face_outside_the_collection_is_absent_without_a_catalog_walk() {
    let backend = DirectWriteBackend::default();
    let mut query = whole_catalog_identity_query();
    query.scope =
        FontCandidateScope::Family(FontFamilyName::new("Courier New").expect("valid family name"));
    let courier = backend
        .list_candidates(&query)
        .into_iter()
        .find_map(|candidate| candidate.matched.file_path().map(str::to_owned))
        .expect("Windows ships Courier New as a font file");
    let copy = RemovedOnDrop(std::env::temp_dir().join(format!(
        "neomacs-copy-of-courier-{}.ttf",
        std::process::id()
    )));
    std::fs::copy(&courier, &copy.0).expect("copy the font file");
    let identity = ResolvedFontIdentity::from_file_with_variations(
        copy.0.to_str().expect("UTF-8 temp path"),
        0,
        None,
        Vec::new(),
    );
    assert!(matches!(
        place_identity(&identity),
        IdentityPlacement::Static(None)
    ));
    query.scope = FontCandidateScope::All;
    assert!(
        backend
            .list_candidates_for_identity(&query, &identity)
            .is_empty()
    );
}

/// A test file removed when the test ends, pass or fail.
struct RemovedOnDrop(PathBuf);

impl Drop for RemovedOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Observing an exact face (`observe_exact_font` with no usable family,
/// `font_has_char_in_identity`) asks for one identity in the whole-catalog
/// scope. That must not build a candidate for every installed font, which
/// cost about 200 ms at Windows startup for 577 fonts.
#[test]
fn an_exact_identity_query_does_not_enumerate_the_whole_catalog() {
    let backend = DirectWriteBackend::default();
    let mut query = FontCandidateQuery {
        scope: FontCandidateScope::Family(
            FontFamilyName::new("Courier New").expect("valid family name"),
        ),
        required: RequiredFontCoverage::Any,
        charset_ranges: Vec::new(),
        any_of_chars: None,
        languages: Vec::new(),
        requested_weight: 400,
        requested_slant: FontSlant::Normal,
        requested_width: FontWidth::Normal,
        direction: TextDirection::LeftToRight,
    };
    let courier = backend
        .list_candidates(&query)
        .into_iter()
        .find(|candidate| candidate.matched.file_path().is_some())
        .expect("Windows ships Courier New as a font file");
    query.scope = FontCandidateScope::All;
    let listed = backend.list_candidates_for_identity(&query, &courier.matched.identity);
    assert!(listed.contains(&courier), "{listed:?}");
    assert!(
        listed
            .iter()
            .all(|candidate| candidate.matched.identity == courier.matched.identity),
        "{listed:?}"
    );
    assert!(
        backend
            .candidate_cache
            .lock()
            .unwrap()
            .get(&CandidateQueryKey::of(&query))
            .is_none(),
        "the identity query enumerated the whole catalog"
    );
}

/// A generation answers each lookup once, found or not. A lookup under
/// another family, or for another PostScript name, is its own question,
/// and a new generation asks again.
#[test]
fn a_font_place_is_located_once_per_catalog_generation() {
    let locates = std::cell::Cell::new(0);
    let locate = |answer: Option<FontPlace>| {
        let locates = &locates;
        move || {
            locates.set(locates.get() + 1);
            answer
        }
    };
    let placed = FontPlace::NamedFamily { font: 2 };
    let identity = ResolvedFontIdentity::from_file("C:/Fonts/probe.ttf", 0, Some("Probe".into()));
    let mut places = FontPlaces::default();

    assert_eq!(
        places.place_or_locate("Probe", &identity, locate(Some(placed))),
        Some(placed)
    );
    assert_eq!(
        places.place_or_locate("Probe", &identity, locate(None)),
        Some(placed)
    );
    assert_eq!(locates.get(), 1, "a found place is remembered");

    let absent = ResolvedFontIdentity::from_file("C:/Fonts/absent.ttf", 0, None);
    assert_eq!(places.place_or_locate("Probe", &absent, locate(None)), None);
    assert_eq!(
        places.place_or_locate("Probe", &absent, locate(Some(placed))),
        None
    );
    assert_eq!(locates.get(), 2, "an absent face is remembered too");

    places.place_or_locate("Other", &identity, locate(None));
    let renamed = ResolvedFontIdentity::from_file("C:/Fonts/probe.ttf", 0, Some("Renamed".into()));
    assert_eq!(
        renamed, identity,
        "identity equality ignores the PostScript name"
    );
    places.place_or_locate("Probe", &renamed, locate(None));
    assert_eq!(locates.get(), 4);

    places.clear();
    places.place_or_locate("Probe", &identity, locate(Some(placed)));
    assert_eq!(locates.get(), 5, "a new generation locates again");
}

/// The backend's remembered font is the font `find_font` finds, and every
/// backend question about one match shares one place.
#[test]
fn the_backend_remembers_the_font_find_font_finds() {
    let mut backend = DirectWriteBackend::default();
    let matched = regular_face(&backend, "Courier New").expect("Courier New is a Windows face");
    let places = |backend: &DirectWriteBackend| backend.font_places.lock().unwrap().len();
    let after_finalize = places(&backend);
    assert!(after_finalize > 0, "finalization located the match");

    backend
        .cell_metrics(&matched, 13.0)
        .expect("Courier New cell");
    backend
        .cell_metrics(&matched, 20.0)
        .expect("Courier New cell");
    backend
        .design_metrics(&matched)
        .expect("Courier New design metrics");
    assert!(backend.opened_font_has_char(&matched, 'M'));
    assert!(
        places(&backend) <= after_finalize + 1,
        "one place for the finalized match"
    );

    let remembered = backend
        .font_of(matched.family(), &matched.identity)
        .expect("the collection holds Courier New");
    let found = find_font(matched.family(), &matched.identity).expect("find_font finds it");
    assert!(font_matches(&remembered, &matched.identity));
    assert_eq!(
        remembered.informational_string(InformationalStringId::PostscriptName),
        found.informational_string(InformationalStringId::PostscriptName)
    );
    assert_eq!(remembered.weight(), found.weight());
    assert_eq!(remembered.simulations(), found.simulations());

    backend.advance_catalog_generation();
    assert_eq!(places(&backend), 0, "a new generation forgets every place");
}

/// GNU 31.1's w32 driver gives no family name an alias, and it was checked
/// against the `windows-w32` oracle. `fixed-pitch`'s family "Monospace"
/// names no GDI face, so its `face-font-family-alternatives` entry makes it
/// Cascadia Code. A w32 generic name such as "sans" or "mono" names no face
/// either, and becomes what an unknown family becomes.
#[test]
fn a_windows_family_is_matched_as_written() {
    use crate::font::policy::CapturedFontFamilyPolicy;
    use crate::font::resolver::FontResolver;
    use crate::font_backend::FontSelectionSize;
    use neomacs_display_protocol::DeviceScale;

    let backend = DirectWriteBackend::default();
    let resolver = FontResolver::new(Box::new(DirectWriteBackend::default()));
    let size = FontSelectionSize::new(13.0, DeviceScale::new(1.0).expect("unit scale"));
    let resolve = |families: &[&str]| {
        resolver
            .resolve_face_policy(
                &CapturedFontFamilyPolicy::Inherited(
                    families.iter().map(|family| (*family).to_owned()).collect(),
                ),
                None,
                400,
                FontSlant::Normal,
                FontWidth::Normal,
                size,
            )
            .map(|matched| matched.family().to_owned())
    };

    // `face-font-family-alternatives` in lisp/faces.el.
    let monospace = [
        "Monospace",
        "Cascadia Code",
        "Lucida Console",
        "courier",
        "fixed",
    ];
    if FontCollection::system()
        .font_family_by_name("Cascadia Code")
        .ok()
        .flatten()
        .is_some()
    {
        assert_eq!(resolve(&monospace).as_deref(), Some("Cascadia Code"));
    }

    let unknown = resolve(&["Neomacs No Such Family"]);
    assert!(unknown.is_some(), "the family-less pass finds a font");
    for generic in [
        "Monospace",
        "monospace",
        "mono",
        "fixed",
        "sans",
        "sans-serif",
        "Sans Serif",
        "serif",
    ] {
        assert_eq!(backend.resolve_family(generic), generic);
        assert_eq!(resolve(&[generic]), unknown, "{generic}");
    }
}

/// Issue #1536: localized Win32 family names (both English `en-US` and
/// localized CJK aliases) and Win32 GDI subfamilies (`Microsoft YaHei Light`,
/// `Segoe UI Semibold`) must resolve to the same installed faces regardless of
/// Windows UI locale, while preserving GDI subfamily boundaries.
#[test]
fn localized_win32_family_aliases_and_subfamilies_match_installed_faces() {
    let backend = DirectWriteBackend::default();
    let list = |family: &str| {
        let name = FontFamilyName::new(family).expect("family name");
        backend.list_candidates(&FontCandidateQuery {
            scope: FontCandidateScope::Family(name),
            required: RequiredFontCoverage::Any,
            charset_ranges: Vec::new(),
            any_of_chars: None,
            languages: Vec::new(),
            requested_weight: 400,
            requested_slant: FontSlant::Normal,
            requested_width: FontWidth::Normal,
            direction: TextDirection::LeftToRight,
        })
    };

    for (english, localized) in [
        ("Microsoft YaHei", "微软雅黑"),
        ("Microsoft YaHei Light", "微软雅黑 Light"),
        ("SimSun", "宋体"),
        ("SimHei", "黑体"),
    ] {
        let en_candidates = list(english);
        let loc_candidates = list(localized);
        assert!(
            !en_candidates.is_empty(),
            "{english} must resolve on stock Windows"
        );
        assert!(
            !loc_candidates.is_empty(),
            "{localized} (localized Win32 alias of {english}) must resolve on Windows"
        );
        let en_ids: Vec<_> = en_candidates
            .iter()
            .map(|candidate| candidate.matched.identity.clone())
            .collect();
        let loc_ids: Vec<_> = loc_candidates
            .iter()
            .map(|candidate| candidate.matched.identity.clone())
            .collect();
        assert_eq!(
            en_ids, loc_ids,
            "{english} and {localized} must resolve to the exact same DirectWrite faces"
        );
    }

    // Subfamily separation: Microsoft YaHei / 微软雅黑 must never admit Light.
    let base_ids: Vec<_> = list("Microsoft YaHei")
        .into_iter()
        .map(|candidate| candidate.matched.identity)
        .collect();
    let light_ids: Vec<_> = list("Microsoft YaHei Light")
        .into_iter()
        .map(|candidate| candidate.matched.identity)
        .collect();
    assert!(
        light_ids.iter().all(|id| !base_ids.contains(id)),
        "base Microsoft YaHei must not admit Microsoft YaHei Light faces"
    );

    // Win32 GDI subfamily absent from DirectWrite's typographic index.
    let semibold = list("Segoe UI Semibold");
    assert!(
        !semibold.is_empty(),
        "Segoe UI Semibold must resolve via Win32 family index"
    );

    // Replacing DirectWrite's system FontCollection before
    // `advance_catalog_generation()` must not apply stale slot indices to the
    // new collection object.
    let _ = FontCollection::get_system(true);
    let refreshed_semibold = backend.fonts_for_win32_family("Segoe UI Semibold");
    assert!(
        !refreshed_semibold.is_empty(),
        "Segoe UI Semibold must still resolve after system FontCollection replacement"
    );
    assert!(
        refreshed_semibold
            .iter()
            .all(|font| super::gdi_face_name_is(font, "Segoe UI Semibold")),
        "every face returned after collection replacement must still belong to Segoe UI Semibold"
    );
}
