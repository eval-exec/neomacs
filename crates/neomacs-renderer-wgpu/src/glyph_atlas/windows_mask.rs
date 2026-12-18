//! Platform-independent DirectWrite ClearType alpha-texture packing and
//! DirectWrite shader-blend reference math.
//!
//! Kept separate from the Windows COM adapter in `windows.rs` so raw coverage
//! unpacking, tight ink trimming, Y-down to Y-up baseline sign conversion,
//! thin-font family classification, and DirectWrite's gamma-1.4 / contrast
//! blend formulas are unit-tested on every host OS.
//!
//! DirectWrite's native blend formulas follow Microsoft Terminal's MIT-licensed
//! `src/renderer/atlas/dwrite_helpers.hlsl` and `dwrite_helpers.cpp`, using
//! GNU Emacs's `gamma = 1.4` (`src/w32dwrite.c:1072-1084`). Partial ClearType
//! level chroma scaling is a Neomacs approximation, unverified against native
//! DirectWrite and absent from Terminal's blend helpers.

use super::types::GlyphCoverageBlend;
use super::{GlyphRenderMode, RasterContent, RasterGlyphImage};
#[cfg(any(target_os = "windows", test))]
use neomacs_display_protocol::font::FontVariationCoord;

pub(super) const MAX_PIXELS: usize = 4 * 1024 * 1024;

/// GNU Emacs creates its DirectWrite rendering params with `gamma = 1.4f`
/// (`src/w32dwrite.c:1072-1084`) because Windows's default 1.8 looks too dim.
#[cfg(test)]
pub(super) const GNU_DWRITE_GAMMA: f32 = 1.4;

/// A variable axis reported by a font's `fvar` table.
#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct DWriteVariationAxis {
    /// OpenType big-endian tag (e.g. `u32::from_be_bytes(*b"wght")`).
    pub(super) tag: u32,
    pub(super) min_value: f32,
    pub(super) max_value: f32,
}

/// Resolve canonical `(be_tag, value_bits)` variation coordinates for a
/// DirectWrite variable face, matching Swash and `color_variation_settings`:
/// - Static fonts (`font_axes.is_empty()`) return an empty `Vec` (zero alloc).
/// - When layout supplies explicit variation coordinates, those take precedence
///   for every matching finite axis, clamped to `[min_value, max_value]`.
/// - Otherwise, when the font exposes a `wght` axis, `font_weight` drives it
///   (clamped to `[min_value, max_value]`).
/// Results are sorted and deduplicated by tag so equivalent requests share one
/// cached `IDWriteFontFace`.
#[cfg(any(target_os = "windows", test))]
pub(super) fn resolve_dwrite_variation_coords(
    font_axes: &[DWriteVariationAxis],
    explicit_coords: &[FontVariationCoord],
    font_weight: u16,
) -> Vec<(u32, u32)> {
    if font_axes.is_empty() {
        return Vec::new();
    }
    let mut resolved = Vec::new();
    if !explicit_coords.is_empty() {
        for coord in explicit_coords {
            let value = coord.value();
            if !value.is_finite() {
                continue;
            }
            let Some(axis) = font_axes.iter().find(|axis| axis.tag == coord.tag()) else {
                continue;
            };
            let clamped = value.clamp(axis.min_value, axis.max_value);
            let bits = canonical_axis_bits(clamped);
            if let Some((_, existing_bits)) = resolved.iter_mut().find(|(tag, _)| *tag == axis.tag)
            {
                *existing_bits = bits;
            } else {
                resolved.push((axis.tag, bits));
            }
        }
    } else {
        let wght_tag = u32::from_be_bytes(*b"wght");
        if let Some(axis) = font_axes.iter().find(|axis| axis.tag == wght_tag) {
            let clamped = f32::from(font_weight).clamp(axis.min_value, axis.max_value);
            resolved.push((wght_tag, canonical_axis_bits(clamped)));
        }
    }
    resolved.sort_unstable_by_key(|&(tag, _)| tag);
    resolved
}

#[cfg(any(target_os = "windows", test))]
#[inline]
fn canonical_axis_bits(value: f32) -> u32 {
    if value == 0.0 {
        0.0f32.to_bits()
    } else {
        value.to_bits()
    }
}

/// Additional contrast boost DirectWrite applies internally to thin typewriter
/// font families in every drawing path except `IDWriteGlyphRunAnalysis::CreateAlphaTexture`
/// (Microsoft Terminal `dwrite_helpers.hlsl:65-72,80,127`).
pub(super) const DWRITE_THIN_FONT_CONTRAST_BOOST: f32 = 0.5;

/// DirectWrite's hard-coded thin-font family list (Microsoft Terminal
/// `src/renderer/atlas/dwrite_helpers.cpp:85-92`, MIT license).
pub(super) const THIN_FONT_FAMILIES: [&str; 6] = [
    "Courier New",
    "Fixed Miriam Transparent",
    "Miriam Fixed",
    "Rod",
    "Rod Transparent",
    "Simplified Arabic Fixed",
];

/// Returns `true` if `family_name` is one of DirectWrite's hard-coded thin
/// font families that require a `+0.5` contrast boost when rasterized via
/// `IDWriteGlyphRunAnalysis::CreateAlphaTexture`.
pub(super) fn is_thin_font_family(family_name: &str) -> bool {
    THIN_FONT_FAMILIES
        .iter()
        .any(|candidate| family_name.eq_ignore_ascii_case(candidate))
}

/// Validate a DirectWrite Y-down `RECT` and return:
/// - `None` if dimensions overflow or exceed [`MAX_PIXELS`],
/// - `Some(None)` if the rect is empty (`right <= left` or `bottom <= top`),
/// - `Some(Some((width, height)))` for a valid non-empty texture rect.
pub(super) fn checked_dwrite_bounds_size(
    bounds_left: i32,
    bounds_top: i32,
    bounds_right: i32,
    bounds_bottom: i32,
) -> Option<Option<(usize, usize)>> {
    if bounds_right <= bounds_left || bounds_bottom <= bounds_top {
        return Some(None);
    }
    let width = usize::try_from(bounds_right.checked_sub(bounds_left)?).ok()?;
    let height = usize::try_from(bounds_bottom.checked_sub(bounds_top)?).ok()?;
    let pixel_count = width.checked_mul(height)?;
    if pixel_count > MAX_PIXELS {
        return None;
    }
    Some(Some((width, height)))
}

/// Convert a raw DirectWrite `DWRITE_TEXTURE_CLEARTYPE_3x1` alpha texture and
/// its Y-down `RECT` bounds into a tightly trimmed [`RasterGlyphImage`] in the
/// atlas's Y-up baseline frame (`top` positive above baseline).
///
/// Raw coverage is preserved untouched in the atlas; gamma-1.4 alpha
/// correction, foreground-dependent enhanced contrast, thin-font contrast
/// boost, and partial `clear_type_level` chroma scaling are carried in
/// [`GlyphCoverageBlend::DirectWrite`] and evaluated in `glyph_coverage.wgsl`.
/// The partial-level chroma mix is a Neomacs approximation, unverified against
/// native DirectWrite; Terminal's blend helpers do not include that step.
#[allow(clippy::too_many_arguments)]
pub(super) fn pack_dwrite_alpha_texture(
    bounds_left: i32,
    bounds_top: i32,
    bounds_right: i32,
    bounds_bottom: i32,
    raw_rgb: &[u8],
    render_mode: GlyphRenderMode,
    enhanced_contrast: f32,
    grayscale_enhanced_contrast: f32,
    clear_type_level: f32,
    is_thin_font: bool,
) -> Option<RasterGlyphImage> {
    let effective_subpixel = render_mode == GlyphRenderMode::Subpixel
        && clear_type_level.is_finite()
        && clear_type_level > 0.0;
    let contrast_boost = if is_thin_font {
        DWRITE_THIN_FONT_CONTRAST_BOOST
    } else {
        0.0
    };
    let blend = if effective_subpixel {
        GlyphCoverageBlend::DirectWrite {
            enhanced_contrast,
            contrast_boost,
            clear_type_level,
        }
    } else {
        GlyphCoverageBlend::DirectWrite {
            enhanced_contrast: grayscale_enhanced_contrast,
            contrast_boost,
            clear_type_level: 0.0,
        }
    };
    let content = if effective_subpixel {
        RasterContent::SubpixelMask
    } else {
        RasterContent::Mask
    };

    let Some((width, height)) =
        checked_dwrite_bounds_size(bounds_left, bounds_top, bounds_right, bounds_bottom)?
    else {
        return Some(RasterGlyphImage {
            left: 0,
            top: 0,
            width: 0,
            height: 0,
            data: Vec::new(),
            content,
            blend,
        });
    };

    let pixel_count = width.checked_mul(height)?;
    if raw_rgb.len() != pixel_count.checked_mul(3)? {
        return None;
    }
    let top_up = bounds_top.checked_neg()?;

    if effective_subpixel {
        let mut min_x = width;
        let mut min_y = height;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        for (index, pixel) in raw_rgb.chunks_exact(3).enumerate() {
            if (pixel[0] | pixel[1] | pixel[2]) != 0 {
                let x = index % width;
                let y = index / width;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
        if min_x == width {
            return Some(RasterGlyphImage {
                left: 0,
                top: 0,
                width: 0,
                height: 0,
                data: Vec::new(),
                content: RasterContent::SubpixelMask,
                blend,
            });
        }
        let ink_w = max_x - min_x + 1;
        let ink_h = max_y - min_y + 1;
        let mut ink = Vec::with_capacity(ink_w.checked_mul(ink_h)?.checked_mul(3)?);
        for y in min_y..=max_y {
            let start = (y * width + min_x) * 3;
            ink.extend_from_slice(&raw_rgb[start..start + ink_w * 3]);
        }
        Some(RasterGlyphImage {
            left: bounds_left.checked_add(i32::try_from(min_x).ok()?)?,
            top: top_up.checked_sub(i32::try_from(min_y).ok()?)?,
            width: u32::try_from(ink_w).ok()?,
            height: u32::try_from(ink_h).ok()?,
            data: ink,
            content: RasterContent::SubpixelMask,
            blend,
        })
    } else {
        let mut mask = Vec::with_capacity(pixel_count);
        let mut min_x = width;
        let mut min_y = height;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        for (index, pixel) in raw_rgb.chunks_exact(3).enumerate() {
            let avg =
                ((u16::from(pixel[0]) + u16::from(pixel[1]) + u16::from(pixel[2]) + 1) / 3) as u8;
            mask.push(avg);
            if avg != 0 {
                let x = index % width;
                let y = index / width;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
        if min_x == width {
            return Some(RasterGlyphImage {
                left: 0,
                top: 0,
                width: 0,
                height: 0,
                data: Vec::new(),
                content: RasterContent::Mask,
                blend,
            });
        }
        let ink_w = max_x - min_x + 1;
        let ink_h = max_y - min_y + 1;
        let mut ink = Vec::with_capacity(ink_w.checked_mul(ink_h)?);
        for y in min_y..=max_y {
            let start = y * width + min_x;
            ink.extend_from_slice(&mask[start..start + ink_w]);
        }
        Some(RasterGlyphImage {
            left: bounds_left.checked_add(i32::try_from(min_x).ok()?)?,
            top: top_up.checked_sub(i32::try_from(min_y).ok()?)?,
            width: u32::try_from(ink_w).ok()?,
            height: u32::try_from(ink_h).ok()?,
            data: ink,
            content: RasterContent::Mask,
            blend,
        })
    }
}

/// DirectWrite's polynomial gamma-correction ratios (`DWrite_GetGammaRatios`
/// from Microsoft Terminal `src/renderer/atlas/dwrite_helpers.cpp:50-80`, MIT).
#[cfg(test)]
pub(super) fn dwrite_gamma_ratios(gamma: f32) -> [f32; 4] {
    const TABLE: [[f32; 4]; 13] = [
        [0.0000 / 4.0, 0.0000 / 4.0, 0.0000 / 4.0, 0.0000 / 4.0], // 1.0
        [0.0166 / 4.0, -0.0807 / 4.0, 0.2227 / 4.0, -0.0751 / 4.0], // 1.1
        [0.0350 / 4.0, -0.1760 / 4.0, 0.4325 / 4.0, -0.1370 / 4.0], // 1.2
        [0.0543 / 4.0, -0.2821 / 4.0, 0.6302 / 4.0, -0.1876 / 4.0], // 1.3
        [0.0739 / 4.0, -0.3963 / 4.0, 0.8167 / 4.0, -0.2287 / 4.0], // 1.4
        [0.0933 / 4.0, -0.5161 / 4.0, 0.9926 / 4.0, -0.2616 / 4.0], // 1.5
        [0.1121 / 4.0, -0.6395 / 4.0, 1.1588 / 4.0, -0.2877 / 4.0], // 1.6
        [0.1300 / 4.0, -0.7649 / 4.0, 1.3159 / 4.0, -0.3080 / 4.0], // 1.7
        [0.1469 / 4.0, -0.8911 / 4.0, 1.4644 / 4.0, -0.3234 / 4.0], // 1.8
        [0.1627 / 4.0, -1.0170 / 4.0, 1.6051 / 4.0, -0.3347 / 4.0], // 1.9
        [0.1773 / 4.0, -1.1420 / 4.0, 1.7385 / 4.0, -0.3426 / 4.0], // 2.0
        [0.1908 / 4.0, -1.2652 / 4.0, 1.8650 / 4.0, -0.3476 / 4.0], // 2.1
        [0.2031 / 4.0, -1.3864 / 4.0, 1.9851 / 4.0, -0.3501 / 4.0], // 2.2
    ];
    let norm13 = (65536.0_f64 / (255.0 * 255.0) * 4.0) as f32;
    let norm24 = (256.0_f64 / 255.0 * 4.0) as f32;
    let index = ((gamma * 10.0 + 0.5) as isize).clamp(10, 22) as usize - 10;
    let r = TABLE[index];
    [norm13 * r[0], norm24 * r[1], norm13 * r[2], norm24 * r[3]]
}

/// Exact Rust mirror of `glyph_coverage.wgsl`'s `composite_subpixel_coverage`
/// in encoded sRGB space.
#[cfg(test)]
pub(super) fn eval_subpixel_blend_srgb(
    fg_srgb: [f32; 3],
    fg_alpha: f32,
    bg_srgb: [f32; 3],
    raw_coverage: [f32; 3],
    blend: GlyphCoverageBlend,
    gamma: f32,
) -> [f32; 3] {
    let params = blend.to_shader_params();
    if params[0] > 0.5 {
        let mut effective = raw_coverage;
        let level = params[3].clamp(0.0, 1.0);
        if level < 1.0 {
            let gray = (raw_coverage[0] + raw_coverage[1] + raw_coverage[2]) / 3.0;
            effective = [
                gray + (raw_coverage[0] - gray) * level,
                gray + (raw_coverage[1] - gray) * level,
                gray + (raw_coverage[2] - gray) * level,
            ];
        }
        let lightness_dot =
            fg_srgb[0] * (0.30 * -4.0) + fg_srgb[1] * (0.59 * -4.0) + fg_srgb[2] * (0.11 * -4.0);
        let k = params[2] + params[1] * (lightness_dot + 3.0).clamp(0.0, 1.0);
        let inv_gamma = 1.0 / gamma;
        let mut out = [0.0f32; 3];
        for c in 0..3 {
            let a = effective[c];
            let contrasted = a * (k + 1.0) / (a * k + 1.0);
            let bg_g = bg_srgb[c].max(0.0).powf(gamma);
            let fg_g = fg_srgb[c].max(0.0).powf(gamma);
            let mixed = (bg_g + (fg_g - bg_g) * (contrasted * fg_alpha)).clamp(0.0, 1.0);
            out[c] = mixed.powf(inv_gamma);
        }
        out
    } else {
        [
            bg_srgb[0] + (fg_srgb[0] - bg_srgb[0]) * (raw_coverage[0] * fg_alpha),
            bg_srgb[1] + (fg_srgb[1] - bg_srgb[1]) * (raw_coverage[1] * fg_alpha),
            bg_srgb[2] + (fg_srgb[2] - bg_srgb[2]) * (raw_coverage[2] * fg_alpha),
        ]
    }
}

/// Exact Rust mirror of `glyph_coverage.wgsl`'s `composite_grayscale_coverage`
/// in encoded sRGB space.
#[cfg(test)]
pub(super) fn eval_grayscale_blend_srgb(
    fg_srgb: [f32; 3],
    fg_alpha: f32,
    bg_srgb: [f32; 3],
    raw_coverage: f32,
    blend: GlyphCoverageBlend,
    gamma: f32,
) -> [f32; 3] {
    let params = blend.to_shader_params();
    if params[0] > 0.5 {
        let lightness_dot =
            fg_srgb[0] * (0.30 * -4.0) + fg_srgb[1] * (0.59 * -4.0) + fg_srgb[2] * (0.11 * -4.0);
        let k = params[2] + params[1] * (lightness_dot + 3.0).clamp(0.0, 1.0);
        let contrasted = raw_coverage * (k + 1.0) / (raw_coverage * k + 1.0);
        let inv_gamma = 1.0 / gamma;
        let mut out = [0.0f32; 3];
        for c in 0..3 {
            let bg_g = bg_srgb[c].max(0.0).powf(gamma);
            let fg_g = fg_srgb[c].max(0.0).powf(gamma);
            let mixed = (bg_g + (fg_g - bg_g) * (contrasted * fg_alpha)).clamp(0.0, 1.0);
            out[c] = mixed.powf(inv_gamma);
        }
        out
    } else {
        [
            bg_srgb[0] + (fg_srgb[0] - bg_srgb[0]) * (raw_coverage * fg_alpha),
            bg_srgb[1] + (fg_srgb[1] - bg_srgb[1]) * (raw_coverage * fg_alpha),
            bg_srgb[2] + (fg_srgb[2] - bg_srgb[2]) * (raw_coverage * fg_alpha),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_native_coverage_tries_swash_before_accepting_blank() {
        use crate::glyph_atlas::native_or_swash;

        let blank = || RasterGlyphImage {
            left: 0,
            top: 0,
            width: 0,
            height: 0,
            data: Vec::new(),
            content: RasterContent::Mask,
            blend: GlyphCoverageBlend::Standard,
        };
        let ink = || RasterGlyphImage {
            left: 0,
            top: 1,
            width: 1,
            height: 1,
            data: vec![255],
            content: RasterContent::Mask,
            blend: GlyphCoverageBlend::Standard,
        };

        // Before D3, Some(blank) returned immediately and swallowed this ink.
        let recovered = native_or_swash(Some(blank()), || Some(ink())).unwrap();
        assert_eq!(recovered.has_ink(), Ok(true));
        assert_eq!(recovered.data, vec![255]);

        let native_ink = native_or_swash(Some(ink()), || {
            panic!("native ink must bypass the fallback")
        })
        .unwrap();
        assert_eq!(native_ink.has_ink(), Ok(true));

        let preserved = native_or_swash(Some(blank()), || None).unwrap();
        assert_eq!(preserved.has_ink(), Ok(false));
        let fallback_only = native_or_swash(None, || Some(ink())).unwrap();
        assert_eq!(fallback_only.has_ink(), Ok(true));
        assert!(native_or_swash(None, || None).is_none());
    }

    #[test]
    fn gamma_ratios_match_microsoft_terminal_and_shader_constants() {
        assert_eq!(dwrite_gamma_ratios(1.0), [0.0, 0.0, 0.0, 0.0]);

        // Documented gamma 1.8 reference from Microsoft Terminal dwrite_helpers.hlsl:57.
        let g18 = dwrite_gamma_ratios(1.8);
        let expected_18 = [0.148054421_f32, -0.894594550, 1.47590804, -0.324668258];
        for (actual, expected) in g18.iter().zip(expected_18.iter()) {
            assert!(
                (actual - expected).abs() < 1e-6,
                "gamma 1.8 ratio mismatch: {actual} vs {expected}"
            );
        }

        // Pin GNU Emacs's gamma 1.4 ratios and ensure glyph_coverage.wgsl carries
        // the exact same literals.
        let g14 = dwrite_gamma_ratios(GNU_DWRITE_GAMMA);
        let shader_ratios = [0.07448074_f32, -0.39785412, 0.82311803, -0.22959686];
        for (actual, expected) in g14.iter().zip(shader_ratios.iter()) {
            assert!(
                (actual - expected).abs() < 1e-7,
                "gamma 1.4 ratio mismatch: {actual} vs {expected}"
            );
        }
        let wgsl = include_str!("../shaders/glyph_coverage.wgsl");
        for literal in [
            "0.07448074",
            "-0.39785412",
            "0.82311803",
            "-0.22959686",
            "const DWRITE_GAMMA: f32 = 1.4;",
            "fn dwrite_gamma_blend(",
        ] {
            assert!(
                wgsl.contains(literal),
                "glyph_coverage.wgsl missing DirectWrite gamma 1.4 literal {literal}"
            );
        }
    }

    #[test]
    fn resolve_dwrite_variation_coords_handles_static_weight_clamping_and_explicit_axes() {
        let wght = u32::from_be_bytes(*b"wght");
        let wdth = u32::from_be_bytes(*b"wdth");
        let slnt = u32::from_be_bytes(*b"slnt");

        // Static font -> empty (zero allocation).
        assert!(resolve_dwrite_variation_coords(&[], &[], 700).is_empty());

        let axes = [
            DWriteVariationAxis {
                tag: wght,
                min_value: 200.0,
                max_value: 700.0,
            },
            DWriteVariationAxis {
                tag: wdth,
                min_value: 75.0,
                max_value: 125.0,
            },
        ];

        // Default weight path drives `wght` and clamps to `[min_value, max_value]`.
        assert_eq!(
            resolve_dwrite_variation_coords(&axes, &[], 400),
            vec![(wght, 400.0f32.to_bits())]
        );
        assert_eq!(
            resolve_dwrite_variation_coords(&axes, &[], 900),
            vec![(wght, 700.0f32.to_bits())]
        );
        assert_eq!(
            resolve_dwrite_variation_coords(&axes, &[], 100),
            vec![(wght, 200.0f32.to_bits())]
        );

        // Explicit coordinates take precedence, filter unknown/non-finite axes,
        // clamp to range, and sort by tag deterministically.
        let explicit = [
            FontVariationCoord::try_new(wght, 650.0).unwrap(),
            FontVariationCoord::try_new(slnt, -10.0).unwrap(), // unknown axis -> ignored
            FontVariationCoord::try_new(wdth, 150.0).unwrap(), // clamped to 125.0
        ];
        assert_eq!(
            resolve_dwrite_variation_coords(&axes, &explicit, 400),
            vec![(wdth, 125.0f32.to_bits()), (wght, 650.0f32.to_bits())]
        );
    }

    #[test]
    fn thin_font_family_classification_matches_directwrite_list() {
        for family in THIN_FONT_FAMILIES {
            assert!(is_thin_font_family(family), "missing thin font {family}");
        }
        assert!(is_thin_font_family("courier new"));
        assert!(!is_thin_font_family("Consolas"));
        assert!(!is_thin_font_family("Cascadia Mono"));
        assert!(!is_thin_font_family("DejaVu Sans Mono"));
    }

    #[test]
    fn directwrite_blend_pins_dark_on_light_and_light_on_dark_outputs() {
        let mid = [0.5_f32, 0.5, 0.5];
        let black = [0.0_f32, 0.0, 0.0];
        let white = [1.0_f32, 1.0, 1.0];
        // Reporter's deeper-blue theme: gray80 (#cccccc) on #181a26 (#942).
        let gray80 = [0.8_f32, 0.8, 0.8];
        let deeper_blue_bg = [
            0x18 as f32 / 255.0,
            0x1a as f32 / 255.0,
            0x26 as f32 / 255.0,
        ];

        let standard = GlyphCoverageBlend::Standard;
        let consolas_ct = GlyphCoverageBlend::DirectWrite {
            enhanced_contrast: 0.5,
            contrast_boost: 0.0,
            clear_type_level: 1.0,
        };
        let courier_ct = GlyphCoverageBlend::DirectWrite {
            enhanced_contrast: 0.5,
            contrast_boost: DWRITE_THIN_FONT_CONTRAST_BOOST,
            clear_type_level: 1.0,
        };
        let consolas_gray = GlyphCoverageBlend::DirectWrite {
            enhanced_contrast: 1.0,
            contrast_boost: 0.0,
            clear_type_level: 0.0,
        };

        // 1. Standard blend is exact linear encoded-sRGB mix (Linux/macOS unchanged).
        assert_eq!(
            eval_subpixel_blend_srgb(black, 1.0, white, mid, standard, GNU_DWRITE_GAMMA),
            [0.5, 0.5, 0.5]
        );

        // 2. Dark-on-light (black on white, mid-coverage 0.5) in exact gamma-1.4 space:
        //    - Consolas: k = 0.5 -> contrasted = 0.6 -> (1 - 0.6)^(1/1.4) ≈ 0.5197.
        //    - Courier New: k = 0.5 + 0.5 = 1.0 -> contrasted = 2/3 -> (1 - 2/3)^(1/1.4) ≈ 0.4561 (darker/crisper).
        let dol_consolas =
            eval_subpixel_blend_srgb(black, 1.0, white, mid, consolas_ct, GNU_DWRITE_GAMMA);
        let dol_courier =
            eval_subpixel_blend_srgb(black, 1.0, white, mid, courier_ct, GNU_DWRITE_GAMMA);
        let expected_dol_consolas = 0.4_f32.powf(1.0 / GNU_DWRITE_GAMMA);
        let expected_dol_courier = (1.0_f32 / 3.0).powf(1.0 / GNU_DWRITE_GAMMA);
        assert!(
            (dol_consolas[0] - expected_dol_consolas).abs() < 1e-5,
            "dark-on-light Consolas: {dol_consolas:?} vs {expected_dol_consolas}"
        );
        assert!(
            (dol_courier[0] - expected_dol_courier).abs() < 1e-5,
            "dark-on-light Courier New: {dol_courier:?} vs {expected_dol_courier}"
        );
        assert!(
            dol_courier[0] < dol_consolas[0],
            "Courier New thin-font boost must darken dark-on-light strokes vs Consolas"
        );

        // 3. Light-on-dark (deeper-blue gray80 on #181a26, mid-coverage 0.5):
        //    Lightness = 0.8 >= 0.75, so light-on-dark adjustment scales base contrast to 0.
        //    - Consolas: k = 0.0, contrasted = 0.5, gamma-1.4 blend lifts mid-coverage above linear.
        //    - Courier New: k = 0.5 (thin boost only), contrasted = 0.6, brighter than Consolas.
        let lod_standard =
            eval_subpixel_blend_srgb(gray80, 1.0, deeper_blue_bg, mid, standard, GNU_DWRITE_GAMMA);
        let lod_consolas = eval_subpixel_blend_srgb(
            gray80,
            1.0,
            deeper_blue_bg,
            mid,
            consolas_ct,
            GNU_DWRITE_GAMMA,
        );
        let lod_courier = eval_subpixel_blend_srgb(
            gray80,
            1.0,
            deeper_blue_bg,
            mid,
            courier_ct,
            GNU_DWRITE_GAMMA,
        );
        let bg_r_g = deeper_blue_bg[0].powf(GNU_DWRITE_GAMMA);
        let fg_r_g = gray80[0].powf(GNU_DWRITE_GAMMA);
        let expected_consolas_r = (bg_r_g + (fg_r_g - bg_r_g) * 0.5).powf(1.0 / GNU_DWRITE_GAMMA);
        let expected_courier_r = (bg_r_g + (fg_r_g - bg_r_g) * 0.6).powf(1.0 / GNU_DWRITE_GAMMA);
        assert!(
            (lod_consolas[0] - expected_consolas_r).abs() < 1e-5,
            "light-on-dark Consolas: {lod_consolas:?} vs {expected_consolas_r}"
        );
        assert!(
            (lod_courier[0] - expected_courier_r).abs() < 1e-5,
            "light-on-dark Courier New: {lod_courier:?} vs {expected_courier_r}"
        );
        assert!(
            lod_consolas[0] > lod_standard[0],
            "gamma 1.4 must lift light-on-dark mid-coverage brighter than gamma 1.0"
        );
        assert!(
            lod_courier[0] > lod_consolas[0],
            "Courier New thin-font boost must make light-on-dark strokes brighter than Consolas"
        );

        // 4. Grayscale uses grayscale_enhanced_contrast (1.0) rather than ClearType's (0.5):
        //    On dark-on-light black text, Consolas grayscale (k=1.0) produces stronger stroke
        //    darkening than Consolas ClearType (k=0.5).
        let dol_gray_consolas =
            eval_grayscale_blend_srgb(black, 1.0, white, 0.5, consolas_gray, GNU_DWRITE_GAMMA);
        assert!(
            (dol_gray_consolas[0] - expected_dol_courier).abs() < 1e-5,
            "dark-on-light grayscale Consolas (k=1.0): {dol_gray_consolas:?} vs {expected_dol_courier}"
        );
        assert!(dol_gray_consolas[0] < dol_consolas[0]);

        // 5. Partial clear_type_level (0.5) blends RGB channels halfway to their luminance average.
        let partial_ct = GlyphCoverageBlend::DirectWrite {
            enhanced_contrast: 0.0,
            contrast_boost: 0.0,
            clear_type_level: 0.5,
        };
        let full_ct = GlyphCoverageBlend::DirectWrite {
            enhanced_contrast: 0.0,
            contrast_boost: 0.0,
            clear_type_level: 1.0,
        };
        let partial_out = eval_subpixel_blend_srgb(
            black,
            1.0,
            white,
            [1.0, 0.5, 0.0],
            partial_ct,
            GNU_DWRITE_GAMMA,
        );
        let full_out = eval_subpixel_blend_srgb(
            black,
            1.0,
            white,
            [1.0, 0.5, 0.0],
            full_ct,
            GNU_DWRITE_GAMMA,
        );
        // R channel decreases toward 0.5 (so black-on-white gets lighter), B increases toward 0.5 (darker).
        assert!(partial_out[0] > full_out[0]);
        assert!(partial_out[2] < full_out[2]);
    }

    #[test]
    fn pack_dwrite_alpha_texture_preserves_raw_coverage_trims_and_flips_y_sign() {
        // 3x3 texture with DirectWrite Y-down bounds left=2, top=-10, right=5, bottom=-7.
        // Only pixel (1, 1) and (2, 2) have ink, so tight bounds are x in [1..=2], y in [1..=2]:
        // left = 2 + 1 = 3, top = -(-10) - 1 = 9, width = 2, height = 2.
        let mut raw = vec![0u8; 3 * 3 * 3];
        raw[(1 * 3 + 1) * 3..][..3].copy_from_slice(&[255, 128, 0]);
        raw[(2 * 3 + 2) * 3..][..3].copy_from_slice(&[0, 64, 255]);

        // Raw coverage must NOT be contrast-baked in the atlas even with non-zero contrast.
        let sub = pack_dwrite_alpha_texture(
            2,
            -10,
            5,
            -7,
            &raw,
            GlyphRenderMode::Subpixel,
            0.5,
            1.0,
            1.0,
            true,
        )
        .unwrap();
        assert_eq!(sub.content, RasterContent::SubpixelMask);
        assert_eq!((sub.left, sub.top, sub.width, sub.height), (3, 9, 2, 2));
        assert_eq!(sub.data, vec![255, 128, 0, 0, 0, 0, 0, 0, 0, 0, 64, 255]);
        assert_eq!(
            sub.blend,
            GlyphCoverageBlend::DirectWrite {
                enhanced_contrast: 0.5,
                contrast_boost: DWRITE_THIN_FONT_CONTRAST_BOOST,
                clear_type_level: 1.0,
            }
        );

        let alpha = pack_dwrite_alpha_texture(
            2,
            -10,
            5,
            -7,
            &raw,
            GlyphRenderMode::Alpha,
            0.5,
            1.0,
            1.0,
            false,
        )
        .unwrap();
        assert_eq!(alpha.content, RasterContent::Mask);
        assert_eq!(
            (alpha.left, alpha.top, alpha.width, alpha.height),
            (3, 9, 2, 2)
        );
        assert_eq!(alpha.data, vec![128, 0, 0, 106]);
        assert_eq!(
            alpha.blend,
            GlyphCoverageBlend::DirectWrite {
                enhanced_contrast: 1.0,
                contrast_boost: 0.0,
                clear_type_level: 0.0,
            }
        );

        // ClearType disabled (level 0.0) collapses Subpixel requests to grayscale Mask
        // and routes grayscale_enhanced_contrast into the blend metadata.
        let collapsed = pack_dwrite_alpha_texture(
            2,
            -10,
            5,
            -7,
            &raw,
            GlyphRenderMode::Subpixel,
            0.5,
            1.0,
            0.0,
            false,
        )
        .unwrap();
        assert_eq!(collapsed.content, RasterContent::Mask);
        assert_eq!(collapsed.data, alpha.data);
        assert_eq!(collapsed.blend, alpha.blend);

        // Empty rect returns 0x0 image without failing.
        let empty = pack_dwrite_alpha_texture(
            0,
            0,
            0,
            0,
            &[],
            GlyphRenderMode::Subpixel,
            0.5,
            1.0,
            1.0,
            false,
        )
        .unwrap();
        assert_eq!((empty.width, empty.height), (0, 0));
        assert!(empty.data.is_empty());

        // Mismatched buffer length is rejected.
        assert!(
            pack_dwrite_alpha_texture(
                0,
                0,
                2,
                2,
                &[0; 3],
                GlyphRenderMode::Subpixel,
                0.5,
                1.0,
                1.0,
                false,
            )
            .is_none()
        );
    }
}
