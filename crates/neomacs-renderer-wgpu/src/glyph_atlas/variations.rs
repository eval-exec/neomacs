//! Platform-independent OpenType `fvar` variation coordinate resolution.
//!
//! Shared by native outline rasterizers (Linux FreeType, Windows DirectWrite,
//! and future macOS CoreText) so every backend resolves explicit variation
//! coordinates, `wght` fallback, clamping, deduplication, and cache-key
//! canonicalization identically.

use neomacs_display_protocol::font::FontVariationCoord;

/// An OpenType `fvar` axis range reported by a font face.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct VariationAxis {
    /// OpenType big-endian tag (e.g. `u32::from_be_bytes(*b"wght")`).
    pub(super) tag: u32,
    pub(super) min_value: f32,
    pub(super) max_value: f32,
}

impl VariationAxis {
    /// Clamp `value` to this axis's range, rejecting non-finite inputs/bounds
    /// and normalizing reversed bounds (`min_value > max_value`) so malformed
    /// `fvar` tables never panic in `f32::clamp`.
    #[inline]
    fn clamp_value(self, value: f32) -> Option<f32> {
        if !value.is_finite() || !self.min_value.is_finite() || !self.max_value.is_finite() {
            return None;
        }
        let lo = self.min_value.min(self.max_value);
        let hi = self.min_value.max(self.max_value);
        Some(value.clamp(lo, hi))
    }
}

/// Canonical, hashable resolved axis coordinate `(be_tag, f32::to_bits())`.
///
/// Signed zero (`-0.0`) is normalized to `+0.0` so equivalent floating-point
/// values produce identical cache keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct ResolvedAxisCoord {
    tag: u32,
    value_bits: u32,
}

impl ResolvedAxisCoord {
    #[inline]
    pub(super) fn new(tag: u32, value: f32) -> Self {
        Self {
            tag,
            value_bits: canonical_axis_bits(value),
        }
    }

    #[inline]
    pub(super) const fn tag(self) -> u32 {
        self.tag
    }

    #[inline]
    pub(super) const fn value_bits(self) -> u32 {
        self.value_bits
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    #[inline]
    pub(super) fn value(self) -> f32 {
        f32::from_bits(self.value_bits)
    }
}

/// Whether `CacheKey::font_weight` should drive the `wght` axis when layout
/// supplied no explicit variation coordinates.
///
/// Synthetic bold (`FontSynthesis::Bold`) strokes the face's base master
/// directly, so callers suppress the `wght` fallback to avoid double-bolding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WeightFallback {
    Allow(u16),
    Suppress,
}

/// Extract all `fvar` variation axes declared by a Swash font face.
#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
pub(super) fn extract_swash_variation_axes(face: swash::FontRef<'_>) -> Vec<VariationAxis> {
    face.variations()
        .map(|axis| VariationAxis {
            tag: axis.tag(),
            min_value: axis.min_value(),
            max_value: axis.max_value(),
        })
        .collect()
}

/// Resolve canonical variation coordinates for a native font face:
/// - Static fonts (`font_axes.is_empty()`) return an empty `Vec` (zero alloc).
/// - When layout supplies explicit variation coordinates, those take precedence
///   for every matching finite axis, clamped to `[min_value, max_value]` (if a
///   tag repeats, the last finite entry wins).
/// - Otherwise, when `weight_fallback` is [`WeightFallback::Allow`] and the
///   font exposes a `wght` axis, the weight drives `wght` clamped to its range.
///
/// Results are sorted and deduplicated by tag so equivalent requests share one
/// cached native face instance.
pub(super) fn resolve_variation_coords(
    font_axes: &[VariationAxis],
    explicit_coords: &[FontVariationCoord],
    weight_fallback: WeightFallback,
) -> Vec<ResolvedAxisCoord> {
    if font_axes.is_empty() {
        return Vec::new();
    }
    let mut resolved: Vec<ResolvedAxisCoord> = Vec::new();
    if !explicit_coords.is_empty() {
        for coord in explicit_coords {
            let Some(axis) = font_axes.iter().find(|axis| axis.tag == coord.tag()) else {
                continue;
            };
            let Some(clamped) = axis.clamp_value(coord.value()) else {
                continue;
            };
            let entry = ResolvedAxisCoord::new(axis.tag, clamped);
            if let Some(existing) = resolved.iter_mut().find(|item| item.tag == axis.tag) {
                *existing = entry;
            } else {
                resolved.push(entry);
            }
        }
    } else if let WeightFallback::Allow(font_weight) = weight_fallback {
        let wght_tag = u32::from_be_bytes(*b"wght");
        if let Some(axis) = font_axes.iter().find(|axis| axis.tag == wght_tag)
            && let Some(clamped) = axis.clamp_value(f32::from(font_weight))
        {
            resolved.push(ResolvedAxisCoord::new(wght_tag, clamped));
        }
    }
    resolved.sort_unstable_by_key(|coord| coord.tag);
    resolved
}

#[inline]
fn canonical_axis_bits(value: f32) -> u32 {
    if value == 0.0 {
        0.0f32.to_bits()
    } else {
        value.to_bits()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_variation_coords_handles_static_clamping_dedup_and_weight_suppression() {
        let wght = u32::from_be_bytes(*b"wght");
        let wdth = u32::from_be_bytes(*b"wdth");
        let slnt = u32::from_be_bytes(*b"slnt");

        assert!(resolve_variation_coords(&[], &[], WeightFallback::Allow(700)).is_empty());

        let axes = [
            VariationAxis {
                tag: wght,
                min_value: 200.0,
                max_value: 700.0,
            },
            VariationAxis {
                tag: wdth,
                min_value: 75.0,
                max_value: 125.0,
            },
            VariationAxis {
                tag: slnt,
                min_value: -12.0,
                max_value: 0.0,
            },
        ];

        assert_eq!(
            resolve_variation_coords(&axes, &[], WeightFallback::Allow(900)),
            vec![ResolvedAxisCoord::new(wght, 700.0)]
        );
        assert!(
            resolve_variation_coords(&axes, &[], WeightFallback::Suppress).is_empty(),
            "synthetic bold suppresses wght fallback so the base master is emboldened"
        );

        let explicit = [
            FontVariationCoord::try_new(wght, 500.0).unwrap(),
            FontVariationCoord::try_new(slnt, -0.0).unwrap(),
            FontVariationCoord::try_new(wght, 650.0).unwrap(),
            FontVariationCoord::try_new(wdth, 150.0).unwrap(),
        ];
        let resolved = resolve_variation_coords(&axes, &explicit, WeightFallback::Suppress);
        assert_eq!(
            resolved,
            vec![
                ResolvedAxisCoord::new(slnt, 0.0),
                ResolvedAxisCoord::new(wdth, 125.0),
                ResolvedAxisCoord::new(wght, 650.0),
            ]
        );
        assert_eq!(
            resolved[0].value_bits(),
            0.0f32.to_bits(),
            "-0.0 must canonicalize to +0.0 bits"
        );

        // Malformed reversed or non-finite axis bounds must not panic.
        let malformed = [
            VariationAxis {
                tag: wght,
                min_value: 700.0,
                max_value: 200.0,
            },
            VariationAxis {
                tag: wdth,
                min_value: f32::NAN,
                max_value: 125.0,
            },
        ];
        assert_eq!(
            resolve_variation_coords(&malformed, &[], WeightFallback::Allow(900)),
            vec![ResolvedAxisCoord::new(wght, 700.0)]
        );
        assert_eq!(
            resolve_variation_coords(&malformed, &explicit, WeightFallback::Allow(400)),
            vec![ResolvedAxisCoord::new(wght, 650.0)]
        );
    }
}
