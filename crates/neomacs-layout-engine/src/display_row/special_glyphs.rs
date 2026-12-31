//! Right-edge truncation/continuation markers and the right window border — GNU's special glyphs (`produce_special_glyphs`, xdisp.c; `IT_TRUNCATION`/`IT_CONTINUATION`). Relocated out of display_row_append.rs (pure move, no behavior change).

use crate::display_face_policy::EffectiveWindowDefaultFace;
use crate::display_item::{
    DisplayItem, DisplayItemKind, DisplayLength, DisplayStretch, DisplayStretchWidth,
    DisplayTextRun, RenderFaceRef, SourceSpan,
};
use crate::display_row::builder::{
    DisplayRowColumnCount, DisplayRowPosition, pop_display_row_truncation_mark,
    trim_display_row_text_to_columns, trim_glyphs_to_columns,
};
use crate::display_row::geometry::{DisplayRowFlagKind, DisplayRowFlags};
use crate::display_row::source_state::DisplayRowSourceState;
use crate::display_source::{DisplayItemSource, DisplaySourceContext, SyntheticTextItemSource};
use crate::display_status_line::ChromeRowRenderServices;
use crate::display_text_output_install::install_output_resolved_face;
use crate::neovm_bridge::ResolvedFace;
use crate::output::builder::DisplayOutputBuilder;
use crate::output::row_request::{DisplayWindowRowMutation, DisplayWindowRowsMutation};
use neomacs_display_protocol::glyph_matrix::{
    Glyph, GlyphArea, GlyphProvenance, GlyphRow, GlyphType,
};
use neomacs_display_protocol::types::FaceId;

const RIGHT_EDGE_MARKER_SOURCE_ID: u64 = 0x7265_6467;
const RIGHT_BORDER_SOURCE_ID: u64 = 0x7262_6f72;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextWindowRightEdgeMarkerColumn {
    LastColumn,
    BeforeRightBorder,
}

pub(crate) struct TextWindowRightEdgeMarkers<'a> {
    pub(crate) display_text_row_base: usize,
    pub(crate) output_cols: usize,
    pub(crate) column: TextWindowRightEdgeMarkerColumn,
    pub(crate) row_flags: &'a DisplayRowFlags,
    pub(crate) face_id: FaceId,
    pub(crate) face: &'a ResolvedFace,
    pub(crate) char_width: f32,
    /// None preserves terminal reservation policy. GUI eligibility is per row.
    pub(crate) graphical_fringe_widths: Option<(f32, f32)>,
}

/// The margins of a terminal window whose rows end in a border.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WindowMarginColumns {
    pub(crate) left: usize,
    pub(crate) right: usize,
}

/// What a row has before the border of its window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ColumnsBeforeBorder {
    text: usize,
    right_margin: usize,
}

impl WindowMarginColumns {
    pub(crate) fn of_window(params: &crate::types::WindowParams) -> Self {
        let columns = |columns: i64| usize::try_from(columns).unwrap_or(0);
        Self {
            left: columns(params.left_margin_columns),
            right: columns(params.right_margin_columns),
        }
    }

    /// The columns of a row with ROLE in a window whose text area, with the
    /// border, is TEXT_COLS wide.
    ///
    /// The text gives up a column for the border, and a right margin keeps all
    /// of its own. A mode line and its like go over the margins
    /// (GNU `adjust_glyph_matrix`, src/dispnew.c).
    fn before_border(
        self,
        role: neomacs_display_protocol::frame_glyphs::GlyphRowRole,
        text_cols: usize,
    ) -> ColumnsBeforeBorder {
        let text = text_cols.saturating_sub(1);
        if role.is_chrome() {
            ColumnsBeforeBorder {
                text: self.left + text + self.right,
                right_margin: 0,
            }
        } else {
            ColumnsBeforeBorder {
                text,
                right_margin: self.right,
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TextWindowRightBorder {
    pub(crate) ch: char,
    pub(crate) face_id: FaceId,
    pub(crate) char_width: f32,
    pub(crate) margins: WindowMarginColumns,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TextWindowTerminalRightBorder {
    pub(crate) ch: char,
    pub(crate) face_name: &'static str,
    pub(crate) char_width: f32,
    pub(crate) margins: WindowMarginColumns,
}

impl TextWindowRightEdgeMarkerColumn {
    pub(crate) fn target_col(self, output_cols: usize) -> usize {
        match self {
            Self::LastColumn => output_cols.saturating_sub(1),
            Self::BeforeRightBorder => output_cols.saturating_sub(2),
        }
    }
}

impl<'a> TextWindowRightEdgeMarkers<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn for_reserved_special_column(
        reserve_right_special_col: bool,
        reserve_right_border_col: bool,
        display_text_row_base: usize,
        output_cols: usize,
        row_flags: &'a DisplayRowFlags,
        face_id: FaceId,
        face: &'a ResolvedFace,
        char_width: f32,
    ) -> Option<Self> {
        reserve_right_special_col.then_some(Self {
            display_text_row_base,
            output_cols,
            column: if reserve_right_border_col {
                TextWindowRightEdgeMarkerColumn::BeforeRightBorder
            } else {
                TextWindowRightEdgeMarkerColumn::LastColumn
            },
            row_flags,
            face_id,
            face,
            char_width,
            graphical_fringe_widths: None,
        })
    }
}

fn prepare_special_glyph_row(
    row: &mut GlyphRow,
    matrix_cols: usize,
    target_col: usize,
) -> Option<usize> {
    if matrix_cols == 0 {
        return None;
    }
    row.enabled = true;
    Some(target_col.min(matrix_cols - 1))
}

fn right_border_text_source(
    text: impl Into<Box<str>>,
    face_id: FaceId,
    start_offset: usize,
) -> SyntheticTextItemSource {
    SyntheticTextItemSource::new(
        RIGHT_BORDER_SOURCE_ID,
        text,
        RenderFaceRef::FaceId(face_id),
        start_offset,
    )
}

struct RightEdgeMarkerItemSource {
    items: std::vec::IntoIter<DisplayItem>,
}

impl RightEdgeMarkerItemSource {
    fn new(padding_cols: usize, marker: char, face_id: FaceId, padding_is_marker: bool) -> Self {
        let mut source_offset = 0usize;
        let mut items = Vec::with_capacity(usize::from(padding_cols > 0) + 1);
        if padding_cols > 0 {
            // GNU's TTY truncation overwrites the padding cells of a cut
            // wide character with the truncation glyph itself
            // (xdisp.c:26636-26641): both cells a half-glyph leaves carry
            // `$`. Without a cut wide glyph the padding stays blank.
            let padding_text = if padding_is_marker {
                marker.to_string().repeat(padding_cols)
            } else {
                " ".repeat(padding_cols)
            };
            items.push(synthetic_special_glyph_text_item(
                RIGHT_EDGE_MARKER_SOURCE_ID,
                padding_text,
                face_id,
                source_offset,
            ));
            source_offset = source_offset.saturating_add(padding_cols);
        }
        items.push(synthetic_special_glyph_text_item(
            RIGHT_EDGE_MARKER_SOURCE_ID,
            marker.to_string(),
            face_id,
            source_offset,
        ));
        Self {
            items: items.into_iter(),
        }
    }

    fn with_pixel_padding(padding_px: f32, marker: char, face_id: FaceId) -> Self {
        let mut items = Vec::with_capacity(2);
        if padding_px > 0.0 {
            items.push(DisplayItem::new(
                SourceSpan::synthetic(RIGHT_EDGE_MARKER_SOURCE_ID, 0, 1),
                RenderFaceRef::FaceId(face_id),
                DisplayItemKind::Stretch(DisplayStretch {
                    width: DisplayStretchWidth::Length(DisplayLength::Pixels(padding_px)),
                    height: None,
                    ascent: None,
                }),
            ));
        }
        items.extend(Self::new(0, marker, face_id, false).items);
        Self {
            items: items.into_iter(),
        }
    }
}

impl DisplayItemSource for RightEdgeMarkerItemSource {
    fn next_item(&mut self, _context: &mut DisplaySourceContext<'_>) -> Option<DisplayItem> {
        self.items.next()
    }
}

fn synthetic_special_glyph_text_item(
    source_id: u64,
    text: impl Into<Box<str>>,
    face_id: FaceId,
    start_offset: usize,
) -> DisplayItem {
    let text = text.into();
    let end_offset = start_offset.saturating_add(text.chars().count());
    DisplayItem::new(
        SourceSpan::synthetic(source_id, start_offset, end_offset),
        RenderFaceRef::FaceId(face_id),
        DisplayItemKind::TextRun(DisplayTextRun::new(text)),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_right_edge_marker_source(
    row: &mut GlyphRow,
    render_services: &mut ChromeRowRenderServices<'_, '_>,
    source: &mut RightEdgeMarkerItemSource,
    face_id: FaceId,
    base_face: &ResolvedFace,
    char_width: f32,
    start_col: usize,
    matrix_cols: usize,
) {
    let mut source_state = DisplayRowSourceState::frame_local();
    render_services.render_item_source_fragment_from_glyph_row_columns(
        row,
        source,
        &mut source_state,
        matrix_cols,
        char_width,
        face_id,
        base_face,
        start_col,
        matrix_cols,
        GlyphArea::Text,
    );
}

#[allow(clippy::too_many_arguments)]
fn render_right_edge_marker_source_in_pixels(
    row: &mut GlyphRow,
    render_services: &mut ChromeRowRenderServices<'_, '_>,
    source: &mut RightEdgeMarkerItemSource,
    face_id: FaceId,
    base_face: &ResolvedFace,
    char_width: f32,
    matrix_cols: usize,
    start: DisplayRowPosition,
    max_x: crate::display_row::DisplayRowMaxX,
) {
    let request = crate::display_row::DisplayRowSourceFragmentFrame::from_glyph_row_columns(
        row,
        matrix_cols,
        char_width,
        row.role,
        face_id,
        base_face,
    )
    .render_request_for_area(
        crate::display_row::DisplayRowRenderBounds::new(start, max_x),
        GlyphArea::Text,
    );
    render_services.render_item_source_fragment_into_row(
        request,
        row,
        source,
        &mut DisplayRowSourceState::frame_local(),
    );
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct GraphicalRightEdgeMarkerPlan {
    retained_glyphs: usize,
    retained_advance: f32,
    padding_advance: f32,
}

impl GraphicalRightEdgeMarkerPlan {
    fn for_row(
        row: &GlyphRow,
        lane_width: f32,
        marker_width: f32,
        char_width: f32,
    ) -> Option<Self> {
        // TextRowGeometry clamps negative LTR origins to zero. RTL rows are
        // right-aligned by their final advance and do not use pixel_x.
        let origin = if row.reversed_p {
            0.0
        } else {
            row.pixel_x.max(0.0)
        };
        let lane_width = (lane_width - origin).max(0.0);
        if !marker_width.is_finite() || marker_width <= 0.0 || marker_width > lane_width {
            return None;
        }
        let text = &row.glyphs[GlyphArea::Text.index()];
        let advance = |glyph: &neomacs_display_protocol::glyph_matrix::Glyph| {
            if glyph.padding {
                0.0
            } else {
                glyph.materialized_pixel_advance(char_width)
            }
        };
        let mut retained_advance: f32 = text.iter().map(advance).sum();
        let budget = lane_width - marker_width;
        let mut retained_glyphs = text.len();
        while retained_advance > budget && retained_glyphs > 0 {
            let mut head = retained_glyphs - 1;
            while head > 0 && text[head].padding {
                head -= 1;
            }
            // GNU preserves a cropped image at the right boundary instead of
            // overwriting it with a truncation character (xdisp.c:26629-26632).
            if matches!(text[head].glyph_type, GlyphType::Image { .. }) {
                return None;
            }
            retained_advance -= text[head..retained_glyphs].iter().map(advance).sum::<f32>();
            retained_glyphs = head;
        }
        Some(Self {
            retained_glyphs,
            retained_advance,
            padding_advance: (budget - retained_advance).max(0.0),
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn install_graphical_right_edge_marker(
    row: &mut GlyphRow,
    lane_width: f32,
    marker: char,
    face_id: FaceId,
    base_face: &ResolvedFace,
    char_width: f32,
    matrix_cols: usize,
    render_services: &mut ChromeRowRenderServices<'_, '_>,
) {
    // Realize the existing synthetic source with the actual frame face assets.
    // The body can use a fallback/proportional face with a different advance
    // from the marker, so neither source columns nor char_width reserves it.
    let mut scratch = row.clone();
    scratch.glyphs[GlyphArea::Text.index()].clear();
    scratch.pixel_x = 0.0;
    scratch.start_col = 0;
    let mut marker_source = RightEdgeMarkerItemSource::new(0, marker, face_id, false);
    render_right_edge_marker_source_in_pixels(
        &mut scratch,
        render_services,
        &mut marker_source,
        face_id,
        base_face,
        char_width,
        matrix_cols,
        DisplayRowPosition::new(0.0, 0),
        crate::display_row::DisplayRowMaxX::Unbounded,
    );
    let marker_width = scratch.glyphs[GlyphArea::Text.index()]
        .iter()
        .filter(|glyph| !glyph.padding)
        .map(|glyph| glyph.materialized_pixel_advance(char_width))
        .sum();
    let Some(plan) =
        GraphicalRightEdgeMarkerPlan::for_row(row, lane_width, marker_width, char_width)
    else {
        return;
    };
    row.glyphs[GlyphArea::Text.index()].truncate(plan.retained_glyphs);
    let start_col = DisplayRowColumnCount::from_text_area(row, char_width).get();
    let mut source =
        RightEdgeMarkerItemSource::with_pixel_padding(plan.padding_advance, marker, face_id);
    render_right_edge_marker_source_in_pixels(
        row,
        render_services,
        &mut source,
        face_id,
        base_face,
        char_width,
        matrix_cols,
        DisplayRowPosition::new(plan.retained_advance, start_col),
        crate::display_row::DisplayRowMaxX::Bounded(lane_width),
    );
    if row.reversed_p {
        for glyph in &mut row.glyphs[GlyphArea::Text.index()][plan.retained_glyphs..] {
            glyph.bidi_level = 1;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn install_right_edge_marker_from_source_request(
    row: &mut GlyphRow,
    target_col: usize,
    marker: char,
    face_id: FaceId,
    base_face: &ResolvedFace,
    char_width: f32,
    matrix_cols: usize,
    marker_fill_padding: bool,
    render_services: &mut ChromeRowRenderServices<'_, '_>,
) {
    let Some(clamped_col) = prepare_special_glyph_row(row, matrix_cols, target_col) else {
        return;
    };
    let trimmed = trim_display_row_text_to_columns(row, clamped_col, char_width);
    let text_cols = trimmed.text_cols.get();

    let padding_cols = clamped_col.saturating_sub(text_cols);
    let mut source = RightEdgeMarkerItemSource::new(
        padding_cols,
        marker,
        face_id,
        trimmed.popped_wide || marker_fill_padding,
    );
    let marker_start = row.glyphs[GlyphArea::Text.index()].len();
    render_right_edge_marker_source(
        row,
        render_services,
        &mut source,
        face_id,
        base_face,
        char_width,
        text_cols,
        matrix_cols,
    );
    if row.reversed_p {
        for glyph in &mut row.glyphs[GlyphArea::Text.index()][marker_start..] {
            glyph.bidi_level = 1;
        }
    }
}

/// Mirror visual primitive groups, retaining each base's trailing padding.
/// Used twice around the existing trailing-edge operation for a leading edge.
fn mirror_text_glyph_units(row: &mut GlyphRow) {
    let source = std::mem::take(&mut row.glyphs[GlyphArea::Text.index()]);
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < source.len() {
        let mut end = start + 1;
        while end < source.len() && source[end].padding {
            end += 1;
        }
        ranges.push(start..end);
        start = end;
    }
    let mut mirrored = Vec::with_capacity(source.len());
    for range in ranges.into_iter().rev() {
        mirrored.extend_from_slice(&source[range]);
    }
    row.glyphs[GlyphArea::Text.index()] = mirrored;
}

#[cfg(test)]
mod graphical_marker_budget_tests {
    use super::*;
    use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
    use neomacs_display_protocol::glyph_matrix::Glyph;

    fn row_with_advances(widths: &[f32]) -> GlyphRow {
        let mut row = GlyphRow::new(GlyphRowRole::Text);
        row.glyphs[GlyphArea::Text.index()] = widths
            .iter()
            .enumerate()
            .map(|(pos, width)| {
                let mut glyph = Glyph::char('x', FaceId::new(0), pos);
                glyph.pixel_width = *width;
                glyph
            })
            .collect();
        row
    }

    #[test]
    fn graphical_right_marker_reserves_real_advances_for_fallback_and_proportional_faces() {
        let wider = row_with_advances(&[11.0; 13]);
        let plan = GraphicalRightEdgeMarkerPlan::for_row(&wider, 140.0, 10.0, 10.0).unwrap();
        assert_eq!(plan.retained_glyphs, 11);
        assert_eq!(plan.retained_advance, 121.0);
        assert_eq!(plan.padding_advance, 9.0);

        let narrower = row_with_advances(&[8.0; 13]);
        let plan = GraphicalRightEdgeMarkerPlan::for_row(&narrower, 140.0, 10.0, 10.0).unwrap();
        assert_eq!(plan.retained_glyphs, 13);
        assert_eq!(plan.retained_advance, 104.0);
        assert_eq!(plan.padding_advance, 26.0);

        let proportional = row_with_advances(&[3.5, 17.25, 8.5]);
        let plan = GraphicalRightEdgeMarkerPlan::for_row(&proportional, 25.0, 6.0, 10.0).unwrap();
        assert_eq!(plan.retained_glyphs, 1);
        assert_eq!(plan.retained_advance + plan.padding_advance + 6.0, 25.0);
    }

    #[test]
    fn graphical_right_marker_accounts_for_physical_ltr_origin_and_rtl_alignment() {
        for reversed in [false, true] {
            for origin in [0.0_f32, -5.0, 5.0] {
                let mut row = row_with_advances(&[10.0; 13]);
                row.reversed_p = reversed;
                row.pixel_x = origin;
                let plan = GraphicalRightEdgeMarkerPlan::for_row(&row, 140.0, 10.0, 10.0)
                    .expect("marker fits the lane");
                // TextRowGeometry clamps a negative LTR origin and right-aligns
                // RTL by the final glyph advance, independently of pixel_x.
                let physical_origin = if reversed { 0.0 } else { origin.max(0.0) };
                assert_eq!(
                    physical_origin + plan.retained_advance + plan.padding_advance + 10.0,
                    140.0,
                    "reversed={reversed}, origin={origin}: marker reaches the physical lane edge"
                );
            }
        }
    }

    #[test]
    fn graphical_right_marker_trims_whole_wide_padding_groups_and_mirrors_them_together() {
        let mut row = row_with_advances(&[10.0, 20.0]);
        row.glyphs[GlyphArea::Text.index()][1].wide = true;
        row.glyphs[GlyphArea::Text.index()].push(Glyph::padding_for(FaceId::new(0), 1));
        let original = row.glyphs[GlyphArea::Text.index()].clone();
        mirror_text_glyph_units(&mut row);
        assert!(row.glyphs[GlyphArea::Text.index()][0].wide);
        assert!(row.glyphs[GlyphArea::Text.index()][1].padding);
        mirror_text_glyph_units(&mut row);
        assert_eq!(row.glyphs[GlyphArea::Text.index()], original);
        let plan = GraphicalRightEdgeMarkerPlan::for_row(&row, 35.0, 10.0, 10.0).unwrap();
        assert_eq!(plan.retained_glyphs, 1);
        assert_eq!(plan.retained_advance, 10.0);
    }

    #[test]
    fn graphical_right_marker_preserves_an_image_that_would_have_to_be_removed() {
        use neomacs_display_protocol::image::{
            ImageGlyphPresentation, ImageMargins, ImageOpaqueBackground, ImageSourceRect,
        };
        let mut row = row_with_advances(&[10.0, 25.0]);
        let margins = row
            .intern_image_margins(ImageMargins::new(0.0, 0.0))
            .unwrap();
        row.glyphs[GlyphArea::Text.index()][1].glyph_type = GlyphType::Image {
            image_id: 9,
            width_cols: 3,
            source_rect: ImageSourceRect::FULL,
            margins,
            opaque_background: ImageOpaqueBackground::new(None),
            presentation: ImageGlyphPresentation::Texture,
        };
        assert!(GraphicalRightEdgeMarkerPlan::for_row(&row, 40.0, 10.0, 10.0).is_none());
        assert!(matches!(
            row.glyphs[GlyphArea::Text.index()][1].glyph_type,
            GlyphType::Image { .. }
        ));
        let plan = GraphicalRightEdgeMarkerPlan::for_row(&row, 50.0, 10.0, 10.0).unwrap();
        assert_eq!(plan.retained_glyphs, 2);
        assert_eq!(plan.padding_advance, 5.0);
    }
}

/// Why a row goes on past the edge of its window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowEdgeMark {
    Truncation,
    Continuation,
}

impl RowEdgeMark {
    /// The character that shows it (GNU `produce_special_glyphs`,
    /// src/xdisp.c). A right-to-left row has the mirrored one.
    pub(crate) const fn character(self, reversed: bool) -> char {
        match (self, reversed) {
            (Self::Truncation, _) => '$',
            (Self::Continuation, false) => '\\',
            (Self::Continuation, true) => '/',
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextWindowRightEdgeMarkerDecoration {
    pub(crate) display_row_index: usize,
    pub(crate) target_col: usize,
    pub(crate) mark: RowEdgeMark,
    /// A double-width character was cut at this row's edge: its cells are
    /// overwritten with the marker, not blanks (GNU xdisp.c:26611-26641).
    pub(crate) marker_fill_padding: bool,
}

pub(crate) fn text_window_right_edge_marker_decorations(
    request: &TextWindowRightEdgeMarkers<'_>,
) -> Vec<TextWindowRightEdgeMarkerDecoration> {
    let target_col = request.column.target_col(request.output_cols);
    let mut decorations = Vec::new();
    for row_idx in 0..request.row_flags.len() {
        let display_row_index = request.display_text_row_base + row_idx;
        let mark = if request
            .row_flags
            .is_set(row_idx, DisplayRowFlagKind::Truncated)
        {
            Some(RowEdgeMark::Truncation)
        } else if request
            .row_flags
            .is_set(row_idx, DisplayRowFlagKind::ContinuedMidElement)
        {
            Some(RowEdgeMark::Continuation)
        } else {
            None
        };
        let Some(mark) = mark else {
            continue;
        };
        let marker_fill_padding = request
            .row_flags
            .is_set(row_idx, DisplayRowFlagKind::WideCut);
        decorations.push(TextWindowRightEdgeMarkerDecoration {
            display_row_index,
            target_col,
            mark,
            marker_fill_padding,
        });
    }
    decorations
}

struct TextWindowRightEdgeMarkerMutation<'base, 'services, 'emit, 'face> {
    decoration: TextWindowRightEdgeMarkerDecoration,
    physical_left: bool,
    row_width_px: f32,
    graphical_lane_width: Option<f32>,
    face_id: FaceId,
    char_width: f32,
    base_face: &'base ResolvedFace,
    render_services: &'services mut ChromeRowRenderServices<'emit, 'face>,
}

impl DisplayWindowRowMutation for TextWindowRightEdgeMarkerMutation<'_, '_, '_, '_> {
    type Output = ();

    fn apply(self, row: &mut GlyphRow, matrix_cols: usize) -> Self::Output {
        let marker = self.decoration.mark.character(self.physical_left);
        if self.physical_left {
            mirror_text_glyph_units(row);
        }
        if let Some(lane_width) = self.graphical_lane_width {
            install_graphical_right_edge_marker(
                row,
                lane_width,
                marker,
                self.face_id,
                self.base_face,
                self.char_width,
                matrix_cols,
                self.render_services,
            );
        } else {
            install_right_edge_marker_from_source_request(
                row,
                self.decoration.target_col,
                marker,
                self.face_id,
                self.base_face,
                self.char_width,
                matrix_cols,
                self.decoration.marker_fill_padding,
                self.render_services,
            );
        }
        if self.physical_left {
            mirror_text_glyph_units(row);
        }
        row.rebuild_pointer_runs(self.char_width, self.row_width_px);
        row.hash = 0;
    }
}

struct RightBorderTextRenderRequest<'face> {
    text: String,
    area: GlyphArea,
    face_id: FaceId,
    base_face: &'face ResolvedFace,
    char_width: f32,
    matrix_cols: usize,
    source_offset: usize,
    start_col: usize,
}

fn render_right_border_text(
    row: &mut GlyphRow,
    render_services: &mut ChromeRowRenderServices<'_, '_>,
    request: RightBorderTextRenderRequest<'_>,
) {
    if request.text.is_empty() {
        return;
    }
    let mut source = right_border_text_source(request.text, request.face_id, request.source_offset);
    let mut source_state = DisplayRowSourceState::frame_local();
    render_services.render_item_source_fragment_from_glyph_row_columns(
        row,
        &mut source,
        &mut source_state,
        request.matrix_cols,
        request.char_width,
        request.face_id,
        request.base_face,
        request.start_col,
        request.matrix_cols,
        request.area,
    );
}

/// Put blanks after a left-to-right row's text, up to the border at
/// TARGET_COL. Returns how many characters that took.
fn pad_row_to_right_border(
    row: &mut GlyphRow,
    target_col: usize,
    request: TextWindowRightBorder,
    padding_face: &EffectiveWindowDefaultFace,
    matrix_cols: usize,
    render_services: &mut ChromeRowRenderServices<'_, '_>,
) -> usize {
    let preserved_trailing = pop_display_row_truncation_mark(row);
    let preserved_cols = usize::from(preserved_trailing.is_some());
    let before_final_cols = target_col.saturating_sub(preserved_cols);
    let trimmed = trim_display_row_text_to_columns(row, before_final_cols, request.char_width);
    let mut current_cols = trimmed.text_cols.get();

    let mut source_offset = 0usize;
    let padding_face_id = padding_face.face_id();
    let leading_padding = before_final_cols.saturating_sub(current_cols);
    if leading_padding > 0 {
        render_right_border_text(
            row,
            render_services,
            RightBorderTextRenderRequest {
                text: " ".repeat(leading_padding),
                area: GlyphArea::Text,
                face_id: padding_face_id,
                base_face: padding_face.face(),
                char_width: request.char_width,
                matrix_cols,
                source_offset,
                start_col: current_cols,
            },
        );
        mark_blanks_before_border(row, leading_padding);
        current_cols = current_cols.saturating_add(leading_padding);
        source_offset = source_offset.saturating_add(leading_padding);
    }

    if let Some(glyph) = preserved_trailing {
        render_right_border_text(
            row,
            render_services,
            RightBorderTextRenderRequest {
                text: "$".into(),
                area: GlyphArea::Text,
                face_id: glyph.face_id,
                base_face: padding_face.face(),
                char_width: request.char_width,
                matrix_cols,
                source_offset,
                start_col: current_cols,
            },
        );
        current_cols = current_cols.saturating_add(preserved_cols);
        source_offset = source_offset.saturating_add(preserved_cols);
    }

    let trailing_padding = target_col.saturating_sub(current_cols);
    if trailing_padding > 0 {
        render_right_border_text(
            row,
            render_services,
            RightBorderTextRenderRequest {
                text: " ".repeat(trailing_padding),
                area: GlyphArea::Text,
                face_id: padding_face_id,
                base_face: padding_face.face(),
                char_width: request.char_width,
                matrix_cols,
                source_offset,
                start_col: current_cols,
            },
        );
        mark_blanks_before_border(row, trailing_padding);
        source_offset = source_offset.saturating_add(trailing_padding);
    }
    source_offset
}

fn install_right_border_from_source_request(
    row: &mut GlyphRow,
    request: TextWindowRightBorder,
    border_face: &ResolvedFace,
    padding_face: &EffectiveWindowDefaultFace,
    matrix_cols: usize,
    render_services: &mut ChromeRowRenderServices<'_, '_>,
) {
    if matrix_cols == 0 {
        return;
    }
    let columns = request.margins.before_border(row.role, matrix_cols);
    let target_col = columns.text;
    // The text and the border after it.
    let row_cols = target_col + 1;
    row.enabled = true;
    // A row that redisplay reuses (cursor-only, scroll and edit paths) still has
    // the border of the last pass. The strings in the margin stay.
    let margin = &mut row.glyphs[GlyphArea::RightMargin.index()];
    margin.retain(|glyph| !matches!(glyph.provenance, GlyphProvenance::Mark));
    let prior_displays_text = row.displays_text;
    // The text of a right-to-left row reaches the border by itself. Its blanks
    // are left of the text, where the frame writer puts them.
    let source_offset = if row.reversed_p {
        0
    } else {
        pad_row_to_right_border(
            row,
            target_col,
            request,
            padding_face,
            row_cols,
            render_services,
        )
    };
    fill_right_margin_to_border(row, columns.right_margin, request, padding_face);
    render_right_border_text(
        row,
        render_services,
        RightBorderTextRenderRequest {
            text: request.ch.to_string(),
            area: GlyphArea::RightMargin,
            face_id: request.face_id,
            base_face: border_face,
            char_width: request.char_width,
            matrix_cols: row_cols,
            source_offset,
            start_col: target_col,
        },
    );
    row.displays_text = prior_displays_text;
}

/// Make the right margin end just before the border: cut what would lie under
/// it and put blanks in the cells that nothing is shown in.
fn fill_right_margin_to_border(
    row: &mut GlyphRow,
    columns: usize,
    request: TextWindowRightBorder,
    padding_face: &EffectiveWindowDefaultFace,
) {
    let margin = &mut row.glyphs[GlyphArea::RightMargin.index()];
    let shown = trim_glyphs_to_columns(margin, columns, request.char_width)
        .text_cols
        .get();
    let blanks = columns.saturating_sub(shown);
    if blanks > 0 {
        margin.push(
            Glyph::stretch(
                u16::try_from(blanks).unwrap_or(u16::MAX),
                padding_face.face_id(),
            )
            .with_provenance(GlyphProvenance::LineEnd)
            .with_pixel_width(blanks as f32 * request.char_width),
        );
    }
}

/// The blanks up to the border are the fill of the line, not text: GNU's
/// `extend_face_to_end_of_line` makes them. The cursor at the end of the line
/// stands before them.
fn mark_blanks_before_border(row: &mut GlyphRow, blanks: usize) {
    let text = &mut row.glyphs[GlyphArea::Text.index()];
    let first = text.len().saturating_sub(blanks);
    for glyph in &mut text[first..] {
        glyph.provenance = GlyphProvenance::LineEnd;
    }
}

struct TextWindowRightBorderRowsMutation<'base, 'emit, 'face> {
    render_services: ChromeRowRenderServices<'emit, 'face>,
    request: TextWindowRightBorder,
    border_face: &'base ResolvedFace,
    padding_face: &'base EffectiveWindowDefaultFace,
}

impl DisplayWindowRowsMutation for TextWindowRightBorderRowsMutation<'_, '_, '_> {
    fn apply(&mut self, row: &mut GlyphRow, matrix_cols: usize) {
        install_right_border_from_source_request(
            row,
            self.request,
            self.border_face,
            self.padding_face,
            matrix_cols,
            &mut self.render_services,
        );
    }
}

pub(crate) fn install_text_window_right_edge_markers(
    output_builder: &mut DisplayOutputBuilder,
    mut render_services: ChromeRowRenderServices<'_, '_>,
    request: TextWindowRightEdgeMarkers<'_>,
) {
    let row_width_px = output_builder.current_window_pixel_bounds().width;
    let graphical_lane_width = request.graphical_fringe_widths.map(|_| {
        let border = if request.column == TextWindowRightEdgeMarkerColumn::BeforeRightBorder {
            request.char_width
        } else {
            0.0
        };
        (output_builder.current_window_text_pixel_bounds().width - border).max(0.0)
    });
    for decoration in text_window_right_edge_marker_decorations(&request) {
        let Some(row) = output_builder.current_window_row(decoration.display_row_index) else {
            continue;
        };
        if let Some((left, right)) = request.graphical_fringe_widths {
            let corresponding = if row.reversed_p { left } else { right };
            if corresponding > 0.0 {
                continue;
            }
        }
        // A right-to-left row goes on past its left edge.
        let physical_left = row.reversed_p;
        let _ = output_builder.apply_current_window_row_mutation(
            decoration.display_row_index,
            TextWindowRightEdgeMarkerMutation {
                decoration,
                physical_left,
                row_width_px,
                graphical_lane_width,
                face_id: request.face_id,
                char_width: request.char_width,
                base_face: request.face,
                render_services: &mut render_services,
            },
        );
    }
}

pub(crate) fn install_text_window_right_border_rows(
    output_builder: &mut DisplayOutputBuilder,
    render_services: ChromeRowRenderServices<'_, '_>,
    request: TextWindowRightBorder,
    border_face: &ResolvedFace,
    padding_face: &EffectiveWindowDefaultFace,
) {
    output_builder.apply_last_window_rows_mutation(TextWindowRightBorderRowsMutation {
        render_services,
        request,
        border_face,
        padding_face,
    });
}

pub(crate) fn install_text_window_terminal_right_border(
    output_builder: &mut DisplayOutputBuilder,
    request: TextWindowTerminalRightBorder,
    mut render_services: ChromeRowRenderServices<'_, '_>,
    effective_default_face: &EffectiveWindowDefaultFace,
) -> FaceId {
    let border_face = render_services.resolve_frame_named_face(request.face_name);
    // GNU draws every realized face id from the single per-frame face cache
    // counter (`face_cache->used`, xfaces.c `lookup_face`). Allocate the
    // border's id from the frame-scoped allocator rather than a separate
    // `FaceResolver` counter that could collide with it.
    let border_face_id = crate::display_row::face_state::stable_face_id_for_resolved(
        render_services.face_ids(),
        &border_face,
    );
    {
        let bound = output_builder.bind_resolved_face(border_face_id, &border_face);
        install_output_resolved_face(output_builder, &bound, None)
    };
    install_text_window_right_border_rows(
        output_builder,
        render_services.reborrow(),
        TextWindowRightBorder {
            ch: request.ch,
            face_id: border_face_id,
            char_width: request.char_width,
            margins: request.margins,
        },
        &border_face,
        effective_default_face,
    );
    border_face_id
}
