//! Source-render state facade.
//!
//! This module holds the state types that bridge the typed display-source
//! layer (`DisplayItemSource`) to the row renderer and output builder.  It
//! lives between `display_source.rs` / `display_row.rs` and the append-layer
//! helpers in `display_row_append.rs`, so that the append module does not
//! need to own the render-state facade.

use crate::display_current_row_output::{DisplayCurrentRowMutation, DisplayRowCurrentRowOutput};
use crate::display_face_policy::{BaseFacePolicy, EffectiveWindowDefaultFace};
use crate::display_item::{
    DisplayItem, DisplayPropertyReplacementDescriptor, RenderFaceRef, SourceSpan,
};
use crate::display_mock_frame::protocol_color_to_pixel;
use crate::display_origin::DisplayOrigin;
use crate::display_property::DisplayReplacementProperty;
use crate::display_row::append_context::{
    DisplayRowAppendFrame, DisplayRowAppendKind, DisplayRowAppendSourceRenderRequest,
};
use crate::display_row::builder::{
    DisplayRowGlyphCheckpoint, DisplayRowPosition, DisplayRowVerticalMetrics,
};
use crate::display_row::face_environment::WindowFaces;
use crate::display_row::face_state::{
    DisplayRowActiveFaceState, DisplayRowMeasurementMode, DisplayRowMeasurementPolicy,
    DisplayRowResolvedMeasuredFace,
};
pub(crate) use crate::display_row::finalizer::RowExtendFill;
use crate::display_row::geometry::{DisplayRowExtendState, DisplayRowGeometryState};
use crate::display_row::line_end::{
    self, LineEndContext, LineEndExtend, LineEndFaceResolver, LineEndFillGeometry,
};
use crate::display_row::metrics::DisplayRowFallbackMetrics;
use crate::display_row::render_policy::DisplayRowRenderPolicy;
use crate::display_row::render_state::{
    CurrentTextRowRenderOutcome, DisplayRowRenderIntoRowResult, display_row_output_end_position,
};
use crate::display_row::replacement::DisplayPropertyReplacementRowRenderRequest;
use crate::display_row::source_state::DisplayRowSourceState;
use crate::display_row::text_output::TextRowOutput;
use crate::display_row::{
    DisplayRowRenderContext, DisplayRowRenderExecutor, DisplayRowRenderer,
    DisplayRowSourceFragmentFrame, DisplayRowSourceRenderRequest,
};
use crate::display_source::{
    DisplayItemSegmentSource, DisplayItemSource, DisplayMarginEmission,
    DisplayMarginEmissionContent, DisplayNonTextAreaEmission, LispStringSourceCursor,
    LispStringSourceOrigin,
};
use crate::display_source_resolver::{
    ActiveDisplayStringBaseFace, DisplayDefaultFaceInstallPolicy, DisplayStringBaseFace,
    resolve_display_string_base_face_with_realizer,
};
use crate::display_spec::DisplayFringeSide;
use crate::font::frame_fonts::FrameFonts;
use crate::frame_face_arena::FrameFaceAttempt;
use crate::neovm_bridge::{FaceCacheSpeculationMark, FaceResolver, LayoutBufferView, ResolvedFace};
use crate::types::WindowParams;
use crate::window_output::{
    DisplayTextRowGeometryTransition, DisplayTextRowTransition, TextWindowOutputTarget,
    WindowOutputEmitter, transition_text_window_row_with_limit,
};
use neomacs_display_protocol::glyph_matrix::{
    FringeBitmapInfo, GlyphArea, GlyphRow, GlyphStringId, GlyphStringSourceId, GlyphType,
};
use neomacs_display_protocol::types::Color;
use neomacs_display_protocol::types::FaceId;
use neovm_core::emacs_core::Context;
use neovm_core::emacs_core::Value;
use neovm_core::emacs_core::eval::DisplayHost;
use neovm_core::window::DisplayRowSnapshot;

/// Preserve the source boundary independently of fringe decoration.
struct MarkVisualContinuation;

impl DisplayCurrentRowMutation for MarkVisualContinuation {
    type Output = ();

    fn apply(self, row: &mut GlyphRow) {
        row.continued = true;
    }
}

/// Attach a resolved fringe bitmap to the row's left or right slot.
struct SetRowFringeBitmapMutation {
    side: DisplayFringeSide,
    info: FringeBitmapInfo,
}

/// Reconcile a preallocated structural area's logical extent with the
/// concrete advances of its rendered content.
///
/// GNU line-number faces are documented to be monospaced, but Neomacs keeps
/// subpixel concrete glyph advances while the frame grid is integer/hinted.
/// Even a monospaced font can therefore expose a small measurement-domain
/// delta between digits and blank padding.  The owning structural area—not
/// the following buffer text—absorbs that delta by distributing the remaining
/// extent over its explicit space glyphs.
struct FitGlyphAreaPaddingToExtentMutation {
    area: GlyphArea,
    extent_px: f32,
}

/// Promote the materialized row after a structural source has been emitted.
///
/// Structural prefixes are rendered before the ordinary buffer source, so
/// their glyph metrics must update both the output row and the walk's geometry
/// authority.  Keeping the row half as a typed mutation prevents callers from
/// reaching into the output builder and assigning height/ascent independently.
struct IncludeCurrentRowVerticalMetricsMutation {
    metrics: DisplayRowVerticalMetrics,
}

impl DisplayCurrentRowMutation for IncludeCurrentRowVerticalMetricsMutation {
    type Output = ();

    fn apply(self, row: &mut GlyphRow) -> Self::Output {
        self.metrics.include_in_row(row);
    }
}

struct RecordOmittedFastSegmentMutation {
    row_metrics: Option<DisplayRowVerticalMetrics>,
    omitted_extents: Option<(f32, f32)>,
    mark_displays_text: bool,
}

impl DisplayCurrentRowMutation for RecordOmittedFastSegmentMutation {
    type Output = ();

    fn apply(self, row: &mut GlyphRow) -> Self::Output {
        if self.mark_displays_text {
            row.displays_text = true;
        }
        if let Some(metrics) = self.row_metrics {
            metrics.include_in_row(row);
        }
        if let Some((height, ascent)) = self.omitted_extents {
            row.omitted_visible_extents
                .record_metrics(height, ascent, 0.0);
        } else if self.mark_displays_text {
            row.omitted_visible_extents.record_fallback(0.0);
        }
    }
}

/// The source id of the string that a `(margin ...)` display shows.
const MARGIN_STRING_ID: GlyphStringId = GlyphStringId::new(0x6d61_7267);

/// The string sources a row has from the FIRSTth on.
struct StringSourcesFromMutation {
    first: usize,
}

impl DisplayCurrentRowMutation for StringSourcesFromMutation {
    type Output = Vec<(GlyphStringSourceId, GlyphStringId)>;

    fn apply(self, row: &mut GlyphRow) -> Self::Output {
        row.string_sources()
            .iter()
            .enumerate()
            .skip(self.first)
            .filter_map(|(index, source)| {
                Some((GlyphStringSourceId::from_index(index)?, source.string()))
            })
            .collect()
    }
}

struct CountStringSourcesMutation;

impl DisplayCurrentRowMutation for CountStringSourcesMutation {
    type Output = usize;

    fn apply(self, row: &mut GlyphRow) -> Self::Output {
        row.string_sources().len()
    }
}

struct FirstTextGlyphAfterCheckpointMutation {
    checkpoint: DisplayRowGlyphCheckpoint,
}

struct TrailingBoxRunTerminalMutation;

fn trailing_box_run_terminal_for_row(
    row: &GlyphRow,
) -> neomacs_display_protocol::face::BoxVerticalEdges {
    let owns_right = row.glyphs[GlyphArea::Text.index()]
        .iter()
        .rev()
        .find(|glyph| !glyph.padding)
        .is_some_and(|glyph| glyph.box_vertical_edges.owns_right());
    neomacs_display_protocol::face::BoxVerticalEdges::from_ownership(false, owns_right)
}

impl DisplayCurrentRowMutation for TrailingBoxRunTerminalMutation {
    type Output = neomacs_display_protocol::face::BoxVerticalEdges;

    fn apply(self, row: &mut GlyphRow) -> Self::Output {
        trailing_box_run_terminal_for_row(row)
    }
}

impl DisplayCurrentRowMutation for FirstTextGlyphAfterCheckpointMutation {
    type Output = Option<neomacs_display_protocol::glyph_matrix::Glyph>;

    fn apply(self, row: &mut GlyphRow) -> Self::Output {
        self.checkpoint.first_new_text_glyph(row).cloned()
    }
}

impl DisplayCurrentRowMutation for FitGlyphAreaPaddingToExtentMutation {
    type Output = bool;

    fn apply(self, row: &mut GlyphRow) -> Self::Output {
        if !self.extent_px.is_finite() || self.extent_px <= 0.0 {
            return false;
        }
        let glyphs = &mut row.glyphs[self.area.index()];
        let mut padding_count = 0usize;
        let mut content_width = 0.0f32;
        for glyph in glyphs.iter() {
            if !glyph.padding && matches!(glyph.glyph_type, GlyphType::Char { ch: ' ' }) {
                padding_count += 1;
            } else if !glyph.padding {
                content_width += glyph.pixel_width.max(0.0);
            }
        }
        if padding_count == 0 || content_width >= self.extent_px {
            return false;
        }
        let padding_width = (self.extent_px - content_width) / padding_count as f32;
        if !padding_width.is_finite() || padding_width <= 0.0 {
            return false;
        }
        for glyph in glyphs.iter_mut() {
            if !glyph.padding && matches!(glyph.glyph_type, GlyphType::Char { ch: ' ' }) {
                glyph.pixel_width = padding_width;
            }
        }
        // Keep the structural boundary bit-stable across rows with different
        // digit counts. Repeating one fractional padding width can accumulate
        // to either side of `extent_px`; let the final explicit blank absorb
        // that floating-point residual so following buffer text always starts
        // at the exact window-planned X.
        let fitted_width = glyphs
            .iter()
            .filter(|glyph| !glyph.padding)
            .map(|glyph| glyph.pixel_width.max(0.0))
            .sum::<f32>();
        let residual = self.extent_px - fitted_width;
        if residual != 0.0
            && let Some(last_padding) = glyphs.iter_mut().rfind(|glyph| {
                !glyph.padding && matches!(glyph.glyph_type, GlyphType::Char { ch: ' ' })
            })
        {
            let corrected = last_padding.pixel_width + residual;
            if corrected.is_finite() && corrected > 0.0 {
                last_padding.pixel_width = corrected;
            }
        }
        true
    }
}

impl DisplayCurrentRowMutation for SetRowFringeBitmapMutation {
    type Output = ();

    fn apply(self, row: &mut GlyphRow) -> Self::Output {
        match self.side {
            DisplayFringeSide::Left => row.left_fringe_bitmap = Some(self.info),
            DisplayFringeSide::Right => row.right_fringe_bitmap = Some(self.info),
        }
    }
}

pub(crate) struct TextRowOutputRenderState<'a> {
    automatic_composition: Option<neovm_core::emacs_core::composite::AutomaticCompositionRules>,
    pending_sync_images: Option<crate::types::PendingSyncImageQueue>,
    output: TextWindowOutputTarget<'a>,
    output_emitter: &'a mut WindowOutputEmitter,
    evaluator: &'a mut Context,
}

struct DisplayRowCurrentTextSourceState<
    'face,
    'emit,
    FS: crate::neovm_bridge::FaceServices = crate::neovm_bridge::FaceResolver,
> {
    automatic_composition: Option<neovm_core::emacs_core::composite::AutomaticCompositionRules>,
    pending_sync_images: Option<crate::types::PendingSyncImageQueue>,
    row_output: DisplayRowCurrentRowOutput<'emit>,
    evaluator: &'emit mut Context,
    font_metrics: FrameFonts<'emit>,
    measurement_mode: DisplayRowMeasurementMode,
    content_kind: neovm_core::window::SnapshotContentKind,
    overline_margin: crate::types::OverlineMargin,
    face_resolver: &'face FS,
    face_ids: &'emit mut FrameFaceAttempt,
}

struct DisplayRowCurrentSourceFragmentRenderState<
    'face,
    'emit,
    FS: crate::neovm_bridge::FaceServices = crate::neovm_bridge::FaceResolver,
> {
    automatic_composition: Option<neovm_core::emacs_core::composite::AutomaticCompositionRules>,
    pending_sync_images: Option<crate::types::PendingSyncImageQueue>,
    row_output: DisplayRowCurrentRowOutput<'emit>,
    font_metrics: FrameFonts<'emit>,
    measurement_mode: DisplayRowMeasurementMode,
    overline_margin: crate::types::OverlineMargin,
    face_resolver: &'face FS,
    evaluator: &'emit mut Context,
    face_ids: &'emit mut FrameFaceAttempt,
}

struct DisplayRowCurrentTextSourceStepResult {
    result: DisplayRowRenderIntoRowResult,
    row_height_px: f32,
    row_ascent_px: f32,
}

struct DisplayRowCurrentSourceStepMutation<'a, 'request, 'renderer, 'face, 'host, S, P> {
    row_request: DisplayRowSourceRenderRequest<'request>,
    renderer: DisplayRowRenderer<'renderer>,
    source: &'a mut S,
    source_state: &'a mut DisplayRowSourceState,
    context: DisplayRowRenderContext<'face, 'host>,
    render_policy: &'a mut P,
}

struct DisplayRowNaturalSourceFragmentMutation<'a, 'request, 'metrics, 'face, 'host, S> {
    request: DisplayRowSourceRenderRequest<'request>,
    render_executor: &'a mut DisplayRowRenderExecutor<'metrics, 'face, 'host>,
    source: &'a mut S,
    source_state: &'a mut DisplayRowSourceState,
}

/// Mutation that appends the trailing extend-face stretch to the current row's
/// TEXT area, without emitting any output span. Mirrors GNU
/// `extend_face_to_end_of_line`: an empty row first gets a leading space glyph
/// (xdisp.c:24420) so the row `displays_text` and carries a face anchor; the
/// fill stretch is then pushed to the text-area right edge. Returns `true` when
/// a fill was applied.
struct RowExtendFillMutation {
    fill: RowExtendFill,
}

impl DisplayCurrentRowMutation for RowExtendFillMutation {
    type Output = bool;

    fn apply(self, row: &mut GlyphRow) -> Self::Output {
        self.fill.apply_to(row)
    }
}

/// Mutation that rolls the current row's drawn glyphs back to a previously
/// captured `DisplayRowGlyphCheckpoint`. Used by the word-wrap break to drop the
/// partial-word glyphs that fit on the current row but belong on the next
/// continuation row. GNU keeps whole words by rewinding its iterator to the word
/// boundary; we mirror that by truncating the glyph row here while the source
/// position is rewound to the same boundary.
struct DisplayRowGlyphCheckpointRestoreMutation {
    checkpoint: DisplayRowGlyphCheckpoint,
    source_end: Option<usize>,
}

impl DisplayCurrentRowMutation for DisplayRowGlyphCheckpointRestoreMutation {
    type Output = ();

    fn apply(self, row: &mut GlyphRow) -> Self::Output {
        self.checkpoint.restore(row);
        if let Some(end) = self.source_end {
            row.end_charpos = end;
        }
    }
}

struct AdvanceRowSourceEnd {
    source_end: usize,
}

impl DisplayCurrentRowMutation for AdvanceRowSourceEnd {
    type Output = ();

    fn apply(self, row: &mut GlyphRow) -> Self::Output {
        row.end_charpos = row.end_charpos.max(self.source_end);
    }
}

impl<S, P> DisplayCurrentRowMutation
    for DisplayRowCurrentSourceStepMutation<'_, '_, '_, '_, '_, S, P>
where
    S: DisplayItemSource,
    P: DisplayRowRenderPolicy,
{
    type Output = Option<(DisplayRowRenderIntoRowResult, f32, f32)>;

    fn apply(self, row: &mut neomacs_display_protocol::glyph_matrix::GlyphRow) -> Self::Output {
        let mut renderer = self.renderer;
        let mut context = self.context;
        let result = self.row_request.render_fragment_step_into_row_with_policy(
            &mut renderer,
            row,
            self.source,
            self.source_state,
            &mut context,
            self.render_policy,
        )?;
        result.apply_current_row_effects_to(row);
        Some((result, row.height_px, row.ascent_px))
    }
}

impl<S> DisplayCurrentRowMutation for DisplayRowNaturalSourceFragmentMutation<'_, '_, '_, '_, '_, S>
where
    S: DisplayItemSource,
{
    type Output = Option<DisplayRowRenderIntoRowResult>;

    fn apply(self, row: &mut neomacs_display_protocol::glyph_matrix::GlyphRow) -> Self::Output {
        let result = self.render_executor.render_item_source_fragment_into_row(
            self.request,
            row,
            self.source,
            self.source_state,
        )?;
        result.apply_current_row_effects_to(row);
        Some(result)
    }
}

impl<'face, 'emit, FS: crate::neovm_bridge::FaceServices>
    DisplayRowCurrentTextSourceState<'face, 'emit, FS>
{
    #[allow(clippy::too_many_arguments)]
    fn new(
        row_output: DisplayRowCurrentRowOutput<'emit>,
        evaluator: &'emit mut Context,
        font_metrics: FrameFonts<'emit>,
        measurement_mode: DisplayRowMeasurementMode,
        content_kind: neovm_core::window::SnapshotContentKind,
        overline_margin: crate::types::OverlineMargin,
        face_resolver: &'face FS,
        face_ids: &'emit mut FrameFaceAttempt,
        automatic_composition: Option<neovm_core::emacs_core::composite::AutomaticCompositionRules>,
        pending_sync_images: Option<crate::types::PendingSyncImageQueue>,
    ) -> Self {
        Self {
            automatic_composition,
            pending_sync_images,
            row_output,
            evaluator,
            font_metrics,
            measurement_mode,
            content_kind,
            overline_margin,
            face_resolver,
            face_ids,
        }
    }

    fn render_source_with_policy<S, P>(
        &mut self,
        row_request: DisplayRowSourceRenderRequest<'_>,
        source: &mut S,
        source_state: &mut DisplayRowSourceState,
        render_policy: &mut P,
    ) -> Option<DisplayRowCurrentTextSourceStepResult>
    where
        S: DisplayItemSource,
        P: DisplayRowRenderPolicy,
    {
        // The terminal iterator needs Lisp for complete-lface realization.
        // DisplayHost supplies graphic image/font services to this renderer;
        // terminal images are replacement text, so no host borrow is needed.
        // Keep the host on Context itself: advised Lisp callbacks still see it.
        let string_roots = crate::string_property_snapshot::StringSourceRootScope::Rooted(
            self.evaluator.owned_root_retainer(),
        );
        let (display_host, obarray, evaluator) =
            if self.face_resolver.resolver().has_tty_realization() {
                (None, None, Some(&mut *self.evaluator))
            } else {
                (
                    self.evaluator.local_display_host_ref(),
                    Some(self.evaluator.obarray()),
                    None,
                )
            };
        let evaluator = std::cell::RefCell::new(evaluator);
        let tty_category_lookup = crate::display_source_resolver::RefCellCategoryLookup(&evaluator);
        let category_lookup: &dyn crate::display_source_resolver::CategorySymbolPropertyLookup =
            match obarray {
                Some(obarray) => obarray,
                None => &tty_category_lookup,
            };
        let realize = |face: &mut ResolvedFace| {
            if let Some(evaluator) = evaluator.borrow_mut().as_deref_mut() {
                self.face_resolver.realize_for_display(face, evaluator);
            }
        };
        let realizer = self
            .face_resolver
            .resolver()
            .has_tty_realization()
            .then_some(&realize as &dyn Fn(&mut ResolvedFace));
        let mutation = DisplayRowCurrentSourceStepMutation {
            row_request,
            renderer: DisplayRowRenderer::new(
                self.font_metrics.reborrow(),
                self.measurement_mode,
                self.overline_margin,
            )
            .with_content_kind(self.content_kind),
            source,
            source_state,
            context: DisplayRowRenderContext::new(
                self.face_resolver.resolver(),
                display_host,
                self.face_ids,
                string_roots,
            )
            .with_face_realizer(realizer)
            .with_category_lookup(Some(category_lookup))
            .with_automatic_composition(self.automatic_composition)
            .with_pending_sync_images(self.pending_sync_images.as_ref()),
            render_policy,
        };
        let (result, row_height_px, row_ascent_px) =
            self.row_output.apply_current_row_mutation(mutation)??;
        Some(DisplayRowCurrentTextSourceStepResult {
            result,
            row_height_px,
            row_ascent_px,
        })
    }
    fn measure_source_with_policy<S, P>(
        &mut self,
        row_request: DisplayRowSourceRenderRequest<'_>,
        source: &mut S,
        source_state: &mut DisplayRowSourceState,
        render_policy: &mut P,
    ) -> Option<DisplayRowCurrentTextSourceStepResult>
    where
        S: DisplayItemSource,
        P: DisplayRowRenderPolicy,
    {
        // The terminal iterator needs Lisp for complete-lface realization.
        // DisplayHost supplies graphic image/font services to this renderer;
        // terminal images are replacement text, so no host borrow is needed.
        // Keep the host on Context itself: advised Lisp callbacks still see it.
        let string_roots = crate::string_property_snapshot::StringSourceRootScope::Rooted(
            self.evaluator.owned_root_retainer(),
        );
        let (display_host, obarray, evaluator) =
            if self.face_resolver.resolver().has_tty_realization() {
                (None, None, Some(&mut *self.evaluator))
            } else {
                (
                    self.evaluator.local_display_host_ref(),
                    Some(self.evaluator.obarray()),
                    None,
                )
            };
        let evaluator = std::cell::RefCell::new(evaluator);
        let tty_category_lookup = crate::display_source_resolver::RefCellCategoryLookup(&evaluator);
        let category_lookup: &dyn crate::display_source_resolver::CategorySymbolPropertyLookup =
            match obarray {
                Some(obarray) => obarray,
                None => &tty_category_lookup,
            };
        let realize = |face: &mut ResolvedFace| {
            if let Some(evaluator) = evaluator.borrow_mut().as_deref_mut() {
                let _ = self
                    .face_resolver
                    .resolver()
                    .realize_cached_for_display(face, evaluator);
            }
        };
        let realizer = self
            .face_resolver
            .resolver()
            .has_tty_realization()
            .then_some(&realize as &dyn Fn(&mut ResolvedFace));
        let mutation = DisplayRowCurrentSourceStepMutation {
            row_request,
            renderer: DisplayRowRenderer::new(
                self.font_metrics.reborrow(),
                self.measurement_mode,
                self.overline_margin,
            )
            .with_content_kind(self.content_kind),
            source,
            source_state,
            context: DisplayRowRenderContext::new(
                self.face_resolver.resolver(),
                display_host,
                self.face_ids,
                string_roots,
            )
            .with_face_realizer(realizer)
            .with_category_lookup(Some(category_lookup))
            .with_automatic_composition(self.automatic_composition)
            .with_pending_sync_images(self.pending_sync_images.as_ref()),
            render_policy,
        };
        let (result, row_height_px, row_ascent_px) = self
            .row_output
            .apply_current_row_scratch_mutation(mutation)??;
        Some(DisplayRowCurrentTextSourceStepResult {
            result,
            row_height_px,
            row_ascent_px,
        })
    }
}

impl<'face, 'emit, FS: crate::neovm_bridge::FaceServices>
    DisplayRowCurrentSourceFragmentRenderState<'face, 'emit, FS>
{
    #[allow(clippy::too_many_arguments)]
    fn new(
        row_output: DisplayRowCurrentRowOutput<'emit>,
        font_metrics: FrameFonts<'emit>,
        measurement_mode: DisplayRowMeasurementMode,
        overline_margin: crate::types::OverlineMargin,
        face_resolver: &'face FS,
        evaluator: &'emit mut Context,
        face_ids: &'emit mut FrameFaceAttempt,
        automatic_composition: Option<neovm_core::emacs_core::composite::AutomaticCompositionRules>,
        pending_sync_images: Option<crate::types::PendingSyncImageQueue>,
    ) -> Self {
        Self {
            automatic_composition,
            pending_sync_images,
            row_output,
            font_metrics,
            measurement_mode,
            overline_margin,
            face_resolver,
            evaluator,
            face_ids,
        }
    }

    fn render_natural_fragment_into_current_row<S: DisplayItemSource>(
        &mut self,
        request: DisplayRowSourceRenderRequest<'_>,
        source: &mut S,
        source_state: &mut DisplayRowSourceState,
    ) -> Option<DisplayRowRenderIntoRowResult> {
        let string_roots = crate::string_property_snapshot::StringSourceRootScope::Rooted(
            self.evaluator.owned_root_retainer(),
        );
        let (display_host, obarray, evaluator) =
            if self.face_resolver.resolver().has_tty_realization() {
                (None, None, Some(&mut *self.evaluator))
            } else {
                (
                    self.evaluator.local_display_host_ref(),
                    Some(self.evaluator.obarray()),
                    None,
                )
            };
        let evaluator = std::cell::RefCell::new(evaluator);
        let tty_category_lookup = crate::display_source_resolver::RefCellCategoryLookup(&evaluator);
        let category_lookup: &dyn crate::display_source_resolver::CategorySymbolPropertyLookup =
            match obarray {
                Some(obarray) => obarray,
                None => &tty_category_lookup,
            };
        let realize = |face: &mut ResolvedFace| {
            if let Some(evaluator) = evaluator.borrow_mut().as_deref_mut() {
                self.face_resolver.realize_for_display(face, evaluator);
            }
        };
        let realizer = self
            .face_resolver
            .resolver()
            .has_tty_realization()
            .then_some(&realize as &dyn Fn(&mut ResolvedFace));
        let mut render_executor = DisplayRowRenderExecutor::new(
            self.font_metrics.reborrow(),
            self.measurement_mode,
            self.overline_margin,
            self.face_resolver.resolver(),
            display_host,
            self.face_ids,
            string_roots,
        )
        .with_face_realizer(realizer)
        .with_category_lookup(Some(category_lookup))
        .with_automatic_composition(self.automatic_composition)
        .with_pending_sync_images(self.pending_sync_images.as_ref());
        let result = self.row_output.apply_current_row_mutation(
            DisplayRowNaturalSourceFragmentMutation {
                request,
                render_executor: &mut render_executor,
                source,
                source_state,
            },
        )??;
        Some(result)
    }
}

impl DisplayRowCurrentTextSourceStepResult {
    fn into_measure_outcome(self) -> CurrentTextRowRenderOutcome {
        let resolved_row_metrics = self.result.resolved_row_metrics();
        let (progress, source_slots, _faces, stop) = self.result.into_current_row_parts();
        let end = display_row_output_end_position(progress);
        CurrentTextRowRenderOutcome::new(
            stop,
            source_slots,
            end,
            self.row_height_px,
            self.row_ascent_px,
        )
        .with_resolved_row_metrics(resolved_row_metrics)
    }
}

fn render_display_item_source_into_current_text_row<S, P, FS: crate::neovm_bridge::FaceServices>(
    state: &mut DisplayRowCurrentTextSourceState<'_, '_, FS>,
    source: &mut S,
    source_state: &mut DisplayRowSourceState,
    request: DisplayRowSourceRenderRequest<'_>,
    render_policy: &mut P,
) -> Option<DisplayRowCurrentTextSourceStepResult>
where
    S: DisplayItemSource,
    P: DisplayRowRenderPolicy,
{
    state.render_source_with_policy(request, source, source_state, render_policy)
}

fn measure_display_item_source_against_current_text_row<
    S,
    P,
    FS: crate::neovm_bridge::FaceServices,
>(
    state: &mut DisplayRowCurrentTextSourceState<'_, '_, FS>,
    source: &mut S,
    source_state: &mut DisplayRowSourceState,
    request: DisplayRowSourceRenderRequest<'_>,
    render_policy: &mut P,
) -> Option<CurrentTextRowRenderOutcome>
where
    S: DisplayItemSource,
    P: DisplayRowRenderPolicy,
{
    state
        .measure_source_with_policy(request, source, source_state, render_policy)
        .map(DisplayRowCurrentTextSourceStepResult::into_measure_outcome)
}

impl<'a> TextRowOutputRenderState<'a> {
    pub(crate) fn from_parts(
        mut output: TextWindowOutputTarget<'a>,
        output_emitter: &'a mut WindowOutputEmitter,
        evaluator: &'a mut Context,
    ) -> Self {
        let automatic_composition = crate::neovm_bridge::window_string_composition_rules(
            evaluator,
            neovm_core::window::WindowId(output.builder().current_window_id_i64() as u64),
        );
        Self {
            automatic_composition,
            pending_sync_images: None,
            output,
            output_emitter,
            evaluator,
        }
    }

    pub(crate) fn with_pending_sync_images(
        mut self,
        queue: Option<crate::types::PendingSyncImageQueue>,
    ) -> Self {
        self.pending_sync_images = queue;
        self
    }

    pub(crate) fn reborrow(&mut self) -> TextRowOutputRenderState<'_> {
        TextRowOutputRenderState {
            automatic_composition: self.automatic_composition,
            pending_sync_images: self.pending_sync_images.clone(),
            output: self.output.reborrow(),
            output_emitter: self.output_emitter,
            evaluator: self.evaluator,
        }
    }

    pub(crate) fn with_output_target_parts<R>(
        self,
        f: impl FnOnce(TextWindowOutputTarget<'_>, &mut WindowOutputEmitter, &mut Context) -> R,
    ) -> R {
        f(self.output, self.output_emitter, self.evaluator)
    }

    pub(crate) fn mark_visual_continuation(&mut self) {
        self.current_row_output()
            .apply_current_row_mutation(MarkVisualContinuation);
    }

    /// Rewind the current output row to `snapshot`; see
    /// [`DisplayRowCurrentRowOutput::restore_current_row_snapshot`].
    pub(crate) fn restore_current_row_snapshot(&mut self, snapshot: GlyphRow) -> bool {
        self.current_row_output()
            .restore_current_row_snapshot(snapshot)
    }

    pub(crate) fn note_query_row_advance(&mut self, height: f32, line_spacing: f32) {
        self.output_emitter
            .note_query_row_advance(height, line_spacing);
    }

    pub(crate) fn move_text_output_to(
        &mut self,
        row_geometry: &DisplayRowGeometryState,
        position: DisplayRowPosition,
    ) {
        self.output_emitter.move_text_output_to(
            self.evaluator,
            row_geometry.row(),
            position.col(),
            row_geometry.y(),
            position.x_px(),
        );
    }

    pub(crate) fn transition_text_row_with_limit(
        self,
        transition: DisplayTextRowGeometryTransition,
        max_rows: usize,
    ) -> DisplayTextRowTransition {
        transition_text_window_row_with_limit(
            self.output,
            self.output_emitter,
            self.evaluator,
            transition,
            max_rows,
        )
    }

    fn insert_resolved_face(&mut self, face: &crate::frame_face_arena::ResolvedFrameFace) {
        self.output.install_resolved_face(face, None);
    }

    fn install_resolved_measured_face(&mut self, face: &DisplayRowResolvedMeasuredFace) {
        self.output
            .install_resolved_face(face.binding(), face.font_metrics());
    }

    fn display_host(&self) -> Option<&dyn DisplayHost> {
        self.evaluator.local_display_host_ref()
    }

    fn evaluator(&self) -> &Context {
        self.evaluator
    }

    fn current_row_output(&mut self) -> DisplayRowCurrentRowOutput<'_> {
        self.output.current_row_output()
    }

    fn output_emitter(&mut self) -> &mut WindowOutputEmitter {
        self.output_emitter
    }

    fn output_emitter_ref(&self) -> &WindowOutputEmitter {
        self.output_emitter
    }

    fn output_rows(&self) -> &[DisplayRowSnapshot] {
        self.output_emitter.rows()
    }

    fn output_rows_len(&self) -> usize {
        self.output_emitter.rows().len()
    }

    fn measure_state<'emit>(
        &'emit mut self,
        font_metrics: FrameFonts<'emit>,
        measurement_mode: DisplayRowMeasurementMode,
        overline_margin: crate::types::OverlineMargin,
        face_resolver: &'emit FaceResolver,
    ) -> TextRowSourceMeasureState<'emit> {
        TextRowSourceMeasureState {
            automatic_composition: self.automatic_composition,
            pending_sync_images: self.pending_sync_images.clone(),
            row_output: self.output.current_row_output(),
            evaluator: self.evaluator,
            font_metrics,
            measurement_mode,
            overline_margin,
            face_resolver,
        }
    }

    fn current_text_render_state<'emit, FS: crate::neovm_bridge::FaceServices>(
        &'emit mut self,
        font_metrics: FrameFonts<'emit>,
        measurement_mode: DisplayRowMeasurementMode,
        content_kind: neovm_core::window::SnapshotContentKind,
        overline_margin: crate::types::OverlineMargin,
        face_resolver: &'emit FS,
        face_ids: &'emit mut FrameFaceAttempt,
    ) -> DisplayRowCurrentTextSourceState<'emit, 'emit, FS> {
        DisplayRowCurrentTextSourceState::new(
            self.output.current_row_output(),
            self.evaluator,
            font_metrics,
            measurement_mode,
            content_kind,
            overline_margin,
            face_resolver,
            face_ids,
            self.automatic_composition,
            self.pending_sync_images.clone(),
        )
    }

    fn current_source_fragment_render_state<'emit, FS: crate::neovm_bridge::FaceServices>(
        &'emit mut self,
        font_metrics: FrameFonts<'emit>,
        measurement_mode: DisplayRowMeasurementMode,
        overline_margin: crate::types::OverlineMargin,
        face_resolver: &'emit FS,
        face_ids: &'emit mut FrameFaceAttempt,
    ) -> DisplayRowCurrentSourceFragmentRenderState<'emit, 'emit, FS> {
        DisplayRowCurrentSourceFragmentRenderState::new(
            self.output.current_row_output(),
            font_metrics,
            measurement_mode,
            overline_margin,
            face_resolver,
            self.evaluator,
            face_ids,
            self.automatic_composition,
            self.pending_sync_images.clone(),
        )
    }

    /// Capture the current output row's glyph counts for a word-wrap candidate.
    fn capture_current_row_glyph_checkpoint(&self) -> DisplayRowGlyphCheckpoint {
        self.output.capture_current_row_glyph_checkpoint()
    }

    /// Truncate the current output row's drawn glyphs back to `checkpoint`,
    /// dropping glyphs the caller has decided belong on the next row.
    fn restore_current_row_glyph_checkpoint(
        &mut self,
        checkpoint: DisplayRowGlyphCheckpoint,
        source_end: Option<usize>,
    ) {
        self.output.current_row_output().apply_current_row_mutation(
            DisplayRowGlyphCheckpointRestoreMutation {
                checkpoint,
                source_end,
            },
        );
    }

    /// Append a trailing `:extend` fill stretch to the current row's TEXT area
    /// without emitting an output span. Returns `true` when a fill was applied.
    fn extend_current_row_face_to_end_of_line(&mut self, fill: RowExtendFill) -> bool {
        self.output
            .current_row_output()
            .apply_current_row_mutation(RowExtendFillMutation { fill })
            .unwrap_or(false)
    }

    fn finish_current_text_row_render(
        &mut self,
        output: TextRowOutput,
        result: DisplayRowCurrentTextSourceStepResult,
    ) -> CurrentTextRowRenderOutcome {
        let DisplayRowCurrentTextSourceStepResult {
            result,
            row_height_px,
            row_ascent_px,
        } = result;
        let resolved_row_metrics = result.resolved_row_metrics();
        self.output_emitter
            .note_hscroll_glyphless_advances(output.row(), result.glyphless_advances());
        let (progress, mut source_slots, faces, stop) = result.into_current_row_parts();
        let end = display_row_output_end_position(progress);
        self.output.install_rendered_fragment_assets(&faces);
        self.output_emitter
            .project_hscrolled_source_slots(output, &mut source_slots);
        self.output_emitter
            .emit_source_slot_spans(self.evaluator, output, &source_slots, end);
        CurrentTextRowRenderOutcome::new(stop, source_slots, end, row_height_px, row_ascent_px)
            .with_resolved_row_metrics(resolved_row_metrics)
    }
}

/// Face-resolution services for the line-end seam: resolves the named
/// `trailing-whitespace` / `fill-column-indicator` faces against the frame
/// face resolver, interns a stable face id, and installs the resolved face on
/// the output, exactly as the pre-seam inline sequence did.
struct TextRowLineEndFaceResolver<
    'render,
    'a,
    'ids,
    FS: crate::neovm_bridge::FaceServices = crate::neovm_bridge::FaceResolver,
> {
    render: &'render mut TextRowSourceRenderState<'a, FS>,
    face_ids: &'ids mut FrameFaceAttempt,
}

impl<FS: crate::neovm_bridge::FaceServices> TextRowLineEndFaceResolver<'_, '_, '_, FS> {
    fn install_named_face(&mut self, face: &ResolvedFace) -> FaceId {
        self.render.intern_and_install_face(self.face_ids, face)
    }
}

impl<FS: crate::neovm_bridge::FaceServices> LineEndFaceResolver
    for TextRowLineEndFaceResolver<'_, '_, '_, FS>
{
    fn default_padding_face_id(&mut self) -> FaceId {
        let mut face = self.render.faces.default_face();
        self.render.realize_face_for_display(&mut face);
        self.install_named_face(&face)
    }

    fn trailing_whitespace_face_id(&mut self) -> FaceId {
        let face = self
            .render
            .resolve_fixed_face(neovm_core::emacs_core::intern::WellKnown::TrailingWhitespace);
        self.install_named_face(&face)
    }

    fn fill_column_indicator_face_id(&mut self, extend_bg: Option<Color>) -> FaceId {
        // GNU: it->face_id = merge_faces (w, Qfill_column_indicator, 0,
        // saved_face_id). With an active `:extend` face the indicator keeps
        // that fill's background so the highlight is continuous.
        let mut face = self
            .render
            .resolve_fixed_face(neovm_core::emacs_core::intern::WellKnown::FillColumnIndicator);
        if let Some(extend_bg) = extend_bg {
            face.bg = protocol_color_to_pixel(extend_bg);
            face.use_default_background = false;
        }
        self.install_named_face(&face)
    }
}

pub(crate) struct TextRowSourceRenderState<
    'a,
    FS: crate::neovm_bridge::FaceServices = crate::neovm_bridge::FaceResolver,
> {
    output_render: TextRowOutputRenderState<'a>,
    font_metrics: FrameFonts<'a>,
    measurement_mode: DisplayRowMeasurementMode,
    content_kind: neovm_core::window::SnapshotContentKind,
    overline_margin: crate::types::OverlineMargin,
    faces: WindowFaces<'a, FS>,
}

impl<'a, FS: crate::neovm_bridge::FaceServices> TextRowSourceRenderState<'a, FS> {
    pub(crate) fn image_font_context_for_face(
        &mut self,
        face: &ResolvedFace,
    ) -> Result<neomacs_display_protocol::ImageFaceFont, crate::font::metrics::ImageFontUnavailable>
    {
        crate::font::metrics::image_font_for_face(self.font_metrics.as_mut(), face)
    }

    pub(crate) fn string_invisibility(
        &self,
        buffer: &impl LayoutBufferView,
    ) -> crate::display_source::LispStringInvisibility {
        crate::display_source::LispStringInvisibility::capture(buffer, self.output_render.evaluator)
    }

    pub(crate) fn string_source_root_scope(
        &self,
    ) -> crate::string_property_snapshot::StringSourceRootScope {
        crate::string_property_snapshot::StringSourceRootScope::Rooted(
            self.output_render.evaluator.owned_root_retainer(),
        )
    }

    pub(crate) fn from_output_render(
        output_render: TextRowOutputRenderState<'a>,
        font_metrics: FrameFonts<'a>,
        measurement_mode: DisplayRowMeasurementMode,
        overline_margin: crate::types::OverlineMargin,
        faces: WindowFaces<'a, FS>,
    ) -> Self {
        Self {
            output_render,
            font_metrics,
            measurement_mode,
            content_kind: neovm_core::window::SnapshotContentKind::FullPresentation,
            overline_margin,
            faces,
        }
    }

    pub(crate) fn with_content_kind(
        mut self,
        content_kind: neovm_core::window::SnapshotContentKind,
    ) -> Self {
        self.content_kind = content_kind;
        self
    }

    pub(crate) fn content_kind(&self) -> neovm_core::window::SnapshotContentKind {
        self.content_kind
    }

    pub(crate) fn reborrow(&mut self) -> TextRowSourceRenderState<'_, FS> {
        TextRowSourceRenderState {
            output_render: self.output_render.reborrow(),
            font_metrics: self.font_metrics.reborrow(),
            measurement_mode: self.measurement_mode,
            content_kind: self.content_kind,
            overline_margin: self.overline_margin,
            faces: self.faces,
        }
    }

    pub(crate) fn height_face_measurement(
        &mut self,
    ) -> crate::display_face_layout::HeightFaceMeasurement<'_> {
        use crate::display_face_layout::HeightFaceMeasurement;
        match (self.measurement_mode, self.font_metrics.as_mut()) {
            (DisplayRowMeasurementMode::LogicalCells, _) => HeightFaceMeasurement::LogicalCells,
            (DisplayRowMeasurementMode::ConcreteFont, Some(service)) => {
                HeightFaceMeasurement::ConcreteFont(service)
            }
            (DisplayRowMeasurementMode::ConcreteFont, None) => HeightFaceMeasurement::DeferredFont,
        }
    }

    pub(crate) fn output_render(&mut self) -> TextRowOutputRenderState<'_> {
        self.output_render.reborrow()
    }

    /// Keep the buffer walk's geometry in sync with the glyph writer after
    /// an ordinary item append. Reading the accumulated extents is O(1) and
    /// does not clone or rescan the growing row.
    pub(crate) fn include_current_row_metrics(&mut self, geometry: &mut DisplayRowGeometryState) {
        if let Some((height, ascent)) = self
            .output_render
            .current_row_output()
            .current_row_vertical_metrics()
        {
            geometry.include_glyph_vertical_metrics(height, ascent);
        }
    }

    pub(crate) fn current_row_snapshot(&mut self) -> Option<GlyphRow> {
        self.output_render
            .current_row_output()
            .current_row_snapshot()
    }

    pub(crate) fn measurement_mode(&self) -> DisplayRowMeasurementMode {
        self.measurement_mode
    }

    pub(crate) fn current_row_visible_content_metrics(
        &mut self,
        face_ids: &FrameFaceAttempt,
        fallback: DisplayRowFallbackMetrics,
    ) -> DisplayRowVerticalMetrics {
        let row_output = self.output_render.current_row_output();
        let Some(row) = row_output.current_row_for_render() else {
            return DisplayRowVerticalMetrics::new(1.0, 1.0);
        };
        let (height, ascent) = crate::display_row::finalizer::display_row_visible_content_metrics(
            row,
            fallback.row_height(),
            fallback.ascent(),
            |face_id| face_ids.face_vertical_metrics(face_id),
        );
        DisplayRowVerticalMetrics::new(height, ascent)
    }

    /// Reconcile a just-rendered structural prefix with both row authorities.
    /// GNU's display iterator does this while producing each glyph by updating
    /// `max_ascent`/`max_descent`; Neomacs renders the prefix as a fragment, so
    /// the equivalent operation happens once from the fragment's visible
    /// content metrics.
    pub(crate) fn include_current_row_visible_content_metrics(
        &mut self,
        face_ids: &FrameFaceAttempt,
        fallback: DisplayRowFallbackMetrics,
        geometry: &mut DisplayRowGeometryState,
    ) {
        let metrics = if self.measurement_mode.uses_concrete_font_geometry() {
            let row_output = self.output_render.current_row_output();
            let Some(row) = row_output.current_row_for_render() else {
                return;
            };
            let Some((height, ascent)) =
                crate::display_row::finalizer::display_row_visible_content_metrics_opt(
                    row,
                    fallback.row_height(),
                    fallback.ascent(),
                    |face_id| face_ids.face_vertical_metrics(face_id),
                )
            else {
                return;
            };
            DisplayRowVerticalMetrics::new(height, ascent)
        } else {
            self.current_row_visible_content_metrics(face_ids, fallback)
        };
        self.output_render
            .current_row_output()
            .apply_current_row_mutation(IncludeCurrentRowVerticalMetricsMutation { metrics });
        geometry.include_glyph_vertical_metrics(metrics.height_px(), metrics.ascent_px());
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn measure_gui_ascii_segment_for_row<
        B: crate::neovm_bridge::LayoutBufferView + ?Sized,
    >(
        &mut self,
        buffer: &B,
        range: neovm_core::buffer::EmacsByteRange,
        face_id: FaceId,
        face: &ResolvedFace,
        fallback: crate::display_row::metrics::DisplayRowMeasuredFaceMetrics,
        row_char_width: f32,
        start: DisplayRowPosition,
        right_edge: f32,
    ) -> crate::display_row::face_state::GuiAsciiSegmentMeasure {
        crate::display_row::face_state::measure_gui_ascii_segment(
            buffer,
            range,
            face_id,
            face,
            fallback,
            row_char_width,
            self.measurement_mode,
            self.overline_margin,
            self.font_metrics.reborrow(),
            start,
            right_edge,
        )
    }

    pub(crate) fn record_omitted_fast_segment(
        &mut self,
        row_metrics: Option<DisplayRowVerticalMetrics>,
        omitted_extents: Option<(f32, f32)>,
        mark_displays_text: bool,
        geometry: &mut DisplayRowGeometryState,
    ) {
        self.output_render
            .current_row_output()
            .apply_current_row_mutation(RecordOmittedFastSegmentMutation {
                row_metrics,
                omitted_extents,
                mark_displays_text,
            });
        if let Some(metrics) = row_metrics {
            geometry.include_glyph_vertical_metrics(metrics.height_px(), metrics.ascent_px());
        }
    }

    pub(crate) fn measure_state(&mut self) -> TextRowSourceMeasureState<'_> {
        self.output_render.measure_state(
            self.font_metrics.reborrow(),
            self.measurement_mode,
            self.overline_margin,
            self.faces.pipeline_resolver(),
        )
    }

    /// Restore a current output row captured by [`Self::current_row_snapshot`]
    /// — the row-side half of the routed-row rewind. See
    /// [`DisplayRowCurrentRowOutput::restore_current_row_snapshot`].
    pub(crate) fn restore_current_row_snapshot(&mut self, snapshot: GlyphRow) -> bool {
        self.output_render.restore_current_row_snapshot(snapshot)
    }

    pub(crate) fn bind_resolved_face(
        &mut self,
        id: FaceId,
        face: &ResolvedFace,
    ) -> crate::frame_face_arena::ResolvedFrameFace {
        self.output_render
            .output
            .builder()
            .bind_resolved_face(id, face)
    }

    pub(crate) fn insert_resolved_face(
        &mut self,
        face: &crate::frame_face_arena::ResolvedFrameFace,
    ) {
        self.output_render.insert_resolved_face(face);
    }

    fn intern_and_install_face(
        &mut self,
        face_ids: &mut FrameFaceAttempt,
        face: &ResolvedFace,
    ) -> FaceId {
        let registered = face_ids
            .intern_resolved_face(face)
            .expect("resolved face registration must preserve identity");
        self.output_render
            .output
            .builder()
            .publish_output_face(&registered);
        face_ids
            .use_face(&registered)
            .expect("face was registered in this attempt")
    }

    fn install_pending_display_string_base_face(&mut self, base_face: &DisplayStringBaseFace) {
        if let Some(pending_face) = base_face.pending_face() {
            let bound = self.bind_resolved_face(pending_face.face_id(), pending_face.resolved());
            self.insert_resolved_face(&bound);
        }
    }

    fn concrete_font_metrics_for_face(
        &mut self,
        measurement_policy: DisplayRowMeasurementPolicy,
        resolved: &ResolvedFace,
    ) -> Option<crate::font::metrics::FontMetrics> {
        if measurement_policy.uses_concrete_font_geometry() {
            self.font_metrics
                .as_mut()
                .map(|svc| svc.font_metrics_for_selection(resolved.font_selection()))
        } else {
            None
        }
    }

    fn resolved_measured_face(
        &mut self,
        measurement_policy: DisplayRowMeasurementPolicy,
        face: crate::frame_face_arena::ResolvedFrameFace,
        fallback_char_width: f32,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) -> DisplayRowResolvedMeasuredFace {
        let resolved = face.resolved();
        let metrics = self.concrete_font_metrics_for_face(measurement_policy, resolved);
        measurement_policy.resolved_measured_face(
            face,
            metrics,
            fallback_char_width,
            fallback_metrics,
            self.font_metrics.reborrow(),
        )
    }

    /// [`Self::resolve_and_install_measured_face`] WITHOUT the install: a
    /// probe for the routed row acquisition, which must measure candidate
    /// segments against their measured faces before deciding whether to
    /// commit (and only then installs via [`Self::install_probed_measured_face`]
    /// without re-binding or re-querying font metrics).
    pub(crate) fn resolve_measured_face_without_install(
        &mut self,
        measurement_policy: DisplayRowMeasurementPolicy,
        face: crate::frame_face_arena::ResolvedFrameFace,
        fallback_char_width: f32,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) -> DisplayRowResolvedMeasuredFace {
        self.resolved_measured_face(
            measurement_policy,
            face,
            fallback_char_width,
            fallback_metrics,
        )
    }

    /// Install an already-bound and measured face returned by
    /// [`Self::resolve_measured_face_without_install`] by reference, avoiding
    /// both a duplicate bind/font-metrics lookup and cloning `RealizedFrameFace`.
    pub(crate) fn install_probed_measured_face_ref(
        &mut self,
        measured: &DisplayRowResolvedMeasuredFace,
    ) -> DisplayRowActiveFaceState {
        self.output_render.install_resolved_measured_face(measured);
        measured.to_active_face_state()
    }

    /// Monotonic validity epoch for walk-scoped realized face caching.
    ///
    /// Returns `None` when a TTY redisplay hook flow is pending or the frame's
    /// TTY face source is no longer current (so walk-cached faces are neither
    /// read nor seeded); otherwise returns `Some(face_change_count)` so any
    /// mid-walk face mutation automatically invalidates the walk cache.
    #[inline]
    pub(crate) fn walk_face_cache_epoch(&self) -> Option<u64> {
        let evaluator = &*self.output_render.evaluator;
        if evaluator.redisplay_hook_flow_pending()
            || !self
                .faces
                .pipeline_services()
                .resolver()
                .tty_face_source_is_current(evaluator)
        {
            return None;
        }
        Some(evaluator.face_change_count())
    }

    pub(crate) fn resolve_and_install_measured_face(
        &mut self,
        measurement_policy: DisplayRowMeasurementPolicy,
        face: crate::frame_face_arena::ResolvedFrameFace,
        fallback_char_width: f32,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) -> DisplayRowActiveFaceState {
        let resolved_face = self.resolved_measured_face(
            measurement_policy,
            face,
            fallback_char_width,
            fallback_metrics,
        );
        self.output_render
            .install_resolved_measured_face(&resolved_face);
        resolved_face.into_active_face_state()
    }

    /// Install a producer-owned pending face without creating an active row
    /// state. Pending faces can describe inspected neighbours, so this must
    /// retain measurement and publication without changing row geometry.
    pub(crate) fn install_pending_resolved_measured_face(
        &mut self,
        id: FaceId,
        face: ResolvedFace,
        measurement_policy: DisplayRowMeasurementPolicy,
        fallback_char_width: f32,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) {
        let mut bound = None;
        self.output_render
            .output
            .builder()
            .bind_resolved_face_into(id, face, &mut bound);
        let bound = bound.as_ref().expect("successful binding fills its output");
        let resolved = bound.resolved();
        let metrics = self.concrete_font_metrics_for_face(measurement_policy, resolved);
        // Keep the same font-service work (including space measurement) as
        // resolved_measured_face. Only the discarded active-state wrapper is
        // omitted; installation still follows completed measurement.
        let _measured_face = measurement_policy.measured_face(
            bound.face_id(),
            resolved,
            metrics,
            fallback_char_width,
            fallback_metrics,
            self.font_metrics.reborrow(),
        );
        self.output_render
            .output
            .install_resolved_face(bound, metrics);
    }

    pub(crate) fn has_tty_realization(&self) -> bool {
        self.faces.pipeline_resolver().has_tty_realization()
    }

    /// Lend the evaluator only for this synchronous iterator step. The
    /// capability cannot outlive the exclusive render-state borrow and is
    /// neither stored on a frame nor shared with another mutator.
    pub(crate) fn with_face_realizer<R>(
        &mut self,
        f: impl FnOnce(&dyn Fn(&mut ResolvedFace)) -> R,
    ) -> R {
        let resolver = self.faces.pipeline_services();
        let evaluator = std::cell::RefCell::new(&mut *self.output_render.evaluator);
        let realize = |face: &mut ResolvedFace| {
            resolver.realize_for_display(face, &mut evaluator.borrow_mut());
        };
        f(&realize)
    }

    pub(crate) fn realize_cached_face_for_display(&mut self, face: &mut ResolvedFace) -> bool {
        self.faces
            .pipeline_resolver()
            .realize_cached_for_display(face, self.output_render.evaluator)
    }

    /// Open the routed-row face-cache speculation window: from here until the
    /// matching accept/rewind, the shared resolver journals every cache
    /// insert, so a refused row restores the caches exactly.
    pub(crate) fn arm_face_cache_speculation(&mut self) -> FaceCacheSpeculationMark {
        self.faces.pipeline_resolver().arm_face_cache_speculation()
    }

    /// Close the window for a row that routed: keep its cache entries.
    pub(crate) fn accept_face_cache_speculation(&mut self, mark: FaceCacheSpeculationMark) {
        self.faces
            .pipeline_resolver()
            .accept_face_cache_speculation(mark);
    }

    /// Close the window for a refused row: undo its cache entries.
    pub(crate) fn rewind_face_cache_speculation(&mut self, mark: FaceCacheSpeculationMark) {
        self.faces
            .pipeline_resolver()
            .rewind_face_cache_speculation(mark);
    }

    pub(crate) fn with_cached_face_realizer<R>(
        &mut self,
        f: impl FnOnce(&dyn Fn(&mut ResolvedFace)) -> R,
    ) -> R {
        let resolver = self.faces.pipeline_resolver();
        let evaluator = &*self.output_render.evaluator;
        let realize = |face: &mut ResolvedFace| {
            let _ = resolver.realize_cached_for_display(face, evaluator);
        };
        f(&realize)
    }

    pub(crate) fn realize_face_for_display(&mut self, face: &mut ResolvedFace) {
        self.faces
            .pipeline_services()
            .realize_for_display(face, self.output_render.evaluator);
    }

    pub(crate) fn resolve_named_face(&mut self, face_name: &str) -> ResolvedFace {
        let mut face = self.faces.resolve_named_face(face_name);
        self.realize_face_for_display(&mut face);
        face
    }

    pub(crate) fn resolve_fixed_face(
        &mut self,
        handle: neovm_core::emacs_core::intern::WellKnown,
    ) -> ResolvedFace {
        let mut face = self.faces.resolve_fixed_face(handle);
        self.realize_face_for_display(&mut face);
        face
    }

    /// Merge a named face over a base resolved face, GNU
    /// `merge_faces(w, <named-face>, 0, base_face_id)`: start from `base`'s full
    /// attribute set, overlay only the attributes the named face specifies
    /// (resolving its `:inherit` chain), and return the realized face. Returns
    /// `base` unchanged when the named face contributes nothing.
    pub(crate) fn merge_named_face_over(
        &mut self,
        base: &ResolvedFace,
        face_name: &str,
    ) -> ResolvedFace {
        let mut face = self.faces.merge_named_face_over(base, face_name);
        self.realize_face_for_display(&mut face);
        face
    }

    pub(crate) fn effective_default_face(
        &mut self,
        face_ids: &mut FrameFaceAttempt,
    ) -> EffectiveWindowDefaultFace {
        let face = self
            .faces
            .pipeline_services()
            .realized_for_display(self.faces.default_face(), self.output_render.evaluator);
        EffectiveWindowDefaultFace::resolve(self.faces.pipeline_resolver(), &face, face_ids)
    }

    pub(crate) fn display_string_base_face<B: LayoutBufferView>(
        &mut self,
        buffer: &B,
        origin: DisplayOrigin,
        policy: BaseFacePolicy,
        face_ids: &mut FrameFaceAttempt,
    ) -> DisplayStringBaseFace {
        let resolver = self.faces.pipeline_resolver();
        let base_face = self.with_face_realizer(|realize| {
            resolve_display_string_base_face_with_realizer(
                buffer,
                resolver,
                origin,
                policy,
                None,
                DisplayDefaultFaceInstallPolicy::InstallDefaultFace,
                face_ids,
                Some(realize),
            )
        });
        self.install_pending_display_string_base_face(&base_face);
        base_face
    }

    pub(crate) fn default_display_string_base_face<B: LayoutBufferView>(
        &mut self,
        buffer: &B,
        origin: DisplayOrigin,
        face_ids: &mut FrameFaceAttempt,
    ) -> DisplayStringBaseFace {
        self.display_string_base_face(buffer, origin, origin.default_base_face_policy(), face_ids)
    }

    pub(crate) fn display_string_base_face_for_active_row<B: LayoutBufferView>(
        &mut self,
        buffer: &B,
        origin: DisplayOrigin,
        policy: BaseFacePolicy,
        active_face_state: &DisplayRowActiveFaceState,
        face_ids: &mut FrameFaceAttempt,
    ) -> DisplayStringBaseFace {
        let resolver = self.faces.pipeline_resolver();
        let base_face = self.with_face_realizer(|realize| {
            resolve_display_string_base_face_with_realizer(
                buffer,
                resolver,
                origin,
                policy,
                Some(ActiveDisplayStringBaseFace::new(
                    active_face_state.face_id(),
                    active_face_state.resolved_face(),
                )),
                DisplayDefaultFaceInstallPolicy::ReuseInstalledDefaultFace,
                face_ids,
                Some(realize),
            )
        });
        self.install_pending_display_string_base_face(&base_face);
        base_face
    }

    pub(crate) fn default_display_string_base_face_for_active_row<B: LayoutBufferView>(
        &mut self,
        buffer: &B,
        origin: DisplayOrigin,
        active_face_state: &DisplayRowActiveFaceState,
        face_ids: &mut FrameFaceAttempt,
    ) -> DisplayStringBaseFace {
        self.display_string_base_face_for_active_row(
            buffer,
            origin,
            origin.default_base_face_policy(),
            active_face_state,
            face_ids,
        )
    }

    /// Shape a plain synthetic marker using this frame's real face attempt,
    /// without publishing a row, source slot, point, or output pen. The source
    /// has no property carriers, so its character glyph owns no row-local
    /// pointer/image/string tokens. Face assets are installed before it escapes.
    pub(crate) fn render_synthetic_marker_on_scratch(
        &mut self,
        request: DisplayRowSourceRenderRequest<'_>,
        source: &mut crate::display_source::SyntheticTextItemSource,
        face_ids: &mut FrameFaceAttempt,
    ) -> Option<neomacs_display_protocol::glyph_matrix::Glyph> {
        let mut row = GlyphRow::new(neomacs_display_protocol::frame_glyphs::GlyphRowRole::Text);
        let mut source_state = DisplayRowSourceState::frame_local();
        let roots = crate::string_property_snapshot::StringSourceRootScope::Rooted(
            self.output_render.evaluator.owned_root_retainer(),
        );
        let mut context = DisplayRowRenderContext::new(
            self.faces.pipeline_resolver(),
            self.output_render.evaluator.local_display_host_ref(),
            face_ids,
            roots,
        );
        let mut renderer = DisplayRowRenderer::new(
            self.font_metrics.reborrow(),
            self.measurement_mode,
            self.overline_margin,
        );
        let mut policy = crate::display_source_append_plan::NaturalDisplayRowAppendRenderPolicy;
        let result = request.render_fragment_step_into_row_with_policy(
            &mut renderer,
            &mut row,
            source,
            &mut source_state,
            &mut context,
            &mut policy,
        )?;
        let glyph = row.glyphs[GlyphArea::Text.index()]
            .iter()
            .find(|glyph| {
                matches!(glyph.glyph_type, GlyphType::Char { ch: '$' }) && !glyph.padding
            })?
            .clone();
        self.output_render
            .output
            .install_rendered_fragment_assets(result.faces());
        Some(glyph)
    }

    pub(crate) fn render_natural_fragment_into_current_row<S: DisplayItemSource>(
        &mut self,
        request: DisplayRowSourceRenderRequest<'_>,
        source: &mut S,
        source_state: &mut DisplayRowSourceState,
        face_ids: &mut FrameFaceAttempt,
    ) -> Option<DisplayRowRenderIntoRowResult> {
        let result = self
            .output_render
            .current_source_fragment_render_state(
                self.font_metrics.reborrow(),
                self.measurement_mode,
                self.overline_margin,
                self.faces.pipeline_services(),
                face_ids,
            )
            .render_natural_fragment_into_current_row(request, source, source_state);
        if let Some(result) = result.as_ref() {
            self.output_render
                .output
                .install_rendered_fragment_assets(result.faces());
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_natural_fragment_from_row_geometry_columns<S: DisplayItemSource>(
        &mut self,
        row_geometry: &DisplayRowGeometryState,
        source: &mut S,
        source_state: &mut DisplayRowSourceState,
        cols: usize,
        char_width: f32,
        role: neomacs_display_protocol::frame_glyphs::GlyphRowRole,
        face_id: FaceId,
        base_face: &ResolvedFace,
        start_col: usize,
        max_col: usize,
        area: neomacs_display_protocol::glyph_matrix::GlyphArea,
        face_ids: &mut FrameFaceAttempt,
    ) -> Option<DisplayRowRenderIntoRowResult> {
        let request = DisplayRowSourceFragmentFrame::from_row_geometry_columns(
            row_geometry,
            cols,
            char_width,
            role,
            face_id,
            base_face,
        )
        .render_request_from_column_for_area(start_col, max_col, area);
        self.render_natural_fragment_into_current_row(request, source, source_state, face_ids)
    }

    /// Make a structural glyph area consume exactly its preallocated extent by
    /// assigning all residual width to the area's explicit blank padding.
    /// Concrete nonblank glyph advances remain untouched.
    pub(crate) fn fit_current_row_area_padding_to_extent(
        &mut self,
        area: GlyphArea,
        extent_px: f32,
    ) -> bool {
        self.output_render
            .current_row_output()
            .apply_current_row_mutation(FitGlyphAreaPaddingToExtentMutation { area, extent_px })
            .unwrap_or(false)
    }

    /// Route one resolved non-text emission into its structural glyph area.
    /// Inline text progress is deliberately untouched: GNU changes
    /// `it->area`, emits the margin glyphs, then resumes `TEXT_AREA` at the same
    /// buffer position.
    pub(crate) fn render_non_text_area_emission(
        &mut self,
        emission: DisplayNonTextAreaEmission,
        face_scope: crate::display_source_resolver::DisplaySourceFaceScope,
        frame: &DisplayRowAppendFrame,
        face_ids: &mut FrameFaceAttempt,
        _fallback_face_id: FaceId,
    ) {
        match emission {
            DisplayNonTextAreaEmission::Fringe(layout) => {
                self.record_fringe_bitmap_layout(&layout, face_ids);
            }
            DisplayNonTextAreaEmission::Margin(margin) => {
                self.render_margin_emission(margin, face_scope, frame, face_ids);
            }
        }
    }

    /// Name the string behind every string source that a margin display made
    /// from FIRST_SOURCE on: VALUE itself, or one PUSHED by a `display`
    /// property inside it.
    fn note_margin_strings(
        &mut self,
        first_source: usize,
        value: Value,
        pushed: &[crate::display_source::PushedLispString],
    ) {
        let sources = self
            .output_render
            .current_row_output()
            .apply_current_row_mutation(StringSourcesFromMutation {
                first: first_source,
            })
            .unwrap_or_default();
        for (source, string) in sources {
            let shown = if string == MARGIN_STRING_ID {
                Some(value)
            } else {
                pushed
                    .iter()
                    .find(|pushed| pushed.source_id == string)
                    .map(|pushed| pushed.value)
            };
            if let Some(string_index) = shown.and_then(|shown| self.register_display_string(shown))
            {
                self.output_emitter()
                    .note_margin_string(source, string_index);
            }
        }
    }

    /// Append a margin display to what the margin already shows. The cells that
    /// stay empty belong to the window
    /// ([`crate::display_face_policy::WindowMarginFill`]), not to this row.
    fn render_margin_emission(
        &mut self,
        emission: DisplayMarginEmission,
        face_scope: crate::display_source_resolver::DisplaySourceFaceScope,
        frame: &DisplayRowAppendFrame,
        face_ids: &mut FrameFaceAttempt,
    ) {
        let area = emission.side().glyph_area();
        let Some(capacity) = frame.margin_capacity(area) else {
            return;
        };
        if capacity.is_empty() {
            return;
        }

        // GNU initializes marginal display strings from the named `margin`
        // face, then lets the string's own face properties refine it.
        let margin_face =
            self.resolve_fixed_face(neovm_core::emacs_core::intern::WellKnown::Margin);
        let margin_face_id = self.intern_and_install_face(face_ids, &margin_face);

        let columns = capacity.columns();
        let char_width = (capacity.width_px() / columns as f32).max(1.0);
        let fragment = DisplayRowSourceFragmentFrame::new(
            crate::display_row::geometry::DisplayRowGeometry::new(
                frame.geometry().y(),
                capacity.width_px(),
                frame.geometry().height(),
                char_width,
                frame.geometry().ascent(),
                crate::display_row::builder::DisplayTabPolicy::every(8),
            ),
            neomacs_display_protocol::frame_glyphs::GlyphRowRole::Text,
            margin_face_id,
            &margin_face,
            // A margin lane is a structural lane of its own: it never
            // continues onto another row.
            crate::display_row::append_context::DisplayRowLineWrap::chrome_row(),
        )
        .render_request_from_column_for_area(0, columns, area);

        let mut source_state = DisplayRowSourceState::with_face_scope(face_scope);
        match emission.content() {
            DisplayMarginEmissionContent::String(value) => {
                if let Some(mut source) = LispStringSourceCursor::new(
                    MARGIN_STRING_ID.get(),
                    *value,
                    RenderFaceRef::FaceId(margin_face_id),
                    LispStringSourceOrigin::MarginDisplayReplacement,
                    self.string_source_root_scope(),
                )
                .map(LispStringSourceCursor::keeping_pushed_strings)
                {
                    let first_source = self
                        .output_render
                        .current_row_output()
                        .apply_current_row_mutation(CountStringSourcesMutation)
                        .unwrap_or(0);
                    let _ = self.render_natural_fragment_into_current_row(
                        fragment,
                        &mut source,
                        &mut source_state,
                        face_ids,
                    );
                    self.note_margin_strings(first_source, *value, &source.take_pushed_strings());
                }
            }
            DisplayMarginEmissionContent::Item(kind) => {
                let item = DisplayItem::new(
                    SourceSpan::synthetic(MARGIN_STRING_ID.get(), 0, 1),
                    RenderFaceRef::FaceId(margin_face_id),
                    kind.clone(),
                );
                let mut source = DisplayItemSegmentSource::new(item);
                let _ = self.render_natural_fragment_into_current_row(
                    fragment,
                    &mut source,
                    &mut source_state,
                    face_ids,
                );
            }
        }
    }

    /// Direct single-item append for a plain printable-ASCII `TextRun` onto a
    /// logical-cell (terminal) frame when `face_id` is already published in
    /// `face_ids`.
    ///
    /// Returns `None` if any precondition fails (non-ASCII, GUI/concrete fonts,
    /// unpublished face, box run, pointer appearance, layout overrides, or
    /// non-natural render policy), letting the caller fall through to the
    /// general `DisplayRowRenderer` pipeline.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_render_direct_terminal_ascii_text_run<P: DisplayRowRenderPolicy>(
        &mut self,
        face_ids: &mut FrameFaceAttempt,
        frame: &DisplayRowAppendFrame,
        base_face: &ResolvedFace,
        face_id: FaceId,
        item: &DisplayItem,
        position: DisplayRowPosition,
        kind: DisplayRowAppendKind,
        start_policy: crate::display_row::builder::DisplayRowAppendStartPolicy,
        render_policy: &P,
    ) -> Option<Option<crate::display_row::builder::DisplayRowAppendProgress>> {
        if self.measurement_mode != DisplayRowMeasurementMode::LogicalCells
            || self.font_metrics.is_some()
            || kind != DisplayRowAppendKind::SourceText
            || start_policy
                != crate::display_row::builder::DisplayRowAppendStartPolicy::SourcePosition
            || position.is_hscrolled_source()
            || !render_policy.allows_direct_natural_append()
            || item.min_width.is_some()
            || item.pointer_appearance.is_some()
            || item.layout != crate::display_item::DisplayItemLayout::default()
        {
            return None;
        }
        let crate::display_item::DisplayItemKind::TextRun(run) = &item.kind else {
            return None;
        };
        if !matches!(
            run.composition,
            crate::display_item::DisplayTextComposition::Independent
        ) {
            return None;
        }
        let item_face_id = match item.face {
            RenderFaceRef::Inherit => face_id,
            RenderFaceRef::FaceId(id) if id == face_id => face_id,
            RenderFaceRef::FaceId(_) => return None,
        };
        let geometry = frame.geometry();
        let fallback_char_w = frame.source_text_char_width();
        let mut face_metrics =
            crate::display_row::face_state::DisplayRowFaceMetrics::from_resolved(base_face);
        // Mirror `DisplayRowFaceRealizer::ensure_face_metrics` when no
        // `FontMetricsService` is attached so metric enrichment is never skipped
        // on a face's first publication in the attempt.
        face_metrics.normalize_char_width(fallback_char_w);
        if face_metrics.ascent_px() <= 0.0 {
            face_metrics.set_ascent_px(geometry.ascent().max(1.0));
        }
        if face_metrics.descent_px_f32() <= 0.0 && geometry.height() > face_metrics.ascent_px() {
            face_metrics.set_descent_px((geometry.height() - face_metrics.ascent_px()).max(0.0));
        }
        if !face_ids.is_resolved_face_already_published_subsumed(
            item_face_id,
            base_face,
            face_metrics,
        ) {
            return None;
        }
        let is_printable_ascii = run
            .text
            .as_bytes()
            .iter()
            .all(|&b| (0x20..0x7f).contains(&b));
        let is_printable_unicode = !is_printable_ascii
            && run.text.chars().all(|ch| {
                ch >= ' '
                    && ch != '\x7f'
                    && !('\u{0080}'..='\u{009f}').contains(&ch)
                    && !crate::unicode::is_cluster_extender(ch)
                    && matches!(crate::composition::base_width_cols(ch), 1 | 2)
            });
        if !is_printable_ascii && !is_printable_unicode {
            return None;
        }

        let char_width = face_metrics.char_width_px(fallback_char_w).max(1.0);
        let row_ascent = if geometry.height() < face_metrics.line_height_px() {
            geometry.ascent().max(0.0).min(geometry.height().max(0.0))
        } else {
            face_metrics
                .ascent_px()
                .max(geometry.ascent())
                .min(geometry.height().max(1.0))
        };
        let max_x_px = frame.source_text_max_x();
        let omit_glyphs = self.content_kind.omits_glyph_rows();
        let output = frame.text_row_output(kind);

        if is_printable_unicode {
            struct DirectTerminalUnicodeMutation<'a> {
                y_px: f32,
                height_px: f32,
                ascent_px: f32,
                face_char_width_px: f32,
                fallback_char_width_px: f32,
                position: DisplayRowPosition,
                max_x_px: f32,
                span: &'a SourceSpan,
                face_id: FaceId,
                text: &'a str,
                box_run_membership: neomacs_display_protocol::face::BoxRunMembership,
                box_vertical_edges: neomacs_display_protocol::face::BoxVerticalEdges,
                omit_glyphs: bool,
            }

            impl DisplayCurrentRowMutation for DirectTerminalUnicodeMutation<'_> {
                type Output = (
                    crate::display_row::builder::DisplayRowAppendStatus,
                    DisplayRowPosition,
                    crate::display_row::builder::DisplayRowWriteMetrics,
                    Vec<crate::display_row::builder::DisplayRowGlyphSlot>,
                );

                fn apply(self, row: &mut GlyphRow) -> Self::Output {
                    crate::display_row::builder::append_direct_terminal_unicode_text_to_text_row(
                        row,
                        self.y_px,
                        self.height_px,
                        self.ascent_px,
                        self.face_char_width_px,
                        self.fallback_char_width_px,
                        self.position,
                        self.max_x_px,
                        self.span,
                        self.face_id,
                        self.text,
                        self.box_run_membership,
                        self.box_vertical_edges,
                        self.omit_glyphs,
                    )
                }
            }

            let Some((status, end_position, metrics, mut source_slots)) = self
                .output_render
                .output
                .current_row_output()
                .apply_current_row_mutation(DirectTerminalUnicodeMutation {
                    y_px: geometry.y(),
                    height_px: geometry.height(),
                    ascent_px: row_ascent,
                    face_char_width_px: face_metrics.char_width_px(fallback_char_w),
                    fallback_char_width_px: fallback_char_w,
                    position,
                    max_x_px,
                    span: &item.span,
                    face_id: item_face_id,
                    text: &run.text,
                    box_run_membership: item.box_run_membership,
                    box_vertical_edges: item.box_vertical_edges,
                    omit_glyphs,
                })
            else {
                return Some(None);
            };
            face_ids.reserve_after(item_face_id);
            self.output_render
                .output_emitter
                .project_hscrolled_source_slots(output, &mut source_slots);
            self.output_render.output_emitter.emit_source_slot_spans(
                self.output_render.evaluator,
                output,
                &source_slots,
                end_position,
            );
            return Some(Some(
                crate::display_row::builder::DisplayRowAppendProgress::new(
                    position,
                    end_position,
                    metrics,
                    status,
                    source_slots,
                ),
            ));
        }

        struct DirectTerminalAsciiMutation<'a> {
            y_px: f32,
            height_px: f32,
            ascent_px: f32,
            char_width_px: f32,
            position: DisplayRowPosition,
            max_x_px: f32,
            span: &'a SourceSpan,
            face_id: FaceId,
            text: &'a str,
            box_run_membership: neomacs_display_protocol::face::BoxRunMembership,
            box_vertical_edges: neomacs_display_protocol::face::BoxVerticalEdges,
            omit_glyphs: bool,
        }

        impl DisplayCurrentRowMutation for DirectTerminalAsciiMutation<'_> {
            type Output = Option<(
                crate::display_row::builder::DisplayRowAppendStatus,
                DisplayRowPosition,
                crate::display_row::builder::DisplayRowWriteMetrics,
                crate::display_row::builder::ContiguousAsciiGlyphSlots,
            )>;

            fn apply(self, row: &mut GlyphRow) -> Self::Output {
                crate::display_row::builder::append_direct_terminal_printable_ascii_to_text_row(
                    row,
                    self.y_px,
                    self.height_px,
                    self.ascent_px,
                    self.char_width_px,
                    self.position,
                    self.max_x_px,
                    self.span,
                    self.face_id,
                    self.text,
                    self.box_run_membership,
                    self.box_vertical_edges,
                    self.omit_glyphs,
                )
            }
        }

        let Some(row_result) = self
            .output_render
            .output
            .current_row_output()
            .apply_current_row_mutation(DirectTerminalAsciiMutation {
                y_px: geometry.y(),
                height_px: geometry.height(),
                ascent_px: row_ascent,
                char_width_px: char_width,
                position,
                max_x_px,
                span: &item.span,
                face_id: item_face_id,
                text: &run.text,
                box_run_membership: item.box_run_membership,
                box_vertical_edges: item.box_vertical_edges,
                omit_glyphs,
            })
        else {
            return Some(None);
        };
        let (status, end_position, metrics, contiguous_slots) = row_result?;
        face_ids.reserve_after(item_face_id);
        let emitted_fast =
            if let crate::display_item::DisplaySourcePosition::Buffer { char_pos, .. } =
                item.span.start
            {
                self.output_render
                    .output_emitter
                    .try_emit_contiguous_ascii_buffer_run(
                        self.output_render.evaluator,
                        output,
                        char_pos,
                        position,
                        end_position,
                        contiguous_slots.step_px(),
                        metrics.width_cols(),
                    )
            } else {
                false
            };
        if !emitted_fast {
            let mut materialized = contiguous_slots.materialize();
            self.output_render
                .output_emitter
                .project_hscrolled_source_slots(output, &mut materialized);
            self.output_render.output_emitter.emit_source_slot_spans(
                self.output_render.evaluator,
                output,
                &materialized,
                end_position,
            );
            return Some(Some(
                crate::display_row::builder::DisplayRowAppendProgress::new(
                    position,
                    end_position,
                    metrics,
                    status,
                    materialized,
                ),
            ));
        }
        Some(Some(
            crate::display_row::builder::DisplayRowAppendProgress::new_contiguous_ascii(
                position,
                end_position,
                metrics,
                status,
                contiguous_slots,
            ),
        ))
    }

    pub(crate) fn render_display_item_source_into_current_text_row_and_emit<
        S: DisplayItemSource,
        P: DisplayRowRenderPolicy,
    >(
        &mut self,
        face_ids: &mut FrameFaceAttempt,
        source: &mut S,
        source_state: &mut DisplayRowSourceState,
        request: DisplayRowAppendSourceRenderRequest<'_>,
        render_policy: &mut P,
    ) -> Option<CurrentTextRowRenderOutcome> {
        let mut state = current_text_render_state(self, face_ids);
        let (result, output) = request.render_with_row_request(|row_request| {
            render_display_item_source_into_current_text_row(
                &mut state,
                source,
                source_state,
                row_request,
                render_policy,
            )
        });
        let result = result?;
        Some(
            self.output_render
                .finish_current_text_row_render(output, result),
        )
    }

    /// Fill the current row's background from the current pen `x` to the
    /// text-area `right_edge` with the active `:extend` face (GNU
    /// `extend_face_to_end_of_line`). No-op (returns `false`) when the row is
    /// width is non-positive, or when [`line_end::extend_fill_runs`] declines
    /// — which, per GNU's
    /// `FRAME_WINDOW_P` guard (xdisp.c:24388), can happen for an
    /// invisible background only on a window-system row, never on a terminal
    /// one.
    pub(crate) fn extend_face_to_end_of_line(
        &mut self,
        row_extend: &DisplayRowExtendState,
        row_geometry: &DisplayRowGeometryState,
        current_x: f32,
        right_edge: f32,
        frame_background: Color,
        box_vertical_edges: neomacs_display_protocol::face::BoxVerticalEdges,
    ) -> bool {
        let fill_px = right_edge - current_x;
        if fill_px <= 0.0 {
            return false;
        }
        let extend_face = row_extend.value_on(row_geometry).copied();
        let extend = extend_face.map(|face| LineEndExtend {
            bg: face.background(),
            face_id: face.face_id(),
        });
        // Same rule as the line-end seam, encoded once: the frame-background
        // skip is GNU's FRAME_WINDOW_P-guarded early return (xdisp.c:24388) and
        // never applies to a terminal row.
        if !line_end::extend_fill_runs(self.measurement_mode(), extend, frame_background) {
            return false;
        }
        let LineEndExtend { bg, face_id } =
            extend.expect("extend_fill_runs returns false without an extend face");
        let metrics = extend_face
            .expect("extend_fill_runs returns false without an extend face")
            .metrics();
        self.output_render.extend_current_row_face_to_end_of_line(
            RowExtendFill::new(
                bg,
                face_id,
                fill_px,
                metrics.row_height(),
                metrics.ascent(),
                metrics.char_width(),
            )
            .with_box_vertical_edges(box_vertical_edges),
        )
    }

    /// Render the GNU line-end sequence for the current row through the
    /// shared [`crate::display_row::line_end`] seam: the caller builds the
    /// [`LineEndContext`], [`line_end::plan`] decides the ordered effects,
    /// this method resolves their faces against the frame face services and
    /// applies them to the current row.
    pub(crate) fn render_line_end(
        &mut self,
        ctx: &LineEndContext,
        geometry: LineEndFillGeometry,
        face_ids: &mut FrameFaceAttempt,
        source_is_trailing: &dyn Fn(neovm_core::buffer::CharPos0) -> bool,
    ) {
        let plan = line_end::plan(ctx);
        if plan.steps().is_empty() {
            return;
        }
        let resolved = {
            let mut resolver = TextRowLineEndFaceResolver {
                render: self,
                face_ids,
            };
            plan.resolve(ctx, geometry, &mut resolver)
        };
        self.output_render
            .current_row_output()
            .apply_current_row_mutation(
                resolved.with_trailing_whitespace_source(source_is_trailing),
            );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve_display_property_replacement_row_request(
        &mut self,
        descriptor: &DisplayPropertyReplacementDescriptor,
        source_text: crate::unicode::EmacsTextSlice<'_>,
        active_face_state: &DisplayRowActiveFaceState,
        current_x: f32,
        content_x: f32,
        params: &WindowParams,
        glyph_y_offset: f32,
        fallback_metrics: DisplayRowFallbackMetrics,
        start_position: DisplayRowPosition,
    ) -> Option<DisplayPropertyReplacementRowRenderRequest> {
        DisplayPropertyReplacementRowRenderRequest::from_typed_replacement_descriptor(
            descriptor,
            source_text,
            active_face_state,
            self.font_metrics.reborrow(),
            current_x,
            content_x,
            params,
            self.output_render.display_host(),
            glyph_y_offset,
            fallback_metrics,
            start_position,
        )
    }

    /// Record a `(left-fringe …)` / `(right-fringe …)` fringe-bitmap descriptor
    /// on the current row, if the typed replacement is a fringe spec. The text
    /// area still shows nothing (the replacement resolves to `Empty`); this only
    /// attaches the bitmap so the frame-output bridge can draw it in the fringe.
    pub(crate) fn record_fringe_bitmap_for_descriptor(
        &mut self,
        descriptor: &DisplayPropertyReplacementDescriptor,
        face_ids: &mut FrameFaceAttempt,
    ) {
        if let Some(DisplayReplacementProperty::Fringe(layout)) =
            descriptor.classification().replacement()
        {
            self.record_fringe_bitmap_layout(layout, face_ids);
        }
    }

    /// Record a parsed fringe layout (from any source path) on the current row.
    /// The bitmap paints with the face [`Self::resolve_fringe_face_id`] picks.
    pub(crate) fn record_fringe_bitmap_layout(
        &mut self,
        layout: &crate::display_spec::DisplayFringeLayout,
        face_ids: &mut FrameFaceAttempt,
    ) {
        let layout = *layout;

        // Resolve the bitmap symbol -> registry index, and capture the registry
        // face override name (GC-safe String) before borrowing self mutably.
        let evaluator = self.output_render.evaluator();
        let (bitmap_index, registry_face_name) =
            match evaluator.fringe_bitmap_for_symbol(layout.bitmap) {
                Some((index, bitmap)) => {
                    if index > u32::from(u16::MAX) {
                        return;
                    }
                    (index as u16, bitmap.face.clone())
                }
                // No registered user bitmap (e.g. a standard built-in we don't
                // implement yet): nothing to draw.
                None => return,
            };

        let face_id =
            self.resolve_fringe_face_id(registry_face_name.as_deref(), layout.face, face_ids);

        let info = FringeBitmapInfo {
            bitmap_index,
            face_id,
        };
        let side = layout.side;
        self.output_render
            .current_row_output()
            .apply_current_row_mutation(SetRowFringeBitmapMutation { side, info });
    }

    /// The face one fringe bitmap paints with, GNU's rule for both the FACE of
    /// a `(left-fringe BITMAP FACE)` display spec and the bitmap's
    /// `set-fringe-bitmap-face` face.
    ///
    /// `handle_single_display_spec` (src/xdisp.c) records a FACE from the spec
    /// as `lookup_derived_face (FACE, FRINGE_FACE_ID)`: the face merged OVER
    /// the `fringe` face, so a face that sets only `:foreground` keeps the
    /// fringe background. A missing FACE, or one that names no face (that
    /// lookup returns -1 without signalling), leaves the row on the default
    /// face id; `draw_fringe_bitmap_1` (src/fringe.c) substitutes a face only
    /// then: the bitmap's `set-fringe-bitmap-face` face, likewise merged over
    /// `fringe`, or plain `fringe` when the bitmap has none. The override
    /// therefore never displaces a FACE written in the display spec, and the
    /// text beside the bitmap never lends it a face.
    fn resolve_fringe_face_id(
        &mut self,
        override_name: Option<&str>,
        spec_face: Option<Value>,
        face_ids: &mut FrameFaceAttempt,
    ) -> FaceId {
        // GNU `lookup_derived_face (w, f, face, FRINGE_FACE_ID, false)`
        // (src/xfaces.c:5350) merges over the frame's unremapped
        // `FRINGE_FACE_ID`, whereas the FACE-less / unknown-FACE fallback in
        // `draw_fringe_bitmap_1` (src/fringe.c:608) calls
        // `lookup_named_face (w, f, Qfringe, false)`, honoring buffer-local
        // `face-remapping-alist`.
        let frame_fringe = self
            .faces
            .resolve_unremapped_fixed_face(neovm_core::emacs_core::intern::WellKnown::Fringe);
        let mut resolved = None;
        if let Some(face_value) = spec_face {
            resolved = self.resolve_derived_face_over(&frame_fringe, &face_value);
        }
        if resolved.is_none()
            && let Some(name) = override_name
        {
            let sym = Value::from_sym_id(neovm_core::emacs_core::intern::intern(name));
            resolved = self.resolve_derived_face_over(&frame_fringe, &sym);
        }
        let resolved = resolved.unwrap_or_else(|| {
            self.resolve_fixed_face(neovm_core::emacs_core::intern::WellKnown::Fringe)
        });
        self.intern_and_install_face(face_ids, &resolved)
    }

    /// Merge a named face over a base resolved face and realize it for
    /// display. `None` when the value names no defined or remapped face, like
    /// GNU's `lookup_derived_face` with `signal_p` false, which yields -1.
    pub(crate) fn resolve_derived_face_over(
        &mut self,
        base: &ResolvedFace,
        face_value: &Value,
    ) -> Option<ResolvedFace> {
        let mut face = self.faces.resolve_derived_face_over(base, face_value)?;
        self.realize_face_for_display(&mut face);
        Some(face)
    }

    pub(crate) fn output_emitter(&mut self) -> &mut WindowOutputEmitter {
        self.output_render.output_emitter()
    }

    pub(crate) fn register_display_string(&mut self, value: neovm_core::Value) -> Option<u32> {
        self.output_render
            .output_emitter
            .register_display_string(self.output_render.evaluator, value)
    }

    pub(crate) fn output_emitter_ref(&self) -> &WindowOutputEmitter {
        self.output_render.output_emitter_ref()
    }

    /// Capture the current row's drawn-glyph counts at a word-wrap candidate so
    /// the eventual break can roll the partial word off the row.
    pub(crate) fn capture_glyph_checkpoint(&self) -> DisplayRowGlyphCheckpoint {
        self.output_render.capture_current_row_glyph_checkpoint()
    }

    /// Only search the glyphs emitted by this append. An earlier overlay
    /// may display the very same Lisp string at the same string index.
    pub(crate) fn overlay_cursor_source(
        &mut self,
        first_glyph: &mut usize,
        string: GlyphStringId,
        index: usize,
    ) -> Option<GlyphStringSourceId> {
        let output = self.output_render.current_row_output();
        let row = output.current_row_for_render()?;
        let glyphs = row.glyphs[GlyphArea::Text.index()].get(*first_glyph..)?;
        for (offset, glyph) in glyphs.iter().enumerate() {
            if let Some((source, pos)) = glyph.provenance.string_index()
                && pos == index
                && row.string_source(source)?.string() == string
            {
                // Source slots arrive in logical order, before bidi.
                *first_glyph += offset + 1;
                return Some(source);
            }
        }
        None
    }

    /// Recover cursor evidence from an admitted source primitive that hscroll
    /// excluded from hit publication. Only the actual source face is used.
    pub(crate) fn hidden_hscroll_cursor_for_slot(
        &mut self,
        slot: &crate::display_row::builder::DisplayRowGlyphSlot,
        geometry: &DisplayRowGeometryState,
    ) -> Option<crate::display_cursor::CapturedCursorInfo> {
        use crate::display_cursor::{
            CapturedCursorInfo, CapturedCursorPlacement, CapturedCursorSlotWidth,
            CapturedCursorVisualState,
        };
        if !slot.is_left_hscroll_hidden()
            || !self
                .output_emitter()
                .has_canonical_graphical_hscroll(geometry.row())
        {
            return None;
        }
        let crate::display_item::DisplaySourcePosition::Buffer { byte_pos, .. } = slot.source()
        else {
            return None;
        };
        let primitive = slot.cursor_primitive_admission()?.primitive();
        let face = self
            .output_render
            .reborrow()
            .with_output_target_parts(|mut output, _, _| {
                output.builder().output_face(primitive.face_id)
            })?;
        let (height, ascent) = if primitive.height_px > 0.0 {
            (primitive.height_px, primitive.ascent_px)
        } else {
            // Same-face inherited metrics, matching the content reducer.
            // Explicit height-zero stretches never emitted this primitive.
            let ascent = face.font_ascent.max(0) as f32;
            let height = ascent + face.font_descent.max(0) as f32;
            if height <= 0.0 {
                return None;
            }
            (height, ascent)
        };
        let cursor = CapturedCursorInfo::from_visual_state(
            CapturedCursorVisualState {
                face_width: primitive.width_px,
                face_height: height,
                face_ascent: ascent,
                foreground: face.foreground,
                background: face.background,
            },
            CapturedCursorPlacement::from_row_text_position(
                geometry.text_position(slot.x_px(), byte_pos.get(), slot.col()),
                CapturedCursorSlotWidth::Explicit(primitive.width_px),
                primitive.stretch_like,
            ),
        );
        Some(cursor)
    }

    pub(crate) fn first_text_glyph_after_checkpoint(
        &mut self,
        checkpoint: DisplayRowGlyphCheckpoint,
    ) -> Option<neomacs_display_protocol::glyph_matrix::Glyph> {
        self.output_render
            .current_row_output()
            .apply_current_row_mutation(FirstTextGlyphAfterCheckpointMutation { checkpoint })?
    }

    /// Roll the current row's drawn glyphs back to `checkpoint`.
    ///
    /// Used when a word-wrap break opportunity stands immediately before an
    /// invisible ellipsis that clips, dropping partial dot(s) so all ellipsis
    /// dots open the continuation row.
    pub(crate) fn restore_glyph_checkpoint(&mut self, checkpoint: DisplayRowGlyphCheckpoint) {
        self.output_render
            .restore_current_row_glyph_checkpoint(checkpoint, None);
    }

    /// Advance the current row's `end_charpos` to at least `source_end` (for a
    /// skipped invisible span whose synthetic ellipsis or elision adds no
    /// buffer-sourced glyph, matching GNU `display_line`'s `row->end = it->current`).
    pub(crate) fn advance_current_row_source_end(&mut self, source_end: usize) {
        self.output_render
            .current_row_output()
            .apply_current_row_mutation(AdvanceRowSourceEnd { source_end });
    }

    pub(crate) fn mark_text_row_ends_in_newline_from_string(&mut self) {
        self.output_render
            .current_row_output()
            .mark_text_row_ends_in_newline_from_string();
    }

    pub(crate) fn mark_text_row_ends_in_ellipsis(&mut self) {
        self.output_render
            .current_row_output()
            .mark_text_row_ends_in_ellipsis();
    }

    pub(crate) fn restore_word_wrap_checkpoint(
        &mut self,
        candidate: crate::display_row::walk_state::WordWrapBreakCandidate,
    ) {
        self.output_render
            .current_row_output()
            .apply_current_row_mutation(DisplayRowGlyphCheckpointRestoreMutation {
                checkpoint: candidate.glyph_checkpoint(),
                source_end: Some(candidate.source_position().charpos() as usize),
            });
    }

    /// The source-derived end terminal owned by the last glyph that remains
    /// on the current visual row. GNU restores the iterator to that element
    /// before extending a wrapped row; the filler may inherit its right side,
    /// but never starts a second run of its own.
    pub(crate) fn trailing_box_run_terminal(
        &mut self,
    ) -> neomacs_display_protocol::face::BoxVerticalEdges {
        self.output_render
            .current_row_output()
            .apply_current_row_mutation(TrailingBoxRunTerminalMutation)
            .unwrap_or(neomacs_display_protocol::face::BoxVerticalEdges::Neither)
    }

    pub(crate) fn output_rows(&self) -> &[DisplayRowSnapshot] {
        self.output_render.output_rows()
    }

    pub(crate) fn max_glyph_height_on_row_before_pos(
        &self,
        row: i64,
        pos: neovm_core::buffer::LispCharPos1,
    ) -> Option<i64> {
        self.output_render
            .output_emitter_ref()
            .max_glyph_height_on_row_before_pos(row, pos)
    }

    pub(crate) fn output_rows_len(&self) -> usize {
        self.output_render.output_rows_len()
    }
}

fn current_text_render_state<'emit, FS: crate::neovm_bridge::FaceServices>(
    state: &'emit mut TextRowSourceRenderState<'_, FS>,
    face_ids: &'emit mut FrameFaceAttempt,
) -> DisplayRowCurrentTextSourceState<'emit, 'emit, FS> {
    state.output_render.current_text_render_state(
        state.font_metrics.reborrow(),
        state.measurement_mode,
        state.content_kind,
        state.overline_margin,
        state.faces.pipeline_services(),
        face_ids,
    )
}

pub(crate) struct TextRowSourceMeasureState<'a> {
    automatic_composition: Option<neovm_core::emacs_core::composite::AutomaticCompositionRules>,
    pending_sync_images: Option<crate::types::PendingSyncImageQueue>,
    row_output: DisplayRowCurrentRowOutput<'a>,
    evaluator: &'a mut Context,
    font_metrics: FrameFonts<'a>,
    measurement_mode: DisplayRowMeasurementMode,
    overline_margin: crate::types::OverlineMargin,
    face_resolver: &'a FaceResolver,
}

impl<'a> TextRowSourceMeasureState<'a> {
    #[cfg(test)]
    pub(crate) fn from_current_row(
        row_output: DisplayRowCurrentRowOutput<'a>,
        evaluator: &'a mut Context,
        font_metrics: FrameFonts<'a>,
        face_resolver: &'a FaceResolver,
    ) -> Self {
        Self {
            automatic_composition: crate::neovm_bridge::current_string_composition_rules(evaluator),
            pending_sync_images: None,
            row_output,
            evaluator,
            font_metrics,
            measurement_mode: DisplayRowMeasurementMode::LogicalCells,
            overline_margin: crate::types::OverlineMargin::GNU_DEFAULT,
            face_resolver,
        }
    }

    pub(crate) fn font_metrics(&mut self) -> FrameFonts<'_> {
        self.font_metrics.reborrow()
    }

    pub(crate) fn current_cluster_tail(&self) -> Option<(char, bool)> {
        self.row_output.cluster_tail()
    }

    /// Fast width-only probe for an independent 1- or 2-column printable scalar
    /// on terminal (`LogicalCells`) frames without a `FontMetricsService`.
    ///
    /// Mirrors [`DisplayRowGlyphMeasurer::fixed_terminal_cell_advances`] while
    /// preserving the no-current-row fallback contract, avoiding a throwaway
    /// `FrameFaceArena`, `GlyphRow`, `DisplayRowFace`, and `Face` allocation
    /// per measured character.
    #[inline]
    pub(crate) fn measure_independent_terminal_cell_width(
        &self,
        base_face: &ResolvedFace,
        char_width: f32,
        columns: u8,
    ) -> Option<Option<f32>> {
        if self.measurement_mode != DisplayRowMeasurementMode::LogicalCells
            || self.font_metrics.is_some()
        {
            return None;
        }
        if self.row_output.current_row_vertical_metrics().is_none() {
            return Some(None);
        }
        let face_width =
            crate::display_row::face_state::DisplayRowFaceMetrics::from_resolved(base_face)
                .char_width_px(char_width);
        let column_advance = f32::from(columns) * face_width;
        let fallback = char_width.max(1.0) * f32::from(columns);
        Some(Some(
            crate::glyph_advance::resolve_integer_glyph_advance_px(
                None,
                fallback.max(column_advance),
                column_advance,
            ),
        ))
    }

    /// Width-only probe for an independent scalar at the source iterator's
    /// authoritative pen. The caller proves that no preceding glyph can
    /// participate in composition; height and source slots do not escape.
    pub(crate) fn measure_independent_text_width(
        &mut self,
        face_ids: &mut FrameFaceAttempt,
        item: DisplayItem,
        row_request: DisplayRowSourceRenderRequest<'_>,
        position: DisplayRowPosition,
    ) -> Option<f32> {
        // Preserve the ordinary probe's no-current-row fallback contract.
        self.row_output.current_row_vertical_metrics()?;
        let mut row = GlyphRow::new(neomacs_display_protocol::frame_glyphs::GlyphRowRole::Text);
        let mut source = DisplayItemSegmentSource::new(item);
        let mut source_state = DisplayRowSourceState::with_face_scope(
            crate::display_source_resolver::DisplaySourceFaceScope::frame_local_with_vars(
                self.evaluator.variables(),
            ),
        );
        let mut policy = crate::display_source_append_plan::NaturalDisplayRowAppendRenderPolicy;
        let mutation = DisplayRowCurrentSourceStepMutation {
            row_request,
            renderer: DisplayRowRenderer::new(
                self.font_metrics.reborrow(),
                self.measurement_mode,
                self.overline_margin,
            ),
            source: &mut source,
            source_state: &mut source_state,
            context: DisplayRowRenderContext::new(
                self.face_resolver,
                self.evaluator.local_display_host_ref(),
                face_ids,
                crate::string_property_snapshot::StringSourceRootScope::Rooted(
                    self.evaluator.owned_root_retainer(),
                ),
            )
            .with_category_lookup(Some(self.evaluator.obarray()))
            .with_automatic_composition(self.automatic_composition)
            .with_pending_sync_images(self.pending_sync_images.as_ref()),
            render_policy: &mut policy,
        };
        let (result, row_height_px, row_ascent_px) = mutation.apply(&mut row)?;
        Some(
            DisplayRowCurrentTextSourceStepResult {
                result,
                row_height_px,
                row_ascent_px,
            }
            .into_measure_outcome()
            .into_append_progress(position)
            .metrics()
            .width_px(),
        )
    }

    pub(crate) fn measure_display_item_source_against_current_text_row<
        S: DisplayItemSource,
        P: DisplayRowRenderPolicy,
    >(
        &mut self,
        face_ids: &mut FrameFaceAttempt,
        source: &mut S,
        source_state: &mut DisplayRowSourceState,
        row_request: DisplayRowSourceRenderRequest<'_>,
        render_policy: &mut P,
    ) -> Option<CurrentTextRowRenderOutcome> {
        let mut state = current_text_measure_state(self, face_ids);
        measure_display_item_source_against_current_text_row(
            &mut state,
            source,
            source_state,
            row_request,
            render_policy,
        )
    }
}

fn current_text_measure_state<'emit>(
    state: &'emit mut TextRowSourceMeasureState<'_>,
    face_ids: &'emit mut FrameFaceAttempt,
) -> DisplayRowCurrentTextSourceState<'emit, 'emit> {
    DisplayRowCurrentTextSourceState::new(
        state.row_output.reborrow(),
        state.evaluator,
        state.font_metrics.reborrow(),
        state.measurement_mode,
        neovm_core::window::SnapshotContentKind::FullPresentation,
        state.overline_margin,
        state.face_resolver,
        face_ids,
        state.automatic_composition,
        state.pending_sync_images.clone(),
    )
}

#[cfg(test)]
#[path = "source_render/tests/source_render_test.rs"]
mod tests;
