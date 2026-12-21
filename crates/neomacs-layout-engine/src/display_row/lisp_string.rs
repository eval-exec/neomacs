#[cfg(test)]
use crate::display_face_policy::BaseFacePolicy;
use crate::display_item::{DisplayItem, RenderFaceRef, SourceSpan};
use crate::display_origin::DisplayOrigin;
use crate::display_row::append_context::{
    DisplayRowActiveFaceAppendContext, DisplayRowAppendFrame, DisplayRowAppendKind,
    DisplayRowAppendMetrics, DisplayRowAppendSurface,
};
use crate::display_row::builder::DisplayRowPosition;
use crate::display_row::face_state::DisplayRowActiveFaceState;
use crate::display_row::geometry::DisplayRowGeometryState;
use crate::display_row::metrics::DisplayRowFallbackMetrics;
use crate::display_row::render_state::CurrentTextRowRenderOutcome;
use crate::display_row::source_append::SingleDisplayItemAppendContext;
use crate::display_row::source_render::TextRowSourceRenderState;
use crate::display_row::source_state::DisplayRowSourceState;
use crate::display_row::walk_state::TextRowTransitionPrefixAction;
use crate::display_source::{
    DisplayItemSegmentSource, DisplaySpaceGeometry, LispStringInvisibility,
    LispStringPrefixProperties, LispStringSourceCursor, LispStringSourceOrigin,
};
use crate::display_source_append_plan::NaturalDisplayRowAppendRenderPolicy;
use crate::display_source_resolver::DisplayStringBaseFace;
#[cfg(test)]
use crate::display_source_resolver::PendingDisplaySourceFace;
use crate::display_spec::is_display_space_spec;
#[cfg(test)]
use crate::display_text_output_install::install_output_resolved_face;
use crate::frame_face_arena::FrameFaceAttempt;
use crate::neovm_bridge::{LayoutBufferView, ResolvedFace, RustTextPropAccess};
#[cfg(test)]
use crate::output::builder::DisplayOutputBuilder;
use neomacs_display_protocol::types::FaceId;
use neovm_core::buffer::CharPos0;
use neovm_core::emacs_core::Value;

use crate::types::WindowParams;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LispStringSourceId(pub(crate) u64);

impl LispStringSourceId {
    pub(crate) const OVERLAY_STRING: Self = Self(1);
    pub(crate) const PREFIX: Self = Self(2);

    #[cfg(test)]
    pub(crate) fn display_replacement(source_id: u64) -> Self {
        Self(source_id)
    }

    pub(crate) fn raw(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy)]
pub(crate) struct LispStringRowAppendContext<'row> {
    active_face_context: DisplayRowActiveFaceAppendContext<'row, 'row>,
}

impl<'row> LispStringRowAppendContext<'row> {
    #[cfg(test)]
    pub(crate) fn new(
        append_surface: &'row DisplayRowAppendSurface,
        geometry: &'row DisplayRowGeometryState,
        active_face: &'row DisplayRowActiveFaceState,
        glyph_y_offset: f32,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) -> Self {
        Self {
            active_face_context: DisplayRowActiveFaceAppendContext::new(
                append_surface,
                geometry,
                active_face,
                glyph_y_offset,
                fallback_metrics,
            ),
        }
    }

    pub(crate) fn render_active_face_source_request_to_text_row_and_emit<
        FS: crate::neovm_bridge::FaceServices,
    >(
        self,
        state: &mut TextRowSourceRenderState<'_, FS>,
        face_ids: &mut FrameFaceAttempt,
        request: LispStringSourceAppendSessionRequest<'row>,
    ) -> DisplayRowPosition {
        let position = request.position();
        let Some(mut source_session) = LispStringSourceAppendSession::new(request) else {
            return position;
        };
        let frame = self.active_face_context.active_face_frame();
        source_session
            .render_to_text_row_and_emit(state, face_ids, frame, position)
            .map(|outcome| outcome.end_position())
            .unwrap_or(position)
    }
}

#[derive(Clone, Copy)]
struct DisplayRowPrefixAppendContext<'row> {
    active_face_context: DisplayRowActiveFaceAppendContext<'row, 'row>,
    content_x: f32,
}

impl<'row> DisplayRowPrefixAppendContext<'row> {
    fn new(
        append_surface: &'row DisplayRowAppendSurface,
        geometry: &'row DisplayRowGeometryState,
        active_face: &'row DisplayRowActiveFaceState,
        glyph_y_offset: f32,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) -> Self {
        Self {
            active_face_context: DisplayRowActiveFaceAppendContext::new(
                append_surface,
                geometry,
                active_face,
                glyph_y_offset,
                fallback_metrics,
            ),
            content_x: append_surface.content_x(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_source_to_text_row_and_emit<
        B: LayoutBufferView,
        FS: crate::neovm_bridge::FaceServices,
    >(
        self,
        state: &mut TextRowSourceRenderState<'_, FS>,
        face_ids: &mut FrameFaceAttempt,
        buffer: &B,
        base_face: &DisplayStringBaseFace,
        prefix_source: DisplayRowPrefixSource,
        position: DisplayRowPosition,
        params: &WindowParams,
    ) -> DisplayRowPosition {
        match prefix_source.value {
            DisplayRowPrefixValue::LispString(value) => {
                let string_roots = state.string_source_root_scope();
                let invisibility = state.string_invisibility(buffer);
                LispStringRowAppendContext {
                    active_face_context: self.active_face_context,
                }
                .render_active_face_source_request_to_text_row_and_emit(
                    state,
                    face_ids,
                    LispStringSourceAppendSessionRequest::for_buffer(
                        buffer,
                        LispStringSourceAppendRequest::new(
                            position,
                            LispStringSourceId::PREFIX,
                            value,
                        ),
                        base_face.face_id(),
                        base_face.face(),
                        string_roots,
                        invisibility,
                    ),
                )
            }
            DisplayRowPrefixValue::Stretch(spec) => {
                let metrics = self.active_face_context.active_face().metrics();
                let image_font = if params.space_image_catalog.is_some()
                    && crate::display_pixel_calc::PixelCalcImageSizes::contains_image_operand(&spec)
                {
                    match crate::font::metrics::image_font_or_diagnose(
                        state.image_font_context_for_face(
                            self.active_face_context.active_face().resolved_face(),
                        ),
                    ) {
                        Some(font) => Some(font),
                        // The prefix cannot resolve image geometry without an opened face.
                        None => return position,
                    }
                } else {
                    None
                };
                let space = DisplaySpaceGeometry::from_display_space_spec(
                    &spec,
                    position.x_px(),
                    self.content_x,
                    metrics.char_width(),
                    metrics.space_width(),
                    metrics.row_height(),
                    metrics.ascent(),
                    params,
                    image_font.as_ref(),
                );
                if space.width_px() <= 0.0 {
                    return position;
                }
                let item = DisplayItem::new(
                    SourceSpan::synthetic(LispStringSourceId::PREFIX.raw(), 0, 1),
                    RenderFaceRef::FaceId(base_face.face_id()),
                    space.display_item_kind(),
                );
                render_single_display_item_source_append_to_text_row_and_emit(
                    state,
                    item,
                    base_face.face(),
                    base_face.face_id(),
                    face_ids,
                    self.active_face_context.active_face_frame(),
                    position,
                )
                .map(|outcome| outcome.end_position())
                .unwrap_or(position)
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_lisp_string_source_append_to_text_row_and_emit<FS: crate::neovm_bridge::FaceServices>(
    state: &mut TextRowSourceRenderState<'_, FS>,
    source: &mut LispStringSourceCursor,
    source_state: &mut DisplayRowSourceState,
    base_face: &ResolvedFace,
    base_face_id: FaceId,
    face_ids: &mut FrameFaceAttempt,
    frame: DisplayRowAppendFrame,
    position: DisplayRowPosition,
) -> Option<CurrentTextRowRenderOutcome> {
    // Overlay strings and line/wrap prefixes append at the source walk's pen,
    // which is already past structural TEXT_AREA prefixes such as line numbers;
    // reconciling with the row tail would count that gutter twice (GitHub #911).
    let append_context =
        SingleDisplayItemAppendContext::for_source_walk(base_face, base_face_id, frame);
    let mut render_policy = NaturalDisplayRowAppendRenderPolicy;
    append_context.render_source_with_policy(
        state,
        face_ids,
        source,
        source_state,
        position,
        DisplayRowAppendKind::SourceText,
        &mut render_policy,
        base_face_id,
    )
}

fn render_single_display_item_source_append_to_text_row_and_emit<
    FS: crate::neovm_bridge::FaceServices,
>(
    state: &mut TextRowSourceRenderState<'_, FS>,
    item: DisplayItem,
    base_face: &ResolvedFace,
    base_face_id: FaceId,
    face_ids: &mut FrameFaceAttempt,
    frame: DisplayRowAppendFrame,
    position: DisplayRowPosition,
) -> Option<CurrentTextRowRenderOutcome> {
    let mut source = DisplayItemSegmentSource::new(item);
    let mut source_state = DisplayRowSourceState::frame_local();
    let append_context =
        SingleDisplayItemAppendContext::for_source_walk(base_face, base_face_id, frame);
    let mut render_policy = NaturalDisplayRowAppendRenderPolicy;
    append_context.render_source_with_policy(
        state,
        face_ids,
        &mut source,
        &mut source_state,
        position,
        DisplayRowAppendKind::SourceText,
        &mut render_policy,
        base_face_id,
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LispStringSourceAppendRequest {
    pub(crate) position: DisplayRowPosition,
    pub(crate) source_id: LispStringSourceId,
    pub(crate) value: Value,
    source_origin: LispStringSourceOrigin,
    box_boundaries: Option<crate::display_item::DisplayStringBoxBoundaries>,
}

impl LispStringSourceAppendRequest {
    pub(crate) fn new(
        position: DisplayRowPosition,
        source_id: LispStringSourceId,
        value: Value,
    ) -> Self {
        Self {
            position,
            source_id,
            value,
            source_origin: LispStringSourceOrigin::Normal,
            box_boundaries: None,
        }
    }

    pub(crate) fn with_source_origin(mut self, source_origin: LispStringSourceOrigin) -> Self {
        self.source_origin = source_origin;
        self
    }

    pub(crate) fn with_box_boundaries(
        mut self,
        box_boundaries: crate::display_item::DisplayStringBoxBoundaries,
    ) -> Self {
        self.box_boundaries = Some(box_boundaries);
        self
    }

    fn into_source(
        self,
        base_face_id: FaceId,
        string_roots: crate::string_property_snapshot::StringSourceRootScope,
    ) -> Option<LispStringSourceCursor> {
        match self.box_boundaries {
            Some(boundaries) => LispStringSourceCursor::new_with_box_boundaries(
                self.source_id.raw(),
                self.value,
                RenderFaceRef::FaceId(base_face_id),
                self.source_origin,
                boundaries,
                string_roots,
            ),
            None => LispStringSourceCursor::new(
                self.source_id.raw(),
                self.value,
                RenderFaceRef::FaceId(base_face_id),
                self.source_origin,
                string_roots,
            ),
        }
    }
}

pub(crate) struct LispStringSourceAppendSessionRequest<'a> {
    string_roots: crate::string_property_snapshot::StringSourceRootScope,
    append_request: LispStringSourceAppendRequest,
    face_scope: crate::display_source_resolver::DisplaySourceFaceScope,
    base_face_id: FaceId,
    base_face: &'a ResolvedFace,
    invisibility: LispStringInvisibility,
    /// The walk's evaluated `(when FORM . SPEC)` results for the string's
    /// `display` properties: the walk's for a buffer-scoped session,
    /// structural for a frame-local one.
    display_when: crate::display_when::DisplayWhenConditions,
}

impl<'a> LispStringSourceAppendSessionRequest<'a> {
    #[cfg(test)]
    pub(crate) fn frame_local(
        append_request: LispStringSourceAppendRequest,
        base_face_id: FaceId,
        base_face: &'a ResolvedFace,
        string_roots: crate::string_property_snapshot::StringSourceRootScope,
    ) -> Self {
        Self {
            string_roots,
            append_request,
            face_scope: crate::display_source_resolver::DisplaySourceFaceScope::FrameLocal,
            base_face_id,
            base_face,
            invisibility: LispStringInvisibility::default(),
            display_when: crate::display_when::DisplayWhenConditions::structural(),
        }
    }

    /// A session for a string displayed while walking `buffer`: the string's
    /// `display` properties see the walk's evaluated `when` conditions.
    pub(crate) fn for_buffer(
        buffer: &impl LayoutBufferView,
        append_request: LispStringSourceAppendRequest,
        base_face_id: FaceId,
        base_face: &'a ResolvedFace,
        string_roots: crate::string_property_snapshot::StringSourceRootScope,
        invisibility: LispStringInvisibility,
    ) -> Self {
        Self {
            string_roots,
            append_request,
            face_scope: crate::display_source_resolver::DisplaySourceFaceScope::for_buffer(buffer),
            base_face_id,
            base_face,
            invisibility,
            display_when: buffer.layout_display_when_conditions(),
        }
    }

    fn position(&self) -> DisplayRowPosition {
        self.append_request.position
    }
}

pub(crate) struct LispStringSourceAppendSession<'a> {
    source: LispStringSourceCursor,
    source_state: DisplayRowSourceState,
    base_face_id: FaceId,
    base_face: &'a ResolvedFace,
}

impl<'a> LispStringSourceAppendSession<'a> {
    fn new(request: LispStringSourceAppendSessionRequest<'a>) -> Option<Self> {
        let source = request
            .append_request
            .into_source(request.base_face_id, request.string_roots)?
            .with_display_when(request.display_when)
            .with_invisibility(request.invisibility);
        Some(Self {
            source,
            source_state: DisplayRowSourceState::with_face_scope(request.face_scope),
            base_face_id: request.base_face_id,
            base_face: request.base_face,
        })
    }

    fn render_to_text_row_and_emit<FS: crate::neovm_bridge::FaceServices>(
        &mut self,
        state: &mut TextRowSourceRenderState<'_, FS>,
        face_ids: &mut FrameFaceAttempt,
        frame: DisplayRowAppendFrame,
        position: DisplayRowPosition,
    ) -> Option<CurrentTextRowRenderOutcome> {
        render_lisp_string_source_append_to_text_row_and_emit(
            state,
            &mut self.source,
            &mut self.source_state,
            self.base_face,
            self.base_face_id,
            face_ids,
            frame,
            position,
        )
    }

    fn discard_pending_until_row_break(
        &mut self,
        target: crate::display_property::DisplayPropertyTarget,
    ) -> bool {
        self.source_state.discard_pending_item();
        self.source.discard_until_row_break(target)
    }

    fn take_last_row_break_charpos_for(&mut self, expected_source_id: u64) -> Option<u32> {
        self.source
            .take_last_row_break_charpos_for(expected_source_id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisplayRowPrefixRequest {
    None,
    Line,
    Wrap,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayRowPrefixValues {
    line_property: Option<DisplayRowPrefixValue>,
    wrap_property: Option<DisplayRowPrefixValue>,
    line_default: Option<DisplayRowPrefixValue>,
    wrap_default: Option<DisplayRowPrefixValue>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayRowPrefixKind {
    Line,
    Wrap,
}

/// GNU line and wrap prefixes accept strings and a bare `(space ...)` display
/// spec.  Keep that contract typed at the Lisp/layout boundary so a stretch
/// prefix is not mistaken for an arbitrary list or discarded as a non-string.
#[derive(Clone, Copy, Debug, PartialEq)]
enum DisplayRowPrefixValue {
    LispString(Value),
    Stretch(Value),
}

#[derive(Clone, Copy)]
pub(crate) struct DisplayRowPrefixSource {
    value: DisplayRowPrefixValue,
    anchor_charpos: CharPos0,
    kind: DisplayRowPrefixKind,
}

impl DisplayRowPrefixRequest {
    pub(crate) fn initial(_has_prefix: bool, _has_line_prefix: bool) -> Self {
        // The first visible row is a line start: request the line prefix so its
        // per-row `line-prefix` TEXT PROPERTY is consulted even when the buffer
        // sets no `line-prefix` variable (e.g. org-indent virtual indentation).
        // The text-property read returns None for unprefixed lines (cheap).
        Self::Line
    }

    pub(crate) fn request_line(&mut self) {
        *self = Self::Line;
    }

    pub(crate) fn request_wrap(&mut self) {
        *self = Self::Wrap;
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::None;
    }

    pub(crate) fn is_requested(self) -> bool {
        !matches!(self, Self::None)
    }

    pub(crate) fn is_wrap(self) -> bool {
        matches!(self, Self::Wrap)
    }

    pub(crate) fn apply_transition_prefix_action(
        &mut self,
        _has_prefix: bool,
        action: TextRowTransitionPrefixAction,
    ) {
        // Always request the prefix at a row transition so the per-row
        // `line-prefix`/`wrap-prefix` TEXT PROPERTY is consulted (GNU checks it
        // per line). The variable (`_has_prefix`) is only a default; properties
        // like org-indent's virtual indentation set the property without setting
        // the variable. The text-property read returns None for unprefixed lines
        // (cheap) and `source_from_values` falls back to the variable default.
        match action {
            TextRowTransitionPrefixAction::Line => self.request_line(),
            TextRowTransitionPrefixAction::Wrap => self.request_wrap(),
        }
    }

    pub(crate) fn source_for_value(
        self,
        value: Value,
        anchor_charpos: CharPos0,
    ) -> Option<DisplayRowPrefixSource> {
        let value = DisplayRowPrefixValue::classify(value)?;
        let kind = match self {
            Self::Line => DisplayRowPrefixKind::Line,
            Self::Wrap => DisplayRowPrefixKind::Wrap,
            Self::None => return None,
        };
        Some(DisplayRowPrefixSource {
            value,
            anchor_charpos,
            kind,
        })
    }

    pub(crate) fn source_from_values(
        self,
        values: DisplayRowPrefixValues,
        anchor_charpos: CharPos0,
    ) -> Option<DisplayRowPrefixSource> {
        let value = match self {
            Self::Line => values.line_property.or(values.line_default),
            Self::Wrap => values.wrap_property.or(values.wrap_default),
            Self::None => None,
        }?;
        let kind = match self {
            Self::Line => DisplayRowPrefixKind::Line,
            Self::Wrap => DisplayRowPrefixKind::Wrap,
            Self::None => return None,
        };
        Some(DisplayRowPrefixSource {
            value,
            anchor_charpos,
            kind,
        })
    }
}

impl DisplayRowPrefixValue {
    fn classify(value: Value) -> Option<Self> {
        if value.as_lisp_string().is_some() {
            Some(Self::LispString(value))
        } else if crate::cursor_source_dependencies::observe_heap_projection(value, || {
            is_display_space_spec(&value)
        }) {
            Some(Self::Stretch(value))
        } else {
            None
        }
    }

    #[cfg(test)]
    fn value(self) -> Value {
        match self {
            Self::LispString(value) | Self::Stretch(value) => value,
        }
    }
}

impl DisplayRowPrefixValues {
    pub(crate) fn new(
        line_property: Option<Value>,
        wrap_property: Option<Value>,
        line_default: Option<Value>,
        wrap_default: Option<Value>,
    ) -> Self {
        Self {
            line_property: line_property.and_then(DisplayRowPrefixValue::classify),
            wrap_property: wrap_property.and_then(DisplayRowPrefixValue::classify),
            line_default: line_default.and_then(DisplayRowPrefixValue::classify),
            wrap_default: wrap_default.and_then(DisplayRowPrefixValue::classify),
        }
    }

    pub(crate) fn default_values(line_default: Option<Value>, wrap_default: Option<Value>) -> Self {
        Self::new(None, None, line_default, wrap_default)
    }

    pub(crate) fn with_properties(
        self,
        line_property: Option<Value>,
        wrap_property: Option<Value>,
    ) -> Self {
        Self {
            line_property: line_property.and_then(DisplayRowPrefixValue::classify),
            wrap_property: wrap_property.and_then(DisplayRowPrefixValue::classify),
            ..self
        }
    }

    pub(crate) fn has_default_prefix(self) -> bool {
        self.line_default.is_some() || self.wrap_default.is_some()
    }

    pub(crate) fn has_line_default_prefix(self) -> bool {
        self.line_default.is_some()
    }
}

impl DisplayRowPrefixSource {
    #[cfg(test)]
    pub(crate) fn value(self) -> Value {
        self.value.value()
    }

    pub(crate) fn origin(self) -> DisplayOrigin {
        match self.kind {
            DisplayRowPrefixKind::Line => DisplayOrigin::LinePrefix {
                anchor_charpos: self.anchor_charpos,
            },
            DisplayRowPrefixKind::Wrap => DisplayOrigin::WrapPrefix {
                anchor_charpos: self.anchor_charpos,
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn base_face_policy(self) -> BaseFacePolicy {
        self.origin().default_base_face_policy()
    }

    #[cfg(test)]
    pub(crate) fn append_request(
        self,
        position: DisplayRowPosition,
    ) -> Option<LispStringSourceAppendRequest> {
        let DisplayRowPrefixValue::LispString(value) = self.value else {
            return None;
        };
        Some(LispStringSourceAppendRequest::new(
            position,
            LispStringSourceId::PREFIX,
            value,
        ))
    }
}

pub(crate) struct BufferLinePrefixRenderRequest<'a> {
    values: DisplayRowPrefixValues,
    append_surface: &'a DisplayRowAppendSurface,
    row_geometry: &'a DisplayRowGeometryState,
    active_face_state: &'a DisplayRowActiveFaceState,
    glyph_y_offset: f32,
    fallback_metrics: DisplayRowFallbackMetrics,
    position: DisplayRowPosition,
    params: &'a WindowParams,
    source_properties: LispStringPrefixProperties,
}

impl<'a> BufferLinePrefixRenderRequest<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        values: DisplayRowPrefixValues,
        append_surface: &'a DisplayRowAppendSurface,
        row_geometry: &'a DisplayRowGeometryState,
        active_face_state: &'a DisplayRowActiveFaceState,
        glyph_y_offset: f32,
        fallback_metrics: DisplayRowFallbackMetrics,
        position: DisplayRowPosition,
        params: &'a WindowParams,
    ) -> Self {
        Self {
            values,
            append_surface,
            row_geometry,
            active_face_state,
            glyph_y_offset,
            fallback_metrics,
            position,
            params,
            source_properties: LispStringPrefixProperties::default(),
        }
    }

    pub(crate) fn with_source_properties(mut self, properties: LispStringPrefixProperties) -> Self {
        self.source_properties = properties;
        self
    }

    pub(crate) fn render_requested_to_text_row_and_emit<
        B: LayoutBufferView,
        FS: crate::neovm_bridge::FaceServices,
    >(
        self,
        request: &mut DisplayRowPrefixRequest,
        state: &mut TextRowSourceRenderState<'_, FS>,
        buffer: &B,
        anchor_charpos: i64,
        face_ids: &mut FrameFaceAttempt,
    ) -> DisplayRowPosition {
        let position = self.position;
        if !request.is_requested() {
            return position;
        }

        // GNU `get_it_property` calls `Fget_char_property (position, prop,
        // it->window)`, so an overlay bound to another window is skipped.
        let text_props = RustTextPropAccess::new_for_window(buffer, self.params.window_id as u64);
        let line_property = text_props.get_property(
            anchor_charpos,
            Value::symbol(&crate::fixed_symbols::LINE_PREFIX),
        );
        let wrap_property = text_props.get_property(
            anchor_charpos,
            Value::symbol(&crate::fixed_symbols::WRAP_PREFIX),
        );
        // GNU get_line_prefix_it_property checks the current string first,
        // then the underlying buffer, falling back only for nil. Classify
        // AFTER this selection: an invalid non-nil property must not reveal
        // the buffer-local default underneath it.
        let non_nil = |value: Option<Value>| value.filter(|value| !value.is_nil());
        let property = match *request {
            DisplayRowPrefixRequest::Line => {
                non_nil(self.source_properties.line).or_else(|| non_nil(line_property))
            }
            DisplayRowPrefixRequest::Wrap => {
                non_nil(self.source_properties.wrap).or_else(|| non_nil(wrap_property))
            }
            DisplayRowPrefixRequest::None => None,
        };
        let anchor = CharPos0::new(anchor_charpos as usize);
        let source = if let Some(property) = property {
            request.source_for_value(property, anchor)
        } else {
            request.source_from_values(self.values.with_properties(None, None), anchor)
        };
        request.clear();

        let Some(prefix_source) = source else {
            return position;
        };

        let prefix_base_face =
            state.default_display_string_base_face(buffer, prefix_source.origin(), face_ids);
        DisplayRowPrefixAppendContext::new(
            self.append_surface,
            self.row_geometry,
            self.active_face_state,
            self.glyph_y_offset,
            self.fallback_metrics,
        )
        .render_source_to_text_row_and_emit(
            state,
            face_ids,
            buffer,
            &prefix_base_face,
            prefix_source,
            position,
            self.params,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_requested_with_source_state_and_apply<
        B: LayoutBufferView,
        FS: crate::neovm_bridge::FaceServices,
    >(
        self,
        request: &mut DisplayRowPrefixRequest,
        source_render: &mut TextRowSourceRenderState<'_, FS>,
        buffer: &B,
        anchor_charpos: i64,
        face_ids: &mut FrameFaceAttempt,
        x: &mut f32,
        col: &mut usize,
    ) {
        let position = self.render_requested_to_text_row_and_emit(
            request,
            source_render,
            buffer,
            anchor_charpos,
            face_ids,
        );
        *x = position.x_px();
        *col = position.col();
    }
}

pub(crate) struct LispStringSourceRowAppendSession<'a> {
    source_session: LispStringSourceAppendSession<'a>,
    append_surface: &'a DisplayRowAppendSurface,
    glyph_y_offset: f32,
    metrics: DisplayRowAppendMetrics,
}

pub(crate) struct LispStringSourceRowAppendSessionRequest<'a> {
    source_request: LispStringSourceAppendSessionRequest<'a>,
    append_surface: &'a DisplayRowAppendSurface,
    glyph_y_offset: f32,
    metrics: DisplayRowAppendMetrics,
}

impl<'a> LispStringSourceRowAppendSessionRequest<'a> {
    pub(crate) fn new(
        source_request: LispStringSourceAppendSessionRequest<'a>,
        append_surface: &'a DisplayRowAppendSurface,
        glyph_y_offset: f32,
        height: f32,
        ascent: f32,
        char_width: f32,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) -> Self {
        Self {
            source_request,
            append_surface,
            glyph_y_offset,
            metrics: DisplayRowAppendMetrics::text_row(
                height,
                ascent,
                char_width,
                fallback_metrics,
            ),
        }
    }
}

impl<'a> LispStringSourceRowAppendSession<'a> {
    pub(crate) fn new(request: LispStringSourceRowAppendSessionRequest<'a>) -> Option<Self> {
        let source_session = LispStringSourceAppendSession::new(request.source_request)?;
        Some(Self {
            source_session,
            append_surface: request.append_surface,
            glyph_y_offset: request.glyph_y_offset,
            metrics: request.metrics,
        })
    }

    pub(crate) fn render_to_text_row_and_emit<FS: crate::neovm_bridge::FaceServices>(
        &mut self,
        state: &mut TextRowSourceRenderState<'_, FS>,
        face_ids: &mut FrameFaceAttempt,
        geometry: &DisplayRowGeometryState,
        position: DisplayRowPosition,
    ) -> Option<CurrentTextRowRenderOutcome> {
        let frame = self
            .metrics
            .text_row_frame(self.append_surface, geometry, self.glyph_y_offset);
        self.source_session
            .render_to_text_row_and_emit(state, face_ids, frame, position)
    }

    pub(crate) fn pending_prefix_properties(&self) -> LispStringPrefixProperties {
        self.source_session
            .source
            .prefix_properties_at(self.source_session.source_state.pending_string_position())
    }

    pub(crate) fn continues_display_replacement(&self) -> bool {
        self.source_session
            .source
            .inside_display_replacement(self.source_session.source_state.pending_string_position())
    }

    pub(crate) fn discard_pending_until_row_break(
        &mut self,
        target: crate::display_property::DisplayPropertyTarget,
    ) -> bool {
        self.source_session.discard_pending_until_row_break(target)
    }

    pub(crate) fn take_last_row_break_charpos_for(
        &mut self,
        expected_source_id: u64,
    ) -> Option<u32> {
        self.source_session
            .take_last_row_break_charpos_for(expected_source_id)
    }
}

#[cfg(test)]
pub(crate) fn apply_pending_display_source_faces(
    builder: &mut DisplayOutputBuilder,
    pending_faces: &mut Vec<PendingDisplaySourceFace>,
) {
    for pending in pending_faces.drain(..) {
        let (face_id, resolved) = pending.into_parts();
        {
            let bound = builder.bind_resolved_face(face_id, &resolved);
            install_output_resolved_face(builder, &bound, None)
        };
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn append_lisp_string_to_text_row<FS: crate::neovm_bridge::FaceServices>(
    state: &mut TextRowSourceRenderState<'_, FS>,
    text_value: Value,
    source_id: u64,
    base_face: &ResolvedFace,
    base_face_id: FaceId,
    face_ids: &mut FrameFaceAttempt,
    frame: DisplayRowAppendFrame,
    position: DisplayRowPosition,
) -> DisplayRowPosition {
    let request =
        LispStringSourceAppendRequest::new(position, LispStringSourceId(source_id), text_value);
    let session_request = LispStringSourceAppendSessionRequest::frame_local(
        request,
        base_face_id,
        base_face,
        state.string_source_root_scope(),
    );
    let Some(mut source_session) = LispStringSourceAppendSession::new(session_request) else {
        return position;
    };
    source_session
        .render_to_text_row_and_emit(state, face_ids, frame, position)
        .map(|outcome| outcome.end_position())
        .unwrap_or(position)
}
