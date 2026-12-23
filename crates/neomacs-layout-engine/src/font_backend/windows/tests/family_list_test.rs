use super::*;

fn names(list: &[&str]) -> Vec<FontFamilyName> {
    list.iter()
        .map(|name| FontFamilyName::new(*name).expect("fixture family"))
        .collect()
}

#[test]
fn frame_family_list_is_uniscribe_then_gdi_then_harfbuzz() {
    // GNU's frame driver list is harfbuzz, gdi, then superseded uniscribe;
    // `Ffont_family_list` conses every driver's names onto one list, so the
    // last driver comes first and nothing is deduplicated across drivers.
    use super::super::super::family_list::{FamilyEnumeration, compose_frame_family_list};
    use neovm_value::font_driver::{
        FontDriverKind, FontDriverPort, FontDriverRequest, FrameFontDrivers,
    };
    let mut drivers = FrameFontDrivers::registered(FontDriverPort::W32);
    drivers.update(
        &FontDriverRequest::Defaults,
        FontDriverKind::builtin_superseded_by,
    );
    let listed = compose_frame_family_list(drivers.list_order(), |enumeration| match enumeration {
        FamilyEnumeration::GdiOpenTypeUnicode => names(&["Arial", "Consolas"]),
        FamilyEnumeration::GdiAllFaces => names(&["System", "Arial", "Consolas", "Webdings"]),
        other => panic!("not a w32 driver enumeration: {other:?}"),
    });

    assert_eq!(
        listed,
        names(&[
            "Arial", "Consolas", // uniscribe
            "System", "Arial", "Consolas", "Webdings", // gdi
            "Arial", "Consolas", // harfbuzz
        ])
    );
}

#[test]
fn installed_families_follow_the_w32_frame_driver_composition() {
    let opentype = GdiFamilyEnumeration::OpenTypeUnicode.enumerate();
    let all_faces = GdiFamilyEnumeration::AllFaces.enumerate();
    let listed = frame_family_list();

    assert!(!opentype.is_empty() && !all_faces.is_empty());
    assert_eq!(listed.len(), 2 * opentype.len() + all_faces.len());
    assert_eq!(listed[..opentype.len()], opentype[..]);
    assert_eq!(
        listed[opentype.len()..opentype.len() + all_faces.len()],
        all_faces[..]
    );
    assert_eq!(listed[opentype.len() + all_faces.len()..], opentype[..]);

    for family in &listed {
        let name = family.as_str();
        assert!(!name.starts_with('@'), "vertical face listed: {name}");
        // LOGFONT face names: at most LF_FACESIZE - 1 UTF-16 units.
        assert!(
            name.encode_utf16().count() < 32,
            "untruncated face name: {name}"
        );
    }
    // Arial is an ANSI TrueType face: in all three driver lists.  Terminal
    // is a raster face: only the gdi driver lists it.
    let count = |wanted: &str| listed.iter().filter(|f| f.as_str() == wanted).count();
    assert_eq!(count("Arial"), 3);
    assert_eq!(count("Terminal"), 1);
    assert!(opentype.iter().all(|family| all_faces.contains(family)));
}
