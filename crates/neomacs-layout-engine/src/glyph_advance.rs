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
    advance.round().max(minimum.round().max(1.0))
}
