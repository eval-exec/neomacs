//! Image type support builtins.
//!
//! Provides stub/partial implementations of Emacs image builtins:
//! - `image-type-available-p` — check if image type is available
//! - `image-size` — return (WIDTH . HEIGHT) cons
//! - `image-mask-p` — check for mask support
//! - `put-image` / `insert-image` / `remove-images` — display stubs
//! - `image-flush` / `clear-image-cache` — cache management stubs
//! - `image-type` — extract type from image spec
//! - `display-images-p` / `image-transforms-p` — capability queries
//!
//! Image specs are property lists: (:type png :file "foo.png" :width 100 ...)

use crate::emacs_core::image_catalog::{
    AxisSize, EncodedBytes, FailedImageExtent, ImageAnimationInvalidation, ImageAnimationPolicy,
    ImageBaseUri, ImageColorContext, ImageDataSource, ImageFileName, ImageFrameIndex,
    ImageHeuristicMask, ImageInvalidation, ImageLoadIdentity, ImageMaskKind, ImageMaskPolicy,
    ImageResolveRequest, ImageResolveSource, ImageRotation, ImageScaleEnvironment,
    ImageScalePolicy, ImageSizeSpec, ImageSpecIdentity, ImageSyncResolution,
    image_scale_environment, numeric_image_scale,
};
use crate::emacs_core::image_catalog::{ImageDimension, ImageDimensionEnvironment};
#[cfg(test)]
use crate::window::DisplayFrameManagerExt;
use crate::window::FRAME_ID_BASE;
use neomacs_display_protocol::ImageColorSymbols;
use neomacs_display_protocol::image_diagnostic::{ImageDiagnosticSubject, ImageFormatName};
use neomacs_display_protocol::{ImageFaceFont, ImageFontContext};
use neovm_eval::emacs_core::eval::Context;
use neovm_value::display_vocab::ImageFilenameType;
pub use neovm_value::display_vocab::ImageType;
use neovm_value::error::LispCondition;
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::error::{expect_args, expect_args_range, expect_max_args, expect_min_args};
use neovm_value::intern::{WellKnown, intern};
use neovm_value::tagged::SymbolMode;
use neovm_value::value::*;
use strum::{EnumCount, EnumString, IntoStaticStr};

// ---------------------------------------------------------------------------
// Argument helpers
// ---------------------------------------------------------------------------

fn expect_frame_designator(_name: &str, value: &Value) -> Result<(), Flow> {
    match value.kind() {
        ValueKind::Nil => Ok(()),
        // No `Fixnum` arm -- an integer is not a frame; see `frame::builtin_framep`.
        ValueKind::Veclike(VecLikeType::Frame) if value.as_frame_id().unwrap() >= FRAME_ID_BASE => {
            Ok(())
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), *value],
        )),
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn integer_or_marker_p(value: &Value) -> bool {
    value.as_int().is_some() || value.is_marker()
}

// ---------------------------------------------------------------------------
// Property list helpers
// ---------------------------------------------------------------------------

/// Get a value from a property list by keyword.
/// The plist is a flat list: (:key1 val1 :key2 val2 ...).
#[cfg(test)]
fn plist_get(plist: &Value, key: &Value) -> Value {
    let mut cursor = *plist;
    loop {
        match cursor.kind() {
            ValueKind::Cons => {
                let pair_car = cursor.cons_car();
                let pair_cdr = cursor.cons_cdr();
                if eq_value(&pair_car, key) {
                    // Next element is the value.
                    match pair_cdr.kind() {
                        ValueKind::Cons => {
                            return pair_cdr.cons_car();
                        }
                        _ => return Value::NIL,
                    }
                }
                // Skip the value entry.
                match pair_cdr.kind() {
                    ValueKind::Cons => {
                        cursor = pair_cdr.cons_cdr();
                    }
                    _ => return Value::NIL,
                }
            }
            _ => return Value::NIL,
        }
    }
}

/// Exact image specification plist keys.
///
/// GNU `src/image.c:valid_image_p` and `image_spec_value` compare plist keys
/// with the keyword symbols such as `:type`, not with bare symbols like
/// `type`.  Keep this parser exact so invalid image specs don't become valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumCount, EnumString, IntoStaticStr)]
#[strum(prefix = ":", serialize_all = "kebab-case")]
pub enum ImageSpecKey {
    Type,
    File,
    Data,
    Width,
    MaxWidth,
    Height,
    MaxHeight,
    Scale,
    Foreground,
    Background,
    Ascent,
    Margin,
    Relief,
    Conversion,
    ColorSymbols,
    HeuristicMask,
    Index,
    Crop,
    Rotation,
    Matrix,
    TransformSmoothing,
    ColorAdjustment,
    Mask,
    Flip,
    Loader,
    PtWidth,
    PtHeight,
    BaseUri,
    Css,
    AnimateBuffer,
    AnimateTardiness,
    AnimatePosition,
    /// Neomacs extension: opt into computed animation for sources that
    /// have one (SVG SMIL). GNU has no such key — librsvg renders SVG
    /// statically — so its value is part of this port's documented
    /// divergence and of the spec's cache identity.
    Animation,
    Format,
}

/// Parse GNU's non-negative `:index` domain without narrowing an Emacs fixnum.
/// Decoders decide whether that frame exists; parsers only preserve intent.
pub fn image_frame_index_from_lisp(value: Value) -> Option<ImageFrameIndex> {
    value
        .as_fixnum()
        .and_then(|index| u64::try_from(index).ok())
        .map(ImageFrameIndex::new)
}

impl ImageSpecKey {
    pub fn from_lisp_value(value: Value) -> Option<Self> {
        let id = value.as_bare_symbol_id()?;
        id.to_raw()
            .checked_sub(FIRST_IMAGE_TABLE_ID)
            .and_then(|index| IMAGE_KEY_BY_SYMBOL.get(index as usize))
            .copied()
            .flatten()
            .or_else(|| {
                // This Neomacs extension has no GNU DEFSYM identity.
                (value.is_keyword(SymbolMode::Bare)
                    && value.as_bare_symbol_name() == Some(":animation"))
                .then_some(Self::Animation)
            })
    }

    pub fn from_keyword(name: &str) -> Option<Self> {
        name.strip_prefix(':')?.parse().ok()
    }

    pub fn keyword(self) -> &'static str {
        self.into()
    }

    pub fn value(self) -> Value {
        IMAGE_SYMBOL_BY_KEY[self as usize]
            .map(|symbol| Value::from_sym_id(symbol.id()))
            .unwrap_or_else(|| Value::keyword(self.keyword()))
    }

    pub fn is_value(self, value: Value) -> bool {
        Self::from_lisp_value(value) == Some(self)
    }
}

// GNU retains these QC objects even when Lisp uninterns or renames them.
// The pairs avoid coupling enum ordinals to the WellKnown table's order.
const IMAGE_PROPERTY_SYMBOLS: [(ImageSpecKey, WellKnown); ImageSpecKey::COUNT - 1] = [
    (ImageSpecKey::Type, WellKnown::KeywordType),
    (ImageSpecKey::File, WellKnown::KeywordFile),
    (ImageSpecKey::Data, WellKnown::KeywordData),
    (ImageSpecKey::Width, WellKnown::KeywordWidth),
    (ImageSpecKey::MaxWidth, WellKnown::KeywordMaxWidth),
    (ImageSpecKey::Height, WellKnown::KeywordHeight),
    (ImageSpecKey::MaxHeight, WellKnown::KeywordMaxHeight),
    (ImageSpecKey::Scale, WellKnown::KeywordScale),
    (ImageSpecKey::Foreground, WellKnown::KeywordForeground),
    (ImageSpecKey::Background, WellKnown::KeywordBackground),
    (ImageSpecKey::Ascent, WellKnown::KeywordAscent),
    (ImageSpecKey::Margin, WellKnown::KeywordMargin),
    (ImageSpecKey::Relief, WellKnown::KeywordRelief),
    (ImageSpecKey::Conversion, WellKnown::KeywordConversion),
    (ImageSpecKey::ColorSymbols, WellKnown::KeywordColorSymbols),
    (ImageSpecKey::HeuristicMask, WellKnown::KeywordHeuristicMask),
    (ImageSpecKey::Index, WellKnown::KeywordIndex),
    (ImageSpecKey::Crop, WellKnown::KeywordCrop),
    (ImageSpecKey::Rotation, WellKnown::KeywordRotation),
    (ImageSpecKey::Matrix, WellKnown::KeywordMatrix),
    (
        ImageSpecKey::TransformSmoothing,
        WellKnown::KeywordTransformSmoothing,
    ),
    (
        ImageSpecKey::ColorAdjustment,
        WellKnown::KeywordColorAdjustment,
    ),
    (ImageSpecKey::Mask, WellKnown::KeywordMask),
    (ImageSpecKey::Flip, WellKnown::KeywordFlip),
    (ImageSpecKey::Loader, WellKnown::KeywordLoader),
    (ImageSpecKey::PtWidth, WellKnown::KeywordPtWidth),
    (ImageSpecKey::PtHeight, WellKnown::KeywordPtHeight),
    (ImageSpecKey::BaseUri, WellKnown::KeywordBaseUri),
    (ImageSpecKey::Css, WellKnown::KeywordCss),
    (ImageSpecKey::AnimateBuffer, WellKnown::KeywordAnimateBuffer),
    (
        ImageSpecKey::AnimateTardiness,
        WellKnown::KeywordAnimateTardiness,
    ),
    (
        ImageSpecKey::AnimatePosition,
        WellKnown::KeywordAnimatePosition,
    ),
    (ImageSpecKey::Format, WellKnown::KeywordFormat),
];

// Fixed symbol IDs are contiguous, so classify a key without scanning all 33
// image properties for every pair. No current obarray lookup participates.
const FIRST_IMAGE_TABLE_ID: u32 = WellKnown::VARIANTS[0].id().to_raw();
const IMAGE_KEY_BY_SYMBOL: [Option<ImageSpecKey>; WellKnown::COUNT] = {
    let mut keys = [None; WellKnown::COUNT];
    let mut index = 0;
    while index < IMAGE_PROPERTY_SYMBOLS.len() {
        let (key, symbol) = IMAGE_PROPERTY_SYMBOLS[index];
        keys[(symbol.id().to_raw() - FIRST_IMAGE_TABLE_ID) as usize] = Some(key);
        index += 1;
    }
    keys
};
const IMAGE_SYMBOL_BY_KEY: [Option<WellKnown>; ImageSpecKey::COUNT] = {
    let mut symbols = [None; ImageSpecKey::COUNT];
    let mut index = 0;
    while index < IMAGE_PROPERTY_SYMBOLS.len() {
        let (key, symbol) = IMAGE_PROPERTY_SYMBOLS[index];
        symbols[key as usize] = Some(symbol);
        index += 1;
    }
    symbols
};

/// Select each image property symbol's first raw value, in specification order.
///
/// GNU's `image_spec_value` records presence before interpreting the value:
/// nil or an invalid value still shadows later occurrences.  Keep validation
/// on the original items: format-specific validators can reject duplicates.
pub fn image_spec_properties(items: &[Value]) -> impl Iterator<Item = (ImageSpecKey, Value)> + '_ {
    let mut seen = [false; ImageSpecKey::COUNT];
    items
        .get(1..)
        .unwrap_or_default()
        .chunks_exact(2)
        .filter_map(move |pair| {
            let key = ImageSpecKey::from_lisp_value(pair[0])?;
            if seen[key as usize] {
                return None;
            }
            seen[key as usize] = true;
            Some((key, pair[1]))
        })
}

/// Decode the mutually exclusive image source capability once for every image
/// consumer. A file source wins over in-memory data, and `:base-uri` has an
/// effect only when paired with `:data`; this prevents layout and image
/// builtins from constructing different catalog keys for the same Lisp spec.
pub fn image_resolve_source_from_items(items: &[Value]) -> Option<ImageResolveSource> {
    let mut file_source = None;
    let mut data_source = None;
    let mut base_uri = None;
    for (key, value) in image_spec_properties(items) {
        match key {
            ImageSpecKey::File => {
                file_source = value.as_lisp_string().map(ImageFileName::from);
            }
            ImageSpecKey::Data => {
                // The Lisp string's bytes are materialized once, here, and every
                // consumer of this request — the catalog's key, the load command,
                // the decode job — carries a handle to that one buffer rather
                // than a copy of it.
                data_source = value
                    .as_lisp_string()
                    .map(|data| EncodedBytes::new(data.as_bytes().to_vec()));
            }
            ImageSpecKey::BaseUri => {
                base_uri = value.as_lisp_string().map(ImageBaseUri::from);
            }
            _ => {}
        }
    }
    match (file_source, data_source, base_uri) {
        (Some(path), _, _) => Some(ImageResolveSource::File(path)),
        (None, Some(data), Some(base_uri)) => {
            Some(ImageResolveSource::Data(ImageDataSource::WithBaseUri {
                data,
                base_uri,
            }))
        }
        (None, Some(data), None) => Some(ImageResolveSource::Data(ImageDataSource::Isolated(data))),
        (None, None, _) => None,
    }
}

/// AREA argument accepted by GNU `put-image` and `insert-image`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
enum ImageArea {
    LeftMargin,
    RightMargin,
}

impl ImageArea {
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    fn from_symbol_value(value: Value) -> Option<Self> {
        value.as_bare_symbol_name()?.parse().ok()
    }
}

/// The Neomacs counterpart of GNU's `syms_of_image` (`src/image.c:13024`).
///
/// GNU compiles `syms_of_image` under `#ifdef HAVE_WINDOW_SYSTEM`
/// (`src/emacs.c:2364-2366`), which every window-system build satisfies, and
/// `lisp/cus-start.el` probes the same fact with `(fboundp 'x-create-frame)` --
/// the test `lisp/loadup.el` also uses to decide whether to preload `image.el`.
/// Neomacs answers `t` to it, so these variables must exist here, and with
/// GNU's initializers: a `DEFVAR_LISP` supplies the value and the
/// `declared_special` bit in one statement, so a bound-but-not-special
/// placeholder is a state GNU cannot be in.

/// Check whether a symbol name represents a supported image type.
#[doc(hidden)]
pub fn is_supported_image_type(name: &str) -> bool {
    ImageType::from_symbol_name(name).is_some()
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn normalize_image_type_name(name: &str) -> Option<&'static str> {
    ImageFilenameType::from_file_extension(name).map(ImageFilenameType::name)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn validate_image_area(area: Value) -> Result<(), Flow> {
    if area.is_nil() || ImageArea::from_symbol_value(area).is_some() {
        return Ok(());
    }
    let rendered = neovm_eval::emacs_core::print::print_value(&area);
    Err(signal(
        "error",
        vec![Value::string(format!("Invalid area {rendered}"))],
    ))
}

/// What GNU calls an image specification when it reports a failure on it.
///
/// Both parsers of an image specification — this one, which builds the
/// evaluator's resolve request, and the layout engine's display-spec parser —
/// describe the same image, and GNU words a failure from facts about the
/// request rather than about the bytes. One function for those facts is what
/// keeps the two from naming the same image differently in *Messages*.
///
/// The type is GNU's `image_spec_value (spec, QCtype, NULL)` under the name the
/// loaders spell it with. The subject follows GNU's own split: an image with a
/// `:file` is named by that file, and an image with only `:data` is named by
/// the whole printed specification, because it has no file to report
/// (`src/image.c:8285`, `:8302`, `:8323`).
#[must_use]
pub fn image_load_identity(spec: &Value, items: &[Value]) -> ImageLoadIdentity {
    let mut format = None;
    let mut file = None;
    for (key, value) in image_spec_properties(items) {
        match key {
            ImageSpecKey::Type => {
                format = value
                    .as_bare_symbol_name()
                    .map(ImageFormatName::from_lisp_type);
            }
            ImageSpecKey::File => file = value.as_utf8_str().map(str::to_owned),
            _ => {}
        }
    }
    let subject = match file {
        // The native loader names the specification even when it has a file
        // (`src/nsimage.m:178`).
        Some(path) if format != Some(ImageFormatName::Heic) => ImageDiagnosticSubject::File(path),
        // GNU reaches the specification through `%s`, which is `princ`: the
        // strings inside it lose their quotes (`:data x`, not `:data "x"`).
        _ => ImageDiagnosticSubject::Spec(neovm_eval::emacs_core::print::print_value_with_options(
            spec,
            neovm_eval::emacs_core::print::PrintOptions::princ(),
        )),
    };
    ImageLoadIdentity::new(
        format.unwrap_or_else(|| ImageFormatName::Other(String::new())),
        subject,
    )
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn infer_image_type_from_filename(path: &str) -> Option<&'static str> {
    ImageFilenameType::from_file_name(path).map(ImageFilenameType::name)
}

fn parse_image_dimension(value: Value, dimensions: ImageDimensionEnvironment) -> Option<u32> {
    ImageDimension::from_lisp(value).map(|dimension| dimension.resolve(dimensions))
}

/// GNU image margins around the decoded bitmap (`:margin` / `:relief`).
///
/// `Fimage_size` reports `width + 2*hmargin` and `height + 2*vmargin`
/// (`src/image.c`). Relief magnitude is added into both margins.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ImageSpecMargins {
    hmargin: i64,
    vmargin: i64,
}

impl ImageSpecMargins {
    /// Parse `:margin` and `:relief` from an image SPEC plist (GNU rules).
    fn from_image_spec(spec: &Value) -> Self {
        let Some(items) = list_to_vec(spec) else {
            return Self::default();
        };
        let mut hmargin = 0i64;
        let mut vmargin = 0i64;
        let mut relief = 0i64;
        for (key, value) in image_spec_properties(&items) {
            match key {
                ImageSpecKey::Margin => {
                    if let Some(n) = value.as_int() {
                        let n = n.max(0);
                        hmargin = n;
                        vmargin = n;
                    } else if value.is_cons() {
                        // (H . V) or (H V)
                        let car = value.cons_car();
                        let cdr = value.cons_cdr();
                        if let Some(h) = car.as_int() {
                            hmargin = h.max(0);
                        }
                        if cdr.is_cons() {
                            if let Some(v) = cdr.cons_car().as_int() {
                                vmargin = v.max(0);
                            }
                        } else if let Some(v) = cdr.as_int() {
                            vmargin = v.max(0);
                        }
                    }
                }
                ImageSpecKey::Relief => {
                    if let Some(n) = value.as_int() {
                        relief = n;
                    }
                }
                _ => {}
            }
        }
        // GNU: hmargin/vmargin += abs(relief)
        let relief_abs = relief.unsigned_abs() as i64;
        Self {
            hmargin: hmargin.saturating_add(relief_abs),
            vmargin: vmargin.saturating_add(relief_abs),
        }
    }

    fn add_to_pixel_size(self, width: i64, height: i64) -> (i64, i64) {
        (
            width.saturating_add(self.hmargin.saturating_mul(2)),
            height.saturating_add(self.vmargin.saturating_mul(2)),
        )
    }
}

/// GNU `img->hmargin` / `img->vmargin` for an image SPEC: the margin ONE SIDE
/// of the bitmap occupies (`:margin` / `:relief`, the latter by its magnitude).
///
/// Redisplay's glyph arithmetic adds one of these on each side it reaches
/// (`produce_image_glyph`, src/xdisp.c:32463-32470), so a consumer that wants
/// the whole glyph adds twice the value; `Fimage_size` does the same.
pub(crate) fn image_spec_margins(spec: &Value) -> (f32, f32) {
    let margins = ImageSpecMargins::from_image_spec(spec);
    (margins.hmargin as f32, margins.vmargin as f32)
}

/// GNU's `img->ascent` policy for an image SPEC
/// (`src/image.c:3592-3596`, `image_ascent` at `src/image.c:1887-1924`).
///
/// `:ascent N` is a percentage of the image's height, `:ascent center` centres
/// the image on the text baseline with `image_ascent`'s font-metric bias, and
/// anything else keeps `DEFAULT_IMAGE_ASCENT` (50, src/dispextern.h:3311).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ImageAscentPolicy {
    Percent(f32),
    Center,
}

impl ImageAscentPolicy {
    /// The ascent in pixels of an image whose ascent box is `height` pixels,
    /// against a face font whose cell splits into `text_ascent` / `text_descent`.
    ///
    /// `height` is what GNU's `image_ascent` calls `height`: the glyph height
    /// plus its vertical margin where the image touches the cell edge.
    pub(crate) fn resolve(self, height: f32, text_ascent: f32, text_descent: f32) -> f32 {
        match self {
            Self::Percent(percent) => height * (percent / 100.0),
            // GNU errs upward when the image cannot be centred exactly: a
            // typical font is top-heavy, so the placement should be too.
            Self::Center => ((height + text_ascent - text_descent + 1.0) / 2.0).floor(),
        }
    }
}

/// Read `:ascent` off an image SPEC.
///
/// The accepted range deliberately matches the renderer's parser
/// (`neomacs-layout-engine/src/display_spec.rs::parse_image_ascent`): a
/// measurement that accepted a percentage the renderer rejects would report a
/// row height no redisplay ever produces.  GNU accepts any fixnum there and
/// multiplies by it, so an out-of-range `:ascent` is the one case where a
/// measurement of an out-of-range spec differs from GNU's.
pub(crate) fn image_spec_ascent(spec: &Value) -> ImageAscentPolicy {
    let Some(items) = list_to_vec(spec) else {
        return ImageAscentPolicy::Percent(50.0);
    };
    for (key, value) in image_spec_properties(&items) {
        if key == ImageSpecKey::Ascent {
            if value.is_bare_symbol_named("center") {
                return ImageAscentPolicy::Center;
            }
            if let Some(percent) = value.as_int().map(|percent| percent as f32)
                && percent.is_finite()
                && (0.0..=100.0).contains(&percent)
            {
                return ImageAscentPolicy::Percent(percent);
            }
        }
    }
    ImageAscentPolicy::Percent(50.0)
}

/// Compute GNU `lookup_image`'s failed-load geometry (`src/image.c:3573-3583`,
/// `src/dispextern.h:3295-3296`) once from a parsed image specification: the
/// first raw `:width` / `:height` value, using it only when it is a fixnum
/// (matching `image_spec_value`, `src/image.c:1629-1652`), falling back to 30×30. Shared by the evaluator's
/// `image_resolve_request_from_spec` and the layout engine's
/// `parse_display_image_layout`.
#[must_use]
pub fn failed_image_extent_from_items(items: &[Value]) -> FailedImageExtent {
    let mut width_val: Option<Value> = None;
    let mut height_val: Option<Value> = None;
    for (key, value) in image_spec_properties(items) {
        match key {
            ImageSpecKey::Width => {
                width_val = Some(value);
            }
            ImageSpecKey::Height => {
                height_val = Some(value);
            }
            _ => {}
        }
    }
    let width = width_val
        .and_then(|value| value.as_fixnum())
        .map_or(FailedImageExtent::DEFAULT_WIDTH, |n| n as i32);
    let height = height_val
        .and_then(|value| value.as_fixnum())
        .map_or(FailedImageExtent::DEFAULT_HEIGHT, |n| n as i32);
    FailedImageExtent::new(width, height)
}

pub(crate) fn image_resolve_request_from_spec_with_platform(
    spec: &Value,
    environment: ImageScaleEnvironment,
    default_colors: (u32, u32),
    font: ImageFaceFont,
    platform_colors: &std::sync::Arc<neomacs_display_protocol::PlatformColorMap>,
) -> Option<ImageResolveRequest> {
    image_resolve_request_with_context(
        spec,
        environment,
        default_colors,
        ImageFontContext::Face(font),
        platform_colors,
    )
}

/// Populate `request.file_plan` / `request.encoded_base_uri` through GNU
/// `ENCODE_FILE` (`file-name-coding-system`) only when `request` needs
/// materialization (i.e. has a `:file` or `:base-uri` and is not already cached
/// in the host image catalog, matching GNU `search_image_cache` running before
/// `image_find_image_fd`).
///
/// Returns `Ok(true)` when `ENCODE_FILE` actually ran (and therefore may have
/// executed Lisp coding-system hooks), or `Ok(false)` when skipped.
pub(crate) fn populate_encoded_image_paths_if_uncached(
    eval: &mut Context,
    request: &mut ImageResolveRequest,
    live_roots: &[Value],
) -> Result<bool, Flow> {
    if matches!(
        request.source,
        ImageResolveSource::Data(ImageDataSource::Isolated(_))
    ) {
        return Ok(false);
    }
    if eval.image_host_has_cached_entry(request)? {
        return Ok(false);
    }
    let mut roots = neovm_eval::emacs_core::eval::data::file_coding::FileCodingRoots::enter(eval);
    roots.root_slice(live_roots);
    super::image_path::populate_encoded_image_paths_in_context(roots.context(), request)?;
    Ok(true)
}

/// Build an [`ImageResolveRequest`] and encode its `:file` / `:base-uri`
/// through GNU `ENCODE_FILE` (`file-name-coding-system`) on a cache miss while
/// rooting `spec` and `live_roots` across any Lisp coding-system hooks.
pub(crate) fn image_resolve_request_from_spec_in_context(
    eval: &mut Context,
    spec: &Value,
    live_roots: &[Value],
    environment: ImageScaleEnvironment,
    default_colors: (u32, u32),
    font: ImageFaceFont,
    platform_colors: &std::sync::Arc<neomacs_display_protocol::PlatformColorMap>,
) -> Result<Option<ImageResolveRequest>, Flow> {
    let Some(mut request) = image_resolve_request_from_spec_with_platform(
        spec,
        environment,
        default_colors,
        font,
        platform_colors,
    ) else {
        return Ok(None);
    };
    let mut all_roots = Vec::with_capacity(live_roots.len() + 1);
    all_roots.push(*spec);
    all_roots.extend_from_slice(live_roots);
    let _ = populate_encoded_image_paths_if_uncached(eval, &mut request, &all_roots)?;
    Ok(Some(request))
}

/// Descriptor-only unit fixtures explicitly have no editor face/font service.
#[cfg(test)]
fn standalone_image_resolve_request_from_spec(
    spec: &Value,
    environment: ImageScaleEnvironment,
    default_colors: (u32, u32),
) -> Option<ImageResolveRequest> {
    image_resolve_request_with_context(
        spec,
        environment,
        default_colors,
        ImageFontContext::Standalone,
        &neomacs_display_protocol::PlatformColorMap::empty_arc(),
    )
}

fn image_resolve_request_with_context(
    spec: &Value,
    environment: ImageScaleEnvironment,
    default_colors: (u32, u32),
    font: ImageFontContext,
    platform_colors: &std::sync::Arc<neomacs_display_protocol::PlatformColorMap>,
) -> Option<ImageResolveRequest> {
    // Editor callers carry an opened face. Descriptor-only standalone tests keep
    // their explicit environment; only `em` changes for a certified editor face.
    let dimensions = font
        .face()
        .map_or(environment.dimensions(), |(pixel_size, _)| {
            environment.dimensions().with_font_size(pixel_size)
        });
    let items = list_to_vec(spec)?;
    if items.first()?.as_bare_symbol_name() != Some("image") {
        return None;
    }

    let source = image_resolve_source_from_items(&items)?;
    // Built before `spec` is consumed into its opaque cache identity: GNU's
    // `:data` diagnostic prints the specification, and this is the last point
    // that still owns one.
    let identity = image_load_identity(spec, &items);

    let spec = ImageSpecIdentity::from_lisp_spec(spec)?;
    // GNU keeps these four apart: `:width`/`:height` are targets that override
    // their `:max-` counterpart, `:max-width`/`:max-height` are clamps.
    let (mut width, mut max_width) = (None, None);
    let (mut height, mut max_height) = (None, None);
    let mut rotation = ImageRotation::None;
    let mut frame = ImageFrameIndex::default();
    let mut animation = ImageAnimationPolicy::disabled();
    // Absent `:scale` is NOT `:scale default` — see ImageScalePolicy.
    let mut scale = ImageScalePolicy::Unspecified;
    let mut fg_color = default_colors.0;
    let mut bg_color = default_colors.1;
    let mut specified_bg = None;

    for (key, value) in image_spec_properties(&items) {
        match key {
            ImageSpecKey::File | ImageSpecKey::Data | ImageSpecKey::BaseUri => {}
            ImageSpecKey::Rotation => {
                // GNU signals `Invalid image ':rotation' parameter` for a
                // non-number and leaves the image upright (src/image.c:2921).
                rotation = value
                    .as_number_f64()
                    .map(ImageRotation::from_degrees)
                    .unwrap_or(ImageRotation::None);
            }
            ImageSpecKey::Index => {
                if let Some(index) = image_frame_index_from_lisp(value) {
                    frame = index;
                }
            }
            ImageSpecKey::Animation => {
                animation = if value.is_bare_symbol_named("t") {
                    ImageAnimationPolicy::enabled(None)
                } else if let Some(fps) = value.as_int()
                    && u32::try_from(fps).is_ok_and(|fps| fps > 0)
                {
                    ImageAnimationPolicy::enabled(u32::try_from(fps).ok())
                } else {
                    ImageAnimationPolicy::disabled()
                };
            }
            ImageSpecKey::Width => width = parse_image_dimension(value, dimensions),
            ImageSpecKey::MaxWidth => max_width = parse_image_dimension(value, dimensions),
            ImageSpecKey::Height => height = parse_image_dimension(value, dimensions),
            ImageSpecKey::MaxHeight => max_height = parse_image_dimension(value, dimensions),
            ImageSpecKey::Scale if value.is_bare_symbol_named("default") => {
                scale = ImageScalePolicy::Default;
            }
            ImageSpecKey::Scale => {
                scale = numeric_image_scale(value)
                    .map(ImageScalePolicy::Explicit)
                    .unwrap_or(scale);
            }
            ImageSpecKey::Foreground => {
                if let Some(pixel) = value
                    .as_lisp_string()
                    .and_then(|name| {
                        crate::face::Color::parse_with_platform(
                            name.as_utf8_str()?,
                            platform_colors,
                        )
                    })
                    .map(|c| ((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32)
                {
                    fg_color = pixel;
                }
            }
            ImageSpecKey::Background => {
                if let Some(pixel) = value
                    .as_lisp_string()
                    .and_then(|name| {
                        crate::face::Color::parse_with_platform(
                            name.as_utf8_str()?,
                            platform_colors,
                        )
                    })
                    .map(|c| ((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32)
                {
                    bg_color = pixel;
                    specified_bg = Some(pixel);
                }
            }
            _ => {}
        }
    }

    let mut colors = ImageColorContext::from_pixels(fg_color, bg_color)
        .with_frame_foreground(default_colors.0)
        .with_frame_background(default_colors.1);
    if let Some(pixel) = specified_bg {
        colors = colors.with_specified_background(pixel);
    }

    Some(ImageResolveRequest {
        font,
        spec,
        source,
        // GNU looks each key up independently, so precedence is by key rather
        // than by plist order.
        size: ImageSizeSpec::new(
            AxisSize::resolve(width, max_width),
            AxisSize::resolve(height, max_height),
        ),
        rotation,
        animation,
        // GNU keys the image cache on the face's colors, and `Fimage_size`
        // resolves through `DEFAULT_FACE_ID` (image.c `lookup_image`). Using
        // zeros here gave the same spec a different key than the one layout
        // builds from the resolved face, so every measured image decoded twice.
        colors,
        color_symbols: image_color_symbols_from_items(&items),
        platform_colors: std::sync::Arc::clone(platform_colors),
        mask: image_mask_policy_from_items(&items),
        frame,
        realization: environment.resolve(scale),
        identity,
        failed_extent: failed_image_extent_from_items(&items),
        file_plan: None,
        encoded_base_uri: None,
    })
}

fn image_mask_rgb16(value: Value) -> Option<[u16; 3]> {
    let components = list_to_vec(&value)?;
    let [red, green, blue] = components.as_slice() else {
        return None;
    };
    let component = |value: &Value| {
        value
            .as_fixnum()
            .filter(|value| *value >= 0)
            .map(|value| (value as u64 & u64::from(u16::MAX)) as u16)
    };
    Some([component(red)?, component(green)?, component(blue)?])
}

fn heuristic_mask_argument(value: Value) -> Option<ImageHeuristicMask> {
    if value.is_bare_symbol_named("heuristic") {
        return Some(ImageHeuristicMask::FourCorners);
    }
    if !value.is_cons() || !value.cons_car().is_bare_symbol_named("heuristic") {
        return None;
    }
    let tail = value.cons_cdr();
    let background = if tail.is_cons() {
        tail.cons_car()
    } else {
        tail
    };
    Some(
        image_mask_rgb16(background)
            .map(ImageHeuristicMask::Rgb16)
            .unwrap_or(ImageHeuristicMask::FourCorners),
    )
}

/// Reduce GNU's open Lisp `:mask` and legacy `:heuristic-mask` values to the
/// complete postprocessing policy understood by image decoders.
pub fn image_mask_policy_from_items(items: &[Value]) -> ImageMaskPolicy {
    let mut heuristic_mask = None;
    let mut mask = None;
    for (key, value) in image_spec_properties(items) {
        match key {
            ImageSpecKey::HeuristicMask => {
                heuristic_mask = Some(value);
            }
            ImageSpecKey::Mask => {
                mask = Some(value);
            }
            _ => {}
        }
    }

    if let Some(how) = heuristic_mask.filter(|value| !value.is_nil()) {
        return ImageMaskPolicy::Heuristic(
            image_mask_rgb16(how)
                .map(ImageHeuristicMask::Rgb16)
                .unwrap_or(ImageHeuristicMask::FourCorners),
        );
    }
    match mask {
        Some(value) if value.is_nil() => ImageMaskPolicy::Suppress,
        Some(value) => heuristic_mask_argument(value)
            .map(ImageMaskPolicy::Heuristic)
            .unwrap_or(ImageMaskPolicy::Preserve),
        None => ImageMaskPolicy::Preserve,
    }
}

pub(crate) fn image_scale_environment_for_frame(
    eval: &Context,
    frame_arg: Option<&Value>,
) -> Option<ImageScaleEnvironment> {
    let frame = image_frame_for_arg(eval, frame_arg)?;
    Some(image_scale_environment(
        frame,
        eval.variables(),
        eval.edit.buffers.current_buffer(),
    ))
}

/// GNU lookup_image uses the target frame's unremapped DEFAULT_FACE_ID.
pub(crate) fn image_font_context(
    eval: &Context,
    frame: &crate::window::Frame,
) -> Result<ImageFaceFont, Flow> {
    let face = super::xfaces::FrameFaceView::new(eval, frame.id, false)
        .resolve_default(&crate::face::FaceRemapping::new());
    // An unspecified family follows the same primary-family policy as row fonts.
    let family = face
        .family_runtime_string_shared()
        .filter(|family| !family.is_empty())
        .unwrap_or_else(neomacs_display_protocol::face::default_font_family);
    match ImageFontContext::from_face(frame.font_pixel_size, family) {
        Some(ImageFontContext::Face(font)) => Ok(font),
        // A live image API may not substitute standalone SVG defaults for an unopened font.
        _ => Err(signal(
            "error",
            vec![Value::string("Default image face has no opened font size")],
        )),
    }
}

pub(crate) fn image_font_context_for_frame(
    eval: &Context,
    frame_arg: Option<&Value>,
) -> Result<ImageFaceFont, Flow> {
    let frame = image_frame_for_arg(eval, frame_arg).ok_or_else(|| {
        signal(
            "error",
            vec![Value::string("Window system frame should be used")],
        )
    })?;
    image_font_context(eval, frame)
}

/// Resolve FRAME (or the selected frame) for image builtins.
fn image_frame_for_arg<'a>(
    eval: &'a Context,
    frame_arg: Option<&Value>,
) -> Option<&'a crate::window::Frame> {
    if let Some(frame_arg) = frame_arg.filter(|value| !value.is_nil()) {
        let frame_id = match frame_arg.kind() {
            // No `Fixnum` arm -- an integer is not a frame; see `frame::builtin_framep`.
            ValueKind::Veclike(VecLikeType::Frame) => {
                crate::window::FrameId(frame_arg.as_frame_id()?)
            }
            _ => return None,
        };
        eval.frame_manager().get(frame_id)
    } else {
        eval.frame_manager().selected_frame()
    }
}

/// Canonical character cell size in pixels for FRAME, matching
/// `frame-char-width` / `frame-char-height` (GNU `FRAME_COLUMN_WIDTH` /
/// `FRAME_LINE_HEIGHT` used by `Fimage_size`).
fn image_frame_char_cell_pixels(eval: &Context, frame_arg: Option<&Value>) -> Option<(f64, f64)> {
    let frame = image_frame_for_arg(eval, frame_arg)?;
    // Same truncation as `builtin_frame_char_width` / `builtin_frame_char_height`.
    let column_width = (frame.char_width as i64).max(1) as f64;
    let line_height = (frame.char_height as i64).max(1) as f64;
    Some((column_width, line_height))
}

/// GNU `xpm_valid_color_symbols_p` (`src/image.c:5720-5733`):
/// `nil` or a proper list of `(STRING . STRING)` conses.
fn xpm_valid_color_symbols_p(value: Value) -> bool {
    let Some(entries) = list_to_vec(&value) else {
        return false;
    };
    entries
        .into_iter()
        .all(|sym| sym.is_cons() && sym.cons_car().is_string() && sym.cons_cdr().is_string())
}

/// Extract the first `:color-symbols` alist from an XPM image specification's
/// items (GNU `image_spec_value (img->spec, QCcolor_symbols, NULL)`,
/// `src/image.c:6432, 6488-6502`).
pub fn image_color_symbols_from_items(items: &[Value]) -> ImageColorSymbols {
    let mut is_xpm = false;
    let mut color_symbols = None;
    for (key, value) in image_spec_properties(items) {
        match key {
            ImageSpecKey::Type => is_xpm = value.is_bare_symbol_named("xpm"),
            ImageSpecKey::ColorSymbols => color_symbols = Some(value),
            _ => {}
        }
    }
    if !is_xpm {
        return ImageColorSymbols::empty();
    }
    let Some(value) = color_symbols else {
        return ImageColorSymbols::empty();
    };
    let Some(list_entries) = list_to_vec(&value) else {
        return ImageColorSymbols::empty();
    };
    let mut entries = Vec::with_capacity(list_entries.len());
    for sym in list_entries {
        if sym.is_cons()
            && let Some(name) = sym.cons_car().as_utf8_str()
            && sym.cons_cdr().is_string()
        {
            // Preserve entries with non-UTF-8 string cdrs as an empty
            // unresolvable color so they still shadow later alist
            // entries for the same symbol name (GNU `Fassoc`,
            // `src/image.c:6488-6513`).
            let color = sym.cons_cdr().as_utf8_str().unwrap_or("");
            entries.push((name.to_owned(), color.to_owned()));
        }
    }
    ImageColorSymbols::from_entries(entries)
}

/// Raw format validation recognizes key spellings, including uninterned
/// namesakes. Generic sizing keys outside each table may still repeat.
fn image_validation_keywords(kind: ImageType) -> &'static [&'static str] {
    match kind {
        // GNU image.c:11699, svg_format.
        ImageType::Svg => &[
            ":type",
            ":data",
            ":file",
            ":base-uri",
            ":css",
            ":ascent",
            ":margin",
            ":relief",
            ":conversion",
            ":heuristic-mask",
            ":mask",
            ":foreground",
            ":background",
        ],
        // GNU image.c:10388, webp_format.
        ImageType::Webp => &[
            ":type",
            ":data",
            ":file",
            ":ascent",
            ":margin",
            ":relief",
            ":conversion",
            ":heuristic-mask",
            ":mask",
            ":index",
            ":background",
        ],
        // GNU image.c:7904, native_image_format.
        #[cfg(target_os = "macos")]
        ImageType::Heic => &[
            ":type",
            ":data",
            ":file",
            ":ascent",
            ":margin",
            ":relief",
            ":conversion",
            ":heuristic-mask",
            ":mask",
            ":background",
            ":index",
        ],
        // GNU image.c:7985, png_format.
        ImageType::Png => &[
            ":type",
            ":data",
            ":file",
            ":ascent",
            ":margin",
            ":relief",
            ":conversion",
            ":heuristic-mask",
            ":mask",
            ":background",
        ],
        // GNU image.c:9653, gif_format.
        ImageType::Gif => &[
            ":type",
            ":data",
            ":file",
            ":ascent",
            ":margin",
            ":relief",
            ":conversion",
            ":heuristic-mask",
            ":mask",
            ":index",
            ":background",
        ],
        // GNU image.c:9217, tiff_format.
        ImageType::Tiff => &[
            ":type",
            ":data",
            ":file",
            ":ascent",
            ":margin",
            ":relief",
            ":conversions",
            ":heuristic-mask",
            ":mask",
            ":background",
            ":index",
        ],
        // GNU image.c:8649, jpeg_format.
        ImageType::Jpeg => &[
            ":type",
            ":data",
            ":file",
            ":ascent",
            ":margin",
            ":relief",
            ":conversions",
            ":heuristic-mask",
            ":mask",
            ":background",
        ],
        // GNU image.c:5477, xpm_format.
        ImageType::Xpm => &[
            ":type",
            ":file",
            ":data",
            ":ascent",
            ":margin",
            ":relief",
            ":conversion",
            ":heuristic-mask",
            ":mask",
            ":color-symbols",
            ":background",
        ],
        // GNU image.c:4614, xbm_format.
        ImageType::Xbm => &[
            ":type",
            ":file",
            ":width",
            ":height",
            ":stride",
            ":data",
            ":foreground",
            ":background",
            ":ascent",
            ":margin",
            ":relief",
            ":conversion",
            ":heuristic-mask",
            ":mask",
            ":data-width",
            ":data-height",
        ],
        // GNU image.c:7502, pbm_format.
        ImageType::Pbm => &[
            ":type",
            ":file",
            ":data",
            ":ascent",
            ":margin",
            ":relief",
            ":conversion",
            ":heuristic-mask",
            ":mask",
            ":foreground",
            ":background",
        ],
    }
}

/// Validate image shape and raw format-key multiplicity independently of
/// property selection. GNU valid_image_p selects the first EQ QCtype; its
/// parse_image_spec then recognizes validation names with strcmp.
pub fn is_image_spec(value: &Value) -> bool {
    let Some(items) = list_to_vec(value) else {
        return false;
    };
    if items.first().copied().and_then(Value::as_bare_symbol_name) != Some("image")
        || items.len() % 2 != 1
    {
        return false;
    }
    let Some((_, type_value)) =
        image_spec_properties(&items).find(|(key, _)| *key == ImageSpecKey::Type)
    else {
        return false;
    };
    let Some(kind) = type_value
        .as_bare_symbol_name()
        .and_then(ImageType::from_symbol_name)
    else {
        return false;
    };
    let recognized = image_validation_keywords(kind);
    let mut seen = [false; 16]; // XBM has the largest supported table.
    let mut file = None;
    let mut data = None;
    for pair in items[1..].chunks_exact(2) {
        // GNU checks SYMBOLP independently of interpreting the name bytes.
        // Unknown symbols may have non-UTF-8 names; strcmp recognizes only
        // the prefix before the first NUL, even for an uninterned namesake.
        let Some(name) = pair[0].as_bare_symbol_lisp_string() else {
            return false;
        };
        let bytes = name.as_bytes();
        let prefix = &bytes[..bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(bytes.len())];
        let value = pair[1];
        let Some(index) = recognized
            .iter()
            .position(|candidate| candidate.as_bytes() == prefix)
        else {
            continue;
        };
        if seen[index] {
            return false;
        }
        seen[index] = true;
        match recognized[index] {
            ":file" => file = Some(value.is_string()),
            ":data" => data = Some(value.is_string()),
            ":color-symbols" if kind == ImageType::Xpm && !xpm_valid_color_symbols_p(value) => {
                return false;
            }
            _ => {}
        }
    }
    matches!((file, data), (Some(true), None) | (None, Some(true)))
}

/// Extract the plist portion of an image spec.
/// If the spec starts with `image`, skip that first element.
#[cfg(test)]
fn image_spec_plist(spec: &Value) -> Value {
    let items = match list_to_vec(spec) {
        Some(v) => v,
        None => return Value::NIL,
    };
    if items.is_empty() {
        return Value::NIL;
    }
    if items[0].as_bare_symbol_name() == Some("image") {
        // Plist is everything after the `image` symbol.
        return Value::list(items[1..].to_vec());
    }
    // Already a bare plist.
    *spec
}

// ---------------------------------------------------------------------------
// Pure builtins
// ---------------------------------------------------------------------------

/// (image-type-available-p TYPE) -> t or nil
///
/// Return t if image type TYPE is available in this Emacs instance.
/// Supported types: png, jpeg, gif, svg, webp, xpm, xbm, pbm, tiff, bmp.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_image_type_available_p(args: &[Value]) -> EvalResult {
    expect_args("image-type-available-p", &args, 1)?;
    let type_name = match args[0].as_bare_symbol_name() {
        Some(name) => name.to_string(),
        None => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), args[0]],
            ));
        }
    };
    Ok(Value::bool_val(is_supported_image_type(&type_name)))
}

/// (image-size SPEC &optional PIXELS FRAME) -> (WIDTH . HEIGHT)
///
/// Batch/no-window semantics:
/// - invalid SPEC -> `(error "Invalid image specification")`
/// - valid SPEC in batch -> `(error "Window system frame should be used")`
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_image_size(args: &[Value]) -> EvalResult {
    expect_min_args("image-size", &args, 1)?;
    expect_max_args("image-size", &args, 3)?;

    if !is_image_spec(&args[0]) {
        return Err(signal(
            "error",
            vec![Value::string("Invalid image specification")],
        ));
    }
    Err(signal(
        "error",
        vec![Value::string("Window system frame should be used")],
    ))
}

/// `(image-size SPEC &optional PIXELS FRAME)` → `(WIDTH . HEIGHT)`.
///
/// Mirrors GNU `Fimage_size` (`src/image.c:1655-1689`): after resolving the
/// image on FRAME, return pixel size as fixnums when PIXELS is non-nil;
/// otherwise return size in canonical character units as floats
/// (`width / FRAME_COLUMN_WIDTH`, `height / FRAME_LINE_HEIGHT`). When loading
/// fails (`img->load_failed_p`, `src/image.c:3573-3583`), logs the diagnostic
/// and reads GNU's failed geometry from `FailedImage` without signalling.
#[doc(hidden)]
pub fn builtin_image_size_in_context(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_min_args("image-size", &args, 1)?;
    expect_max_args("image-size", &args, 3)?;

    if !is_image_spec(&args[0]) {
        return Err(signal(
            "error",
            vec![Value::string("Invalid image specification")],
        ));
    }

    require_image_window_system_frame(eval, "image-size", args.get(2))?;

    let environment = image_scale_environment_for_frame(eval, args.get(2)).ok_or_else(|| {
        signal(
            "error",
            vec![Value::string("Window system frame should be used")],
        )
    })?;
    require_image_display_host(eval)?;
    let default_colors = eval.face_table().default_face_colors();
    let font = image_font_context_for_frame(eval, args.get(2))?;
    let platform_colors = eval.live_platform_colors_arc();
    let Some(request) = image_resolve_request_from_spec_in_context(
        eval,
        &args[0],
        args,
        environment,
        default_colors,
        font,
        &platform_colors,
    )?
    else {
        return Err(signal(
            "error",
            vec![Value::string("Invalid image specification")],
        ));
    };

    let Some((resolved, diagnostics)) =
        eval.image_host_resolve_sync(request, environment.size_limit())?
    else {
        return Err(signal(
            "error",
            vec![Value::string("Window system frame should be used")],
        ));
    };
    log_image_diagnostics(eval, diagnostics);

    let pixels = args.get(1).copied().unwrap_or(Value::NIL);
    match resolved {
        ImageSyncResolution::Ready(image) => {
            // GNU `Fimage_size` (`src/image.c:1676-1683`): both pixel and
            // canonical-character units come from the single authoritative
            // `img->width`/`img->height` extent (plus margins/relief), which
            // is the exact extent redisplay and `window-text-pixel-size` use.
            let margins = ImageSpecMargins::from_image_spec(&args[0]);
            let (width_px, height_px) = margins.add_to_pixel_size(
                i64::from(image.metadata.layout.width()),
                i64::from(image.metadata.layout.height()),
            );
            if !pixels.is_nil() {
                return Ok(Value::cons(
                    Value::fixnum(width_px.max(1)),
                    Value::fixnum(height_px.max(1)),
                ));
            }

            let (column_width, line_height) = image_frame_char_cell_pixels(eval, args.get(2))
                .ok_or_else(|| {
                    signal(
                        "error",
                        vec![Value::string("Window system frame should be used")],
                    )
                })?;
            Ok(Value::cons(
                Value::make_float(width_px as f64 / column_width),
                Value::make_float(height_px as f64 / line_height),
            ))
        }
        ImageSyncResolution::LoadFailed(failed) => {
            let extent = failed.failed_extent();
            let width_px = i64::from(extent.width());
            let height_px = i64::from(extent.height());
            if !pixels.is_nil() {
                return Ok(Value::cons(
                    Value::fixnum(width_px),
                    Value::fixnum(height_px),
                ));
            }
            let (column_width, line_height) = image_frame_char_cell_pixels(eval, args.get(2))
                .ok_or_else(|| {
                    signal(
                        "error",
                        vec![Value::string("Window system frame should be used")],
                    )
                })?;
            Ok(Value::cons(
                Value::make_float(width_px as f64 / column_width),
                Value::make_float(height_px as f64 / line_height),
            ))
        }
        ImageSyncResolution::TimedOut { image_id } => Err(signal(
            "error",
            vec![Value::string(format!(
                "Timed out waiting for image decode (id {image_id})"
            ))],
        )),
        ImageSyncResolution::Unsupported => Err(signal(
            "error",
            vec![Value::string("Invalid image specification")],
        )),
    }
}

/// (image-mask-p SPEC &optional FRAME) -> nil
///
/// Batch/no-window semantics:
/// - invalid SPEC -> `(error "Invalid image specification")`
/// - valid SPEC in batch -> `(error "Window system frame should be used")`
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_image_mask_p(args: &[Value]) -> EvalResult {
    expect_min_args("image-mask-p", &args, 1)?;
    expect_max_args("image-mask-p", &args, 2)?;

    if !is_image_spec(&args[0]) {
        return Err(signal(
            "error",
            vec![Value::string("Invalid image specification")],
        ));
    }
    Err(signal(
        "error",
        vec![Value::string("Window system frame should be used")],
    ))
}

fn image_frame_window_system(
    eval: &mut Context,
    builtin: &str,
    frame_arg: Option<&Value>,
) -> Result<Option<Value>, Flow> {
    if let Some(frame) = frame_arg {
        expect_frame_designator(builtin, frame)?;
    }

    if let Some(frame_arg) = frame_arg.filter(|value| !value.is_nil()) {
        let frame_id = match frame_arg.kind() {
            // No `Fixnum` arm -- an integer is not a frame; see `frame::builtin_framep`.
            ValueKind::Veclike(VecLikeType::Frame) => {
                crate::window::FrameId(frame_arg.as_frame_id().expect("checked frame"))
            }
            _ => unreachable!("expect_frame_designator checked frame argument"),
        };
        Ok(eval
            .frame_manager()
            .get(frame_id)
            .and_then(|frame| frame.effective_window_system()))
    } else {
        Ok(eval
            .frame_manager()
            .selected_frame()
            .and_then(|frame| frame.effective_window_system()))
    }
}

fn require_image_window_system_frame(
    eval: &mut Context,
    builtin: &str,
    frame_arg: Option<&Value>,
) -> Result<(), Flow> {
    let frame_window_system = image_frame_window_system(eval, builtin, frame_arg)?;
    if frame_window_system
        .is_none_or(|window_system| !super::display::gui_window_system_active_value(window_system))
    {
        return Err(signal(
            "error",
            vec![Value::string("Window system frame should be used")],
        ));
    }
    Ok(())
}

#[doc(hidden)]
pub fn builtin_image_mask_p_in_context(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_min_args("image-mask-p", &args, 1)?;
    expect_max_args("image-mask-p", &args, 2)?;

    if !is_image_spec(&args[0]) {
        return Err(signal(
            "error",
            vec![Value::string("Invalid image specification")],
        ));
    }

    require_image_window_system_frame(eval, "image-mask-p", args.get(1))?;

    let environment = image_scale_environment_for_frame(eval, args.get(1)).ok_or_else(|| {
        signal(
            "error",
            vec![Value::string("Window system frame should be used")],
        )
    })?;
    require_image_display_host(eval)?;
    let default_colors = eval.face_table().default_face_colors();
    let font = image_font_context_for_frame(eval, args.get(1))?;
    let platform_colors = eval.live_platform_colors_arc();
    let Some(request) = image_resolve_request_from_spec_in_context(
        eval,
        &args[0],
        args,
        environment,
        default_colors,
        font,
        &platform_colors,
    )?
    else {
        return Err(signal(
            "error",
            vec![Value::string("Invalid image specification")],
        ));
    };

    // Prefer a sync resolve so mask/transparency reflects decoded state, not a
    // pending catalog probe. GNU inspects `img->mask` after `lookup_image`
    // (`src/image.c:1704-1708`), returning nil on failed loads without
    // signalling.
    let Some((resolved, diagnostics)) =
        eval.image_host_resolve_sync(request, environment.size_limit())?
    else {
        return Err(signal(
            "error",
            vec![Value::string("Window system frame should be used")],
        ));
    };
    log_image_diagnostics(eval, diagnostics);
    match resolved {
        ImageSyncResolution::Ready(image) => {
            Ok(Value::bool_val(image.metadata.mask.has_clipping_mask()))
        }
        ImageSyncResolution::LoadFailed(_) | ImageSyncResolution::Unsupported => Ok(Value::NIL),
        ImageSyncResolution::TimedOut { image_id } => Err(signal(
            "error",
            vec![Value::string(format!(
                "Timed out waiting for image decode (id {image_id})"
            ))],
        )),
    }
}

/// (put-image IMAGE POINT &optional STRING AREA) -> nil
///
/// Display IMAGE at POINT in the current buffer as an overlay.
/// Stub: does nothing, returns nil.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_put_image(args: &[Value]) -> EvalResult {
    expect_min_args("put-image", &args, 2)?;
    expect_max_args("put-image", &args, 4)?;

    // Validate that first arg looks like an image spec.
    if !is_image_spec(&args[0]) {
        let rendered = neovm_eval::emacs_core::print::print_value(&args[0]);
        return Err(signal(
            "error",
            vec![Value::string(format!("Not an image: {rendered}"))],
        ));
    }

    // Validate POINT is integer-or-marker in batch.
    if !integer_or_marker_p(&args[1]) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integer-or-marker-p"), args[1]],
        ));
    }

    if args.len() > 3 && !args[3].is_nil() {
        validate_image_area(args[3])?;
    }

    // Batch compatibility: return a truthy placeholder for inserted overlay.
    Ok(Value::T)
}

/// (insert-image IMAGE &optional STRING AREA SLICE) -> nil
///
/// Insert IMAGE into the current buffer at point.
/// Batch stub: validates IMAGE and returns t.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_insert_image(args: &[Value]) -> EvalResult {
    expect_min_args("insert-image", &args, 1)?;
    expect_max_args("insert-image", &args, 5)?;

    if !is_image_spec(&args[0]) {
        let rendered = neovm_eval::emacs_core::print::print_value(&args[0]);
        return Err(signal(
            "error",
            vec![Value::string(format!("Not an image: {rendered}"))],
        ));
    }

    if args.len() > 2 && !args[2].is_nil() {
        validate_image_area(args[2])?;
    }

    Ok(Value::T)
}

/// (remove-images START END &optional BUFFER) -> nil
///
/// Remove images between START and END in BUFFER.
/// Stub: does nothing, returns nil.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_remove_images(args: &[Value]) -> EvalResult {
    expect_min_args("remove-images", &args, 2)?;
    expect_max_args("remove-images", &args, 3)?;

    // Validate START and END are integer-or-marker in batch.
    if !integer_or_marker_p(&args[0]) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integer-or-marker-p"), args[0]],
        ));
    }
    if !integer_or_marker_p(&args[1]) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integer-or-marker-p"), args[1]],
        ));
    }

    // Stub: no-op.
    Ok(Value::NIL)
}

/// (image-flush SPEC &optional FRAME) -> nil
///
/// Flush the image cache for image SPEC.
/// Batch semantics:
/// - invalid SPEC -> `(error "Invalid image specification")`
/// - FRAME = t -> nil (all-frames path)
/// - otherwise -> `(error "Window system frame should be used")`
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_image_flush(args: &[Value]) -> EvalResult {
    expect_min_args("image-flush", &args, 1)?;
    expect_max_args("image-flush", &args, 2)?;

    if !is_image_spec(&args[0]) {
        return Err(signal(
            "error",
            vec![Value::string("Invalid image specification")],
        ));
    }

    if let Some(frame) = args.get(1) {
        if frame.is_t() {
            return Ok(Value::NIL);
        }
        if !frame.is_nil() {
            expect_frame_designator("image-flush", frame)?;
        }
    }

    Err(signal(
        "error",
        vec![Value::string("Window system frame should be used")],
    ))
}

#[doc(hidden)]
pub fn builtin_image_flush_in_context(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_min_args("image-flush", &args, 1)?;
    expect_max_args("image-flush", &args, 2)?;

    if !is_image_spec(&args[0]) {
        return Err(signal(
            "error",
            vec![Value::string("Invalid image specification")],
        ));
    }

    // GNU `FRAME t` flushes SPEC on every frame. Neomacs keeps one shared
    // catalog, so invalidating the source once is the all-frames path.
    let all_frames = args.get(1).is_some_and(|value| value.is_t());
    if !all_frames {
        require_image_window_system_frame(eval, "image-flush", args.get(1))?;
    } else if !eval.has_image_host_access() {
        // Batch/no-host: accept FRAME=t without work (historic batch contract).
        return Ok(Value::NIL);
    }

    require_image_display_host(eval)?;

    // Invalidation matches this specification across all fonts and never decodes.
    let spec = ImageSpecIdentity::from_lisp_spec(&args[0])
        .ok_or_else(|| signal("error", vec![Value::string("Invalid image specification")]))?;
    let invalidated = eval
        .image_host_invalidate(Some(ImageInvalidation::Spec { spec }), None)?
        .is_some_and(|outcome| outcome.changed);
    if invalidated {
        eval.invalidate_media();
    }

    Ok(Value::NIL)
}

/// `(clear-image-cache &optional FILTER ANIMATION-FILTER)` → nil.
///
/// Mirrors GNU `Fclear_image_cache` (`src/image.c`):
/// - non-nil `ANIMATION-FILTER` must be a list; clear only the matching
///   decoder/compositor sequence
/// - `FILTER` nil or a frame → clear the selected/that frame's images
/// - `FILTER` t → clear all frames
/// - other `FILTER` (usually a filename string) → clear images depending on it
///
/// Neomacs uses one shared image catalog, so frame-scoped clears clear the
/// whole catalog (equivalent for a single GUI display).
#[allow(dead_code)] // batch path kept for tests without a display host
pub(crate) fn builtin_clear_image_cache(args: &[Value]) -> EvalResult {
    expect_max_args("clear-image-cache", &args, 2)?;
    // Batch/no-host: historical tests expect an error for empty/nil filter.
    // GUI work goes through `builtin_clear_image_cache_in_context`.
    if args.len() == 2 {
        let animation_cache = &args[1];
        if !animation_cache.is_nil() && !animation_cache.is_cons() {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("listp"), *animation_cache],
            ));
        }
        if !animation_cache.is_nil() {
            // GNU prunes only the animation cache and leaves image caches alone.
            return Ok(Value::NIL);
        }
    }

    let filter = args.first().copied().unwrap_or(Value::NIL);
    if filter.is_nil() {
        return Err(signal(
            "error",
            vec![Value::string("Window system frame should be used")],
        ));
    }
    if filter.is_t() || filter.is_string() {
        return Ok(Value::NIL);
    }
    expect_frame_designator("clear-image-cache", &filter)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
pub fn builtin_clear_image_cache_in_context(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_max_args("clear-image-cache", &args, 2)?;

    if args.len() == 2 {
        let animation_filter = &args[1];
        if !animation_filter.is_nil() && !animation_filter.is_cons() {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("listp"), *animation_filter],
            ));
        }
        if !animation_filter.is_nil() {
            let source = list_to_vec(animation_filter)
                .as_deref()
                .and_then(image_resolve_source_from_items);
            if let Some(source) = source {
                let _ = eval.image_host_invalidate(
                    None,
                    Some(ImageAnimationInvalidation::Source(source)),
                )?;
            }
            return Ok(Value::NIL);
        }
    }

    let filter = args.first().copied().unwrap_or(Value::NIL);

    // Filename / other non-frame filter: clear matching sources on all frames.
    // GNU `Fclear_image_cache` (`src/image.c:2463-2466`) calls
    // `clear_image_caches (filter)` for any filter that is neither nil nor a
    // frame (including `t` and filenames), skipping non-window-system frames
    // and returning nil with no error on TTY/batch sessions.
    if !filter.is_nil() && !filter.is_t() && !is_frame_designator_value(&filter) {
        if let Some(path) = filter.as_lisp_string() {
            if !eval.has_image_host_access() {
                return Ok(Value::NIL);
            }
            let invalidated = eval
                .image_host_invalidate(
                    Some(ImageInvalidation::Dependency(ImageResolveSource::File(
                        ImageFileName::from(path),
                    ))),
                    Some(ImageAnimationInvalidation::All),
                )?
                .is_some_and(|outcome| outcome.changed);
            if invalidated {
                eval.invalidate_media();
            }
            return Ok(Value::NIL);
        }
        // Unknown filter object: accept without clearing (no dependency match).
        let _ = eval.image_host_invalidate(None, Some(ImageAnimationInvalidation::All))?;
        return Ok(Value::NIL);
    }

    if filter.is_t() {
        if !eval.has_image_host_access() {
            return Ok(Value::NIL);
        }
    } else if filter.is_nil() {
        require_image_window_system_frame(eval, "clear-image-cache", None)?;
        require_image_display_host(eval)?;
    } else {
        require_image_window_system_frame(eval, "clear-image-cache", Some(&filter))?;
        require_image_display_host(eval)?;
    }

    // GNU `clear_image_cache` (`src/image.c:2405-2417`) clears every cached
    // image (including chrome/toolbar icons) and marks frames dirty so the next
    // redisplay reloads them. Always invalidate media on wholesale clear-all
    // even when `catalog.entries` held no editor images, because the renderer
    // image cache may still have held toolbar textures.
    let cleared_after_presentation = eval.last_interaction_presentation();
    let cleared_catalog = eval
        .image_host_invalidate(
            Some(ImageInvalidation::All {
                cleared_after_presentation,
            }),
            Some(ImageAnimationInvalidation::All),
        )?
        .is_some_and(|outcome| outcome.has_catalog);
    if cleared_catalog {
        eval.invalidate_media();
    }

    Ok(Value::NIL)
}

fn is_frame_designator_value(value: &Value) -> bool {
    // No `Fixnum` arm -- an integer is not a frame; see `frame::builtin_framep`.
    matches!(value.kind(), ValueKind::Veclike(VecLikeType::Frame))
}

/// Neomacs shares one image catalog across GUI frames; presence of a display
/// host (directly on main, or over the hosted Green host-service hop) is the
/// practical gate for cache mutation (like a live window-system).
fn require_image_display_host(eval: &Context) -> Result<(), Flow> {
    if !eval.has_image_host_access() {
        return Err(signal(
            "error",
            vec![Value::string("Window system frame should be used")],
        ));
    }
    Ok(())
}

/// (image-cache-size) -> integer
///
/// Without a display host this is 0. With a catalog, return the renderer's
/// resident texture plus decoded-sequence storage snapshot (see
/// [`ImageCatalog::cached_size_bytes`]).
#[allow(dead_code)] // batch path; live registration uses the context variant
pub(crate) fn builtin_image_cache_size(args: &[Value]) -> EvalResult {
    expect_args("image-cache-size", &args, 0)?;
    Ok(Value::fixnum(0))
}

#[doc(hidden)]
pub fn builtin_image_cache_size_in_context(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("image-cache-size", &args, 0)?;
    let bytes = eval.image_host_cache_size_bytes()?.unwrap_or(0);
    Ok(Value::fixnum(bytes.max(0)))
}

/// (image-metadata SPEC &optional FRAME) -> metadata object or nil
///
/// Returns nil for non-image specifications. For valid image specs on
/// non-window-system frames, this signals the same error shape as GNU Emacs.
#[allow(dead_code)] // batch-only path used by unit tests without a display host
pub(crate) fn builtin_image_metadata(args: &[Value]) -> EvalResult {
    expect_args_range("image-metadata", &args, 1, 2)?;

    if !is_image_spec(&args[0]) {
        return Ok(Value::NIL);
    }

    if let Some(frame) = args.get(1) {
        expect_frame_designator("image-metadata", frame)?;
    }

    Err(signal(
        "error",
        vec![Value::string("Window system frame should be used")],
    ))
}

fn image_embedded_metadata_to_lisp(
    metadata: &crate::emacs_core::image_catalog::ImageEmbeddedMetadata,
) -> Value {
    let mut plist = Vec::with_capacity(4);
    let count = metadata
        .frame_count()
        .map(|count| Value::fixnum(i64::from(count)));
    let delay = metadata.frame_delay().map(|delay| match delay {
        crate::emacs_core::image_catalog::ImageFrameDelay::UseDefault => Value::T,
        crate::emacs_core::image_catalog::ImageFrameDelay::Milliseconds { .. } => {
            Value::make_float(delay.seconds().expect("numeric delay has seconds"))
        }
    });
    use neomacs_display_protocol::image::ImageMetadataOrder;
    let properties = match metadata.property_order() {
        ImageMetadataOrder::CountThenDelay => [("count", count), ("delay", delay)],
        ImageMetadataOrder::DelayThenCount => [("delay", delay), ("count", count)],
    };
    for (name, value) in properties {
        if let Some(value) = value {
            plist.push(Value::symbol(name));
            plist.push(value);
        }
    }
    if let Some(extensions) = metadata
        .gif_extensions()
        .filter(|blocks| !blocks.is_empty())
    {
        plist.push(Value::symbol("extension-data"));
        // giflib records file order; GNU prepends each FUNCTION/BYTES pair.
        let mut blocks = Vec::with_capacity(extensions.len() * 2);
        for block in extensions.iter().rev() {
            blocks.push(Value::fixnum(i64::from(block.function)));
            blocks.push(Value::heap_string(
                neovm_value::heap_types::LispString::from_unibyte_slice(&block.bytes),
            ));
        }
        plist.push(Value::list(blocks));
    }
    if let Some(start) = metadata.loop_start() {
        plist.push(Value::symbol("loop-start"));
        plist.push(Value::fixnum(i64::from(start)));
    }
    for (name, delay) in [
        ("intro-delay", metadata.intro_delay()),
        ("loop-delay", metadata.loop_delay()),
    ] {
        if let Some(delay) = delay {
            plist.push(Value::from_sym_id(intern(name)));
            plist.push(match delay {
                crate::emacs_core::image_catalog::ImageFrameDelay::UseDefault => Value::T,
                crate::emacs_core::image_catalog::ImageFrameDelay::Milliseconds { .. } => {
                    Value::make_float(delay.seconds().expect("numeric delay has seconds"))
                }
            });
        }
    }
    Value::list(plist)
}

/// GUI path for `image-metadata`: like GNU, resolve SPEC (for the same
/// `lookup_image` caching side effect) and return only decoder-owned metadata.
/// Dimensions remain on the Neomacs-specific `neomacs-image-extent` API.
#[doc(hidden)]
pub fn builtin_image_metadata_in_context(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args_range("image-metadata", &args, 1, 2)?;
    if !is_image_spec(&args[0]) {
        return Ok(Value::NIL);
    }
    if let Some(frame) = args.get(1) {
        expect_frame_designator("image-metadata", frame)?;
    }
    let environment = image_scale_environment_for_frame(eval, args.get(1)).ok_or_else(|| {
        signal(
            "error",
            vec![Value::string("Window system frame should be used")],
        )
    })?;
    let default_colors = eval.face_table().default_face_colors();
    let font = image_font_context_for_frame(eval, args.get(1))?;
    let platform_colors = eval.live_platform_colors_arc();
    let Some(request) = image_resolve_request_from_spec_in_context(
        eval,
        &args[0],
        args,
        environment,
        default_colors,
        font,
        &platform_colors,
    )?
    else {
        return Ok(Value::NIL);
    };
    let Some((resolved, diagnostics)) =
        eval.image_host_resolve_sync(request, environment.size_limit())?
    else {
        return Err(signal(
            "error",
            vec![Value::string("Window system frame should be used")],
        ));
    };
    log_image_diagnostics(eval, diagnostics);
    match resolved {
        ImageSyncResolution::Ready(image) => {
            Ok(image_embedded_metadata_to_lisp(&image.metadata.embedded))
        }
        ImageSyncResolution::LoadFailed(failed) => {
            Ok(image_embedded_metadata_to_lisp(&failed.embedded))
        }
        ImageSyncResolution::Unsupported => Ok(Value::NIL),
        ImageSyncResolution::TimedOut { image_id } => Err(signal(
            "error",
            vec![Value::string(format!(
                "Timed out waiting for image decode (id {image_id})"
            ))],
        )),
    }
}

/// (neomacs-image-extent SPEC &optional FRAME) -> plist or nil
///
/// Neomacs-only companion to `image-metadata`: surfaces the resolved
/// dual-extent geometry as (:width :height :pixel-width :pixel-height
/// :background-transparent). pixel-width/pixel-height are the GNU
/// Fimage_size pixel space (differs from layout under :scale default on
/// HiDPI). Returns nil for non-image specs or unresolved images.
#[doc(hidden)]
pub fn builtin_neomacs_image_extent_in_context(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args_range("neomacs-image-extent", &args, 1, 2)?;

    if !is_image_spec(&args[0]) {
        return Ok(Value::NIL);
    }

    require_image_window_system_frame(eval, "neomacs-image-extent", args.get(1))?;
    require_image_display_host(eval)?;

    let environment = image_scale_environment_for_frame(eval, args.get(1)).ok_or_else(|| {
        signal(
            "error",
            vec![Value::string("Window system frame should be used")],
        )
    })?;
    let default_colors = eval.face_table().default_face_colors();
    let font = image_font_context_for_frame(eval, args.get(1))?;
    let platform_colors = eval.live_platform_colors_arc();
    let Some(request) = image_resolve_request_from_spec_in_context(
        eval,
        &args[0],
        args,
        environment,
        default_colors,
        font,
        &platform_colors,
    )?
    else {
        return Ok(Value::NIL);
    };
    let Some((resolved, diagnostics)) =
        eval.image_host_resolve_sync(request, environment.size_limit())?
    else {
        return Err(signal(
            "error",
            vec![Value::string("Window system frame should be used")],
        ));
    };
    log_image_diagnostics(eval, diagnostics);
    let image = match resolved {
        ImageSyncResolution::Ready(image) => image,
        ImageSyncResolution::LoadFailed(_) | ImageSyncResolution::Unsupported => {
            return Ok(Value::NIL);
        }
        ImageSyncResolution::TimedOut { image_id } => {
            return Err(signal(
                "error",
                vec![Value::string(format!(
                    "Timed out waiting for image decode (id {image_id})"
                ))],
            ));
        }
    };

    Ok(Value::list(vec![
        Value::keyword("width"),
        Value::fixnum(i64::from(image.metadata.layout.width())),
        Value::keyword("height"),
        Value::fixnum(i64::from(image.metadata.layout.height())),
        Value::keyword("pixel-width"),
        Value::fixnum(i64::from(image.metadata.layout.width())),
        Value::keyword("pixel-height"),
        Value::fixnum(i64::from(image.metadata.layout.height())),
        Value::keyword("background-transparent"),
        Value::bool_val(image.metadata.background_transparent),
        Value::keyword("mask-kind"),
        Value::symbol(match image.metadata.mask {
            ImageMaskKind::None => "none",
            ImageMaskKind::Clipping => "clipping",
            ImageMaskKind::AlphaChannel => "alpha-channel",
        }),
    ]))
}

/// (imagep OBJECT) -> t if OBJECT looks like an image descriptor.
#[doc(hidden)]
pub fn builtin_imagep(args: &[Value]) -> EvalResult {
    expect_args("imagep", &args, 1)?;
    Ok(Value::bool_val(is_image_spec(&args[0])))
}

/// (image-type SOURCE &optional TYPE DATA-P) -> symbol
///
/// Compatibility behavior:
/// - SOURCE must be a file name string.
/// - TYPE, when non-nil, must be a symbol and is returned (normalized aliases).
/// - Without TYPE, type is inferred from file extension.
/// - If type inference fails, signal `unknown-image-type`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_image_type(args: &[Value]) -> EvalResult {
    expect_min_args("image-type", &args, 1)?;
    expect_max_args("image-type", &args, 3)?;

    let source = &args[0];
    let explicit_type = args.get(1).cloned().unwrap_or(Value::NIL);
    let data_p = args.get(2).cloned().unwrap_or(Value::NIL);

    if source.as_utf8_str().is_none() {
        let rendered = neovm_eval::emacs_core::print::print_value(source);
        return Err(signal(
            "error",
            vec![Value::string(format!(
                "Invalid image file name `{rendered}`"
            ))],
        ));
    }

    let resolved = if explicit_type.is_nil() {
        if data_p.is_truthy() {
            None
        } else {
            source
                .as_utf8_str()
                .and_then(infer_image_type_from_filename)
                .map(str::to_string)
        }
    } else {
        let rendered = neovm_eval::emacs_core::print::print_value(&explicit_type);
        let sym_name = explicit_type.as_bare_symbol_name().ok_or_else(|| {
            signal(
                "error",
                vec![Value::string(format!("Invalid image type `{rendered}`"))],
            )
        })?;
        Some(
            normalize_image_type_name(sym_name)
                .unwrap_or(sym_name)
                .to_string(),
        )
    };

    let Some(resolved) = resolved else {
        return Err(signal(
            "unknown-image-type",
            vec![Value::list(vec![Value::string(
                "Cannot determine image type",
            )])],
        ));
    };

    Ok(Value::from_sym_id(intern((resolved).as_ref())))
}

/// A native image transform a window-system frame can perform.
///
/// GNU reports these from `image-transforms-p` (src/image.c:12843) so Lisp can
/// choose between native transforms and ImageMagick. Which ones a build offers
/// varies — GNU's own Windows build reports `scale` alone when rotation is
/// unavailable (image.c:12865) — so this is a set, not a boolean.
///
/// Add a variant only when the image pipeline actually performs it: callers
/// treat this as a promise and stop supplying their own fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub(crate) enum ImageTransform {
    /// Resize to `:scale` / `:width` / `:height`. Implemented by
    /// `ImageScalePolicy` and `ImageRealization` in the layout engine.
    Scale,
    /// Rotate by integral multiples of 90 degrees (`:rotation`). Implemented by
    /// `ImageRotation` in the decode path.
    Rotate90,
}

impl ImageTransform {
    /// The transforms neomacs performs today, in GNU's report order.
    const SUPPORTED: [Self; 2] = [Self::Scale, Self::Rotate90];

    pub fn name(self) -> &'static str {
        self.into()
    }

    pub fn value(self) -> Value {
        Value::symbol(self.name())
    }
}

/// `(image-transforms-p &optional FRAME)` -> list of capabilities, or nil.
///
/// GNU gates this on `FRAME_WINDOW_P` (src/image.c:12855): a TTY frame has no
/// native transforms and reports nil. A window-system frame reports the list
/// of transforms the build can perform — never `t`.
#[doc(hidden)]
pub fn builtin_image_transforms_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_max_args("image-transforms-p", &args, 1)?;
    if let Some(frame_or_display) = args.first() {
        expect_frame_designator("image-transforms-p", frame_or_display)?;
    }
    // GNU decodes the FRAME and tests `FRAME_WINDOW_P` — it does not fall back
    // to the global `window-system`, the way the `display-*-p` predicates do.
    let window_system = super::display::frame_window_system_symbol(eval, args.first())?
        .is_some_and(|value| value.is_symbol(symbol_mode));
    if !window_system {
        return Ok(Value::NIL);
    }
    Ok(Value::list(
        ImageTransform::SUPPORTED
            .iter()
            .map(|transform| transform.value())
            .collect(),
    ))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
#[cfg(test)]
#[path = "tests/image_test.rs"]
mod tests;

/// Stage-4 W5/E13 upper extension trait over the eval-owned type.
#[doc(hidden)]
pub trait ImageContextExt {
    fn log_pending_image_diagnostics(&mut self);
    fn log_image_diagnostics(&mut self, diagnostics: Vec<String>);
    fn sync_image_file_path_environment(&self);
    fn sync_image_file_path_environment_for_buffer(
        &self,
        buffer_id: Option<neovm_edit::buffer::BufferId>,
    );
}

impl ImageContextExt for Context {
    /// Report every image failure a display path has observed since the last
    /// call, in GNU's words.
    ///
    /// GNU reports from inside `lookup_image` (`src/image.c:3568`): an image a
    /// user never displays is never reported, and one that fails to draw says
    /// so the moment something tries to draw it. Neomacs' display path reaches
    /// the catalog through `DisplayHost::image_catalog`, which has no evaluator
    /// to log with — so the catalog records the failure where it observes it
    /// and this drains it, in the same pass and on the same thread. That is
    /// what keeps the *when* the same even though the *where* cannot be.
    ///
    /// The text passes through `text-quoting-style` because GNU's `vadd_to_log`
    /// runs each diagnostic through `Fformat_message` before logging it.
    /// Without that step `*Messages*` would hold the grave accents of
    /// `src/image.c`'s string literals, where GNU shows `‘…’`.
    fn log_pending_image_diagnostics(&mut self) {
        // Collect first so the immutable borrow of the display host has ended
        // by the time `add_to_log` appends to *Messages*.
        let diagnostics = self
            .local_display_host_ref()
            .and_then(|host| host.image_catalog())
            .map(|catalog| catalog.take_pending_diagnostics())
            .unwrap_or_default();
        log_image_diagnostics(self, diagnostics);
    }

    fn log_image_diagnostics(&mut self, diagnostics: Vec<String>) {
        log_image_diagnostics(self, diagnostics);
    }

    fn sync_image_file_path_environment(&self) {
        self.sync_image_file_path_environment_for_buffer(None);
    }

    fn sync_image_file_path_environment_for_buffer(
        &self,
        buffer_id: Option<neovm_edit::buffer::BufferId>,
    ) {
        if let Some(catalog) = self
            .local_display_host_ref()
            .and_then(|host| host.image_catalog())
        {
            catalog.sync_file_path_environment(
                super::image_path::capture_image_path_environment_for_buffer(self, buffer_id),
            );
        }
    }
}

pub(super) fn log_image_diagnostics(eval: &mut Context, diagnostics: Vec<String>) {
    if diagnostics.is_empty() {
        return;
    }
    let quoting = eval.effective_text_quoting_style();
    for diagnostic in diagnostics {
        let message = neovm_text::emacs_core::coding::requote_c_error_message(&diagnostic, quoting);
        eval.add_to_log(&message);
    }
}

// The default bodies above are the implementation; this binds them to the
// upper-layer type that owns the state.
