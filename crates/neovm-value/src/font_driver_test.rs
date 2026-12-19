use super::*;
use FontDriverKind::{FtCr, FtCrHb, Gdi, Harfbuzz, MacCt, Uniscribe, X};

fn names(kinds: Result<Vec<FontDriverKind>, ImproperDriverList>) -> Vec<&'static str> {
    kinds
        .expect("a proper request")
        .iter()
        .map(|kind| kind.symbol_name())
        .collect()
}

/// The sequence an attested GNU 31.1 X11 frame (Cairo build) goes through:
/// `font-backend` after each `modify-frame-parameters`.
#[test]
fn an_x11_frame_follows_gnus_font_update_drivers_sequence() {
    let mut drivers = FrameFontDrivers::registered(FontDriverPort::X11);
    let superseded = FontDriverKind::builtin_superseded_by;

    // Default `font-backend`: ftcr is superseded by the registered ftcrhb.
    assert_eq!(
        names(drivers.update(&FontDriverRequest::Defaults, superseded)),
        ["ftcrhb", "x"]
    );
    assert_eq!(drivers.list_order().collect::<Vec<_>>(), [FtCrHb, X, FtCr]);

    // `(x)`: only x is on; off drivers keep their order behind it, so
    // font-family-list (last driver first) ends with the X core block.
    assert_eq!(
        names(drivers.update(&FontDriverRequest::Listed(vec![X]), superseded)),
        ["x"]
    );
    assert_eq!(drivers.list_order().collect::<Vec<_>>(), [X, FtCrHb, FtCr]);

    // `"ftcr, x"` parses to (ftcr x), which turns the superseded ftcr on.
    assert_eq!(
        names(drivers.update(&FontDriverRequest::Listed(vec![FtCr, X]), superseded)),
        ["ftcr", "x"]
    );

    // `(no-such-driver)`: nothing is on, so every default driver is enabled
    // in the current list order.
    assert_eq!(
        names(drivers.update(&FontDriverRequest::Listed(Vec::new()), superseded)),
        ["x", "ftcrhb"]
    );

    // nil again: the defaults, in the order the list now has.
    assert_eq!(
        names(drivers.update(&FontDriverRequest::Defaults, superseded)),
        ["x", "ftcrhb"]
    );
}

#[test]
fn each_port_registers_gnus_drivers_and_defaults() {
    let superseded = FontDriverKind::builtin_superseded_by;
    for (port, defaults) in [
        (FontDriverPort::X11, vec![FtCrHb, X]),
        (FontDriverPort::Pgtk, vec![FtCrHb]),
        (FontDriverPort::Ns, vec![MacCt]),
        (FontDriverPort::W32, vec![Harfbuzz, Gdi]),
    ] {
        let mut drivers = FrameFontDrivers::registered(port);
        assert_eq!(
            drivers.update(&FontDriverRequest::Defaults, superseded),
            Ok(defaults),
            "{port:?}"
        );
    }
    let mut w32 = FrameFontDrivers::registered(FontDriverPort::W32);
    w32.update(&FontDriverRequest::Defaults, superseded)
        .expect("defaults");
    assert_eq!(
        w32.list_order().collect::<Vec<_>>(),
        [Harfbuzz, Gdi, Uniscribe]
    );
}

/// The supersession is the live `font-driver-superseded-by` property: once
/// Lisp clears it, ftcr is a default driver again.
#[test]
fn a_cleared_supersession_makes_the_driver_a_default() {
    let mut drivers = FrameFontDrivers::registered(FontDriverPort::X11);
    assert_eq!(
        drivers.update(&FontDriverRequest::Defaults, |_| None),
        Ok(vec![FtCr, FtCrHb, X])
    );
}

#[test]
fn a_terminal_frame_has_no_drivers() {
    let mut drivers = FrameFontDrivers::default();
    assert!(drivers.is_empty());
    assert_eq!(
        drivers.update(
            &FontDriverRequest::Defaults,
            FontDriverKind::builtin_superseded_by
        ),
        Ok(Vec::new())
    );
}

#[test]
fn driver_symbols_round_trip() {
    for &kind in FontDriverKind::VARIANTS {
        assert_eq!(
            FontDriverKind::from_symbol_name(kind.symbol_name()),
            Some(kind)
        );
    }
    assert_eq!(FontDriverKind::from_symbol_name("xft"), None);
}

/// GNU's `Fmemq (driver->type, new_drivers)` walks the frame's drivers in
/// list order and signals at the first one it does not find before a dotted
/// tail; the drivers it found first are already on.
#[test]
fn a_dotted_request_signals_after_turning_on_the_drivers_found_first() {
    let superseded = FontDriverKind::builtin_superseded_by;
    let mut drivers = FrameFontDrivers::registered(FontDriverPort::X11);
    // Registration order ftcr, ftcrhb, x: `(ftcr . t)` finds ftcr, then
    // misses ftcrhb.
    assert_eq!(
        drivers.update(
            &FontDriverRequest::Improper { prefix: vec![FtCr] },
            superseded
        ),
        Err(ImproperDriverList)
    );
    assert_eq!(drivers.active(), [FtCr]);
    assert_eq!(drivers.list_order().collect::<Vec<_>>(), [FtCr, FtCrHb, X]);

    // Every driver before the tail: the re-order walk reaches the tail.
    let mut all = FrameFontDrivers::registered(FontDriverPort::Ns);
    assert_eq!(
        all.update(
            &FontDriverRequest::Improper {
                prefix: vec![MacCt]
            },
            superseded
        ),
        Err(ImproperDriverList)
    );
}
