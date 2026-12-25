//! Exact-font materialization shared by layout and rendering.
//!
//! The interface is intentionally capability-driven: callers provide the
//! durable font identity selected by the platform and receive an opaque
//! opened font. File-container detection, FreeType handles, fixed-strike
//! selection, and pixel-format normalization remain implementation details.

use std::cfg_select;

pub mod color_glyph;
pub mod font_bytes;
mod fontdb;
pub mod native_catalog;
pub mod raster_sources;

cfg_select! {
    target_os = "linux" => {
        pub mod fontconfig;
    }
    _ => {
        /// Linux sources its whole catalog from Fontconfig.
        mod native_files;
    }
}

cfg_select! {
    any(windows, target_os = "linux") => {
        #[path = "backend/freetype.rs"]
        mod backend;
    }
    _ => {
        #[path = "backend/unsupported.rs"]
        mod backend;
    }
}

pub use color_glyph::{
    ColorGlyphError, ColorGlyphRaster, ColorGlyphRasterizer, ColorGlyphRequest, Tag,
    layered_color_glyph_claim,
};
pub use font_bytes::FontBytes;
pub use fontdb::{
    FontDbLoadOutcome, FontDbSourceError, FontFileCache, LegacyBitmapFormat, PinnedFontFace,
    discover_system_font_catalog_ahead, reset_system_font_database, reset_system_font_system,
    share_system_font_database,
};
pub use raster_sources::{
    ColorGlyphSource, SfntFaceRasterSources, classify_sfnt_face, classify_table_directory,
};

use neomacs_display_protocol::font::ResolvedGlyphId;
use neomacs_display_protocol::geometry::DeviceScale;

pub use neomacs_display_protocol::font::{
    BitmapStrikeKey, FixedFontSpacing, FontFileAsset, FontReplay, GlyphSampling,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontCapability {
    FreeTypeBitmap { strikes: Vec<BitmapStrikeKey> },
}

/// GNU's `:minspace` decision for fixed bitmap line metrics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitmapLineHeightPolicy {
    /// GNU's default: use the occupied ascent + descent and discard internal
    /// leading reported by the driver.
    GnuDefault,
    /// GNU `:minspace nil`: retain the driver's native size height.
    NativeMetrics,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontOpenRequest<'a> {
    /// The exact file face selected by platform policy. This is the only
    /// source FreeType may open; semantic identity is diagnostic metadata and
    /// deliberately does not enter the materializer API.
    pub asset: &'a FontFileAsset,
    pub requested_layout_px: f32,
    pub device_scale: DeviceScale,
    /// Native selector's already-chosen fixed entity size. When present the
    /// materializer maps that size to an exact strike; it never re-scores it.
    pub selected_device_ppem_26_6: Option<u32>,
    pub line_height: BitmapLineHeightPolicy,
    pub spacing: FixedFontSpacing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RasterPixels {
    Mask8(Vec<u8>),
    Bgra8(Vec<u8>),
}

/// GNU `font->driver->text_extents` metrics for one glyph at the frame's
/// device size: `Fcomposition_get_gstring` fills every gstring glyph with
/// these before any shaping (src/font.c `font_fill_lglyph_metrics`), and the
/// automatic-composition rules adjust from them.
///
/// The integer fields follow `ftcrfont_glyph_extents` (src/ftcrfont.c):
/// `lbearing = floor(x_bearing)`, `rbearing = ceil(x_bearing + width)`,
/// `width = lround(x_advance)`, `ascent = ceil(-y_bearing - 1/256)`,
/// `descent = ceil(height + y_bearing)`.  Values are logical frame pixels
/// (device pixels divided by the frame device scale).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphTextExtents {
    pub lbearing_px: f32,
    pub rbearing_px: f32,
    pub advance_px: f32,
    pub ascent_px: f32,
    pub descent_px: f32,
}

/// One character's encoded font code plus its GNU `text_extents`.
///
/// `code` is what `font->driver->encode_char` returns and what
/// `font_fill_lglyph_metrics` stores in LGLYPH_CODE; the extents are the
/// same driver's `text_extents` metrics for that code.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphTextMetrics {
    pub code: u32,
    pub extents: GlyphTextExtents,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RasterizedGlyph {
    pub width_px: u32,
    pub height_px: u32,
    pub left_px: i32,
    pub top_px: i32,
    pub advance_px: f32,
    pub pixels: RasterPixels,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OpenedFontMetrics {
    pub requested_layout_px: f32,
    /// Actual selected strike ppem converted back into logical pixels.
    pub effective_layout_px: f32,
    pub ascent_px: f32,
    pub descent_px: f32,
    pub height_px: f32,
    pub max_advance_px: f32,
    pub space_advance_px: f32,
    pub average_advance_px: f32,
}

#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
pub enum FontMaterializationError {
    #[error("requested font size must be positive and finite")]
    InvalidRequestedSize,
    #[error("FreeType is unavailable on this target")]
    BackendUnavailable,
    #[error("FreeType initialization failed: {0}")]
    BackendInitialization(String),
    #[error("failed opening exact font face {path}: {reason}")]
    OpenFace { path: String, reason: String },
    #[error("exact font face is not a fixed-size bitmap face")]
    NotBitmapFace,
    #[error("FreeType rejected requested device pixel size {device_px}: {reason}")]
    SelectSize { device_px: u32, reason: String },
    #[error("opened bitmap face has no active size metrics")]
    MissingSizeMetrics,
    #[error("FreeType selected a bitmap size absent from the face's strike table")]
    MissingSelectedStrike,
    #[error("FreeType rejected recorded bitmap strike {index}: {reason}")]
    SelectStrike { index: u32, reason: String },
    #[error("recorded bitmap strike no longer matches the exact font identity")]
    ReplayStrikeMismatch,
    #[error("recorded bitmap asset differs from the requested exact file face")]
    ReplayAssetMismatch,
    #[error("font has no glyph for the requested character")]
    MissingGlyph,
    #[error("glyph rasterization is not implemented")]
    RasterizationUnsupported,
    #[error("FreeType failed loading glyph {glyph_id}: {reason}")]
    LoadGlyph { glyph_id: u32, reason: String },
    #[error("FreeType returned unsupported bitmap pixel mode {0}")]
    UnsupportedPixelMode(String),
    #[error("FreeType returned a malformed bitmap row: expected {expected} bytes, got {actual}")]
    MalformedBitmapBuffer { expected: usize, actual: usize },
    #[error("font replay method does not belong to this materializer")]
    ReplayMethodMismatch,
}

#[derive(Clone)]
pub struct OpenedFont {
    replay: FontReplay,
    metrics: OpenedFontMetrics,
    device_scale: f32,
    face: backend::OpenedFace,
}

impl std::fmt::Debug for OpenedFont {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpenedFont")
            .field("replay", &self.replay)
            .field("metrics", &self.metrics)
            .finish_non_exhaustive()
    }
}

impl OpenedFont {
    #[cfg_attr(not(any(windows, target_os = "linux")), expect(dead_code))]
    pub(crate) fn new(
        replay: FontReplay,
        metrics: OpenedFontMetrics,
        device_scale: f32,
        face: backend::OpenedFace,
    ) -> Self {
        Self {
            replay,
            metrics,
            device_scale,
            face,
        }
    }

    pub fn replay(&self) -> FontReplay {
        self.replay.clone()
    }

    pub fn metrics(&self) -> OpenedFontMetrics {
        self.metrics
    }

    pub fn glyph_for_char(&self, ch: char) -> Option<ResolvedGlyphId> {
        self.face.glyph_for_char(ch)
    }

    pub fn rasterize(
        &self,
        glyph: ResolvedGlyphId,
    ) -> Result<RasterizedGlyph, FontMaterializationError> {
        self.face.rasterize(glyph, self.device_scale)
    }

    /// GNU `text_extents` for one glyph: the unshaped ink box, ascent and
    /// descent the automatic-composition machinery fills a gstring with.
    ///
    /// The outline is loaded unhinted so the bearing arithmetic matches
    /// GNU's cairo extents (`ftcrfont_glyph_extents`) rather than a
    /// grid-fitted bitmap; bitmap-only faces fall back to their native
    /// metrics.
    pub fn text_extents(
        &self,
        glyph: ResolvedGlyphId,
    ) -> Result<GlyphTextExtents, FontMaterializationError> {
        self.face.text_extents(glyph, self.device_scale)
    }

    /// Return the glyph's logical horizontal advance without rendering it.
    /// Layout uses this path so measurement and rendering share one opened
    /// face while avoiding a bitmap allocation for every width probe.
    pub fn glyph_advance_px(
        &self,
        glyph: ResolvedGlyphId,
    ) -> Result<f32, FontMaterializationError> {
        self.face.glyph_advance_px(glyph, self.device_scale)
    }
}

pub struct FontMaterializer {
    backend: backend::MaterializerBackend,
}

impl std::fmt::Debug for FontMaterializer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("FontMaterializer").finish()
    }
}

impl FontMaterializer {
    pub fn new() -> Result<Self, FontMaterializationError> {
        Ok(Self {
            backend: backend::MaterializerBackend::new()?,
        })
    }

    /// GNU `text_extents` for one character of an exact font file face.
    ///
    /// Unlike [`Self::open`] this accepts scalable faces: automatic
    /// composition needs the unshaped ink box of ordinary outline glyphs,
    /// not a bitmap strike.  The face is selected at the frame's device pixel
    /// size and loaded unhinted so the rounding matches GNU's cairo extents.
    pub fn text_extents_for_char(
        &self,
        asset: &FontFileAsset,
        requested_layout_px: f32,
        device_scale: f32,
        ch: char,
    ) -> Result<GlyphTextExtents, FontMaterializationError> {
        self.text_metrics_for_char(asset, requested_layout_px, device_scale, ch)
            .map(|metrics| metrics.extents)
    }

    /// GNU `font_fill_lglyph_metrics` for one character: the encoded font
    /// code and the unshaped driver extents.  The automatic-composition
    /// gstring stores both (`src/composite.c` `fill_gstring_body`), so a
    /// Lisp-visible gstring must carry the same code the font driver would
    /// return.
    pub fn text_metrics_for_char(
        &self,
        asset: &FontFileAsset,
        requested_layout_px: f32,
        device_scale: f32,
        ch: char,
    ) -> Result<GlyphTextMetrics, FontMaterializationError> {
        self.backend
            .text_metrics_for_char(asset, requested_layout_px, device_scale, ch)
    }

    pub fn open(
        &self,
        request: FontOpenRequest<'_>,
    ) -> Result<OpenedFont, FontMaterializationError> {
        self.backend.open(request)
    }

    /// Inspect whether the exact file asset has a native realization this
    /// module owns. Inspection does not select a size or mutate caller state.
    pub fn inspect(
        &self,
        asset: &FontFileAsset,
    ) -> Result<FontCapability, FontMaterializationError> {
        self.backend.inspect(asset)
    }

    pub fn reopen(
        &self,
        request: FontOpenRequest<'_>,
        replay: FontReplay,
    ) -> Result<OpenedFont, FontMaterializationError> {
        self.backend.reopen(request, replay)
    }
}
