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
    DWriteVariationAxis, checked_dwrite_bounds_size, is_thin_font_family,
    pack_dwrite_alpha_texture, resolve_dwrite_variation_coords,
};
use super::{GlyphRenderMode, RasterGlyphImage};
use cosmic_text::{CacheKey, CacheKeyFlags, Font};
use dwrote::{
    DWRITE_FONT_SIMULATIONS_NONE, DWRITE_FONT_SIMULATIONS_OBLIQUE, DWRITE_GLYPH_RUN,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
    DWRITE_TEXTURE_CLEARTYPE_3x1, FontFace, FontFile, GlyphRunAnalysis,
};
use neomacs_display_protocol::font::FontVariationCoord;
use neomacs_layout_engine::font::subpixel::{
    DirectWriteRenderingParams, query_windows_rendering_params,
};
use rustc_hash::FxHashMap;
use std::ptr;
use std::sync::Arc;
use swash::TableProvider;
use winapi::Interface as _;
use winapi::shared::minwindef::{FALSE, TRUE};
use winapi::shared::winerror::S_OK;
use winapi::um::dwrite::IDWriteFontFace;
use winapi::um::dwrite_3::{
    DWRITE_FONT_AXIS_ATTRIBUTES_VARIABLE, DWRITE_FONT_AXIS_VALUE, IDWriteFontFace5,
    IDWriteFontResource,
};
use wio::com::ComPtr;

struct FontBacking(Arc<Font>);

impl AsRef<[u8]> for FontBacking {
    fn as_ref(&self) -> &[u8] {
        self.0.data()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DWriteFaceKey {
    font_id: fontdb::ID,
    oblique: bool,
    variations: Vec<(u32, u32)>,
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
    // SAFETY (drop order): `faces` MUST be declared before `font_files` so
    // every `IDWriteFontFace` (including variable `IDWriteFontFace5` instances)
    // is released before its backing `dwrote::FontFile` unregisters its
    // in-memory `FontFileStream` from `FONT_FILE_STREAM_MAP`.
    faces: FxHashMap<DWriteFaceKey, Option<FontFace>>,
    font_files: FxHashMap<fontdb::ID, Option<FontFile>>,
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
            font_files: FxHashMap::default(),
            rendering_params,
        }
    }

    pub(super) fn set_rendering_params(&mut self, rendering_params: DirectWriteRenderingParams) {
        self.rendering_params = rendering_params;
    }

    pub(super) fn clear(&mut self) {
        // Release faces before font_files so in-memory FontFileStreams remain
        // registered while every IDWriteFontFace is dropped.
        self.faces.clear();
        self.font_files.clear();
    }

    pub(super) fn rasterize(
        &mut self,
        source: &Arc<Font>,
        info: &fontdb::FaceInfo,
        key: CacheKey,
        mode: GlyphRenderMode,
        explicit_variations: &[FontVariationCoord],
    ) -> Option<RasterGlyphImage> {
        self.rasterize_checked(source, info, key, mode, explicit_variations)
            .ok()
    }

    pub(super) fn rasterize_checked(
        &mut self,
        source: &Arc<Font>,
        info: &fontdb::FaceInfo,
        key: CacheKey,
        mode: GlyphRenderMode,
        explicit_variations: &[FontVariationCoord],
    ) -> Result<RasterGlyphImage, DWriteRasterError> {
        let swash_face = source.as_swash();
        // Require a scalable outline table (`glyf`, `CFF `, or `CFF2`), and keep
        // unhinted requests (`IDWriteFactory::CreateGlyphRunAnalysis` cannot
        // disable TrueType grid-fitting), pixel fonts, and color artwork on
        // their existing replay paths. Do not reject outline fonts merely
        // because they also carry legacy `EBDT` bitmap strikes (classic Windows
        // TrueType fonts). Variable fonts (`fvar`) and synthetic oblique
        // (`FAKE_ITALIC`) are instantiated natively via DirectWrite 3 and
        // `DWRITE_FONT_SIMULATIONS_OBLIQUE`.
        let has_outline = [*b"glyf", *b"CFF ", *b"CFF2"]
            .iter()
            .any(|tag| swash_face.table_by_tag(u32::from_be_bytes(*tag)).is_some());
        if !has_outline
            || key.flags.contains(CacheKeyFlags::DISABLE_HINTING)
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

        let font_axes: Vec<DWriteVariationAxis> = swash_face
            .variations()
            .map(|axis| DWriteVariationAxis {
                tag: axis.tag(),
                min_value: axis.min_value(),
                max_value: axis.max_value(),
            })
            .collect();
        let variations =
            resolve_dwrite_variation_coords(&font_axes, explicit_variations, key.font_weight.0);
        let oblique = key.flags.contains(CacheKeyFlags::FAKE_ITALIC);
        let simulations = if oblique {
            DWRITE_FONT_SIMULATIONS_OBLIQUE
        } else {
            DWRITE_FONT_SIMULATIONS_NONE
        };
        let face_key = DWriteFaceKey {
            font_id: key.font_id,
            oblique,
            variations,
        };

        let font_files = &mut self.font_files;
        let face = self
            .faces
            .entry(face_key)
            .or_insert_with_key(|entry_key| {
                let font_file = font_files
                    .entry(entry_key.font_id)
                    .or_insert_with(|| {
                        FontFile::new_from_buffer(Arc::new(FontBacking(Arc::clone(source))))
                    })
                    .as_ref()?;
                if entry_key.variations.is_empty() {
                    font_file.create_face(info.index, simulations).ok()
                } else {
                    let base = font_file
                        .create_face(info.index, DWRITE_FONT_SIMULATIONS_NONE)
                        .ok()?;
                    instantiate_dwrite_variable_face(&base, simulations, &entry_key.variations)
                }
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
            // SAFETY: `face` stays alive for the synchronous `GlyphRunAnalysis::create` call.
            fontFace: unsafe { face.as_ptr() },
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

/// Instantiate a DirectWrite variable `IDWriteFontFace` at the requested
/// `(be_tag, value_bits)` axis coordinates and simulations via
/// `IDWriteFontFace5::GetFontResource` + `IDWriteFontResource::CreateFontFace`
/// (Windows 10 1703+). Returns `None` if `IDWriteFontFace5` is unavailable so
/// the caller can fall back to Swash.
fn instantiate_dwrite_variable_face(
    base: &FontFace,
    simulations: u32,
    variations: &[(u32, u32)],
) -> Option<FontFace> {
    let mut face5_raw: *mut IDWriteFontFace5 = ptr::null_mut();
    // SAFETY: `base` owns a live `IDWriteFontFace`; `QueryInterface` writes a
    // new owned `IDWriteFontFace5` reference on `S_OK`.
    let hr = unsafe {
        (*base.as_ptr()).QueryInterface(
            &IDWriteFontFace5::uuidof(),
            (&mut face5_raw as *mut *mut IDWriteFontFace5).cast(),
        )
    };
    if hr != S_OK || face5_raw.is_null() {
        return None;
    }
    // SAFETY: `QueryInterface` succeeded with a non-null owned pointer.
    let face5 = unsafe { ComPtr::from_raw(face5_raw) };

    // SAFETY: `face5` owns a live `IDWriteFontFace5`.
    if unsafe { face5.HasVariations() } != TRUE {
        return None;
    }
    // SAFETY: `face5` owns a live `IDWriteFontFace5`.
    let axis_count = unsafe { face5.GetFontAxisValueCount() };
    if axis_count == 0 {
        return None;
    }

    let mut resource_raw: *mut IDWriteFontResource = ptr::null_mut();
    // SAFETY: `face5` is live; `GetFontResource` writes a new owned ref on `S_OK`.
    let hr = unsafe { face5.GetFontResource(&mut resource_raw) };
    if hr != S_OK || resource_raw.is_null() {
        return None;
    }
    // SAFETY: `GetFontResource` succeeded with a non-null owned pointer.
    let resource = unsafe { ComPtr::from_raw(resource_raw) };

    let mut axis_values = vec![
        DWRITE_FONT_AXIS_VALUE {
            axisTag: 0,
            value: 0.0,
        };
        axis_count as usize
    ];
    // SAFETY: `axis_values` has room for `axis_count` elements.
    let hr = unsafe { face5.GetFontAxisValues(axis_values.as_mut_ptr(), axis_count) };
    if hr != S_OK {
        return None;
    }

    let mut variable_axes: Vec<DWRITE_FONT_AXIS_VALUE> = axis_values
        .into_iter()
        .enumerate()
        .filter_map(|(index, axis_value)| {
            // SAFETY: `resource` is live and `index < axis_count`.
            let attributes = unsafe { resource.GetFontAxisAttributes(index as u32) };
            if attributes & DWRITE_FONT_AXIS_ATTRIBUTES_VARIABLE == 0 {
                None
            } else {
                Some(axis_value)
            }
        })
        .collect();

    for &(tag, value_bits) in variations {
        let Some(axis) = variable_axes
            .iter_mut()
            .find(|axis| axis.axisTag.swap_bytes() == tag)
        else {
            continue;
        };
        axis.value = f32::from_bits(value_bits);
    }

    let var_count = u32::try_from(variable_axes.len()).ok()?;
    let mut var_face5_raw: *mut IDWriteFontFace5 = ptr::null_mut();
    // SAFETY: `resource` is live, `variable_axes` has `var_count` initialized
    // elements, and `CreateFontFace` writes a new owned `IDWriteFontFace5` on `S_OK`.
    let hr = unsafe {
        resource.CreateFontFace(
            simulations,
            variable_axes.as_ptr(),
            var_count,
            &mut var_face5_raw,
        )
    };
    if hr != S_OK || var_face5_raw.is_null() {
        return None;
    }
    // SAFETY: `CreateFontFace` succeeded with a non-null owned pointer.
    let var_face5 = unsafe { ComPtr::from_raw(var_face5_raw) };
    let var_face: ComPtr<IDWriteFontFace> = var_face5.cast().ok()?;
    Some(FontFace::take(var_face))
}

#[cfg(test)]
#[path = "tests/windows_test.rs"]
mod tests;
