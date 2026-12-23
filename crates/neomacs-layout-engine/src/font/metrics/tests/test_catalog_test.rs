use super::*;

#[test]
fn standard_catalog_reuses_one_owner_and_has_distinct_real_generics() {
    assert_eq!(standard_catalog(), standard_catalog());
    let catalog = standard_catalog();
    let mono = catalog.resolve_family("monospace");
    let sans = catalog.resolve_family("sans-serif");
    let serif = catalog.resolve_family("serif");
    assert_eq!(mono, "Noto Sans Mono");
    assert_eq!(sans, "Noto Sans");
    assert_eq!(serif, "Noto Serif");
    assert_ne!(mono, sans);
    assert_ne!(sans, serif);
    for family in [&mono, &sans, &serif] {
        assert!(
            catalog
                .0
                .candidates
                .iter()
                .any(|(_, candidate)| &candidate.metadata.family == family)
        );
    }
    let engine = layout_engine();
    assert_eq!(
        engine.font_metrics_service().unwrap().test_catalog(),
        TestFontCatalogSource::Fixture(catalog.clone())
    );
}

#[test]
fn named_generic_family_constructor_refuses_a_missing_proportional_face() {
    let files = [neomacs_test_fonts::noto_sans_mono_variable()];
    assert!(matches!(
        TestFontCatalog::from_files_with_sans_and_serif(
            &files,
            &FontFamilyName::new("Missing Sans").unwrap(),
            &FontFamilyName::new("Noto Sans Mono").unwrap(),
        ),
        Err(TestFontCatalogError::MissingSans(_))
    ));
}

#[test]
fn standard_catalog_opens_primary_entity_and_matches_table_fallback() {
    let catalog = standard_catalog();
    let metrics_service = catalog.metrics_service();
    let query = crate::font::resolver::FontEntityQuery::new(Some(
        FontFamilyName::new("Noto Sans Mono").unwrap(),
    ));
    let opened_16 = metrics_service
        .open_font_entity(&query, 16)
        .expect("standard catalog must open primary font at 16px");
    let opened_2 = metrics_service
        .open_font_entity(&query, 2)
        .expect("standard catalog must open primary font at 2px");
    assert!(opened_16.metrics.ascent + opened_16.metrics.descent > 0);
    assert!(opened_2.metrics.ascent + opened_2.metrics.descent > 0);
    assert!(
        opened_2.metrics.height < opened_16.metrics.height,
        "2px height ({}) must be smaller than 16px height ({})",
        opened_2.metrics.height,
        opened_16.metrics.height
    );

    let table_16 = super::super::font_px_metrics_from_outline_asset(
        &opened_16.entity.matched.asset,
        16.0,
        &opened_16.entity.matched.identity.variation_coords,
    )
    .expect("outline asset table fallback must succeed at 16px");
    let table_2 = super::super::font_px_metrics_from_outline_asset(
        &opened_2.entity.matched.asset,
        2.0,
        &opened_2.entity.matched.identity.variation_coords,
    )
    .expect("outline asset table fallback must succeed at 2px");
    assert!(table_16.height > table_2.height);
    assert!(table_16.space_width > 0);
    assert!(table_16.max_width >= table_16.space_width);
    assert!(table_16.average_width > 0);
}

/// Native catalogs report ordinary Windows paths, never the verbatim form
/// `std::fs::canonicalize` returns.
#[cfg(windows)]
#[test]
fn catalog_paths_use_the_ordinary_windows_form() {
    use std::path::PathBuf;
    assert_eq!(
        ordinary_windows_path(PathBuf::from(r"\\?\C:\fonts\Noto.ttf")),
        PathBuf::from(r"C:\fonts\Noto.ttf")
    );
    assert_eq!(
        ordinary_windows_path(PathBuf::from(r"\\?\UNC\server\share\Noto.ttf")),
        PathBuf::from(r"\\server\share\Noto.ttf")
    );
    assert_eq!(
        ordinary_windows_path(PathBuf::from(r"C:\fonts\Noto.ttf")),
        PathBuf::from(r"C:\fonts\Noto.ttf")
    );
}
