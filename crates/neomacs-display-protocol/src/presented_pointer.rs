//! Renderer-safe pointer interactions and transient paint overrides.
//!
//! A map is validated against the presentation that owns its geometry and
//! primitive tables before it can be published. The validation context is not
//! retained: render-time consumers only receive coherent immutable records.

use crate::{
    DisplaySlotId, DisplayWindowId, FaceId, FrameGlyph, FrameGlyphBuffer, FrameRect, FrameSize,
    InteractionId, PresentationId, Rect,
};

/// Semantic area resolved from the immutable geometry of one presentation.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum PresentedRegionKind {
    TextBody,
    LeftMargin,
    RightMargin,
    LeftFringe,
    RightFringe,
    LeftScrollBar,
    RightScrollBar,
    HorizontalScrollBar,
    TabLine,
    HeaderLine,
    ModeLine,
    RightDivider,
    BottomDivider,
    MenuBar,
    ToolBar,
    CompactBar,
    TabBar,
}

impl PresentedRegionKind {
    /// Return the resize dimension represented by this semantic region.
    ///
    /// The exhaustive match makes adding a new presented region a compile-time
    /// prompt to decide whether it controls window resizing.
    #[must_use]
    pub const fn resize_axis(self) -> Option<PresentedResizeAxis> {
        match self {
            Self::RightDivider => Some(PresentedResizeAxis::Horizontal),
            Self::BottomDivider => Some(PresentedResizeAxis::Vertical),
            Self::TextBody
            | Self::LeftMargin
            | Self::RightMargin
            | Self::LeftFringe
            | Self::RightFringe
            | Self::LeftScrollBar
            | Self::RightScrollBar
            | Self::HorizontalScrollBar
            | Self::TabLine
            | Self::HeaderLine
            | Self::ModeLine
            | Self::MenuBar
            | Self::ToolBar
            | Self::CompactBar
            | Self::TabBar => None,
        }
    }

    /// The window edge that pressing here and dragging moves, if any.
    ///
    /// GNU binds `down-mouse-1` on exactly these regions to a command that
    /// resizes a window: `lisp/mouse.el` sends `header-line`, `tab-line` and
    /// `mode-line` to `mouse-drag-{header,tab,mode}-line`, `vertical-line` and
    /// `right-divider` to `mouse-drag-vertical-line`, and `bottom-divider` to
    /// `mouse-drag-mode-line`. Holding a button down over one of them is the
    /// user's hand placing window geometry, whatever command the keymap
    /// happens to route the press to.
    ///
    /// Wider than [`Self::resize_axis`], and answering a different question:
    /// that one describes the synthesized drag *handles* laid over a
    /// presentation, and a mode line has no handle because GNU drags the line
    /// itself. The exhaustive match makes a new presented region declare which
    /// of the two it is.
    #[must_use]
    pub const fn dragged_window_edge(self) -> Option<PresentedResizeAxis> {
        match self {
            Self::RightDivider => Some(PresentedResizeAxis::Horizontal),
            Self::TabLine | Self::HeaderLine | Self::ModeLine | Self::BottomDivider => {
                Some(PresentedResizeAxis::Vertical)
            }
            Self::TextBody
            | Self::LeftMargin
            | Self::RightMargin
            | Self::LeftFringe
            | Self::RightFringe
            | Self::LeftScrollBar
            | Self::RightScrollBar
            | Self::HorizontalScrollBar
            | Self::MenuBar
            | Self::ToolBar
            | Self::CompactBar
            | Self::TabBar => None,
        }
    }
}

/// Dimension changed by dragging a presented window resize handle.
///
/// This is deliberately distinct from [`PresentedRegionKind`]: resize handles
/// are interaction overlays and may overlap the non-overlapping regions used
/// to describe painted window geometry.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum PresentedResizeAxis {
    Horizontal,
    Vertical,
}

impl PresentedResizeAxis {
    #[must_use]
    pub const fn region_kind(self) -> PresentedRegionKind {
        match self {
            Self::Horizontal => PresentedRegionKind::RightDivider,
            Self::Vertical => PresentedRegionKind::BottomDivider,
        }
    }
}

/// Side of the window allocation that owns a resize handle.
///
/// A leading horizontal handle is used when vertical scroll bars are on the
/// left; GNU then asks Lisp to resize the window on the handle's left.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum PresentedResizeEdge {
    Leading,
    Trailing,
}

/// An interaction-only resize target over one presented window.
///
/// Unlike structural hit regions, a handle is allowed to overlap fringes,
/// margins, or text. Resolution gives handles precedence over those regions.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PresentedResizeHandle {
    window: DisplayWindowId,
    axis: PresentedResizeAxis,
    edge: PresentedResizeEdge,
    bounds: FrameRect,
}

impl PresentedResizeHandle {
    #[must_use]
    pub const fn new(
        window: DisplayWindowId,
        axis: PresentedResizeAxis,
        edge: PresentedResizeEdge,
        bounds: FrameRect,
    ) -> Self {
        Self {
            window,
            axis,
            edge,
            bounds,
        }
    }

    #[must_use]
    pub const fn window(self) -> DisplayWindowId {
        self.window
    }

    #[must_use]
    pub const fn axis(self) -> PresentedResizeAxis {
        self.axis
    }

    #[must_use]
    pub const fn edge(self) -> PresentedResizeEdge {
        self.edge
    }

    #[must_use]
    pub const fn bounds(self) -> FrameRect {
        self.bounds
    }

    const fn as_hit_region(self) -> PresentedHitRegion {
        PresentedHitRegion::new(
            Some(self.window),
            self.axis.region_kind(),
            self.bounds,
            i32::MAX,
        )
    }
}

/// Stable semantic identity shared by presentation geometry and pointer data.
///
/// The identity contains meaning, not vector position, so serialization and
/// private spatial-index rebuilds cannot silently retarget an interaction.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PresentedRegionId {
    window: Option<DisplayWindowId>,
    kind: PresentedRegionKind,
}

impl PresentedRegionId {
    #[must_use]
    pub const fn new(window: Option<DisplayWindowId>, kind: PresentedRegionKind) -> Self {
        Self { window, kind }
    }

    #[must_use]
    pub const fn window(self) -> Option<DisplayWindowId> {
        self.window
    }

    #[must_use]
    pub const fn kind(self) -> PresentedRegionKind {
        self.kind
    }
}

/// One z-ordered semantic region in frame-local logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PresentedHitRegion {
    window: Option<DisplayWindowId>,
    kind: PresentedRegionKind,
    bounds: FrameRect,
    z_order: i32,
}

impl PresentedHitRegion {
    #[must_use]
    pub const fn new(
        window: Option<DisplayWindowId>,
        kind: PresentedRegionKind,
        bounds: FrameRect,
        z_order: i32,
    ) -> Self {
        Self {
            window,
            kind,
            bounds,
            z_order,
        }
    }

    #[must_use]
    pub const fn window(self) -> Option<DisplayWindowId> {
        self.window
    }

    #[must_use]
    pub const fn id(self) -> PresentedRegionId {
        PresentedRegionId::new(self.window, self.kind)
    }

    #[must_use]
    pub const fn kind(self) -> PresentedRegionKind {
        self.kind
    }

    #[must_use]
    pub const fn bounds(self) -> FrameRect {
        self.bounds
    }

    #[must_use]
    pub const fn z_order(self) -> i32 {
        self.z_order
    }
}

/// Exact displayed buffer position occupying one frame-local cell rectangle.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PresentedTextPosition {
    window: DisplayWindowId,
    bounds: FrameRect,
    buffer_position: i64,
    row: i64,
    column: i64,
    #[serde(
        default,
        skip_serializing_if = "crate::posn_object_extent::PosnPointRole::is_default"
    )]
    point_role: crate::posn_object_extent::PosnPointRole,
}

/// Exact position in a displayed Lisp string occupying one chrome rectangle.
///
/// GNU glyphs retain `(object, charpos)` directly.  The display protocol cannot
/// transport a VM object, so it carries the row's stable string identity and
/// character index; the evaluator pairs that identity with the rooted Lisp
/// value retained in its window snapshot.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum PresentedWindowChromeArea {
    TabLine,
    HeaderLine,
    ModeLine,
}

impl PresentedWindowChromeArea {
    #[must_use]
    pub const fn region_kind(self) -> PresentedRegionKind {
        match self {
            Self::TabLine => PresentedRegionKind::TabLine,
            Self::HeaderLine => PresentedRegionKind::HeaderLine,
            Self::ModeLine => PresentedRegionKind::ModeLine,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PresentedStringPosition {
    window: DisplayWindowId,
    area: PresentedWindowChromeArea,
    bounds: FrameRect,
    string: crate::glyph_matrix::GlyphStringId,
    char_index: u64,
}

impl PresentedStringPosition {
    #[must_use]
    pub const fn new(
        window: DisplayWindowId,
        area: PresentedWindowChromeArea,
        bounds: FrameRect,
        string: crate::glyph_matrix::GlyphStringId,
        char_index: u64,
    ) -> Self {
        Self {
            window,
            area,
            bounds,
            string,
            char_index,
        }
    }

    #[must_use]
    pub const fn window(self) -> DisplayWindowId {
        self.window
    }

    #[must_use]
    pub const fn area(self) -> PresentedWindowChromeArea {
        self.area
    }

    #[must_use]
    pub const fn region(self) -> PresentedRegionKind {
        self.area.region_kind()
    }

    #[must_use]
    pub const fn bounds(self) -> FrameRect {
        self.bounds
    }

    #[must_use]
    pub const fn string(self) -> crate::glyph_matrix::GlyphStringId {
        self.string
    }

    #[must_use]
    pub const fn char_index(self) -> u64 {
        self.char_index
    }
}

impl PresentedTextPosition {
    #[must_use]
    pub const fn new(
        window: DisplayWindowId,
        bounds: FrameRect,
        buffer_position: i64,
        row: i64,
        column: i64,
    ) -> Self {
        Self {
            window,
            bounds,
            buffer_position,
            row,
            column,
            point_role: crate::posn_object_extent::PosnPointRole::Glyph,
        }
    }

    #[must_use]
    pub const fn window(self) -> DisplayWindowId {
        self.window
    }

    #[must_use]
    pub const fn bounds(self) -> FrameRect {
        self.bounds
    }

    #[must_use]
    pub const fn buffer_position(self) -> i64 {
        self.buffer_position
    }

    #[must_use]
    pub const fn row(self) -> i64 {
        self.row
    }

    #[must_use]
    pub const fn column(self) -> i64 {
        self.column
    }
    pub const fn with_point_role(mut self, role: crate::posn_object_extent::PosnPointRole) -> Self {
        self.point_role = role;
        self
    }

    pub const fn point_role(self) -> crate::posn_object_extent::PosnPointRole {
        self.point_role
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PresentedHitQuery {
    point: crate::interaction_projection::PresentationFramePoint,
}

impl PresentedHitQuery {
    /// A query about the point `point` names.
    ///
    /// There is deliberately no constructor taking raw coordinates. A
    /// `PresentationFramePoint` can only come from mapping a surface point
    /// through the transform the frame was drawn with, so a hit test cannot
    /// silently ask about the wrong pixel while panes are in motion — the case
    /// that would otherwise select the wrong window mid-`split-window`.
    #[must_use]
    pub const fn new(point: crate::interaction_projection::PresentationFramePoint) -> Self {
        Self { point }
    }

    #[must_use]
    pub const fn point(self) -> crate::interaction_projection::PresentationFramePoint {
        self.point
    }

    #[must_use]
    pub const fn presentation(self) -> PresentationId {
        self.point.presentation()
    }

    #[must_use]
    pub fn x(self) -> f32 {
        self.point.x()
    }

    #[must_use]
    pub fn y(self) -> f32 {
        self.point.y()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PresentedUnifiedHit {
    semantic: Option<PresentedHit>,
    interaction: Option<InteractionId>,
    appearance: Option<PointerAppearanceId>,
}

impl PresentedUnifiedHit {
    pub(crate) const fn new(
        semantic: Option<PresentedHit>,
        interaction: Option<InteractionId>,
        appearance: Option<PointerAppearanceId>,
    ) -> Self {
        Self {
            semantic,
            interaction,
            appearance,
        }
    }
    #[must_use]
    pub const fn semantic(self) -> Option<PresentedHit> {
        self.semantic
    }

    #[must_use]
    pub const fn interaction(self) -> Option<InteractionId> {
        self.interaction
    }

    #[must_use]
    pub const fn appearance(self) -> Option<PointerAppearanceId> {
        self.appearance
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PresentedHit {
    region: PresentedHitRegion,
    text_position: Option<PresentedTextPosition>,
    string_position: Option<PresentedStringPosition>,
}

impl PresentedHit {
    /// Preserve source identity while describing the actual scrolled pixels.
    /// The caller owns a validated, body-only coverage projection.
    pub(crate) fn project_scrolled_body(
        mut self,
        viewport: Rect,
        offset: f32,
        row_delta: i64,
    ) -> Self {
        self.region.bounds =
            FrameRect::new(viewport.x, viewport.y, viewport.width, viewport.height)
                .expect("validated scroll viewport");
        if let Some(position) = self.text_position.as_mut() {
            let bounds = position.bounds;
            let top = (bounds.y() - offset).max(viewport.y);
            let bottom = (bounds.y() + bounds.height() - offset).min(viewport.bottom());
            position.bounds =
                FrameRect::new(bounds.x(), top, bounds.width(), (bottom - top).max(0.0))
                    .expect("validated scroll hit");
            position.row += row_delta;
        }
        self
    }

    #[must_use]
    pub const fn region(self) -> PresentedHitRegion {
        self.region
    }

    #[must_use]
    pub const fn text_position(self) -> Option<PresentedTextPosition> {
        self.text_position
    }

    #[must_use]
    pub const fn string_position(self) -> Option<PresentedStringPosition> {
        self.string_position
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresentedHitError {
    StalePresentation {
        expected: PresentationId,
        requested: PresentationId,
    },
    InvalidRegionGeometry,
    InvalidResizeHandleGeometry,
    InvalidTextPositionGeometry,
    InvalidStringPositionGeometry,
    StringPositionOutsideSemanticRegion,
    MissingBodyRow {
        window: DisplayWindowId,
        output_row: i64,
    },
    WindowGeometryMismatch {
        window: DisplayWindowId,
        region: PresentedRegionKind,
    },
    PointerOutsideSemanticRegion,
    MissingPointerSemanticOwner,
    UnknownPointerSemanticOwner(PresentedRegionId),
}

impl std::fmt::Display for PresentedHitError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StalePresentation {
                expected,
                requested,
            } => write!(
                formatter,
                "stale presentation: expected {}, requested {}",
                expected.get(),
                requested.get()
            ),
            Self::InvalidRegionGeometry => formatter.write_str("invalid hit-region geometry"),
            Self::InvalidResizeHandleGeometry => {
                formatter.write_str("invalid resize-handle geometry")
            }
            Self::InvalidTextPositionGeometry => {
                formatter.write_str("invalid text-position geometry")
            }
            Self::InvalidStringPositionGeometry => {
                formatter.write_str("invalid string-position geometry")
            }
            Self::StringPositionOutsideSemanticRegion => {
                formatter.write_str("string position is outside its window-chrome semantic region")
            }
            Self::MissingBodyRow { window, output_row } => write!(
                formatter,
                "window {window} has no canonical body row for output row {output_row}"
            ),
            Self::WindowGeometryMismatch { window, region } => write!(
                formatter,
                "window {window} has divergent geometry for semantic region {region:?}"
            ),
            Self::PointerOutsideSemanticRegion => formatter.write_str(
                "pointer interaction/appearance region is outside semantic presentation geometry",
            ),
            Self::MissingPointerSemanticOwner => {
                formatter.write_str("pointer region has no semantic owner")
            }
            Self::UnknownPointerSemanticOwner(owner) => {
                write!(
                    formatter,
                    "pointer region names unknown semantic owner {owner:?}"
                )
            }
        }
    }
}

impl std::error::Error for PresentedHitError {}

/// Where a deferred hit index finds its text positions
/// ([`PresentedHitIndex::with_deferred_text`]).
///
/// The positions are what an eager index would have been built with. Sources
/// are immutable and may be queried concurrently by rendering and input
/// threads; they must contain no mutator-local Lisp state. The index publishes
/// materialized positions through a `OnceLock`, at most once per index.
pub trait PresentedTextPositionSource: Send + Sync + std::fmt::Debug {
    fn text_positions(&self) -> Result<Vec<PresentedTextPosition>, PresentedHitError>;

    /// Prove the exact flat admission predicate without building positions.
    ///
    /// `Validated` asserts that every position `text_positions` would emit
    /// has valid geometry, belongs to WINDOW, lies wholly inside BOUNDS
    /// (without containment tolerance), and that their count is at most
    /// MAX_POSITIONS. The proof must cover unqueried and clipped source rows
    /// too. Sources are immutable; this assertion grants neither presentation
    /// freshness nor authority to extend a viewport. Uncertain or loose
    /// bounds return `Unsupported`, retaining exact materialized validation.
    /// This in-process proof is never serialized with the positions.
    fn validate_region(
        &self,
        _window: DisplayWindowId,
        _bounds: FrameRect,
        _max_positions: usize,
    ) -> PresentedTextRegionValidation {
        PresentedTextRegionValidation::Unsupported
    }

    /// Resolve within one window without flattening the frame, if supported.
    ///
    /// A supported source must validate all of its geometry before resolving,
    /// and return the same first position in original vector order that
    /// `text_positions` would yield for this window and half-open cell bounds.
    /// `Resolved(Ok(None))` is a completed miss and never requests flattening.
    /// Existing sources retain the materialized lookup through `Unsupported`.
    fn hit_text_position(
        &self,
        _window: DisplayWindowId,
        _x: f32,
        _y: f32,
    ) -> PresentedTextPositionHit {
        PresentedTextPositionHit::Unsupported
    }

    /// Whether the validated source contains no positions, when cheaply known.
    ///
    /// Returning `None` retains the materialized emptiness check. This does
    /// not authorize skipping geometry validation for a supported source.
    fn is_empty(&self) -> Option<bool> {
        None
    }
}

/// An immutable source's proof of the global text-region admission predicate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentedTextRegionValidation {
    Unsupported,
    Validated,
}

/// A direct immutable-source lookup, distinct from an unsupported lookup.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PresentedTextPositionHit {
    Unsupported,
    Resolved(Result<Option<PresentedTextPosition>, PresentedHitError>),
}

/// The text positions of a hit index and their buckets, built at
/// construction or on first use.
#[derive(Clone)]
struct PresentedTextIndex {
    source: Option<std::sync::Arc<dyn PresentedTextPositionSource>>,
    built: std::sync::OnceLock<PresentedTextParts>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct PresentedTextParts {
    positions: Vec<PresentedTextPosition>,
    buckets: Vec<PresentedHitBucket>,
}

impl PresentedTextParts {
    fn new(positions: Vec<PresentedTextPosition>) -> Self {
        let buckets = build_presented_hit_buckets(
            positions
                .iter()
                .enumerate()
                .map(|(index, position)| (index, position.bounds)),
        );
        Self { positions, buckets }
    }
}

impl PresentedTextIndex {
    fn built(positions: Vec<PresentedTextPosition>) -> Self {
        let built = std::sync::OnceLock::new();
        let _ = built.set(PresentedTextParts::new(positions));
        Self {
            source: None,
            built,
        }
    }

    fn deferred(source: std::sync::Arc<dyn PresentedTextPositionSource>) -> Self {
        Self {
            source: Some(source),
            built: std::sync::OnceLock::new(),
        }
    }

    fn is_empty(&self) -> bool {
        if let Some(parts) = self.built.get() {
            return parts.positions.is_empty();
        }
        if let Some(empty) = self.source.as_ref().and_then(|source| source.is_empty()) {
            return empty;
        }
        self.parts().positions.is_empty()
    }

    fn fail_direct_lookup(&self, error: PresentedHitError) {
        tracing::error!(?error, "deferred hit index: no text positions");
        let _ = self.built.set(PresentedTextParts::default());
    }

    fn parts(&self) -> &PresentedTextParts {
        self.built.get_or_init(|| {
            let Some(source) = self.source.as_ref() else {
                return PresentedTextParts::default();
            };
            match source.text_positions() {
                Ok(positions)
                    if positions
                        .iter()
                        .all(|position| rect_has_valid_geometry(position.bounds)) =>
                {
                    PresentedTextParts::new(positions)
                }
                Ok(_) => {
                    tracing::error!(
                        "deferred hit index: {:?}",
                        PresentedHitError::InvalidTextPositionGeometry
                    );
                    PresentedTextParts::default()
                }
                Err(error) => {
                    tracing::error!(?error, "deferred hit index: no text positions");
                    PresentedTextParts::default()
                }
            }
        })
    }
}

impl std::fmt::Debug for PresentedTextIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.built.get(), &self.source) {
            (Some(parts), _) => f
                .debug_struct("PresentedTextIndex")
                .field("positions", &parts.positions.len())
                .finish(),
            (None, Some(source)) => f
                .debug_struct("PresentedTextIndex")
                .field("deferred", source)
                .finish(),
            (None, None) => f.write_str("PresentedTextIndex(empty)"),
        }
    }
}

impl PartialEq for PresentedTextIndex {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

fn serialize_text_positions<S: serde::Serializer>(
    text: &PresentedTextIndex,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serde::Serialize::serialize(&text.parts().positions, serializer)
}

/// Immutable, presentation-qualified semantic hit index.
///
/// The owning presented frame retains the primary records. Derived nontext
/// buckets are built only by a matching-presentation query and contain owned
/// numeric indexes, never references into another frame. Clones start cold;
/// replacing primary records invalidates the same owner's derived payload.
/// Frame replacement installs a new presentation ID and index: an old-qualified
/// query against the new frame fails before initializing its lazy buckets. A
/// retained old immutable frame may still answer its own matching old queries.
#[derive(serde::Serialize)]
pub struct PresentedHitIndex {
    presentation: PresentationId,
    regions: Vec<PresentedHitRegion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    resize_handles: Vec<PresentedResizeHandle>,
    #[serde(rename = "text_positions", serialize_with = "serialize_text_positions")]
    text: PresentedTextIndex,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    string_positions: Vec<PresentedStringPosition>,
    #[serde(skip)]
    nontext_buckets: std::sync::OnceLock<Box<NontextBuckets>>,
    #[serde(skip)]
    pointer_regions: Vec<PresentedPointerRegion>,
}

/// One optional allocation replaces four eagerly owned bucket vectors. The
/// payload owns only derived numeric data and is independent of owner address.
struct NontextBuckets {
    regions: Vec<PresentedHitBucket>,
    resize_handles: Vec<PresentedHitBucket>,
    strings: Vec<PresentedHitBucket>,
    pointers: Vec<PresentedHitBucket>,
}

// This field replacement must not grow inline owners, including TLS owners.
// Exact enclosing layouts and ELF TLS still require the actual build checks.
const _: () = assert!(
    std::mem::size_of::<std::sync::OnceLock<Box<NontextBuckets>>>()
        <= std::mem::size_of::<[Vec<PresentedHitBucket>; 4]>()
);

impl Clone for PresentedHitIndex {
    fn clone(&self) -> Self {
        Self {
            presentation: self.presentation,
            regions: self.regions.clone(),
            resize_handles: self.resize_handles.clone(),
            text: self.text.clone(),
            string_positions: self.string_positions.clone(),
            nontext_buckets: std::sync::OnceLock::new(),
            pointer_regions: self.pointer_regions.clone(),
        }
    }
}

impl std::fmt::Debug for PresentedHitIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Diagnostic format deliberately reports cache status instead of the
        // old eager vectors. Debug must not initialize derived buckets.
        f.debug_struct("PresentedHitIndex")
            .field("presentation", &self.presentation)
            .field("regions", &self.regions)
            .field("resize_handles", &self.resize_handles)
            .field("text", &self.text)
            .field("string_positions", &self.string_positions)
            .field(
                "nontext_buckets_initialized",
                &self.nontext_buckets.get().is_some(),
            )
            .field("pointer_regions", &self.pointer_regions)
            .finish()
    }
}

impl PartialEq for PresentedHitIndex {
    fn eq(&self, other: &Self) -> bool {
        // Preserve the original derive's short-circuit order, especially text
        // equality (which can materialize its existing deferred source) and
        // the derived buckets before pointer records. Cache state is immaterial.
        self.presentation == other.presentation
            && self.regions == other.regions
            && self.resize_handles == other.resize_handles
            && self.text == other.text
            && self.string_positions == other.string_positions
            && same_nontext_buckets(
                self.regions.iter().map(|region| region.bounds),
                other.regions.iter().map(|region| region.bounds),
            )
            && same_nontext_buckets(
                self.resize_handles.iter().map(|handle| handle.bounds),
                other.resize_handles.iter().map(|handle| handle.bounds),
            )
            && same_nontext_buckets(
                self.string_positions.iter().map(|position| position.bounds),
                other
                    .string_positions
                    .iter()
                    .map(|position| position.bounds),
            )
            && self.pointer_regions == other.pointer_regions
            && same_nontext_buckets(
                self.pointer_regions.iter().map(|region| region.bounds()),
                other.pointer_regions.iter().map(|region| region.bounds()),
            )
    }
}

fn same_nontext_buckets(
    left: impl Iterator<Item = FrameRect> + Clone,
    right: impl Iterator<Item = FrameRect> + Clone,
) -> bool {
    let bits = |bounds: FrameRect| {
        [
            bounds.x().to_bits(),
            bounds.y().to_bits(),
            bounds.width().to_bits(),
            bounds.height().to_bits(),
        ]
    };
    if left.clone().map(bits).eq(right.clone().map(bits)) {
        return true;
    }
    // Primary float equality permits signed-zero differences. total_cmp in
    // the unchanged builder may then produce a different run structure, but
    // a singleton signed-zero difference may still yield equal buckets. Use
    // exact temporary old results for this rare case; publish neither cache.
    build_presented_hit_buckets(left.enumerate()) == build_presented_hit_buckets(right.enumerate())
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
struct PresentedHitBucket {
    top: f32,
    bottom: f32,
    prefix_max_bottom: f32,
    candidates: Vec<usize>,
    prefix_max_right: Vec<f32>,
}

#[derive(serde::Deserialize)]
struct RawPresentedHitIndex {
    presentation: PresentationId,
    regions: Vec<PresentedHitRegion>,
    #[serde(default)]
    resize_handles: Vec<PresentedResizeHandle>,
    text_positions: Vec<PresentedTextPosition>,
    #[serde(default)]
    string_positions: Vec<PresentedStringPosition>,
}

impl<'de> serde::Deserialize<'de> for PresentedHitIndex {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = RawPresentedHitIndex::deserialize(deserializer)?;
        Self::from_parts_with_strings(
            raw.presentation,
            raw.regions,
            raw.text_positions,
            raw.string_positions,
        )
        .and_then(|index| index.with_resize_handles(raw.resize_handles))
        .map_err(serde::de::Error::custom)
    }
}

impl Default for PresentedHitIndex {
    fn default() -> Self {
        Self::empty(PresentationId::default())
    }
}

impl PresentedHitIndex {
    /// Build once for this immutable owner's current primary vectors. Only
    /// query paths (and private query-count tests) call this; stale public
    /// queries return before reaching it. Structural readers stay cold.
    fn nontext_buckets(&self) -> &NontextBuckets {
        self.nontext_buckets
            .get_or_init(|| {
                Box::new(NontextBuckets {
                    regions: build_presented_hit_buckets(
                        self.regions
                            .iter()
                            .enumerate()
                            .map(|(index, region)| (index, region.bounds)),
                    ),
                    resize_handles: build_presented_hit_buckets(
                        self.resize_handles
                            .iter()
                            .enumerate()
                            .map(|(index, handle)| (index, handle.bounds)),
                    ),
                    strings: build_presented_hit_buckets(
                        self.string_positions
                            .iter()
                            .enumerate()
                            .map(|(index, position)| (index, position.bounds)),
                    ),
                    pointers: build_presented_hit_buckets(
                        self.pointer_regions
                            .iter()
                            .enumerate()
                            .map(|(index, region)| (index, region.bounds())),
                    ),
                })
            })
            .as_ref()
    }

    #[must_use]
    pub const fn empty(presentation: PresentationId) -> Self {
        Self {
            presentation,
            regions: Vec::new(),
            resize_handles: Vec::new(),
            text: PresentedTextIndex {
                source: None,
                built: std::sync::OnceLock::new(),
            },
            string_positions: Vec::new(),
            nontext_buckets: std::sync::OnceLock::new(),
            pointer_regions: Vec::new(),
        }
    }

    pub fn from_parts(
        presentation: PresentationId,
        regions: Vec<PresentedHitRegion>,
        text_positions: Vec<PresentedTextPosition>,
    ) -> Result<Self, PresentedHitError> {
        Self::from_parts_with_strings(presentation, regions, text_positions, Vec::new())
    }

    pub fn from_parts_with_strings(
        presentation: PresentationId,
        regions: Vec<PresentedHitRegion>,
        text_positions: Vec<PresentedTextPosition>,
        string_positions: Vec<PresentedStringPosition>,
    ) -> Result<Self, PresentedHitError> {
        if regions
            .iter()
            .any(|region| !rect_has_valid_geometry(region.bounds))
        {
            return Err(PresentedHitError::InvalidRegionGeometry);
        }
        if text_positions
            .iter()
            .any(|position| !rect_has_valid_geometry(position.bounds))
        {
            return Err(PresentedHitError::InvalidTextPositionGeometry);
        }
        if string_positions
            .iter()
            .any(|position| !rect_has_valid_geometry(position.bounds))
        {
            return Err(PresentedHitError::InvalidStringPositionGeometry);
        }
        for position in &string_positions {
            let owner = regions.iter().find(|region| {
                region.window() == Some(position.window()) && region.kind() == position.region()
            });
            if !owner.is_some_and(|region| rect_contains_rect(region.bounds(), position.bounds())) {
                return Err(PresentedHitError::StringPositionOutsideSemanticRegion);
            }
        }
        Ok(Self {
            presentation,
            regions,
            resize_handles: Vec::new(),
            text: PresentedTextIndex::built(text_positions),
            string_positions,
            nontext_buckets: std::sync::OnceLock::new(),
            pointer_regions: Vec::new(),
        })
    }

    /// Attach typed interaction overlays without weakening the structural
    /// window-region partition.
    pub fn with_resize_handles(
        mut self,
        resize_handles: Vec<PresentedResizeHandle>,
    ) -> Result<Self, PresentedHitError> {
        if resize_handles
            .iter()
            .any(|handle| !rect_has_valid_geometry(handle.bounds))
        {
            return Err(PresentedHitError::InvalidResizeHandleGeometry);
        }
        self.resize_handles = resize_handles;
        let _ = self.nontext_buckets.take();
        Ok(self)
    }

    /// Validate pointer ownership once and attach it to this immutable query
    /// object. Runtime input never merges independently resolved maps.
    pub(crate) fn bind_pointer_regions(
        &mut self,
        pointer_regions: &[PresentedPointerRegion],
    ) -> Result<(), PresentedHitError> {
        for pointer in pointer_regions {
            let owner = pointer
                .owner()
                .ok_or(PresentedHitError::MissingPointerSemanticOwner)?;
            let semantic = self
                .regions
                .iter()
                .find(|region| region.id() == owner)
                .ok_or(PresentedHitError::UnknownPointerSemanticOwner(owner))?;
            if !rect_contains_rect(semantic.bounds(), pointer.bounds()) {
                return Err(PresentedHitError::PointerOutsideSemanticRegion);
            }
        }
        let pointer_regions = pointer_regions.to_vec();
        self.pointer_regions = pointer_regions;
        let _ = self.nontext_buckets.take();
        Ok(())
    }

    pub(crate) fn resolve_unified(
        &self,
        query: PresentedHitQuery,
    ) -> Result<Option<PresentedUnifiedHit>, PresentedHitError> {
        if query.presentation() != self.presentation {
            return Err(PresentedHitError::StalePresentation {
                expected: self.presentation,
                requested: query.presentation(),
            });
        }
        let resolved_semantic = self.resolve(query)?;
        let resize_handle_wins =
            resolved_semantic.is_some_and(|hit| hit.region().kind().resize_axis().is_some());
        let pointer = (!resize_handle_wins)
            .then(|| {
                find_presented_pointer_candidate(
                    &self.pointer_regions,
                    &self.nontext_buckets().pointers,
                    query.x(),
                    query.y(),
                )
            })
            .flatten();
        let semantic = if let Some(pointer) = pointer {
            let owner = pointer
                .owner()
                .expect("published pointer regions have validated semantic owners");
            let region = *self
                .regions
                .iter()
                .find(|region| region.id() == owner)
                .expect("published pointer owner remains in its immutable semantic index");
            Some(PresentedHit {
                region,
                text_position: self.resolve_text_position(region, query.x(), query.y()),
                string_position: self.resolve_string_position(region, query.x(), query.y()),
            })
        } else {
            resolved_semantic
        };
        if semantic.is_none() && pointer.is_none() {
            return Ok(None);
        }
        Ok(Some(PresentedUnifiedHit::new(
            semantic,
            pointer.and_then(PresentedPointerRegion::interaction),
            pointer.and_then(PresentedPointerRegion::appearance),
        )))
    }

    fn resolve_text_position(
        &self,
        region: PresentedHitRegion,
        x: f32,
        y: f32,
    ) -> Option<PresentedTextPosition> {
        if region.kind != PresentedRegionKind::TextBody {
            return None;
        }
        if self.text.built.get().is_none()
            && let (Some(source), Some(window)) = (&self.text.source, region.window)
        {
            match source.hit_text_position(window, x, y) {
                PresentedTextPositionHit::Unsupported => {}
                PresentedTextPositionHit::Resolved(Ok(None)) => return None,
                PresentedTextPositionHit::Resolved(Ok(Some(position))) => {
                    if !rect_has_valid_geometry(position.bounds) {
                        self.text
                            .fail_direct_lookup(PresentedHitError::InvalidTextPositionGeometry);
                        return None;
                    }
                    if position.window != window {
                        self.text
                            .fail_direct_lookup(PresentedHitError::WindowGeometryMismatch {
                                window,
                                region: PresentedRegionKind::TextBody,
                            });
                        return None;
                    }
                    return contains(position.bounds, x, y).then_some(position);
                }
                PresentedTextPositionHit::Resolved(Err(error)) => {
                    self.text.fail_direct_lookup(error);
                    return None;
                }
            }
        }
        let text = self.text.parts();
        let mut selected = None;
        for_each_presented_hit_candidate(
            &text.buckets,
            x,
            y,
            |index| text.positions[index].bounds,
            |index| {
                if Some(text.positions[index].window) == region.window {
                    selected = Some(selected.map_or(index, |current: usize| current.min(index)));
                }
            },
        );
        selected.map(|index| text.positions[index])
    }

    fn resolve_string_position(
        &self,
        region: PresentedHitRegion,
        x: f32,
        y: f32,
    ) -> Option<PresentedStringPosition> {
        let window = region.window()?;
        let mut selected = None;
        for_each_presented_hit_candidate(
            &self.nontext_buckets().strings,
            x,
            y,
            |index| self.string_positions[index].bounds,
            |index| {
                let candidate = self.string_positions[index];
                if candidate.window == window && candidate.region() == region.kind {
                    selected = Some(selected.map_or(index, |current: usize| current.min(index)));
                }
            },
        );
        selected.map(|index| self.string_positions[index])
    }

    #[must_use]
    pub const fn presentation(&self) -> PresentationId {
        self.presentation
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.regions.is_empty()
            && self.resize_handles.is_empty()
            && self.text.is_empty()
            && self.string_positions.is_empty()
    }

    pub fn resolve(
        &self,
        query: PresentedHitQuery,
    ) -> Result<Option<PresentedHit>, PresentedHitError> {
        if query.presentation() != self.presentation {
            return Err(PresentedHitError::StalePresentation {
                expected: self.presentation,
                requested: query.presentation(),
            });
        }
        // No non-finite guard: the query's point is a `LogicalPixels` pair, and
        // `LogicalPixels::new` rejects anything but a finite value, so an
        // infinite or NaN coordinate cannot reach here to be checked for.
        let resize_handle = best_presented_hit_candidate(
            &self.nontext_buckets().resize_handles,
            query.x(),
            query.y(),
            |index| self.resize_handles[index].bounds,
            std::cmp::Reverse,
        );
        if let Some(index) = resize_handle {
            return Ok(Some(PresentedHit {
                region: self.resize_handles[index].as_hit_region(),
                text_position: None,
                string_position: None,
            }));
        }
        let best = best_presented_hit_candidate(
            &self.nontext_buckets().regions,
            query.x(),
            query.y(),
            |index| self.regions[index].bounds,
            |index| (self.regions[index].z_order, std::cmp::Reverse(index)),
        );
        let Some(region_index) = best else {
            return Ok(None);
        };
        let region = &self.regions[region_index];
        let text_position = self.resolve_text_position(*region, query.x(), query.y());
        Ok(Some(PresentedHit {
            region: *region,
            text_position,
            string_position: self.resolve_string_position(*region, query.x(), query.y()),
        }))
    }

    #[must_use]
    pub fn regions(&self) -> &[PresentedHitRegion] {
        &self.regions
    }

    #[must_use]
    pub fn resize_handles(&self) -> &[PresentedResizeHandle] {
        &self.resize_handles
    }

    #[must_use]
    pub fn text_positions(&self) -> &[PresentedTextPosition] {
        &self.text.parts().positions
    }

    /// Validate bounded transport without requiring a row source to flatten.
    /// Already materialized and unsupported sources keep the exact predicate.
    pub(crate) fn text_positions_fit_region(
        &self,
        window: DisplayWindowId,
        bounds: FrameRect,
        max_positions: usize,
    ) -> bool {
        if self.text.built.get().is_none()
            && self.text.source.as_ref().is_some_and(|source| {
                source.validate_region(window, bounds, max_positions)
                    == PresentedTextRegionValidation::Validated
            })
        {
            return true;
        }
        let positions = self.text_positions();
        let bounds = bounds.raw();
        positions.len() <= max_positions
            && positions.iter().all(|position| {
                let rect = position.bounds().raw();
                position.window() == window
                    && rect.x >= bounds.x
                    && rect.right() <= bounds.right()
                    && rect.y >= bounds.y
                    && rect.bottom() <= bounds.bottom()
            })
    }

    /// Replace the text positions with ones SOURCE supplies on demand.
    ///
    /// Every frame's index used to carry one position per visible character,
    /// built and sorted into buckets as the frame was composed, although only
    /// a pointer query ever reads them (GNU hit-tests its current matrix on
    /// demand). The source is expected to produce exactly what the eager
    /// index would have been built with. Sources may answer window-local hits
    /// without materializing positions; serialization and equality still build
    /// the eager positions. Invalid geometry is logged and yields no text
    /// position, where the eager index refused the frame.
    #[must_use]
    pub fn with_deferred_text(
        mut self,
        source: std::sync::Arc<dyn PresentedTextPositionSource>,
    ) -> Self {
        self.text = PresentedTextIndex::deferred(source);
        self
    }

    /// Whether the text positions are still to be built.
    #[must_use]
    pub fn text_deferred(&self) -> bool {
        self.text.built.get().is_none()
    }

    #[must_use]
    pub fn string_positions(&self) -> &[PresentedStringPosition] {
        &self.string_positions
    }

    /// Pointer regions this index would examine for a hit at `(x, y)`.
    ///
    /// Separate from [`Self::candidate_count`] because the pointer buckets are
    /// derived from a different vector; a pruning claim proved
    /// against the semantic buckets says nothing about them.
    #[cfg(test)]
    pub(crate) fn pointer_candidate_count(&self, x: f32, y: f32) -> usize {
        let mut count = 0;
        for_each_presented_hit_candidate(
            &self.nontext_buckets().pointers,
            x,
            y,
            |index| self.pointer_regions[index].bounds(),
            |_| count += 1,
        );
        count
    }

    /// Pointer regions this index holds, however many buckets they landed in.
    #[cfg(test)]
    pub(crate) fn pointer_index_entry_count(&self) -> usize {
        self.nontext_buckets()
            .pointers
            .iter()
            .map(|bucket| bucket.candidates.len())
            .sum()
    }

    #[cfg(test)]
    pub(crate) fn candidate_count(&self, x: f32, y: f32) -> usize {
        let mut count = 0;
        for_each_presented_hit_candidate(
            &self.nontext_buckets().regions,
            x,
            y,
            |index| self.regions[index].bounds,
            |_| count += 1,
        );
        for_each_presented_hit_candidate(
            &self.nontext_buckets().resize_handles,
            x,
            y,
            |index| self.resize_handles[index].bounds,
            |_| count += 1,
        );
        let text = self.text.parts();
        for_each_presented_hit_candidate(
            &text.buckets,
            x,
            y,
            |index| text.positions[index].bounds,
            |_| count += 1,
        );
        for_each_presented_hit_candidate(
            &self.nontext_buckets().strings,
            x,
            y,
            |index| self.string_positions[index].bounds,
            |_| count += 1,
        );
        count
    }
}

fn build_presented_hit_buckets(
    entries: impl Iterator<Item = (usize, FrameRect)>,
) -> Vec<PresentedHitBucket> {
    let mut entries = entries
        .map(|(index, bounds)| (bounds.y(), bounds.y() + bounds.height(), index, bounds))
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| {
        left.0
            .total_cmp(&right.0)
            .then(left.1.total_cmp(&right.1))
            .then(left.2.cmp(&right.2))
    });
    // Each (top, bottom) run of the sorted entries becomes one bucket. The run
    // is re-sorted by `x` in place, so every candidate's bounds travel with the
    // entry: the previous shape kept a side `HashMap<usize, FrameRect>` and the
    // comparator hashed both indices on every comparison, which made bucket
    // construction O(n log n) SipHash lookups on a per-frame path.
    let mut runs: Vec<(f32, f32, usize, usize)> = Vec::new();
    for (position, (top, bottom, _, _)) in entries.iter().enumerate() {
        match runs.last_mut() {
            Some(run) if run.0.total_cmp(top).is_eq() && run.1.total_cmp(bottom).is_eq() => {
                run.3 = position + 1;
            }
            _ => runs.push((*top, *bottom, position, position + 1)),
        }
    }

    let mut buckets: Vec<PresentedHitBucket> = Vec::with_capacity(runs.len());
    let mut prefix_max_bottom = 0.0_f32;
    for (top, bottom, start, end) in runs {
        let run = &mut entries[start..end];
        run.sort_by(|left, right| {
            left.3
                .x()
                .total_cmp(&right.3.x())
                .then(left.2.cmp(&right.2))
        });
        prefix_max_bottom = prefix_max_bottom.max(bottom);
        let mut running_right = 0.0_f32;
        let prefix_max_right = run
            .iter()
            .map(|(_, _, _, bounds)| {
                running_right = running_right.max(bounds.x() + bounds.width());
                running_right
            })
            .collect();
        buckets.push(PresentedHitBucket {
            top,
            bottom,
            prefix_max_bottom,
            candidates: run.iter().map(|(_, _, index, _)| *index).collect(),
            prefix_max_right,
        });
    }
    buckets
}

fn for_each_presented_hit_candidate(
    buckets: &[PresentedHitBucket],
    x: f32,
    y: f32,
    bounds: impl Fn(usize) -> FrameRect,
    mut visit: impl FnMut(usize),
) {
    let mut bucket_end = buckets.partition_point(|bucket| bucket.top <= y);
    while bucket_end > 0 {
        let bucket = &buckets[bucket_end - 1];
        if bucket.prefix_max_bottom <= y {
            break;
        }
        if y < bucket.bottom {
            let mut candidate_end = bucket
                .candidates
                .partition_point(|&index| bounds(index).x() <= x);
            while candidate_end > 0 {
                let position = candidate_end - 1;
                if bucket.prefix_max_right[position] <= x {
                    break;
                }
                let index = bucket.candidates[position];
                if contains(bounds(index), x, y) {
                    visit(index);
                }
                candidate_end -= 1;
            }
        }
        bucket_end -= 1;
    }
}

fn best_presented_hit_candidate<Key: Ord>(
    buckets: &[PresentedHitBucket],
    x: f32,
    y: f32,
    bounds: impl Fn(usize) -> FrameRect,
    key: impl Fn(usize) -> Key,
) -> Option<usize> {
    let mut best: Option<(usize, Key)> = None;
    for_each_presented_hit_candidate(buckets, x, y, bounds, |index| {
        let candidate_key = key(index);
        if best
            .as_ref()
            .is_none_or(|(_, best_key)| &candidate_key > best_key)
        {
            best = Some((index, candidate_key));
        }
    });
    best.map(|(index, _)| index)
}

fn contains(bounds: FrameRect, x: f32, y: f32) -> bool {
    x >= bounds.x()
        && x < bounds.x() + bounds.width()
        && y >= bounds.y()
        && y < bounds.y() + bounds.height()
}

/// Sub-pixel tolerance for semantic containment.
///
/// Position and region geometry is produced independently in logical pixels:
/// on a fractional-scale output (e.g. 1.75) a 12-physical-pixel glyph is
/// 6.857142857 logical pixels wide, so a glyph edge that is mathematically on
/// the region boundary can land a fraction of an f32 ulp past it. Comparing
/// exactly would reject a coherent frame, and a rejected frame is never
/// displayed. The tolerance is far below one physical pixel at any supported
/// scale, so a real placement error still fails. `glyph_matrix` uses the same
/// epsilon when it validates that every window region fits its window.
const CONTAINMENT_EPSILON: f32 = 0.01;

fn rect_contains_rect(outer: FrameRect, inner: FrameRect) -> bool {
    inner.x() + CONTAINMENT_EPSILON >= outer.x()
        && inner.y() + CONTAINMENT_EPSILON >= outer.y()
        && inner.x() + inner.width() <= outer.x() + outer.width() + CONTAINMENT_EPSILON
        && inner.y() + inner.height() <= outer.y() + outer.height() + CONTAINMENT_EPSILON
}

fn find_presented_pointer_candidate<'a>(
    regions: &'a [PresentedPointerRegion],
    buckets: &[PresentedHitBucket],
    x: f32,
    y: f32,
) -> Option<&'a PresentedPointerRegion> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let mut best = None;
    for_each_presented_hit_candidate(
        buckets,
        x,
        y,
        |index| regions[index].bounds(),
        |index| best = Some(best.map_or(index, |current: usize| current.min(index))),
    );
    best.map(|index| &regions[index])
}

/// Presentation-local index of one transient pointer appearance.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(transparent)]
pub struct PointerAppearanceId(u32);

impl PointerAppearanceId {
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl TryFrom<usize> for PointerAppearanceId {
    type Error = PointerAppearanceIdOverflow;

    fn try_from(value: usize) -> Result<Self, Self::Error> {
        u32::try_from(value)
            .map(Self)
            .map_err(|_| PointerAppearanceIdOverflow)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PointerAppearanceIdOverflow;

impl std::fmt::Display for PointerAppearanceIdOverflow {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("pointer appearance index exceeds u32")
    }
}

impl std::error::Error for PointerAppearanceIdOverflow {}

/// Transient phase selected by pointer input for an immutable presentation.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PointerAppearancePhase {
    Hover,
    Pressed,
}

/// Renderer-safe transient appearance selection.
///
/// Presentation identity stays at the runtime boundary: callers may create
/// this value only after proving that the active appearance belongs to the
/// exact [`FrameGlyphBuffer`] being rendered.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PointerAppearanceSelection {
    appearance: PointerAppearanceId,
    phase: PointerAppearancePhase,
}

impl PointerAppearanceSelection {
    #[must_use]
    pub const fn new(appearance: PointerAppearanceId, phase: PointerAppearancePhase) -> Self {
        Self { appearance, phase }
    }

    #[must_use]
    pub const fn appearance(self) -> PointerAppearanceId {
        self.appearance
    }

    #[must_use]
    pub const fn phase(self) -> PointerAppearancePhase {
        self.phase
    }
}

/// Existing presentation primitive table addressed by a paint span.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum PresentedPrimitiveKind {
    Glyph,
    Image,
}

/// Contiguous primitives redrawn with a transient pointer override.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PresentedPaintSpan {
    kind: PresentedPrimitiveKind,
    first: u32,
    len: u32,
    clip: FrameRect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hover: Option<PointerDrawMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pressed: Option<PointerDrawMode>,
}

impl PresentedPaintSpan {
    #[must_use]
    pub const fn new(kind: PresentedPrimitiveKind, first: u32, len: u32, clip: FrameRect) -> Self {
        Self {
            kind,
            first,
            len,
            clip,
            hover: None,
            pressed: None,
        }
    }

    #[must_use]
    pub const fn with_modes(mut self, hover: PointerDrawMode, pressed: PointerDrawMode) -> Self {
        self.hover = Some(hover);
        self.pressed = Some(pressed);
        self
    }

    #[must_use]
    pub const fn kind(&self) -> PresentedPrimitiveKind {
        self.kind
    }

    #[must_use]
    pub const fn first(&self) -> u32 {
        self.first
    }

    #[must_use]
    pub const fn len(&self) -> u32 {
        self.len
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[must_use]
    pub const fn clip(&self) -> FrameRect {
        self.clip
    }

    #[must_use]
    pub const fn hover(&self) -> Option<PointerDrawMode> {
        self.hover
    }

    #[must_use]
    pub const fn pressed(&self) -> Option<PointerDrawMode> {
        self.pressed
    }
}

/// Source-addressed primitive paint resolved during canonical materialization.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PresentedSourcePaintSpan {
    kind: PresentedPrimitiveKind,
    row_role: crate::GlyphRowRole,
    slot: DisplaySlotId,
    #[serde(default = "source_span_default_len")]
    len: u32,
    clip: FrameRect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hover: Option<PointerDrawMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pressed: Option<PointerDrawMode>,
}

const fn source_span_default_len() -> u32 {
    1
}

impl PresentedSourcePaintSpan {
    #[must_use]
    pub const fn new(
        kind: PresentedPrimitiveKind,
        row_role: crate::GlyphRowRole,
        slot: DisplaySlotId,
        clip: FrameRect,
    ) -> Self {
        Self {
            kind,
            row_role,
            slot,
            len: 1,
            clip,
            hover: None,
            pressed: None,
        }
    }

    #[must_use]
    pub const fn new_run(
        kind: PresentedPrimitiveKind,
        row_role: crate::GlyphRowRole,
        slot: DisplaySlotId,
        len: u32,
        clip: FrameRect,
    ) -> Self {
        Self {
            kind,
            row_role,
            slot,
            len,
            clip,
            hover: None,
            pressed: None,
        }
    }

    #[must_use]
    pub const fn with_modes(mut self, hover: PointerDrawMode, pressed: PointerDrawMode) -> Self {
        self.hover = Some(hover);
        self.pressed = Some(pressed);
        self
    }

    #[must_use]
    pub const fn kind(&self) -> PresentedPrimitiveKind {
        self.kind
    }

    #[must_use]
    pub const fn slot(&self) -> DisplaySlotId {
        self.slot
    }

    #[must_use]
    pub const fn row_role(&self) -> crate::GlyphRowRole {
        self.row_role
    }

    #[must_use]
    pub const fn len(&self) -> u32 {
        self.len
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[must_use]
    pub const fn hover(&self) -> Option<PointerDrawMode> {
        self.hover
    }

    #[must_use]
    pub const fn pressed(&self) -> Option<PointerDrawMode> {
        self.pressed
    }

    #[must_use]
    pub const fn clip(&self) -> FrameRect {
        self.clip
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PointerReliefMargins {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl PointerReliefMargins {
    #[must_use]
    pub const fn new(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    #[must_use]
    pub const fn left(self) -> f32 {
        self.left
    }
    #[must_use]
    pub const fn top(self) -> f32 {
        self.top
    }
    #[must_use]
    pub const fn right(self) -> f32 {
        self.right
    }
    #[must_use]
    pub const fn bottom(self) -> f32 {
        self.bottom
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PointerReliefEdges {
    top: bool,
    left: bool,
    bottom: bool,
    right: bool,
}

impl PointerReliefEdges {
    #[must_use]
    pub const fn new(top: bool, left: bool, bottom: bool, right: bool) -> Self {
        Self {
            top,
            left,
            bottom,
            right,
        }
    }

    #[must_use]
    pub const fn top(self) -> bool {
        self.top
    }
    #[must_use]
    pub const fn left(self) -> bool {
        self.left
    }
    #[must_use]
    pub const fn bottom(self) -> bool {
        self.bottom
    }
    #[must_use]
    pub const fn right(self) -> bool {
        self.right
    }
}

/// Fully resolved GNU-style corner erasure applied after image-relief edges.
/// The producer supplies the background color and geometry; the renderer only
/// executes this paint operation.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PointerReliefCornerErase {
    color: crate::Color,
    radius: f32,
    margin: f32,
}

impl PointerReliefCornerErase {
    #[must_use]
    pub const fn new(color: crate::Color, radius: f32, margin: f32) -> Self {
        Self {
            color,
            radius,
            margin,
        }
    }

    #[must_use]
    pub const fn color(self) -> crate::Color {
        self.color
    }

    #[must_use]
    pub const fn radius(self) -> f32 {
        self.radius
    }

    #[must_use]
    pub const fn margin(self) -> f32 {
        self.margin
    }
}

/// Fully resolved image-relief geometry and colors. Semantic raised/sunken
/// policy is resolved before this renderer-safe value enters the protocol.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PointerImageRelief {
    top_left_color: crate::Color,
    bottom_right_color: crate::Color,
    thickness: f32,
    margins: PointerReliefMargins,
    edges: PointerReliefEdges,
    corner_erase: PointerReliefCornerErase,
}

impl PointerImageRelief {
    #[must_use]
    pub const fn new(
        top_left_color: crate::Color,
        bottom_right_color: crate::Color,
        thickness: f32,
        margins: PointerReliefMargins,
        edges: PointerReliefEdges,
        corner_erase: PointerReliefCornerErase,
    ) -> Self {
        Self {
            top_left_color,
            bottom_right_color,
            thickness,
            margins,
            edges,
            corner_erase,
        }
    }

    #[must_use]
    pub const fn top_left_color(self) -> crate::Color {
        self.top_left_color
    }
    #[must_use]
    pub const fn bottom_right_color(self) -> crate::Color {
        self.bottom_right_color
    }
    #[must_use]
    pub const fn thickness(self) -> f32 {
        self.thickness
    }
    #[must_use]
    pub const fn margins(self) -> PointerReliefMargins {
        self.margins
    }
    #[must_use]
    pub const fn edges(self) -> PointerReliefEdges {
        self.edges
    }

    #[must_use]
    pub const fn corner_erase(self) -> PointerReliefCornerErase {
        self.corner_erase
    }
}

/// Renderer operation selected for a hovered or pressed appearance.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum PointerDrawMode {
    Face(FaceId),
    ImageRelief(PointerImageRelief),
}

/// Paint behavior shared by one or more independent interaction regions.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct PresentedPointerAppearance {
    paint_spans: Vec<PresentedPaintSpan>,
    hover: PointerDrawMode,
    pressed: PointerDrawMode,
    #[serde(skip)]
    damage_bounds: Option<FrameRect>,
    #[serde(skip)]
    damage_rows: Vec<PresentedPointerDamageRow>,
}

impl PartialEq for PresentedPointerAppearance {
    fn eq(&self, other: &Self) -> bool {
        self.paint_spans == other.paint_spans
            && self.hover == other.hover
            && self.pressed == other.pressed
    }
}

/// One matrix row whose cached vertices can be affected by an appearance.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PresentedPointerDamageRow {
    window_id: crate::DisplayWindowId,
    row: u32,
}

impl PresentedPointerDamageRow {
    #[must_use]
    pub const fn new(window_id: crate::DisplayWindowId, row: u32) -> Self {
        Self { window_id, row }
    }

    #[must_use]
    pub const fn window_id(self) -> crate::DisplayWindowId {
        self.window_id
    }

    #[must_use]
    pub const fn row(self) -> u32 {
        self.row
    }
}

/// One appearance before its source slots become canonical primitive indices.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PresentedPointerSourceAppearance {
    paint_spans: Vec<PresentedSourcePaintSpan>,
    hover: PointerDrawMode,
    pressed: PointerDrawMode,
}

impl PresentedPointerSourceAppearance {
    #[must_use]
    pub fn new(
        paint_spans: Vec<PresentedSourcePaintSpan>,
        hover: PointerDrawMode,
        pressed: PointerDrawMode,
    ) -> Self {
        Self {
            paint_spans,
            hover,
            pressed,
        }
    }

    #[must_use]
    pub fn paint_spans(&self) -> &[PresentedSourcePaintSpan] {
        &self.paint_spans
    }

    #[must_use]
    pub const fn hover(&self) -> PointerDrawMode {
        self.hover
    }

    #[must_use]
    pub const fn pressed(&self) -> PointerDrawMode {
        self.pressed
    }
}

impl PresentedPointerAppearance {
    #[must_use]
    pub fn new(
        paint_spans: Vec<PresentedPaintSpan>,
        hover: PointerDrawMode,
        pressed: PointerDrawMode,
    ) -> Self {
        let mut appearance = Self {
            paint_spans,
            hover,
            pressed,
            damage_bounds: None,
            damage_rows: Vec::new(),
        };
        appearance.rebuild_damage_bounds();
        appearance
    }

    #[must_use]
    pub fn paint_spans(&self) -> &[PresentedPaintSpan] {
        &self.paint_spans
    }

    #[must_use]
    pub const fn hover(&self) -> PointerDrawMode {
        self.hover
    }

    #[must_use]
    pub const fn pressed(&self) -> PointerDrawMode {
        self.pressed
    }

    #[must_use]
    pub fn damage_bounds(&self) -> FrameRect {
        self.damage_bounds
            .expect("validated pointer appearance has paint bounds")
    }

    #[must_use]
    pub fn damage_rows(&self) -> &[PresentedPointerDamageRow] {
        &self.damage_rows
    }

    fn rebuild_damage_bounds(&mut self) {
        self.damage_bounds = self
            .paint_spans
            .iter()
            .map(PresentedPaintSpan::clip)
            .reduce(|left, right| {
                let x = left.x().min(right.x());
                let y = left.y().min(right.y());
                let right_edge = (left.x() + left.width()).max(right.x() + right.width());
                let bottom = (left.y() + left.height()).max(right.y() + right.height());
                FrameRect::new(x, y, right_edge - x, bottom - y)
                    .expect("union of validated pointer clips is valid")
            });
    }
}

/// Hit geometry, evaluator-owned click meaning, and renderer-owned appearance.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PresentedPointerRegion {
    owner: Option<PresentedRegionId>,
    bounds: FrameRect,
    interaction: Option<InteractionId>,
    appearance: Option<PointerAppearanceId>,
}

/// Protocol-safe pointer metadata awaiting the one canonical materialization pass.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PresentedPointerSourceMap {
    regions: Vec<PresentedPointerRegion>,
    appearances: Vec<PresentedPointerSourceAppearance>,
}

impl PresentedPointerSourceMap {
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            regions: Vec::new(),
            appearances: Vec::new(),
        }
    }

    #[must_use]
    pub fn new(
        regions: Vec<PresentedPointerRegion>,
        appearances: Vec<PresentedPointerSourceAppearance>,
    ) -> Self {
        Self {
            regions,
            appearances,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.regions.is_empty() && self.appearances.is_empty()
    }

    #[must_use]
    pub fn regions(&self) -> &[PresentedPointerRegion] {
        &self.regions
    }

    #[must_use]
    pub fn appearances(&self) -> &[PresentedPointerSourceAppearance] {
        &self.appearances
    }

    /// Append another source-addressed adapter, remapping only its local
    /// appearance IDs.  This lets independent layout producers (buffer text,
    /// frame chrome) share the one canonical primitive materialization pass.
    pub fn append(
        &mut self,
        other: PresentedPointerSourceMap,
    ) -> Result<(), PresentedPointerMapError> {
        let offset = self.appearances.len();
        let new_len = offset
            .checked_add(other.appearances.len())
            .ok_or(PresentedPointerMapError::PaintSpanOutOfRange)?;
        if new_len > u32::MAX as usize + 1 {
            return Err(PresentedPointerMapError::PaintSpanOutOfRange);
        }
        let mut remapped_regions = Vec::with_capacity(other.regions.len());
        for region in &other.regions {
            let appearance = region
                .appearance
                .map(|id| {
                    let local = usize::try_from(id.get())
                        .map_err(|_| PresentedPointerMapError::PaintSpanOutOfRange)?;
                    if local >= other.appearances.len() {
                        return Err(PresentedPointerMapError::UnknownAppearance(id));
                    }
                    PointerAppearanceId::try_from(offset + local)
                        .map_err(|_| PresentedPointerMapError::PaintSpanOutOfRange)
                })
                .transpose()?;
            let mut remapped =
                PresentedPointerRegion::new(region.bounds, region.interaction, appearance);
            remapped.owner = region.owner;
            remapped_regions.push(remapped);
        }
        self.appearances.extend(other.appearances);
        self.regions.extend(remapped_regions);
        Ok(())
    }

    pub(crate) fn resolve_against(
        &self,
        frame: &FrameGlyphBuffer,
    ) -> Result<
        (Vec<PresentedPointerRegion>, Vec<PresentedPointerAppearance>),
        PresentedPointerMapError,
    > {
        use crate::GlyphRowRole;

        #[derive(Clone, Copy, Default)]
        struct GlyphRowRoleMask(u8);
        impl GlyphRowRoleMask {
            const fn bit(role: GlyphRowRole) -> u8 {
                match role {
                    GlyphRowRole::Text => 1 << 0,
                    GlyphRowRole::TabLine => 1 << 1,
                    GlyphRowRole::HeaderLine => 1 << 2,
                    GlyphRowRole::ModeLine => 1 << 3,
                    GlyphRowRole::Minibuffer => 1 << 4,
                    GlyphRowRole::TabBar => 1 << 5,
                }
            }

            #[inline]
            fn insert(&mut self, role: GlyphRowRole) {
                self.0 |= Self::bit(role);
            }

            #[inline]
            fn contains(self, role: GlyphRowRole) -> bool {
                (self.0 & Self::bit(role)) != 0
            }
        }

        #[derive(Clone, Copy, Default)]
        struct PrimitiveKindMask(u8);
        impl PrimitiveKindMask {
            const fn bit(kind: PresentedPrimitiveKind) -> u8 {
                match kind {
                    PresentedPrimitiveKind::Glyph => 1 << 0,
                    PresentedPrimitiveKind::Image => 1 << 1,
                }
            }

            #[inline]
            fn insert(&mut self, kind: PresentedPrimitiveKind) {
                self.0 |= Self::bit(kind);
            }

            #[inline]
            fn contains(self, kind: PresentedPrimitiveKind) -> bool {
                (self.0 & Self::bit(kind)) != 0
            }
        }

        let mut referenced_roles = GlyphRowRoleMask::default();
        let mut referenced_kinds = PrimitiveKindMask::default();
        let referenced = self
            .appearances
            .iter()
            .flat_map(|appearance| appearance.paint_spans.iter())
            .map(|span| {
                referenced_roles.insert(span.row_role);
                referenced_kinds.insert(span.kind);
                (span.kind, span.row_role, span.slot)
            })
            .collect::<rustc_hash::FxHashSet<_>>();
        let mut primitive_index =
            rustc_hash::FxHashMap::with_capacity_and_hasher(referenced.len(), Default::default());
        if !referenced.is_empty() {
            for (index, primitive) in frame.glyphs.iter().enumerate() {
                let Some(row_role) = primitive.row_role() else {
                    continue;
                };
                if !referenced_roles.contains(row_role) {
                    continue;
                }
                let kind = match primitive {
                    FrameGlyph::Char { .. } | FrameGlyph::Stretch { .. } => {
                        PresentedPrimitiveKind::Glyph
                    }
                    FrameGlyph::Image { .. } => PresentedPrimitiveKind::Image,
                    _ => continue,
                };
                if !referenced_kinds.contains(kind) {
                    continue;
                }
                let Some(slot) = primitive.slot_id() else {
                    continue;
                };
                if !referenced.contains(&(kind, row_role, slot)) {
                    continue;
                }
                if let Some(previous_index) = primitive_index.insert((kind, row_role, slot), index)
                {
                    tracing::error!(
                        ?kind,
                        ?row_role,
                        ?slot,
                        previous_index,
                        index,
                        previous = ?frame.glyphs[previous_index],
                        duplicate = ?primitive,
                        "presented pointer source identity resolves to multiple materialized primitives"
                    );
                    return Err(PresentedPointerMapError::DuplicateSourceIdentity {
                        kind,
                        row_role,
                        slot,
                    });
                }
            }
        }
        let mut resolved_appearances = Vec::new();
        let mut appearance_remap = Vec::with_capacity(self.appearances.len());
        for appearance in &self.appearances {
            let mut seen = rustc_hash::FxHashSet::default();
            let mut paint_spans: Vec<PresentedPaintSpan> = Vec::new();
            for source_span in &appearance.paint_spans {
                let Some(&index) = primitive_index.get(&(
                    source_span.kind,
                    source_span.row_role,
                    source_span.slot,
                )) else {
                    continue;
                };
                if !seen.insert(index) {
                    continue;
                }
                let first = u32::try_from(index)
                    .map_err(|_| PresentedPointerMapError::PaintSpanOutOfRange)?;
                let len = source_span.len;
                let end = index
                    .checked_add(len as usize)
                    .ok_or(PresentedPointerMapError::PaintSpanOutOfRange)?;
                let primitives = frame
                    .glyphs
                    .get(index..end)
                    .ok_or(PresentedPointerMapError::PaintSpanOutOfRange)?;
                let compatible = primitives.iter().all(|primitive| {
                    let same_source_row = primitive.slot_id().is_some_and(|slot| {
                        slot.window_id == source_span.slot.window_id
                            && slot.row == source_span.slot.row
                    }) && primitive.row_role() == Some(source_span.row_role);
                    same_source_row
                        && match source_span.kind {
                            PresentedPrimitiveKind::Glyph => matches!(
                                primitive,
                                FrameGlyph::Char { .. } | FrameGlyph::Stretch { .. }
                            ),
                            PresentedPrimitiveKind::Image => {
                                matches!(primitive, FrameGlyph::Image { .. })
                            }
                        }
                });
                if !compatible {
                    return Err(PresentedPointerMapError::PrimitiveKindMismatch);
                }
                let mut next =
                    PresentedPaintSpan::new(source_span.kind, first, len, source_span.clip);
                if let (Some(hover), Some(pressed)) = (source_span.hover, source_span.pressed) {
                    next = next.with_modes(hover, pressed);
                }
                if let Some(previous) = paint_spans.last_mut()
                    && previous.kind == next.kind
                    && previous.clip == next.clip
                    && previous.hover == next.hover
                    && previous.pressed == next.pressed
                    && previous.first + previous.len == next.first
                {
                    previous.len = previous
                        .len
                        .checked_add(next.len)
                        .ok_or(PresentedPointerMapError::PaintSpanOutOfRange)?;
                } else {
                    paint_spans.push(next);
                }
            }
            if paint_spans.is_empty() {
                appearance_remap.push(None);
            } else {
                let id = PointerAppearanceId::try_from(resolved_appearances.len())
                    .map_err(|_| PresentedPointerMapError::PaintSpanOutOfRange)?;
                appearance_remap.push(Some(id));
                resolved_appearances.push(PresentedPointerAppearance::new(
                    paint_spans,
                    appearance.hover,
                    appearance.pressed,
                ));
            }
        }

        let mut regions = Vec::with_capacity(self.regions.len());
        for region in &self.regions {
            let appearance = if let Some(id) = region.appearance {
                let index = usize::try_from(id.get())
                    .map_err(|_| PresentedPointerMapError::UnknownAppearance(id))?;
                *appearance_remap
                    .get(index)
                    .ok_or(PresentedPointerMapError::UnknownAppearance(id))?
            } else {
                None
            };
            if region.interaction.is_none() && appearance.is_none() {
                continue;
            }
            let mut resolved =
                PresentedPointerRegion::new(region.bounds, region.interaction, appearance);
            resolved.owner = region.owner;
            regions.push(resolved);
        }
        Ok((regions, resolved_appearances))
    }
}

impl PresentedPointerRegion {
    #[must_use]
    pub const fn new(
        bounds: FrameRect,
        interaction: Option<InteractionId>,
        appearance: Option<PointerAppearanceId>,
    ) -> Self {
        Self {
            owner: None,
            bounds,
            interaction,
            appearance,
        }
    }

    #[must_use]
    pub const fn new_owned(
        owner: PresentedRegionId,
        bounds: FrameRect,
        interaction: Option<InteractionId>,
        appearance: Option<PointerAppearanceId>,
    ) -> Self {
        Self {
            owner: Some(owner),
            bounds,
            interaction,
            appearance,
        }
    }

    #[must_use]
    pub const fn owner(&self) -> Option<PresentedRegionId> {
        self.owner
    }

    #[must_use]
    pub const fn bounds(&self) -> FrameRect {
        self.bounds
    }

    #[must_use]
    pub const fn interaction(&self) -> Option<InteractionId> {
        self.interaction
    }

    #[must_use]
    pub const fn appearance(&self) -> Option<PointerAppearanceId> {
        self.appearance
    }
}

/// Cross-field limits supplied by the completed presentation.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PointerMapValidationContext<'a> {
    frame_buffer: &'a FrameGlyphBuffer,
}

impl<'a> PointerMapValidationContext<'a> {
    pub(crate) fn from_frame_buffer(
        frame_buffer: &'a FrameGlyphBuffer,
    ) -> Result<Self, PresentedPointerMapError> {
        FrameSize::new(frame_buffer.width, frame_buffer.height)
            .map_err(|_| PresentedPointerMapError::InvalidFrameGeometry)?;
        Ok(Self { frame_buffer })
    }

    fn frame(self) -> FrameSize {
        FrameSize::new(self.frame_buffer.width, self.frame_buffer.height)
            .expect("validation context checked frame dimensions")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresentedPointerMapError {
    Semantic(PresentedHitError),
    UnknownAppearance(PointerAppearanceId),
    MissingRegionBehavior,
    MissingSourceMap,
    EmptyAppearance,
    EmptyPaintSpan,
    OverlappingPaintSpans,
    PaintSpanOutOfRange,
    InvalidRegionGeometry,
    InvalidClipGeometry,
    InvalidFrameGeometry,
    RegionOutsideFrame,
    ClipOutsideFrame,
    PrimitiveKindMismatch,
    DuplicateSourceIdentity {
        kind: PresentedPrimitiveKind,
        row_role: crate::GlyphRowRole,
        slot: DisplaySlotId,
    },
    UnknownFace(FaceId),
    InvalidImageRelief,
    IncompleteSpanModes,
}

impl From<PresentedHitError> for PresentedPointerMapError {
    fn from(error: PresentedHitError) -> Self {
        Self::Semantic(error)
    }
}

impl std::fmt::Display for PresentedPointerMapError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "invalid presented pointer map: {self:?}")
    }
}

impl std::error::Error for PresentedPointerMapError {}

/// Intrinsically valid pointer metadata for one immutable presentation.
///
/// Deserialization validates internal geometry, indices, and references only.
/// Renderer-safe contextual validity is established atomically when the map is
/// installed through [`FrameGlyphBuffer::install_presented_pointer_map`].
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct PresentedPointerMap {
    regions: Vec<PresentedPointerRegion>,
    appearances: Vec<PresentedPointerAppearance>,
}

impl PresentedPointerMap {
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            regions: Vec::new(),
            appearances: Vec::new(),
        }
    }

    pub(crate) fn from_parts(
        regions: Vec<PresentedPointerRegion>,
        appearances: Vec<PresentedPointerAppearance>,
    ) -> Result<Self, PresentedPointerMapError> {
        let mut map = Self {
            regions,
            appearances,
        };
        map.validate_intrinsic()?;
        map.rebuild_damage_bounds();
        Ok(map)
    }

    /// Revalidates snapshot-dependent references after transport.
    pub(crate) fn validate_against(
        &self,
        context: PointerMapValidationContext<'_>,
    ) -> Result<(), PresentedPointerMapError> {
        let frame = context.frame();
        for region in &self.regions {
            if !rect_is_within_frame(region.bounds, frame) {
                return Err(PresentedPointerMapError::RegionOutsideFrame);
            }
        }

        for appearance in &self.appearances {
            validate_mode(appearance.hover, context.frame_buffer)?;
            validate_mode(appearance.pressed, context.frame_buffer)?;
            for span in &appearance.paint_spans {
                if span.hover.is_some() != span.pressed.is_some() {
                    return Err(PresentedPointerMapError::IncompleteSpanModes);
                }
                if let Some(hover) = span.hover {
                    validate_mode(hover, context.frame_buffer)?;
                }
                if let Some(pressed) = span.pressed {
                    validate_mode(pressed, context.frame_buffer)?;
                }
                if !rect_is_within_frame(span.clip, frame) {
                    return Err(PresentedPointerMapError::ClipOutsideFrame);
                }
                let end = span
                    .first
                    .checked_add(span.len)
                    .ok_or(PresentedPointerMapError::PaintSpanOutOfRange)?;
                let (Ok(first), Ok(end)) = (usize::try_from(span.first), usize::try_from(end))
                else {
                    return Err(PresentedPointerMapError::PaintSpanOutOfRange);
                };
                let Some(primitives) = context.frame_buffer.glyphs.get(first..end) else {
                    return Err(PresentedPointerMapError::PaintSpanOutOfRange);
                };
                let matches_kind = match span.kind {
                    PresentedPrimitiveKind::Glyph => primitives.iter().all(|primitive| {
                        matches!(
                            primitive,
                            FrameGlyph::Char { .. } | FrameGlyph::Stretch { .. }
                        )
                    }),
                    PresentedPrimitiveKind::Image => primitives
                        .iter()
                        .all(|primitive| matches!(primitive, FrameGlyph::Image { .. })),
                };
                if !matches_kind {
                    return Err(PresentedPointerMapError::PrimitiveKindMismatch);
                }
            }
        }

        Ok(())
    }

    pub(crate) fn rebuild_damage_index(&mut self, frame: &FrameGlyphBuffer) {
        for appearance in &mut self.appearances {
            appearance.rebuild_damage_bounds();
            appearance.damage_rows.clear();
            for span in &appearance.paint_spans {
                let first = span.first as usize;
                let end = first + span.len as usize;
                for primitive in &frame.glyphs[first..end] {
                    let slot = match primitive {
                        FrameGlyph::Char { slot_id, .. } | FrameGlyph::Stretch { slot_id, .. } => {
                            Some(*slot_id)
                        }
                        FrameGlyph::Image {
                            slot_id: Some(slot_id),
                            ..
                        } => Some(*slot_id),
                        _ => None,
                    };
                    if let Some(slot) = slot {
                        let row = PresentedPointerDamageRow::new(slot.window_id, slot.row);
                        appearance.damage_rows.push(row);
                    }
                }
            }
            appearance
                .damage_rows
                .sort_unstable_by_key(|row| (row.window_id().get(), row.row()));
            appearance.damage_rows.dedup();
        }
    }

    fn rebuild_damage_bounds(&mut self) {
        for appearance in &mut self.appearances {
            appearance.rebuild_damage_bounds();
        }
    }

    fn validate_intrinsic(&self) -> Result<(), PresentedPointerMapError> {
        for region in &self.regions {
            if !rect_has_valid_geometry(region.bounds) {
                return Err(PresentedPointerMapError::InvalidRegionGeometry);
            }
            if region.interaction.is_none() && region.appearance.is_none() {
                return Err(PresentedPointerMapError::MissingRegionBehavior);
            }
            if let Some(appearance) = region.appearance
                && usize::try_from(appearance.get())
                    .map_or(true, |index| index >= self.appearances.len())
            {
                return Err(PresentedPointerMapError::UnknownAppearance(appearance));
            }
        }

        for appearance in &self.appearances {
            if appearance.paint_spans.is_empty() {
                return Err(PresentedPointerMapError::EmptyAppearance);
            }
            for span in &appearance.paint_spans {
                if span.hover.is_some() != span.pressed.is_some() {
                    return Err(PresentedPointerMapError::IncompleteSpanModes);
                }
                if span.len == 0 {
                    return Err(PresentedPointerMapError::EmptyPaintSpan);
                }
                if !rect_has_valid_geometry(span.clip) {
                    return Err(PresentedPointerMapError::InvalidClipGeometry);
                }
                if span.first.checked_add(span.len).is_none() {
                    return Err(PresentedPointerMapError::PaintSpanOutOfRange);
                }
            }
            let mut intervals = appearance
                .paint_spans
                .iter()
                .map(|span| (span.first, span.first + span.len))
                .collect::<Vec<_>>();
            intervals.sort_unstable_by_key(|&(first, end)| (first, end));
            for pair in intervals.windows(2) {
                if pair[1].0 < pair[0].1 {
                    return Err(PresentedPointerMapError::OverlappingPaintSpans);
                }
            }
        }

        Ok(())
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.regions.is_empty() && self.appearances.is_empty()
    }

    #[must_use]
    pub fn regions(&self) -> &[PresentedPointerRegion] {
        &self.regions
    }

    #[must_use]
    pub fn appearances(&self) -> &[PresentedPointerAppearance] {
        &self.appearances
    }

    #[must_use]
    pub fn appearance(&self, id: PointerAppearanceId) -> Option<&PresentedPointerAppearance> {
        usize::try_from(id.get())
            .ok()
            .and_then(|index| self.appearances.get(index))
    }
}

#[derive(serde::Deserialize)]
struct RawPresentedPointerMap {
    regions: Vec<PresentedPointerRegion>,
    appearances: Vec<PresentedPointerAppearance>,
}

impl<'de> serde::Deserialize<'de> for PresentedPointerMap {
    fn deserialize<Deserializer>(deserializer: Deserializer) -> Result<Self, Deserializer::Error>
    where
        Deserializer: serde::Deserializer<'de>,
    {
        let raw = <RawPresentedPointerMap as serde::Deserialize>::deserialize(deserializer)?;
        let mut map = Self {
            regions: raw.regions,
            appearances: raw.appearances,
        };
        map.validate_intrinsic().map_err(serde::de::Error::custom)?;
        map.rebuild_damage_bounds();
        Ok(map)
    }
}

fn validate_mode(
    mode: PointerDrawMode,
    frame_buffer: &FrameGlyphBuffer,
) -> Result<(), PresentedPointerMapError> {
    match mode {
        PointerDrawMode::Face(face_id) if !frame_buffer.faces.contains_key(&face_id) => {
            return Err(PresentedPointerMapError::UnknownFace(face_id));
        }
        PointerDrawMode::ImageRelief(relief) if !image_relief_is_valid(relief) => {
            return Err(PresentedPointerMapError::InvalidImageRelief);
        }
        PointerDrawMode::Face(_) | PointerDrawMode::ImageRelief(_) => {}
    }
    Ok(())
}

fn image_relief_is_valid(relief: PointerImageRelief) -> bool {
    let corner_erase = relief.corner_erase();
    let colors = [
        relief.top_left_color(),
        relief.bottom_right_color(),
        corner_erase.color(),
    ];
    let margins = relief.margins();
    colors.into_iter().all(|color| {
        [color.r, color.g, color.b, color.a]
            .into_iter()
            .all(f32::is_finite)
    }) && relief.thickness().is_finite()
        && relief.thickness() >= 0.0
        && corner_erase.radius().is_finite()
        && corner_erase.radius() > 0.0
        && corner_erase.margin().is_finite()
        && corner_erase.margin() >= 0.0
        && [
            margins.left(),
            margins.top(),
            margins.right(),
            margins.bottom(),
        ]
        .into_iter()
        .all(|margin| margin.is_finite() && margin >= 0.0)
}

fn rect_is_within_frame(rect: FrameRect, frame: FrameSize) -> bool {
    rect_has_valid_geometry(rect)
        && rect.x() + rect.width() <= frame.width()
        && rect.y() + rect.height() <= frame.height()
}

fn rect_has_valid_geometry(rect: FrameRect) -> bool {
    rect.x().is_finite()
        && rect.y().is_finite()
        && rect.width().is_finite()
        && rect.height().is_finite()
        && rect.x() >= 0.0
        && rect.y() >= 0.0
        && rect.width() >= 0.0
        && rect.height() >= 0.0
        && (rect.x() + rect.width()).is_finite()
        && (rect.y() + rect.height()).is_finite()
}

mod scroll;

#[cfg(test)]
#[path = "presented_pointer/tests/presented_pointer_test.rs"]
mod tests;

#[cfg(test)]
#[path = "presented_pointer/tests/row_hit_test.rs"]
mod row_hit_test;

#[cfg(test)]
#[path = "presented_pointer/tests/nontext_buckets_test.rs"]
mod nontext_buckets_test;
