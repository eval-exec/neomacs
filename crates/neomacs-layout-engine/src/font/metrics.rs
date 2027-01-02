//! Cosmic-text based font metrics service for the layout engine.
//!
//! This module provides font measurement using cosmic-text, the same font
//! system used by the render thread for glyph rasterization. By using the
//! same font resolution logic for both measurement and rendering, we
//! guarantee that character widths computed during layout match the actual
//! rendered glyph widths — eliminating gaps and overlaps caused by the
//! C fontconfig and cosmic-text resolving different font files.

use super::instance::{FontInstanceInterner, FontInstanceProperties};
use crate::font::frame_fonts::FrameFonts;
use crate::font::frame_metrics::{FrameFontDomain, GraphicFontSizePx};
use cosmic_text::{Attrs, AttrsOwned, Buffer, Family, FontSystem, Style, Weight};
use neomacs_display_protocol::GraphicalDisplayIdentity;
use neomacs_display_protocol::ImageFaceFont;
use neomacs_display_protocol::types::FaceId;
use neomacs_font_materializer::FontFileCache;
use std::sync::Arc;

fn configured_font_system() -> FontSystem {
    let mut system = FontSystem::new_with_locale_and_db(String::new(), fontdb::Database::new());
    neomacs_font_materializer::reset_system_font_system(&mut system);
    system
}

/// Defensive wrapper around cosmic_text's raw-float API. Frame publication
/// validates graphic sizes before this backend boundary; the clamp remains for
/// lower-level shaping helpers that do not publish frame geometry.
fn safe_metrics(font_size: f32, line_height: f32) -> cosmic_text::Metrics {
    cosmic_text::Metrics::new(font_size.max(1.0), line_height.max(1.0))
}
use neomacs_display_protocol::font::{
    FontBackendKind, FontFileAsset, FontOutlineAsset, FontReplay, FontSlantKind, PathComparison,
    ResolvedFont, ResolvedFontAdvance, ResolvedFontId, ResolvedFontIdentity, ResolvedGlyph,
    round_integer_advance_px,
};
#[cfg(all(test, target_os = "linux"))]
use neovm_core::face::FontWeight;
use neovm_core::face::{FontSlant, FontWidth};
// Every map in this module is an internal cache keyed by non-adversarial data
// (font-metrics keys, chars, family names) and looked up per char / per glyph
// during layout. Use FxHash, not std SipHash: the per-char resolved-font and
// char-width hashing was a chunk of the SipHash cost in a Doom scroll profile.
use rustc_hash::FxHashMap as HashMap;

fn swash_file_replay(identity: &ResolvedFontIdentity) -> Option<FontReplay> {
    let asset = FontFileAsset::from_identity(identity)?;
    Some(FontReplay::Swash {
        asset: FontOutlineAsset::File(asset),
    })
}
use ttf_parser::Face as TtfFace;

mod platform;
#[cfg(test)]
pub(crate) mod test_catalog;

/// Font metrics returned for a given face configuration.
#[derive(Debug, Clone, Copy)]
pub struct FontMetrics {
    /// Baseline offset from the top of the line box.
    pub ascent: f32,
    /// Distance from the baseline to the bottom of the line box.
    pub descent: f32,
    /// Total font height in pixels.
    pub line_height: f32,
    /// Default character width (space character width for monospace)
    pub char_width: f32,
    /// Advance of the primary font's space glyph.  This is distinct from
    /// `char_width` for proportional fonts and remains the face font's value
    /// even when a concrete space character would be shaped by a fallback.
    pub space_width: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FontVerticalMetrics {
    pub(crate) ascent: f32,
    pub(crate) descent: f32,
    pub(crate) line_height: f32,
}

impl FontVerticalMetrics {
    /// Derive vertical line-box metrics from a materialized font handle,
    /// preserving any platform line-gap included in `px_metrics.height`
    /// (matching `observe_font_metrics_for_selection` so `FullPresentation`
    /// and `GuiRowGeometryOnly` agree on fonts with positive leading).
    fn from_layout_font_handle(handle: &LayoutFontHandle) -> Self {
        let ascent = handle.font.ascent_px;
        let descent = handle.font.descent_px;
        let line_height = handle
            .px_metrics
            .map(|observed| observed.metrics().height.max(1) as f32)
            .unwrap_or(ascent + descent)
            .max(ascent + descent);
        Self {
            ascent,
            descent,
            line_height,
        }
    }
}

/// Compute portable OpenType table pixel metrics from raw outline bytes.
///
/// Shared by `FontMetricsService::font_px_metrics_from_selected_face` and
/// `FontResolver::open_matched_entity_metrics` when neither native design
/// metrics nor a FreeType file probe are available (for example, portable
/// fixture catalogs or memory-backed fonts on macOS and Windows).
pub(crate) fn font_px_metrics_from_outline_bytes(
    font_data: &[u8],
    face_index: u32,
    font_size: f32,
    variations: &[neomacs_display_protocol::font::FontVariationCoord],
) -> Option<crate::font::probe::FontPxMetrics> {
    let mut face = TtfFace::parse(font_data, face_index).ok()?;
    for variation in variations {
        let tag = variation.tag().to_be_bytes();
        let _ = face.set_variation(ttf_parser::Tag::from_bytes(&tag), variation.value());
    }

    let pixel_size = font_size.round().max(1.0) as u32;
    let units_per_em = face.units_per_em().max(1) as f32;
    let scale = pixel_size as f32 / units_per_em;
    let ascent = (face.ascender() as f32 * scale).ceil().max(0.0) as i32;
    let descent = (-(face.descender() as f32) * scale).ceil().max(0.0) as i32;
    let height = ascent + descent;

    let mut max_width = 0i32;
    let mut space_width = 0i32;
    let mut average_width = 0i64;
    let mut count = 0i64;
    for byte in 32u8..127 {
        let glyph = face
            .glyph_index(char::from(byte))
            .unwrap_or(ttf_parser::GlyphId(0));
        let width = face
            .glyph_hor_advance(glyph)
            .map(|advance| (advance as f32 * scale).round().max(0.0) as i32)
            .unwrap_or(0);
        if width <= 0 {
            continue;
        }
        max_width = max_width.max(width);
        if byte == b' ' {
            space_width = width;
        }
        average_width += i64::from(width);
        count += 1;
    }
    if count == 0 || height <= 0 {
        return None;
    }

    Some(crate::font::probe::FontPxMetrics {
        pixel_size,
        height,
        ascent,
        descent,
        max_width,
        space_width,
        average_width: (average_width / count) as i32,
    })
}

/// Compute portable OpenType table pixel metrics from a materialized outline
/// asset (`File` or `Memory`).
pub(crate) fn font_px_metrics_from_outline_asset(
    asset: &neomacs_display_protocol::font::FontOutlineAsset,
    font_size: f32,
    variations: &[neomacs_display_protocol::font::FontVariationCoord],
) -> Option<crate::font::probe::FontPxMetrics> {
    match asset {
        neomacs_display_protocol::font::FontOutlineAsset::Memory(memory) => {
            font_px_metrics_from_outline_bytes(
                memory.bytes(),
                memory.face_index(),
                font_size,
                variations,
            )
        }
        neomacs_display_protocol::font::FontOutlineAsset::File(file) => {
            // SAFETY: Installed font files are read-only assets; the mapping
            // lives only for this synchronous metric extraction.
            let bytes =
                unsafe { neomacs_font_materializer::FontBytes::map_file(file.path()) }.ok()?;
            font_px_metrics_from_outline_bytes(&bytes, file.face_index(), font_size, variations)
        }
    }
}

/// Provenance of one metric observation.
///
/// Keeping fallback provenance beside the values prevents frame publication
/// from reconstructing (and potentially changing) how those values arose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FontMetricSource {
    OpenedFontProbe,
    OpenedFontTables,
    SelectedFontProbe,
    SelectedFontTables,
    GlyphBoxFallback,
}

#[derive(Debug, Clone, Copy)]
struct FontVerticalObservation {
    metrics: FontVerticalMetrics,
    /// Complete advances when the same backend probe supplied them.
    advances: Option<FontAdvanceMetrics>,
    effective_size: Option<GraphicFontSizePx>,
    image_pixel_size: Option<std::num::NonZeroU32>,
    source: FontMetricSource,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ImageFontUnavailable {
    MissingService,
    MissingFace,
    NoOpenedFont,
    InvalidFamily,
}

impl std::fmt::Display for ImageFontUnavailable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::MissingService => "image font measurement service is unavailable",
            Self::MissingFace => "image display face is unavailable",
            Self::NoOpenedFont => "image display face has no opened primary-font size",
            Self::InvalidFamily => "image display face has no font family",
        })
    }
}

/// Emit an explicit layout diagnostic; never decode an editor image at SVG defaults.
pub(crate) fn image_font_or_diagnose<T>(result: Result<T, ImageFontUnavailable>) -> Option<T> {
    result
        .map_err(|error| tracing::warn!(target: "neomacs::image", %error, "image lookup skipped"))
        .ok()
}

pub(crate) fn image_font_for_face(
    service: Option<&mut FontMetricsService>,
    face: &crate::neovm_bridge::ResolvedFace,
) -> Result<ImageFaceFont, ImageFontUnavailable> {
    service
        .ok_or(ImageFontUnavailable::MissingService)?
        .image_font_context_for_selection(face.font_selection())
}

/// Non-image media do not consult fonts; image operands require certification.
pub(crate) fn image_font_for_spec(
    spec: &neovm_core::emacs_core::Value,
    service: Option<&mut FontMetricsService>,
    face: &crate::neovm_bridge::ResolvedFace,
) -> Result<Option<ImageFaceFont>, ImageFontUnavailable> {
    if crate::display_pixel_calc::PixelCalcImageSizes::contains_image_operand(spec) {
        image_font_for_face(service, face).map(Some)
    } else {
        Ok(None)
    }
}

/// A single selection-and-measurement result cached as one unit.
#[derive(Debug, Clone, Copy)]
struct FontMetricObservation {
    metrics: FontMetrics,
    effective_size: Option<GraphicFontSizePx>,
    image_pixel_size: Option<std::num::NonZeroU32>,
    source: FontMetricSource,
}

struct CosmicPrimaryProbe {
    file: String,
    face_index: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetricConfidence {
    Validated,
    Degraded,
}

/// Native font drivers supply the frame's average width. Estimates retain the
/// fallback spacing policy instead of pretending to be a native observation.
#[derive(Debug, Clone, Copy)]
enum FontAdvanceSource {
    NativeFont,
    Fallback,
}

#[derive(Debug, Clone, Copy)]
struct FontAdvanceMetrics {
    space_width: f32,
    average_width: f32,
    max_width: f32,
    fixed_pitch: bool,
    source: FontAdvanceSource,
}

impl FontAdvanceMetrics {
    fn from_ascii_widths(measured_space_width: f32, ascii_widths: &[f32; 128]) -> Self {
        let mut total = 0.0;
        let mut count = 0;
        let mut min_width = f32::INFINITY;
        let mut max_width = 0.0f32;

        for width in ascii_widths[32..127].iter().copied() {
            if width.is_finite() && width > 0.0 {
                total += width;
                count += 1;
                min_width = min_width.min(width);
                max_width = max_width.max(width);
            }
        }

        let space_width = if measured_space_width.is_finite() && measured_space_width > 0.0 {
            measured_space_width
        } else {
            ascii_widths[32]
        };
        let average_width = if count > 0 { total / count as f32 } else { 0.0 };
        let min_width = if count > 0 { min_width } else { 0.0 };

        let tolerance = max_width.max(1.0) * 0.02;
        let fixed_pitch = count > 0 && (max_width - min_width).abs() <= tolerance.max(0.25);

        Self {
            space_width,
            average_width,
            max_width,
            fixed_pitch,
            source: FontAdvanceSource::Fallback,
        }
    }

    fn from_font_probe(metrics: crate::font::probe::FontPxMetrics) -> Self {
        Self::from_px_metrics(metrics, FontAdvanceSource::NativeFont)
    }

    fn from_px_metrics(
        metrics: crate::font::probe::FontPxMetrics,
        source: FontAdvanceSource,
    ) -> Self {
        let space_width = metrics.space_width.max(0) as f32;
        let average_width = metrics.average_width.max(0) as f32;
        let max_width = metrics.max_width.max(0) as f32;
        let tolerance = max_width.max(1.0) * 0.02;
        let fixed_pitch = valid_advance(max_width)
            && valid_advance(average_width)
            && (max_width - average_width).abs() <= tolerance.max(0.25);
        Self {
            space_width,
            average_width,
            max_width,
            fixed_pitch,
            source,
        }
    }

    fn monospace_column_width(self, minimum_width: f32) -> Option<FrameColumnWidth> {
        if valid_advance(self.max_width) && self.max_width >= minimum_width {
            return Some(if self.fixed_pitch {
                FrameColumnWidth::validated(self.max_width)
            } else {
                FrameColumnWidth::degraded(self.max_width)
            });
        }
        if valid_advance(self.average_width) && self.average_width >= minimum_width {
            return Some(FrameColumnWidth::validated(self.average_width));
        }
        if valid_advance(self.space_width) && self.space_width >= minimum_width {
            return Some(FrameColumnWidth::validated(self.space_width));
        }
        None
    }

    fn average_column_width(self) -> Option<FrameColumnWidth> {
        if valid_advance(self.average_width) {
            return Some(FrameColumnWidth::validated(self.average_width));
        }
        if valid_advance(self.space_width) {
            return Some(FrameColumnWidth::validated(self.space_width));
        }
        None
    }
}

#[derive(Debug, Clone, Copy)]
struct FrameColumnWidth {
    pixels: f32,
    confidence: MetricConfidence,
}

impl FrameColumnWidth {
    fn from_advances(prefer_monospace: bool, font_size: f32, advances: FontAdvanceMetrics) -> Self {
        let fallback = Self::degraded((font_size * 0.6).max(1.0));
        let selected = match advances.source {
            // GNU xterm.c x_new_font publishes font->average_width even when
            // hinted glyph advances differ in a monospace-preferring family.
            FontAdvanceSource::NativeFont => advances.average_column_width(),
            FontAdvanceSource::Fallback if prefer_monospace => {
                advances.monospace_column_width(font_size * 0.5)
            }
            FontAdvanceSource::Fallback => advances.average_column_width(),
        };

        selected
            .filter(|width| valid_advance(width.pixels))
            .unwrap_or(fallback)
    }

    fn validated(pixels: f32) -> Self {
        Self {
            pixels,
            confidence: MetricConfidence::Validated,
        }
    }

    fn degraded(pixels: f32) -> Self {
        Self {
            pixels,
            confidence: MetricConfidence::Degraded,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct FrameCellMetrics {
    column_width: f32,
    line_height: f32,
    ascent: f32,
    descent: f32,
    confidence: MetricConfidence,
}

impl FrameCellMetrics {
    fn derive(
        prefer_monospace: bool,
        font_size: f32,
        vertical: FontVerticalMetrics,
        advances: FontAdvanceMetrics,
    ) -> Self {
        let column = FrameColumnWidth::from_advances(prefer_monospace, font_size, advances);
        Self {
            column_width: column.pixels,
            line_height: vertical.line_height,
            ascent: vertical.ascent,
            descent: vertical.descent,
            confidence: column.confidence,
        }
    }
}

fn derive_observed_frame_cell_metrics(
    prefer_monospace: bool,
    requested_size: f32,
    effective_size: Option<GraphicFontSizePx>,
    vertical: FontVerticalMetrics,
    advances: FontAdvanceMetrics,
) -> FrameCellMetrics {
    FrameCellMetrics::derive(
        prefer_monospace,
        effective_size
            .map(GraphicFontSizePx::get)
            .unwrap_or(requested_size),
        vertical,
        advances,
    )
}

/// One atomic graphic-frame geometry publication.
///
/// The effective opened size travels with the metrics derived from it, so a
/// caller cannot publish retained width/height beside an unrealized requested
/// size.
#[derive(Debug, Clone, Copy)]
pub(crate) struct GraphicFrameCellGeometry {
    pub(crate) font_size: GraphicFontSizePx,
    pub(crate) metrics: FontMetrics,
}

/// Frame cell geometry has two non-overlapping domains in GNU redisplay.
#[derive(Debug, Clone, Copy)]
pub(crate) enum FrameCellGeometry {
    Graphic(GraphicFrameCellGeometry),
    TerminalCell,
}

fn valid_advance(width: f32) -> bool {
    width.is_finite() && width > 0.0
}

fn fontdb_face_file(face: &fontdb::FaceInfo) -> Option<String> {
    match &face.source {
        fontdb::Source::Binary(_) => None,
        fontdb::Source::File(path) | fontdb::Source::SharedFile(path, _) => {
            Some(path.display().to_string())
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelectedFontInfo {
    /// Canonical exact realization shared with layout and the renderer.  Do
    /// not flatten this into file/index fields: native selectors and variable
    /// coordinates are part of the identity too.
    pub resolved: ResolvedFont,
    pub foundry: Option<String>,
    /// Emacs's selector slant is richer than the renderer's three-way slant
    /// (it includes reverse slants), so retain it beside the canonical record.
    pub slant: FontSlant,
    /// Metrics of this exact opened font at the selected pixel size.  Lisp
    /// font objects and layout consume the same realization record instead of
    /// independently reopening the file.
    pub metrics: crate::font::probe::FontPxMetrics,
    /// Driver glyph index from the same selected face.  Keeping it on the
    /// selection answer prevents `font-at` from resolving the character a
    /// second time through a potentially different fallback path.
    pub glyph_code: Option<u32>,
}

/// One shaped glyph produced by [`FontMetricsService::shape_run`]: the
/// resolved font glyph plus its position, advance, and the byte range of
/// the source text it covers (its cluster). This is neomacs's layout-side
/// equivalent of a GNU lglyph (CODE / WIDTH / cluster FROM..TO) — the
/// per-glyph output of running HarfBuzz-class shaping over a text run.
/// It is the building block of the composed glyph rows that contextual
/// scripts (Arabic, Indic) and programming ligatures need.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapedGlyph {
    /// Resolved font the glyph belongs to (after fallback).
    pub font_id: fontdb::ID,
    /// Glyph index within `font_id`.
    pub glyph_id: u16,
    /// Pen x offset of the glyph within the run, in pixels from the origin.
    pub x: f32,
    /// Unquantized pen and shaping offset, retained for advance normalization.
    pub position: ShapedGlyphPosition,
    /// Pen y offset (baseline-relative), in pixels.
    pub y: f32,
    /// Horizontal advance of the glyph, in pixels.
    pub x_advance: f32,
    /// Start byte index (inclusive) of the source cluster in the shaped text.
    pub cluster_start: usize,
    /// End byte index (exclusive) of the source cluster in the shaped text.
    pub cluster_end: usize,
}

/// Logical placement before rasterization quantizes its origin.
/// `offset_x` and `offset_y` carry HarfBuzz's unrounded shaping offsets in
/// logical pixels (`y_offset` positive upward, matching `cosmic-text`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapedGlyphPosition {
    pub pen_x: f32,
    pub offset_x: f32,
    pub offset_y: f32,
}

/// Apply the realized font's contract before either measurement or rendering
/// consumes shaping output. Geometric pen order handles RTL without changing
/// glyph order, and equal-pen groups keep zero-width marks with their bases.
///
/// Matches GNU Emacs 31.1 across all font drivers:
/// - Linux/Windows HarfBuzz (`src/hbfont.c:589, 595-597`): `lround` for both
///   `x_advance` and `x_offset`.
/// - macOS CoreText (`src/macfont.m:3223-3229`): monospace `space_width * mult`
///   or `lround(gl->advance)` and `xoff = lround(gl->advance_delta)`.
/// - Windows Uniscribe (`src/w32uniscribe.c:303, 512`): integer advances.
///
/// Glyphs are positioned at the running sum of integer advances plus `xoff`,
/// so the painted run extent always matches the sum of quantized advances.
fn normalize_shaped_advances(
    glyphs: &mut [ShapedGlyph],
    policies: &HashMap<fontdb::ID, ResolvedFontAdvance>,
) {
    if glyphs.is_empty() {
        return;
    }
    let mut visual_order: Vec<usize> = (0..glyphs.len()).collect();
    visual_order.sort_by(|&a, &b| {
        glyphs[a]
            .position
            .pen_x
            .total_cmp(&glyphs[b].position.pen_x)
    });
    let mut running_pen_x = round_integer_advance_px(glyphs[visual_order[0]].position.pen_x);
    let mut start = 0;
    while start < visual_order.len() {
        let orig_pen_x = glyphs[visual_order[start]].position.pen_x;
        let mut end = start + 1;
        while end < visual_order.len() && glyphs[visual_order[end]].position.pen_x == orig_pen_x {
            end += 1;
        }
        let mut group_advance = 0.0;
        for &index in &visual_order[start..end] {
            let glyph = &mut glyphs[index];
            let policy = policies.get(&glyph.font_id).copied().unwrap_or_default();
            let advance = round_integer_advance_px(policy.resolve(glyph.x_advance));
            let xoff = round_integer_advance_px(glyph.position.offset_x);
            glyph.x_advance = advance;
            glyph.position.pen_x = running_pen_x;
            glyph.position.offset_x = xoff;
            let x = running_pen_x + xoff;
            glyph.x = if x == 0.0 { 0.0 } else { x };
            group_advance += advance;
        }
        running_pen_x += group_advance;
        start = end;
    }
}

/// Cache key for font metrics lookups.
/// Groups: (family, weight, italic, font_size_centipx)
/// font_size is stored as integer centipixels (size * 100) to avoid float key issues.
#[derive(Debug, Hash, Eq, PartialEq, Clone)]
struct MetricsCacheKey {
    fontset: crate::font::fallback_order::FaceFontsetId,
    fontset_name: Option<String>,
    preferred_charset: Option<neovm_core::emacs_core::intern::SymId>,
    family: String,
    foundry: Option<String>,
    weight: u16,
    italic: bool,
    slant: u16,
    width: u16,
    font_size_centipx: i32,
    device_scale_bits: u32,
    fontset_generation: u64,
}

#[derive(Debug, Clone)]
struct ResolvedCharFont {
    family: String,
    weight: u16,
    slant: FontSlant,
    /// Complete backend answer, when selection crossed the platform seam.
    /// Its identity is authoritative; `family` remains selector metadata.
    platform: Option<crate::font_backend::PlatformFontMatch>,
    /// Set when this answer came from the fontset fallback group. It stays
    /// valid only while that entry is still the group's front.
    fallback: Option<crate::font::fallback_order::FallbackAnswerStamp>,
    /// Typed size authority for materializing this character's font:
    /// - Face primary font inherits the face's `FacePx` (`OpenedFrameFont`
    ///   never rescales `FRAME_FONT` again).
    /// - Fontset fallback opens are always `FacePx::Requested` (from either
    ///   the entry's explicit `:size` or the face's layout height), unless the
    ///   caller is re-measuring an already-opened font object (`OpenedFontObject`).
    open_size: FacePx,
}

struct OrderStamped<T> {
    value: T,
    fallback: Option<crate::font::fallback_order::FallbackAnswerStamp>,
}

struct CachedCluster {
    value: Option<(Vec<ResolvedGlyph>, Vec<ResolvedFont>)>,
    /// Every fallback this cluster actually opened. The representative alone
    /// is not enough: a bitmap simple-copy can draw a later character from a
    /// different font, and that stamp has to miss when its front moves.
    fallbacks: Vec<crate::font::fallback_order::FallbackAnswerStamp>,
}

fn fallback_stamp_holds(
    stamp: &mut Option<crate::font::fallback_order::FallbackAnswerStamp>,
) -> bool {
    match stamp {
        None => true,
        Some(stamp) => crate::font::fallback_order::stamp_still_front(stamp),
    }
}

fn fallback_stamps_hold(stamps: &mut [crate::font::fallback_order::FallbackAnswerStamp]) -> bool {
    stamps
        .iter_mut()
        .all(crate::font::fallback_order::stamp_still_front)
}

/// One exact, generation-local font selection shared by metadata, layout, and
/// frame publication.
///
/// [`ResolvedFont`] is the durable renderer-facing projection and intentionally
/// carries only the three slants the rasterizer understands. `selector_slant`
/// retains Emacs's richer selector result (including reverse slants) for
/// `font-at`, while `fontdb_id` keeps measurement on the exact local face
/// without looking it up again.
/// Cache key for native pixel-metric probes (`probe_font_px_metrics`).
/// Includes every input that can change metrics: file, face selector
/// (encoding collection index, style/slant, and named-instance bits),
/// pixel size, variation weight, desktop hinting/render options, and DPI scale.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ProbedPxMetricsKey {
    file: String,
    selector: u32,
    pixel_size: u32,
    weight_bits: Option<u32>,
    desktop_render_options: Option<neomacs_display_protocol::DesktopFontRenderOptions>,
    device_scale_bits: u32,
}

/// Cache key for already-materialized fallback `LayoutFontHandle` instances.
/// Prevents re-running `cosmic_text` single-char shaping and FreeType probes
/// for every unseen character that maps to the same already-opened font.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct InternedCharFontKey {
    identity: ResolvedFontIdentity,
    pixel_size_bits: u32,
    weight: u16,
    slant: FontSlant,
    spacing: neomacs_display_protocol::font::FixedFontSpacing,
    desktop_render_options: Option<neomacs_display_protocol::DesktopFontRenderOptions>,
    device_scale_bits: u32,
}

#[derive(Debug, Clone)]
struct LayoutFontHandle {
    font: ResolvedFont,
    /// Which GNU lookup tier produced this handle for the requesting
    /// character. A property of the request, not of the font: GNU keeps one
    /// font object per entity and pixel size (font.c `font_open_entity`
    /// reuses a live object from `FONT_OBJLIST_INDEX` when the driver's
    /// `cached_font_ok` permits it), whether
    /// fontset.c `face_for_char` returned the ASCII face's font or a fontset
    /// tier found the same font again. It therefore stays off
    /// [`ResolvedFont`], whose id-keyed frame table holds one record per
    /// instance.
    resolution: FontResolutionSource,
    selector_slant: FontSlant,
    source: LayoutFontSource,
    px_metrics: Option<ObservedFontPxMetrics>,
    /// Advances measured in the opened font's identity-CTM pixel grid.
    /// Raster surface scale does not change these logical layout distances.
    opened_ascii_advances: Option<std::sync::Arc<crate::font::probe::DeviceAsciiAdvances>>,
}

/// Aggregate metrics retain their origin through materialization: table
/// estimates must not acquire the native driver's frame-width authority.
#[derive(Debug, Clone, Copy)]
enum ObservedFontPxMetrics {
    Native(crate::font::probe::FontPxMetrics),
    Tables(crate::font::probe::FontPxMetrics),
}

impl ObservedFontPxMetrics {
    fn metrics(self) -> crate::font::probe::FontPxMetrics {
        match self {
            Self::Native(metrics) | Self::Tables(metrics) => metrics,
        }
    }

    fn advances(self) -> FontAdvanceMetrics {
        match self {
            Self::Native(metrics) => FontAdvanceMetrics::from_font_probe(metrics),
            Self::Tables(metrics) => {
                FontAdvanceMetrics::from_px_metrics(metrics, FontAdvanceSource::Fallback)
            }
        }
    }

    fn source(self) -> FontMetricSource {
        match self {
            Self::Native(_) => FontMetricSource::OpenedFontProbe,
            Self::Tables(_) => FontMetricSource::OpenedFontTables,
        }
    }
}

/// How a font request was answered. Distinguishing the tiers keeps traces and
/// the direct-glyph measurement path able to tell a primary-face answer from
/// a fontset fallback that happened to land on the same font.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FontResolutionSource {
    /// The realized face's primary font (GNU `face->font`).
    FacePrimary,
    /// Chosen via fontset / per-character coverage fallback.
    FontsetFallback,
}

#[derive(Debug, Clone)]
enum LayoutFontSource {
    Swash(fontdb::ID),
    FreeTypeBitmap(neomacs_font_materializer::OpenedFont),
}

fn resolved_font_advance(
    spacing: neomacs_display_protocol::font::FixedFontSpacing,
    metrics: Option<crate::font::probe::FontPxMetrics>,
    replay: &FontReplay,
) -> ResolvedFontAdvance {
    match (spacing, metrics) {
        (
            neomacs_display_protocol::font::FixedFontSpacing::MonospaceOrCharacterCell,
            Some(metrics),
        ) => match replay {
            FontReplay::Swash { .. } => {
                ResolvedFontAdvance::monospace_cells(metrics.max_width as f32)
            }
            FontReplay::FreeTypeBitmap { .. } => {
                ResolvedFontAdvance::fixed_cell(metrics.max_width as f32)
            }
        },
        _ => ResolvedFontAdvance::IntegerPerGlyph,
    }
}

#[derive(Clone, Copy, Debug)]
enum PlatformFontDbFace {
    /// Re-registered from a decoded/in-memory source; the platform identity
    /// remains authoritative because fontdb cannot reconstruct its path.
    Pinned(fontdb::ID),
    /// Found by exact path/index in the existing font database.
    FileBacked(fontdb::ID),
}

impl PlatformFontDbFace {
    fn id(self) -> fontdb::ID {
        match self {
            Self::Pinned(id) | Self::FileBacked(id) => id,
        }
    }
}

#[cfg(test)]
impl LayoutFontSource {
    fn fontdb_id(&self) -> Option<fontdb::ID> {
        match self {
            Self::Swash(id) => Some(*id),
            Self::FreeTypeBitmap(_) => None,
        }
    }
}

#[cfg(test)]
thread_local! {
    static METRICS_CACHE_KEY_STYLE_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_metrics_cache_key_style_builds() {
    METRICS_CACHE_KEY_STYLE_BUILDS.with(|c| c.set(0));
}

#[cfg(test)]
pub(crate) fn metrics_cache_key_style_builds() -> usize {
    METRICS_CACHE_KEY_STYLE_BUILDS.with(std::cell::Cell::get)
}

impl MetricsCacheKey {
    #[cfg(test)]
    fn new(
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
        device_scale: neomacs_display_protocol::geometry::DeviceScale,
    ) -> Self {
        Self::new_at_fontset_generation(
            family,
            weight,
            italic,
            font_size,
            device_scale,
            neovm_core::emacs_core::fontset::fontset_generation(),
        )
    }

    fn new_at_fontset_generation(
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
        device_scale: neomacs_display_protocol::geometry::DeviceScale,
        fontset_generation: u64,
    ) -> Self {
        let slant = if italic {
            FontSlant::Italic
        } else {
            FontSlant::Normal
        };
        Self {
            fontset: crate::font::fallback_order::FaceFontsetId::default(),
            fontset_name: None,
            preferred_charset: None,
            family: family.to_string(),
            foundry: None,
            weight,
            italic,
            slant: slant.gnu_numeric(),
            width: FontWidth::Normal.gnu_numeric(),
            font_size_centipx: (font_size * 100.0) as i32,
            device_scale_bits: device_scale.get().to_bits(),
            fontset_generation,
        }
    }

    fn with_face_style(
        mut self,
        foundry: Option<&str>,
        slant: FontSlant,
        width: FontWidth,
    ) -> Self {
        #[cfg(test)]
        METRICS_CACHE_KEY_STYLE_BUILDS.with(|c| c.set(c.get() + 1));
        self.foundry = foundry.filter(|value| !value.is_empty()).map(str::to_owned);
        self.italic = slant.is_italic();
        self.slant = slant.gnu_numeric();
        self.width = width.gnu_numeric();
        self
    }

    #[inline]
    fn matches_realized_selection(
        &self,
        selection: RealizedFaceFontSelection<'_>,
        device_scale: neomacs_display_protocol::geometry::DeviceScale,
        expected_fontset_generation: u64,
    ) -> bool {
        let Self {
            fontset,
            fontset_name,
            preferred_charset,
            family,
            foundry,
            weight,
            italic,
            slant,
            width,
            font_size_centipx,
            device_scale_bits,
            fontset_generation,
        } = self;
        let selection_foundry = selection.foundry.filter(|value| !value.is_empty());
        *weight == selection.weight
            && *slant == selection.slant.gnu_numeric()
            && *font_size_centipx == (selection.font_size() * 100.0) as i32
            && *width == selection.width.gnu_numeric()
            && *italic == selection.slant.is_italic()
            && *device_scale_bits == device_scale.get().to_bits()
            && *fontset_generation == expected_fontset_generation
            && *fontset == crate::font::fallback_order::FaceFontsetId::default()
            && fontset_name.is_none()
            && preferred_charset.is_none()
            && foundry.as_deref() == selection_foundry
            && family == selection.family
    }

    /// Match every field of [`RealizedFaceFontCacheKey`], including frame
    /// fontset identity, explicit fontset name, and preferred charset.
    ///
    /// Used by [`RealizedFaceKeyInterner`] so both default and frame/fontset-
    /// specialized selections hit the MRU with zero heap allocations and never
    /// alias distinct fontset identities.
    #[inline]
    fn matches_complete_realized_selection(
        &self,
        selection: RealizedFaceFontSelection<'_>,
        device_scale: neomacs_display_protocol::geometry::DeviceScale,
        expected_fontset_generation: u64,
    ) -> bool {
        let Self {
            fontset,
            fontset_name,
            preferred_charset,
            family,
            foundry,
            weight,
            italic,
            slant,
            width,
            font_size_centipx,
            device_scale_bits,
            fontset_generation,
        } = self;
        let selection_foundry = selection.foundry.filter(|value| !value.is_empty());
        *weight == selection.weight
            && *slant == selection.slant.gnu_numeric()
            && *font_size_centipx == (selection.font_size() * 100.0) as i32
            && *width == selection.width.gnu_numeric()
            && *italic == selection.slant.is_italic()
            && *device_scale_bits == device_scale.get().to_bits()
            && *fontset_generation == expected_fontset_generation
            && *fontset == selection.fontset
            && *preferred_charset == selection.preferred_charset
            && fontset_name.as_deref() == selection.fontset_name
            && foundry.as_deref() == selection_foundry
            && family == selection.family
    }
}

/// Cached vertical-metrics state for a face's ASCII fast path.
///
/// Distinguishes a key not yet present in `resolved_face_font_cache` from a
/// cached missing font so repeated lookups reuse horizontal advances without
/// freezing an unresolved vertical state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CachedAsciiVerticalMetrics {
    /// The face key is not yet in `resolved_face_font_cache`. Subsequent
    /// lookups must re-check `resolved_face_font_cache` rather than treating
    /// this as a permanent miss.
    Unresolved,
    /// Confirmed entry in `resolved_face_font_cache`: `Some(metrics)` when a
    /// primary font was materialized, or `None` when none matched.
    Resolved(Option<FontVerticalMetrics>),
}

impl CachedAsciiVerticalMetrics {
    #[inline]
    fn from_cached_font_handle(cached: Option<&Option<LayoutFontHandle>>) -> Self {
        match cached {
            Some(handle) => Self::Resolved(
                handle
                    .as_ref()
                    .map(FontVerticalMetrics::from_layout_font_handle),
            ),
            None => Self::Unresolved,
        }
    }

    #[inline]
    fn is_resolved(self) -> bool {
        matches!(self, Self::Resolved(_))
    }
}

/// Pre-resolved ASCII glyph advance and vertical metrics for one realized face.
/// Resolved once per face run instead of rebuilding and hashing
/// `MetricsCacheKey` on every character in an offscreen or redisplay walk.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RealizedFaceAsciiMetrics {
    pub(crate) ascii_widths: [f32; 128],
    pub(crate) ascii_vertical: CachedAsciiVerticalMetrics,
}

/// Strongly-typed cache key for pre-resolved printable-ASCII (`0x20..=0x7E`)
/// advances stored alongside a face's [`CachedFaceMetricsSlot`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PrintableAsciiAdvanceKey {
    column_advance_bits: u32,
    fallback_width_bits: u32,
    mode: crate::display_row::face_state::DisplayRowMeasurementMode,
}

impl PrintableAsciiAdvanceKey {
    #[inline]
    pub(crate) fn new(
        column_advance: f32,
        fallback_width: f32,
        mode: crate::display_row::face_state::DisplayRowMeasurementMode,
    ) -> Self {
        Self {
            column_advance_bits: column_advance.to_bits(),
            fallback_width_bits: fallback_width.to_bits(),
            mode,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct CachedPrintableAsciiSlot {
    key: PrintableAsciiAdvanceKey,
    advances: crate::display_row::builder::PrintableAsciiAdvances,
}

struct CachedFaceMetricsSlot {
    key: MetricsCacheKey,
    ascii_widths: Option<[f32; 128]>,
    ascii_vertical: CachedAsciiVerticalMetrics,
    observation: Option<FontMetricObservation>,
    printable_ascii: Option<CachedPrintableAsciiSlot>,
}

const FACE_METRICS_MRU_CAP: usize = 8;

/// A pixel size that has not entered the open yet: GNU's
/// `font_open_for_lface` multiplies it by `font_rescale_ratio (entity)` via
/// [`RequestedPx::open`], the ONLY conversion into an [`OpenedPx`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RequestedPx(f32);

impl RequestedPx {
    pub fn new(pixels: f32) -> Self {
        Self(pixels.max(1.0))
    }

    pub fn get(self) -> f32 {
        self.0
    }

    /// GNU `font_open_for_lface` (`src/font.c:3424`): multiply by the entity's
    /// `face-font-rescale-alist` `f64` ratio and truncate to integer device
    /// pixels. This is the single rescale site for every font open in the
    /// layout engine.
    #[cfg(test)]
    pub(crate) fn open(
        self,
        device_scale: neomacs_display_protocol::geometry::DeviceScale,
        entity: Option<&crate::font_backend::PlatformFontMetadata>,
        backend: neomacs_display_protocol::font::FontBackendKind,
        rules: &neovm_core::emacs_core::fontset::FontRescaleRules,
    ) -> OpenedPx {
        match entity {
            Some(metadata) => {
                let view = crate::font::rescale::entity_view(metadata, backend);
                OpenedPx(crate::font::rescale::rescaled_layout_px(
                    self.0,
                    device_scale,
                    &view,
                    rules,
                ))
            }
            None => OpenedPx(self.0.max(1.0 / device_scale.get())),
        }
    }

    pub(crate) fn open_cached(
        self,
        device_scale: neomacs_display_protocol::geometry::DeviceScale,
        entity: Option<&crate::font_backend::PlatformFontMetadata>,
        backend: neomacs_display_protocol::font::FontBackendKind,
        rules: &Arc<neovm_core::emacs_core::fontset::FontRescaleRules>,
        cache: &mut crate::font::rescale::RescaleRatioCache,
    ) -> OpenedPx {
        match entity {
            Some(metadata) => OpenedPx(crate::font::rescale::rescaled_layout_px_cached(
                self.0,
                device_scale,
                metadata,
                backend,
                rules,
                cache,
            )),
            None => OpenedPx(self.0.max(1.0 / device_scale.get())),
        }
    }
}

/// A pixel size at which a font is opened, or the size of an object that is
/// already open. It never passes through the rescale ratio again.
///
/// Sealed: callers cannot mint an `OpenedPx` from a requested size; only
/// [`RequestedPx::open`] or an already-opened font object produces one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OpenedPx(f32);

impl OpenedPx {
    /// Crate-internal constructor for an already-opened `FRAME_FONT` or an
    /// already-opened `font-object` whose pixel size is final.
    pub(crate) fn from_opened_object(pixels: f32) -> Self {
        Self(pixels.max(1.0))
    }

    /// Already-opened pixel size carried by a Lisp `font-object` (for glyph
    /// metric queries that must not apply `face-font-rescale-alist` again).
    pub fn from_opened_font_object_px(pixels: u32) -> Self {
        Self(pixels.max(1) as f32)
    }

    pub fn get(self) -> f32 {
        self.0
    }
}

/// The pixel-size authority of a font selection:
/// - [`FacePx::Requested`]: a face whose primary font has not been opened yet;
///   both primary and fontset fallbacks pass through [`RequestedPx::open`].
/// - [`FacePx::OpenedFrameFont`]: the default face's `FRAME_FONT`
///   (`src/xfaces.c:6025`); its primary font is final, while fontset fallbacks
///   still open fresh through `font_open_for_lface` (`src/fontset.c:668`).
/// - [`FacePx::OpenedFontObject`]: an already-opened font object being
///   re-measured for glyph metrics (never passes through rescale).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FacePx {
    Requested(RequestedPx),
    OpenedFrameFont(OpenedPx),
    OpenedFontObject(OpenedPx),
}

impl FacePx {
    pub fn get(self) -> f32 {
        match self {
            Self::Requested(px) => px.get(),
            Self::OpenedFrameFont(px) | Self::OpenedFontObject(px) => px.get(),
        }
    }

    pub fn is_primary_opened(self) -> bool {
        matches!(self, Self::OpenedFrameFont(_) | Self::OpenedFontObject(_))
    }

    #[cfg(test)]
    pub(crate) fn open_primary(
        self,
        device_scale: neomacs_display_protocol::geometry::DeviceScale,
        entity: Option<&crate::font_backend::PlatformFontMetadata>,
        backend: neomacs_display_protocol::font::FontBackendKind,
        rules: &neovm_core::emacs_core::fontset::FontRescaleRules,
    ) -> OpenedPx {
        match self {
            Self::Requested(px) => px.open(device_scale, entity, backend, rules),
            Self::OpenedFrameFont(px) | Self::OpenedFontObject(px) => {
                OpenedPx(px.get().max(1.0 / device_scale.get()))
            }
        }
    }

    pub(crate) fn open_primary_cached(
        self,
        device_scale: neomacs_display_protocol::geometry::DeviceScale,
        entity: Option<&crate::font_backend::PlatformFontMetadata>,
        backend: neomacs_display_protocol::font::FontBackendKind,
        rules: &Arc<neovm_core::emacs_core::fontset::FontRescaleRules>,
        cache: &mut crate::font::rescale::RescaleRatioCache,
    ) -> OpenedPx {
        match self {
            Self::Requested(px) => px.open_cached(device_scale, entity, backend, rules, cache),
            Self::OpenedFrameFont(px) | Self::OpenedFontObject(px) => {
                OpenedPx(px.get().max(1.0 / device_scale.get()))
            }
        }
    }

    /// Size authority for opening a fontset fallback entry for this face.
    /// An explicit `:size` on the entry is always a fresh request; an unsized
    /// entry uses the face height as a fresh request even on `OpenedFrameFont`
    /// (`src/fontset.c:668`, probe `k`), while `OpenedFontObject` stays final.
    pub(crate) fn fallback_open_size(self, explicit_spec_px: Option<f32>) -> Self {
        match explicit_spec_px {
            Some(px) => Self::Requested(RequestedPx::new(px)),
            None => match self {
                Self::Requested(px) => Self::Requested(px),
                Self::OpenedFrameFont(px) => Self::Requested(RequestedPx::new(px.get())),
                Self::OpenedFontObject(px) => Self::OpenedFontObject(px),
            },
        }
    }
}

/// Effective face attributes after inheritance, inline faces, and buffer remapping.
///
/// GNU `font_find_for_lface` uses this family for both ASCII and family-less
/// fontset rules. Explicit fontset families are resolved by `FontResolver`;
/// a fontset is a collection of rules, not a second inherited family string.
#[derive(Clone, Copy, Debug)]
pub struct RealizedFaceFontSelection<'a> {
    family: &'a str,
    foundry: Option<&'a str>,
    fontset_name: Option<&'a str>,
    weight: u16,
    italic: bool,
    slant: FontSlant,
    width: FontWidth,
    /// The size this face owns or requests. A default face carries the
    /// frame's opened size; a face still to be realized carries a request.
    size: FacePx,
    /// Realized fontset. `new` uses the implicit face so callers that are
    /// not measuring a frame face keep one shared order.
    fontset: crate::font::fallback_order::FaceFontsetId,
    /// Optional explicit `charset` text/overlay property remapped through
    /// `font-encoding-charset-alist` (GNU `src/fontset.c:984-1003, 1050-1065`).
    preferred_charset: Option<neovm_core::emacs_core::intern::SymId>,
}

impl<'a> RealizedFaceFontSelection<'a> {
    pub fn new(family: &'a str, weight: u16, italic: bool, font_size: f32) -> Self {
        Self {
            family,
            foundry: None,
            fontset_name: None,
            weight,
            italic,
            slant: if italic {
                FontSlant::Italic
            } else {
                FontSlant::Normal
            },
            width: FontWidth::Normal,
            size: FacePx::Requested(RequestedPx::new(font_size)),
            fontset: crate::font::fallback_order::FaceFontsetId::default(),
            preferred_charset: None,
        }
    }

    /// The default face owns an already-opened `FRAME_FONT`
    /// (`src/xfaces.c:6025`): its primary font is final, while fontset
    /// fallbacks still open fresh through `font_open_for_lface`.
    pub(crate) fn with_opened_frame_font_px(mut self, pixels: OpenedPx) -> Self {
        self.size = FacePx::OpenedFrameFont(pixels);
        self
    }

    /// An already-opened `font-object` being re-measured for glyph metrics
    /// (never passes through `face-font-rescale-alist`).
    pub fn with_opened_font_object_px(mut self, pixels: OpenedPx) -> Self {
        self.size = FacePx::OpenedFontObject(pixels);
        self
    }

    /// Replace the pixel size, keeping whether this face already owns an
    /// opened font. Frame cell geometry uses the frame domain's size; the
    /// open/request distinction must survive the replacement.
    pub(crate) fn with_px(mut self, pixels: f32) -> Self {
        self.size = match self.size {
            FacePx::OpenedFrameFont(_) => {
                FacePx::OpenedFrameFont(OpenedPx::from_opened_object(pixels))
            }
            FacePx::OpenedFontObject(_) => {
                FacePx::OpenedFontObject(OpenedPx::from_opened_object(pixels))
            }
            FacePx::Requested(_) => FacePx::Requested(RequestedPx::new(pixels)),
        };
        self
    }

    pub fn font_size(&self) -> f32 {
        self.size.get()
    }

    pub fn face_px(&self) -> FacePx {
        self.size
    }

    pub fn with_foundry(mut self, foundry: Option<&'a str>) -> Self {
        self.foundry = foundry.filter(|value| !value.is_empty());
        self
    }

    /// Optional base fontset name from the face's `:fontset` attribute.
    /// `None` (or empty / default fontset name) resolves against the default
    /// fontset directly.
    pub fn with_fontset_name(mut self, fontset_name: Option<&'a str>) -> Self {
        self.fontset_name = crate::font::resolver::normalize_fontset_name(fontset_name);
        self
    }

    pub fn with_slant(mut self, slant: FontSlant) -> Self {
        self.slant = slant;
        self.italic = slant.is_italic();
        self
    }

    pub fn with_width(mut self, width: FontWidth) -> Self {
        self.width = width;
        self
    }

    /// Name the ASCII face's realized fontset. `frame` keeps two frames'
    /// face 0 apart. `face_epoch` is `face_change_count` at realization.
    pub fn with_fontset(mut self, frame: u64, face: u32, face_epoch: u64) -> Self {
        self.fontset = crate::font::fallback_order::FaceFontsetId {
            frame,
            face,
            face_epoch,
        };
        self
    }

    /// Optional explicit `charset` text/overlay property (already remapped via
    /// `font-encoding-charset-alist`) matching GNU `src/fontset.c:984-1003`.
    pub fn with_preferred_charset(
        mut self,
        preferred_charset: Option<neovm_core::emacs_core::intern::SymId>,
    ) -> Self {
        self.preferred_charset = preferred_charset;
        self
    }

    #[cfg(test)]
    pub(crate) fn fontset_id(self) -> crate::font::fallback_order::FaceFontsetId {
        self.fontset
    }
}

/// The selection `(font-at)` and `internal-char-font` hand the host.
///
/// Both realized ids are required. A missing half stays on the implicit
/// fontset, which is the selection used when redisplay has not sealed a face
/// for this position.
pub fn selection_for_realized_fontset<'a>(
    family: &'a str,
    weight: u16,
    italic: bool,
    font_size: f32,
    frame: u64,
    realized_face: Option<u32>,
    realized_epoch: Option<u64>,
    frame_font: bool,
) -> RealizedFaceFontSelection<'a> {
    let selection = RealizedFaceFontSelection::new(family, weight, italic, font_size);
    let selection = match (realized_face, realized_epoch) {
        (Some(face), Some(epoch)) => selection.with_fontset(frame, face, epoch),
        _ => selection,
    };
    if frame_font {
        // The sealed face's primary font is FRAME_FONT (`src/xfaces.c:6025`):
        // font-at reports its opened size for primary glyphs, while fontset
        // fallbacks still open fresh through `font_open_for_lface`.
        selection.with_opened_frame_font_px(OpenedPx::from_opened_object(font_size))
    } else {
        selection
    }
}

type RealizedFaceFontCacheKey = MetricsCacheKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SymbolFontPolicyKey {
    use_primary_font: bool,
    char_script_table_identity: Option<usize>,
    char_script_table_generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SymbolFontPolicy {
    key: SymbolFontPolicyKey,
    symbol_ranges: Vec<(u32, u32)>,
}

impl Default for SymbolFontPolicy {
    fn default() -> Self {
        Self {
            key: SymbolFontPolicyKey {
                use_primary_font: false,
                char_script_table_identity: None,
                char_script_table_generation: 0,
            },
            symbol_ranges: Vec::new(),
        }
    }
}

/// Evaluator policy copied into a bounded measurement job; native handles stay
/// on the worker and no Lisp values or symbol IDs enter this snapshot.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DetachedFontPolicy {
    characters: std::sync::Arc<crate::font::resolver::FrozenCharacterPolicies>,
    symbols: SymbolFontPolicy,
    rescale_rules: std::sync::Arc<neovm_core::emacs_core::fontset::FontRescaleRules>,
    bytes: usize,
}

impl DetachedFontPolicy {
    pub(crate) fn merged(
        &self,
        other: &Self,
        query_limit: usize,
    ) -> Result<Self, crate::font::resolver::FontPolicyMergeError> {
        use crate::font::resolver::FontPolicyMergeError;
        if self.rescale_rules != other.rescale_rules {
            return Err(FontPolicyMergeError::Changed);
        }
        // An ASCII-only capture intentionally carries no live symbol-policy
        // authority. Its default placeholder must not override Unicode inputs.
        let symbols = if self.query_count() == 0 {
            &other.symbols
        } else if other.query_count() == 0 || self.symbols == other.symbols {
            &self.symbols
        } else {
            return Err(FontPolicyMergeError::Changed);
        };
        let characters =
            std::sync::Arc::new(self.characters.merged(&other.characters, query_limit)?);
        let bytes = Self::symbol_bytes(symbols)
            .and_then(|bytes| bytes.checked_add(characters.bytes()))
            .ok_or(FontPolicyMergeError::Budget)?;
        Ok(Self {
            characters,
            symbols: symbols.clone(),
            rescale_rules: std::sync::Arc::clone(&self.rescale_rules),
            bytes,
        })
    }

    fn symbol_bytes(symbols: &SymbolFontPolicy) -> Option<usize> {
        std::mem::size_of::<Self>().checked_add(
            symbols
                .symbol_ranges
                .len()
                .checked_mul(std::mem::size_of::<(u32, u32)>())?,
        )
    }

    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }
    pub(crate) fn query_count(&self) -> usize {
        self.characters.query_count()
    }
}

impl SymbolFontPolicy {
    fn uses_primary_font_for(&self, ch: char) -> bool {
        if !self.key.use_primary_font {
            return false;
        }
        let codepoint = ch as u32;
        let candidate = self
            .symbol_ranges
            .partition_point(|(_, end)| *end < codepoint);
        self.symbol_ranges
            .get(candidate)
            .is_some_and(|(start, end)| (*start..=*end).contains(&codepoint))
    }
}

/// Whether GNU's live symbol-font inputs changed effective font selection.
///
/// Keeping this distinct from the char-table mutation generation prevents an
/// unrelated char-table write from forcing layout and font-cache invalidation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymbolFontPolicyUpdate {
    Unchanged,
    Changed,
}

impl SymbolFontPolicyUpdate {
    #[must_use]
    pub const fn changed(self) -> bool {
        matches!(self, Self::Changed)
    }
}

/// Upper bound on `shaped_run_cache` entries before it is cleared, mirroring
/// GNU's bounded composition cache. Shaped runs are typically words or
/// property spans, so a frame's working set stays well under this; clearing on
/// overflow keeps memory bounded without per-entry LRU bookkeeping.
const SHAPED_RUN_CACHE_CAP: usize = 8192;

/// Native catalog replacement and font-opening preferences invalidate layout
/// together, but only catalog replacement changes font-file ownership/IDs.
#[must_use]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FontSelectionUpdate {
    pub catalog: crate::font::catalog::FontCatalogUpdate,
    pub rendering_changed: bool,
}

impl FontSelectionUpdate {
    #[must_use]
    pub const fn changed(self) -> bool {
        self.catalog.changed() || self.rendering_changed
    }

    #[must_use]
    pub const fn generation(self) -> neomacs_display_protocol::font::FontCatalogGeneration {
        self.catalog.generation()
    }
}

const OPEN_FACE_POLICY_CACHE_CAP: usize = 128;

/// Pre-resolution cache for [`FontMetricsService::open_face_font`], pinned to
/// the active `Arc<FontRescaleRules>` snapshot so rescale-rule changes
/// invalidate automatically without ABA pointer aliasing.
#[derive(Default)]
struct OpenFacePolicyCache {
    rules: Option<Arc<neovm_core::emacs_core::fontset::FontRescaleRules>>,
    entries: HashMap<MetricsCacheKey, Option<SelectedFontInfo>>,
}

impl OpenFacePolicyCache {
    fn clear(&mut self) {
        self.rules = None;
        self.entries.clear();
    }

    fn sync_rules(&mut self, rules: &Arc<neovm_core::emacs_core::fontset::FontRescaleRules>) {
        match &self.rules {
            Some(cached) if Arc::ptr_eq(cached, rules) => {}
            Some(cached) if **cached == **rules => {
                self.rules = Some(Arc::clone(rules));
            }
            _ => {
                self.rules = Some(Arc::clone(rules));
                self.entries.clear();
            }
        }
    }

    fn get(
        &mut self,
        key: &MetricsCacheKey,
        rules: &Arc<neovm_core::emacs_core::fontset::FontRescaleRules>,
    ) -> Option<&Option<SelectedFontInfo>> {
        self.sync_rules(rules);
        self.entries.get(key)
    }

    fn insert(
        &mut self,
        key: MetricsCacheKey,
        rules: &Arc<neovm_core::emacs_core::fontset::FontRescaleRules>,
        value: Option<SelectedFontInfo>,
    ) {
        self.sync_rules(rules);
        if self.entries.len() >= OPEN_FACE_POLICY_CACHE_CAP {
            self.entries.clear();
        }
        self.entries.insert(key, value);
    }
}

/// Cosmic-text based font metrics service.
///
/// Runs on the Emacs/layout thread. Shared selection is owned by
/// [`crate::font::resolver::FontResolver`], which asks a
/// [`crate::font_backend::FontBackend`] only for native candidates.
/// Generational compact intern ID for a [`RealizedFaceFontCacheKey`].
///
/// Pairing the recycled slot index with a monotonically increasing
/// [`std::num::NonZeroU32`] generation prevents ABA aliasing: once a slot is
/// pruned or cleared, any stale handle can never collide with a new key
/// assigned to the recycled slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct RealizedFaceKeyId {
    index: u32,
    generation: std::num::NonZeroU32,
}

const REALIZED_FACE_KEY_MRU_CAP: usize = 8;

enum RealizedFaceSlotState {
    Occupied(RealizedFaceFontCacheKey),
    Vacant,
}

struct RealizedFaceSlot {
    generation: std::num::NonZeroU32,
    state: RealizedFaceSlotState,
}

impl RealizedFaceSlot {
    #[inline]
    fn key_for(&self, generation: std::num::NonZeroU32) -> Option<&RealizedFaceFontCacheKey> {
        if self.generation != generation {
            return None;
        }
        match &self.state {
            RealizedFaceSlotState::Occupied(key) => Some(key),
            RealizedFaceSlotState::Vacant => None,
        }
    }
}

/// Bounded, prunable, generational interner mapping [`RealizedFaceFontCacheKey`]
/// to compact [`RealizedFaceKeyId`] handles with a zero-allocation borrowed MRU
/// fast path.
///
/// Pruned slots transition to [`RealizedFaceSlotState::Vacant`], bump their
/// generation, and recycle via `free_slots`, so surviving handles stay valid
/// while retired keys' owned strings are freed immediately and stale handles
/// can never alias recycled slots.
struct RealizedFaceKeyInterner {
    slots: Vec<RealizedFaceSlot>,
    free_slots: Vec<u32>,
    by_key: rustc_hash::FxHashMap<RealizedFaceFontCacheKey, RealizedFaceKeyId>,
    mru: Vec<RealizedFaceKeyId>,
    /// Floor generation for newly created slots after `clear()`, preventing
    /// handles created before a reset from aliasing handles created afterward.
    base_generation: std::num::NonZeroU32,
}

impl RealizedFaceKeyInterner {
    fn new() -> Self {
        Self {
            slots: Vec::new(),
            free_slots: Vec::new(),
            by_key: rustc_hash::FxHashMap::default(),
            mru: Vec::with_capacity(REALIZED_FACE_KEY_MRU_CAP),
            base_generation: std::num::NonZeroU32::MIN,
        }
    }

    fn clear(&mut self) {
        let max_gen = self
            .slots
            .iter()
            .map(|slot| slot.generation)
            .max()
            .unwrap_or(self.base_generation);
        self.base_generation = max_gen.checked_add(1).unwrap_or(std::num::NonZeroU32::MIN);
        self.slots.clear();
        self.free_slots.clear();
        self.by_key.clear();
        self.mru.clear();
    }

    #[inline]
    fn key_of(&self, id: RealizedFaceKeyId) -> Option<&RealizedFaceFontCacheKey> {
        self.slots
            .get(id.index as usize)
            .and_then(|slot| slot.key_for(id.generation))
    }

    fn fontset_of(
        &self,
        id: RealizedFaceKeyId,
    ) -> Option<&crate::font::fallback_order::FaceFontsetId> {
        self.key_of(id).map(|key| &key.fontset)
    }

    fn intern(
        &mut self,
        selection: RealizedFaceFontSelection<'_>,
        device_scale: neomacs_display_protocol::geometry::DeviceScale,
        generation: u64,
        build_key: impl FnOnce() -> RealizedFaceFontCacheKey,
    ) -> RealizedFaceKeyId {
        if let Some(mru_idx) = self.mru.iter().position(|&id| {
            self.key_of(id).is_some_and(|key| {
                key.matches_complete_realized_selection(selection, device_scale, generation)
            })
        }) {
            let id = self.mru[mru_idx];
            if mru_idx > 0 {
                self.mru[..=mru_idx].rotate_right(1);
            }
            return id;
        }
        let key = build_key();
        let id = if let Some(&existing) = self.by_key.get(&key) {
            existing
        } else if let Some(slot_idx) = self.free_slots.pop() {
            let slot = &mut self.slots[slot_idx as usize];
            debug_assert!(matches!(slot.state, RealizedFaceSlotState::Vacant));
            let id = RealizedFaceKeyId {
                index: slot_idx,
                generation: slot.generation,
            };
            slot.state = RealizedFaceSlotState::Occupied(key.clone());
            self.by_key.insert(key, id);
            id
        } else {
            let index =
                u32::try_from(self.slots.len()).expect("realized face key interner overflow");
            let id = RealizedFaceKeyId {
                index,
                generation: self.base_generation,
            };
            self.slots.push(RealizedFaceSlot {
                generation: self.base_generation,
                state: RealizedFaceSlotState::Occupied(key.clone()),
            });
            self.by_key.insert(key, id);
            id
        };
        if self.mru.len() >= REALIZED_FACE_KEY_MRU_CAP {
            self.mru.pop();
        }
        self.mru.insert(0, id);
        id
    }

    /// Reclaim every interned key whose fontset matches `drop_fontset`.
    fn prune(
        &mut self,
        drop_fontset: &impl Fn(&crate::font::fallback_order::FaceFontsetId) -> bool,
    ) {
        self.by_key.retain(|key, _| !drop_fontset(&key.fontset));
        for (idx, slot) in self.slots.iter_mut().enumerate() {
            let should_drop = match &slot.state {
                RealizedFaceSlotState::Occupied(key) => drop_fontset(&key.fontset),
                RealizedFaceSlotState::Vacant => false,
            };
            if should_drop {
                slot.state = RealizedFaceSlotState::Vacant;
                // Only recycle the slot if its generation can advance without
                // wrapping; a retired slot can never produce an ABA collision.
                if let Some(next_gen) = slot.generation.checked_add(1) {
                    slot.generation = next_gen;
                    self.free_slots.push(
                        u32::try_from(idx).expect("realized face key slot index fits in u32"),
                    );
                }
            }
        }
        let slots = &self.slots;
        self.mru.retain(|&id| {
            slots
                .get(id.index as usize)
                .and_then(|slot| slot.key_for(id.generation))
                .is_some()
        });
    }

    #[cfg(test)]
    fn live_len(&self) -> usize {
        self.by_key.len()
    }

    #[cfg(test)]
    fn slot_capacity_len(&self) -> usize {
        self.slots.len()
    }

    #[cfg(all(test, target_os = "linux"))]
    fn count_matching_fontset(
        &self,
        predicate: &impl Fn(&crate::font::fallback_order::FaceFontsetId) -> bool,
    ) -> usize {
        self.by_key
            .keys()
            .filter(|key| predicate(&key.fontset))
            .count()
    }
}

/// Cohesive owner of [`RealizedFaceKeyInterner`] and every cache indexed by
/// [`RealizedFaceKeyId`].
///
/// Keeping the interner and all ID-keyed maps behind one boundary enforces two
/// invariants by construction:
/// 1. [`Self::clear_all`] clears every ID-keyed cache together with the interner.
/// 2. [`Self::prune_fontsets`] prunes every ID-keyed cache before reclaiming
///    interned keys.
struct RealizedFaceCaches {
    keys: RealizedFaceKeyInterner,
    /// Complete realized face/fontset selection → single-char width.
    /// GNU's `use-default-font-for-symbols` branch can select the ASCII
    /// primary before fontset fallback, so both families belong in this key.
    /// A fallback width carries the same front stamp as `text_extents`.
    char_widths: rustc_hash::FxHashMap<(RealizedFaceKeyId, char), OrderStamped<f32>>,
    /// (Realized face/fontset selection, char) → exact materialized font.
    resolved_char_fonts:
        rustc_hash::FxHashMap<(RealizedFaceKeyId, char), OrderStamped<Option<LayoutFontHandle>>>,
    /// Cached `.notdef` materialization + advance width per realized face
    /// for characters proven absent from both the native backend and `fontdb`.
    notdef_fallbacks: rustc_hash::FxHashMap<RealizedFaceKeyId, (Option<LayoutFontHandle>, f32)>,
    /// (Realized face/fontset selection, non-ASCII char) → realized
    /// `ResolvedCharGlyph` stamped with `FallbackAnswerStamp`.
    non_ascii_glyphs: rustc_hash::FxHashMap<
        (RealizedFaceKeyId, char),
        OrderStamped<Option<neomacs_display_protocol::font::ResolvedCharGlyph>>,
    >,
    /// (Realized face/fontset selection, char) → GNU `text_extents` (unshaped
    /// ink box, advance, ascent, descent) for automatic composition gstrings.
    text_extents: rustc_hash::FxHashMap<
        (RealizedFaceKeyId, char),
        OrderStamped<Option<neomacs_font_materializer::GlyphTextMetrics>>,
    >,
    /// (Realized face/fontset selection, cluster text) → shaped glyphs with
    /// interned font identities. Nested by `RealizedFaceKeyId` so cluster
    /// lookup borrows `&str` with zero heap allocations on hit.
    resolved_clusters:
        rustc_hash::FxHashMap<RealizedFaceKeyId, rustc_hash::FxHashMap<String, CachedCluster>>,
    resolved_cluster_entries: usize,
}

impl RealizedFaceCaches {
    fn new() -> Self {
        Self {
            keys: RealizedFaceKeyInterner::new(),
            char_widths: rustc_hash::FxHashMap::default(),
            resolved_char_fonts: rustc_hash::FxHashMap::default(),
            notdef_fallbacks: rustc_hash::FxHashMap::default(),
            non_ascii_glyphs: rustc_hash::FxHashMap::default(),
            text_extents: rustc_hash::FxHashMap::default(),
            resolved_clusters: rustc_hash::FxHashMap::default(),
            resolved_cluster_entries: 0,
        }
    }

    fn clear_all(&mut self) {
        self.char_widths.clear();
        self.resolved_char_fonts.clear();
        self.notdef_fallbacks.clear();
        self.non_ascii_glyphs.clear();
        self.text_extents.clear();
        self.resolved_clusters.clear();
        self.resolved_cluster_entries = 0;
        self.keys.clear();
    }

    fn clear_point_dpi_caches(&mut self) {
        self.resolved_char_fonts.clear();
        self.char_widths.clear();
    }

    fn prune_fontsets(
        &mut self,
        drop_fontset: &impl Fn(&crate::font::fallback_order::FaceFontsetId) -> bool,
    ) {
        let keep_id = |id: RealizedFaceKeyId| {
            self.keys
                .fontset_of(id)
                .is_some_and(|fontset| !drop_fontset(fontset))
        };
        self.char_widths.retain(|(id, _), _| keep_id(*id));
        self.resolved_char_fonts.retain(|(id, _), _| keep_id(*id));
        self.non_ascii_glyphs.retain(|(id, _), _| keep_id(*id));
        self.notdef_fallbacks.retain(|id, _| keep_id(*id));
        self.text_extents.retain(|(id, _), _| keep_id(*id));
        self.resolved_clusters.retain(|id, _| keep_id(*id));
        self.resolved_cluster_entries = self
            .resolved_clusters
            .values()
            .map(rustc_hash::FxHashMap::len)
            .sum();
        self.keys.prune(drop_fontset);
    }

    fn get_cluster_mut(
        &mut self,
        face_key_id: RealizedFaceKeyId,
        text: &str,
    ) -> Option<&mut CachedCluster> {
        self.resolved_clusters
            .get_mut(&face_key_id)
            .and_then(|by_text| by_text.get_mut(text))
    }

    fn insert_cluster(
        &mut self,
        face_key_id: RealizedFaceKeyId,
        text: &str,
        cluster: CachedCluster,
        cap: usize,
    ) {
        if self.resolved_cluster_entries >= cap {
            self.resolved_clusters.clear();
            self.resolved_cluster_entries = 0;
        }
        let by_text = self.resolved_clusters.entry(face_key_id).or_default();
        if by_text.insert(text.to_string(), cluster).is_none() {
            self.resolved_cluster_entries += 1;
        }
    }

    #[cfg(all(test, target_os = "linux"))]
    fn entries_at_face_epoch(&self, epoch: u64) -> usize {
        let at = |fontset: &crate::font::fallback_order::FaceFontsetId| {
            fontset.frame != 0 && fontset.face_epoch == epoch
        };
        let id_at = |id: RealizedFaceKeyId| self.keys.fontset_of(id).is_some_and(at);
        let chars = self.char_widths.keys().filter(|(id, _)| id_at(*id)).count();
        let resolved = self
            .resolved_char_fonts
            .keys()
            .filter(|(id, _)| id_at(*id))
            .count()
            + self
                .non_ascii_glyphs
                .keys()
                .filter(|(id, _)| id_at(*id))
                .count()
            + self
                .notdef_fallbacks
                .keys()
                .filter(|id| id_at(**id))
                .count();
        let extents = self
            .text_extents
            .keys()
            .filter(|(id, _)| id_at(*id))
            .count();
        let clusters: usize = self
            .resolved_clusters
            .iter()
            .filter(|(id, _)| id_at(**id))
            .map(|(_, by_text)| by_text.len())
            .sum();
        let interned = self.keys.count_matching_fontset(&at);
        chars + resolved + extents + clusters + interned
    }

    #[cfg(all(test, target_os = "linux"))]
    fn live_entry_count(&self) -> usize {
        self.char_widths.len()
            + self.resolved_char_fonts.len()
            + self.non_ascii_glyphs.len()
            + self.notdef_fallbacks.len()
            + self.text_extents.len()
            + self.resolved_cluster_entries
            + self.keys.live_len()
    }
}

/// `FontSystem` materializes the selected exact file/index for shaping.
pub struct FontMetricsService {
    platform_faces: platform::PlatformFaceCache,
    /// Connection-wide opened-font metrics. Unbound workers and isolated
    /// services measure fonts without changing any graphical display.
    display_identity: Option<GraphicalDisplayIdentity>,
    /// Applied PGTK font-opening policy. Live connection observations take
    /// effect together with metric-cache invalidation at the next safe point.
    desktop_font_render_options: Option<neomacs_display_protocol::DesktopFontRenderOptions>,
    /// Typed native-catalog generation published with every realized frame.
    /// Only [`Self::synchronize_font_catalog`] advances it.
    font_catalog: crate::font::catalog::FontCatalog,
    font_system: FontSystem,
    /// Exact bitmap-font opener shared with the renderer. Backend handles stay
    /// inside the materializer and never enter the display protocol.
    bitmap_materializer: Option<neomacs_font_materializer::FontMaterializer>,
    /// Scale of the frame currently being laid out. It participates in every
    /// realization cache key because fixed-strike selection happens in device
    /// pixels while all published metrics remain logical.
    device_scale: neomacs_display_protocol::geometry::DeviceScale,
    /// The `face-font-rescale-alist` binding of the frame pass or host query
    /// currently being resolved. GNU reads the variable live at each open;
    /// Neomacs carries the value captured at the evaluator boundary in the
    /// request, never a process-global snapshot.
    rescale_rules: std::sync::Arc<neovm_core::emacs_core::fontset::FontRescaleRules>,
    /// Cache: face attrs → ASCII advance widths (chars 0-127)
    ascii_cache: HashMap<MetricsCacheKey, [f32; 128]>,
    /// Small inline MRU of recently resolved face-run metrics keyed by
    /// `MetricsCacheKey` so steady-state walks resolve a face's ASCII widths,
    /// vertical metrics, and aggregate observation without heap-allocating or
    /// hashing a `MetricsCacheKey` per item/char.
    face_metrics_mru: Vec<CachedFaceMetricsSlot>,
    /// Cohesive realized-face key interner and ID-keyed per-character/cluster
    /// caches (`char_widths`, `resolved_char_fonts`, `notdef_fallbacks`,
    /// `non_ascii_glyphs`, `text_extents`, `resolved_clusters`).
    realized_face_caches: RealizedFaceCaches,
    /// Cache: face attrs → font metrics (ascent, descent, etc.)
    metrics_cache: HashMap<MetricsCacheKey, FontMetricObservation>,
    /// Cache for pre-loading font files and resolving fontdb family names
    font_file_cache: FontFileCache,
    /// Cache: (face, run text) → shaped glyphs. A run is shaped by BOTH the
    /// measure pass (wrap/cursor advance) and the render pass (glyph
    /// production); this makes the second a cache hit so cosmic-text shapes
    /// each (run, face) once instead of twice. Keyed on the same integer-centipx
    /// face identity as the advance caches, so two runs with identical text but
    /// different faces never share an entry.
    ///
    /// Like the `ascii_cache`/`char_cache`/`metrics_cache`, entries are only
    /// valid for the current fontdb generation: `clear_caches` drops them on a
    /// font change, but non-Linux `prime_file` (reachable from `resolve_family` /
    /// `font_request_for_char`) can load a font mid-session WITHOUT invalidating
    /// the cache. Those hosts prime a face's file before shaping it, so a stale
    /// entry does not arise in practice; this matches the existing advance
    /// caches' unstated contract. The cached `font_id`/`glyph_id` are likewise
    /// only valid for that generation — production consumers read only
    /// `cluster_start`/`x_advance` (see `DisplayTextRunClusterAdvances`), so a
    /// stale entry degrades to a stale advance, never a wrong rasterized glyph.
    /// Do NOT thread the cached glyph ids into rasterization without adding
    /// fontdb-generation keying (cf. `font_match::resolve_weight_in_family`,
    /// which folds `db().len()` into its key for exactly this reason).
    shaped_run_cache: HashMap<
        (
            MetricsCacheKey,
            crate::text_shaper::TextShapeDirection,
            String,
        ),
        Vec<ShapedGlyph>,
    >,
    /// Entry cap for `shaped_run_cache` before clear-on-overflow. Defaults to
    /// `SHAPED_RUN_CACHE_CAP`; lowered by tests to exercise the overflow path.
    shaped_run_cache_cap: usize,
    /// Count of `(clear-face-cache)` calls since the last threshold check,
    /// mirroring GNU `static int clear_font_table_count` (`src/xfaces.c:344, 761`).
    clear_face_cache_count: usize,
    /// Number of actual cosmic-text shaping invocations (`shaped_run_cache`
    /// misses). Lets tests prove the measure/render double-shape is deduped.
    n_shape_calls: usize,
    /// Number of times `open_face_font` resolved/opened a face font on cache miss.
    #[cfg(test)]
    n_open_face_font_misses: usize,
    /// Number of times `realize_frame_char_fonts` missed its realized char-glyph
    /// cache and had to encode a glyph through swash/FreeType + measure advance.
    #[cfg(test)]
    n_realized_char_glyph_misses: usize,
    /// Shared GNU-compatible fontset policy and scoring over the active
    /// platform candidate backend (design §7).
    font_resolver: crate::font::resolver::FontResolver,
    /// Shaping engine behind the TextShaper seam (design §8).
    shaper: Box<dyn crate::text_shaper::TextShaper>,
    /// Cache: face attrs → the face's resolved primary font. Same generation
    /// contract as the other caches: cleared by `clear_caches`.
    resolved_face_font_cache: HashMap<MetricsCacheKey, Option<LayoutFontHandle>>,
    /// Cache: face attrs + pixel size → opened `SelectedFontInfo` for
    /// `open_face_font` (used by `window-body-width nil 'remap` and face-font
    /// host queries). Cleared by `clear_caches` and keyed by fontset/alternative-
    /// family generation + device scale.
    opened_face_font_cache: HashMap<MetricsCacheKey, Option<SelectedFontInfo>>,
    /// Pre-resolution cache for `open_face_font`, keyed by requested face
    /// attributes + fontset generation and pinned to the active rescale rules.
    /// Cleared on `clear_realized_face_fonts` (`clear-face-cache`) and
    /// `clear_measurement_caches` (`clear-font-cache`), so steady-state
    /// `(window-body-width nil 'remap)` skips `resolve_face_policy` and
    /// rescale regexes while `clear-face-cache` still re-evaluates `open_px`
    /// and reuses `opened_face_font_cache` when `open_px` is unchanged.
    open_face_policy_cache: OpenFacePolicyCache,
    /// Per-service memoization of `font_rescale_ratio`, pinned to the active
    /// `Arc<FontRescaleRules>` snapshot. Cleared by `clear_measurement_caches`.
    rescale_ratio_cache: crate::font::rescale::RescaleRatioCache,
    /// Owns lifetime-stable IDs and catalog-local canonical records together.
    /// Ordinary request/cache invalidation leaves these instances untouched.
    font_instances: FontInstanceInterner,
    /// Exact bitmap faces opened for coverage scans such as emoji filtering.
    /// Cache failures too; invalidation follows the native font catalog.
    coverage_bitmap_fonts:
        HashMap<ResolvedFontIdentity, Option<neomacs_font_materializer::OpenedFont>>,
    /// Cache: exact opened fallback font identity + size/render policy → its
    /// materialized `LayoutFontHandle`. Owned by this service and cleared by
    /// `clear_measurement_caches` on every catalog/render-option invalidation.
    interned_char_font_cache: HashMap<InternedCharFontKey, LayoutFontHandle>,
    /// Cache: exact native pixel-metric probe inputs → `FontPxMetrics`. Owned
    /// by this service and cleared by `clear_measurement_caches`.
    probed_px_metrics_cache:
        std::cell::RefCell<HashMap<ProbedPxMetricsKey, Option<crate::font::probe::FontPxMetrics>>>,
    /// Lazy union of codepoints covered by any face loaded in `self.font_system`,
    /// tagged with `font_system.db().len()` so any newly loaded face invalidates
    /// it automatically. Populated only after a platform-uncovered character
    /// shapes to `.notdef` so subsequent uncovered characters skip walking
    /// every fontdb face.
    fontdb_coverage: Option<(usize, crate::font_backend::FontCoveragePages)>,
    /// Cache: face style attrs → 128-slot ASCII table of realized frame
    /// `ResolvedCharGlyph` entries for `realize_frame_char_fonts`. ASCII
    /// selection and width depend only on face style (never fontsets or
    /// `symbol_font_policy`). Cleared by `clear_measurement_caches`.
    realized_ascii_char_glyph_cache: HashMap<
        MetricsCacheKey,
        Box<[Option<Option<neomacs_display_protocol::font::ResolvedCharGlyph>>; 128]>,
    >,
    /// Lookup from `ResolvedFontId` to `ResolvedFont` for entries cached in
    /// `realized_ascii_char_glyph_cache` / `realized_face_caches.non_ascii_glyphs`,
    /// avoiding per-frame `ResolvedFont` clones when `state.fonts` already has
    /// the id. Cleared by `clear_measurement_caches`.
    realized_fonts_by_id: HashMap<
        neomacs_display_protocol::font::ResolvedFontId,
        neomacs_display_protocol::font::ResolvedFont,
    >,
    /// Monotonic epoch bumped whenever measurement/fontset caches are cleared,
    /// invalidating any cached [`FrameBodyFontCache`].
    realized_cache_epoch: u64,
    /// Cache: complete face selection request → the synthetic family to use when
    /// fontconfig's chosen file differs from cosmic-text's own pick
    /// (`Some`), or `None` when they agree (the common case, no pinning).
    /// See [`Self::pinned_primary_family`].
    primary_pin_cache: HashMap<MetricsCacheKey, Option<&'static str>>,
    /// Complete platform answers for primary faces.  Keeping the exact match
    /// here prevents later stages from degrading it back into a file-only
    /// request or independently repeating platform selection.
    primary_match_cache: HashMap<MetricsCacheKey, Option<crate::font_backend::PlatformFontMatch>>,
    /// GNU `face_for_char`'s primary-font-before-fontset rule for characters
    /// classified as `symbol`. This owns numeric ranges, never a Lisp object.
    symbol_font_policy: SymbolFontPolicy,
    /// Frame and `face_change_count` the measurer copies onto each face.
    /// The id lives in the cache key, so replacing it leaves the old entries
    /// unmatched instead of clearing every frame's fontset.
    realized_fontset_frame: u64,
    realized_fontset_epoch: u64,
    /// Highest epoch this service has installed. Local caches prune on this
    /// mark. The process-wide high-water gates only the shared order map,
    /// because main records an epoch before the worker sees the snapshot.
    max_fontset_epoch: u64,
    /// Frames this service has measured. Frame deletion checks the set
    /// before walking the character caches.
    keyed_frames: rustc_hash::FxHashSet<u64>,
}

/// Whether primary-font pinning is enabled (default on). Pinning routes the
/// primary font through fontconfig's file choice — matching GNU/`find-font`,
/// which prefer a variable font over a same-family static face. Set
/// `NEOMACS_DISABLE_FONT_PIN` to fall back to cosmic-text/fontdb selection.
fn font_pin_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("NEOMACS_DISABLE_FONT_PIN").is_none())
}

/// Whether a gstring's text runs right-to-left, decided by its first strong
/// character — the same guess HarfBuzz makes when no direction is supplied.
/// GNU's `find_automatic_composition` passes Qnil as DIRECTION, so the font
/// driver's own guessed direction decides the gstring's RTL vs LTR handling.
fn gstring_text_is_rtl(text: &str) -> bool {
    use crate::bidi::{BidiClass, bidi_class};
    for ch in text.chars() {
        match bidi_class(ch) {
            BidiClass::L => return false,
            BidiClass::R | BidiClass::AL => return true,
            _ => {}
        }
    }
    false
}

impl Default for FontMetricsService {
    fn default() -> Self {
        Self::new()
    }
}

/// Process-wide symbol selection. The char-table write tick is not part of
/// it: `make-char-table` moves that tick without changing which characters
/// use the primary font.
fn process_symbol_policy_changed(use_primary_font: bool, symbol_ranges: &[(u32, u32)]) -> bool {
    struct Applied {
        use_primary_font: bool,
        symbol_ranges: Vec<(u32, u32)>,
    }
    static APPLIED: std::sync::OnceLock<std::sync::Mutex<Applied>> = std::sync::OnceLock::new();
    let applied = APPLIED.get_or_init(|| {
        std::sync::Mutex::new(Applied {
            use_primary_font: false,
            symbol_ranges: Vec::new(),
        })
    });
    let mut guard = applied
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.use_primary_font == use_primary_font && guard.symbol_ranges == symbol_ranges {
        false
    } else {
        guard.use_primary_font = use_primary_font;
        guard.symbol_ranges = symbol_ranges.to_vec();
        true
    }
}

/// `0` means the backend has no shared counter, so each `Changed` poll is
/// its own process-wide event. A non-zero value is one publication: only the
/// first service to advance the applied id clears orders.
///
/// `APPLIED` is one process-wide high-water mark. The generation must come
/// from the single native catalog counter compiled into this process: one
/// native backend type is built per target. Two independent non-zero
/// counters in one process would suppress each other's clears.
fn process_catalog_generation_changed(generation: u64) -> bool {
    if generation == 0 {
        return true;
    }
    static APPLIED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut seen = APPLIED.load(std::sync::atomic::Ordering::Acquire);
    loop {
        if generation <= seen {
            return false;
        }
        match APPLIED.compare_exchange(
            seen,
            generation,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        ) {
            Ok(_) => return true,
            Err(current) => seen = current,
        }
    }
}

fn process_render_options_changed(
    options: Option<neomacs_display_protocol::DesktopFontRenderOptions>,
) -> bool {
    static APPLIED: std::sync::OnceLock<
        std::sync::Mutex<Option<neomacs_display_protocol::DesktopFontRenderOptions>>,
    > = std::sync::OnceLock::new();
    let applied = APPLIED.get_or_init(|| std::sync::Mutex::new(None));
    let mut guard = applied
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if *guard == options {
        false
    } else {
        *guard = options;
        true
    }
}

/// Characters guaranteed to have neither Unicode space synthesis nor canonical
/// decomposition in HarfBuzz / rustybuzz when absent from every font's cmap.
///
/// By Unicode normalization stability, CJK Unified Ideographs (BMP and
/// Extensions A-I; excluding CJK Compatibility Ideographs `U+F900..=U+FAFF` and
/// `U+2F800..=U+2FA1F`, which decompose) and Private Use Area codepoints never
/// have canonical decompositions and are never space or default-ignorable
/// characters.
pub(crate) fn notdef_shortcut_eligible_char(ch: char) -> bool {
    matches!(
        u32::from(ch),
        0x3400..=0x4DBF     // CJK Unified Ideographs Extension A
        | 0x4E00..=0x9FFF   // CJK Unified Ideographs
        | 0xE000..=0xF8FF   // Private Use Area
        | 0x20000..=0x2A6DF // CJK Unified Ideographs Extension B
        | 0x2A700..=0x2B73F // CJK Unified Ideographs Extension C
        | 0x2B740..=0x2B81F // CJK Unified Ideographs Extension D
        | 0x2B820..=0x2CEAF // CJK Unified Ideographs Extension E
        | 0x2CEB0..=0x2EBEF // CJK Unified Ideographs Extension F
        | 0x2EBF0..=0x2EE5F // CJK Unified Ideographs Extension I
        | 0x30000..=0x323AF // CJK Unified Ideographs Extensions G & H
    )
}

/// Result of shaping one run through a realized face: carries the exact pixel
/// size actually handed to the shaper alongside the produced glyphs so cluster
/// publication cannot drift from the shaped advances (for instance when a
/// bitmap primary falls back to outline shaping at `selection.font_size()`).
/// Parse the direction operand passed to `font-shape-gstring` (GNU `hbfont_shape`,
/// `src/hbfont.c:442-454`): explicit `L2R` / `R2L` overrides character-based
/// inference; `nil` (or any unrecognized value) lets the shaper infer direction
/// from the run's characters.
fn gstring_shape_direction_from_lisp(
    direction: neovm_core::Value,
) -> crate::text_shaper::TextShapeDirection {
    match direction.as_symbol_name(neovm_core::tagged::SymbolMode::Positioned) {
        Some("L2R") => crate::text_shaper::TextShapeDirection::Ltr,
        Some("R2L") => crate::text_shaper::TextShapeDirection::Rtl,
        _ => crate::text_shaper::TextShapeDirection::Auto,
    }
}

fn gstring_direction_is_rtl(direction: crate::text_shaper::TextShapeDirection, text: &str) -> bool {
    match direction {
        crate::text_shaper::TextShapeDirection::Ltr => false,
        crate::text_shaper::TextShapeDirection::Rtl => true,
        crate::text_shaper::TextShapeDirection::Auto => gstring_text_is_rtl(text),
    }
}

/// Unshaped integer glyph extents stored in GNU `lglyph` slots 4..=8
/// (`LGLYPH_WIDTH`, `LGLYPH_LBEARING`, `LGLYPH_RBEARING`, `LGLYPH_ASCENT`,
/// `LGLYPH_DESCENT`; `src/hbfont.c:588-593`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShapedGlyphExtents {
    width: i64,
    lbearing: i64,
    rbearing: i64,
    ascent: i64,
    descent: i64,
}

impl ShapedGlyphExtents {
    fn fallback(advance_px: f32) -> Self {
        let width = advance_px.round() as i64;
        Self {
            width,
            lbearing: 0,
            rbearing: width.max(0),
            ascent: 0,
            descent: 0,
        }
    }
}

struct ShapedRealizedRun {
    glyphs: Vec<ShapedGlyph>,
    shaped_px: f32,
}

impl FontMetricsService {
    /// Shape one gstring through the font named by its header (issue #447):
    /// fills the gstring's glyph slots from the font's shaped output — the
    /// same contract as GNU's `font->driver->shape` (src/font.c
    /// Ffont_shape_gstring calls into the driver, then validates coverage
    /// and truncates).
    ///
    /// The gstring header carries the font object (family + pixel size) and
    /// the run's characters; each shaped glyph lands in a slot as
    /// `[from to char code width …]` with INCLUSIVE to, the code the font's
    /// shaped glyph id, and the pixel advance. Returns the shaped glyph
    /// count.
    pub fn shape_gstring_through_font(
        &mut self,
        gstring: &mut neovm_core::Value,
        direction: neovm_core::Value,
    ) -> neovm_core::emacs_core::font::GstringShapeOutcome {
        use neovm_core::emacs_core::font::{GstringShapeOutcome, font_object_descriptor};

        let slots: Vec<neovm_core::Value> = match gstring.as_vector_data() {
            Some(slots) => slots.to_vec(),
            None => return GstringShapeOutcome::NotShapable,
        };
        let Some(header) = slots.first().and_then(|header| header.as_vector_data()) else {
            return GstringShapeOutcome::NotShapable;
        };
        let Some(desc) = header
            .first()
            .and_then(|font| font_object_descriptor(&font))
        else {
            return GstringShapeOutcome::NotShapable;
        };
        // GNU `hbfont_shape` (`src/hbfont.c:420-434`) and `macfont_shape`
        // (`src/macfont.m:3107-3135`) shape the active glyph slots
        // (`LGSTRING_GLYPH(gstring, i)` up to the first `nil`) rather than
        // `header[1..]`. Lisp composers such as `hebrew-shape-gstring`
        // (`lisp/language/hebrew.el:200-220`) substitute precomposed glyphs
        // and shorten the active glyph run before calling `font-shape-gstring`.
        let mut chars = Vec::new();
        for glyph_slot in slots.iter().skip(2) {
            if glyph_slot.is_nil() {
                break;
            }
            let Some(lglyph) = glyph_slot.as_vector_data() else {
                return GstringShapeOutcome::NotShapable;
            };
            let Some(ch) = lglyph
                .get(2)
                .and_then(|v| v.as_int())
                .and_then(|code| u32::try_from(code).ok())
                .and_then(char::from_u32)
            else {
                return GstringShapeOutcome::NotShapable;
            };
            chars.push(ch);
        }
        if chars.is_empty() {
            return GstringShapeOutcome::NotShapable;
        }
        let text: String = chars.iter().collect();
        let pixel_size = desc.pixel_size.get() as f32;
        let shape_direction = gstring_shape_direction_from_lisp(direction);

        // Replay the exact opened font object when its outline asset is known
        // (file face or native CoreText/DirectWrite memory asset), preserving
        // exact weight/slant/face-index instead of re-matching by family name.
        let exact_asset = FontFileAsset::from_identity(&desc.identity)
            .map(FontOutlineAsset::File)
            .or_else(|| {
                self.font_resolver
                    .observe_exact_font(&desc.identity, &desc.family)
                    .map(|matched| matched.asset)
            });
        let shaped = if let Some(asset) = exact_asset.as_ref()
            && let Some(synthetic) = self.pin_outline_as_family(asset)
        {
            let mut attrs = Attrs::new()
                .family(Family::Name(synthetic))
                .weight(Weight(desc.weight))
                .stretch(font_width_to_cosmic_stretch(desc.width));
            if let Some(style) = font_slant_to_cosmic_style(desc.slant) {
                attrs = attrs.style(style);
            }
            let key = MetricsCacheKey::new_at_fontset_generation(
                &desc.identity.stable_key,
                desc.weight,
                desc.slant.is_italic(),
                pixel_size,
                self.device_scale,
                self.font_resolver.active_fontset_generation(),
            )
            .with_face_style(None, desc.slant, desc.width);
            self.shape_run_with_attrs_and_direction(
                &text,
                key,
                AttrsOwned::new(&attrs),
                pixel_size,
                shape_direction,
            )
        } else {
            self.shape_run_with_direction(
                &text,
                &desc.family,
                desc.weight,
                desc.slant.is_italic(),
                pixel_size,
                shape_direction,
            )
        };
        if shaped.is_empty() {
            return GstringShapeOutcome::Shaped(0);
        }
        let glyph_slot_capacity = slots.len().saturating_sub(2);
        if shaped.len() > glyph_slot_capacity {
            return GstringShapeOutcome::NeedLargerGlyphs;
        }

        // Cluster byte offsets -> inclusive character from/to, following
        // GNU's `hbfont_shape` (src/hbfont.c).  Every glyph of one cluster
        // shares the cluster's FROM/TO.  For an RTL run GNU's glyph buffer is
        // in visual order and hbfont distributes the cluster's characters
        // backwards (`incr = -1`), so a mark glyph precedes its base in the
        // gstring.  Our shaper returns each cluster's glyphs in logical
        // order; reverse the cluster's glyphs and walk its characters from TO
        // down to FROM so the slots match GNU's.
        let char_index_of_byte = |byte: usize| {
            let mut byte = byte.min(text.len());
            while byte > 0 && !text.is_char_boundary(byte) {
                byte -= 1;
            }
            text[..byte].chars().count()
        };
        let rtl = gstring_direction_is_rtl(shape_direction, &text);
        let last_char_idx = chars.len().saturating_sub(1);
        let mut cluster_first_glyph = 0usize;
        let mut slot_index = 0usize;
        while cluster_first_glyph < shaped.len() {
            let from_char = char_index_of_byte(shaped[cluster_first_glyph].cluster_start);
            let mut cluster_end_glyph = cluster_first_glyph + 1;
            while cluster_end_glyph < shaped.len()
                && char_index_of_byte(shaped[cluster_end_glyph].cluster_start) == from_char
            {
                cluster_end_glyph += 1;
            }
            let cluster_to = if cluster_end_glyph == shaped.len() {
                last_char_idx
            } else {
                char_index_of_byte(shaped[cluster_end_glyph].cluster_start).saturating_sub(1)
            };
            let glyph_count = cluster_end_glyph - cluster_first_glyph;
            for offset in 0..glyph_count {
                let (glyph, char_idx) = if rtl {
                    (
                        &shaped[cluster_end_glyph - 1 - offset],
                        cluster_to.saturating_sub(offset).max(from_char),
                    )
                } else {
                    (
                        &shaped[cluster_first_glyph + offset],
                        (from_char + offset).min(cluster_to.max(from_char)),
                    )
                };
                // GNU `hbfont_shape` (`src/hbfont.c:568-571`): when a Lisp
                // composer substituted a precomposed glyph and shortened the
                // active glyph run while setting a larger `LGLYPH_TO` on the
                // final glyph, preserve that wider `to` so display does not
                // re-emit the trailing characters.
                let preserved_to = slots
                    .get(2 + slot_index)
                    .and_then(|slot| slot.as_vector_data())
                    .and_then(|lglyph| lglyph.get(1).and_then(|v| v.as_int()))
                    .filter(|&prev_to| cluster_to == last_char_idx && prev_to > cluster_to as i64);
                let effective_to = preserved_to.unwrap_or(cluster_to as i64);
                let cluster_char = chars.get(char_idx).copied();
                let extents = self.shaped_glyph_extents(
                    glyph.font_id,
                    glyph.glyph_id,
                    pixel_size,
                    &desc.identity.variation_coords,
                    glyph.x_advance,
                );
                // GNU `hbfont_shape` (`src/hbfont.c:595-602`): attach
                // `[xoff yoff wadjust]` in slot 9 whenever shaping shifted the
                // glyph or changed its advance relative to unshaped metrics.
                // Round the unquantized HarfBuzz `offset_y` (negated to match
                // `yoff = -lround(pos[i].y_offset * position_unit)`) rather
                // than `glyph.y`, which `cosmic-text::LayoutGlyph::physical`
                // truncates toward zero.
                let xoff = glyph.position.offset_x.round() as i64;
                let yoff = (-glyph.position.offset_y).round() as i64;
                let wadjust = glyph.x_advance.round() as i64;
                let adjustment = if xoff != 0 || yoff != 0 || wadjust != extents.width {
                    neovm_core::Value::vector(vec![
                        neovm_core::Value::fixnum(xoff),
                        neovm_core::Value::fixnum(yoff),
                        neovm_core::Value::fixnum(wadjust),
                    ])
                } else {
                    neovm_core::Value::NIL
                };
                let slot_values = vec![
                    neovm_core::Value::fixnum(from_char as i64),
                    neovm_core::Value::fixnum(effective_to),
                    cluster_char.map_or(neovm_core::Value::NIL, |ch| {
                        neovm_core::Value::fixnum(ch as i64)
                    }),
                    neovm_core::Value::fixnum(i64::from(glyph.glyph_id)),
                    neovm_core::Value::fixnum(extents.width),
                    neovm_core::Value::fixnum(extents.lbearing),
                    neovm_core::Value::fixnum(extents.rbearing),
                    neovm_core::Value::fixnum(extents.ascent),
                    neovm_core::Value::fixnum(extents.descent),
                    adjustment,
                ];
                gstring.set_vector_slot(2 + slot_index, neovm_core::Value::vector(slot_values));
                slot_index += 1;
            }
            cluster_first_glyph = cluster_end_glyph;
        }
        GstringShapeOutcome::Shaped(shaped.len() as i64)
    }

    /// Compute GNU `font->driver->text_extents` (`src/hbfont.c:588-593`) for
    /// one shaped glyph index in `font_id` at `pixel_size`.
    fn shaped_glyph_extents(
        &self,
        font_id: fontdb::ID,
        glyph_id: u16,
        pixel_size: f32,
        variations: &[neomacs_display_protocol::font::FontVariationCoord],
        fallback_advance_px: f32,
    ) -> ShapedGlyphExtents {
        self.font_system
            .db()
            .with_face_data(font_id, |font_data, face_index| {
                let mut face = TtfFace::parse(font_data, face_index).ok()?;
                for variation in variations {
                    let tag = variation.tag().to_be_bytes();
                    let _ =
                        face.set_variation(ttf_parser::Tag::from_bytes(&tag), variation.value());
                }
                let units_per_em = face.units_per_em().max(1) as f32;
                let scale = pixel_size.max(1.0) / units_per_em;
                let gid = ttf_parser::GlyphId(glyph_id);
                let width = face
                    .glyph_hor_advance(gid)
                    .map(|adv| (adv as f32 * scale).round() as i64)
                    .unwrap_or_else(|| fallback_advance_px.round() as i64);
                let (lbearing, rbearing, ascent, descent) =
                    if let Some(bbox) = face.glyph_bounding_box(gid) {
                        (
                            (bbox.x_min as f32 * scale).floor() as i64,
                            (bbox.x_max as f32 * scale).ceil() as i64,
                            (bbox.y_max as f32 * scale).ceil() as i64,
                            (-(bbox.y_min as f32) * scale).ceil() as i64,
                        )
                    } else {
                        (0, 0, 0, 0)
                    };
                Some(ShapedGlyphExtents {
                    width,
                    lbearing,
                    rbearing,
                    ascent,
                    descent,
                })
            })
            .flatten()
            .unwrap_or_else(|| ShapedGlyphExtents::fallback(fallback_advance_px))
    }

    /// Create a new FontMetricsService.
    ///
    /// This scans the system font database, which can take tens of
    /// milliseconds. Should be lazily initialized on first use.
    pub fn new() -> Self {
        // Install native catalog observation before taking the font-system
        // snapshot. A change racing after this point is then visible through
        // the backend's per-service cursor and triggers a safe-point rebuild.
        let font_resolver = crate::font::resolver::FontResolver::platform_default();
        tracing::info!("FontMetricsService: initializing cosmic-text FontSystem");
        let font_system = configured_font_system();
        tracing::info!("FontMetricsService: FontSystem ready");
        Self::from_font_system_and_resolver(font_system, font_resolver)
    }

    #[inline]
    fn from_font_system_and_resolver(
        font_system: FontSystem,
        font_resolver: crate::font::resolver::FontResolver,
    ) -> Self {
        if font_system.db().is_empty() {
            // Diagnose once when the service is created, not once per glyph.
            // Native-selected bitmap fonts can still be materialized; outline
            // requests retain their missing-font results and degraded metrics.
            tracing::warn!("no scalable fonts in the native catalog; outline text is unavailable");
        }
        Self {
            display_identity: None,
            desktop_font_render_options: None,
            font_catalog: crate::font::catalog::FontCatalog::default(),
            font_system,
            bitmap_materializer: neomacs_font_materializer::FontMaterializer::new().ok(),
            device_scale: neomacs_display_protocol::geometry::DeviceScale::new(1.0)
                .expect("one is a valid device scale"),
            rescale_rules: std::sync::Arc::new(Default::default()),
            ascii_cache: HashMap::default(),
            platform_faces: platform::PlatformFaceCache::default(),
            face_metrics_mru: Vec::with_capacity(FACE_METRICS_MRU_CAP),
            realized_face_caches: RealizedFaceCaches::new(),
            metrics_cache: HashMap::default(),
            font_file_cache: FontFileCache::new(),
            shaped_run_cache: HashMap::default(),
            shaped_run_cache_cap: SHAPED_RUN_CACHE_CAP,
            clear_face_cache_count: 0,
            n_shape_calls: 0,
            #[cfg(test)]
            n_open_face_font_misses: 0,
            #[cfg(test)]
            n_realized_char_glyph_misses: 0,
            font_resolver,
            shaper: crate::text_shaper::default_text_shaper(),
            resolved_face_font_cache: HashMap::default(),
            opened_face_font_cache: HashMap::default(),
            open_face_policy_cache: OpenFacePolicyCache::default(),
            rescale_ratio_cache: crate::font::rescale::RescaleRatioCache::default(),
            font_instances: FontInstanceInterner::default(),
            coverage_bitmap_fonts: HashMap::default(),
            interned_char_font_cache: HashMap::default(),
            probed_px_metrics_cache: std::cell::RefCell::new(HashMap::default()),
            fontdb_coverage: None,
            realized_ascii_char_glyph_cache: HashMap::default(),
            realized_fonts_by_id: HashMap::default(),
            realized_cache_epoch: 0,
            primary_pin_cache: HashMap::default(),
            primary_match_cache: HashMap::default(),
            symbol_font_policy: SymbolFontPolicy::default(),
            realized_fontset_frame: 0,
            realized_fontset_epoch: 0,
            max_fontset_epoch: 0,
            keyed_frames: rustc_hash::FxHashSet::default(),
        }
    }

    pub(crate) fn realized_fontset_context(&self) -> (u64, u64) {
        (self.realized_fontset_frame, self.realized_fontset_epoch)
    }

    pub(crate) fn set_realized_fontset_context(&mut self, frame: u64, face_epoch: u64) {
        self.realized_fontset_frame = frame;
        self.realized_fontset_epoch = face_epoch;
        if frame != 0 {
            self.keyed_frames.insert(frame);
        }
        // Local caches follow this service's own mark. Main advances the
        // process mark before a worker snapshot exists, so the worker would
        // otherwise keep every epoch forever.
        if face_epoch > self.max_fontset_epoch {
            self.max_fontset_epoch = face_epoch;
            self.drop_local_fontsets(&|fontset| {
                fontset.frame != 0 && fontset.face_epoch < face_epoch
            });
        }
        // Shared orders move only when the process mark advances. A stale
        // context must not drop a newer epoch's group.
        if crate::font::fallback_order::note_fontset_epoch(face_epoch) {
            crate::font::fallback_order::prune_fallback_orders(&|fontset| {
                fontset.frame != 0 && fontset.face_epoch < face_epoch
            });
        }
    }

    pub(crate) fn keyed_fontset_frames(&self) -> impl Iterator<Item = u64> + '_ {
        self.keyed_frames.iter().copied()
    }

    /// Drop worker query keys from epochs older than `epoch` before the
    /// 512-query fit check. The fit check runs before context installation,
    /// so this has to happen first or history alone rebuilds the service.
    pub(crate) fn discard_stale_worker_queries(&mut self, epoch: u64) {
        self.font_resolver.discard_stale_worker_queries(epoch);
    }

    /// Drop one deleted frame's fontset groups and this service's copies.
    pub(crate) fn prune_dead_frame_fontsets(&mut self, live: impl Fn(u64) -> bool) {
        let before = self.keyed_frames.len();
        self.keyed_frames.retain(|frame| live(*frame));
        let drop_fontset = |fontset: &crate::font::fallback_order::FaceFontsetId| {
            fontset.frame != 0 && !live(fontset.frame)
        };
        if self.keyed_frames.len() < before {
            self.drop_local_fontsets(&drop_fontset);
        }
        crate::font::fallback_order::prune_fallback_orders(&drop_fontset);
    }

    /// See [`FontResolver::opened_fontset_fonts`].
    pub fn opened_fontset_fonts(
        &self,
        frame: neovm_core::window::FrameId,
    ) -> Vec<neovm_core::emacs_core::fontset::OpenedFontsetFonts> {
        self.font_resolver.opened_fontset_fonts(frame)
    }

    fn drop_local_fontsets(
        &mut self,
        drop_fontset: &impl Fn(&crate::font::fallback_order::FaceFontsetId) -> bool,
    ) {
        self.realized_face_caches.prune_fontsets(drop_fontset);
        self.font_resolver.prune_realized_fontsets(drop_fontset);
        self.realized_cache_epoch = self.realized_cache_epoch.wrapping_add(1);
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn entries_at_face_epoch(&self, epoch: u64) -> usize {
        self.realized_face_caches.entries_at_face_epoch(epoch)
            + self.font_resolver.entries_at_face_epoch(epoch)
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn realized_fontset_cache_len(&self) -> usize {
        self.realized_face_caches.live_entry_count()
            + self.font_resolver.realized_fontset_cache_len()
    }

    #[cfg(test)]
    pub(crate) fn capture_worker_font_policy(
        &self,
        requests: &[(&str, char, u16, bool, f32)],
        max_bytes: usize,
    ) -> Result<DetachedFontPolicy, crate::font::resolver::FontPolicyCaptureError> {
        let faced: Vec<_> = requests
            .iter()
            .map(|&(family, ch, weight, italic, size)| (family, ch, weight, italic, size, 0))
            .collect();
        self.capture_worker_font_policy_for_faces(&faced, max_bytes)
    }

    #[cfg(test)]
    pub(crate) fn capture_worker_font_policy_for_faces(
        &self,
        requests: &[(&str, char, u16, bool, f32, u32)],
        max_bytes: usize,
    ) -> Result<DetachedFontPolicy, crate::font::resolver::FontPolicyCaptureError> {
        let styled: Vec<_> = requests
            .iter()
            .map(|&(family, ch, weight, italic, size, face)| {
                let slant = if italic {
                    FontSlant::Italic
                } else {
                    FontSlant::Normal
                };
                (
                    family,
                    None,
                    None,
                    None,
                    ch,
                    weight,
                    slant,
                    FontWidth::Normal,
                    size,
                    face,
                )
            })
            .collect();
        self.capture_worker_font_policy_for_faces_and_primary(&[], &styled, max_bytes)
    }

    pub(crate) fn capture_worker_font_policy_for_faces_and_primary(
        &self,
        face_families: &[&str],
        requests: &[(
            &str,
            Option<&str>,
            Option<&str>,
            Option<neovm_core::emacs_core::SymId>,
            char,
            u16,
            FontSlant,
            FontWidth,
            f32,
            u32,
        )],
        max_bytes: usize,
    ) -> Result<DetachedFontPolicy, crate::font::resolver::FontPolicyCaptureError> {
        use crate::font::resolver::FontPolicyCaptureError;
        if requests.len() > 128 {
            return Err(FontPolicyCaptureError::Budget);
        }
        let ascii_symbols = SymbolFontPolicy::default();
        let symbols = if requests.is_empty() {
            &ascii_symbols
        } else {
            &self.symbol_font_policy
        };
        let symbol_bytes =
            DetachedFontPolicy::symbol_bytes(symbols).ok_or(FontPolicyCaptureError::Budget)?;
        let remaining = max_bytes
            .checked_sub(symbol_bytes)
            .ok_or(FontPolicyCaptureError::Budget)?;
        let (frame, face_epoch) = self.realized_fontset_context();
        let requests: Vec<_> = requests
            .iter()
            .map(
                |&(
                    family,
                    foundry,
                    fontset_name,
                    preferred_charset,
                    ch,
                    weight,
                    slant,
                    width,
                    size,
                    face,
                )| {
                    crate::font::resolver::WorkerFontsetPolicyRequest {
                        family,
                        foundry,
                        fontset_name,
                        preferred_charset,
                        ch,
                        weight,
                        slant,
                        width,
                        size: self.selection_size(size),
                        fontset: crate::font::fallback_order::FaceFontsetId {
                            frame,
                            face,
                            face_epoch,
                        },
                    }
                },
            )
            .collect();
        let characters =
            crate::font::resolver::FrozenCharacterPolicies::capture_for_fontsets_and_primary_families(
                face_families,
                &requests,
                remaining,
            )?;
        let bytes = symbol_bytes
            .checked_add(characters.bytes())
            .ok_or(FontPolicyCaptureError::Budget)?;
        Ok(DetachedFontPolicy {
            characters: std::sync::Arc::new(characters),
            symbols: symbols.clone(),
            rescale_rules: std::sync::Arc::clone(&self.rescale_rules),
            bytes,
        })
    }

    pub(crate) fn worker_font_policy_fits_cache(
        &self,
        policy: &DetachedFontPolicy,
        limit: usize,
    ) -> bool {
        self.font_resolver
            .worker_policy_fits_cache(&policy.characters, limit)
    }

    pub(crate) fn install_worker_font_policy(&mut self, policy: &DetachedFontPolicy) {
        self.set_face_font_rescale_rules(std::sync::Arc::clone(&policy.rescale_rules));
        // ASCII always selects its face's primary font. Keep the previous
        // symbol classifier/cache warm until a Unicode row actually needs it.
        // A char-table write moves the captured tick without changing which
        // characters use the primary font, so that tick must not cold-clear.
        if policy.query_count() != 0 {
            let selection_changed = self.symbol_font_policy.key.use_primary_font
                != policy.symbols.key.use_primary_font
                || self.symbol_font_policy.symbol_ranges != policy.symbols.symbol_ranges;
            if selection_changed {
                // Local only. Shared fallback orders belong to every frame.
                self.clear_local_caches();
            }
            if selection_changed || self.symbol_font_policy != policy.symbols {
                self.symbol_font_policy = policy.symbols.clone();
            }
        }
        self.font_resolver
            .install_worker_policy(policy.characters.clone());
    }

    pub(crate) fn worker_font_policy_missing(&self) -> bool {
        self.font_resolver.worker_policy_missing()
    }

    pub fn set_device_scale(
        &mut self,
        device_scale: neomacs_display_protocol::geometry::DeviceScale,
    ) {
        self.device_scale = device_scale;
    }

    /// Run `f` with `device_scale` and `rescale_rules` bound only for the
    /// duration of this query, restoring the previous values on return so a
    /// host query can never leak scale or rescale bindings into later calls.
    pub fn with_query_context<R>(
        &mut self,
        device_scale: neomacs_display_protocol::geometry::DeviceScale,
        rescale_rules: std::sync::Arc<neovm_core::emacs_core::fontset::FontRescaleRules>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let prev_scale = self.device_scale;
        let prev_rules = std::sync::Arc::clone(&self.rescale_rules);
        self.device_scale = device_scale;
        self.set_face_font_rescale_rules(rescale_rules);
        let result = f(self);
        self.device_scale = prev_scale;
        self.set_face_font_rescale_rules(prev_rules);
        result
    }

    /// Bind the opens that follow to RULES: the evaluator-side binding for a
    /// frame pass, or the one a host query carries. GNU reads
    /// `face-font-rescale-alist` per open; this is that per-request value.
    pub fn set_face_font_rescale_rules(
        &mut self,
        rules: std::sync::Arc<neovm_core::emacs_core::fontset::FontRescaleRules>,
    ) {
        self.font_resolver
            .set_face_font_rescale_rules(std::sync::Arc::clone(&rules));
        self.rescale_rules = rules;
    }

    pub(crate) fn face_font_rescale_rules(
        &self,
    ) -> &std::sync::Arc<neovm_core::emacs_core::fontset::FontRescaleRules> {
        &self.rescale_rules
    }

    /// Bind font openings to their graphical connection before using this
    /// service. Display labels can compare equal for independent connections,
    /// so every call replaces the binding.
    pub fn set_display_identity(&mut self, identity: GraphicalDisplayIdentity) {
        let options = identity.font_render_options();
        if self.desktop_font_render_options != options {
            self.desktop_font_render_options = options;
            platform::sync_resolver_desktop_render_options(&mut self.font_resolver, options);
            // A second service adopting render options the process already
            // applied must not wipe every frame's fallback order.
            if process_render_options_changed(options) {
                self.clear_caches();
            } else {
                self.clear_local_caches();
            }
            self.font_instances.invalidate_catalog_records();
        }
        self.display_identity = Some(identity);
    }

    /// Frame resolution for a float font-spec `:size`.
    ///
    /// Integer `:size` values are already pixels and do not read this. A
    /// change drops the character-font caches that stored the previous
    /// point-to-pixel opening; an unchanged dpi leaves them in place.
    pub fn set_point_dpi(&mut self, dpi: f32) {
        if self.font_resolver.set_point_dpi(dpi) {
            self.realized_face_caches.clear_point_dpi_caches();
            self.interned_char_font_cache.clear();
        }
    }

    /// Publish an actual successful exact-font probe through this service's
    /// connection binding. Failed and degraded observations must not call it.
    pub fn observe_opened_font_metrics(&self, ascent: i32, descent: i32) {
        // Only an actual successful font observation belongs here. In
        // particular, absent vertical metrics and glyph-box/line-height
        // fallbacks must not become a synthetic one-pixel display minimum.
        if ascent < 0 || descent < 0 || (ascent == 0 && descent == 0) {
            return;
        }
        if let Some(identity) = &self.display_identity {
            identity.observe_opened_font_metrics(ascent, descent);
        }
    }

    fn observe_opened_font_vertical_metrics(&self, metrics: Option<FontVerticalMetrics>) {
        let Some(metrics) = metrics else {
            return;
        };
        let ascent = f64::from(metrics.ascent);
        let descent = f64::from(metrics.descent);
        if !ascent.is_finite()
            || !descent.is_finite()
            || ascent < 0.0
            || descent < 0.0
            || ascent > f64::from(i32::MAX)
            || descent > f64::from(i32::MAX)
        {
            return;
        }
        self.observe_opened_font_metrics(ascent.round() as i32, descent.round() as i32);
    }

    #[must_use]
    pub const fn font_catalog_generation(
        &self,
    ) -> neomacs_display_protocol::font::FontCatalogGeneration {
        self.font_catalog.generation()
    }

    /// Stamp capturing every font-resolution input that can change shaped
    /// cluster output for a given face selection (catalog, active fontset,
    /// device scale, render options, and realized cache epoch).
    pub(crate) fn font_resolution_stamp(
        &self,
    ) -> (
        neomacs_display_protocol::font::FontCatalogGeneration,
        Option<neomacs_display_protocol::DesktopFontRenderOptions>,
        u64,
        u32,
        u64,
    ) {
        (
            self.font_catalog.generation(),
            self.desktop_font_render_options,
            self.font_resolver.active_fontset_generation(),
            self.device_scale.get().to_bits(),
            self.realized_cache_epoch,
        )
    }

    /// Apply one coalesced native catalog edge at an evaluator-thread safe
    /// point. Native file changes rebuild `FontSystem`: fontdb only appends
    /// when loading system fonts, retaining removed files otherwise. A PGTK
    /// preference change reopens metric observations without rescanning files.
    pub fn synchronize_font_catalog(&mut self) -> FontSelectionUpdate {
        use crate::font::catalog::FontCatalogChange;
        let native_change = self.font_resolver.poll_catalog_change();
        let options = self
            .display_identity
            .as_ref()
            .and_then(|identity| identity.font_render_options());
        let policy_changed = options != self.desktop_font_render_options;
        self.desktop_font_render_options = options;
        platform::sync_resolver_desktop_render_options(&mut self.font_resolver, options);
        let previous = self.font_catalog.generation();
        let update = FontSelectionUpdate {
            catalog: self.font_catalog.observe(native_change),
            rendering_changed: policy_changed,
        };
        if update.changed() {
            tracing::info!(
                target: "font_catalog",
                previous = previous.get(),
                current = update.generation().get(),
                native_change = matches!(native_change, FontCatalogChange::Changed),
                policy_changed,
                "refreshing layout font observations"
            );
            if matches!(native_change, FontCatalogChange::Changed) {
                #[cfg(not(test))]
                {
                    neomacs_font_materializer::reset_system_font_system(&mut self.font_system);
                }
                #[cfg(test)]
                {
                    self.font_system = self.test_catalog().font_system();
                }
                self.font_file_cache = FontFileCache::new();
            }
            // A native catalog publication drops every frame's orders once
            // per process. The pollers are the engine layout service
            // (`prepare_frame_font_inputs`) and the font-at host
            // (`PrimaryWindowDisplayHost::synchronized_font_metrics`). Each
            // still observes `Changed`, but the second observation of the
            // same generation only clears that service. Row workers do not
            // poll. They follow main's catalog generation through
            // `MeasurementRevision::rebuild_key`. A backend that reports
            // generation 0 has no shared counter, so each of its `Changed`
            // polls still clears globally.
            // A render edge drops orders only when this process has not
            // applied these options yet. Both keys update even when the
            // other edge also clears: skipping either one would leave the
            // next service believing that publication was still new.
            let native_changed = matches!(native_change, FontCatalogChange::Changed);
            let process_catalog_changed = native_changed
                && process_catalog_generation_changed(
                    self.font_resolver.published_catalog_generation(),
                );
            let process_rendering_changed =
                policy_changed && process_render_options_changed(options);
            let clear_orders = process_catalog_changed || process_rendering_changed;
            if clear_orders {
                self.clear_caches();
            } else {
                self.clear_local_caches();
            }
            // GNU ftcrfont_cached_font_ok rejects the old opened font when
            // GSettings options differ. Reobserve under its durable ID for a
            // settings edge as well as a replaced file/catalog edge.
            self.font_instances.invalidate_catalog_records();
        }
        update
    }

    /// Synchronize GNU's `use-default-font-for-symbols` selection input.
    ///
    /// The identity/generation check keeps steady-state redisplay O(1). A real
    /// policy change replaces the live Lisp table with owned ranges and drops
    /// all character-selection caches before reuse.
    #[must_use]
    pub fn synchronize_symbol_font_policy(
        &mut self,
        use_primary_font: bool,
        char_script_table: Option<neovm_core::emacs_core::Value>,
    ) -> SymbolFontPolicyUpdate {
        let key = SymbolFontPolicyKey {
            use_primary_font,
            char_script_table_identity: char_script_table.map(|table| table.bits()),
            char_script_table_generation:
                neovm_core::emacs_core::fontset::char_script_table_generation(),
        };
        if self.symbol_font_policy.key == key {
            return SymbolFontPolicyUpdate::Unchanged;
        }
        let symbol_ranges = if use_primary_font {
            neovm_core::emacs_core::fontset::symbol_script_ranges(char_script_table.as_ref())
        } else {
            Default::default()
        };
        self.apply_symbol_font_policy(key, symbol_ranges)
    }

    /// [`Self::synchronize_symbol_font_policy`] with the inputs already read
    /// by the calling Lisp thread (a routed worker request carries no Lisp
    /// value; S3b.1 class 1b-iii).
    pub fn synchronize_symbol_font_policy_ranges(
        &mut self,
        use_primary_font: bool,
        char_script_table_identity: Option<usize>,
        char_script_table_generation: u64,
        symbol_ranges: Vec<(u32, u32)>,
    ) -> SymbolFontPolicyUpdate {
        let key = SymbolFontPolicyKey {
            use_primary_font,
            char_script_table_identity,
            char_script_table_generation,
        };
        if self.symbol_font_policy.key == key {
            return SymbolFontPolicyUpdate::Unchanged;
        }
        let symbol_ranges = if use_primary_font {
            symbol_ranges
        } else {
            Default::default()
        };
        self.apply_symbol_font_policy(key, symbol_ranges)
    }

    fn apply_symbol_font_policy(
        &mut self,
        key: SymbolFontPolicyKey,
        symbol_ranges: Vec<(u32, u32)>,
    ) -> SymbolFontPolicyUpdate {
        let use_primary_font = key.use_primary_font;
        let selection_changed = self.symbol_font_policy.key.use_primary_font != use_primary_font
            || self.symbol_font_policy.symbol_ranges != symbol_ranges;
        self.symbol_font_policy = SymbolFontPolicy { key, symbol_ranges };
        if !selection_changed {
            return SymbolFontPolicyUpdate::Unchanged;
        }
        // The font-at host is a second service. Its first sync adopts the
        // policy main already applied, so only a process-wide change drops
        // the shared fallback orders.
        if process_symbol_policy_changed(
            self.symbol_font_policy.key.use_primary_font,
            &self.symbol_font_policy.symbol_ranges,
        ) {
            self.clear_caches();
        } else {
            self.clear_local_caches();
        }
        SymbolFontPolicyUpdate::Changed
    }

    /// Enumerate families through the same native backend that owns layout
    /// font selection on this platform.
    pub fn list_font_families(&self) -> Vec<crate::font_backend::FontFamilyName> {
        self.font_resolver.list_families()
    }

    /// Probe one selected collection face, reusing unchanged file metadata.
    /// Clearing this service's native caches also retires these observations.
    /// GNU `font_otf_capability` reads the opened font's GSUB/GPOS tables.
    /// The resolver owns the per-file probe cache (`:otf` matching needs the
    /// same observation), so this seam exports that one cached result.
    pub fn otf_capability_for_file(
        &mut self,
        file: &str,
        face_index: u32,
    ) -> Option<Arc<crate::font::probe::OtfCapability>> {
        self.font_resolver.otf_capability_for_file(file, face_index)
    }

    pub fn core_otf_capability_for_file(
        &mut self,
        file: &str,
        face_index: u32,
    ) -> Option<Arc<neovm_core::emacs_core::eval::FontOtfCapability>> {
        self.font_resolver
            .core_otf_capability_for_file(file, face_index)
    }

    pub fn resolve_font_entity(
        &self,
        query: &crate::font::resolver::FontEntityQuery,
    ) -> Option<crate::font::resolver::ResolvedFontEntity> {
        self.font_resolver.resolve_entity(query)
    }

    pub fn list_font_entities(
        &self,
        query: &crate::font::resolver::FontEntityQuery,
        constraints: &crate::font::resolver::FontEntityListConstraints,
        prefer: Option<(
            &crate::font::resolver::FontEntityQuery,
            &crate::font::resolver::FontEntityListConstraints,
        )>,
        maximum: Option<usize>,
    ) -> Vec<crate::font::resolver::ResolvedFontEntity> {
        self.font_resolver
            .list_entities(query, constraints, prefer, maximum)
    }

    #[allow(clippy::type_complexity)]
    pub fn try_visit_font_entities<E>(
        &self,
        query: &crate::font::resolver::FontEntityQuery,
        constraints: &crate::font::resolver::FontEntityListConstraints,
        prefer: Option<(
            &crate::font::resolver::FontEntityQuery,
            &crate::font::resolver::FontEntityListConstraints,
        )>,
        maximum: Option<usize>,
        filter: Option<
            &mut dyn FnMut(&crate::font::resolver::ListedFontCandidate) -> Result<bool, E>,
        >,
        visitor: &mut dyn FnMut(crate::font::resolver::ListedEntity) -> std::ops::ControlFlow<()>,
    ) -> Result<(), E> {
        self.font_resolver
            .try_visit_entities(query, constraints, prefer, maximum, filter, visitor)
    }

    /// Materialize a listed face on its first use.
    pub fn finalize_listed_face(
        &self,
        face: crate::font_backend::ListedFace,
    ) -> Option<crate::font_backend::PlatformFontMatch> {
        self.font_resolver.finalize_listed_face(face)
    }

    /// Inspect the exact selected face without fontset or family fallback.
    /// A failed materialization is unknown coverage, not a missing glyph.
    pub fn font_has_char_in_match(
        &mut self,
        matched: &crate::font_backend::PlatformFontMatch,
        ch: char,
    ) -> Option<bool> {
        if matched.metadata.size.is_fixed() {
            if !self.coverage_bitmap_fonts.contains_key(&matched.identity) {
                let opened = self.open_bitmap_font(matched, 16.0).ok();
                self.coverage_bitmap_fonts
                    .insert(matched.identity.clone(), opened);
            }
            return self
                .coverage_bitmap_fonts
                .get(&matched.identity)?
                .as_ref()
                .map(|font| font.glyph_for_char(ch).is_some());
        }
        self.font_has_char_in_asset(&matched.asset, ch)
    }

    fn font_has_char_in_asset(&mut self, asset: &FontOutlineAsset, ch: char) -> Option<bool> {
        let pinned = self
            .font_file_cache
            .pin_exact_asset(&mut self.font_system, asset)
            .ok()?;
        let font = self
            .font_system
            .get_font(pinned.fontdb_id(), cosmic_text::fontdb::Weight::NORMAL)?;
        Some(font.as_swash().charmap().map(ch) != 0)
    }

    /// Opened objects carry their complete identity, including collection
    /// selectors and native memory assets discovered through exact observation.
    pub fn font_has_char_in_identity(
        &mut self,
        identity: &ResolvedFontIdentity,
        ch: char,
    ) -> Option<bool> {
        if let Some(matched) = self.font_resolver.observe_exact_font(identity, "") {
            return self.font_has_char_in_match(&matched, ch);
        }
        let asset = FontOutlineAsset::File(FontFileAsset::from_identity(identity)?);
        self.font_has_char_in_asset(&asset, ch)
    }

    /// Unshaped metrics of the exact opened font, without fontset fallback.
    /// The provided font's pixel size uses an identity CTM, independently of
    /// the layout service's current device scale. Sized native faces are retained
    /// across batches until cache invalidation or eviction. Rendering options
    /// currently follow the service: the opened object does not retain them.
    pub fn font_glyph_metrics_in_identity(
        &mut self,
        identity: &ResolvedFontIdentity,
        font_size: f32,
        characters: &[u32],
    ) -> Result<Vec<Option<neomacs_font_materializer::GlyphTextMetrics>>, String> {
        self.platform_faces.glyph_text_metrics(
            &self.font_resolver,
            self.desktop_font_render_options,
            identity,
            font_size,
            characters,
        )
    }

    pub fn open_font_entity(
        &self,
        query: &crate::font::resolver::FontEntityQuery,
        pixel_size: u32,
    ) -> Option<crate::font::resolver::OpenedFontEntity> {
        let opened = self.font_resolver.open_entity(query, pixel_size)?;
        self.observe_opened_font_metrics(opened.metrics.ascent, opened.metrics.descent);
        Some(opened)
    }

    /// How a Lisp query opens `matched`, or `None` when its native driver
    /// opens nothing for that size (GNU's open returns nil).
    ///
    /// An exact size opens as is. A size of zero or less goes to the native
    /// driver, as GNU `font_open_entity` passes it to `open_font`.
    pub fn query_opening(
        &self,
        matched: &crate::font_backend::PlatformFontMatch,
        size: crate::font::sizing::OpeningPx,
    ) -> Option<crate::font_backend::QueryOpening> {
        match size {
            crate::font::sizing::OpeningPx::Exact(pixels) => {
                Some(crate::font_backend::QueryOpening::exact(pixels))
            }
            crate::font::sizing::OpeningPx::DriverChosen(requested) => {
                crate::font_backend::QueryOpening::driver_chosen(
                    self.font_resolver.open_driver_chosen(matched, requested),
                )
            }
        }
    }

    pub fn open_platform_entity_metrics(
        &self,
        matched: &crate::font_backend::PlatformFontMatch,
        pixel_size: u32,
        fallback_weight: Option<u16>,
    ) -> Option<crate::font::probe::FontPxMetrics> {
        let metrics =
            self.font_resolver
                .open_matched_entity_metrics(matched, pixel_size, fallback_weight)?;
        self.observe_opened_font_metrics(metrics.ascent, metrics.descent);
        Some(metrics)
    }

    pub fn probe_file_entity_metrics(
        &self,
        file: &str,
        pixel_size: u32,
        weight: Option<u16>,
    ) -> Option<crate::font::probe::FontPxMetrics> {
        let metrics = self
            .font_resolver
            .probe_file_entity_metrics(file, pixel_size, weight)?;
        self.observe_opened_font_metrics(metrics.ascent, metrics.descent);
        Some(metrics)
    }

    /// Select a frame face through GNU's inherited family/foundry preferences
    /// and materialize that exact winner, preserving its canonical family.
    pub fn open_face_font(
        &mut self,
        family: &str,
        foundry: Option<&str>,
        weight: u16,
        slant: FontSlant,
        width: FontWidth,
        pixel_size: u32,
    ) -> Option<SelectedFontInfo> {
        let (families, generation) = self.font_resolver.capture_face_family_policy(family)?;
        let font_size = pixel_size.max(1) as f32;
        let policy_key = MetricsCacheKey::new_at_fontset_generation(
            family,
            weight,
            slant.is_italic(),
            font_size,
            self.device_scale,
            generation,
        )
        .with_face_style(foundry, slant, width);
        if let Some(cached) = self
            .open_face_policy_cache
            .get(&policy_key, &self.rescale_rules)
        {
            return cached.clone();
        }
        // GNU reopens FRAME_FONT on every `set-frame-font` (`x_new_font`);
        // key the open cache by the size it actually opens at, never by the
        // rules, so a `clear-face-cache`/`set-frame-font` sequence reopens.
        let Some(matched) = self.font_resolver.resolve_face_policy(
            &families,
            foundry,
            weight,
            slant,
            width,
            self.selection_size(font_size),
        ) else {
            self.open_face_policy_cache
                .insert(policy_key, &self.rescale_rules, None);
            return None;
        };
        let open_px = RequestedPx::new(font_size).open_cached(
            self.device_scale,
            Some(&matched.metadata),
            self.font_resolver.backend_kind(),
            &self.rescale_rules,
            &mut self.rescale_ratio_cache,
        );
        let key = MetricsCacheKey::new_at_fontset_generation(
            family,
            weight,
            slant.is_italic(),
            open_px.get(),
            self.device_scale,
            generation,
        )
        .with_face_style(foundry, slant, width);
        if let Some(cached) = self.opened_face_font_cache.get(&key) {
            let result = cached.clone();
            self.open_face_policy_cache
                .insert(policy_key, &self.rescale_rules, result.clone());
            return result;
        }
        #[cfg(test)]
        {
            self.n_open_face_font_misses += 1;
        }
        let result = Some(matched).and_then(|matched| {
            self.open_platform_match_font_with_sizing(
                &matched,
                pixel_size,
                FacePx::OpenedFontObject(open_px),
            )
        });
        self.opened_face_font_cache.insert(key, result.clone());
        self.open_face_policy_cache
            .insert(policy_key, &self.rescale_rules, result.clone());
        result
    }

    /// Open one exact listed/matched platform face, as `open-font` on a font
    /// entity does.  The identity check refuses to silently return a
    /// different face when the family-only materialization cannot reproduce
    /// the caller's exact selector.
    pub fn open_platform_match_font(
        &mut self,
        matched: &crate::font_backend::PlatformFontMatch,
        pixel_size: u32,
    ) -> Option<SelectedFontInfo> {
        self.open_platform_match_font_with_sizing(
            matched,
            pixel_size,
            FacePx::Requested(RequestedPx::new(pixel_size.max(1) as f32)),
        )
    }

    /// `open-font` on a listed entity. GNU `Fopen_font` passes its size to
    /// `font_open_entity`, not `font_open_for_lface`, so
    /// `face-font-rescale-alist` does not apply a second time.
    pub fn open_platform_match_font_opened(
        &mut self,
        matched: &crate::font_backend::PlatformFontMatch,
        pixel_size: u32,
    ) -> Option<SelectedFontInfo> {
        self.open_platform_match_font_with_sizing(
            matched,
            pixel_size,
            FacePx::OpenedFontObject(OpenedPx::from_opened_font_object_px(pixel_size)),
        )
    }

    fn open_platform_match_font_with_sizing(
        &mut self,
        matched: &crate::font_backend::PlatformFontMatch,
        pixel_size: u32,
        face_px: FacePx,
    ) -> Option<SelectedFontInfo> {
        let font_size = pixel_size.max(1) as f32;
        let family = matched.metadata.family.clone();
        let weight = matched.weight().unwrap_or(400);
        let italic = matched.slant().is_italic();
        // Enumerated entities intentionally carry discovery metadata only.
        // Attach the selected backend's metrics at opening, as open_entity
        // does for font-info, before table fallbacks or first interning.
        let platform = self.font_resolver.with_native_metrics(matched.clone());
        let platform = self
            .font_resolver
            .classify_unknown_match_size(platform, self.selection_size(font_size))?;
        let platform = self.materialize_platform_match(platform)?;
        let open_px = face_px.open_primary_cached(
            self.device_scale,
            Some(&platform.metadata),
            self.font_resolver.backend_kind(),
            &self.rescale_rules,
            &mut self.rescale_ratio_cache,
        );
        let handle =
            self.materialize_platform_selection(Some(platform), &family, weight, italic, open_px)?;
        if handle.font.identity != matched.identity {
            return None;
        }
        Some(SelectedFontInfo {
            foundry: matched.metadata.foundry.clone(),
            resolved: handle.font,
            slant: handle.selector_slant,
            metrics: handle.px_metrics?.metrics(),
            glyph_code: None,
        })
    }

    #[must_use]
    pub(crate) const fn device_scale(&self) -> neomacs_display_protocol::geometry::DeviceScale {
        self.device_scale
    }

    fn cache_key(
        &self,
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
    ) -> MetricsCacheKey {
        MetricsCacheKey::new_at_fontset_generation(
            family,
            weight,
            italic,
            font_size,
            self.device_scale,
            self.font_resolver.active_fontset_generation(),
        )
    }

    #[cfg(test)]
    fn realized_face_font_cache_key(
        &self,
        selection: RealizedFaceFontSelection<'_>,
    ) -> RealizedFaceFontCacheKey {
        let mut key = self
            .cache_key(
                selection.family,
                selection.weight,
                selection.italic,
                selection.font_size(),
            )
            .with_face_style(selection.foundry, selection.slant, selection.width);
        key.fontset = selection.fontset;
        key.fontset_name = selection.fontset_name.map(str::to_owned);
        key.preferred_charset = selection.preferred_charset;
        key
    }

    /// Resolve a borrowed [`RealizedFaceFontSelection`] to its compact interned
    /// [`RealizedFaceKeyId`] without allocating on the hot MRU path.
    fn intern_realized_face_key(
        &mut self,
        selection: RealizedFaceFontSelection<'_>,
    ) -> RealizedFaceKeyId {
        let generation = self.font_resolver.active_fontset_generation();
        let device_scale = self.device_scale;
        self.realized_face_caches
            .keys
            .intern(selection, device_scale, generation, || {
                let mut key = MetricsCacheKey::new_at_fontset_generation(
                    selection.family,
                    selection.weight,
                    selection.italic,
                    selection.font_size(),
                    device_scale,
                    generation,
                )
                .with_face_style(
                    selection.foundry,
                    selection.slant,
                    selection.width,
                );
                key.fontset = selection.fontset;
                key.fontset_name = selection.fontset_name.map(str::to_owned);
                key.preferred_charset = selection.preferred_charset;
                key
            })
    }

    pub fn selection_size(&self, font_size: f32) -> crate::font_backend::FontSelectionSize {
        crate::font_backend::FontSelectionSize::new(font_size, self.device_scale)
    }

    /// GNU measures advances using the opened font's identity CTM, even when
    /// the surface needs a higher-resolution raster of those positioned glyphs.
    fn opened_font_metric_size(font_size: f32) -> crate::font_backend::FontSelectionSize {
        crate::font_backend::FontSelectionSize::new(
            font_size,
            neomacs_display_protocol::geometry::DeviceScale::ONE,
        )
    }

    /// Turn a fontdb face into the same durable identity vocabulary used by
    /// the active platform backend. This matters when shaping itself chooses
    /// a fallback: the renderer must not receive a misleading Fontconfig
    /// identity on CoreText or DirectWrite builds.
    fn fontdb_face_identity(
        &self,
        file: Option<&str>,
        face_index: u32,
        postscript_name: Option<String>,
        fallback_name: &str,
    ) -> ResolvedFontIdentity {
        let backend = self.font_resolver.backend_kind();
        match file {
            Some(path) if backend == FontBackendKind::Fontconfig => {
                ResolvedFontIdentity::from_file(path, face_index, postscript_name)
            }
            Some(path) => ResolvedFontIdentity::from_platform_file_with_variations(
                backend,
                path,
                face_index,
                postscript_name,
                Vec::new(),
            ),
            None => ResolvedFontIdentity::from_memory(
                backend,
                format!(
                    "mem:{}#{face_index}",
                    postscript_name.as_deref().unwrap_or(fallback_name)
                ),
                face_index,
                postscript_name,
            ),
        }
    }

    /// Register the exact font FILE (a specific face index of it) under a
    /// unique synthetic fontdb family, so `Attrs::family(Family::Name(..))`
    /// selects THAT face verbatim instead of cosmic-text re-picking among
    /// every face that shares the real family name.
    ///
    /// This is how we pin the file fontconfig chose: GNU/fontconfig prefer a
    /// variable font's named instance over a same-family static face, but
    /// cosmic-text/fontdb would pick the static exact-weight face. We load
    /// the file, clone the target face's metadata under a synthetic family,
    /// and drop the freshly-loaded originals so the real family name is not
    /// duplicated. Cached per `(file, index)`; returns the interned
    /// synthetic family name, or `None` if the file can't be loaded.
    fn pin_file_as_family(&mut self, file: &str, face_index: u32) -> Option<&'static str> {
        self.font_file_cache
            .pin_exact_face(&mut self.font_system, file, face_index)
            .ok()
            .map(neomacs_font_materializer::PinnedFontFace::family)
    }

    fn pin_outline_as_family(&mut self, asset: &FontOutlineAsset) -> Option<&'static str> {
        self.font_file_cache
            .pin_exact_asset(&mut self.font_system, asset)
            .ok()
            .map(neomacs_font_materializer::PinnedFontFace::family)
    }

    /// Resolve the effective font family name for a face.
    ///
    /// Linux's native-filtered catalog already admits the approved collection
    /// members. Loading the whole file here would reintroduce rejected siblings.
    /// Other hosts retain their legacy file priming; exact selected-face pinning
    /// is handled separately on all platforms.
    pub fn resolve_family(&mut self, emacs_family: &str, font_file_path: Option<&str>) -> String {
        platform::prime_family_font_file(
            &mut self.font_file_cache,
            &mut self.font_system,
            font_file_path,
        );
        emacs_family.to_string()
    }

    /// Build cosmic-text `Attrs` from face parameters.
    /// Mirrors the logic in `glyph_atlas.rs:face_to_attrs()`.
    ///
    /// When fontconfig's authoritative file for this (family, weight, slant)
    /// differs from what cosmic-text/fontdb would otherwise pick, pin
    /// fontconfig's file under a synthetic family so shaping and metrics use
    /// the same primary font GNU opens. In the common case (they agree) this
    /// is byte-identical to the plain path.
    fn build_attrs(
        &mut self,
        family: &str,
        weight: u16,
        slant: FontSlant,
        font_size: f32,
    ) -> AttrsOwned {
        if let Some(synthetic) =
            self.pinned_primary_family(family, weight, slant.is_italic(), font_size)
        {
            let effective_weight = crate::font::font_match::resolve_weight_in_family(
                &self.font_system,
                synthetic,
                weight,
                slant.is_italic(),
            );
            let mut attrs = Attrs::new()
                .family(Family::Name(synthetic))
                .weight(Weight(effective_weight));
            if let Some(style) = font_slant_to_cosmic_style(slant) {
                attrs = attrs.style(style);
            }
            return AttrsOwned::new(&attrs);
        }
        self.build_attrs_unpinned(family, weight, slant)
    }

    fn build_attrs_unpinned(&mut self, family: &str, weight: u16, slant: FontSlant) -> AttrsOwned {
        let mut attrs = Attrs::new();

        attrs = match crate::font::font_match::select_cosmic_family(&self.font_system, family) {
            crate::font::font_match::CosmicFamilySelection::Name(family) => {
                attrs.family(Family::Name(family))
            }
            crate::font::font_match::CosmicFamilySelection::Monospace => {
                attrs.family(Family::Monospace)
            }
            crate::font::font_match::CosmicFamilySelection::Serif => attrs.family(Family::Serif),
            crate::font::font_match::CosmicFamilySelection::SansSerif => {
                attrs.family(Family::SansSerif)
            }
        };

        // Font weight (CSS 100-900): clamp to closest available in this family.
        let effective_weight = crate::font::font_match::resolve_weight_in_family(
            &self.font_system,
            family,
            weight,
            slant.is_italic(),
        );
        attrs = attrs.weight(Weight(effective_weight));

        // Font style
        if let Some(style) = font_slant_to_cosmic_style(slant) {
            attrs = attrs.style(style)
        }

        AttrsOwned::new(&attrs)
    }

    /// Build attributes for an already-resolved character font. Platform
    /// identity wins over semantic family metadata: if the backend supplied a
    /// file face, pin that exact collection face and replay the resolved
    /// weight/style for its named instance.
    fn build_attrs_for_resolved_char(
        &mut self,
        resolved: &ResolvedCharFont,
        font_size: f32,
    ) -> Option<AttrsOwned> {
        if let Some(platform) = resolved.platform.as_ref() {
            let synthetic = self.pin_outline_as_family(&platform.asset)?;
            let mut attrs = Attrs::new()
                .family(Family::Name(synthetic))
                .weight(Weight(resolved.weight));
            if let Some(style) = font_slant_to_cosmic_style(resolved.slant) {
                attrs = attrs.style(style);
            }
            return Some(AttrsOwned::new(&attrs));
        }
        Some(self.build_attrs(&resolved.family, resolved.weight, resolved.slant, font_size))
    }

    /// Replay a materialized selection without semantic font matching.
    fn build_attrs_for_materialized_font(
        &mut self,
        materialized: &LayoutFontHandle,
    ) -> Option<AttrsOwned> {
        if matches!(materialized.source, LayoutFontSource::FreeTypeBitmap(_)) {
            return None;
        }
        if let Some(asset) = materialized.font.replay.outline_asset() {
            let synthetic = self.pin_outline_as_family(asset)?;
            let mut attrs = Attrs::new()
                .family(Family::Name(synthetic))
                .weight(Weight(materialized.font.weight));
            if let Some(style) = font_slant_to_cosmic_style(materialized.selector_slant) {
                attrs = attrs.style(style);
            }
            return Some(AttrsOwned::new(&attrs));
        }
        Some(self.build_attrs(
            &materialized.font.family,
            materialized.font.weight,
            materialized.selector_slant,
            materialized.font.pixel_size,
        ))
    }

    fn probe_resolved_font_metrics(
        &self,
        identity: &ResolvedFontIdentity,
        platform: Option<&crate::font_backend::PlatformFontMatch>,
        font_size: f32,
    ) -> Option<crate::font::probe::FontPxMetrics> {
        if let Some(metrics) =
            platform.and_then(|matched| self.font_resolver.cell_metrics(matched, font_size))
        {
            return Some(metrics);
        }
        let file = identity.file_path.as_deref()?;
        let explicit_weight = identity
            .variation_coords
            .iter()
            .find(|coord| coord.tag() == u32::from_be_bytes(*b"wght"))
            .map(|coord| coord.value());
        self.probe_font_px_metrics(
            file,
            identity.freetype_selector()?,
            font_size.round().max(1.0) as u32,
            explicit_weight,
        )
    }

    /// Native probes borrow the selected catalog's rendering-policy authority
    /// (reusing `FontResolver::render_options_cache` instead of repeating
    /// uncached `FcFontMatch` queries).
    pub fn probe_font_px_metrics(
        &self,
        file: &str,
        selector: u32,
        size: u32,
        weight: Option<f32>,
    ) -> Option<crate::font::probe::FontPxMetrics> {
        let key = ProbedPxMetricsKey {
            file: file.to_owned(),
            selector,
            pixel_size: size,
            weight_bits: weight.map(f32::to_bits),
            desktop_render_options: self.desktop_font_render_options,
            device_scale_bits: self.device_scale.get().to_bits(),
        };
        if let Some(&cached) = self.probed_px_metrics_cache.borrow().get(&key) {
            return cached;
        }
        let metrics = platform::probe_font_px_metrics(
            &self.font_resolver,
            self.desktop_font_render_options,
            file,
            selector,
            size,
            weight,
        );
        self.probed_px_metrics_cache
            .borrow_mut()
            .insert(key, metrics);
        metrics
    }

    #[cfg(all(test, target_os = "linux"))]
    fn native_render_options(
        &self,
        identity: &ResolvedFontIdentity,
        size: crate::font_backend::FontSelectionSize,
    ) -> Option<neomacs_font_materializer::fontconfig::FontRenderOptions> {
        platform::native_render_options(
            &self.font_resolver,
            self.desktop_font_render_options,
            identity,
            size,
        )
    }

    #[cfg(all(test, target_os = "linux"))]
    fn exact_metric_render_options(
        &self,
        identity: &ResolvedFontIdentity,
        size: crate::font_backend::FontSelectionSize,
        request: &crate::font::probe::ExactDeviceFontRequest<'_>,
    ) -> Result<
        neomacs_font_materializer::fontconfig::FontRenderOptions,
        crate::font::probe::DeviceFontProbeError,
    > {
        platform::exact_metric_render_options(
            &self.font_resolver,
            self.desktop_font_render_options,
            identity,
            size,
            request,
        )
    }

    #[cfg(all(test, target_os = "linux"))]
    fn device_glyph_advance(&self, materialized: &LayoutFontHandle, ch: char) -> Option<f32> {
        self.platform_faces.direct_glyph_advance(
            &self.font_resolver,
            self.desktop_font_render_options,
            materialized,
            ch,
        )
    }

    /// The rendering policy an outline face's record carries: the one its
    /// opened ASCII advances are measured with.
    fn face_raster_policy(
        &self,
        identity: &ResolvedFontIdentity,
        font_size: f32,
    ) -> neomacs_display_protocol::FaceRasterPolicy {
        platform::face_raster_policy(
            &self.font_resolver,
            identity,
            Self::opened_font_metric_size(font_size),
        )
    }

    fn probe_opened_font_ascii_advances(
        &self,
        identity: &ResolvedFontIdentity,
        font_size: f32,
    ) -> Option<std::sync::Arc<crate::font::probe::DeviceAsciiAdvances>> {
        let size = Self::opened_font_metric_size(font_size);
        platform::probe_opened_font_ascii_advances(
            &self.font_resolver,
            self.desktop_font_render_options,
            identity,
            size,
        )
    }

    fn materialized_font_has_char(&mut self, materialized: &LayoutFontHandle, ch: char) -> bool {
        match &materialized.source {
            LayoutFontSource::Swash(fontdb_id) => self
                .font_system
                .get_font(*fontdb_id, fontdb::Weight(materialized.font.weight))
                .is_some_and(|font| font.as_swash().charmap().map(ch) != 0),
            LayoutFontSource::FreeTypeBitmap(font) => font.glyph_for_char(ch).is_some(),
        }
    }

    /// The synthetic family to shape a primary (family, weight, italic)
    /// request through when fontconfig's file differs from cosmic-text's own
    /// pick, else `None` (agree → no pinning, unchanged behavior). Cached.
    fn pinned_primary_family(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
    ) -> Option<&'static str> {
        if !font_pin_enabled() {
            return None;
        }
        let key = self.cache_key(family, weight, italic, font_size);
        if let Some(&cached) = self.primary_pin_cache.get(&key) {
            return cached;
        }
        let result = self.compute_primary_pin(family, weight, italic, font_size);
        self.primary_pin_cache.insert(key, result);
        result
    }

    fn platform_primary_match(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
    ) -> Option<crate::font_backend::PlatformFontMatch> {
        let requested_slant = if italic {
            FontSlant::Italic
        } else {
            FontSlant::Normal
        };
        self.platform_face_match(
            family,
            None,
            weight,
            requested_slant,
            FontWidth::Normal,
            font_size,
        )
    }

    fn platform_face_match(
        &mut self,
        family: &str,
        foundry: Option<&str>,
        weight: u16,
        slant: FontSlant,
        width: FontWidth,
        font_size: f32,
    ) -> Option<crate::font_backend::PlatformFontMatch> {
        // Synthetic `neomacs-pin-*` families are internal fontdb handles from
        // `FontFileCache::pin_exact_face`; never route them into the native
        // catalog's unconstrained fallback pass.
        if family.starts_with("neomacs-pin-") {
            return None;
        }
        // Empty family in layout/resolved faces means "unspecified `:family`",
        // which resolves to `"monospace"` (matching `DisplayRowFace::from_resolved`,
        // `protocol_face_font_selection`, and `neomacs/src/main.rs`).
        let family = if family.trim().is_empty() {
            "monospace"
        } else {
            family
        };
        // Capture the alternative-family policy and its governing generation
        // atomically before computing the cache key (no TOCTOU, and isolated on
        // background worker threads).
        let (policy, generation) = self.font_resolver.capture_face_family_policy(family)?;
        self.platform_face_match_with_captured_policy(
            family, foundry, weight, slant, width, font_size, &policy, generation,
        )
    }

    fn platform_face_match_with_captured_policy(
        &mut self,
        family: &str,
        foundry: Option<&str>,
        weight: u16,
        slant: FontSlant,
        width: FontWidth,
        font_size: f32,
        policy: &super::policy::CapturedFontFamilyPolicy,
        generation: u64,
    ) -> Option<crate::font_backend::PlatformFontMatch> {
        let key = MetricsCacheKey::new_at_fontset_generation(
            family,
            weight,
            slant.is_italic(),
            font_size,
            self.device_scale,
            generation,
        )
        .with_face_style(foundry, slant, width);
        if let Some(cached) = self.primary_match_cache.get(&key) {
            return cached.clone();
        }
        let matched = self
            .font_resolver
            .resolve_face_policy(
                policy,
                foundry,
                weight,
                slant,
                width,
                self.selection_size(font_size),
            )
            .and_then(|matched| self.materialize_platform_match(matched));
        self.primary_match_cache.insert(key, matched.clone());
        matched
    }

    /// Confirm that one of the shared materializers can open a platform match
    /// before treating its identity as authoritative. Fixed bitmap faces are
    /// classified first so they never enter fontdb merely to produce an
    /// expected parse failure; outline/webfont failures remain actionable.
    fn materialize_platform_match(
        &mut self,
        matched: crate::font_backend::PlatformFontMatch,
    ) -> Option<crate::font_backend::PlatformFontMatch> {
        let weight_tag = u32::from_be_bytes(*b"wght");
        if matched
            .identity
            .variation_coords
            .iter()
            .any(|coord| coord.tag() != weight_tag)
        {
            tracing::warn!(
                target: "font_boundary",
                identity = %matched.identity.stable_key,
                "platform font uses variation axes not yet replayable by cosmic-text; using resolved fallback"
            );
            return None;
        }
        match matched.metadata.size {
            crate::font_backend::PlatformFontSize::Fixed { .. } => {
                if matched.asset.file().is_some() {
                    return Some(matched);
                }
                tracing::warn!(
                    target: "font_boundary",
                    identity = %matched.identity.stable_key,
                    "native-memory font unexpectedly advertised a fixed bitmap strike"
                );
                return None;
            }
            crate::font_backend::PlatformFontSize::Unknown => {
                tracing::warn!(
                    target: "font_boundary",
                    identity = %matched.identity.stable_key,
                    "platform font reached materialization with an unclassified size"
                );
                return None;
            }
            crate::font_backend::PlatformFontSize::Scalable => {}
        }
        if self.pin_outline_as_family(&matched.asset).is_none() {
            tracing::warn!(
                target: "font_boundary",
                identity = %matched.identity.stable_key,
                "no exact-font materializer accepted the platform font; using resolved fallback"
            );
            return None;
        }
        Some(matched)
    }

    fn open_bitmap_font(
        &self,
        matched: &crate::font_backend::PlatformFontMatch,
        font_size: f32,
    ) -> Result<
        neomacs_font_materializer::OpenedFont,
        neomacs_font_materializer::FontMaterializationError,
    > {
        self.bitmap_materializer
            .as_ref()
            .ok_or(neomacs_font_materializer::FontMaterializationError::BackendUnavailable)?
            .open(neomacs_font_materializer::FontOpenRequest {
                asset: matched.asset.file().ok_or(
                    neomacs_font_materializer::FontMaterializationError::ReplayMethodMismatch,
                )?,
                requested_layout_px: font_size,
                device_scale: self.device_scale,
                selected_device_ppem_26_6: matched.metadata.size.selected_device_ppem_26_6(),
                line_height: neomacs_font_materializer::BitmapLineHeightPolicy::GnuDefault,
                spacing: matched.metadata.fixed_spacing_policy(),
            })
    }

    /// Return this layout service's generation-local fontdb id for an exact
    /// platform match. The durable file/index identity is authoritative; no
    /// character is shaped here because a primary face may intentionally be
    /// symbols-only and contain neither ASCII nor space.
    fn fontdb_face_for_platform_match(
        &self,
        matched: &crate::font_backend::PlatformFontMatch,
    ) -> Option<PlatformFontDbFace> {
        if let Some(pinned) = self.font_file_cache.pinned_exact_asset(&matched.asset) {
            return Some(PlatformFontDbFace::Pinned(pinned.fontdb_id()));
        }
        let file = matched.asset.file()?;
        let path = file.path();
        let face_index = file.face_index();
        self.font_system.db().faces().find_map(|face| {
            let source_path = match &face.source {
                fontdb::Source::File(path) | fontdb::Source::SharedFile(path, _) => path,
                fontdb::Source::Binary(_) => return None,
            };
            (face.index == face_index
                && PathComparison::HOST.same_path(&source_path.to_string_lossy(), path))
            .then_some(PlatformFontDbFace::FileBacked(face.id))
        })
    }

    fn compute_primary_pin(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
    ) -> Option<&'static str> {
        let platform = self.platform_primary_match(family, weight, italic, font_size)?;
        let platform_file = platform.file_path()?.to_string();
        let platform_index = platform.identity.file_face_index();
        // What file would cosmic-text/fontdb pick on its own?
        let cosmic = self.cosmic_primary_probe(family, weight, italic)?;
        // GNU's platform font backend is authoritative for the complete
        // primary identity.  A matching path is insufficient: named variable
        // instances and collection faces commonly share one file.
        // Two catalogs can spell one file differently (DirectWrite and the
        // directory walk on Windows); the file system decides sameness.
        if cosmic.face_index == platform_index
            && PathComparison::HOST.same_path(&cosmic.file, &platform_file)
        {
            return None;
        }
        tracing::debug!(
            target: "font_boundary",
            family,
            weight,
            italic,
            platform_file = %platform_file,
            platform_index,
            cosmic_file = %cosmic.file,
            cosmic_index = cosmic.face_index,
            "primary-font pin: platform and fontdb disagree; pinning exact platform face"
        );
        self.pin_file_as_family(&platform_file, platform_index)
    }

    /// The font file cosmic-text/fontdb selects on its own for this request
    /// (probe by shaping a representative ASCII glyph, unpinned).
    #[cfg(test)]
    fn cosmic_probe_file(&mut self, family: &str, weight: u16, italic: bool) -> Option<String> {
        self.cosmic_primary_probe(family, weight, italic)
            .map(|probe| probe.file)
    }

    fn cosmic_primary_probe(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
    ) -> Option<CosmicPrimaryProbe> {
        if self.font_system.db().is_empty() {
            return None;
        }
        let slant = if italic {
            FontSlant::Italic
        } else {
            FontSlant::Normal
        };
        let attrs = self.build_attrs_unpinned(family, weight, slant);
        let metrics = safe_metrics(24.0, 24.0 * 1.3);
        let mut buffer = Buffer::new_empty(metrics);
        buffer.set_size(&mut self.font_system, Some(96.0), Some(48.0));
        buffer.set_text(
            &mut self.font_system,
            "n",
            &attrs.as_attrs(),
            cosmic_text::Shaping::Advanced,
            None,
        );
        buffer.shape_until_scroll(&mut self.font_system, false);
        let font_id = buffer
            .layout_runs()
            .find_map(|run| run.glyphs.iter().next())?
            .physical((0.0, 0.0), 1.0)
            .cache_key
            .font_id;
        let face = self.font_system.db().face(font_id)?;
        Some(CosmicPrimaryProbe {
            file: fontdb_face_file(face)?,
            face_index: face.index,
        })
    }

    fn selected_font_id_and_space_width(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
    ) -> (Option<fontdb::ID>, f32) {
        // Shaping the requested space requires at least one catalog face.
        // Preserve this selector's fallible contract when no native fonts
        // are installed instead of panicking in shaping.
        if self.font_system.db().faces().next().is_none() {
            return (None, 0.0);
        }
        let attrs = self.build_attrs(
            family,
            weight,
            if italic {
                FontSlant::Italic
            } else {
                FontSlant::Normal
            },
            font_size,
        );
        let metrics = safe_metrics(font_size, font_size * 1.3);
        let mut buffer = Buffer::new_empty(metrics);
        buffer.set_size(
            &mut self.font_system,
            Some(font_size * 4.0),
            Some(font_size * 2.0),
        );
        buffer.set_text(
            &mut self.font_system,
            " ",
            &attrs.as_attrs(),
            cosmic_text::Shaping::Advanced,
            None,
        );
        buffer.shape_until_scroll(&mut self.font_system, false);

        for run in buffer.layout_runs() {
            if let Some(glyph) = run.glyphs.first() {
                return (
                    Some(glyph.physical((0.0, 0.0), 1.0).cache_key.font_id),
                    round_integer_advance_px(glyph.w),
                );
            }
        }

        (None, round_integer_advance_px(font_size * 0.6))
    }

    /// Shape a run of `text` with the given face attributes and return its
    /// glyphs in visual order, with positions, advances, and source-cluster
    /// byte ranges.
    ///
    /// This is the layout-side counterpart of GNU's `font-shape-gstring` and
    /// the font driver's `->shape` method: it runs cosmic-text's
    /// `Shaping::Advanced` (HarfBuzz-class) so contextual scripts (Arabic
    /// joining, Indic reordering) and ligatures resolve correctly across the
    /// whole run rather than per character. The cluster byte ranges map each
    /// glyph back to the characters it covers, which a composed glyph row
    /// needs for cursor positioning. Returns an empty vec for empty text.
    pub fn shape_run(
        &mut self,
        text: &str,
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
    ) -> Vec<ShapedGlyph> {
        self.shape_run_with_direction(
            text,
            family,
            weight,
            italic,
            font_size,
            crate::text_shaper::TextShapeDirection::Auto,
        )
    }

    fn shape_run_with_direction(
        &mut self,
        text: &str,
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
        direction: crate::text_shaper::TextShapeDirection,
    ) -> Vec<ShapedGlyph> {
        if text.is_empty() {
            return Vec::new();
        }
        let metrics_key = self.cache_key(family, weight, italic, font_size);
        let attrs = self.build_attrs(
            family,
            weight,
            if italic {
                FontSlant::Italic
            } else {
                FontSlant::Normal
            },
            font_size,
        );
        self.shape_run_with_attrs_and_direction(text, metrics_key, attrs, font_size, direction)
    }

    /// Minimum representable logical pixel size for the active device scale
    /// (1 device pixel, matching `rescale::rescaled_layout_px_with_ratio`),
    /// including sub-1x scales (`DeviceScale` guarantees finite `> 0.0`).
    #[inline]
    fn min_logical_font_px(&self) -> f32 {
        1.0 / self.device_scale.get()
    }

    #[inline]
    fn clamp_logical_font_px(&self, logical_px: f32) -> f32 {
        let min_px = self.min_logical_font_px();
        if logical_px.is_finite() && logical_px > 0.0 {
            logical_px.max(min_px)
        } else {
            min_px
        }
    }

    /// Shape a run through the fontset attached to one realized face.
    ///
    /// The face's primary family owns ASCII.  A non-ASCII representative
    /// character is resolved from the face's base fontset first, and the
    /// resulting exact platform font is then used for the whole cluster. This
    /// is the shaping counterpart of [`Self::char_width_for_realized_face`];
    /// keeping both behind the same typed selection prevents measurement and
    /// finished-frame font publication from choosing different fonts.
    pub fn shape_run_for_realized_face(
        &mut self,
        text: &str,
        selection: RealizedFaceFontSelection<'_>,
    ) -> Vec<ShapedGlyph> {
        self.shape_run_for_realized_face_with_px(text, selection)
            .glyphs
    }

    fn shape_run_for_realized_face_with_px(
        &mut self,
        text: &str,
        selection: RealizedFaceFontSelection<'_>,
    ) -> ShapedRealizedRun {
        let fallback_px = self.clamp_logical_font_px(selection.font_size());
        if text.is_empty() {
            return ShapedRealizedRun {
                glyphs: Vec::new(),
                shaped_px: fallback_px,
            };
        }

        let representative = crate::composition::representative_char_for_cluster(text);
        let materialized = match representative {
            Some(ch) => self.materialized_font_for_realized_face_char(ch, selection),
            None => self.materialized_font_for_face_style_with_sizing(
                selection.family,
                selection.foundry,
                selection.weight,
                selection.slant,
                selection.width,
                selection.face_px(),
            ),
        };
        let Some(materialized) = materialized else {
            return ShapedRealizedRun {
                glyphs: self.shape_run(
                    text,
                    selection.family,
                    selection.weight,
                    selection.italic,
                    selection.font_size(),
                ),
                shaped_px: fallback_px,
            };
        };
        let Some(attrs) = self.build_attrs_for_materialized_font(&materialized) else {
            // Bitmap fonts cannot enter the outline shaper. The caller's
            // composition path handles simple bitmap copies separately; for
            // a complex run, retain the explicit primary-font fallback.
            return ShapedRealizedRun {
                glyphs: self.shape_run(
                    text,
                    selection.family,
                    selection.weight,
                    selection.italic,
                    selection.font_size(),
                ),
                shaped_px: fallback_px,
            };
        };
        // Keyed by the materialized font, not the face. A fallback move that
        // selects a different font misses this cache. The face-keyed caches
        // above (`resolved_char_font_cache`, `resolved_cluster_cache`,
        // `text_extents_cache`) carry the fallback-front stamp instead.
        // Shape at the materialized font's opened/rescaled pixel size rather
        // than the face's unrescaled request so `face-font-rescale-alist` and
        // fontset `:size` overrides apply identically to clusters and scalars,
        // using the device-pixel floor (1 device px) rather than a 1 logical px
        // floor that would diverge from rasterization on HiDPI.
        let shaped_px = self.clamp_logical_font_px(materialized.font.pixel_size);
        let materialized_width =
            FontWidth::from_gnu_numeric(materialized.font.width).unwrap_or(selection.width);
        let key = MetricsCacheKey::new_at_fontset_generation(
            &materialized.font.identity.stable_key,
            materialized.font.weight,
            materialized.selector_slant.is_italic(),
            shaped_px,
            self.device_scale,
            self.font_resolver.active_fontset_generation(),
        )
        .with_face_style(None, materialized.selector_slant, materialized_width);
        ShapedRealizedRun {
            glyphs: self.shape_run_with_attrs(text, key, attrs, shaped_px),
            shaped_px,
        }
    }

    fn shape_run_with_attrs(
        &mut self,
        text: &str,
        metrics_key: MetricsCacheKey,
        attrs: AttrsOwned,
        font_size: f32,
    ) -> Vec<ShapedGlyph> {
        self.shape_run_with_attrs_and_direction(
            text,
            metrics_key,
            attrs,
            font_size,
            crate::text_shaper::TextShapeDirection::Auto,
        )
    }

    fn shape_run_with_attrs_and_direction(
        &mut self,
        text: &str,
        metrics_key: MetricsCacheKey,
        attrs: AttrsOwned,
        font_size: f32,
        direction: crate::text_shaper::TextShapeDirection,
    ) -> Vec<ShapedGlyph> {
        let key = (metrics_key, direction, text.to_string());
        if let Some(cached) = self.shaped_run_cache.get(&key) {
            return cached.clone();
        }
        self.n_shape_calls += 1;
        let shaped_size = self.clamp_logical_font_px(font_size);
        let mut glyphs = self.shaper.shape_run(
            &mut self.font_system,
            text,
            &attrs.as_attrs(),
            shaped_size,
            shaped_size * 1.3,
            direction,
        );
        let mut policies = HashMap::default();
        for glyph in &glyphs {
            if !policies.contains_key(&glyph.font_id) {
                let policy = self
                    .resolved_font_from_fontdb_id(glyph.font_id, font_size)
                    .map(|font| font.glyph_advance)
                    .unwrap_or_default();
                policies.insert(glyph.font_id, policy);
            }
        }
        normalize_shaped_advances(&mut glyphs, &policies);
        if self.shaped_run_cache.len() >= self.shaped_run_cache_cap {
            self.shaped_run_cache.clear();
        }
        self.shaped_run_cache.insert(key, glyphs.clone());
        glyphs
    }

    fn font_metrics_from_selected_face(
        &mut self,
        font_id: fontdb::ID,
        font_size: f32,
    ) -> Option<FontVerticalMetrics> {
        self.observe_selected_face_vertical_metrics(font_id, font_size)
            .map(|observation| observation.metrics)
    }

    fn observe_selected_face_vertical_metrics(
        &mut self,
        font_id: fontdb::ID,
        font_size: f32,
    ) -> Option<FontVerticalObservation> {
        let probe_target = self
            .font_system
            .db()
            .face(font_id)
            .and_then(|face| fontdb_face_file(face).map(|file| (file, face.index)));
        if let Some((file, face_index)) = probe_target {
            let pixel_size = font_size.round().max(1.0) as u32;
            if let Some(metrics) = self.probe_font_px_metrics(&file, face_index, pixel_size, None) {
                return Some(FontVerticalObservation {
                    metrics: FontVerticalMetrics {
                        ascent: metrics.ascent.max(0) as f32,
                        descent: metrics.descent.max(0) as f32,
                        line_height: metrics.height.max(1) as f32,
                    },
                    advances: Some(FontAdvanceMetrics::from_font_probe(metrics)),
                    effective_size: GraphicFontSizePx::new(metrics.pixel_size as f32),
                    image_pixel_size: std::num::NonZeroU32::new(metrics.pixel_size),
                    source: FontMetricSource::SelectedFontProbe,
                });
            }
        }

        self.font_system
            .db()
            .with_face_data(font_id, |font_data, face_index| {
                let face = TtfFace::parse(font_data, face_index).ok()?;
                let units_per_em = face.units_per_em().max(1) as f32;
                let scale = font_size / units_per_em;
                // GNU GUI backends publish frame line height as the font
                // backend's integer ascent plus integer descent.  Do the
                // same here instead of trusting the typographic height table
                // or a synthetic multiplier.
                let ascent = (face.ascender() as f32 * scale).ceil().max(0.0);
                let descent = (-(face.descender() as f32) * scale).ceil().max(0.0);
                let line_height = (ascent + descent).max(1.0);

                // GNU xdisp.c prefers font-global metrics (FONT_BASE /
                // FONT_DESCENT) and only falls back to per-glyph extents for
                // pathological fonts. Reject obviously bogus table data here
                // and let the caller fall back to glyph-box probing.
                if !ascent.is_finite()
                    || !descent.is_finite()
                    || !line_height.is_finite()
                    || ascent <= 0.0
                    || descent <= 0.0
                    || line_height <= 0.0
                    || line_height > font_size * 4.0
                {
                    return None;
                }

                Some(FontVerticalObservation {
                    metrics: FontVerticalMetrics {
                        ascent,
                        descent,
                        line_height,
                    },
                    advances: None,
                    effective_size: GraphicFontSizePx::new(font_size),
                    // The same selected outline supplies the canonical integer
                    // opening metric; keep generic fractional geometry intact.
                    image_pixel_size: font_px_metrics_from_outline_bytes(
                        font_data,
                        face_index,
                        font_size,
                        &[],
                    )
                    .and_then(|metrics| std::num::NonZeroU32::new(metrics.pixel_size)),
                    source: FontMetricSource::SelectedFontTables,
                })
            })
            .flatten()
    }

    /// Derive a complete metric record from the already selected fontdb face.
    ///
    /// This is the portable fallback when the native/file probe is unavailable
    /// (notably memory-backed fonts and Windows).  It deliberately accepts a
    /// `fontdb::ID`, not a family selector: an opened-font query must never
    /// choose a second same-family face while trying to recover metrics.
    fn font_px_metrics_from_selected_face(
        &self,
        font_id: fontdb::ID,
        font_size: f32,
        variations: &[neomacs_display_protocol::font::FontVariationCoord],
    ) -> Option<crate::font::probe::FontPxMetrics> {
        self.font_system
            .db()
            .with_face_data(font_id, |font_data, face_index| {
                font_px_metrics_from_outline_bytes(font_data, face_index, font_size, variations)
            })
            .flatten()
    }

    pub fn select_font_for_char(
        &mut self,
        ch: char,
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
    ) -> Option<SelectedFontInfo> {
        self.select_font_for_realized_face_char(
            ch,
            RealizedFaceFontSelection::new(family, weight, italic, font_size),
        )
    }

    pub fn select_font_for_realized_face_char(
        &mut self,
        ch: char,
        selection: RealizedFaceFontSelection<'_>,
    ) -> Option<SelectedFontInfo> {
        let materialized = self.materialized_font_for_realized_face_char(ch, selection)?;
        let resolved = materialized.font;
        let metrics = materialized.px_metrics?.metrics();
        // Encode through the OPEN font, like GNU's `font->driver->encode_char`
        // on the realized font object. `get_font` is cosmic-text's cache of
        // parsed faces; `with_face_data` on a file-backed face would open,
        // read and re-parse the whole font file on every call -- and this runs
        // per realized character per frame (`realize_frame_fonts`), which made
        // the GUI worker read font files thousands of times per edit.
        let glyph_code = match &materialized.source {
            LayoutFontSource::Swash(fontdb_id) => self
                .font_system
                .get_font(*fontdb_id, fontdb::Weight(resolved.weight))
                .and_then(|font| {
                    // swash reports a missing glyph as 0 (`.notdef`); keep the
                    // `Option` contract ttf-parser's `glyph_index` had.
                    let glyph = font.as_swash().charmap().map(ch);
                    (glyph != 0).then_some(u32::from(glyph))
                }),
            LayoutFontSource::FreeTypeBitmap(font) => {
                font.glyph_for_char(ch).map(|glyph| glyph.get())
            }
        };
        Some(SelectedFontInfo {
            foundry: resolved.identity.file_path.as_deref().and_then(
                #[cfg(test)]
                |file| self.font_resolver.test_foundry_for_file(file),
                #[cfg(not(test))]
                platform::foundry_for_file,
            ),
            resolved,
            slant: materialized.selector_slant,
            metrics,
            glyph_code,
        })
    }

    /// Resolve a face's primary font to an exact identity.
    ///
    /// This is the face-level half of the render-boundary design: the
    /// platform backend's exact materialized file/index identifies the
    /// primary font independently of character coverage. GNU analog:
    /// `font_open_for_lface` filling the realized `face->font` that both
    /// `font-at` and the draw path consume.
    pub fn resolved_font_for_face(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
    ) -> Option<ResolvedFont> {
        self.materialized_font_for_face(family, weight, italic, font_size)
            .map(|materialized| materialized.font)
    }

    /// Resolve a face's primary font with full GNU face attributes (family,
    /// inherited foundry, weight, slant, width, size) so layout, metrics, and
    /// `(face-font)` open the exact same font entity.
    pub fn resolved_font_for_face_selection(
        &mut self,
        selection: RealizedFaceFontSelection<'_>,
    ) -> Option<ResolvedFont> {
        self.materialized_font_for_face_style_with_sizing(
            selection.family,
            selection.foundry,
            selection.weight,
            selection.slant,
            selection.width,
            selection.face_px(),
        )
        .map(|materialized| materialized.font)
    }

    fn materialized_font_for_face(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
    ) -> Option<LayoutFontHandle> {
        let slant = if italic {
            FontSlant::Italic
        } else {
            FontSlant::Normal
        };
        self.materialized_font_for_face_style(
            family,
            None,
            weight,
            slant,
            FontWidth::Normal,
            font_size,
        )
    }

    fn materialized_font_for_face_style(
        &mut self,
        family: &str,
        foundry: Option<&str>,
        weight: u16,
        slant: FontSlant,
        width: FontWidth,
        font_size: f32,
    ) -> Option<LayoutFontHandle> {
        self.materialized_font_for_face_style_with_sizing(
            family,
            foundry,
            weight,
            slant,
            width,
            FacePx::Requested(RequestedPx::new(font_size)),
        )
    }

    fn materialized_font_for_face_style_with_sizing(
        &mut self,
        family: &str,
        foundry: Option<&str>,
        weight: u16,
        slant: FontSlant,
        width: FontWidth,
        face_px: FacePx,
    ) -> Option<LayoutFontHandle> {
        let font_size = face_px.get();
        let family = if family.trim().is_empty() {
            "monospace"
        } else {
            family
        };
        // Capture `(policy, generation)` once and pass it straight into
        // materialization so `resolved_face_font_cache` and
        // `primary_match_cache` share the exact same atomic policy snapshot
        // (no second capture / TOCTOU, and zero live generation reads on
        // worker threads).
        let captured = if family.starts_with("neomacs-pin-") {
            None
        } else {
            self.font_resolver.capture_face_family_policy(family)
        };
        let generation = captured
            .as_ref()
            .map(|(_, generation)| *generation)
            .unwrap_or_else(|| self.font_resolver.active_fontset_generation());
        // When no rescale rule can change `face_px` (already-opened `FRAME_FONT`,
        // already-opened font object, or empty `face-font-rescale-alist`), the
        // opened pixel size is already known so we check the MRU and face cache
        // before querying the platform backend. Only when a requested face open
        // has live rescale rules do we resolve the entity first so the cache
        // key carries the rescaled `OpenedPx` (never the rules themselves).
        let (pre_resolved_platform, open_px) =
            if !face_px.is_primary_opened() && !self.rescale_rules.is_empty() {
                let platform = captured.as_ref().and_then(|(policy, generation)| {
                    self.platform_face_match_with_captured_policy(
                        family,
                        foundry,
                        weight,
                        slant,
                        width,
                        font_size,
                        policy,
                        *generation,
                    )
                });
                let open_px = face_px.open_primary_cached(
                    self.device_scale,
                    platform.as_ref().map(|m| &m.metadata),
                    self.font_resolver.backend_kind(),
                    &self.rescale_rules,
                    &mut self.rescale_ratio_cache,
                );
                (Some(platform), open_px)
            } else {
                (None, OpenedPx(self.clamp_logical_font_px(face_px.get())))
            };
        let style_selection = RealizedFaceFontSelection {
            family,
            foundry,
            fontset_name: None,
            weight,
            italic: slant.is_italic(),
            slant,
            width,
            size: FacePx::OpenedFrameFont(open_px),
            fontset: crate::font::fallback_order::FaceFontsetId::default(),
            preferred_charset: None,
        };
        if let Some(idx) = self.face_metrics_mru.iter().position(|slot| {
            slot.key
                .matches_realized_selection(style_selection, self.device_scale, generation)
        }) {
            if idx > 0 {
                self.face_metrics_mru[..=idx].rotate_right(1);
            }
            if let Some(cached) = self
                .resolved_face_font_cache
                .get(&self.face_metrics_mru[0].key)
            {
                return cached.clone();
            }
        }
        let key = MetricsCacheKey::new_at_fontset_generation(
            family,
            weight,
            slant.is_italic(),
            open_px.get(),
            self.device_scale,
            generation,
        )
        .with_face_style(foundry, slant, width);
        if let Some(cached) = self.resolved_face_font_cache.get(&key) {
            let result = cached.clone();
            let vertical = result
                .as_ref()
                .map(|handle| FontVerticalMetrics::from_layout_font_handle(handle));
            let widths = self.ascii_cache.get(&key).copied();
            let observation = self.metrics_cache.get(&key).copied();
            self.insert_face_metrics_mru(CachedFaceMetricsSlot {
                key,
                ascii_widths: widths,
                ascii_vertical: CachedAsciiVerticalMetrics::Resolved(vertical),
                observation,
                printable_ascii: None,
            });
            return result;
        }
        let platform = pre_resolved_platform.unwrap_or_else(|| {
            captured.as_ref().and_then(|(policy, generation)| {
                self.platform_face_match_with_captured_policy(
                    family,
                    foundry,
                    weight,
                    slant,
                    width,
                    font_size,
                    policy,
                    *generation,
                )
            })
        });
        let materialized =
            self.materialize_face_font_style(platform, family, weight, slant, open_px);
        self.resolved_face_font_cache
            .insert(key.clone(), materialized.clone());
        let vertical = materialized
            .as_ref()
            .map(|handle| FontVerticalMetrics::from_layout_font_handle(handle));
        if let Some(slot) = self
            .face_metrics_mru
            .iter_mut()
            .find(|slot| slot.key == key)
        {
            slot.ascii_vertical = CachedAsciiVerticalMetrics::Resolved(vertical);
        }
        materialized
    }

    /// GNU `font_open_for_lface` for one face: the entity was matched by the
    /// caller, and `open_px` is the final [`OpenedPx`] (already ratio-applied,
    /// or `FRAME_FONT`'s own size).
    fn materialize_face_font_style(
        &mut self,
        platform: Option<crate::font_backend::PlatformFontMatch>,
        family: &str,
        weight: u16,
        slant: FontSlant,
        open_px: OpenedPx,
    ) -> Option<LayoutFontHandle> {
        let fallback_family = platform
            .as_ref()
            .map(|matched| matched.metadata.family.as_str())
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                self.resolve_family(&self.font_resolver.resolve_family(family), None)
            });
        self.materialize_platform_selection(
            platform,
            &fallback_family,
            weight,
            slant.is_italic(),
            open_px,
        )
    }

    /// Materialize one already-selected platform face (or the family fallback
    /// when `platform` is None) at its already-final [`OpenedPx`]. Shared by
    /// face-primary realization and `open-font`, so an entity opened through
    /// Lisp reaches the same canonical interned record the layout engine uses.
    fn materialize_platform_selection(
        &mut self,
        platform: Option<crate::font_backend::PlatformFontMatch>,
        resolved_family: &str,
        weight: u16,
        italic: bool,
        open_px: OpenedPx,
    ) -> Option<LayoutFontHandle> {
        let font_size = open_px.get();
        // GNU/Fontconfig's raw spacing code, carried into the opened font
        // object; captured before the match below consumes `platform`.
        let entity_spacing = platform
            .as_ref()
            .and_then(|matched| matched.metadata.spacing);
        let spacing = platform
            .as_ref()
            .map(|matched| matched.metadata.fixed_spacing_policy())
            .unwrap_or_else(|| {
                if self.font_resolver.family_prefers_monospace(resolved_family) {
                    neomacs_display_protocol::font::FixedFontSpacing::MonospaceOrCharacterCell
                } else {
                    neomacs_display_protocol::font::FixedFontSpacing::ProportionalOrDual
                }
            });
        let platform_px_metrics = platform
            .as_ref()
            .and_then(|matched| self.font_resolver.cell_metrics(matched, font_size));
        if let Some(matched) = platform.as_ref()
            && matched.metadata.size.is_fixed()
        {
            return self.materialize_bitmap_font(
                matched,
                resolved_family,
                weight,
                font_size,
                FontResolutionSource::FacePrimary,
            );
        }
        let platform_fontdb_face = match platform.as_ref() {
            Some(matched) => Some(self.fontdb_face_for_platform_match(matched)?),
            None => None,
        };
        let font_id = match platform_fontdb_face {
            Some(face) => face.id(),
            None => {
                self.selected_font_id_and_space_width(resolved_family, weight, italic, font_size)
                    .0?
            }
        };
        let effective_weight = crate::font::font_match::resolve_weight_in_family(
            &self.font_system,
            resolved_family,
            weight,
            italic,
        );
        let (file, face_index, opened_family, postscript_name, style, stretch) = {
            let face = self.font_system.db().face(font_id)?;
            (
                fontdb_face_file(face),
                face.index,
                opened_font_family(platform.as_ref(), Some(face), resolved_family),
                Some(face.post_script_name.clone()).filter(|name| !name.is_empty()),
                face.style,
                face.stretch,
            )
        };
        // fontdb Source::Binary faces have no path; key on the postscript
        // name (or family) so the identity is still durable.
        let selected_identity = self.fontdb_face_identity(
            file.as_deref(),
            face_index,
            postscript_name.clone(),
            &opened_family,
        );
        let selected_asset = file
            .as_deref()
            .and_then(|path| FontFileAsset::new(path, face_index).map(FontOutlineAsset::File));
        let (identity, asset, postscript_name, resolved_weight, selector_slant, render_slant) =
            match platform {
                Some(platform) => {
                    if matches!(
                        platform_fontdb_face,
                        Some(PlatformFontDbFace::FileBacked(_))
                    ) && (selected_identity.file_path != platform.identity.file_path
                        || selected_identity.file_face_index()
                            != platform.identity.file_face_index())
                    {
                        tracing::error!(
                            target: "font_boundary",
                            family = %resolved_family,
                            weight,
                            italic,
                            selected = %selected_identity.stable_key,
                            platform = %platform.identity.stable_key,
                            "exact platform font could not be selected for layout"
                        );
                        return None;
                    }
                    let postscript_name = platform
                        .identity
                        .postscript_name
                        .clone()
                        .or(postscript_name);
                    let resolved_weight = platform.weight().unwrap_or(effective_weight);
                    let selector_slant = platform.slant();
                    (
                        platform.identity,
                        platform.asset,
                        postscript_name,
                        resolved_weight,
                        selector_slant,
                        font_slant_kind_from_platform(selector_slant),
                    )
                }
                None => {
                    let selector_slant = font_slant_from_fontdb(style);
                    (
                        selected_identity,
                        selected_asset?,
                        postscript_name,
                        effective_weight,
                        selector_slant,
                        font_slant_kind_from_platform(selector_slant),
                    )
                }
            };
        let observed_px_metrics = platform_px_metrics
            .or_else(|| self.probe_resolved_font_metrics(&identity, None, font_size))
            .map(ObservedFontPxMetrics::Native)
            .or_else(|| {
                self.font_px_metrics_from_selected_face(
                    font_id,
                    font_size,
                    &identity.variation_coords,
                )
                .map(ObservedFontPxMetrics::Tables)
            });
        let px_metrics = observed_px_metrics.map(ObservedFontPxMetrics::metrics);
        let vertical = px_metrics
            .map(|metrics| FontVerticalMetrics {
                ascent: metrics.ascent.max(0) as f32,
                descent: metrics.descent.max(0) as f32,
                line_height: metrics.height.max(1) as f32,
            })
            .or_else(|| self.font_metrics_from_selected_face(font_id, font_size));
        let opened_ascii_advances = self.probe_opened_font_ascii_advances(&identity, font_size);
        let raster_policy = self.face_raster_policy(&identity, font_size);
        let replay = FontReplay::Swash { asset };
        let glyph_advance = resolved_font_advance(spacing, px_metrics, &replay);
        self.observe_opened_font_vertical_metrics(vertical);
        let font = self.font_instances.intern(identity, replay, font_size, || {
            FontInstanceProperties {
                family: opened_family,
                full_name: None,
                postscript_name,
                // Preserve the resolved CSS weight, not the container face's
                // metadata weight (variable fonts; cf. `select_font_for_char`).
                weight: resolved_weight,
                slant: render_slant,
                width: stretch.to_number(),
                ascent_px: vertical.as_ref().map(|v| v.ascent).unwrap_or(0.0),
                descent_px: vertical.as_ref().map(|v| v.descent).unwrap_or(0.0),
                space_advance_px: px_metrics
                    .map(|metrics| metrics.space_width.max(0) as f32)
                    .unwrap_or(0.0),
                glyph_advance,
                spacing: entity_spacing,
                raster_policy,
            }
        });
        Some(LayoutFontHandle {
            font,
            resolution: FontResolutionSource::FacePrimary,
            selector_slant,
            source: LayoutFontSource::Swash(font_id),
            px_metrics: observed_px_metrics,
            opened_ascii_advances,
        })
    }

    fn materialize_bitmap_font(
        &mut self,
        matched: &crate::font_backend::PlatformFontMatch,
        family: &str,
        requested_weight: u16,
        font_size: f32,
        resolution: FontResolutionSource,
    ) -> Option<LayoutFontHandle> {
        let opened = match self.open_bitmap_font(matched, font_size) {
            Ok(opened) => opened,
            Err(error) => {
                tracing::warn!(
                    target: "font_boundary",
                    identity = %matched.identity.stable_key,
                    %error,
                    "failed to open the selected fixed-font entity; using resolved fallback"
                );
                return None;
            }
        };
        let observed = opened.metrics();
        let effective_size = observed.effective_layout_px;
        let px_metrics = crate::font::probe::FontPxMetrics {
            pixel_size: effective_size.round().max(1.0) as u32,
            height: observed.height_px.round().max(1.0) as i32,
            ascent: observed.ascent_px.round().max(0.0) as i32,
            descent: observed.descent_px.round().max(0.0) as i32,
            max_width: observed.max_advance_px.round().max(0.0) as i32,
            space_width: observed.space_advance_px.round().max(0.0) as i32,
            average_width: observed.average_advance_px.round().max(0.0) as i32,
        };
        let identity = matched.identity.clone();
        let selector_slant = matched.slant();
        let replay = opened.replay();
        let glyph_advance = resolved_font_advance(
            matched.metadata.fixed_spacing_policy(),
            Some(px_metrics),
            &replay,
        );
        self.observe_opened_font_metrics(px_metrics.ascent, px_metrics.descent);
        let opened_family = opened_font_family(Some(matched), None, family);
        let font = self
            .font_instances
            .intern(identity, replay, effective_size, || {
                FontInstanceProperties {
                    family: opened_family,
                    full_name: None,
                    postscript_name: matched.identity.postscript_name.clone(),
                    weight: matched.weight().unwrap_or(requested_weight),
                    slant: font_slant_kind_from_platform(selector_slant),
                    width: matched.metadata.width_class(),
                    ascent_px: observed.ascent_px,
                    descent_px: observed.descent_px,
                    space_advance_px: observed.space_advance_px,
                    glyph_advance,
                    spacing: matched.metadata.spacing,
                    // The bitmap replay cache draws these, never an outline
                    // rasterizer.
                    raster_policy: neomacs_display_protocol::FaceRasterPolicy::Unmatched,
                }
            });
        Some(LayoutFontHandle {
            font,
            resolution,
            selector_slant,
            source: LayoutFontSource::FreeTypeBitmap(opened),
            px_metrics: Some(ObservedFontPxMetrics::Native(px_metrics)),
            opened_ascii_advances: None,
        })
    }

    /// Resolve the font GNU assigns to one character under a face, as an exact
    /// interned identity.
    ///
    /// GNU's `face_for_char` returns the realized ASCII face without checking
    /// character coverage; only non-ASCII characters enter fontset fallback.
    /// Preserve that distinction here: ASCII delegates to face-primary
    /// realization, while non-ASCII runs the same per-character fallback used
    /// by measurement and pins the concrete fontdb face selected by shaping.
    pub fn resolved_font_for_char(
        &mut self,
        ch: char,
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
    ) -> Option<ResolvedFont> {
        self.resolved_font_for_realized_face_char(
            ch,
            RealizedFaceFontSelection::new(family, weight, italic, font_size),
        )
    }

    pub fn resolved_font_for_realized_face_char(
        &mut self,
        ch: char,
        selection: RealizedFaceFontSelection<'_>,
    ) -> Option<ResolvedFont> {
        self.materialized_font_for_realized_face_char(ch, selection)
            .map(|materialized| materialized.font)
    }

    /// Read glyph heights without copying the cached font's owned names,
    /// identity and replay assets on every ASCII glyph. Cache misses and
    /// non-ASCII selection keep the canonical primary/fontset policy below.
    ///
    /// `#[inline(always)]` is load-bearing. The per-glyph measurer is the hot
    /// caller. A second ordinary call site makes LLVM outline this body, and
    /// that outline is paid on every glyph. The face probe must call
    /// [`Self::vertical_metrics_for_face_probe`] instead.
    #[inline]
    fn find_face_metrics_mru(&mut self, selection: RealizedFaceFontSelection<'_>) -> Option<usize> {
        let generation = self.font_resolver.active_fontset_generation();
        let device_scale = self.device_scale;
        let idx = self.face_metrics_mru.iter().position(|slot| {
            slot.key
                .matches_realized_selection(selection, device_scale, generation)
        })?;
        if idx > 0 {
            self.face_metrics_mru[..=idx].rotate_right(1);
        }
        Some(0)
    }

    fn insert_face_metrics_mru(&mut self, slot: CachedFaceMetricsSlot) -> usize {
        if let Some(idx) = self
            .face_metrics_mru
            .iter()
            .position(|existing| existing.key == slot.key)
        {
            let existing = &mut self.face_metrics_mru[idx];
            if slot.ascii_widths.is_some() {
                existing.ascii_widths = slot.ascii_widths;
            }
            if slot.ascii_vertical.is_resolved() {
                existing.ascii_vertical = slot.ascii_vertical;
            }
            if slot.observation.is_some() {
                existing.observation = slot.observation;
            }
            if idx > 0 {
                self.face_metrics_mru[..=idx].rotate_right(1);
            }
            return 0;
        }
        if self.face_metrics_mru.len() >= FACE_METRICS_MRU_CAP {
            self.face_metrics_mru.pop();
        }
        self.face_metrics_mru.insert(0, slot);
        0
    }

    #[inline]
    fn cached_ascii_vertical_for_key(&self, key: &MetricsCacheKey) -> CachedAsciiVerticalMetrics {
        CachedAsciiVerticalMetrics::from_cached_font_handle(self.resolved_face_font_cache.get(key))
    }

    /// Return the MRU slot's ASCII vertical metrics, refreshing an
    /// `Unresolved` slot from `resolved_face_font_cache` if the key has since
    /// been populated. Never freezes an unresolved lookup as a cached miss.
    #[inline]
    fn lookup_or_refresh_mru_ascii_vertical(&mut self, idx: usize) -> CachedAsciiVerticalMetrics {
        if let CachedAsciiVerticalMetrics::Resolved(vertical) =
            self.face_metrics_mru[idx].ascii_vertical
        {
            return CachedAsciiVerticalMetrics::Resolved(vertical);
        }
        let resolved = CachedAsciiVerticalMetrics::from_cached_font_handle(
            self.resolved_face_font_cache
                .get(&self.face_metrics_mru[idx].key),
        );
        if resolved.is_resolved() {
            self.face_metrics_mru[idx].ascii_vertical = resolved;
        }
        resolved
    }

    /// Resolve a `Copy` handle of ASCII advance widths and cached vertical
    /// metrics for `selection` once per face run. Steady-state hits avoid
    /// allocating or hashing `MetricsCacheKey`.
    pub(crate) fn resolved_face_ascii_metrics(
        &mut self,
        selection: RealizedFaceFontSelection<'_>,
    ) -> RealizedFaceAsciiMetrics {
        if let Some(idx) = self.find_face_metrics_mru(selection) {
            let widths = if let Some(widths) = self.face_metrics_mru[idx].ascii_widths {
                widths
            } else {
                let cached = self
                    .ascii_cache
                    .get(&self.face_metrics_mru[idx].key)
                    .copied();
                let widths = match cached {
                    Some(widths) => widths,
                    None => {
                        let widths = self.fill_ascii_widths_for_selection(selection);
                        let key = self.face_metrics_mru[idx].key.clone();
                        self.ascii_cache.insert(key, widths);
                        widths
                    }
                };
                self.face_metrics_mru[idx].ascii_widths = Some(widths);
                widths
            };
            let vertical = self.lookup_or_refresh_mru_ascii_vertical(idx);
            return RealizedFaceAsciiMetrics {
                ascii_widths: widths,
                ascii_vertical: vertical,
            };
        }

        let key = self
            .cache_key(
                selection.family,
                selection.weight,
                selection.italic,
                selection.font_size(),
            )
            .with_face_style(selection.foundry, selection.slant, selection.width);
        let widths = if let Some(widths) = self.ascii_cache.get(&key) {
            *widths
        } else {
            let widths = self.fill_ascii_widths_for_selection(selection);
            self.ascii_cache.insert(key.clone(), widths);
            widths
        };
        let vertical = self.cached_ascii_vertical_for_key(&key);
        let observation = self.metrics_cache.get(&key).copied();
        self.insert_face_metrics_mru(CachedFaceMetricsSlot {
            key,
            ascii_widths: Some(widths),
            ascii_vertical: vertical,
            observation,
            printable_ascii: None,
        });
        RealizedFaceAsciiMetrics {
            ascii_widths: widths,
            ascii_vertical: vertical,
        }
    }

    /// Resolve a face's pre-quantized printable-ASCII (`0x20..=0x7E`) advances
    /// and raw vertical metrics directly from the per-face MRU cache, avoiding
    /// copying `[f32; 128]` and re-quantizing 95 widths on every segment.
    ///
    /// Matching advances are reused even when vertical metrics are still
    /// [`CachedAsciiVerticalMetrics::Unresolved`]; the vertical state is
    /// refreshed independently from `resolved_face_font_cache` without
    /// freezing an unresolved entry.
    pub(crate) fn resolved_face_printable_ascii_advances(
        &mut self,
        selection: RealizedFaceFontSelection<'_>,
        advance_key: PrintableAsciiAdvanceKey,
        compute: impl FnOnce(&[f32; 128]) -> crate::display_row::builder::PrintableAsciiAdvances,
    ) -> (
        crate::display_row::builder::PrintableAsciiAdvances,
        CachedAsciiVerticalMetrics,
    ) {
        if let Some(idx) = self.find_face_metrics_mru(selection)
            && let Some(cached) = self.face_metrics_mru[idx].printable_ascii
            && cached.key == advance_key
        {
            let vertical = self.lookup_or_refresh_mru_ascii_vertical(idx);
            return (cached.advances, vertical);
        }

        // Delegate backfill to `resolved_face_ascii_metrics` so `ascii_widths`
        // is populated before `ascii_vertical` and any MRU shift during font
        // materialization is reflected before storing the quantized table.
        let resolved = self.resolved_face_ascii_metrics(selection);
        let advances = compute(&resolved.ascii_widths);
        if let Some(idx) = self.find_face_metrics_mru(selection) {
            self.face_metrics_mru[idx].printable_ascii = Some(CachedPrintableAsciiSlot {
                key: advance_key,
                advances,
            });
        }
        (advances, resolved.ascii_vertical)
    }

    #[inline(always)]
    pub(crate) fn vertical_metrics_for_realized_face_char(
        &mut self,
        ch: char,
        selection: RealizedFaceFontSelection<'_>,
    ) -> Option<FontVerticalMetrics> {
        if ch.is_ascii() {
            if let Some(idx) = self.find_face_metrics_mru(selection) {
                if let CachedAsciiVerticalMetrics::Resolved(vertical) =
                    self.lookup_or_refresh_mru_ascii_vertical(idx)
                {
                    return vertical;
                }
            } else {
                let key = self
                    .cache_key(
                        selection.family,
                        selection.weight,
                        selection.italic,
                        selection.font_size(),
                    )
                    .with_face_style(selection.foundry, selection.slant, selection.width);
                if let CachedAsciiVerticalMetrics::Resolved(vertical) =
                    self.cached_ascii_vertical_for_key(&key)
                {
                    let widths = self.ascii_cache.get(&key).copied();
                    let observation = self.metrics_cache.get(&key).copied();
                    self.insert_face_metrics_mru(CachedFaceMetricsSlot {
                        key,
                        ascii_widths: widths,
                        ascii_vertical: CachedAsciiVerticalMetrics::Resolved(vertical),
                        observation,
                        printable_ascii: None,
                    });
                    return vertical;
                }
            }
        }
        self.materialized_font_for_realized_face_char(ch, selection)
            .as_ref()
            .map(|handle| FontVerticalMetrics::from_layout_font_handle(handle))
    }

    /// Line box for the window-start face probe. Out of line so the hot
    /// measurer keeps the inlined body of
    /// [`Self::vertical_metrics_for_realized_face_char`].
    #[cold]
    #[inline(never)]
    pub(crate) fn vertical_metrics_for_face_probe(
        &mut self,
        ch: char,
        selection: RealizedFaceFontSelection<'_>,
    ) -> Option<FontVerticalMetrics> {
        self.vertical_metrics_for_realized_face_char(ch, selection)
    }

    /// GNU `font->driver->text_extents` for one character of a realized
    /// face, held in the frame's logical pixels.
    ///
    /// `Fcomposition_get_gstring` fills every gstring glyph with these
    /// unshaped metrics (`font_fill_lglyph_metrics`) before any composition
    /// rule runs, and `compose-gstring-for-graphic` derives a lone mark's
    /// spacing advance from the ink box.  The values therefore must come
    /// from the glyph outline's bearing/advance, not from a shaped run.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn glyph_text_extents_for_realized_face_char(
        &mut self,
        ch: char,
        selection: RealizedFaceFontSelection<'_>,
    ) -> Option<neomacs_font_materializer::GlyphTextExtents> {
        self.gstring_glyph_metrics_for_realized_face_char(ch, selection)
            .map(|metrics| metrics.extents)
    }

    /// GNU `font_fill_lglyph_metrics` for one character of a realized face:
    /// the encoded font code and the unshaped driver extents that
    /// `composition-get-gstring` stores in the glyph slot before any rule
    /// runs.  The code is the font's glyph index, as LGLYPH_CODE in GNU.
    ///
    /// Family and pixel size are the seam's identity (the same pair the
    /// shaping driver receives); the face's weight/slant are not part of
    /// that identity, so a synthetic bold/italic realized face would still
    /// measure its base face here.
    /// Measure one character directly in an opened Lisp font object's exact
    /// identity and opened pixel size (`font->driver->text_extents`, GNU
    /// `font_fill_lglyph_metrics`).
    ///
    /// When the native identity probe succeeds, a missing glyph (`Ok([None])`)
    /// returns `None` directly instead of re-resolving `ch` through a fontset
    /// and measuring a different font. Only when the identity itself cannot be
    /// opened by the platform probe (e.g., an unsupported target or synthetic
    /// identity) does this fall back to face-style materialization.
    pub fn gstring_glyph_metrics_for_opened_font(
        &mut self,
        desc: &neovm_core::emacs_core::font::FontObjectDescriptor,
        ch: char,
    ) -> Option<neomacs_font_materializer::GlyphTextMetrics> {
        let opened_px = desc.pixel_size.get() as f32;
        if let Ok(metrics) =
            self.font_glyph_metrics_in_identity(&desc.identity, opened_px, &[u32::from(ch)])
        {
            return metrics.into_iter().next().flatten();
        }
        let selection = RealizedFaceFontSelection::new(
            &desc.family,
            desc.weight,
            desc.slant.is_italic(),
            opened_px,
        )
        .with_slant(desc.slant)
        .with_width(desc.width)
        .with_opened_font_object_px(OpenedPx::from_opened_font_object_px(desc.pixel_size.get()));
        self.gstring_glyph_metrics_for_realized_face_char(ch, selection)
    }

    pub fn gstring_glyph_metrics_for_realized_face_char(
        &mut self,
        ch: char,
        selection: RealizedFaceFontSelection<'_>,
    ) -> Option<neomacs_font_materializer::GlyphTextMetrics> {
        let face_key_id = self.intern_realized_face_key(selection);
        let key = (face_key_id, ch);
        if let Some(cached) = self.realized_face_caches.text_extents.get_mut(&key)
            && fallback_stamp_holds(&mut cached.fallback)
        {
            return cached.value;
        }
        let value = self.compute_glyph_text_metrics(ch, selection);
        let fallback = self.cached_char_fallback_by_id(face_key_id, ch);
        self.realized_face_caches
            .text_extents
            .insert(key, OrderStamped { value, fallback });
        value
    }

    fn compute_glyph_text_metrics(
        &mut self,
        ch: char,
        selection: RealizedFaceFontSelection<'_>,
    ) -> Option<neomacs_font_materializer::GlyphTextMetrics> {
        let handle = self.materialized_font_for_realized_face_char(ch, selection)?;
        let (asset, spacing) = match &handle.font.replay {
            FontReplay::Swash { asset } => (
                asset.file()?.clone(),
                neomacs_display_protocol::font::FixedFontSpacing::ProportionalOrDual,
            ),
            FontReplay::FreeTypeBitmap { asset, spacing, .. } => (asset.clone(), *spacing),
        };
        let _ = spacing;
        self.bitmap_materializer
            .as_ref()?
            .text_metrics_for_char(&asset, handle.font.pixel_size, self.device_scale.get(), ch)
            .ok()
    }

    fn materialized_font_for_realized_face_char(
        &mut self,
        ch: char,
        selection: RealizedFaceFontSelection<'_>,
    ) -> Option<LayoutFontHandle> {
        if ch.is_ascii() {
            return self.materialized_font_for_face_style_with_sizing(
                selection.family,
                selection.foundry,
                selection.weight,
                selection.slant,
                selection.width,
                selection.face_px(),
            );
        }

        // GNU fontset.c `face_for_char`: with the default policy enabled, a
        // symbol covered by this realized face's ASCII font stays on that font
        // before the base fontset is consulted.
        if self.symbol_font_policy.uses_primary_font_for(ch)
            && let Some(primary) = self.materialized_font_for_face_style_with_sizing(
                selection.family,
                selection.foundry,
                selection.weight,
                selection.slant,
                selection.width,
                selection.face_px(),
            )
            && self.materialized_font_has_char(&primary, ch)
        {
            return Some(primary);
        }

        let face_key_id = self.intern_realized_face_key(selection);
        let key = (face_key_id, ch);
        if let Some(cached) = self.realized_face_caches.resolved_char_fonts.get_mut(&key)
            && fallback_stamp_holds(&mut cached.fallback)
        {
            return cached.value.clone();
        }
        let (materialized, fallback) = self.materialize_char_font(ch, selection);
        self.realized_face_caches.resolved_char_fonts.insert(
            key,
            OrderStamped {
                value: materialized.clone(),
                fallback,
            },
        );
        materialized
    }

    fn materialize_char_font(
        &mut self,
        ch: char,
        selection: RealizedFaceFontSelection<'_>,
    ) -> (
        Option<LayoutFontHandle>,
        Option<crate::font::fallback_order::FallbackAnswerStamp>,
    ) {
        let resolved = self.font_request_for_char(ch, selection);
        let fallback = resolved.fallback.clone();
        (
            self.materialize_requested_char_font(ch, selection, resolved),
            fallback,
        )
    }

    fn fontdb_known_uncovered(&self, ch: char) -> bool {
        if !notdef_shortcut_eligible_char(ch) {
            return false;
        }
        let db_len = self.font_system.db().len();
        self.fontdb_coverage
            .as_ref()
            .is_some_and(|(cached_len, coverage)| *cached_len == db_len && !coverage.has_char(ch))
    }

    fn populate_fontdb_coverage(&mut self) {
        let db_len = self.font_system.db().len();
        if self
            .fontdb_coverage
            .as_ref()
            .is_some_and(|(cached_len, _)| *cached_len == db_len)
        {
            return;
        }
        let mut pages = crate::font_backend::FontCoveragePages::default();
        let faces: Vec<(fontdb::ID, fontdb::Weight)> = self
            .font_system
            .db()
            .faces()
            .map(|face| (face.id, face.weight))
            .collect();
        for (id, weight) in faces {
            if let Some(font) = self.font_system.get_font(id, weight) {
                font.as_swash().charmap().enumerate(|cp, glyph| {
                    if glyph != 0 {
                        pages.insert_codepoint(cp);
                    }
                });
            }
        }
        self.fontdb_coverage = Some((db_len, pages));
    }

    fn materialize_requested_char_font(
        &mut self,
        ch: char,
        selection: RealizedFaceFontSelection<'_>,
        resolved: ResolvedCharFont,
    ) -> Option<LayoutFontHandle> {
        let spacing = resolved
            .platform
            .as_ref()
            .map(|matched| matched.metadata.fixed_spacing_policy())
            .unwrap_or_else(|| {
                if self
                    .font_resolver
                    .family_prefers_monospace(&resolved.family)
                {
                    neomacs_display_protocol::font::FixedFontSpacing::MonospaceOrCharacterCell
                } else {
                    neomacs_display_protocol::font::FixedFontSpacing::ProportionalOrDual
                }
            });
        if let Some(matched) = resolved.platform.as_ref()
            && matched.metadata.size.is_fixed()
        {
            return self.materialize_bitmap_font(
                matched,
                &resolved.family,
                resolved.weight,
                resolved.open_size.get(),
                FontResolutionSource::FontsetFallback,
            );
        }
        // GNU `font_open_for_lface` (`src/font.c:3384-3427`): every scalable
        // open resolves its final `OpenedPx` through the single
        // `RequestedPx::open` path (fontset fallbacks on the default face
        // arrive as `FacePx::Requested`; `FRAME_FONT` primary glyphs and
        // already-opened font objects arrive as `Opened*` and stay final).
        let font_size = resolved
            .open_size
            .open_primary_cached(
                self.device_scale,
                resolved.platform.as_ref().map(|m| &m.metadata),
                self.font_resolver.backend_kind(),
                &self.rescale_rules,
                &mut self.rescale_ratio_cache,
            )
            .get();
        let fast_cache_key = resolved
            .platform
            .as_ref()
            .map(|platform| InternedCharFontKey {
                identity: platform.identity.clone(),
                pixel_size_bits: font_size.to_bits(),
                weight: resolved.weight,
                slant: platform.slant(),
                spacing,
                desktop_render_options: self.desktop_font_render_options,
                device_scale_bits: self.device_scale.get().to_bits(),
            });
        if let Some(cache_key) = fast_cache_key.as_ref()
            && let Some(platform) = resolved.platform.as_ref()
            && let Some(cached) = self.interned_char_font_cache.get(cache_key).cloned()
            && let Some(pinned) = self.font_file_cache.pinned_exact_asset(&platform.asset)
            && matches!(cached.source, LayoutFontSource::Swash(font_id) if font_id == pinned.fontdb_id())
            && self.materialized_font_has_char(&cached, ch)
        {
            let vertical = cached
                .px_metrics
                .map(|observed| {
                    let metrics = observed.metrics();
                    FontVerticalMetrics {
                        ascent: metrics.ascent.max(0) as f32,
                        descent: metrics.descent.max(0) as f32,
                        line_height: metrics.height.max(1) as f32,
                    }
                })
                .or_else(|| {
                    (cached.font.ascent_px > 0.0 || cached.font.descent_px > 0.0).then_some(
                        FontVerticalMetrics {
                            ascent: cached.font.ascent_px,
                            descent: cached.font.descent_px,
                            line_height: (cached.font.ascent_px + cached.font.descent_px).max(1.0),
                        },
                    )
                });
            self.observe_opened_font_vertical_metrics(vertical);
            return Some(cached);
        }
        if resolved.platform.is_none() && self.fontdb_known_uncovered(ch) {
            let face_key_id = self.intern_realized_face_key(selection);
            if let Some((cached_handle, _)) =
                self.realized_face_caches.notdef_fallbacks.get(&face_key_id)
            {
                return cached_handle.clone();
            }
        }
        let attrs = self.build_attrs_for_resolved_char(&resolved, font_size)?;
        if self.font_system.db().is_empty() {
            return None;
        }
        let metrics = safe_metrics(font_size, font_size * 1.3);
        let mut buffer = Buffer::new_empty(metrics);
        buffer.set_size(
            &mut self.font_system,
            Some(font_size * 4.0),
            Some(font_size * 2.0),
        );
        let text = String::from(ch);
        buffer.set_text(
            &mut self.font_system,
            &text,
            &attrs.as_attrs(),
            cosmic_text::Shaping::Advanced,
            None,
        );
        buffer.shape_until_scroll(&mut self.font_system, false);
        let first_glyph = buffer
            .layout_runs()
            .find_map(|run| run.glyphs.iter().next())?;
        let first_glyph_id = first_glyph.glyph_id;
        let first_glyph_w = first_glyph.w;
        let font_id = first_glyph.physical((0.0, 0.0), 1.0).cache_key.font_id;
        if let Some(platform) = resolved.platform.as_ref() {
            let expected_font_id = self
                .font_file_cache
                .pinned_exact_asset(&platform.asset)?
                .fontdb_id();
            if font_id != expected_font_id {
                tracing::error!(
                    target: "font_boundary",
                    character = %ch.escape_unicode(),
                    family = %resolved.family,
                    selected = ?font_id,
                    expected = ?expected_font_id,
                    platform = %platform.identity.stable_key,
                    "exact platform fallback asset was not selected for layout"
                );
                return None;
            }
        }
        let (file, face_index, opened_family, postscript_name, style, stretch) = {
            let face = self.font_system.db().face(font_id)?;
            (
                fontdb_face_file(face),
                face.index,
                opened_font_family(resolved.platform.as_ref(), Some(face), &resolved.family),
                Some(face.post_script_name.clone()).filter(|name| !name.is_empty()),
                face.style,
                face.stretch,
            )
        };
        let selected_identity = self.fontdb_face_identity(
            file.as_deref(),
            face_index,
            postscript_name.clone(),
            &opened_family,
        );
        let selected_asset = file
            .as_deref()
            .and_then(|path| FontFileAsset::new(path, face_index).map(FontOutlineAsset::File));
        let (identity, asset, postscript_name, selector_slant, render_slant) =
            match resolved.platform.as_ref() {
                Some(platform) => (
                    platform.identity.clone(),
                    platform.asset.clone(),
                    platform
                        .identity
                        .postscript_name
                        .clone()
                        .or(postscript_name),
                    platform.slant(),
                    font_slant_kind_from_platform(platform.slant()),
                ),
                None => {
                    let selector_slant = font_slant_from_fontdb(style);
                    (
                        selected_identity,
                        selected_asset?,
                        postscript_name,
                        selector_slant,
                        font_slant_kind_from_platform(selector_slant),
                    )
                }
            };
        let observed_px_metrics = self
            .probe_resolved_font_metrics(&identity, resolved.platform.as_ref(), font_size)
            .map(ObservedFontPxMetrics::Native)
            .or_else(|| {
                self.font_px_metrics_from_selected_face(
                    font_id,
                    font_size,
                    &identity.variation_coords,
                )
                .map(ObservedFontPxMetrics::Tables)
            });
        let px_metrics = observed_px_metrics.map(ObservedFontPxMetrics::metrics);
        let vertical = px_metrics
            .map(|metrics| FontVerticalMetrics {
                ascent: metrics.ascent.max(0) as f32,
                descent: metrics.descent.max(0) as f32,
                line_height: metrics.height.max(1) as f32,
            })
            .or_else(|| self.font_metrics_from_selected_face(font_id, font_size));
        let raster_policy = self.face_raster_policy(&identity, font_size);
        let replay = FontReplay::Swash { asset };
        let glyph_advance = resolved_font_advance(spacing, px_metrics, &replay);
        self.observe_opened_font_vertical_metrics(vertical);
        let font =
            self.font_instances
                .intern(identity, replay, font_size, || FontInstanceProperties {
                    family: opened_family,
                    full_name: None,
                    postscript_name,
                    weight: resolved.weight,
                    slant: render_slant,
                    width: stretch.to_number(),
                    ascent_px: vertical.as_ref().map(|v| v.ascent).unwrap_or(0.0),
                    descent_px: vertical.as_ref().map(|v| v.descent).unwrap_or(0.0),
                    space_advance_px: px_metrics
                        .map(|metrics| metrics.space_width.max(0) as f32)
                        .unwrap_or(0.0),
                    glyph_advance,
                    spacing: resolved
                        .platform
                        .as_ref()
                        .and_then(|matched| matched.metadata.spacing),
                    raster_policy,
                });
        let handle = LayoutFontHandle {
            font,
            resolution: FontResolutionSource::FontsetFallback,
            selector_slant,
            source: LayoutFontSource::Swash(font_id),
            px_metrics: observed_px_metrics,
            opened_ascii_advances: None,
        };
        if let Some(cache_key) = fast_cache_key {
            self.interned_char_font_cache
                .insert(cache_key, handle.clone());
        } else if first_glyph_id == 0 && notdef_shortcut_eligible_char(ch) {
            self.populate_fontdb_coverage();
            let face_key_id = self.intern_realized_face_key(selection);
            self.realized_face_caches.notdef_fallbacks.insert(
                face_key_id,
                (Some(handle.clone()), glyph_advance.resolve(first_glyph_w)),
            );
        }
        Some(handle)
    }

    /// Shape a composed cluster and return its glyphs with exact interned
    /// font identities plus the distinct fonts they reference — the
    /// renderable payload the render thread rasterizes without re-shaping.
    ///
    /// Shapes the cluster text standalone (the same input the renderer's
    /// composed path uses), so replaying these glyphs reproduces current
    /// visual behavior with the re-selection risk removed.
    pub fn resolved_glyphs_for_cluster(
        &mut self,
        text: &str,
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
    ) -> Option<(Vec<ResolvedGlyph>, Vec<ResolvedFont>)> {
        self.resolved_glyphs_for_realized_face_cluster(
            text,
            RealizedFaceFontSelection::new(family, weight, italic, font_size),
        )
    }

    pub fn resolved_glyphs_for_realized_face_cluster(
        &mut self,
        text: &str,
        selection: RealizedFaceFontSelection<'_>,
    ) -> Option<(Vec<ResolvedGlyph>, Vec<ResolvedFont>)> {
        self.resolved_glyphs_for_realized_face_cluster_with_fallbacks(text, selection, None)
    }

    fn resolved_glyphs_for_realized_face_cluster_with_fallbacks(
        &mut self,
        text: &str,
        selection: RealizedFaceFontSelection<'_>,
        out_fallbacks: Option<&mut Vec<crate::font::fallback_order::FallbackAnswerStamp>>,
    ) -> Option<(Vec<ResolvedGlyph>, Vec<ResolvedFont>)> {
        if text.is_empty() {
            return None;
        }
        let face_key_id = self.intern_realized_face_key(selection);
        if let Some(cached) = self.realized_face_caches.get_cluster_mut(face_key_id, text)
            && fallback_stamps_hold(&mut cached.fallbacks)
        {
            if let Some(out) = out_fallbacks {
                out.extend(cached.fallbacks.iter().cloned());
            }
            return cached.value.clone();
        }
        let (result, fallbacks) = self.resolve_cluster_uncached(text, selection);
        if let Some(out) = out_fallbacks {
            out.extend(fallbacks.iter().cloned());
        }
        self.realized_face_caches.insert_cluster(
            face_key_id,
            text,
            CachedCluster {
                value: result.clone(),
                fallbacks,
            },
            self.shaped_run_cache_cap,
        );
        result
    }

    fn cached_char_fallback_by_id(
        &self,
        face_key_id: RealizedFaceKeyId,
        ch: char,
    ) -> Option<crate::font::fallback_order::FallbackAnswerStamp> {
        self.realized_face_caches
            .resolved_char_fonts
            .get(&(face_key_id, ch))
            .and_then(|cached| cached.fallback.clone())
    }

    fn resolve_cluster_uncached(
        &mut self,
        text: &str,
        selection: RealizedFaceFontSelection<'_>,
    ) -> (
        Option<(Vec<ResolvedGlyph>, Vec<ResolvedFont>)>,
        Vec<crate::font::fallback_order::FallbackAnswerStamp>,
    ) {
        let representative = crate::composition::representative_char_for_cluster(text);
        let materialized = match representative {
            Some(ch) => self.materialized_font_for_realized_face_char(ch, selection),
            None => self.materialized_font_for_face_style_with_sizing(
                selection.family,
                selection.foundry,
                selection.weight,
                selection.slant,
                selection.width,
                selection.face_px(),
            ),
        };
        if crate::composition::composition_glyph_plan(text)
            == crate::composition::CompositionGlyphPlan::SimpleCopy
            && let Some(
                primary @ LayoutFontHandle {
                    source: LayoutFontSource::FreeTypeBitmap(_),
                    ..
                },
            ) = materialized.as_ref()
            && let Some(resolved) =
                self.resolve_bitmap_simple_copy_cluster(text, primary.clone(), selection)
        {
            return resolved;
        }

        // Route the cluster through the same representative-char font
        // resolution the renderer applies (emoji presentation via U+FE0F →
        // the color emoji font, CJK → covering font), so e.g. an emoji
        // keycap shapes to the emoji font's single color glyph instead of
        // the face font's digit + combining-keycap parts.
        let shaped_run = self.shape_run_for_realized_face_with_px(text, selection);
        if shaped_run.glyphs.is_empty() {
            return (None, Vec::new());
        }
        let mut fonts: Vec<ResolvedFont> = Vec::new();
        let mut by_fontdb: HashMap<fontdb::ID, ResolvedFontId> = HashMap::default();
        let selected_font = materialized.as_ref().and_then(|materialized| {
            if let LayoutFontSource::Swash(fontdb_id) = &materialized.source {
                Some((*fontdb_id, &materialized.font))
            } else {
                None
            }
        });
        let fallback_px = shaped_run.shaped_px;
        let mut glyphs = Vec::with_capacity(shaped_run.glyphs.len());
        for shaped_glyph in &shaped_run.glyphs {
            let resolved_font_id = match by_fontdb.get(&shaped_glyph.font_id) {
                Some(&id) => id,
                None => {
                    // The generation-local fontdb::ID becomes a durable
                    // identity here, immediately, in the same generation
                    // that shaped it — the conversion the ShapedGlyph docs
                    // require before any glyph id reaches rasterization.
                    let mut font = match selected_font {
                        Some((fontdb_id, font)) if fontdb_id == shaped_glyph.font_id => {
                            font.clone()
                        }
                        _ => match self
                            .resolved_font_from_fontdb_id(shaped_glyph.font_id, fallback_px)
                        {
                            Some(font) => font,
                            None => return (None, Vec::new()),
                        },
                    };
                    font.pixel_size = self.clamp_logical_font_px(font.pixel_size);
                    let id = font.id;
                    by_fontdb.insert(shaped_glyph.font_id, id);
                    if !fonts.iter().any(|f| f.id == id) {
                        fonts.push(font);
                    }
                    id
                }
            };
            glyphs.push(ResolvedGlyph {
                resolved_font_id,
                glyph_id: shaped_glyph.glyph_id.into(),
                x: shaped_glyph.x,
                y: shaped_glyph.y,
                x_advance: shaped_glyph.x_advance,
                cluster_start: shaped_glyph.cluster_start as u32,
                cluster_end: shaped_glyph.cluster_end as u32,
            });
        }
        let face_key_id = self.intern_realized_face_key(selection);
        let fallbacks = representative
            .and_then(|ch| self.cached_char_fallback_by_id(face_key_id, ch))
            .into_iter()
            .collect();
        (Some((glyphs, fonts)), fallbacks)
    }

    fn resolve_bitmap_simple_copy_cluster(
        &mut self,
        text: &str,
        primary: LayoutFontHandle,
        selection: RealizedFaceFontSelection<'_>,
    ) -> Option<(
        Option<(Vec<ResolvedGlyph>, Vec<ResolvedFont>)>,
        Vec<crate::font::fallback_order::FallbackAnswerStamp>,
    )> {
        let mut pen_x = 0.0;
        let mut glyphs = Vec::with_capacity(text.chars().count());
        let mut fonts = Vec::new();
        let mut fallbacks = Vec::new();
        let face_key_id = self.intern_realized_face_key(selection);
        if let Some(representative) = crate::composition::representative_char_for_cluster(text) {
            // The representative may itself be a bitmap fallback. Characters
            // the bitmap covers never call `materialize_char_font`, so this
            // stamp is the only record that the cluster followed that front.
            fallbacks.extend(self.cached_char_fallback_by_id(face_key_id, representative));
        }
        for (cluster_start, ch) in text.char_indices() {
            let materialized = if self.materialized_font_has_char(&primary, ch) {
                primary.clone()
            } else {
                let (fallback, stamp) = self.materialize_char_font(ch, selection);
                fallbacks.extend(stamp);
                let fallback = fallback?;
                self.materialized_font_has_char(&fallback, ch)
                    .then_some(fallback)?
            };
            let (glyph_id, x_advance) = self.simple_copy_glyph_for_char(&materialized, ch)?;
            debug_assert_ne!(glyph_id.get(), 0);
            glyphs.push(ResolvedGlyph {
                resolved_font_id: materialized.font.id,
                glyph_id,
                x: pen_x,
                y: 0.0,
                x_advance,
                cluster_start: cluster_start as u32,
                cluster_end: (cluster_start + ch.len_utf8()) as u32,
            });
            if !fonts
                .iter()
                .any(|font: &ResolvedFont| font.id == materialized.font.id)
            {
                fonts.push(materialized.font);
            }
            pen_x += x_advance;
        }
        (!glyphs.is_empty()).then_some((Some((glyphs, fonts)), fallbacks))
    }

    fn simple_copy_glyph_for_char(
        &mut self,
        materialized: &LayoutFontHandle,
        ch: char,
    ) -> Option<(neomacs_display_protocol::font::ResolvedGlyphId, f32)> {
        let (glyph_id, measured_advance_px) = match &materialized.source {
            LayoutFontSource::FreeTypeBitmap(opened) => {
                let glyph_id = opened.glyph_for_char(ch)?;
                let advance = opened.glyph_advance_px(glyph_id).ok()?;
                (glyph_id, advance)
            }
            LayoutFontSource::Swash(fontdb_id) => {
                let font = self
                    .font_system
                    .get_font(*fontdb_id, fontdb::Weight(materialized.font.weight))?;
                let swash = font.as_swash();
                let glyph_id = swash.charmap().map(ch);
                if glyph_id == 0 {
                    return None;
                }
                let advance = swash
                    .glyph_metrics(&[])
                    .scale(materialized.font.pixel_size)
                    .advance_width(glyph_id);
                let advance = self
                    .platform_faces
                    .direct_glyph_advance(
                        &self.font_resolver,
                        self.desktop_font_render_options,
                        materialized,
                        ch,
                    )
                    .unwrap_or(advance);
                (glyph_id.into(), advance)
            }
        };
        let directwrite_advance = self
            .platform_faces
            .directwrite_glyph_advance(materialized, ch);
        Some((
            glyph_id,
            crate::font_backend::outline_layout_advance(
                materialized.font.identity.backend,
                directwrite_advance,
                materialized.font.glyph_advance,
                measured_advance_px,
            ),
        ))
    }

    /// Build a [`ResolvedFont`] for a concrete fontdb face chosen by
    /// shaping. Recover native metrics and selector metadata when the platform
    /// names the same instance; otherwise use the selected file's metrics.
    /// Diagnostic family metadata still comes from the shaping-selected face.
    fn resolved_font_from_fontdb_id(
        &mut self,
        font_id: fontdb::ID,
        font_size: f32,
    ) -> Option<ResolvedFont> {
        let (file, face_index, postscript_name, style, stretch, family, file_weight) = {
            let face = self.font_system.db().face(font_id)?;
            (
                fontdb_face_file(face),
                face.index,
                Some(face.post_script_name.clone()).filter(|name| !name.is_empty()),
                face.style,
                face.stretch,
                face.families
                    .first()
                    .map(|(name, _)| name.clone())
                    .unwrap_or_default(),
                face.weight.0,
            )
        };
        let identity = self.fontdb_face_identity(
            file.as_deref(),
            face_index,
            postscript_name.clone(),
            &family,
        );
        // Recover native metrics and selector metadata only for this exact
        // instance. A same-family match can select another file or variation;
        // neither may supply metrics for the face shaping already chose.
        // Observe the already chosen identity instead of selecting a family
        // winner, which can be another width, file, or variation.
        let platform = self.font_resolver.observe_exact_font(&identity, &family);
        let px_metrics = self
            .probe_resolved_font_metrics(&identity, platform.as_ref(), font_size)
            .or_else(|| {
                self.font_px_metrics_from_selected_face(
                    font_id,
                    font_size,
                    &identity.variation_coords,
                )
            });
        let vertical = px_metrics
            .map(|metrics| FontVerticalMetrics {
                ascent: metrics.ascent.max(0) as f32,
                descent: metrics.descent.max(0) as f32,
                line_height: metrics.height.max(1) as f32,
            })
            .or_else(|| self.font_metrics_from_selected_face(font_id, font_size));
        let spacing = match platform.as_ref() {
            Some(matched) => matched.metadata.fixed_spacing_policy(),
            None if self.font_resolver.family_prefers_monospace(&family) => {
                neomacs_display_protocol::font::FixedFontSpacing::MonospaceOrCharacterCell
            }
            None => neomacs_display_protocol::font::FixedFontSpacing::ProportionalOrDual,
        };
        let weight = platform
            .as_ref()
            .and_then(|matched| matched.weight())
            .unwrap_or(file_weight);
        let replay = swash_file_replay(&identity)?;
        let raster_policy = self.face_raster_policy(&identity, font_size);
        let glyph_advance = resolved_font_advance(spacing, px_metrics, &replay);
        self.observe_opened_font_vertical_metrics(vertical);
        Some(self.font_instances.intern(identity, replay, font_size, || {
            FontInstanceProperties {
                family,
                full_name: None,
                postscript_name,
                weight,
                slant: font_slant_kind_from_fontdb(style),
                width: stretch.to_number(),
                ascent_px: vertical.as_ref().map(|v| v.ascent).unwrap_or(0.0),
                descent_px: vertical.as_ref().map(|v| v.descent).unwrap_or(0.0),
                space_advance_px: px_metrics
                    .map(|metrics| metrics.space_width.max(0) as f32)
                    .unwrap_or(0.0),
                glyph_advance,
                spacing: platform
                    .as_ref()
                    .and_then(|matched| matched.metadata.spacing),
                raster_policy,
            }
        }))
    }

    /// Measure one character after platform selection has produced its exact
    /// font identity.
    fn measure_resolved_char(
        &mut self,
        ch: char,
        resolved: &ResolvedCharFont,
        font_size: f32,
    ) -> f32 {
        if let Some(matched) = resolved.platform.as_ref()
            && matched.metadata.size.is_fixed()
        {
            match self.open_bitmap_font(matched, font_size) {
                Ok(opened) => {
                    return opened
                        .glyph_for_char(ch)
                        .and_then(|glyph| opened.glyph_advance_px(glyph).ok())
                        .filter(|width| valid_advance(*width))
                        .unwrap_or(opened.metrics().space_advance_px);
                }
                Err(error) => tracing::warn!(
                    target: "font_boundary",
                    identity = %matched.identity.stable_key,
                    %error,
                    character = %ch.escape_unicode(),
                    "failed to reopen selected fixed font for measurement"
                ),
            }
        }
        let Some(attrs) = self.build_attrs_for_resolved_char(resolved, font_size) else {
            tracing::error!(
                target: "font_boundary",
                character = %ch.escape_unicode(),
                identity = resolved.platform.as_ref().map(|font| font.identity.stable_key.as_str()),
                "exact platform font could not be loaded for character measurement"
            );
            return round_integer_advance_px(font_size * 0.6);
        };
        if self.font_system.db().is_empty() {
            return round_integer_advance_px(font_size * 0.6);
        }
        let line_height = font_size * 1.3;
        let metrics = safe_metrics(font_size, line_height);

        let mut buffer = Buffer::new_empty(metrics);
        buffer.set_size(
            &mut self.font_system,
            Some(font_size * 4.0),
            Some(font_size * 2.0),
        );

        let text = String::from(ch);
        buffer.set_text(
            &mut self.font_system,
            &text,
            &attrs.as_attrs(),
            cosmic_text::Shaping::Advanced,
            None,
        );
        buffer.shape_until_scroll(&mut self.font_system, false);

        let measured = buffer
            .layout_runs()
            .find_map(|run| run.glyphs.iter().next().map(|glyph| glyph.w))
            .unwrap_or(font_size * 0.6);
        round_integer_advance_px(measured)
    }

    /// Build the semantic shaping request for a character.
    ///
    /// This is deliberately distinct from
    /// `materialized_font_for_realized_face_char`: the request preserves the
    /// platform selector answer used to pin shaping, while materialization
    /// records the concrete font that shaping opened.
    fn font_request_for_char(
        &mut self,
        ch: char,
        selection: RealizedFaceFontSelection<'_>,
    ) -> ResolvedCharFont {
        let requested_slant = selection.slant;
        if ch.is_ascii() {
            let platform = self.platform_face_match(
                selection.family,
                selection.foundry,
                selection.weight,
                selection.slant,
                selection.width,
                selection.font_size(),
            );
            let resolved_family = platform
                .as_ref()
                .map(|matched| matched.metadata.family.as_str())
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    self.resolve_family(&self.font_resolver.resolve_family(selection.family), None)
                });
            // Snap to the family's available/instance weight, matching the
            // font actually opened (and what `build_attrs` renders with), so
            // `font-at` reports the opened instance's weight like GNU — e.g.
            // a semi-light request on variable Noto Sans reports light.
            let resolved_weight = platform
                .as_ref()
                .and_then(|matched| matched.weight())
                .unwrap_or_else(|| {
                    crate::font::font_match::resolve_weight_in_family(
                        &self.font_system,
                        &resolved_family,
                        selection.weight,
                        selection.italic,
                    )
                });
            let resolved_slant = platform
                .as_ref()
                .map(|matched| matched.slant())
                .unwrap_or(requested_slant);
            return ResolvedCharFont {
                family: resolved_family,
                weight: resolved_weight,
                slant: resolved_slant,
                platform,
                fallback: None,
                open_size: selection.face_px(),
            };
        }

        let resolution = self.font_resolver.resolve_character_with_charset(
            selection.family,
            selection.foundry,
            selection.fontset_name,
            ch,
            selection.weight,
            requested_slant,
            selection.width,
            self.selection_size(selection.font_size()),
            selection.fontset,
            selection.preferred_charset,
        );
        if let Some(matched) = resolution.font {
            let resolved_family = self.resolve_family(matched.family(), matched.file_path());
            let resolved_weight = matched.weight().unwrap_or_else(|| {
                crate::font::font_match::resolve_weight_in_family(
                    &self.font_system,
                    &resolved_family,
                    selection.weight,
                    selection.italic,
                )
            });
            let resolved_slant = matched.slant();
            let platform = self.materialize_platform_match(matched);
            return ResolvedCharFont {
                weight: resolved_weight,
                family: resolved_family,
                slant: resolved_slant,
                platform,
                fallback: resolution.fallback,
                open_size: selection
                    .face_px()
                    .fallback_open_size(resolution.open_layout_px),
            };
        }

        ResolvedCharFont {
            family: selection.family.to_string(),
            weight: selection.weight,
            slant: requested_slant,
            platform: None,
            fallback: resolution.fallback,
            open_size: selection.face_px().fallback_open_size(None),
        }
    }

    /// Get the advance width for a single character.
    pub fn char_width(
        &mut self,
        ch: char,
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
    ) -> f32 {
        self.char_width_for_realized_face(
            ch,
            RealizedFaceFontSelection::new(family, weight, italic, font_size),
        )
    }

    pub fn char_width_for_realized_face(
        &mut self,
        ch: char,
        selection: RealizedFaceFontSelection<'_>,
    ) -> f32 {
        // For ASCII, resolve via the face-run MRU / ASCII cache without
        // rebuilding a heap-allocated `MetricsCacheKey` on every character.
        let cp = ch as u32;
        if cp < 128 {
            return self.resolved_face_ascii_metrics(selection).ascii_widths[cp as usize];
        }

        // Non-ASCII: resolve the actual covering font for this character.
        // GNU's font_range starts from the selected font and advances only
        // while font_encode_char accepts each concrete character; a broad
        // Unicode script cache is too coarse for Common/emoji symbols.
        let face_key_id = self.intern_realized_face_key(selection);
        let char_key = (face_key_id, ch);
        if let Some(cached) = self.realized_face_caches.char_widths.get_mut(&char_key)
            && fallback_stamp_holds(&mut cached.fallback)
        {
            return cached.value;
        }

        let materialized = self.materialized_font_for_realized_face_char(ch, selection);
        let direct_glyph = materialized.as_ref().filter(|materialized| {
            materialized.resolution == FontResolutionSource::FacePrimary
                || materialized.font.glyph_advance.cell_advance_px().is_some()
        });
        let device_advance = materialized.as_ref().and_then(|font| {
            self.platform_faces.direct_glyph_advance(
                &self.font_resolver,
                self.desktop_font_render_options,
                font,
                ch,
            )
        });
        let w = device_advance
            .or_else(|| {
                direct_glyph
                    .and_then(|materialized| self.simple_copy_glyph_for_char(materialized, ch))
                    .map(|(_, advance_px)| advance_px)
            })
            .unwrap_or_else(|| {
                if self.fontdb_known_uncovered(ch)
                    && let Some(&(_, notdef_w)) =
                        self.realized_face_caches.notdef_fallbacks.get(&face_key_id)
                {
                    return notdef_w;
                }
                let resolved = self.font_request_for_char(ch, selection);
                self.measure_resolved_char(ch, &resolved, selection.font_size())
            });
        let fallback = self.cached_char_fallback_by_id(face_key_id, ch);
        self.realized_face_caches
            .char_widths
            .insert(char_key, OrderStamped { value: w, fallback });
        w
    }

    /// Fill ASCII width array (0-127) for given face attributes.
    /// Returns the cached array. Populates the cache on miss.
    pub fn fill_ascii_widths(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
    ) -> [f32; 128] {
        let key = self.cache_key(family, weight, italic, font_size);
        if let Some(widths) = self.ascii_cache.get(&key) {
            return *widths;
        }

        let widths = self.fill_ascii_widths_inner(family, weight, italic, font_size);
        self.ascii_cache.insert(key, widths);
        widths
    }

    /// Internal: measure all 128 ASCII characters in a single buffer.
    fn fill_ascii_widths_inner(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
    ) -> [f32; 128] {
        self.fill_ascii_widths_for_selection(RealizedFaceFontSelection::new(
            family, weight, italic, font_size,
        ))
    }

    fn fill_ascii_widths_for_selection(
        &mut self,
        selection: RealizedFaceFontSelection<'_>,
    ) -> [f32; 128] {
        let family = selection.family;
        let weight = selection.weight;
        let italic = selection.italic;
        let mut widths = [0.0f32; 128];
        let materialized = self.materialized_font_for_face_style_with_sizing(
            selection.family,
            selection.foundry,
            selection.weight,
            selection.slant,
            selection.width,
            selection.face_px(),
        );
        // Once opened (including any `face-font-rescale-alist` ratio), ASCII
        // advances belong to the opened font's pixel size, not the unrescaled
        // face request.
        let font_size = materialized
            .as_ref()
            .map(|font| font.font.pixel_size)
            .unwrap_or_else(|| self.clamp_logical_font_px(selection.font_size()));
        let glyph_advance = materialized
            .as_ref()
            .map(|font| font.font.glyph_advance)
            .unwrap_or_default();
        if let Some(LayoutFontHandle {
            source: LayoutFontSource::FreeTypeBitmap(font),
            px_metrics,
            ..
        }) = materialized.as_ref()
        {
            let space_width = px_metrics
                .map(|metrics| metrics.metrics().space_width as f32)
                .filter(|width| valid_advance(*width))
                .unwrap_or_else(|| round_integer_advance_px(font_size * 0.6));
            widths[..32].fill(space_width);
            widths[127] = space_width;
            for cp in 32u32..127 {
                let ch = char::from_u32(cp).unwrap();
                widths[cp as usize] = font
                    .glyph_for_char(ch)
                    .and_then(|glyph| font.glyph_advance_px(glyph).ok())
                    .filter(|width| valid_advance(*width))
                    .map(|width| glyph_advance.resolve(width))
                    .unwrap_or(space_width);
            }
            return widths;
        }
        if let Some(font) = materialized.as_ref()
            && let Some(widths) = self.platform_faces.native_ascii_advances(font, font_size)
        {
            return widths;
        }
        if let Some(device_advances) = materialized
            .as_ref()
            .and_then(|font| font.opened_ascii_advances.as_deref())
        {
            debug_assert_eq!(
                device_advances.device_pixel_size(),
                Self::opened_font_metric_size(font_size).rounded_device_px(),
                "cached advances must belong to the opened font's identity-CTM size"
            );
            let space_width = device_advances
                .logical_advance(' ', neomacs_display_protocol::geometry::DeviceScale::ONE)
                .unwrap_or_else(|| round_integer_advance_px(font_size * 0.6));
            widths[..32].fill(space_width);
            widths[127] = space_width;
            for byte in 32u8..127 {
                widths[usize::from(byte)] = device_advances
                    .logical_advance(
                        char::from(byte),
                        neomacs_display_protocol::geometry::DeviceScale::ONE,
                    )
                    .unwrap_or(space_width);
            }
            return widths;
        }
        let attrs = materialized
            .as_ref()
            .and_then(|font| self.build_attrs_for_materialized_font(font))
            .unwrap_or_else(|| {
                self.build_attrs(
                    family,
                    weight,
                    if italic {
                        FontSlant::Italic
                    } else {
                        FontSlant::Normal
                    },
                    font_size,
                )
            });
        if self.font_system.db().is_empty() {
            widths.fill(round_integer_advance_px(
                glyph_advance.resolve(font_size * 0.6),
            ));
            return widths;
        }
        let line_height = font_size * 1.3;
        let metrics = safe_metrics(font_size, line_height);

        // Measure each printable ASCII character individually.
        // GNU's ftcrfont driver probes every absent printable through glyph 0,
        // then xdisp uses the primary font's space width for a missing glyph.
        // Prefer that exact primary probe; semantic shaping may choose a
        // covering fallback, which is specifically wrong for ASCII.
        let measured_primary_space = materialized
            .as_ref()
            .and_then(|font| font.px_metrics)
            .map(|font| font.metrics().space_width as f32)
            .filter(|width| valid_advance(*width));
        let shaped_space_width = || {
            let mut buffer = Buffer::new_empty(metrics);
            buffer.set_size(
                &mut self.font_system,
                Some(font_size * 4.0),
                Some(font_size * 2.0),
            );
            buffer.set_text(
                &mut self.font_system,
                " ",
                &attrs.as_attrs(),
                cosmic_text::Shaping::Advanced,
                None,
            );
            buffer.shape_until_scroll(&mut self.font_system, false);
            buffer
                .layout_runs()
                .find_map(|run| run.glyphs.iter().next().map(|glyph| glyph.w))
                .unwrap_or(font_size * 0.6)
        };
        let raw_space_width = measured_primary_space.unwrap_or_else(shaped_space_width);
        let space_width = round_integer_advance_px(glyph_advance.resolve(raw_space_width));
        // Control chars (0-31) and DEL (127) get space width
        widths[..32].fill(space_width);
        widths[127] = space_width;

        // Measure printable ASCII (32-126) using a single buffer with all chars.
        // Shape them individually to get per-character advances.
        for cp in 32u32..127 {
            let ch = char::from_u32(cp).unwrap();
            if materialized
                .as_ref()
                .is_some_and(|font| !self.materialized_font_has_char(font, ch))
            {
                widths[cp as usize] = space_width;
                continue;
            }
            if ch == ' ' {
                widths[cp as usize] = space_width;
                continue;
            }
            let mut buffer = Buffer::new_empty(metrics);
            buffer.set_size(
                &mut self.font_system,
                Some(font_size * 4.0),
                Some(font_size * 2.0),
            );
            let text = String::from(ch);
            buffer.set_text(
                &mut self.font_system,
                &text,
                &attrs.as_attrs(),
                cosmic_text::Shaping::Advanced,
                None,
            );
            buffer.shape_until_scroll(&mut self.font_system, false);

            let width = buffer
                .layout_runs()
                .find_map(|run| run.glyphs.iter().next().map(|glyph| glyph.w))
                .map(|width| glyph_advance.resolve(width))
                .unwrap_or(space_width);
            let width = round_integer_advance_px(width);
            widths[cp as usize] = width;
        }

        widths
    }

    /// Get font metrics (ascent, descent, line height, char width) for a face.
    pub fn font_metrics(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
    ) -> FontMetrics {
        self.font_metrics_for_selection(RealizedFaceFontSelection::new(
            family, weight, italic, font_size,
        ))
    }

    pub fn font_metrics_for_selection(
        &mut self,
        selection: RealizedFaceFontSelection<'_>,
    ) -> FontMetrics {
        self.observe_font_metrics_for_selection(selection).metrics
    }

    /// Capture image identity only from a certified primary-font observation.
    pub(crate) fn image_font_context_for_selection(
        &mut self,
        selection: RealizedFaceFontSelection<'_>,
    ) -> Result<ImageFaceFont, ImageFontUnavailable> {
        let observation = self.observe_font_metrics_for_selection(selection);
        let pixel_size = observation
            .image_pixel_size
            .ok_or(ImageFontUnavailable::NoOpenedFont)?;
        // Empty family has the same explicit primary-family policy as row fonts.
        let family = if selection.family.is_empty() {
            neomacs_display_protocol::face::default_font_family()
        } else {
            std::sync::Arc::from(selection.family)
        };
        ImageFaceFont::from_opened_pixels(pixel_size, family)
            .ok_or(ImageFontUnavailable::InvalidFamily)
    }

    fn observe_font_metrics_for_selection(
        &mut self,
        selection: RealizedFaceFontSelection<'_>,
    ) -> FontMetricObservation {
        if let Some(idx) = self.find_face_metrics_mru(selection) {
            if let Some(observation) = self.face_metrics_mru[idx].observation {
                return observation;
            }
            if let Some(observation) = self
                .metrics_cache
                .get(&self.face_metrics_mru[idx].key)
                .copied()
            {
                self.face_metrics_mru[idx].observation = Some(observation);
                return observation;
            }
        }
        let family = selection.family;
        let weight = selection.weight;
        let italic = selection.italic;
        let font_size = selection.font_size();
        let key = self
            .cache_key(family, weight, italic, font_size)
            .with_face_style(selection.foundry, selection.slant, selection.width);
        if let Some(observation) = self.metrics_cache.get(&key).copied() {
            let widths = self.ascii_cache.get(&key).copied();
            let vertical = self.cached_ascii_vertical_for_key(&key);
            self.insert_face_metrics_mru(CachedFaceMetricsSlot {
                key,
                ascii_widths: widths,
                ascii_vertical: vertical,
                observation: Some(observation),
                printable_ascii: None,
            });
            return observation;
        }

        let primary_override = self
            .materialized_font_for_face_style_with_sizing(
                selection.family,
                selection.foundry,
                selection.weight,
                selection.slant,
                selection.width,
                selection.face_px(),
            )
            .and_then(|font| font.px_metrics);
        let (vertical, advances, effective_size, image_pixel_size, source) =
            if let Some(observed) = primary_override {
                let probe = observed.metrics();
                (
                    FontVerticalMetrics {
                        ascent: probe.ascent.max(0) as f32,
                        descent: probe.descent.max(0) as f32,
                        line_height: probe.height.max(1) as f32,
                    },
                    observed.advances(),
                    GraphicFontSizePx::new(probe.pixel_size as f32),
                    std::num::NonZeroU32::new(probe.pixel_size),
                    observed.source(),
                )
            } else {
                let (selected_font_id, measured_space_width) =
                    self.selected_font_id_and_space_width(family, weight, italic, font_size);
                let vertical = if let Some(font_id) = selected_font_id {
                    self.observe_selected_face_vertical_metrics(font_id, font_size)
                } else {
                    None
                };
                let vertical = vertical.unwrap_or_else(|| FontVerticalObservation {
                    metrics: self
                        .glyph_box_fallback_vertical_metrics(family, weight, italic, font_size),
                    advances: None,
                    effective_size: GraphicFontSizePx::new(font_size),
                    // A glyph box does not certify an opened primary-font size.
                    image_pixel_size: None,
                    source: FontMetricSource::GlyphBoxFallback,
                });
                let advances = vertical.advances.unwrap_or_else(|| {
                    let ascii_widths = self.fill_ascii_widths(family, weight, italic, font_size);
                    FontAdvanceMetrics::from_ascii_widths(measured_space_width, &ascii_widths)
                });
                (
                    vertical.metrics,
                    advances,
                    vertical.effective_size,
                    vertical.image_pixel_size,
                    vertical.source,
                )
            };
        let frame_cell = derive_observed_frame_cell_metrics(
            self.font_resolver.family_prefers_monospace(family),
            font_size,
            effective_size,
            vertical,
            advances,
        );
        if frame_cell.confidence == MetricConfidence::Degraded {
            tracing::debug!(
                "font_metrics: degraded frame cell width fallback for family={family:?} size={font_size}"
            );
        }
        let observation = FontMetricObservation {
            metrics: FontMetrics {
                ascent: frame_cell.ascent,
                descent: frame_cell.descent,
                line_height: frame_cell.line_height,
                char_width: frame_cell.column_width,
                space_width: advances.space_width,
            },
            effective_size,
            image_pixel_size,
            source,
        };

        tracing::trace!(?source, family, font_size, "observed font metrics");
        self.metrics_cache.insert(key.clone(), observation);
        let widths = self.ascii_cache.get(&key).copied();
        let vertical = self.cached_ascii_vertical_for_key(&key);
        self.insert_face_metrics_mru(CachedFaceMetricsSlot {
            key,
            ascii_widths: widths,
            ascii_vertical: vertical,
            observation: Some(observation),
            printable_ascii: None,
        });
        observation
    }

    /// Resolve and measure the default cell of one graphic frame as a single
    /// typed publication unit.
    #[cfg(test)]
    pub(crate) fn frame_cell_geometry(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
        requested_size: f32,
        domain: FrameFontDomain,
    ) -> FrameCellGeometry {
        self.frame_cell_geometry_for_selection(
            RealizedFaceFontSelection::new(family, weight, italic, requested_size),
            requested_size,
            domain,
        )
    }

    /// Resolve and measure the default cell of one graphic frame using the
    /// face's complete font selection (`family`, `foundry`, `weight`, `slant`,
    /// `width`), preserving `requested_size` for `FrameFontDomain` checks.
    pub(crate) fn frame_cell_geometry_for_selection(
        &mut self,
        selection: RealizedFaceFontSelection<'_>,
        requested_size: f32,
        domain: FrameFontDomain,
    ) -> FrameCellGeometry {
        let Some(requested_size) = domain.graphic_size(requested_size) else {
            return FrameCellGeometry::TerminalCell;
        };
        let selection = selection.with_px(requested_size.get());
        let observation = self.observe_font_metrics_for_selection(selection);
        tracing::trace!(
            source = ?observation.source,
            family = selection.family,
            font_size = observation.effective_size.unwrap_or(requested_size).get(),
            "publishing graphic frame cell geometry"
        );
        FrameCellGeometry::Graphic(GraphicFrameCellGeometry {
            font_size: observation.effective_size.unwrap_or(requested_size),
            metrics: observation.metrics,
        })
    }

    fn glyph_box_fallback_vertical_metrics(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
        font_size: f32,
    ) -> FontVerticalMetrics {
        let attrs = self.build_attrs(
            family,
            weight,
            if italic {
                FontSlant::Italic
            } else {
                FontSlant::Normal
            },
            font_size,
        );
        let line_height = font_size * 1.3;
        let metrics = safe_metrics(font_size, line_height);

        let mut ascent = font_size.ceil().max(1.0);
        let mut descent = (line_height.ceil() - ascent).max(0.0);
        let mut actual_line_height = (ascent + descent).max(1.0);
        if self.font_system.db().is_empty() {
            return FontVerticalMetrics {
                ascent,
                descent,
                line_height: actual_line_height,
            };
        }

        // Fallback only: measure a representative glyph box when the selected
        // font's global tables are unavailable or obviously pathological.
        let sample = " Mg";
        let mut buffer = Buffer::new_empty(metrics);
        buffer.set_size(
            &mut self.font_system,
            Some(font_size * 8.0),
            Some(font_size * 2.0),
        );
        buffer.set_text(
            &mut self.font_system,
            sample,
            &attrs.as_attrs(),
            cosmic_text::Shaping::Advanced,
            None,
        );
        buffer.shape_until_scroll(&mut self.font_system, false);

        if let Some(layout) = buffer.line_layout(&mut self.font_system, 0)
            && let Some(line) = layout.first()
        {
            ascent = line.max_ascent.ceil().max(1.0);
            descent = line.max_descent.ceil().max(0.0);
            actual_line_height = (ascent + descent).max(1.0);
        }

        FontVerticalMetrics {
            ascent,
            descent,
            line_height: actual_line_height,
        }
    }

    /// Handle `(clear-face-cache &optional THOROUGHLY)` using GNU's
    /// `CLEAR_FONT_TABLE_COUNT` (100) / `CLEAR_FONT_TABLE_NFONTS` (10)
    /// cadence (`src/xfaces.c:337-342, 754-792`).
    ///
    /// Note on GNU comparison: GNU's `clear_font_cache` (`src/font.c:4554`)
    /// only frees driver caches whose `NUM-FRAMES == 0` (so nothing for live
    /// frames even when `thoroughly` is non-nil), and GNU also advances its
    /// `clear_font_table_count` counter from `recompute_basic_faces`, periodic
    /// redisplay clears, `set-fontset-font`, and `clear-composition-cache`.
    /// Neomacs is intentionally stricter on memory reclamation (perf-only, no
    /// observable Elisp difference): ordinary `(clear-face-cache)` calls bump
    /// `face_change_count` and retry any previously failed exact font loads
    /// without unloading opened fonts, while `thoroughly` or every 100th call
    /// with `> 10` cached fonts purges service-local opened-font and
    /// measurement caches. Process-global fallback orders and platform
    /// fontconfig catalog caches stay intact (explicit `(clear-font-cache)`
    /// still refreshes everything).
    pub fn clear_face_cache(&mut self, thoroughly: bool) -> bool {
        const CLEAR_FONT_TABLE_COUNT: usize = 100;
        const CLEAR_FONT_TABLE_NFONTS: usize = 10;

        // GNU `Fclear_face_cache` sets `face_change`, so the next redisplay
        // realizes every face again, and a face realized again re-runs
        // `font_load_for_lface` under the current `face-font-rescale-alist`
        // (`src/xfaces.c:6008-6031`). Drop every answer materialized for a
        // realized face; platform font files and the frame font handle are
        // not face-realization answers and survive, as the driver cache and
        // FRAME_FONT do in GNU.
        self.clear_realized_face_fonts();

        // Cheap map retain: let a previously unreadable font file be retried
        // on the next clear without waiting for thorough/100th/catalog change.
        self.font_file_cache.retry_failed_exact_faces();

        let should_check_unload = if thoroughly {
            self.clear_face_cache_count = 0;
            true
        } else {
            self.clear_face_cache_count += 1;
            if self.clear_face_cache_count >= CLEAR_FONT_TABLE_COUNT {
                self.clear_face_cache_count = 0;
                true
            } else {
                false
            }
        };

        if should_check_unload && self.loaded_font_cache_count() > CLEAR_FONT_TABLE_NFONTS {
            self.clear_measurement_caches();
            true
        } else {
            false
        }
    }

    /// Drop the fonts every realized face owns, keeping the driver-level
    /// opened-font cache (`opened_face_font_cache`, already keyed by final
    /// `OpenedPx` and governed by `CLEAR_FONT_TABLE_COUNT = 100`), font files,
    /// and the frame font handle. Called on GNU `(clear-face-cache)`.
    fn clear_realized_face_fonts(&mut self) {
        self.resolved_face_font_cache.clear();
        self.open_face_policy_cache.clear();
        self.face_metrics_mru.clear();
        self.metrics_cache.clear();
        self.ascii_cache.clear();
        self.shaped_run_cache.clear();
        self.interned_char_font_cache.clear();
        self.realized_ascii_char_glyph_cache.clear();
        self.realized_face_caches.clear_all();
        self.realized_fonts_by_id.clear();
        self.realized_cache_epoch = self.realized_cache_epoch.wrapping_add(1);
        self.primary_pin_cache.clear();
        self.primary_match_cache.clear();
    }

    fn loaded_font_cache_count(&mut self) -> usize {
        let platform_faces = self.platform_faces.len();

        self.opened_face_font_cache
            .len()
            .max(self.resolved_face_font_cache.len())
            .max(platform_faces)
    }

    /// Clear all caches. Call when fonts change (e.g., text-scale-adjust).
    /// Canonical font instances intentionally survive: IDs are durable and
    /// records are dropped only by a catalog advance, not request changes.
    pub fn clear_caches(&mut self) {
        self.clear_measurement_caches();
        self.font_resolver.clear_caches();
    }

    /// Explicit Lisp `(clear-font-cache)` invalidation: rebuild the native
    /// catalog now (publishing one change, which secondary
    /// `FontMetricsService` instances also observe), reload system fontdb
    /// state, and drop all measurement, resolver, and fallback caches.
    pub fn clear_font_cache_and_refresh_catalog(&mut self) {
        self.clear_face_cache_count = 0;
        let change = self.font_resolver.force_refresh_catalog();
        #[cfg(not(test))]
        {
            neomacs_font_materializer::reset_system_font_system(&mut self.font_system);
        }
        #[cfg(test)]
        {
            self.font_system = self.test_catalog().font_system();
        }
        self.font_file_cache = FontFileCache::new();
        let _ = self.font_catalog.observe(change);
        let _ =
            process_catalog_generation_changed(self.font_resolver.published_catalog_generation());
        self.clear_caches();
        self.font_instances.invalidate_catalog_records();
    }

    /// Worker-local reset. Catalog, fontset, and symbol-policy changes on
    /// the main service still go through [`Self::clear_caches`], which also
    /// drops the process-global fallback orders.
    pub(crate) fn clear_local_caches(&mut self) {
        self.clear_measurement_caches();
        self.font_resolver.clear_service_caches();
    }

    fn clear_measurement_caches(&mut self) {
        self.platform_faces.clear();
        self.coverage_bitmap_fonts.clear();
        self.ascii_cache.clear();
        self.face_metrics_mru.clear();
        self.metrics_cache.clear();
        self.shaped_run_cache.clear();
        self.resolved_face_font_cache.clear();
        self.opened_face_font_cache.clear();
        self.open_face_policy_cache.clear();
        self.rescale_ratio_cache.clear();
        self.interned_char_font_cache.clear();
        self.probed_px_metrics_cache.borrow_mut().clear();
        self.fontdb_coverage = None;
        self.realized_ascii_char_glyph_cache.clear();
        self.realized_face_caches.clear_all();
        self.realized_fonts_by_id.clear();
        self.realized_cache_epoch = self.realized_cache_epoch.wrapping_add(1);
        self.primary_pin_cache.clear();
        self.primary_match_cache.clear();
        // A previously missing/replaced file may become available after the
        // caller refreshes fonts. Successful pins remain valid for this
        // FontSystem; failed materializations must be retryable.
        self.font_file_cache.retry_failed_exact_faces();
    }

    /// Number of times `shape_run` actually invoked cosmic-text shaping (i.e.
    /// `shaped_run_cache` misses). Used by tests to assert the measure/render
    /// double-shape is deduped to one shape per (run, face).
    #[cfg(test)]
    pub(crate) fn shape_calls(&self) -> usize {
        self.n_shape_calls
    }

    #[cfg(test)]
    pub(crate) fn open_face_font_misses(&self) -> usize {
        self.n_open_face_font_misses
    }

    #[cfg(test)]
    pub(crate) fn realized_char_glyph_misses(&self) -> usize {
        self.n_realized_char_glyph_misses
    }

    /// Encode one character through an already-materialized font handle without
    /// locking the global foundry table. Mirrors `select_font_for_realized_face_char`.
    fn encode_char_for_materialized(
        font_system: &mut FontSystem,
        materialized: &LayoutFontHandle,
        ch: char,
    ) -> Option<u32> {
        match &materialized.source {
            LayoutFontSource::Swash(fontdb_id) => font_system
                .get_font(*fontdb_id, fontdb::Weight(materialized.font.weight))
                .and_then(|font| {
                    let glyph = font.as_swash().charmap().map(ch);
                    (glyph != 0).then_some(u32::from(glyph))
                }),
            LayoutFontSource::FreeTypeBitmap(font) => {
                font.glyph_for_char(ch).map(|glyph| glyph.get())
            }
        }
    }

    /// Stamp a face's primary `ResolvedFontId` and insert its `ResolvedFont`
    /// into `frame_fonts` only when absent, avoiding per-frame `ResolvedFont`
    /// clones when hitting `face_metrics_mru` / `resolved_face_font_cache`.
    fn realize_face_primary_font_into_frame(
        &mut self,
        face_id: neomacs_display_protocol::types::FaceId,
        face: &mut neomacs_display_protocol::face::Face,
        frame_fonts: &mut neomacs_display_protocol::font::ResolvedFontTable,
    ) -> bool {
        let primary_family = if face.font_family.trim().is_empty() {
            "monospace"
        } else {
            face.font_family.as_ref()
        };
        let slant = face
            .font_slant
            .and_then(FontSlant::from_gnu_numeric)
            .unwrap_or(if face.is_italic() {
                FontSlant::Italic
            } else {
                FontSlant::Normal
            });
        let width = face
            .font_width
            .and_then(FontWidth::from_gnu_numeric)
            .unwrap_or(FontWidth::Normal);
        let font_size = face.font_size.max(1.0);
        let face_px = protocol_face_px(face_id, font_size);
        let foundry = face.font_foundry.as_deref();
        let generation = self.font_resolver.active_fontset_generation();
        if face_px.is_primary_opened() || self.rescale_rules.is_empty() {
            let style_selection = RealizedFaceFontSelection {
                family: primary_family,
                foundry,
                fontset_name: None,
                weight: face.font_weight,
                italic: slant.is_italic(),
                slant,
                width,
                size: face_px,
                fontset: crate::font::fallback_order::FaceFontsetId::default(),
                preferred_charset: None,
            };
            if let Some(idx) = self.face_metrics_mru.iter().position(|slot| {
                slot.key
                    .matches_realized_selection(style_selection, self.device_scale, generation)
            }) {
                if idx > 0 {
                    self.face_metrics_mru[..=idx].rotate_right(1);
                }
                if let Some(cached) = self
                    .resolved_face_font_cache
                    .get(&self.face_metrics_mru[0].key)
                {
                    let Some(handle) = cached.as_ref() else {
                        return false;
                    };
                    face.default_resolved_font_id = Some(handle.font.id);
                    if face.font_file_path.is_none() {
                        face.font_file_path = handle
                            .font
                            .identity
                            .file_path
                            .as_deref()
                            .map(std::sync::Arc::from);
                    }
                    if !frame_fonts.contains_key(&handle.font.id) {
                        frame_fonts.insert(handle.font.id, handle.font.clone());
                    }
                    return true;
                }
            }
        }
        let Some(handle) = self.materialized_font_for_face_style_with_sizing(
            primary_family,
            foundry,
            face.font_weight,
            slant,
            width,
            face_px,
        ) else {
            return false;
        };
        face.default_resolved_font_id = Some(handle.font.id);
        if face.font_file_path.is_none() {
            face.font_file_path = handle
                .font
                .identity
                .file_path
                .as_deref()
                .map(std::sync::Arc::from);
        }
        if !frame_fonts.contains_key(&handle.font.id) {
            frame_fonts.insert(handle.font.id, handle.font);
        }
        true
    }

    /// Resolve all visible ASCII characters for one realized face in one pass,
    /// hitting `realized_ascii_char_glyph_cache` in O(1) per set bit in
    /// `ascii_mask` without re-encoding or locking the foundry table.
    fn realize_face_ascii_char_glyphs(
        &mut self,
        selection: RealizedFaceFontSelection<'_>,
        ascii_mask: [u64; 2],
        by_char: &mut rustc_hash::FxHashMap<
            char,
            neomacs_display_protocol::font::ResolvedCharGlyph,
        >,
        frame_fonts: &mut neomacs_display_protocol::font::ResolvedFontTable,
    ) {
        let family = if selection.family.trim().is_empty() {
            "monospace"
        } else {
            selection.family
        };
        let generation = self.font_resolver.active_fontset_generation();
        let style_selection = RealizedFaceFontSelection {
            family,
            foundry: selection.foundry,
            fontset_name: None,
            weight: selection.weight,
            italic: selection.slant.is_italic(),
            slant: selection.slant,
            width: selection.width,
            size: selection.face_px(),
            fontset: crate::font::fallback_order::FaceFontsetId::default(),
            preferred_charset: None,
        };
        // Fast path: check `face_metrics_mru` first to avoid allocating a
        // `MetricsCacheKey` String on steady-state frames.
        let mru_key = self
            .face_metrics_mru
            .iter()
            .find(|slot| {
                slot.key
                    .matches_realized_selection(style_selection, self.device_scale, generation)
            })
            .map(|slot| &slot.key);

        let all_hit = if let Some(key) = mru_key
            && let Some(table) = self.realized_ascii_char_glyph_cache.get(key)
        {
            let mut missing_any = false;
            for word_idx in 0..2 {
                let mut bits = ascii_mask[word_idx];
                while bits != 0 {
                    let tz = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let cp = word_idx * 64 + tz;
                    if table[cp].is_none() {
                        missing_any = true;
                        break;
                    }
                }
                if missing_any {
                    break;
                }
            }
            if !missing_any {
                let ascii_count =
                    (ascii_mask[0].count_ones() + ascii_mask[1].count_ones()) as usize;
                by_char.reserve(ascii_count);
                for word_idx in 0..2 {
                    let mut bits = ascii_mask[word_idx];
                    while bits != 0 {
                        let tz = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        let cp = word_idx * 64 + tz;
                        let ch = char::from(cp as u8);
                        if let Some(Some(glyph)) = table[cp] {
                            by_char.entry(ch).or_insert(glyph);
                            if !frame_fonts.contains_key(&glyph.resolved_font_id)
                                && let Some(font) =
                                    self.realized_fonts_by_id.get(&glyph.resolved_font_id)
                            {
                                frame_fonts.insert(glyph.resolved_font_id, font.clone());
                            }
                        }
                    }
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        if all_hit {
            return;
        }

        // Slow/cold path: resolve missing ASCII slots once for the entire face.
        let style_key = MetricsCacheKey::new_at_fontset_generation(
            family,
            selection.weight,
            selection.slant.is_italic(),
            selection.font_size(),
            self.device_scale,
            generation,
        )
        .with_face_style(selection.foundry, selection.slant, selection.width);

        // Compute which bits are missing from the cached table.
        let mut missing_mask = [0u64; 2];
        if let Some(table) = self.realized_ascii_char_glyph_cache.get(&style_key) {
            let ascii_count = (ascii_mask[0].count_ones() + ascii_mask[1].count_ones()) as usize;
            by_char.reserve(ascii_count);
            for word_idx in 0..2 {
                let mut bits = ascii_mask[word_idx];
                while bits != 0 {
                    let tz = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if table[word_idx * 64 + tz].is_none() {
                        missing_mask[word_idx] |= 1u64 << tz;
                    }
                }
            }
        } else {
            missing_mask = ascii_mask;
        }

        if (missing_mask[0] | missing_mask[1]) != 0 {
            let materialized = self.materialized_font_for_face_style_with_sizing(
                family,
                selection.foundry,
                selection.weight,
                selection.slant,
                selection.width,
                selection.face_px(),
            );
            let valid_handle = materialized.filter(|h| h.px_metrics.is_some());
            let ascii_widths = valid_handle
                .as_ref()
                .map(|_| self.resolved_face_ascii_metrics(selection).ascii_widths);
            let swash_font = valid_handle.as_ref().and_then(|h| match &h.source {
                LayoutFontSource::Swash(fontdb_id) => self
                    .font_system
                    .get_font(*fontdb_id, fontdb::Weight(h.font.weight)),
                LayoutFontSource::FreeTypeBitmap(_) => None,
            });
            if let Some(ref handle) = valid_handle {
                self.realized_fonts_by_id
                    .entry(handle.font.id)
                    .or_insert_with(|| handle.font.clone());
            }
            let table = self
                .realized_ascii_char_glyph_cache
                .entry(style_key.clone())
                .or_insert_with(|| Box::new([None; 128]));
            for word_idx in 0..2 {
                let mut bits = missing_mask[word_idx];
                while bits != 0 {
                    let tz = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let cp = word_idx * 64 + tz;
                    let ch = char::from(cp as u8);
                    #[cfg(test)]
                    {
                        self.n_realized_char_glyph_misses += 1;
                    }
                    let resolved_glyph = valid_handle.as_ref().and_then(|handle| {
                        let glyph_code = match &handle.source {
                            LayoutFontSource::Swash(_) => swash_font.as_ref().and_then(|font| {
                                let glyph = font.as_swash().charmap().map(ch);
                                (glyph != 0).then_some(u32::from(glyph))
                            }),
                            LayoutFontSource::FreeTypeBitmap(font) => {
                                font.glyph_for_char(ch).map(|glyph| glyph.get())
                            }
                        }?;
                        let advance_px = ascii_widths.as_ref()?[cp];
                        Some(neomacs_display_protocol::font::ResolvedCharGlyph {
                            resolved_font_id: handle.font.id,
                            glyph_id: neomacs_display_protocol::font::ResolvedGlyphId::new(
                                glyph_code,
                            ),
                            advance_px,
                        })
                    });
                    table[cp] = Some(resolved_glyph);
                }
            }
        }

        if let Some(table) = self.realized_ascii_char_glyph_cache.get(&style_key) {
            let ascii_count = (ascii_mask[0].count_ones() + ascii_mask[1].count_ones()) as usize;
            by_char.reserve(ascii_count);
            for word_idx in 0..2 {
                let mut bits = ascii_mask[word_idx];
                while bits != 0 {
                    let tz = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let cp = word_idx * 64 + tz;
                    let ch = char::from(cp as u8);
                    if let Some(Some(glyph)) = table[cp] {
                        by_char.entry(ch).or_insert(glyph);
                        if !frame_fonts.contains_key(&glyph.resolved_font_id)
                            && let Some(font) =
                                self.realized_fonts_by_id.get(&glyph.resolved_font_id)
                        {
                            frame_fonts.insert(glyph.resolved_font_id, font.clone());
                        }
                    }
                }
            }
        }
    }

    /// Resolve one visible non-ASCII character for a realized face, caching the
    /// encoded `ResolvedCharGlyph` stamped with its `FallbackAnswerStamp`.
    fn realize_face_non_ascii_char_glyph_with_key(
        &mut self,
        ch: char,
        selection: RealizedFaceFontSelection<'_>,
        face_key_id: RealizedFaceKeyId,
        by_char: &mut rustc_hash::FxHashMap<
            char,
            neomacs_display_protocol::font::ResolvedCharGlyph,
        >,
        frame_fonts: &mut neomacs_display_protocol::font::ResolvedFontTable,
        out_fallbacks: Option<&mut Vec<crate::font::fallback_order::FallbackAnswerStamp>>,
    ) {
        if by_char.contains_key(&ch) {
            return;
        }
        let cache_key = (face_key_id, ch);
        if let Some(cached) = self
            .realized_face_caches
            .non_ascii_glyphs
            .get_mut(&cache_key)
            && fallback_stamp_holds(&mut cached.fallback)
        {
            if let Some(out) = out_fallbacks
                && let Some(stamp) = &cached.fallback
                && !out.last().is_some_and(|prev| prev.same_answer(stamp))
            {
                out.push(stamp.clone());
            }
            if let Some(glyph) = cached.value {
                by_char.insert(ch, glyph);
                if !frame_fonts.contains_key(&glyph.resolved_font_id)
                    && let Some(font) = self.realized_fonts_by_id.get(&glyph.resolved_font_id)
                {
                    frame_fonts.insert(glyph.resolved_font_id, font.clone());
                }
            }
            return;
        }

        #[cfg(test)]
        {
            self.n_realized_char_glyph_misses += 1;
        }
        let value = self
            .materialized_font_for_realized_face_char(ch, selection)
            .and_then(|materialized| {
                materialized.px_metrics?;
                let glyph_code =
                    Self::encode_char_for_materialized(&mut self.font_system, &materialized, ch)?;
                let advance_px = self.char_width_for_realized_face(ch, selection);
                let font_id = materialized.font.id;
                self.realized_fonts_by_id
                    .entry(font_id)
                    .or_insert(materialized.font);
                Some(neomacs_display_protocol::font::ResolvedCharGlyph {
                    resolved_font_id: font_id,
                    glyph_id: neomacs_display_protocol::font::ResolvedGlyphId::new(glyph_code),
                    advance_px,
                })
            });
        let fallback = self.cached_char_fallback_by_id(face_key_id, ch);
        if let Some(out) = out_fallbacks
            && let Some(stamp) = &fallback
            && !out.last().is_some_and(|prev| prev.same_answer(stamp))
        {
            out.push(stamp.clone());
        }
        self.realized_face_caches
            .non_ascii_glyphs
            .insert(cache_key, OrderStamped { value, fallback });
        if let Some(glyph) = value {
            by_char.insert(ch, glyph);
            if !frame_fonts.contains_key(&glyph.resolved_font_id)
                && let Some(font) = self.realized_fonts_by_id.get(&glyph.resolved_font_id)
            {
                frame_fonts.insert(glyph.resolved_font_id, font.clone());
            }
        }
    }

    /// Lower the `shaped_run_cache` entry cap so tests can exercise the
    /// clear-on-overflow path without shaping `SHAPED_RUN_CACHE_CAP` runs.
    #[cfg(test)]
    pub(crate) fn set_shaped_run_cache_cap(&mut self, cap: usize) {
        self.shaped_run_cache_cap = cap;
    }
}

/// Cached realized font tables for unchanged text-body rows of a frame
/// across `CursorOnlyReplay` / `GnuNoRedisplaySkip` frames.
pub(crate) struct FrameBodyFontCache {
    frame_id: neovm_core::window::FrameId,
    face_epoch: crate::frame_face_arena::FaceEpoch,
    font_catalog_generation: neomacs_display_protocol::font::FontCatalogGeneration,
    desktop_font_render_options: Option<neomacs_display_protocol::DesktopFontRenderOptions>,
    fontset_generation: u64,
    device_scale_bits: u32,
    realized_cache_epoch: u64,
    /// `(window_id, body_content_id)` for every window whose `GlyphRowRole::Text`
    /// rows were captured into `body_fonts` / `body_char_fonts` / `body_shaped_clusters`.
    window_bodies: Vec<(neomacs_display_protocol::types::DisplayWindowId, u64)>,
    /// Primary font stamps ONLY for `FaceId`s referenced by the cached body rows
    /// (whose `FaceId -> Face` identity is pinned by `admit_retained_frame_faces`).
    body_face_primary_fonts: rustc_hash::FxHashMap<
        FaceId,
        (
            neomacs_display_protocol::font::ResolvedFontId,
            Option<std::sync::Arc<str>>,
            neomacs_display_protocol::font::ResolvedFont,
        ),
    >,
    body_fonts: neomacs_display_protocol::font::ResolvedFontTable,
    body_char_fonts: neomacs_display_protocol::font::CharFontTable,
    body_shaped_clusters: neomacs_display_protocol::font::ShapedClusterTable,
    fallbacks: Vec<crate::font::fallback_order::FallbackAnswerStamp>,
}

/// Realize resolved font identities for a finished frame, reusing cached body
/// row font realization across unchanged `CursorOnlyReplay` / `GnuNoRedisplaySkip`
/// frames so steady-state cursor motion only scans chrome and uncached rows.
pub(crate) fn realize_frame_fonts_with_body_cache(
    state: &mut neomacs_display_protocol::glyph_matrix::FrameDisplayState,
    mut service: FrameFonts<'_>,
    frame_id: neovm_core::window::FrameId,
    face_epoch: crate::frame_face_arena::FaceEpoch,
    window_bodies: &[(neomacs_display_protocol::types::DisplayWindowId, u64)],
    cache_slot: &mut Option<FrameBodyFontCache>,
) {
    let Some(svc) = service.as_mut() else {
        return;
    };
    let catalog_gen = svc.font_catalog_generation();
    let render_opts = svc.desktop_font_render_options;
    let fontset_gen = svc.font_resolver.active_fontset_generation();
    let scale_bits = svc.device_scale.get().to_bits();
    let cache_epoch = svc.realized_cache_epoch;
    state.font_catalog_generation = catalog_gen;
    state.desktop_font_render_options = render_opts;

    let hit = !window_bodies.is_empty()
        && cache_slot.as_mut().is_some_and(|cached| {
            cached.frame_id == frame_id
                && cached.face_epoch == face_epoch
                && cached.font_catalog_generation == catalog_gen
                && cached.desktop_font_render_options == render_opts
                && cached.fontset_generation == fontset_gen
                && cached.device_scale_bits == scale_bits
                && cached.realized_cache_epoch == cache_epoch
                && cached.window_bodies.as_slice() == window_bodies
                && fallback_stamps_hold(&mut cached.fallbacks)
        });

    if hit {
        let cached = cache_slot.as_ref().expect("verified body font cache hit");
        // Pass 0: stamp retained body faces from the cached primary map, and
        // realize non-body (chrome/default) faces live via MRU cache.
        let mut uncached_face_ids: Vec<FaceId> = Vec::new();
        for (&face_id, face) in &mut state.faces {
            if let Some((font_id, file_path, font)) = cached.body_face_primary_fonts.get(&face_id) {
                face.default_resolved_font_id = Some(*font_id);
                if face.font_file_path.is_none() {
                    face.font_file_path = file_path.clone();
                }
                if !state.fonts.contains_key(font_id) {
                    state.fonts.insert(*font_id, font.clone());
                }
            } else {
                uncached_face_ids.push(face_id);
            }
        }
        if !uncached_face_ids.is_empty() {
            uncached_face_ids.sort_unstable();
            for face_id in uncached_face_ids {
                if let Some(face) = state.faces.get_mut(&face_id) {
                    if !svc.realize_face_primary_font_into_frame(face_id, face, &mut state.fonts) {
                        tracing::warn!(
                            target: "font_boundary",
                            face_id = face_id.get(),
                            family = %face.font_family,
                            weight = face.font_weight,
                            "GUI face has no resolvable primary font; renderer will re-select"
                        );
                    }
                }
            }
        }
        // Seed body char/cluster maps directly from the cached realization.
        state.char_fonts = cached.body_char_fonts.clone();
        state.shaped_clusters = cached.body_shaped_clusters.clone();
        for (&font_id, font) in &cached.body_fonts {
            if !state.fonts.contains_key(&font_id) {
                state.fonts.insert(font_id, font.clone());
            }
        }
        // Resolve ONLY chrome rows of cached windows, all rows of uncached
        // windows (e.g. minibuffer), and frame chrome bands.
        realize_frame_char_fonts_filtered(
            state,
            svc,
            CharFontRowFilter::NonCachedBody { window_bodies },
            None,
        );
        return;
    }

    // Cache miss: resolve primary fonts for all faces first.
    let mut face_ids: Vec<FaceId> = state.faces.keys().copied().collect();
    face_ids.sort_unstable();
    let mut face_primary_fonts =
        rustc_hash::FxHashMap::with_capacity_and_hasher(face_ids.len(), Default::default());
    for face_id in face_ids {
        let Some(face) = state.faces.get_mut(&face_id) else {
            continue;
        };
        if svc.realize_face_primary_font_into_frame(face_id, face, &mut state.fonts) {
            if let Some(font_id) = face.default_resolved_font_id
                && let Some(font) = state.fonts.get(&font_id)
            {
                face_primary_fonts.insert(
                    face_id,
                    (font_id, face.font_file_path.clone(), font.clone()),
                );
            }
        } else {
            tracing::warn!(
                target: "font_boundary",
                face_id = face_id.get(),
                family = %face.font_family,
                weight = face.font_weight,
                "GUI face has no resolvable primary font; renderer will re-select"
            );
        }
    }

    if window_bodies.is_empty() {
        *cache_slot = None;
        realize_frame_char_fonts(state, svc);
        return;
    }

    // Resolve body rows of cached-eligible windows into clean body maps first
    // so the cache never retains chrome-only faces or chrome glyphs.
    let mut fallbacks = Vec::new();
    let mut body_fonts = neomacs_display_protocol::font::ResolvedFontTable::default();
    let mut body_char_fonts = neomacs_display_protocol::font::CharFontTable::default();
    let mut body_shaped_clusters = neomacs_display_protocol::font::ShapedClusterTable::default();
    realize_char_fonts_into(
        state,
        svc,
        CharFontRowFilter::CachedBodyOnly { window_bodies },
        &mut body_fonts,
        &mut body_char_fonts,
        &mut body_shaped_clusters,
        Some(&mut fallbacks),
    );
    for (&font_id, font) in &body_fonts {
        state.fonts.entry(font_id).or_insert_with(|| font.clone());
    }
    state.char_fonts = body_char_fonts.clone();
    state.shaped_clusters = body_shaped_clusters.clone();

    // Now resolve chrome rows, uncached windows, and frame chrome into `state`.
    realize_frame_char_fonts_filtered(
        state,
        svc,
        CharFontRowFilter::NonCachedBody { window_bodies },
        None,
    );

    // Retain primary font stamps ONLY for body-referenced faces (admitted
    // unchanged by `admit_retained_frame_faces`), never transient chrome faces.
    face_primary_fonts.retain(|face_id, _| {
        *face_id != FaceId::new(0)
            && (body_char_fonts.contains_key(face_id) || body_shaped_clusters.contains_key(face_id))
    });

    *cache_slot = Some(FrameBodyFontCache {
        frame_id,
        face_epoch,
        font_catalog_generation: catalog_gen,
        desktop_font_render_options: render_opts,
        fontset_generation: fontset_gen,
        device_scale_bits: scale_bits,
        realized_cache_epoch: cache_epoch,
        window_bodies: window_bodies.to_vec(),
        body_face_primary_fonts: face_primary_fonts,
        body_fonts,
        body_char_fonts,
        body_shaped_clusters,
        fallbacks,
    });
}

/// Realize resolved font identities for every face of a finished frame.
///
/// Runs at the engine's frame-output boundary (after all install paths have
/// filled `state.faces`), so it covers every face regardless of which layout
/// path produced it. For each face it resolves the primary font through the
/// same `FontMetricsService` that produced the face's layout metrics, then
/// publishes `Face::default_resolved_font_id`, the frame's font table, and
/// the `font_file_path` bridge the renderer already primes.
///
/// No-op for cell geometry: a terminal frame realizes no GUI fonts.
pub(crate) fn realize_frame_fonts(
    state: &mut neomacs_display_protocol::glyph_matrix::FrameDisplayState,
    mut service: FrameFonts<'_>,
) {
    let Some(svc) = service.as_mut() else {
        return;
    };
    state.font_catalog_generation = svc.font_catalog_generation();
    state.desktop_font_render_options = svc.desktop_font_render_options;
    // Deterministic interner allocation order across identical frames.
    let mut face_ids: Vec<FaceId> = state.faces.keys().copied().collect();
    face_ids.sort_unstable();
    for face_id in face_ids {
        let Some(face) = state.faces.get_mut(&face_id) else {
            continue;
        };
        if !svc.realize_face_primary_font_into_frame(face_id, face, &mut state.fonts) {
            // Phase 0 divergence instrumentation: this face will reach
            // the render thread without a resolved identity and trigger
            // its independent semantic fallback.
            tracing::warn!(
                target: "font_boundary",
                face_id = face_id.get(),
                family = %face.font_family,
                weight = face.font_weight,
                "GUI face has no resolvable primary font; renderer will re-select"
            );
        }
    }

    realize_frame_char_fonts(state, svc);
}

/// Single seam deriving the concrete family recorded in `FontInstanceProperties`
/// for every opened font (platform selection, bitmap face, and non-ASCII
/// fontdb fallback). Always prefers the actually opened font's metadata family,
/// then the fontdb face's declared family, falling back to `fallback_family`
/// only when neither carries a name — so an unresolved requested family like
/// `"Monospace Serif"` can never poison `FontInstanceInterner`.
fn opened_font_family(
    platform: Option<&crate::font_backend::PlatformFontMatch>,
    fontdb_face: Option<&fontdb::FaceInfo>,
    fallback_family: &str,
) -> String {
    platform
        .map(|matched| matched.metadata.family.as_str())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            fontdb_face
                .and_then(|face| face.families.first())
                .map(|(name, _)| name.clone())
                .filter(|name| !name.is_empty())
        })
        .unwrap_or_else(|| fallback_family.to_owned())
}

/// Pin the same primary font identity for prepared rows and presented rows.
/// The caller retains the returned resource when publishing a frame.
pub(crate) fn realize_face_font(
    face: &mut neomacs_display_protocol::face::Face,
    service: &mut FontMetricsService,
) -> Option<ResolvedFont> {
    let font = {
        let selection = protocol_face_font_selection(service, face.id, face);
        service.resolved_font_for_face_selection(selection)?
    };
    face.default_resolved_font_id = Some(font.id);
    if face.font_file_path.is_none() {
        face.font_file_path = font.identity.file_path.as_deref().map(std::sync::Arc::from);
    }
    Some(font)
}

/// Shared sizing rule for protocol faces: face 0 (`BasicFaceId::DEFAULT`)
/// carries the already-opened `FRAME_FONT` pixel size, while every non-default
/// face opens fresh through `font_open_for_lface` (applying
/// `face-font-rescale-alist`).
fn protocol_face_px(face_id: neomacs_display_protocol::types::FaceId, font_size: f32) -> FacePx {
    if face_id == neomacs_display_protocol::types::FaceId::new(0) {
        FacePx::OpenedFrameFont(OpenedPx::from_opened_object(font_size))
    } else {
        FacePx::Requested(RequestedPx::new(font_size))
    }
}

fn protocol_face_font_selection<'a>(
    service: &FontMetricsService,
    face_id: neomacs_display_protocol::types::FaceId,
    face: &'a neomacs_display_protocol::face::Face,
) -> RealizedFaceFontSelection<'a> {
    let primary_family = if face.font_family.is_empty() {
        "monospace"
    } else {
        face.font_family.as_ref()
    };
    let slant = face
        .font_slant
        .and_then(FontSlant::from_gnu_numeric)
        .unwrap_or(if face.is_italic() {
            FontSlant::Italic
        } else {
            FontSlant::Normal
        });
    let width = face
        .font_width
        .and_then(FontWidth::from_gnu_numeric)
        .unwrap_or(FontWidth::Normal);
    let (frame, face_epoch) = service.realized_fontset_context();
    let font_size = face.font_size.max(1.0);
    let selection = RealizedFaceFontSelection::new(
        primary_family,
        face.font_weight,
        slant.is_italic(),
        font_size,
    )
    .with_foundry(face.font_foundry.as_deref())
    .with_fontset_name(face.font_fontset.as_deref())
    .with_preferred_charset(
        face.preferred_charset
            .as_deref()
            .map(neovm_core::emacs_core::intern::intern),
    )
    .with_slant(slant)
    .with_width(width)
    .with_fontset(frame, face_id.get(), face_epoch);
    match protocol_face_px(face_id, font_size) {
        FacePx::OpenedFrameFont(opened) => selection.with_opened_frame_font_px(opened),
        FacePx::OpenedFontObject(opened) => selection.with_opened_font_object_px(opened),
        FacePx::Requested(_) => selection,
    }
}

#[cfg(test)]
pub(crate) static REALIZE_FRAME_CHAR_FONT_ROWS_SCANNED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Stamp per-character fallback fonts for the non-ASCII characters actually
/// on this frame's grid (`FrameDisplayState::char_fonts`).
///
/// For each (face, representative char) pair present in the window matrices
/// and chrome rows, resolves the covering font through the same per-char path
/// the measurement code uses and publishes the exact identity, so the render
/// thread's CJK/emoji/symbol fallback becomes a table lookup instead of its
/// own fontconfig match.
#[derive(Clone, Copy)]
enum CharFontRowFilter<'a> {
    All,
    CachedBodyOnly {
        window_bodies: &'a [(neomacs_display_protocol::types::DisplayWindowId, u64)],
    },
    NonCachedBody {
        window_bodies: &'a [(neomacs_display_protocol::types::DisplayWindowId, u64)],
    },
}

fn realize_frame_char_fonts(
    state: &mut neomacs_display_protocol::glyph_matrix::FrameDisplayState,
    svc: &mut FontMetricsService,
) {
    realize_frame_char_fonts_filtered(state, svc, CharFontRowFilter::All, None);
}

fn realize_frame_char_fonts_filtered(
    state: &mut neomacs_display_protocol::glyph_matrix::FrameDisplayState,
    svc: &mut FontMetricsService,
    filter: CharFontRowFilter<'_>,
    out_fallbacks: Option<&mut Vec<crate::font::fallback_order::FallbackAnswerStamp>>,
) {
    let mut fonts = std::mem::take(&mut state.fonts);
    let mut char_fonts = std::mem::take(&mut state.char_fonts);
    let mut shaped_clusters = std::mem::take(&mut state.shaped_clusters);
    realize_char_fonts_into(
        state,
        svc,
        filter,
        &mut fonts,
        &mut char_fonts,
        &mut shaped_clusters,
        out_fallbacks,
    );
    state.fonts = fonts;
    state.char_fonts = char_fonts;
    state.shaped_clusters = shaped_clusters;
}

fn realize_char_fonts_into(
    state: &neomacs_display_protocol::glyph_matrix::FrameDisplayState,
    svc: &mut FontMetricsService,
    filter: CharFontRowFilter<'_>,
    target_fonts: &mut neomacs_display_protocol::font::ResolvedFontTable,
    target_char_fonts: &mut neomacs_display_protocol::font::CharFontTable,
    target_shaped_clusters: &mut neomacs_display_protocol::font::ShapedClusterTable,
    mut out_fallbacks: Option<&mut Vec<crate::font::fallback_order::FallbackAnswerStamp>>,
) {
    use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
    use neomacs_display_protocol::glyph_matrix::{GlyphRow, GlyphType};

    // Pass 1: collect the (face, repr char) pairs and composed clusters on
    // screen. ASCII glyphs (the overwhelming majority) are tracked in a small
    // per-face 128-bit bitmask with an inline last-face fast path — zero
    // hashing per glyph. Non-ASCII scalars and composed clusters fall back to
    // lazily populated sets.
    let mut ascii_by_face: Vec<(FaceId, [u64; 2])> = Vec::with_capacity(state.faces.len().min(32));
    // Group contiguous non-ASCII runs by FaceId while preserving encounter
    // order across interleaved faces so shared fallback-order promotions stay
    // order-identical.
    let mut non_ascii_runs: Vec<(FaceId, Vec<char>)> = Vec::new();
    let mut wanted_clusters: Vec<(FaceId, Box<str>)> = Vec::new();
    {
        let mut seen_non_ascii: rustc_hash::FxHashSet<(FaceId, char)> =
            rustc_hash::FxHashSet::default();
        let mut seen_clusters: rustc_hash::FxHashSet<(FaceId, &str)> =
            rustc_hash::FxHashSet::default();
        let mut last_ascii_face: Option<(FaceId, usize)> = None;
        #[allow(clippy::too_many_arguments)]
        fn collect_row<'a>(
            row: &'a GlyphRow,
            ascii_by_face: &mut Vec<(FaceId, [u64; 2])>,
            last_ascii_face: &mut Option<(FaceId, usize)>,
            seen_non_ascii: &mut rustc_hash::FxHashSet<(FaceId, char)>,
            non_ascii_runs: &mut Vec<(FaceId, Vec<char>)>,
            seen_clusters: &mut rustc_hash::FxHashSet<(FaceId, &'a str)>,
            wanted_clusters: &mut Vec<(FaceId, Box<str>)>,
        ) {
            if !row.enabled {
                return;
            }
            #[cfg(test)]
            REALIZE_FRAME_CHAR_FONT_ROWS_SCANNED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            for area in &row.glyphs {
                for glyph in area {
                    if glyph.padding {
                        continue;
                    }
                    let repr = match &glyph.glyph_type {
                        GlyphType::Char { ch } => {
                            if (*ch as u32) < 128 {
                                let cp = *ch as usize;
                                let idx = match *last_ascii_face {
                                    Some((fid, i)) if fid == glyph.face_id => i,
                                    _ => {
                                        let i = ascii_by_face
                                            .iter()
                                            .position(|(fid, _)| *fid == glyph.face_id)
                                            .unwrap_or_else(|| {
                                                let i = ascii_by_face.len();
                                                ascii_by_face.push((glyph.face_id, [0u64; 2]));
                                                i
                                            });
                                        *last_ascii_face = Some((glyph.face_id, i));
                                        i
                                    }
                                };
                                ascii_by_face[idx].1[cp >> 6] |= 1u64 << (cp & 63);
                                continue;
                            }
                            if crate::composition::is_composition_joiner(*ch) {
                                continue;
                            }
                            *ch
                        }
                        GlyphType::Composite { text }
                        | GlyphType::AutomaticComposite { text, .. } => {
                            if seen_clusters.insert((glyph.face_id, text.as_ref())) {
                                wanted_clusters.push((glyph.face_id, text.clone()));
                            }
                            match crate::composition::representative_char_for_cluster(text) {
                                Some(ch) => ch,
                                None => continue,
                            }
                        }
                        _ => continue,
                    };
                    if (repr as u32) < 128 {
                        let cp = repr as usize;
                        let idx = match *last_ascii_face {
                            Some((fid, i)) if fid == glyph.face_id => i,
                            _ => {
                                let i = ascii_by_face
                                    .iter()
                                    .position(|(fid, _)| *fid == glyph.face_id)
                                    .unwrap_or_else(|| {
                                        let i = ascii_by_face.len();
                                        ascii_by_face.push((glyph.face_id, [0u64; 2]));
                                        i
                                    });
                                *last_ascii_face = Some((glyph.face_id, i));
                                i
                            }
                        };
                        ascii_by_face[idx].1[cp >> 6] |= 1u64 << (cp & 63);
                    } else if seen_non_ascii.insert((glyph.face_id, repr)) {
                        match non_ascii_runs.last_mut() {
                            Some((fid, chars)) if *fid == glyph.face_id => chars.push(repr),
                            _ => non_ascii_runs.push((glyph.face_id, vec![repr])),
                        }
                    }
                }
            }
        }
        for entry in &state.window_matrices {
            let is_cached_window = match filter {
                CharFontRowFilter::All => false,
                CharFontRowFilter::CachedBodyOnly { window_bodies }
                | CharFontRowFilter::NonCachedBody { window_bodies } => {
                    window_bodies.iter().any(|(wid, _)| *wid == entry.window_id)
                }
            };
            for row in &entry.matrix.rows {
                let include = match filter {
                    CharFontRowFilter::All => true,
                    CharFontRowFilter::CachedBodyOnly { .. } => {
                        is_cached_window && row.role == GlyphRowRole::Text
                    }
                    CharFontRowFilter::NonCachedBody { .. } => {
                        !is_cached_window || row.role != GlyphRowRole::Text
                    }
                };
                if !include {
                    continue;
                }
                collect_row(
                    row,
                    &mut ascii_by_face,
                    &mut last_ascii_face,
                    &mut seen_non_ascii,
                    &mut non_ascii_runs,
                    &mut seen_clusters,
                    &mut wanted_clusters,
                );
            }
        }
        if !matches!(filter, CharFontRowFilter::CachedBodyOnly { .. }) {
            for band in state.frame_chrome.bands() {
                if let neomacs_display_protocol::frame_chrome::FrameChromeContent::DisplayRow(
                    content,
                ) = band.content()
                {
                    collect_row(
                        content.row(),
                        &mut ascii_by_face,
                        &mut last_ascii_face,
                        &mut seen_non_ascii,
                        &mut non_ascii_runs,
                        &mut seen_clusters,
                        &mut wanted_clusters,
                    );
                }
            }
        }
    }

    // Pass 2a: resolve and publish ASCII chars grouped by FaceId (one cache
    // lookup per face in steady state, zero foundry locks or swash re-encodes).
    for (face_id, ascii_mask) in ascii_by_face {
        let Some(face) = state.faces.get(&face_id) else {
            continue;
        };
        let selection = protocol_face_font_selection(svc, face_id, face);
        let by_char = target_char_fonts.entry(face_id).or_default();
        svc.realize_face_ascii_char_glyphs(selection, ascii_mask, by_char, target_fonts);
    }

    // Pass 2b: resolve and publish non-ASCII runs in encounter order so face
    // lookup, key interning, and `target_char_fonts` entry resolution happen
    // once per contiguous face run without reordering fallback promotions.
    for (face_id, chars) in non_ascii_runs {
        let Some(face) = state.faces.get(&face_id) else {
            continue;
        };
        let selection = protocol_face_font_selection(svc, face_id, face);
        let face_key_id = svc.intern_realized_face_key(selection);
        let by_char = target_char_fonts.entry(face_id).or_default();
        by_char.reserve(chars.len());
        for repr in chars {
            svc.realize_face_non_ascii_char_glyph_with_key(
                repr,
                selection,
                face_key_id,
                by_char,
                target_fonts,
                out_fallbacks.as_deref_mut(),
            );
        }
    }

    // Pass 3: shape composed clusters and publish their exact glyphs so the
    // renderer replays them instead of re-shaping the cluster text.
    for (face_id, text) in wanted_clusters {
        if target_shaped_clusters
            .get(&face_id)
            .is_some_and(|by_text| by_text.contains_key(&text))
        {
            continue;
        }
        let Some(face) = state.faces.get(&face_id) else {
            continue;
        };
        let selection = protocol_face_font_selection(svc, face_id, face);
        match svc.resolved_glyphs_for_realized_face_cluster_with_fallbacks(
            &text,
            selection,
            out_fallbacks.as_deref_mut(),
        ) {
            Some((glyphs, fonts)) => {
                for font in fonts {
                    target_fonts.entry(font.id).or_insert(font);
                }
                target_shaped_clusters
                    .entry(face_id)
                    .or_default()
                    .insert(text, glyphs);
            }
            None => {
                tracing::trace!(
                    target: "font_boundary",
                    face_id = face_id.get(),
                    cluster = %text,
                    "cluster did not shape; renderer will re-shape"
                );
            }
        }
    }
}

fn font_slant_kind_from_fontdb(style: Style) -> FontSlantKind {
    match style {
        Style::Normal => FontSlantKind::Normal,
        Style::Italic => FontSlantKind::Italic,
        Style::Oblique => FontSlantKind::Oblique,
    }
}

fn font_slant_from_fontdb(style: Style) -> FontSlant {
    match style {
        Style::Normal => FontSlant::Normal,
        Style::Italic => FontSlant::Italic,
        Style::Oblique => FontSlant::Oblique,
    }
}

fn font_slant_kind_from_platform(slant: FontSlant) -> FontSlantKind {
    match slant {
        FontSlant::Normal => FontSlantKind::Normal,
        FontSlant::Italic | FontSlant::ReverseItalic => FontSlantKind::Italic,
        FontSlant::Oblique | FontSlant::ReverseOblique => FontSlantKind::Oblique,
    }
}

fn font_slant_to_cosmic_style(slant: FontSlant) -> Option<Style> {
    match slant {
        FontSlant::Normal => None,
        FontSlant::Italic | FontSlant::ReverseItalic => Some(Style::Italic),
        FontSlant::Oblique | FontSlant::ReverseOblique => Some(Style::Oblique),
    }
}

fn font_width_to_cosmic_stretch(width: FontWidth) -> cosmic_text::Stretch {
    match width {
        FontWidth::UltraCondensed => cosmic_text::Stretch::UltraCondensed,
        FontWidth::ExtraCondensed => cosmic_text::Stretch::ExtraCondensed,
        FontWidth::Condensed => cosmic_text::Stretch::Condensed,
        FontWidth::SemiCondensed => cosmic_text::Stretch::SemiCondensed,
        FontWidth::Normal => cosmic_text::Stretch::Normal,
        FontWidth::SemiExpanded => cosmic_text::Stretch::SemiExpanded,
        FontWidth::Expanded => cosmic_text::Stretch::Expanded,
        FontWidth::ExtraExpanded => cosmic_text::Stretch::ExtraExpanded,
        FontWidth::UltraExpanded => cosmic_text::Stretch::UltraExpanded,
    }
}

#[cfg(test)]
#[path = "metrics/tests/metrics_test.rs"]
mod tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "metrics/tests/device_glyph_advance_test.rs"]
mod device_glyph_advance_tests;

#[cfg(all(test, target_os = "macos"))]
#[path = "metrics/tests/coretext_glyph_metrics_test.rs"]
mod coretext_glyph_metrics_tests;

#[cfg(all(test, windows))]
#[path = "metrics/tests/directwrite_glyph_metrics_test.rs"]
mod directwrite_glyph_metrics_tests;

#[cfg(all(test, windows))]
#[path = "metrics/tests/windows_primary_pin_test.rs"]
mod windows_primary_pin_tests;

#[cfg(test)]
#[path = "metrics/tests/opened_font_display_test.rs"]
mod opened_font_display_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "metrics/tests/desktop_render_policy_test.rs"]
mod desktop_render_policy_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "metrics/tests/text_extents_test.rs"]
mod text_extents_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "metrics/tests/opened_fallback_line_test.rs"]
mod opened_fallback_line_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "metrics/tests/opened_policy_fallback_test.rs"]
mod opened_policy_fallback_tests;
