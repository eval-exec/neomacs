//! Linux outline masks with the selected font's Fontconfig rendering policy.
//!
//! GNU ftcrfont_open prepares a Fontconfig pattern and hands it to Cairo;
//! ftfont_fix_match preserves its hinting, hintstyle and LCD options. Swash's
//! fixed hinting target cannot reproduce FT_LOAD_TARGET_LIGHT. Keep native
//! rasterization on the atlas owner and retain the shared layout advances.

use super::variations::{
    ResolvedAxisCoord, WeightFallback, extract_swash_variation_axes, resolve_variation_coords,
};
use super::{GlyphRenderMode, OutlinePolicy, RasterContent, RasterGlyphImage};
use cosmic_text::{CacheKey, CacheKeyFlags, Font};
use freetype::{Face, Library, Matrix, RenderMode, Vector, bitmap::PixelMode, ffi};
use neomacs_display_protocol::FaceRasterPolicy;
use neomacs_display_protocol::font::{FontSynthesis, FontVariationCoord};
use neomacs_font_materializer::fontconfig::{
    FontRenderMode, FontRenderOptions as RenderOptions, FontconfigContext, SurfaceFontOptions,
};
use rustc_hash::FxHashMap;
use std::{borrow::Borrow, sync::Arc};
use swash::TableProvider;

const MAX_PIXELS: usize = 4 * 1024 * 1024;
/// FreeType's standard synthetic-oblique horizontal shear (`FT_GlyphSlot_Oblique`
/// in FreeType `src/base/ftsynth.c`, `0x0366A / 65536 ≈ tan(12°)`).
const OBLIQUE_SHEAR_16_16: ffi::FT_Fixed = 0x0366A;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FreeTypeFaceKey {
    font_id: fontdb::ID,
    variations: Vec<ResolvedAxisCoord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlantTransform {
    Upright,
    Oblique,
}

impl SlantTransform {
    fn matrix(self) -> Matrix {
        let xy = match self {
            Self::Upright => 0,
            Self::Oblique => OBLIQUE_SHEAR_16_16,
        };
        Matrix {
            xx: 0x10000,
            xy,
            yx: 0,
            yy: 0x10000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoldSynthesis {
    None,
    Embolden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GlyphSynthesisPlan {
    slant: SlantTransform,
    bold: BoldSynthesis,
}

impl GlyphSynthesisPlan {
    fn from_request(flags: CacheKeyFlags, synthesis: FontSynthesis) -> Self {
        let slant = if flags.contains(CacheKeyFlags::FAKE_ITALIC) || synthesis.italic() {
            SlantTransform::Oblique
        } else {
            SlantTransform::Upright
        };
        let bold = if synthesis.bold() {
            BoldSynthesis::Embolden
        } else {
            BoldSynthesis::None
        };
        Self { slant, bold }
    }

    fn weight_fallback(self, font_weight: u16) -> WeightFallback {
        match self.bold {
            BoldSynthesis::None => WeightFallback::Allow(font_weight),
            BoldSynthesis::Embolden => WeightFallback::Suppress,
        }
    }
}

/// RAII guard for a FreeType `FT_MM_Var` descriptor allocated by
/// `FT_Get_MM_Var`, tied to the borrowing lifetime of its owning [`Library`].
struct MmVarGuard<'a> {
    library: &'a Library,
    ptr: *mut ffi::FT_MM_Var,
}

impl<'a> MmVarGuard<'a> {
    fn get(library: &'a Library, face: &mut Face<FontBacking>) -> Option<Self> {
        let mut ptr: *mut ffi::FT_MM_Var = std::ptr::null_mut();
        // SAFETY: `face.raw_mut()` is a live `FT_Face`; on success FreeType
        // allocates `*mut FT_MM_Var` owned by `library` and freed in `Drop`.
        let err = unsafe { ffi::FT_Get_MM_Var(face.raw_mut(), &mut ptr) };
        if err != 0 || ptr.is_null() {
            return None;
        }
        Some(Self { library, ptr })
    }

    fn axes(&self) -> &[ffi::FT_Var_Axis] {
        // SAFETY: `self.ptr` is a live `FT_MM_Var` returned by `FT_Get_MM_Var`.
        let mm = unsafe { &*self.ptr };
        let count = usize::try_from(mm.num_axis).unwrap_or(0);
        if count == 0 || mm.axis.is_null() {
            &[]
        } else {
            // SAFETY: `mm.axis` points to `mm.num_axis` valid `FT_Var_Axis` entries.
            unsafe { std::slice::from_raw_parts(mm.axis, count) }
        }
    }
}

impl Drop for MmVarGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was allocated by `FT_Get_MM_Var` on `self.library`,
        // which is guaranteed alive by the `'a` borrow.
        unsafe {
            let _ = ffi::FT_Done_MM_Var(self.library.raw(), self.ptr);
        }
    }
}

/// Convert a finite OpenType design-space value to FreeType's 16.16 fixed-point
/// representation, clamped in `f64` to `[min, max]` before casting so extreme
/// or reversed axis bounds cannot overflow `FT_Fixed`.
fn ft_fixed_from_design_value(value: f32, min: ffi::FT_Fixed, max: ffi::FT_Fixed) -> ffi::FT_Fixed {
    let lo = (min as f64).min(max as f64);
    let hi = (min as f64).max(max as f64);
    let scaled = (f64::from(value) * 65536.0).round();
    scaled.clamp(lo, hi) as ffi::FT_Fixed
}

fn apply_variation_coords(
    library: &Library,
    face: &mut Face<FontBacking>,
    variations: &[ResolvedAxisCoord],
) -> bool {
    let Some(mm_var) = MmVarGuard::get(library, face) else {
        return false;
    };
    let axes = mm_var.axes();
    if axes.is_empty() {
        return false;
    }
    let Ok(num_coords) = ffi::FT_UInt::try_from(axes.len()) else {
        return false;
    };
    let coords: Vec<ffi::FT_Fixed> = axes
        .iter()
        .map(|axis| {
            let axis_tag = u32::try_from(axis.tag).ok();
            axis_tag
                .and_then(|tag| variations.iter().find(|coord| coord.tag() == tag))
                .map_or(axis.def, |coord| {
                    ft_fixed_from_design_value(coord.value(), axis.minimum, axis.maximum)
                })
        })
        .collect();
    // SAFETY: `face.raw_mut()` is live and `coords` has `num_coords` entries
    // matching `mm_var.axes()` in order.
    unsafe { ffi::FT_Set_Var_Design_Coordinates(face.raw_mut(), num_coords, coords.as_ptr()) == 0 }
}

struct FontBacking(Arc<Font>);

impl Borrow<[u8]> for FontBacking {
    fn borrow(&self) -> &[u8] {
        self.0.data()
    }
}

struct OpenedFace {
    face: Face<FontBacking>,
    size_26_6: Option<isize>,
}

pub(super) struct NativeRasterizer {
    library: Option<Library>,
    // Face retains the exact cosmic Font, which owns its immutable backing.
    // No font-data copy or independent file lookup occurs when opening a face.
    // Variable instances are cached per resolved axis coordinate set so
    // alternating weights (e.g. Regular/Bold) never re-run FT_Set_Var_Design_Coordinates.
    faces: FxHashMap<FreeTypeFaceKey, Option<OpenedFace>>,
    /// Policies of faces the renderer chose itself ([`OutlinePolicy::Unresolved`]);
    /// a layout-resolved face's record carries its own.
    options: FxHashMap<(fontdb::ID, u32), Option<RenderOptions>>,
    surface_options: SurfaceFontOptions,
}

impl Default for NativeRasterizer {
    fn default() -> Self {
        Self {
            library: Library::init().ok(),
            faces: FxHashMap::default(),
            options: FxHashMap::default(),
            surface_options: SurfaceFontOptions::default(),
        }
    }
}

impl NativeRasterizer {
    pub(super) fn surface_options(&self) -> SurfaceFontOptions {
        self.surface_options
    }

    /// Return whether cached masks/options must be invalidated by the owner.
    pub(super) fn set_surface_options(&mut self, options: SurfaceFontOptions) -> bool {
        if self.surface_options == options {
            return false;
        }
        self.surface_options = options;
        self.clear();
        true
    }

    pub(super) fn clear(&mut self) {
        self.faces.clear();
        self.options.clear();
    }

    pub(super) fn rasterize(
        &mut self,
        source: &Arc<Font>,
        info: &fontdb::FaceInfo,
        key: CacheKey,
        mode: GlyphRenderMode,
        explicit_variations: &[FontVariationCoord],
        synthesis: FontSynthesis,
        policy: OutlinePolicy,
    ) -> Option<RasterGlyphImage> {
        let swash_face = source.as_swash();
        // Pixel fonts and embedded bitmap/color artwork tables keep their
        // existing replay contracts. Variable fonts (`fvar`) and synthetic
        // oblique/bold are rasterized natively through FreeType so they retain
        // Fontconfig hinting and LCD subpixel filtering.
        if key.flags.contains(CacheKeyFlags::PIXEL_FONT)
            || [*b"sbix", *b"CBDT", *b"EBDT", *b"COLR", *b"SVG "]
                .iter()
                .any(|tag| swash_face.table_by_tag(u32::from_be_bytes(*tag)).is_some())
        {
            return None;
        }
        let size = f32::from_bits(key.font_size_bits);
        let size_26_6 = (f64::from(size) * 64.0).round();
        if !size.is_finite() || size <= 0.0 || size > 8192.0 || size_26_6 < 1.0 {
            return None;
        }
        let plan = GlyphSynthesisPlan::from_request(key.flags, synthesis);
        let font_axes = extract_swash_variation_axes(swash_face);
        let variations = resolve_variation_coords(
            &font_axes,
            explicit_variations,
            plan.weight_fallback(key.font_weight.0),
        );
        let options = match policy {
            // The policy layout measured this face with. Its match saw the
            // face's own family and file; a query built here would see only
            // the pinned `neomacs-pin-N` handle.
            OutlinePolicy::Resolved(FaceRasterPolicy::Fontconfig(pattern)) => {
                RenderOptions::from_pattern_policy(pattern)
            }
            // Layout measured this face from its tables; Swash draws it the
            // same way.
            OutlinePolicy::Resolved(FaceRasterPolicy::Unmatched) => return None,
            OutlinePolicy::Unresolved => *self
                .options
                .entry((key.font_id, key.font_size_bits))
                .or_insert_with(|| FontconfigContext::system()?.options_for_face(info, size))
                .as_ref()?,
        };
        let options = options.for_surface(self.surface_options);
        let library = self.library.as_ref()?;
        let face_key = FreeTypeFaceKey {
            font_id: key.font_id,
            variations,
        };
        let opened = self
            .faces
            .entry(face_key)
            .or_insert_with_key(|entry_key| {
                let mut face = library
                    .new_memory_face2(
                        FontBacking(Arc::clone(source)),
                        isize::try_from(info.index).ok()?,
                    )
                    .ok()?;
                if !face.is_scalable() || face.has_fixed_sizes() || face.has_color() {
                    return None;
                }
                if !entry_key.variations.is_empty()
                    && !apply_variation_coords(library, &mut face, &entry_key.variations)
                {
                    return None;
                }
                Some(OpenedFace {
                    face,
                    size_26_6: None,
                })
            })
            .as_mut()?;
        // The cache key size already includes backing scale. 72 DPI makes
        // the 26.6 character size a physical pixel size without a second scale.
        let size_26_6 = size_26_6 as isize;
        if opened.size_26_6 != Some(size_26_6) {
            opened.face.set_char_size(0, size_26_6, 72, 72).ok()?;
            opened.size_26_6 = Some(size_26_6);
        }
        let face = &opened.face;
        let mut matrix = plan.slant.matrix();
        // CacheKey bins use the Swash/native-adapter convention: positive y
        // moves ink upwards, just as FreeType's outline coordinates do.
        let mut delta = Vector {
            x: (key.x_bin.as_float() * 64.0).round() as _,
            y: (key.y_bin.as_float() * 64.0).round() as _,
        };
        face.set_transform(&mut matrix, &mut delta);
        let requested = match mode {
            GlyphRenderMode::Alpha => FontRenderMode::Alpha,
            GlyphRenderMode::Subpixel => FontRenderMode::Subpixel,
        };
        let render_mode = options.render_mode(requested);
        if matches!(render_mode, RenderMode::Lcd) {
            library.set_lcd_filter(options.lcd_filter()).ok()?;
        }
        face.load_glyph(
            u32::from(key.glyph_id),
            options.load_flags(
                key.flags.contains(CacheKeyFlags::DISABLE_HINTING),
                requested,
            ),
        )
        .ok()?;
        if matches!(plan.bold, BoldSynthesis::Embolden) {
            // SAFETY: `load_glyph` succeeded on a live `FT_Face` without
            // `FT_LOAD_RENDER`, so `face.raw().glyph` is a valid glyph slot
            // holding the loaded outline prior to `render_glyph`.
            let slot_ptr = face.raw().glyph;
            if !slot_ptr.is_null() {
                unsafe { ffi::FT_GlyphSlot_Embolden(slot_ptr) };
            }
        }
        face.glyph().render_glyph(render_mode).ok()?;
        let slot = face.glyph();
        let bitmap = slot.bitmap();
        let width = usize::try_from(bitmap.width()).ok()?;
        let height = usize::try_from(bitmap.rows()).ok()?;
        let pixel_mode = bitmap.pixel_mode().ok()?;
        let (physical_width, row_bytes) = match pixel_mode {
            PixelMode::Gray => (width, width),
            PixelMode::Mono => (width, width.checked_add(7)? / 8),
            PixelMode::Lcd if width % 3 == 0 => (width / 3, width),
            // Empty glyphs can have no pixel format and a null buffer.
            PixelMode::None if width == 0 || height == 0 => (width, 0),
            _ => return None,
        };
        if physical_width.checked_mul(height)? > MAX_PIXELS {
            return None;
        }
        // SAFETY: this live glyph slot owns the bitmap until the next load.
        // FreeType stores `buffer` at the lowest memory address of the
        // `height * |pitch|`-byte allocation, with negative `pitch` indicating
        // bottom-up row storage; `copy_rows` bounds every access to that span.
        let rows = unsafe { copy_rows(bitmap.raw().buffer, bitmap.pitch(), height, row_bytes) }?;
        let (data, content) = match pixel_mode {
            PixelMode::Gray => (
                normalize_gray(rows, u32::try_from(bitmap.raw().num_grays).ok()?)?,
                RasterContent::Mask,
            ),
            PixelMode::Mono => (unpack_mono(&rows, width, height)?, RasterContent::Mask),
            PixelMode::Lcd => (pack_lcd(&rows)?, RasterContent::SubpixelMask),
            PixelMode::None => (Vec::new(), RasterContent::Mask),
            _ => return None,
        };
        Some(RasterGlyphImage {
            left: slot.bitmap_left(),
            top: slot.bitmap_top(),
            width: u32::try_from(physical_width).ok()?,
            height: u32::try_from(height).ok()?,
            data,
            content,
            blend: super::types::GlyphCoverageBlend::Standard,
        })
    }
}

/// Copy logical top-to-bottom rows, discarding pitch padding.
///
/// # Safety
/// `buffer` must point to the lowest memory address of a live FreeType bitmap
/// covering `height * |pitch|` readable bytes (`FT_Bitmap.buffer`). When
/// `pitch >= 0` row 0 starts at `buffer`; when `pitch < 0` (up-flow) row 0
/// starts at `buffer + (height - 1) * |pitch|` and row `height - 1` starts at
/// `buffer`.
unsafe fn copy_rows(
    buffer: *const u8,
    pitch: i32,
    height: usize,
    row_bytes: usize,
) -> Option<Vec<u8>> {
    let length = height.checked_mul(row_bytes)?;
    if length == 0 {
        return Some(Vec::new());
    }
    let stride = usize::try_from(pitch.unsigned_abs()).ok()?;
    if buffer.is_null() || stride < row_bytes {
        return None;
    }
    if length > MAX_PIXELS * 4 {
        return None;
    }
    let total_bytes = height.checked_mul(stride)?;
    if total_bytes > isize::MAX as usize {
        return None;
    }
    let mut data = Vec::with_capacity(length);
    for row in 0..height {
        let physical_row = if pitch < 0 { height - 1 - row } else { row };
        let offset = physical_row.checked_mul(stride)?;
        // SAFETY: `physical_row < height` and `row_bytes <= stride`, so
        // `offset + row_bytes <= total_bytes <= isize::MAX` stays inside the
        // `height * |pitch|`-byte FreeType bitmap buffer rooted at `buffer`.
        let bytes = unsafe { std::slice::from_raw_parts(buffer.add(offset), row_bytes) };
        data.extend_from_slice(bytes);
    }
    Some(data)
}

fn normalize_gray(mut bytes: Vec<u8>, levels: u32) -> Option<Vec<u8>> {
    if levels < 2 || levels > 256 {
        return None;
    }
    if levels != 256 {
        let maximum = levels - 1;
        for byte in &mut bytes {
            if u32::from(*byte) > maximum {
                return None;
            }
            *byte = ((u32::from(*byte) * 255 + maximum / 2) / maximum) as u8;
        }
    }
    Some(bytes)
}

fn unpack_mono(rows: &[u8], width: usize, height: usize) -> Option<Vec<u8>> {
    let stride = width.checked_add(7)? / 8;
    if rows.len() != stride.checked_mul(height)? {
        return None;
    }
    let mut mask = Vec::with_capacity(width.checked_mul(height)?);
    for row in rows.chunks_exact(stride.max(1)) {
        mask.extend((0..width).map(|x| {
            if row[x / 8] & (0x80 >> (x % 8)) != 0 {
                255
            } else {
                0
            }
        }));
    }
    Some(mask)
}

fn pack_lcd(rgb: &[u8]) -> Option<Vec<u8>> {
    if rgb.len() % 3 != 0 {
        return None;
    }
    let mut rgba = Vec::with_capacity(rgb.len().checked_div(3)?.checked_mul(4)?);
    for pixel in rgb.chunks_exact(3) {
        // Fontconfig's RGB/BGR order is applied once by the atlas after this
        // adapter returns natural FreeType R,G,B samples.
        rgba.extend_from_slice(&[
            pixel[0],
            pixel[1],
            pixel[2],
            pixel[0].max(pixel[1]).max(pixel[2]),
        ]);
    }
    Some(rgba)
}

#[cfg(test)]
#[path = "tests/linux_test.rs"]
mod tests;
