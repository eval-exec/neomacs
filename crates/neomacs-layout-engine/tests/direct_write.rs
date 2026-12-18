#![cfg(windows)]

use neomacs_layout_engine::font_backend::{DirectWriteBackend, FontBackend};

/// `font-family-list` on Windows is GNU's w32 frame listing: GDI face names
/// from the uniscribe, gdi and harfbuzz drivers, concatenated
/// (`src/font.c:4442-4462`).  An OpenType face such as Arial is listed by
/// each of the three drivers; a raster face such as Terminal only by gdi.
#[test]
fn list_families_is_the_w32_frame_driver_listing() {
    let families = DirectWriteBackend::default().list_families();
    let count = |wanted: &str| {
        families
            .iter()
            .filter(|family| family.as_str() == wanted)
            .count()
    };

    assert_eq!(count("Arial"), 3, "{families:?}");
    assert_eq!(count("Terminal"), 1, "{families:?}");
    let first_arial = families.iter().position(|f| f.as_str() == "Arial");
    let terminal = families.iter().position(|f| f.as_str() == "Terminal");
    assert!(
        first_arial < terminal,
        "uniscribe's list comes before gdi's"
    );
}
