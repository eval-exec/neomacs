//! `:otf` candidate filtering against real, pinned font files.
//!
//! The catalog is explicit (`TestFontCatalog`), so this test never consults the
//! host's font installation: DejaVu Sans covers Arabic but has no `rtlm`
//! feature under the `arab` script, while Noto Sans Arabic does.

use super::*;
use crate::font::metrics::test_catalog::TestFontCatalog;
use neovm_core::emacs_core::fontset::{StoredOtfFeatures, StoredOtfLangsys, StoredOtfSpec};
use std::path::PathBuf;

fn fixture_files() -> (PathBuf, PathBuf, TestFontCatalog) {
    let dejavu = neomacs_test_fonts::desktop_fonts_cached()
        .directory()
        .join("DejaVuSans.ttf");
    let noto = neomacs_test_fonts::noto_sans_arabic_variable_cached().to_path_buf();
    let catalog = TestFontCatalog::from_files(&[dejavu.as_path(), noto.as_path()])
        .expect("pinned DejaVu/Noto catalog");
    (dejavu, noto, catalog)
}

fn arab_requirement(required: &[&str]) -> StoredOtfSpec {
    StoredOtfSpec {
        script: "arab".to_owned(),
        langsys: StoredOtfLangsys::Default,
        gsub: Some(StoredOtfFeatures {
            required: required.iter().map(|tag| (*tag).to_owned()).collect(),
            forbidden: Vec::new(),
        }),
        gpos: None,
    }
}

fn query(family: Option<&str>, otf: Option<StoredOtfSpec>) -> FontEntityQuery {
    let mut query = FontEntityQuery::new(family.and_then(FontFamilyName::new))
        .with_selection(FontSpecSelection::Enumerate);
    if let Some(otf) = otf {
        query = query.with_otf(otf);
    }
    query
}

fn listed_files(
    service: &crate::font::metrics::FontMetricsService,
    query: &FontEntityQuery,
) -> Vec<String> {
    service
        .list_font_entities(query, &FontEntityListConstraints::default(), None, None)
        .into_iter()
        .filter_map(|entity| {
            entity
                .matched
                .identity
                .file_path
                .map(neomacs_display_protocol::font::FontFilePath::into_string)
        })
        .collect()
}

fn resolved_file(
    service: &crate::font::metrics::FontMetricsService,
    query: &FontEntityQuery,
) -> Option<String> {
    service.resolve_font_entity(query).and_then(|entity| {
        entity
            .matched
            .identity
            .file_path
            .map(neomacs_display_protocol::font::FontFilePath::into_string)
    })
}

#[test]
fn otf_requirement_skips_a_covering_font_that_lacks_the_feature() {
    let (dejavu, noto, catalog) = fixture_files();
    let service = catalog.metrics_service();

    let unrestricted = query(None, None);
    let all = listed_files(&service, &unrestricted);
    let dejavu_name = dejavu.to_string_lossy().into_owned();
    let noto_name = noto.to_string_lossy().into_owned();
    let dejavu_index = all
        .iter()
        .position(|file| file == &dejavu_name)
        .unwrap_or_else(|| panic!("DejaVu Sans missing from pinned catalog: {all:?}"));
    let noto_index = all
        .iter()
        .position(|file| file == &noto_name)
        .unwrap_or_else(|| panic!("Noto Sans Arabic missing from pinned catalog: {all:?}"));
    assert!(
        dejavu_index < noto_index,
        "the covering-but-incapable font must precede the capable one: {all:?}"
    );

    // DejaVu carries the Arabic codepoints but not the `rtlm` feature, so the
    // `:otf` requirement removes it from the same enumeration.
    let capable = query(None, Some(arab_requirement(&["rtlm"])));
    let filtered = listed_files(&service, &capable);
    assert!(
        !filtered.iter().any(|file| file == &dejavu_name),
        "DejaVu Sans failed the arab/rtlm requirement yet survived: {filtered:?}"
    );
    assert!(
        filtered.iter().any(|file| file == &noto_name),
        "Noto Sans Arabic satisfies arab/rtlm but was filtered out: {filtered:?}"
    );
    assert_eq!(
        resolved_file(&service, &capable).as_deref(),
        Some(noto_name.as_str()),
        "entity selection must skip the incapable covering font"
    );

    // An explicit family cannot silently fall back to a different family.
    let incapable_family = query(Some("DejaVu Sans"), Some(arab_requirement(&["rtlm"])));
    assert!(
        listed_files(&service, &incapable_family).is_empty(),
        "a family-scoped query must not substitute another family"
    );
    assert_eq!(resolved_file(&service, &incapable_family), None);
}

#[test]
fn otf_requirement_absent_feature_rejects_the_only_capable_family() {
    let (_dejavu, _noto, catalog) = fixture_files();
    let service = catalog.metrics_service();
    let absent = query(Some("Noto Sans Arabic"), Some(arab_requirement(&["zzzz"])));
    assert_eq!(resolved_file(&service, &absent), None);

    let absent_script = query(
        Some("Noto Sans Arabic"),
        Some(StoredOtfSpec {
            script: "zzzz".to_owned(),
            langsys: StoredOtfLangsys::Default,
            gsub: Some(StoredOtfFeatures {
                required: vec!["init".to_owned()],
                forbidden: Vec::new(),
            }),
            gpos: None,
        }),
    );
    assert_eq!(resolved_file(&service, &absent_script), None);
}

#[test]
fn otf_requirement_finds_the_satisfying_family() {
    let (_dejavu, noto, catalog) = fixture_files();
    let service = catalog.metrics_service();
    let capable = query(
        Some("Noto Sans Arabic"),
        Some(arab_requirement(&["init", "medi", "fina"])),
    );
    assert_eq!(
        resolved_file(&service, &capable).as_deref(),
        Some(noto.to_string_lossy().as_ref())
    );
    // The fixture path is already in the catalog's canonical form.
    assert_eq!(
        crate::font::metrics::test_catalog::canonical_catalog_path(&noto).unwrap(),
        noto
    );
}

#[test]
fn otf_script_only_uses_gnu_script_representative_chars() {
    let (dejavu, noto, catalog) = fixture_files();
    let service = catalog.metrics_service();
    // DejaVu Sans covers Arabic letters but not U+06C1 (ARABIC LETTER HEH
    // GOAL), which GNU's `script-representative-chars` lists for `arabic`
    // alongside U+0628. GNU's ftfont adds both to the Fontconfig charset, so
    // even a featureless `(arab)` requirement must not list DejaVu.
    let script_only = query(
        None,
        Some(StoredOtfSpec {
            script: "arab".to_owned(),
            langsys: StoredOtfLangsys::Default,
            gsub: None,
            gpos: None,
        }),
    );
    let listed = listed_files(&service, &script_only);
    let dejavu_name = dejavu.to_string_lossy();
    let noto_name = noto.to_string_lossy();
    assert!(
        !listed.iter().any(|file| file == dejavu_name.as_ref()),
        "the arab representative charset must exclude DejaVu Sans: {listed:?}"
    );
    assert!(
        listed.iter().any(|file| file == noto_name.as_ref()),
        "Noto Sans Arabic covers both representative characters: {listed:?}"
    );
    assert_eq!(
        resolved_file(&service, &script_only).as_deref(),
        Some(noto_name.as_ref())
    );
}

#[test]
fn list_fonts_script_filters_by_representative_chars() {
    use neovm_core::emacs_core::fontset::{ScriptRepresentativeChars, StoredFontScript};

    let (dejavu, noto, catalog) = fixture_files();
    let service = catalog.metrics_service();
    let dejavu_name = dejavu.to_string_lossy();
    let noto_name = noto.to_string_lossy();

    // List-valued `script-representative-chars` (`arabic = (#x628 #x6C1)`):
    // DejaVu Sans covers U+0628 but lacks U+06C1, so it must be excluded.
    let arab_all = FontEntityQuery::new(None).with_script(StoredFontScript {
        name: intern("arabic"),
        representative: ScriptRepresentativeChars::All(vec![0x0628, 0x06C1]),
    });
    let listed_all = listed_files(&service, &arab_all);
    assert!(
        !listed_all.iter().any(|file| file == dejavu_name.as_ref()),
        ":script arabic must exclude DejaVu Sans: {listed_all:?}"
    );
    assert!(
        listed_all.iter().any(|file| file == noto_name.as_ref()),
        ":script arabic must include Noto Sans Arabic: {listed_all:?}"
    );

    // Vector-valued `script-representative-chars` (`Any([U+06C1, U+10FFFF])`):
    // requires at least one character, still excluding DejaVu Sans and keeping Noto.
    let arab_any = FontEntityQuery::new(None).with_script(StoredFontScript {
        name: intern("arabic"),
        representative: ScriptRepresentativeChars::Any(vec![0x06C1, 0x10FFFF]),
    });
    let listed_any = listed_files(&service, &arab_any);
    assert!(!listed_any.iter().any(|file| file == dejavu_name.as_ref()));
    assert!(listed_any.iter().any(|file| file == noto_name.as_ref()));

    // `OpenBySpec` and `DriverMatch` must also reject native driver matches
    // that cover none of a vector-valued `:script`'s representative chars.
    for selection in [
        neovm_core::emacs_core::eval::FontSpecSelection::OpenBySpec,
        neovm_core::emacs_core::eval::FontSpecSelection::DriverMatch,
    ] {
        for missing_any in [vec![0x10FFFF], Vec::new()] {
            let unmatchable = FontEntityQuery::new(None)
                .with_selection(selection)
                .with_script(StoredFontScript {
                    name: intern("symbol"),
                    representative: ScriptRepresentativeChars::Any(missing_any),
                });
            assert!(
                resolved_file(&service, &unmatchable).is_none(),
                "{selection:?} must not bypass vector :script any_of_chars on native driver match"
            );
        }
    }
}

#[test]
fn captured_character_policy_adds_the_otf_representative_charset() {
    let spec = StoredFontSpec {
        size: None,
        family: Some(intern("DejaVu Sans")),
        registry: None,
        lang: None,
        weight: None,
        slant: None,
        width: None,
        otf: Some(StoredOtfSpec {
            script: "arab".to_owned(),
            langsys: StoredOtfLangsys::Default,
            gsub: None,
            gpos: None,
        }),
        definition: None,
        ascii_match: Default::default(),
    };
    let size = FontSelectionSize::new(
        13.0,
        neomacs_display_protocol::geometry::DeviceScale::new(1.0).expect("unit scale"),
    );
    let policy = CapturedCharacterPolicy::capture(
        "Base Mono",
        None,
        'س',
        400,
        FontSlant::Normal,
        FontWidth::Normal,
        size,
        &spec,
    );
    assert!(
        policy.charset_ranges.contains(&(0x628, 0x628)),
        "the char path must require U+0628: {:?}",
        policy.charset_ranges
    );
    assert!(
        policy.charset_ranges.contains(&(0x6c1, 0x6c1)),
        "the char path must require U+06C1: {:?}",
        policy.charset_ranges
    );
}

#[test]
fn otf_named_langsys_form_matches_without_crashing() {
    // GNU Emacs 31.1 crashes on this form: `hbotf_check_features` bounds its
    // language-tag scan by the script count and indexes `language_tags` out of
    // range (src/ftfont.c:3054-3066), so the form is GNU-UNDEFINED and has no
    // parity row. The source contract is that the named language system must
    // exist in GSUB and GPOS; a present one is checked with its own features,
    // a missing one rejects the font. Neomacs must evaluate that contract
    // without crashing or signalling.
    let (_dejavu, noto, catalog) = fixture_files();
    let service = catalog.metrics_service();
    let named = |langsys: &str| {
        query(
            Some("Noto Sans Arabic"),
            Some(StoredOtfSpec {
                script: "arab".to_owned(),
                langsys: StoredOtfLangsys::Named(langsys.to_owned()),
                gsub: Some(StoredOtfFeatures {
                    required: vec!["rtlm".to_owned()],
                    forbidden: Vec::new(),
                }),
                gpos: None,
            }),
        )
    };
    // Noto Sans Arabic's URD langsys carries rtlm.
    assert_eq!(
        resolved_file(&service, &named("URD ")).as_deref(),
        Some(noto.to_string_lossy().as_ref())
    );
    // A language system the font does not advertise matches no font.
    assert_eq!(resolved_file(&service, &named("ZZZ ")), None);
}

#[test]
fn coretext_otf_listing_keeps_non_otf_covering_fonts_and_enforces_representative_chars() {
    use crate::font_backend::{
        FontBackend, FontCandidate, FontCandidateQuery, FontFamilyName, PlatformFontCandidate,
        PlatformFontCandidateLocator, PlatformFontMatch, PlatformFontMetadata, PlatformFontSize,
    };
    use neomacs_display_protocol::font::{FontBackendKind, ResolvedFontIdentity};

    /// Minimal macOS CoreText stub with one AAT-only (no OpenType GSUB/GPOS)
    /// Devanagari face represented as a `Native` locator (matching macOS system
    /// fonts like `Devanagari Sangam MN` / `Kailasa`) and one Latin-only face.
    struct CoreTextAatStub {
        deva_path: PathBuf,
    }

    impl FontBackend for CoreTextAatStub {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::CoreText
        }

        fn list_families(&self) -> Vec<FontFamilyName> {
            vec![FontFamilyName::new("Devanagari Sangam MN").unwrap()]
        }

        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }

        fn family_prefers_monospace(&self, _family: &str) -> bool {
            false
        }

        fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
            // Respect GNU `macfont_create_attributes_with_spec` representative
            // charset filtering (`Vscript_representative_chars`: Devanagari = U+0915).
            let requires_other_script = query
                .charset_ranges
                .iter()
                .any(|&(lo, hi)| !(lo <= 0x0915 && 0x0915 <= hi));
            if requires_other_script {
                return Vec::new();
            }
            // Use a file that lacks `dev2` OTF tables (DejaVuSans.ttf) to prove
            // CoreText does not reject AAT/non-OTF fonts on GSUB/GPOS, AND also
            // include a `Native` locator candidate with no file path.
            let deva_path = self.deva_path.to_string_lossy().into_owned();
            let file_candidate = FontCandidate {
                matched: PlatformFontCandidate {
                    identity: ResolvedFontIdentity::from_platform_file_with_variations(
                        FontBackendKind::CoreText,
                        &deva_path,
                        0,
                        Some("DevanagariSangamMN".to_owned()),
                        Vec::new(),
                    ),
                    metadata: PlatformFontMetadata {
                        family: "Devanagari Sangam MN".to_owned(),
                        foundry: Some("apple".to_owned()),
                        weight: Some(400),
                        slant: FontSlant::Normal,
                        width: Some(FontWidth::Normal),
                        spacing: None,
                        size: PlatformFontSize::Scalable,
                        design_metrics: None,
                    },
                    locator: PlatformFontCandidateLocator::File(
                        neomacs_display_protocol::font::FontFileAsset::new(&deva_path, 0)
                            .expect("fixture file asset"),
                    ),
                },
            };
            let native_candidate = FontCandidate {
                matched: PlatformFontCandidate {
                    identity: ResolvedFontIdentity::from_native_with_variations(
                        FontBackendKind::CoreText,
                        "coretext:Kailasa".to_owned(),
                        0,
                        Some("Kailasa".to_owned()),
                        Vec::new(),
                    ),
                    metadata: PlatformFontMetadata {
                        family: "Kailasa".to_owned(),
                        foundry: Some("apple".to_owned()),
                        weight: Some(400),
                        slant: FontSlant::Normal,
                        width: Some(FontWidth::Normal),
                        spacing: None,
                        size: PlatformFontSize::Scalable,
                        design_metrics: None,
                    },
                    locator: PlatformFontCandidateLocator::Native,
                },
            };
            vec![file_candidate, native_candidate]
        }

        fn finalize_listed(
            &self,
            matched: PlatformFontCandidate,
        ) -> Option<crate::font_backend::ListedFace> {
            match &matched.locator {
                PlatformFontCandidateLocator::File(_) => matched
                    .into_file_match()
                    .map(crate::font_backend::ListedFace::Finalized),
                PlatformFontCandidateLocator::Native => {
                    Some(crate::font_backend::ListedFace::Deferred(matched))
                }
            }
        }

        fn finalize_match(&self, matched: PlatformFontCandidate) -> Option<PlatformFontMatch> {
            matched.into_file_match()
        }

        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }

        fn advance_catalog_generation(&mut self) {}
    }

    let dejavu = neomacs_test_fonts::desktop_fonts_cached()
        .directory()
        .join("DejaVuSans.ttf");
    let resolver = FontResolver::new(Box::new(CoreTextAatStub { deva_path: dejavu }));

    // GNU `src/macfont.m:1773-1790, 2051-2096`: CoreText (`mac-ct`) has no
    // `otf_capability` and never filters out AAT (`morx`) or Native-locator
    // fonts for lacking OpenType GSUB/GPOS `dev2`/`rphf`.
    let dev2_query = query(
        None,
        Some(StoredOtfSpec {
            script: "dev2".to_owned(),
            langsys: StoredOtfLangsys::Default,
            gsub: Some(StoredOtfFeatures {
                required: vec!["rphf".to_owned()],
                forbidden: Vec::new(),
            }),
            gpos: None,
        }),
    );
    let mut families = Vec::new();
    let _ = resolver.try_visit_entities::<std::convert::Infallible>(
        &dev2_query,
        &FontEntityListConstraints::default(),
        None,
        None,
        None,
        &mut |entity| {
            families.push(entity.face.metadata().family.clone());
            std::ops::ControlFlow::Continue(())
        },
    );
    assert!(
        families.iter().any(|f| f == "Devanagari Sangam MN"),
        "CoreText must not reject AAT/non-OTF file font on :otf dev2/rphf: {families:?}"
    );
    assert!(
        families.iter().any(|f| f == "Kailasa"),
        "CoreText must not reject Native-locator AAT font on :otf dev2/rphf: {families:?}"
    );

    // Representative character filtering for another script (`arab`) still runs.
    let arab_query = query(None, Some(arab_requirement(&["init"])));
    let mut arab_families = Vec::new();
    let _ = resolver.try_visit_entities::<std::convert::Infallible>(
        &arab_query,
        &FontEntityListConstraints::default(),
        None,
        None,
        None,
        &mut |entity| {
            arab_families.push(entity.face.metadata().family.clone());
            std::ops::ControlFlow::Continue(())
        },
    );
    assert!(
        arab_families.is_empty(),
        "CoreText must still enforce :otf script representative characters: {arab_families:?}"
    );
}
