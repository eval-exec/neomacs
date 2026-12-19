//! GNU `Ffont_family_list` (`src/font.c:4442-4462`) over a frame's font
//! drivers.
//!
//! GNU asks every driver in the frame's `font_driver_list`, on or off, for
//! its families.  Its duplicate test compares a family symbol with the
//! strings it has collected (`Fmemq`), which never matches, so the drivers'
//! lists are concatenated without removing names that another driver
//! listed.  Each driver's `list_family` conses its names, so it returns them
//! in reverse, and `Ffont_family_list` conses those onto its result in turn:
//! the result is each driver's names in enumeration order, last driver first.
//!
//! The frame's driver list is `neovm_value::font_driver::FrameFontDrivers`;
//! its order follows the frame's `font-backend` parameter.

use neovm_value::font_driver::FontDriverKind;

/// The family enumeration behind one driver's `list_family`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FamilyEnumeration {
    /// `ftfont_list_family` (`src/ftfont.c:1163-1202`), shared by ftcr and
    /// ftcrhb: every Fontconfig pattern by its first family name.
    Fontconfig,
    /// `xfont_list_family` (`src/xfont.c:593-649`): the X server's core
    /// fonts.
    XCore,
    /// `macfont_list_family` (`src/macfont.m`): CoreText's families.
    CoreText,
    /// `uniscribe_list_family` (`src/w32uniscribe.c:137-163`), which the
    /// harfbuzz driver copies: ANSI OpenType or TrueType faces with Unicode
    /// coverage.
    GdiOpenTypeUnicode,
    /// `w32font_list_family` (`src/w32font.c:282-306`): every GDI face.
    GdiAllFaces,
}

impl FamilyEnumeration {
    /// The enumeration DRIVER's `list_family` runs.
    pub const fn of_driver(driver: FontDriverKind) -> Self {
        match driver {
            FontDriverKind::FtCr | FontDriverKind::FtCrHb => Self::Fontconfig,
            FontDriverKind::X => Self::XCore,
            FontDriverKind::MacCt => Self::CoreText,
            FontDriverKind::Harfbuzz | FontDriverKind::Uniscribe => Self::GdiOpenTypeUnicode,
            FontDriverKind::Gdi => Self::GdiAllFaces,
        }
    }
}

/// GNU `Ffont_family_list` over DRIVERS (the frame's list order), given each
/// enumeration's names in enumeration order.
pub fn compose_frame_family_list<Name>(
    drivers: impl DoubleEndedIterator<Item = FontDriverKind>,
    mut enumerated: impl FnMut(FamilyEnumeration) -> Vec<Name>,
) -> Vec<Name> {
    drivers
        .rev()
        .flat_map(|driver| enumerated(FamilyEnumeration::of_driver(driver)))
        .collect()
}

#[cfg(test)]
#[path = "tests/family_list_test.rs"]
mod tests;
