//! Where DirectWrite's system collection holds a matched face, remembered
//! for one catalog generation.
//!
//! Finding the collection font for an identity walks the family and asks
//! each font for its file (`IDWriteFontFace::GetFiles`), and DirectWrite
//! opens and maps every file it is asked about. Finalization, design
//! metrics, coverage and each GDI cell probe all need the font of the same
//! match, so the backend remembers the answer, found or not, until the
//! catalog generation changes. That is the lifetime of every other cache in
//! this backend. The collection is the same object for the whole
//! generation, so a remembered place names the same font.

use crate::lru_cache::BoundedLruCache;
use dwrote::{Font, FontCollection};
use neomacs_display_protocol::font::ResolvedFontIdentity;

/// Distinct matched faces a generation remembers. A frame uses a few dozen.
const MAX_FONT_PLACES: usize = 512;

/// A font's position in DirectWrite's system collection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FontPlace {
    /// In the family the lookup named, at this font index.
    NamedFamily { font: u32 },
    /// At this family and font index of the collection.
    Collection { family: u32, font: u32 },
}

impl FontPlace {
    /// The font at this place. `family_name` is the name the place was
    /// found under.
    pub(super) fn font(self, family_name: &str) -> Option<Font> {
        let collection = FontCollection::system();
        match self {
            Self::NamedFamily { font } => collection
                .font_family_by_name(family_name)
                .ok()
                .flatten()?
                .font(font)
                .ok(),
            Self::Collection { family, font } => {
                collection.font_family(family).ok()?.font(font).ok()
            }
        }
    }
}

/// What a lookup was asked: [`super::locate_font`] answers per family name
/// and identity, and also requires the PostScript name the identity
/// carries, which identity equality does not include.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct FontPlaceKey {
    family: String,
    identity: ResolvedFontIdentity,
    postscript_name: Option<String>,
}

impl FontPlaceKey {
    fn of(family: &str, identity: &ResolvedFontIdentity) -> Self {
        Self {
            family: family.to_owned(),
            identity: identity.clone(),
            postscript_name: identity.postscript_name.clone(),
        }
    }
}

/// One catalog generation's answers to [`super::locate_font`].
#[derive(Debug)]
pub(super) struct FontPlaces {
    places: BoundedLruCache<FontPlaceKey, Option<FontPlace>>,
}

impl Default for FontPlaces {
    fn default() -> Self {
        Self {
            places: BoundedLruCache::new(MAX_FONT_PLACES),
        }
    }
}

impl FontPlaces {
    /// The remembered place of IDENTITY under FAMILY, or LOCATE's answer,
    /// remembered.
    pub(super) fn place_or_locate(
        &mut self,
        family: &str,
        identity: &ResolvedFontIdentity,
        locate: impl FnOnce() -> Option<FontPlace>,
    ) -> Option<FontPlace> {
        match self.places.get(&FontPlaceKey::of(family, identity)) {
            Some(place) => *place,
            None => self.relocate(family, identity, locate),
        }
    }

    /// LOCATE's answer for IDENTITY under FAMILY, remembered in place of
    /// any earlier one.
    pub(super) fn relocate(
        &mut self,
        family: &str,
        identity: &ResolvedFontIdentity,
        locate: impl FnOnce() -> Option<FontPlace>,
    ) -> Option<FontPlace> {
        let place = locate();
        self.places
            .insert(FontPlaceKey::of(family, identity), place);
        place
    }

    pub(super) fn clear(&mut self) {
        self.places.clear();
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.places.len()
    }
}
