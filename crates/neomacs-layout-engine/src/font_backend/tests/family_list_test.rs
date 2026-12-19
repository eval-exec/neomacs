use super::*;
use neovm_value::font_driver::{FontDriverPort, FontDriverRequest, FrameFontDrivers};

fn compose(drivers: &FrameFontDrivers) -> Vec<&'static str> {
    compose_frame_family_list(drivers.list_order(), |enumeration| match enumeration {
        FamilyEnumeration::Fontconfig => vec!["F"],
        FamilyEnumeration::XCore => vec!["X"],
        FamilyEnumeration::CoreText => vec!["C"],
        FamilyEnumeration::GdiOpenTypeUnicode => vec!["O"],
        FamilyEnumeration::GdiAllFaces => vec!["G"],
    })
}

/// The attested GNU 31.1 X11 frame: Fontconfig, X core, Fontconfig; after
/// `(font-backend . (x))` the X core block moves last.
#[test]
fn an_x11_frame_lists_by_its_driver_list_order() {
    let mut drivers = FrameFontDrivers::registered(FontDriverPort::X11);
    drivers.update(
        &FontDriverRequest::Defaults,
        FontDriverKind::builtin_superseded_by,
    );
    assert_eq!(compose(&drivers), ["F", "X", "F"]);

    drivers.update(
        &FontDriverRequest::Listed(vec![FontDriverKind::X]),
        FontDriverKind::builtin_superseded_by,
    );
    assert_eq!(compose(&drivers), ["F", "F", "X"]);
}

#[test]
fn each_port_composes_its_default_driver_list() {
    for (port, expected) in [
        (FontDriverPort::Pgtk, vec!["F", "F"]),
        (FontDriverPort::Ns, vec!["C"]),
        // harfbuzz, gdi, then superseded uniscribe: uniscribe first.
        (FontDriverPort::W32, vec!["O", "G", "O"]),
    ] {
        let mut drivers = FrameFontDrivers::registered(port);
        drivers.update(
            &FontDriverRequest::Defaults,
            FontDriverKind::builtin_superseded_by,
        );
        assert_eq!(compose(&drivers), expected, "{port:?}");
    }
}
