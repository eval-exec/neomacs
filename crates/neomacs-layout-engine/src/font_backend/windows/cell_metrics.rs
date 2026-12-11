//! Windows face cell metrics from GDI TEXTMETRIC.
//!
//! GNU `w32font_open_internal` (`src/w32font.c` at emacs-31.1 `a360712c9d`)
//! selects the face into the frame DC and copies `otmTextMetrics`, falling
//! back to `GetTextMetricsW`. The live assignment is
//! `height = tmAscent + tmDescent`, not `tmHeight + tmExternalLeading`.
//! `uniscribe_open` does not replace those fields.

use super::super::{
    GdiPitch, GdiTextMetric, PlatformFontMatch, gdi_italic_from_slant, gdi_pitch_from_spacing,
    gdi_weight_from_gnu_numeric,
};
use dwrote::{Font, FontFace};
use neovm_core::face::FontWeight;
use std::mem::{offset_of, size_of};
use std::path::Path;
use std::ptr;
use std::sync::OnceLock;
#[cfg(test)]
use std::sync::atomic::{AtomicU32, Ordering};
use winapi::Interface;
use winapi::shared::minwindef::{BOOL, BYTE, FALSE};
use winapi::shared::windef::{HDC, HGDIOBJ};
use winapi::shared::winerror::S_OK;
use winapi::um::dwrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory, IDWriteFontFace,
    IDWriteGdiInterop,
};
use winapi::um::unknwnbase::IUnknown;
use winapi::um::wingdi::{
    CLIP_DEFAULT_PRECIS, CreateFontIndirectW, DEFAULT_CHARSET, DEFAULT_PITCH, DEFAULT_QUALITY,
    DeleteObject, FF_DONTCARE, FIXED_PITCH, GetOutlineTextMetricsW, GetTextFaceW, GetTextMetricsW,
    LF_FACESIZE, LOGFONTW, OUT_DEFAULT_PRECIS, OUT_TT_PRECIS, OUTLINETEXTMETRICW, SelectObject,
    TEXTMETRICW, VARIABLE_PITCH,
};
use winapi::um::winuser::{GetDC, ReleaseDC};
use wio::com::ComPtr;

/// Screen DC held until drop. `GetDC(null)` is the primary-monitor DC.
struct ScreenDc(HDC);

impl ScreenDc {
    fn primary() -> Option<Self> {
        // SAFETY: a null window asks for the screen DC. The handle is released
        // in Drop and is not used after that.
        let dc = unsafe { GetDC(ptr::null_mut()) };
        if dc.is_null() { None } else { Some(Self(dc)) }
    }

    fn get(&self) -> HDC {
        self.0
    }
}

impl Drop for ScreenDc {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is the screen DC from `GetDC(null)` and has not
            // been released yet.
            unsafe { ReleaseDC(ptr::null_mut(), self.0) };
        }
    }
}

struct CreatedFont(winapi::shared::windef::HFONT);

impl CreatedFont {
    fn from_logfont(logfont: &LOGFONTW) -> Option<Self> {
        // SAFETY: `logfont` is a fully initialized LOGFONTW that outlives the call.
        let font = unsafe { CreateFontIndirectW(logfont) };
        if font.is_null() {
            None
        } else {
            Some(Self(font))
        }
    }
}

impl Drop for CreatedFont {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an HFONT from CreateFontIndirectW, not selected
            // into a DC at the moment of drop (SelectedFont restores first).
            unsafe { DeleteObject(self.0 as HGDIOBJ) };
        }
    }
}

/// Restores the DC's previous font object before the created font is deleted.
struct SelectedFont {
    dc: HDC,
    previous: winapi::shared::windef::HGDIOBJ,
}

impl SelectedFont {
    fn select(dc: HDC, font: &CreatedFont) -> Option<Self> {
        // SAFETY: `dc` is a live screen DC and `font.0` is a live HFONT.
        // The returned object is the previously selected font and is restored
        // in Drop before either handle is released.
        let previous = unsafe { SelectObject(dc, font.0 as HGDIOBJ) };
        if previous.is_null() {
            None
        } else {
            Some(Self { dc, previous })
        }
    }
}

impl Drop for SelectedFont {
    fn drop(&mut self) {
        if !self.previous.is_null() {
            // SAFETY: `previous` is the object SelectObject returned for this DC.
            unsafe { SelectObject(self.dc, self.previous) };
        }
    }
}

/// GDI `lfFaceName` for `font`, from `IDWriteGdiInterop::ConvertFontToLOGFONT`.
///
/// GNU `w32_enumfont_pattern_entity` stores this string as
/// `FONT_FAMILY_INDEX` (`src/w32font.c`). It is the LOGFONT face, not
/// DirectWrite's locale family name.
pub(super) fn gdi_family_name(font: &Font) -> Option<String> {
    logfont_from_directwrite_font(font).and_then(|logfont| face_name_from_logfont(&logfont))
}

/// Open `matched` the way `w32font_open_internal` does and return the raw
/// TEXTMETRIC fields.
///
/// Identity is the font file and face index of the selected `IDWriteFont`,
/// not an ASCII compare of `GetTextFaceW` with the DirectWrite locale name.
/// `None` when that face cannot be selected or GDI substitutes a different
/// file.
pub(crate) fn read_gdi_text_metric(
    matched: &PlatformFontMatch,
    pixel_size: f32,
) -> Option<GdiTextMetric> {
    let pixel_size = if pixel_size.is_finite() && pixel_size > 0.0 {
        pixel_size.round().max(1.0) as i32
    } else {
        1
    };
    let font = super::find_font(matched.family(), &matched.identity)?;
    let original = font.create_font_face();
    let (mut logfont, from_directwrite) = match logfont_from_directwrite_font(&font) {
        Some(logfont) => (logfont, true),
        None => (logfont_for_match(matched, pixel_size)?, false),
    };
    // GNU sizes the LOGFONT from the entity. Conversion fills the face name
    // and style; the em is the requested pixel size.
    logfont.lfHeight = -pixel_size;
    let dc = ScreenDc::primary()?;
    let created = CreatedFont::from_logfont(&logfont)?;
    let _selected = SelectedFont::select(dc.get(), &created)?;
    let requested = face_name_from_logfont(&logfont);
    let realized = text_face(dc.get());
    // GNU `w32font_open_internal` copies `otmTextMetrics` of the LOGFONT it
    // selected (`src/w32font.c:1086-1129`) and sets `max_width` from
    // `tmMaxCharWidth`. A DirectWrite file compare can miss that same face
    // (CreateFontFaceFromHdc, or two spellings of one user-font path). The
    // design-unit fallback then publishes the ASCII max advance, which is
    // `tmAveCharWidth` for these monospace faces, so font-info index 7
    // collapses onto the average. GetTextFaceW matching `lfFaceName` is the
    // selection GNU already trusted.
    let face_selected = match (requested.as_deref(), realized.as_deref()) {
        (Some(requested), Some(realized)) => requested.eq_ignore_ascii_case(realized),
        _ => false,
    };
    let selected = font_face_from_dc(dc.get());
    let proven = matches!(&selected, Some(face) if same_font_face(&original, face));
    if proven || face_selected {
        if !proven {
            tracing::debug!(
                target: "font_boundary",
                family = %matched.metadata.family,
                realized = realized.as_deref().unwrap_or(""),
                "GDI file proof missed this face; using TEXTMETRIC because GetTextFaceW matches lfFaceName"
            );
        }
        return text_metric(dc.get());
    }
    match selected {
        Some(_) => {
            tracing::warn!(
                target: "font_boundary",
                family = %matched.metadata.family,
                realized = realized.unwrap_or_default(),
                "GDI selected a different font file; refusing its TEXTMETRIC"
            );
            None
        }
        None if from_directwrite => {
            tracing::warn!(
                target: "font_boundary",
                family = %matched.metadata.family,
                "CreateFontFaceFromHdc failed; refusing the DirectWrite LOGFONT's TEXTMETRIC"
            );
            None
        }
        None => {
            tracing::warn!(
                target: "font_boundary",
                family = %matched.metadata.family,
                realized = realized.unwrap_or_default(),
                "GDI face could not be matched to the selected DirectWrite font"
            );
            None
        }
    }
}

/// Cell for every Windows face: GDI TEXTMETRIC at `pixel_size`.
pub(crate) fn gdi_cell_metrics(
    matched: &PlatformFontMatch,
    pixel_size: f32,
) -> Option<crate::font::probe::FontPxMetrics> {
    let opened = if pixel_size.is_finite() && pixel_size > 0.0 {
        pixel_size.round().max(1.0) as u32
    } else {
        1
    };
    Some(read_gdi_text_metric(matched, pixel_size)?.cell(opened))
}

/// Primary-monitor logical pixels per inch. Tests use this to require the
/// Courier New cell of 16 only when the DC is the 96 DPI GNU measured.
#[cfg(test)]
pub(crate) fn screen_log_pixels_y() -> i32 {
    let Some(dc) = ScreenDc::primary() else {
        return 0;
    };
    // SAFETY: `dc` is a live screen DC. LOGPIXELSY returns vertical DPI.
    unsafe { winapi::um::wingdi::GetDeviceCaps(dc.get(), winapi::um::wingdi::LOGPIXELSY) }
}

fn logfont_for_match(matched: &PlatformFontMatch, pixel_size: i32) -> Option<LOGFONTW> {
    let family = matched.metadata.family.trim();
    if family.is_empty() {
        return None;
    }
    // SAFETY: LOGFONTW is a plain C struct. Every field is written below
    // before the value is passed to GDI, and zero fills the face-name tail.
    let mut logfont: LOGFONTW = unsafe { std::mem::zeroed() };
    // Negative height is the character em, matching `logfont.lfHeight = -size`.
    logfont.lfHeight = -pixel_size;
    let css_weight = matched.metadata.weight.unwrap_or(400);
    logfont.lfWeight =
        gdi_weight_from_gnu_numeric(FontWeight::from_css_weight(css_weight).gnu_numeric());
    logfont.lfItalic = u8::from(gdi_italic_from_slant(matched.metadata.slant));
    logfont.lfCharSet = DEFAULT_CHARSET as BYTE;
    let raster = matched.metadata.size.is_fixed()
        || matched
            .metadata
            .foundry
            .as_deref()
            .is_some_and(|foundry| foundry.eq_ignore_ascii_case("raster"));
    logfont.lfOutPrecision = if raster {
        OUT_DEFAULT_PRECIS as BYTE
    } else {
        OUT_TT_PRECIS as BYTE
    };
    logfont.lfClipPrecision = CLIP_DEFAULT_PRECIS as BYTE;
    logfont.lfQuality = DEFAULT_QUALITY as BYTE;
    let pitch = match gdi_pitch_from_spacing(matched.metadata.spacing) {
        GdiPitch::Default => DEFAULT_PITCH,
        GdiPitch::Variable => VARIABLE_PITCH,
        GdiPitch::Fixed => FIXED_PITCH,
    };
    logfont.lfPitchAndFamily = (FF_DONTCARE | pitch) as BYTE;
    write_face_name(&mut logfont, family)?;
    Some(logfont)
}

fn write_face_name(logfont: &mut LOGFONTW, family: &str) -> Option<()> {
    let wide: Vec<u16> = family.encode_utf16().collect();
    if wide.is_empty() || wide.len() >= LF_FACESIZE {
        return None;
    }
    for (index, unit) in wide.iter().enumerate() {
        logfont.lfFaceName[index] = *unit;
    }
    Some(())
}

fn text_face(dc: HDC) -> Option<String> {
    let mut name = [0u16; LF_FACESIZE];
    // SAFETY: `name` is LF_FACESIZE wchars and lives for the call. The
    // returned count is the number of characters copied into that buffer.
    let copied = unsafe { GetTextFaceW(dc, LF_FACESIZE as i32, name.as_mut_ptr()) };
    if copied <= 0 {
        return None;
    }
    let copied = (copied as usize).min(LF_FACESIZE);
    let end = name[..copied]
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(copied);
    let face = String::from_utf16(&name[..end]).ok()?;
    let face = face.trim();
    if face.is_empty() {
        None
    } else {
        Some(face.to_owned())
    }
}

/// Successful `DWriteCreateFactory` calls made by [`gdi_interop`].
///
/// Enumeration asks for a LOGFONT once per font. The shared factory is one
/// process-wide object, so this stays at 1 after the first success.
#[cfg(test)]
pub(super) static GDI_INTEROP_FACTORY_CREATES: AtomicU32 = AtomicU32::new(0);

fn gdi_interop() -> Option<ComPtr<IDWriteGdiInterop>> {
    static INTEROP: OnceLock<usize> = OnceLock::new();
    let cached = *INTEROP.get_or_init(create_shared_gdi_interop);
    let interop = cached as *mut IDWriteGdiInterop;
    if interop.is_null() {
        return None;
    }
    // SAFETY: `interop` is the process-wide `IDWriteGdiInterop` from
    // `DWRITE_FACTORY_TYPE_SHARED`. That object is free-threaded. AddRef
    // gives this `ComPtr` its own reference; the cache keeps one.
    unsafe {
        (*(interop as *mut IUnknown)).AddRef();
        Some(ComPtr::from_raw(interop))
    }
}

fn create_shared_gdi_interop() -> usize {
    // SAFETY: DWriteCreateFactory(SHARED) returns one owned reference to the
    // process-wide factory. GetGdiInterop returns one owned interop reference.
    // The factory `ComPtr` releases its reference; the interop keeps the
    // factory alive. The raw interop pointer is stored for the process and
    // is never released.
    unsafe {
        let mut factory: *mut IDWriteFactory = ptr::null_mut();
        let hr = DWriteCreateFactory(
            DWRITE_FACTORY_TYPE_SHARED,
            &IDWriteFactory::uuidof(),
            &mut factory as *mut *mut IDWriteFactory as *mut *mut IUnknown,
        );
        if hr != S_OK || factory.is_null() {
            return 0;
        }
        #[cfg(test)]
        GDI_INTEROP_FACTORY_CREATES.fetch_add(1, Ordering::SeqCst);
        let factory = ComPtr::from_raw(factory);
        let mut interop = ptr::null_mut();
        let hr = factory.GetGdiInterop(&mut interop);
        if hr != S_OK || interop.is_null() {
            return 0;
        }
        interop as usize
    }
}

fn logfont_from_directwrite_font(font: &Font) -> Option<LOGFONTW> {
    let interop = gdi_interop()?;
    // SAFETY: LOGFONTW is a plain C struct. Zeroing it is the required initial
    // state before ConvertFontToLOGFONT writes every field it returns.
    let mut logfont: LOGFONTW = unsafe { std::mem::zeroed() };
    let mut is_system: BOOL = FALSE;
    // SAFETY: `font.as_ptr()` is a live IDWriteFont. The call writes `logfont`
    // and `is_system` and does not take ownership of the font.
    let hr = unsafe { interop.ConvertFontToLOGFONT(font.as_ptr(), &mut logfont, &mut is_system) };
    if hr == S_OK { Some(logfont) } else { None }
}

fn face_name_from_logfont(logfont: &LOGFONTW) -> Option<String> {
    let end = logfont
        .lfFaceName
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(LF_FACESIZE);
    if end == 0 {
        return None;
    }
    let name = String::from_utf16(&logfont.lfFaceName[..end]).ok()?;
    let name = name.trim();
    // GNU `add_font_name_to_list` skips vertical `@Face` aliases.
    if name.is_empty() || name.starts_with('@') {
        None
    } else {
        Some(name.to_owned())
    }
}

fn font_face_from_dc(dc: HDC) -> Option<FontFace> {
    let interop = gdi_interop()?;
    let mut face: *mut IDWriteFontFace = ptr::null_mut();
    // SAFETY: `dc` has the created font selected. On success DirectWrite
    // writes an owned `IDWriteFontFace` pointer into `face`.
    let hr = unsafe { interop.CreateFontFaceFromHdc(dc, &mut face) };
    if hr != S_OK || face.is_null() {
        return None;
    }
    // SAFETY: `face` is the owned pointer just returned. `FontFace::take`
    // releases it. A null pointer was rejected above.
    Some(FontFace::take(unsafe { ComPtr::from_raw(face) }))
}

fn same_font_face(original: &FontFace, selected: &FontFace) -> bool {
    if original.get_index() != selected.get_index() {
        return false;
    }
    let Ok(original_files) = original.files() else {
        return false;
    };
    let Ok(selected_files) = selected.files() else {
        return false;
    };
    if original_files.len() != selected_files.len() || original_files.is_empty() {
        return false;
    }
    original_files
        .iter()
        .zip(selected_files.iter())
        .all(
            |(left, right)| match (left.font_file_path(), right.font_file_path()) {
                (Ok(left), Ok(right)) => same_font_path(&left, &right),
                // A memory-backed face has no path on either side. A substitute
                // that gained a path must not compare equal.
                (Err(_), Err(_)) => true,
                (Ok(_), Err(_)) | (Err(_), Ok(_)) => false,
            },
        )
}

fn same_font_path(left: &Path, right: &Path) -> bool {
    fn normalize(path: &Path) -> String {
        let mut text = path.to_string_lossy().replace('/', "\\");
        if let Some(stripped) = text.strip_prefix(r"\\?\") {
            text = stripped.to_owned();
        }
        text.to_ascii_lowercase()
    }
    if left == right || normalize(left) == normalize(right) {
        return true;
    }
    // CreateFontFaceFromHdc and IDWriteFontFile::GetFiles can disagree on
    // the `\\?\` prefix, the 8.3 short name, and letter case. Canonicalizing
    // both files catches those forms when the files exist.
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => normalize(&left) == normalize(&right),
        _ => false,
    }
}

fn text_metric(dc: HDC) -> Option<GdiTextMetric> {
    if let Some(metric) = outline_text_metric(dc) {
        return Some(metric);
    }
    // SAFETY: `metric` is a zeroed TEXTMETRICW and lives for the call.
    // GetTextMetricsW writes the full struct when it returns nonzero.
    let mut metric: TEXTMETRICW = unsafe { std::mem::zeroed() };
    // SAFETY: `dc` is the screen DC with the face selected, and `metric`
    // points at a writable TEXTMETRICW that outlives the call.
    let ok = unsafe { GetTextMetricsW(dc, &mut metric) };
    if ok == 0 {
        None
    } else {
        Some(from_text_metric(&metric))
    }
}

fn outline_text_metric(dc: HDC) -> Option<GdiTextMetric> {
    // SAFETY: a null buffer with length 0 is the documented size query.
    let needed = unsafe { GetOutlineTextMetricsW(dc, 0, ptr::null_mut()) };
    if needed == 0 {
        return None;
    }
    let tm_at = offset_of!(OUTLINETEXTMETRICW, otmTextMetrics);
    let tm_end = tm_at.checked_add(size_of::<TEXTMETRICW>())?;
    if (needed as usize) < tm_end {
        return None;
    }
    // `u64` storage is aligned for OUTLINETEXTMETRICW. A byte vector is not,
    // and GetOutlineTextMetricsW writes the C struct in place.
    let words = (needed as usize).div_ceil(size_of::<u64>());
    let mut storage = vec![0u64; words];
    // SAFETY: `storage` covers `needed` bytes and is aligned for the struct.
    // It lives for the call. Only TEXTMETRICW is read afterwards.
    let written = unsafe {
        GetOutlineTextMetricsW(
            dc,
            needed,
            storage.as_mut_ptr().cast::<OUTLINETEXTMETRICW>(),
        )
    };
    if written == 0 || (written as usize) < tm_end {
        return None;
    }
    // SAFETY: `tm_at..tm_end` lies inside the `needed` bytes of `storage`.
    // TEXTMETRICW is a plain C struct. The copy does not retain the pointer.
    let metric = unsafe {
        storage
            .as_ptr()
            .cast::<u8>()
            .add(tm_at)
            .cast::<TEXTMETRICW>()
            .read_unaligned()
    };
    Some(from_text_metric(&metric))
}

fn from_text_metric(metric: &TEXTMETRICW) -> GdiTextMetric {
    GdiTextMetric {
        ascent: metric.tmAscent,
        descent: metric.tmDescent,
        external_leading: metric.tmExternalLeading,
        ave_char_width: metric.tmAveCharWidth,
        max_char_width: metric.tmMaxCharWidth,
    }
}
