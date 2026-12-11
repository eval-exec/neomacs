//! Windows face cell metrics from GDI TEXTMETRIC.
//!
//! GNU `w32font_open_internal` (`src/w32font.c` at emacs-31.1 `a360712c9d`)
//! selects the face into the frame DC and copies `otmTextMetrics`, falling
//! back to `GetTextMetricsW`. The live assignment is
//! `height = tmAscent + tmDescent`, not `tmHeight + tmExternalLeading`.
//! `uniscribe_open` does not replace those fields.

use super::super::{GdiTextMetric, PlatformFontMatch, gdi_weight_from_gnu_numeric};
use neovm_core::face::FontWeight;
use std::mem::{offset_of, size_of};
use std::ptr;
use winapi::shared::minwindef::BYTE;
use winapi::shared::windef::{HDC, HGDIOBJ};
use winapi::um::wingdi::{
    CLIP_DEFAULT_PRECIS, CreateFontIndirectW, DEFAULT_CHARSET, DEFAULT_PITCH, DEFAULT_QUALITY,
    DeleteObject, FF_DONTCARE, FIXED_PITCH, GetOutlineTextMetricsW, GetTextFaceW, GetTextMetricsW,
    LF_FACESIZE, LOGFONTW, OUT_DEFAULT_PRECIS, OUT_TT_PRECIS, OUTLINETEXTMETRICW, SelectObject,
    TEXTMETRICW, VARIABLE_PITCH,
};
use winapi::um::winuser::{GetDC, ReleaseDC};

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

/// Open `matched` the way `w32font_open_internal` does and return the raw
/// TEXTMETRIC fields. `None` when GDI cannot select that face name.
pub(crate) fn read_gdi_text_metric(
    matched: &PlatformFontMatch,
    pixel_size: f32,
) -> Option<GdiTextMetric> {
    let pixel_size = if pixel_size.is_finite() && pixel_size > 0.0 {
        pixel_size.round().max(1.0) as i32
    } else {
        1
    };
    let logfont = logfont_for_match(matched, pixel_size)?;
    let dc = ScreenDc::primary()?;
    let font = CreatedFont::from_logfont(&logfont)?;
    let _selected = SelectedFont::select(dc.get(), &font)?;
    let realized = text_face(dc.get())?;
    if !realized.eq_ignore_ascii_case(matched.metadata.family.trim()) {
        tracing::warn!(
            target: "font_boundary",
            requested = %matched.metadata.family,
            realized = %realized,
            "GDI selected a different face; refusing its TEXTMETRIC"
        );
        return None;
    }
    text_metric(dc.get())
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
    logfont.lfItalic = if matched.metadata.slant.is_italic() {
        1
    } else {
        0
    };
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
    let pitch = if matched.metadata.spacing.unwrap_or(0) < 100 {
        VARIABLE_PITCH
    } else {
        FIXED_PITCH
    };
    logfont.lfPitchAndFamily = (FF_DONTCARE | pitch | DEFAULT_PITCH) as BYTE;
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

fn text_metric(dc: HDC) -> Option<GdiTextMetric> {
    if let Some(metric) = outline_text_metric(dc) {
        return Some(metric);
    }
    // SAFETY: `metric` is a zeroed TEXTMETRICW and lives for the call.
    let mut metric: TEXTMETRICW = unsafe { std::mem::zeroed() };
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
