use super::CoreTextBackend;
use super::core_text_calls::{fallback_family_matches, font_family_name, font_postscript_name};
use crate::font::resolver::{FontEntityQuery, FontResolver};
use crate::font_backend::FontFamilyName;
use crate::font_backend::ProcessFontRegistration;
use neovm_core::emacs_core::eval::FontSpecSelection;
use neovm_core::face::{FontSlant, FontWeight, FontWidth};
use std::path::Path;

fn fixture_name(face: &ttf_parser::Face<'_>, name_id: u16) -> Option<String> {
    face.names()
        .into_iter()
        .find(|name| name.name_id == name_id && name.is_unicode())
        .and_then(|name| name.to_string())
}

#[test]
fn registered_coretext_thin_fixture_enumerates_and_opens_with_normal_preference() {
    let path = neomacs_test_fonts::mplus_1_code_thin();
    let bytes = std::fs::read(path).expect("pinned Thin fixture bytes");
    let face = ttf_parser::Face::parse(&bytes, 0).expect("pinned Thin SFNT");
    let postscript = fixture_name(&face, ttf_parser::name_id::POST_SCRIPT_NAME)
        .expect("fixture PostScript identity");
    let _registration = ProcessFontRegistration::new(path);
    let resolver = FontResolver::new(Box::new(CoreTextBackend::default()));

    // CoreText may expose the legacy family instead of the SFNT typographic
    // family. Discover its actual catalog name through the public resolver;
    // the fixture's exact PostScript identity excludes installed siblings.
    let discovered = resolver
        .resolve_entity(&FontEntityQuery::new(None).with_postscript_name(&postscript))
        .expect("registered fixture appears in the CoreText catalog");
    assert_eq!(
        Path::new(
            discovered
                .matched
                .file_path()
                .expect("registered fixture URL")
        )
        .canonicalize()
        .expect("selected fixture file"),
        path.canonicalize().expect("pinned fixture file")
    );
    let thin = FontEntityQuery::new(FontFamilyName::new(discovered.matched.family()))
        .with_postscript_name(&postscript)
        .with_weight(100)
        .with_slant(FontSlant::Normal)
        .with_width(FontWidth::Normal);
    let entity = resolver
        .resolve_entity(&thin)
        .expect("CoreText Thin matches GNU's Thin weight category");
    assert_eq!(
        entity.matched.identity.postscript_name.as_deref(),
        Some(postscript.as_str())
    );
    assert_eq!(
        FontWeight::from_css_weight(entity.matched.weight().expect("CoreText weight"))
            .gnu_numeric(),
        FontWeight::THIN.gnu_numeric()
    );
    assert_eq!(entity.matched.identity, discovered.matched.identity);

    let normal = thin.with_weight(400);
    assert!(
        resolver.resolve_entity(&normal).is_none(),
        "enumeration must keep Normal distinct from the pinned Thin face"
    );
    let opened = resolver
        .open_entity(&normal.with_selection(FontSpecSelection::OpenBySpec), 20)
        .expect("normal opening preference can fall back to the available Thin face");
    assert_eq!(opened.entity.matched.identity, entity.matched.identity);
    assert_eq!(opened.metrics.pixel_size, 20);
    assert!(opened.metrics.ascent > 0);
    assert!(opened.metrics.descent >= 0);
    assert!(opened.metrics.height > 0);
    assert!(opened.metrics.max_width > 0);
    assert!(opened.metrics.space_width > 0);

    // fontdb and CoreText can attach different diagnostic names to the same
    // file identity. Neither a different name nor an absent one may hide it.
    use crate::font_backend::{
        FontBackend, FontCandidateQuery, FontCandidateScope, RequiredFontCoverage, TextDirection,
    };
    let query = FontCandidateQuery {
        scope: FontCandidateScope::Family(
            FontFamilyName::new(discovered.matched.family()).unwrap(),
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
    for postscript_name in [Some("DifferentFontdbPostScriptName".to_owned()), None] {
        let mut identity = discovered.matched.identity.clone();
        identity.postscript_name = postscript_name;
        assert_eq!(identity, discovered.matched.identity);
        let backend = CoreTextBackend::default();
        let matches = backend.list_candidates_for_identity(&query, &identity);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].matched.identity, identity);
        assert_eq!(
            matches[0].matched.identity.postscript_name.as_deref(),
            Some(postscript.as_str())
        );
        let files = backend.file_faces.lock().unwrap();
        assert_eq!(files.len(), 1, "exact lookup only reads the selected file");
        assert!(files.contains_key(Path::new(identity.file_path.as_deref().unwrap())));
    }
}

#[test]
fn exact_identity_miss_does_not_read_unrelated_font_files() {
    use crate::font_backend::{
        FontBackend, FontCandidateQuery, FontCandidateScope, RequiredFontCoverage, TextDirection,
    };
    use neomacs_display_protocol::font::{FontBackendKind, ResolvedFontIdentity};

    let backend = CoreTextBackend::default();
    let query = FontCandidateQuery {
        scope: FontCandidateScope::Family(
            FontFamilyName::new(backend.resolve_family("monospace")).unwrap(),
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
    assert!(!super::core_text_calls::candidates(&super::CandidateQueryKey::of(&query)).is_empty());
    let identity = ResolvedFontIdentity::from_native_with_variations(
        FontBackendKind::CoreText,
        "coretext:missing-fixture#0".into(),
        0,
        Some("NeomacsMissingExactIdentityFixture".into()),
        Vec::new(),
    );
    assert!(
        backend
            .list_candidates_for_identity(&query, &identity)
            .is_empty()
    );
    assert!(
        backend.file_faces.lock().unwrap().is_empty(),
        "an exact PostScript miss must not open unrelated candidate files"
    );

    // Passing the cheap prefilter is not enough: the complete stable key
    // must still match, including the file/instance key.
    let selected = backend.list_candidates(&query).into_iter().next().unwrap();
    assert_eq!(
        backend.list_candidates_for_identity(&query, &selected.matched.identity),
        vec![selected.clone()]
    );
    let mut wrong_key = selected.matched.identity;
    wrong_key.stable_key.push_str("-different-instance");
    // The path prefilter cannot distinguish faces/instances in one file;
    // disambiguating them requires resolving the file identity. Use a
    // fresh backend so the earlier list_candidates cache cannot hide that.
    let fresh = CoreTextBackend::default();
    assert!(
        fresh
            .list_candidates_for_identity(&query, &wrong_key)
            .is_empty()
    );
}

#[test]
fn native_identity_prefilter_uses_the_stable_key_even_with_an_opaque_url() {
    use neomacs_display_protocol::font::{FontBackendKind, ResolvedFontIdentity};

    let candidate = super::core_text_calls::Candidate {
        path: Some("/opaque/font-container".into()),
        postscript_name: "NativeFixture".into(),
        family: "Fixture".into(),
        weight: 400,
        slant: FontSlant::Normal,
        width: FontWidth::Normal,
        spacing: 0,
        variation_coords: Vec::new(),
        bold_trait: false,
    };
    // A URL is not proof that ttf-parser can open the container. Keep this
    // candidate's native fallback even when its diagnostic name differs.
    let mut identity = ResolvedFontIdentity::from_native_with_variations(
        FontBackendKind::CoreText,
        "coretext:NativeFixture#0".into(),
        0,
        Some("DifferentDiagnosticName".into()),
        Vec::new(),
    );
    assert!(CoreTextBackend::candidate_may_match_identity(
        &candidate, &identity
    ));
    identity.postscript_name = None;
    assert!(CoreTextBackend::candidate_may_match_identity(
        &candidate, &identity
    ));
    identity.stable_key.push_str("-different-instance");
    assert!(!CoreTextBackend::candidate_may_match_identity(
        &candidate, &identity
    ));
}

#[test]
fn fallback_family_accepts_only_available_or_exactly_resolved_names() {
    assert!(fallback_family_matches("Helvetica", true, None));
    assert!(fallback_family_matches(
        "Helvetica",
        false,
        Some("helvetica")
    ));
    assert!(!fallback_family_matches("Helvetica", false, Some("Arial")));
    // A NULL CTFontCopyFamilyName result must decline the best-match face
    // rather than panic or treat it as an exact resolution (#673).
    assert!(!fallback_family_matches("Helvetica", false, None));
}

#[test]
fn coretext_font_names_are_reported_as_options() {
    let name = objc2_core_foundation::CFString::from_str("Helvetica");
    let font = unsafe { objc2_core_text::CTFont::with_name(&name, 12.0, std::ptr::null()) };
    assert!(font_family_name(&font).is_some());
    assert!(font_postscript_name(&font).is_some());
}

/// The audited raw declarations must agree with the objc2 wrappers on a font
/// CoreText can describe. This pins the extern signature and the Copy-reference
/// ownership; NULL is exactly the case the wrappers cannot express.
#[test]
fn raw_name_copies_match_the_objc2_wrappers_on_a_describable_font() {
    let name = objc2_core_foundation::CFString::from_str("Helvetica");
    // SAFETY: null is the documented identity matrix and the wrapper owns the
    // Create result for the duration of the test.
    let font = unsafe { objc2_core_text::CTFont::with_name(&name, 12.0, std::ptr::null()) };
    assert_eq!(
        font_family_name(&font),
        Some(unsafe { font.family_name() }.to_string())
    );
    assert_eq!(
        font_postscript_name(&font),
        Some(unsafe { font.post_script_name() }.to_string())
    );
}

/// GNU Emacs 31.1 `macos-ns` (`src/macfont.m:1119-1160`) does not alias
/// `"Sans Serif"` / `"sans-serif"` / `"sans"` to Helvetica (`CTFontUIFontType::User`),
/// so `face-font-family-alternatives` (`lisp/faces.el:136`) can resolve
/// `variable-pitch` and `tab-line` to Tahoma instead of Helvetica.
#[test]
fn coretext_does_not_intercept_sans_serif_ahead_of_face_alternatives() {
    use crate::font_backend::FontBackend as _;

    let backend = CoreTextBackend::default();
    assert_eq!(backend.resolve_family("Sans Serif"), "Sans Serif");
    assert_eq!(backend.resolve_family("sans-serif"), "sans-serif");
    assert_eq!(backend.resolve_family("sans"), "sans");
    assert_ne!(backend.resolve_family("monospace"), "monospace");
}

/// Per-character resolution (`FontResolver::resolve_character`, driven by
/// `char_width_for_realized_face` on cache misses) asks the backend for the
/// family's monospace preference and for candidate lists. Both used to
/// re-enumerate CoreText on every call: `family_fonts` is an XPC round trip
/// to the font daemon, and an empty family match additionally enumerates
/// every available family name. Repeated calls in one catalog generation
/// must collapse to one enumeration each.
#[test]
fn repeated_monospace_and_candidate_queries_enumerate_once_per_generation() {
    use crate::font_backend::{
        FontBackend, FontCandidateQuery, FontCandidateScope, RequiredFontCoverage, TextDirection,
    };

    let backend = CoreTextBackend::default();
    let family = FontFamilyName::new(backend.resolve_family("monospace"))
        .expect("resolved macOS monospace family");

    super::reset_font_enumerations_for_test();
    let expected_monospace = backend.family_prefers_monospace("monospace");
    for _ in 0..7 {
        assert_eq!(
            backend.family_prefers_monospace("monospace"),
            expected_monospace,
            "cached family_prefers_monospace must preserve the uncached result"
        );
    }
    assert_eq!(
        super::family_font_enumerations_for_test(),
        1,
        "family_prefers_monospace must enumerate the family once per generation, not per call"
    );

    let query = FontCandidateQuery {
        scope: FontCandidateScope::Family(family),
        required: RequiredFontCoverage::Any,
        charset_ranges: Vec::new(),
        any_of_chars: None,
        languages: Vec::new(),
        requested_weight: 400,
        requested_slant: FontSlant::Normal,
        requested_width: FontWidth::Normal,
        direction: TextDirection::LeftToRight,
    };
    super::reset_font_enumerations_for_test();
    let mut first = None;
    for _ in 0..8 {
        let got = backend.list_candidates(&query);
        match &first {
            None => first = Some(got),
            Some(expected) => assert_eq!(&got, expected, "cached candidates must not change"),
        }
    }
    assert_eq!(
        super::candidate_enumerations_for_test(),
        1,
        "repeated identical candidate queries must enumerate CoreText once per generation"
    );

    // CoreText enumeration ignores weight/slant/width/direction, so differing
    // only in those fields must reuse the cached entry without re-enumerating.
    let bold_rtl_query = FontCandidateQuery {
        requested_weight: 700,
        requested_slant: FontSlant::Italic,
        requested_width: FontWidth::Condensed,
        direction: TextDirection::RightToLeft,
        ..query.clone()
    };
    assert_eq!(
        backend.list_candidates(&bold_rtl_query),
        *first.as_ref().expect("warm candidate vector")
    );
    assert_eq!(super::candidate_enumerations_for_test(), 1);

    // On a warm candidate cache, identity lookup filters in memory without
    // re-enumerating CoreText.
    let target_identity = first
        .as_ref()
        .and_then(|candidates| candidates.first())
        .expect("at least one monospace candidate")
        .matched
        .identity
        .clone();
    let identity_matches = backend.list_candidates_for_identity(&query, &target_identity);
    assert!(
        !identity_matches.is_empty()
            && identity_matches
                .iter()
                .all(|candidate| candidate.matched.identity == target_identity)
    );
    assert_eq!(super::candidate_enumerations_for_test(), 1);

    // On a cold cache, an identity miss must not populate candidate_cache
    // with a partially filtered list.
    let cold_backend = CoreTextBackend::default();
    super::reset_font_enumerations_for_test();
    let cold_identity_matches = cold_backend.list_candidates_for_identity(&query, &target_identity);
    assert_eq!(cold_identity_matches, identity_matches);
    assert_eq!(super::candidate_enumerations_for_test(), 1);
    let cold_all = cold_backend.list_candidates(&query);
    assert_eq!(cold_all, *first.as_ref().expect("warm candidate vector"));
    assert_eq!(
        super::candidate_enumerations_for_test(),
        2,
        "identity miss must not populate candidate_cache for later unfiltered queries"
    );
}

/// A font installed (or removed) mid-session advances the catalog
/// generation; both caches above must drop their entries there, or a family
/// that just gained a font would keep serving the stale answer until
/// restart. The next call after the bump re-enumerates.
#[test]
fn catalog_generation_advance_invalidates_monospace_and_candidate_caches() {
    use crate::font_backend::{
        FontBackend, FontCandidateQuery, FontCandidateScope, RequiredFontCoverage, TextDirection,
    };

    let mut backend = CoreTextBackend::default();
    let family = FontFamilyName::new(backend.resolve_family("monospace"))
        .expect("resolved macOS monospace family");
    let query = FontCandidateQuery {
        scope: FontCandidateScope::Family(family),
        required: RequiredFontCoverage::Any,
        charset_ranges: Vec::new(),
        any_of_chars: None,
        languages: Vec::new(),
        requested_weight: 400,
        requested_slant: FontSlant::Normal,
        requested_width: FontWidth::Normal,
        direction: TextDirection::LeftToRight,
    };

    let _ = backend.family_prefers_monospace("monospace");
    let _ = backend.list_candidates(&query);
    super::reset_font_enumerations_for_test();
    let _ = backend.family_prefers_monospace("monospace");
    let _ = backend.list_candidates(&query);
    assert_eq!(super::family_font_enumerations_for_test(), 0);
    assert_eq!(super::candidate_enumerations_for_test(), 0);

    backend.advance_catalog_generation();
    assert_eq!(
        backend.family_prefers_monospace("monospace"),
        backend.family_prefers_monospace("monospace")
    );
    assert_eq!(
        super::family_font_enumerations_for_test(),
        1,
        "generation advance must invalidate the monospace cache"
    );
    let _ = backend.list_candidates(&query);
    assert_eq!(
        super::candidate_enumerations_for_test(),
        1,
        "generation advance must invalidate the candidate cache"
    );
}

#[test]
fn candidate_cache_evicts_lru_characters_while_retaining_any_entries() {
    use std::sync::Arc;

    let mut cache = super::CandidateCache::default();
    let any_key = super::CandidateQueryKey {
        scope: super::CandidateScopeKey::All,
        required: super::CandidateRequiredKey::Any,
        charset_ranges: Vec::new(),
        any_of_chars: None,
        languages: Vec::new(),
    };
    let char_key = |ch: char| super::CandidateQueryKey {
        scope: super::CandidateScopeKey::All,
        required: super::CandidateRequiredKey::Character(ch),
        charset_ranges: Vec::new(),
        any_of_chars: None,
        languages: Vec::new(),
    };

    cache.insert(any_key.clone(), Arc::from([]));
    for idx in 0..super::super::candidate_cache::MAX_CANDIDATE_CACHE_ENTRIES {
        let ch = char::from_u32(0x4E00 + idx as u32).expect("valid CJK scalar");
        cache.insert(char_key(ch), Arc::from([]));
    }
    // Touch the oldest character key so `\u{4E01}` becomes the LRU victim.
    assert!(cache.get(&char_key('\u{4E00}')).is_some());
    let overflow_ch =
        char::from_u32(0x4E00 + super::super::candidate_cache::MAX_CANDIDATE_CACHE_ENTRIES as u32)
            .expect("valid scalar");
    cache.insert(char_key(overflow_ch), Arc::from([]));

    assert_eq!(cache.any.len(), 1);
    assert!(
        cache.get(&any_key).is_some(),
        "RequiredFontCoverage::Any entries must survive > MAX_CANDIDATE_CACHE_ENTRIES per-character inserts"
    );
    // Bound Any entries independently so synthetic language tags cannot grow
    // the Any partition without limit.
    let lang_any_key = |idx: usize| super::CandidateQueryKey {
        scope: super::CandidateScopeKey::All,
        required: super::CandidateRequiredKey::Any,
        charset_ranges: Vec::new(),
        any_of_chars: None,
        languages: vec![format!("en-x-{idx}")],
    };
    for idx in 0..super::super::candidate_cache::MAX_ANY_CANDIDATE_CACHE_ENTRIES {
        cache.insert(lang_any_key(idx), Arc::from([]));
    }
    assert_eq!(
        cache.any.len(),
        super::super::candidate_cache::MAX_ANY_CANDIDATE_CACHE_ENTRIES
    );
    assert!(
        cache.get(&any_key).is_none(),
        "Any partition must evict LRU entries once MAX_ANY_CANDIDATE_CACHE_ENTRIES is exceeded"
    );
    assert_eq!(
        cache.specific.len(),
        super::super::candidate_cache::MAX_CANDIDATE_CACHE_ENTRIES
    );
    assert!(
        cache.get(&char_key('\u{4E00}')).is_some(),
        "recently accessed character entry must survive LRU eviction"
    );
    assert!(
        cache.get(&char_key('\u{4E01}')).is_none(),
        "least recently used character entry must be evicted at capacity"
    );
    assert!(cache.get(&char_key(overflow_ch)).is_some());
}

#[test]
fn candidates_for_query_uncached_bypasses_candidate_cache() {
    use crate::font_backend::{
        FontBackend, FontCandidateQuery, FontCandidateScope, RequiredFontCoverage, TextDirection,
    };

    let backend = CoreTextBackend::default();
    let family = FontFamilyName::new(backend.resolve_family("monospace"))
        .expect("resolved macOS monospace family");
    let query = FontCandidateQuery {
        scope: FontCandidateScope::Family(family),
        required: RequiredFontCoverage::Any,
        charset_ranges: Vec::new(),
        any_of_chars: None,
        languages: Vec::new(),
        requested_weight: 400,
        requested_slant: FontSlant::Normal,
        requested_width: FontWidth::Normal,
        direction: TextDirection::LeftToRight,
    };

    super::reset_font_enumerations_for_test();
    let cached = backend.list_candidates(&query);
    assert_eq!(super::candidate_enumerations_for_test(), 1);
    let uncached = backend.candidates_for_query_uncached(&query);
    assert_eq!(uncached, cached);
    assert_eq!(
        super::candidate_enumerations_for_test(),
        2,
        "candidates_for_query_uncached must bypass a warm candidate_cache"
    );

    let cold_backend = CoreTextBackend::default();
    super::reset_font_enumerations_for_test();
    let cold_uncached = cold_backend.candidates_for_query_uncached(&query);
    assert_eq!(cold_uncached, cached);
    assert_eq!(super::candidate_enumerations_for_test(), 1);
    let _ = cold_backend.list_candidates(&query);
    assert_eq!(
        super::candidate_enumerations_for_test(),
        2,
        "candidates_for_query_uncached must not populate candidate_cache"
    );
}

fn style_face(
    name: &str,
    italic: bool,
    bold: bool,
) -> (super::StyleTraits, crate::font_backend::FontCandidate) {
    use crate::font_backend::{
        FontCandidate, PlatformFontCandidate, PlatformFontCandidateLocator, PlatformFontMetadata,
        PlatformFontSize,
    };
    use neomacs_display_protocol::font::{FontBackendKind, ResolvedFontIdentity};
    let metadata = PlatformFontMetadata {
        foundry: None,
        family: "Fixture".into(),
        weight: Some(if bold { 700 } else { 400 }),
        slant: if italic {
            FontSlant::Italic
        } else {
            FontSlant::Normal
        },
        width: Some(FontWidth::Normal),
        spacing: Some(100),
        design_metrics: None,
        size: PlatformFontSize::Scalable,
    };
    let identity = ResolvedFontIdentity::from_native_with_variations(
        FontBackendKind::CoreText,
        format!("coretext:{name}#0"),
        0,
        Some(name.into()),
        Vec::new(),
    );
    (
        super::StyleTraits { italic, bold },
        FontCandidate {
            matched: PlatformFontCandidate {
                identity,
                locator: PlatformFontCandidateLocator::Native,
                metadata,
            },
        },
    )
}

fn listed_styles(
    faces: Vec<(super::StyleTraits, crate::font_backend::FontCandidate)>,
) -> Vec<String> {
    use neomacs_display_protocol::font::FontSynthesis;
    super::with_synthetic_styles(faces)
        .into_iter()
        .map(|candidate| {
            let identity = &candidate.matched.identity;
            let synthesis = match identity.synthesis() {
                FontSynthesis::None => "",
                FontSynthesis::Italic => "+i",
                FontSynthesis::Bold => "+b",
                FontSynthesis::BoldItalic => "+bi",
            };
            format!(
                "{}{synthesis} {} {:?}",
                identity.postscript_name.as_deref().unwrap_or("?"),
                candidate.matched.metadata.weight.unwrap_or(0),
                candidate.matched.metadata.slant
            )
        })
        .collect()
}

/// GNU `macfont_list` (`src/macfont.m:2512-2568`): a family with only a
/// regular face lists it followed by synthetic italic, bold and bold-italic
/// (the attested oracle shows Monaco this way).
#[test]
fn a_regular_only_family_lists_every_synthetic_style() {
    assert_eq!(
        listed_styles(vec![style_face("Mono-Regular", false, false)]),
        [
            "Mono-Regular 400 Normal",
            "Mono-Regular+i 400 Italic",
            "Mono-Regular+b 700 Normal",
            "Mono-Regular+bi 700 Italic",
        ]
    );
}

/// With regular and bold, bold-italic is synthesized from the bold face,
/// which is closer (a missing italic weighs 2, a missing bold 1), and no
/// face synthesizes the bold that already exists.
#[test]
fn synthesis_uses_only_the_closest_real_face() {
    assert_eq!(
        listed_styles(vec![
            style_face("Mono-Regular", false, false),
            style_face("Mono-Bold", false, true),
        ]),
        [
            "Mono-Regular 400 Normal",
            "Mono-Regular+i 400 Italic",
            "Mono-Bold 700 Normal",
            "Mono-Bold+i 700 Italic",
        ]
    );
}

/// A family with all four real faces needs no synthesis (Menlo).
#[test]
fn a_complete_family_lists_only_its_real_faces() {
    let listed = listed_styles(vec![
        style_face("Mono-Regular", false, false),
        style_face("Mono-Italic", true, false),
        style_face("Mono-Bold", false, true),
        style_face("Mono-BoldItalic", true, true),
    ]);
    assert_eq!(listed.len(), 4);
    assert!(listed.iter().all(|entry| !entry.contains('+')));
}

/// Regression test (#607): Apple system `.ttc` collections such as
/// `Apple Color Emoji.ttc` (183 MiB) and `STHeiti Light.ttc` (53 MiB) store
/// their PostScript names exclusively in Macintosh Roman (`platform_id == 1`,
/// `encoding_id == 0`) name records. `file_face_index_for_postscript_name` must
/// resolve those faces directly to on-disk `PlatformFontCandidateLocator::File`
/// entries rather than falling back to `Locator::Native` and serializing
/// hundreds of megabytes of SFNT tables into heap `FontMemoryAsset` buffers.
#[test]
fn macos_mac_roman_ttc_collections_resolve_as_file_locators() {
    use crate::font_backend::{FontBackend, FontCandidateQuery, FontCandidateScope};
    use crate::font_backend::{PlatformFontCandidateLocator, RequiredFontCoverage, TextDirection};

    let backend = CoreTextBackend::default();
    for (path, expected_faces) in [
        (
            "/System/Library/Fonts/Apple Color Emoji.ttc",
            &[("AppleColorEmoji", 0u32), (".AppleColorEmojiUI", 1u32)][..],
        ),
        (
            "/System/Library/Fonts/STHeiti Light.ttc",
            &[("STHeitiTC-Light", 0u32), ("STHeitiSC-Light", 1u32)][..],
        ),
    ] {
        let path = Path::new(path);
        if !path.exists() {
            continue;
        }
        for &(ps_name, expected_index) in expected_faces {
            assert_eq!(
                backend.file_face_index_for_postscript_name(path, ps_name),
                Some(expected_index),
                "{path:?} must resolve MacRoman PostScript name {ps_name:?} to face {expected_index}"
            );
        }
    }

    // End-to-end check: resolving emoji (MacRoman TTC) and PingFang SC
    // (variable TTC with `fvar` named-instance PostScript names) must select
    // file-backed candidates rather than falling back to `Locator::Native`.
    for (family_name, ch) in [("Apple Color Emoji", '⛔'), ("PingFang SC", '中')] {
        let query = FontCandidateQuery {
            scope: FontCandidateScope::Family(FontFamilyName::new(family_name).unwrap()),
            required: RequiredFontCoverage::Character(ch),
            charset_ranges: Vec::new(),
            any_of_chars: None,
            languages: Vec::new(),
            requested_weight: 400,
            requested_slant: FontSlant::Normal,
            requested_width: FontWidth::Normal,
            direction: TextDirection::LeftToRight,
        };
        let candidates = backend.list_candidates(&query);
        assert!(
            !candidates.is_empty(),
            "macOS must list {family_name} for {ch:?}"
        );
        assert!(
            candidates.iter().all(|candidate| matches!(
                candidate.matched.locator,
                PlatformFontCandidateLocator::File(_)
            )),
            "{family_name} candidates must stay file-backed, never Locator::Native: {:?}",
            candidates
                .iter()
                .map(|c| (&c.matched.identity.postscript_name, &c.matched.locator))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn coretext_orders_all_and_fallback_candidates_with_gnu_preferred_family() {
    use crate::font_backend::{
        FontBackend, FontCandidateQuery, FontCandidateScope, RequiredFontCoverage, TextDirection,
    };

    // 1. Pure family-rank ordering mirrors GNU `src/macfont.m:2347-2385`:
    // preferred family first, then `available_families` order, preserving
    // within-family face order.
    let available = vec![
        "Arial".to_owned(),
        "Devanagari MT".to_owned(),
        "Kohinoor Devanagari".to_owned(),
        "Shree Devanagari 714".to_owned(),
    ];
    let mut items = vec![
        ("Shree Devanagari 714", "Regular"),
        ("Kohinoor Devanagari", "Regular"),
        ("Kohinoor Devanagari", "Bold"),
        ("Devanagari MT", "Regular"),
        ("Arial", "Regular"),
    ];
    super::core_text_calls::order_candidates_by_family_rank(
        &mut items,
        |(family, _)| family,
        &available,
        Some("Kohinoor Devanagari"),
    );
    assert_eq!(
        items,
        vec![
            ("Kohinoor Devanagari", "Regular"),
            ("Kohinoor Devanagari", "Bold"),
            ("Arial", "Regular"),
            ("Devanagari MT", "Regular"),
            ("Shree Devanagari 714", "Regular"),
        ]
    );

    // 2. Live CoreText `All` and `NativeFallback { base_family: "Menlo" }`
    // queries must prioritize CoreText's preferred family for Arabic, Hebrew,
    // Thai, and Devanagari (matching GNU `mac_font_create_preferred_family_for_attributes`).
    let backend = CoreTextBackend::default();
    for (script_name, rep_chars, sample_ch, expected_family) in [
        (
            "arabic",
            vec![(0x0628, 0x0628), (0x06C1, 0x06C1)],
            '\u{0627}',
            "Geeza Pro",
        ),
        (
            "hebrew",
            vec![(0x05D0, 0x05D0)],
            '\u{05E2}',
            "Lucida Grande",
        ),
        ("thai", vec![(0x0E17, 0x0E17)], '\u{0E20}', "Thonburi"),
        (
            "devanagari",
            vec![(0x0915, 0x0915)],
            '\u{0928}',
            "Kohinoor Devanagari",
        ),
        ("burmese", vec![(0x1000, 0x1000)], '\u{1019}', "Myanmar MN"),
    ] {
        let all_query = FontCandidateQuery {
            scope: FontCandidateScope::All,
            required: RequiredFontCoverage::Any,
            charset_ranges: rep_chars.clone(),
            any_of_chars: None,
            languages: Vec::new(),
            requested_weight: 400,
            requested_slant: FontSlant::Normal,
            requested_width: FontWidth::Normal,
            direction: TextDirection::for_char(sample_ch),
        };
        let all_candidates = backend.list_candidates(&all_query);
        assert_eq!(
            all_candidates.first().map(|c| c.matched.family()),
            Some(expected_family),
            "All-scope CoreText listing for {script_name} must place preferred family {expected_family} first"
        );

        let fallback_query = FontCandidateQuery {
            scope: FontCandidateScope::NativeFallback {
                base_family: FontFamilyName::new("Menlo").unwrap(),
            },
            required: RequiredFontCoverage::Character(sample_ch),
            charset_ranges: rep_chars,
            any_of_chars: None,
            languages: Vec::new(),
            requested_weight: 400,
            requested_slant: FontSlant::Normal,
            requested_width: FontWidth::Normal,
            direction: TextDirection::for_char(sample_ch),
        };
        let fallback_candidates = backend.list_candidates(&fallback_query);
        assert_eq!(
            fallback_candidates.first().map(|c| c.matched.family()),
            Some(expected_family),
            "NativeFallback from Menlo for {script_name} must prefer {expected_family} over Menlo's fixed-pitch cascade"
        );
    }
}
