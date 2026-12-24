use freetype::Library;
use freetype::face::LoadFlag;
use neomacs_display_protocol::font::FontVariationCoord;
use neomacs_font_materializer::fontconfig::{FontRenderOptions, FontconfigContext};

use super::super::{DeviceAsciiAdvances, FontPxMetrics};
use super::request::{
    DeviceFontPixelSize, DeviceFontProbeError, DeviceFontWeight, DeviceGlyphAdvance,
    ExactDeviceFontRequest, FreeTypeFaceSelector, LinuxDeviceProbeError,
};
use sized_ascii::{PRINTABLE, SizedAsciiRecord, SizedFaceKey, WeightReplay, sized_ascii_record};

mod sized_ascii;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeviceGlyphProbe {
    Present(DeviceGlyphAdvance),
    MissingGlyph,
}

/// Probe `file`[`face_index`] like GNU `font_open_entity`: try
/// `pixel_size`, bumping upward (at most 15 times) until average
/// width and height are positive.
pub fn probe_font_px_metrics(
    file: &str,
    face_index: u32,
    pixel_size: u32,
    wght: Option<f32>,
) -> Option<FontPxMetrics> {
    let context = FontconfigContext::system()?;
    probe_font_px_metrics_with_policy(file, face_index, pixel_size, wght, |size| {
        context.options_for_file_with_weight(
            std::path::Path::new(file),
            face_index,
            size as f32,
            wght,
        )
    })
}

#[cfg(test)]
static FONT_PX_METRIC_PROBES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
static FONT_PX_METRIC_PROBE_LOAD_FLAGS: std::sync::Mutex<Vec<LoadFlag>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(test)]
pub(crate) fn font_px_metric_probes() -> usize {
    FONT_PX_METRIC_PROBES.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn font_px_metric_probe_load_flags() -> Vec<LoadFlag> {
    FONT_PX_METRIC_PROBE_LOAD_FLAGS
        .lock()
        .expect("probe load flags mutex")
        .clone()
}

#[cfg(test)]
pub(crate) fn reset_font_px_metric_probes() {
    FONT_PX_METRIC_PROBES.store(0, std::sync::atomic::Ordering::Relaxed);
    FONT_PX_METRIC_PROBE_LOAD_FLAGS
        .lock()
        .expect("probe load flags mutex")
        .clear();
}

/// Why one size of [`probe_font_px_metrics_with_policy`] has no record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PxProbeFailure {
    /// The face does not open: no size can be measured.
    Unopenable,
    /// FreeType refuses this pixel size; a larger one may still work.
    Unsizable,
}

/// The font backend supplies policy from the authority that selected it.
pub(crate) fn probe_font_px_metrics_with_policy(
    file: &str,
    face_index: u32,
    pixel_size: u32,
    wght: Option<f32>,
    mut policy: impl FnMut(u32) -> Option<FontRenderOptions>,
) -> Option<FontPxMetrics> {
    #[cfg(test)]
    FONT_PX_METRIC_PROBES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // Variable fonts: GNU probes the MATCHED named instance (the
    // cairo scaled font carries the fontconfig pattern's wght), not
    // the default instance — thin/bold advances differ from regular
    // at real sizes.
    let weight = wght.map_or(WeightReplay::Default, |wght| {
        WeightReplay::BestEffort(wght.to_bits())
    });
    // Opened only when a size's record is not shared yet.
    let mut opened: Option<(Library, freetype::Face)> = None;
    let start = pixel_size.max(1);
    for psize in start..=start + 15 {
        let load_flags = policy(psize)?.metrics_load_flags();
        let key = SizedFaceKey::new(file, face_index, weight, psize, load_flags);
        let record = sized_ascii_record(key, || {
            if opened.is_none() {
                let library = Library::init().map_err(|_| PxProbeFailure::Unopenable)?;
                let mut face = library
                    .new_face(file, face_index as isize)
                    .map_err(|_| PxProbeFailure::Unopenable)?;
                if let Some(wght) = wght {
                    apply_wght_axis(&library, &mut face, wght);
                }
                opened = Some((library, face));
            }
            let (_, face) = opened.as_ref().ok_or(PxProbeFailure::Unopenable)?;
            face.set_pixel_sizes(psize, psize)
                .map_err(|_| PxProbeFailure::Unsizable)?;
            Ok(SizedAsciiRecord::measure(face, load_flags))
        });
        let record = match record {
            Ok(record) => record,
            Err(PxProbeFailure::Unopenable) => return None,
            // GNU font_open_entity bumps the size of an unmanageable font.
            Err(PxProbeFailure::Unsizable) => continue,
        };
        if let Some(metrics) = px_metrics(&record, psize)
            && metrics.average_width > 0
            && metrics.height > 0
        {
            #[cfg(test)]
            FONT_PX_METRIC_PROBE_LOAD_FLAGS
                .lock()
                .expect("probe load flags mutex")
                .push(load_flags);
            return Some(metrics);
        }
    }
    None
}

/// Open one exact Fontconfig/FreeType face at its device-pixel size
/// and capture the per-glyph advances GNU's Cairo backend gives xdisp
/// for ASCII printables.
pub fn probe_device_ascii_advances(
    file: &str,
    face_selector: u32,
    device_pixel_size: u32,
    wght: Option<f32>,
) -> Option<DeviceAsciiAdvances> {
    let request = ExactDeviceFontRequest::from_raw(
        file,
        FreeTypeFaceSelector(face_selector),
        DeviceFontPixelSize::new(device_pixel_size.max(1)).ok()?,
        match wght {
            Some(weight) => DeviceFontWeight::LegacyBestEffort(weight),
            None => DeviceFontWeight::Default,
        },
    );
    probe_device_ascii_advances_for_request(&request).ok()
}

pub(crate) fn probe_device_ascii_advances_for_request(
    request: &ExactDeviceFontRequest<'_>,
) -> Result<DeviceAsciiAdvances, DeviceFontProbeError> {
    let flags = device_load_flags(request)?;
    let key = SizedFaceKey::new(
        request.file,
        request.selector.0,
        request.weight.into(),
        request.size.get(),
        flags,
    );
    let record = sized_ascii_record(key, || {
        let library = Library::init()?;
        let face = open_unscaled_device_face(&library, request)?;
        face.set_pixel_sizes(request.size.get(), request.size.get())?;
        Ok::<_, DeviceFontProbeError>(SizedAsciiRecord::measure(&face, flags))
    })?;
    // GNU ftcrfont_glyph_extents uses lround of the hinted advance;
    // ftcrfont_open deliberately probes glyph 0 for missing ASCII.
    let mut widths = [0; 128];
    for byte in PRINTABLE {
        if let Some(advance) =
            device_advance_px(record.printable(byte)).or_else(|| device_advance_px(record.notdef()))
        {
            widths[usize::from(byte)] = advance;
        }
    }
    Ok(DeviceAsciiAdvances {
        device_pixel_size: request.size.get(),
        widths,
    })
}

/// A hinted 26.6 advance as `hinted_device_advance` rounds it: `None` for a
/// failed load or an advance that is negative or does not fit.
fn device_advance_px(advance: Option<freetype::ffi::FT_Pos>) -> Option<i32> {
    let rounded = advance?.checked_add(32)? >> 6;
    i32::try_from(rounded).ok().filter(|advance| *advance >= 0)
}

/// Measure an ordinary selected character using GNU's native device grid.
/// A missing Unicode character is distinct from the ASCII glyph-0 fallback.
#[cfg(test)]
pub(crate) fn probe_device_glyph_advance(
    request: &ExactDeviceFontRequest<'_>,
    ch: char,
) -> Result<DeviceGlyphProbe, DeviceFontProbeError> {
    with_device_sized_face(request, |face, flags| {
        measure_device_glyph(face, request.size, flags, ch)
    })
}

pub(crate) const DEVICE_FACE_CACHE_CAP: usize = 32;
pub(crate) const DEVICE_SIZE_CACHE_CAP: usize = 32;

// FreeType 2 `<freetype/ftsizes.h>` functions compiled into core
// `ftbase` (`ftobjs.c`), not exposed directly by `freetype-sys`.
unsafe extern "C" {
    fn FT_New_Size(
        face: freetype::freetype_sys::FT_Face,
        size: *mut freetype::freetype_sys::FT_Size,
    ) -> freetype::freetype_sys::FT_Error;
    fn FT_Done_Size(size: freetype::freetype_sys::FT_Size) -> freetype::freetype_sys::FT_Error;
    fn FT_Activate_Size(size: freetype::freetype_sys::FT_Size) -> freetype::freetype_sys::FT_Error;
}

/// Owned FreeType `FT_Size` attached to a parent `CachedDeviceFace`.
///
/// Safety invariant: every `OwnedFtSize` must be dropped while its
/// parent `freetype::Face` is still alive. `CachedDeviceFace` enforces
/// this by declaring `sizes` before `face` (Rust drops fields in
/// declaration order).
struct OwnedFtSize(freetype::freetype_sys::FT_Size);

impl OwnedFtSize {
    fn new(face: &mut freetype::Face) -> Result<Self, DeviceFontProbeError> {
        let mut raw: freetype::freetype_sys::FT_Size = std::ptr::null_mut();
        // SAFETY: `face.raw_mut()` points to a live, uniquely borrowed
        // `FT_FaceRec`; `raw` is a valid out-pointer that `FT_New_Size`
        // initializes on return 0.
        let status = unsafe { FT_New_Size(std::ptr::from_mut(face.raw_mut()), &mut raw) };
        if status != 0 {
            return Err(freetype::Error::from(status).into());
        }
        debug_assert!(!raw.is_null());
        Ok(Self(raw))
    }

    fn activate(&self) -> Result<(), DeviceFontProbeError> {
        // SAFETY: `self.0` belongs to the enclosing live `FT_Face`.
        let status = unsafe { FT_Activate_Size(self.0) };
        if status != 0 {
            return Err(freetype::Error::from(status).into());
        }
        Ok(())
    }
}

impl Drop for OwnedFtSize {
    fn drop(&mut self) {
        // SAFETY: `CachedDeviceFace` drops `sizes` before `face`, so
        // the parent `FT_Face` is still alive. FreeType's `FT_Done_Size`
        // unlinks `self.0` from `face->sizes_list` and resets
        // `face->size` to a remaining size if active.
        unsafe {
            let _ = FT_Done_Size(self.0);
        }
    }
}

struct CachedDeviceFace {
    file: String,
    selector: FreeTypeFaceSelector,
    weight: DeviceFontWeight,
    // Drop order: every `OwnedFtSize` must call `FT_Done_Size` before
    // `face` calls `FT_Done_Face`.
    sizes: std::collections::VecDeque<(DeviceFontPixelSize, OwnedFtSize)>,
    face: freetype::Face,
}

impl CachedDeviceFace {
    fn matches(&self, request: &ExactDeviceFontRequest<'_>) -> bool {
        self.file == request.file
            && self.selector == request.selector
            && self.weight == request.weight
    }

    /// Activate the `FT_Size` for `size`, creating and sizing it once
    /// on a miss. Returns `Ok(true)` iff a new `FT_Size` was created.
    fn activate_size(&mut self, size: DeviceFontPixelSize) -> Result<bool, DeviceFontProbeError> {
        if let Some(index) = self.sizes.iter().position(|(cached, _)| *cached == size) {
            let entry = self
                .sizes
                .remove(index)
                .expect("matched FT_Size is present");
            self.sizes.push_front(entry);
            self.sizes[0].1.activate()?;
            return Ok(false);
        }
        let ft_size = OwnedFtSize::new(&mut self.face)?;
        ft_size.activate()?;
        self.face.set_pixel_sizes(size.get(), size.get())?;
        if self.sizes.len() == DEVICE_SIZE_CACHE_CAP {
            self.sizes.pop_back();
        }
        self.sizes.push_front((size, ft_size));
        Ok(true)
    }
}

/// Unscaled faces owned by one layout font service, each sharing one
/// `FT_Face` across cached per-pixel-size `FT_Size` objects.
#[derive(Default)]
pub(crate) struct DeviceFaceCache {
    // Keep faces before their library so they are dropped first.
    faces: std::collections::VecDeque<CachedDeviceFace>,
    library: Option<Library>,
    #[cfg(test)]
    pub(crate) size_creates: usize,
}

impl DeviceFaceCache {
    pub(crate) fn clear(&mut self) {
        self.faces.clear();
    }

    pub(crate) fn len(&self) -> usize {
        self.faces.len()
    }

    #[cfg(test)]
    pub(crate) fn total_cached_sizes(&self) -> usize {
        self.faces.iter().map(|face| face.sizes.len()).sum()
    }

    pub(crate) fn glyph_advance(
        &mut self,
        request: &ExactDeviceFontRequest<'_>,
        ch: char,
    ) -> Result<DeviceGlyphProbe, DeviceFontProbeError> {
        let flags = device_load_flags(request)?;
        let face = self.sized_face(request)?;
        measure_device_glyph(face, request.size, flags, ch)
    }

    /// Unshaped glyph codes and ink extents from one exact sized face.
    /// Missing coverage is distinct from a present zero-advance glyph.
    pub(crate) fn glyph_text_metrics(
        &mut self,
        request: &ExactDeviceFontRequest<'_>,
        characters: &[u32],
        scale: neomacs_display_protocol::geometry::DeviceScale,
    ) -> Result<Vec<Option<neomacs_font_materializer::GlyphTextMetrics>>, DeviceFontProbeError>
    {
        let flags = device_load_flags(request)?;
        let face = self.sized_face(request)?;
        characters
            .iter()
            .map(|&character| {
                // Cairo's UTF-8 encoder cannot encode these Emacs characters.
                let Some(ch) = char::from_u32(character) else {
                    return Ok(None);
                };
                let Some(code) = face.get_char_index(ch as usize) else {
                    return Ok(None);
                };
                face.load_glyph(code, flags)?;
                let slot = face.glyph();
                let metrics = slot.metrics();
                let fixed = |value: freetype::ffi::FT_Pos| value as f64 / 64.0;
                let x_bearing = fixed(metrics.horiBearingX);
                let y_bearing = -fixed(metrics.horiBearingY);
                let ink_width = fixed(metrics.width);
                let ink_height = fixed(metrics.height);
                let logical = |pixels: f64| pixels as f32 / scale.get();
                // GNU ftcrfont_glyph_extents: round the advance separately
                // from ink, and retain signed bearings and descent.
                Ok(Some(neomacs_font_materializer::GlyphTextMetrics {
                    code,
                    extents: neomacs_font_materializer::GlyphTextExtents {
                        advance_px: logical(fixed(slot.advance().x).round()),
                        lbearing_px: logical(x_bearing.floor()),
                        rbearing_px: logical((x_bearing + ink_width).ceil()),
                        ascent_px: logical((-y_bearing - 1.0 / 256.0).ceil()),
                        descent_px: logical((ink_height + y_bearing).ceil()),
                    },
                }))
            })
            .collect()
    }

    fn sized_face(
        &mut self,
        request: &ExactDeviceFontRequest<'_>,
    ) -> Result<&freetype::Face, DeviceFontProbeError> {
        if let Some(index) = self.faces.iter().position(|face| face.matches(request)) {
            let mut cached = self.faces.remove(index).expect("matched face is present");
            let created = cached.activate_size(request.size);
            self.faces.push_front(cached);
            let created = created?;
            #[cfg(test)]
            if created {
                self.size_creates += 1;
            }
            let _ = created;
        } else {
            if self.library.is_none() {
                self.library = Some(Library::init()?);
            }
            let library = self.library.as_ref().expect("library was initialized");
            let face = open_unscaled_device_face(library, request)?;
            let mut cached = CachedDeviceFace {
                file: request.file.to_owned(),
                selector: request.selector,
                weight: request.weight,
                sizes: std::collections::VecDeque::new(),
                face,
            };
            let created = cached.activate_size(request.size)?;
            if self.faces.len() == DEVICE_FACE_CACHE_CAP {
                self.faces.pop_back();
            }
            self.faces.push_front(cached);
            #[cfg(test)]
            if created {
                self.size_creates += 1;
            }
            let _ = created;
        }
        Ok(&self.faces[0].face)
    }
}

#[cfg(test)]
thread_local! {
    static EXACT_FACE_OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn exact_face_opens() -> usize {
    EXACT_FACE_OPENS.get()
}

/// Open and size REQUEST's face for one ad hoc measurement; the ASCII
/// probes share [`sized_ascii_record`] instead.
#[cfg(test)]
fn with_device_sized_face<T>(
    request: &ExactDeviceFontRequest<'_>,
    measure: impl FnOnce(&freetype::Face, LoadFlag) -> Result<T, DeviceFontProbeError>,
) -> Result<T, DeviceFontProbeError> {
    let library = Library::init()?;
    let face = open_unscaled_device_face(&library, request)?;
    face.set_pixel_sizes(request.size.get(), request.size.get())?;
    measure(&face, device_load_flags(request)?)
}

fn open_unscaled_device_face(
    library: &Library,
    request: &ExactDeviceFontRequest<'_>,
) -> Result<freetype::Face, DeviceFontProbeError> {
    let selector =
        isize::try_from(request.selector.0).map_err(|_| LinuxDeviceProbeError::InvalidSelector)?;
    let mut face = library.new_face(request.file, selector)?;
    #[cfg(test)]
    EXACT_FACE_OPENS.set(EXACT_FACE_OPENS.get() + 1);
    match request.weight {
        DeviceFontWeight::Default => {}
        DeviceFontWeight::Explicit(weight) => apply_wght_axis_checked(library, &mut face, weight)?,
        DeviceFontWeight::LegacyBestEffort(weight) => apply_wght_axis(library, &mut face, weight),
    }
    Ok(face)
}

fn device_load_flags(
    request: &ExactDeviceFontRequest<'_>,
) -> Result<LoadFlag, DeviceFontProbeError> {
    let options = request
        .render_options()
        .or_else(|| request.system_render_policy().into_options())
        .ok_or(LinuxDeviceProbeError::RenderOptionsUnavailable)?;
    Ok(options.metrics_load_flags())
}

fn measure_device_glyph(
    face: &freetype::Face,
    size: DeviceFontPixelSize,
    flags: LoadFlag,
    ch: char,
) -> Result<DeviceGlyphProbe, DeviceFontProbeError> {
    let Some(glyph) = face.get_char_index(ch as usize) else {
        return Ok(DeviceGlyphProbe::MissingGlyph);
    };
    hinted_device_advance(face, glyph, size, flags).map(DeviceGlyphProbe::Present)
}

fn hinted_device_advance(
    face: &freetype::Face,
    glyph: u32,
    size: DeviceFontPixelSize,
    flags: LoadFlag,
) -> Result<DeviceGlyphAdvance, DeviceFontProbeError> {
    face.load_glyph(glyph, flags)?;
    // GNU ftcrfont_glyph_extents uses lround of the hinted advance.
    let rounded = face
        .glyph()
        .advance()
        .x
        .checked_add(32)
        .ok_or(LinuxDeviceProbeError::InvalidAdvance)?
        >> 6;
    let advance_px = i32::try_from(rounded)
        .ok()
        .filter(|advance| *advance >= 0)
        .ok_or(LinuxDeviceProbeError::InvalidAdvance)?;
    Ok(DeviceGlyphAdvance {
        device_pixel_size: size,
        advance_px,
    })
}

/// The `wght` design-axis values of a variable font's fvar NAMED
/// INSTANCES (OT axis units == CSS weight), sorted ascending and
/// deduped. Empty for a non-variable font or one whose instances omit
/// a `wght` axis.
///
/// GNU/fontconfig expose named instances as separate font entities,
/// so weight resolution snaps a request to the nearest instance
/// rather than synthesizing an arbitrary axis value
/// (font_match::resolve_requested_weight).
pub fn named_instance_wght_values(file: &str, face_index: u32) -> Vec<u16> {
    use freetype::freetype_sys as ft;
    let Ok(library) = Library::init() else {
        return Vec::new();
    };
    let Ok(mut face) = library.new_face(file, face_index as isize) else {
        return Vec::new();
    };
    let mut weights = Vec::new();
    unsafe {
        let raw = std::ptr::from_mut(face.raw_mut());
        let mut mm: *mut ft::FT_MM_Var = std::ptr::null_mut();
        if ft::FT_Get_MM_Var(raw, &mut mm) != 0 || mm.is_null() {
            return Vec::new();
        }
        let axis_count = (*mm).num_axis as usize;
        let axes = std::slice::from_raw_parts((*mm).axis, axis_count);
        let wght_tag = u32::from_be_bytes(*b"wght") as ft::FT_ULong;
        if let Some(wght_index) = axes.iter().position(|axis| axis.tag == wght_tag) {
            let n = (*mm).num_namedstyles as usize;
            let styles = std::slice::from_raw_parts((*mm).namedstyle, n);
            for style in styles {
                let coords = std::slice::from_raw_parts(style.coords, axis_count);
                // FT_Fixed 16.16 → integer CSS weight.
                let value = (coords[wght_index] as f64 / 65536.0).round();
                if (1.0..=1000.0).contains(&value) {
                    weights.push(value as u16);
                }
            }
        }
        ft::FT_Done_MM_Var(library.raw(), mm);
    }
    weights.sort_unstable();
    weights.dedup();
    weights
}

/// Decode the complete axis tuple selected by a Fontconfig/FreeType
/// encoded face selector. FreeType numbers named instances from one in
/// bits 16-30; the raw collection face remains in bits 0-15.
pub fn named_instance_variation_coords(file: &str, face_selector: u32) -> Vec<FontVariationCoord> {
    use freetype::freetype_sys as ft;
    let named_instance = ((face_selector >> 16) & 0x7fff) as usize;
    if named_instance == 0 {
        return Vec::new();
    }
    let Ok(library) = Library::init() else {
        return Vec::new();
    };
    let Ok(mut face) = library.new_face(file, (face_selector & 0xffff) as isize) else {
        return Vec::new();
    };
    unsafe {
        let raw = std::ptr::from_mut(face.raw_mut());
        let mut mm: *mut ft::FT_MM_Var = std::ptr::null_mut();
        if ft::FT_Get_MM_Var(raw, &mut mm) != 0 || mm.is_null() {
            return Vec::new();
        }
        let axis_count = (*mm).num_axis as usize;
        let style_count = (*mm).num_namedstyles as usize;
        if named_instance > style_count {
            ft::FT_Done_MM_Var(library.raw(), mm);
            return Vec::new();
        }
        let axes = std::slice::from_raw_parts((*mm).axis, axis_count);
        let styles = std::slice::from_raw_parts((*mm).namedstyle, style_count);
        let coords = std::slice::from_raw_parts(styles[named_instance - 1].coords, axis_count);
        let result = axes
            .iter()
            .zip(coords)
            .filter(|&(axis, value)| *value != axis.def)
            .filter_map(|(axis, value)| {
                FontVariationCoord::try_new(axis.tag as u32, *value as f32 / 65536.0)
            })
            .collect();
        ft::FT_Done_MM_Var(library.raw(), mm);
        result
    }
}

/// PostScript name of the exact FreeType face or named instance.
///
/// `face_selector` intentionally keeps Fontconfig's high named-instance
/// bits; opening that selector is what makes FreeType report names such
/// as `NotoSans-Bold` instead of the variable file's default name.
pub fn postscript_name(file: &str, face_selector: u32) -> Option<String> {
    let library = Library::init().ok()?;
    library
        .new_face(file, face_selector as isize)
        .ok()?
        .postscript_name()
}

/// Legacy aggregate probes preserve their previous no-op-on-refusal behavior.
fn apply_wght_axis(library: &Library, face: &mut freetype::Face, wght: f32) {
    let _ = replay_wght_axis(library, face, wght, WeightAxisRequirement::LegacyOptional);
}

#[derive(Clone, Copy, Debug)]
enum WeightAxisRequirement {
    Exact,
    LegacyOptional,
}

#[must_use]
struct VariationDescriptor<'a> {
    library: &'a Library,
    descriptor: std::ptr::NonNull<freetype::freetype_sys::FT_MM_Var>,
}

static_assertions::assert_not_impl_any!(VariationDescriptor<'static>: Send, Sync);

impl std::fmt::Debug for VariationDescriptor<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VariationDescriptor")
            .field("descriptor", &self.descriptor)
            .finish_non_exhaustive()
    }
}

impl Drop for VariationDescriptor<'_> {
    fn drop(&mut self) {
        // SAFETY: FT_Get_MM_Var allocated this descriptor for this live library;
        // this unique guard releases it exactly once after the last axis read.
        unsafe {
            freetype::freetype_sys::FT_Done_MM_Var(self.library.raw(), self.descriptor.as_ptr());
        }
    }
}

/// The one weight replay implementation shared by aggregate/device probes.
/// Other coordinates are explicitly refused by ExactDeviceFontRequest.
fn apply_wght_axis_checked(
    library: &Library,
    face: &mut freetype::Face,
    wght: f32,
) -> Result<(), DeviceFontProbeError> {
    replay_wght_axis(library, face, wght, WeightAxisRequirement::Exact)
}

fn replay_wght_axis(
    library: &Library,
    face: &mut freetype::Face,
    wght: f32,
    requirement: WeightAxisRequirement,
) -> Result<(), DeviceFontProbeError> {
    use freetype::freetype_sys as ft;
    let raw = face.raw_mut() as *mut ft::FT_FaceRec;
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: raw points to the live uniquely borrowed face; descriptor is
    // a valid out pointer and is adopted immediately on success below.
    let status = unsafe { ft::FT_Get_MM_Var(raw, &mut descriptor) };
    if status != 0 {
        return Err(freetype::Error::from(status).into());
    }
    let descriptor =
        std::ptr::NonNull::new(descriptor).ok_or(LinuxDeviceProbeError::UnavailableWeightAxis)?;
    let owner = VariationDescriptor {
        library,
        descriptor,
    };
    // SAFETY: the owned FreeType descriptor remains live through this call.
    let descriptor = unsafe { owner.descriptor.as_ref() };
    let axes = if descriptor.num_axis == 0 {
        &[][..]
    } else {
        if descriptor.axis.is_null() {
            return Err(LinuxDeviceProbeError::UnavailableWeightAxis.into());
        }
        // SAFETY: FreeType supplies num_axis initialized axis records owned
        // by the descriptor guard, which outlives this borrowed slice.
        unsafe { std::slice::from_raw_parts(descriptor.axis, descriptor.num_axis as usize) }
    };
    let mut coords: Vec<ft::FT_Fixed> = axes.iter().map(|axis| axis.def).collect();
    let wght_tag = u32::from_be_bytes(*b"wght") as ft::FT_ULong;
    match axes.iter().position(|axis| axis.tag == wght_tag) {
        Some(index) => coords[index] = (f64::from(wght) * 65536.0) as ft::FT_Fixed,
        None => match requirement {
            WeightAxisRequirement::Exact => {
                return Err(LinuxDeviceProbeError::UnavailableWeightAxis.into());
            }
            WeightAxisRequirement::LegacyOptional => {}
        },
    }
    // SAFETY: raw is still the live face and coords contains exactly the
    // descriptor's num_axis coordinates for the duration of the call.
    let status =
        unsafe { ft::FT_Set_Var_Design_Coordinates(raw, descriptor.num_axis, coords.as_mut_ptr()) };
    if status != 0 {
        return Err(freetype::Error::from(status).into());
    }
    Ok(())
}

/// GNU `ftcrfont_open`'s metrics of one sized face, from its ASCII record.
fn px_metrics(record: &SizedAsciiRecord, pixel_size: u32) -> Option<FontPxMetrics> {
    // ASCII printables loop (ftcrfont.c ftcrfont_open): per-glyph
    // width is the hinted advance rounded to integer pixels (cairo
    // lround of x_advance with hint-metrics on). Glyphs a char is
    // missing fall back to glyph id 0, mirroring the cairo
    // text_to_glyphs failure path. The record was measured with the same
    // prepared rendering policy as the opened font: at small sizes full and
    // slight hinting can differ in advance, even when their integer average
    // width happens to agree.
    let mut max_width = 0i32;
    let mut space_width = 0i32;
    let mut average_width = 0i64;
    let mut n = 0i64;
    for c in PRINTABLE {
        let Some(advance) = record.loaded_char(c).or(record.notdef()) else {
            continue;
        };
        // 26.6 fixed-point hinted advance → integer pixels, round
        // half up (lround semantics for the non-negative advances
        // fonts produce).
        let this_width = ((advance + 32) >> 6) as i32;
        if this_width > 0 {
            if this_width > max_width {
                max_width = this_width;
            }
            if c == 32 {
                space_width = this_width;
            }
            average_width += this_width as i64;
            n += 1;
        }
    }
    if n > 0 {
        average_width /= n;
    }

    // Font extents (cairo_scaled_font_extents → lround): for an FT
    // backend with hint-metrics on these are the grid-fitted size
    // metrics.
    let (ascender, descender) = record.extents()?;
    let ascent = ((ascender + 32) >> 6) as i32;
    let descent = ((-descender + 32) >> 6) as i32;

    Some(FontPxMetrics {
        pixel_size,
        height: ascent + descent,
        ascent,
        descent,
        max_width,
        space_width,
        average_width: average_width as i32,
    })
}
