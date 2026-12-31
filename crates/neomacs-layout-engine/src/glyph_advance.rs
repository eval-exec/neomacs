/// Resolve a layout glyph advance onto GNU Emacs's integer logical-pixel grid.
///
/// Every GNU Emacs 31.1 font driver (`src/font.h:414-417`, `src/ftcrfont.c:103`,
/// `src/hbfont.c:595-597`, `src/macfont.m:1265-1310, 3223-3229`, `src/w32font.c`,
/// `src/w32uniscribe.c:303, 512`) emits integer logical-pixel advances, and
/// logical-cell (terminal) layout also snaps cell widths onto whole pixels.
/// Keeping quantization as a single universal layout invariant eliminates
/// per-site rounding toggles and guarantees concrete fonts, fallback widths,
/// and logical cells never drift off-grid.
#[inline]
pub(crate) fn resolve_integer_glyph_advance_px(
    measured: Option<f32>,
    fallback: f32,
    minimum: f32,
) -> f32 {
    let advance = measured
        .filter(|advance| advance.is_finite() && *advance > 0.0)
        .unwrap_or(fallback);
    quantize_integer_glyph_advance_px(advance, minimum)
}

/// Exact round-half-away-from-zero for finite non-negative `f32`, avoiding an
/// out-of-line `libm::roundf` call on baseline x86_64 targets without SSE4.1.
#[inline]
pub(crate) fn round_non_negative_px(x: f32) -> f32 {
    // Every `f32 >= 2^23` (`8_388_608.0`) is already an exact integer.
    if x < 8_388_608.0 {
        let truncated = x as u32 as f32;
        let frac = x - truncated;
        return if frac >= 0.5 {
            truncated + 1.0
        } else {
            truncated
        };
    }
    x
}

/// Exact round-half-away-from-zero to `i64` for finite non-negative `f32`,
/// matching `x.round() as i64` without an out-of-line `libm::roundf` call.
#[inline]
pub(crate) fn round_non_negative_px_i64(x: f32) -> i64 {
    if x < 8_388_608.0 {
        let truncated = x as i64;
        let frac = x - truncated as f32;
        return if frac >= 0.5 {
            truncated + 1
        } else {
            truncated
        };
    }
    x.round() as i64
}

/// Exact round-half-away-from-zero to `i64` for signed `f32`, matching
/// `x.round() as i64` without an out-of-line `libm::roundf` call on typical
/// pixel coordinates (`|x| < 2^23`).
#[inline]
pub(crate) fn round_signed_px_i64(x: f32) -> i64 {
    if x.abs() < 8_388_608.0 {
        let truncated = x as i64;
        let frac = x - truncated as f32;
        return if frac >= 0.5 {
            truncated + 1
        } else if frac <= -0.5 {
            truncated - 1
        } else {
            truncated
        };
    }
    x.round() as i64
}

#[inline]
fn quantize_integer_glyph_advance_px(advance: f32, minimum: f32) -> f32 {
    let minimum = if minimum.is_finite() && minimum > 0.0 {
        minimum
    } else {
        1.0
    };
    let advance = if advance.is_finite() && advance > 0.0 {
        advance
    } else {
        minimum
    };
    round_non_negative_px(advance).max(round_non_negative_px(minimum).max(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_non_negative_px_matches_f32_round_across_boundaries() {
        let samples: [f32; 15] = [
            0.0,
            0.1,
            f32::from_bits(0x3eff_ffff), // 0.49999997 — largest f32 < 0.5
            0.5,
            0.50000006,
            1.0,
            1.4999999,
            1.5,
            2.5,
            8.0,
            8.5,
            16.25,
            4_194_304.5,
            8_388_608.0,
            1_000_000_000.0,
        ];
        for x in samples {
            assert_eq!(
                round_non_negative_px(x).to_bits(),
                x.round().to_bits(),
                "mismatch for x={x} ({:#x})",
                x.to_bits()
            );
            assert_eq!(
                round_non_negative_px_i64(x),
                x.round() as i64,
                "i64 mismatch for x={x}"
            );
            assert_eq!(
                round_signed_px_i64(x),
                x.round() as i64,
                "signed(+x) mismatch for x={x}"
            );
            assert_eq!(
                round_signed_px_i64(-x),
                (-x).round() as i64,
                "signed(-x) mismatch for x={x}"
            );
        }
    }
}
