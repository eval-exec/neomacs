//! GNU's order for a w32 font search that names no family.
//!
//! GNU Emacs 31.1 lists such a spec with `list_all_matching_fonts`
//! (`src/w32font.c:2285-2325`). It walks the families `w32font_list_family`
//! returns (`:282-306`) and enumerates each one's faces with
//! `EnumFontFamiliesEx`. Both lists are built with `Fcons`, so the two
//! reversals cancel: the resulting entities run family by family in GDI's
//! `EnumFontFamiliesEx` order, each family kept at its first occurrence
//! (`add_font_name_to_list`, `:1175-1191`). `font_sort_entities`
//! (`src/font.c:2232-2318`) then keeps the first entity of the lowest score,
//! so on a tie that order decides the font.
//!
//! DirectWrite lists its system collection in an order of its own, and a
//! different collection object can list the same faces in another order.
//! Ranking candidates by GDI family makes a family-less search depend on the
//! installed fonts only, as GNU's does.
//!
//! Within one GDI family GNU's entities run in reverse per-face enumeration
//! order. DirectWrite's in-family order is kept instead: candidates of one
//! family that score equally are copies of one style (a font installed
//! twice), which GDI lists once.

use std::collections::HashMap;

use super::super::{FontCandidate, FontFamilyName};
use super::family_list::GdiFamilyEnumeration;

/// Where a candidate's GDI family stands in GNU's family-less list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum GdiFamilyRank {
    /// Position in `EnumFontFamiliesEx` first-occurrence order.
    Listed(usize),
    /// A face GDI does not enumerate. GNU never sees it; it stays reachable
    /// after every listed family.
    Unlisted,
}

/// GDI's family order, captured once per catalog generation.
#[derive(Debug, Default)]
pub(super) struct GdiFamilyOrder {
    ranks: HashMap<String, usize>,
}

impl GdiFamilyOrder {
    /// Enumerate every GDI face, as `w32font_list_family` does.
    pub(super) fn enumerate() -> Self {
        Self::from_names(GdiFamilyEnumeration::AllFaces.enumerate())
    }

    /// The order of NAMES, each kept at its first occurrence.
    pub(super) fn from_names(names: impl IntoIterator<Item = FontFamilyName>) -> Self {
        let mut ranks = HashMap::new();
        for name in names {
            let next = ranks.len();
            ranks.entry(name.as_str().to_owned()).or_insert(next);
        }
        Self { ranks }
    }

    /// The rank of a GDI face name. Names compare exactly, like GNU's
    /// interned family symbols.
    pub(super) fn rank(&self, family: &str) -> GdiFamilyRank {
        self.ranks
            .get(family)
            .map_or(GdiFamilyRank::Unlisted, |&rank| GdiFamilyRank::Listed(rank))
    }

    /// Put CANDIDATES in GNU's family-less order. The sort is stable, so
    /// candidates of one family keep DirectWrite's order.
    pub(super) fn sort(&self, candidates: &mut [FontCandidate]) {
        candidates.sort_by_key(|candidate| self.rank(candidate.matched.family()));
    }
}

#[cfg(test)]
#[path = "tests/gdi_order_test.rs"]
mod tests;
