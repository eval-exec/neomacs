use crate::display_face_ref::render_face_ref_id;
use crate::display_item::{DisplayItem, DisplayItemKind, RenderFaceRef};
use crate::display_row::append_context::{
    DisplayRowActiveFaceAppendContext, DisplayRowAppendFrame, DisplayRowAppendKind,
    DisplayRowAppendSurface,
};
use crate::display_row::builder::{
    DisplayRowAppendProgress, DisplayRowAppendStartPolicy, DisplayRowPosition,
};
use crate::display_row::face_state::DisplayRowActiveFaceState;
use crate::display_row::geometry::DisplayRowGeometryState;
use crate::display_row::metrics::DisplayRowFallbackMetrics;
use crate::display_row::render_policy::DisplayRowRenderPolicy;
use crate::display_row::render_state::CurrentTextRowRenderOutcome;
use crate::display_row::source_render::{TextRowSourceMeasureState, TextRowSourceRenderState};
use crate::display_row::source_state::DisplayRowSourceState;
use crate::display_source::{DisplayItemSegmentSource, DisplayItemSource, SyntheticTextItemSource};
use crate::display_source_append_plan::{
    DisplaySourceAppendRenderPolicy, DisplaySourceFallbackWidth,
    NaturalDisplayRowAppendRenderPolicy,
};
use crate::frame_face_arena::ResolvedFrameFace;
use crate::frame_face_arena::{FrameFaceArena, FrameFaceAttempt};
use crate::neovm_bridge::ResolvedFace;
use neomacs_display_protocol::types::FaceId;

const SYNTHETIC_SOURCE_INVISIBLE_ELLIPSIS: u64 = 3;
const SYNTHETIC_SOURCE_HSCROLL_TRUNCATION: u64 = 4;
const SYNTHETIC_SOURCE_SELECTIVE_ELLIPSIS: u64 = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SyntheticTextSource {
    source_id: u64,
    text: Box<str>,
    start_offset: usize,
    buffer_charpos: Option<neovm_core::buffer::CharPos0>,
}

#[derive(Clone, Debug)]
pub(crate) struct SyntheticTextAppendRequest {
    position: DisplayRowPosition,
    source: SyntheticTextSource,
    face: SyntheticTextAppendFace,
}

#[derive(Clone, Debug)]
enum SyntheticTextAppendFace {
    ActiveFace,
    TextRowMetrics {
        face: Box<ResolvedFrameFace>,
        metrics: DisplayRowFallbackMetrics,
    },
}

#[derive(Clone)]
struct SyntheticTextAppendContext {
    face: ResolvedFrameFace,
    frame: DisplayRowAppendFrame,
    face_attempt: FrameFaceAttempt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyntheticTextMarker {
    InvisibleEllipsis,
    HscrollTruncation,
    SelectiveEllipsis,
}

#[derive(Clone)]
pub(crate) struct SyntheticTextRowAppendContext<'a> {
    active_face_context: DisplayRowActiveFaceAppendContext<'a, 'a>,
    face_attempt: FrameFaceAttempt,
}

#[derive(Clone)]
pub(crate) struct BufferSyntheticTextRenderContext<'a> {
    append_surface: &'a DisplayRowAppendSurface,
    active_face: &'a DisplayRowActiveFaceState,
    glyph_y_offset: f32,
    metrics: DisplayRowFallbackMetrics,
    face_attempt: FrameFaceAttempt,
}

struct PreparedSingleDisplayItemSourceAppend {
    item: DisplayItem,
    face_id: FaceId,
    kind: DisplayRowAppendKind,
    position: DisplayRowPosition,
}

impl PreparedSingleDisplayItemSourceAppend {
    fn into_parts(
        self,
    ) -> (
        DisplayItem,
        FaceId,
        DisplayRowAppendKind,
        DisplayRowPosition,
    ) {
        (self.item, self.face_id, self.kind, self.position)
    }
}

#[derive(Clone)]
pub(crate) struct SingleDisplayItemAppendContext<'face> {
    base_face: &'face ResolvedFace,
    face_id: FaceId,
    frame: DisplayRowAppendFrame,
    start_policy: DisplayRowAppendStartPolicy,
}

impl SyntheticTextSource {
    #[cfg(test)]
    pub(crate) fn new(source_id: u64, text: impl Into<Box<str>>) -> Self {
        Self {
            source_id,
            text: text.into(),
            start_offset: 0,
            buffer_charpos: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn source_id(&self) -> u64 {
        self.source_id
    }

    #[cfg(test)]
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    fn marker(marker: SyntheticTextMarker) -> Self {
        Self {
            source_id: marker.source_id(),
            text: marker.text().into(),
            start_offset: 0,
            buffer_charpos: None,
        }
    }

    /// Build an ellipsis source for `marker` using `text` when present (e.g.
    /// the buffer display table's selective-display glyphs), falling back to
    /// the marker's hard-coded default text otherwise.
    fn marker_with_text(marker: SyntheticTextMarker, text: Option<&str>) -> Self {
        match text {
            Some(text) if !text.is_empty() => Self {
                source_id: marker.source_id(),
                text: text.into(),
                start_offset: 0,
                buffer_charpos: None,
            },
            _ => Self::marker(marker),
        }
    }

    fn marker_with_text_from_offset(
        marker: SyntheticTextMarker,
        text: Option<&str>,
        start_offset: usize,
    ) -> Option<Self> {
        let full = match text {
            Some(text) if !text.is_empty() => text,
            _ => marker.text(),
        };
        let byte_offset = full
            .char_indices()
            .nth(start_offset)
            .map(|(byte, _)| byte)?;
        Some(Self {
            source_id: marker.source_id(),
            text: full[byte_offset..].into(),
            start_offset,
            buffer_charpos: None,
        })
    }

    fn with_buffer_charpos(mut self, charpos: neovm_core::buffer::CharPos0) -> Self {
        self.buffer_charpos = Some(charpos);
        self
    }

    fn into_item_source(self, face_id: FaceId) -> SyntheticTextItemSource {
        SyntheticTextItemSource::new_at_buffer_charpos(
            self.source_id,
            self.text,
            RenderFaceRef::FaceId(face_id),
            self.start_offset,
            self.buffer_charpos,
        )
    }
}

impl SyntheticTextAppendRequest {
    #[cfg(test)]
    pub(crate) fn active_source(position: DisplayRowPosition, source: SyntheticTextSource) -> Self {
        Self {
            position,
            source,
            face: SyntheticTextAppendFace::ActiveFace,
        }
    }

    #[cfg(test)]
    pub(crate) fn active_marker(position: DisplayRowPosition, marker: SyntheticTextMarker) -> Self {
        Self {
            position,
            source: SyntheticTextSource::marker(marker),
            face: SyntheticTextAppendFace::ActiveFace,
        }
    }

    /// Like `active_marker`, but uses `text` (the buffer display table's
    /// selective-display glyphs) for the ellipsis when present, otherwise the
    /// marker's default text.
    pub(crate) fn active_marker_with_text(
        position: DisplayRowPosition,
        marker: SyntheticTextMarker,
        text: Option<&str>,
    ) -> Self {
        Self {
            position,
            source: SyntheticTextSource::marker_with_text(marker, text),
            face: SyntheticTextAppendFace::ActiveFace,
        }
    }

    /// Build a resumed marker request starting at character `start_offset`
    /// (GNU `dpvec_index` continuation across visual rows).
    pub(crate) fn active_marker_with_text_from_offset(
        position: DisplayRowPosition,
        marker: SyntheticTextMarker,
        text: Option<&str>,
        start_offset: usize,
    ) -> Option<Self> {
        Some(Self {
            position,
            source: SyntheticTextSource::marker_with_text_from_offset(marker, text, start_offset)?,
            face: SyntheticTextAppendFace::ActiveFace,
        })
    }

    pub(crate) fn with_buffer_charpos(mut self, charpos: neovm_core::buffer::CharPos0) -> Self {
        self.source = self.source.with_buffer_charpos(charpos);
        self
    }

    #[cfg(test)]
    pub(crate) fn text_row_metrics_source(
        position: DisplayRowPosition,
        source: SyntheticTextSource,
        face: ResolvedFrameFace,
        metrics: DisplayRowFallbackMetrics,
    ) -> Self {
        Self {
            position,
            source,
            face: SyntheticTextAppendFace::TextRowMetrics {
                face: Box::new(face),
                metrics,
            },
        }
    }

    fn text_row_metrics_marker(
        position: DisplayRowPosition,
        marker: SyntheticTextMarker,
        default_face: ResolvedFrameFace,
        metrics: DisplayRowFallbackMetrics,
    ) -> Self {
        Self {
            position,
            source: SyntheticTextSource::marker(marker),
            face: SyntheticTextAppendFace::TextRowMetrics {
                face: Box::new(default_face),
                metrics,
            },
        }
    }

    fn into_parts(
        self,
    ) -> (
        DisplayRowPosition,
        SyntheticTextSource,
        SyntheticTextAppendFace,
    ) {
        (self.position, self.source, self.face)
    }
}

impl SyntheticTextAppendContext {
    fn with_face_attempt(
        face: ResolvedFrameFace,
        frame: DisplayRowAppendFrame,
        face_attempt: FrameFaceAttempt,
    ) -> Self {
        Self {
            face,
            frame,
            face_attempt,
        }
    }

    fn append_to_text_row_and_emit<FS: crate::neovm_bridge::FaceServices>(
        &self,
        state: &mut TextRowSourceRenderState<'_, FS>,
        position: DisplayRowPosition,
        source: SyntheticTextSource,
    ) -> Option<DisplayRowAppendProgress> {
        append_synthetic_text_to_display_row(
            state,
            &mut self.face_attempt.clone(),
            &self.face,
            self.frame.clone(),
            position,
            source,
        )
    }
}

impl SyntheticTextMarker {
    pub(crate) fn source_id(self) -> u64 {
        match self {
            Self::InvisibleEllipsis => SYNTHETIC_SOURCE_INVISIBLE_ELLIPSIS,
            Self::HscrollTruncation => SYNTHETIC_SOURCE_HSCROLL_TRUNCATION,
            Self::SelectiveEllipsis => SYNTHETIC_SOURCE_SELECTIVE_ELLIPSIS,
        }
    }

    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::InvisibleEllipsis | Self::SelectiveEllipsis => "...",
            Self::HscrollTruncation => "$",
        }
    }
}

impl<'a> SyntheticTextRowAppendContext<'a> {
    fn with_face_attempt(
        append_surface: &'a DisplayRowAppendSurface,
        geometry: &'a DisplayRowGeometryState,
        active_face: &'a DisplayRowActiveFaceState,
        glyph_y_offset: f32,
        fallback_metrics: DisplayRowFallbackMetrics,
        face_attempt: FrameFaceAttempt,
    ) -> Self {
        Self {
            active_face_context: DisplayRowActiveFaceAppendContext::new(
                append_surface,
                geometry,
                active_face,
                glyph_y_offset,
                fallback_metrics,
            ),
            face_attempt,
        }
    }

    fn active_face(self, active: &DisplayRowActiveFaceState) -> SyntheticTextAppendContext {
        let face = self
            .face_attempt
            .bind_resolved_face(active.face_id(), active.resolved_face().clone())
            .expect("active synthetic face must retain its realized identity");
        SyntheticTextAppendContext::with_face_attempt(
            face,
            self.active_face_context.active_face_frame(),
            self.face_attempt.clone(),
        )
    }

    fn text_row(
        self,
        face: ResolvedFrameFace,
        height_px: f32,
        ascent_px: f32,
        char_width_px: f32,
    ) -> SyntheticTextAppendContext {
        SyntheticTextAppendContext::with_face_attempt(
            face,
            self.active_face_context
                .text_row_frame(height_px, ascent_px, char_width_px),
            self.face_attempt.clone(),
        )
    }

    pub(crate) fn append_request_to_text_row_and_emit<FS: crate::neovm_bridge::FaceServices>(
        self,
        state: &mut TextRowSourceRenderState<'_, FS>,
        request: SyntheticTextAppendRequest,
    ) -> Option<DisplayRowAppendProgress> {
        let (position, source, face) = request.into_parts();
        match face {
            SyntheticTextAppendFace::ActiveFace => {
                let active_face = self.active_face_context.active_face();
                self.active_face(active_face)
                    .append_to_text_row_and_emit(state, position, source)
            }
            SyntheticTextAppendFace::TextRowMetrics { face, metrics } => self
                .text_row(
                    *face,
                    metrics.row_height(),
                    metrics.ascent(),
                    metrics.char_width(),
                )
                .append_to_text_row_and_emit(state, position, source),
        }
    }
}

impl<'a> BufferSyntheticTextRenderContext<'a> {
    pub(crate) fn with_face_attempt(
        append_surface: &'a DisplayRowAppendSurface,
        active_face: &'a DisplayRowActiveFaceState,
        glyph_y_offset: f32,
        metrics: DisplayRowFallbackMetrics,
        face_attempt: FrameFaceAttempt,
    ) -> Self {
        Self {
            append_surface,
            active_face,
            glyph_y_offset,
            metrics,
            face_attempt,
        }
    }

    pub(crate) fn wraps(&self) -> bool {
        self.append_surface.line_wrap().wraps()
    }

    pub(crate) fn active_face(&self) -> &'a DisplayRowActiveFaceState {
        self.active_face
    }

    /// Fold glyphs already on the current text row into both extent authorities.
    ///
    /// GNU `gui_produce_glyphs` takes `max_ascent`/`max_descent` of every
    /// produced glyph, including an invisible-text ellipsis
    /// (`src/xdisp.c:34356-34357`). The row walk's geometry is what finish
    /// writes onto the glyph row. An ellipsis appended after the row is
    /// already produced must update that geometry, or finish publishes the
    /// shorter face that preceded the dots.
    pub(crate) fn fold_visible_glyph_extents_into_row<FS: crate::neovm_bridge::FaceServices>(
        &self,
        source_render: &mut TextRowSourceRenderState<'_, FS>,
        geometry: &mut DisplayRowGeometryState,
    ) {
        source_render.include_current_row_visible_content_metrics(
            &self.face_attempt,
            self.metrics,
            geometry,
        );
    }

    fn row_context(
        self,
        geometry: &'a DisplayRowGeometryState,
    ) -> SyntheticTextRowAppendContext<'a> {
        SyntheticTextRowAppendContext::with_face_attempt(
            self.append_surface,
            geometry,
            self.active_face,
            self.glyph_y_offset,
            self.metrics,
            self.face_attempt,
        )
    }

    pub(crate) fn render_request_to_text_row<FS: crate::neovm_bridge::FaceServices>(
        self,
        state: &mut TextRowSourceRenderState<'_, FS>,
        geometry: &'a DisplayRowGeometryState,
        request: SyntheticTextAppendRequest,
    ) -> Option<DisplayRowAppendProgress> {
        self.row_context(geometry)
            .append_request_to_text_row_and_emit(state, request)
    }

    #[cfg(test)]
    pub(crate) fn render_active_marker_to_text_row<FS: crate::neovm_bridge::FaceServices>(
        self,
        state: &mut TextRowSourceRenderState<'_, FS>,
        geometry: &'a DisplayRowGeometryState,
        position: DisplayRowPosition,
        marker: SyntheticTextMarker,
    ) -> Option<DisplayRowPosition> {
        self.render_request_to_text_row(
            state,
            geometry,
            SyntheticTextAppendRequest::active_marker(position, marker),
        )
        .map(|progress| progress.end())
    }

    pub(crate) fn hscroll_truncation_request<FS: crate::neovm_bridge::FaceServices>(
        &self,
        source: &mut TextRowSourceRenderState<'_, FS>,
        content_x: f32,
    ) -> SyntheticTextAppendRequest {
        // GNU produce_special_glyphs resolves the buffer-remapped default,
        // not the canonical frame ID paired with window-local attributes.
        let effective = source.effective_default_face(&mut self.face_attempt.clone());
        let face = self
            .face_attempt
            .bind_resolved_face(effective.face_id(), effective.face().clone())
            .expect("window default must retain its realized identity");
        SyntheticTextAppendRequest::text_row_metrics_marker(
            DisplayRowPosition::new(content_x, 0),
            SyntheticTextMarker::HscrollTruncation,
            face,
            self.metrics,
        )
    }

    pub(crate) fn hscroll_truncation_glyph<FS: crate::neovm_bridge::FaceServices>(
        self,
        state: &mut TextRowSourceRenderState<'_, FS>,
        geometry: &'a DisplayRowGeometryState,
    ) -> Option<neomacs_display_protocol::glyph_matrix::Glyph> {
        let request = self.hscroll_truncation_request(state, self.append_surface.content_x());
        let (position, source, face) = request.into_parts();
        let SyntheticTextAppendFace::TextRowMetrics { face, metrics } = face else {
            unreachable!("hscroll truncation uses the effective default face");
        };
        let append = self.row_context(geometry).text_row(
            *face,
            metrics.row_height(),
            metrics.ascent(),
            metrics.char_width(),
        );
        let face_id = append.face.face_id();
        let mut source = source.into_item_source(face_id);
        let request = append
            .frame
            .source_append_measure_request(
                position,
                face_id,
                append.face.resolved(),
                DisplayRowAppendKind::SourceText,
            )
            .with_append_start_policy(DisplayRowAppendStartPolicy::SourcePosition);
        state
            .render_synthetic_marker_on_scratch(
                request,
                &mut source,
                &mut append.face_attempt.clone(),
            )
            .map(|glyph| {
                glyph.with_provenance(
                    neomacs_display_protocol::glyph_matrix::GlyphProvenance::LeftTruncation,
                )
            })
    }

    #[cfg(test)]
    pub(crate) fn render_hscroll_truncation_marker_to_text_row<
        FS: crate::neovm_bridge::FaceServices,
    >(
        self,
        state: &mut TextRowSourceRenderState<'_, FS>,
        geometry: &'a DisplayRowGeometryState,
        content_x: f32,
    ) -> Option<DisplayRowPosition> {
        let request = self.hscroll_truncation_request(state, content_x);
        self.render_request_to_text_row(state, geometry, request)
            .map(|progress| progress.end())
    }
}

impl<'face> SingleDisplayItemAppendContext<'face> {
    #[cfg(test)]
    pub(crate) fn new(
        base_face: &'face ResolvedFace,
        face_id: FaceId,
        frame: DisplayRowAppendFrame,
    ) -> Self {
        Self {
            base_face,
            face_id,
            frame,
            start_policy: DisplayRowAppendStartPolicy::ReconcileWithRowTail,
        }
    }

    /// Buffer-source progress already starts after structural TEXT_AREA
    /// prefixes such as line numbers.  Keep that coordinate authority instead
    /// of deriving a second start from the row's materialized glyph tail.
    pub(crate) fn for_source_walk(
        base_face: &'face ResolvedFace,
        face_id: FaceId,
        frame: DisplayRowAppendFrame,
    ) -> Self {
        Self {
            base_face,
            face_id,
            frame,
            start_policy: DisplayRowAppendStartPolicy::SourcePosition,
        }
    }

    pub(crate) fn face_id(&self) -> FaceId {
        self.face_id
    }

    #[cfg(test)]
    pub(crate) fn frame(&self) -> &DisplayRowAppendFrame {
        &self.frame
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_source_with_policy<S, P, FS: crate::neovm_bridge::FaceServices>(
        &self,
        state: &mut TextRowSourceRenderState<'_, FS>,
        face_ids: &mut FrameFaceAttempt,
        source: &mut S,
        source_state: &mut DisplayRowSourceState,
        position: DisplayRowPosition,
        kind: DisplayRowAppendKind,
        render_policy: &mut P,
        face_id: FaceId,
    ) -> Option<CurrentTextRowRenderOutcome>
    where
        S: DisplayItemSource,
        P: DisplayRowRenderPolicy,
    {
        let row_request = self
            .frame
            .source_append_render_request(position, face_id, self.base_face, kind)
            .with_append_start_policy(self.start_policy);
        let outcome = state.render_display_item_source_into_current_text_row_and_emit(
            face_ids,
            source,
            source_state,
            row_request,
            render_policy,
        );
        // Route every placement collected while walking nested Lisp/overlay
        // strings. The frame carries the structural-area capacities, so margin
        // content cannot leak into inline text geometry.
        let pending_non_text_area = source_state.take_pending_non_text_area();
        let face_scope = source_state.face_scope();
        for emission in pending_non_text_area {
            state.render_non_text_area_emission(
                emission,
                face_scope,
                &self.frame,
                face_ids,
                face_id,
            );
        }
        outcome
    }

    #[allow(clippy::too_many_arguments)]
    fn measure_source_with_policy<S, P>(
        &self,
        state: &mut TextRowSourceMeasureState<'_>,
        face_ids: &mut FrameFaceAttempt,
        source: &mut S,
        source_state: &mut DisplayRowSourceState,
        position: DisplayRowPosition,
        kind: DisplayRowAppendKind,
        render_policy: &mut P,
        face_id: FaceId,
    ) -> Option<CurrentTextRowRenderOutcome>
    where
        S: DisplayItemSource,
        P: DisplayRowRenderPolicy,
    {
        let row_request = self
            .frame
            .source_append_measure_request(position, face_id, self.base_face, kind)
            .with_append_start_policy(self.start_policy);
        state.measure_display_item_source_against_current_text_row(
            face_ids,
            source,
            source_state,
            row_request,
            render_policy,
        )
    }

    fn prepare_item(
        &self,
        item: DisplayItem,
        position: DisplayRowPosition,
        kind: DisplayRowAppendKind,
    ) -> PreparedSingleDisplayItemSourceAppend {
        prepare_single_display_item_source_append(item, self.face_id, position, kind)
    }

    /// Borrowed fast path for a plain terminal printable-ASCII `TextRun` so
    /// whole-run callers avoid cloning the run text or building a throwaway
    /// `DisplayItemSegmentSource` / `DisplayRowSourceState`.
    pub(crate) fn try_render_direct_terminal_ascii_ref<
        P: DisplayRowRenderPolicy,
        FS: crate::neovm_bridge::FaceServices,
    >(
        &self,
        state: &mut TextRowSourceRenderState<'_, FS>,
        face_ids: &mut FrameFaceAttempt,
        item: &DisplayItem,
        position: DisplayRowPosition,
        kind: DisplayRowAppendKind,
        render_policy: &P,
    ) -> Option<Option<DisplayRowAppendProgress>> {
        let face_id = render_face_ref_id(item.face, self.face_id);
        state.try_render_direct_terminal_ascii_text_run(
            face_ids,
            &self.frame,
            self.base_face,
            face_id,
            item,
            position,
            kind,
            self.start_policy,
            render_policy,
        )
    }

    pub(crate) fn render_with_policy<
        P: DisplayRowRenderPolicy,
        FS: crate::neovm_bridge::FaceServices,
    >(
        &self,
        state: &mut TextRowSourceRenderState<'_, FS>,
        face_ids: &mut FrameFaceAttempt,
        item: DisplayItem,
        position: DisplayRowPosition,
        kind: DisplayRowAppendKind,
        render_policy: &mut P,
    ) -> Option<DisplayRowAppendProgress> {
        if let Some(direct) = self.try_render_direct_terminal_ascii_ref(
            state,
            face_ids,
            &item,
            position,
            kind,
            render_policy,
        ) {
            return direct;
        }
        let prepared = self.prepare_item(item, position, kind);
        let (item, face_id, kind, position) = prepared.into_parts();
        face_ids.reserve_after(face_id);
        let mut source = DisplayItemSegmentSource::new(item);
        let mut source_state = DisplayRowSourceState::frame_local();
        let outcome = self.render_source_with_policy(
            state,
            face_ids,
            &mut source,
            &mut source_state,
            position,
            kind,
            render_policy,
            face_id,
        )?;
        Some(outcome.into_append_progress(position))
    }

    pub(crate) fn render_naturally<FS: crate::neovm_bridge::FaceServices>(
        &self,
        state: &mut TextRowSourceRenderState<'_, FS>,
        face_ids: &mut FrameFaceAttempt,
        item: DisplayItem,
        position: DisplayRowPosition,
        kind: DisplayRowAppendKind,
    ) -> Option<DisplayRowAppendProgress> {
        let mut render_policy = NaturalDisplayRowAppendRenderPolicy;
        self.render_with_policy(state, face_ids, item, position, kind, &mut render_policy)
    }

    fn measure_progress_with_policy<P: DisplayRowRenderPolicy>(
        &self,
        state: &mut TextRowSourceMeasureState<'_>,
        item: DisplayItem,
        position: DisplayRowPosition,
        kind: DisplayRowAppendKind,
        render_policy: &mut P,
    ) -> Option<DisplayRowAppendProgress> {
        let prepared = self.prepare_item(item, position, kind);
        let (item, face_id, kind, position) = prepared.into_parts();
        // Measurement identities never escape into frame output. Keep them in
        // an isolated arena so measuring cannot consume or publish frame IDs.
        let mut face_ids = FrameFaceArena::default().begin_attempt();
        face_ids.reserve_after(face_id);
        let mut source = DisplayItemSegmentSource::new(item);
        let mut source_state = DisplayRowSourceState::frame_local();
        let outcome = self.measure_source_with_policy(
            state,
            &mut face_ids,
            &mut source,
            &mut source_state,
            position,
            kind,
            render_policy,
            face_id,
        )?;
        Some(outcome.into_append_progress(position))
    }

    pub(crate) fn measure_width_with_policy<P: DisplayRowRenderPolicy>(
        &self,
        state: &mut TextRowSourceMeasureState<'_>,
        item: DisplayItem,
        position: DisplayRowPosition,
        kind: DisplayRowAppendKind,
        render_policy: &mut P,
    ) -> Option<f32> {
        self.measure_progress_with_policy(state, item, position, kind, render_policy)
            .map(|progress| progress.metrics().width_px())
    }

    pub(crate) fn measure_width_naturally(
        &self,
        state: &mut TextRowSourceMeasureState<'_>,
        item: &DisplayItem,
        position: DisplayRowPosition,
        kind: DisplayRowAppendKind,
    ) -> Option<f32> {
        // Independent printable scalars cannot inspect or grow an earlier
        // cluster. With an authoritative source pen their width can be probed
        // by the canonical renderer on an empty row, avoiding a copy of the
        // growing output row for every character. Tabs, contextual text,
        // replacement items and row-tail-relative clients keep the full probe.
        if self.start_policy == DisplayRowAppendStartPolicy::SourcePosition
            && !item.layout.break_after_row
            && let DisplayItemKind::TextRun(run) = &item.kind
            && run.composition == crate::display_item::DisplayTextComposition::Independent
        {
            let mut chars = run.text.chars();
            if let Some(ch) = chars.next()
                && chars.next().is_none()
                && ch >= ' '
                && ch != '\x7f'
                && !('\u{0080}'..='\u{009f}').contains(&ch)
            {
                let cols = crate::composition::base_width_cols(ch);
                if cols == 1 || cols == 2 {
                    let resolved_kind = display_item_append_kind(item, kind);
                    let face_id = render_face_ref_id(item.face, self.face_id);
                    if face_id == self.face_id
                        && item.min_width.is_none()
                        && item.layout == crate::display_item::DisplayItemLayout::default()
                        && item.box_run_membership
                            == neomacs_display_protocol::face::BoxRunMembership::Unboxed
                        && let Some(width) = state.measure_independent_terminal_cell_width(
                            self.base_face,
                            resolved_kind.char_width(&self.frame),
                            cols,
                        )
                    {
                        return width;
                    }
                    let prepared = self.prepare_item(item.clone(), position, kind);
                    let (item, face_id, kind, position) = prepared.into_parts();
                    let mut face_ids = FrameFaceArena::default().begin_attempt();
                    face_ids.reserve_after(face_id);
                    let request = self
                        .frame
                        .source_append_measure_request(position, face_id, self.base_face, kind)
                        .with_append_start_policy(DisplayRowAppendStartPolicy::SourcePosition);
                    return state.measure_independent_text_width(
                        &mut face_ids,
                        item,
                        request,
                        position,
                    );
                }
            }
        }
        let mut render_policy = DisplaySourceAppendRenderPolicy::natural();
        self.measure_width_with_policy(state, item.clone(), position, kind, &mut render_policy)
    }

    pub(crate) fn measure_width_with_source_fallback(
        &self,
        state: &mut TextRowSourceMeasureState<'_>,
        item: &DisplayItem,
        position: DisplayRowPosition,
        kind: DisplayRowAppendKind,
        fallback_width: DisplaySourceFallbackWidth,
    ) -> f32 {
        let fallback_width_px = fallback_width.resolve_to_text_row(&self.frame);
        self.measure_width_naturally(state, item, position, kind)
            .unwrap_or(fallback_width_px)
    }
}

fn append_synthetic_text_to_display_row<FS: crate::neovm_bridge::FaceServices>(
    state: &mut TextRowSourceRenderState<'_, FS>,
    face_ids: &mut FrameFaceAttempt,
    face: &ResolvedFrameFace,
    frame: DisplayRowAppendFrame,
    position: DisplayRowPosition,
    source: SyntheticTextSource,
) -> Option<DisplayRowAppendProgress> {
    let face_id = face.face_id();
    let base_face = face.resolved();
    let mut source = source.into_item_source(face_id);
    let mut render_policy = NaturalDisplayRowAppendRenderPolicy;
    let start = position;
    face_ids.reserve_after(face_id);
    // Synthetic row markers (invisible ellipsis, truncation/continuation) append
    // at the source walk's pen, already past structural prefixes such as line numbers.
    let context = SingleDisplayItemAppendContext::for_source_walk(base_face, face_id, frame);
    let mut source_state = DisplayRowSourceState::frame_local();
    let outcome = context.render_source_with_policy(
        state,
        face_ids,
        &mut source,
        &mut source_state,
        position,
        DisplayRowAppendKind::SourceText,
        &mut render_policy,
        face_id,
    )?;
    Some(outcome.into_append_progress(start))
}

fn prepare_single_display_item_source_append(
    item: DisplayItem,
    fallback_face_id: FaceId,
    position: DisplayRowPosition,
    fallback_kind: DisplayRowAppendKind,
) -> PreparedSingleDisplayItemSourceAppend {
    let kind = display_item_append_kind(&item, fallback_kind);
    let face_id = render_face_ref_id(item.face, fallback_face_id);
    let mut item = item;
    item.face = RenderFaceRef::FaceId(face_id);
    PreparedSingleDisplayItemSourceAppend {
        item,
        face_id,
        kind,
        position,
    }
}

pub(crate) fn display_item_append_kind(
    item: &DisplayItem,
    fallback: DisplayRowAppendKind,
) -> DisplayRowAppendKind {
    match &item.kind {
        DisplayItemKind::TextRun(run) if run.text.as_ref() == "\t" => DisplayRowAppendKind::Tab,
        DisplayItemKind::TextRun(_) => DisplayRowAppendKind::SourceText,
        DisplayItemKind::SourceMappedText(_) => DisplayRowAppendKind::SourceMappedText,
        DisplayItemKind::ControlChar { .. } => DisplayRowAppendKind::ControlChar,
        DisplayItemKind::Glyphless(_) => DisplayRowAppendKind::Glyphless,
        _ => fallback,
    }
}

#[cfg(test)]
#[path = "source_append/tests/source_append_test.rs"]
mod tests;
