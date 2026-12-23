//! Exact opened-font glyph metrics via Windows DirectWrite (`IDWriteFontFace`).
//!
//! Mirrors GNU `src/w32dwrite.c`:
//! - `w32_dwrite_encode_char` (`:885-904`): `GetGlyphIndices`, glyph 0 = missing.
//! - `text_extents_internal` (`:776-882`): `GetGdiCompatibleGlyphMetrics` with
//!   `pixelsPerDip = 1.0`, `transform = NULL` (identity), `useGdiNatural = TRUE`,
//!   and `GetGlyphRunOutline` for per-glyph vertical ink bounds (`ascent = round(-min_y)`,
//!   `descent = round(max_y)`).
//!
//! Uses a stack-allocated `ID2D1SimplifiedGeometrySink` (mirroring GNU
//! `struct geometry_sink` at `src/w32dwrite.c:588-685`) instead of
//! `dwrote::FontFace::glyph_run_outline` (which leaks its boxed sink on every
//! call in `dwrote 0.11.5`), and manages `IDWriteFontFace5`/`IDWriteFontResource`
//! through `ComPtr` instead of `dwrote::FontFace::variations` (which leaks
//! `IDWriteFontResource` in `dwrote 0.11.5`).

use super::font_matches;
use dwrote::{DWRITE_FONT_SIMULATIONS_NONE, FontCollection, FontFace, FontFile};
use neomacs_display_protocol::font::{
    FontBackendKind, FontFilePath, FontVariationCoord, ResolvedFontIdentity,
};
use std::collections::VecDeque;
use std::ptr;
use std::slice;
use winapi::Interface;
use winapi::ctypes::c_void;
use winapi::shared::basetsd::UINT32;
use winapi::shared::guiddef::REFIID;
use winapi::shared::minwindef::{FALSE, TRUE, ULONG};
use winapi::shared::winerror::{E_NOINTERFACE, S_OK};
use winapi::um::d2d1::{
    D2D1_BEZIER_SEGMENT, D2D1_FIGURE_BEGIN, D2D1_FIGURE_END, D2D1_FILL_MODE, D2D1_PATH_SEGMENT,
    D2D1_POINT_2F, ID2D1SimplifiedGeometrySink, ID2D1SimplifiedGeometrySinkVtbl,
};
use winapi::um::dwrite::{IDWriteFontFace, IDWriteGeometrySink};
use winapi::um::dwrite_3::{
    DWRITE_FONT_AXIS_ATTRIBUTES_VARIABLE, DWRITE_FONT_AXIS_VALUE, IDWriteFontFace5,
    IDWriteFontResource,
};
use winapi::um::unknwnbase::{IUnknown, IUnknownVtbl};
use winapi::um::winnt::HRESULT;
use wio::com::ComPtr;

const DIRECTWRITE_FACE_CACHE_CAP: usize = 32;

#[cfg(test)]
thread_local! {
    static EXACT_DIRECTWRITE_FACE_OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn exact_directwrite_face_opens() -> usize {
    EXACT_DIRECTWRITE_FACE_OPENS.get()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DirectWriteFaceCacheKey {
    file_path: Option<FontFilePath>,
    file_face_index: u32,
    postscript_name: Option<String>,
    variation_coords: Vec<FontVariationCoord>,
    stable_key: String,
}

impl DirectWriteFaceCacheKey {
    fn from_identity(identity: &ResolvedFontIdentity) -> Self {
        Self {
            file_path: identity.file_path.clone(),
            file_face_index: identity.file_face_index(),
            postscript_name: identity.postscript_name.clone(),
            variation_coords: identity.variation_coords.as_slice().to_vec(),
            stable_key: identity.stable_key.clone(),
        }
    }
}

struct CachedDirectWriteFace {
    key: DirectWriteFaceCacheKey,
    face: FontFace,
    design_units_per_em: f32,
}

/// Exact DirectWrite `IDWriteFontFace` cache owned by one `FontMetricsService`.
///
/// Retains native DirectWrite COM faces across glyph-metric batches until cache
/// invalidation or LRU eviction; no COM handle leaves `font_backend::windows`.
#[derive(Default)]
pub(crate) struct DirectWriteFaceCache {
    faces: VecDeque<CachedDirectWriteFace>,
}

impl DirectWriteFaceCache {
    pub(crate) fn clear(&mut self) {
        self.faces.clear();
    }

    pub(crate) fn len(&self) -> usize {
        self.faces.len()
    }

    /// Unshaped glyph codes and ink extents from one exact DirectWrite face at
    /// `font_size` with an identity transform (`pixelsPerDip = 1.0`).
    /// Missing coverage returns `None`; present zero-advance glyphs return `Some(...)`.
    pub(crate) fn glyph_text_metrics(
        &mut self,
        identity: &ResolvedFontIdentity,
        font_size: f32,
        characters: &[u32],
    ) -> Result<Vec<Option<neomacs_font_materializer::GlyphTextMetrics>>, String> {
        if !font_size.is_finite() || font_size <= 0.0 {
            return Err("opened font pixel size must be finite and positive".to_owned());
        }
        if identity.backend != FontBackendKind::DirectWrite {
            return Err(format!(
                "DirectWrite glyph probe does not support backend {:?}",
                identity.backend
            ));
        }
        let cached = self.cached_face(identity)?;
        measure_directwrite_glyphs(
            &cached.face,
            cached.design_units_per_em,
            font_size,
            characters,
        )
    }

    fn cached_face(
        &mut self,
        identity: &ResolvedFontIdentity,
    ) -> Result<&CachedDirectWriteFace, String> {
        let key = DirectWriteFaceCacheKey::from_identity(identity);
        if let Some(index) = self.faces.iter().position(|face| face.key == key) {
            let face = self.faces.remove(index).expect("matched face is present");
            self.faces.push_front(face);
        } else {
            let face = open_exact_directwrite_face(identity)?;
            let du_per_em = face.metrics().metrics0().designUnitsPerEm;
            if du_per_em == 0 {
                return Err("DirectWrite font reported zero designUnitsPerEm".to_owned());
            }
            if self.faces.len() == DIRECTWRITE_FACE_CACHE_CAP {
                self.faces.pop_back();
            }
            self.faces.push_front(CachedDirectWriteFace {
                key,
                face,
                design_units_per_em: f32::from(du_per_em),
            });
        }
        Ok(&self.faces[0])
    }
}

fn open_exact_directwrite_face(identity: &ResolvedFontIdentity) -> Result<FontFace, String> {
    let base = if let Some(path) = identity.file_path.as_deref() {
        let font_file = FontFile::new_from_path(path)
            .ok_or_else(|| format!("DirectWrite could not open font file: {path}"))?;
        font_file
            .create_face(identity.file_face_index(), DWRITE_FONT_SIMULATIONS_NONE)
            .map_err(|hr| {
                format!(
                    "DirectWrite could not open face {} in {path}: HRESULT {hr:#010x}",
                    identity.file_face_index()
                )
            })?
    } else {
        find_native_directwrite_face(identity).ok_or_else(|| {
            format!(
                "DirectWrite could not open exact native font identity: {}",
                identity.stable_key
            )
        })?
    };

    let coords = identity.variation_coords.as_slice();
    let final_face = if coords.is_empty() {
        base
    } else {
        instantiate_directwrite_variations(&base, coords)?
    };

    #[cfg(test)]
    EXACT_DIRECTWRITE_FACE_OPENS.with(|count| count.set(count.get() + 1));

    Ok(final_face)
}

fn instantiate_directwrite_variations(
    base: &FontFace,
    coords: &[FontVariationCoord],
) -> Result<FontFace, String> {
    let mut face5_raw: *mut IDWriteFontFace5 = ptr::null_mut();
    // SAFETY: `base` owns a live `IDWriteFontFace`; `QueryInterface` writes a
    // new owned `IDWriteFontFace5` reference into `face5_raw` when returning `S_OK`.
    let hr = unsafe {
        (*base.as_ptr()).QueryInterface(
            &IDWriteFontFace5::uuidof(),
            (&mut face5_raw as *mut *mut IDWriteFontFace5).cast(),
        )
    };
    if hr != S_OK || face5_raw.is_null() {
        return Err(format!(
            "DirectWrite face does not support IDWriteFontFace5 variations: HRESULT {hr:#010x}"
        ));
    }
    // SAFETY: `QueryInterface` succeeded and returned an owned, non-null pointer.
    let face5 = unsafe { ComPtr::from_raw(face5_raw) };

    // SAFETY: `face5` owns a live `IDWriteFontFace5`.
    if unsafe { face5.HasVariations() } != TRUE {
        return Err("DirectWrite font has no variable axes".to_owned());
    }
    // SAFETY: `face5` owns a live `IDWriteFontFace5`.
    let axis_count = unsafe { face5.GetFontAxisValueCount() };
    if axis_count == 0 {
        return Err("DirectWrite font reported zero variation axes".to_owned());
    }

    let mut resource_raw: *mut IDWriteFontResource = ptr::null_mut();
    // SAFETY: `face5` is live; `GetFontResource` returns a new owned ref on `S_OK`.
    let hr = unsafe { face5.GetFontResource(&mut resource_raw) };
    if hr != S_OK || resource_raw.is_null() {
        return Err(format!(
            "DirectWrite failed to get IDWriteFontResource: HRESULT {hr:#010x}"
        ));
    }
    // SAFETY: `GetFontResource` succeeded and returned an owned, non-null pointer.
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
        return Err(format!(
            "DirectWrite GetFontAxisValues failed: HRESULT {hr:#010x}"
        ));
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

    for coord in coords {
        let Some(axis) = variable_axes
            .iter_mut()
            .find(|axis| axis.axisTag.swap_bytes() == coord.tag())
        else {
            return Err(format!(
                "DirectWrite font does not support variation coordinate {coord:?}"
            ));
        };
        axis.value = coord.value();
    }

    let mut var_face5_raw: *mut IDWriteFontFace5 = ptr::null_mut();
    let var_count = u32::try_from(variable_axes.len())
        .map_err(|_| "DirectWrite variation axis count overflow".to_owned())?;
    // SAFETY: `resource` is live, `variable_axes` has `var_count` initialized
    // elements, and `CreateFontFace` writes a new owned `IDWriteFontFace5` on `S_OK`.
    let hr = unsafe {
        resource.CreateFontFace(
            DWRITE_FONT_SIMULATIONS_NONE,
            variable_axes.as_ptr(),
            var_count,
            &mut var_face5_raw,
        )
    };
    if hr != S_OK || var_face5_raw.is_null() {
        return Err(format!(
            "DirectWrite could not instantiate requested variation axes: HRESULT {hr:#010x}"
        ));
    }
    // SAFETY: `CreateFontFace` succeeded and returned an owned, non-null pointer.
    let var_face5 = unsafe { ComPtr::from_raw(var_face5_raw) };
    let var_face: ComPtr<IDWriteFontFace> = var_face5.cast().map_err(|hr| {
        format!(
            "DirectWrite failed to cast IDWriteFontFace5 to IDWriteFontFace: HRESULT {hr:#010x}"
        )
    })?;
    Ok(FontFace::take(var_face))
}

fn find_native_directwrite_face(identity: &ResolvedFontIdentity) -> Option<FontFace> {
    let collection = FontCollection::system();
    for family in collection.families_iter() {
        for index in 0..family.get_font_count() {
            let Ok(font) = family.font(index) else {
                continue;
            };
            if font_matches(&font, identity) {
                return Some(font.create_font_face());
            }
        }
    }
    None
}

/// Stack-allocated `ID2D1SimplifiedGeometrySink` mirroring GNU Emacs
/// `struct geometry_sink` (`src/w32dwrite.c:588-685`).
///
/// DirectWrite's `GetGlyphRunOutline` drives the sink synchronously and never
/// retains the pointer past the call, so no heap allocation or refcount
/// deallocation is needed.
#[repr(C)]
struct VerticalGeometrySink {
    vtbl: *const ID2D1SimplifiedGeometrySinkVtbl,
    empty: bool,
    min_y: f32,
    max_y: f32,
}

static VERTICAL_GEOMETRY_SINK_VTBL: ID2D1SimplifiedGeometrySinkVtbl =
    ID2D1SimplifiedGeometrySinkVtbl {
        parent: IUnknownVtbl {
            QueryInterface: vertical_sink_query_interface,
            AddRef: vertical_sink_add_ref,
            Release: vertical_sink_release,
        },
        SetFillMode: vertical_sink_set_fill_mode,
        SetSegmentFlags: vertical_sink_set_segment_flags,
        BeginFigure: vertical_sink_begin_figure,
        AddLines: vertical_sink_add_lines,
        AddBeziers: vertical_sink_add_beziers,
        EndFigure: vertical_sink_end_figure,
        Close: vertical_sink_close,
    };

impl VerticalGeometrySink {
    fn new() -> Self {
        Self {
            vtbl: &VERTICAL_GEOMETRY_SINK_VTBL,
            empty: true,
            min_y: f32::MAX,
            max_y: f32::MIN,
        }
    }

    fn record_y(&mut self, y: f32) {
        if !y.is_finite() {
            return;
        }
        if self.empty {
            self.empty = false;
            self.min_y = y;
            self.max_y = y;
        } else {
            if y < self.min_y {
                self.min_y = y;
            }
            if y > self.max_y {
                self.max_y = y;
            }
        }
    }
}

unsafe extern "system" fn vertical_sink_query_interface(
    _this: *mut IUnknown,
    _riid: REFIID,
    ppv_object: *mut *mut c_void,
) -> HRESULT {
    if !ppv_object.is_null() {
        // SAFETY: COM caller passed a non-null out-pointer for `ppvObject`.
        unsafe { *ppv_object = ptr::null_mut() };
    }
    E_NOINTERFACE
}

unsafe extern "system" fn vertical_sink_add_ref(_this: *mut IUnknown) -> ULONG {
    1
}

unsafe extern "system" fn vertical_sink_release(_this: *mut IUnknown) -> ULONG {
    1
}

unsafe extern "system" fn vertical_sink_set_fill_mode(
    _this: *mut ID2D1SimplifiedGeometrySink,
    _fill_mode: D2D1_FILL_MODE,
) {
}

unsafe extern "system" fn vertical_sink_set_segment_flags(
    _this: *mut ID2D1SimplifiedGeometrySink,
    _vertex_flags: D2D1_PATH_SEGMENT,
) {
}

unsafe extern "system" fn vertical_sink_begin_figure(
    this: *mut ID2D1SimplifiedGeometrySink,
    start_point: D2D1_POINT_2F,
    _figure_begin: D2D1_FIGURE_BEGIN,
) {
    if this.is_null() {
        return;
    }
    // SAFETY: `this` is the `&mut VerticalGeometrySink` passed to `GetGlyphRunOutline`,
    // which is `#[repr(C)]` with `vtbl` as its first field.
    let sink = unsafe { &mut *this.cast::<VerticalGeometrySink>() };
    sink.record_y(start_point.y);
}

unsafe extern "system" fn vertical_sink_add_lines(
    this: *mut ID2D1SimplifiedGeometrySink,
    points: *const D2D1_POINT_2F,
    points_count: UINT32,
) {
    if this.is_null() || points.is_null() || points_count == 0 {
        return;
    }
    // SAFETY: `this` is the live `VerticalGeometrySink` and DirectWrite guarantees
    // `points` holds `points_count` initialized `D2D1_POINT_2F` elements.
    let sink = unsafe { &mut *this.cast::<VerticalGeometrySink>() };
    let points = unsafe { slice::from_raw_parts(points, points_count as usize) };
    for point in points {
        sink.record_y(point.y);
    }
}

unsafe extern "system" fn vertical_sink_add_beziers(
    this: *mut ID2D1SimplifiedGeometrySink,
    beziers: *const D2D1_BEZIER_SEGMENT,
    beziers_count: UINT32,
) {
    if this.is_null() || beziers.is_null() || beziers_count == 0 {
        return;
    }
    // SAFETY: `this` is the live `VerticalGeometrySink` and DirectWrite guarantees
    // `beziers` holds `beziers_count` initialized `D2D1_BEZIER_SEGMENT` elements.
    let sink = unsafe { &mut *this.cast::<VerticalGeometrySink>() };
    let beziers = unsafe { slice::from_raw_parts(beziers, beziers_count as usize) };
    for bezier in beziers {
        sink.record_y(bezier.point1.y);
        sink.record_y(bezier.point2.y);
        sink.record_y(bezier.point3.y);
    }
}

unsafe extern "system" fn vertical_sink_end_figure(
    _this: *mut ID2D1SimplifiedGeometrySink,
    _figure_end: D2D1_FIGURE_END,
) {
}

unsafe extern "system" fn vertical_sink_close(_this: *mut ID2D1SimplifiedGeometrySink) -> HRESULT {
    S_OK
}

fn normalize_zero(value: f32) -> f32 {
    if value == 0.0 { 0.0 } else { value }
}

fn measure_directwrite_glyphs(
    face: &FontFace,
    du_per_em: f32,
    font_size: f32,
    characters: &[u32],
) -> Result<Vec<Option<neomacs_font_materializer::GlyphTextMetrics>>, String> {
    if characters.is_empty() {
        return Ok(Vec::new());
    }

    let mut valid_positions = Vec::with_capacity(characters.len());
    let mut valid_codepoints = Vec::with_capacity(characters.len());
    for (index, &character) in characters.iter().enumerate() {
        if let Some(ch) = char::from_u32(character) {
            valid_positions.push(index);
            valid_codepoints.push(u32::from(ch));
        }
    }

    let mut result = vec![None; characters.len()];
    if valid_codepoints.is_empty() {
        return Ok(result);
    }

    let glyph_indices = face
        .glyph_indices(&valid_codepoints)
        .map_err(|hr| format!("DirectWrite GetGlyphIndices failed: HRESULT {hr:#010x}"))?;

    let mut present_positions = Vec::with_capacity(glyph_indices.len());
    let mut present_glyphs = Vec::with_capacity(glyph_indices.len());
    for (&pos, &glyph) in valid_positions.iter().zip(glyph_indices.iter()) {
        // GNU `w32_dwrite_encode_char` (`src/w32dwrite.c:898-899`): glyph 0 is missing.
        if glyph != 0 {
            present_positions.push(pos);
            present_glyphs.push(glyph);
        }
    }
    if present_glyphs.is_empty() {
        return Ok(result);
    }

    let gmetrics = face
        .gdi_compatible_glyph_metrics(font_size, 1.0, ptr::null(), true, &present_glyphs, false)
        .map_err(|hr| {
            format!("DirectWrite GetGdiCompatibleGlyphMetrics failed: HRESULT {hr:#010x}")
        })?;

    for ((&pos, &glyph), gm) in present_positions
        .iter()
        .zip(present_glyphs.iter())
        .zip(gmetrics.iter())
    {
        // One-glyph slice: GNU's display iterator calls text_extents with
        // nglyphs = 1, so round(sum) is this glyph's advance.
        let advance_f = (gm.advanceWidth as f32) * font_size / du_per_em;
        let advance_px = normalize_zero(crate::font_backend::w32_dwrite_text_width(
            &[gm.advanceWidth],
            font_size,
            du_per_em as u32,
        ));
        let lbearing_px =
            normalize_zero(((gm.leftSideBearing as f32) * font_size / du_per_em).round());
        let rbearing_px = normalize_zero(
            (advance_f - (gm.rightSideBearing as f32) * font_size / du_per_em).round(),
        );

        let mut sink = VerticalGeometrySink::new();
        // SAFETY: `face` owns a live `IDWriteFontFace`, `&glyph` points to 1 glyph
        // index, and `sink` is a valid `#[repr(C)]` `IDWriteGeometrySink` that
        // remains alive for the synchronous duration of `GetGlyphRunOutline`.
        let hr = unsafe {
            (*face.as_ptr()).GetGlyphRunOutline(
                font_size,
                &glyph,
                ptr::null(),
                ptr::null(),
                1,
                FALSE,
                FALSE,
                (&mut sink as *mut VerticalGeometrySink).cast::<IDWriteGeometrySink>(),
            )
        };
        if hr != S_OK {
            return Err(format!(
                "DirectWrite GetGlyphRunOutline failed: HRESULT {hr:#010x}"
            ));
        }

        let (ascent_px, descent_px) = if sink.empty {
            (0.0, 0.0)
        } else {
            // GNU `src/w32dwrite.c:876-877`: DirectWrite +Y points down, so
            // `-min_y` is ascent and `max_y` is signed descent.
            (
                normalize_zero((-sink.min_y).round()),
                normalize_zero(sink.max_y.round()),
            )
        };

        result[pos] = Some(neomacs_font_materializer::GlyphTextMetrics {
            code: u32::from(glyph),
            extents: neomacs_font_materializer::GlyphTextExtents {
                advance_px,
                lbearing_px,
                rbearing_px,
                ascent_px,
                descent_px,
            },
        });
    }

    Ok(result)
}
