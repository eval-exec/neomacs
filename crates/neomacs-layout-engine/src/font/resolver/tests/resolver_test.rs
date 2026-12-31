use super::*;
use crate::font_backend::{
    FontBackend, FontFamilyName, PlatformFontCandidate, PlatformFontCandidateLocator,
    PlatformFontDesignMetrics, PlatformFontMetadata, PlatformFontSize, default_font_backend,
};
use neomacs_display_protocol::font::{FontFileAsset, FontMemoryAsset, ResolvedFontIdentity};
use neomacs_display_protocol::geometry::DeviceScale;
use neovm_core::emacs_core::fontset::StoredFontSize;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

struct CandidateBackend {
    candidates: Vec<FontCandidate>,
}

struct FamilyListingBackend;

struct CatalogGenerationBackend {
    advances: Arc<AtomicUsize>,
}

impl FontBackend for FamilyListingBackend {
    fn kind(&self) -> FontBackendKind {
        FontBackendKind::Fontconfig
    }

    fn list_families(&self) -> Vec<FontFamilyName> {
        ["Zed Sans", "Alpha Mono", "Zed Sans"]
            .into_iter()
            .map(|family| FontFamilyName::new(family).expect("non-empty fixture family"))
            .collect()
    }

    fn resolve_family(&self, family: &str) -> String {
        family.to_string()
    }

    fn family_prefers_monospace(&self, _family: &str) -> bool {
        false
    }

    fn list_candidates(&self, _query: &FontCandidateQuery) -> Vec<FontCandidate> {
        Vec::new()
    }

    fn advance_catalog_generation(&mut self) {}

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }
}

impl FontBackend for CatalogGenerationBackend {
    fn kind(&self) -> FontBackendKind {
        FontBackendKind::CoreText
    }

    fn list_families(&self) -> Vec<FontFamilyName> {
        Vec::new()
    }

    fn resolve_family(&self, family: &str) -> String {
        family.to_owned()
    }

    fn family_prefers_monospace(&self, _family: &str) -> bool {
        false
    }

    fn list_candidates(&self, _query: &FontCandidateQuery) -> Vec<FontCandidate> {
        Vec::new()
    }

    fn advance_catalog_generation(&mut self) {
        self.advances.fetch_add(1, Ordering::Relaxed);
    }

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }
}

#[test]
fn clearing_resolver_caches_advances_the_backend_catalog_generation() {
    let advances = Arc::new(AtomicUsize::new(0));
    let mut resolver = FontResolver::new(Box::new(CatalogGenerationBackend {
        advances: Arc::clone(&advances),
    }));

    resolver.clear_caches();

    assert_eq!(advances.load(Ordering::Relaxed), 1);
}

#[test]
fn family_listing_is_the_backends_frame_listing() {
    // GNU's `Ffont_family_list` keeps a name another frame driver already
    // listed (w32 lists each OpenType face twice), so the resolver neither
    // reorders nor deduplicates the backend's answer.
    let resolver = FontResolver::new(Box::new(FamilyListingBackend));

    assert_eq!(
        resolver.list_families(),
        vec![
            FontFamilyName::new("Zed Sans").expect("fixture family"),
            FontFamilyName::new("Alpha Mono").expect("fixture family"),
            FontFamilyName::new("Zed Sans").expect("fixture family"),
        ]
    );
}

#[test]
fn entity_query_uses_the_active_platform_backend_and_requested_style() {
    let resolver = FontResolver::new(Box::new(CandidateBackend {
        candidates: vec![
            candidate("Fixture Sans", 400, FontSlant::Normal, 0),
            candidate("Fixture Sans", 700, FontSlant::Italic, 0),
        ],
    }));
    let query = FontEntityQuery::new(Some(
        FontFamilyName::new("Fixture Sans").expect("fixture family"),
    ))
    .with_weight(700)
    .with_slant(FontSlant::Italic)
    .with_width(FontWidth::Normal);

    let entity = resolver.resolve_entity(&query).expect("matching entity");

    assert_eq!(entity.matched.family(), "Fixture Sans");
    assert_eq!(entity.matched.weight(), Some(700));
    assert_eq!(entity.matched.slant(), FontSlant::Italic);
    assert_eq!(
        entity.matched.file_path(),
        Some("/fixture/Fixture Sans-700.ttf")
    );
}

#[test]
fn entity_query_rejects_a_different_explicit_width() {
    let resolver = FontResolver::new(Box::new(CandidateBackend {
        candidates: vec![candidate("Fixture Sans", 400, FontSlant::Normal, 0)],
    }));
    let query = FontEntityQuery::new(Some(
        FontFamilyName::new("Fixture Sans").expect("fixture family"),
    ))
    .with_width(FontWidth::Expanded);

    assert!(
        resolver.resolve_entity(&query).is_none(),
        "GNU list-fonts filtering rejects an entity whose explicit width differs"
    );
}

#[test]
fn entity_query_preserves_an_exact_postscript_identity() {
    let mut regular = candidate("Fixture Sans", 400, FontSlant::Normal, 0);
    replace_file_identity(
        &mut regular,
        ResolvedFontIdentity::from_file(
            "/fixture/FixtureSans-Regular.ttf",
            0,
            Some("FixtureSans-Regular".to_owned()),
        ),
    );
    let mut alternate = candidate("Fixture Sans", 400, FontSlant::Normal, 0);
    replace_file_identity(
        &mut alternate,
        ResolvedFontIdentity::from_file(
            "/fixture/FixtureSans-Alternate.ttf",
            0,
            Some("FixtureSans-Alternate".to_owned()),
        ),
    );
    let resolver = FontResolver::new(Box::new(CandidateBackend {
        candidates: vec![regular, alternate],
    }));
    let query = FontEntityQuery::new(Some(
        FontFamilyName::new("Fixture Sans").expect("fixture family"),
    ))
    .with_postscript_name("FixtureSans-Alternate");

    let entity = resolver.resolve_entity(&query).expect("matching entity");

    assert_eq!(
        entity.matched.identity.postscript_name.as_deref(),
        Some("FixtureSans-Alternate")
    );
}

#[test]
fn resolve_entity_filters_by_file_and_foundry_before_tie_breaking() {
    let mut first = candidate("Fixture Sans", 400, FontSlant::Normal, 0);
    first.matched.metadata.foundry = Some("FOO".to_owned());
    replace_file_identity(
        &mut first,
        ResolvedFontIdentity::from_file("/fixture/first.ttf", 0, None),
    );
    let mut second = candidate("Fixture Sans", 400, FontSlant::Normal, 0);
    second.matched.metadata.foundry = Some("BAR".to_owned());
    replace_file_identity(
        &mut second,
        ResolvedFontIdentity::from_file("/fixture/second.ttf", 0, None),
    );
    let resolver = FontResolver::new(Box::new(CandidateBackend {
        candidates: vec![first, second],
    }));

    let by_file = FontEntityQuery::new(Some(
        FontFamilyName::new("Fixture Sans").expect("fixture family"),
    ))
    .with_file("/fixture/second.ttf");
    let matched = resolver.resolve_entity(&by_file).expect("matching file");
    assert_eq!(
        matched.matched.identity.file_path.as_deref(),
        Some("/fixture/second.ttf")
    );

    let by_foundry = FontEntityQuery::new(Some(
        FontFamilyName::new("Fixture Sans").expect("fixture family"),
    ))
    .with_foundry("bar");
    let matched = resolver
        .resolve_entity(&by_foundry)
        .expect("matching foundry");
    assert_eq!(matched.matched.metadata.foundry.as_deref(), Some("BAR"));

    let missing_file = FontEntityQuery::new(Some(
        FontFamilyName::new("Fixture Sans").expect("fixture family"),
    ))
    .with_file("/fixture/missing.ttf");
    assert!(resolver.resolve_entity(&missing_file).is_none());

    // Exact file paths with significant whitespace must match verbatim.
    let mut spaced = candidate("Fixture Sans", 400, FontSlant::Normal, 0);
    replace_file_identity(
        &mut spaced,
        ResolvedFontIdentity::from_file("/fixture/spaced.ttf ", 0, None),
    );
    let spaced_resolver = FontResolver::new(Box::new(CandidateBackend {
        candidates: vec![spaced],
    }));
    let by_spaced = FontEntityQuery::new(Some(
        FontFamilyName::new("Fixture Sans").expect("fixture family"),
    ))
    .with_file("/fixture/spaced.ttf ");
    let matched = spaced_resolver
        .resolve_entity(&by_spaced)
        .expect("matching spaced file path");
    assert_eq!(
        matched.matched.identity.file_path.as_deref(),
        Some("/fixture/spaced.ttf ")
    );
}

#[test]
fn windows_entity_policy_keeps_gnus_relaxed_weight_match() {
    let candidate = candidate("Fixture Sans", 400, FontSlant::Normal, 0);
    let query = FontEntityQuery::new(Some(
        FontFamilyName::new("Fixture Sans").expect("fixture family"),
    ))
    .with_weight(500);

    assert!(!entity_matches_query(
        &candidate,
        &query,
        FontEntityMatchPolicy::Exact,
    ));
    assert!(entity_matches_query(
        &candidate,
        &query,
        FontEntityMatchPolicy::WindowsNtGui,
    ));
}

impl FontBackend for CandidateBackend {
    fn match_font_spec(&self, _query: &FontCandidateQuery) -> crate::font_backend::FontDriverMatch {
        crate::font_backend::FontDriverMatch::Native(self.candidates.first().cloned())
    }

    fn kind(&self) -> FontBackendKind {
        FontBackendKind::Fontconfig
    }

    fn list_families(&self) -> Vec<FontFamilyName> {
        Vec::new()
    }

    fn resolve_family(&self, family: &str) -> String {
        family.to_string()
    }

    fn family_prefers_monospace(&self, _family: &str) -> bool {
        true
    }

    fn list_candidates(&self, _query: &FontCandidateQuery) -> Vec<FontCandidate> {
        self.candidates.clone()
    }

    fn advance_catalog_generation(&mut self) {}

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }
}

#[test]
fn native_driver_match_is_not_rejected_by_enumeration_style_filters() {
    let resolver = FontResolver::new(Box::new(CandidateBackend {
        candidates: vec![
            candidate("Fixture Sans", 400, FontSlant::Normal, 0),
            candidate("Fixture Sans", 700, FontSlant::Italic, 0),
        ],
    }));
    let query = FontEntityQuery::new(FontFamilyName::new("Fixture Sans"))
        .with_weight(700)
        .with_slant(FontSlant::Italic)
        .with_selection(FontSpecSelection::DriverMatch);
    let entity = resolver
        .resolve_entity(&query)
        .expect("native driver winner");
    assert_eq!(entity.matched.weight(), Some(400));
    assert_eq!(entity.matched.slant(), FontSlant::Normal);
    assert_eq!(
        entity.matched.file_path(),
        Some("/fixture/Fixture Sans-400.ttf")
    );
}

fn candidate(family: &str, weight: u16, slant: FontSlant, spacing: i32) -> FontCandidate {
    let path = format!("/fixture/{family}-{weight}.ttf");
    FontCandidate {
        matched: PlatformFontCandidate {
            identity: ResolvedFontIdentity::from_file(&path, 0, None),
            locator: PlatformFontCandidateLocator::File(
                FontFileAsset::new(path, 0).expect("fixture path"),
            ),
            metadata: PlatformFontMetadata {
                foundry: None,
                family: family.to_string(),
                weight: Some(weight),
                slant,
                width: Some(FontWidth::Normal),
                spacing: Some(spacing),
                design_metrics: Some(PlatformFontDesignMetrics::default()),
                size: PlatformFontSize::Scalable,
            },
        },
    }
}

#[test]
fn entity_listing_filters_before_limiting_and_preserves_plural_results() {
    let mut regular = candidate("Fixture Sans", 400, FontSlant::Normal, 100);
    regular.matched.metadata.foundry = Some("SRC".to_owned());
    let mut bold = candidate("Fixture Sans", 700, FontSlant::Normal, 100);
    bold.matched.metadata.foundry = Some("SRC".to_owned());
    let resolver = FontResolver::new(Box::new(ScopedListingBackend {
        candidates: vec![
            candidate("Other Family", 400, FontSlant::Normal, 100),
            regular,
            bold,
        ],
    }));
    let query = FontEntityQuery::new(FontFamilyName::new("fixture sans"));
    let constraints = FontEntityListConstraints {
        foundry: Some("src".to_owned()),
        pixel_size: Some(13),
        average_width: Some(0),
        ..Default::default()
    };
    let listed = resolver.list_entities(&query, &constraints, None, None);
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].matched.weight(), Some(400));
    assert_eq!(listed[1].matched.weight(), Some(700));
    let prefer = query.clone().with_weight(700);
    let preferred =
        resolver.list_entities(&query, &constraints, Some((&prefer, &constraints)), Some(1));
    assert_eq!(preferred.len(), 1);
    assert_eq!(preferred[0].matched.weight(), Some(700));
    assert!(
        resolver
            .list_entities(&query, &constraints, None, Some(0))
            .is_empty()
    );
    for family in ["Missing Family", "Fixture S*", "Fixture S?ns"] {
        assert!(
            resolver
                .list_entities(
                    &FontEntityQuery::new(FontFamilyName::new(family)),
                    &constraints,
                    None,
                    None
                )
                .is_empty()
        );
    }
    let missing_foundry = FontEntityListConstraints {
        foundry: Some("missing".to_owned()),
        ..constraints.clone()
    };
    assert!(
        resolver
            .list_entities(&query, &missing_foundry, None, None)
            .is_empty()
    );
    let all = resolver.list_entities(
        &FontEntityQuery::default(),
        &FontEntityListConstraints::default(),
        None,
        None,
    );
    assert_eq!(all.len(), 3);
}

#[test]
fn primary_weight_selection_uses_gnu_distance_before_discovery_order() {
    // GNU font.c:font_score compares weight-table values, not CSS weights.
    // semi-light=55 is nearer light=50 than regular=80. The CSS distances
    // are both 50, which incorrectly lets the first Regular entity win.
    // Medium=100 likewise prefers regular=80 over semi-bold=180. Distances
    // saturate at 127, so thin=0 ties black=210 with bold=200 in native order.
    for (requested, weights, expected) in [
        (350, [400, 300], 300),
        (500, [600, 400], 400),
        (100, [900, 700], 900),
    ] {
        let resolver = FontResolver::new(Box::new(CandidateBackend {
            candidates: weights
                .into_iter()
                .map(|weight| candidate("Fixture Sans", weight, FontSlant::Normal, 0))
                .collect(),
        }));
        let selected = resolver
            .resolve_primary(
                "Fixture Sans",
                requested,
                FontSlant::Normal,
                FontWidth::Normal,
                selection_size(),
            )
            .expect("available family");
        assert_eq!(selected.weight(), Some(expected), "requested {requested}");
    }
}

fn selection_size() -> FontSelectionSize {
    FontSelectionSize::new(13.0, DeviceScale::new(1.0).expect("unit scale"))
}

fn replace_file_identity(candidate: &mut FontCandidate, identity: ResolvedFontIdentity) {
    candidate.matched.locator = PlatformFontCandidateLocator::File(
        FontFileAsset::from_identity(&identity).expect("file-backed fixture identity"),
    );
    candidate.matched.identity = identity;
}

#[test]
fn candidate_finalization_rejects_an_asset_from_another_identity() {
    let mut file = candidate("Fixture", 400, FontSlant::Normal, 0).matched;
    file.identity = ResolvedFontIdentity::from_file("/fixture/other.ttf", 0, None);
    assert!(file.into_file_match().is_none());

    let mut native = candidate("Fixture", 400, FontSlant::Normal, 0).matched;
    native.identity = ResolvedFontIdentity::from_memory(
        FontBackendKind::CoreText,
        "coretext:fixture".to_owned(),
        0,
        Some("Fixture".to_owned()),
    );
    native.locator = PlatformFontCandidateLocator::Native;
    let wrong_asset = FontMemoryAsset::new("coretext:other", Arc::new(vec![1]), 0)
        .expect("non-empty memory asset");

    assert!(native.into_memory_match(wrong_asset).is_none());
}

#[test]
fn native_candidate_finalization_rejects_another_collection_face() {
    let mut native = candidate("Fixture", 400, FontSlant::Normal, 0).matched;
    native.identity = ResolvedFontIdentity::from_memory(
        FontBackendKind::DirectWrite,
        "directwrite:Fixture".to_owned(),
        3,
        Some("Fixture".to_owned()),
    );
    native.locator = PlatformFontCandidateLocator::Native;
    let wrong_face = FontMemoryAsset::new("directwrite:Fixture", Arc::new(vec![1]), 2)
        .expect("non-empty memory asset");

    assert!(native.into_memory_match(wrong_face).is_none());
}

fn fixed_size_candidate(layout_px: u32) -> FontCandidate {
    let mut candidate = candidate("Fixture", 400, FontSlant::Normal, 100);
    replace_file_identity(
        &mut candidate,
        ResolvedFontIdentity::from_file(&format!("/fixture/Fixture-{layout_px}px.pcf"), 0, None),
    );
    candidate.matched.metadata.size = PlatformFontSize::Fixed {
        device_ppem_26_6: layout_px * 64,
    };
    candidate
}

#[test]
fn fixed_bitmap_entity_selection_and_cache_are_requested_size_aware() {
    let resolver = FontResolver::new(Box::new(CandidateBackend {
        candidates: vec![fixed_size_candidate(13), fixed_size_candidate(26)],
    }));
    let unit_scale = DeviceScale::new(1.0).expect("unit scale");

    let selected_13 = resolver
        .resolve_primary(
            "Fixture",
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            FontSelectionSize::new(13.0, unit_scale),
        )
        .expect("13px candidate");
    let selected_26 = resolver
        .resolve_primary(
            "Fixture",
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            FontSelectionSize::new(26.0, unit_scale),
        )
        .expect("26px candidate");

    assert_eq!(selected_13.file_path(), Some("/fixture/Fixture-13px.pcf"));
    assert_eq!(selected_26.file_path(), Some("/fixture/Fixture-26px.pcf"));
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn unknown_native_size_is_classified_into_concrete_strikes_before_scoring() {
    let path = neomacs_test_fonts::spleen_2_2_0()
        .otb()
        .to_string_lossy()
        .into_owned();
    let mut unknown = candidate("Spleen", 400, FontSlant::Normal, 100);
    replace_file_identity(
        &mut unknown,
        ResolvedFontIdentity::from_file(&path, 0, None),
    );
    unknown.matched.metadata.size = PlatformFontSize::Unknown;
    let resolver = FontResolver::new(Box::new(CandidateBackend {
        candidates: vec![unknown],
    }));

    let selected = resolver
        .resolve_primary(
            "Spleen",
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            FontSelectionSize::new(16.0, DeviceScale::new(1.0).expect("unit device scale")),
        )
        .expect("FreeType strike metadata must complete native discovery");

    assert_eq!(
        selected.metadata.size,
        PlatformFontSize::Fixed {
            device_ppem_26_6: 16 * 64,
        }
    );
}

#[test]
fn fixed_bitmap_entity_more_than_two_x_from_the_request_is_ineligible() {
    let resolver = FontResolver::new(Box::new(CandidateBackend {
        candidates: vec![fixed_size_candidate(13)],
    }));

    assert!(
        resolver
            .resolve_primary(
                "Fixture",
                400,
                FontSlant::Normal,
                FontWidth::Normal,
                FontSelectionSize::new(100.0, DeviceScale::new(1.0).expect("unit scale")),
            )
            .is_none(),
        "GNU rejects fixed entities whose pixel size differs by more than 2x"
    );
}

#[test]
fn fixed_bitmap_size_distance_caps_before_discovery_order_tie_break() {
    let resolver = FontResolver::new(Box::new(CandidateBackend {
        candidates: vec![fixed_size_candidate(200), fixed_size_candidate(164)],
    }));

    let selected = resolver
        .resolve_primary(
            "Fixture",
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            FontSelectionSize::new(100.0, DeviceScale::new(1.0).expect("unit scale")),
        )
        .expect("both candidates are within GNU's inclusive 2x boundary");

    assert_eq!(
        selected.file_path(),
        Some("/fixture/Fixture-200px.pcf"),
        "both doubled integer-pixel distances cap at 127, so the first entity wins"
    );
}

#[test]
fn shared_primary_scoring_prefers_requested_style() {
    let resolver = FontResolver::new(Box::new(CandidateBackend {
        candidates: vec![
            candidate("Fixture", 400, FontSlant::Normal, 100),
            candidate("Fixture", 700, FontSlant::Italic, 100),
        ],
    }));
    let selected = resolver
        .resolve_primary(
            "Fixture",
            700,
            FontSlant::Italic,
            FontWidth::Normal,
            selection_size(),
        )
        .expect("candidate");
    assert_eq!(selected.weight(), Some(700));
    assert_eq!(selected.slant(), FontSlant::Italic);
}

#[test]
fn equal_score_entities_keep_their_own_discovery_order() {
    let mut variable_seed = candidate("Fixture", 800, FontSlant::Italic, 100);
    replace_file_identity(
        &mut variable_seed,
        ResolvedFontIdentity::from_file(
            "/fixture/Fixture[wdth,wght].ttf",
            0x0008_0000,
            Some("Fixture-ExtraBoldItalic".to_string()),
        ),
    );
    let mut static_bold = candidate("Fixture", 700, FontSlant::Italic, 100);
    replace_file_identity(
        &mut static_bold,
        ResolvedFontIdentity::from_file(
            "/fixture/Fixture-BoldItalic.ttf",
            0,
            Some("Fixture-BoldItalic".to_string()),
        ),
    );
    let mut variable_bold = candidate("Fixture", 700, FontSlant::Italic, 100);
    replace_file_identity(
        &mut variable_bold,
        ResolvedFontIdentity::from_file(
            "/fixture/Fixture[wdth,wght].ttf",
            0x0007_0000,
            Some("Fixture-BoldItalic".to_string()),
        ),
    );

    let selected = select_best_candidate(
        vec![variable_seed, static_bold, variable_bold],
        &SelectionRequest {
            weight: 700,
            slant: FontSlant::Italic,
            width: Some(FontWidth::Normal),
            spacing: None,
            prefer_monospace: false,
            queried_family: Some("Fixture"),
            size: selection_size(),
            backend: FontBackendKind::Fontconfig,
            rescale: std::sync::Arc::new(Default::default()),
        },
        EqualScoreTie::Discovery,
        &[],
    )
    .expect("equal-score entity");

    assert_eq!(
        selected.file_path(),
        Some("/fixture/Fixture-BoldItalic.ttf"),
        "GNU scores each entity independently; a variable file's earlier, non-matching instance must not donate its ordinal to a later instance"
    );
}

#[test]
fn character_fallback_prefers_the_requested_face_width() {
    // A collection such as Iosevka lists its Extended face (width 125) before
    // the Regular one. GNU font_select_entity takes the preferred width from
    // the face when the fontset spec leaves it unset, so the face width must
    // decide, not discovery order.
    let collection_face = |index: u32, width: FontWidth| {
        let mut face = candidate("Fixture Mono", 400, FontSlant::Normal, 100);
        face.matched.metadata.width = Some(width);
        replace_file_identity(
            &mut face,
            ResolvedFontIdentity::from_file("/fixture/FixtureMono.ttc", index, None),
        );
        face
    };
    let resolver = FontResolver::new(Box::new(CandidateBackend {
        candidates: vec![
            collection_face(3, FontWidth::Expanded),
            collection_face(0, FontWidth::Normal),
        ],
    }));
    for (requested, expected_index) in [(FontWidth::Normal, 0), (FontWidth::Expanded, 3)] {
        let selected = resolver
            .resolve_for_char(
                "Fixture Mono",
                'α',
                400,
                FontSlant::Normal,
                requested,
                selection_size(),
            )
            .expect("covering collection face");
        assert_eq!(
            (selected.metadata.width, selected.identity.file_face_index()),
            (Some(requested), expected_index),
            "requested {requested:?}"
        );
    }
}

#[test]
fn explicit_fontset_width_beats_the_face_width_on_live_and_frozen_paths() {
    // The face width only fills an unset fontset width.  An explicit
    // `:width' in the fontset spec still wins, on the live path and on the
    // frozen worker path, both on a fresh lookup and on a cache hit.  The
    // Normal face is discovered first, so only scoring can choose Expanded.
    let collection_face = |index: u32, width: FontWidth| {
        let mut face = candidate("Fixture Mono", 400, FontSlant::Normal, 100);
        face.matched.metadata.width = Some(width);
        replace_file_identity(
            &mut face,
            ResolvedFontIdentity::from_file("/fixture/FixtureMono.ttc", index, None),
        );
        face
    };
    let candidates = vec![
        collection_face(0, FontWidth::Normal),
        collection_face(3, FontWidth::Expanded),
    ];
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str(
        "(let ((font-encoding-alist '((\".*\" unicode)))) \
           (set-fontset-font t ?α (font-spec :family \"Fixture Mono\" :width 'expanded \
                                             :registry \"iso10646-1\")))",
    )
    .unwrap();
    let policies =
        FrozenCharacterPolicies::capture(&[("Base Mono", 'α', 400, false, selection_size())], 4096)
            .unwrap();
    let selected_face = |resolver: &FontResolver| {
        resolver
            .resolve_for_char(
                "Base Mono",
                'α',
                400,
                FontSlant::Normal,
                FontWidth::Normal,
                selection_size(),
            )
            .map(|selected| (selected.metadata.width, selected.identity.file_face_index()))
    };
    let expanded = Some((Some(FontWidth::Expanded), 3));

    let live = FontResolver::new(Box::new(CandidateBackend {
        candidates: candidates.clone(),
    }));
    assert_eq!(selected_face(&live), expanded, "live lookup");
    assert_eq!(selected_face(&live), expanded, "live cache hit");
    drop(eval);

    std::thread::spawn(move || {
        let mut frozen = FontResolver::new(Box::new(CandidateBackend { candidates }));
        frozen.install_worker_policy(Arc::new(policies));
        assert_eq!(selected_face(&frozen), expanded, "frozen lookup");
        assert_eq!(selected_face(&frozen), expanded, "frozen cache hit");
        assert!(!frozen.worker_policy_missing());
    })
    .join()
    .unwrap();
}

struct MetricBackend {
    candidates: Vec<FontCandidate>,
    probes: Arc<AtomicUsize>,
}

struct ExactLookupBackend {
    selected: FontCandidate,
    lookups: Arc<AtomicUsize>,
}

impl FontBackend for ExactLookupBackend {
    fn kind(&self) -> FontBackendKind {
        FontBackendKind::CoreText
    }

    fn list_families(&self) -> Vec<FontFamilyName> {
        Vec::new()
    }

    fn resolve_family(&self, family: &str) -> String {
        family.to_owned()
    }

    fn family_prefers_monospace(&self, _family: &str) -> bool {
        false
    }

    fn list_candidates(&self, _query: &FontCandidateQuery) -> Vec<FontCandidate> {
        panic!("exact observation must not use ordinary enumeration")
    }

    fn list_candidates_for_identity(
        &self,
        query: &FontCandidateQuery,
        identity: &ResolvedFontIdentity,
    ) -> Vec<FontCandidate> {
        assert_eq!(*identity, self.selected.matched.identity);
        self.lookups.fetch_add(1, Ordering::Relaxed);
        match query.scope {
            FontCandidateScope::All => vec![self.selected.clone()],
            FontCandidateScope::Family(_) => Vec::new(),
            _ => panic!("unexpected exact-observation scope"),
        }
    }

    fn advance_catalog_generation(&mut self) {}

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }
}

#[test]
fn exact_observation_dispatches_identity_lookup_for_both_scopes() {
    let selected = candidate("Fixture", 400, FontSlant::Normal, 100);
    let identity = selected.matched.identity.clone();
    let lookups = Arc::new(AtomicUsize::new(0));
    let resolver = FontResolver::new(Box::new(ExactLookupBackend {
        selected,
        lookups: Arc::clone(&lookups),
    }));

    let observed = resolver
        .observe_exact_font(&identity, "Synthetic fontdb family")
        .expect("all-font identity lookup finds the selected face");
    assert_eq!(observed.identity, identity);
    assert_eq!(lookups.load(Ordering::Relaxed), 2);
    assert_eq!(
        resolver.observe_exact_font(&identity, "Synthetic fontdb family"),
        Some(observed)
    );
    assert_eq!(
        lookups.load(Ordering::Relaxed),
        2,
        "cache hits skip discovery"
    );
}

impl FontBackend for MetricBackend {
    fn kind(&self) -> FontBackendKind {
        FontBackendKind::CoreText
    }

    fn list_families(&self) -> Vec<FontFamilyName> {
        Vec::new()
    }

    fn resolve_family(&self, family: &str) -> String {
        family.to_string()
    }

    fn family_prefers_monospace(&self, _family: &str) -> bool {
        true
    }

    fn list_candidates(&self, _query: &FontCandidateQuery) -> Vec<FontCandidate> {
        self.candidates.clone()
    }

    fn design_metrics(&self, _matched: &PlatformFontMatch) -> Option<PlatformFontDesignMetrics> {
        self.probes.fetch_add(1, Ordering::Relaxed);
        Some(PlatformFontDesignMetrics {
            units_per_em: 1_000,
            ascent: 800,
            descent: 200,
            line_gap: 0,
            max_advance: 700,
            space_advance: 500,
            average_advance: 600,
        })
    }

    fn advance_catalog_generation(&mut self) {}

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }
}

#[test]
fn native_metrics_are_probed_only_for_the_cached_winner() {
    let probes = Arc::new(AtomicUsize::new(0));
    let mut regular = candidate("Fixture", 400, FontSlant::Normal, 100);
    regular.matched.metadata.design_metrics = None;
    let mut bold = candidate("Fixture", 700, FontSlant::Normal, 100);
    bold.matched.metadata.design_metrics = None;
    let resolver = FontResolver::new(Box::new(MetricBackend {
        candidates: vec![regular, bold],
        probes: Arc::clone(&probes),
    }));

    let first = resolver
        .resolve_primary(
            "Fixture",
            700,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
        )
        .expect("selected winner");
    let second = resolver
        .resolve_primary(
            "Fixture",
            700,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
        )
        .expect("cached winner");

    assert_eq!(first.identity, second.identity);
    assert_eq!(
        default_font_backend()
            .cell_metrics(&first, 20.0)
            .expect("native metrics")
            .ascent,
        16
    );
    assert_eq!(probes.load(Ordering::Relaxed), 1);
}

#[test]
fn native_entity_open_is_completed_with_backend_metrics() {
    let probes = Arc::new(AtomicUsize::new(0));
    let mut candidate = candidate("Fixture", 400, FontSlant::Normal, 100);
    candidate.matched.metadata.design_metrics = None;
    let resolver = FontResolver::new(Box::new(MetricBackend {
        candidates: vec![candidate],
        probes: Arc::clone(&probes),
    }));

    let opened = resolver
        .open_entity(
            &FontEntityQuery::new(Some(
                FontFamilyName::new("Fixture").expect("fixture family"),
            )),
            20,
        )
        .expect("selected entity");

    assert_eq!(opened.metrics.ascent, 16);
    assert_eq!(probes.load(Ordering::Relaxed), 1);
}

#[test]
fn exact_native_observations_are_cached_until_the_catalog_advances() {
    let probes = Arc::new(AtomicUsize::new(0));
    let mut selected = candidate("Fixture", 400, FontSlant::Normal, 100);
    selected.matched.metadata.design_metrics = None;
    let identity = selected.matched.identity.clone();
    let mut resolver = FontResolver::new(Box::new(MetricBackend {
        candidates: vec![selected],
        probes: Arc::clone(&probes),
    }));

    let first = resolver
        .observe_exact_font(&identity, "Fixture")
        .expect("native face");
    let again = resolver
        .observe_exact_font(&identity, "Fixture")
        .expect("cached native face");
    assert_eq!(first, again);
    assert_eq!(
        probes.load(Ordering::Relaxed),
        1,
        "do not reopen on a cache hit"
    );

    resolver.clear_caches();
    let refreshed = resolver
        .observe_exact_font(&identity, "Fixture")
        .expect("fresh native face");
    assert_eq!(refreshed.identity, identity);
    assert_eq!(
        probes.load(Ordering::Relaxed),
        2,
        "catalog refresh reopens the exact face"
    );
}

#[test]
fn an_exact_native_miss_does_not_survive_backend_replacement() {
    let selected = candidate("Fixture", 400, FontSlant::Normal, 100);
    let identity = selected.matched.identity.clone();
    let mut resolver = FontResolver::new(Box::new(CandidateBackend {
        candidates: Vec::new(),
    }));
    assert!(resolver.observe_exact_font(&identity, "Fixture").is_none());
    resolver.replace_backend(Box::new(CandidateBackend {
        candidates: vec![selected],
    }));
    assert_eq!(
        resolver
            .observe_exact_font(&identity, "Fixture")
            .expect("new catalog face")
            .identity,
        identity
    );
}

#[test]
fn captured_character_policy_selects_on_a_thread_without_evaluator_state() {
    let mut spec = StoredFontSpec {
        size: None,
        family: Some(intern("Fixture Sans")),
        registry: None,
        lang: Some(intern("ja")),
        weight: Some(FontWeight::from_css_weight(700)),
        slant: Some(FontSlant::Italic),
        width: Some(FontWidth::Normal),
        otf: None,
        definition: Some(neovm_core::emacs_core::fontset::FontDefinitionMetadata {
            name: intern("test-font"),
            encoding: intern("unicode"),
            repertory: Some(
                neovm_core::emacs_core::fontset::FontRepertory::CharTableRanges(vec![(
                    0x3040, 0x309f,
                )]),
            ),
        }),
        ascii_match: Default::default(),
    };
    let policy = CapturedCharacterPolicy::capture(
        "Base Mono",
        None,
        'あ',
        400,
        FontSlant::Normal,
        FontWidth::Expanded,
        selection_size(),
        &spec,
    );
    let candidates = vec![
        candidate("Fixture Sans", 400, FontSlant::Normal, 0),
        candidate("Fixture Sans", 700, FontSlant::Italic, 0),
    ];
    let resolver = FontResolver::new(Box::new(CandidateBackend {
        candidates: candidates.clone(),
    }));
    let expected = resolver
        .resolve_from_spec(
            "Base Mono",
            'あ',
            true,
            400,
            FontSlant::Normal,
            FontWidth::Expanded,
            selection_size(),
            &spec,
        )
        .expect("live selection");
    spec.family = Some(intern("Changed Family"));
    spec.weight = Some(FontWeight::from_css_weight(400));
    spec.lang = None;
    spec.definition = None;
    drop(spec);
    drop(resolver);

    let selected = std::thread::spawn(move || {
        // No evaluator, obarray binding, or fontset read on this thread.
        assert_eq!(policy.languages, vec!["ja"]);
        assert!(
            policy.charset_ranges.is_empty(),
            "fontset repertory is not native glyph coverage"
        );
        assert_eq!(
            policy
                .families
                .search_order(str::to_owned)
                .map(Option::<String>::from)
                .collect::<Vec<_>>(),
            vec![Some("Fixture Sans".into())]
        );
        let resolver = FontResolver::new(Box::new(CandidateBackend { candidates }));
        resolver
            .resolve_from_policy(&policy, true, CatalogPass::All)
            .expect("captured selection")
    })
    .join()
    .expect("native font selection worker");
    assert_eq!(selected, expected);
    assert_eq!(selected.weight(), Some(700));
    assert_eq!(selected.slant(), FontSlant::Italic);
}

#[test]
fn captured_family_policy_keeps_alias_order_and_fallback_boundary() {
    let families = CapturedFontFamilyPolicy::Inherited(
        ["Alias".into(), "Second".into()].into_iter().collect(),
    );
    let resolve = |family: &str| match family {
        "Alias" => "Native".to_owned(),
        _ => family.to_owned(),
    };
    assert_eq!(
        families
            .search_order(resolve)
            .map(Option::<String>::from)
            .collect::<Vec<_>>(),
        vec![
            Some("Native".into()),
            Some("Alias".into()),
            Some("Second".into()),
            None,
        ]
    );
    assert_eq!(
        CapturedFontFamilyPolicy::Explicit("Alias".into())
            .search_order(resolve)
            .map(Option::<String>::from)
            .collect::<Vec<_>>(),
        vec![Some("Native".into())]
    );
    assert_eq!(
        CapturedFontFamilyPolicy::Inherited(std::iter::empty().collect())
            .search_order(resolve)
            .map(Option::<String>::from)
            .collect::<Vec<_>>(),
        vec![None]
    );
}

#[test]
fn frozen_character_requests_survive_live_policy_mutation_and_reject_unknown_queries() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str("(let ((font-encoding-alist '((\".*\" unicode)))) (set-fontset-font t #x3042 '(\"Fixture Sans\" . \"iso10646-1\")))").unwrap();
    let policies = FrozenCharacterPolicies::capture(
        &[("Base Mono", 'あ', 400, false, selection_size())],
        4096,
    )
    .unwrap();
    let candidates = vec![candidate("Fixture Sans", 400, FontSlant::Normal, 0)];
    let resolver = FontResolver::new(Box::new(CandidateBackend {
        candidates: candidates.clone(),
    }));
    let expected = resolver
        .resolve_for_char(
            "Base Mono",
            'あ',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
        )
        .unwrap();
    eval.eval_str("(set-fontset-font t #x3042 nil)").unwrap();
    drop(eval);
    std::thread::spawn(move || {
        let mut resolver = FontResolver::new(Box::new(CandidateBackend { candidates }));
        resolver.install_worker_policy(Arc::new(policies));
        assert_eq!(
            resolver.resolve_for_char(
                "Base Mono",
                'あ',
                400,
                FontSlant::Normal,
                FontWidth::Normal,
                selection_size()
            ),
            Some(expected)
        );
        assert!(!resolver.worker_policy_missing());
        assert!(
            resolver
                .resolve_for_char(
                    "Base Mono",
                    'い',
                    400,
                    FontSlant::Normal,
                    FontWidth::Normal,
                    selection_size()
                )
                .is_none()
        );
        assert!(resolver.worker_policy_missing());
    })
    .join()
    .unwrap();
}

#[test]
fn frozen_explicit_none_does_not_enable_native_fallback() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str("(set-fontset-font t #x3042 nil)").unwrap();
    let policies = FrozenCharacterPolicies::capture(
        &[("Base Mono", 'あ', 400, false, selection_size())],
        4096,
    )
    .unwrap();
    let mut resolver = FontResolver::new(Box::new(CandidateBackend {
        candidates: vec![candidate("Fixture Sans", 400, FontSlant::Normal, 0)],
    }));
    resolver.install_worker_policy(Arc::new(policies));
    assert!(
        resolver
            .resolve_for_char(
                "Base Mono",
                'あ',
                400,
                FontSlant::Normal,
                FontWidth::Normal,
                selection_size()
            )
            .is_none()
    );
    assert!(!resolver.worker_policy_missing());
}

#[test]
fn coretext_driver_match_opens_thin_only_family_with_noncanonical_weight() {
    // GNU macfont_match uses CoreText's descriptor matcher, separately from
    // font_delete_unmatched's strict list-fonts style filtering. A sole Thin
    // face may report CT weight -0.6 as CSS 150 rather than named Thin's 100.
    let probes = Arc::new(AtomicUsize::new(0));
    let mut thin = candidate("Thin Only Fixture", 150, FontSlant::Normal, 0);
    thin.matched.metadata.design_metrics = None;
    let expected_identity = thin.matched.identity.clone();
    let resolver = FontResolver::new(Box::new(MetricBackend {
        candidates: vec![thin],
        probes: Arc::clone(&probes),
    }));

    for requested_weight in [100, 400] {
        let enumeration = FontEntityQuery::new(FontFamilyName::new("Thin Only Fixture"))
            .with_weight(requested_weight)
            .with_slant(FontSlant::Normal)
            .with_width(FontWidth::Normal);
        if requested_weight == 400 {
            assert!(
                resolver.resolve_entity(&enumeration).is_none(),
                "enumeration rejects a different GNU weight category"
            );
        }

        let opened = resolver
            .open_entity(
                &enumeration.with_selection(FontSpecSelection::DriverMatch),
                20,
            )
            .expect("driver matching opens the family's available Thin face");
        assert_eq!(opened.entity.matched.identity, expected_identity);
        assert_eq!(opened.entity.matched.weight(), Some(150));
        assert_eq!(opened.metrics.ascent, 16);
    }
    assert_eq!(probes.load(Ordering::Relaxed), 2);
}

#[test]
fn entity_enumeration_matches_gnu_weight_category_for_noncanonical_css_weight() {
    let resolver = FontResolver::new(Box::new(MetricBackend {
        candidates: vec![candidate("Thin Only Fixture", 150, FontSlant::Normal, 0)],
        probes: Arc::new(AtomicUsize::new(0)),
    }));
    let query = FontEntityQuery::new(FontFamilyName::new("Thin Only Fixture"))
        .with_weight(100)
        .with_slant(FontSlant::Normal)
        .with_width(FontWidth::Normal);
    let entity = resolver
        .resolve_entity(&query)
        .expect("GNU exact style filtering compares weight-table categories");
    assert_eq!(entity.matched.weight(), Some(150));
    assert_eq!(entity.matched.family(), "Thin Only Fixture");
    assert!(
        resolver.resolve_entity(&query.with_weight(400)).is_none(),
        "Thin remains distinct from Normal during enumeration"
    );
}

#[test]
fn opening_by_spec_keeps_explicit_bold_before_native_regular_fallback() {
    let resolver = FontResolver::new(Box::new(CandidateBackend {
        candidates: vec![
            candidate("Fixture Sans", 400, FontSlant::Normal, 0),
            candidate("Fixture Sans", 700, FontSlant::Normal, 0),
        ],
    }));
    let query = FontEntityQuery::new(FontFamilyName::new("Fixture Sans"))
        .with_weight(700)
        .with_selection(FontSpecSelection::OpenBySpec);
    let opened = resolver.resolve_entity(&query).expect("listed Bold face");
    assert_eq!(opened.matched.weight(), Some(700));
    assert_eq!(
        opened.matched.file_path(),
        Some("/fixture/Fixture Sans-700.ttf")
    );
}

#[test]
fn opening_by_spec_uses_normal_as_preference_without_requiring_normal_face() {
    for weights in [vec![150, 400], vec![150]] {
        let resolver = FontResolver::new(Box::new(MetricBackend {
            candidates: weights
                .iter()
                .map(|weight| candidate("Fixture Sans", *weight, FontSlant::Normal, 0))
                .collect(),
            probes: Arc::new(AtomicUsize::new(0)),
        }));
        let query = FontEntityQuery::new(FontFamilyName::new("Fixture Sans"))
            .with_selection(FontSpecSelection::OpenBySpec);
        let opened = resolver.resolve_entity(&query).expect("available face");
        assert_eq!(
            opened.matched.weight(),
            Some(if weights.contains(&400) { 400 } else { 150 })
        );
    }
}

#[test]
fn opening_by_spec_driver_fallback_replaces_unavailable_explicit_style_with_normal_preference() {
    let resolver = FontResolver::new(Box::new(MetricBackend {
        candidates: vec![
            candidate("Fixture Sans", 700, FontSlant::Normal, 0),
            candidate("Fixture Sans", 400, FontSlant::Normal, 0),
        ],
        probes: Arc::new(AtomicUsize::new(0)),
    }));
    let query = FontEntityQuery::new(FontFamilyName::new("Fixture Sans"))
        .with_weight(900)
        .with_selection(FontSpecSelection::OpenBySpec);
    let opened = resolver.resolve_entity(&query).expect("fallback face");
    assert_eq!(opened.matched.weight(), Some(400));
}

#[path = "worker_family_laziness_test.rs"]
mod worker_family_laziness_test;

// Native catalogs select families and their secondary aliases before shared
// style filtering. The primary display family need not equal the query.
struct ScopedListingBackend {
    candidates: Vec<FontCandidate>,
}
impl FontBackend for ScopedListingBackend {
    fn kind(&self) -> FontBackendKind {
        FontBackendKind::Fontconfig
    }
    fn list_families(&self) -> Vec<FontFamilyName> {
        Vec::new()
    }
    fn resolve_family(&self, family: &str) -> String {
        family.to_owned()
    }
    fn family_prefers_monospace(&self, _: &str) -> bool {
        false
    }
    fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
        self.candidates
            .iter()
            .filter(|candidate| {
                query.scope.queried_family().is_none_or(|family| {
                    candidate.matched.family().eq_ignore_ascii_case(family)
                        || (family == "Fixture Alias"
                            && candidate.matched.family() == "Fixture Sans")
                })
            })
            .cloned()
            .collect()
    }
    fn advance_catalog_generation(&mut self) {}
    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }
}

#[test]
fn entity_listing_accepts_native_family_alias_membership() {
    let resolver = FontResolver::new(Box::new(ScopedListingBackend {
        candidates: vec![candidate("Fixture Sans", 400, FontSlant::Normal, 100)],
    }));
    let listed = resolver.list_entities(
        &FontEntityQuery::new(FontFamilyName::new("Fixture Alias")),
        &FontEntityListConstraints::default(),
        None,
        None,
    );
    assert_eq!(
        listed.len(),
        1,
        "native family aliases retain their catalog match"
    );
    assert_eq!(listed[0].matched.family(), "Fixture Sans");
}

#[test]
fn entity_listing_restricts_the_driver_before_enumeration() {
    let resolver = FontResolver::new(Box::new(ScopedListingBackend {
        candidates: vec![candidate("Fixture Sans", 400, FontSlant::Normal, 100)],
    }));
    let query = FontEntityQuery::new(FontFamilyName::new("Fixture Sans"));
    let actual = FontEntityListConstraints {
        driver: Some(intern("ftcrhb")),
        ..Default::default()
    };
    assert_eq!(resolver.list_entities(&query, &actual, None, None).len(), 1);
    for driver in [
        intern("neomacs-missing-driver"),
        intern("ns"),
        neovm_core::emacs_core::intern::make_uninterned_symbol("ftcrhb"),
    ] {
        let foreign = FontEntityListConstraints {
            driver: Some(driver),
            ..Default::default()
        };
        assert!(
            resolver
                .list_entities(&query, &foreign, None, None)
                .is_empty()
        );
    }
    let listed = resolver.list_entities(&query, &actual, None, None);
    assert_eq!(listed[0].driver, Some(intern("ftcrhb")));
    let ignored_preference = FontEntityListConstraints {
        driver: Some(intern("ns")),
        ..Default::default()
    };
    assert_eq!(
        resolver
            .list_entities(
                &query,
                &FontEntityListConstraints::default(),
                Some((&query, &ignored_preference)),
                None
            )
            .len(),
        1
    );
}

#[test]
fn resolve_entity_enforces_driver_identity_and_reports_gnu_driver_per_backend() {
    struct KindBackend {
        kind: FontBackendKind,
        candidates: Vec<FontCandidate>,
    }

    impl FontBackend for KindBackend {
        fn kind(&self) -> FontBackendKind {
            self.kind
        }
        fn list_families(&self) -> Vec<FontFamilyName> {
            Vec::new()
        }
        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }
        fn family_prefers_monospace(&self, _: &str) -> bool {
            false
        }
        fn list_candidates(&self, _: &FontCandidateQuery) -> Vec<FontCandidate> {
            self.candidates.clone()
        }
        fn advance_catalog_generation(&mut self) {}
        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    for (kind, expected_name, wrong_name) in [
        (FontBackendKind::Fontconfig, "ftcrhb", "mac-ct"),
        (FontBackendKind::CoreText, "mac-ct", "ns"),
        (FontBackendKind::DirectWrite, "harfbuzz", "directwrite"),
    ] {
        let resolver = FontResolver::new(Box::new(KindBackend {
            kind,
            candidates: vec![candidate("Fixture Sans", 400, FontSlant::Normal, 100)],
        }));
        let base_query = FontEntityQuery::new(FontFamilyName::new("Fixture Sans"));
        let unrestricted = resolver
            .resolve_entity(&base_query)
            .expect("unrestricted query resolves");
        assert_eq!(unrestricted.driver, Some(intern(expected_name)));

        let matching = resolver
            .resolve_entity(&base_query.clone().with_driver(intern(expected_name)))
            .expect("matching driver resolves");
        assert_eq!(matching.driver, Some(intern(expected_name)));

        assert!(
            resolver
                .resolve_entity(&base_query.clone().with_driver(intern(wrong_name)))
                .is_none(),
            "{kind:?} must reject foreign driver {wrong_name}"
        );
        assert!(
            resolver
                .resolve_entity(&base_query.clone().with_driver(
                    neovm_core::emacs_core::intern::make_uninterned_symbol(expected_name,)
                ))
                .is_none(),
            "{kind:?} must compare driver symbols by identity (EQ)"
        );
    }
}

#[test]
fn entity_listing_spacing_constraint_accepts_absent_catalog_spacing() {
    let mut proportional = candidate("Fixture Sans", 400, FontSlant::Normal, 0);
    proportional.matched.metadata.spacing = None;
    let resolver = FontResolver::new(Box::new(ScopedListingBackend {
        candidates: vec![proportional],
    }));
    let query = FontEntityQuery::new(FontFamilyName::new("Fixture Sans"));
    for spacing in [0, 100] {
        let constraints = FontEntityListConstraints {
            spacing: Some(spacing),
            ..Default::default()
        };
        let listed = resolver.list_entities(&query, &constraints, None, None);
        assert_eq!(
            listed.len(),
            1,
            "an absent catalog property does not reject the font"
        );
        assert_eq!(listed[0].matched.metadata.spacing, None);
    }
}

#[path = "accepted_listing_review_test.rs"]
mod accepted_listing_review_test;

#[cfg(target_os = "linux")]
#[path = "named_listing_weight_review_test.rs"]
mod named_listing_weight_review_test;

#[test]
fn face_family_preferences_try_foundry_before_relaxing_style() {
    let mut foreign = candidate("Foreign Sans", 400, FontSlant::Normal, 0);
    foreign.matched.metadata.foundry = Some("Other".into());
    let mut preferred = candidate("Preferred Sans", 700, FontSlant::Normal, 0);
    preferred.matched.metadata.foundry = Some("PfEd".into());
    let resolver = FontResolver::new(Box::new(ScopedListingBackend {
        candidates: vec![foreign, preferred],
    }));
    let selected = resolver
        .resolve_face_font(
            "Unavailable Family",
            Some("pfed"),
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
        )
        .expect("unconstrained family pass with the face's foundry preference");
    assert_eq!(selected.family(), "Preferred Sans");
    assert_eq!(selected.weight(), Some(700));
}

#[test]
fn face_family_preferences_relax_foundry_without_a_monospace_bias() {
    let resolver = FontResolver::new(Box::new(ScopedListingBackend {
        candidates: vec![
            candidate("First Sans", 400, FontSlant::Normal, 0),
            candidate("Second Mono", 400, FontSlant::Normal, 100),
        ],
    }));
    for foundry in [None, Some("Unavailable Foundry")] {
        let selected = resolver
            .resolve_face_font(
                "Unavailable Family",
                foundry,
                400,
                FontSlant::Normal,
                FontWidth::Normal,
                selection_size(),
            )
            .expect("all native candidates after relaxing an unavailable foundry");
        assert_eq!(
            selected.family(),
            "First Sans",
            "native order breaks equal style scores"
        );
    }
}

#[test]
fn face_family_alternatives_precede_the_unconstrained_pass() {
    let mut preferred = candidate("Alternative", 700, FontSlant::Normal, 0);
    preferred.matched.metadata.foundry = Some("Other".into());
    let mut unrelated = candidate("Native First", 400, FontSlant::Normal, 100);
    unrelated.matched.metadata.foundry = Some("PfEd".into());
    let resolver = FontResolver::new(Box::new(ScopedListingBackend {
        candidates: vec![unrelated, preferred],
    }));
    let families = CapturedFontFamilyPolicy::Inherited(
        ["Unavailable Family".into(), "Alternative".into()]
            .into_iter()
            .collect(),
    );
    let selected = resolver
        .resolve_face_policy(
            &families,
            Some("PfEd"),
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
        )
        .expect("the named alternative wins after its own foundry relaxation");
    assert_eq!(selected.family(), "Alternative");
}

#[cfg(target_os = "linux")]
#[test]
fn native_open_by_spec_rejects_an_unavailable_family() {
    use crate::font::metrics::test_catalog::TestFontCatalog;
    let service = TestFontCatalog::from_files(&[neomacs_test_fonts::dejavu_2_37().mono_regular()])
        .expect("pinned DejaVu face")
        .to_native_fontconfig()
        .metrics_service();
    for family in ["Unavailable Family Alpha", "Unavailable Family Beta"] {
        let query = FontEntityQuery::new(FontFamilyName::new(family))
            .with_selection(FontSpecSelection::OpenBySpec);
        assert!(
            service.resolve_font_entity(&query).is_none(),
            "FcFontMatch's unrelated fallback is not a mandatory family match"
        );
    }
    let known = FontEntityQuery::new(FontFamilyName::new("DejaVu Sans Mono"))
        .with_selection(FontSpecSelection::OpenBySpec);
    assert!(service.resolve_font_entity(&known).is_some());
}

/// Two equal-score fallbacks whose discovery order flips with the character.
/// GNU `fontset_find_font` reuses an opened font that covers the next character
/// (`src/fontset.c`) before it lists candidates again.
struct TieOrderBackend {
    listings: Arc<AtomicUsize>,
    first: FontCandidate,
    second: FontCandidate,
    first_misses: Vec<char>,
    /// Answer only the unconstrained fallback scope, so the tie is
    /// `EqualScoreTie::Fallback` rather than the named-family discovery tie.
    fallback_only: bool,
}

impl TieOrderBackend {
    fn covers(&self, identity: &ResolvedFontIdentity, ch: char) -> bool {
        if identity == &self.first.matched.identity {
            !self.first_misses.contains(&ch)
        } else if identity == &self.second.matched.identity {
            true
        } else {
            false
        }
    }

    fn covering(&self, ch: char) -> Vec<FontCandidate> {
        // `検` is the reuse-on-tie row. `ア` is the skip row's first character.
        // Every other character lists the second face first, so a fresh search
        // would not pick the face the skip row expects to reuse.
        let lead_with_first = ch == '検' || ch == 'ア';
        let ordered: [&FontCandidate; 2] = if lead_with_first {
            [&self.first, &self.second]
        } else {
            [&self.second, &self.first]
        };
        ordered
            .into_iter()
            .filter(|candidate| self.covers(&candidate.matched.identity, ch))
            .cloned()
            .collect()
    }
}

impl FontBackend for TieOrderBackend {
    fn kind(&self) -> FontBackendKind {
        FontBackendKind::Fontconfig
    }

    fn list_families(&self) -> Vec<FontFamilyName> {
        Vec::new()
    }

    fn resolve_family(&self, family: &str) -> String {
        family.to_owned()
    }

    fn family_prefers_monospace(&self, _family: &str) -> bool {
        false
    }

    fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
        if self.fallback_only && !matches!(query.scope, FontCandidateScope::NativeFallback { .. }) {
            return Vec::new();
        }
        self.listings.fetch_add(1, Ordering::Relaxed);
        query
            .required
            .single_char()
            .map(|ch| self.covering(ch))
            .unwrap_or_default()
    }

    fn list_candidates_for_identity(
        &self,
        query: &FontCandidateQuery,
        identity: &ResolvedFontIdentity,
    ) -> Vec<FontCandidate> {
        let Some(ch) = query.required.single_char() else {
            return Vec::new();
        };
        if !self.covers(identity, ch) {
            return Vec::new();
        }
        self.covering(ch)
            .into_iter()
            .filter(|candidate| candidate.matched.identity == *identity)
            .collect()
    }

    fn advance_catalog_generation(&mut self) {}

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }
}

fn resolve_tie(resolver: &FontResolver, ch: char) -> PlatformFontMatch {
    resolver
        .resolve_for_char(
            "IBM Plex Mono",
            ch,
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
        )
        .unwrap_or_else(|| panic!("fallback for {ch}"))
}

#[test]
fn opened_fallback_is_reused_when_a_later_character_ties() {
    let listings = Arc::new(AtomicUsize::new(0));
    let resolver = FontResolver::new(Box::new(TieOrderBackend {
        listings: Arc::clone(&listings),
        first: candidate("Noto Sans Mono CJK JP", 400, FontSlant::Normal, 0),
        second: candidate("Cica", 400, FontSlant::Normal, 0),
        first_misses: Vec::new(),
        fallback_only: true,
    }));

    let kanji = resolve_tie(&resolver, '検');
    let kana = resolve_tie(&resolver, 'リ');

    assert_eq!(
        kanji.family(),
        "Noto Sans Mono CJK JP",
        "the unconstrained fallback keeps list order; Noto is listed first for this character"
    );
    assert_eq!(
        kana.family(),
        kanji.family(),
        "an opened fallback that covers the next character is reused"
    );
    assert_eq!(
        listings.load(Ordering::Relaxed),
        1,
        "the second character must not list candidates again"
    );
}

#[test]
fn opened_fallback_skips_a_font_that_does_not_cover_the_character() {
    let listings = Arc::new(AtomicUsize::new(0));
    let resolver = FontResolver::new(Box::new(TieOrderBackend {
        listings: Arc::clone(&listings),
        first: candidate("Cica", 400, FontSlant::Normal, 0),
        second: candidate("Noto Sans Mono CJK JP", 400, FontSlant::Normal, 0),
        first_misses: vec!['リ'],
        // The face family must miss. Otherwise the named-family pass selects
        // before reuse, and this row never reaches the opened-font list.
        fallback_only: true,
    }));

    // No fontset is installed. Every character shares the generic fallback
    // group. ア lists Cica first; a fresh search for ピ would list Noto first.
    let kana = resolve_tie(&resolver, 'ア');
    let missing = resolve_tie(&resolver, 'リ');
    let later = resolve_tie(&resolver, 'ピ');

    assert_eq!(kana.family(), "Cica");
    assert_eq!(missing.family(), "Noto Sans Mono CJK JP");
    assert_eq!(
        later.family(),
        kana.family(),
        "a later character uses the first opened font that covers it"
    );
    assert_eq!(listings.load(Ordering::Relaxed), 2);
}

/// The second fallback spec's font covers `検` and `リ`. The first covers
/// only `リ`. GNU moves the found fallback to the front of that group
/// (`src/fontset.c`, the `found:` label), so `リ` must use the second font.
struct FallbackGroupBackend;

impl FontBackend for FallbackGroupBackend {
    fn kind(&self) -> FontBackendKind {
        FontBackendKind::Fontconfig
    }

    fn list_families(&self) -> Vec<FontFamilyName> {
        Vec::new()
    }

    fn resolve_family(&self, family: &str) -> String {
        family.to_owned()
    }

    fn family_prefers_monospace(&self, _family: &str) -> bool {
        false
    }

    fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
        let Some(ch) = query.required.single_char() else {
            return Vec::new();
        };
        let Some(family) = query.scope.queried_family() else {
            return Vec::new();
        };
        let covers = match family {
            "OnlyC2" => ch == 'リ',
            "CoversBoth" => matches!(ch, '検' | 'リ' | 'ア' | 'ピ'),
            "SpecA" | "SpecB" => matches!(ch, 'ア' | 'イ'),
            "SpecC" => ch == 'ウ',
            "CoversSecondOnly" => ch == 'ピ',
            // 検 is listed and then `finalize_match` refuses it. リ opens,
            // so a later character can show whether the failed entry moved.
            "FailsFinalize" => matches!(ch, '検' | 'リ'),
            "AfterFail" => ch == '検',
            "Between" => ch == 'リ',
            // Epoch collision: P and Q both cover リ, and only one of them
            // covers the character that promotes it.
            "EpochP" => matches!(ch, 'ピ' | 'リ'),
            "EpochQ" => matches!(ch, 'リ' | '検'),
            "EpochR" => ch == 'ウ',
            _ => false,
        };
        if !covers {
            return Vec::new();
        }
        // The failed spec opens for リ under a different family so the
        // assertion can see that it stayed behind Between.
        let opened = if family == "FailsFinalize" && ch == 'リ' {
            "FailsThenOpens"
        } else {
            family
        };
        vec![candidate(opened, 400, FontSlant::Normal, 0)]
    }

    fn list_candidates_for_identity(
        &self,
        query: &FontCandidateQuery,
        identity: &ResolvedFontIdentity,
    ) -> Vec<FontCandidate> {
        self.list_candidates(query)
            .into_iter()
            .filter(|candidate| candidate.matched.identity == *identity)
            .collect()
    }

    fn advance_catalog_generation(&mut self) {}

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }

    fn finalize_match(&self, matched: PlatformFontCandidate) -> Option<PlatformFontMatch> {
        if matched.metadata.family == "FailsFinalize" {
            return None;
        }
        matched.into_file_match()
    }
}

fn hold_fontset(script: &str) -> neovm_core::Context {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str(script).expect("fontset script");
    eval
}

fn fallback_family(resolver: &FontResolver, ch: char, weight: u16) -> String {
    resolver
        .resolve_for_char(
            "DejaVu Sans",
            ch,
            weight,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
        )
        .unwrap_or_else(|| panic!("no fallback for {ch}"))
        .family()
        .to_string()
}

#[test]
fn fallback_group_tries_the_last_found_font_first() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str(
        r#"(progn
            (set-fontset-font t nil "OnlyC2")
            (set-fontset-font t nil "CoversBoth" nil 'append))"#,
    )
    .expect("two fallback specs");
    let resolver = FontResolver::new(Box::new(FallbackGroupBackend));
    let resolve = |ch| {
        resolver
            .resolve_for_char(
                "DejaVu Sans",
                ch,
                400,
                FontSlant::Normal,
                FontWidth::Normal,
                selection_size(),
            )
            .unwrap_or_else(|| panic!("fallback for {ch}"))
    };

    let han = resolve('検');
    assert_eq!(
        han.family(),
        "CoversBoth",
        "検 is covered only by the second spec"
    );
    let kana = resolve('リ');
    assert_eq!(
        kana.family(),
        "CoversBoth",
        "the fallback found for 検 moves to the front, so リ uses it, got {}",
        kana.family()
    );
    drop(eval);
}

#[test]
fn fallback_order_is_per_face() {
    let _eval = hold_fontset(
        r#"(progn
            (set-fontset-font t nil "OnlyC2")
            (set-fontset-font t nil "CoversBoth" nil 'append))"#,
    );
    let resolver = FontResolver::new(Box::new(FallbackGroupBackend));
    assert_eq!(fallback_family(&resolver, '検', 400), "CoversBoth");
    assert_eq!(
        fallback_family(&resolver, 'リ', 700),
        "OnlyC2",
        "a heavier face keeps charset order; weight 400's promotion is not its order"
    );
}

#[test]
fn set_fontset_font_resets_the_fallback_order() {
    let mut eval = hold_fontset(
        r#"(progn
            (set-fontset-font t nil "OnlyC2")
            (set-fontset-font t nil "CoversBoth" nil 'append))"#,
    );
    let resolver = FontResolver::new(Box::new(FallbackGroupBackend));
    assert_eq!(fallback_family(&resolver, '検', 400), "CoversBoth");
    eval.eval_str(r#"(set-fontset-font t nil "Unused" nil 'append)"#)
        .expect("generation bump");
    assert_eq!(
        fallback_family(&resolver, 'リ', 400),
        "OnlyC2",
        "set-fontset-font frees the realized order and the new generation starts at charset order"
    );
}

#[test]
fn seen_character_follows_a_later_fallback_move() {
    let _eval = hold_fontset(
        r#"(progn
            (set-fontset-font t nil "OnlyC2")
            (set-fontset-font t nil "CoversBoth" nil 'append))"#,
    );
    let resolver = FontResolver::new(Box::new(FallbackGroupBackend));
    assert_eq!(fallback_family(&resolver, 'リ', 400), "OnlyC2");
    assert_eq!(fallback_family(&resolver, '検', 400), "CoversBoth");
    assert_eq!(
        fallback_family(&resolver, 'リ', 400),
        "CoversBoth",
        "a character resolved before the move follows the new front"
    );
}

fn fontset_family(
    resolver: &FontResolver,
    fontset: crate::font::fallback_order::FaceFontsetId,
    ch: char,
) -> String {
    resolver
        .resolve_character(
            "DejaVu Sans",
            None,
            None,
            ch,
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            fontset,
        )
        .font
        .unwrap_or_else(|| panic!("no fallback for {ch}"))
        .family()
        .to_string()
}

#[test]
fn fallback_order_is_per_realized_fontset() {
    let _eval = hold_fontset(
        r#"(progn
            (set-fontset-font t nil "OnlyC2")
            (set-fontset-font t nil "CoversBoth" nil 'append))"#,
    );
    let resolver = FontResolver::new(Box::new(FallbackGroupBackend));
    let face = crate::font::fallback_order::FaceFontsetId {
        frame: 1,
        face: 1,
        face_epoch: 1,
    };
    assert_eq!(fontset_family(&resolver, face, '検'), "CoversBoth");
    assert_eq!(
        fontset_family(&resolver, face, 'リ'),
        "CoversBoth",
        "検 moves CoversBoth to the front of this realized fontset"
    );
    for other in [
        crate::font::fallback_order::FaceFontsetId {
            frame: 1,
            face: 2,
            face_epoch: 1,
        },
        crate::font::fallback_order::FaceFontsetId {
            frame: 2,
            face: 1,
            face_epoch: 1,
        },
        crate::font::fallback_order::FaceFontsetId {
            frame: 1,
            face: 1,
            face_epoch: 2,
        },
    ] {
        assert_eq!(
            fontset_family(&resolver, other, 'リ'),
            "OnlyC2",
            "another face, frame, or face epoch keeps charset order"
        );
    }
}

#[test]
fn one_fontset_move_does_not_lock_another_fontsets_cached_fallback() {
    let _eval = hold_fontset(
        r#"(progn
            (set-fontset-font t nil "OnlyC2")
            (set-fontset-font t nil "CoversBoth" nil 'append))"#,
    );
    let resolver = FontResolver::new(Box::new(FallbackGroupBackend));
    let face_a = crate::font::fallback_order::FaceFontsetId {
        frame: 1,
        face: 1,
        face_epoch: 1,
    };
    let face_b = crate::font::fallback_order::FaceFontsetId {
        frame: 1,
        face: 2,
        face_epoch: 1,
    };
    assert_eq!(fontset_family(&resolver, face_a, 'リ'), "OnlyC2");
    assert_eq!(fontset_family(&resolver, face_a, 'リ'), "OnlyC2");
    let warm = crate::font::fallback_order::fallback_order_lock_count();
    assert_eq!(fontset_family(&resolver, face_b, '検'), "CoversBoth");
    let moved = crate::font::fallback_order::fallback_order_lock_count();
    assert!(
        moved > warm,
        "the other fontset's first walk takes the order lock"
    );
    assert_eq!(fontset_family(&resolver, face_a, 'リ'), "OnlyC2");
    assert_eq!(
        crate::font::fallback_order::fallback_order_lock_count(),
        moved,
        "a warm fontset keeps its fast path when another fontset moves"
    );
}

#[test]
fn fallback_move_to_front_keeps_the_unmoved_prefix() {
    let _eval = hold_fontset(
        r#"(progn
            (set-fontset-font t nil "SpecA")
            (set-fontset-font t nil "SpecB" nil 'append)
            (set-fontset-font t nil "SpecC" nil 'append))"#,
    );
    let resolver = FontResolver::new(Box::new(FallbackGroupBackend));
    assert_eq!(fallback_family(&resolver, 'ウ', 400), "SpecC");
    assert_eq!(
        fallback_family(&resolver, 'ア', 400),
        "SpecA",
        "moving SpecC to the front keeps SpecA ahead of SpecB (memmove, not a swap)"
    );
}

#[test]
fn specific_group_keeps_charset_order_after_a_later_entry_matches() {
    let _eval = hold_fontset(
        r#"(progn
            (set-fontset-font t '(#x30A2 . #x30D4) "CoversSecondOnly")
            (set-fontset-font t '(#x30A2 . #x30D4) "CoversBoth" nil 'append))"#,
    );
    let resolver = FontResolver::new(Box::new(FallbackGroupBackend));
    assert_eq!(fallback_family(&resolver, 'ア', 400), "CoversBoth");
    assert_eq!(
        fallback_family(&resolver, 'ピ', 400),
        "CoversSecondOnly",
        "the character-specific group stays in charset order"
    );
}

#[test]
fn failed_open_does_not_move_the_fallback_and_tries_the_next() {
    let _eval = hold_fontset(
        r#"(progn
            (set-fontset-font t nil "Between")
            (set-fontset-font t nil "FailsFinalize" nil 'append)
            (set-fontset-font t nil "AfterFail" nil 'append))"#,
    );
    let resolver = FontResolver::new(Box::new(FallbackGroupBackend));
    assert_eq!(
        fallback_family(&resolver, '検', 400),
        "AfterFail",
        "a failed open is skipped and the next entry is tried"
    );
    assert_eq!(
        fallback_family(&resolver, 'リ', 400),
        "Between",
        "the failed entry stays behind Between; only AfterFail moved to the front"
    );
}

#[test]
fn specific_group_tries_the_next_entry_after_a_failed_finalize() {
    let _eval = hold_fontset(
        r#"(progn
            (set-fontset-font t ?検 "FailsFinalize")
            (set-fontset-font t ?検 "AfterFail" nil 'append))"#,
    );
    let resolver = FontResolver::new(Box::new(FallbackGroupBackend));
    assert_eq!(
        fallback_family(&resolver, '検', 400),
        "AfterFail",
        "a failed open in the specific group continues to the next entry"
    );
}

#[test]
fn cached_fallback_misses_when_a_cleared_order_reuses_its_epoch() {
    let _eval = hold_fontset(
        r#"(progn
            (set-fontset-font t nil "EpochP")
            (set-fontset-font t nil "EpochQ" nil 'append)
            (set-fontset-font t nil "EpochR" nil 'append))"#,
    );
    let resolver = FontResolver::new(Box::new(FallbackGroupBackend));
    assert_eq!(fallback_family(&resolver, 'ウ', 400), "EpochR");
    assert_eq!(fallback_family(&resolver, '検', 400), "EpochQ");
    assert_eq!(fallback_family(&resolver, 'リ', 400), "EpochQ");
    crate::font::fallback_order::clear_fallback_orders();
    assert_eq!(fallback_family(&resolver, '検', 400), "EpochQ");
    assert_eq!(fallback_family(&resolver, 'ピ', 400), "EpochP");
    assert_eq!(
        fallback_family(&resolver, 'リ', 400),
        "EpochP",
        "a new history that reaches the same epoch with a different front must not reuse the cached font"
    );
}

#[test]
fn worker_and_main_pick_the_same_fallback_after_different_first_characters() {
    let _eval = hold_fontset(
        r#"(progn
            (set-fontset-font t nil "OnlyC2")
            (set-fontset-font t nil "CoversBoth" nil 'append))"#,
    );
    let policies = FrozenCharacterPolicies::capture(
        &[
            ("DejaVu Sans", '検', 400, false, selection_size()),
            ("DejaVu Sans", 'リ', 400, false, selection_size()),
        ],
        64 * 1024,
    )
    .expect("frozen fontset");
    let main = FontResolver::new(Box::new(FallbackGroupBackend));
    let mut worker = FontResolver::new(Box::new(FallbackGroupBackend));
    worker.install_worker_policy(Arc::new(policies));

    assert_eq!(fallback_family(&main, 'リ', 400), "OnlyC2");
    assert_eq!(fallback_family(&worker, '検', 400), "CoversBoth");
    assert_eq!(
        fallback_family(&worker, 'リ', 400),
        "CoversBoth",
        "the worker applies the same move-to-front as the live walk"
    );
    assert_eq!(
        fallback_family(&main, 'リ', 400),
        "CoversBoth",
        "the worker's promotion is the order the next main resolution uses"
    );
}

#[test]
fn empty_sort_ranks_keep_list_order() {
    let request = equal_score_request();
    let chosen = select_best_candidate(
        vec![
            candidate("Noto Sans CJK JP", 400, FontSlant::Normal, 0),
            candidate("Cica", 400, FontSlant::Normal, 0),
        ],
        &request,
        EqualScoreTie::Fallback,
        &[],
    )
    .expect("list-order tie");
    assert_eq!(
        chosen.family(),
        "Noto Sans CJK JP",
        "with no sort ranks the driver's list order wins, not the family name"
    );
}

#[test]
fn han_without_a_fontset_language_does_not_invent_japanese() {
    assert_eq!(tie_break_language('検'), None);
    assert_eq!(tie_break_language('リ'), Some("ja"));
    assert_eq!(tie_break_language('피'), Some("ko"));
}

fn equal_score_request() -> SelectionRequest<'static> {
    SelectionRequest {
        weight: 400,
        slant: FontSlant::Normal,
        width: Some(FontWidth::Normal),
        spacing: None,
        prefer_monospace: false,
        queried_family: Some("IBM Plex Mono"),
        size: selection_size(),
        backend: FontBackendKind::Fontconfig,
        rescale: std::sync::Arc::new(Default::default()),
    }
}

#[test]
fn equal_score_tie_breaks_by_sort_rank_then_family_name() {
    let request = equal_score_request();
    let by_name = select_best_candidate(
        vec![
            candidate("Noto Sans CJK JP", 400, FontSlant::Normal, 0),
            candidate("Cica", 400, FontSlant::Normal, 0),
        ],
        &request,
        EqualScoreTie::Fallback,
        &[],
    )
    .expect("family-name tie break");
    assert_eq!(
        by_name.family(),
        "Noto Sans CJK JP",
        "with no FcFontSort rank the driver's list order wins"
    );

    let by_rank = select_best_candidate(
        vec![
            candidate("Cica", 400, FontSlant::Normal, 0),
            candidate("Noto Sans CJK JP", 400, FontSlant::Normal, 0),
        ],
        &request,
        EqualScoreTie::Fallback,
        &[Some(1), Some(0)],
    )
    .expect("FcFontSort tie break");
    assert_eq!(
        by_rank.family(),
        "Noto Sans CJK JP",
        "an earlier FcFontSort rank wins over family name and discovery order"
    );

    let mut later_path = candidate("Cica", 400, FontSlant::Normal, 0);
    let mut earlier_path = candidate("Cica", 400, FontSlant::Normal, 0);
    replace_file_identity(
        &mut later_path,
        ResolvedFontIdentity::from_file("/fixture/z.ttf", 0, None),
    );
    replace_file_identity(
        &mut earlier_path,
        ResolvedFontIdentity::from_file("/fixture/a.ttf", 0, None),
    );
    let by_path = select_best_candidate(
        vec![later_path, earlier_path],
        &request,
        EqualScoreTie::Fallback,
        &[Some(0), Some(0)],
    )
    .expect("path tie break");
    assert_eq!(
        by_path.file_path(),
        Some("/fixture/a.ttf"),
        "equal FcFontSort ranks break by file path"
    );
}

struct EntityCachingBackend {
    version: Arc<AtomicUsize>,
    list_calls: Arc<AtomicUsize>,
    match_calls: Arc<AtomicUsize>,
    metric_probes: Arc<AtomicUsize>,
    missing_family: String,
    include_missing_from_version: usize,
}

impl EntityCachingBackend {
    fn make_candidate(&self, family: &str, ascent: u16) -> FontCandidate {
        let mut c = candidate(family, 400, FontSlant::Normal, 0);
        c.matched.metadata.design_metrics = None;
        replace_file_identity(
            &mut c,
            ResolvedFontIdentity::from_file(&format!("/fixture/{family}-v{ascent}.ttf"), 0, None),
        );
        c
    }
}

impl FontBackend for EntityCachingBackend {
    fn kind(&self) -> FontBackendKind {
        FontBackendKind::Fontconfig
    }

    fn list_families(&self) -> Vec<FontFamilyName> {
        Vec::new()
    }

    fn resolve_family(&self, family: &str) -> String {
        family.to_owned()
    }

    fn family_prefers_monospace(&self, _family: &str) -> bool {
        true
    }

    fn list_candidates(&self, _query: &FontCandidateQuery) -> Vec<FontCandidate> {
        self.list_calls.fetch_add(1, Ordering::Relaxed);
        // Empty list forces `OpenBySpec` to fall back to `match_font_spec`,
        // exercising the `FcFontMatch` driver-match seam directly.
        Vec::new()
    }

    fn match_font_spec(&self, query: &FontCandidateQuery) -> crate::font_backend::FontDriverMatch {
        self.match_calls.fetch_add(1, Ordering::Relaxed);
        let version = self.version.load(Ordering::Acquire);
        let family = match &query.scope {
            FontCandidateScope::Family(name) => name.as_str(),
            _ => "Default",
        };
        if family == self.missing_family && version < self.include_missing_from_version {
            return crate::font_backend::FontDriverMatch::Native(None);
        }
        let ascent = 800 + (version as u16) * 50;
        crate::font_backend::FontDriverMatch::Native(Some(self.make_candidate(family, ascent)))
    }

    fn design_metrics(&self, _matched: &PlatformFontMatch) -> Option<PlatformFontDesignMetrics> {
        self.metric_probes.fetch_add(1, Ordering::Relaxed);
        let version = self.version.load(Ordering::Acquire) as i32;
        Some(PlatformFontDesignMetrics {
            units_per_em: 1_000,
            ascent: 800 + version * 50,
            descent: 200,
            line_gap: 0,
            max_advance: 700,
            space_advance: 500,
            average_advance: 600,
        })
    }

    fn advance_catalog_generation(&mut self) {}

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }
}

#[test]
fn resolve_and_open_entity_caches_repeat_queries_and_invalidates_on_catalog_edge() {
    let version = Arc::new(AtomicUsize::new(0));
    let list_calls = Arc::new(AtomicUsize::new(0));
    let match_calls = Arc::new(AtomicUsize::new(0));
    let metric_probes = Arc::new(AtomicUsize::new(0));
    let mut resolver = FontResolver::new(Box::new(EntityCachingBackend {
        version: Arc::clone(&version),
        list_calls: Arc::clone(&list_calls),
        match_calls: Arc::clone(&match_calls),
        metric_probes: Arc::clone(&metric_probes),
        missing_family: "MissingFont".to_owned(),
        include_missing_from_version: 1,
    }));

    let query = FontEntityQuery::new(Some(FontFamilyName::new("TelegaSans").expect("family")))
        .with_selection(FontSpecSelection::OpenBySpec);

    // Repeat the full font-info sequence (resolve_entity + open_entity) 5 times
    // for the same (query, pixel_size): driver match and metric probe must run
    // only ONCE.
    let first_entity = resolver.resolve_entity(&query).expect("first entity");
    let first_opened = resolver.open_entity(&query, 16).expect("first open");
    for _ in 0..4 {
        assert_eq!(resolver.resolve_entity(&query), Some(first_entity.clone()));
        assert_eq!(resolver.open_entity(&query, 16), Some(first_opened.clone()));
    }
    assert_eq!(
        match_calls.load(Ordering::Relaxed),
        1,
        "repeat (query, size) must not re-enter match_font_spec (FcFontMatch)"
    );
    assert_eq!(
        list_calls.load(Ordering::Relaxed),
        1,
        "repeat (query, size) must not re-enter list_candidates"
    );
    assert_eq!(
        metric_probes.load(Ordering::Relaxed),
        1,
        "repeat (query, size) must not re-probe metrics"
    );

    // A second frame with a different pixel_size must NOT receive the 16px metrics.
    let larger = resolver.open_entity(&query, 24).expect("larger open");
    assert_ne!(
        larger.metrics.height, first_opened.metrics.height,
        "different frame pixel size must produce distinct metrics"
    );
    assert_eq!(
        match_calls.load(Ordering::Relaxed),
        1,
        "different size for the same entity reuses cached entity resolution"
    );

    // A catalog-generation edge (clear_service_caches) MUST invalidate both
    // caches so match_font_spec and metric probing re-run and see the new font.
    version.store(1, Ordering::Release);
    resolver.clear_service_caches();
    let refreshed = resolver.open_entity(&query, 16).expect("refreshed open");
    assert_eq!(
        match_calls.load(Ordering::Relaxed),
        2,
        "catalog invalidation must re-enter match_font_spec"
    );
    assert_ne!(
        refreshed.metrics.ascent, first_opened.metrics.ascent,
        "catalog invalidation must observe updated font metrics"
    );
}

#[test]
fn resolve_entity_nonexistent_font_stays_none_until_catalog_adds_it() {
    let version = Arc::new(AtomicUsize::new(0));
    let list_calls = Arc::new(AtomicUsize::new(0));
    let match_calls = Arc::new(AtomicUsize::new(0));
    let metric_probes = Arc::new(AtomicUsize::new(0));
    let mut resolver = FontResolver::new(Box::new(EntityCachingBackend {
        version: Arc::clone(&version),
        list_calls: Arc::clone(&list_calls),
        match_calls: Arc::clone(&match_calls),
        metric_probes: Arc::clone(&metric_probes),
        missing_family: "MissingFont".to_owned(),
        include_missing_from_version: 1,
    }));

    // Warm the cache with a real font first to prove missing fonts never pick
    // up another font's cached answer.
    let present = FontEntityQuery::new(Some(FontFamilyName::new("PresentFont").unwrap()))
        .with_selection(FontSpecSelection::OpenBySpec);
    assert!(resolver.open_entity(&present, 16).is_some());

    let missing = FontEntityQuery::new(Some(FontFamilyName::new("MissingFont").unwrap()))
        .with_selection(FontSpecSelection::OpenBySpec);
    assert!(resolver.resolve_entity(&missing).is_none());
    assert!(resolver.open_entity(&missing, 16).is_none());
    assert!(resolver.resolve_entity(&missing).is_none());
    assert_eq!(
        match_calls.load(Ordering::Relaxed),
        2,
        "negative lookup must stay cached within the same catalog generation"
    );

    // Once the font is installed and catalog invalidates, lookup succeeds.
    version.store(1, Ordering::Release);
    resolver.clear_service_caches();
    let found = resolver
        .open_entity(&missing, 16)
        .expect("newly installed font resolves after catalog invalidation");
    assert_eq!(found.entity.matched.family(), "MissingFont");
    assert_eq!(match_calls.load(Ordering::Relaxed), 3);
}

#[test]
fn entity_and_opened_entity_caches_are_bounded_lru_without_hot_thrash() {
    let make_resolver = || {
        let version = Arc::new(AtomicUsize::new(0));
        let list_calls = Arc::new(AtomicUsize::new(0));
        let match_calls = Arc::new(AtomicUsize::new(0));
        let metric_probes = Arc::new(AtomicUsize::new(0));
        let resolver = FontResolver::new(Box::new(EntityCachingBackend {
            version: Arc::clone(&version),
            list_calls: Arc::clone(&list_calls),
            match_calls: Arc::clone(&match_calls),
            metric_probes: Arc::clone(&metric_probes),
            missing_family: "Never".to_owned(),
            include_missing_from_version: 0,
        }));
        (resolver, match_calls, metric_probes)
    };

    let query_for = |i: usize| {
        FontEntityQuery::new(Some(
            FontFamilyName::new(&format!("Family{i}")).expect("family"),
        ))
        .with_selection(FontSpecSelection::OpenBySpec)
    };

    // 1. `entity_cache` (`resolve_entity`): 580 unique families (> 512 cap),
    // touching `hot` (Family0) at i = 400 (NOT at 512). A clear-all-at-512
    // cache would wipe both `hot` AND untouched survivor `Family100`.
    {
        let (resolver, match_calls, _) = make_resolver();
        let hot = query_for(0);
        let cold = query_for(1);
        let untouched_survivor = query_for(100);
        for i in 0..580 {
            let q = query_for(i);
            assert!(resolver.resolve_entity(&q).is_some());
            if i == 400 {
                assert!(resolver.resolve_entity(&hot).is_some());
            }
        }
        assert_eq!(
            match_calls.load(Ordering::Relaxed),
            580,
            "entity_cache: exact 580 misses across 580 unique families + 1 hot hit"
        );
        assert!(resolver.resolve_entity(&hot).is_some());
        assert_eq!(
            match_calls.load(Ordering::Relaxed),
            580,
            "entity_cache: hot entry refreshed at i=400 must survive 512-entry overflow"
        );
        assert!(resolver.resolve_entity(&untouched_survivor).is_some());
        assert_eq!(
            match_calls.load(Ordering::Relaxed),
            580,
            "entity_cache: untouched survivor Family100 must remain cached (rules out clear-all)"
        );
        assert!(resolver.resolve_entity(&cold).is_some());
        assert_eq!(
            match_calls.load(Ordering::Relaxed),
            581,
            "entity_cache: oldest cold entry Family1 must be evicted and miss"
        );
    }

    // 2. `opened_entity_cache` (`open_entity`): same strict discriminating proof.
    {
        let (resolver, match_calls, metric_probes) = make_resolver();
        let hot = query_for(0);
        let cold = query_for(1);
        let untouched_survivor = query_for(100);
        for i in 0..580 {
            let q = query_for(i);
            assert!(resolver.open_entity(&q, 16).is_some());
            if i == 400 {
                assert!(resolver.open_entity(&hot, 16).is_some());
            }
        }
        assert_eq!(match_calls.load(Ordering::Relaxed), 580);
        assert_eq!(metric_probes.load(Ordering::Relaxed), 580);

        assert!(resolver.open_entity(&hot, 16).is_some());
        assert_eq!(match_calls.load(Ordering::Relaxed), 580);
        assert_eq!(metric_probes.load(Ordering::Relaxed), 580);

        assert!(resolver.open_entity(&untouched_survivor, 16).is_some());
        assert_eq!(
            match_calls.load(Ordering::Relaxed),
            580,
            "opened_entity_cache: untouched survivor Family100 must hit (rules out clear-all)"
        );
        assert_eq!(metric_probes.load(Ordering::Relaxed), 580);

        assert!(resolver.open_entity(&cold, 16).is_some());
        assert_eq!(match_calls.load(Ordering::Relaxed), 581);
        assert_eq!(metric_probes.load(Ordering::Relaxed), 581);
    }

    // 3. `opened_identity_cache` (`open_matched_entity_metrics`): direct
    // eviction/retention proof for the 4,200-call native-handle hot path.
    {
        let (resolver, _, metric_probes) = make_resolver();
        let matched_for = |i: usize| {
            let mut c = candidate(&format!("IdFamily{i}"), 400, FontSlant::Normal, 0);
            c.matched.metadata.design_metrics = None;
            replace_file_identity(
                &mut c,
                ResolvedFontIdentity::from_file(&format!("/fixture/id-{i}.ttf"), 0, None),
            );
            c.matched.into_file_match().expect("file match")
        };
        let hot = matched_for(0);
        let cold = matched_for(1);
        let untouched_survivor = matched_for(100);
        for i in 0..580 {
            let m = matched_for(i);
            assert!(resolver.open_matched_entity_metrics(&m, 16, None).is_some());
            if i == 400 {
                assert!(
                    resolver
                        .open_matched_entity_metrics(&hot, 16, None)
                        .is_some()
                );
            }
        }
        assert_eq!(
            metric_probes.load(Ordering::Relaxed),
            580,
            "opened_identity_cache: exact 580 probes across 580 unique identities + 1 hot hit"
        );
        assert!(
            resolver
                .open_matched_entity_metrics(&hot, 16, None)
                .is_some()
        );
        assert_eq!(
            metric_probes.load(Ordering::Relaxed),
            580,
            "opened_identity_cache: hot identity refreshed at i=400 must survive overflow"
        );
        assert!(
            resolver
                .open_matched_entity_metrics(&untouched_survivor, 16, None)
                .is_some()
        );
        assert_eq!(
            metric_probes.load(Ordering::Relaxed),
            580,
            "opened_identity_cache: untouched survivor id 100 must remain cached (rules out clear-all)"
        );
        assert!(
            resolver
                .open_matched_entity_metrics(&cold, 16, None)
                .is_some()
        );
        assert_eq!(
            metric_probes.load(Ordering::Relaxed),
            581,
            "opened_identity_cache: evicted cold identity 1 must miss and re-probe"
        );
    }
}

#[test]
fn opened_identity_cache_separates_matched_entity_from_standalone_file_probe() {
    // A native entity whose backend supplies `design_metrics` and a standalone
    // `probe_file_entity_metrics` call for the exact same `(file, 0, size, weight)`
    // must NOT alias in `opened_identity_cache` (they compute different formulas).
    let file = neomacs_test_fonts::noto_sans_variable();
    let path = file.to_str().unwrap().to_owned();
    let version = Arc::new(AtomicUsize::new(0));
    let list_calls = Arc::new(AtomicUsize::new(0));
    let match_calls = Arc::new(AtomicUsize::new(0));
    let metric_probes = Arc::new(AtomicUsize::new(0));
    let resolver = FontResolver::new(Box::new(EntityCachingBackend {
        version: Arc::clone(&version),
        list_calls,
        match_calls,
        metric_probes: Arc::clone(&metric_probes),
        missing_family: "Never".to_owned(),
        include_missing_from_version: 0,
    }));

    let mut c = candidate("Noto Sans", 400, FontSlant::Normal, 0);
    c.matched.metadata.design_metrics = Some(PlatformFontDesignMetrics {
        units_per_em: 1_000,
        ascent: 999,
        descent: 111,
        line_gap: 0,
        max_advance: 777,
        space_advance: 333,
        average_advance: 555,
    });
    replace_file_identity(&mut c, ResolvedFontIdentity::from_file(&path, 0, None));
    let matched = c.matched.into_file_match().expect("file match");

    let matched_metrics = resolver
        .open_matched_entity_metrics(&matched, 16, None)
        .expect("matched entity metrics from design_metrics");
    let file_metrics = resolver.probe_file_entity_metrics(&path, 16, None);
    #[cfg(target_os = "linux")]
    {
        let file_metrics = file_metrics.expect("standalone file metrics from FreeType");
        assert_ne!(
            matched_metrics, file_metrics,
            "probe_file_entity_metrics must not receive cached design_metrics from open_matched_entity_metrics"
        );
    }
    #[cfg(not(target_os = "linux"))]
    {
        // Targets without the Fontconfig/FreeType probe return `None` from
        // `probe_file_entity_metrics` (`probe.rs:265-266, 975-982`); receiving
        // `Some(matched_metrics)` would prove cache aliasing.
        assert_eq!(
            file_metrics, None,
            "probe_file_entity_metrics must not receive cached design_metrics from open_matched_entity_metrics"
        );
    }

    // Reverse order: populating `StandaloneFile` first (whether `Some(ft)` on
    // Linux or `None` on macOS/Windows) must never shadow `MatchedEntity`.
    let reverse_resolver = FontResolver::new(Box::new(EntityCachingBackend {
        version: Arc::clone(&version),
        list_calls: Arc::new(AtomicUsize::new(0)),
        match_calls: Arc::new(AtomicUsize::new(0)),
        metric_probes: Arc::new(AtomicUsize::new(0)),
        missing_family: "Never".to_owned(),
        include_missing_from_version: 0,
    }));
    let first_file_metrics = reverse_resolver.probe_file_entity_metrics(&path, 16, None);
    assert_eq!(first_file_metrics, file_metrics);
    let second_matched_metrics = reverse_resolver
        .open_matched_entity_metrics(&matched, 16, None)
        .expect("open_matched_entity_metrics must not receive cached standalone-file entry");
    assert_eq!(second_matched_metrics, matched_metrics);
}

struct DirectWriteFixtureBackend {
    candidates: Vec<FontCandidate>,
}

impl FontBackend for DirectWriteFixtureBackend {
    fn kind(&self) -> FontBackendKind {
        FontBackendKind::DirectWrite
    }

    fn list_families(&self) -> Vec<FontFamilyName> {
        let mut seen = HashSet::default();
        self.candidates
            .iter()
            .filter_map(|candidate| FontFamilyName::new(candidate.matched.family()))
            .filter(|family| seen.insert(family.clone()))
            .collect()
    }

    fn resolve_family(&self, family: &str) -> String {
        family.to_owned()
    }

    fn family_prefers_monospace(&self, _family: &str) -> bool {
        true
    }

    fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
        match &query.scope {
            FontCandidateScope::Family(family) => self
                .candidates
                .iter()
                .filter(|candidate| {
                    candidate
                        .matched
                        .family()
                        .eq_ignore_ascii_case(family.as_str())
                })
                .cloned()
                .collect(),
            FontCandidateScope::All | FontCandidateScope::NativeFallback { .. } => {
                self.candidates.clone()
            }
        }
    }

    fn advance_catalog_generation(&mut self) {}

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn resolve_entity_classifies_unknown_native_size_for_open_by_spec_and_enumerate() {
    let scalable_path = neomacs_test_fonts::plemol_jp_console_nf_regular()
        .to_string_lossy()
        .into_owned();
    let mut scalable = candidate("Consolas", 400, FontSlant::Normal, 100);
    replace_file_identity(
        &mut scalable,
        ResolvedFontIdentity::from_platform_file_with_variations(
            FontBackendKind::DirectWrite,
            &scalable_path,
            0,
            Some("Consolas".to_owned()),
            Vec::new(),
        ),
    );
    scalable.matched.metadata.size = PlatformFontSize::Unknown;

    let bitmap_path = neomacs_test_fonts::spleen_2_2_0()
        .otb()
        .to_string_lossy()
        .into_owned();
    let mut bitmap = candidate("Spleen", 400, FontSlant::Normal, 100);
    replace_file_identity(
        &mut bitmap,
        ResolvedFontIdentity::from_platform_file_with_variations(
            FontBackendKind::DirectWrite,
            &bitmap_path,
            0,
            None,
            Vec::new(),
        ),
    );
    bitmap.matched.metadata.size = PlatformFontSize::Unknown;

    let resolver = FontResolver::new(Box::new(DirectWriteFixtureBackend {
        candidates: vec![scalable, bitmap],
    }));

    for selection in [
        FontSpecSelection::OpenBySpec,
        FontSpecSelection::Enumerate,
        FontSpecSelection::DriverMatch,
    ] {
        let query = FontEntityQuery::new(FontFamilyName::new("Consolas"))
            .with_selection(selection)
            .with_weight(400)
            .with_slant(FontSlant::Normal)
            .with_width(FontWidth::Normal);
        let entity = resolver.resolve_entity(&query).unwrap_or_else(|| {
            panic!("resolve_entity({selection:?}) should classify scalable file")
        });
        assert_eq!(
            entity.matched.metadata.size,
            PlatformFontSize::Scalable,
            "resolve_entity({selection:?}) must not leave file-backed DirectWrite font Unknown"
        );
    }

    let bitmap_query = FontEntityQuery::new(FontFamilyName::new("Spleen"))
        .with_selection(FontSpecSelection::OpenBySpec)
        .with_weight(400)
        .with_slant(FontSlant::Normal)
        .with_width(FontWidth::Normal);
    let bitmap_entity = resolver
        .resolve_entity(&bitmap_query)
        .expect("resolve_entity should classify bitmap file");
    assert!(
        matches!(
            bitmap_entity.matched.metadata.size,
            PlatformFontSize::Fixed { .. }
        ),
        "bitmap file must classify to a concrete Fixed strike, got {:?}",
        bitmap_entity.matched.metadata.size
    );
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn list_entities_classifies_unknown_native_size_for_size_filter_and_prefer() {
    let scalable_path = neomacs_test_fonts::plemol_jp_console_nf_regular()
        .to_string_lossy()
        .into_owned();
    let mut scalable = candidate("Consolas", 400, FontSlant::Normal, 100);
    replace_file_identity(
        &mut scalable,
        ResolvedFontIdentity::from_platform_file_with_variations(
            FontBackendKind::DirectWrite,
            &scalable_path,
            0,
            Some("Consolas".to_owned()),
            Vec::new(),
        ),
    );
    scalable.matched.metadata.size = PlatformFontSize::Unknown;

    let bitmap_path = neomacs_test_fonts::spleen_2_2_0()
        .otb()
        .to_string_lossy()
        .into_owned();
    let mut bitmap = candidate("Spleen", 400, FontSlant::Normal, 100);
    replace_file_identity(
        &mut bitmap,
        ResolvedFontIdentity::from_platform_file_with_variations(
            FontBackendKind::DirectWrite,
            &bitmap_path,
            0,
            None,
            Vec::new(),
        ),
    );
    bitmap.matched.metadata.size = PlatformFontSize::Unknown;

    let resolver = FontResolver::new(Box::new(DirectWriteFixtureBackend {
        candidates: vec![scalable, bitmap],
    }));

    let consolas_query = FontEntityQuery::new(FontFamilyName::new("Consolas"));
    let prefer_constraints = FontEntityListConstraints {
        pixel_size: Some(17),
        ..FontEntityListConstraints::default()
    };
    let listed = resolver.list_entities(
        &consolas_query,
        &FontEntityListConstraints::default(),
        Some((&consolas_query, &prefer_constraints)),
        None,
    );
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].matched.metadata.size, PlatformFontSize::Scalable);

    let spleen_query = FontEntityQuery::new(FontFamilyName::new("Spleen"));
    let exact_16 = resolver.list_entities(
        &spleen_query,
        &FontEntityListConstraints {
            pixel_size: Some(16),
            ..FontEntityListConstraints::default()
        },
        None,
        None,
    );
    assert_eq!(exact_16.len(), 1);
    assert_eq!(
        exact_16[0].matched.metadata.size,
        PlatformFontSize::Fixed {
            device_ppem_26_6: 16 * 64
        }
    );
    let missing_99 = resolver.list_entities(
        &spleen_query,
        &FontEntityListConstraints {
            pixel_size: Some(99),
            ..FontEntityListConstraints::default()
        },
        None,
        None,
    );
    assert!(
        missing_99.is_empty(),
        "classified bitmap strikes must reject unmatched pixel_size constraints"
    );
}

#[test]
fn windows_find_font_prefers_exact_and_closest_weight_over_earlier_relaxed_candidate() {
    let resolver = FontResolver::new(Box::new(DirectWriteFixtureBackend {
        candidates: vec![
            // DirectWrite enumerates typographic families in ascending weight order.
            candidate("Cascadia Mono", 200, FontSlant::Normal, 100), // ultra-light (GNU 40)
            candidate("Cascadia Mono", 300, FontSlant::Normal, 100), // light (GNU 50)
            candidate("Cascadia Mono", 350, FontSlant::Normal, 100), // semi-light (GNU 55)
            candidate("Cascadia Mono", 400, FontSlant::Normal, 100), // regular (GNU 80)
            candidate("Cascadia Mono", 600, FontSlant::Normal, 100), // semi-bold (GNU 180)
            candidate("Cascadia Mono", 700, FontSlant::Normal, 100), // bold (GNU 200)
            candidate("Consolas", 400, FontSlant::Normal, 100),
            candidate("Consolas", 700, FontSlant::Normal, 100),
        ],
    }));

    let light = resolver
        .resolve_entity(
            &FontEntityQuery::new(FontFamilyName::new("Cascadia Mono"))
                .with_selection(FontSpecSelection::Enumerate)
                .with_weight(300),
        )
        .expect("Cascadia Mono light");
    assert_eq!(
        light.matched.weight(),
        Some(300),
        "DirectWrite find-font :weight 'light must pick Light (300), not earlier ExtraLight (200)"
    );

    let regular = resolver
        .resolve_entity(
            &FontEntityQuery::new(FontFamilyName::new("Cascadia Mono"))
                .with_selection(FontSpecSelection::Enumerate)
                .with_weight(400),
        )
        .expect("Cascadia Mono regular");
    assert_eq!(
        regular.matched.weight(),
        Some(400),
        "DirectWrite find-font :weight 'normal must pick Regular (400), not earlier ExtraLight (200)"
    );

    // Two-weight family without Light still honors GNU's HAVE_NTGUI <= 100 fallback.
    let consolas_light = resolver
        .resolve_entity(
            &FontEntityQuery::new(FontFamilyName::new("Consolas"))
                .with_selection(FontSpecSelection::Enumerate)
                .with_weight(300),
        )
        .expect("Consolas relaxed weight fallback");
    assert_eq!(consolas_light.matched.weight(), Some(400));

    // Unspecified weight preserves native discovery order.
    let unspecified = resolver
        .resolve_entity(
            &FontEntityQuery::new(FontFamilyName::new("Cascadia Mono"))
                .with_selection(FontSpecSelection::Enumerate),
        )
        .expect("Cascadia Mono unspecified weight");
    assert_eq!(unspecified.matched.weight(), Some(200));
}

#[test]
fn character_fallback_prefers_inherited_face_foundry_before_relaxing() {
    struct FoundryFallbackBackend;

    fn foundry_candidate(family: &str, foundry: &str, path: &str) -> FontCandidate {
        let mut c = candidate(family, 400, FontSlant::Normal, 0);
        c.matched.identity = ResolvedFontIdentity::from_file(path, 0, None);
        c.matched.locator = PlatformFontCandidateLocator::File(
            FontFileAsset::new(path, 0).expect("valid fixture path"),
        );
        c.matched.metadata.foundry = Some(foundry.to_owned());
        c.matched.metadata.spacing = None;
        c
    }

    impl FontBackend for FoundryFallbackBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }

        fn list_families(&self) -> Vec<FontFamilyName> {
            Vec::new()
        }

        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }

        fn family_prefers_monospace(&self, family: &str) -> bool {
            family.contains("Mono")
        }

        fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
            let RequiredFontCoverage::Character(ch) = query.required else {
                return Vec::new();
            };
            if matches!(query.scope, FontCandidateScope::Family(_)) {
                return Vec::new();
            }
            match ch {
                // Discovery order puts GOOG ahead of PfEd (matching Ubuntu CI
                // Fontconfig listing for U+05D0 / U+05D1).
                '\u{05d0}' | '\u{05d1}' => vec![
                    foundry_candidate("Noto Serif Hebrew", "GOOG", "/fonts/NotoSerifHebrew.ttf"),
                    foundry_candidate("DejaVu Sans", "PfEd", "/fonts/DejaVuSans.ttf"),
                ],
                // Only GOOG covers U+0915 so PfEd must relax to unconstrained.
                '\u{0915}' => vec![foundry_candidate(
                    "Noto Sans Devanagari",
                    "GOOG",
                    "/fonts/NotoSansDevanagari.ttf",
                )],
                _ => Vec::new(),
            }
        }

        fn advance_catalog_generation(&mut self) {}

        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    let _eval = hold_fontset("(progn)");
    let resolver = FontResolver::new(Box::new(FoundryFallbackBackend));
    let fontset = crate::font::fallback_order::FaceFontsetId {
        frame: 1,
        face: 1,
        face_epoch: 1,
    };

    let resolve = |foundry: Option<&str>, ch: char| {
        resolver
            .resolve_character(
                "DejaVu Sans Mono",
                foundry,
                None,
                ch,
                400,
                FontSlant::Normal,
                FontWidth::Normal,
                selection_size(),
                fontset,
            )
            .font
            .expect("character fallback match")
            .family()
            .to_owned()
    };

    // GNU `font_find_for_lface` (`src/font.c:3267-3280, 3347-3376`):
    // inherited foundry `"PfEd"` prefers `"DejaVu Sans"` over earlier `"GOOG"`.
    assert_eq!(resolve(Some("PfEd"), '\u{05d0}'), "DejaVu Sans");
    // Distinct foundries must not reuse the `"PfEd"` opened fallback or cache entry.
    assert_eq!(resolve(Some("GOOG"), '\u{05d0}'), "Noto Serif Hebrew");
    assert_eq!(resolve(Some("GOOG"), '\u{05d1}'), "Noto Serif Hebrew");
    assert_eq!(resolve(Some("PfEd"), '\u{05d1}'), "DejaVu Sans");
    // Unmatched foundry relaxes to unconstrained discovery order.
    assert_eq!(resolve(Some("NONE"), '\u{05d0}'), "Noto Serif Hebrew");
    assert_eq!(resolve(None, '\u{05d0}'), "Noto Serif Hebrew");
    // When the inherited foundry has no font covering the character, relax cleanly.
    assert_eq!(resolve(Some("PfEd"), '\u{0915}'), "Noto Sans Devanagari");
}

#[test]
fn per_face_fontset_follows_gnu_four_stage_priority_and_isolates_cache() {
    struct FourStageBackend;

    fn make_candidate(family: &str) -> FontCandidate {
        let path = format!("/fonts/{family}.ttf");
        let mut c = candidate(family, 400, FontSlant::Normal, 0);
        c.matched.identity = ResolvedFontIdentity::from_file(&path, 0, None);
        c.matched.locator = PlatformFontCandidateLocator::File(
            FontFileAsset::new(&path, 0).expect("valid fixture path"),
        );
        c.matched.metadata.foundry = Some("MOCK".to_owned());
        c.matched.metadata.spacing = None;
        c
    }

    impl FontBackend for FourStageBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }
        fn list_families(&self) -> Vec<FontFamilyName> {
            [
                "Primary",
                "CustomSpecific",
                "DefaultSpecific",
                "CustomFallback",
                "DefaultFallback",
            ]
            .into_iter()
            .map(|family| FontFamilyName::new(family).expect("fixture family"))
            .collect()
        }
        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }
        fn family_prefers_monospace(&self, _family: &str) -> bool {
            false
        }
        fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
            let FontCandidateScope::Family(fam) = &query.scope else {
                return Vec::new();
            };
            let fam = fam.as_str();
            if fam == "Primary"
                && matches!(query.required, RequiredFontCoverage::Character(c) if !c.is_ascii())
            {
                return Vec::new();
            }
            if matches!(
                fam,
                "CustomSpecific" | "DefaultSpecific" | "CustomFallback" | "DefaultFallback"
            ) {
                vec![make_candidate(fam)]
            } else {
                Vec::new()
            }
        }
        fn advance_catalog_generation(&mut self) {}
        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    // α: custom specific vs default specific -> Stage 1 (CustomSpecific)
    // β: default specific vs custom fallback -> Stage 2 (DefaultSpecific)
    // γ: no specific anywhere -> Stage 3 (CustomFallback) on custom, Stage 4 (DefaultFallback) on default
    // δ: custom explicit nil + default fallback -> Stage 1 stops custom fallback, Stage 4 (DefaultFallback) still runs!
    let _eval = hold_fontset(
        r#"(progn
             (new-fontset "-*-*-*-*-*-*-*-*-*-*-*-*-fontset-four" nil)
             (set-fontset-font "-*-*-*-*-*-*-*-*-*-*-*-*-fontset-four" ?α "CustomSpecific")
             (set-fontset-font "-*-*-*-*-*-*-*-*-*-*-*-*-fontset-four" ?δ nil)
             (set-fontset-font "-*-*-*-*-*-*-*-*-*-*-*-*-fontset-four" nil "CustomFallback")
             (set-fontset-font t ?α "DefaultSpecific")
             (set-fontset-font t ?β "DefaultSpecific")
             (set-fontset-font t nil "DefaultFallback"))"#,
    );
    let fs_custom = Some("-*-*-*-*-*-*-*-*-*-*-*-*-fontset-four");
    let face_id = crate::font::fallback_order::FaceFontsetId {
        frame: 77,
        face: 3,
        face_epoch: 1,
    };

    // 1. Main-thread FontResolver path.
    let resolver = FontResolver::new(Box::new(FourStageBackend));
    let resolve_main = |fs: Option<&str>, ch: char| {
        resolver
            .resolve_character(
                "Primary",
                None,
                fs,
                ch,
                400,
                FontSlant::Normal,
                FontWidth::Normal,
                selection_size(),
                face_id,
            )
            .font
            .expect("character must resolve")
            .family()
            .to_owned()
    };
    assert_eq!(resolve_main(None, 'α'), "DefaultSpecific");
    assert_eq!(resolve_main(fs_custom, 'α'), "CustomSpecific");
    assert_eq!(resolve_main(fs_custom, 'β'), "DefaultSpecific");
    assert_eq!(resolve_main(fs_custom, 'γ'), "CustomFallback");
    assert_eq!(resolve_main(None, 'γ'), "DefaultFallback");
    assert_eq!(resolve_main(fs_custom, 'δ'), "DefaultFallback");

    // 2. Worker FrozenCharacterPolicies path must agree on every single stage.
    let make_req = |fontset_name, ch| WorkerFontsetPolicyRequest {
        family: "Primary",
        foundry: None,
        fontset_name,
        preferred_charset: None,
        ch,
        weight: 400,
        slant: FontSlant::Normal,
        width: FontWidth::Normal,
        size: selection_size(),
        fontset: face_id,
    };
    let requests = [
        make_req(None, 'α'),
        make_req(fs_custom, 'α'),
        make_req(fs_custom, 'β'),
        make_req(fs_custom, 'γ'),
        make_req(None, 'γ'),
        make_req(fs_custom, 'δ'),
    ];
    let policy = FrozenCharacterPolicies::capture_for_fontsets_and_primary_families(
        &["Primary"],
        &requests,
        1024 * 1024,
    )
    .expect("capture 4-stage worker policy");
    let mut worker = FontResolver::new(Box::new(FourStageBackend));
    worker.install_worker_policy(std::sync::Arc::new(policy));
    let resolve_worker = |fs: Option<&str>, ch: char| {
        worker
            .resolve_character(
                "Primary",
                None,
                fs,
                ch,
                400,
                FontSlant::Normal,
                FontWidth::Normal,
                selection_size(),
                face_id,
            )
            .font
            .expect("worker character must resolve")
            .family()
            .to_owned()
    };
    assert_eq!(resolve_worker(None, 'α'), "DefaultSpecific");
    assert_eq!(resolve_worker(fs_custom, 'α'), "CustomSpecific");
    assert_eq!(resolve_worker(fs_custom, 'β'), "DefaultSpecific");
    assert_eq!(resolve_worker(fs_custom, 'γ'), "CustomFallback");
    assert_eq!(resolve_worker(None, 'γ'), "DefaultFallback");
    assert_eq!(resolve_worker(fs_custom, 'δ'), "DefaultFallback");
    assert!(!worker.worker_policy_missing());
}

#[test]
fn fontset_entry_open_size_lifts_a_zero_pixel_size_to_one() {
    // GNU `font_open_entity` (`src/font.c`) starts at the requested pixel
    // size and increments until `average_width` and `height` are positive.
    // A fixnum `:size` 0, a stored points value of exactly 0, and a positive
    // float whose `POINT_TO_PIXEL` (`src/font.h`) truncates to 0 therefore
    // open at 1 px. `font_find_for_lface`'s `pixel_size == 0` arm only
    // selects the entity. Negative sizes stay on the face.
    // `font_pixel_size_from_points` still returns `None` for a non-positive
    // conversion; this opener is what turns a true zero into 1.
    let scale = DeviceScale::new(2.0).expect("device scale");
    let face = FontSelectionSize::new(19.0, scale);
    let opened = |size| super::fontset_entry_open_size(face, size, 96.0);
    let assert_one = |size, label: &str| {
        let got = opened(size);
        assert_eq!(got.layout_px(), 1.0, "{label}");
        assert_eq!(got.device_scale().get(), scale.get(), "{label}");
    };

    assert_one(Some(StoredFontSize::Pixels(0)), "fixnum 0");
    assert_one(
        Some(StoredFontSize::Points {
            bits: 0.0_f64.to_bits(),
            dpi: None,
        }),
        "points 0",
    );
    // 0.3 * 96 / 72.27 + 0.5 truncates to 0 at the frame dpi.
    assert_one(
        Some(StoredFontSize::Points {
            bits: 0.3_f64.to_bits(),
            dpi: None,
        }),
        "0.3 pt at 96 dpi",
    );
    // The same truncation with an explicit positive spec dpi.
    assert_one(
        Some(StoredFontSize::Points {
            bits: 0.3_f64.to_bits(),
            dpi: Some(96),
        }),
        "0.3 pt at spec dpi 96",
    );
    // 0.5 * 96 / 72.27 + 0.5 truncates to 1, already a positive pixel size.
    assert_one(
        Some(StoredFontSize::Points {
            bits: 0.5_f64.to_bits(),
            dpi: None,
        }),
        "0.5 pt at 96 dpi",
    );

    let nine = opened(Some(StoredFontSize::Pixels(9)));
    assert_eq!(nine.layout_px(), 9.0);
    let nine_points = opened(Some(StoredFontSize::Points {
        bits: 9.0_f64.to_bits(),
        dpi: None,
    }));
    assert_eq!(nine_points.layout_px(), 12.0, "9 pt at 96 dpi is 12 px");

    let keep_face = |size, label: &str| {
        assert_eq!(opened(size).layout_px(), face.layout_px(), "{label}");
    };
    keep_face(Some(StoredFontSize::Pixels(-3)), "negative fixnum");
    keep_face(
        Some(StoredFontSize::Points {
            bits: (-1.0_f64).to_bits(),
            dpi: None,
        }),
        "negative points",
    );
    keep_face(None, "absent size");
    keep_face(
        Some(StoredFontSize::Points {
            bits: 0.0_f64.to_bits(),
            dpi: Some(0),
        }),
        "non-positive spec dpi",
    );
}

/// GH #1036: GNU `fontset_find_font` (`src/fontset.c:656-685`) first runs
/// `font_find_for_lface(..., FONT_DEF_SPEC, -1)` (charless `Metadata` listing),
/// opens that font on the realized `RFONT-DEF`, and checks `font_has_char`
/// before ever querying with `c`. When a family has multiple files whose order
/// differs between charless (`Metadata`) and character-filtered listings
/// (e.g. static vs variable JetBrains Mono), ASCII and non-ASCII must resolve
/// to the exact same file on both main-thread and worker paths.
#[test]
fn realized_fontset_phase1_charless_lookup_keeps_ascii_and_non_ascii_on_same_font_file() {
    struct DualFileFamilyBackend;

    fn make_file_candidate(path: &str) -> FontCandidate {
        let mut c = candidate("JetBrains Mono", 400, FontSlant::Normal, 0);
        c.matched.identity = ResolvedFontIdentity::from_file(path, 0, None);
        c.matched.locator = PlatformFontCandidateLocator::File(
            FontFileAsset::new(path, 0).expect("valid fixture path"),
        );
        c.matched.metadata.foundry = Some("JB  ".to_owned());
        c.matched.metadata.spacing = Some(100);
        c
    }

    impl FontBackend for DualFileFamilyBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }
        fn list_families(&self) -> Vec<FontFamilyName> {
            vec![FontFamilyName::new("JetBrains Mono").expect("family")]
        }
        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }
        fn family_prefers_monospace(&self, _family: &str) -> bool {
            true
        }
        fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
            let FontCandidateScope::Family(fam) = &query.scope else {
                return Vec::new();
            };
            if fam.as_str() != "JetBrains Mono" {
                return Vec::new();
            }
            match query.required {
                // Charless Phase 1 / ASCII listing order: static first.
                RequiredFontCoverage::Any => vec![
                    make_file_candidate("/fonts/JetBrainsMono-Regular.ttf"),
                    make_file_candidate("/fonts/JetBrainsMono[wght].ttf"),
                ],
                // Simulated scrambled character-projected listing order: variable first.
                RequiredFontCoverage::Character(_) | RequiredFontCoverage::Text(_) => vec![
                    make_file_candidate("/fonts/JetBrainsMono[wght].ttf"),
                    make_file_candidate("/fonts/JetBrainsMono-Regular.ttf"),
                ],
            }
        }
        fn charless_discovery(&self) -> crate::font_backend::CharlessDiscovery {
            crate::font_backend::CharlessDiscovery::NamedFamilies
        }
        fn opened_font_has_char(&self, _matched: &PlatformFontMatch, ch: char) -> bool {
            matches!(ch, 'D' | 'Д' | 'Я' | 'е')
        }
        fn advance_catalog_generation(&mut self) {}
        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    let _eval = hold_fontset(
        r#"(progn
             (setq script-representative-chars '((cyrillic #x42F)))
             (set-fontset-font t '(#x400 . #x4FF)
                               (font-spec :registry "iso10646-1" :script 'cyrillic)))"#,
    );
    let face_id = crate::font::fallback_order::FaceFontsetId {
        frame: 81,
        face: 1,
        face_epoch: 1,
    };

    let resolver = FontResolver::new(Box::new(DualFileFamilyBackend));
    let ascii = resolver
        .resolve_face_font(
            "JetBrains Mono",
            None,
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
        )
        .expect("ASCII face font");
    let cyrillic = resolver
        .resolve_character(
            "JetBrains Mono",
            None,
            None,
            'Д',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
        )
        .font
        .expect("Cyrillic face font");
    assert_eq!(ascii.file_path(), Some("/fonts/JetBrainsMono-Regular.ttf"));
    assert_eq!(
        cyrillic.file_path(),
        ascii.file_path(),
        "main-thread non-ASCII resolution must open the exact same file as ASCII via Phase 1 charless lookup"
    );

    // Worker path must agree identically.
    let req = WorkerFontsetPolicyRequest {
        family: "JetBrains Mono",
        foundry: None,
        fontset_name: None,
        preferred_charset: None,
        ch: 'Д',
        weight: 400,
        slant: FontSlant::Normal,
        width: FontWidth::Normal,
        size: selection_size(),
        fontset: face_id,
    };
    let policy = FrozenCharacterPolicies::capture_for_fontsets_and_primary_families(
        &["JetBrains Mono"],
        &[req],
        1024 * 1024,
    )
    .expect("capture worker policy");
    let mut worker = FontResolver::new(Box::new(DualFileFamilyBackend));
    worker.install_worker_policy(std::sync::Arc::new(policy));
    let worker_cyrillic = worker
        .resolve_character(
            "JetBrains Mono",
            None,
            None,
            'Д',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
        )
        .font
        .expect("worker Cyrillic face font");
    assert_eq!(
        worker_cyrillic.file_path(),
        ascii.file_path(),
        "worker non-ASCII resolution must open the exact same file as ASCII"
    );
}

/// GH #1036: GNU `ftfont_spec_pattern` (`src/ftfont.c:785-799`) forwards
/// `:script` representative characters into candidate discovery when no legacy
/// registry charset is set. Both live and worker resolution must preserve
/// `:script` constraints instead of dropping them in `for_rendering` / `FontPolicySpec`.
#[test]
fn realized_fontset_script_representative_chars_filter_candidates_in_live_and_worker() {
    use std::sync::Mutex;

    struct RecordingScriptBackend {
        seen_ranges: Mutex<Vec<Vec<(u32, u32)>>>,
    }

    impl FontBackend for RecordingScriptBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }
        fn list_families(&self) -> Vec<FontFamilyName> {
            vec![FontFamilyName::new("CyrFace").expect("family")]
        }
        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }
        fn family_prefers_monospace(&self, _family: &str) -> bool {
            false
        }
        fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
            if matches!(&query.scope, FontCandidateScope::Family(f) if f.as_str() == "CyrFace") {
                self.seen_ranges
                    .lock()
                    .unwrap()
                    .push(query.charset_ranges.clone());
                let mut c = candidate("CyrFace", 400, FontSlant::Normal, 0);
                c.matched.identity = ResolvedFontIdentity::from_file("/fonts/CyrFace.ttf", 0, None);
                c.matched.locator = PlatformFontCandidateLocator::File(
                    FontFileAsset::new("/fonts/CyrFace.ttf", 0).expect("path"),
                );
                return vec![c];
            }
            Vec::new()
        }
        fn opened_font_has_char(&self, _matched: &PlatformFontMatch, ch: char) -> bool {
            matches!(ch, 'Д' | 'Я')
        }
        fn advance_catalog_generation(&mut self) {}
        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    let _eval = hold_fontset(
        r#"(progn
             (setq script-representative-chars '((cyrillic #x42F)))
             (set-fontset-font t '(#x400 . #x4FF)
                               (font-spec :registry "iso10646-1" :script 'cyrillic)))"#,
    );
    let face_id = crate::font::fallback_order::FaceFontsetId {
        frame: 82,
        face: 1,
        face_epoch: 1,
    };

    let backend = RecordingScriptBackend {
        seen_ranges: Mutex::new(Vec::new()),
    };
    let resolver = FontResolver::new(Box::new(backend));
    let matched = resolver
        .resolve_character(
            "CyrFace",
            None,
            None,
            'Д',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
        )
        .font
        .expect("CyrFace match");
    assert_eq!(matched.family(), "CyrFace");

    // Inspect via a shared Arc so we can check both main and worker recorded queries.
    let shared_main = std::sync::Arc::new(Mutex::new(Vec::<Vec<(u32, u32)>>::new()));
    let shared_worker = std::sync::Arc::new(Mutex::new(Vec::<Vec<(u32, u32)>>::new()));

    struct SharedRecordingBackend(std::sync::Arc<Mutex<Vec<Vec<(u32, u32)>>>>);
    impl FontBackend for SharedRecordingBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }
        fn list_families(&self) -> Vec<FontFamilyName> {
            vec![FontFamilyName::new("CyrFace").expect("family")]
        }
        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }
        fn family_prefers_monospace(&self, _family: &str) -> bool {
            false
        }
        fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
            if matches!(&query.scope, FontCandidateScope::Family(f) if f.as_str() == "CyrFace") {
                self.0.lock().unwrap().push(query.charset_ranges.clone());
                let mut c = candidate("CyrFace", 400, FontSlant::Normal, 0);
                c.matched.identity = ResolvedFontIdentity::from_file("/fonts/CyrFace.ttf", 0, None);
                c.matched.locator = PlatformFontCandidateLocator::File(
                    FontFileAsset::new("/fonts/CyrFace.ttf", 0).expect("path"),
                );
                return vec![c];
            }
            Vec::new()
        }
        fn opened_font_has_char(&self, _matched: &PlatformFontMatch, ch: char) -> bool {
            matches!(ch, 'Д' | 'Я')
        }
        fn advance_catalog_generation(&mut self) {}
        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    let main_resolver = FontResolver::new(Box::new(SharedRecordingBackend(std::sync::Arc::clone(
        &shared_main,
    ))));
    assert!(
        main_resolver
            .resolve_character(
                "CyrFace",
                None,
                None,
                'Д',
                400,
                FontSlant::Normal,
                FontWidth::Normal,
                selection_size(),
                face_id,
            )
            .font
            .is_some()
    );
    assert!(
        shared_main
            .lock()
            .unwrap()
            .iter()
            .any(|ranges| ranges.contains(&(0x042F, 0x042F))),
        "main-thread query must include `:script 'cyrillic` representative char U+042F, saw {:?}",
        *shared_main.lock().unwrap()
    );

    let req = WorkerFontsetPolicyRequest {
        family: "CyrFace",
        foundry: None,
        fontset_name: None,
        preferred_charset: None,
        ch: 'Д',
        weight: 400,
        slant: FontSlant::Normal,
        width: FontWidth::Normal,
        size: selection_size(),
        fontset: face_id,
    };
    let policy = FrozenCharacterPolicies::capture_for_fontsets_and_primary_families(
        &["CyrFace"],
        &[req],
        1024 * 1024,
    )
    .expect("capture worker policy");
    let mut worker = FontResolver::new(Box::new(SharedRecordingBackend(std::sync::Arc::clone(
        &shared_worker,
    ))));
    worker.install_worker_policy(std::sync::Arc::new(policy));
    assert!(
        worker
            .resolve_character(
                "CyrFace",
                None,
                None,
                'Д',
                400,
                FontSlant::Normal,
                FontWidth::Normal,
                selection_size(),
                face_id,
            )
            .font
            .is_some()
    );
    assert!(
        shared_worker
            .lock()
            .unwrap()
            .iter()
            .any(|ranges| ranges.contains(&(0x042F, 0x042F))),
        "worker query must include `:script 'cyrillic` representative char U+042F, saw {:?}",
        *shared_worker.lock().unwrap()
    );
}

#[test]
fn realized_fontset_separates_distinct_registries_and_forwards_vector_script_any_of() {
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Debug)]
    struct RecordedQuery {
        charset_ranges: Vec<(u32, u32)>,
        any_of_chars: Option<Vec<u32>>,
    }

    struct RegistryAndAnyOfBackend {
        queries: Arc<Mutex<Vec<RecordedQuery>>>,
    }

    impl FontBackend for RegistryAndAnyOfBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }
        fn charless_discovery(&self) -> crate::font_backend::CharlessDiscovery {
            crate::font_backend::CharlessDiscovery::NamedFamilies
        }
        fn list_families(&self) -> Vec<FontFamilyName> {
            vec![FontFamilyName::new("RegFace").expect("family")]
        }
        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }
        fn family_prefers_monospace(&self, _family: &str) -> bool {
            false
        }
        fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
            if !matches!(&query.scope, FontCandidateScope::Family(f) if f.as_str() == "RegFace") {
                return Vec::new();
            }
            self.queries.lock().unwrap().push(RecordedQuery {
                charset_ranges: query.charset_ranges.clone(),
                any_of_chars: query.any_of_chars.clone(),
            });
            // Return distinct font files based on whether iso8859-5's uniquifiers
            // (U+00A0, U+0401 from GNU `ftfont_registry_charsets`) are requested.
            let is_iso8859_5 = query.charset_ranges.contains(&(0x0401, 0x0401));
            let path = if is_iso8859_5 {
                "/fonts/RegFace-iso8859-5.ttf"
            } else {
                "/fonts/RegFace-unicode.ttf"
            };
            let mut c = candidate("RegFace", 400, FontSlant::Normal, 0);
            c.matched.identity = ResolvedFontIdentity::from_file(path, 0, None);
            c.matched.locator =
                PlatformFontCandidateLocator::File(FontFileAsset::new(path, 0).expect("path"));
            vec![c]
        }
        fn opened_font_has_char(&self, _matched: &PlatformFontMatch, ch: char) -> bool {
            matches!(ch, 'Д' | 'Ё' | '∀')
        }
        fn advance_catalog_generation(&mut self) {}
        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    let _eval = hold_fontset(
        r#"(progn
             (setq script-representative-chars '((symbol . [#x201C #x2200 #x2500])))
             (set-fontset-font t ?Д (font-spec :registry "iso10646-1"))
             (set-fontset-font t ?Ё (font-spec :registry "iso8859-5"))
             (set-fontset-font t ?∀ (font-spec :registry "iso10646-1" :script 'symbol)))"#,
    );
    let face_id = crate::font::fallback_order::FaceFontsetId {
        frame: 83,
        face: 1,
        face_epoch: 1,
    };

    let main_queries = Arc::new(Mutex::new(Vec::new()));
    let main_resolver = FontResolver::new(Box::new(RegistryAndAnyOfBackend {
        queries: Arc::clone(&main_queries),
    }));

    let unicode_font = main_resolver
        .resolve_character(
            "RegFace",
            None,
            None,
            'Д',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
        )
        .font
        .expect("unicode font");
    let iso_font = main_resolver
        .resolve_character(
            "RegFace",
            None,
            None,
            'Ё',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
        )
        .font
        .expect("iso8859-5 font");
    assert_eq!(unicode_font.file_path(), Some("/fonts/RegFace-unicode.ttf"));
    assert_eq!(
        iso_font.file_path(),
        Some("/fonts/RegFace-iso8859-5.ttf"),
        "distinct `:registry` RFONT-DEFs must not collide in RealizedFontset"
    );

    let sym_font = main_resolver
        .resolve_character(
            "RegFace",
            None,
            None,
            '∀',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
        )
        .font
        .expect("symbol font");
    assert_eq!(sym_font.file_path(), Some("/fonts/RegFace-unicode.ttf"));
    assert!(
        main_queries
            .lock()
            .unwrap()
            .iter()
            .any(|q| q.charset_ranges.contains(&(0x0401, 0x0401))),
        "iso8859-5 RFONT-DEF must pass iso8859-5 uniquifier ranges, saw {:?}",
        *main_queries.lock().unwrap()
    );
    assert!(
        main_queries
            .lock()
            .unwrap()
            .iter()
            .any(|q| q.any_of_chars.as_deref() == Some(&[0x201C, 0x2200, 0x2500])),
        "main-thread vector script must pass any_of_chars, saw {:?}",
        *main_queries.lock().unwrap()
    );

    // Worker path must forward the exact same vector `:script` any_of_chars.
    let worker_queries = Arc::new(Mutex::new(Vec::new()));
    let req = WorkerFontsetPolicyRequest {
        family: "RegFace",
        foundry: None,
        fontset_name: None,
        preferred_charset: None,
        ch: '∀',
        weight: 400,
        slant: FontSlant::Normal,
        width: FontWidth::Normal,
        size: selection_size(),
        fontset: face_id,
    };
    let policy = FrozenCharacterPolicies::capture_for_fontsets_and_primary_families(
        &["RegFace"],
        &[req],
        1024 * 1024,
    )
    .expect("capture worker policy");
    let mut worker = FontResolver::new(Box::new(RegistryAndAnyOfBackend {
        queries: Arc::clone(&worker_queries),
    }));
    worker.install_worker_policy(Arc::new(policy));
    assert!(
        worker
            .resolve_character(
                "RegFace",
                None,
                None,
                '∀',
                400,
                FontSlant::Normal,
                FontWidth::Normal,
                selection_size(),
                face_id,
            )
            .font
            .is_some()
    );
    assert!(
        worker_queries
            .lock()
            .unwrap()
            .iter()
            .any(|q| q.any_of_chars.as_deref() == Some(&[0x201C, 0x2200, 0x2500])),
        "worker vector script must pass any_of_chars, saw {:?}",
        *worker_queries.lock().unwrap()
    );
}

#[test]
fn realized_fontset_dpi_change_invalidates_opened_fonts() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    struct CountingDpiBackend {
        listings: Arc<AtomicUsize>,
    }

    impl FontBackend for CountingDpiBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }
        fn charless_discovery(&self) -> crate::font_backend::CharlessDiscovery {
            crate::font_backend::CharlessDiscovery::NamedFamilies
        }
        fn list_families(&self) -> Vec<FontFamilyName> {
            vec![FontFamilyName::new("DpiFace").expect("family")]
        }
        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }
        fn family_prefers_monospace(&self, _family: &str) -> bool {
            false
        }
        fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
            if !matches!(&query.scope, FontCandidateScope::Family(f) if f.as_str() == "DpiFace") {
                return Vec::new();
            }
            self.listings.fetch_add(1, Ordering::Relaxed);
            let mut c = candidate("DpiFace", 400, FontSlant::Normal, 0);
            c.matched.identity = ResolvedFontIdentity::from_file("/fonts/DpiFace.ttf", 0, None);
            c.matched.locator = PlatformFontCandidateLocator::File(
                FontFileAsset::new("/fonts/DpiFace.ttf", 0).expect("path"),
            );
            vec![c]
        }
        fn opened_font_has_char(&self, _matched: &PlatformFontMatch, ch: char) -> bool {
            matches!(ch, 'Д' | 'Ж')
        }
        fn advance_catalog_generation(&mut self) {}
        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    let _eval = hold_fontset(
        r#"(set-fontset-font t '(#x400 . #x4FF) (font-spec :family "DpiFace" :size 12.0))"#,
    );
    let listings = Arc::new(AtomicUsize::new(0));
    let resolver = FontResolver::new(Box::new(CountingDpiBackend {
        listings: Arc::clone(&listings),
    }));
    let face_id = crate::font::fallback_order::FaceFontsetId {
        frame: 84,
        face: 1,
        face_epoch: 1,
    };

    resolver.set_point_dpi(96.0);
    let first = resolver.resolve_character(
        "OtherFace",
        None,
        None,
        'Д',
        400,
        FontSlant::Normal,
        FontWidth::Normal,
        selection_size(),
        face_id,
    );
    assert_eq!(first.open_layout_px, Some(16.0));
    assert_eq!(listings.load(Ordering::Relaxed), 1);

    // Same DPI reuses opened font without re-listing.
    let reused = resolver.resolve_character(
        "OtherFace",
        None,
        None,
        'Ж',
        400,
        FontSlant::Normal,
        FontWidth::Normal,
        selection_size(),
        face_id,
    );
    assert_eq!(reused.open_layout_px, Some(16.0));
    assert_eq!(listings.load(Ordering::Relaxed), 1);

    // Changing DPI must clear realized_fontsets and re-open at the new pixel size.
    assert!(resolver.set_point_dpi(144.0));
    let after_dpi = resolver.resolve_character(
        "OtherFace",
        None,
        None,
        'Ж',
        400,
        FontSlant::Normal,
        FontWidth::Normal,
        selection_size(),
        face_id,
    );
    assert_eq!(after_dpi.open_layout_px, Some(24.0));
    assert_eq!(
        listings.load(Ordering::Relaxed),
        2,
        "set_point_dpi change must invalidate realized_fontsets"
    );
}

#[test]
fn realized_fontset_phase2_uses_face_size_and_fallback_promotes_winning_font() {
    struct SiblingPromotionBackend;

    impl FontBackend for SiblingPromotionBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }
        fn charless_discovery(&self) -> crate::font_backend::CharlessDiscovery {
            crate::font_backend::CharlessDiscovery::NamedFamilies
        }
        fn list_families(&self) -> Vec<FontFamilyName> {
            vec![FontFamilyName::new("SibFam").expect("family")]
        }
        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }
        fn family_prefers_monospace(&self, _family: &str) -> bool {
            false
        }
        fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
            if !matches!(&query.scope, FontCandidateScope::Family(f) if f.as_str() == "SibFam") {
                return Vec::new();
            }
            let make = |path: &str| {
                let mut c = candidate("SibFam", 400, FontSlant::Normal, 0);
                c.matched.identity = ResolvedFontIdentity::from_file(path, 0, None);
                c.matched.locator =
                    PlatformFontCandidateLocator::File(FontFileAsset::new(path, 0).expect("path"));
                c
            };
            match query.required.single_char() {
                None => vec![make("/fonts/SibA1.ttf"), make("/fonts/SibA2.ttf")],
                // Only A2 covers 'Ж'; both A1 and A2 cover 'Я'.
                Some('Ж') => vec![make("/fonts/SibA2.ttf")],
                Some('Я') => vec![make("/fonts/SibA1.ttf"), make("/fonts/SibA2.ttf")],
                _ => Vec::new(),
            }
        }
        fn opened_font_has_char(&self, matched: &PlatformFontMatch, ch: char) -> bool {
            match matched.file_path() {
                Some("/fonts/SibA1.ttf") => ch == 'Я',
                Some("/fonts/SibA2.ttf") => matches!(ch, 'Ж' | 'Я'),
                _ => false,
            }
        }
        fn advance_catalog_generation(&mut self) {}
        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    // Fallback group with :size 20:
    // 1. Resolve 'Я' first: Phase 1 opens A1 at 20px (cached in char_cache).
    // 2. Resolve 'Ж': A1 misses 'Ж', Phase 2 opens A2 at face size (None) and
    //    promotes A2 ahead of A1 (bumping fallback generation).
    // 3. Resolve 'Я' again: cached answer for 'Я' must invalidate and follow
    //    the promoted winner A2 with its face-size opening (None).
    let _eval = hold_fontset(r#"(set-fontset-font t nil (font-spec :family "SibFam" :size 20))"#);
    let resolver = FontResolver::new(Box::new(SiblingPromotionBackend));
    let face_id = crate::font::fallback_order::FaceFontsetId {
        frame: 85,
        face: 1,
        face_epoch: 1,
    };

    let res_y_initial = resolver.resolve_character(
        "OtherFace",
        None,
        None,
        'Я',
        400,
        FontSlant::Normal,
        FontWidth::Normal,
        selection_size(),
        face_id,
    );
    assert_eq!(
        res_y_initial.font.as_ref().and_then(|f| f.file_path()),
        Some("/fonts/SibA1.ttf")
    );
    assert_eq!(
        res_y_initial.open_layout_px,
        Some(20.0),
        "GNU src/fontset.c:668-669 opens Phase 1 font with spec :size"
    );

    let res_x = resolver.resolve_character(
        "OtherFace",
        None,
        None,
        'Ж',
        400,
        FontSlant::Normal,
        FontWidth::Normal,
        selection_size(),
        face_id,
    );
    assert_eq!(
        res_x.font.as_ref().and_then(|f| f.file_path()),
        Some("/fonts/SibA2.ttf")
    );
    assert_eq!(
        res_x.open_layout_px, None,
        "GNU src/fontset.c:714-715 opens Phase 2 scalable font with Qnil (face size)"
    );

    let res_y_after = resolver.resolve_character(
        "OtherFace",
        None,
        None,
        'Я',
        400,
        FontSlant::Normal,
        FontWidth::Normal,
        selection_size(),
        face_id,
    );
    assert_eq!(
        res_y_after.font.as_ref().and_then(|f| f.file_path()),
        Some("/fonts/SibA2.ttf"),
        "cached fallback answer for Я must invalidate and follow promoted font A2 (GNU src/fontset.c:741-750)"
    );
    assert_eq!(
        res_y_after.open_layout_px, None,
        "reused Phase 2 font retains its face-size opening (None)"
    );
}

#[test]
fn realized_fontset_failed_phase1_finalize_marks_unavailable() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    struct FailPhase1Backend {
        listings: Arc<AtomicUsize>,
    }

    impl FontBackend for FailPhase1Backend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }
        fn charless_discovery(&self) -> crate::font_backend::CharlessDiscovery {
            crate::font_backend::CharlessDiscovery::NamedFamilies
        }
        fn list_families(&self) -> Vec<FontFamilyName> {
            vec![
                FontFamilyName::new("BrokenFam").expect("family"),
                FontFamilyName::new("GoodFam").expect("family"),
            ]
        }
        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }
        fn family_prefers_monospace(&self, _family: &str) -> bool {
            false
        }
        fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
            let Some(family) = query.scope.queried_family() else {
                return Vec::new();
            };
            if family == "BrokenFam" {
                self.listings.fetch_add(1, Ordering::Relaxed);
                return vec![candidate("BrokenFam", 400, FontSlant::Normal, 0)];
            }
            if family == "GoodFam" {
                return vec![candidate("GoodFam", 400, FontSlant::Normal, 0)];
            }
            Vec::new()
        }
        fn finalize_match(&self, matched: PlatformFontCandidate) -> Option<PlatformFontMatch> {
            if matched.metadata.family == "BrokenFam" {
                return None;
            }
            matched.into_file_match()
        }
        fn opened_font_has_char(&self, _matched: &PlatformFontMatch, ch: char) -> bool {
            matches!(ch, 'Д' | 'Ж')
        }
        fn advance_catalog_generation(&mut self) {}
        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    let _eval = hold_fontset(
        r#"(progn
             (set-fontset-font t '(#x400 . #x4FF) (font-spec :family "BrokenFam"))
             (set-fontset-font t '(#x400 . #x4FF) (font-spec :family "GoodFam") nil 'append))"#,
    );
    let listings = Arc::new(AtomicUsize::new(0));
    let resolver = FontResolver::new(Box::new(FailPhase1Backend {
        listings: Arc::clone(&listings),
    }));
    let face_id = crate::font::fallback_order::FaceFontsetId {
        frame: 87,
        face: 1,
        face_epoch: 1,
    };

    for ch in ['Д', 'Ж'] {
        let matched = resolver
            .resolve_character(
                "OtherFace",
                None,
                None,
                ch,
                400,
                FontSlant::Normal,
                FontWidth::Normal,
                selection_size(),
                face_id,
            )
            .font
            .expect("GoodFam fallback");
        assert_eq!(matched.family(), "GoodFam");
    }
    assert_eq!(
        listings.load(Ordering::Relaxed),
        1,
        "failed Phase 1 finalize must mark BrokenFam unavailable and skip Phase 2 + retries"
    );
}

#[test]
fn resolve_face_policy_prefers_iso8859_1_over_icon_font_when_family_missing() {
    struct IconAndTextBackend;

    impl FontBackend for IconAndTextBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }
        fn list_families(&self) -> Vec<FontFamilyName> {
            vec![
                FontFamilyName::new("FileIcons").expect("family"),
                FontFamilyName::new("LatinText").expect("family"),
                FontFamilyName::new("AsciiOnly").expect("family"),
            ]
        }
        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }
        fn family_prefers_monospace(&self, _family: &str) -> bool {
            false
        }
        fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
            let mut icon = candidate("FileIcons", 400, FontSlant::Normal, 0);
            icon.matched.metadata.foundry = Some("PfEd".into());
            let mut latin = candidate("LatinText", 400, FontSlant::Normal, 0);
            latin.matched.metadata.foundry = Some("PfEd".into());
            let mut ascii_only = candidate("AsciiOnly", 400, FontSlant::Normal, 0);
            ascii_only.matched.metadata.foundry = Some("PfEd".into());

            let requires_latin1 = [0x00A0, 0x00A1, 0x00B4, 0x00BC, 0x00D0]
                .into_iter()
                .all(|cp| {
                    query
                        .charset_ranges
                        .iter()
                        .any(|&(from, to)| from <= cp && cp <= to)
                });
            match &query.scope {
                FontCandidateScope::All => {
                    if requires_latin1 {
                        vec![latin]
                    } else {
                        vec![icon, latin, ascii_only]
                    }
                }
                FontCandidateScope::Family(f) if f.as_str() == "AsciiOnly" => {
                    if requires_latin1 {
                        Vec::new()
                    } else {
                        vec![ascii_only]
                    }
                }
                _ => Vec::new(),
            }
        }
        fn advance_catalog_generation(&mut self) {}
        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    let resolver = FontResolver::new(Box::new(IconAndTextBackend));
    // Unavailable family with foundry PfEd must try iso8859-1 first (GNU
    // src/font.c:3230-3236), skipping FileIcons and picking LatinText.
    let selected = resolver
        .resolve_face_font(
            "UnavailableFamily",
            Some("PfEd"),
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
        )
        .expect("LatinText fallback");
    assert_eq!(
        selected.family(),
        "LatinText",
        "ASCII face fallback must try DEFAULT_ENCODING (iso8859-1) before unconstrained listing"
    );

    // Explicitly requested ASCII-only family still wins via the ascii-0 pass
    // before relaxing the family to nil.
    let explicit_ascii = resolver
        .resolve_face_font(
            "AsciiOnly",
            Some("PfEd"),
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
        )
        .expect("AsciiOnly explicit family");
    assert_eq!(explicit_ascii.family(), "AsciiOnly");
}

#[test]
fn realized_fontset_disjoint_ranges_keep_independent_opened_fonts() {
    struct DisjointRangeBackend;

    impl FontBackend for DisjointRangeBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }
        fn charless_discovery(&self) -> crate::font_backend::CharlessDiscovery {
            crate::font_backend::CharlessDiscovery::NamedFamilies
        }
        fn list_families(&self) -> Vec<FontFamilyName> {
            vec![FontFamilyName::new("RangeFam").expect("family")]
        }
        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }
        fn family_prefers_monospace(&self, _family: &str) -> bool {
            false
        }
        fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
            if !matches!(&query.scope, FontCandidateScope::Family(f) if f.as_str() == "RangeFam") {
                return Vec::new();
            }
            let make = |path: &str, weight: u16| {
                let mut c = candidate("RangeFam", weight, FontSlant::Normal, 0);
                c.matched.identity = ResolvedFontIdentity::from_file(path, 0, None);
                c.matched.locator =
                    PlatformFontCandidateLocator::File(FontFileAsset::new(path, 0).expect("path"));
                c
            };
            match query.required.single_char() {
                // Primary sibling (weight 400) covers neither α nor Ж.
                None => vec![make("/fonts/Primary.ttf", 400)],
                // α only covered by lower-ranked weight-700 sibling.
                Some('α') => vec![make("/fonts/FallbackBoth.ttf", 700)],
                // Ж covered by better-ranked weight-500 sibling AND weight-700 sibling.
                Some('Ж') => vec![
                    make("/fonts/BetterForCyr.ttf", 500),
                    make("/fonts/FallbackBoth.ttf", 700),
                ],
                _ => Vec::new(),
            }
        }
        fn opened_font_has_char(&self, matched: &PlatformFontMatch, ch: char) -> bool {
            match matched.file_path() {
                Some("/fonts/Primary.ttf") => false,
                Some("/fonts/BetterForCyr.ttf") => ch == 'Ж',
                Some("/fonts/FallbackBoth.ttf") => matches!(ch, 'α' | 'Ж'),
                _ => false,
            }
        }
        fn advance_catalog_generation(&mut self) {}
        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    let _eval = hold_fontset(
        r#"(progn
             (set-fontset-font t '(#x3B1 . #x3B1) (font-spec :family "RangeFam"))
             (set-fontset-font t '(#x416 . #x416) (font-spec :family "RangeFam")))"#,
    );
    let resolver = FontResolver::new(Box::new(DisjointRangeBackend));
    let face_id = crate::font::fallback_order::FaceFontsetId {
        frame: 86,
        face: 1,
        face_epoch: 1,
    };

    let greek = resolver
        .resolve_character(
            "OtherFace",
            None,
            None,
            'α',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
        )
        .font
        .expect("greek font");
    assert_eq!(greek.file_path(), Some("/fonts/FallbackBoth.ttf"));

    // Disjoint range for 'Ж' must select its own better sibling rather than
    // reusing 'α''s opened fallback font.
    let cyr = resolver
        .resolve_character(
            "OtherFace",
            None,
            None,
            'Ж',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
        )
        .font
        .expect("cyrillic font");
    assert_eq!(
        cyr.file_path(),
        Some("/fonts/BetterForCyr.ttf"),
        "disjoint fontset ranges must not share realized opened-font state"
    );
}

#[test]
fn resolve_character_with_preferred_charset_promotes_matching_repertory_and_caches_separately() {
    struct CharsetPropBackend;

    impl FontBackend for CharsetPropBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }
        fn charless_discovery(&self) -> crate::font_backend::CharlessDiscovery {
            crate::font_backend::CharlessDiscovery::NamedFamilies
        }
        fn list_families(&self) -> Vec<FontFamilyName> {
            vec![
                FontFamilyName::new("FaceMono").expect("family"),
                FontFamilyName::new("IsoSans").expect("family"),
            ]
        }
        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }
        fn family_prefers_monospace(&self, family: &str) -> bool {
            family == "FaceMono"
        }
        fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
            let make = |family: &str, path: &str| {
                let mut c = candidate(family, 400, FontSlant::Normal, 0);
                c.matched.identity = ResolvedFontIdentity::from_file(path, 0, None);
                c.matched.locator =
                    PlatformFontCandidateLocator::File(FontFileAsset::new(path, 0).expect("path"));
                c
            };
            match &query.scope {
                FontCandidateScope::Family(f) if f.as_str() == "FaceMono" => {
                    vec![make("FaceMono", "/fonts/FaceMono.ttf")]
                }
                FontCandidateScope::Family(f) if f.as_str() == "IsoSans" => {
                    vec![make("IsoSans", "/fonts/IsoSans.ttf")]
                }
                _ => Vec::new(),
            }
        }
        fn opened_font_has_char(&self, matched: &PlatformFontMatch, ch: char) -> bool {
            matches!(
                (matched.file_path(), ch),
                (Some("/fonts/FaceMono.ttf"), 'é' | 'a') | (Some("/fonts/IsoSans.ttf"), 'é' | 'a')
            )
        }
        fn advance_catalog_generation(&mut self) {}
        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    // Bind `font-encoding-alist` so `iso8859-1` receives repertory `iso-8859-1`,
    // matching GNU's `fontset.el` setup.
    let _eval = hold_fontset(
        r#"(let ((font-encoding-alist
                  '(("iso8859-1" . iso-8859-1)
                    ("iso10646-1" . unicode-bmp))))
             (set-fontset-font t ?é (font-spec :registry "iso10646-1"))
             (set-fontset-font t ?é
                               (font-spec :family "IsoSans" :registry "iso8859-1")
                               nil 'append))"#,
    );
    let resolver = FontResolver::new(Box::new(CharsetPropBackend));
    let face_id = crate::font::fallback_order::FaceFontsetId {
        frame: 87,
        face: 1,
        face_epoch: 1,
    };

    // Without an explicit `charset` property, the ASCII face family (`FaceMono`)
    // wins via the first `(iso10646-1)` entry.
    let plain = resolver
        .resolve_character_with_charset(
            "FaceMono",
            None,
            None,
            'é',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
            None,
        )
        .font
        .expect("plain font");
    assert_eq!(plain.family(), "FaceMono");

    // With explicit `charset` property `iso-8859-1`, the second entry
    // `("IsoSans" . "iso8859-1")` must be promoted and cached independently
    // from the plain `None` answer.
    let promoted = resolver
        .resolve_character_with_charset(
            "FaceMono",
            None,
            None,
            'é',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
            Some(intern("iso-8859-1")),
        )
        .font
        .expect("promoted font");
    assert_eq!(promoted.family(), "IsoSans");

    // Re-querying plain `None` must still return `FaceMono` (no cache poisoning).
    let plain_again = resolver
        .resolve_character_with_charset(
            "FaceMono",
            None,
            None,
            'é',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
            None,
        )
        .font
        .expect("plain font again");
    assert_eq!(plain_again.family(), "FaceMono");

    // Detached worker policy (`FrozenCharacterPolicies`) must preserve the exact
    // same `preferred_charset` separation without touching Lisp.
    let make_req = |preferred_charset| WorkerFontsetPolicyRequest {
        family: "FaceMono",
        foundry: None,
        fontset_name: None,
        preferred_charset,
        ch: 'é',
        weight: 400,
        slant: FontSlant::Normal,
        width: FontWidth::Normal,
        size: selection_size(),
        fontset: face_id,
    };
    let policy = FrozenCharacterPolicies::capture_for_fontsets_and_primary_families(
        &["FaceMono"],
        &[make_req(None), make_req(Some(intern("iso-8859-1")))],
        1024 * 1024,
    )
    .expect("capture worker policy with distinct preferred_charset queries");
    let mut worker = FontResolver::new(Box::new(CharsetPropBackend));
    worker.install_worker_policy(std::sync::Arc::new(policy));
    let worker_plain = worker
        .resolve_character_with_charset(
            "FaceMono",
            None,
            None,
            'é',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
            None,
        )
        .font
        .expect("worker plain font");
    let worker_promoted = worker
        .resolve_character_with_charset(
            "FaceMono",
            None,
            None,
            'é',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
            Some(intern("iso-8859-1")),
        )
        .font
        .expect("worker promoted font");
    assert_eq!(worker_plain.family(), "FaceMono");
    assert_eq!(worker_promoted.family(), "IsoSans");

    // Detached OS worker thread with its own private thread-local
    // `CHARSET_REGISTRY` must still match an owner-defined charset alias
    // (`review-latin` -> `iso-8859-1`) captured on the evaluator thread,
    // even when the fontset repertory uses the canonical name `iso-8859-1`
    // and the query uses the alias `review-latin` (so raw SymId equality is false).
    drop(_eval);
    let _eval_alias = hold_fontset(
        r#"(progn
             (if (null (charsetp 'review-latin))
                 (define-charset-alias 'review-latin 'iso-8859-1))
             (let ((font-encoding-alist
                    '(("iso8859-1" . iso-8859-1)
                      ("iso10646-1" . unicode-bmp))))
               (set-fontset-font t ?é (font-spec :registry "iso10646-1"))
               (set-fontset-font t ?é
                                 (font-spec :family "IsoSans" :registry "iso8859-1")
                                 nil 'append)))"#,
    );
    let alias_sym = intern("review-latin");
    let alias_policy = FrozenCharacterPolicies::capture_for_fontsets_and_primary_families(
        &["FaceMono"],
        &[
            WorkerFontsetPolicyRequest {
                family: "FaceMono",
                foundry: None,
                fontset_name: None,
                preferred_charset: Some(alias_sym),
                ch: 'é',
                weight: 400,
                slant: FontSlant::Normal,
                width: FontWidth::Normal,
                size: selection_size(),
                fontset: face_id,
            },
            WorkerFontsetPolicyRequest {
                family: "FaceMono",
                foundry: None,
                fontset_name: None,
                preferred_charset: None,
                ch: 'é',
                weight: 400,
                slant: FontSlant::Normal,
                width: FontWidth::Normal,
                size: selection_size(),
                fontset: face_id,
            },
        ],
        1024 * 1024,
    )
    .expect("capture alias worker policy on evaluator thread");
    let alias_policy = std::sync::Arc::new(alias_policy);
    let (detached_plain, detached_alias) = std::thread::spawn(move || {
        // Confirm this detached thread's private CHARSET_REGISTRY does NOT know
        // the owner-defined alias `review-latin`.
        assert_eq!(
            neovm_core::emacs_core::charset::charset_canonical_name(alias_sym),
            alias_sym,
            "detached thread must not share the owner's thread-local charset alias"
        );
        let mut detached_worker = FontResolver::new(Box::new(CharsetPropBackend));
        detached_worker.install_worker_policy(alias_policy);
        let plain = detached_worker
            .resolve_character_with_charset(
                "FaceMono",
                None,
                None,
                'é',
                400,
                FontSlant::Normal,
                FontWidth::Normal,
                selection_size(),
                face_id,
                None,
            )
            .font
            .expect("detached plain")
            .family()
            .to_owned();
        let aliased = detached_worker
            .resolve_character_with_charset(
                "FaceMono",
                None,
                None,
                'é',
                400,
                FontSlant::Normal,
                FontWidth::Normal,
                selection_size(),
                face_id,
                Some(alias_sym),
            )
            .font
            .expect("detached aliased")
            .family()
            .to_owned();
        (plain, aliased)
    })
    .join()
    .expect("detached worker thread");
    assert_eq!(detached_plain, "FaceMono");
    assert_eq!(
        detached_alias, "IsoSans",
        "detached worker thread must preserve owner-thread charset alias equivalence"
    );
}

#[test]
fn resolve_character_with_preferred_charset_overrides_warm_fallback_order() {
    struct FallbackCharsetBackend;

    impl FontBackend for FallbackCharsetBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }
        fn charless_discovery(&self) -> crate::font_backend::CharlessDiscovery {
            crate::font_backend::CharlessDiscovery::NamedFamilies
        }
        fn list_families(&self) -> Vec<FontFamilyName> {
            vec![
                FontFamilyName::new("FallbackA").expect("family"),
                FontFamilyName::new("FallbackB").expect("family"),
            ]
        }
        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }
        fn family_prefers_monospace(&self, _family: &str) -> bool {
            false
        }
        fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
            let make = |family: &str, path: &str| {
                let mut c = candidate(family, 400, FontSlant::Normal, 0);
                c.matched.identity = ResolvedFontIdentity::from_file(path, 0, None);
                c.matched.locator =
                    PlatformFontCandidateLocator::File(FontFileAsset::new(path, 0).expect("path"));
                c
            };
            match &query.scope {
                FontCandidateScope::Family(f) if f.as_str() == "FallbackA" => {
                    vec![make("FallbackA", "/fonts/FallbackA.ttf")]
                }
                FontCandidateScope::Family(f) if f.as_str() == "FallbackB" => {
                    vec![make("FallbackB", "/fonts/FallbackB.ttf")]
                }
                _ => Vec::new(),
            }
        }
        fn opened_font_has_char(&self, matched: &PlatformFontMatch, ch: char) -> bool {
            matches!(
                (matched.file_path(), ch),
                (Some("/fonts/FallbackA.ttf"), 'é') | (Some("/fonts/FallbackB.ttf"), 'é')
            )
        }
        fn advance_catalog_generation(&mut self) {}
        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    // Configure fallback entries [FallbackA (iso10646-1), FallbackB (iso8859-1)]
    // with no specific range for 'é' so resolution runs through the fallback
    // group (`order_stage_fallback_entries`).
    let _eval = hold_fontset(
        r#"(let ((font-encoding-alist
                  '(("iso8859-1" . iso-8859-1)
                    ("iso10646-1" . unicode-bmp))))
             (set-fontset-font t nil (font-spec :family "FallbackA" :registry "iso10646-1"))
             (set-fontset-font t nil
                               (font-spec :family "FallbackB" :registry "iso8859-1")
                               nil 'append))"#,
    );
    let resolver = FontResolver::new(Box::new(FallbackCharsetBackend));
    let face_id = crate::font::fallback_order::FaceFontsetId {
        frame: 88,
        face: 1,
        face_epoch: 1,
    };

    // Warm the stored fallback order with a plain lookup: FallbackA wins and
    // stores [FallbackA, FallbackB] in FallbackOrder.
    let plain = resolver
        .resolve_character_with_charset(
            "OtherFace",
            None,
            None,
            'é',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
            None,
        )
        .font
        .expect("warm plain fallback");
    assert_eq!(plain.family(), "FallbackA");

    // A subsequent annotated lookup with `preferred_charset = Some(iso-8859-1)`
    // must apply repertory preference AFTER restoring stored fallback order and
    // select FallbackB instead of being overridden by stored [FallbackA, FallbackB].
    let annotated = resolver
        .resolve_character_with_charset(
            "OtherFace",
            None,
            None,
            'é',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
            Some(intern("iso-8859-1")),
        )
        .font
        .expect("annotated fallback");
    assert_eq!(
        annotated.family(),
        "FallbackB",
        "explicit preferred_charset must take effect after stored fallback ordering"
    );
}

#[test]
fn resolve_character_with_preferred_charset_preserves_distinct_repertory_on_duplicate_fallback_spec()
 {
    struct DuplicateFallbackBackend;

    impl FontBackend for DuplicateFallbackBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }
        fn charless_discovery(&self) -> crate::font_backend::CharlessDiscovery {
            crate::font_backend::CharlessDiscovery::NamedFamilies
        }
        fn list_families(&self) -> Vec<FontFamilyName> {
            vec![
                FontFamilyName::new("FallbackA").expect("family"),
                FontFamilyName::new("FallbackB").expect("family"),
            ]
        }
        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }
        fn family_prefers_monospace(&self, _family: &str) -> bool {
            false
        }
        fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
            let make = |family: &str, path: &str| {
                let mut c = candidate(family, 400, FontSlant::Normal, 0);
                c.matched.identity = ResolvedFontIdentity::from_file(path, 0, None);
                c.matched.locator =
                    PlatformFontCandidateLocator::File(FontFileAsset::new(path, 0).expect("path"));
                c
            };
            match &query.scope {
                FontCandidateScope::Family(f) if f.as_str() == "FallbackA" => {
                    vec![make("FallbackA", "/fonts/FallbackA.ttf")]
                }
                FontCandidateScope::Family(f) if f.as_str() == "FallbackB" => {
                    vec![make("FallbackB", "/fonts/FallbackB.ttf")]
                }
                _ => Vec::new(),
            }
        }
        fn opened_font_has_char(&self, matched: &PlatformFontMatch, ch: char) -> bool {
            matches!(
                (matched.file_path(), ch),
                (Some("/fonts/FallbackA.ttf"), 'é') | (Some("/fonts/FallbackB.ttf"), 'é')
            )
        }
        fn advance_catalog_generation(&mut self) {}
        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    // Append [FallbackB/no-repertory, FallbackA/no-repertory, FallbackA/iso-8859-1]
    // where both FallbackA entries have identical stripped rendering keys
    // (`family = "FallbackA"`, `registry = "iso10646-1"`) and equal encoding
    // ranks, differing only in repertory metadata.
    let _eval = hold_fontset(
        r#"(progn
             (let ((font-encoding-alist '(("iso10646-1" unicode))))
               (set-fontset-font t nil (font-spec :family "FallbackB" :registry "iso10646-1"))
               (set-fontset-font t nil (font-spec :family "FallbackA" :registry "iso10646-1")
                                 nil 'append))
             (let ((font-encoding-alist '(("iso10646-1" unicode . iso-8859-1))))
               (set-fontset-font t nil (font-spec :family "FallbackA" :registry "iso10646-1")
                                 nil 'append)))"#,
    );
    let resolver = FontResolver::new(Box::new(DuplicateFallbackBackend));
    let face_id = crate::font::fallback_order::FaceFontsetId {
        frame: 89,
        face: 1,
        face_epoch: 1,
    };

    // Warm fallback order with plain lookup -> FallbackB wins.
    let plain = resolver
        .resolve_character_with_charset(
            "OtherFace",
            None,
            None,
            'é',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
            None,
        )
        .font
        .expect("plain fallback");
    assert_eq!(plain.family(), "FallbackB");

    // Annotated `iso-8859-1` lookup must preserve the second FallbackA entry's
    // repertory rather than losing it when `order_fallback_group` deduplicates
    // stripped rendering keys.
    let annotated = resolver
        .resolve_character_with_charset(
            "OtherFace",
            None,
            None,
            'é',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
            Some(intern("iso-8859-1")),
        )
        .font
        .expect("annotated fallback");
    assert_eq!(
        annotated.family(),
        "FallbackA",
        "repertory-distinct duplicate fallback spec must remain visible for preferred_charset"
    );

    // Ordering case: [FallbackA/no-repertory, FallbackB/iso-8859-1, FallbackA/iso-8859-1].
    // Retaining the duplicate FallbackA/iso-8859-1 must NOT pull it ahead of
    // FallbackB/iso-8859-1; stored order must keep FallbackB ahead of the second
    // FallbackA so an `iso-8859-1` lookup selects FallbackB.
    drop(_eval);
    let _eval = hold_fontset(
        r#"(progn
             (let ((font-encoding-alist '(("iso10646-1" unicode))))
               (set-fontset-font t nil (font-spec :family "FallbackA" :registry "iso10646-1")))
             (let ((font-encoding-alist '(("iso10646-1" unicode . iso-8859-1))))
               (set-fontset-font t nil (font-spec :family "FallbackB" :registry "iso10646-1")
                                 nil 'append)
               (set-fontset-font t nil (font-spec :family "FallbackA" :registry "iso10646-1")
                                 nil 'append)))"#,
    );
    let resolver2 = FontResolver::new(Box::new(DuplicateFallbackBackend));
    let face_id2 = crate::font::fallback_order::FaceFontsetId {
        frame: 90,
        face: 1,
        face_epoch: 1,
    };
    let plain2 = resolver2
        .resolve_character_with_charset(
            "OtherFace",
            None,
            None,
            'é',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id2,
            None,
        )
        .font
        .expect("plain fallback 2");
    assert_eq!(plain2.family(), "FallbackA");

    let annotated2 = resolver2
        .resolve_character_with_charset(
            "OtherFace",
            None,
            None,
            'é',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id2,
            Some(intern("iso-8859-1")),
        )
        .font
        .expect("annotated fallback 2");
    assert_eq!(
        annotated2.family(),
        "FallbackB",
        "later duplicate FallbackA/iso-8859-1 must not leapfrog earlier FallbackB/iso-8859-1"
    );
}

#[test]
fn realized_fontset_keeps_opened_font_history_separate_for_repertory_distinct_fallbacks() {
    struct SharedSpecFallbackBackend;

    impl FontBackend for SharedSpecFallbackBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }
        fn charless_discovery(&self) -> crate::font_backend::CharlessDiscovery {
            crate::font_backend::CharlessDiscovery::NamedFamilies
        }
        fn list_families(&self) -> Vec<FontFamilyName> {
            vec![FontFamilyName::new("SharedFam").expect("family")]
        }
        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }
        fn family_prefers_monospace(&self, _family: &str) -> bool {
            false
        }
        fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
            if !matches!(&query.scope, FontCandidateScope::Family(f) if f.as_str() == "SharedFam") {
                return Vec::new();
            }
            let make = |path: &str, weight: u16| {
                let mut c = candidate("SharedFam", weight, FontSlant::Normal, 0);
                c.matched.identity = ResolvedFontIdentity::from_file(path, 0, None);
                c.matched.locator =
                    PlatformFontCandidateLocator::File(FontFileAsset::new(path, 0).expect("path"));
                c
            };
            match query.required.single_char() {
                // Phase 1 opens F1 (covers 'é', not 'β').
                None => vec![make("/fonts/SharedF1.ttf", 400)],
                // Phase 2 for 'β' opens F2 (covers both 'é' and 'β').
                Some('β') => vec![make("/fonts/SharedF2.ttf", 700)],
                _ => vec![make("/fonts/SharedF1.ttf", 400)],
            }
        }
        fn opened_font_has_char(&self, matched: &PlatformFontMatch, ch: char) -> bool {
            match matched.file_path() {
                Some("/fonts/SharedF1.ttf") => ch == 'é',
                Some("/fonts/SharedF2.ttf") => matches!(ch, 'é' | 'β'),
                _ => false,
            }
        }
        fn advance_catalog_generation(&mut self) {}
        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    // Two fallback definitions with identical rendering spec (`SharedFam`,
    // `iso10646-1`) and distinct built-in repertories (`iso-8859-1` vs `ascii`).
    let _eval = hold_fontset(
        r#"(progn
             (let ((font-encoding-alist '(("iso10646-1" unicode . iso-8859-1))))
               (set-fontset-font t nil (font-spec :family "SharedFam" :registry "iso10646-1")))
             (let ((font-encoding-alist '(("iso10646-1" unicode . ascii))))
               (set-fontset-font t nil (font-spec :family "SharedFam" :registry "iso10646-1")
                                 nil 'append)))"#,
    );
    let resolver = FontResolver::new(Box::new(SharedSpecFallbackBackend));
    let face_id = crate::font::fallback_order::FaceFontsetId {
        frame: 91,
        face: 1,
        face_epoch: 1,
    };

    // 1. Resolve 'é' with iso-8859-1 -> opens SharedF1 under iso-8859-1's def.
    let first_l = resolver
        .resolve_character_with_charset(
            "OtherFace",
            None,
            None,
            'é',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
            Some(intern("iso-8859-1")),
        )
        .font
        .expect("iso-8859-1 first");
    assert_eq!(first_l.file_path(), Some("/fonts/SharedF1.ttf"));

    // 2. Resolve 'β' with ascii -> opens SharedF2 and promotes it under
    // ascii's own def (must not mutate iso-8859-1's opened-font vector).
    let g_res = resolver
        .resolve_character_with_charset(
            "OtherFace",
            None,
            None,
            'β',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
            Some(intern("ascii")),
        )
        .font
        .expect("ascii beta");
    assert_eq!(g_res.file_path(), Some("/fonts/SharedF2.ttf"));

    // 3. Re-resolving 'é' with iso-8859-1 (even after iso-8859-2 invalidated
    // the fallback order stamp) must still return SharedF1 from iso-8859-1's
    // independent opened-font history.
    let second_l = resolver
        .resolve_character_with_charset(
            "OtherFace",
            None,
            None,
            'é',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
            Some(intern("iso-8859-1")),
        )
        .font
        .expect("iso-8859-1 second");
    assert_eq!(
        second_l.file_path(),
        Some("/fonts/SharedF1.ttf"),
        "repertory-distinct fallback defs must not share opened-font history"
    );
}

#[test]
fn realized_fontset_skips_unsupported_legacy_registry_promoted_by_preferred_charset() {
    struct EthiopicCharsetBackend {
        unconstrained_queries: Arc<AtomicUsize>,
    }

    impl FontBackend for EthiopicCharsetBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }
        fn charless_discovery(&self) -> crate::font_backend::CharlessDiscovery {
            crate::font_backend::CharlessDiscovery::Full
        }
        fn list_families(&self) -> Vec<FontFamilyName> {
            vec![
                FontFamilyName::new("Unifont-JP").expect("family"),
                FontFamilyName::new("Noto Serif Ethiopic").expect("family"),
            ]
        }
        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }
        fn family_prefers_monospace(&self, _family: &str) -> bool {
            false
        }
        fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
            let make = |family: &str, path: &str| {
                let mut c = candidate(family, 400, FontSlant::Normal, 0);
                c.matched.identity = ResolvedFontIdentity::from_file(path, 0, None);
                c.matched.locator =
                    PlatformFontCandidateLocator::File(FontFileAsset::new(path, 0).expect("path"));
                c
            };
            if matches!(query.scope, FontCandidateScope::Family(_)) {
                return Vec::new();
            }
            if query.charset_ranges.is_empty() {
                self.unconstrained_queries.fetch_add(1, Ordering::Relaxed);
                // If an unsupported registry (`ethiopic-unicode`) leaks into an
                // unconstrained query, Unifont-JP would be returned first.
                return vec![
                    make("Unifont-JP", "/fonts/UnifontJP.ttf"),
                    make("Noto Serif Ethiopic", "/fonts/NotoSerifEthiopic.ttf"),
                ];
            }
            // `:script ethiopic` asks for representative U+1208 (ለ), which only
            // Noto Serif Ethiopic satisfies in this catalog.
            if query
                .charset_ranges
                .iter()
                .any(|&(from, to)| from <= 0x1208 && 0x1208 <= to)
            {
                return vec![make("Noto Serif Ethiopic", "/fonts/NotoSerifEthiopic.ttf")];
            }
            Vec::new()
        }
        fn opened_font_has_char(&self, matched: &PlatformFontMatch, ch: char) -> bool {
            match matched.file_path() {
                Some("/fonts/UnifontJP.ttf") => ch == 'ሠ',
                Some("/fonts/NotoSerifEthiopic.ttf") => matches!(ch, 'ለ' | 'ሠ'),
                _ => false,
            }
        }
        fn advance_catalog_generation(&mut self) {}
        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    // Mirror GNU `fontset.el` for `ethiopic`:
    //   (:registry "iso10646-1" :script ethiopic)
    //   (:registry "ethiopic-unicode")  <-- repertory = ethiopic
    // When `charset=ethiopic` text property promotes `ethiopic-unicode` ahead
    // of `:script ethiopic`, GNU `ftfont_spec_pattern` rejects `ethiopic-unicode`
    // (`fc_charset_idx < 0`) so `:script ethiopic` selects Noto Serif Ethiopic
    // instead of running an unconstrained query that picks Unifont-JP.
    let _eval = hold_fontset(
        r#"(progn
             (let ((script-table (make-char-table 'script))
                   (script-representative-chars '((ethiopic #x1208)))
                   (font-encoding-alist '(("ethiopic-unicode" . (unicode-bmp . ethiopic))
                                          ("iso10646-1" . unicode))))
               (set-char-table-range script-table '(#x1200 . #x137f) 'ethiopic)
               (let ((char-script-table script-table))
                 (set-fontset-font t '(#x1200 . #x137f)
                                   (font-spec :registry "iso10646-1" :script 'ethiopic))
                 (set-fontset-font t '(#x1200 . #x137f)
                                   (font-spec :registry "ethiopic-unicode")
                                   nil 'append))))"#,
    );
    let unconstrained_queries = Arc::new(AtomicUsize::new(0));
    let resolver = FontResolver::new(Box::new(EthiopicCharsetBackend {
        unconstrained_queries: Arc::clone(&unconstrained_queries),
    }));
    let face_id = crate::font::fallback_order::FaceFontsetId {
        frame: 92,
        face: 1,
        face_epoch: 1,
    };

    let res = resolver
        .resolve_character_with_charset(
            "JetBrainsMono Nerd Font",
            None,
            None,
            'ሠ',
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            selection_size(),
            face_id,
            Some(intern("ethiopic")),
        )
        .font
        .expect("ethiopic font should resolve through :script ethiopic");
    assert_eq!(res.family(), "Noto Serif Ethiopic");
    assert_eq!(
        unconstrained_queries.load(Ordering::Relaxed),
        0,
        "unsupported registry ethiopic-unicode must not issue an unconstrained catalog query"
    );
}
