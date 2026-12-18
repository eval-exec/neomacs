//! GNU's w32 `font-family-list`: GDI face names from the frame's font
//! drivers.
//!
//! GNU Emacs 31.1 registers three font drivers on a w32 frame, in this order:
//! harfbuzz, uniscribe and gdi (`src/w32fns.c:6414-6420`).  HarfBuzz
//! supersedes Uniscribe (`src/w32uniscribe.c:1611`), so `font_update_drivers`
//! turns Uniscribe off and moves it after the drivers that are on
//! (`src/font.c:3622-3700`).  `Ffont_family_list` (`src/font.c:4442-4462`)
//! then asks every driver in the frame list, whether on or off, for its
//! families.  Its duplicate test compares a family symbol with the strings it
//! has collected (`Fmemq`), which never matches, so the drivers' lists are
//! concatenated without removing names that another driver already listed.
//!
//! The two kinds of `list_family` both enumerate GDI faces with
//! `EnumFontFamiliesEx` and skip vertical (`@`) faces:
//! - gdi (`w32font_list_family`, `src/w32font.c:282-306`, callback
//!   `add_font_name_to_list` at `:1175-1191`) lists every face of every
//!   charset;
//! - uniscribe, shared by harfbuzz (`uniscribe_list_family`,
//!   `src/w32uniscribe.c:137-163`, callback `add_opentype_font_name_to_list`
//!   at `:738-768`) lists the ANSI-charset faces that are OpenType or
//!   TrueType and have Unicode coverage.
//!
//! The names are GDI face names: LOGFONT names truncated to `LF_FACESIZE`, and
//! one name per legacy GDI family ("Segoe UI Semibold"), not DirectWrite's
//! typographic families.

use super::super::FontFamilyName;
use super::cell_metrics::ScreenDc;
use std::collections::HashSet;
use winapi::shared::minwindef::{DWORD, LPARAM};
use winapi::um::wingdi::{
    ANSI_CHARSET, DEFAULT_CHARSET, ENUMLOGFONTEXW, EnumFontFamiliesExW, LOGFONTW, NEWTEXTMETRICEXW,
    NTM_PS_OPENTYPE, NTM_TT_OPENTYPE, OUT_OUTLINE_PRECIS, TEXTMETRICW, TRUETYPE_FONTTYPE,
};

/// A font driver GNU registers on a w32 frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum W32FontDriver {
    Harfbuzz,
    Uniscribe,
    Gdi,
}

impl W32FontDriver {
    /// `f->font_driver_list` after `font_update_drivers`: the drivers that are
    /// on (harfbuzz, gdi) in registration order, then superseded Uniscribe.
    pub(super) const FRAME_ORDER: [Self; 3] = [Self::Harfbuzz, Self::Gdi, Self::Uniscribe];

    /// The `list_family` enumeration this driver runs.  HarfBuzz's driver is
    /// a copy of Uniscribe's (`src/w32uniscribe.c:1613`) and keeps its
    /// `list_family`.
    pub(super) fn family_enumeration(self) -> GdiFamilyEnumeration {
        match self {
            Self::Harfbuzz | Self::Uniscribe => GdiFamilyEnumeration::OpenTypeUnicode,
            Self::Gdi => GdiFamilyEnumeration::AllFaces,
        }
    }
}

/// One of the two GDI face enumerations behind a w32 `list_family`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GdiFamilyEnumeration {
    /// `w32font_list_family`: `DEFAULT_CHARSET`, every face.
    AllFaces,
    /// `uniscribe_list_family`: a zeroed LOGFONT (`ANSI_CHARSET`) with
    /// `OUT_OUTLINE_PRECIS`, OpenType or TrueType faces with Unicode coverage.
    OpenTypeUnicode,
}

impl GdiFamilyEnumeration {
    fn pattern(self) -> LOGFONTW {
        // SAFETY: LOGFONTW is plain data; all-zero is GNU's `memset` start.
        let mut pattern: LOGFONTW = unsafe { std::mem::zeroed() };
        match self {
            Self::AllFaces => pattern.lfCharSet = DEFAULT_CHARSET as u8,
            Self::OpenTypeUnicode => {
                pattern.lfCharSet = ANSI_CHARSET as u8;
                pattern.lfOutPrecision = OUT_OUTLINE_PRECIS as u8;
            }
        }
        pattern
    }

    /// Whether the callback keeps this face (the checks GNU's callback makes
    /// after skipping vertical faces).
    fn admits(self, metrics: &NEWTEXTMETRICEXW, font_type: DWORD) -> bool {
        match self {
            Self::AllFaces => true,
            Self::OpenTypeUnicode => {
                let opentype = metrics.ntmTm.ntmFlags & (NTM_PS_OPENTYPE | NTM_TT_OPENTYPE) != 0;
                let usb = metrics.ntmFontSig.fsUsb;
                (opentype || font_type == TRUETYPE_FONTTYPE)
                    && (usb[3] != 0 || usb[2] != 0 || usb[1] != 0 || usb[0] & 0x3fff_ffff != 0)
            }
        }
    }

    /// The face names in enumeration order, each kept at its first
    /// occurrence: GNU's callback conses a name unless it is already listed.
    pub(super) fn enumerate(self) -> Vec<FontFamilyName> {
        let Some(dc) = ScreenDc::primary() else {
            return Vec::new();
        };
        let mut state = EnumerationState {
            enumeration: self,
            seen: HashSet::new(),
            names: Vec::new(),
        };
        let mut pattern = self.pattern();
        // SAFETY: `dc` is a live screen DC, `pattern` is an initialized
        // LOGFONTW, and `state` outlives the synchronous enumeration; the
        // callback reads it back only through this LPARAM.
        unsafe {
            EnumFontFamiliesExW(
                dc.get(),
                &mut pattern,
                Some(enumerate_face),
                &mut state as *mut EnumerationState as LPARAM,
                0,
            );
        }
        state.names
    }
}

struct EnumerationState {
    enumeration: GdiFamilyEnumeration,
    seen: HashSet<String>,
    names: Vec<FontFamilyName>,
}

/// `EnumFontFamExProc` for both enumerations.  Returning nonzero continues.
unsafe extern "system" fn enumerate_face(
    logical: *const LOGFONTW,
    physical: *const TEXTMETRICW,
    font_type: DWORD,
    state: LPARAM,
) -> i32 {
    // SAFETY: `EnumFontFamiliesExW` passes an ENUMLOGFONTEXW and a
    // NEWTEXTMETRICEXW (the structures GNU's callbacks read), both valid for
    // the call, and `state` is the `EnumerationState` the caller passed.
    let (logical, physical, state) = unsafe {
        (
            &*(logical as *const ENUMLOGFONTEXW),
            &*(physical as *const NEWTEXTMETRICEXW),
            &mut *(state as *mut EnumerationState),
        )
    };
    let face = &logical.elfLogFont.lfFaceName;
    let len = face
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(face.len());
    let name = String::from_utf16_lossy(&face[..len]);
    if name.starts_with('@') || !state.enumeration.admits(physical, font_type) {
        return 1;
    }
    if state.seen.insert(name.clone())
        && let Some(family) = FontFamilyName::new(name)
    {
        state.names.push(family);
    }
    1
}

/// GNU `Ffont_family_list` over the drivers in `order`, given each kind of
/// enumeration's names in enumeration order.
///
/// Each driver's `list_family` conses its names, so it returns them in
/// reverse; `Ffont_family_list` conses those onto its result in turn.  The
/// result is therefore the drivers' lists in enumeration order, last driver
/// first, with no duplicate removed across drivers.
pub(super) fn compose_frame_family_list(
    order: &[W32FontDriver],
    mut enumerated: impl FnMut(GdiFamilyEnumeration) -> Vec<FontFamilyName>,
) -> Vec<FontFamilyName> {
    order
        .iter()
        .rev()
        .flat_map(|driver| enumerated(driver.family_enumeration()))
        .collect()
}

/// `(font-family-list)` on a w32 frame.
pub(super) fn frame_family_list() -> Vec<FontFamilyName> {
    let mut all_faces = None;
    let mut opentype_unicode = None;
    compose_frame_family_list(&W32FontDriver::FRAME_ORDER, |enumeration| {
        let slot = match enumeration {
            GdiFamilyEnumeration::AllFaces => &mut all_faces,
            GdiFamilyEnumeration::OpenTypeUnicode => &mut opentype_unicode,
        };
        slot.get_or_insert_with(|| enumeration.enumerate()).clone()
    })
}

#[cfg(test)]
#[path = "tests/family_list_test.rs"]
mod tests;
