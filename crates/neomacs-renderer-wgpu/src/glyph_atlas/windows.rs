//! Windows outline masks via DirectWrite (`IDWriteGlyphRunAnalysis`).
//!
//! GNU Emacs draws Windows text through DirectWrite (`src/w32dwrite.c:557-559`,
//! `1072-1084`: `DWRITE_MEASURING_MODE_NATURAL`,
//! `DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC`,
//! `DWRITE_TEXT_ANTIALIAS_MODE_CLEARTYPE`, `gamma = 1.4f`, system
//! `GetEnhancedContrast()`, `GetGrayscaleEnhancedContrast()`, and
//! `GetClearTypeLevel()`). Swash's fallback rasterizer lacks Windows TrueType
//! bytecode hinting and ClearType filtering, producing softer text even at 100%
//! display scale (#942).
//!
//! Keep the native COM objects on the atlas owner, pin the exact font bytes
//! already chosen by layout via a zero-copy `FontFile::new_from_buffer`, store
//! raw `CreateAlphaTexture` coverage in the atlas, and tag each glyph with
//! [`GlyphCoverageBlend::DirectWrite`] so `glyph_coverage.wgsl` performs the
//! foreground-dependent gamma-1.4 / contrast / thin-font blend.

use super::windows_mask::{
    checked_dwrite_bounds_size, is_thin_font_family, pack_dwrite_alpha_texture,
};
use super::{GlyphRenderMode, RasterGlyphImage};
use cosmic_text::{CacheKey, CacheKeyFlags, Font};
use dwrote::{
    DWRITE_FONT_SIMULATIONS_NONE, DWRITE_GLYPH_RUN, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC, DWRITE_TEXTURE_CLEARTYPE_3x1, FontFace, FontFile,
    GlyphRunAnalysis,
};
use neomacs_layout_engine::font::subpixel::{
    DirectWriteRenderingParams, query_windows_rendering_params,
};
use rustc_hash::FxHashMap;
use std::ptr;
use std::sync::Arc;
use swash::TableProvider;
use winapi::shared::minwindef::FALSE;

struct FontBacking(Arc<Font>);

impl AsRef<[u8]> for FontBacking {
    fn as_ref(&self) -> &[u8] {
        self.0.data()
    }
}

struct CachedDWriteFace {
    // Drop `face` before `_font_file` so `dwrote`'s in-memory `FontFileStream`
    // stays registered in `FONT_FILE_STREAM_MAP` for the entire lifetime of
    // `IDWriteFontFace`.
    face: FontFace,
    _font_file: FontFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DWriteRasterError {
    UnsupportedFont,
    InvalidSize,
    FaceOpenFailed,
    CreateGlyphRunAnalysisFailed(i32),
    GetAlphaTextureBoundsFailed(i32),
    InvalidTextureBounds,
    CreateAlphaTextureFailed(i32),
    PackFailed,
}

pub(super) struct NativeRasterizer {
    faces: FxHashMap<fontdb::ID, Option<CachedDWriteFace>>,
    rendering_params: DirectWriteRenderingParams,
}

impl Default for NativeRasterizer {
    fn default() -> Self {
        Self::from_rendering_params(query_windows_rendering_params())
    }
}

impl NativeRasterizer {
    pub(super) fn from_rendering_params(rendering_params: DirectWriteRenderingParams) -> Self {
        Self {
            faces: FxHashMap::default(),
            rendering_params,
        }
    }

    pub(super) fn set_rendering_params(&mut self, rendering_params: DirectWriteRenderingParams) {
        self.rendering_params = rendering_params;
    }

    pub(super) fn clear(&mut self) {
        self.faces.clear();
    }

    pub(super) fn rasterize(
        &mut self,
        source: &Arc<Font>,
        info: &fontdb::FaceInfo,
        key: CacheKey,
        mode: GlyphRenderMode,
    ) -> Option<RasterGlyphImage> {
        self.rasterize_checked(source, info, key, mode).ok()
    }

    pub(super) fn rasterize_checked(
        &mut self,
        source: &Arc<Font>,
        info: &fontdb::FaceInfo,
        key: CacheKey,
        mode: GlyphRenderMode,
    ) -> Result<RasterGlyphImage, DWriteRasterError> {
        let swash_face = source.as_swash();
        // Require a scalable outline table (`glyf`, `CFF `, or `CFF2`), and keep
        // variable instances, unhinted requests (`IDWriteFactory::
        // CreateGlyphRunAnalysis` cannot disable TrueType grid-fitting),
        // synthetic styles, pixel fonts, and color artwork on their existing
        // replay paths. Do not reject outline fonts merely because they also
        // carry legacy `EBDT` bitmap strikes (classic Windows TrueType fonts).
        let has_outline = [*b"glyf", *b"CFF ", *b"CFF2"]
            .iter()
            .any(|tag| swash_face.table_by_tag(u32::from_be_bytes(*tag)).is_some());
        if !has_outline
            || swash_face.variations().next().is_some()
            || key.flags.contains(CacheKeyFlags::DISABLE_HINTING)
            || key.flags.contains(CacheKeyFlags::FAKE_ITALIC)
            || key.flags.contains(CacheKeyFlags::PIXEL_FONT)
            || [*b"sbix", *b"CBDT", *b"COLR", *b"SVG "]
                .iter()
                .any(|tag| swash_face.table_by_tag(u32::from_be_bytes(*tag)).is_some())
        {
            return Err(DWriteRasterError::UnsupportedFont);
        }
        let size = f32::from_bits(key.font_size_bits);
        if !size.is_finite() || size <= 0.0 || size > 8192.0 {
            return Err(DWriteRasterError::InvalidSize);
        }
        let cached = self
            .faces
            .entry(key.font_id)
            .or_insert_with(|| {
                let font_file =
                    FontFile::new_from_buffer(Arc::new(FontBacking(Arc::clone(source))))?;
                let face = font_file
                    .create_face(info.index, DWRITE_FONT_SIMULATIONS_NONE)
                    .ok()?;
                Some(CachedDWriteFace {
                    face,
                    _font_file: font_file,
                })
            })
            .as_ref()
            .ok_or(DWriteRasterError::FaceOpenFailed)?;
        let is_thin_font = info
            .families
            .iter()
            .any(|(name, _)| is_thin_font_family(name));

        let glyph_id = key.glyph_id;
        let advance = 0.0f32;
        let glyph_run = DWRITE_GLYPH_RUN {
            // SAFETY: `cached.face` stays alive for the synchronous `GlyphRunAnalysis::create` call.
            fontFace: unsafe { cached.face.as_ptr() },
            fontEmSize: size,
            glyphCount: 1,
            glyphIndices: &glyph_id,
            glyphAdvances: &advance,
            glyphOffsets: ptr::null(),
            isSideways: FALSE,
            bidiLevel: 0,
        };
        // CacheKey bins use the Swash/native-adapter convention where positive
        // y moves ink upwards. DirectWrite coordinates increase downwards, so
        // negate y_bin for baselineOriginY. `pixels_per_dip = 1.0` because
        // `font_size_bits` already includes backing scale.
        let baseline_x = key.x_bin.as_float();
        let baseline_y = -key.y_bin.as_float();
        let analysis = GlyphRunAnalysis::create(
            &glyph_run,
            1.0,
            None,
            DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
            DWRITE_MEASURING_MODE_NATURAL,
            baseline_x,
            baseline_y,
        )
        .map_err(DWriteRasterError::CreateGlyphRunAnalysisFailed)?;

        let bounds = analysis
            .get_alpha_texture_bounds(DWRITE_TEXTURE_CLEARTYPE_3x1)
            .map_err(DWriteRasterError::GetAlphaTextureBoundsFailed)?;
        let Some(_) =
            checked_dwrite_bounds_size(bounds.left, bounds.top, bounds.right, bounds.bottom)
                .ok_or(DWriteRasterError::InvalidTextureBounds)?
        else {
            return pack_dwrite_alpha_texture(
                0,
                0,
                0,
                0,
                &[],
                mode,
                self.rendering_params.enhanced_contrast,
                self.rendering_params.grayscale_enhanced_contrast,
                self.rendering_params.clear_type_level,
                is_thin_font,
            )
            .ok_or(DWriteRasterError::PackFailed);
        };
        let raw_rgb = analysis
            .create_alpha_texture(DWRITE_TEXTURE_CLEARTYPE_3x1, bounds)
            .map_err(DWriteRasterError::CreateAlphaTextureFailed)?;

        pack_dwrite_alpha_texture(
            bounds.left,
            bounds.top,
            bounds.right,
            bounds.bottom,
            &raw_rgb,
            mode,
            self.rendering_params.enhanced_contrast,
            self.rendering_params.grayscale_enhanced_contrast,
            self.rendering_params.clear_type_level,
            is_thin_font,
        )
        .ok_or(DWriteRasterError::PackFailed)
    }
}

#[cfg(test)]
#[path = "tests/windows_test.rs"]
mod tests;
