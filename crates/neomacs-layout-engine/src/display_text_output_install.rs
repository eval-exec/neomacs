use crate::font::metrics::FontMetrics;
use crate::frame_face_arena::ResolvedFrameFace;
use crate::output::builder::DisplayOutputBuilder;
use crate::output::row_request::OutputRowLifecycleRequest;
use crate::output::window_request::OutputWindowLifecycleRequest;
use neomacs_display_protocol::glyph_matrix::GlyphRow;
use neomacs_display_protocol::types::Rect;

pub(crate) struct DisplayRowOutputInstall<'a> {
    display_row_index: usize,
    row: &'a GlyphRow,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayOutputRowStoredMetrics {
    pub(crate) pixel_y: f32,
    pub(crate) height_px: f32,
    pub(crate) ascent_px: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayOutputTextRowMetricsInstallRequest {
    line_spacing: f32,
    display_row_index: usize,
    absolute_y: f32,
    height_px: f32,
    ascent_px: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayOutputTextWindowBeginInstallRequest {
    window_id: u64,
    rows: usize,
    cols: usize,
    bounds: Rect,
    text_bounds: Rect,
    text_clip_bounds: Rect,
    selected: bool,
    row_capacity: crate::output::window_request::OutputWindowRowCapacity,
    bidi_paragraph_directions: crate::bidi::ParagraphDirections,
    text_geometry_units: neomacs_display_protocol::glyph_matrix::TextGeometryUnits,
    terminal_border: crate::output::window_request::TerminalBorderColumn,
    content_kind: neovm_core::window::SnapshotContentKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextWindowRowDecorationRequest {
    MarkCurrentTruncatedLeft,
}

impl<'a> DisplayRowOutputInstall<'a> {
    pub(crate) fn from_row(display_row_index: usize, row: &'a GlyphRow) -> Self {
        Self {
            display_row_index,
            row,
        }
    }

    pub(crate) fn install(self, builder: &mut DisplayOutputBuilder) {
        builder.install_output_row_lifecycle(
            OutputRowLifecycleRequest::complete_window_absolute_row(
                self.display_row_index,
                self.row,
                builder.current_window_pixel_bounds(),
            ),
        );
    }
}

impl DisplayOutputTextWindowBeginInstallRequest {
    pub(crate) fn new(
        window_id: u64,
        rows: usize,
        cols: usize,
        bounds: Rect,
        text_bounds: Rect,
        text_clip_bounds: Rect,
        selected: bool,
    ) -> Self {
        Self {
            window_id,
            rows,
            cols,
            bounds,
            text_bounds,
            text_clip_bounds,
            selected,
            row_capacity: crate::output::window_request::OutputWindowRowCapacity::Fixed,
            bidi_paragraph_directions: crate::bidi::ParagraphDirections::default(),
            text_geometry_units: neomacs_display_protocol::glyph_matrix::TextGeometryUnits::default(
            ),
            terminal_border: crate::output::window_request::TerminalBorderColumn::Absent,
            content_kind: neovm_core::window::SnapshotContentKind::FullPresentation,
        }
    }

    pub(crate) fn with_bidi_paragraph_directions(
        mut self,
        direction: crate::bidi::ParagraphDirections,
    ) -> Self {
        self.bidi_paragraph_directions = direction;
        self
    }

    pub(crate) fn with_text_geometry_units(
        mut self,
        units: neomacs_display_protocol::glyph_matrix::TextGeometryUnits,
    ) -> Self {
        self.text_geometry_units = units;
        self
    }

    pub(crate) fn with_terminal_border(
        mut self,
        border: crate::output::window_request::TerminalBorderColumn,
    ) -> Self {
        self.terminal_border = border;
        self
    }

    pub(crate) fn with_row_capacity(
        mut self,
        capacity: crate::output::window_request::OutputWindowRowCapacity,
    ) -> Self {
        self.row_capacity = capacity;
        self
    }

    pub(crate) fn with_content_kind(
        mut self,
        content_kind: neovm_core::window::SnapshotContentKind,
    ) -> Self {
        self.content_kind = content_kind;
        self
    }

    pub(crate) fn install(self, builder: &mut DisplayOutputBuilder) {
        builder.install_output_window_lifecycle(
            OutputWindowLifecycleRequest::begin(
                self.window_id,
                self.rows,
                self.cols,
                self.bounds,
                self.text_bounds,
                self.text_clip_bounds,
                self.selected,
            )
            .with_row_capacity(self.row_capacity)
            .with_content_kind(self.content_kind)
            .with_bidi_paragraph_directions(self.bidi_paragraph_directions)
            .with_text_geometry_units(self.text_geometry_units)
            .with_terminal_border(self.terminal_border),
        );
    }
}

impl DisplayOutputRowStoredMetrics {
    fn from_absolute_window_y(
        builder: &DisplayOutputBuilder,
        request_y: f32,
        height_px: f32,
        ascent_px: f32,
    ) -> Self {
        let window_y = builder.current_window_pixel_bounds().y;
        Self {
            pixel_y: request_y - window_y,
            height_px,
            ascent_px,
        }
    }
}

impl DisplayOutputTextRowMetricsInstallRequest {
    pub(crate) fn new(
        display_row_index: usize,
        absolute_y: f32,
        height_px: f32,
        ascent_px: f32,
    ) -> Self {
        Self {
            line_spacing: 0.0,
            display_row_index,
            absolute_y,
            height_px,
            ascent_px,
        }
    }

    pub(crate) fn with_line_spacing(mut self, spacing: f32) -> Self {
        self.line_spacing = spacing;
        self
    }

    pub(crate) fn display_row_index(self) -> usize {
        self.display_row_index
    }

    fn stored_metrics(self, builder: &DisplayOutputBuilder) -> DisplayOutputRowStoredMetrics {
        DisplayOutputRowStoredMetrics::from_absolute_window_y(
            builder,
            self.absolute_y,
            self.height_px,
            self.ascent_px,
        )
    }

    pub(crate) fn install(
        self,
        builder: &mut DisplayOutputBuilder,
    ) -> DisplayOutputRowStoredMetrics {
        let metrics = self.stored_metrics(builder);
        builder.install_output_row_lifecycle(OutputRowLifecycleRequest::metrics(
            self.display_row_index,
            metrics.pixel_y,
            metrics.height_px,
            metrics.ascent_px,
        ));
        let _ = builder.apply_current_window_row_mutation(
            self.display_row_index,
            RowLineSpacing(self.line_spacing),
        );
        metrics
    }
}

pub(crate) fn install_display_row(
    builder: &mut DisplayOutputBuilder,
    display_row_index: usize,
    row: &GlyphRow,
) {
    DisplayRowOutputInstall::from_row(display_row_index, row).install(builder);
}

pub(crate) fn install_output_resolved_face(
    builder: &mut DisplayOutputBuilder,
    face: &ResolvedFrameFace,
    metrics: Option<FontMetrics>,
) {
    builder.publish_output_face(&face.realized(metrics));
}

struct RowLineSpacing(f32);

impl crate::output::row_request::DisplayWindowRowMutation for RowLineSpacing {
    type Output = ();
    fn apply(self, row: &mut GlyphRow, _matrix_cols: usize) {
        row.line_spacing_px = self.0;
    }
}
