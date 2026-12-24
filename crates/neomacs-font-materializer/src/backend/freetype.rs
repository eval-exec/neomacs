//! FreeType-backed exact-font materialization (Linux & Windows).

use crate::{
    BitmapLineHeightPolicy, BitmapStrikeKey, FixedFontSpacing, FontCapability,
    FontMaterializationError, FontOpenRequest, FontReplay, GlyphSampling, GlyphTextExtents,
    GlyphTextMetrics, OpenedFont, OpenedFontMetrics, RasterPixels, RasterizedGlyph,
    ResolvedGlyphId,
};
use freetype::Library;
use freetype::face::LoadFlag;

#[derive(Clone)]
pub(crate) struct OpenedFace(freetype::Face);

impl OpenedFace {
    pub(crate) fn glyph_for_char(&self, ch: char) -> Option<ResolvedGlyphId> {
        self.0.get_char_index(ch as usize).map(ResolvedGlyphId::new)
    }

    pub(crate) fn rasterize(
        &self,
        glyph: ResolvedGlyphId,
        device_scale: f32,
    ) -> Result<RasterizedGlyph, FontMaterializationError> {
        self.0
            .load_glyph(glyph.get(), LoadFlag::RENDER | LoadFlag::COLOR)
            .map_err(|error| FontMaterializationError::LoadGlyph {
                glyph_id: glyph.get(),
                reason: error.to_string(),
            })?;
        let slot = self.0.glyph();
        let bitmap = slot.bitmap();
        let mode = bitmap
            .pixel_mode()
            .map_err(|error| FontMaterializationError::UnsupportedPixelMode(error.to_string()))?;
        let (width_px, height_px) = bitmap_dimensions(&bitmap)?;
        let pixels = match mode {
            freetype::bitmap::PixelMode::Mono => {
                RasterPixels::Mask8(normalize_mono_bitmap(&bitmap)?)
            }
            freetype::bitmap::PixelMode::Gray => {
                RasterPixels::Mask8(normalize_gray_bitmap(&bitmap)?)
            }
            freetype::bitmap::PixelMode::Gray2 => {
                RasterPixels::Mask8(normalize_packed_gray_bitmap(&bitmap, 2)?)
            }
            freetype::bitmap::PixelMode::Gray4 => {
                RasterPixels::Mask8(normalize_packed_gray_bitmap(&bitmap, 4)?)
            }
            freetype::bitmap::PixelMode::Bgra => {
                RasterPixels::Bgra8(normalize_bgra_bitmap(&bitmap)?)
            }
            other => {
                return Err(FontMaterializationError::UnsupportedPixelMode(format!(
                    "{other:?}"
                )));
            }
        };
        Ok(RasterizedGlyph {
            width_px,
            height_px,
            left_px: slot.bitmap_left(),
            top_px: slot.bitmap_top(),
            advance_px: (slot.metrics().horiAdvance >> 6) as f32 / device_scale,
            pixels,
        })
    }

    pub(crate) fn text_extents(
        &self,
        glyph: ResolvedGlyphId,
        device_scale: f32,
    ) -> Result<GlyphTextExtents, FontMaterializationError> {
        let scalable = self.0.is_scalable();
        let flags = if scalable {
            LoadFlag::NO_HINTING | LoadFlag::NO_BITMAP
        } else {
            LoadFlag::DEFAULT
        };
        self.0.load_glyph(glyph.get(), flags).map_err(|error| {
            FontMaterializationError::LoadGlyph {
                glyph_id: glyph.get(),
                reason: error.to_string(),
            }
        })?;
        let metrics = self.0.glyph().metrics();
        Ok(text_extents_from_metrics(
            i64::from(metrics.horiBearingX),
            i64::from(metrics.horiBearingY),
            i64::from(metrics.width),
            i64::from(metrics.height),
            i64::from(metrics.horiAdvance),
            device_scale,
        ))
    }

    pub(crate) fn glyph_advance_px(
        &self,
        glyph: ResolvedGlyphId,
        device_scale: f32,
    ) -> Result<f32, FontMaterializationError> {
        self.0
            .load_glyph(glyph.get(), LoadFlag::DEFAULT)
            .map_err(|error| FontMaterializationError::LoadGlyph {
                glyph_id: glyph.get(),
                reason: error.to_string(),
            })?;
        Ok((self.0.glyph().metrics().horiAdvance >> 6) as f32 / device_scale)
    }
}

pub(crate) struct MaterializerBackend {
    library: Library,
}

impl MaterializerBackend {
    pub(crate) fn new() -> Result<Self, FontMaterializationError> {
        let library = Library::init()
            .map_err(|error| FontMaterializationError::BackendInitialization(error.to_string()))?;
        Ok(Self { library })
    }

    pub(crate) fn text_metrics_for_char(
        &self,
        asset: &crate::FontFileAsset,
        requested_layout_px: f32,
        device_scale: f32,
        ch: char,
    ) -> Result<GlyphTextMetrics, FontMaterializationError> {
        if !(requested_layout_px.is_finite() && requested_layout_px > 0.0) {
            return Err(FontMaterializationError::InvalidRequestedSize);
        }
        let face = self
            .library
            .new_face(asset.path(), asset.face_index() as isize)
            .map_err(|error| FontMaterializationError::OpenFace {
                path: asset.path().to_owned(),
                reason: error.to_string(),
            })?;
        let device_px = (requested_layout_px * device_scale.max(f32::EPSILON))
            .round()
            .max(1.0) as u32;
        face.set_pixel_sizes(device_px, device_px)
            .map_err(|error| FontMaterializationError::SelectSize {
                device_px,
                reason: error.to_string(),
            })?;
        let glyph = face
            .get_char_index(ch as usize)
            .ok_or(FontMaterializationError::MissingGlyph)?;
        face.load_glyph(glyph, LoadFlag::DEFAULT).map_err(|error| {
            FontMaterializationError::LoadGlyph {
                glyph_id: glyph as u32,
                reason: error.to_string(),
            }
        })?;
        let metrics = face.glyph().metrics();
        Ok(GlyphTextMetrics {
            code: glyph as u32,
            extents: text_extents_from_metrics(
                i64::from(metrics.horiBearingX),
                i64::from(metrics.horiBearingY),
                i64::from(metrics.width),
                i64::from(metrics.height),
                i64::from(metrics.horiAdvance),
                device_scale,
            ),
        })
    }

    pub(crate) fn open(
        &self,
        request: FontOpenRequest<'_>,
    ) -> Result<OpenedFont, FontMaterializationError> {
        let face = self.open_bitmap_face(request)?;
        let scale = request.device_scale.get();
        let device_px = (request.requested_layout_px * scale).round().max(1.0) as u32;
        let strike_index = if let Some(selected_ppem) = request.selected_device_ppem_26_6 {
            let selected_ppem = i64::from(selected_ppem);
            let index = exact_strike_index(&face, selected_ppem)
                .ok_or(FontMaterializationError::MissingSelectedStrike)?;
            face.select_size(index as i32).map_err(|error| {
                FontMaterializationError::SelectStrike {
                    index,
                    reason: error.to_string(),
                }
            })?;
            index
        } else {
            match face.set_pixel_sizes(device_px, device_px) {
                Ok(()) => {
                    let size = face
                        .size_metrics()
                        .ok_or(FontMaterializationError::MissingSizeMetrics)?;
                    selected_strike_index(&face, size.x_ppem, size.y_ppem)
                        .ok_or(FontMaterializationError::MissingSelectedStrike)?
                }
                Err(size_error) => {
                    // GNU's font entity normally carries the concrete size chosen
                    // by Fontconfig before `ftfont_open` calls
                    // `FT_Set_Pixel_Sizes`. The replay boundary receives only the
                    // requested layout size, so fixed-only SFNT wrappers (OTB in
                    // particular) can reject that intermediate request. Select
                    // the nearest advertised strike explicitly, then record it;
                    // renderer replay never repeats this policy decision.
                    let target_ppem_26_6 = i64::from(device_px) << 6;
                    let Some(index) = closest_strike_index(&face, target_ppem_26_6) else {
                        return Err(FontMaterializationError::SelectSize {
                            device_px,
                            reason: size_error.to_string(),
                        });
                    };
                    face.select_size(index as i32).map_err(|error| {
                        FontMaterializationError::SelectStrike {
                            index,
                            reason: error.to_string(),
                        }
                    })?;
                    index
                }
            }
        };
        let size = face
            .size_metrics()
            .ok_or(FontMaterializationError::MissingSizeMetrics)?;
        let replay = FontReplay::FreeTypeBitmap {
            asset: request.asset.clone(),
            strike: BitmapStrikeKey {
                index: strike_index,
                x_ppem_26_6: i64::from(size.x_ppem) << 6,
                y_ppem_26_6: i64::from(size.y_ppem) << 6,
            },
            sampling: GlyphSampling::Nearest,
            spacing: request.spacing,
        };
        Ok(opened_bitmap_font(request, face, replay, size))
    }

    pub(crate) fn inspect(
        &self,
        asset: &crate::FontFileAsset,
    ) -> Result<FontCapability, FontMaterializationError> {
        let path = asset.path();
        let face = self
            .library
            .new_face(path, asset.face_index() as isize)
            .map_err(|error| FontMaterializationError::OpenFace {
                path: path.to_owned(),
                reason: error.to_string(),
            })?;
        if face.is_scalable() || !face.has_fixed_sizes() || face.raw().num_fixed_sizes <= 0 {
            return Err(FontMaterializationError::NotBitmapFace);
        }
        Ok(FontCapability::FreeTypeBitmap {
            strikes: (0..face.raw().num_fixed_sizes as u32)
                .filter_map(|index| strike_at(&face, index).map(|strike| (index, strike)))
                .map(|(index, strike)| BitmapStrikeKey {
                    index,
                    x_ppem_26_6: ft_pos_i64(strike.x_ppem),
                    y_ppem_26_6: ft_pos_i64(strike.y_ppem),
                })
                .collect(),
        })
    }

    pub(crate) fn reopen(
        &self,
        request: FontOpenRequest<'_>,
        replay: FontReplay,
    ) -> Result<OpenedFont, FontMaterializationError> {
        let FontReplay::FreeTypeBitmap {
            asset,
            strike,
            spacing,
            ..
        } = &replay
        else {
            return Err(FontMaterializationError::ReplayMethodMismatch);
        };
        if asset != request.asset {
            return Err(FontMaterializationError::ReplayAssetMismatch);
        }
        let strike = *strike;
        let request = FontOpenRequest {
            spacing: *spacing,
            ..request
        };
        let face = self.open_bitmap_face(request)?;
        let recorded =
            strike_at(&face, strike.index).ok_or(FontMaterializationError::ReplayStrikeMismatch)?;
        if ft_pos_i64(recorded.x_ppem) != strike.x_ppem_26_6
            || ft_pos_i64(recorded.y_ppem) != strike.y_ppem_26_6
        {
            return Err(FontMaterializationError::ReplayStrikeMismatch);
        }
        face.select_size(strike.index as i32).map_err(|error| {
            FontMaterializationError::SelectStrike {
                index: strike.index,
                reason: error.to_string(),
            }
        })?;
        let size = face
            .size_metrics()
            .ok_or(FontMaterializationError::MissingSizeMetrics)?;
        if i64::from(size.x_ppem) << 6 != strike.x_ppem_26_6
            || i64::from(size.y_ppem) << 6 != strike.y_ppem_26_6
        {
            return Err(FontMaterializationError::ReplayStrikeMismatch);
        }
        Ok(opened_bitmap_font(request, face, replay, size))
    }

    fn open_bitmap_face(
        &self,
        request: FontOpenRequest<'_>,
    ) -> Result<freetype::Face, FontMaterializationError> {
        if !request.requested_layout_px.is_finite() || request.requested_layout_px <= 0.0 {
            return Err(FontMaterializationError::InvalidRequestedSize);
        }
        let path = request.asset.path();
        let face = self
            .library
            .new_face(path, request.asset.face_index() as isize)
            .map_err(|error| FontMaterializationError::OpenFace {
                path: path.to_owned(),
                reason: error.to_string(),
            })?;
        if face.is_scalable() || !face.has_fixed_sizes() {
            return Err(FontMaterializationError::NotBitmapFace);
        }
        Ok(face)
    }
}

/// GNU `ftcrfont_glyph_extents` rounding over FreeType 26.6 metrics.
///
/// `hori_bearing_y`/`height` point down in FreeType's coordinate system;
/// cairo's `y_bearing` is the negated top, which is what the ascent and
/// descent formulas use.
fn text_extents_from_metrics(
    hori_bearing_x: i64,
    hori_bearing_y: i64,
    width: i64,
    height: i64,
    hori_advance: i64,
    device_scale: f32,
) -> GlyphTextExtents {
    let scale = device_scale.max(f32::EPSILON);
    let fixed = |value: i64| value as f64 / 64.0;
    let x_bearing = fixed(hori_bearing_x);
    let y_bearing = -fixed(hori_bearing_y);
    let width = fixed(width);
    let height = fixed(height);
    let x_advance = fixed(hori_advance);
    GlyphTextExtents {
        lbearing_px: (x_bearing.floor() as f32) / scale,
        rbearing_px: ((x_bearing + width).ceil() as f32) / scale,
        advance_px: (x_advance.round() as f32) / scale,
        ascent_px: (((-y_bearing) - 1.0 / 256.0).ceil() as f32) / scale,
        descent_px: ((height + y_bearing).ceil() as f32) / scale,
    }
}

fn opened_bitmap_font(
    request: FontOpenRequest<'_>,
    face: freetype::Face,
    replay: FontReplay,
    size: freetype::ffi::FT_Size_Metrics,
) -> OpenedFont {
    let mut average_advance = 0i64;
    let mut glyph_count = 0i64;
    let mut space_advance = 0i64;
    for ch in 32usize..127 {
        if face.load_char(ch, LoadFlag::DEFAULT).is_err() {
            continue;
        }
        let advance = ft_pos_i64(face.glyph().metrics().horiAdvance) >> 6;
        if ch == 32 {
            space_advance = advance;
        }
        average_advance += advance;
        glyph_count += 1;
    }
    if glyph_count != 0 {
        average_advance /= glyph_count;
    }

    let scale = request.device_scale.get();
    let to_layout_px = |device_value: i64| device_value as f32 / scale;
    let ascent_px = to_layout_px(ft_pos_i64(size.ascender) >> 6);
    let descent_px = to_layout_px((-ft_pos_i64(size.descender)) >> 6);
    let native_height_px = to_layout_px(ft_pos_i64(size.height) >> 6);
    let max_advance_px = to_layout_px(ft_pos_i64(size.max_advance) >> 6);
    let (space_advance_px, average_advance_px) = fixed_font_horizontal_metrics(
        request.spacing,
        max_advance_px,
        to_layout_px(space_advance),
        to_layout_px(average_advance),
    );
    OpenedFont::new(
        replay,
        OpenedFontMetrics {
            requested_layout_px: request.requested_layout_px,
            effective_layout_px: f32::from(size.y_ppem) / scale,
            ascent_px,
            descent_px,
            height_px: bitmap_line_height(
                ascent_px,
                descent_px,
                native_height_px,
                request.line_height,
            ),
            max_advance_px,
            space_advance_px,
            average_advance_px,
        },
        scale,
        OpenedFace(face),
    )
}

fn fixed_font_horizontal_metrics(
    spacing: FixedFontSpacing,
    max_advance_px: f32,
    measured_space_px: f32,
    measured_average_px: f32,
) -> (f32, f32) {
    match spacing {
        FixedFontSpacing::ProportionalOrDual => (measured_space_px, measured_average_px),
        FixedFontSpacing::MonospaceOrCharacterCell => (max_advance_px, max_advance_px),
    }
}

fn bitmap_line_height(
    ascent_px: f32,
    descent_px: f32,
    native_height_px: f32,
    policy: BitmapLineHeightPolicy,
) -> f32 {
    match policy {
        BitmapLineHeightPolicy::GnuDefault => ascent_px + descent_px,
        BitmapLineHeightPolicy::NativeMetrics => native_height_px,
    }
}

fn bitmap_dimensions(bitmap: &freetype::Bitmap) -> Result<(u32, u32), FontMaterializationError> {
    let raw_width = bitmap.width();
    let width =
        u32::try_from(raw_width).map_err(|_| FontMaterializationError::MalformedBitmapBuffer {
            expected: 1,
            actual: 0,
        })?;
    let raw_rows = bitmap.rows();
    let height =
        u32::try_from(raw_rows).map_err(|_| FontMaterializationError::MalformedBitmapBuffer {
            expected: 1,
            actual: 0,
        })?;
    Ok((width, height))
}

fn bitmap_output_len(row_len: usize, height: usize) -> Result<usize, FontMaterializationError> {
    row_len
        .checked_mul(height)
        .ok_or(FontMaterializationError::MalformedBitmapBuffer {
            expected: usize::MAX,
            actual: 0,
        })
}

fn normalize_mono_bitmap(bitmap: &freetype::Bitmap) -> Result<Vec<u8>, FontMaterializationError> {
    let (width, height) = bitmap_dimensions(bitmap)?;
    if width == 0 || height == 0 {
        return Ok(Vec::new());
    }
    let width_usize = width as usize;
    let height_usize = height as usize;
    let mut mask = vec![0; bitmap_output_len(width_usize, height_usize)?];
    let required_row_len = width.div_ceil(8) as usize;
    for y in 0..height_usize {
        let row = bitmap_row(bitmap, y, required_row_len)?;
        let output = &mut mask[y * width_usize..(y + 1) * width_usize];
        for (x, alpha) in output.iter_mut().enumerate() {
            let bit = 0x80 >> (x & 7);
            *alpha = if row[x >> 3] & bit != 0 { 255 } else { 0 };
        }
    }
    Ok(mask)
}

fn normalize_gray_bitmap(bitmap: &freetype::Bitmap) -> Result<Vec<u8>, FontMaterializationError> {
    let (width, height) = bitmap_dimensions(bitmap)?;
    if width == 0 || height == 0 {
        return Ok(Vec::new());
    }
    let width_usize = width as usize;
    let height_usize = height as usize;
    let mut mask = vec![0; bitmap_output_len(width_usize, height_usize)?];
    let max_gray = bitmap.raw().num_grays.saturating_sub(1).max(1) as u32;
    for y in 0..height_usize {
        let row = bitmap_row(bitmap, y, width_usize)?;
        let output = &mut mask[y * width_usize..(y + 1) * width_usize];
        for (alpha, value) in output.iter_mut().zip(row.iter().copied()) {
            *alpha = (u32::from(value) * 255 / max_gray) as u8;
        }
    }
    Ok(mask)
}

fn normalize_packed_gray_bitmap(
    bitmap: &freetype::Bitmap,
    bits_per_pixel: u8,
) -> Result<Vec<u8>, FontMaterializationError> {
    let (width, height) = bitmap_dimensions(bitmap)?;
    if width == 0 || height == 0 {
        return Ok(Vec::new());
    }
    let width_usize = width as usize;
    let height_usize = height as usize;
    let mut mask = vec![0; bitmap_output_len(width_usize, height_usize)?];
    let pixels_per_byte = 8 / usize::from(bits_per_pixel);
    let required_row_len = width_usize.div_ceil(pixels_per_byte);
    let value_mask = (1u8 << bits_per_pixel) - 1;
    for y in 0..height_usize {
        let row = bitmap_row(bitmap, y, required_row_len)?;
        let output = &mut mask[y * width_usize..(y + 1) * width_usize];
        for (x, alpha) in output.iter_mut().enumerate() {
            let shift = 8 - usize::from(bits_per_pixel) * (x % pixels_per_byte + 1);
            let value = (row[x / pixels_per_byte] >> shift) & value_mask;
            *alpha = (u16::from(value) * 255 / u16::from(value_mask)) as u8;
        }
    }
    Ok(mask)
}

fn normalize_bgra_bitmap(bitmap: &freetype::Bitmap) -> Result<Vec<u8>, FontMaterializationError> {
    let (width, height) = bitmap_dimensions(bitmap)?;
    if width == 0 || height == 0 {
        return Ok(Vec::new());
    }
    let row_len =
        (width as usize)
            .checked_mul(4)
            .ok_or(FontMaterializationError::MalformedBitmapBuffer {
                expected: usize::MAX,
                actual: 0,
            })?;
    let height_usize = height as usize;
    let mut pixels = vec![0; bitmap_output_len(row_len, height_usize)?];
    for y in 0..height_usize {
        pixels[y * row_len..(y + 1) * row_len].copy_from_slice(bitmap_row(bitmap, y, row_len)?);
    }
    Ok(pixels)
}

fn bitmap_row(
    bitmap: &freetype::Bitmap,
    y: usize,
    required_len: usize,
) -> Result<&[u8], FontMaterializationError> {
    let rows = usize::try_from(bitmap.rows()).map_err(|_| {
        FontMaterializationError::MalformedBitmapBuffer {
            expected: y.saturating_add(1),
            actual: 0,
        }
    })?;
    if y >= rows {
        return Err(FontMaterializationError::MalformedBitmapBuffer {
            expected: y.saturating_add(1),
            actual: rows,
        });
    }
    let pitch = bitmap.pitch();
    let row_bytes = pitch.unsigned_abs() as usize;
    let buffer = bitmap.raw().buffer;
    if buffer.is_null() || row_bytes < required_len {
        return Err(FontMaterializationError::MalformedBitmapBuffer {
            expected: required_len,
            actual: row_bytes,
        });
    }
    // FreeType stores `buffer` at the lowest address. For positive pitch
    // (down-flow), row 0 is at `buffer` and row `y` is at `y * row_bytes`.
    // For negative pitch (up-flow), row 0 is the highest row at
    // `(rows - 1) * row_bytes`, and row `y` is at `(rows - 1 - y) * row_bytes`.
    let physical_row = if pitch < 0 { rows - 1 - y } else { y };
    let byte_offset = physical_row
        .checked_mul(row_bytes)
        .filter(|offset| {
            offset
                .checked_add(required_len)
                .is_some_and(|end| end <= isize::MAX as usize)
        })
        .ok_or(FontMaterializationError::MalformedBitmapBuffer {
            expected: required_len,
            actual: row_bytes,
        })?;
    // SAFETY: `y < rows` ensures `physical_row < rows`, `row_bytes >= required_len`
    // keeps `[byte_offset..byte_offset + required_len]` inside the FreeType
    // bitmap buffer (`rows * row_bytes` bytes), and `buffer` is non-null and
    // stays valid for `&freetype::Bitmap`.
    Ok(unsafe { std::slice::from_raw_parts(buffer.add(byte_offset), required_len) })
}

fn selected_strike_index(face: &freetype::Face, x_ppem: u16, y_ppem: u16) -> Option<u32> {
    let raw = face.raw();
    if raw.num_fixed_sizes <= 0 || raw.available_sizes.is_null() {
        return None;
    }
    let strikes =
        unsafe { std::slice::from_raw_parts(raw.available_sizes, raw.num_fixed_sizes as usize) };
    strikes
        .iter()
        .position(|strike| {
            ft_pos_i64(strike.x_ppem) == i64::from(x_ppem) << 6
                && ft_pos_i64(strike.y_ppem) == i64::from(y_ppem) << 6
        })
        .map(|index| index as u32)
}

fn closest_strike_index(face: &freetype::Face, target_ppem_26_6: i64) -> Option<u32> {
    let raw = face.raw();
    if raw.num_fixed_sizes <= 0 || raw.available_sizes.is_null() {
        return None;
    }
    let strikes =
        unsafe { std::slice::from_raw_parts(raw.available_sizes, raw.num_fixed_sizes as usize) };
    strikes
        .iter()
        .enumerate()
        .min_by_key(|(index, strike)| {
            (
                ft_pos_i64(strike.x_ppem).abs_diff(target_ppem_26_6)
                    + ft_pos_i64(strike.y_ppem).abs_diff(target_ppem_26_6),
                *index,
            )
        })
        .map(|(index, _)| index as u32)
}

fn exact_strike_index(face: &freetype::Face, target_ppem_26_6: i64) -> Option<u32> {
    let raw = face.raw();
    if raw.num_fixed_sizes <= 0 || raw.available_sizes.is_null() {
        return None;
    }
    let strikes =
        unsafe { std::slice::from_raw_parts(raw.available_sizes, raw.num_fixed_sizes as usize) };
    strikes
        .iter()
        .position(|strike| ft_pos_i64(strike.y_ppem) == target_ppem_26_6)
        .map(|index| index as u32)
}

fn ft_pos_i64(value: freetype::ffi::FT_Pos) -> i64 {
    use std::cfg_select;
    cfg_select! {
        any(windows, target_pointer_width = "32") => i64::from(value),
        _ => value,
    }
}

fn strike_at(face: &freetype::Face, index: u32) -> Option<freetype::ffi::FT_Bitmap_Size> {
    let raw = face.raw();
    if raw.num_fixed_sizes <= 0 || raw.available_sizes.is_null() {
        return None;
    }
    let strikes =
        unsafe { std::slice::from_raw_parts(raw.available_sizes, raw.num_fixed_sizes as usize) };
    strikes.get(index as usize).copied()
}

#[cfg(test)]
#[path = "../tests/lib_test.rs"]
mod lib_test;
