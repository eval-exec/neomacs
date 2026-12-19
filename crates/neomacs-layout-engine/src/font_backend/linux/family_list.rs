//! GNU's `font-family-list` on a Linux GUI frame, composed from the frame's
//! font drivers.
//!
//! GNU Emacs 31.1 built for X with Cairo registers three drivers on each X
//! frame, in this order: ftcr, ftcrhb and x (`src/xfns.c:5130-5144`).
//! HarfBuzz's ftcrhb supersedes ftcr, so `font_update_drivers` turns ftcr off
//! and moves it after the drivers that are on (`src/font.c:3622-3700`),
//! leaving `[ftcrhb, x, ftcr]`.  A pgtk build (the GNU counterpart of a
//! Wayland frame) registers only ftcr and ftcrhb (`src/pgtkfns.c:1386-1388`).
//!
//! `Ffont_family_list` (`src/font.c:4442-4462`) asks every driver in the frame
//! list, on or off, for its families.  Its duplicate test compares a family
//! symbol with the strings it has collected (`Fmemq`), which never matches,
//! so the drivers' lists are concatenated without removing names that another
//! driver listed.
//!
//! - ftcr and ftcrhb share `ftfont_list_family` (`src/ftfont.c:1163-1202`):
//!   every pattern of `FcFontList (NULL, empty, {FC_FAMILY})`, by its first
//!   family name, duplicates included.
//! - x is `xfont_list_family` (`src/xfont.c:593-649`): the family field of
//!   each server font name from `XListFonts`, skipping a name whose family
//!   repeats the previous one.

/// A font driver GNU registers on a Linux GUI frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinuxFontDriver {
    FtCrHb,
    X,
    FtCr,
}

/// The display a Linux frame lives on, which decides its drivers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinuxFrameDisplay {
    X11,
    Wayland,
}

/// One of the two family enumerations behind a Linux `list_family`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinuxFamilyEnumeration {
    /// `ftfont_list_family`: Fontconfig, one name per font.
    Fontconfig,
    /// `xfont_list_family`: the X server's core fonts.
    XCore,
}

impl LinuxFrameDisplay {
    /// `f->font_driver_list` after `font_update_drivers`.
    pub const fn driver_order(self) -> &'static [LinuxFontDriver] {
        match self {
            Self::X11 => &[
                LinuxFontDriver::FtCrHb,
                LinuxFontDriver::X,
                LinuxFontDriver::FtCr,
            ],
            Self::Wayland => &[LinuxFontDriver::FtCrHb, LinuxFontDriver::FtCr],
        }
    }
}

impl LinuxFontDriver {
    pub const fn family_enumeration(self) -> LinuxFamilyEnumeration {
        match self {
            Self::FtCrHb | Self::FtCr => LinuxFamilyEnumeration::Fontconfig,
            Self::X => LinuxFamilyEnumeration::XCore,
        }
    }
}

/// GNU `Ffont_family_list` over the drivers in `order`, given each kind of
/// enumeration's names in enumeration order.
///
/// Each driver's `list_family` conses its names, so it returns them in
/// reverse; `Ffont_family_list` conses those onto its result in turn.  The
/// result is therefore the drivers' lists in enumeration order, last driver
/// first, with no duplicate removed across drivers.
pub fn compose_frame_family_list<Name>(
    order: &[LinuxFontDriver],
    mut enumerated: impl FnMut(LinuxFamilyEnumeration) -> Vec<Name>,
) -> Vec<Name> {
    order
        .iter()
        .rev()
        .flat_map(|driver| enumerated(driver.family_enumeration()))
        .collect()
}

/// The bytes GNU interns for one X core family: Emacs bytes that become a
/// string by `make_string`'s rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XCoreFamilyBytes(pub Vec<u8>);

/// `xfont_list_family`'s family of each XLFD name, in server order.
///
/// A name with no family field, or whose family field is the same bytes as
/// the previous name's, is skipped.  GNU's further `assq_no_quit` test looks
/// for a cons in a list of symbols and never matches, so later repeats stay.
///
/// GNU decodes the field from ISO 8859-1 into a scratch buffer, but interns
/// `font_intern_prop (p0, decoded_len, 1)` (`src/xfont.c:638-639`): the
/// *undecoded* name bytes, for the decoded length.  An ASCII family is
/// unchanged; each non-ASCII byte lengthens the read by one byte past the
/// field, and the raw bytes become a unibyte string.
pub fn x_core_families_from_names<'a>(
    names: impl IntoIterator<Item = &'a [u8]>,
) -> Vec<XCoreFamilyBytes> {
    let mut families = Vec::new();
    let mut last: Option<&[u8]> = None;
    for name in names {
        let Some((start, family)) = xlfd_family_field(name) else {
            continue;
        };
        if last == Some(family) {
            continue;
        }
        last = Some(family);
        let decoded_len: usize = family
            .iter()
            .map(|&byte| if byte.is_ascii() { 1 } else { 2 })
            .sum();
        let end = (start + decoded_len).min(name.len());
        families.push(XCoreFamilyBytes(name[start..end].to_vec()));
    }
    families
}

/// The family field of an XLFD name and its offset: the bytes between the
/// second and third `-`, which must both exist and enclose at least one byte
/// (`src/xfont.c:624-631`).
fn xlfd_family_field(name: &[u8]) -> Option<(usize, &[u8])> {
    let rest = name.get(1..)?;
    let start = 1 + rest.iter().position(|&byte| byte == b'-')? + 1;
    let family_and_rest = &name[start..];
    let end = family_and_rest.iter().position(|&byte| byte == b'-')?;
    (end > 0).then(|| (start, &family_and_rest[..end]))
}

#[cfg(test)]
#[path = "tests/family_list_test.rs"]
mod tests;
