//! Complete, bounded row programs. Capture resolves source semantics. Rows
//! with bounded font policy defer measurement to a worker-local font service;
//! other admitted rows retain captured measurements. Execution uses the canonical writer
//! and never consults evaluator TLS.

use super::{ResolvedMappedTextInput, ResolvedSpacingInput, ResolvedTextInput};
use crate::display_face_ref::render_face_ref_id;
use crate::display_item::*;
use crate::display_pixel_calc::PixelCalcContext;
use crate::display_row::append_context::DisplayRowLineWrap;
use crate::display_row::builder::*;
use crate::display_row::face_state::{DisplayRowFace, DisplayRowMeasurementMode};
use crate::display_row::finalizer::DisplayRowLineEndFinalizer;
use crate::display_row::geometry::DisplayRowTextAreaOrigin;
use crate::display_row::metrics::DisplayRowFallbackMetrics;
use crate::display_source::DisplaySourceResumeCursor;
use crate::display_text_run_measurement::DisplayTextRunMeasurement;
use crate::types::LineWrapMode;
use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
use neomacs_display_protocol::glyph_matrix::{GlyphArea, GlyphRow};
use neomacs_display_protocol::types::{Color, FaceId};
use rustc_hash::FxHashMap;

/// Limits apply to capture as well as execution. A partial row is never a result.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RowProgramLimits {
    pub items: usize,
    pub text_bytes: usize,
    pub glyphs: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowProgramError {
    Unsupported,
    Budget,
    Incomplete,
    Overflow,
    MissingMeasurement,
    Cancelled,
}

/// No pixel-calculation expressions, image catalogs, or Lisp values. Literal
/// spacing is the only supported spacing operation at this boundary.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RowProgramGeometry {
    pub inherited_line_spacing: f32,
    pub character_wrap: bool,
    pub word_wrap: bool,
    pub word_wrap_policy: neovm_core::window::WordWrapPolicy,
    pub fringe: Option<crate::buffer_source::fringe_arrows::TruncationContinuationFringeRequest>,
    pub width: f32,
    pub text_origin: DisplayRowTextAreaOrigin,
    pub metrics: DisplayRowFallbackMetrics,
    pub tabs: DisplayTabPolicy,
    pub base_face: FaceId,
    pub background: Color,
}

impl RowProgramGeometry {
    fn right_edge(&self) -> f32 {
        self.text_origin.frame_x() + self.width
    }

    fn local_position(&self, position: DisplayRowPosition) -> DisplayRowPosition {
        position.at_screen_position(
            self.text_origin.window_local(position.x_px()),
            position.col(),
        )
    }

    /// GNU `it->line_wrap` for the row this program produces.
    /// `character_wrap` is the window's non-truncating mode and `word_wrap`
    /// its `word-wrap`, which is exactly the pair `init_iterator` folds into
    /// WORD_WRAP vs WINDOW_WRAP (src/xdisp.c:3416-3426).
    fn line_wrap(&self) -> DisplayRowLineWrap {
        DisplayRowLineWrap::for_window(
            if self.character_wrap {
                LineWrapMode::Wrap
            } else {
                LineWrapMode::Truncate
            },
            self.word_wrap,
        )
    }

    fn layout(&self) -> DisplayRowLayout {
        DisplayRowLayout {
            role: GlyphRowRole::Text,
            y_px: 0.0,
            height_px: self.metrics.row_height(),
            ascent_px: self.metrics.ascent(),
            char_width_px: self.metrics.char_width(),
            tab_policy: self.tabs.clone(),
            line_number_width_px: 0.0,
            base_face: RenderFaceRef::FaceId(self.base_face),
            pixel_calc: PixelCalcContext::for_chrome_row(
                self.width,
                self.metrics.char_width(),
                self.metrics.row_height(),
                Default::default(),
            ),
            space_image_params: None,
            line_wrap: self.line_wrap(),
        }
    }
}

#[derive(Clone, Debug)]
enum Operation {
    Text(ResolvedTextInput),
    Mapped(ResolvedMappedTextInput),
    Space(ResolvedSpacingInput),
    Break {
        span: SourceSpan,
        face: FaceId,
        line_height: DisplayLineHeightPolicy,
        line_spacing: f32,
        layout: DisplayItemLayout,
        pointer_appearance: Option<DisplayPointerAppearance>,
        edges: neomacs_display_protocol::face::BoxVerticalEdges,
        membership: neomacs_display_protocol::face::BoxRunMembership,
    },
}

fn preserves_buffer_anchor(source: &DisplaySourcePosition) -> bool {
    matches!(source, DisplaySourcePosition::LispString { .. })
        || matches!(source, DisplaySourcePosition::Synthetic { source_id, .. }
            if source_id.get() == crate::display_row::source_append::SyntheticTextMarker::InvisibleEllipsis.source_id())
}

impl Operation {
    fn capture(
        item: DisplayItem,
        base: FaceId,
        default_height: f32,
        inherited_line_spacing: f32,
    ) -> Result<Self, RowProgramError> {
        match &item.kind {
            DisplayItemKind::TextRun(_) => ResolvedTextInput::capture(item, base)
                .map(Self::Text)
                .map_err(|_| RowProgramError::Unsupported),
            DisplayItemKind::SourceMappedText(_) => ResolvedMappedTextInput::capture(item, base)
                .map(Self::Mapped)
                .map_err(|_| RowProgramError::Unsupported),
            DisplayItemKind::Stretch(_) => ResolvedSpacingInput::capture(item, base)
                .map(Self::Space)
                .map_err(|_| RowProgramError::Unsupported),
            DisplayItemKind::RowBreak(value)
                if !matches!(
                    value.line_spacing,
                    DisplayLineSpacingPolicy::Scale {
                        reference: DisplayLineSpacingReference::Named(_),
                        ..
                    }
                ) =>
            {
                Ok(Self::Break {
                    span: item.span,
                    face: render_face_ref_id(item.face, base),
                    line_height: value.line_height,
                    line_spacing: value
                        .line_spacing
                        .resolve(default_height, inherited_line_spacing),
                    layout: item.layout,
                    pointer_appearance: item.pointer_appearance,
                    edges: item.box_vertical_edges,
                    membership: item.box_run_membership,
                })
            }
            _ => Err(RowProgramError::Unsupported),
        }
    }

    fn into_item(self) -> DisplayItem {
        match self {
            Self::Text(input) => DisplayItem {
                span: input.span,
                face: RenderFaceRef::FaceId(input.face),
                kind: DisplayItemKind::TextRun(input.run),
                layout: input.layout,
                pointer_appearance: input.pointer_appearance,
                box_vertical_edges: input.box_vertical_edges,
                box_run_membership: input.box_run_membership,
            },
            Self::Mapped(input) => DisplayItem {
                span: input.span,
                face: RenderFaceRef::FaceId(input.face),
                kind: DisplayItemKind::SourceMappedText(
                    DisplaySourceMappedText::face_segment(input.text, input.glyph_string_start)
                        .with_measurement_face(input.measurement_face),
                ),
                layout: input.layout,
                pointer_appearance: input.pointer_appearance,
                box_vertical_edges: input.box_vertical_edges,
                box_run_membership: input.box_run_membership,
            },
            Self::Space(input) => input.into_display_item(),
            Self::Break {
                span,
                face,
                line_height,
                line_spacing,
                layout,
                pointer_appearance,
                edges,
                membership,
            } => {
                let mut item = DisplayItem::new(
                    span,
                    RenderFaceRef::FaceId(face),
                    DisplayItemKind::RowBreak(DisplayRowBreak {
                        line_height,
                        line_spacing: DisplayLineSpacingPolicy::Pixels(line_spacing),
                    }),
                );
                item.box_vertical_edges = edges;
                item.box_run_membership = membership;
                item.layout = layout;
                item.pointer_appearance = pointer_appearance;
                item
            }
        }
    }
}

/// Measurements come from the capturing frame's actual selected fonts. A
/// missing query is an admission failure, never permission to guess metrics.
#[derive(Clone, Debug)]
struct Measurements {
    backend: DisplayGeometryBackend,
    char_width: f32,
    glyph_advance_quantization: crate::glyph_advance::GlyphAdvanceQuantization,
    advances: FxHashMap<(char, FaceId, u8), Option<f32>>,
    vertical: FxHashMap<(char, FaceId), Option<DisplayRowVerticalMetrics>>,
    faces: FxHashMap<FaceId, (Option<f32>, Option<DisplayRowVerticalMetrics>)>,
    missing: bool,
}

impl Measurements {
    fn capture_item(
        &mut self,
        item: &DisplayItem,
        measurer: &mut dyn DisplayGlyphMeasurer,
        base: FaceId,
    ) {
        let face = render_face_ref_id(item.face, base);
        self.faces.entry(face).or_insert_with(|| {
            (
                measurer.face_space_width_px(face),
                measurer.face_vertical_metrics_px(face),
            )
        });
        let text = match &item.kind {
            DisplayItemKind::TextRun(run) => run.text.as_ref(),
            DisplayItemKind::SourceMappedText(run) => run.text.as_ref(),
            _ => "",
        };
        // Include the primary-space fallback used by tabs and literal spaces.
        for ch in text
            .chars()
            .chain(std::iter::once(' '))
            .chain(match &item.kind {
                DisplayItemKind::Stretch(DisplayStretch {
                    width: DisplayStretchWidth::RelativeToSource { source, .. },
                    ..
                }) => source.as_rust_char(),
                _ => None,
            })
        {
            self.vertical
                .entry((ch, face))
                .or_insert_with(|| measurer.glyph_vertical_metrics_px(ch, face));
            // Natural Unicode characters occupy zero, one or two columns.
            // Unsupported future width domains are rejected during execution.
            for columns in 0..=2 {
                let fallback = self.char_width.max(1.0) * f32::from(columns.max(1));
                self.advances
                    .entry((ch, face, columns))
                    .or_insert_with(|| measurer.glyph_advance_px(ch, face, columns, fallback));
            }
        }
    }
}

impl DisplayGlyphMeasurer for Measurements {
    fn glyph_advance_quantization(&self) -> crate::glyph_advance::GlyphAdvanceQuantization {
        self.glyph_advance_quantization
    }

    fn glyph_advance_px(
        &mut self,
        ch: char,
        face: FaceId,
        columns: u8,
        fallback: f32,
    ) -> Option<f32> {
        if fallback != self.char_width.max(1.0) * f32::from(columns.max(1)) {
            self.missing = true;
        }
        self.advances
            .get(&(ch, face, columns))
            .copied()
            .unwrap_or_else(|| {
                self.missing = true;
                None
            })
    }
    fn glyph_vertical_metrics_px(
        &mut self,
        ch: char,
        face: FaceId,
    ) -> Option<DisplayRowVerticalMetrics> {
        self.vertical.get(&(ch, face)).copied().unwrap_or_else(|| {
            self.missing = true;
            None
        })
    }
    fn face_vertical_metrics_px(&mut self, face: FaceId) -> Option<DisplayRowVerticalMetrics> {
        self.faces
            .get(&face)
            .map(|entry| entry.1)
            .unwrap_or_else(|| {
                self.missing = true;
                None
            })
    }
    fn face_space_width_px(&mut self, face: FaceId) -> Option<f32> {
        self.faces
            .get(&face)
            .map(|entry| entry.0)
            .unwrap_or_else(|| {
                self.missing = true;
                None
            })
    }
    fn display_geometry_backend(&self) -> DisplayGeometryBackend {
        self.backend
    }
    fn text_run_advances_px(&mut self, _: &str, _: FaceId, _: f32) -> DisplayTextRunMeasurement {
        // Every admitted text operation carries its whole-run plan separately.
        self.missing = true;
        DisplayTextRunMeasurement::PerChar
    }
}

/// The font authority follows the captured program through measurement and
/// assembly. A measured program retains its immutable receipts so a resumed
/// run never borrows whichever unrelated policy the worker installed last.
#[derive(Clone, Debug)]
enum ProgramFonts {
    Captured,
    Deferred(std::sync::Arc<super::font_measurement::FontMeasurementSnapshot>),
    Measured(std::sync::Arc<super::font_measurement::FontMeasurementSnapshot>),
}

impl ProgramFonts {
    fn snapshot(
        &self,
    ) -> Option<&std::sync::Arc<super::font_measurement::FontMeasurementSnapshot>> {
        match self {
            Self::Captured => None,
            Self::Deferred(snapshot) | Self::Measured(snapshot) => Some(snapshot),
        }
    }

    fn merged(&self, other: &Self) -> Result<Self, RowProgramError> {
        match (self, other) {
            (Self::Captured, Self::Captured) => Ok(Self::Captured),
            (
                Self::Deferred(left) | Self::Measured(left),
                Self::Deferred(right) | Self::Measured(right),
            ) => {
                // Assembly can restore one text run across the capture seam.
                // Its joined plan must be shaped again before row execution.
                let owner = if std::sync::Arc::ptr_eq(left, right) {
                    left.clone()
                } else {
                    std::sync::Arc::new(left.merged(right)?)
                };
                Ok(Self::Deferred(owner))
            }
            (Self::Captured, Self::Deferred(_) | Self::Measured(_))
            | (Self::Deferred(_) | Self::Measured(_), Self::Captured) => {
                Err(RowProgramError::Unsupported)
            }
        }
    }
}

enum ResumedRunFonts<'a> {
    Captured,
    Worker(&'a mut crate::font::metrics::FontMetricsService),
}

#[derive(Clone, Debug)]
pub(crate) struct RowProgram {
    trailing_text_continues: bool,
    buffer_source_start: Option<DisplaySourcePosition>,
    overlay_string_kinds: Vec<(usize, crate::display_origin::OverlayStringKind)>,
    geometry: RowProgramGeometry,
    fonts: ProgramFonts,
    operations: Vec<(Operation, DisplayTextRunMeasurement)>,
    measurements: Measurements,
    faces: Vec<DisplayRowFace>,
    limits: RowProgramLimits,
    glyph_advance_quantization: crate::glyph_advance::GlyphAdvanceQuantization,
}

/// Source consumption at a visual-row boundary. A continuation consumes no
/// newline and therefore has neither a newline hit cell nor an end-minus-one.
/// A right-truncated row consumes the complete physical line up to its newline
/// while keeping `row.end_charpos` at the end of its visible buffer prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ComputedRowEnd {
    Newline,
    Continuation,
    OverlayContinuation(crate::display_origin::OverlayStringKind),
    Truncated { visible_end: usize },
}

pub(crate) struct ComputedRow {
    pub row: GlyphRow,
    pub slots: Vec<DisplayRowGlyphSlot>,
    pub slot_heights: Vec<f32>,
    pub slot_overlay_anchors: Vec<Option<neovm_core::buffer::CharPos0>>,
    pub source: SourceSpan,
    pub end: DisplayRowPosition,
    pub end_kind: ComputedRowEnd,
    pub terminator_width: f32,
    pub terminator_height: f32,
    pub terminator_ascent: f32,
    pub fringe: Option<crate::buffer_source::fringe_arrows::TruncationContinuationFringeRequest>,
    pub continuation: bool,
}

pub(crate) enum RowMeasurements<'a> {
    Captured(&'a mut dyn DisplayGlyphMeasurer),
    Deferred(
        std::sync::Arc<super::font_measurement::FontMeasurementSnapshot>,
        crate::glyph_advance::GlyphAdvanceQuantization,
    ),
}

mod assembly;
mod continuation;

impl RowProgram {
    fn glyph_measurement_mode(&self) -> DisplayRowMeasurementMode {
        DisplayRowMeasurementMode::from_frame_policy(
            self.measurements.backend == DisplayGeometryBackend::WindowSystemPixels,
            self.glyph_advance_quantization
                == crate::glyph_advance::GlyphAdvanceQuantization::PreserveLogicalPixels,
        )
    }

    /// The iterator must be bounded at acquisition, before it allocates an
    /// item. These limits additionally bound everything retained in the job.
    pub(crate) fn capture(
        geometry: RowProgramGeometry,
        items: impl IntoIterator<Item = DisplayItem>,
        faces: Vec<DisplayRowFace>,
        measurer: &mut dyn DisplayGlyphMeasurer,
        limits: RowProgramLimits,
    ) -> Result<Self, RowProgramError> {
        let quantization = measurer.glyph_advance_quantization();
        Self::capture_inner(
            geometry,
            items,
            faces,
            Some(measurer),
            None,
            limits,
            false,
            quantization,
        )
    }

    pub(crate) fn supports_deferred_text(items: &[DisplayItem]) -> bool {
        items.iter().all(|item| match &item.kind {
            DisplayItemKind::TextRun(_) => true,
            DisplayItemKind::SourceMappedText(_) => true,
            DisplayItemKind::Stretch(DisplayStretch {
                width: DisplayStretchWidth::RelativeToSource { source, .. },
                ..
            }) => source.as_rust_char().is_some(),
            DisplayItemKind::Stretch(_) | DisplayItemKind::RowBreak(_) => true,
            _ => false,
        })
    }

    #[cfg(test)]
    pub(crate) fn capture_deferred(
        geometry: RowProgramGeometry,
        items: Vec<DisplayItem>,
        faces: Vec<DisplayRowFace>,
        fonts: std::sync::Arc<super::font_measurement::FontMeasurementSnapshot>,
        limits: RowProgramLimits,
        quantization: crate::glyph_advance::GlyphAdvanceQuantization,
    ) -> Result<Self, RowProgramError> {
        if !Self::supports_deferred_text(&items) {
            return Err(RowProgramError::Unsupported);
        }
        Self::capture_inner(
            geometry,
            items,
            faces,
            None,
            Some(fonts),
            limits,
            false,
            quantization,
        )
    }

    pub(crate) fn capture_fragment(
        geometry: RowProgramGeometry,
        items: Vec<DisplayItem>,
        faces: Vec<DisplayRowFace>,
        measurements: RowMeasurements<'_>,
        limits: RowProgramLimits,
    ) -> Result<Self, RowProgramError> {
        let (measurer, fonts, quantization) = match measurements {
            RowMeasurements::Captured(measurer) => {
                let quantization = measurer.glyph_advance_quantization();
                (Some(measurer), None, quantization)
            }
            RowMeasurements::Deferred(fonts, quantization) => {
                if !Self::supports_deferred_text(&items) {
                    return Err(RowProgramError::Unsupported);
                }
                (None, Some(fonts), quantization)
            }
        };
        Self::capture_inner(
            geometry,
            items,
            faces,
            measurer,
            fonts,
            limits,
            true,
            quantization,
        )
    }

    fn capture_inner(
        geometry: RowProgramGeometry,
        items: impl IntoIterator<Item = DisplayItem>,
        faces: Vec<DisplayRowFace>,
        mut measurer: Option<&mut dyn DisplayGlyphMeasurer>,
        deferred_fonts: Option<std::sync::Arc<super::font_measurement::FontMeasurementSnapshot>>,
        limits: RowProgramLimits,
        permit_fragment: bool,
        glyph_advance_quantization: crate::glyph_advance::GlyphAdvanceQuantization,
    ) -> Result<Self, RowProgramError> {
        if faces.len() > limits.items
            || !geometry.width.is_finite()
            || !geometry.right_edge().is_finite()
            || geometry.width <= 0.0
        {
            return Err(RowProgramError::Budget);
        }
        let mut metadata_bytes = geometry
            .tabs
            .stop_cols
            .len()
            .saturating_mul(std::mem::size_of::<usize>());
        for face in &faces {
            if face.stipple.is_some() {
                return Err(RowProgramError::Unsupported);
            }
            metadata_bytes = metadata_bytes
                .saturating_add(face.font_family.len())
                .saturating_add(face.font_file_path.as_ref().map_or(0, |path| path.len()))
                .saturating_add(face.lisp_name.as_ref().map_or(0, |name| name.len()));
        }
        if metadata_bytes > limits.text_bytes {
            return Err(RowProgramError::Budget);
        }
        let mut measurements = Measurements {
            backend: measurer
                .as_ref()
                .map_or(DisplayGeometryBackend::WindowSystemPixels, |m| {
                    m.display_geometry_backend()
                }),
            char_width: geometry.metrics.char_width(),
            glyph_advance_quantization,
            advances: Default::default(),
            vertical: Default::default(),
            faces: Default::default(),
            missing: false,
        };
        let mut operations = Vec::new();
        let mut bytes = metadata_bytes;
        let mut glyphs = 0usize;
        let mut complete = false;
        for item in items {
            if complete {
                return Err(RowProgramError::Unsupported);
            }
            if operations.len() == limits.items {
                return Err(RowProgramError::Budget);
            }
            if item.layout.break_after_row {
                return Err(RowProgramError::Unsupported);
            }
            let text = match &item.kind {
                DisplayItemKind::TextRun(run) => run.text.as_ref(),
                DisplayItemKind::SourceMappedText(run) => run.text.as_ref(),
                _ => "",
            };
            bytes = bytes.saturating_add(text.len());
            // Wide glyph padding and the newline fill can each add slots.
            glyphs = glyphs.saturating_add(text.chars().count().saturating_mul(2).max(1));
            if bytes > limits.text_bytes || glyphs > limits.glyphs {
                return Err(RowProgramError::Budget);
            }
            let face = render_face_ref_id(item.face, geometry.base_face);
            if !faces.iter().any(|candidate| candidate.face_id == face)
                || !faces
                    .iter()
                    .any(|candidate| candidate.face_id == item_measurement_face(&item, face))
            {
                return Err(RowProgramError::Unsupported);
            }
            let plan = if text.is_empty() || measurer.is_none() {
                DisplayTextRunMeasurement::PerChar
            } else {
                measure_item_text_run(
                    &item,
                    *measurer
                        .as_mut()
                        .ok_or(RowProgramError::MissingMeasurement)?,
                    geometry.base_face,
                    geometry.metrics.char_width(),
                )
            };
            if let Some(measurer) = measurer.as_mut() {
                measurements.capture_item(&item, *measurer, geometry.base_face);
            }
            complete = matches!(item.kind, DisplayItemKind::RowBreak(_));
            operations.push((
                Operation::capture(
                    item,
                    geometry.base_face,
                    geometry.metrics.row_height(),
                    geometry.inherited_line_spacing,
                )?,
                plan,
            ));
        }
        if operations.is_empty() || (!complete && !permit_fragment) {
            return Err(RowProgramError::Incomplete);
        }
        Ok(Self {
            trailing_text_continues: false,
            buffer_source_start: None,
            overlay_string_kinds: Vec::new(),
            geometry,
            fonts: match deferred_fonts {
                Some(snapshot) => ProgramFonts::Deferred(snapshot),
                None => ProgramFonts::Captured,
            },
            operations,
            measurements,
            faces,
            limits,
            glyph_advance_quantization,
        })
    }

    pub(crate) fn with_buffer_source_start(mut self, start: DisplaySourcePosition) -> Self {
        self.buffer_source_start = Some(start);
        self
    }

    pub(crate) fn with_overlay_string_kinds(
        mut self,
        kinds: Vec<(usize, crate::display_origin::OverlayStringKind)>,
    ) -> Self {
        self.overlay_string_kinds = kinds;
        self
    }

    pub(crate) fn with_trailing_text_continuation(mut self, continues: bool) -> Self {
        self.trailing_text_continues = continues;
        self
    }

    pub(crate) fn font_snapshot_identity(&self) -> Option<usize> {
        self.fonts
            .snapshot()
            .map(|snapshot| std::sync::Arc::as_ptr(snapshot) as usize)
    }

    pub(crate) fn font_bytes(&self) -> usize {
        self.fonts.snapshot().map_or(0, |fonts| fonts.bytes())
    }

    pub(crate) fn measure_on_worker(
        &mut self,
        worker: &mut super::font_measurement::WorkerFontMeasurements,
        cancelled: &impl Fn() -> bool,
    ) -> Result<(), RowProgramError> {
        let snapshot = match &self.fonts {
            ProgramFonts::Captured | ProgramFonts::Measured(_) => return Ok(()),
            ProgramFonts::Deferred(snapshot) => snapshot.clone(),
        };
        let fonts = worker.prepare(&snapshot, &self.faces, cancelled)?;
        self.measure_operations(fonts, cancelled)?;
        self.fonts = ProgramFonts::Measured(snapshot);
        Ok(())
    }

    fn measure_operations(
        &mut self,
        fonts: &mut crate::font::metrics::FontMetricsService,
        cancelled: &impl Fn() -> bool,
    ) -> Result<(), RowProgramError> {
        let mut measurer = crate::display_row::face_state::DisplayRowGlyphMeasurer::with_mode(
            &self.faces,
            Some(&mut *fonts),
            self.geometry.metrics.char_width(),
            self.glyph_advance_quantization,
            self.glyph_measurement_mode(),
        );
        for (operation, plan) in &mut self.operations {
            if cancelled() {
                return Err(RowProgramError::Cancelled);
            }
            let item = operation.clone().into_item();
            let text = match &item.kind {
                DisplayItemKind::TextRun(run) => run.text.as_ref(),
                DisplayItemKind::SourceMappedText(run) => run.text.as_ref(),
                DisplayItemKind::ControlChar { .. }
                | DisplayItemKind::Glyphless(_)
                | DisplayItemKind::Stretch(_)
                | DisplayItemKind::MediaReplacement(_)
                | DisplayItemKind::RowBreak(_) => "",
            };
            if !text.is_empty() {
                *plan = measure_item_text_run(
                    &item,
                    &mut measurer,
                    self.geometry.base_face,
                    self.geometry.metrics.char_width(),
                );
            }
            self.measurements
                .capture_item(&item, &mut measurer, self.geometry.base_face);
        }
        if fonts.worker_font_policy_missing() {
            return Err(RowProgramError::MissingMeasurement);
        }
        Ok(())
    }

    pub(crate) fn limits(&self) -> RowProgramLimits {
        self.limits
    }

    /// Single-row test adapter. A continuation requires the visual-row API;
    /// callers of this adapter only accept a complete physical line.
    #[cfg(test)]
    pub(crate) fn compute(
        self,
        cancelled: impl Fn() -> bool,
    ) -> Result<ComputedRow, RowProgramError> {
        let mut rows = self.compute_visual_rows(1, cancelled)?;
        let row = rows.pop().ok_or(RowProgramError::Incomplete)?;
        if row.end_kind != ComputedRowEnd::Newline {
            return Err(RowProgramError::Overflow);
        }
        Ok(row)
    }

    #[cfg(test)]
    pub(crate) fn compute_visual_rows(
        self,
        row_limit: usize,
        cancelled: impl Fn() -> bool,
    ) -> Result<Vec<ComputedRow>, RowProgramError> {
        match &self.fonts {
            ProgramFonts::Captured => {
                self.compute_visual_rows_inner(row_limit, cancelled, ResumedRunFonts::Captured)
            }
            ProgramFonts::Deferred(_) | ProgramFonts::Measured(_) => {
                Err(RowProgramError::MissingMeasurement)
            }
        }
    }

    pub(crate) fn compute_visual_rows_on_worker(
        mut self,
        worker: &mut super::font_measurement::WorkerFontMeasurements,
        row_limit: usize,
        cancelled: impl Fn() -> bool,
    ) -> Result<Vec<ComputedRow>, RowProgramError> {
        self.measure_on_worker(worker, &cancelled)?;
        let snapshot = match &self.fonts {
            ProgramFonts::Captured => {
                return self.compute_visual_rows_inner(
                    row_limit,
                    cancelled,
                    ResumedRunFonts::Captured,
                );
            }
            ProgramFonts::Deferred(_) => return Err(RowProgramError::MissingMeasurement),
            ProgramFonts::Measured(snapshot) => snapshot.clone(),
        };
        let fonts = worker.prepare(&snapshot, &self.faces, &cancelled)?;
        self.compute_visual_rows_inner(row_limit, cancelled, ResumedRunFonts::Worker(fonts))
    }

    /// Execute captured operations within the row budget using resumed fonts.
    /// Preserve source/newline geometry and propagate cancellation or layout errors.
    fn compute_visual_rows_inner(
        mut self,
        row_limit: usize,
        cancelled: impl Fn() -> bool,
        mut resumed_fonts: ResumedRunFonts<'_>,
    ) -> Result<Vec<ComputedRow>, RowProgramError> {
        if row_limit == 0 {
            return Err(RowProgramError::Budget);
        }
        let measurement_mode = self.glyph_measurement_mode();
        // Buffer text may wrap around owned strings. A string that itself
        // overflows still needs a resumable string-stack row entry point.
        let can_wrap = self.geometry.character_wrap
            && self
                .operations
                .iter()
                .all(|(operation, _)| match operation {
                    Operation::Text(_) | Operation::Mapped(_) | Operation::Break { .. } => true,
                    _ => false,
                });
        let physical_complete = self.is_complete();
        let layout = self.geometry.layout();
        let glyph_advance_quantization = self.glyph_advance_quantization;
        let glyph_measurement_mode = self.glyph_measurement_mode();
        let mut row = new_display_row(&layout);
        let mut position = DisplayRowPosition::new(self.geometry.text_origin.frame_x(), 0);
        let mut slots = Vec::new();
        let mut slot_heights = Vec::new();
        let mut slot_overlay_anchors = Vec::new();
        let mut source_start = self.buffer_source_start;
        let mut source_end = None;
        let mut terminator_width = self.geometry.metrics.char_width();
        let mut terminator_height = self.geometry.metrics.row_height();
        let mut terminator_ascent = self.geometry.metrics.ascent();
        let mut rows = Vec::new();
        let mut completed_glyphs = 0usize;
        let mut predecessor_extend = None;
        let mut physical_line_tabs =
            crate::display_row::builder::DisplayPhysicalLineTabState::default();
        let operations: Vec<_> = self
            .operations
            .into_iter()
            .map(|(operation, plan)| (operation.into_item(), plan))
            .collect();
        // Insertions preserve the buffer iterator at their attachment. Keep
        // that origin separately from each string's glyph provenance so a
        // word-wrap rewind replays the insertion before its anchor character.
        let mut buffer_position = source_start.clone();
        let buffer_anchors: Vec<_> = operations
            .iter()
            .map(|(item, _)| {
                if preserves_buffer_anchor(&item.span.start) {
                    buffer_position
                        .clone()
                        .unwrap_or_else(|| item.span.start.clone())
                } else {
                    buffer_position = Some(item.span.end.clone());
                    item.span.start.clone()
                }
            })
            .collect();
        // Whole-run admission is a property of the source run, not of the
        // visual row it is being placed on: resolve it once per operation.
        let whole_run_operations: Vec<bool> = operations
            .iter()
            .map(|(item, _)| whole_run_render_admitted(item))
            .collect();
        let mut operation_index = 0;
        let mut operation_offset = 0;
        let mut scalar_operations = rustc_hash::FxHashSet::default();
        let mut word_wrap = crate::display_row::walk_state::WordWrapRenderState::new(
            can_wrap && self.geometry.word_wrap,
        )
        .with_policy(self.geometry.word_wrap_policy.clone());
        while let Some((original, original_plan)) = operations.get(operation_index) {
            let item = if operation_offset == 0 {
                original.clone()
            } else {
                // A program resumes an operation it already placed part of, so
                // only a resumable tail can express the cut; an operation the
                // line refused whole (or exhausted) has no program form.
                match crate::display_row::render_item::clipped_display_item_remainder_after_chars(
                    original.clone(),
                    operation_offset,
                ) {
                    crate::display_row::render_item::DisplayRowClippedRemainder::Resume(item) => {
                        item
                    }
                    crate::display_row::render_item::DisplayRowClippedRemainder::DeferWhole(_)
                    | crate::display_row::render_item::DisplayRowClippedRemainder::Nothing => {
                        return Err(RowProgramError::Unsupported);
                    }
                }
            };
            let plan = match &mut resumed_fonts {
                ResumedRunFonts::Worker(fonts) if operation_offset > 0 => {
                    // A continuation is a fresh source run. Joining scripts
                    // must be shaped from this suffix, not sliced out of a plan
                    // whose leading context belongs to the previous row. This
                    // also applies after whole-run admission refused the first
                    // glyph and the canonical producer switched to scalar
                    // emission: that scalar fallback is based on the freshly
                    // shaped suffix, not the original run's glyph plan.
                    let mut measurer =
                        crate::display_row::face_state::DisplayRowGlyphMeasurer::with_mode(
                            &self.faces,
                            Some(&mut **fonts),
                            self.geometry.metrics.char_width(),
                            glyph_advance_quantization,
                            glyph_measurement_mode,
                        );
                    let plan = measure_item_text_run(
                        &item,
                        &mut measurer,
                        self.geometry.base_face,
                        self.geometry.metrics.char_width(),
                    );
                    if fonts.worker_font_policy_missing() {
                        return Err(RowProgramError::MissingMeasurement);
                    }
                    plan
                }
                ResumedRunFonts::Captured => {
                    if operation_offset > 0
                        && self.measurements.backend == DisplayGeometryBackend::WindowSystemPixels
                        && matches!(original_plan, DisplayTextRunMeasurement::Measured(_))
                        && matches!(&item.kind, DisplayItemKind::TextRun(run) if !run.text.is_ascii())
                    {
                        // Captured advances do not prove that native shaping
                        // is independent of the context removed by a wrap.
                        return Err(RowProgramError::Unsupported);
                    }
                    measurement_suffix(
                        original_plan,
                        operation_offset,
                        text_byte_offset(original, operation_offset)?,
                    )
                }
                ResumedRunFonts::Worker(_) => measurement_suffix(
                    original_plan,
                    operation_offset,
                    text_byte_offset(original, operation_offset)?,
                ),
            };
            let plan = if scalar_operations.contains(&operation_index) {
                let DisplayItemKind::TextRun(run) = &item.kind else {
                    unreachable!()
                };
                plan.scalar_fallback(&run.text)
            } else {
                plan
            };
            if cancelled() {
                return Err(RowProgramError::Cancelled);
            }
            source_start.get_or_insert_with(|| buffer_anchors[operation_index].clone());
            source_end = Some(item.span.end.clone());
            let newline = if let DisplayItemKind::RowBreak(value) = item.kind {
                Some((
                    value,
                    render_face_ref_id(item.face, self.geometry.base_face),
                    item.box_vertical_edges,
                    item.box_run_membership,
                ))
            } else {
                None
            };
            // Source-slot height describes the active face at this item,
            // not the eventual maximum height of the complete row.
            let face = render_face_ref_id(item.face, self.geometry.base_face);
            let face_metrics = self
                .faces
                .iter()
                .find(|candidate| candidate.face_id == face)
                .map(|face| face.metrics)
                .ok_or(RowProgramError::Unsupported)?;
            let face_height = face_metrics.line_height_px();
            let active_extend = self
                .faces
                .iter()
                .find(|value| value.face_id == face && value.extend)
                .map(|value| {
                    crate::display_row::face_state::DisplayRowExtendFace::new(
                        value.background,
                        face,
                        crate::display_row::metrics::DisplayRowMeasuredFaceMetrics::new(
                            face_metrics.char_width_for_mode(
                                self.geometry.metrics.char_width(),
                                measurement_mode,
                            ),
                            face_height,
                            face_metrics.ascent_px(),
                            0.0,
                        ),
                    )
                });
            // Visible buffer layout installs the active face's minimum
            // extents before emitting an item. Preserve that descent even
            // when every glyph in the item is raised above the baseline.
            let minimum = self.measurements.face_vertical_metrics_px(face).unwrap_or(
                DisplayRowVerticalMetrics::new(face_height, face_metrics.ascent_px()),
            );
            let mut item_layout = layout.clone();
            item_layout.height_px = row.height_px.max(minimum.height_px());
            item_layout.ascent_px = row.ascent_px.max(minimum.ascent_px());
            let render_item =
                crate::display_row::render_item::DisplayRowRenderItem::from_source_item(item);
            let can_split =
                can_wrap && matches!(render_item.source_item().kind, DisplayItemKind::TextRun(_));
            let checkpoint = DisplayRowGlyphCheckpoint::capture(&row);
            let row_height_before_item = row.height_px;
            let row_ascent_before_item = row.ascent_px;
            let row_spacing_before_item = row.line_spacing_px;
            let previous_slots = slots.len();
            let insertion = matches!(
                original.span.start,
                DisplaySourcePosition::LispString { .. }
            );
            if insertion
                && operation_offset == 0
                && operation_index.checked_sub(1).is_none_or(|previous| {
                    !matches!(
                        operations[previous].0.span.start,
                        DisplaySourcePosition::LispString { .. }
                    )
                })
                && let DisplayItemKind::TextRun(run) = &original.kind
                && let Some(first) = run.text.chars().next()
                && let DisplaySourcePosition::Buffer {
                    char_pos, byte_pos, ..
                } = buffer_anchors[operation_index]
            {
                word_wrap.record_candidate_at(
                    first,
                    DisplaySourceResumeCursor::BeforeOverlayStrings(
                        crate::display_source::DisplaySourceTextPosition::new(
                            byte_pos.get(),
                            char_pos.get() as i64,
                        ),
                    ),
                    previous_slots,
                    (None, None),
                    checkpoint,
                    position,
                    predecessor_extend,
                );
            }
            let mut progress = DisplayRowProgressWriter::with_text_run_measurement_and_glyph_measurer_for_area_and_start_policy(
                &item_layout, &mut row, plan, &mut self.measurements, position, self.geometry.right_edge(),
                self.geometry.text_origin, GlyphArea::Text,
                match render_item.source_item().span.start {
                    DisplaySourcePosition::Buffer { .. }
                    | DisplaySourcePosition::LispString { .. }
                    | DisplaySourcePosition::Synthetic { .. } => DisplayRowAppendStartPolicy::SourcePosition,
                },
            ).with_buffer_tab_admission().push_item(render_item.row_item_for_write());

            // The canonical buffer producer retries the unconsumed tail as a
            // fresh source run as soon as a whole-run append is clipped. This
            // matters for joining scripts: the rejected glyph can have a
            // different advance when shaped with the remaining suffix as its
            // context. Mirror that admission-refusal branch on the worker,
            // before closing the row, using the same measurement seam as row
            // continuations.
            if progress.status() == DisplayRowAppendStatus::Clipped
                && progress.emitted_glyphs() > 0
                && let ResumedRunFonts::Worker(fonts) = &mut resumed_fonts
                && let DisplayItemKind::TextRun(run) = &render_item.source_item().kind
                && run
                    .text
                    .chars()
                    .any(|ch| crate::composition::complex_script(ch).is_some())
            {
                let mut appended = progress.slots().to_vec();
                let start = progress.start();
                let mut end = progress.end();
                let mut current = render_item.source_item().clone();
                let mut consumed = progress.emitted_glyphs();
                let mut status = progress.status();
                while status == DisplayRowAppendStatus::Clipped {
                    let current_char_count = match &current.kind {
                        DisplayItemKind::TextRun(run) => run.text.chars().count(),
                        _ => break,
                    };
                    if consumed >= current_char_count {
                        // The fresh walk advances past a completed text run
                        // even if the producer marked the final append
                        // clipped. Do not report another row boundary once
                        // there is no suffix left to reconsider.
                        status = DisplayRowAppendStatus::Complete;
                        break;
                    }
                    let remainder = match crate::display_row::render_item::
                        clipped_display_item_remainder_after_chars(current, consumed)
                    {
                        crate::display_row::render_item::DisplayRowClippedRemainder::Resume(item) => item,
                        crate::display_row::render_item::DisplayRowClippedRemainder::DeferWhole(_)
                        | crate::display_row::render_item::DisplayRowClippedRemainder::Nothing => break,
                    };
                    if !matches!(&remainder.kind, DisplayItemKind::TextRun(_)) {
                        break;
                    }
                    let mut measurer =
                        crate::display_row::face_state::DisplayRowGlyphMeasurer::with_mode(
                            &self.faces,
                            Some(&mut **fonts),
                            self.geometry.metrics.char_width(),
                            glyph_advance_quantization,
                            glyph_measurement_mode,
                        );
                    let mut suffix_plan = measure_item_text_run(
                        &remainder,
                        &mut measurer,
                        self.geometry.base_face,
                        self.geometry.metrics.char_width(),
                    );
                    if scalar_operations.contains(&operation_index) {
                        let DisplayItemKind::TextRun(run) = &remainder.kind else {
                            unreachable!("clipped suffix was checked as a text run")
                        };
                        suffix_plan = suffix_plan.scalar_fallback(&run.text);
                    }
                    if fonts.worker_font_policy_missing() {
                        return Err(RowProgramError::MissingMeasurement);
                    }
                    let suffix =
                        crate::display_row::render_item::DisplayRowRenderItem::from_source_item(
                            remainder.clone(),
                        );
                    let suffix_progress = DisplayRowProgressWriter::
                        with_text_run_measurement_and_glyph_measurer_for_area_and_start_policy(
                            &item_layout,
                            &mut row,
                            suffix_plan,
                            &mut self.measurements,
                            end,
                            self.geometry.right_edge(),
                            self.geometry.text_origin,
                            GlyphArea::Text,
                            match remainder.span.start {
                                DisplaySourcePosition::Buffer { .. } => {
                                    DisplayRowAppendStartPolicy::SourcePosition
                                }
                                DisplaySourcePosition::LispString { .. }
                                | DisplaySourcePosition::Synthetic { .. } => {
                                    DisplayRowAppendStartPolicy::ReconcileWithRowTail
                                }
                            },
                        )
                        .with_buffer_tab_admission()
                        .push_item(suffix.row_item_for_write());
                    let newly_emitted = suffix_progress.emitted_glyphs();
                    if newly_emitted == 0 {
                        status = DisplayRowAppendStatus::Clipped;
                        break;
                    }
                    appended.extend_from_slice(suffix_progress.slots());
                    end = suffix_progress.end();
                    consumed = newly_emitted;
                    status = suffix_progress.status();
                    current = remainder;
                }
                progress = crate::display_row::builder::DisplayRowAppendProgress::from_positions(
                    start, end, status, appended,
                );
            }
            if self.measurements.missing {
                return Err(RowProgramError::MissingMeasurement);
            }
            // The canonical walk renders a run it admits to the single-pass
            // whole-run append from that run's OWN mixed measurement, keeps
            // the measurement for the fitting prefix, and re-produces the
            // remainder from the resume position as a fresh run (GNU produces
            // glyphs once and stops at the row edge, src/xdisp.c:10422-10451,
            // so a composed cluster keeps its shaped advance). Only a run the
            // walk cannot admit that way -- or one whose FIRST glyph the row
            // refused, which drops the producer to character granularity --
            // is rendered as scalar character elements. Mirrored here so a
            // clipped continuation row carries the same advances as fresh
            // canonical layout.
            let canonical_scalar_run = progress.status() == DisplayRowAppendStatus::Clipped
                && !scalar_operations.contains(&operation_index)
                && matches!(&render_item.source_item().kind, DisplayItemKind::TextRun(run)
                    if !run.text.is_ascii() && run.composition == DisplayTextComposition::Independent)
                && (!whole_run_operations[operation_index] || progress.slots().is_empty());
            if canonical_scalar_run {
                checkpoint.restore(&mut row);
                scalar_operations.insert(operation_index);
                continue;
            }
            let anchor_preserving = preserves_buffer_anchor(&render_item.source_item().span.start);
            if word_wrap.is_enabled()
                && !anchor_preserving
                && let DisplayItemKind::TextRun(run) = &render_item.source_item().kind
            {
                crate::display_row::word_wrap::record_text_progress(
                    &run.text,
                    crate::display_source::DisplaySourceTextOrigin::new(0),
                    &mut word_wrap,
                    previous_slots,
                    (None, None),
                    checkpoint,
                    DisplayRowGlyphCheckpoint::capture(&row),
                    &progress,
                    predecessor_extend,
                    active_extend,
                );
                // The canonical scalar overflow path records the next word
                // boundary even when its first glyph did not fit this row.
                if progress.status() == DisplayRowAppendStatus::Clipped
                    && let Some(ch) = run.text.chars().nth(progress.slots().len())
                    && let DisplaySourcePosition::Buffer {
                        char_pos, byte_pos, ..
                    } = render_item.source_item().span.start.advanced_by(
                        progress.slots().len(),
                        text_byte_offset(render_item.source_item(), progress.slots().len())?,
                    )
                {
                    word_wrap.record_candidate_at(
                        ch,
                        DisplaySourceResumeCursor::AfterOverlayStrings(
                            crate::display_source::DisplaySourceTextPosition::new(
                                byte_pos.get(),
                                char_pos.get() as i64,
                            ),
                        ),
                        previous_slots + progress.slots().len(),
                        (None, None),
                        DisplayRowGlyphCheckpoint::capture(&row),
                        progress.end(),
                        if progress.slots().is_empty() {
                            predecessor_extend
                        } else {
                            active_extend
                        },
                    );
                }
            }
            if insertion
                && operations.get(operation_index + 1).is_none_or(|(next, _)| {
                    !matches!(next.span.start, DisplaySourcePosition::LispString { .. })
                })
                && let DisplayItemKind::TextRun(run) = &original.kind
                && let Some(last) = run.text.chars().last()
            {
                word_wrap.allow_after_current_char(last);
            }
            let position_before_item = position;
            position = progress.end();
            let overlay_anchor = if matches!(
                render_item.source_item().span.start,
                DisplaySourcePosition::LispString { .. }
            ) {
                match buffer_anchors[operation_index] {
                    DisplaySourcePosition::Buffer { char_pos, .. } => Some(char_pos),
                    _ => None,
                }
            } else {
                None
            };
            if let DisplayItemKind::SourceMappedText(mapped) = &render_item.source_item().kind
                && let Some(measurement_face) = mapped.measurement_face
            {
                // A pushed `'display` string emits per-glyph hit slots (matching
                // canonical layout and GNU `row->glyphs[TEXT_AREA][it.hpos]`),
                // using the underlying buffer measurement face's line height.
                let height = self
                    .faces
                    .iter()
                    .find(|face| face.face_id == measurement_face)
                    .ok_or(RowProgramError::Unsupported)?
                    .metrics
                    .line_height_px();
                slot_heights.extend(std::iter::repeat_n(height, progress.slots().len()));
                slot_overlay_anchors.extend(std::iter::repeat_n(None, progress.slots().len()));
                slots.extend(progress.slots().iter().cloned());
            } else if overlay_anchor.is_some() {
                slot_heights.extend(std::iter::repeat_n(row.height_px, progress.slots().len()));
                slot_overlay_anchors
                    .extend(std::iter::repeat_n(overlay_anchor, progress.slots().len()));
                slots.extend(progress.slots().iter().cloned());
            } else {
                slot_heights.extend(
                    progress.slots().iter().map(|slot| {
                        slot.cell_height(face_height, self.geometry.metrics.row_height())
                    }),
                );
                slot_overlay_anchors.extend(std::iter::repeat_n(None, progress.slots().len()));
                slots.extend(progress.slots().iter().cloned());
            }
            let row_glyphs = row.glyphs.iter().map(Vec::len).sum::<usize>();
            if row_glyphs > 256 || completed_glyphs.saturating_add(row_glyphs) > self.limits.glyphs
            {
                return Err(RowProgramError::Budget);
            }
            if progress.status() == DisplayRowAppendStatus::Clipped {
                if !self.geometry.character_wrap {
                    if !physical_complete
                        || self.measurements.backend != DisplayGeometryBackend::WindowSystemPixels
                        || slots.is_empty()
                        || preserves_buffer_anchor(&render_item.source_item().span.start)
                    {
                        return Err(RowProgramError::Overflow);
                    }
                    let start = source_start.take().ok_or(RowProgramError::Incomplete)?;
                    let start_pos = match &start {
                        DisplaySourcePosition::Buffer { char_pos, .. } => char_pos.get(),
                        _ => 0,
                    };
                    let visible_end = slots
                        .iter()
                        .filter_map(|slot| match slot.source() {
                            DisplaySourcePosition::Buffer { char_pos, .. } => {
                                Some(char_pos.get() + 1)
                            }
                            _ => None,
                        })
                        .max()
                        .unwrap_or(start_pos);
                    let physical_end = operations
                        .last()
                        .ok_or(RowProgramError::Incomplete)?
                        .0
                        .span
                        .end
                        .clone();
                    crate::glyph_row_writer::normalize_external_row(&mut row);
                    rows.push(ComputedRow {
                        row,
                        slots: slots
                            .into_iter()
                            .map(|slot| slot.into_window_local(self.geometry.text_origin))
                            .collect(),
                        slot_heights,
                        slot_overlay_anchors,
                        source: SourceSpan::new(start, physical_end),
                        end: self.geometry.local_position(position),
                        end_kind: ComputedRowEnd::Truncated { visible_end },
                        fringe: self.geometry.fringe.clone(),
                        continuation: false,
                        terminator_width,
                        terminator_height,
                        terminator_ascent,
                    });
                    return Ok(rows);
                }
                // GNU `display_line` restores the iterator to before the glyph
                // that drew past the right edge and keeps already-committed
                // glyphs (src/xdisp.c:26433-26466). Both pushed overlay
                // `LispString`s and `InvisibleEllipsis` display vectors
                // (`setup_for_ellipsis`, xdisp.c:5653-5672;
                // `next_element_from_display_vector`, xdisp.c:9258) produce one
                // glyph per element and resume mid-item on the continuation row
                // (xdisp.c:4115-4121) while keeping their unconsumed buffer
                // anchor. When zero glyphs of the clipped item fit on a
                // non-empty row, restore the row metrics and move the whole
                // remainder to the next row; an empty row still overflows.
                if !can_split || slots.is_empty() {
                    return Err(RowProgramError::Overflow);
                }
                if progress.slots().is_empty() {
                    row.height_px = row_height_before_item;
                    row.ascent_px = row_ascent_before_item;
                    row.line_spacing_px = row_spacing_before_item;
                }
                let mut wrap_extend = active_extend;
                let break_at_ellipsis_start = anchor_preserving
                    && !insertion
                    && previous_slots > 0
                    && matches!(
                        &render_item.source_item().kind,
                        DisplayItemKind::TextRun(run)
                            if run
                                .text
                                .chars()
                                .next()
                                .is_some_and(|ch| word_wrap.can_record_candidate(ch))
                    );
                let (next_index, next_offset) = if break_at_ellipsis_start {
                    // Word-wrap break immediately before an invisible
                    // ellipsis (a break opportunity like space directly
                    // precedes the hidden span): drop any partial dot(s) from
                    // row 0, keep row 0's end at the post-skip buffer anchor,
                    // and resume the whole ellipsis on row 1 (matching GNU's
                    // `wrap_it.current` after `handle_invisible_prop`).
                    wrap_extend = predecessor_extend;
                    checkpoint.restore(&mut row);
                    row.height_px = row_height_before_item;
                    row.ascent_px = row_ascent_before_item;
                    row.line_spacing_px = row_spacing_before_item;
                    slots.truncate(previous_slots);
                    slot_heights.truncate(previous_slots);
                    slot_overlay_anchors.truncate(previous_slots);
                    position = position_before_item;
                    (operation_index, 0)
                } else if !insertion && word_wrap.has_candidate() {
                    let candidate = word_wrap.candidate();
                    if candidate.display_point_count() == 0 {
                        return Err(RowProgramError::Overflow);
                    }
                    wrap_extend = candidate.row_extend();
                    let boundary = candidate.source_position().charpos();
                    let replay_insertions = match candidate.source_cursor() {
                        DisplaySourceResumeCursor::BeforeOverlayStrings(_) => true,
                        DisplaySourceResumeCursor::AfterOverlayStrings(_) => false,
                    };
                    let (index, offset) = operations
                        .iter()
                        .enumerate()
                        .find_map(|(index, (item, _))| {
                            if replay_insertions
                                && matches!(
                                    item.span.start,
                                    DisplaySourcePosition::LispString { .. }
                                )
                                && let DisplaySourcePosition::Buffer { char_pos, .. } =
                                    buffer_anchors[index]
                                && char_pos.get() as i64 == boundary
                            {
                                return Some((index, 0));
                            }
                            let (
                                DisplaySourcePosition::Buffer {
                                    char_pos: start, ..
                                },
                                DisplaySourcePosition::Buffer { char_pos: end, .. },
                            ) = (&item.span.start, &item.span.end)
                            else {
                                return None;
                            };
                            ((start.get() as i64) <= boundary && boundary < end.get() as i64)
                                .then_some((index, (boundary - start.get() as i64) as usize))
                        })
                        .ok_or(RowProgramError::Unsupported)?;
                    candidate.glyph_checkpoint().restore(&mut row);
                    slots.truncate(candidate.display_point_count());
                    slot_heights.truncate(candidate.display_point_count());
                    slot_overlay_anchors.truncate(candidate.display_point_count());
                    position = candidate.row_position();
                    (index, offset)
                } else {
                    (operation_index, operation_offset + progress.slots().len())
                };
                let next_source = if preserves_buffer_anchor(&operations[next_index].0.span.start) {
                    buffer_anchors[next_index].clone()
                } else {
                    buffer_anchors[next_index].advanced_by(
                        next_offset,
                        text_byte_offset(&operations[next_index].0, next_offset)?,
                    )
                };
                let end_kind = if insertion {
                    self.overlay_string_kinds
                        .iter()
                        .find_map(|(index, kind)| (*index == operation_index).then_some(*kind))
                        .map_or(
                            ComputedRowEnd::Continuation,
                            ComputedRowEnd::OverlayContinuation,
                        )
                } else {
                    ComputedRowEnd::Continuation
                };
                row.continued = true;
                continuation::extend_background(
                    &mut row,
                    wrap_extend,
                    position,
                    &self.geometry,
                    self.measurements.backend,
                );
                let row_glyphs = row.glyphs.iter().map(Vec::len).sum::<usize>();
                if row_glyphs > 256
                    || completed_glyphs.saturating_add(row_glyphs) > self.limits.glyphs
                {
                    return Err(RowProgramError::Budget);
                }
                crate::glyph_row_writer::normalize_external_row(&mut row);
                completed_glyphs += row.glyphs.iter().map(Vec::len).sum::<usize>();
                rows.push(ComputedRow {
                    row,
                    slots: std::mem::take(&mut slots)
                        .into_iter()
                        .map(|slot| slot.into_window_local(self.geometry.text_origin))
                        .collect(),
                    slot_heights: std::mem::take(&mut slot_heights),
                    slot_overlay_anchors: std::mem::take(&mut slot_overlay_anchors),
                    source: SourceSpan::new(
                        source_start.take().ok_or(RowProgramError::Incomplete)?,
                        next_source.clone(),
                    ),
                    end: self.geometry.local_position(position),
                    end_kind,
                    fringe: self.geometry.fringe.clone(),
                    continuation: !rows.is_empty(),
                    terminator_width,
                    terminator_height,
                    terminator_ascent,
                });
                source_start = Some(next_source);
                if rows.len() == row_limit {
                    return Ok(rows);
                }
                physical_line_tabs.continue_after_visual_row(
                    self.geometry.text_origin.window_local(position.x_px()),
                );
                row = new_display_row(&layout);
                position = DisplayRowPosition::new(self.geometry.text_origin.frame_x(), 0)
                    .with_tab_coordinates(physical_line_tabs.coordinates());
                scalar_operations.clear();
                operation_index = next_index;
                operation_offset = next_offset;
                word_wrap.reset_after_row_transition();
                predecessor_extend = None;
                continue;
            }
            predecessor_extend = active_extend;
            operation_index += 1;
            operation_offset = 0;
            if let Some((value, face, edges, membership)) = newline {
                if let Some(realized) = self
                    .faces
                    .iter()
                    .find(|candidate| candidate.face_id == face)
                {
                    terminator_width = realized
                        .metrics
                        .char_width_for_mode(self.geometry.metrics.char_width(), measurement_mode);
                    terminator_height = realized.metrics.line_height_px();
                    terminator_ascent = realized.metrics.ascent_px();
                }
                let finalizer = DisplayRowLineEndFinalizer::new(
                    value,
                    face,
                    self.geometry.right_edge() - position.x_px(),
                    self.geometry.metrics,
                    self.geometry.background,
                    measurement_mode,
                    edges,
                    membership,
                );
                let finalizer = if measurement_mode.uses_concrete_font_geometry() {
                    terminator_height = minimum.height_px();
                    terminator_ascent = minimum.ascent_px();
                    finalizer.with_newline_font_metrics(minimum)
                } else {
                    finalizer
                };
                if let Some(resolved) = finalizer.finalize(&mut row, &self.faces) {
                    terminator_height = resolved.newline_height;
                    terminator_ascent = resolved.newline_ascent;
                }
                // As in the canonical row transition, line spacing contributes
                // to logical descent after newline fills and hit cells are set.
                if measurement_mode.uses_concrete_font_geometry()
                    && value.line_height != DisplayLineHeightPolicy::ContentOnly
                {
                    row.line_spacing_px =
                        crate::display_row::spacing::ResolvedLineSpacing::from_pixels(
                            value
                                .line_spacing
                                .resolve(self.geometry.metrics.row_height(), 0.0),
                        )
                        .pixels();
                    row.height_px += row.line_spacing_px;
                }
            }
            let row_glyphs = row.glyphs.iter().map(Vec::len).sum::<usize>();
            if row_glyphs > 256 || completed_glyphs.saturating_add(row_glyphs) > self.limits.glyphs
            {
                return Err(RowProgramError::Budget);
            }
        }
        if !physical_complete {
            return if rows.is_empty() {
                Err(RowProgramError::Incomplete)
            } else {
                Ok(rows)
            };
        }
        crate::glyph_row_writer::normalize_external_row(&mut row);
        rows.push(ComputedRow {
            row,
            slots: slots
                .into_iter()
                .map(|slot| slot.into_window_local(self.geometry.text_origin))
                .collect(),
            slot_heights,
            slot_overlay_anchors,
            source: SourceSpan::new(
                source_start.ok_or(RowProgramError::Incomplete)?,
                source_end.ok_or(RowProgramError::Incomplete)?,
            ),
            end: self.geometry.local_position(position),
            end_kind: ComputedRowEnd::Newline,
            fringe: self.geometry.fringe.clone(),
            continuation: !rows.is_empty(),
            terminator_width,
            terminator_height,
            terminator_ascent,
        });
        Ok(rows)
    }
}

/// The initial run and every resumed source run share this one measurement
/// seam; script/font fallback rules remain in DisplayRowGlyphMeasurer.
fn measure_item_text_run(
    item: &DisplayItem,
    measurer: &mut dyn DisplayGlyphMeasurer,
    base_face: FaceId,
    fallback_char_width: f32,
) -> DisplayTextRunMeasurement {
    let text = match &item.kind {
        DisplayItemKind::TextRun(run) => run.text.as_ref(),
        DisplayItemKind::SourceMappedText(run) => run.text.as_ref(),
        DisplayItemKind::ControlChar { .. }
        | DisplayItemKind::Glyphless(_)
        | DisplayItemKind::Stretch(_)
        | DisplayItemKind::MediaReplacement(_)
        | DisplayItemKind::RowBreak(_) => return DisplayTextRunMeasurement::PerChar,
    };
    let face = render_face_ref_id(item.face, base_face);
    measurer.text_run_advances_px(
        text,
        item_measurement_face(item, face),
        fallback_char_width.max(1.0),
    )
}

fn item_measurement_face(item: &DisplayItem, paint_face: FaceId) -> FaceId {
    match &item.kind {
        DisplayItemKind::SourceMappedText(text) => text.measurement_face.unwrap_or(paint_face),
        _ => paint_face,
    }
}

/// Whether the canonical buffer walk renders this source item in one
/// whole-run append (the single-pass path): the item has the whole-run text
/// shape and buffer source ends. The walk's admission is exactly this pair
/// (`DisplaySourceStepItem::admits_whole_run_render`); prepared rows must use
/// the same answer when deciding whether a clipped run falls back to scalar
/// character elements.
fn whole_run_render_admitted(item: &DisplayItem) -> bool {
    crate::display_source::whole_run_text(item).is_some()
        && matches!(item.span.end, DisplaySourcePosition::Buffer { .. })
}

fn text_byte_offset(item: &DisplayItem, chars: usize) -> Result<usize, RowProgramError> {
    if chars == 0 {
        return Ok(0);
    }
    let DisplayItemKind::TextRun(run) = &item.kind else {
        return Err(RowProgramError::Unsupported);
    };
    run.text
        .char_indices()
        .map(|(byte, _)| byte)
        .chain(std::iter::once(run.text.len()))
        .nth(chars)
        .ok_or(RowProgramError::Unsupported)
}

fn measurement_suffix(
    plan: &DisplayTextRunMeasurement,
    consumed: usize,
    consumed_bytes: usize,
) -> DisplayTextRunMeasurement {
    match plan {
        DisplayTextRunMeasurement::PerChar => DisplayTextRunMeasurement::PerChar,
        DisplayTextRunMeasurement::Measured(advances) => DisplayTextRunMeasurement::Measured(
            advances
                .iter()
                .filter_map(|advance| {
                    let mut advance = advance.clone();
                    advance.char_offset = advance.char_offset.checked_sub(consumed)?;
                    advance.byte_offset = advance.byte_offset.checked_sub(consumed_bytes)?;
                    Some(advance)
                })
                .collect(),
        ),
    }
}

#[cfg(test)]
#[path = "tests/program_test.rs"]
mod tests;
