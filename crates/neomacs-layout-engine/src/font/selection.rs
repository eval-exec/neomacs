//! Platform-neutral GNU font-entity scoring.
//!
//! GNU `font_score` stores four independent seven-bit distances. Their bit
//! positions make comparison lexicographic in `face-font-selection-order`
//! (by default: width, size, weight, slant); unrelated properties are not an
//! additive bag of penalties. Rust field order plus derived [`Ord`] expresses
//! that policy directly and prevents a refactor from silently reordering it.

use crate::font_backend::PlatformFontSize;
use neovm_core::face::{FontSlant, FontWeight, FontWidth};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct PropertyDistance(u32);

/// GNU's default style-property priority, represented without bit arithmetic.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct GnuStyleScore {
    width: PropertyDistance,
    size: PropertyDistance,
    weight: PropertyDistance,
    slant: PropertyDistance,
}

/// Complete candidate score before the stable discovery-order tie break.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct CandidateSelectionScore {
    /// Non-style compatibility supplied by the caller (family/spacing).
    compatibility: u32,
    style: GnuStyleScore,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn candidate_selection_score(
    compatibility: u32,
    requested_size_26_6: u32,
    requested_weight: FontWeight,
    requested_slant: FontSlant,
    requested_width: Option<FontWidth>,
    candidate_weight: FontWeight,
    candidate_slant: FontSlant,
    candidate_width: Option<FontWidth>,
    candidate_size: PlatformFontSize,
) -> Option<CandidateSelectionScore> {
    let mut score = candidate_style_selection_score(
        requested_weight,
        requested_slant,
        requested_width,
        candidate_weight,
        candidate_slant,
        candidate_width,
    );
    score.compatibility = compatibility;
    score.style.size = size_distance(requested_size_26_6, candidate_size)?;
    Some(score)
}

const GNU_MAX_STYLE_DISTANCE: u16 = 127;

/// GNU `font_score` (`src/font.c:2134-2142`) compares numeric table entries
/// for weight, slant, and width and clamps each distance to seven bits.
fn gnu_style_distance(requested: u16, candidate: u16) -> u16 {
    candidate.abs_diff(requested).min(GNU_MAX_STYLE_DISTANCE)
}

pub(crate) fn width_distance(requested: Option<FontWidth>, candidate: Option<FontWidth>) -> u16 {
    requested.map_or(0, |requested| {
        gnu_style_distance(
            requested.gnu_numeric(),
            candidate.unwrap_or(FontWidth::Normal).gnu_numeric(),
        )
    })
}

pub(crate) fn weight_distance(requested: Option<FontWeight>, candidate: Option<FontWeight>) -> u16 {
    requested.map_or(0, |requested| {
        gnu_style_distance(
            requested.gnu_numeric(),
            candidate.unwrap_or(FontWeight::NORMAL).gnu_numeric(),
        )
    })
}

/// Rank styles when an entity query has no requested pixel size. Size is
/// unscored here, rather than inventing a size or classifying fixed faces as
/// scalable; opening the selected entity supplies its actual size later.
pub(crate) fn candidate_style_selection_score(
    requested_weight: FontWeight,
    requested_slant: FontSlant,
    requested_width: Option<FontWidth>,
    candidate_weight: FontWeight,
    candidate_slant: FontSlant,
    candidate_width: Option<FontWidth>,
) -> CandidateSelectionScore {
    CandidateSelectionScore {
        compatibility: 0,
        style: GnuStyleScore {
            width: PropertyDistance(u32::from(width_distance(requested_width, candidate_width))),
            size: PropertyDistance(0),
            // GNU compares weight-, slant-, and width-table numeric values uniformly.
            weight: PropertyDistance(u32::from(gnu_style_distance(
                requested_weight.gnu_numeric(),
                candidate_weight.gnu_numeric(),
            ))),
            slant: PropertyDistance(u32::from(slant_distance(requested_slant, candidate_slant))),
        },
    }
}

/// GNU converts Fontconfig's pixel sizes to integer Lisp fixnums, rejects a
/// fixed entity outside the inclusive 1/2×..2× range, then stores twice the
/// absolute pixel distance in a seven-bit score field.
pub(crate) fn size_distance(
    requested_size_26_6: u32,
    candidate_size: PlatformFontSize,
) -> Option<PropertyDistance> {
    let candidate_size_26_6 = match candidate_size {
        PlatformFontSize::Scalable => return Some(PropertyDistance(0)),
        PlatformFontSize::Fixed { device_ppem_26_6 } => device_ppem_26_6,
        // Unknown is a capability state, not shorthand for scalable. The
        // resolver must classify it before GNU entity scoring.
        PlatformFontSize::Unknown => return None,
    };
    let requested_px = requested_size_26_6 >> 6;
    let candidate_px = candidate_size_26_6 >> 6;
    if requested_px.saturating_mul(2) < candidate_px
        || candidate_px.saturating_mul(2) < requested_px
    {
        return None;
    }
    Some(PropertyDistance(
        requested_px
            .abs_diff(candidate_px)
            .saturating_mul(2)
            .min(127),
    ))
}

fn slant_distance(requested: FontSlant, candidate: FontSlant) -> u16 {
    gnu_style_distance(requested.gnu_numeric(), candidate.gnu_numeric())
}

#[cfg(test)]
#[path = "tests/selection_test.rs"]
mod selection_test;
