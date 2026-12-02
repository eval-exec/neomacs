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
