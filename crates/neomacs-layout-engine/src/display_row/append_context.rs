use crate::composition::{
    TextClusterTail, base_width_cols, continues_cluster, continues_complex_run,
    last_text_cluster_tail_with_face_in_glyphs,
};
use crate::display_row::DisplayRowSourceRenderRequest;
use crate::display_row::builder::{
    DisplayRowAppendStartPolicy, DisplayRowPosition, DisplayTabPolicy,
};
use crate::display_row::face_state::DisplayRowActiveFaceState;
use crate::display_row::geometry::{
    DisplayRowGeometry, DisplayRowGeometryState, DisplayRowMaxX, DisplayRowTextAreaOrigin,
};
use crate::display_row::metrics::{DisplayRowFallbackMetrics, DisplayRowMeasuredFaceMetrics};
use crate::display_row::render_state::DisplayRowRenderBounds;
use crate::display_row::text_output::TextRowOutput;
use crate::font::frame_fonts::FrameFonts;
use crate::neovm_bridge::ResolvedFace;
use crate::types::LineWrapMode;
use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
use neomacs_display_protocol::glyph_matrix::Glyph;
use neomacs_display_protocol::glyph_matrix::GlyphArea;
use neomacs_display_protocol::types::FaceId;
use neovm_core::emacs_core::image_catalog::ImageScaleEnvironment;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayRowAppendPlacement {
    row: usize,
    y: f32,
    glyph_y: f32,
}

impl DisplayRowAppendPlacement {
    fn new(row: usize, y: f32, glyph_y: f32) -> Self {
        Self { row, y, glyph_y }
    }

    pub(crate) fn from_geometry_state(
        geometry: &DisplayRowGeometryState,
        glyph_y_offset: f32,
    ) -> Self {
        Self::new(
            geometry.row(),
            geometry.y(),
            geometry.glyph_y(glyph_y_offset),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayRowAppendArea {
    content_x: f32,
    width: f32,
    text_width: f32,
    line_number_width: f32,
    /// Width of the terminal vertical-border column this window leaves for
    /// the border glyph (`reserve_terminal_right_border_col`).  GNU subtracts
    /// it from `it->last_visible_x` for a non-rightmost TTY window
    /// (src/xdisp.c:3524-3527); the `:extend` line fill stops before it.
    line_end_border_width: f32,
}

impl DisplayRowAppendArea {
    pub(crate) fn new(
        content_x: f32,
        width: f32,
        text_width: f32,
        line_number_width: f32,
        line_end_border_width: f32,
    ) -> Self {
        Self {
            content_x,
            width,
            text_width,
            line_number_width,
            line_end_border_width,
        }
    }

    pub(crate) fn content_x(self) -> f32 {
        self.content_x
    }

    pub(crate) fn width(self) -> f32 {
        self.width
    }

    pub(crate) fn text_width(self) -> f32 {
        self.text_width
    }

    pub(crate) fn line_number_width(self) -> f32 {
        self.line_number_width
    }

    /// Left edge of the complete TEXT_AREA, including a structural display
    /// line-number prefix.  `content_x` is the ordinary buffer body's start,
    /// so the prefix sits between the two.  This is the one place the append
    /// context computes the edge: GNU's `it->current_x` counts the prefix
    /// (it is produced as glyphs, `maybe_produce_line_number`,
    /// src/xdisp.c:25701), so both hscroll truncation and the window-local
    /// extent an overflowing glyph is measured against start here.
    pub(crate) fn text_area_left(self) -> f32 {
        self.content_x - self.line_number_width
    }

    pub(crate) fn right_edge(self) -> f32 {
        self.content_x() + self.width()
    }

    fn full_text_width(self) -> Self {
        Self {
            width: (self.text_width() - self.line_number_width()).max(0.0),
            ..self
        }
    }

    /// GNU `it->last_visible_x` for the text area: the full text width minus
    /// the terminal border column the window reserves for the border glyph.
    /// `extend_face_to_end_of_line` fills exactly to this edge, so the fill
    /// stops before the vertical border cell instead of running under it.
    fn line_end_fill_width(self) -> f32 {
        (self.text_width() - self.line_number_width() - self.line_end_border_width).max(0.0)
    }
}

/// Capacity of one structural margin glyph area.  Both logical columns and
/// the authoritative pixel extent are kept because font advances are concrete
/// while window geometry is allocated in canonical frame columns.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct DisplayMarginAreaCapacity {
    columns: usize,
    width_px: f32,
}

impl DisplayMarginAreaCapacity {
    pub(crate) fn new(columns: usize, width_px: f32) -> Self {
        Self {
            columns,
            width_px: width_px.max(0.0),
        }
    }

    pub(crate) fn columns(self) -> usize {
        self.columns
    }

    pub(crate) fn width_px(self) -> f32 {
        self.width_px
    }

    pub(crate) fn is_empty(self) -> bool {
        self.columns == 0 || self.width_px <= 0.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct DisplayRowMarginAreas {
    left: DisplayMarginAreaCapacity,
    right: DisplayMarginAreaCapacity,
}

impl DisplayRowMarginAreas {
    fn new(left: DisplayMarginAreaCapacity, right: DisplayMarginAreaCapacity) -> Self {
        Self { left, right }
    }

    fn capacity(self, area: GlyphArea) -> Option<DisplayMarginAreaCapacity> {
        match area {
            GlyphArea::LeftMargin => Some(self.left),
            GlyphArea::RightMargin => Some(self.right),
            GlyphArea::Text => None,
        }
    }
}

/// GNU `it->line_wrap` for the row an append surface serves.
///
/// `init_iterator` resolves the window's wrap method ONCE, before any glyph is
/// produced (src/xdisp.c:3414-3426, emacs-31.1):
///
/// ```c
///   /* Are lines in the display truncated?  */
///   if (TRUNCATE != 0)
///     it->line_wrap = TRUNCATE;
///   if (base_face_id == DEFAULT_FACE_ID
///       && !it->w->hscroll
///       && (WINDOW_FULL_WIDTH_P (it->w)
///           || NILP (Vtruncate_partial_width_windows)
///           || (FIXNUMP (Vtruncate_partial_width_windows)
///               && (XFIXNUM (Vtruncate_partial_width_windows)
///                   <= WINDOW_TOTAL_COLS (it->w))))
///       && NILP (BVAR (current_buffer, truncate_lines)))
///     it->line_wrap = NILP (BVAR (current_buffer, word_wrap))
///       ? WINDOW_WRAP : WORD_WRAP;
/// ```
///
/// `enum line_wrap_method { TRUNCATE, WORD_WRAP, WINDOW_WRAP }`
/// (src/dispextern.h:2325-2330) is THREE-valued, and the distinction is not
/// cosmetic: `produce_image_glyph` crops a wide image glyph only when
/// `line_wrap != WORD_WRAP` (:32493-32508) and `display_line` can only move a
/// preceding word down with the element that did not fit when it saved a
/// `wrap_it` break candidate, which it does under WORD_WRAP alone
/// (:26091-26116 and :26379-26406).
///
/// [`crate::types::LineWrapMode`] collapses GNU's two wrapping methods into
/// one `Wrap`, so a row needs this resolved form before it can decide either
/// rule.  The resolution happens once, where the surface is built from
/// `WindowParams`; every row appended into that surface inherits it, exactly
/// as every row GNU's iterator produces inherits one `it->line_wrap`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DisplayRowLineWrap {
    /// GNU `TRUNCATE`: text past the right edge is dropped.
    Truncate,
    /// GNU `WINDOW_WRAP`: text wraps at the edge, whatever it lands on.
    WindowWrap,
    /// GNU `WORD_WRAP`: text wraps at a recorded word boundary, and an
    /// element that does not fit may take the word before it along.
    WordWrap,
}

impl DisplayRowLineWrap {
    /// GNU's resolution above, from the two inputs Neomacs keeps in
    /// `WindowParams`: the effective truncate/wrap mode and the buffer's
    /// `word-wrap`.  `truncate-lines` wins, which is why GNU tests it inside
    /// the WORD_WRAP arm's condition rather than before it.
    pub(crate) const fn for_window(wrap_mode: LineWrapMode, word_wrap: bool) -> Self {
        match (wrap_mode, word_wrap) {
            (LineWrapMode::Truncate, _) => Self::Truncate,
            (LineWrapMode::Wrap, false) => Self::WindowWrap,
            (LineWrapMode::Wrap, true) => Self::WordWrap,
        }
    }

    /// A row that is not the buffer body's own wrapping row.
    ///
    /// Two GNU paths answer TRUNCATE, and every such row is one of them.  A
    /// mode, header or tab line is initialized with its own base face id, so
    /// `init_iterator` never raises it above TRUNCATE (`display_mode_line`,
    /// src/xdisp.c:28145 vs :3416).  A bounded structural fragment -- the
    /// line-number gutter, a truncation or continuation marker -- has no
    /// continuation row to wrap onto at all.
    pub(crate) const fn chrome_row() -> Self {
        Self::Truncate
    }

    /// Does this row continue past its right edge at all?
    pub(crate) const fn wraps(self) -> bool {
        !matches!(self, Self::Truncate)
    }

    /// GNU `it->line_wrap == WORD_WRAP`: the row may be moved back to a
    /// recorded word boundary, so a glyph that does not fit must keep its real
    /// width for `display_line` to measure.
    pub(crate) const fn is_word_wrap(self) -> bool {
        matches!(self, Self::WordWrap)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DisplayRowAppendSurface {
    /// Usable viewport height for window-fitted media, excluding window chrome.
    pub(crate) body_height: Option<f32>,
    area: DisplayRowAppendArea,
    margin_areas: DisplayRowMarginAreas,
    tab_policy: DisplayTabPolicy,
    image_scale_environment: ImageScaleEnvironment,
    line_wrap: DisplayRowLineWrap,
    right_edge_marker_column: RightEdgeMarkerColumn,
}

/// Whether this surface kept the row's last column free for a truncation `$`
/// or continuation `\`, instead of letting body text reach the window edge.
///
/// GNU never reserves: `display_line` fills every column and then OVERWRITES
/// the last glyph with the special one (`produce_special_glyphs` at
/// src/xdisp.c:26611-26632), so the character under the marker is one the row
/// really produced.  This port reserves on a terminal frame with no right
/// fringe, so the character under the marker is one the row STOPPED before --
/// and it is the same character, which is why the reservation is exactly the
/// condition under which the marker's column needs a slot of its own.  Where
/// nothing is reserved (window-system frames, where GNU marks truncation in the
/// fringe instead), the last column carries a real glyph and answers for itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RightEdgeMarkerColumn {
    #[default]
    NotReserved,
    Reserved,
}

impl RightEdgeMarkerColumn {
    pub(crate) fn is_reserved(self) -> bool {
        matches!(self, Self::Reserved)
    }
}

impl DisplayRowAppendSurface {
    /// `line_wrap` is required: a row appended into this surface decides
    /// GNU's image-crop rule with it (`DisplayImageOverflowAction`), and a
    /// default would silently mean `Truncate` for a wrapping window.
    pub(crate) fn new(
        area: DisplayRowAppendArea,
        tab_policy: DisplayTabPolicy,
        line_wrap: DisplayRowLineWrap,
    ) -> Self {
        Self {
            area,
            body_height: None,
            margin_areas: DisplayRowMarginAreas::default(),
            tab_policy,
            image_scale_environment: ImageScaleEnvironment::default(),
            line_wrap,
            right_edge_marker_column: RightEdgeMarkerColumn::NotReserved,
        }
    }

    pub(crate) fn line_wrap(&self) -> DisplayRowLineWrap {
        self.line_wrap
    }

    pub(crate) fn with_right_edge_marker_column(
        mut self,
        right_edge_marker_column: RightEdgeMarkerColumn,
    ) -> Self {
        self.right_edge_marker_column = right_edge_marker_column;
        self
    }

    pub(crate) fn right_edge_marker_column(&self) -> RightEdgeMarkerColumn {
        self.right_edge_marker_column
    }

    pub(crate) fn with_margin_areas(
        mut self,
        left_columns: usize,
        left_width_px: f32,
        right_columns: usize,
        right_width_px: f32,
    ) -> Self {
        self.margin_areas = DisplayRowMarginAreas::new(
            DisplayMarginAreaCapacity::new(left_columns, left_width_px),
            DisplayMarginAreaCapacity::new(right_columns, right_width_px),
        );
        self
    }

    pub(crate) fn with_image_scale_environment(
        mut self,
        image_scale_environment: ImageScaleEnvironment,
    ) -> Self {
        self.image_scale_environment = image_scale_environment;
        self
    }

    pub(crate) fn content_x(&self) -> f32 {
        self.area.content_x()
    }

    /// See [`DisplayRowAppendArea::text_area_left`].
    pub(crate) fn text_area_left(&self) -> f32 {
        self.area.text_area_left()
    }

    pub(crate) fn right_edge(&self) -> f32 {
        self.area.right_edge()
    }

    /// The surface's tab policy (buffer `tab-width`), the
    /// one every append frame built from this surface expands tabs with.
    pub(crate) fn tab_policy(&self) -> &DisplayTabPolicy {
        &self.tab_policy
    }

    pub(crate) fn full_text_right_edge(&self) -> f32 {
        self.area.full_text_width().right_edge()
    }

    /// Right edge of GNU's `it->last_visible_x`: the full text width minus the
    /// terminal border column (`full_text_right_edge` deliberately spans every
    /// reservation).  Every `:extend` line fill stops here.
    pub(crate) fn line_end_fill_right_edge(&self) -> f32 {
        self.area.content_x() + self.area.line_end_fill_width()
    }

    #[cfg(test)]
    pub(crate) fn full_text_width_surface(&self) -> Self {
        Self {
            area: self.area.full_text_width(),
            body_height: self.body_height,
            margin_areas: self.margin_areas,
            tab_policy: self.tab_policy.clone(),
            image_scale_environment: self.image_scale_environment,
            line_wrap: self.line_wrap,
            // A full-text-width surface deliberately spans the reserved column
            // too, so nothing on it is a marker column any more.
            right_edge_marker_column: RightEdgeMarkerColumn::NotReserved,
        }
    }

    pub(crate) fn frame(
        &self,
        placement: DisplayRowAppendPlacement,
        metrics: DisplayRowAppendMetrics,
    ) -> DisplayRowAppendFrame {
        DisplayRowAppendFrame::from_parts(
            placement,
            self.area,
            self.margin_areas,
            metrics,
            self.tab_policy.clone(),
            self.image_scale_environment,
            self.line_wrap,
        )
    }

    pub(crate) fn frame_from_geometry_state(
        &self,
        geometry: &DisplayRowGeometryState,
        glyph_y_offset: f32,
        metrics: DisplayRowAppendMetrics,
    ) -> DisplayRowAppendFrame {
        self.frame(
            DisplayRowAppendPlacement::from_geometry_state(geometry, glyph_y_offset),
            metrics,
        )
    }

    fn text_row_frame_from_geometry_state(
        &self,
        geometry: &DisplayRowGeometryState,
        glyph_y_offset: f32,
        height: f32,
        ascent: f32,
        char_width: f32,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) -> DisplayRowAppendFrame {
        self.frame_from_geometry_state(
            geometry,
            glyph_y_offset,
            DisplayRowAppendMetrics::text_row(height, ascent, char_width, fallback_metrics),
        )
    }

    fn frame_for_active_face_from_geometry_state(
        &self,
        geometry: &DisplayRowGeometryState,
        glyph_y_offset: f32,
        active_face: &DisplayRowActiveFaceState,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) -> DisplayRowAppendFrame {
        self.frame_from_geometry_state(
            geometry,
            glyph_y_offset,
            DisplayRowAppendMetrics::from_active_face_state(active_face, fallback_metrics),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisplayRowTextNaturalAdvanceKind {
    Tab,
    ClusterContinuation,
    ComplexRunMember,
    /// A source character with GNU `CHARACTER_WIDTH` zero that is not a
    /// member of a selected composition.  It may carry graphical ink, but it
    /// advances neither pixels nor terminal cells and must not be merged into
    /// an adjacent glyph.
    StandaloneZeroWidth,
    FaceColumns {
        columns: usize,
    },
}

impl DisplayRowTextNaturalAdvanceKind {
    fn for_face_columns(ch: char) -> Self {
        match usize::from(base_width_cols(ch)) {
            0 => Self::StandaloneZeroWidth,
            columns => Self::FaceColumns { columns },
        }
    }

    #[cfg(test)]
    pub(crate) fn for_tail(ch: char, tail: Option<(char, bool)>) -> Self {
        if ch == '\t' {
            Self::Tab
        } else if continues_cluster(ch, tail) {
            Self::ClusterContinuation
        } else if continues_complex_run(ch, tail) {
            Self::ComplexRunMember
        } else {
            Self::for_face_columns(ch)
        }
    }

    pub(crate) fn for_tail_with_face(
        ch: char,
        face_id: FaceId,
        tail: Option<TextClusterTail>,
    ) -> Self {
        let char_tail = tail.map(TextClusterTail::char_tail);
        if ch == '\t' {
            Self::Tab
        } else if continues_cluster(ch, char_tail) {
            Self::ClusterContinuation
        } else if tail.is_some_and(|t| t.face_id == face_id) && continues_complex_run(ch, char_tail)
        {
            Self::ComplexRunMember
        } else {
            Self::for_face_columns(ch)
        }
    }

    pub(crate) fn for_source_char(ch: char, is_cluster_continuation: bool) -> Self {
        if ch == '\t' {
            Self::Tab
        } else if is_cluster_continuation {
            Self::ClusterContinuation
        } else {
            Self::for_face_columns(ch)
        }
    }

    pub(crate) fn resolve_to_text_row(
        self,
        mut font_metrics: FrameFonts<'_>,
        active_face_state: &DisplayRowActiveFaceState,
        frame: &DisplayRowAppendFrame,
        position: DisplayRowPosition,
        ch: char,
    ) -> f32 {
        let request = DisplayRowTextNaturalAdvanceRequest::new(
            self,
            position,
            ch,
            active_face_state.face_id(),
        );
        frame
            .natural_text_advance_policy()
            .resolve_with(request, |ch, _face_id, columns| {
                active_face_state.advance_for_columns(font_metrics.reborrow(), ch, columns)
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayRowTextNaturalAdvanceRequest {
    kind: DisplayRowTextNaturalAdvanceKind,
    position: DisplayRowPosition,
    ch: char,
    face_id: FaceId,
}

impl DisplayRowTextNaturalAdvanceRequest {
    pub(crate) fn new(
        kind: DisplayRowTextNaturalAdvanceKind,
        position: DisplayRowPosition,
        ch: char,
        face_id: FaceId,
    ) -> Self {
        Self {
            kind,
            position,
            ch,
            face_id,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DisplayRowTextNaturalAdvancePolicy {
    tab_policy: DisplayTabPolicy,
}

impl DisplayRowTextNaturalAdvancePolicy {
    pub(crate) fn new(tab_policy: DisplayTabPolicy) -> Self {
        Self { tab_policy }
    }

    pub(crate) fn resolve_with(
        &self,
        request: DisplayRowTextNaturalAdvanceRequest,
        mut glyph_advance_px: impl FnMut(char, FaceId, usize) -> f32,
    ) -> f32 {
        match request.kind {
            DisplayRowTextNaturalAdvanceKind::Tab => {
                let space_width_px = glyph_advance_px(' ', request.face_id, 1);
                self.tab_policy
                    .advance_from(request.position, space_width_px)
                    .pixel_width
            }
            DisplayRowTextNaturalAdvanceKind::ClusterContinuation => 0.0,
            DisplayRowTextNaturalAdvanceKind::ComplexRunMember => {
                glyph_advance_px(request.ch, request.face_id, 1)
            }
            DisplayRowTextNaturalAdvanceKind::StandaloneZeroWidth => 0.0,
            DisplayRowTextNaturalAdvanceKind::FaceColumns { columns } => {
                glyph_advance_px(request.ch, request.face_id, columns)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DisplayRowTextCharState {
    ch: char,
    kind: DisplayRowTextNaturalAdvanceKind,
}

impl DisplayRowTextCharState {
    #[cfg(test)]
    pub(crate) fn for_tail(ch: char, tail: Option<(char, bool)>) -> Self {
        Self {
            ch,
            kind: DisplayRowTextNaturalAdvanceKind::for_tail(ch, tail),
        }
    }

    pub(crate) fn for_glyphs_with_face(ch: char, face_id: FaceId, glyphs: &[Glyph]) -> Self {
        Self {
            ch,
            kind: DisplayRowTextNaturalAdvanceKind::for_tail_with_face(
                ch,
                face_id,
                last_text_cluster_tail_with_face_in_glyphs(glyphs),
            ),
        }
    }

    pub(crate) fn independent(ch: char) -> Self {
        Self {
            ch,
            kind: DisplayRowTextNaturalAdvanceKind::for_source_char(ch, false),
        }
    }

    pub(crate) fn ch(self) -> char {
        self.ch
    }

    pub(crate) fn kind(self) -> DisplayRowTextNaturalAdvanceKind {
        self.kind
    }

    pub(crate) fn natural_advance_request(
        self,
        position: DisplayRowPosition,
        face_id: FaceId,
    ) -> DisplayRowTextNaturalAdvanceRequest {
        DisplayRowTextNaturalAdvanceRequest::new(self.kind, position, self.ch, face_id)
    }
}

#[derive(Clone, Copy)]
struct DisplayRowTextAppendContext<'a> {
    append_surface: &'a DisplayRowAppendSurface,
    geometry: &'a DisplayRowGeometryState,
    glyph_y_offset: f32,
    fallback_metrics: DisplayRowFallbackMetrics,
}

impl<'a> DisplayRowTextAppendContext<'a> {
    fn new(
        append_surface: &'a DisplayRowAppendSurface,
        geometry: &'a DisplayRowGeometryState,
        glyph_y_offset: f32,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) -> Self {
        Self {
            append_surface,
            geometry,
            glyph_y_offset,
            fallback_metrics,
        }
    }

    fn text_row_frame(self, height: f32, ascent: f32, char_width: f32) -> DisplayRowAppendFrame {
        self.append_surface.text_row_frame_from_geometry_state(
            self.geometry,
            self.glyph_y_offset,
            height,
            ascent,
            char_width,
            self.fallback_metrics,
        )
    }
}

#[derive(Clone, Copy)]
pub(crate) struct DisplayRowActiveFaceAppendContext<'row, 'face> {
    text_context: DisplayRowTextAppendContext<'row>,
    active_face: &'face DisplayRowActiveFaceState,
}

impl<'row, 'face> DisplayRowActiveFaceAppendContext<'row, 'face> {
    pub(crate) fn new(
        append_surface: &'row DisplayRowAppendSurface,
        geometry: &'row DisplayRowGeometryState,
        active_face: &'face DisplayRowActiveFaceState,
        glyph_y_offset: f32,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) -> Self {
        Self {
            text_context: DisplayRowTextAppendContext::new(
                append_surface,
                geometry,
                glyph_y_offset,
                fallback_metrics,
            ),
            active_face,
        }
    }

    pub(crate) fn active_face_frame(self) -> DisplayRowAppendFrame {
        self.text_context
            .append_surface
            .frame_for_active_face_from_geometry_state(
                self.text_context.geometry,
                self.text_context.glyph_y_offset,
                self.active_face,
                self.text_context.fallback_metrics,
            )
    }

    pub(crate) fn active_face(self) -> &'face DisplayRowActiveFaceState {
        self.active_face
    }

    #[cfg(test)]
    pub(crate) fn full_text_width_active_face_frame(self) -> DisplayRowAppendFrame {
        self.text_context
            .append_surface
            .full_text_width_surface()
            .frame_for_active_face_from_geometry_state(
                self.text_context.geometry,
                self.text_context.glyph_y_offset,
                self.active_face,
                self.text_context.fallback_metrics,
            )
    }

    pub(crate) fn text_row_frame(
        self,
        height: f32,
        ascent: f32,
        char_width: f32,
    ) -> DisplayRowAppendFrame {
        self.text_context.text_row_frame(height, ascent, char_width)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayRowAppendMetrics {
    height: f32,
    ascent: f32,
    char_width: f32,
    space_width: f32,
    fallback_metrics: DisplayRowFallbackMetrics,
}

impl DisplayRowAppendMetrics {
    pub(crate) fn new(
        height: f32,
        ascent: f32,
        char_width: f32,
        space_width: f32,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) -> Self {
        Self {
            height,
            ascent,
            char_width,
            space_width,
            fallback_metrics,
        }
    }

    pub(crate) fn height(self) -> f32 {
        self.height
    }

    pub(crate) fn ascent(self) -> f32 {
        self.ascent
    }

    pub(crate) fn char_width(self) -> f32 {
        self.char_width
    }

    pub(crate) fn space_width(self) -> f32 {
        self.space_width
    }

    pub(crate) fn fallback_metrics(self) -> DisplayRowFallbackMetrics {
        self.fallback_metrics
    }

    pub(crate) fn text_row(
        height: f32,
        ascent: f32,
        char_width: f32,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) -> Self {
        Self::new(height, ascent, char_width, char_width, fallback_metrics)
    }

    pub(crate) fn from_active_face_state(
        active_face: &DisplayRowActiveFaceState,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) -> Self {
        Self::from_measured_face_metrics(active_face.metrics(), fallback_metrics)
    }

    pub(crate) fn display_box_from_active_face_state(
        active_face: &DisplayRowActiveFaceState,
        height: f32,
        ascent: f32,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) -> Self {
        let metrics = active_face.metrics();
        Self::new(
            height,
            ascent,
            metrics.char_width(),
            metrics.space_width(),
            fallback_metrics,
        )
    }

    pub(crate) fn from_measured_face_metrics(
        metrics: DisplayRowMeasuredFaceMetrics,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) -> Self {
        Self::new(
            metrics.row_height(),
            metrics.ascent(),
            metrics.char_width(),
            metrics.space_width(),
            fallback_metrics,
        )
    }

    pub(crate) fn text_row_frame(
        self,
        append_surface: &DisplayRowAppendSurface,
        geometry: &DisplayRowGeometryState,
        glyph_y_offset: f32,
    ) -> DisplayRowAppendFrame {
        DisplayRowTextAppendContext::new(
            append_surface,
            geometry,
            glyph_y_offset,
            self.fallback_metrics(),
        )
        .text_row_frame(self.height(), self.ascent(), self.char_width())
    }
}

#[derive(Clone)]
pub(crate) struct DisplayRowAppendFrame {
    row: usize,
    glyph_y: f32,
    geometry: DisplayRowGeometry,
    default_row_height: f32,
    /// The text area this row is appended into, held whole so every
    /// derived edge (`content_x`, the text-area origin, the right edge)
    /// comes from one value and cannot drift from what hscroll
    /// truncation reads through [`DisplayRowAppendSurface`].
    area: DisplayRowAppendArea,
    margin_areas: DisplayRowMarginAreas,
    face_space_width: f32,
    image_scale_environment: ImageScaleEnvironment,
    /// The surface's GNU `it->line_wrap`, carried whole to every render
    /// request this frame builds.  See [`DisplayRowLineWrap`].
    line_wrap: DisplayRowLineWrap,
}

pub(crate) struct DisplayRowAppendSourceRenderRequest<'face> {
    row_request: DisplayRowSourceRenderRequest<'face>,
    output: TextRowOutput,
}

impl<'face> DisplayRowAppendSourceRenderRequest<'face> {
    fn new(row_request: DisplayRowSourceRenderRequest<'face>, output: TextRowOutput) -> Self {
        Self {
            row_request,
            output,
        }
    }

    #[cfg(test)]
    pub(crate) fn row_request(self) -> DisplayRowSourceRenderRequest<'face> {
        self.row_request
    }

    #[cfg(test)]
    pub(crate) fn output(&self) -> TextRowOutput {
        self.output
    }

    pub(crate) fn render_with_row_request<R>(
        self,
        render: impl FnOnce(DisplayRowSourceRenderRequest<'face>) -> R,
    ) -> (R, TextRowOutput) {
        (render(self.row_request), self.output)
    }

    pub(crate) fn with_append_start_policy(
        mut self,
        append_start_policy: DisplayRowAppendStartPolicy,
    ) -> Self {
        self.row_request = self
            .row_request
            .with_append_start_policy(append_start_policy);
        self
    }
}

impl DisplayRowAppendFrame {
    pub(crate) fn row(&self) -> usize {
        self.row
    }

    #[cfg(test)]
    pub(crate) fn line_wrap(&self) -> DisplayRowLineWrap {
        self.line_wrap
    }

    pub(crate) fn glyph_y(&self) -> f32 {
        self.glyph_y
    }

    pub(crate) fn geometry(&self) -> &DisplayRowGeometry {
        &self.geometry
    }

    pub(crate) fn default_row_height(&self) -> f32 {
        self.default_row_height
    }

    pub(crate) fn content_x(&self) -> f32 {
        self.area.content_x()
    }

    pub(crate) fn text_width(&self) -> f32 {
        self.area.text_width()
    }

    pub(crate) fn line_number_width(&self) -> f32 {
        self.area.line_number_width()
    }

    pub(crate) fn face_space_width(&self) -> f32 {
        self.face_space_width
    }

    pub(crate) fn width_for_columns(&self, columns: usize) -> f32 {
        columns as f32 * self.geometry().char_width().max(1.0)
    }

    pub(crate) fn natural_text_advance_policy(&self) -> DisplayRowTextNaturalAdvancePolicy {
        DisplayRowTextNaturalAdvancePolicy::new(self.geometry().tab_policy().clone())
    }

    fn right_edge(&self) -> f32 {
        self.content_x() + self.geometry().width()
    }

    /// The origin GNU's window-local `it->current_x` is measured from: the
    /// text area's own left edge ([`DisplayRowAppendArea::text_area_left`]),
    /// the same edge hscroll truncation uses.
    fn text_area_origin(&self) -> DisplayRowTextAreaOrigin {
        DisplayRowTextAreaOrigin::at_frame_x(self.area.text_area_left())
            .expect("a display-row text-area origin is finite")
    }

    fn text_right_edge_excluding_line_number(&self) -> f32 {
        self.content_x() + (self.text_width() - self.line_number_width()).max(0.0)
    }

    /// GNU `it->last_visible_x` for the text area: the full text width minus
    /// the terminal border column the window leaves for the border glyph.
    fn line_end_fill_right_edge(&self) -> f32 {
        self.area.content_x() + self.area.line_end_fill_width()
    }

    fn from_parts(
        placement: DisplayRowAppendPlacement,
        area: DisplayRowAppendArea,
        margin_areas: DisplayRowMarginAreas,
        metrics: DisplayRowAppendMetrics,
        tab_policy: DisplayTabPolicy,
        image_scale_environment: ImageScaleEnvironment,
        line_wrap: DisplayRowLineWrap,
    ) -> Self {
        Self {
            row: placement.row,
            glyph_y: placement.glyph_y,
            geometry: DisplayRowGeometry::new(
                placement.y,
                area.width(),
                metrics.height(),
                metrics.char_width(),
                metrics.ascent(),
                tab_policy,
            )
            .with_line_number_width(area.line_number_width()),
            default_row_height: metrics.fallback_metrics().row_height(),
            area,
            margin_areas,
            face_space_width: metrics.space_width(),
            image_scale_environment,
            line_wrap,
        }
    }

    pub(crate) fn margin_capacity(&self, area: GlyphArea) -> Option<DisplayMarginAreaCapacity> {
        self.margin_areas.capacity(area)
    }

    pub(crate) fn source_append_render_request<'face>(
        &self,
        position: DisplayRowPosition,
        face_id: FaceId,
        base_face: &'face ResolvedFace,
        kind: DisplayRowAppendKind,
    ) -> DisplayRowAppendSourceRenderRequest<'face> {
        DisplayRowAppendSourceRenderRequest::new(
            self.source_render_request(position, face_id, base_face, kind),
            self.text_row_output(kind),
        )
    }

    pub(crate) fn source_append_measure_request<'face>(
        &self,
        position: DisplayRowPosition,
        face_id: FaceId,
        base_face: &'face ResolvedFace,
        kind: DisplayRowAppendKind,
    ) -> DisplayRowSourceRenderRequest<'face> {
        self.source_render_request(position, face_id, base_face, kind)
            .with_render_bounds(DisplayRowRenderBounds::unbounded_from(position))
    }

    fn source_render_request<'face>(
        &self,
        position: DisplayRowPosition,
        face_id: FaceId,
        base_face: &'face ResolvedFace,
        kind: DisplayRowAppendKind,
    ) -> DisplayRowSourceRenderRequest<'face> {
        DisplayRowSourceRenderRequest::from_display_row_geometry_for_base_face_id(
            self.source_render_geometry(kind),
            face_id,
            base_face,
            GlyphRowRole::Text,
            self.line_wrap,
        )
        .with_image_scale_environment(self.image_scale_environment)
        .with_render_bounds(DisplayRowRenderBounds::in_window_text_area(
            position,
            kind.max_x(self),
            self.text_area_origin(),
        ))
        .with_line_end_right_edge_x(self.line_end_fill_right_edge())
    }

    fn source_render_geometry(&self, kind: DisplayRowAppendKind) -> DisplayRowGeometry {
        self.geometry()
            .clone()
            .with_char_width(kind.char_width(self))
    }

    pub(crate) fn source_text_max_x(&self) -> f32 {
        DisplayRowAppendKind::SourceText.max_x(self).to_f32()
    }

    pub(crate) fn source_text_char_width(&self) -> f32 {
        DisplayRowAppendKind::SourceText.char_width(self)
    }

    pub(crate) fn text_row_output(&self, kind: DisplayRowAppendKind) -> TextRowOutput {
        TextRowOutput::new(
            self.row(),
            self.geometry().y(),
            self.glyph_y(),
            kind.output_height(self),
        )
        .with_default_height(self.default_row_height())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DisplayRowAppendKind {
    SourceText,
    Tab,
    ControlChar,
    SourceMappedText,
    Glyphless,
    DisplayReplacement,
    DisplayReplacementString,
}

impl DisplayRowAppendKind {
    pub(crate) fn char_width(self, frame: &DisplayRowAppendFrame) -> f32 {
        match self {
            Self::Tab | Self::DisplayReplacementString => frame.face_space_width(),
            Self::SourceText
            | Self::ControlChar
            | Self::SourceMappedText
            | Self::Glyphless
            | Self::DisplayReplacement => frame.geometry().char_width(),
        }
    }

    pub(crate) fn max_x(self, frame: &DisplayRowAppendFrame) -> DisplayRowMaxX {
        match self {
            Self::Tab => DisplayRowMaxX::Unbounded,
            Self::ControlChar => {
                DisplayRowMaxX::Bounded(frame.text_right_edge_excluding_line_number())
            }
            Self::SourceText
            | Self::SourceMappedText
            | Self::Glyphless
            | Self::DisplayReplacement
            | Self::DisplayReplacementString => DisplayRowMaxX::Bounded(frame.right_edge()),
        }
    }

    pub(crate) fn output_height(self, frame: &DisplayRowAppendFrame) -> f32 {
        match self {
            Self::SourceText
            | Self::Glyphless
            | Self::DisplayReplacement
            | Self::DisplayReplacementString => frame.geometry().height(),
            Self::Tab | Self::ControlChar | Self::SourceMappedText => frame.default_row_height(),
        }
    }
}
