//! GNU Emacs-compatible glyph matrix types for the shared display path.
//!
//! These types match the architecture of GNU Emacs's `dispextern.h`:
//! `struct glyph`, `struct glyph_row`, `struct glyph_matrix`.
//!
//! The glyph matrix is character-grid native for terminal output, but also
//! carries each glyph's realized pixel width.  GNU's `struct glyph` stores
//! `pixel_width`; GUI backends must use that rather than reconstructing every
//! glyph as one frame column.

fn default_frame_alpha() -> [f32; 2] {
    [-1.0; 2]
}

use super::effect_config::EffectsConfig;
use super::face::{BoxVerticalEdges, FaceAttributes, UnderlineStyle};
use super::frame_chrome::{FrameChrome, FrameChromeContent, PresentationId};
use super::frame_glyphs::{
    ContentTransitionHint, CursorStyle, DecorationKind, DisplaySlotId, FrameGlyph,
    FrameGlyphBuffer, FringeBitmapData, FringeBitmapKind, FringeSide, GlyphRole, GlyphRowRole,
    MaterializedFaceData, PhysCursor, PresentedWindowGeometry, WindowCursor, WindowInfo,
};
use super::image::{ImageOpaqueBackground, ImageSourceRect, RetainedImageSet, RowImage};
use super::presented_pointer::PresentedPrimitiveKind;
use super::types::{
    Color, DisplayWindowId, FaceId, ImageId, Px, Rect, ResolvedBidiDirection, SurfaceId, VideoId,
    WebViewId, XwidgetId,
};
use super::xwidget_extent::{
    XwidgetContentExtent, XwidgetLayoutAdvance, XwidgetPresentationGeometry,
};
use super::{FrameSpace, GeometryPoint, GeometryRect, LogicalPixels};
use crate::face::FrameFaceMap;
use num_enum::{IntoPrimitive, TryFromPrimitive};
use rustc_hash::FxHashMap as HashMap;

mod text_geometry;
pub use text_geometry::{TextGeometryUnits, TextRowGeometry, TextSlotColumn, VisualTextGlyphIndex};

mod row_visual;
pub use row_visual::*;

mod clone_row;

pub mod cursor_geometry;

/// One terminal cell produced by GNU's `compose-gstring-for-terminal`.
///
/// The layout boundary resolves automatic-composition semantics while it has
/// access to Lisp's live rule table and GNU character widths.  The TTY backend
/// therefore receives a closed presentation plan instead of reinterpreting a
/// Unicode string with a second, inevitably divergent heuristic.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct TerminalCompositionCell {
    pub base: char,
    pub extenders: Box<str>,
    pub width_cols: u8,
    /// Number of source characters represented by this cell.  Keeping the
    /// range length beside the cell preserves cursor/source ownership without
    /// reverse-engineering it from `extenders`.
    pub source_char_len: u16,
}

/// Complete terminal lowering of one automatic composition.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct TerminalComposition {
    pub cells: Box<[TerminalCompositionCell]>,
    pub width_cols: u16,
}

impl TerminalComposition {
    /// Return the terminal cell at one visual offset without changing the
    /// cached logical-order lowering.
    #[must_use]
    pub fn visual_cell(
        &self,
        direction: ResolvedBidiDirection,
        visual_offset: usize,
    ) -> Option<&TerminalCompositionCell> {
        let logical_index =
            direction.logical_index_at_visual_offset(visual_offset, self.cells.len())?;
        self.cells.get(logical_index)
    }
}

/// What kind of content this glyph represents.
/// Matches GNU's `enum glyph_type` in `dispextern.h`.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum GlyphType {
    /// Regular character (including multibyte).
    Char { ch: char },
    /// Composed grapheme cluster (ligatures, emoji ZWJ, combining marks).
    Composite { text: Box<str> },
    /// A composition selected by the live Lisp
    /// `composition-function-table`.  Its terminal width comes from GNU's
    /// `compose-gstring-for-terminal`, not from Unicode grapheme width or the
    /// graphical shaper.
    AutomaticComposite {
        text: Box<str>,
        /// Like GNU's composition-cache identity, keep the plan out of each
        /// ordinary glyph. Shared ownership also makes row reuse cheap without
        /// making the protocol depend on the lifetime of the VM's cache.
        terminal: std::sync::Arc<TerminalComposition>,
    },
    /// Whitespace/filler — occupies `width_cols` character cells.
    Stretch { width_cols: u16 },
    /// Inline image.  Layout geometry and drawable identity travel together so
    /// an image cannot be positioned through a second, independently mutable
    /// side channel.
    Image {
        image_id: i32,
        width_cols: u16,
        source_rect: ImageSourceRect,
        row_image: RowImageId,
        opaque_background: ImageOpaqueBackground,
        presentation: crate::image::ImageGlyphPresentation,
    },
    /// Inline video, represented by the same row primitive that reserves its
    /// layout slot.
    Video {
        #[serde(default)]
        fit_window: bool,
        video_id: VideoId,
        width_cols: u16,
        opacity: f32,
    },
    /// Inline native/web widget.  `width_cols` and the glyph's `pixel_width`
    /// are the layout advance, which `produce_xwidget_glyph` may crop at the
    /// right edge (src/xdisp.c:32577-32579, emacs-31.0.90); `content` is the
    /// widget's own size, GNU `xw->width`/`xw->height`, which the crop never
    /// touches.
    Xwidget {
        xwidget_id: XwidgetId,
        webview_id: WebViewId,
        width_cols: u16,
        content: XwidgetContentExtent,
    },
    /// Inline shader surface (NeoMacs extension): a compositor-rendered GPU
    /// texture owned by the row primitive that reserves its layout slot.
    Surface { surface_id: i32, width_cols: u16 },
    /// Character whose visible representation is selected by
    /// `glyphless-char-display`.
    ///
    /// The presentation is part of the glyph rather than reconstructed from
    /// its width: GNU's `thin-space` is a one-pixel blank on a graphical frame
    /// but a one-cell blank on a terminal, while `empty-box` and `hex-code`
    /// have different backend projections again.
    Glyphless {
        ch: char,
        presentation: GlyphlessPresentation,
    },
}

/// A materialized, non-zero-width `glyphless-char-display` presentation.
///
/// `zero-width` is deliberately absent: it produces no glyph. Acronyms are
/// currently lowered to their explicit character run before the protocol
/// boundary. Keeping this enum closed makes it impossible for a backend to
/// mistake a thin-space glyph for the source character merely because both
/// carry the same codepoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[repr(u8)]
pub enum GlyphlessPresentation {
    ThinSpace,
    EmptyBox,
    HexCode,
}

/// GNU `enum glyph_type` discriminants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, IntoPrimitive, TryFromPrimitive)]
#[repr(u8)]
pub enum GlyphTypeKind {
    Char = 0,
    Composite = 1,
    Glyphless = 2,
    Image = 3,
    Stretch = 4,
    Xwidget = 5,
    /// Neomacs extension; GNU currently has no distinct video glyph kind.
    Video = 6,
    /// Neomacs extension; GNU has no shader-surface glyph kind.
    Surface = 7,
}

impl GlyphTypeKind {
    pub fn from_gnu_code(code: u8) -> Option<Self> {
        (code <= Self::Xwidget as u8)
            .then(|| Self::try_from(code).ok())
            .flatten()
    }

    pub fn gnu_code(self) -> u8 {
        self.into()
    }
}

impl GlyphType {
    pub fn gnu_kind(&self) -> GlyphTypeKind {
        match self {
            GlyphType::Char { .. } => GlyphTypeKind::Char,
            GlyphType::Composite { .. } | GlyphType::AutomaticComposite { .. } => {
                GlyphTypeKind::Composite
            }
            GlyphType::Glyphless { .. } => GlyphTypeKind::Glyphless,
            GlyphType::Image { .. } => GlyphTypeKind::Image,
            GlyphType::Video { .. } => GlyphTypeKind::Video,
            GlyphType::Xwidget { .. } => GlyphTypeKind::Xwidget,
            GlyphType::Surface { .. } => GlyphTypeKind::Surface,
            GlyphType::Stretch { .. } => GlyphTypeKind::Stretch,
        }
    }
}

/// Three areas within a glyph row, matching GNU's `enum glyph_row_area`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, IntoPrimitive, TryFromPrimitive)]
#[repr(u8)]
pub enum GlyphArea {
    LeftMargin = 0,
    Text = 1,
    RightMargin = 2,
}

impl GlyphArea {
    pub const COUNT: usize = 3;
    pub const ALL: [Self; Self::COUNT] = [Self::LeftMargin, Self::Text, Self::RightMargin];

    pub fn index(self) -> usize {
        usize::from(u8::from(self))
    }

    pub fn from_gnu_code(code: u8) -> Option<Self> {
        Self::try_from(code).ok()
    }

    pub fn gnu_code(self) -> u8 {
        self.into()
    }
}

/// Authoritative geometry for one of GNU's three glyph-row areas.
///
/// `bounds` determines the area's pen origin and horizontal extent. `clip`
/// preserves the presentation's vertical body band (including vscroll
/// clipping) independently of that origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphAreaGeometry {
    bounds: Rect,
    clip: Rect,
}

impl GlyphAreaGeometry {
    pub const fn new(bounds: Rect, clip: Rect) -> Self {
        Self { bounds, clip }
    }

    pub const fn bounds(self) -> Rect {
        self.bounds
    }

    pub const fn clip(self) -> Rect {
        self.clip
    }
}

/// How a glyph area obtains its horizontal pen position.
///
/// Real window margins are structural areas with independent GNU
/// `window_box_left_offset` origins. `FollowingPreviousArea` is retained only
/// for genuinely unpartitioned frame chrome. Every window row gives the right
/// area a structural origin: a configured margin when present, otherwise the
/// final matrix cell GNU reserves for a TTY vertical-border glyph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GlyphAreaPlacement {
    FollowingPreviousArea,
    Structural(GlyphAreaGeometry),
}

/// One immutable mapping from semantic [`GlyphArea`] to presentation geometry.
///
/// Both GUI materialization and the TTY RIF consume this mapping. Keeping the
/// exhaustive area match here prevents either backend from silently flattening
/// a newly routed margin area back into ordinary text flow.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphRowAreaLayout {
    left_margin: GlyphAreaPlacement,
    text: GlyphAreaPlacement,
    right_margin: GlyphAreaPlacement,
}

impl GlyphRowAreaLayout {
    pub const fn unpartitioned(bounds: Rect, clip: Rect) -> Self {
        Self {
            left_margin: GlyphAreaPlacement::FollowingPreviousArea,
            text: GlyphAreaPlacement::Structural(GlyphAreaGeometry::new(bounds, clip)),
            right_margin: GlyphAreaPlacement::FollowingPreviousArea,
        }
    }

    fn final_cell(bounds: Rect, char_width: f32) -> Rect {
        Rect::new(
            (bounds.right() - char_width).max(bounds.x),
            bounds.y,
            char_width.min(bounds.width),
            bounds.height,
        )
    }

    /// Window-wide chrome has no text-area margins, but GNU still reserves the
    /// last matrix cell as LAST_AREA for a vertical separator.  Publishing that
    /// cell structurally keeps all consumers from advancing the border past the
    /// window edge when the right-margin glyph is present.
    fn window_wide(bounds: Rect, clip: Rect, char_width: f32) -> Self {
        let right_border = Self::final_cell(bounds, char_width);
        Self {
            left_margin: GlyphAreaPlacement::FollowingPreviousArea,
            text: GlyphAreaPlacement::Structural(GlyphAreaGeometry::new(bounds, clip)),
            right_margin: GlyphAreaPlacement::Structural(GlyphAreaGeometry::new(
                right_border,
                clip,
            )),
        }
    }

    fn window_text(
        text_bounds: Rect,
        text_clip: Rect,
        left_margin: Option<Rect>,
        right_margin: Option<Rect>,
        char_width: f32,
    ) -> Self {
        let synthetic_right_border = Self::final_cell(text_bounds, char_width);
        Self {
            left_margin: left_margin
                .map(|bounds| {
                    GlyphAreaPlacement::Structural(GlyphAreaGeometry::new(bounds, bounds))
                })
                .unwrap_or(GlyphAreaPlacement::FollowingPreviousArea),
            text: GlyphAreaPlacement::Structural(GlyphAreaGeometry::new(text_bounds, text_clip)),
            right_margin: GlyphAreaPlacement::Structural(GlyphAreaGeometry::new(
                right_margin.unwrap_or(synthetic_right_border),
                right_margin.unwrap_or(text_clip),
            )),
        }
    }

    pub const fn placement(self, area: GlyphArea) -> GlyphAreaPlacement {
        match area {
            GlyphArea::LeftMargin => self.left_margin,
            GlyphArea::Text => self.text,
            GlyphArea::RightMargin => self.right_margin,
        }
    }

    /// Smallest rectangle covering every independently placed area.
    ///
    /// Incremental consumers use this to carry the complete row presentation,
    /// not just TEXT_AREA. Gaps such as a fringe are intentionally included:
    /// subsequent structural painters can overwrite them, while omitting a
    /// margin here would erase reused marginal content before diffing.
    pub fn structural_coverage(self) -> Option<Rect> {
        let mut coverage: Option<Rect> = None;
        for area in GlyphArea::ALL {
            let GlyphAreaPlacement::Structural(geometry) = self.placement(area) else {
                continue;
            };
            let bounds = geometry.bounds();
            coverage = Some(match coverage {
                None => bounds,
                Some(current) => {
                    let left = current.x.min(bounds.x);
                    let top = current.y.min(bounds.y);
                    let right = current.right().max(bounds.right());
                    let bottom = current.bottom().max(bounds.bottom());
                    Rect::new(left, top, right - left, bottom - top)
                }
            });
        }
        coverage
    }
}

/// Sentinel `charpos` for synthetic glyphs that map to no buffer position.
///
/// Glyphs appended by `extend_face_to_end_of_line` (the leading face-anchor
/// space on an empty row and the trailing background stretch) fill the
/// highlighted `:extend` background past end-of-line but cover no buffer
/// character. They carry this sentinel so cursor placement can exclude them,
/// mirroring GNU's `NILP (glyph->object)` test in `set_cursor_from_row`
/// (src/xdisp.c). A literal `0` cannot be used: real buffer text begins at
/// 0-based `charpos` `0`, so `0` is a valid position for the first glyph.
pub const NO_BUFFER_POSITION_CHARPOS: usize = usize::MAX;

/// Stable identity of a Lisp string in the producing layout session.
///
/// GNU stores the Lisp object itself in `struct glyph::object`.  The display
/// protocol cannot transport VM objects, so layout assigns the corresponding
/// source identity to a row-local [`GlyphStringSource`].  Glyphs refer to that
/// entry through [`GlyphStringSourceId`], which keeps this comparatively large
/// identity out of every cell.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct GlyphStringId(u64);

impl GlyphStringId {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Exact buffer range replaced by a string-valued `display` property.
///
/// GNU recovers this association by scanning `display` properties from the
/// row bounds (`string_buffer_position_lim`).  Layout already owns the exact
/// covered range, so transporting it avoids a bounded heuristic rescan while
/// retaining GNU's separate string-index and buffer-coverage tracks.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GlyphStringBufferRange {
    start: usize,
    end: usize,
}

impl GlyphStringBufferRange {
    pub const fn new(start: usize, end: usize) -> Self {
        Self {
            start,
            end: if end < start { start } else { end },
        }
    }

    pub const fn start(self) -> usize {
        self.start
    }

    pub const fn end(self) -> usize {
        self.end
    }

    pub const fn contains(self, charpos: usize) -> bool {
        self.start <= charpos && charpos < self.end
    }

    fn shifted(self, from: usize, delta: i64) -> Self {
        Self::new(
            shifted_buffer_position(self.start, from, delta),
            shifted_buffer_position(self.end, from, delta),
        )
    }
}

/// One string occurrence referenced by glyphs in a row.
///
/// GNU leaves replacement coverage out of `struct glyph` and recovers it by
/// scanning display properties.  NeoMacs already knows the exact range while
/// constructing the row, so it records that range once here.  Keeping the
/// occurrence in a side table avoids duplicating two buffer positions in every
/// glyph while preserving exact cursor and incremental-redisplay semantics.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GlyphStringSource {
    string: GlyphStringId,
    covered_buffer: Option<GlyphStringBufferRange>,
}

impl GlyphStringSource {
    pub const fn new(string: GlyphStringId) -> Self {
        Self {
            string,
            covered_buffer: None,
        }
    }

    pub const fn replacement(
        string: GlyphStringId,
        covered_buffer: GlyphStringBufferRange,
    ) -> Self {
        Self {
            string,
            covered_buffer: Some(covered_buffer),
        }
    }

    pub const fn string(self) -> GlyphStringId {
        self.string
    }

    pub const fn covered_buffer_range(self) -> Option<GlyphStringBufferRange> {
        self.covered_buffer
    }

    pub const fn covers_buffer_charpos(self, charpos: usize) -> bool {
        match self.covered_buffer {
            Some(range) => range.contains(charpos),
            None => false,
        }
    }

    fn shift_buffer_positions(&mut self, from: usize, delta: i64) {
        if let Some(range) = self.covered_buffer {
            self.covered_buffer = Some(range.shifted(from, delta));
        }
    }
}

/// Compact row-local handle to a [`GlyphStringSource`].
///
/// The non-zero representation gives `Option<GlyphStringSourceId>` the same
/// four-byte layout, and makes an arbitrary integer unusable as a string
/// source without an explicit checked conversion.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct GlyphStringSourceId(std::num::NonZeroU32);

impl GlyphStringSourceId {
    pub fn from_index(index: usize) -> Option<Self> {
        let value = u32::try_from(index.checked_add(1)?).ok()?;
        std::num::NonZeroU32::new(value).map(Self)
    }

    pub fn index(self) -> usize {
        self.0.get() as usize - 1
    }
}

/// The coordinate space and source of one glyph's position.
///
/// This is GNU's `(glyph->charpos, glyph->object)` pair as one closed value.
/// A bare integer is deliberately unavailable: consumers must distinguish a
/// buffer position, an index in a particular string, and redisplay-owned
/// output before interpreting it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(from = "GlyphProvenanceWire", into = "GlyphProvenanceWire")]
pub enum GlyphProvenance {
    Buffer {
        charpos: usize,
    },
    Str {
        source: GlyphStringSourceId,
        index: usize,
    },
    LineEnd,
    Mark,
    /// A redisplay marker replacing source text, not an inserted prefix.
    LeftTruncation,
    EmptyLineNewline {
        charpos: usize,
    },
}

// Keep the established transport shape independently of the hot in-memory
// representation. Nesting RedisplayGlyphProvenance here is harmless; nesting
// it in every glyph costs a second, aligned discriminant per screen cell.
#[derive(serde::Serialize, serde::Deserialize)]
enum GlyphProvenanceWire {
    Buffer {
        charpos: usize,
    },
    Str {
        source: GlyphStringSourceId,
        index: usize,
    },
    Redisplay(RedisplayGlyphProvenance),
}

impl From<GlyphProvenanceWire> for GlyphProvenance {
    fn from(wire: GlyphProvenanceWire) -> Self {
        match wire {
            GlyphProvenanceWire::Buffer { charpos } => Self::buffer(charpos),
            GlyphProvenanceWire::Str { source, index } => Self::string(source, index),
            GlyphProvenanceWire::Redisplay(provenance) => Self::redisplay(provenance),
        }
    }
}

impl From<GlyphProvenance> for GlyphProvenanceWire {
    fn from(provenance: GlyphProvenance) -> Self {
        match provenance {
            GlyphProvenance::Buffer { charpos } => Self::Buffer { charpos },
            GlyphProvenance::Str { source, index } => Self::Str { source, index },
            GlyphProvenance::LineEnd => Self::Redisplay(RedisplayGlyphProvenance::LineEnd),
            GlyphProvenance::Mark => Self::Redisplay(RedisplayGlyphProvenance::Mark),
            GlyphProvenance::LeftTruncation => {
                Self::Redisplay(RedisplayGlyphProvenance::LeftTruncation)
            }
            GlyphProvenance::EmptyLineNewline { charpos } => {
                Self::Redisplay(RedisplayGlyphProvenance::EmptyLineNewline { charpos })
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum RedisplayGlyphProvenance {
    LineEnd,
    Mark,
    LeftTruncation,
    EmptyLineNewline { charpos: usize },
}

impl GlyphProvenance {
    pub const fn buffer(charpos: usize) -> Self {
        Self::Buffer { charpos }
    }

    pub const fn string(source: GlyphStringSourceId, index: usize) -> Self {
        Self::Str { source, index }
    }

    pub const fn line_end() -> Self {
        Self::LineEnd
    }

    pub const fn mark() -> Self {
        Self::Mark
    }

    pub const fn empty_line_newline(charpos: usize) -> Self {
        Self::EmptyLineNewline { charpos }
    }

    pub const fn redisplay(provenance: RedisplayGlyphProvenance) -> Self {
        match provenance {
            RedisplayGlyphProvenance::LineEnd => Self::LineEnd,
            RedisplayGlyphProvenance::Mark => Self::Mark,
            RedisplayGlyphProvenance::LeftTruncation => Self::LeftTruncation,
            RedisplayGlyphProvenance::EmptyLineNewline { charpos } => {
                Self::EmptyLineNewline { charpos }
            }
        }
    }

    pub const fn buffer_charpos(self) -> Option<usize> {
        match self {
            Self::Buffer { charpos } => Some(charpos),
            Self::Str { .. }
            | Self::LineEnd
            | Self::Mark
            | Self::LeftTruncation
            | Self::EmptyLineNewline { .. } => None,
        }
    }

    pub const fn string_index(self) -> Option<(GlyphStringSourceId, usize)> {
        match self {
            Self::Str { source, index } => Some((source, index)),
            Self::Buffer { .. }
            | Self::LineEnd
            | Self::Mark
            | Self::LeftTruncation
            | Self::EmptyLineNewline { .. } => None,
        }
    }

    pub fn shifted_buffer_positions(self, from: usize, delta: i64) -> Self {
        match self {
            Self::Buffer { charpos } => Self::buffer(shifted_buffer_position(charpos, from, delta)),
            Self::EmptyLineNewline { charpos } => {
                Self::empty_line_newline(shifted_buffer_position(charpos, from, delta))
            }
            Self::Str { .. } | Self::LineEnd | Self::Mark | Self::LeftTruncation => self,
        }
    }

    pub const fn advanced_by(self, char_offset: usize) -> Self {
        match self {
            Self::Buffer { charpos } => Self::buffer(charpos.saturating_add(char_offset)),
            Self::Str { source, index } => Self::Str {
                source,
                index: index.saturating_add(char_offset),
            },
            Self::LineEnd | Self::Mark | Self::LeftTruncation | Self::EmptyLineNewline { .. } => {
                self
            }
        }
    }

    /// Legacy numeric stamp for diagnostics and parity snapshots only.
    /// Behavioral consumers should match the enum instead.
    pub const fn legacy_charpos(self) -> usize {
        match self {
            Self::Buffer { charpos } => charpos,
            Self::Str { index, .. } => index,
            Self::EmptyLineNewline { charpos } => charpos,
            Self::LineEnd | Self::Mark | Self::LeftTruncation => NO_BUFFER_POSITION_CHARPOS,
        }
    }
}

fn shifted_buffer_position(value: usize, from: usize, delta: i64) -> usize {
    if value < from {
        return value;
    }
    (value as i64).saturating_add(delta).max(0) as usize
}

/// One character cell on screen.
/// Equivalent to GNU's `struct glyph` in `dispextern.h`.
///
/// Grid-native: no pixel coordinates. Screen position is determined by
/// the row index in `GlyphRow` and position within the area's glyph vector.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Glyph {
    /// What this glyph displays.
    pub glyph_type: GlyphType,
    /// Face ID for looking up colors, font, and decoration.
    pub face_id: FaceId,
    /// Typed source position.  The number cannot be interpreted without its
    /// buffer/string/redisplay discriminator.
    pub provenance: GlyphProvenance,
    /// Bidirectional resolved level (0 = LTR base, 1 = RTL, etc.).
    pub bidi_level: u8,
    /// True for double-width characters (CJK, etc.).
    pub wide: bool,
    /// Realized glyph advance in pixels.
    ///
    /// `0.0` means "not explicitly measured"; materialization falls back to
    /// character-grid width.  TTY backends ignore this field.
    pub pixel_width: f32,
    /// Stretch-glyph layout height in pixels.
    ///
    /// GNU's `struct glyph` stores stretch height/ascent in
    /// `glyph->u.stretch`.  These metrics contribute to the containing row's
    /// ascent and height; they are not the stretch face's paint rectangle.
    /// GNU paints every glyph string background with `row->y` and
    /// `row->height`. `0.0` means "use the containing row metrics".
    pub pixel_height: f32,
    /// Stretch-glyph layout ascent in pixels.
    ///
    /// Used with `pixel_height` while constructing the containing row.
    /// `0.0` falls back to row ascent.
    pub pixel_ascent: f32,
    /// Glyph vertical offset in pixels.
    ///
    /// Mirrors GNU `struct glyph::voffset`: negative values raise the
    /// glyph, positive values lower it.
    pub vertical_offset_px: f32,
    /// Padding glyph — second cell of a wide character.
    pub padding: bool,
    /// GNU `left_box_line_p` / `right_box_line_p` ownership for this glyph.
    /// Top and bottom box edges are inherent in the resolved boxed face.
    /// Layout publishes this source-derived fact while it still owns the
    /// iterator; transport and rendering must not infer it from visible rows.
    #[serde(default)]
    pub box_vertical_edges: BoxVerticalEdges,
    /// Layout-owned pointer appearance identity carried transactionally with
    /// the authoritative glyph through rollback, bidi reorder, and row reuse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer_appearance: Option<GlyphPointerAppearanceId>,
}

// Adding a cold payload or nesting an enum must not silently inflate every
// screen cell. This budget is checked in all builds, not just the test suite.
const _: () = assert!(std::mem::size_of::<Glyph>() <= 80);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct GlyphPointerAppearanceId(std::num::NonZeroU32);

impl GlyphPointerAppearanceId {
    pub fn from_index(index: usize) -> Option<Self> {
        let value = u32::try_from(index.checked_add(1)?).ok()?;
        std::num::NonZeroU32::new(value).map(Self)
    }

    pub fn index(self) -> usize {
        self.0.get() as usize - 1
    }
}

/// Compact row-local reference to one [`RowImage`].
///
/// Images are rare, while every text glyph pays for the largest [`GlyphType`]
/// payload. Keeping the margins and the Lisp image in [`GlyphRow`] preserves
/// GNU image geometry without enlarging every ordinary character glyph.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct RowImageId(std::num::NonZeroU16);

impl RowImageId {
    fn from_index(index: usize) -> Option<Self> {
        let value = u16::try_from(index.checked_add(1)?).ok()?;
        std::num::NonZeroU16::new(value).map(Self)
    }

    fn index(self) -> usize {
        usize::from(self.0.get()) - 1
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GlyphPointerAppearance {
    pub source: GlyphPointerSourceIdentity,
    pub face_id: FaceId,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GlyphPointerSourceIdentity {
    pub kind: GlyphPointerSourceKind,
    pub source_id: u64,
    pub range_start: u64,
    pub range_end: u64,
    pub property_owner: u64,
    pub occurrence: GlyphPointerOccurrenceIdentity,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum GlyphPointerSourceKind {
    Buffer,
    LispString,
    Synthetic,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum GlyphPointerOccurrenceIdentity {
    Source,
    OverlayString { overlay_id: u64, after: bool },
    BufferDisplayReplacement { buffer_id: u64, anchor: u64 },
}

impl Glyph {
    #[must_use]
    pub const fn resolved_bidi_direction(&self) -> ResolvedBidiDirection {
        ResolvedBidiDirection::from_level(self.bidi_level)
    }

    /// Create a simple character glyph with default attributes.
    pub fn char(ch: char, face_id: FaceId, charpos: usize) -> Self {
        Self::char_with_provenance(ch, face_id, GlyphProvenance::buffer(charpos))
    }

    /// Create a simple character glyph with typed source provenance.
    pub fn char_with_provenance(ch: char, face_id: FaceId, provenance: GlyphProvenance) -> Self {
        Self {
            glyph_type: GlyphType::Char { ch },
            face_id,
            provenance,
            bidi_level: 0,
            wide: false,
            pixel_width: 0.0,
            pixel_height: 0.0,
            pixel_ascent: 0.0,
            vertical_offset_px: 0.0,
            padding: false,
            box_vertical_edges: BoxVerticalEdges::Unboxed,
            pointer_appearance: None,
        }
    }

    /// Create a stretch (whitespace) glyph.
    pub fn stretch(width_cols: u16, face_id: FaceId) -> Self {
        Self::stretch_with_provenance(width_cols, face_id, GlyphProvenance::buffer(0))
    }

    /// Create a stretch glyph with typed source provenance.
    pub fn stretch_with_provenance(
        width_cols: u16,
        face_id: FaceId,
        provenance: GlyphProvenance,
    ) -> Self {
        Self {
            glyph_type: GlyphType::Stretch { width_cols },
            face_id,
            provenance,
            bidi_level: 0,
            wide: false,
            pixel_width: 0.0,
            pixel_height: 0.0,
            pixel_ascent: 0.0,
            vertical_offset_px: 0.0,
            padding: false,
            box_vertical_edges: BoxVerticalEdges::Unboxed,
            pointer_appearance: None,
        }
    }

    /// Create a padding glyph (second cell of a wide character).
    pub fn padding_for(face_id: FaceId, charpos: usize) -> Self {
        Self::padding_with_provenance(face_id, GlyphProvenance::buffer(charpos))
    }

    /// Create a padding glyph with typed source provenance.
    pub fn padding_with_provenance(face_id: FaceId, provenance: GlyphProvenance) -> Self {
        Self {
            glyph_type: GlyphType::Char { ch: ' ' },
            face_id,
            provenance,
            bidi_level: 0,
            wide: false,
            pixel_width: 0.0,
            pixel_height: 0.0,
            pixel_ascent: 0.0,
            vertical_offset_px: 0.0,
            padding: true,
            box_vertical_edges: BoxVerticalEdges::Unboxed,
            pointer_appearance: None,
        }
    }

    /// Return a copy with explicit GUI pixel advance.
    pub fn with_pixel_width(mut self, pixel_width: f32) -> Self {
        self.pixel_width = if pixel_width.is_finite() && pixel_width > 0.0 {
            pixel_width
        } else {
            0.0
        };
        self
    }

    /// Return a copy with explicit GNU vertical box-edge ownership.
    #[cfg(test)]
    pub(crate) fn with_box_vertical_edges(mut self, edges: BoxVerticalEdges) -> Self {
        self.box_vertical_edges = edges;
        self
    }

    /// Return a copy with explicit GUI stretch geometry.
    pub fn with_pixel_geometry(
        mut self,
        pixel_width: f32,
        pixel_height: f32,
        pixel_ascent: f32,
    ) -> Self {
        self.pixel_width = if pixel_width.is_finite() && pixel_width > 0.0 {
            pixel_width
        } else {
            0.0
        };
        self.pixel_height = if pixel_height.is_finite() && pixel_height > 0.0 {
            pixel_height
        } else {
            0.0
        };
        self.pixel_ascent = if self.pixel_height > 0.0 && pixel_ascent.is_finite() {
            pixel_ascent.max(0.0).min(self.pixel_height)
        } else {
            0.0
        };
        self
    }

    pub fn with_vertical_offset(mut self, vertical_offset_px: f32) -> Self {
        self.vertical_offset_px = if vertical_offset_px.is_finite() {
            vertical_offset_px
        } else {
            0.0
        };
        self
    }

    pub const fn with_provenance(mut self, provenance: GlyphProvenance) -> Self {
        self.provenance = provenance;
        self
    }

    /// Numeric projection retained for diagnostics and parity snapshots.
    ///
    /// Layout behavior must inspect [`Self::provenance`] instead so a string
    /// index can never be mistaken for a buffer position.
    pub const fn legacy_charpos(&self) -> usize {
        self.provenance.legacy_charpos()
    }

    /// Number of source-identity slots occupied by this displayed primitive.
    ///
    /// Pixel-sized stretch glyphs can be narrower than one nominal character
    /// cell, so their rounded `width_cols` is zero even though they still
    /// materialize as an addressable primitive.  Such a primitive owns one
    /// slot; otherwise the following glyph would receive the same
    /// [`DisplaySlotId`].  Keep every consumer of visual columns on this one
    /// rule so rendering, pointer paint, and cursor lookup cannot diverge.
    pub fn materialized_slot_span(&self) -> u16 {
        if self.padding {
            return 0;
        }
        match self.glyph_type {
            GlyphType::AutomaticComposite { ref terminal, .. } => terminal.width_cols.max(1),
            GlyphType::Stretch { width_cols } => width_cols.max(1),
            GlyphType::Image { width_cols, .. }
            | GlyphType::Video { width_cols, .. }
            | GlyphType::Xwidget { width_cols, .. }
            | GlyphType::Surface { width_cols, .. } => width_cols.max(1),
            _ if self.wide => 2,
            _ => 1,
        }
    }

    /// Pixel advance used when this glyph is materialized into a row.
    ///
    /// This is the measured counterpart of [`Self::materialized_slot_span`].
    /// Keeping both on `Glyph` lets cursor placement and presentation walk the
    /// same geometry instead of reconstructing advances from a column delta.
    pub fn materialized_pixel_advance(&self, char_width: f32) -> f32 {
        if self.pixel_width > 0.0 {
            self.pixel_width
        } else {
            match &self.glyph_type {
                GlyphType::Stretch { width_cols } => *width_cols as f32 * char_width,
                GlyphType::AutomaticComposite { terminal, .. } => {
                    terminal.width_cols as f32 * char_width
                }
                _ if self.wide => char_width * 2.0,
                _ => char_width,
            }
        }
    }
}

/// GNU `CHARACTER_WIDTH`, injected by the layer that owns the char-width table.
///
/// The display protocol deliberately does not link the VM's width table, so
/// both terminal consumers (the TTY rasterizer and [`TextRowGeometry`]) take
/// the same function pointer. Keeping one value for both guarantees the
/// right-aligned origin the cursor uses is the origin the rasterizer paints.
#[derive(Clone, Copy)]
pub struct TerminalCharWidths(fn(char) -> usize);

impl TerminalCharWidths {
    pub const fn new(char_width: fn(char) -> usize) -> Self {
        Self(char_width)
    }

    /// GNU `CHARACTER_WIDTH` of `ch`, in terminal cells.
    pub fn cells(self, ch: char) -> usize {
        (self.0)(ch)
    }
}

impl std::fmt::Debug for TerminalCharWidths {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TerminalCharWidths")
    }
}

/// Terminal cells written for one TEXT_AREA glyph, plus the run-member padding
/// glyphs the rasterizer consumes as part of it.
///
/// This is the shared per-glyph rule behind both the TTY rasterizer's
/// `text_area_terminal_cells` and the cursor geometry, so the right-aligned
/// origin and the painted cells cannot disagree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalGlyphCells {
    /// Cells the rasterizer writes for the glyph itself.
    pub cells: u16,
    /// Following glyphs consumed by this one (their cells are already counted).
    pub consumed_paddings: usize,
}

/// Whether `glyph` is a padding cell that belongs to the preceding composite
/// run rather than a standalone wide-character second cell.
pub fn is_run_member_padding_cell(glyph: &Glyph) -> bool {
    glyph.padding
        && match &glyph.glyph_type {
            GlyphType::Char { ch } => *ch != ' ',
            GlyphType::Composite { .. } | GlyphType::AutomaticComposite { .. } => true,
            _ => false,
        }
}

/// Cell accounting for the TEXT_AREA glyph at `index`.
///
/// Mirrors the TTY rasterizer's consumption rules without touching a grid:
/// run-member paddings after a Composite/AutomaticComposite are owned by it,
/// a standalone padding is one blank cell, a zero-width character advances
/// nothing, and a wide base without an explicit padding cell writes two.
pub fn terminal_glyph_cells(
    glyphs: &[Glyph],
    index: usize,
    widths: TerminalCharWidths,
) -> Option<TerminalGlyphCells> {
    let glyph = glyphs.get(index)?;
    let following = &glyphs[index + 1..];
    if glyph.padding {
        return Some(TerminalGlyphCells {
            cells: 1,
            consumed_paddings: 0,
        });
    }
    let cells = match &glyph.glyph_type {
        GlyphType::AutomaticComposite { text, terminal } => {
            let cells = terminal.cells.iter().fold(0u16, |cells, cell| {
                cells.saturating_add(u16::from(cell.width_cols.max(1)))
            });
            let source_paddings = text.chars().count().saturating_sub(1);
            let consumed = following
                .iter()
                .take(source_paddings)
                .take_while(|next| is_run_member_padding_cell(next))
                .count();
            return Some(TerminalGlyphCells {
                cells,
                consumed_paddings: consumed,
            });
        }
        GlyphType::Composite { .. } => {
            let run_paddings = following
                .iter()
                .take_while(|next| is_run_member_padding_cell(next))
                .count();
            // The run members are painted as part of this glyph's cells, so
            // the row walk must skip them; returning them here keeps the
            // rasterizer's consumption identical to the painted span.
            let cells = if run_paddings == 0 {
                1
            } else {
                u16::try_from(run_paddings)
                    .unwrap_or(u16::MAX)
                    .saturating_add(1)
            };
            return Some(TerminalGlyphCells {
                cells,
                consumed_paddings: run_paddings,
            });
        }
        GlyphType::Stretch { width_cols } => (*width_cols).max(1),
        GlyphType::Surface { width_cols, .. } => (*width_cols).max(1),
        GlyphType::Glyphless { .. } => 1,
        GlyphType::Char { ch } if widths.cells(*ch) == 0 => 0,
        _ => {
            let next_is_explicit_padding =
                glyph.wide && following.first().is_some_and(|next| next.padding);
            if glyph.wide && !next_is_explicit_padding {
                2
            } else {
                1
            }
        }
    };
    Some(TerminalGlyphCells {
        cells,
        consumed_paddings: 0,
    })
}

/// Terminal cells the TTY rasterizer writes for a TEXT_AREA glyph vector.
///
/// The single authority for the terminal row width: right-aligned terminal
/// rows and the TTY cursor geometry both call this, so a zero-width RLM/LRM or
/// a composite's padding cells shift both by the same amount.
pub fn terminal_text_area_cells(glyphs: &[Glyph], widths: TerminalCharWidths) -> u16 {
    let mut cells = 0u16;
    let mut index = 0usize;
    while let Some(glyph_cells) = terminal_glyph_cells(glyphs, index, widths) {
        cells = cells.saturating_add(glyph_cells.cells);
        index += 1 + glyph_cells.consumed_paddings;
    }
    cells
}

impl Glyph {
    /// Pointer-paint primitive produced when this glyph is materialized.
    ///
    /// Keep this exhaustive beside [`GlyphType`]: a pointer run may only name
    /// a primitive class the presentation protocol can actually address.
    /// Media/widget kinds without a pointer-paint protocol are deliberately
    /// absent instead of being mislabeled as text glyphs.
    pub const fn pointer_primitive_kind(&self) -> Option<PresentedPrimitiveKind> {
        match self.glyph_type {
            GlyphType::Char { .. }
            | GlyphType::Composite { .. }
            | GlyphType::AutomaticComposite { .. }
            | GlyphType::Stretch { .. }
            | GlyphType::Glyphless { .. } => Some(PresentedPrimitiveKind::Glyph),
            GlyphType::Image { .. } => Some(PresentedPrimitiveKind::Image),
            GlyphType::Video { .. } | GlyphType::Xwidget { .. } | GlyphType::Surface { .. } => None,
        }
    }
}

/// Whether a text row still shows the frame seed or the glyphs it produced.
///
/// A later `DisplayRowWriter` must not max the frame height back into a row
/// that already replaced that seed. Display equality ignores this bookkeeping:
/// the visible height and ascent are the row's metrics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TextRowExtent {
    #[default]
    FrameSeed,
    Produced,
}

/// Layout-only extent state. Two rows with the same glyphs and metrics compare
/// equal whether or not a later writer has observed the produced extent.
#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct TextRowExtentState(pub TextRowExtent);

impl PartialEq for TextRowExtentState {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl TextRowExtentState {
    pub fn is_frame_seed(self) -> bool {
        matches!(self.0, TextRowExtent::FrameSeed)
    }

    /// The only legal caller is `DisplayRowVerticalMetrics::replace_text_row_seed`.
    pub fn mark_produced(&mut self) {
        self.0 = TextRowExtent::Produced;
    }
}

/// The end of a line that horizontal scrolling moved out of the text area.
///
/// GNU's display iterator still walks such a line and stops left of the first
/// visible column; the row keeps no glyph that could tell where.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct HiddenLineEnd {
    /// Distance from the line's end to the first visible column.
    pub gap_px: f32,
    /// Advance of the line's last glyph.
    pub last_advance_px: f32,
}

/// One screen row. Equivalent to GNU's `struct glyph_row`.
///
/// Contains three glyph areas (left margin, text, right margin) matching
/// GNU's layout. Row hashing enables fast diff: if hashes match, the rows
/// are likely identical; if they differ, the row needs redrawing.
#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GlyphRow {
    /// Glyphs per area: [left_margin, text, right_margin].
    pub glyphs: [Vec<Glyph>; GlyphArea::COUNT],
    /// Pointer appearances referenced by compact glyph-local tokens.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pointer_appearances: Vec<GlyphPointerAppearance>,
    /// Images referenced by compact glyph-local tokens.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    images: Vec<RowImage>,
    /// String occurrences referenced by compact glyph-local source tokens.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    string_sources: Vec<GlyphStringSource>,
    /// Coalesced visual-order pointer runs derived once at row finalization.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pointer_runs: Vec<GlyphPointerRun>,
    /// Row hash for fast diff. 0 = not yet computed.
    pub hash: u64,
    /// Incremental-redisplay provenance owned by this exact visual row.
    ///
    /// Keeping damage beside the row hash makes it impossible to shift a
    /// parallel damage vector out of alignment with `GlyphMatrix::rows`.
    /// Row is valid and should be displayed.
    pub enabled: bool,
    /// Semantic role: text body, mode-line, header-line, tab-line, etc.
    pub role: GlyphRowRole,
    /// Cursor column in this row, if cursor is here.
    pub cursor_col: Option<u16>,
    /// Cursor type when cursor is in this row.
    pub cursor_type: Option<CursorStyle>,
    /// Row has been truncated on the left.
    pub truncated_left: bool,
    /// Row has a continuation mark on the right.
    pub continued: bool,
    /// Row's paragraph base direction is right-to-left. GNU `reversed_p`: such
    /// rows are displayed flush to the right margin, with the empty space to
    /// the left of the leftmost glyph filled by the background. Row
    /// materialization offsets the glyphs to the right edge accordingly.
    pub reversed_p: bool,
    /// Row displays actual buffer text (not blank filler).
    pub displays_text: bool,
    /// Row ends at end of buffer.
    pub ends_at_zv: bool,
    /// True means this row was ended by a newline from a string (display
    /// property or overlay string). Mirrors GNU `row->ends_in_newline_from_string_p`
    /// (`src/dispextern.h:1099`, `src/xdisp.c:26543`).
    #[serde(default)]
    pub ends_in_newline_from_string: bool,
    /// True means this row ended inside an invisible-text ellipsis. Mirrors GNU
    /// `row->ends_in_ellipsis_p` (`src/dispextern.h:1109`, `src/xdisp.c:26806`).
    #[serde(default)]
    pub ends_in_ellipsis: bool,
    /// Where the line ends when horizontal scrolling hides all of its text.
    #[serde(default)]
    pub hidden_line_end: Option<HiddenLineEnd>,
    /// This is a mode-line, header-line, or tab-line row.
    pub mode_line: bool,
    /// Row start relative to the containing row area's left edge.
    ///
    /// Mirrors GNU `struct glyph_row::x`.  Keeping this on the row makes the
    /// horizontal pen position authoritative for every consumer instead of
    /// letting non-text primitives carry an independent placement.
    #[serde(default)]
    pub pixel_x: f32,
    /// First materialized display-slot column owned by this row.
    ///
    /// Pixel placement cannot recover this value for proportionally-spaced
    /// text, so source identity travels beside `pixel_x` and is consumed by
    /// cursor, hit-test, GUI, and TTY adapters alike.
    #[serde(default)]
    pub start_col: u16,
    /// Row top relative to the containing window's origin.
    ///
    /// Mirrors GNU `struct glyph_row::y`. `height_px == 0.0` means
    /// the row still relies on legacy implicit grid placement.
    pub pixel_y: f32,
    /// Authoritative row height in pixels.
    ///
    /// Mirrors GNU `struct glyph_row::height`. `0.0` means unset.
    pub height_px: f32,
    /// Frame seed versus glyphs already produced. Not part of row equality.
    ///
    /// Public because `GlyphRow` is shared across crates. The only legal
    /// writer is `DisplayRowVerticalMetrics::replace_text_row_seed`.
    #[serde(default, skip)]
    pub text_row_extent: TextRowExtentState,
    /// Additional logical descent from line spacing. Ordinary point glyphs do
    /// not inherit it; GNU's synthetic newline cursor uses the full row.
    #[serde(default)]
    pub line_spacing_px: f32,
    /// Authoritative baseline ascent from row top in pixels.
    ///
    /// Mirrors GNU `struct glyph_row::ascent`. `0.0` means unset.
    pub ascent_px: f32,
    /// Buffer position at start of this row.
    pub start_charpos: usize,
    /// Buffer position at end of this row.
    pub end_charpos: usize,
    /// Fringe bitmap to draw in this row's LEFT fringe, if any. GNU records the
    /// per-row fringe bitmap on `struct glyph_row::left_fringe_bitmap`.
    pub left_fringe_bitmap: Option<FringeBitmapInfo>,
    /// Fringe bitmap to draw in this row's RIGHT fringe, if any. Reserved for
    /// the right-fringe path (not yet emitted downstream).
    pub right_fringe_bitmap: Option<FringeBitmapInfo>,
    /// Overlay-arrow bitmap for this row, drawn in the LEFT fringe.
    ///
    /// Mirrors GNU `struct glyph_row::overlay_arrow_bitmap`, which is a slot
    /// of its own rather than a second writer of `left_fringe_bitmap`: GNU
    /// draws the arrow *in addition to* the row's left fringe bitmap
    /// (`src/fringe.c` `draw_fringe_bitmap`, the trailing
    /// `if (left_p && row->overlay_arrow_bitmap != NO_FRINGE_BITMAP)`), and
    /// `fringe-bitmaps-at-pos` reports the two independently.
    pub overlay_arrow_bitmap: Option<FringeBitmapInfo>,
    /// What the row draws, as an identity (see [`RowAppearance`]). Not part
    /// of the row's content: rows compare and serialize without it.
    #[serde(skip)]
    appearance: RowAppearance,
    /// Visible-content vertical extents accumulated by glyphs omitted from
    /// `glyphs` in geometry-only measurement mode (GNU `it->glyph_row == NULL`).
    /// Always empty for `FullPresentation` rows; never rendered, serialized, or
    /// included in row equality comparisons.
    #[serde(skip)]
    pub omitted_visible_extents: OmittedRowVisibleExtents,
}

/// Visible-content vertical extents accumulated by glyphs omitted from
/// `GlyphRow::glyphs` in geometry-only measurement mode (GNU
/// `it->glyph_row == NULL`).
#[derive(Clone, Copy, Debug, Default)]
pub struct OmittedRowVisibleExtents {
    /// Accumulated `(max_ascent, max_descent)` from omitted glyphs whose height
    /// and ascent were known at emission time (either explicit glyph metrics or
    /// realized face fallback metrics), after GNU `take_vertical_position_into_account`.
    explicit: Option<(f32, f32)>,
    /// Largest `(neg_offset_mag, pos_offset_mag)` from omitted glyphs that had
    /// neither explicit vertical metrics nor realized face metrics, resolved
    /// against the caller's fallback `(height, ascent)` at query time.
    fallback_offsets: Option<(f32, f32)>,
}

impl PartialEq for OmittedRowVisibleExtents {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl OmittedRowVisibleExtents {
    #[inline]
    pub const fn has_any(self) -> bool {
        self.explicit.is_some() || self.fallback_offsets.is_some()
    }

    /// Record an omitted glyph with known `(height_px, ascent_px)` and
    /// `vertical_offset_px`, mirroring GNU `take_vertical_position_into_account`.
    #[inline]
    pub fn record_metrics(&mut self, height_px: f32, ascent_px: f32, vertical_offset_px: f32) {
        let ascent = ascent_px.max(0.0).min(height_px.max(0.0));
        let descent = (height_px - ascent).max(0.0);
        let eff_ascent = ascent - vertical_offset_px.min(0.0);
        let eff_descent = descent + vertical_offset_px.max(0.0);
        self.explicit = Some(match self.explicit {
            Some((a, d)) => (a.max(eff_ascent), d.max(eff_descent)),
            None => (eff_ascent, eff_descent),
        });
    }

    /// Record an omitted glyph whose metrics fall back to the row's
    /// `(fallback_height, fallback_ascent)` at visible-content query time.
    #[inline]
    pub fn record_fallback(&mut self, vertical_offset_px: f32) {
        let neg = -vertical_offset_px.min(0.0);
        let pos = vertical_offset_px.max(0.0);
        self.fallback_offsets = Some(match self.fallback_offsets {
            Some((a, d)) => (a.max(neg), d.max(pos)),
            None => (neg, pos),
        });
    }

    /// Combine recorded omitted extents with the query-time fallback metrics,
    /// returning `Some((max_ascent, max_descent))` if any omitted glyph was seen.
    #[inline]
    pub fn resolve(self, fallback_height: f32, fallback_ascent: f32) -> Option<(f32, f32)> {
        let mut out = self.explicit;
        if let Some((neg, pos)) = self.fallback_offsets {
            let height = fallback_height.max(1.0);
            let ascent = fallback_ascent.max(0.0).min(height);
            let descent = (height - ascent).max(0.0);
            let eff_ascent = ascent + neg;
            let eff_descent = descent + pos;
            out = Some(match out {
                Some((a, d)) => (a.max(eff_ascent), d.max(eff_descent)),
                None => (eff_ascent, eff_descent),
            });
        }
        out
    }
}

/// The identity of what a [`GlyphRow`] DRAWS: its glyphs and every other
/// field a renderer reads. Two rows with the same appearance draw the same
/// thing wherever they are placed.
///
/// Each new row, and each copy of a row, gets a fresh appearance, so a copy
/// that is then changed can never be mistaken for its original. Only code
/// that changes nothing a renderer draws -- the row's placement (`pixel_y`),
/// its buffer positions (row and glyph charpos, string-source and pointer
/// ranges) or the layout-only cursor decoration (`cursor_col`,
/// `cursor_type`) -- may declare the copy the same appearance, with
/// [`GlyphRow::keep_appearance_of`]. Ids are never reused.
///
/// This is what lets a renderer key a row by content identity across the
/// copies incremental layout makes: the rows below an edit are copied to
/// shift their buffer positions, and the rows of a scroll to move them, yet
/// they draw exactly what they drew.
#[derive(Debug)]
pub struct RowAppearance(u64);

impl RowAppearance {
    fn fresh() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }
}

impl Default for RowAppearance {
    fn default() -> Self {
        Self::fresh()
    }
}

impl Clone for RowAppearance {
    /// A copy is a new appearance until declared otherwise.
    fn clone(&self) -> Self {
        Self::fresh()
    }
}

impl PartialEq for RowAppearance {
    /// An identity, not content: two rows with equal fields are equal rows
    /// whatever their appearance ids.
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

/// Per-row fringe-bitmap reference: the resolved registry index and the face id
/// used for its foreground/background colors. The actual bits live once per
/// frame in `FrameGlyphBuffer::fringe_bitmaps`, keyed by `bitmap_index`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FringeBitmapInfo {
    pub bitmap_index: u16,
    pub face_id: FaceId,
}

impl GlyphRow {
    /// The next natural buffer row begins at the same boundary after a visual
    /// wrap; a physical line end additionally consumes its newline.
    pub fn next_buffer_row_start(&self) -> Option<usize> {
        if self.continued {
            Some(self.end_charpos)
        } else {
            self.end_charpos.checked_add(1)
        }
    }

    /// Height produced by the row before adding inter-line spacing.
    pub fn height_without_line_spacing(&self) -> f32 {
        (self.height_px - self.line_spacing_px).max(0.0)
    }

    /// Whether any glyph on this row is a window-fitted video whose height
    /// depends on the row's vertical position relative to the viewport bottom.
    pub fn contains_window_fitted_video(&self) -> bool {
        self.glyphs.iter().flatten().any(|glyph| {
            matches!(
                glyph.glyph_type,
                GlyphType::Video {
                    fit_window: true,
                    ..
                }
            )
        })
    }

    pub fn new(role: GlyphRowRole) -> Self {
        Self {
            glyphs: std::array::from_fn(|_| Vec::new()),
            pointer_appearances: Vec::new(),
            images: Vec::new(),
            string_sources: Vec::new(),
            pointer_runs: Vec::new(),
            hash: 0,
            enabled: true,
            role,
            cursor_col: None,
            cursor_type: None,
            truncated_left: false,
            continued: false,
            reversed_p: false,
            displays_text: false,
            ends_at_zv: false,
            ends_in_newline_from_string: false,
            ends_in_ellipsis: false,
            hidden_line_end: None,
            mode_line: false,
            pixel_x: 0.0,
            start_col: 0,
            pixel_y: 0.0,
            height_px: 0.0,
            text_row_extent: TextRowExtentState::default(),
            line_spacing_px: 0.0,
            ascent_px: 0.0,
            start_charpos: 0,
            end_charpos: 0,
            left_fringe_bitmap: None,
            right_fringe_bitmap: None,
            overlay_arrow_bitmap: None,
            appearance: RowAppearance::fresh(),
            omitted_visible_extents: OmittedRowVisibleExtents::default(),
        }
    }

    /// The row's appearance id (see [`RowAppearance`]).
    #[inline]
    pub fn appearance_id(&self) -> u64 {
        self.appearance.0
    }

    /// Declare that this row draws exactly what SOURCE draws.
    ///
    /// Only for a copy of SOURCE whose changes since are confined to its
    /// placement (`pixel_y`), its buffer positions and the layout-only cursor
    /// decoration; anything else makes a renderer keyed on the appearance
    /// show a stale row.
    #[inline]
    pub fn keep_appearance_of(&mut self, source: &GlyphRow) {
        self.appearance = RowAppearance(source.appearance.0);
    }

    /// Compute FNV-1a hash over all glyph areas.
    /// Returns 0 for empty rows (sentinel meaning "not computed").
    pub fn compute_hash(&self) -> u64 {
        let total: usize = self.glyphs.iter().map(|a| a.len()).sum();
        if total == 0 {
            return 0;
        }

        const FNV_OFFSET: u64 = 0xcbf29ce484222325;
        const FNV_PRIME: u64 = 0x100000001b3;

        let mut hash = FNV_OFFSET;
        for area in &self.glyphs {
            for glyph in area {
                let ch_val = match &glyph.glyph_type {
                    GlyphType::Char { ch } => *ch as u64,
                    GlyphType::Composite { text } => {
                        let mut h = 0x1000_0000u64;
                        for b in text.bytes() {
                            h = h.wrapping_mul(31).wrapping_add(b as u64);
                        }
                        h
                    }
                    GlyphType::AutomaticComposite { text, terminal } => {
                        let mut h = 0x3000_0000u64;
                        for b in text.bytes() {
                            h = h.wrapping_mul(31).wrapping_add(u64::from(b));
                        }
                        h = h
                            .wrapping_mul(31)
                            .wrapping_add(u64::from(terminal.width_cols));
                        for cell in &terminal.cells {
                            h = h.wrapping_mul(31).wrapping_add(cell.base as u64);
                            for b in cell.extenders.bytes() {
                                h = h.wrapping_mul(31).wrapping_add(u64::from(b));
                            }
                            h = h.wrapping_mul(31).wrapping_add(u64::from(cell.width_cols));
                            h = h
                                .wrapping_mul(31)
                                .wrapping_add(u64::from(cell.source_char_len));
                        }
                        h
                    }
                    GlyphType::Stretch { width_cols } => 0x8000_0000 | (*width_cols as u64),
                    GlyphType::Image {
                        image_id,
                        width_cols,
                        source_rect,
                        row_image,
                        opaque_background,
                        presentation,
                    } => {
                        0x4000_0000
                            ^ (*image_id as u64)
                            ^ u64::from(*width_cols).rotate_left(3)
                            ^ u64::from(source_rect.x().to_bits()).rotate_left(5)
                            ^ u64::from(source_rect.y().to_bits()).rotate_left(9)
                            ^ u64::from(source_rect.width().to_bits()).rotate_left(15)
                            ^ u64::from(source_rect.height().to_bits()).rotate_left(21)
                            ^ self
                                .image(*row_image)
                                .map(|image| image.margins)
                                .unwrap_or_default()
                                .packed()
                                .rotate_left(7)
                            ^ u64::from(opaque_background.packed()).rotate_left(19)
                            ^ u64::from(presentation.packed()).rotate_left(27)
                    }
                    GlyphType::Video {
                        fit_window,
                        video_id,
                        width_cols,
                        opacity,
                    } => {
                        0x6000_0000
                            ^ u64::from(*fit_window).rotate_left(61)
                            ^ u64::from(video_id.get())
                            ^ u64::from(*width_cols).rotate_left(5)
                            ^ u64::from(opacity.to_bits()).rotate_left(29)
                    }
                    GlyphType::Xwidget {
                        xwidget_id,
                        webview_id,
                        width_cols,
                        content,
                    } => {
                        0x5000_0000
                            ^ u64::from(xwidget_id.get())
                            ^ u64::from(webview_id.get()).rotate_left(17)
                            ^ u64::from(*width_cols).rotate_left(9)
                            ^ u64::from(content.width_px().to_bits()).rotate_left(29)
                            ^ u64::from(content.height_px().to_bits()).rotate_left(41)
                    }
                    GlyphType::Surface {
                        surface_id,
                        width_cols,
                    } => 0x7000_0000 ^ (*surface_id as u64) ^ u64::from(*width_cols).rotate_left(5),
                    GlyphType::Glyphless { ch, presentation } => {
                        0x2000_0000 | (*ch as u64) | ((*presentation as u64) << 32)
                    }
                };
                hash ^= ch_val;
                hash = hash.wrapping_mul(FNV_PRIME);
                hash ^= glyph.face_id.get() as u64;
                hash = hash.wrapping_mul(FNV_PRIME);
                hash ^= u64::from(glyph.box_vertical_edges.hash_code());
                hash = hash.wrapping_mul(FNV_PRIME);
                hash ^= glyph.pixel_width.to_bits() as u64;
                hash = hash.wrapping_mul(FNV_PRIME);
                hash ^= glyph.pixel_height.to_bits() as u64;
                hash = hash.wrapping_mul(FNV_PRIME);
                hash ^= glyph.pixel_ascent.to_bits() as u64;
                hash = hash.wrapping_mul(FNV_PRIME);
                hash ^= glyph.vertical_offset_px.to_bits() as u64;
                hash = hash.wrapping_mul(FNV_PRIME);
            }
        }
        // Placement and direction are part of a row's presentation identity.
        hash ^= self.pixel_x.to_bits() as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
        hash ^= u64::from(self.start_col);
        hash = hash.wrapping_mul(FNV_PRIME);
        hash ^= self.reversed_p as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
        hash
    }

    pub fn row_equal(&self, other: &GlyphRow) -> bool {
        if self.hash != 0 && other.hash != 0 && self.hash != other.hash {
            return false;
        }
        if self.reversed_p != other.reversed_p {
            return false;
        }
        if self.pixel_x != other.pixel_x || self.start_col != other.start_col {
            return false;
        }
        if self.pointer_appearances != other.pointer_appearances {
            return false;
        }
        if self.images != other.images {
            return false;
        }
        if self.string_sources != other.string_sources {
            return false;
        }
        if self.pointer_runs != other.pointer_runs {
            return false;
        }
        for area in GlyphArea::ALL {
            if self.glyphs[area.index()].len() != other.glyphs[area.index()].len() {
                return false;
            }
            for (a, b) in self.glyphs[area.index()]
                .iter()
                .zip(other.glyphs[area.index()].iter())
            {
                if a != b {
                    return false;
                }
            }
        }
        true
    }

    pub fn used(&self, area: GlyphArea) -> usize {
        self.glyphs[area.index()].len()
    }

    pub fn total_glyphs(&self) -> usize {
        self.glyphs.iter().map(Vec::len).sum()
    }

    pub fn intern_pointer_appearance(
        &mut self,
        appearance: GlyphPointerAppearance,
    ) -> Option<GlyphPointerAppearanceId> {
        if let Some(index) = self
            .pointer_appearances
            .iter()
            .position(|candidate| *candidate == appearance)
        {
            return GlyphPointerAppearanceId::from_index(index);
        }
        let id = GlyphPointerAppearanceId::from_index(self.pointer_appearances.len())?;
        self.pointer_appearances.push(appearance);
        Some(id)
    }

    pub fn pointer_appearance(
        &self,
        id: GlyphPointerAppearanceId,
    ) -> Option<&GlyphPointerAppearance> {
        self.pointer_appearances.get(id.index())
    }

    pub fn pointer_appearances(&self) -> &[GlyphPointerAppearance] {
        &self.pointer_appearances
    }

    /// Intern one image in this row.
    ///
    /// The returned token cannot outlive or be interpreted without this row.
    /// A row can contain at most `u16::MAX` distinct images; exceeding
    /// that bound makes the caller reject the image rather than truncate it.
    pub fn intern_image(&mut self, image: RowImage) -> Option<RowImageId> {
        if let Some(index) = self.images.iter().position(|candidate| *candidate == image) {
            return RowImageId::from_index(index);
        }
        let id = RowImageId::from_index(self.images.len())?;
        self.images.push(image);
        Some(id)
    }

    pub fn image(&self, id: RowImageId) -> Option<&RowImage> {
        self.images.get(id.index())
    }

    pub fn images(&self) -> &[RowImage] {
        &self.images
    }

    /// Register one displayed string occurrence in this row.
    ///
    /// Entries are intentionally not interned: the same Lisp string object may
    /// be displayed more than once with different replacement coverage, and a
    /// token denotes the occurrence rather than merely the object.
    pub fn push_string_source(&mut self, source: GlyphStringSource) -> Option<GlyphStringSourceId> {
        let id = GlyphStringSourceId::from_index(self.string_sources.len())?;
        self.string_sources.push(source);
        Some(id)
    }

    pub fn string_source(&self, id: GlyphStringSourceId) -> Option<&GlyphStringSource> {
        self.string_sources.get(id.index())
    }

    pub fn string_sources(&self) -> &[GlyphStringSource] {
        &self.string_sources
    }

    /// Whether this row maps `glyph` to the requested buffer character.
    ///
    /// Whether the last cell of this row is the border between its terminal
    /// window and the one on the right.
    pub fn ends_in_window_border(&self) -> bool {
        self.glyphs[GlyphArea::RightMargin.index()]
            .last()
            .is_some_and(|glyph| matches!(glyph.provenance, GlyphProvenance::Mark))
    }

    /// String indices are deliberately never compared with buffer positions;
    /// their optional replacement coverage is resolved through the row-local
    /// source table instead.
    pub fn glyph_covers_buffer_charpos(&self, glyph: &Glyph, charpos: usize) -> bool {
        match glyph.provenance {
            GlyphProvenance::Buffer { charpos: source } => source == charpos,
            GlyphProvenance::Str { source, .. } => self
                .string_source(source)
                .is_some_and(|source| source.covers_buffer_charpos(charpos)),
            GlyphProvenance::LineEnd
            | GlyphProvenance::Mark
            | GlyphProvenance::LeftTruncation
            | GlyphProvenance::EmptyLineNewline { .. } => false,
        }
    }

    pub fn shift_string_source_buffer_positions(&mut self, from: usize, delta: i64) {
        for source in &mut self.string_sources {
            source.shift_buffer_positions(from, delta);
        }
    }

    /// Every face definition required to replay this row faithfully.
    ///
    /// Pointer appearances are render dependencies even when none of the row's
    /// glyphs use their hover/pressed face as their normal paint face.
    /// Left/right fringe and overlay-arrow bitmaps also need their own faces,
    /// including rows with no text glyphs.
    pub fn referenced_face_ids(&self) -> impl Iterator<Item = FaceId> + '_ {
        self.glyphs
            .iter()
            .flatten()
            .map(|glyph| glyph.face_id)
            .chain(
                self.pointer_appearances
                    .iter()
                    .map(|appearance| appearance.face_id),
            )
            .chain(
                [
                    self.left_fringe_bitmap,
                    self.right_fringe_bitmap,
                    self.overlay_arrow_bitmap,
                ]
                .into_iter()
                .flatten()
                .map(|bitmap| bitmap.face_id),
            )
    }

    pub fn pointer_runs(&self) -> &[GlyphPointerRun] {
        &self.pointer_runs
    }

    pub fn rebuild_pointer_runs(&mut self, char_width: f32, row_width: f32) {
        self.pointer_runs.clear();
        // Fast path: the vast majority of rows carry no `mouse-face` / pointer
        // appearance metadata. Avoid summing `used_width` and computing
        // per-glyph advances/slots across all areas when none exists.
        if !self
            .glyphs
            .iter()
            .any(|area| area.iter().any(|glyph| glyph.pointer_appearance.is_some()))
        {
            return;
        }
        let mut x = if self.reversed_p {
            let used_width = self.glyphs[GlyphArea::Text.index()]
                .iter()
                .filter(|glyph| !glyph.padding)
                .map(|glyph| glyph.materialized_pixel_advance(char_width))
                .sum::<f32>();
            (row_width - used_width).max(0.0)
        } else {
            0.0
        };
        let mut col = 0u32;
        for area in &self.glyphs {
            for glyph in area {
                if glyph.padding {
                    continue;
                }
                let width = glyph.materialized_pixel_advance(char_width);
                let col_width = u32::from(glyph.materialized_slot_span());
                if let Some(appearance) = glyph.pointer_appearance
                    && let Some(kind) = glyph.pointer_primitive_kind()
                {
                    if let Some(previous) = self.pointer_runs.last_mut()
                        && previous.appearance == appearance
                        && previous.kind == kind
                        && previous.first_col + previous.col_len == col
                    {
                        previous.col_len = previous.col_len.saturating_add(col_width);
                        previous.glyph_len = previous.glyph_len.saturating_add(1);
                        previous.width += width;
                    } else {
                        self.pointer_runs.push(GlyphPointerRun {
                            appearance,
                            kind,
                            first_col: col,
                            col_len: col_width,
                            glyph_len: 1,
                            x,
                            width,
                        });
                    }
                }
                x += width;
                col = col.saturating_add(col_width);
            }
        }
    }

    /// Adjust the buffer positions carried by this row's pointer appearances
    /// for an insertion of `delta` characters at `from` (0-based charpos, the
    /// same space as glyph `charpos`): endpoints at or past the insertion
    /// point move; endpoints before it stay. Buffer-kind source ranges and
    /// buffer display-replacement anchors are positional; Lisp-string ranges
    /// are string-internal offsets and synthetic sources carry ids, so both
    /// are left untouched. Used by the edit fast path's below-reuse so reused
    /// rows report the same pointer identities a full rebuild produces.
    pub fn shift_pointer_appearance_buffer_positions(&mut self, from: u64, delta: u64) {
        for appearance in &mut self.pointer_appearances {
            let identity = &mut appearance.source;
            if identity.kind == GlyphPointerSourceKind::Buffer {
                if identity.range_start >= from {
                    identity.range_start += delta;
                }
                if identity.range_end >= from {
                    identity.range_end += delta;
                }
            }
            if let GlyphPointerOccurrenceIdentity::BufferDisplayReplacement { anchor, .. } =
                &mut identity.occurrence
                && *anchor >= from
            {
                *anchor += delta;
            }
        }
    }

    pub fn truncate_pointer_appearances(&mut self, len: usize) {
        self.pointer_appearances.truncate(len);
    }

    pub fn truncate_images(&mut self, len: usize) {
        self.images.truncate(len);
    }

    pub fn truncate_string_sources(&mut self, len: usize) {
        self.string_sources.truncate(len);
    }

    pub fn clear(&mut self) {
        self.appearance = RowAppearance::fresh();
        for area in &mut self.glyphs {
            area.clear();
        }
        self.hash = 0;
        self.pointer_appearances.clear();
        self.images.clear();
        self.string_sources.clear();
        self.pointer_runs.clear();
        self.cursor_col = None;
        self.cursor_type = None;
        self.truncated_left = false;
        self.continued = false;
        self.reversed_p = false;
        self.displays_text = false;
        self.ends_at_zv = false;
        self.ends_in_newline_from_string = false;
        self.ends_in_ellipsis = false;
        self.hidden_line_end = None;
        self.pixel_y = 0.0;
        self.height_px = 0.0;
        self.line_spacing_px = 0.0;
        self.ascent_px = 0.0;
        self.start_charpos = 0;
        self.end_charpos = 0;
        self.omitted_visible_extents = OmittedRowVisibleExtents::default();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GlyphPointerRun {
    pub appearance: GlyphPointerAppearanceId,
    pub kind: PresentedPrimitiveKind,
    pub first_col: u32,
    pub col_len: u32,
    pub glyph_len: u32,
    pub x: f32,
    pub width: f32,
}

/// Copy-on-write row handle. Rows under construction are uniquely owned, so
/// [`MatrixRow::make_mut`] mutates in place for free; once a frame is
/// accepted the same rows are SHARED by refcount between the sealed
/// presentation, the retained per-window matrix, and any replay plan built
/// from it — the Rust equivalent of GNU's pointer-swapped current/desired
/// matrices (dispnew.c never copies row contents either). Cloning a matrix or
/// reusing a row costs a refcount bump, not a per-glyph deep copy; the first
/// mutation of a shared row (e.g. re-decorating the cursor on a reused row)
/// clones just that row.
///
/// A NEWTYPE (not an `Arc` alias) so the mutation discipline is
/// compiler-enforced: reads go through `Deref`, and the only write path is
/// `make_mut`, which makes the cheap-verbatim vs copy-on-write distinction
/// explicit at every call site.
#[derive(Clone, Debug)]
enum MatrixRowStorage {
    Unique(Box<GlyphRow>),
    Shared(std::sync::Arc<GlyphRow>),
}

/// Copy-on-write row storage in a [`GlyphMatrix`].
///
/// Rows actively under construction live in [`MatrixRowStorage::Unique`], so
/// every glyph append and metric update mutates in place with zero atomic
/// operations (`make_mut` avoids `Arc::make_mut`'s `lock cmpxchg`). Once a
/// matrix is sealed for presentation/retention, [`GlyphMatrix::seal`]
/// promotes unique rows into [`MatrixRowStorage::Shared`] (`Arc<GlyphRow>`) so
/// cloning a matrix or reusing a row costs a refcount bump rather than a
/// per-glyph deep copy.
///
/// A NEWTYPE (not an `Arc` alias) so the mutation discipline is
/// compiler-enforced: reads go through `Deref`, and the only write path is
/// `make_mut`, which makes the cheap-verbatim vs copy-on-write distinction
/// explicit at every call site.
#[derive(Clone, Debug)]
pub struct MatrixRow(MatrixRowStorage);

impl serde::Serialize for MatrixRow {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (**self).serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for MatrixRow {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        GlyphRow::deserialize(deserializer).map(Self::new)
    }
}

impl MatrixRow {
    pub fn new(row: GlyphRow) -> Self {
        Self(MatrixRowStorage::Shared(std::sync::Arc::new(row)))
    }

    /// Construct a uniquely owned row for active layout construction, avoiding
    /// atomic refcount overhead on repeated [`Self::make_mut`] writes until
    /// sealed via [`Self::share`].
    pub fn new_unique(row: GlyphRow) -> Self {
        Self(MatrixRowStorage::Unique(Box::new(row)))
    }

    /// Promote a uniquely owned row to shared copy-on-write storage.
    #[inline]
    pub fn share(&mut self) {
        if matches!(self.0, MatrixRowStorage::Unique(_)) {
            self.share_slow();
        }
    }

    #[cold]
    fn share_slow(&mut self) {
        let placeholder = MatrixRowStorage::Unique(Box::new(GlyphRow::new(GlyphRowRole::Text)));
        if let MatrixRowStorage::Unique(boxed) = std::mem::replace(&mut self.0, placeholder) {
            self.0 = MatrixRowStorage::Shared(std::sync::Arc::new(*boxed));
        }
    }

    /// Mutable access: in-place without atomics when uniquely owned (rows under
    /// construction), copy-on-write into unique storage on first mutation when
    /// shared (reused rows).
    #[inline]
    pub fn make_mut(this: &mut Self) -> &mut GlyphRow {
        if matches!(this.0, MatrixRowStorage::Shared(_)) {
            return Self::make_mut_shared(this);
        }
        match &mut this.0 {
            MatrixRowStorage::Unique(row) => row,
            MatrixRowStorage::Shared(_) => unreachable!(),
        }
    }

    #[cold]
    fn make_mut_shared(this: &mut Self) -> &mut GlyphRow {
        let row = match &mut this.0 {
            MatrixRowStorage::Shared(arc) => match std::sync::Arc::get_mut(arc) {
                Some(inner) => std::mem::replace(inner, GlyphRow::new(GlyphRowRole::Text)),
                None => (**arc).clone(),
            },
            MatrixRowStorage::Unique(_) => unreachable!(),
        };
        this.0 = MatrixRowStorage::Unique(Box::new(row));
        match &mut this.0 {
            MatrixRowStorage::Unique(row) => row,
            MatrixRowStorage::Shared(_) => unreachable!(),
        }
    }

    /// Borrow a read-only shared `Arc<GlyphRow>` handle (zero-copy when the row
    /// has been sealed into shared storage).
    #[inline]
    pub fn to_shared_arc(&self) -> std::sync::Arc<GlyphRow> {
        match &self.0 {
            MatrixRowStorage::Shared(arc) => std::sync::Arc::clone(arc),
            MatrixRowStorage::Unique(row) => std::sync::Arc::new((**row).clone()),
        }
    }

    /// Whether both handles name one shared row, not merely equal ones.
    #[inline]
    pub fn is_same_row(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (MatrixRowStorage::Shared(a), MatrixRowStorage::Shared(b)) => {
                std::sync::Arc::ptr_eq(a, b)
            }
            _ => false,
        }
    }
}

impl std::ops::Deref for MatrixRow {
    type Target = GlyphRow;

    #[inline]
    fn deref(&self) -> &GlyphRow {
        match &self.0 {
            MatrixRowStorage::Unique(row) => row,
            MatrixRowStorage::Shared(arc) => arc,
        }
    }
}

impl AsRef<GlyphRow> for MatrixRow {
    #[inline]
    fn as_ref(&self) -> &GlyphRow {
        self
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct GlyphMatrix {
    pub rows: Vec<MatrixRow>,
    /// Per-row layout provenance for THIS frame (spec 4.6), parallel to
    /// `rows`. Damage lives beside — not inside — the copy-on-write rows:
    /// it is per-frame transient metadata, and stamping it on a shared
    /// `MatrixRow` would force a deep copy of every reused row each frame.
    /// PRIVATE so alignment with `rows` is owned entirely by the accessors
    /// (`row_damage`/`set_row_damage`) and the resize paths — external code
    /// cannot desynchronize the two vectors.
    #[serde(default)]
    row_damage: Vec<RowDamage>,
    pub nrows: usize,
    pub ncols: usize,
    pub matrix_x: usize,
    pub matrix_y: usize,
    pub header_line: bool,
    pub tab_line: bool,
}

impl GlyphMatrix {
    pub fn new(nrows: usize, ncols: usize) -> Self {
        // Matrix rows start disabled. `begin_row` and
        // `begin_status_line_row` flip `enabled = true` for rows
        // that are actually populated during a frame. Rows the
        // walker skips (below-the-text scratch rows, unused
        // slots) stay disabled so `overwrite_last_window_right_border`
        // and `TtyRif::rasterize` know not to touch them. Matches
        // GNU's `MATRIX_ROW_ENABLED_P` discipline where disabled
        // rows are inert until the walker marks them valid.
        // A pixel extent is a conservative row-capacity bound, often much
        // larger than the populated viewport. Unused slots share one inert
        // row; make_mut isolates each slot when the producer enables it.
        let rows = if nrows == 0 {
            Vec::new()
        } else {
            let mut row = GlyphRow::new(GlyphRowRole::Text);
            row.enabled = false;
            vec![MatrixRow::new(row); nrows]
        };
        Self {
            row_damage: vec![RowDamage::New; nrows],
            rows,
            nrows,
            ncols,
            matrix_x: 0,
            matrix_y: 0,
            header_line: false,
            tab_line: false,
        }
    }

    pub fn clear(&mut self) {
        for row in &mut self.rows {
            MatrixRow::make_mut(row).clear();
        }
    }

    pub fn resize(&mut self, nrows: usize, ncols: usize) {
        self.rows.resize_with(nrows, || {
            let mut row = GlyphRow::new(GlyphRowRole::Text);
            row.enabled = false;
            MatrixRow::new(row)
        });
        self.rows.truncate(nrows);
        self.row_damage.resize(nrows, RowDamage::New);
        self.nrows = nrows;
        self.ncols = ncols;
    }

    /// This frame's provenance for row `idx` (`New` when out of range or
    /// never stamped this frame).
    pub fn row_damage(&self, idx: usize) -> RowDamage {
        self.row_damage.get(idx).copied().unwrap_or(RowDamage::New)
    }

    pub fn set_row_damage(&mut self, idx: usize, damage: RowDamage) {
        if self.row_damage.len() < self.rows.len() {
            self.row_damage.resize(self.rows.len(), RowDamage::New);
        }
        if let Some(slot) = self.row_damage.get_mut(idx) {
            *slot = damage;
        }
    }

    pub fn ensure_hashes(&mut self) {
        for row in &mut self.rows {
            if row.hash == 0 && row.total_glyphs() > 0 {
                let row = MatrixRow::make_mut(row);
                row.hash = row.compute_hash();
            }
        }
    }

    /// End the construction of this matrix: every row becomes shared
    /// copy-on-write storage.
    pub fn seal(mut self) -> SealedGlyphMatrix {
        self.share_rows();
        SealedGlyphMatrix(self)
    }

    fn share_rows(&mut self) {
        for row in &mut self.rows {
            row.share();
        }
    }
}

/// A matrix whose construction is over: every row is shared.
///
/// Copying it, or one of its rows, costs refcounts, and the copy keeps the
/// row's [`RowAppearance`]. A row still under construction has neither
/// property: its copy is a new row for the renderer. [`GlyphMatrix::seal`] is
/// the only way to make one, so a published or retained matrix cannot hold
/// such a row.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(transparent)]
pub struct SealedGlyphMatrix(GlyphMatrix);

// A plain `&mut` to the matrix could leave a row unshared.
static_assertions::assert_not_impl_any!(SealedGlyphMatrix: std::ops::DerefMut);

impl SealedGlyphMatrix {
    /// Change the matrix. The rows are shared again when the guard is dropped.
    pub fn edit(&mut self) -> SealedMatrixEdit<'_> {
        SealedMatrixEdit(&mut self.0)
    }

    /// The damage lives beside the rows, so this needs no [`Self::edit`].
    pub fn set_row_damage(&mut self, idx: usize, damage: RowDamage) {
        self.0.set_row_damage(idx, damage);
    }
}

/// Mutable access to a [`SealedGlyphMatrix`], which is sealed again on drop.
#[must_use = "dropping the guard ends the edit"]
pub struct SealedMatrixEdit<'a>(&'a mut GlyphMatrix);

impl std::ops::Deref for SealedMatrixEdit<'_> {
    type Target = GlyphMatrix;

    #[inline]
    fn deref(&self) -> &GlyphMatrix {
        self.0
    }
}

impl std::ops::DerefMut for SealedMatrixEdit<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut GlyphMatrix {
        self.0
    }
}

impl Drop for SealedMatrixEdit<'_> {
    fn drop(&mut self) {
        self.0.share_rows();
    }
}

impl std::ops::Deref for SealedGlyphMatrix {
    type Target = GlyphMatrix;

    #[inline]
    fn deref(&self) -> &GlyphMatrix {
        &self.0
    }
}

impl<'de> serde::Deserialize<'de> for SealedGlyphMatrix {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        GlyphMatrix::deserialize(deserializer).map(GlyphMatrix::seal)
    }
}

/// Per-row layout provenance for incremental redisplay (spec §4.6).
/// Stored directly on [`GlyphRow`] so provenance and visual identity cannot
/// drift apart before the render-side damage compositor consumes them.
#[derive(Clone, Copy, Debug, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub enum RowDamage {
    /// Row was laid out from scratch this cycle.
    #[default]
    New,
    /// Row was reused verbatim from the retained matrix at the same `pixel_y`.
    Reused,
    /// Row was reused but shifted by a uniform vertical delta (scroll).
    ReusedShifted { dvpos: Px },
}

impl RowDamage {
    /// Whether this row had to be laid out from scratch this cycle.
    pub fn is_relaid(self) -> bool {
        matches!(self, RowDamage::New)
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct WindowMatrixEntry {
    pub window_id: DisplayWindowId,
    pub matrix: SealedGlyphMatrix,
    /// Frame-relative bounds of the whole Emacs window area owned by
    /// this matrix, including margins/fringes and chrome rows.
    pub pixel_bounds: Rect,
    /// Frame-relative bounds of the GNU TEXT_AREA inside this window.
    ///
    /// Buffer text glyphs and the physical cursor are laid out in
    /// text-area-local coordinates; materialization applies this
    /// origin when converting them to frame pixels.  Header/mode-line
    /// rows remain window-wide and continue to use `pixel_bounds`.
    pub text_pixel_bounds: Rect,
    /// Canonical frame-relative clip for body-text primitives.  Production
    /// presentations install this from the sealed window partition instead of
    /// reconstructing it from glyph rows.  `None` is retained only for
    /// standalone protocol fixtures built without a layout transaction.
    #[serde(default)]
    pub text_clip_bounds: Option<Rect>,
    /// True when this window is the frame's selected window at the
    /// time the display state was built. The TTY rasterizer uses
    /// this to decide which window owns the physical terminal
    /// cursor: only the selected window contributes a
    /// `cursor_col` to the terminal cursor position, even though
    /// other windows may still draw a hollow cursor glyph via
    /// `cursor-in-non-selected-windows`. Mirrors GNU
    /// `src/xdisp.c::display_and_set_cursor`, which only resolves
    /// the frame cursor from the selected window's row.
    pub selected: bool,
}

// ---------------------------------------------------------------------------
// Non-grid item structs — these mirror FrameGlyph variants for items that
// don't belong on the character grid (backgrounds, borders, cursors, etc.).
// ---------------------------------------------------------------------------

/// A window background rectangle.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct BackgroundItem {
    pub bounds: Rect,
    pub color: Color,
}

/// A rectangular fill painted with a realized face.
///
/// This represents redisplay-owned blank cells: areas such as the body text
/// region of a window whose background comes from buffer-local face remapping.
/// It is intentionally face-based instead of color-only so TTY backends can
/// preserve terminal-default foreground/background semantics.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FaceFillItem {
    pub window_id: DisplayWindowId,
    pub row_role: GlyphRowRole,
    pub clip_rect: Option<Rect>,
    pub bounds: Rect,
    pub face_id: FaceId,
}

/// A window border/divider rectangle.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct BorderItem {
    pub window_id: DisplayWindowId,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub color: Color,
}

/// Why a cursor entry exists in the retained display state.
///
/// Semantic window carets participate in incremental redisplay and therefore
/// carry the buffer position whose accepted presentation must be replayed.
/// Paint-only cursors must never be mistaken for that authoritative caret.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CursorItemRole {
    WindowCaret {
        charpos: usize,
    },
    #[default]
    Decorative,
}

impl CursorItemRole {
    pub const fn window_caret_charpos(self) -> Option<usize> {
        match self {
            Self::WindowCaret { charpos } => Some(charpos),
            Self::Decorative => None,
        }
    }
}

/// A cursor entry.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct CursorItem {
    pub window_id: DisplayWindowId,
    /// Typed semantic identity prevents paint-only cursors from entering the
    /// retained window-caret path.
    #[serde(default)]
    pub role: CursorItemRole,
    pub slot_id: DisplaySlotId,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub style: CursorStyle,
    pub color: Color,
    /// Foreground used to redraw a glyph covered by a filled box cursor.
    #[serde(default)]
    pub cursor_fg: Color,
    /// Pixels above the baseline. Needed so `cursor_draw_rect` places the cursor
    /// top at `glyph_baseline - ascent`; a non-selected window's cursor is drawn
    /// one row too low when this is dropped to 0.
    #[serde(default)]
    pub ascent: f32,
    /// Optional owning window whose `text_body` clips this cursor when
    /// `window_id` is a synthetic decorative-cursor identifier.
    #[serde(default)]
    pub clip_window_id: Option<DisplayWindowId>,
    /// Layout-resolved cursor anchor carried into materialization. Transient
    /// layout→protocol metadata; not part of the wire format.
    #[serde(skip)]
    pub anchor: Option<CursorAnchor>,
}

/// A scroll bar.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ScrollBarItem {
    pub window_id: DisplayWindowId,
    pub row_role: GlyphRowRole,
    pub clip_rect: Option<Rect>,
    pub horizontal: bool,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub position: i64,
    pub portion: i64,
    pub whole: i64,
    pub thumb_start: f32,
    pub thumb_size: f32,
    pub track_color: Color,
    pub thumb_color: Color,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FrameDisplayState {
    #[serde(default)]
    pub scroll_input_policy: crate::ScrollInputPolicy,
    #[serde(default)]
    pub ns_settings: crate::NsSettings,
    #[serde(default)]
    pub ns_settings_revision: crate::NsSettingsRevision,
    /// Published with the same revision as `ns_settings`.
    #[serde(default)]
    pub webview_key_policy: crate::WebViewKeyPolicy,
    /// Bounded body coverage, separate from authoritative query geometry.
    #[serde(default)]
    pub scroll_coverage: Vec<std::sync::Arc<crate::scroll_coverage::ScrollCoverage>>,
    /// Reuse admission outcomes only for the same coverage identity and
    /// still-matching frame inputs. Rejected inputs can recover after mutation.
    #[serde(skip)]
    prepared_scroll_admissions: Vec<crate::scroll_coverage::ScrollCoverageAdmission>,
    /// Epochs whose certified coverage this publish re-asserts without
    /// re-exporting a surface (see [`crate::scroll_coverage::ScrollCoverageRenewal`]).
    #[serde(default)]
    pub scroll_coverage_renewals: Vec<crate::scroll_coverage::ScrollCoverageRenewal>,
    /// Completed native commands reflected in this immutable frame.
    #[serde(default)]
    pub input_checkpoint: Vec<crate::input_progress::InputCheckpoint>,
    /// Evaluator interaction snapshot paired with these exact pixels.
    pub presentation_id: PresentationId,
    /// Why this presentation was produced.
    ///
    /// The compositor reads this to decide whether layout motion applies: a
    /// presentation committed while an interactive resize is running installs
    /// instantly, because during a drag GNU's Lisp owns the divider position
    /// and the compositor must not animate toward a position window.el may
    /// still clamp or round.
    pub origin: crate::presentation_origin::PresentationOrigin,
    /// Canonical parent-relative placement paired with this presentation.
    #[serde(default)]
    pub frame_placement: crate::presented_frame::PresentedFramePlacement,
    /// Pointer semantics and transient paints paired with this exact snapshot.
    #[serde(default)]
    pub presented_pointer_source: crate::PresentedPointerSourceMap,
    /// Semantic hit regions and exact positions paired with this snapshot.
    #[serde(default)]
    pub presented_hit_index: crate::PresentedHitIndex,
    pub window_matrices: Vec<WindowMatrixEntry>,
    /// Authoritative frame-level chrome bands.
    pub frame_chrome: FrameChrome,
    pub frame_cols: usize,
    pub frame_rows: usize,
    pub frame_pixel_width: f32,
    pub frame_pixel_height: f32,
    pub char_width: f32,
    pub char_height: f32,
    pub font_pixel_size: f32,
    pub background: Color,
    pub faces: FrameFaceMap,
    /// Native catalog generation used for all font resolution and geometry in
    /// this immutable presentation.
    #[serde(default)]
    pub font_catalog_generation: crate::font::FontCatalogGeneration,
    /// PGTK options used to open the exact fonts carrying this frame's metrics.
    #[serde(default, rename = "pgtk_font_options")]
    pub desktop_font_render_options: Option<crate::DesktopFontRenderOptions>,
    /// Resolved font table for this frame. `Face::default_resolved_font_id`
    /// and (eventually) shaped glyph runs reference entries here; the render
    /// thread rasterizes these exact fonts instead of re-selecting by
    /// family/weight/slant.
    pub fonts: crate::font::ResolvedFontTable,
    /// Per-character fallback fonts for chars the face primary font may not
    /// cover (CJK/emoji/symbols): `face_id → representative char → font id`.
    #[serde(default)]
    pub char_fonts: crate::font::CharFontTable,
    /// Shaped composed clusters: `face_id → cluster text → resolved glyphs`.
    #[serde(default)]
    pub shaped_clusters: crate::font::ShapedClusterTable,
    pub undecorated: bool,
    pub border_width: f32,
    pub border_color: Color,
    #[serde(default)]
    pub outer_border_width: f32,
    #[serde(default)]
    pub outer_border_color: Color,
    pub background_alpha: f32,
    /// Per-frame backdrop blur override (`backdrop-blur` / `backdrop-blur-radius`).
    #[serde(default)]
    pub backdrop_blur: crate::backdrop_blur::FrameBackdropBlurOverride,
    /// GNU whole-frame active/inactive opacity; negative means leave unchanged.
    #[serde(default = "default_frame_alpha")]
    pub frame_alpha: [f32; 2],
    pub no_accept_focus: bool,
    pub window_infos: Vec<WindowInfo>,
    pub transition_hints: Vec<ContentTransitionHint>,
    /// Window background rectangles.
    pub backgrounds: Vec<BackgroundItem>,
    /// Face-backed rectangular fills for redisplay-owned blank cells.
    pub face_fills: Vec<FaceFillItem>,
    /// Empty fringe column background rectangles (GNU `fringe` face background,
    /// painted over the window background and below per-row fringe bitmaps).
    #[serde(default)]
    pub fringe_backgrounds: Vec<BackgroundItem>,
    /// Window border/divider rectangles.
    pub borders: Vec<BorderItem>,
    /// Cursor entries.
    pub cursors: Vec<CursorItem>,
    /// Per-window cursor effect profiles.
    pub cursor_effects_by_window: HashMap<DisplayWindowId, EffectsConfig>,
    /// Scroll bars.
    pub scroll_bars: Vec<ScrollBarItem>,
    /// Authoritative active cursor for the frame.
    pub phys_cursor: Option<PhysCursor>,
    /// The selected window's remapped body face, independent of background paint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_window_face: Option<(DisplayWindowId, FaceId)>,
    /// Resolved fringe bitmaps for this frame, keyed by registry index. Each
    /// `GlyphRow::left_fringe_bitmap` references one of these by `bitmap_index`.
    pub fringe_bitmaps: HashMap<u16, FringeBitmapData>,
}

#[cfg(debug_assertions)]
thread_local! {
    static MATERIALIZE_CALL_COUNT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[cfg(debug_assertions)]
pub fn reset_materialize_call_count_for_current_thread() {
    MATERIALIZE_CALL_COUNT.with(|count| count.set(0));
}

#[cfg(debug_assertions)]
pub fn materialize_call_count_for_current_thread() -> u32 {
    MATERIALIZE_CALL_COUNT.with(std::cell::Cell::get)
}

/// Authoritative paint cell shared by every glyph materialized from one row.
///
/// This mirrors GNU `struct glyph_string`: glyph strings keep their own
/// horizontal advance and font/ink metrics, but their `y` and `height` always
/// come from the containing `glyph_row`. Keeping that invariant in one value
/// prevents glyph-specific layout metrics from leaking into face background,
/// pointer, and decoration geometry.
#[derive(Clone, Copy, Debug, PartialEq)]
struct MaterializedRowCell {
    y: f32,
    height: f32,
}

/// Where one grid row's materialization walk ended.
///
/// The legacy chrome row completion needs the walk's final pen position and
/// column after the last area; nothing else survives the walk.
#[derive(Clone, Copy)]
struct GridRowWalkEnd {
    x_cursor: f32,
    win_x: f32,
    win_w: f32,
    col: usize,
    slots_overflowed: bool,
    row_role: GlyphRowRole,
    chrome_clip_rect: Option<Rect>,
    y: f32,
    row_height: f32,
}

fn intersect_rects(a: Rect, b: Rect) -> Rect {
    let left = a.x.max(b.x);
    let top = a.y.max(b.y);
    let right = a.right().min(b.right()).max(left);
    let bottom = a.bottom().min(b.bottom()).max(top);
    Rect::new(left, top, right - left, bottom - top)
}

impl MaterializedRowCell {
    fn new(win_y: f32, row_index: u32, row: &GlyphRow, fallback_height: f32) -> Self {
        let y = if row.height_px > 0.0 {
            win_y + row.pixel_y
        } else {
            win_y + row_index as f32 * fallback_height
        };
        let height = if row.height_px > 0.0 {
            row.height_px
        } else {
            fallback_height
        };
        Self { y, height }
    }

    fn rect(self, x: f32, width: f32) -> Rect {
        Rect::new(x, self.y, width, self.height)
    }
}

impl FrameDisplayState {
    /// Frame background color with `background_alpha` (`alpha-background`)
    /// folded into its alpha channel.
    #[must_use]
    pub fn effective_background(&self) -> Color {
        let mut color = self.background;
        let base_alpha = if color.a.is_finite() {
            color.a.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let bg_alpha = if self.background_alpha.is_finite() {
            self.background_alpha.clamp(0.0, 1.0)
        } else {
            1.0
        };
        color.a = (base_alpha * bg_alpha).clamp(0.0, 1.0);
        color
    }

    /// Image identities whose textures must remain drawable for this immutable
    /// presentation.
    ///
    /// This walks the canonical row model directly. In particular, callers do
    /// not need to materialize a deferred presentation merely to establish its
    /// renderer residency fence.
    #[must_use]
    pub fn referenced_images(&self) -> RetainedImageSet {
        fn collect_row(row: &GlyphRow, retained: &mut RetainedImageSet) {
            retained.extend(GlyphArea::ALL.into_iter().flat_map(|area| {
                row.glyphs[area.index()].iter().filter_map(|glyph| {
                    let GlyphType::Image { image_id, .. } = glyph.glyph_type else {
                        return None;
                    };
                    u32::try_from(image_id).ok().map(ImageId::new)
                })
            }));
        }

        let mut retained = RetainedImageSet::default();
        for band in self.frame_chrome.bands() {
            if let FrameChromeContent::DisplayRow(content) = band.content() {
                collect_row(content.row(), &mut retained);
            }
        }
        for entry in &self.window_matrices {
            for row in &entry.matrix.rows {
                collect_row(row, &mut retained);
            }
        }
        retained
    }

    /// Resolve GNU's three glyph-row areas from the immutable geometry sealed
    /// for this presentation.
    ///
    /// Window rows store glyphs by semantic area, while consumers need backend-
    /// specific pixel/cell coordinates. This is the single boundary that joins
    /// those two models. A configured margin receives its own structural origin;
    /// window-wide chrome reserves only GNU's final LAST_AREA cell.
    pub fn glyph_row_area_layout(
        &self,
        entry: &WindowMatrixEntry,
        row: &GlyphRow,
    ) -> GlyphRowAreaLayout {
        let role = row.role;
        let row_bounds = entry.row_pixel_bounds(role);
        let row_clip = if role == GlyphRowRole::Text {
            entry.text_area_clip_rect()
        } else {
            row_bounds
        };
        // The matrix is as wide as the text area, without the margins.
        let char_width = if entry.matrix.ncols > 0 {
            entry.text_pixel_bounds.width / entry.matrix.ncols as f32
        } else {
            self.char_width
        };
        if role != GlyphRowRole::Text {
            return GlyphRowAreaLayout::window_wide(row_bounds, row_clip, char_width);
        }

        let regions = self.window_infos.iter().find_map(|info| {
            if info.window_id != entry.window_id {
                return None;
            }
            match info.geometry {
                PresentedWindowGeometry::Complete { regions, .. } => Some(regions),
                PresentedWindowGeometry::Skipped { .. } => None,
            }
        });
        let Some(regions) = regions else {
            return GlyphRowAreaLayout::window_text(row_bounds, row_clip, None, None, char_width);
        };

        GlyphRowAreaLayout::window_text(
            row_bounds,
            row_clip,
            regions.left_margin,
            // "Leave room for a border glyph": the margin keeps its columns
            // and starts one before its place in the window
            // (GNU `adjust_glyph_matrix`, src/dispnew.c).
            regions.right_margin.map(|margin| {
                if row.ends_in_window_border() {
                    Rect::new(
                        margin.x - char_width,
                        margin.y,
                        margin.width + char_width,
                        margin.height,
                    )
                } else {
                    margin
                }
            }),
            char_width,
        )
    }

    /// Verify that window metadata and semantic hit regions are projections of
    /// the same immutable presentation geometry.
    ///
    /// The layout producer calls this while sealing a presentation. It lives
    /// at the protocol boundary so another producer cannot publish internally
    /// coherent, but mutually divergent, spatial products.
    pub fn validate_spatial_projections(&self) -> Result<(), crate::PresentedHitError> {
        use crate::frame_glyphs::PresentedWindowGeometry;
        use crate::{PresentedHitError, PresentedRegionKind};

        if self.presented_hit_index.presentation() != self.presentation_id {
            return Err(PresentedHitError::StalePresentation {
                expected: self.presentation_id,
                requested: self.presented_hit_index.presentation(),
            });
        }

        let expected_bounds = |window: DisplayWindowId,
                               kind: PresentedRegionKind|
         -> Result<Option<crate::FrameRect>, PresentedHitError> {
            let Some(info) = self
                .window_infos
                .iter()
                .find(|info| info.window_id == window)
            else {
                return Ok(None);
            };
            let PresentedWindowGeometry::Complete { regions, .. } = info.geometry else {
                return Ok(None);
            };
            let rect = match kind {
                PresentedRegionKind::TextBody => Some(regions.text_body),
                PresentedRegionKind::LeftMargin => regions.left_margin,
                PresentedRegionKind::RightMargin => regions.right_margin,
                PresentedRegionKind::LeftFringe => regions.left_fringe,
                PresentedRegionKind::RightFringe => regions.right_fringe,
                PresentedRegionKind::LeftScrollBar => regions.left_scroll_bar,
                PresentedRegionKind::RightScrollBar => regions.right_scroll_bar,
                PresentedRegionKind::HorizontalScrollBar => regions.horizontal_scroll_bar,
                PresentedRegionKind::TabLine => regions.tab_line,
                PresentedRegionKind::HeaderLine => regions.header_line,
                PresentedRegionKind::ModeLine => regions.mode_line,
                PresentedRegionKind::RightDivider => regions.right_divider,
                PresentedRegionKind::BottomDivider => regions.bottom_divider,
                PresentedRegionKind::MenuBar
                | PresentedRegionKind::ToolBar
                | PresentedRegionKind::CompactBar
                | PresentedRegionKind::TabBar => None,
            };
            let Some(rect) = rect else {
                return Ok(None);
            };
            if rect.width == 0.0 || rect.height == 0.0 {
                return Ok(None);
            }
            crate::FrameRect::new(rect.x, rect.y, rect.width, rect.height)
                .map(Some)
                .map_err(|_| PresentedHitError::InvalidRegionGeometry)
        };

        for info in &self.window_infos {
            let PresentedWindowGeometry::Complete { regions, .. } = info.geometry else {
                continue;
            };
            let valid_rect = |rect: crate::types::Rect| {
                crate::FrameRect::new(rect.x, rect.y, rect.width, rect.height)
                    .map(|_| ())
                    .map_err(|_| PresentedHitError::InvalidRegionGeometry)
            };
            valid_rect(regions.outer)?;
            let is_contained = |rect: crate::types::Rect| {
                const EDGE_EPSILON: f32 = 0.01;
                rect.x + EDGE_EPSILON >= regions.outer.x
                    && rect.y + EDGE_EPSILON >= regions.outer.y
                    && rect.x + rect.width <= regions.outer.x + regions.outer.width + EDGE_EPSILON
                    && rect.y + rect.height <= regions.outer.y + regions.outer.height + EDGE_EPSILON
            };
            for (kind, rect) in [
                (PresentedRegionKind::TextBody, Some(regions.text_body)),
                (PresentedRegionKind::LeftMargin, regions.left_margin),
                (PresentedRegionKind::RightMargin, regions.right_margin),
                (PresentedRegionKind::LeftFringe, regions.left_fringe),
                (PresentedRegionKind::RightFringe, regions.right_fringe),
                (PresentedRegionKind::LeftScrollBar, regions.left_scroll_bar),
                (
                    PresentedRegionKind::RightScrollBar,
                    regions.right_scroll_bar,
                ),
                (
                    PresentedRegionKind::HorizontalScrollBar,
                    regions.horizontal_scroll_bar,
                ),
                (PresentedRegionKind::TabLine, regions.tab_line),
                (PresentedRegionKind::HeaderLine, regions.header_line),
                (PresentedRegionKind::ModeLine, regions.mode_line),
                (PresentedRegionKind::RightDivider, regions.right_divider),
                (PresentedRegionKind::BottomDivider, regions.bottom_divider),
            ] {
                let Some(rect) = rect else {
                    continue;
                };
                valid_rect(rect)?;
                if !is_contained(rect) {
                    return Err(PresentedHitError::WindowGeometryMismatch {
                        window: info.window_id,
                        region: kind,
                    });
                }
            }

            // A complete window geometry is a partition, not merely a set of
            // rectangles that happen to fit inside `outer`. Enforce the same
            // top-to-bottom ordering used by GNU redisplay so an internally
            // consistent producer bug cannot seal overlapping chrome/body or
            // divider geometry.
            let mut previous_bottom = regions.outer.y;
            for (kind, rect) in [
                (PresentedRegionKind::TabLine, regions.tab_line),
                (PresentedRegionKind::HeaderLine, regions.header_line),
                (PresentedRegionKind::TextBody, Some(regions.text_body)),
                (
                    PresentedRegionKind::HorizontalScrollBar,
                    regions.horizontal_scroll_bar,
                ),
                (PresentedRegionKind::ModeLine, regions.mode_line),
                (PresentedRegionKind::BottomDivider, regions.bottom_divider),
            ] {
                let Some(rect) = rect else {
                    continue;
                };
                if rect.y < previous_bottom {
                    return Err(PresentedHitError::WindowGeometryMismatch {
                        window: info.window_id,
                        region: kind,
                    });
                }
                previous_bottom = rect.y + rect.height;
            }

            let overlaps = |left: crate::types::Rect, right: crate::types::Rect| {
                left.x < right.x + right.width
                    && right.x < left.x + left.width
                    && left.y < right.y + right.height
                    && right.y < left.y + left.height
            };
            if let Some(right_divider) = regions.right_divider {
                for (kind, rect) in [
                    (PresentedRegionKind::TabLine, regions.tab_line),
                    (PresentedRegionKind::HeaderLine, regions.header_line),
                    (PresentedRegionKind::TextBody, Some(regions.text_body)),
                    (
                        PresentedRegionKind::HorizontalScrollBar,
                        regions.horizontal_scroll_bar,
                    ),
                    (PresentedRegionKind::ModeLine, regions.mode_line),
                    (PresentedRegionKind::BottomDivider, regions.bottom_divider),
                ] {
                    if rect.is_some_and(|rect| overlaps(rect, right_divider)) {
                        return Err(PresentedHitError::WindowGeometryMismatch {
                            window: info.window_id,
                            region: kind,
                        });
                    }
                }
            }
            let mut horizontal_bands = [(PresentedRegionKind::TextBody, regions.text_body); 8];
            let mut horizontal_len = 1usize;
            for (kind, rect) in [
                (PresentedRegionKind::LeftScrollBar, regions.left_scroll_bar),
                (PresentedRegionKind::LeftMargin, regions.left_margin),
                (PresentedRegionKind::LeftFringe, regions.left_fringe),
                (PresentedRegionKind::RightFringe, regions.right_fringe),
                (PresentedRegionKind::RightMargin, regions.right_margin),
                (
                    PresentedRegionKind::RightScrollBar,
                    regions.right_scroll_bar,
                ),
                (PresentedRegionKind::RightDivider, regions.right_divider),
            ] {
                if let Some(rect) = rect {
                    horizontal_bands[horizontal_len] = (kind, rect);
                    horizontal_len += 1;
                }
            }
            let horizontal_bands = &mut horizontal_bands[..horizontal_len];
            horizontal_bands.sort_by(|(_, left), (_, right)| left.x.total_cmp(&right.x));
            for pair in horizontal_bands.windows(2) {
                let [(_, left), (right_kind, right)] = pair else {
                    unreachable!("windows(2) always yields two entries");
                };
                if overlaps(*left, *right) {
                    return Err(PresentedHitError::WindowGeometryMismatch {
                        window: info.window_id,
                        region: *right_kind,
                    });
                }
            }
            if let Some(matrix) = self
                .window_matrices
                .iter()
                .find(|matrix| matrix.window_id == info.window_id)
                && (matrix.pixel_bounds != regions.outer
                    || matrix.text_area_clip_rect() != regions.text_body)
            {
                return Err(PresentedHitError::WindowGeometryMismatch {
                    window: info.window_id,
                    region: PresentedRegionKind::TextBody,
                });
            }
            for kind in [
                PresentedRegionKind::TextBody,
                PresentedRegionKind::LeftMargin,
                PresentedRegionKind::RightMargin,
                PresentedRegionKind::LeftFringe,
                PresentedRegionKind::RightFringe,
                PresentedRegionKind::LeftScrollBar,
                PresentedRegionKind::RightScrollBar,
                PresentedRegionKind::HorizontalScrollBar,
                PresentedRegionKind::TabLine,
                PresentedRegionKind::HeaderLine,
                PresentedRegionKind::ModeLine,
                PresentedRegionKind::RightDivider,
                PresentedRegionKind::BottomDivider,
            ] {
                let Some(expected) = expected_bounds(info.window_id, kind)? else {
                    continue;
                };
                let mut matching = self.presented_hit_index.regions().iter().filter(|region| {
                    region.window() == Some(info.window_id) && region.kind() == kind
                });
                if matching.next().map(|region| region.bounds()) != Some(expected)
                    || matching.next().is_some()
                {
                    return Err(PresentedHitError::WindowGeometryMismatch {
                        window: info.window_id,
                        region: kind,
                    });
                }
            }
        }

        for region in self
            .presented_hit_index
            .regions()
            .iter()
            .filter(|region| region.window().is_some())
        {
            let window = region.window().expect("filtered window region");
            if expected_bounds(window, region.kind())? != Some(region.bounds()) {
                return Err(PresentedHitError::WindowGeometryMismatch {
                    window,
                    region: region.kind(),
                });
            }
        }

        for (index, handle) in self
            .presented_hit_index
            .resize_handles()
            .iter()
            .copied()
            .enumerate()
        {
            let kind = handle.axis().region_kind();
            let mismatch = || PresentedHitError::WindowGeometryMismatch {
                window: handle.window(),
                region: kind,
            };
            let Some(info) = self
                .window_infos
                .iter()
                .find(|info| info.window_id == handle.window())
            else {
                return Err(mismatch());
            };
            let PresentedWindowGeometry::Complete { regions, .. } = info.geometry else {
                return Err(mismatch());
            };
            const EDGE_EPSILON: f32 = 0.01;
            let bounds = handle.bounds();
            let outer = regions.outer;
            let contained = bounds.x() + EDGE_EPSILON >= outer.x
                && bounds.y() + EDGE_EPSILON >= outer.y
                && bounds.x() + bounds.width() <= outer.right() + EDGE_EPSILON
                && bounds.y() + bounds.height() <= outer.bottom() + EDGE_EPSILON;
            let attached_to_resized_edge = match (handle.axis(), handle.edge()) {
                (crate::PresentedResizeAxis::Horizontal, crate::PresentedResizeEdge::Leading) => {
                    (bounds.x() - outer.x).abs() <= EDGE_EPSILON
                }
                (crate::PresentedResizeAxis::Horizontal, crate::PresentedResizeEdge::Trailing) => {
                    (bounds.x() + bounds.width() - outer.right()).abs() <= EDGE_EPSILON
                }
                (crate::PresentedResizeAxis::Vertical, crate::PresentedResizeEdge::Leading) => {
                    (bounds.y() - outer.y).abs() <= EDGE_EPSILON
                }
                (crate::PresentedResizeAxis::Vertical, crate::PresentedResizeEdge::Trailing) => {
                    (bounds.y() + bounds.height() - outer.bottom()).abs() <= EDGE_EPSILON
                }
            };
            let non_overlapping = !self
                .presented_hit_index
                .resize_handles()
                .iter()
                .take(index)
                .any(|previous| {
                    previous.window() == handle.window()
                        && previous.axis() == handle.axis()
                        && previous.edge() == handle.edge()
                        && previous.bounds().x() < bounds.x() + bounds.width()
                        && bounds.x() < previous.bounds().x() + previous.bounds().width()
                        && previous.bounds().y() < bounds.y() + bounds.height()
                        && bounds.y() < previous.bounds().y() + previous.bounds().height()
                });
            if !contained || !attached_to_resized_edge || !non_overlapping {
                return Err(mismatch());
            }
        }

        Ok(())
    }

    pub fn new(frame_cols: usize, frame_rows: usize, char_width: f32, char_height: f32) -> Self {
        Self {
            scroll_input_policy: crate::ScrollInputPolicy::default(),
            ns_settings: crate::NsSettings::default(),
            ns_settings_revision: crate::NsSettingsRevision::UNORDERED,
            webview_key_policy: crate::WebViewKeyPolicy::default(),
            scroll_coverage: Vec::new(),
            prepared_scroll_admissions: Vec::new(),
            scroll_coverage_renewals: Vec::new(),
            input_checkpoint: Vec::new(),
            presentation_id: PresentationId::default(),
            origin: crate::presentation_origin::PresentationOrigin::Ordinary,
            frame_placement: crate::presented_frame::PresentedFramePlacement::default(),
            presented_pointer_source: crate::PresentedPointerSourceMap::empty(),
            presented_hit_index: crate::PresentedHitIndex::default(),
            window_matrices: Vec::new(),
            frame_chrome: FrameChrome::default(),
            frame_cols,
            frame_rows,
            frame_pixel_width: frame_cols as f32 * char_width,
            frame_pixel_height: frame_rows as f32 * char_height,
            char_width,
            char_height,
            font_pixel_size: char_height,
            background: Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
            faces: HashMap::default(),
            font_catalog_generation: crate::font::FontCatalogGeneration::default(),
            desktop_font_render_options: None,
            fonts: crate::font::ResolvedFontTable::default(),
            char_fonts: crate::font::CharFontTable::default(),
            shaped_clusters: crate::font::ShapedClusterTable::default(),
            undecorated: false,
            border_width: 0.0,
            border_color: Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
            outer_border_width: 0.0,
            outer_border_color: Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
            background_alpha: 1.0,
            backdrop_blur: crate::backdrop_blur::FrameBackdropBlurOverride::Inherit,
            frame_alpha: [-1.0; 2],
            no_accept_focus: false,
            window_infos: Vec::new(),
            transition_hints: Vec::new(),
            backgrounds: Vec::new(),
            face_fills: Vec::new(),
            fringe_backgrounds: Vec::new(),
            borders: Vec::new(),
            cursors: Vec::new(),
            cursor_effects_by_window: HashMap::default(),
            scroll_bars: Vec::new(),
            phys_cursor: None,
            cursor_window_face: None,
            fringe_bitmaps: HashMap::default(),
        }
    }

    /// Return one window's exact accepted cursor presentation, independent of
    /// whether that window is active or inactive.
    ///
    /// Active/inactive is a transport choice in this state (`phys_cursor` vs
    /// `cursors`), not a placement choice. Incremental redisplay consumes this
    /// unified view so both roles retain identical semantic and pixel geometry.
    pub fn presented_cursor_for_window(&self, window_id: DisplayWindowId) -> Option<PhysCursor> {
        if let Some(cursor) = self
            .phys_cursor
            .as_ref()
            .filter(|cursor| cursor.window_id == window_id)
        {
            return Some(cursor.clone());
        }
        self.cursors.iter().find_map(|cursor| match cursor.role {
            CursorItemRole::WindowCaret { charpos } if cursor.window_id == window_id => {
                Some(PhysCursor {
                    window_id: cursor.window_id,
                    charpos,
                    row: cursor.slot_id.row as usize,
                    col: cursor.slot_id.col,
                    slot_id: cursor.slot_id,
                    x: cursor.x,
                    y: cursor.y,
                    width: cursor.width,
                    height: cursor.height,
                    ascent: cursor.ascent,
                    style: cursor.style,
                    color: cursor.color,
                    cursor_fg: cursor.cursor_fg,
                    anchor: cursor.anchor,
                })
            }
            CursorItemRole::WindowCaret { .. } | CursorItemRole::Decorative => None,
        })
    }

    /// Create a `FrameDisplayState` from an existing `FrameGlyphBuffer`.
    ///
    /// Copies transport metadata and the remaining non-row primitives
    /// (backgrounds, borders, cursors, and scroll bars). Row-owned glyphs are
    /// intentionally not reconstructed from their lossy flat projection.
    pub fn from_frame_glyph_buffer(buf: &FrameGlyphBuffer) -> Self {
        let frame_cols = (buf.width / buf.char_width.max(1.0)) as usize;
        let frame_rows = (buf.height / buf.char_height.max(1.0)) as usize;
        let mut state = Self::new(frame_cols, frame_rows, buf.char_width, buf.char_height);
        state.presentation_id = buf.presentation_id;
        state.scroll_input_policy = buf.scroll_input_policy;
        state.ns_settings = buf.ns_settings;
        state.ns_settings_revision = buf.ns_settings_revision;
        state.webview_key_policy = buf.webview_key_policy;
        state.frame_placement = buf.frame_placement;
        state.presented_hit_index = buf.presented_hit_index().clone();
        state.frame_pixel_width = buf.width;
        state.frame_pixel_height = buf.height;
        state.font_pixel_size = buf.font_pixel_size;
        state.background = buf.background;
        state.undecorated = buf.undecorated;
        state.border_width = buf.border_width;
        state.border_color = buf.border_color;
        state.outer_border_width = buf.outer_border_width;
        state.outer_border_color = buf.outer_border_color;
        state.background_alpha = buf.background_alpha;
        state.backdrop_blur = buf.backdrop_blur;
        state.frame_alpha = buf.frame_alpha;
        state.no_accept_focus = buf.no_accept_focus;
        state.faces = buf.faces.clone();
        state.font_catalog_generation = buf.font_catalog_generation;
        state.desktop_font_render_options = buf.desktop_font_render_options;
        state.fonts = buf.fonts.clone();
        state.char_fonts = buf.char_fonts.clone();
        state.shaped_clusters = buf.shaped_clusters.clone();
        state.window_infos = buf.window_infos.clone();
        state.frame_chrome = buf.frame_chrome.clone();
        // Reconstruct the layout-internal phys_cursor from the unified list's
        // active entry; charpos isn't carried on WindowCursor so default to 0.
        state.phys_cursor = buf.active_cursor().map(|c| PhysCursor {
            window_id: c.window_id,
            charpos: 0,
            row: c.slot_id.row as usize,
            col: c.slot_id.col,
            slot_id: c.slot_id,
            x: c.x,
            y: c.y,
            width: c.width,
            height: c.height,
            ascent: c.ascent,
            style: c.style,
            color: c.color,
            cursor_fg: c.cursor_fg,
            anchor: c.placement.as_ref().map(CursorPlacement::anchor),
        });
        state.cursor_effects_by_window = buf.cursor_effects_by_window.clone();
        state.cursor_window_face = buf.cursor_window_face;
        state.fringe_bitmaps = buf.fringe_bitmaps.clone();
        state.transition_hints = buf.transition_hints.clone();
        // Render buffers do not retain buffer-position semantics. Non-active
        // entries therefore round-trip as paint-only cursors; the active entry
        // is reconstructed into `phys_cursor` above.
        state.cursors.extend(
            buf.window_cursors
                .iter()
                .filter(|cursor| !cursor.active)
                .map(|cursor| CursorItem {
                    window_id: cursor.window_id,
                    role: CursorItemRole::Decorative,
                    slot_id: cursor.slot_id,
                    x: cursor.x,
                    y: cursor.y,
                    width: cursor.width,
                    height: cursor.height,
                    style: cursor.style,
                    color: cursor.color,
                    cursor_fg: cursor.cursor_fg,
                    ascent: cursor.ascent,
                    clip_window_id: cursor.clip_window_id,
                    anchor: cursor.placement.as_ref().map(CursorPlacement::anchor),
                }),
        );

        // Decompose only primitives that are not owned by a glyph row.
        for glyph in &buf.glyphs {
            match glyph {
                FrameGlyph::Background { bounds, color } => {
                    state.backgrounds.push(BackgroundItem {
                        bounds: *bounds,
                        color: *color,
                    });
                }
                FrameGlyph::Border {
                    window_id,
                    x,
                    y,
                    width,
                    height,
                    color,
                    ..
                } => {
                    state.borders.push(BorderItem {
                        window_id: *window_id,
                        x: *x,
                        y: *y,
                        width: *width,
                        height: *height,
                        color: *color,
                    });
                }
                FrameGlyph::Image { .. }
                | FrameGlyph::Video { .. }
                | FrameGlyph::Xwidget { .. }
                | FrameGlyph::Surface { .. } => {}
                FrameGlyph::ScrollBar {
                    window_id,
                    row_role,
                    clip_rect,
                    horizontal,
                    x,
                    y,
                    width,
                    height,
                    position,
                    portion,
                    whole,
                    thumb_start,
                    thumb_size,
                    track_color,
                    thumb_color,
                } => {
                    state.scroll_bars.push(ScrollBarItem {
                        window_id: *window_id,
                        row_role: *row_role,
                        clip_rect: *clip_rect,
                        horizontal: *horizontal,
                        x: *x,
                        y: *y,
                        width: *width,
                        height: *height,
                        position: *position,
                        portion: *portion,
                        whole: *whole,
                        thumb_start: *thumb_start,
                        thumb_size: *thumb_size,
                        track_color: *track_color,
                        thumb_color: *thumb_color,
                    });
                }
                // Char, Stretch, Terminal — grid content, not decomposed here
                _ => {}
            }
        }

        state
    }

    /// Admit coverage once for this publication's inputs, retaining one
    /// outcome per window and retiring older publications. Mutating coverage
    /// or frame resources causes admission to run again, including recovery
    /// from a previously rejected surface.
    pub fn prepare_scroll_coverage(
        &mut self,
        coverage: std::sync::Arc<crate::scroll_coverage::ScrollCoverage>,
    ) -> Option<std::sync::Arc<crate::scroll_coverage::ScrollSurface>> {
        let presentation = self.presentation_id;
        self.prepared_scroll_admissions
            .retain(|cached| cached.presentation() == presentation);
        if let Some(cached) = self
            .prepared_scroll_admissions
            .iter()
            .find(|cached| cached.matches(&coverage, self))
        {
            return cached.surface();
        }
        let window = coverage.content.window_id;
        let admission = crate::scroll_coverage::ScrollCoverageAdmission::prepare(coverage, self);
        let surface = admission.surface();
        self.prepared_scroll_admissions
            .retain(|cached| cached.window() != window);
        self.prepared_scroll_admissions.push(admission);
        surface
    }

    #[cfg(test)]
    pub(crate) fn prepared_scroll_admission_count(&self) -> usize {
        self.prepared_scroll_admissions.len()
    }

    #[allow(clippy::too_many_arguments)]
    fn materialized_cursor_placement_for(
        &self,
        window_id: DisplayWindowId,
        layout_row: usize,
        charpos: usize,
        slot_id: DisplaySlotId,
        layout_anchor: Option<CursorAnchor>,
        style: CursorStyle,
        rect: Rect,
        ascent: f32,
    ) -> Option<CursorPlacement> {
        if slot_id.window_id != window_id || slot_id.row as usize != layout_row {
            // A corrupt/mismatched cursor pair must keep the legacy diagnostic
            // path rather than sealing contradictory cursor identity.
            return None;
        }
        let entry = self
            .window_matrices
            .iter()
            .find(|entry| entry.window_id == window_id)?;
        let row_index = RowIndex::new(slot_id.row);
        let glyph_row = entry.matrix.rows.get(slot_id.row as usize)?;
        let plan = match RowSlotPlan::try_new(glyph_row, window_id, row_index) {
            Ok(plan) => plan,
            Err(error) => {
                tracing::warn!(
                    %error,
                    window_id = window_id.get(),
                    row = slot_id.row,
                    "cursor row slot columns overflow; using saturated columns"
                );
                RowSlotPlan::saturating(glyph_row, window_id, row_index).0
            }
        };
        let col = VisualCol::new(slot_id.col);
        let anchor = match layout_anchor {
            Some(anchor) => anchor,
            None => match plan
                .content_cell_at_col(col)
                .and_then(|cell| plan.content_anchor(cell))
            {
                Some(anchor) => anchor,
                None => plan.boundary_anchor(col),
            },
        };
        let output_col =
            CursorOutputCol::new(col.get().saturating_sub(plan.left_margin_cols().get()));
        let display_col = CursorDisplayCol::new(col.get());
        plan.place_cursor(
            charpos,
            anchor,
            output_col,
            display_col,
            style,
            rect,
            ascent,
        )
    }

    /// Convert this `FrameDisplayState` into a `FrameGlyphBuffer`.
    ///
    /// Materializes the `GlyphMatrix` grid into pixel-positioned
    /// `FrameGlyph` entries and appends all non-grid items (backgrounds,
    /// Lower-bound estimate of the number of [`FrameGlyph`]s that
    /// [`Self::materialize_with_media`] will push, used to pre-size
    /// `FrameGlyphBuffer::glyphs` in one allocation instead of growing
    /// repeatedly on every frame.
    fn estimated_materialized_glyph_count(&self) -> usize {
        let mut count = self.backgrounds.len()
            + self.face_fills.len()
            + self.fringe_backgrounds.len()
            + self.borders.len()
            + self.scroll_bars.len();
        for band in self.frame_chrome.bands() {
            if let FrameChromeContent::DisplayRow(content) = band.content() {
                let row = content.row();
                if row.enabled {
                    count += row.glyphs.iter().map(Vec::len).sum::<usize>() + 1;
                }
            }
        }
        for entry in &self.window_matrices {
            for row in &entry.matrix.rows {
                if row.enabled {
                    count += row.glyphs.iter().map(Vec::len).sum::<usize>()
                        + usize::from(row.left_fringe_bitmap.is_some())
                        + usize::from(row.overlay_arrow_bitmap.is_some())
                        + usize::from(row.right_fringe_bitmap.is_some())
                        + usize::from(row.role.is_chrome());
                }
            }
        }
        count
    }

    /// borders, cursors, etc.).
    pub fn materialize(&self) -> FrameGlyphBuffer {
        self.materialize_with_media().0
    }

    /// Materialize this frame display state into a flat [`FrameGlyphBuffer`]
    /// together with its [`FrameMediaInventory`] collected in the same pass.
    pub fn materialize_with_media(&self) -> (FrameGlyphBuffer, super::FrameMediaInventory) {
        #[cfg(debug_assertions)]
        MATERIALIZE_CALL_COUNT.with(|count| count.set(count.get() + 1));
        let mut buf = FrameGlyphBuffer::with_size(self.frame_pixel_width, self.frame_pixel_height);
        buf.glyphs
            .reserve(self.estimated_materialized_glyph_count());
        let mut media = super::FrameMediaInventory::default();
        buf.presentation_id = self.presentation_id;
        buf.scroll_input_policy = self.scroll_input_policy;
        buf.ns_settings = self.ns_settings;
        buf.ns_settings_revision = self.ns_settings_revision;
        buf.webview_key_policy = self.webview_key_policy;
        buf.input_checkpoint = self.input_checkpoint.clone();
        buf.scroll_surfaces = self
            .scroll_coverage
            .iter()
            .filter_map(|coverage| {
                match self
                    .prepared_scroll_admissions
                    .iter()
                    .find(|cached| cached.matches(coverage, self))
                {
                    Some(admission) => admission.surface(),
                    None => coverage.materialize(self),
                }
            })
            .collect();
        buf.scroll_coverage_renewals = self.scroll_coverage_renewals.clone();
        buf.frame_placement = self.frame_placement;
        buf.origin = self.origin;
        buf.char_width = self.char_width;
        buf.char_height = self.char_height;
        buf.font_pixel_size = self.font_pixel_size;
        buf.background = self.background;
        buf.undecorated = self.undecorated;
        buf.border_width = self.border_width;
        buf.border_color = self.border_color;
        buf.outer_border_width = self.outer_border_width;
        buf.outer_border_color = self.outer_border_color;
        buf.background_alpha = self.background_alpha;
        buf.backdrop_blur = self.backdrop_blur;
        buf.frame_alpha = self.frame_alpha;
        buf.no_accept_focus = self.no_accept_focus;

        // Copy faces
        for (id, face) in &self.faces {
            buf.faces.insert(*id, face.clone());
        }

        buf.font_catalog_generation = self.font_catalog_generation;
        buf.desktop_font_render_options = self.desktop_font_render_options;
        // Copy resolved fonts
        for (id, font) in &self.fonts {
            buf.fonts.insert(*id, font.clone());
        }
        buf.char_fonts = self.char_fonts.clone();
        buf.shaped_clusters = self.shaped_clusters.clone();

        // Copy window_infos
        for info in &self.window_infos {
            buf.window_infos.push(info.clone());
        }

        // Copy fringe bitmaps (the bits referenced by each row's fringe info).
        buf.fringe_bitmaps = self.fringe_bitmaps.clone();

        // --- Grid conversion ---

        // Copy transition hints
        buf.transition_hints = self.transition_hints.clone();
        buf.frame_chrome = self.frame_chrome.clone();

        // --- Materialize all glyphs in canonical row/overlay order ---
        self.for_each_glyph(|g| {
            media.record_glyph(&g);
            buf.glyphs.push(g);
        });

        // --- Materialize cursors ---
        // These are non-active cursor presentations. Their typed role remains
        // available to layout retention, while the selected window's active
        // cursor is pushed by set_phys_cursor below. These write to
        // `buf.window_cursors`, not `buf.glyphs`, so the glyph order produced
        // above is preserved.
        for cursor in &self.cursors {
            let fallback = (cursor.x, cursor.y, cursor.width, cursor.height);
            let (x, y, width, height) =
                buf.cursor_draw_rect(cursor.slot_id, cursor.style, cursor.ascent, fallback);
            let resolved_rect = Rect::new(x, y, width, height);
            let placement = self.materialized_cursor_placement_for(
                cursor.window_id,
                cursor.slot_id.row as usize,
                cursor.role.window_caret_charpos().unwrap_or(0),
                cursor.slot_id,
                cursor.anchor,
                cursor.style,
                resolved_rect,
                cursor.ascent,
            );
            let (x, y, width, height) =
                placement
                    .as_ref()
                    .map_or((x, y, width, height), |placement| {
                        let rect = placement.rect();
                        (rect.x, rect.y, rect.width, rect.height)
                    });
            buf.window_cursors.push(WindowCursor {
                window_id: cursor.window_id,
                slot_id: cursor.slot_id,
                x,
                y,
                width,
                height,
                style: cursor.style,
                color: cursor.color,
                cursor_fg: cursor.cursor_fg,
                // Carry the real ascent so `cursor_draw_rect` places the cursor
                // top at `baseline - ascent`; a hardcoded 0 dropped a
                // non-selected window's cursor one text row too low.
                ascent: cursor.ascent,
                active: false,
                clip_window_id: cursor.clip_window_id,
                placement,
            });
        }
        buf.cursor_effects_by_window = self.cursor_effects_by_window.clone();
        buf.cursor_window_face = self.cursor_window_face;

        if let Some(cursor) = self.phys_cursor.clone() {
            let fallback = (cursor.x, cursor.y, cursor.width, cursor.height);
            let (x, y, width, height) =
                buf.cursor_draw_rect(cursor.slot_id, cursor.style, cursor.ascent, fallback);
            let placement = self.materialized_cursor_placement_for(
                cursor.window_id,
                cursor.row,
                cursor.charpos,
                cursor.slot_id,
                cursor.anchor,
                cursor.style,
                Rect::new(x, y, width, height),
                cursor.ascent,
            );
            if let Some(placement) = placement {
                buf.set_phys_cursor_with_placement(cursor, placement);
            } else {
                buf.set_phys_cursor(cursor);
            }
        }

        if !self.presented_pointer_source.is_empty() {
            buf.install_presented_pointer_source_map(&self.presented_pointer_source)
                .expect("FrameDisplayState pointer map must match its materialized primitives");
        }
        if !self.presented_hit_index.is_empty() {
            self.validate_spatial_projections()
                .expect("FrameDisplayState spatial projections must share canonical geometry");
        }
        let hit_index = if self.presented_hit_index.is_empty()
            && self.presented_hit_index.presentation() != self.presentation_id
        {
            crate::PresentedHitIndex::empty(self.presentation_id)
        } else {
            self.presented_hit_index.clone()
        };
        buf.install_presented_hit_index(hit_index)
            .expect("FrameDisplayState hit index must match its presentation");

        (buf, media)
    }

    /// Visit every `FrameGlyph` this state materializes, in the canonical
    /// `materialize()` order, calling `push` for each.
    ///
    /// This is the glyph-production half of [`Self::materialize`], factored out
    /// so callers can iterate the matrix directly without building the flat
    /// `Vec<FrameGlyph>`. It emits, in order: backgrounds, frame-chrome grid
    /// rows, window-matrix grid rows, borders, and scroll bars. Images, videos,
    /// and xwidgets are emitted by their owning rows. It does NOT emit cursors
    /// or write any `FrameGlyphBuffer` metadata.
    pub fn for_each_glyph(&self, mut push: impl FnMut(FrameGlyph)) {
        // --- Materialize backgrounds ---
        for bg in &self.backgrounds {
            push(FrameGlyph::Background {
                bounds: bg.bounds,
                color: bg.color,
            });
        }
        for fill in &self.face_fills {
            let face_data = self.resolve_face_for_materialize(fill.face_id);
            // A face fill is non-grid window background, not a displayed
            // stretch glyph.  Giving it a pixel-derived DisplaySlotId places
            // frame-space geometry in the same identity namespace as the
            // window-local glyph matrix and can collide with a real glyph
            // (for example a completion candidate at row 7, column 0).
            // TTY materialization still consumes FaceFillItem directly and
            // therefore retains its face-aware terminal semantics.
            push(FrameGlyph::Background {
                bounds: fill.bounds,
                color: face_data.bg,
            });
        }
        // Fringe column backgrounds sit above the full-window background and
        // face fills, and below per-row fringe bitmaps, text, borders, and
        // scroll bars — matching GNU `draw_window_fringes` (src/fringe.c).
        for bg in &self.fringe_backgrounds {
            push(FrameGlyph::Background {
                bounds: bg.bounds,
                color: bg.color,
            });
        }

        // --- Materialize grid content -> pixel-positioned Char/Stretch glyphs ---
        for band in self.frame_chrome.bands() {
            let FrameChromeContent::DisplayRow(content) = band.content() else {
                continue;
            };
            let bounds = band.bounds().raw();
            let row_index = band.canonical_row(self.char_height);
            self.for_each_grid_row_glyph(
                DisplayWindowId::new(0),
                row_index,
                content.row(),
                bounds,
                GlyphRowAreaLayout::unpartitioned(bounds, bounds),
                self.char_width,
                self.char_height,
                &mut push,
            );
        }
        for entry in &self.window_matrices {
            for (row_idx, glyph_row) in entry.matrix.rows.iter().enumerate() {
                self.for_each_window_row_glyph(entry, row_idx, glyph_row, &mut push);
            }
        }

        // --- Materialize left/right fringe bitmaps ---
        //
        // Buffer-text rows carry the fringe bitmaps: truncation / continuation
        // arrows (GNU draw_window_fringes), the empty-line `~`, and magit
        // section-heading fold arrows. Both fringes are emitted; each column is
        // clamped to the scroll-bar edge below so a right-side bar can't hide
        // the right-fringe arrows.
        for entry in &self.window_matrices {
            let window_id = entry.window_id;
            let text_area_clip = entry.text_area_clip_rect();

            // Horizontal fringe geometry is constant per window, so resolve it
            // once. GNU (`fringe.c` draw_fringe_bitmap_1) positions fringe
            // bitmaps against `window_box_left/right(TEXT_AREA)` and keeps the
            // vertical scroll bar OUTSIDE the fringe — the fringe is exactly the
            // gap between the text area and the bar (WINDOW_*_FRINGE_WIDTH).
            // If the column instead ran to the window edge it swallowed the
            // scroll-bar column, and centering the arrow inside that wide span
            // dropped it behind the (opaque, later-drawn) bar — so a right-side
            // scroll bar hid EVERY truncation / continuation arrow (the left
            // fringe rendered only because it had no bar over it). Clamp each
            // fringe column to the scroll-bar edge so the arrow stays in the
            // real fringe, adjacent to the text.
            let window_left = entry.pixel_bounds.x;
            let window_right = entry.pixel_bounds.x + entry.pixel_bounds.width;
            let text_left = entry.text_pixel_bounds.x;
            let text_right = entry.text_pixel_bounds.x + entry.text_pixel_bounds.width;
            let mut left_fringe_start = window_left;
            let mut right_fringe_end = window_right;
            for sb in &self.scroll_bars {
                if sb.window_id != window_id || sb.horizontal {
                    continue;
                }
                // A bar left of the text bounds the left fringe on its left; a
                // bar right of the text bounds the right fringe on its right.
                if sb.x + sb.width <= text_left {
                    left_fringe_start = left_fringe_start.max(sb.x + sb.width);
                }
                if sb.x >= text_right {
                    right_fringe_end = right_fringe_end.min(sb.x);
                }
            }
            let left_fringe_x = left_fringe_start;
            let left_fringe_width = (text_left - left_fringe_start).max(0.0);
            let right_fringe_x = text_right;
            let right_fringe_width = (right_fringe_end - text_right).max(0.0);

            for (row_idx, glyph_row) in entry.matrix.rows.iter().enumerate() {
                if !glyph_row.enabled {
                    continue;
                }
                if glyph_row.left_fringe_bitmap.is_none()
                    && glyph_row.right_fringe_bitmap.is_none()
                    && glyph_row.overlay_arrow_bitmap.is_none()
                {
                    continue;
                }
                let row_bounds = entry.row_pixel_bounds(glyph_row.role);
                let y = if glyph_row.height_px > 0.0 {
                    row_bounds.y + glyph_row.pixel_y
                } else {
                    row_bounds.y + row_idx as f32 * self.char_height
                };
                let height = if glyph_row.height_px > 0.0 {
                    glyph_row.height_px
                } else {
                    self.char_height
                };
                // Empty-line / truncation fringe bitmaps ride buffer-text rows,
                // so a vscroll clips them to the same VERTICAL band as the body
                // glyphs — but the fringe lives in the fringe column, so keep the
                // full window HORIZONTAL extent. With no chrome rows this
                // reproduces the historical `Some(pixel_bounds)`.
                let clip_rect = if glyph_row.role == GlyphRowRole::Text {
                    Some(Rect::new(
                        entry.pixel_bounds.x,
                        text_area_clip.y,
                        entry.pixel_bounds.width,
                        text_area_clip.height,
                    ))
                } else {
                    Some(entry.pixel_bounds)
                };

                if let Some(info) = glyph_row.left_fringe_bitmap {
                    push(FrameGlyph::FringeBitmap {
                        window_id,
                        row_role: glyph_row.role,
                        clip_rect,
                        x: left_fringe_x,
                        y,
                        width: left_fringe_width,
                        height,
                        bitmap_index: info.bitmap_index,
                        face_id: info.face_id,
                        side: FringeSide::Left,
                        kind: FringeBitmapKind::RowBitmap,
                    });
                }
                // GNU draws the overlay arrow over the left fringe after the
                // row's own left bitmap, never instead of it (`src/fringe.c`
                // `draw_fringe_bitmap`), and as an overlay: set bits only, no
                // background (`draw_fringe_bitmap_1` with `overlay` set).
                if let Some(info) = glyph_row.overlay_arrow_bitmap {
                    push(FrameGlyph::FringeBitmap {
                        window_id,
                        row_role: glyph_row.role,
                        clip_rect,
                        x: left_fringe_x,
                        y,
                        width: left_fringe_width,
                        height,
                        bitmap_index: info.bitmap_index,
                        face_id: info.face_id,
                        side: FringeSide::Left,
                        kind: FringeBitmapKind::Overlay,
                    });
                }
                if let Some(info) = glyph_row.right_fringe_bitmap {
                    push(FrameGlyph::FringeBitmap {
                        window_id,
                        row_role: glyph_row.role,
                        clip_rect,
                        x: right_fringe_x,
                        y,
                        width: right_fringe_width,
                        height,
                        bitmap_index: info.bitmap_index,
                        face_id: info.face_id,
                        side: FringeSide::Right,
                        kind: FringeBitmapKind::RowBitmap,
                    });
                }
            }
        }

        // --- Materialize borders ---
        for border in &self.borders {
            push(FrameGlyph::Border {
                window_id: border.window_id,
                row_role: GlyphRowRole::Text,
                clip_rect: None,
                x: border.x,
                y: border.y,
                width: border.width,
                height: border.height,
                color: border.color,
            });
        }

        // --- Materialize scroll bars ---
        for sb in &self.scroll_bars {
            push(FrameGlyph::ScrollBar {
                window_id: sb.window_id,
                row_role: sb.row_role,
                clip_rect: sb.clip_rect,
                horizontal: sb.horizontal,
                x: sb.x,
                y: sb.y,
                width: sb.width,
                height: sb.height,
                position: sb.position,
                portion: sb.portion,
                whole: sb.whole,
                thumb_start: sb.thumb_start,
                thumb_size: sb.thumb_size,
                track_color: sb.track_color,
                thumb_color: sb.thumb_color,
            });
        }
    }

    /// The glyphs [`Self::for_each_glyph`] materializes for the window-matrix
    /// rows ACCEPT keeps, and nothing else, in the same order and with the
    /// same geometry (the same per-row code runs).
    pub fn for_each_window_matrix_row_glyph(
        &self,
        mut accept: impl FnMut(&WindowMatrixEntry, usize, &GlyphRow) -> bool,
        mut push: impl FnMut(FrameGlyph),
    ) {
        for entry in &self.window_matrices {
            for (row_idx, glyph_row) in entry.matrix.rows.iter().enumerate() {
                if accept(entry, row_idx, glyph_row) {
                    self.for_each_window_row_glyph(entry, row_idx, glyph_row, &mut push);
                }
            }
        }
    }

    /// The glyphs [`Self::for_each_window_matrix_row_materialized_glyph`]
    /// materializes for the window-matrix rows ACCEPT keeps, streamed to PUSH
    /// without the per-row staging buffer.
    ///
    /// The order and every glyph's geometry match
    /// [`Self::for_each_window_matrix_row_glyph`] and the corresponding part
    /// of [`Self::for_each_glyph`].  The legacy chrome tail completion is not
    /// applied: it only rewrites one already-produced glyph's vertical box
    /// edges, and the synthetic tail fill glyph is not produced.
    pub fn for_each_window_matrix_row_materialized_glyph(
        &self,
        mut accept: impl FnMut(&WindowMatrixEntry, usize, &GlyphRow) -> bool,
        mut push: impl FnMut(FrameGlyph, &Glyph, &GlyphRow),
    ) {
        for entry in &self.window_matrices {
            for (row_idx, glyph_row) in entry.matrix.rows.iter().enumerate() {
                if accept(entry, row_idx, glyph_row) {
                    let (row_bounds, area_layout, char_w) =
                        self.window_row_materialization_inputs(entry, glyph_row);
                    let _ = self.walk_grid_row_glyphs(
                        entry.window_id,
                        row_idx as u32,
                        glyph_row,
                        row_bounds,
                        area_layout,
                        char_w,
                        self.char_height,
                        &mut push,
                    );
                }
            }
        }
    }

    /// One window-matrix row of [`Self::for_each_glyph`].
    fn for_each_window_row_glyph(
        &self,
        entry: &WindowMatrixEntry,
        row_idx: usize,
        glyph_row: &GlyphRow,
        push: &mut impl FnMut(FrameGlyph),
    ) {
        let (row_bounds, area_layout, char_w) =
            self.window_row_materialization_inputs(entry, glyph_row);
        self.for_each_grid_row_glyph(
            entry.window_id,
            row_idx as u32,
            glyph_row,
            row_bounds,
            area_layout,
            char_w,
            self.char_height,
            push,
        );
    }

    /// Body (`Text`) rows clip to the text-area band so a vscroll's
    /// top-clipped first row / exposed bottom row do not bleed over the
    /// header/tab-line or mode-line; chrome rows keep the window bounds.
    fn window_row_materialization_inputs(
        &self,
        entry: &WindowMatrixEntry,
        glyph_row: &GlyphRow,
    ) -> (Rect, GlyphRowAreaLayout, f32) {
        let row_bounds = entry.row_pixel_bounds(glyph_row.role);
        let area_layout = self.glyph_row_area_layout(entry, glyph_row);
        let char_w = if entry.matrix.ncols > 0 {
            row_bounds.width / entry.matrix.ncols as f32
        } else {
            self.char_width
        };
        (row_bounds, area_layout, char_w)
    }

    /// Resolve face attributes for grid materialization.
    ///
    /// Returns a helper struct with the resolved colors, font properties, and
    /// decoration flags needed by `FrameGlyph::Char` and `FrameGlyph::Stretch`.
    fn resolve_face_for_materialize(&self, face_id: FaceId) -> MaterializedFaceData {
        if let Some(face) = self.faces.get(&face_id) {
            MaterializedFaceData {
                fg: face.foreground,
                bg: face.background,
                font_ascent: face.font_ascent.max(0) as f32,
                font_weight: face.font_weight,
                italic: face.attributes.contains(FaceAttributes::ITALIC),
                font_size: face.font_size,
                underline: face.underline_style,
                underline_color: face.underline_color,
                strike_through: face.attributes.contains(FaceAttributes::STRIKE_THROUGH),
                strike_through_color: face.strike_through_color,
                overline: face.attributes.contains(FaceAttributes::OVERLINE),
                overline_color: face.overline_color,
                overstrike: false,
            }
        } else {
            MaterializedFaceData {
                fg: Color::new(1.0, 1.0, 1.0, 1.0),
                bg: self.background,
                font_ascent: 0.0,
                font_weight: 400,
                italic: false,
                font_size: self.font_pixel_size,
                underline: UnderlineStyle::None,
                underline_color: None,
                strike_through: false,
                strike_through_color: None,
                overline: false,
                overline_color: None,
                overstrike: false,
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    /// Walk one grid row's materialized glyphs in emission order.
    ///
    /// SINK receives each materialized glyph, its row glyph and its row.  The
    /// returned end state feeds the legacy chrome row completion in
    /// [`Self::for_each_grid_row_glyph`].
    fn walk_grid_row_glyphs(
        &self,
        window_id: DisplayWindowId,
        row_index: u32,
        glyph_row: &GlyphRow,
        pixel_bounds: Rect,
        area_layout: GlyphRowAreaLayout,
        char_w: f32,
        char_h: f32,
        sink: &mut impl FnMut(FrameGlyph, &Glyph, &GlyphRow),
    ) -> Option<GridRowWalkEnd> {
        if !glyph_row.enabled {
            return None;
        }
        let row_index_typed = RowIndex::new(row_index);
        let slot_plan = match RowSlotPlan::try_new(glyph_row, window_id, row_index_typed) {
            Ok(plan) => plan,
            Err(error) => {
                tracing::warn!(
                    %error,
                    window_id = window_id.get(),
                    row = row_index,
                    "row slot columns overflow; materializing representable prefix with saturated columns"
                );
                RowSlotPlan::saturating(glyph_row, window_id, row_index_typed).0
            }
        };

        let slots_overflowed = slot_plan.overflowed();
        let win_x = pixel_bounds.x;
        let win_y = pixel_bounds.y;
        let win_w = pixel_bounds.width;
        let row_cell = MaterializedRowCell::new(win_y, row_index, glyph_row, char_h);
        let y = row_cell.y;
        let row_height = row_cell.height;
        let row_role = glyph_row.role;
        let mut col = usize::from(glyph_row.start_col);
        let mut x_cursor = win_x + glyph_row.pixel_x.max(0.0);
        let mut current_geometry = GlyphAreaGeometry::new(pixel_bounds, pixel_bounds);
        let chrome_clip_rect = Some(intersect_rects(
            pixel_bounds,
            Rect::new(win_x, y, win_w, row_height),
        ));

        for area in GlyphArea::ALL {
            if let GlyphAreaPlacement::Structural(geometry) = area_layout.placement(area) {
                current_geometry = geometry;
                let bounds = geometry.bounds();
                x_cursor = bounds.x;
                if area == GlyphArea::Text {
                    // GNU's `reversed_p` applies only to TEXT_AREA. Marginal
                    // glyphs keep their own left-to-right structural origins.
                    x_cursor = TextRowGeometry::new(glyph_row, bounds, char_w).origin_x();
                }
            }
            let area_bounds = current_geometry.bounds();
            let clip_rect = Some(if row_role.is_chrome() {
                intersect_rects(
                    current_geometry.clip(),
                    Rect::new(area_bounds.x, y, area_bounds.width, row_height),
                )
            } else {
                current_geometry.clip()
            });
            let right_edge = area_bounds.right();
            let mut area_slots = slot_plan.cells_for_area(area);
            for glyph in &glyph_row.glyphs[area.index()] {
                if glyph.padding {
                    continue;
                }
                let fallback_width = match &glyph.glyph_type {
                    GlyphType::Stretch { width_cols } => *width_cols as f32 * char_w,
                    GlyphType::Image { .. }
                    | GlyphType::Video { .. }
                    | GlyphType::Xwidget { .. }
                    | GlyphType::Surface { .. }
                    | GlyphType::Glyphless { .. } => char_w,
                    GlyphType::AutomaticComposite { terminal, .. } => {
                        f32::from(terminal.width_cols) * char_w
                    }
                    GlyphType::Char { .. } | GlyphType::Composite { .. } => {
                        if glyph.wide {
                            char_w * 2.0
                        } else {
                            char_w
                        }
                    }
                };
                let glyph_width = if glyph.pixel_width > 0.0 {
                    glyph.pixel_width
                } else {
                    fallback_width
                };
                let x = x_cursor;
                if x >= right_edge {
                    break;
                }
                let materialized_width = glyph_width.min(right_edge - x).max(0.0);
                if materialized_width <= 0.0 {
                    break;
                }
                let Some(slot_cell) = area_slots.next() else {
                    break;
                };
                debug_assert!(
                    std::ptr::eq(slot_cell.glyph(), glyph),
                    "row slot plan and materialization walk the same glyphs"
                );
                let slot_id = slot_cell.slot_id();
                let glyph_role = slot_cell.role();

                match &glyph.glyph_type {
                    GlyphType::Char { ch } => {
                        let font_ascent =
                            self.resolve_face_for_materialize(glyph.face_id).font_ascent;
                        let row_ascent = if glyph_row.ascent_px > 0.0 {
                            glyph_row.ascent_px
                        } else if font_ascent > 0.0 {
                            font_ascent.min(row_height)
                        } else {
                            row_height
                        };
                        let cell = row_cell.rect(x, materialized_width);
                        let baseline = cell.y + row_ascent + glyph.vertical_offset_px;
                        sink(
                            FrameGlyph::Char {
                                window_id,
                                row_role,
                                clip_rect,
                                slot_id,
                                glyph_role,
                                bidi_level: glyph.bidi_level,
                                char: *ch,
                                composed: None,
                                x: cell.x,
                                y: cell.y,
                                baseline,
                                width: cell.width,
                                height: cell.height,
                                ascent: if font_ascent > 0.0 {
                                    font_ascent.min(row_height)
                                } else {
                                    row_ascent
                                },
                                face_id: glyph.face_id,
                                box_vertical_edges: glyph.box_vertical_edges,
                            },
                            glyph,
                            glyph_row,
                        );
                    }
                    GlyphType::Composite { text } | GlyphType::AutomaticComposite { text, .. } => {
                        let font_ascent =
                            self.resolve_face_for_materialize(glyph.face_id).font_ascent;
                        let row_ascent = if glyph_row.ascent_px > 0.0 {
                            glyph_row.ascent_px
                        } else if font_ascent > 0.0 {
                            font_ascent.min(row_height)
                        } else {
                            row_height
                        };
                        let cell = row_cell.rect(x, materialized_width);
                        let baseline = cell.y + row_ascent + glyph.vertical_offset_px;
                        sink(
                            FrameGlyph::Char {
                                window_id,
                                row_role,
                                clip_rect,
                                slot_id,
                                glyph_role,
                                bidi_level: glyph.bidi_level,
                                char: text.chars().next().unwrap_or(' '),
                                composed: Some(text.clone()),
                                x: cell.x,
                                y: cell.y,
                                baseline,
                                width: cell.width,
                                height: cell.height,
                                ascent: if font_ascent > 0.0 {
                                    font_ascent.min(row_height)
                                } else {
                                    row_ascent
                                },
                                face_id: glyph.face_id,
                                box_vertical_edges: glyph.box_vertical_edges,
                            },
                            glyph,
                            glyph_row,
                        );
                    }
                    GlyphType::Stretch { .. } => {
                        let face_data = self.resolve_face_for_materialize(glyph.face_id);
                        let cell = row_cell.rect(x, materialized_width);
                        sink(
                            FrameGlyph::Stretch {
                                window_id,
                                row_role,
                                clip_rect,
                                slot_id,
                                glyph_role,
                                bidi_level: glyph.bidi_level,
                                x: cell.x,
                                y: cell.y,
                                width: cell.width,
                                height: cell.height,
                                bg: face_data.bg,
                                face_id: glyph.face_id,
                                box_vertical_edges: glyph.box_vertical_edges,
                            },
                            glyph,
                            glyph_row,
                        );
                    }
                    GlyphType::Image {
                        image_id,
                        source_rect,
                        row_image,
                        presentation,
                        ..
                    } => {
                        let margins = glyph_row
                            .image(*row_image)
                            .map(|image| image.margins)
                            .unwrap_or_default();
                        let left_margin = margins.left();
                        let right_margin = margins.right();
                        let top_margin = margins.top();
                        let bottom_margin = margins.bottom();
                        let baseline = y + if glyph_row.ascent_px > 0.0 {
                            glyph_row.ascent_px
                        } else {
                            row_height
                        };
                        let layout_height = if glyph.pixel_height > 0.0 {
                            glyph.pixel_height
                        } else {
                            row_height
                        };
                        let layout_ascent = if glyph.pixel_ascent > 0.0 {
                            glyph.pixel_ascent
                        } else {
                            layout_height
                        };
                        let slot_y = baseline - layout_ascent + glyph.vertical_offset_px;
                        sink(
                            FrameGlyph::Image {
                                window_id,
                                row_role,
                                clip_rect,
                                slot_id: Some(slot_id),
                                image_id: ImageId::new(*image_id as u32),
                                source_rect: *source_rect,
                                slot_rect: Rect::new(x, slot_y, materialized_width, layout_height),
                                box_rect: Rect::new(x, y, materialized_width, row_height),
                                x: x + left_margin,
                                y: slot_y + top_margin,
                                width: (materialized_width - left_margin - right_margin).max(0.0),
                                height: (layout_height - top_margin - bottom_margin).max(0.0),
                                face_id: glyph.face_id,
                                box_vertical_edges: glyph.box_vertical_edges,
                                presentation: *presentation,
                            },
                            glyph,
                            glyph_row,
                        );
                    }
                    GlyphType::Video {
                        video_id,
                        opacity,
                        fit_window,
                        ..
                    } => {
                        let layout_height = if glyph.pixel_height > 0.0 {
                            glyph.pixel_height
                        } else {
                            row_height
                        };
                        let layout_ascent = if glyph.pixel_ascent > 0.0 {
                            glyph.pixel_ascent
                        } else {
                            layout_height
                        };
                        let baseline = y + if glyph_row.ascent_px > 0.0 {
                            glyph_row.ascent_px
                        } else {
                            row_height
                        };
                        sink(
                            FrameGlyph::Video {
                                fit_window: *fit_window,
                                window_id,
                                row_role,
                                clip_rect,
                                slot_id: Some(slot_id),
                                video_id: *video_id,
                                x,
                                y: baseline - layout_ascent + glyph.vertical_offset_px,
                                width: materialized_width,
                                height: layout_height,
                                opacity: *opacity,
                                face_id: glyph.face_id,
                                box_vertical_edges: glyph.box_vertical_edges,
                            },
                            glyph,
                            glyph_row,
                        );
                    }
                    GlyphType::Xwidget {
                        xwidget_id,
                        webview_id,
                        content,
                        ..
                    } => {
                        let layout_height = if glyph.pixel_height > 0.0 {
                            glyph.pixel_height
                        } else {
                            row_height
                        };
                        let layout_ascent = if glyph.pixel_ascent > 0.0 {
                            glyph.pixel_ascent
                        } else {
                            layout_height
                        };
                        let baseline = y + if glyph_row.ascent_px > 0.0 {
                            glyph_row.ascent_px
                        } else {
                            row_height
                        };
                        let origin = GeometryPoint::<FrameSpace, LogicalPixels>::from_px(
                            x,
                            baseline - layout_ascent + glyph.vertical_offset_px,
                        )
                        .expect("materialized xwidget origin is finite");
                        let clip = clip_rect.map(|clip| {
                            GeometryRect::<FrameSpace, LogicalPixels>::new(
                                clip.x,
                                clip.y,
                                clip.width,
                                clip.height,
                            )
                            .expect("materialized xwidget clip is valid")
                        });
                        // Unlike ordinary painted glyphs, an xwidget carries
                        // its visible text-area clip separately.  GNU keeps a
                        // narrow overflowing xwidget's whole glyph advance in
                        // truncating rows (`display_line`, src/xdisp.c) and
                        // clips only the native presentation
                        // (`x_draw_xwidget_glyph_string`, src/xwidget.c).
                        let layout_advance = XwidgetLayoutAdvance::new(Px(glyph_width))
                            .expect("a materialized xwidget has positive finite width");
                        sink(
                            FrameGlyph::Xwidget {
                                window_id,
                                row_role,
                                slot_id: Some(slot_id),
                                xwidget_id: *xwidget_id,
                                webview_id: *webview_id,
                                presentation: XwidgetPresentationGeometry::new(
                                    origin,
                                    *content,
                                    layout_advance,
                                    clip,
                                ),
                                face_id: glyph.face_id,
                                box_vertical_edges: glyph.box_vertical_edges,
                            },
                            glyph,
                            glyph_row,
                        );
                    }
                    GlyphType::Surface { surface_id, .. } => {
                        let layout_height = if glyph.pixel_height > 0.0 {
                            glyph.pixel_height
                        } else {
                            row_height
                        };
                        let layout_ascent = if glyph.pixel_ascent > 0.0 {
                            glyph.pixel_ascent
                        } else {
                            layout_height
                        };
                        let baseline = y + if glyph_row.ascent_px > 0.0 {
                            glyph_row.ascent_px
                        } else {
                            row_height
                        };
                        sink(
                            FrameGlyph::Surface {
                                window_id,
                                row_role,
                                clip_rect,
                                slot_id: Some(slot_id),
                                surface_id: SurfaceId::new(*surface_id as u32),
                                x,
                                y: baseline - layout_ascent + glyph.vertical_offset_px,
                                width: materialized_width,
                                height: layout_height,
                                face_id: glyph.face_id,
                                box_vertical_edges: glyph.box_vertical_edges,
                            },
                            glyph,
                            glyph_row,
                        );
                    }
                    GlyphType::Glyphless { ch, presentation } => match presentation {
                        GlyphlessPresentation::ThinSpace => {
                            let face_data = self.resolve_face_for_materialize(glyph.face_id);
                            sink(
                                FrameGlyph::Stretch {
                                    window_id,
                                    row_role,
                                    clip_rect,
                                    slot_id,
                                    glyph_role,
                                    bidi_level: glyph.bidi_level,
                                    x,
                                    y,
                                    width: materialized_width,
                                    height: row_height,
                                    bg: face_data.bg,
                                    face_id: glyph.face_id,
                                    box_vertical_edges: glyph.box_vertical_edges,
                                },
                                glyph,
                                glyph_row,
                            );
                        }
                        GlyphlessPresentation::EmptyBox | GlyphlessPresentation::HexCode => {
                            let font_ascent =
                                self.resolve_face_for_materialize(glyph.face_id).font_ascent;
                            let row_ascent = if glyph_row.ascent_px > 0.0 {
                                glyph_row.ascent_px
                            } else if font_ascent > 0.0 {
                                font_ascent.min(row_height)
                            } else {
                                row_height
                            };
                            let baseline = y + row_ascent + glyph.vertical_offset_px;
                            sink(
                                FrameGlyph::Char {
                                    window_id,
                                    row_role,
                                    clip_rect,
                                    slot_id,
                                    glyph_role,
                                    bidi_level: glyph.bidi_level,
                                    char: *ch,
                                    composed: None,
                                    x,
                                    y,
                                    baseline,
                                    width: materialized_width,
                                    height: row_height,
                                    ascent: if font_ascent > 0.0 {
                                        font_ascent.min(row_height)
                                    } else {
                                        row_ascent
                                    },
                                    face_id: glyph.face_id,
                                    box_vertical_edges: glyph.box_vertical_edges,
                                },
                                glyph,
                                glyph_row,
                            );
                        }
                    },
                }
                col = usize::from(slot_cell.render_cell().col().get())
                    .saturating_add(usize::from(slot_cell.span().get()))
                    .min(usize::from(u16::MAX));
                x_cursor += glyph_width;
            }
        }

        Some(GridRowWalkEnd {
            x_cursor,
            win_x,
            win_w,
            col,
            slots_overflowed,
            row_role,
            chrome_clip_rect,
            y,
            row_height,
        })
    }

    /// Materialize one grid row and apply the legacy chrome row completion.
    ///
    /// GNU transfers the terminal side of a boxed chrome run to the final
    /// stretch glyph; emitting directly would leave no way to retract that
    /// side from the preceding glyph, so this path keeps the row affine until
    /// the completion is known.  Callers that consume only slot identity and
    /// geometry use [`Self::for_each_window_matrix_row_materialized_glyph`].
    fn for_each_grid_row_glyph(
        &self,
        window_id: DisplayWindowId,
        row_index: u32,
        glyph_row: &GlyphRow,
        pixel_bounds: Rect,
        area_layout: GlyphRowAreaLayout,
        char_w: f32,
        char_h: f32,
        emit: &mut impl FnMut(FrameGlyph),
    ) {
        // Non-chrome rows (and frame tab bars) never undergo legacy chrome
        // tail completion, so stream directly into `emit` without allocating
        // a per-row staging buffer.
        if !glyph_row.role.is_chrome() || glyph_row.role == GlyphRowRole::TabBar {
            let _ = self.walk_grid_row_glyphs(
                window_id,
                row_index,
                glyph_row,
                pixel_bounds,
                area_layout,
                char_w,
                char_h,
                &mut |glyph, _source, _row| emit(glyph),
            );
            return;
        }
        let row_glyph_cap = glyph_row.glyphs.iter().map(Vec::len).sum::<usize>() + 1;
        let mut materialized_row = Vec::with_capacity(row_glyph_cap);
        let Some(end) = self.walk_grid_row_glyphs(
            window_id,
            row_index,
            glyph_row,
            pixel_bounds,
            area_layout,
            char_w,
            char_h,
            &mut |glyph, _source, _row| materialized_row.push(glyph),
        ) else {
            return;
        };
        let GridRowWalkEnd {
            x_cursor,
            win_x,
            win_w,
            col,
            slots_overflowed,
            row_role,
            chrome_clip_rect,
            y,
            row_height,
        } = end;

        // Window-owned chrome still relies on the legacy row-completion
        // fallback introduced before typed frame chrome.  A frame tab bar is
        // already a complete `FrameChromeContent::DisplayRow` scene: adding a
        // second, inferred primitive here loses GNU's iterator-selected tail
        // face and can smear the last item's background across the band.
        let final_x = x_cursor.min(win_x + win_w);
        let right_edge = win_x + win_w;
        if final_x < right_edge
            && col > 0
            && !slots_overflowed
            && row_role.is_chrome()
            && row_role != GlyphRowRole::TabBar
        {
            let last_face_id = glyph_row
                .glyphs
                .iter()
                .rev()
                .flat_map(|area| area.iter().rev())
                .find(|g| !g.padding)
                .map(|g| g.face_id)
                .unwrap_or(FaceId::new(0));
            let face_data = self.resolve_face_for_materialize(last_face_id);
            let fill_edges = if self
                .faces
                .get(&last_face_id)
                .is_some_and(|face| face.box_type != crate::face::BoxType::None)
            {
                if let Some(previous) = materialized_row
                    .iter_mut()
                    .rev()
                    .find(|glyph| glyph.box_vertical_edges().is_some())
                    && let Some(previous_edges) = previous.box_vertical_edges()
                {
                    previous.set_box_vertical_edges(crate::face::BoxVerticalEdges::from_ownership(
                        previous_edges.owns_left(),
                        false,
                    ));
                }
                crate::face::BoxVerticalEdges::Right
            } else {
                crate::face::BoxVerticalEdges::Both
            };
            materialized_row.push(FrameGlyph::Stretch {
                window_id,
                row_role,
                clip_rect: chrome_clip_rect,
                slot_id: DisplaySlotId {
                    window_id,
                    row: row_index,
                    col: col as u16,
                },
                glyph_role: GlyphRole::Decoration(DecorationKind::LineEndFill),
                bidi_level: 0,
                x: final_x,
                y,
                width: right_edge - final_x,
                height: row_height,
                bg: face_data.bg,
                face_id: last_face_id,
                box_vertical_edges: fill_edges,
            });
        }

        for glyph in materialized_row {
            emit(glyph);
        }
    }
}

impl WindowMatrixEntry {
    pub fn row_pixel_bounds(&self, role: GlyphRowRole) -> Rect {
        if role == GlyphRowRole::Text {
            self.text_pixel_bounds
        } else {
            self.pixel_bounds
        }
    }

    /// Vertical clip band for buffer-text (`Text` role) rows: the window's text
    /// area between the tab/header lines and the mode line.
    ///
    /// A `w->vscroll` scrolls a window's contents UP, so the first body row is
    /// laid out above this band (top-clipped) and one extra, partially visible
    /// row is exposed at the bottom (below the last full row).  The renderer
    /// clips every glyph/background vertically to its `clip_rect`; clamping body
    /// rows to this band keeps that vscroll overflow from bleeding over the
    /// header/tab-line chrome above or the mode-line below.
    ///
    /// The band is derived from the chrome rows already present in the matrix
    /// (the header/tab lines' bottoms and the mode line's top), which — unlike
    /// the buffer rows — are NOT shifted by vscroll and so are stable anchors.
    /// The horizontal extent keeps `text_pixel_bounds` (the text columns), so
    /// with no chrome rows this reproduces `text_pixel_bounds` byte-for-byte —
    /// the clip only narrows vertically, and only when chrome rows are present.
    pub fn text_area_clip_rect(&self) -> Rect {
        if let Some(clip) = self.text_clip_bounds {
            return clip;
        }
        let win = self.pixel_bounds;
        let text = self.text_pixel_bounds;
        let mut top = win.y;
        let mut bottom = win.y + win.height;
        for row in &self.matrix.rows {
            if !row.enabled || row.height_px <= 0.0 {
                continue;
            }
            let row_top = win.y + row.pixel_y;
            match row.role {
                GlyphRowRole::TabLine | GlyphRowRole::HeaderLine => {
                    top = top.max(row_top + row.height_px);
                }
                GlyphRowRole::ModeLine => {
                    bottom = bottom.min(row_top);
                }
                _ => {}
            }
        }
        Rect::new(text.x, top, text.width, (bottom - top).max(0.0))
    }
}

#[derive(Clone, Debug)]
pub struct ScrollRun {
    pub window_id: u64,
    pub first_row: usize,
    pub last_row: usize,
    pub distance: i32,
}

pub trait RedisplayInterface {
    fn update_window_begin(&mut self, window_id: u64);
    fn write_glyphs(&mut self, row: &GlyphRow, area: GlyphArea, start: usize, len: usize);
    fn clear_end_of_line(&mut self, row: &GlyphRow, area: GlyphArea);
    fn scroll_run(&mut self, run: &ScrollRun);
    fn update_window_end(&mut self, window_id: u64);
    fn set_cursor(&mut self, row: u16, col: u16, style: CursorStyle);
    fn flush(&mut self);
}

#[cfg(test)]
#[path = "glyph_matrix/tests/glyph_matrix_test.rs"]
mod tests;

#[cfg(test)]
#[path = "glyph_matrix/tests/replay_face_test.rs"]
mod replay_face_test;
