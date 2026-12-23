//! The Windows primary-font pin compares font files the way NTFS does.

use super::*;

/// DirectWrite reports Courier New as `C:\WINDOWS\FONTS\COUR.TTF`, and
/// fontdb's directory walk reads `C:\WINDOWS\Fonts\cour.ttf`. That is one
/// file, so the primary face needs no pin. A pin renames the face, and each
/// later exact observation of it then misses its family and scans every
/// system font.
#[test]
fn a_primary_face_both_catalogs_select_is_not_pinned() {
    let mut svc = FontMetricsService::new();
    let (family, weight, italic, font_size) = ("Courier New", 400, false, 13.0);
    let platform = svc
        .platform_primary_match(family, weight, italic, font_size)
        .expect("DirectWrite selects a Courier New face");
    let cosmic = svc
        .cosmic_primary_probe(family, weight, italic)
        .expect("fontdb selects a Courier New face");
    let platform_file = platform.file_path().expect("a file-backed face").to_owned();
    assert!(
        platform_file.eq_ignore_ascii_case(&cosmic.file)
            && platform.identity.file_face_index() == cosmic.face_index,
        "both catalogs select one face: DirectWrite {platform_file}#{}, fontdb {}#{}",
        platform.identity.file_face_index(),
        cosmic.file,
        cosmic.face_index,
    );
    assert_eq!(
        svc.pinned_primary_family(family, weight, italic, font_size),
        None
    );
}
