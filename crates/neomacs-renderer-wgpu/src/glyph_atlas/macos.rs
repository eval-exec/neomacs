//! Native outline masks, replaying the exact font bytes already pinned by layout.
//!
//! Core Graphics antialiasing defines stroke weight for macOS text; Swash's
//! outline coverage is not a substitute for that drawing policy.
//!
//! GNU macfont draws on screen with Core Graphics font smoothing enabled by
//! the window context and with the usual dark-on-light contrast. Font
//! smoothing's gamma is contrast-dependent: extracting coverage from white
//! glyphs on black inflated it by about 20% at 1x, which made Neomacs heavier
//! than GNU. Masks are therefore rasterized as dark glyphs on white and
//! inverted.
//! Keep the native objects on the atlas owner and upload ordinary grayscale
//! masks, so WGPU composition and layout advances remain shared.

use super::variations::{
    ResolvedAxisCoord, VariationAxis, WeightFallback, extract_swash_variation_axes,
    resolve_variation_coords,
};
use super::{RasterContent, RasterGlyphImage, SYNTHETIC_BOLD_FACTOR};
use cosmic_text::{CacheKey, CacheKeyFlags, Font};
use neomacs_display_protocol::font::{FontSynthesis, FontVariationCoord};
use objc2_core_foundation::{
    CFAllocator, CFAllocatorContext, CFArray, CFData, CFDictionary, CFIndex, CFNumber, CFRetained,
    CFString, CGAffineTransform, CGPoint,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGFont, CGImageAlphaInfo, CGImageByteOrderInfo,
    CGLineJoin, CGTextDrawingMode,
};
use objc2_core_text::{
    CTFont, CTFontDescriptor, CTFontManagerCreateFontDescriptorsFromData, CTFontOrientation,
    kCTFontVariationAttribute,
};
use rustc_hash::{FxHashMap, FxHasher};
use std::ffi::c_void;
use std::hash::Hasher;
use std::path::PathBuf;
use std::ptr::{self, NonNull};
use std::sync::Arc;
use swash::TableProvider;

/// GNU `src/macfont.m:111`: horizontal shear `c = 0.25` (`atan(0.25) ≈ 14.04°`).
const SYNTHETIC_ITALIC_SHEAR: f64 = 0.25;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CoreTextFontKey {
    font_id: fontdb::ID,
    font_size_bits: u32,
    variations: Vec<ResolvedAxisCoord>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlantTransform {
    Upright,
    Oblique,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoldSynthesis {
    None,
    Stroke,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
            BoldSynthesis::Stroke
        } else {
            BoldSynthesis::None
        };
        Self { slant, bold }
    }

    fn weight_fallback(self, font_weight: u16) -> WeightFallback {
        match self.bold {
            BoldSynthesis::None => WeightFallback::Allow(font_weight),
            BoldSynthesis::Stroke => WeightFallback::Suppress,
        }
    }
}

/// Deduplication key for zero-copy CoreFoundation font data backings.
///
/// Direct on-disk file mappings (`Source::SharedFile` / `Source::File` whose
/// byte length matches the file on disk) are keyed by `(path, len)` and
/// verified against page 0 (up to 4 KiB, already faulted by table parsing),
/// avoiding hashing/faulting every page of a 50–180 MiB `.ttc`. Decoded
/// webfont payloads (e.g. WOFF/WOFF2 faces stored in `Source::SharedFile` with
/// decoded SFNT bytes) and `Source::Binary` buffers hash and compare full bytes
/// so two equal-length decoded faces from the same archive can never collide.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum BackingKey {
    MappedFile { path: PathBuf, len: usize },
    MemoryHash(u64),
}

impl BackingKey {
    fn from_source(source: &fontdb::Source, bytes: &[u8]) -> Self {
        match source {
            fontdb::Source::File(path) | fontdb::Source::SharedFile(path, _)
                if std::fs::metadata(path)
                    .ok()
                    .is_some_and(|meta| meta.len() == bytes.len() as u64) =>
            {
                Self::MappedFile {
                    path: path.clone(),
                    len: bytes.len(),
                }
            }
            fontdb::Source::File(_)
            | fontdb::Source::SharedFile(_, _)
            | fontdb::Source::Binary(_) => Self::MemoryHash(backing_hash(bytes)),
        }
    }
}

struct CachedFaceProbe {
    has_color_or_bitmap_table: bool,
    variation_axes: Vec<VariationAxis>,
}

struct CachedCoreTextFont {
    ct_font: CFRetained<CTFont>,
    cg_font: CFRetained<CGFont>,
}

#[derive(Default)]
pub(super) struct NativeRasterizer {
    /// Kept by `clear()`: it is a preference, not a cache.
    options: AppKitTextRasterOptions,
    #[cfg(test)]
    last_observed_smoothing_style: std::cell::Cell<Option<libc::c_int>>,
    /// Kept by `clear()`: reusable device RGB colorspace for CGBitmapContext.
    colorspace: Option<CFRetained<CGColorSpace>>,
    /// Kept by `clear()`: reusable RGBA scratch buffer for CGBitmapContext.
    scratch_pixels: Vec<u8>,
    /// Kept by `clear()`: reusable grayscale coverage scratch buffer.
    scratch_mask: Vec<u8>,
    // Independently pinned collection faces can map the same file at different
    // addresses. File-backed faces share one zero-copy `CFData` per `(path, len)`
    // and in-memory faces intern by content hash + byte comparison. `clear()`
    // drops the backing map together with the fonts, while each `CFData`'s
    // custom `CFAllocator` retains its `Arc<Font>` until CoreText releases the
    // last reference.
    backing: FxHashMap<BackingKey, Vec<CFRetained<CFData>>>,
    // fontdb IDs are generation-local, so `clear()` drops these caches when
    // the font system is replaced. Sizes are physical font sizes (the backing
    // scale is already multiplied in), so a DPI change adds entries instead
    // of invalidating existing ones. Failures are cached alongside fonts.
    face_probes: FxHashMap<fontdb::ID, CachedFaceProbe>,
    sources: FxHashMap<fontdb::ID, Option<CFRetained<CTFont>>>,
    fonts: FxHashMap<CoreTextFontKey, CachedCoreTextFont>,
}

/// Whether glyph edges are smoothed (`ns-antialias-text`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextAntialias {
    #[default]
    On,
    Off,
}

impl TextAntialias {
    pub fn from_enabled(enabled: bool) -> Self {
        if enabled { Self::On } else { Self::Off }
    }
}

/// Core Graphics font smoothing style (`ns-use-thin-smoothing`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FontSmoothing {
    /// AppKit/Core Graphics default smoothing (`ns-use-thin-smoothing` nil).
    #[default]
    Default,
    /// Thinner strokes (`src/macfont.m:3052-3056`: `CGContextSetFontSmoothingStyle(ctx, 16)`).
    Thin,
}

impl FontSmoothing {
    pub fn from_thin_enabled(enabled: bool) -> Self {
        if enabled { Self::Thin } else { Self::Default }
    }
}

/// AppKit text rasterization preferences published from `ns-antialias-text`
/// and `ns-use-thin-smoothing`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AppKitTextRasterOptions {
    pub antialias: TextAntialias,
    pub smoothing: FontSmoothing,
}

impl AppKitTextRasterOptions {
    pub fn from_ns_settings(antialias_text: bool, use_thin_smoothing: bool) -> Self {
        Self {
            antialias: TextAntialias::from_enabled(antialias_text),
            smoothing: FontSmoothing::from_thin_enabled(use_thin_smoothing),
        }
    }
}

/// GNU `src/macfont.m:3055` passes style `16` to CoreGraphics's
/// `CGContextSetFontSmoothingStyle` when `ns-use-thin-smoothing` is non-nil.
const THIN_FONT_SMOOTHING_STYLE: libc::c_int = 16;

type CgContextSetFontSmoothingStyle = unsafe extern "C" fn(*mut c_void, libc::c_int);

fn cg_context_set_font_smoothing_style_fn() -> Option<CgContextSetFontSmoothingStyle> {
    static SYM: std::sync::OnceLock<Option<CgContextSetFontSmoothingStyle>> =
        std::sync::OnceLock::new();
    *SYM.get_or_init(|| {
        // Weak dynamic resolution avoids link-time coupling to CoreGraphics's
        // private `CGContextSetFontSmoothingStyle` symbol and degrades cleanly
        // to a no-op if a future macOS release removes it.
        // SAFETY: `RTLD_DEFAULT` searches the current process image; the C
        // signature `void CGContextSetFontSmoothingStyle(CGContextRef, int)`
        // matches GNU Emacs `src/macfont.m:3055`.
        let ptr = unsafe {
            libc::dlsym(
                libc::RTLD_DEFAULT,
                c"CGContextSetFontSmoothingStyle".as_ptr(),
            )
        };
        if ptr.is_null() {
            tracing::debug!("macOS CGContextSetFontSmoothingStyle symbol unavailable");
            None
        } else {
            // SAFETY: non-null symbol pointer resolved for the matching C ABI.
            Some(unsafe { std::mem::transmute::<*mut c_void, CgContextSetFontSmoothingStyle>(ptr) })
        }
    })
}

fn apply_thin_font_smoothing(context: &CGContext) {
    if let Some(set_style) = cg_context_set_font_smoothing_style_fn() {
        // SAFETY: `context` is a live `CGContext` owned by the caller for the
        // duration of this call; `THIN_FONT_SMOOTHING_STYLE` (16) is GNU's
        // `src/macfont.m:3055` style constant.
        unsafe {
            set_style(
                NonNull::from(context).as_ptr().cast::<c_void>(),
                THIN_FONT_SMOOTHING_STYLE,
            );
        }
    }
}

impl NativeRasterizer {
    pub(super) fn antialias(&self) -> TextAntialias {
        self.options.antialias
    }

    /// Returns whether masks made so far are out of date.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn set_antialias(&mut self, antialias: TextAntialias) -> bool {
        std::mem::replace(&mut self.options.antialias, antialias) != antialias
    }

    /// Returns whether masks made so far are out of date.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn set_smoothing(&mut self, smoothing: FontSmoothing) -> bool {
        std::mem::replace(&mut self.options.smoothing, smoothing) != smoothing
    }

    /// Returns whether masks made so far are out of date.
    pub(super) fn set_options(&mut self, options: AppKitTextRasterOptions) -> bool {
        std::mem::replace(&mut self.options, options) != options
    }

    #[cfg(test)]
    pub(super) fn last_observed_smoothing_style(&self) -> Option<libc::c_int> {
        self.last_observed_smoothing_style.get()
    }

    pub(super) fn clear(&mut self) {
        self.fonts.clear();
        self.sources.clear();
        self.face_probes.clear();
        self.backing.clear();
    }

    pub(super) fn rasterize(
        &mut self,
        source: &Arc<Font>,
        info: &fontdb::FaceInfo,
        key: CacheKey,
        explicit_variations: &[FontVariationCoord],
        synthesis: FontSynthesis,
    ) -> Option<RasterGlyphImage> {
        self.rasterize_with_polarity(
            source,
            info,
            key,
            explicit_variations,
            synthesis,
            MaskPolarity::DarkOnLight,
        )
    }

    /// Rasterize with an explicit mask polarity. Production uses the
    /// dark-on-light polarity of ordinary macOS text; tests render the
    /// light-on-dark control to keep the contrast choice honest.
    fn rasterize_with_polarity(
        &mut self,
        source: &Arc<Font>,
        info: &fontdb::FaceInfo,
        key: CacheKey,
        explicit_variations: &[FontVariationCoord],
        synthesis: FontSynthesis,
        polarity: MaskPolarity,
    ) -> Option<RasterGlyphImage> {
        if key.flags.contains(CacheKeyFlags::PIXEL_FONT) {
            return None;
        }
        let size = f32::from_bits(key.font_size_bits);
        if !size.is_finite() || size <= 0.0 || size > 8192.0 {
            return None;
        }
        // Pixel fonts and embedded bitmap/color artwork tables keep their
        // existing replay contracts. Variable fonts (`fvar`) and synthetic
        // oblique/bold are rasterized natively through CoreText/CoreGraphics so
        // macOS font smoothing and GNU `macfont.m` styling stay active.
        // Cache both the color/bitmap table probe and `fvar` axes per `font_id`
        // so scrolling through unseen CJK glyphs in large TTCs (e.g. PingFang)
        // does not re-parse SFNT tables on every glyph.
        let probe = self.face_probes.entry(key.font_id).or_insert_with(|| {
            let face = source.as_swash();
            let has_color_or_bitmap_table = [*b"sbix", *b"CBDT", *b"EBDT", *b"COLR", *b"SVG "]
                .iter()
                .any(|tag| face.table_by_tag(u32::from_be_bytes(*tag)).is_some());
            let variation_axes = if has_color_or_bitmap_table {
                Vec::new()
            } else {
                extract_swash_variation_axes(face)
            };
            CachedFaceProbe {
                has_color_or_bitmap_table,
                variation_axes,
            }
        });
        if probe.has_color_or_bitmap_table {
            return None;
        }
        let mut plan = GlyphSynthesisPlan::from_request(key.flags, synthesis);
        let variations = resolve_variation_coords(
            &probe.variation_axes,
            explicit_variations,
            plan.weight_fallback(key.font_weight.0),
        );
        // GNU leaves synthetic bold out of text that is not antialiased
        // (`src/macfont.m:3023`).
        if self.options.antialias == TextAntialias::Off {
            plan.bold = BoldSynthesis::None;
        }
        // Zero-copy CoreFoundation backing retaining `source`'s `Arc<Font>`.
        let backing = &mut self.backing;
        let base = self
            .sources
            .entry(key.font_id)
            .or_insert_with(|| {
                let data = intern_backing(backing, source, &info.source)?;
                open_exact_font(&data, &info.post_script_name, 1.0)
            })
            .as_ref()?;
        let font_key = CoreTextFontKey {
            font_id: key.font_id,
            font_size_bits: key.font_size_bits,
            variations,
        };
        let cached_font = self.fonts.entry(font_key).or_insert_with_key(|entry_key| {
            let ct_font = instantiate_ct_font(base, size, &entry_key.variations);
            // SAFETY: `ct_font` is a live `CTFont`; null requests no transform.
            let cg_font = unsafe { ct_font.graphics_font(ptr::null_mut()) };
            CachedCoreTextFont { ct_font, cg_font }
        });
        let colorspace = match self.colorspace.as_ref() {
            Some(cs) => cs,
            None => self.colorspace.insert(CGColorSpace::new_device_rgb()?),
        };
        rasterize(
            cached_font,
            colorspace,
            &mut self.scratch_pixels,
            &mut self.scratch_mask,
            key,
            plan,
            polarity,
            self.options,
            #[cfg(test)]
            &self.last_observed_smoothing_style,
        )
    }
}

/// Contrast direction used when extracting a smoothing-aware coverage mask.
///
/// Core Graphics font smoothing applies a contrast-dependent gamma, so the
/// same glyph produces different coverage on black and on white. The atlas
/// stores one polarity-independent mask, so it must use the polarity of the
/// text it replaces: dark glyphs on the default light background.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MaskPolarity {
    /// Dark glyphs on a light background, the default macOS text contrast.
    DarkOnLight,
    /// Light glyphs on a dark background, kept as the test control.
    #[cfg_attr(not(test), allow(dead_code))]
    LightOnDark,
}

fn backing_hash(bytes: &[u8]) -> u64 {
    let mut hash = FxHasher::default();
    hash.write(bytes);
    hash.finish()
}

/// Wrap `source.data()` in a zero-copy `CFData` whose custom `CFAllocator`
/// retains an `Arc<Font>` clone until CoreFoundation/CoreText releases the
/// last reference to the `CFData`.
fn cfdata_no_copy_from_font(source: &Arc<Font>) -> Option<CFRetained<CFData>> {
    let bytes = source.data();
    if bytes.is_empty() {
        return Some(CFData::from_bytes(&[]));
    }
    let length = CFIndex::try_from(bytes.len()).ok()?;

    unsafe extern "C-unwind" fn release_arc_font(info: *const c_void) {
        // SAFETY: `info` was created via `Box::into_raw(Box::new(Arc::clone(source)))`
        // and CoreFoundation invokes `release` exactly once when the allocator's
        // retain count reaches zero.
        if !info.is_null() {
            unsafe {
                drop(Box::from_raw(info as *mut Arc<Font>));
            }
        }
    }

    unsafe extern "C-unwind" fn noop_deallocate(_ptr: *mut c_void, _info: *mut c_void) {
        // The underlying bytes live in the `Arc<Font>` owned by `info` and are
        // released when CoreFoundation destroys the `CFAllocator` itself.
    }

    let boxed = Box::into_raw(Box::new(Arc::clone(source)));
    let mut context = CFAllocatorContext {
        version: 0,
        info: boxed.cast::<c_void>(),
        retain: None,
        release: Some(release_arc_font),
        copyDescription: None,
        allocate: None,
        reallocate: None,
        deallocate: Some(noop_deallocate),
        preferredSize: None,
    };
    // SAFETY: `context` is valid for the duration of `CFAllocator::new`, which
    // copies the context and takes ownership of `boxed` on success.
    let Some(deallocator) = (unsafe { CFAllocator::new(None, &mut context) }) else {
        // SAFETY: `CFAllocator::new` failed without assuming ownership of `boxed`.
        unsafe {
            drop(Box::from_raw(boxed));
        }
        return None;
    };
    // SAFETY: `bytes.as_ptr()` stays valid for the lifetime of the `Arc<Font>`
    // owned by `deallocator` (`cosmic_text::Font` holds its `Mmap` / `Vec` in
    // an `Arc`, so moving the `Arc` does not relocate the bytes), and
    // `CFData::with_bytes_no_copy` retains `deallocator` until the `CFData` is
    // destroyed.
    unsafe { CFData::with_bytes_no_copy(None, bytes.as_ptr(), length, Some(&deallocator)) }
}

fn intern_backing(
    backing: &mut FxHashMap<BackingKey, Vec<CFRetained<CFData>>>,
    source: &Arc<Font>,
    font_source: &fontdb::Source,
) -> Option<CFRetained<CFData>> {
    let bytes = source.data();
    let key = BackingKey::from_source(font_source, bytes);
    let is_mapped_file = matches!(key, BackingKey::MappedFile { .. });
    let candidates = backing.entry(key).or_default();
    if is_mapped_file {
        // Verify page-0 SFNT/TTC header bytes (already faulted by parsing) so
        // an equal-length decoded payload or replaced file cannot collide.
        let head = bytes.len().min(4096);
        for data in candidates.iter() {
            // SAFETY: immutable `CFData` views created below.
            let existing = unsafe { data.as_bytes_unchecked() };
            if existing.len() == bytes.len() && existing[..head] == bytes[..head] {
                return Some(data.clone());
            }
        }
    } else {
        for data in candidates.iter() {
            // SAFETY: these are immutable `CFData` views created below; no
            // mutable alias is exposed or passed to CoreText.
            if unsafe { data.as_bytes_unchecked() } == bytes {
                return Some(data.clone());
            }
        }
    }
    let data = cfdata_no_copy_from_font(source)?;
    candidates.push(data.clone());
    Some(data)
}

#[cfg(test)]
fn intern_memory_backing_bytes(
    backing: &mut FxHashMap<BackingKey, Vec<CFRetained<CFData>>>,
    bytes: &[u8],
) -> CFRetained<CFData> {
    let candidates = backing
        .entry(BackingKey::MemoryHash(backing_hash(bytes)))
        .or_default();
    for data in candidates.iter() {
        // SAFETY: immutable test `CFData` buffers created below.
        if unsafe { data.as_bytes_unchecked() } == bytes {
            return data.clone();
        }
    }
    let data = CFData::from_bytes(bytes);
    candidates.push(data.clone());
    data
}

// `CTFontCopyPostScriptName` is documented as non-null, but CoreText can
// return NULL; the generated objc2 wrapper panics in that case (#673). Keep
// absence an Option so a collection member that has no name is skipped
// instead of aborting the atlas.
#[allow(non_snake_case)]
unsafe extern "C-unwind" {
    fn CTFontCopyPostScriptName(font: &CTFont) -> Option<NonNull<CFString>>;
}

fn font_postscript_name(font: &CTFont) -> Option<String> {
    // SAFETY: `font` is a live CoreText object and the Copy result is owned.
    let name = unsafe { CTFontCopyPostScriptName(font) }?;
    Some(unsafe { CFRetained::from_raw(name) }.to_string())
}

fn open_exact_font(data: &CFData, postscript_name: &str, size: f32) -> Option<CFRetained<CTFont>> {
    // SAFETY: CoreText returns an array of CTFontDescriptor objects, retained
    // here and by each typed get. Descriptors refer to these bytes, not to a
    // system family lookup (which could select another installed font).
    let descriptors = unsafe {
        CFRetained::cast_unchecked::<CFArray<CTFontDescriptor>>(
            CTFontManagerCreateFontDescriptorsFromData(data),
        )
    };
    for index in 0..descriptors.len() {
        // One unreadable descriptor must not abandon the remaining members of
        // these bytes: `?` here ended the whole exact-face search.
        let Some(descriptor) = descriptors.get(index) else {
            continue;
        };
        // SAFETY: null requests the identity transform; the descriptor is live.
        let font = unsafe { CTFont::with_font_descriptor(&descriptor, size.into(), ptr::null()) };
        // Select the exact collection member. Never substitute a best-match
        // family when the selected face is missing from these bytes.
        if font_postscript_name(&font).as_deref() == Some(postscript_name) {
            return Some(font);
        }
    }
    None
}

fn instantiate_ct_font(
    base: &CTFont,
    size: f32,
    variations: &[ResolvedAxisCoord],
) -> CFRetained<CTFont> {
    if variations.is_empty() {
        // SAFETY: null preserves the base matrix; no attributes are
        // overridden, so the copied font retains the same exact source.
        return unsafe { base.copy_with_attributes(size.into(), ptr::null(), None) };
    }
    // Build `kCTFontVariationAttribute => { axis_tag: axis_value, ... }`.
    // CoreText variation keys are signed 32-bit integers encoding the big-endian
    // OpenType 4-byte tag (e.g. 'wght' = 0x77676874).
    let keys: Vec<CFRetained<CFNumber>> = variations
        .iter()
        .map(|coord| CFNumber::new_i32(coord.tag() as i32))
        .collect();
    let values: Vec<CFRetained<CFNumber>> = variations
        .iter()
        .map(|coord| CFNumber::new_f64(f64::from(coord.value())))
        .collect();
    let key_refs: Vec<&CFNumber> = keys.iter().map(|key| key.as_ref()).collect();
    let val_refs: Vec<&CFNumber> = values.iter().map(|value| value.as_ref()).collect();
    let var_dict = CFDictionary::<CFNumber, CFNumber>::from_slices(&key_refs, &val_refs);
    // SAFETY: `kCTFontVariationAttribute` is a static CFString constant.
    let attr_key: &CFString = unsafe { kCTFontVariationAttribute };
    let attr_dict = CFDictionary::<CFString, CFDictionary<CFNumber, CFNumber>>::from_slices(
        &[attr_key],
        &[var_dict.as_ref()],
    );
    // SAFETY: `attr_dict` carries a valid `kCTFontVariationAttribute` entry.
    let descriptor = unsafe { CTFontDescriptor::with_attributes(attr_dict.as_opaque()) };
    // SAFETY: overlaying only `kCTFontVariationAttribute` on `base` preserves
    // the exact in-memory font backing without family fallback.
    unsafe { base.copy_with_attributes(size.into(), ptr::null(), Some(&descriptor)) }
}

#[cfg(test)]
fn query_cg_context_font_smoothing_style(context: &CGContext) -> Option<libc::c_int> {
    type CgContextGetFontSmoothingStyle = unsafe extern "C" fn(*mut c_void) -> libc::c_int;
    let ptr = unsafe {
        libc::dlsym(
            libc::RTLD_DEFAULT,
            c"CGContextGetFontSmoothingStyle".as_ptr(),
        )
    };
    if ptr.is_null() {
        return None;
    }
    let get_style: CgContextGetFontSmoothingStyle =
        unsafe { std::mem::transmute::<*mut c_void, CgContextGetFontSmoothingStyle>(ptr) };
    Some(unsafe { get_style(NonNull::from(context).as_ptr().cast::<c_void>()) })
}

#[allow(clippy::too_many_arguments)]
fn rasterize(
    cached_font: &CachedCoreTextFont,
    colorspace: &CGColorSpace,
    scratch_pixels: &mut Vec<u8>,
    scratch_mask: &mut Vec<u8>,
    key: CacheKey,
    plan: GlyphSynthesisPlan,
    polarity: MaskPolarity,
    options: AppKitTextRasterOptions,
    #[cfg(test)] observed_smoothing_style: &std::cell::Cell<Option<libc::c_int>>,
) -> Option<RasterGlyphImage> {
    let mut glyph = key.glyph_id;
    // SAFETY: one live glyph, no per-glyph output array, count is one.
    let bounds = unsafe {
        cached_font.ct_font.bounding_rects_for_glyphs(
            CTFontOrientation::Horizontal,
            NonNull::from(&mut glyph),
            ptr::null_mut(),
            1,
        )
    };
    let x_offset = f64::from(key.x_bin.as_float());
    // Match the Swash placement path this replaces: a positive atlas y bin
    // shifts ink upwards, and Core Graphics y also increases upwards.
    let y_offset = f64::from(key.y_bin.as_float());
    if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
        return Some(RasterGlyphImage {
            left: 0,
            top: 0,
            width: 0,
            height: 0,
            data: Vec::new(),
            content: RasterContent::Mask,
            blend: super::types::GlyphCoverageBlend::Standard,
        });
    }
    let size = f64::from(f32::from_bits(key.font_size_bits));
    let (x0, y0, x1, y1) = (
        bounds.origin.x,
        bounds.origin.y,
        bounds.origin.x + bounds.size.width,
        bounds.origin.y + bounds.size.height,
    );
    // GNU `src/macfont.m:1317-1326`: transform glyph bounds under the oblique
    // shear `x' = x + 0.25 * y` (handling negative descenders cleanly).
    let (bx0, bx1) = match plan.slant {
        SlantTransform::Upright => (x0, x1),
        SlantTransform::Oblique => (
            x0 + SYNTHETIC_ITALIC_SHEAR * y0,
            x1 + SYNTHETIC_ITALIC_SHEAR * y1,
        ),
    };
    // GNU `src/macfont.m:112, 1327-1330, 3038`: `kCGTextFillStroke` expands ink
    // outward by half the stroke width (`synthetic_bold_factor * size / 2`).
    let stroke_width = match plan.bold {
        BoldSynthesis::None => 0.0,
        BoldSynthesis::Stroke => f64::from(SYNTHETIC_BOLD_FACTOR) * size,
    };
    let stroke_pad = (stroke_width * 0.5).ceil();
    // Leave room for native smoothing (plus half-stroke expansion) beyond the
    // mathematical outline bounds.
    let left = (bx0 + x_offset).floor() - 2.0 - stroke_pad;
    let bottom = (y0 + y_offset).floor() - 2.0 - stroke_pad;
    let right = (bx1 + x_offset).ceil() + 2.0 + stroke_pad;
    let top = (y1 + y_offset).ceil() + 2.0 + stroke_pad;
    let width = right - left;
    let height = top - bottom;
    if ![left, bottom, right, top, width, height]
        .iter()
        .all(|v| v.is_finite())
        || width <= 0.0
        || height <= 0.0
        || width > 8192.0
        || height > 8192.0
        || left < i32::MIN as f64
        || left > i32::MAX as f64
        || top < i32::MIN as f64
        || top > i32::MAX as f64
    {
        return None;
    }
    let width = width as usize;
    let height = height as usize;
    // A corrupt or oversized font metric must not turn one glyph into a
    // multi-hundred-megabyte allocation: 4 Mi pixels is 16 MiB of RGBA.
    let pixel_count = width.checked_mul(height)?;
    if pixel_count > 4 * 1024 * 1024 {
        return None;
    }
    // A filled background is required for Core Graphics font smoothing. The
    // background matches the polarity being measured; see `MaskPolarity`.
    let light_background = polarity == MaskPolarity::DarkOnLight;
    let byte_len = pixel_count.checked_mul(4)?;
    let fill = if light_background { 255u8 } else { 0u8 };
    scratch_pixels.resize(byte_len, fill);
    scratch_pixels[..byte_len].fill(fill);
    let pixels = &mut scratch_pixels[..byte_len];
    // An opaque RGB bitmap is required for Core Graphics to apply any
    // smoothing at all; alpha-only contexts silently disable it.
    // SAFETY: `pixels` owns `width * height * 4` writable bytes and outlives `context`.
    let context = unsafe {
        CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            width,
            height,
            8,
            width * 4,
            Some(colorspace),
            CGImageByteOrderInfo::Order32Big.0 | CGImageAlphaInfo::NoneSkipLast.0,
        )
    }?;
    CGContext::set_should_antialias(Some(&context), options.antialias == TextAntialias::On);
    // GNU draws on screen without touching these flags, so the window context
    // keeps its default smoothing, which is what this adapter must reproduce.
    CGContext::set_allows_font_smoothing(Some(&context), true);
    CGContext::set_should_smooth_fonts(Some(&context), true);
    if options.smoothing == FontSmoothing::Thin {
        apply_thin_font_smoothing(&context);
    }
    #[cfg(test)]
    observed_smoothing_style.set(query_cg_context_font_smoothing_style(&context));
    CGContext::set_allows_font_subpixel_positioning(Some(&context), true);
    CGContext::set_should_subpixel_position_fonts(Some(&context), true);
    CGContext::set_should_subpixel_quantize_fonts(Some(&context), false);
    let ink_rgb = if light_background { 0.0 } else { 1.0 };
    CGContext::set_rgb_fill_color(Some(&context), ink_rgb, ink_rgb, ink_rgb, 1.0);
    if matches!(plan.bold, BoldSynthesis::Stroke) {
        CGContext::set_text_drawing_mode(Some(&context), CGTextDrawingMode::FillStroke);
        CGContext::set_line_width(Some(&context), stroke_width);
        // Round joins cap every corner's outward stroke reach at `stroke_width * 0.5`,
        // matching `stroke_pad` (and GNU `src/macfont.m:1327-1332`'s `CGRectInset`)
        // so sharp glyph apexes cannot shoot a 10x miter spike past the bitmap edge.
        CGContext::set_line_join(Some(&context), CGLineJoin::Round);
        CGContext::set_rgb_stroke_color(Some(&context), ink_rgb, ink_rgb, ink_rgb, 1.0);
    }
    // Match GNU macfont's ordinary-outline drawing operation. The font size
    // already includes backing scale; do not scale the context a second time.
    // Place the glyph origin in `text_matrix.(tx, ty)` and draw at `(0, 0)` so
    // an oblique shear (`c = 0.25`) pivots around the glyph's own baseline
    // rather than shearing the bitmap translation offset.
    let shear = match plan.slant {
        SlantTransform::Upright => 0.0,
        SlantTransform::Oblique => SYNTHETIC_ITALIC_SHEAR,
    };
    CGContext::set_text_matrix(
        Some(&context),
        CGAffineTransform {
            a: 1.0,
            b: 0.0,
            c: shear,
            d: 1.0,
            tx: x_offset - left,
            ty: y_offset - bottom,
        },
    );
    CGContext::set_font(Some(&context), Some(&cached_font.cg_font));
    CGContext::set_font_size(Some(&context), size);
    let origin = CGPoint { x: 0.0, y: 0.0 };
    // SAFETY: both pointers address one live element for this synchronous call.
    unsafe { CGContext::show_glyphs_at_positions(Some(&context), &glyph, &origin, 1) };
    drop(context);
    // Bitmap rows are top-down. Collapse any OS-dependent channel differences
    // to grayscale instead of assuming a physical LCD component order.
    scratch_mask.clear();
    scratch_mask.reserve(pixel_count);
    let mut min_x = width;
    let mut min_y = height;
    let mut max_x = 0;
    let mut max_y = 0;
    for (index, p) in pixels.chunks_exact(4).enumerate() {
        let luminance = ((u16::from(p[0]) + u16::from(p[1]) + u16::from(p[2]) + 1) / 3) as u8;
        let coverage = if light_background {
            255 - luminance
        } else {
            luminance
        };
        scratch_mask.push(coverage);
        if coverage != 0 {
            let x = index % width;
            let y = index / width;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    if min_x == width {
        return Some(RasterGlyphImage {
            left: 0,
            top: 0,
            width: 0,
            height: 0,
            data: Vec::new(),
            content: RasterContent::Mask,
            blend: super::types::GlyphCoverageBlend::Standard,
        });
    }
    let ink_width = max_x - min_x + 1;
    let ink_height = max_y - min_y + 1;
    let mut ink = Vec::with_capacity(ink_width * ink_height);
    for y in min_y..=max_y {
        ink.extend_from_slice(&scratch_mask[y * width + min_x..y * width + max_x + 1]);
    }
    Some(RasterGlyphImage {
        left: left as i32 + min_x as i32,
        top: top as i32 - min_y as i32,
        width: ink_width as u32,
        height: ink_height as u32,
        data: ink,
        content: RasterContent::Mask,
        blend: super::types::GlyphCoverageBlend::Standard,
    })
}

#[cfg(test)]
#[path = "tests/macos_test.rs"]
mod tests;
