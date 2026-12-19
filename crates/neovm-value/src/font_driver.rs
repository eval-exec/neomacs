//! GNU's per-frame font driver list, `f->font_driver_list` (`src/font.c`).
//!
//! A window-system frame registers its port's font drivers in a fixed order
//! (`register_font_driver`), each one on or off.  `font_update_drivers`
//! (`src/font.c:3622-3729`) turns drivers on and off, reorders the list, and
//! returns the drivers that are on; that list is the frame's `font-backend`
//! parameter (`gui_set_font_backend`, `src/frame.c:5742-5795`).  Every driver
//! in the list, on or off, contributes to `font-family-list`
//! (`src/font.c:4442-4462`), in list order.

use strum::{EnumString, IntoStaticStr, VariantArray};

/// A font driver GNU registers on some frame, named by its `type` symbol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, EnumString, IntoStaticStr, VariantArray)]
pub enum FontDriverKind {
    /// Cairo + FreeType (`src/ftcrfont.c`, `Qftcr`).
    #[strum(serialize = "ftcr")]
    FtCr,
    /// Cairo + FreeType + HarfBuzz (`src/ftcrfont.c`, `Qftcrhb`).
    #[strum(serialize = "ftcrhb")]
    FtCrHb,
    /// X core fonts (`src/xfont.c`, `Qx`).
    #[strum(serialize = "x")]
    X,
    /// macOS CoreText (`src/macfont.m`, `Qmac_ct`).
    #[strum(serialize = "mac-ct")]
    MacCt,
    /// w32 HarfBuzz (`src/w32uniscribe.c`, `Qharfbuzz`).
    #[strum(serialize = "harfbuzz")]
    Harfbuzz,
    /// w32 Uniscribe (`src/w32uniscribe.c`, `Quniscribe`).
    #[strum(serialize = "uniscribe")]
    Uniscribe,
    /// w32 GDI (`src/w32font.c`, `Qgdi`).
    #[strum(serialize = "gdi")]
    Gdi,
}

impl FontDriverKind {
    /// The driver's `type` symbol name.
    pub fn symbol_name(self) -> &'static str {
        self.into()
    }

    /// The driver named NAME, if GNU has one by that name.
    pub fn from_symbol_name(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    /// GNU's built-in `font-driver-superseded-by` property:
    /// `(put 'ftcr 'font-driver-superseded-by 'ftcrhb)` (`src/ftcrfont.c:769`)
    /// and `(put 'uniscribe 'font-driver-superseded-by 'harfbuzz)`
    /// (`src/w32uniscribe.c:1611`).
    pub const fn builtin_superseded_by(self) -> Option<Self> {
        match self {
            Self::FtCr => Some(Self::FtCrHb),
            Self::Uniscribe => Some(Self::Harfbuzz),
            Self::FtCrHb | Self::X | Self::MacCt | Self::Harfbuzz | Self::Gdi => None,
        }
    }
}

/// The GNU port whose `register_font_driver` sequence a frame follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontDriverPort {
    /// X with Cairo: ftcr, ftcrhb, x (`src/xfns.c:5130-5144`).
    X11,
    /// pgtk, GNU's counterpart of a Wayland frame: ftcr, ftcrhb
    /// (`src/pgtkfns.c:1386-1388`).
    Pgtk,
    /// NS (Cocoa): mac-ct (`src/nsfns.m:1313`, `src/macfont.m:4215-4218`).
    Ns,
    /// w32: harfbuzz, uniscribe, gdi (`src/w32fns.c:6414-6420`).
    W32,
}

impl FontDriverPort {
    /// The ports this build's frames use: GNU compiles each port's drivers,
    /// and so defines their `font-driver-superseded-by` properties, only in
    /// the matching build.
    pub const fn for_this_platform() -> &'static [Self] {
        if cfg!(target_os = "macos") {
            &[Self::Ns]
        } else if cfg!(windows) {
            &[Self::W32]
        } else {
            &[Self::X11, Self::Pgtk]
        }
    }

    /// The drivers in registration order.
    pub const fn registration(self) -> &'static [FontDriverKind] {
        match self {
            Self::X11 => &[
                FontDriverKind::FtCr,
                FontDriverKind::FtCrHb,
                FontDriverKind::X,
            ],
            Self::Pgtk => &[FontDriverKind::FtCr, FontDriverKind::FtCrHb],
            Self::Ns => &[FontDriverKind::MacCt],
            Self::W32 => &[
                FontDriverKind::Harfbuzz,
                FontDriverKind::Uniscribe,
                FontDriverKind::Gdi,
            ],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DriverState {
    On,
    Off,
}

/// What `font_update_drivers` was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontDriverRequest {
    /// `t`: every driver that no registered driver supersedes.
    Defaults,
    /// A non-nil proper list of driver symbols, in the order asked, of which
    /// only the registered drivers' symbols matter.  GNU branches on the list
    /// being non-nil even when no element in it is a driver.
    Listed(Vec<FontDriverKind>),
    /// A dotted list: PREFIX holds the drivers among its elements before the
    /// non-nil tail.  GNU's `Fmemq` over it signals once it reaches the tail.
    Improper { prefix: Vec<FontDriverKind> },
}

/// `font_update_drivers` walked a dotted list off its end: GNU signals
/// `(wrong-type-argument listp LIST)`.  Drivers the walk already turned on
/// stay on, as GNU's do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImproperDriverList;

/// `f->font_driver_list`: the frame's registered drivers, in list order,
/// each on or off.  A terminal frame has none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrameFontDrivers {
    entries: Vec<(FontDriverKind, DriverState)>,
}

impl FrameFontDrivers {
    /// A new window-system frame's list: PORT's drivers, all off, until the
    /// frame's `font-backend` parameter is set.
    pub fn registered(port: FontDriverPort) -> Self {
        Self {
            entries: port
                .registration()
                .iter()
                .map(|&kind| (kind, DriverState::Off))
                .collect(),
        }
    }

    /// Whether the frame has any font driver (a terminal frame has none).
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Every driver in list order, on or off: what `Ffont_family_list` walks.
    pub fn list_order(&self) -> impl DoubleEndedIterator<Item = FontDriverKind> + '_ {
        self.entries.iter().map(|&(kind, _)| kind)
    }

    /// The drivers that are on, in list order: the `font-backend` value.
    pub fn active(&self) -> Vec<FontDriverKind> {
        self.entries
            .iter()
            .filter(|&&(_, state)| state == DriverState::On)
            .map(|&(kind, _)| kind)
            .collect()
    }

    /// GNU `font_update_drivers` (`src/font.c:3622-3729`), returning the
    /// drivers that are on.  SUPERSEDED_BY reads each driver's live
    /// `font-driver-superseded-by` property; a value that is not a registered
    /// driver does not supersede anything.
    pub fn update(
        &mut self,
        request: &FontDriverRequest,
        superseded_by: impl Fn(FontDriverKind) -> Option<FontDriverKind>,
    ) -> Result<Vec<FontDriverKind>, ImproperDriverList> {
        let registered: Vec<FontDriverKind> = self.list_order().collect();
        let defaults: Vec<FontDriverKind> = registered
            .iter()
            .copied()
            .filter(|&kind| superseded_by(kind).is_none_or(|by| !registered.contains(&by)))
            .collect();
        let requested: &[FontDriverKind] = match request {
            FontDriverRequest::Defaults => &defaults,
            FontDriverRequest::Listed(kinds) => kinds,
            FontDriverRequest::Improper { prefix } => prefix,
        };

        // Turn off the drivers not requested and turn on the requested ones,
        // in list order.  Neomacs's drivers always start, so no
        // `start_for_frame` can fail.  On a dotted list `Fmemq` signals at the
        // first driver it does not find before the tail.
        for entry in &mut self.entries {
            let wanted = requested.contains(&entry.0);
            if !wanted && matches!(request, FontDriverRequest::Improper { .. }) {
                return Err(ImproperDriverList);
            }
            entry.1 = if wanted {
                DriverState::On
            } else {
                DriverState::Off
            };
        }

        match request {
            // `NILP (new_drivers)`: only `t` with no default driver gets here.
            FontDriverRequest::Defaults if defaults.is_empty() => return Ok(Vec::new()),
            // Every driver was found before the tail, so the re-order walk
            // reaches the non-cons tail; GNU's `XCAR` of it is not a list.
            FontDriverRequest::Improper { .. } => return Err(ImproperDriverList),
            FontDriverRequest::Defaults | FontDriverRequest::Listed(_) => {}
        }

        // Reorder: the requested drivers that are on, in request order, then
        // every driver that is off, in its current order.
        let mut reordered = Vec::with_capacity(self.entries.len());
        for &kind in requested {
            if let Some(&entry) = self
                .entries
                .iter()
                .find(|&&(k, state)| k == kind && state == DriverState::On)
                && !reordered.contains(&entry)
            {
                reordered.push(entry);
            }
        }
        reordered.extend(
            self.entries
                .iter()
                .copied()
                .filter(|&(_, state)| state == DriverState::Off),
        );
        self.entries = reordered;

        // None enabled (say `(xft x)` on another port): enable every default.
        if self
            .entries
            .first()
            .is_some_and(|&(_, state)| state == DriverState::Off)
        {
            for entry in &mut self.entries {
                if defaults.contains(&entry.0) {
                    entry.1 = DriverState::On;
                }
            }
        }
        Ok(self.active())
    }
}

#[cfg(test)]
#[path = "font_driver_test.rs"]
mod tests;
