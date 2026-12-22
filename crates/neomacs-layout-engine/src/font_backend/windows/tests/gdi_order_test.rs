use super::{GdiFamilyOrder, GdiFamilyRank};
use crate::font_backend::{
    FontCandidate, FontFamilyName, PlatformFontCandidate, PlatformFontCandidateLocator,
    PlatformFontMetadata, PlatformFontSize,
};
use neomacs_display_protocol::font::{FontFileAsset, ResolvedFontIdentity};
use neovm_core::face::{FontSlant, FontWidth};

fn order(names: &[&str]) -> GdiFamilyOrder {
    GdiFamilyOrder::from_names(
        names
            .iter()
            .map(|name| FontFamilyName::new((*name).to_owned()).expect("family name")),
    )
}

fn candidate(family: &str, file: &str) -> FontCandidate {
    let path = format!("C:/fixture/{file}");
    FontCandidate {
        matched: PlatformFontCandidate {
            identity: ResolvedFontIdentity::from_file(&path, 0, None),
            locator: PlatformFontCandidateLocator::File(
                FontFileAsset::new(path, 0).expect("fixture path"),
            ),
            metadata: PlatformFontMetadata {
                foundry: None,
                family: family.to_owned(),
                weight: Some(400),
                slant: FontSlant::Normal,
                width: Some(FontWidth::Normal),
                spacing: Some(0),
                design_metrics: None,
                size: PlatformFontSize::Scalable,
            },
        },
    }
}

#[test]
fn a_family_ranks_at_its_first_gdi_occurrence_and_unlisted_faces_rank_last() {
    let order = order(&["System", "Marlett", "Arial", "Marlett"]);
    assert_eq!(order.rank("System"), GdiFamilyRank::Listed(0));
    assert_eq!(order.rank("Marlett"), GdiFamilyRank::Listed(1));
    assert_eq!(order.rank("Arial"), GdiFamilyRank::Listed(2));
    assert_eq!(order.rank("Cascadia Code"), GdiFamilyRank::Unlisted);
    assert_eq!(
        order.rank("arial"),
        GdiFamilyRank::Unlisted,
        "names compare exactly, like GNU's interned family symbols"
    );
    assert!(GdiFamilyRank::Listed(usize::MAX) < GdiFamilyRank::Unlisted);
}

#[test]
fn candidates_run_family_by_family_in_gdi_order_keeping_directwrite_order_within_one() {
    let order = order(&["System", "Marlett", "Arial", "Arial Black"]);
    // DirectWrite's typographic family "Arial" lists the GDI family
    // "Arial Black" between Arial's own faces.
    let mut candidates = vec![
        candidate("Arial", "arial.ttf"),
        candidate("Arial Black", "ariblk.ttf"),
        candidate("Arial", "arialbd.ttf"),
        candidate("Cascadia Code", "cascadiacode.ttf"),
        candidate("Marlett", "marlett.ttf"),
        candidate("Arial", "copy/arial.ttf"),
    ];
    order.sort(&mut candidates);
    let files: Vec<_> = candidates
        .iter()
        .map(|candidate| candidate.matched.file_path().unwrap_or(""))
        .collect();
    assert_eq!(
        files,
        [
            "C:/fixture/marlett.ttf",
            "C:/fixture/arial.ttf",
            "C:/fixture/arialbd.ttf",
            "C:/fixture/copy/arial.ttf",
            "C:/fixture/ariblk.ttf",
            "C:/fixture/cascadiacode.ttf",
        ]
    );
}
