//! Buffer source face and source-item layout resolution.
//!
//! This module resolves buffer source faces at scan checkpoints and prepares
//! display source items whose layout changes require derived measured faces.

use crate::display_face_layout::{DisplayHeightFaceBasis, height_adjusted_face};
use crate::display_face_policy::BaseFacePolicy;
use crate::display_face_ref::render_face_ref_id;
use crate::display_item::{DisplayItem, RenderFaceRef};
use crate::display_origin::DisplayOrigin;
use crate::display_row::face_state::{
    DisplayRowActiveFaceState, DisplayRowMeasurementPolicy, DisplayRowResolvedMeasuredFace,
    stable_face_id_for_resolved,
};
use crate::display_row::geometry::{DisplayRowExtendState, DisplayRowGeometryState};
use crate::display_row::metrics::DisplayRowFallbackMetrics;
use crate::display_row::source_render::TextRowSourceRenderState;
use crate::display_row::walk_state::{BoxFaceRowState, FaceScanCheckpoint};
use crate::display_source::{is_escape_glyph_octal, nonascii_hyphen_p, nonascii_space_p};
use crate::display_source_resolver::{
    ActiveDisplayStringBaseFace, DisplayDefaultFaceInstallPolicy, DisplaySourceFaceBasis,
    DisplaySourceResolveParams, DisplayStringBaseFace, PendingDisplaySourceFace,
    resolve_display_string_base_face_with_realizer,
};
use crate::frame_face_arena::FrameFaceAttempt;
use crate::neovm_bridge::{FaceResolver, LayoutBufferView, ResolvedFace};
use crate::types::NobreakDisplayMode;
use neomacs_display_protocol::types::FaceId;
use neovm_core::emacs_core::eval::DisplayHost;
use neovm_core::emacs_core::image_catalog::ImageScaleEnvironment;

pub(crate) type WalkMeasuredFaceCache =
    crate::neovm_bridge::WalkFaceResolutionCache<std::rc::Rc<DisplayRowResolvedMeasuredFace>>;

/// Walk-scoped eligibility for consuming a whole-line routed row's trailing
/// `'\n'` directly through `BufferSourceLineBreakRenderRequest` instead of
/// handing it back to `BufferElementProducer`.
///
/// `PlainRowPlan` already excludes point, automatic/static compositions, active
/// display tables, `display`/`mouse-face`/`line-height` text properties,
/// invisible newlines, overlay strings anchored at the newline, and refused
/// overlays covering the newline. This enum captures the remaining buffer-wide
/// sources that could still supply `line-height`, `line-spacing`, `mouse-face`,
/// or `display` on a trailing newline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WalkNewlinePlainPolicy {
    /// No default, alias, category, or `line-spacing` text-property source can
    /// affect a routed trailing newline.
    DirectAlways,
    /// Only direct `line-spacing` text properties may exist in the buffer;
    /// allow direct consumption when the newline byte carries none.
    CheckLineSpacingTextProp,
    /// Defer trailing newlines to `BufferElementProducer` because
    /// `default-text-properties`, `category` text properties, or
    /// `char-property-alias-alist` aliases may supply newline properties.
    DeferToProducer,
}

impl WalkNewlinePlainPolicy {
    pub(crate) fn capture<B: LayoutBufferView>(buffer: &B) -> Self {
        use neovm_core::emacs_core::intern::WellKnown;
        use neovm_core::emacs_core::value::Value;

        if buffer.layout_text_prop_present_anywhere(Value::symbol(WellKnown::Category)) {
            return Self::DeferToProducer;
        }
        for prop in [
            WellKnown::LineHeight,
            WellKnown::LineSpacing,
            WellKnown::MouseFace,
            WellKnown::Display,
        ] {
            let lookup =
                crate::neovm_bridge::LayoutCharPropertyLookup::new(buffer, Value::symbol(prop));
            if lookup.default_value().is_some() || lookup.has_aliases() {
                return Self::DeferToProducer;
            }
        }
        if buffer.layout_text_prop_present_anywhere(Value::symbol(WellKnown::LineSpacing)) {
            Self::CheckLineSpacingTextProp
        } else {
            Self::DirectAlways
        }
    }

    #[inline]
    pub(crate) fn allows_direct_newline<B: LayoutBufferView>(
        self,
        buffer: &B,
        newline_byte: neovm_core::buffer::EmacsBytePos,
    ) -> bool {
        match self {
            Self::DirectAlways => true,
            Self::CheckLineSpacingTextProp => buffer
                .layout_text_prop_at_emacs_byte_pos(
                    newline_byte,
                    neovm_core::emacs_core::value::Value::symbol(
                        neovm_core::emacs_core::intern::WellKnown::LineSpacing,
                    ),
                )
                .is_none(),
            Self::DeferToProducer => false,
        }
    }
}

/// Walk-scoped overlay and measured-face caches reused across candidate rows
/// and checkpoints during one visible buffer walk.
pub(crate) struct BufferWalkCaches {
    pub(crate) overlays: crate::buffer_source::row_route::ViewportOverlayCache,
    pub(crate) faces: WalkMeasuredFaceCache,
    pub(crate) newline_policy: WalkNewlinePlainPolicy,
}

impl BufferWalkCaches {
    pub(crate) fn capture<B: LayoutBufferView>(
        buffer: &B,
        face_resolver: &FaceResolver,
        viewport: neovm_core::buffer::EmacsByteRange,
    ) -> Self {
        Self {
            overlays: crate::buffer_source::row_route::ViewportOverlayCache::capture(
                buffer, viewport,
            ),
            faces: WalkMeasuredFaceCache::capture(buffer, face_resolver),
            newline_policy: WalkNewlinePlainPolicy::capture(buffer),
        }
    }
}

/// Outcome of probing a routed segment's checkpoint face through
/// [`WalkMeasuredFaceCache`].
pub(crate) enum RoutedWalkFaceProbe {
    /// Face could not be realized from cache without entering Lisp.
    Unrealized,
    /// Reused a previously committed measured face from the walk cache.
    Cached {
        measured: std::rc::Rc<DisplayRowResolvedMeasuredFace>,
        next_check: usize,
    },
    /// Freshly resolved, cache-realized, bound, and measured face; `ticket` is
    /// `Some` when caching is active and should be committed only if the routed
    /// row commits.
    Fresh {
        ticket: Option<crate::neovm_bridge::WalkFaceCacheTicket>,
        measured: std::rc::Rc<DisplayRowResolvedMeasuredFace>,
        next_check: usize,
    },
}

pub(crate) struct BufferSourceFaceResolutionContext<'a, B: LayoutBufferView> {
    buffer: &'a B,
    face_resolver: &'a FaceResolver,
    measurement_policy: DisplayRowMeasurementPolicy,
    default_resolved: &'a ResolvedFace,
    default_face_id: FaceId,
    default_face_metrics: DisplayRowFallbackMetrics,
    window_metrics: DisplayRowFallbackMetrics,
    image_scale_environment: ImageScaleEnvironment,
    face_realizer: Option<&'a dyn Fn(&mut ResolvedFace)>,
}

#[derive(Clone, Copy)]
pub(crate) struct BufferSourceItemLayoutResolutionContext<'a> {
    measurement_policy: DisplayRowMeasurementPolicy,
    default_resolved: &'a ResolvedFace,
    default_face_metrics: DisplayRowFallbackMetrics,
    window_metrics: DisplayRowFallbackMetrics,
}

impl<'a> BufferSourceItemLayoutResolutionContext<'a> {
    pub(crate) fn new(
        measurement_policy: DisplayRowMeasurementPolicy,
        default_resolved: &'a ResolvedFace,
        default_face_metrics: DisplayRowFallbackMetrics,
        window_metrics: DisplayRowFallbackMetrics,
    ) -> Self {
        Self {
            measurement_policy,
            default_resolved,
            default_face_metrics,
            window_metrics,
        }
    }
}

impl<'a, B: LayoutBufferView> Clone for BufferSourceFaceResolutionContext<'a, B> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'a, B: LayoutBufferView> Copy for BufferSourceFaceResolutionContext<'a, B> {}

impl<'a, B: LayoutBufferView> BufferSourceFaceResolutionContext<'a, B> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        buffer: &'a B,
        face_resolver: &'a FaceResolver,
        measurement_policy: DisplayRowMeasurementPolicy,
        default_resolved: &'a ResolvedFace,
        default_face_id: FaceId,
        default_face_metrics: DisplayRowFallbackMetrics,
        window_metrics: DisplayRowFallbackMetrics,
        image_scale_environment: ImageScaleEnvironment,
    ) -> Self {
        Self {
            buffer,
            face_resolver,
            measurement_policy,
            default_resolved,
            default_face_id,
            default_face_metrics,
            window_metrics,
            image_scale_environment,
            face_realizer: None,
        }
    }

    pub(crate) fn with_face_realizer<'r>(
        &'r self,
        realize: &'r dyn Fn(&mut ResolvedFace),
    ) -> BufferSourceFaceResolutionContext<'r, B> {
        BufferSourceFaceResolutionContext {
            buffer: self.buffer,
            face_resolver: self.face_resolver,
            measurement_policy: self.measurement_policy,
            default_resolved: self.default_resolved,
            default_face_id: self.default_face_id,
            default_face_metrics: self.default_face_metrics,
            window_metrics: self.window_metrics,
            image_scale_environment: self.image_scale_environment,
            face_realizer: Some(realize),
        }
    }

    pub(crate) fn buffer(&self) -> &'a B {
        self.buffer
    }

    pub(crate) fn face_resolver(&self) -> &'a FaceResolver {
        self.face_resolver
    }

    /// Resolve, realize (cache-only), bind, and measure a routed segment face
    /// through the walk-scoped [`WalkMeasuredFaceCache`].
    pub(crate) fn probe_routed_position_face_with_walk_cache<
        FS: crate::neovm_bridge::FaceServices,
    >(
        &self,
        source_render: &mut TextRowSourceRenderState<'_, FS>,
        face_ids: &mut FrameFaceAttempt,
        pos: neovm_core::buffer::CharPos0,
        line_overlays: crate::neovm_bridge::LineOverlayWindow<'_>,
        walk_faces: &mut WalkMeasuredFaceCache,
    ) -> RoutedWalkFaceProbe {
        let cache_epoch = source_render.walk_face_cache_epoch();
        let resolution = walk_faces.resolve_at_pos(
            self.face_resolver,
            self.buffer,
            pos,
            crate::neovm_bridge::FaceOverlaySource::PreFetched(line_overlays),
            cache_epoch,
        );
        let next_check = resolution.next_check;
        match resolution.lookup {
            crate::neovm_bridge::WalkFaceResolutionLookup::Cached(measured) => {
                RoutedWalkFaceProbe::Cached {
                    measured: std::rc::Rc::clone(measured),
                    next_check,
                }
            }
            crate::neovm_bridge::WalkFaceResolutionLookup::Fresh {
                ticket,
                mut resolved,
            } => {
                if !source_render.realize_cached_face_for_display(&mut resolved) {
                    return RoutedWalkFaceProbe::Unrealized;
                }
                let face_id = stable_face_id_for_resolved(face_ids, &resolved);
                let measured = std::rc::Rc::new(self.probe_measured_active_face(
                    source_render,
                    face_id,
                    resolved,
                ));
                RoutedWalkFaceProbe::Fresh {
                    ticket,
                    measured,
                    next_check,
                }
            }
        }
    }

    /// Install an already-probed measured face at a routed segment checkpoint,
    /// performing the exact same state transitions as [`Self::resolve_at_checkpoint`]
    /// without re-querying text properties, overlays, face binding, or font metrics.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn install_probed_active_face_at_checkpoint<
        FS: crate::neovm_bridge::FaceServices,
    >(
        &self,
        source_render: &mut TextRowSourceRenderState<'_, FS>,
        face_scan: &mut FaceScanCheckpoint,
        active_face_state: &mut DisplayRowActiveFaceState,
        row_geometry: &mut DisplayRowGeometryState,
        row_extend: &mut DisplayRowExtendState,
        box_face: &mut BoxFaceRowState,
        x: f32,
        probed: &DisplayRowResolvedMeasuredFace,
        next_check: usize,
    ) {
        let resolved_box_type = probed.resolved_face().box_type;
        let installed = source_render.install_probed_measured_face_ref(probed);
        *face_scan.next_check_mut() = next_check;
        Self::apply_installed_active_face_to_row(
            active_face_state,
            row_geometry,
            row_extend,
            box_face,
            x,
            installed,
            resolved_box_type,
        );
    }

    fn apply_installed_active_face_to_row(
        active_face_state: &mut DisplayRowActiveFaceState,
        row_geometry: &mut DisplayRowGeometryState,
        row_extend: &mut DisplayRowExtendState,
        box_face: &mut BoxFaceRowState,
        x: f32,
        installed: DisplayRowActiveFaceState,
        resolved_box_type: u8,
    ) {
        *active_face_state = installed;
        let face_metrics = active_face_state.metrics();
        row_geometry.include_row_extents(face_metrics.row_height(), face_metrics.ascent());

        // The `:extend` line-fill face must track the face resolved AT this
        // position, exactly like GNU `extend_face_to_end_of_line`'s
        // `face_at_pos(it, LFACE_EXTEND_INDEX)` — activate when the resolved
        // face extends, clear otherwise. Clearing here (rather than only when a
        // later non-extend source item renders) is what fixes a blank line that
        // immediately follows an `:extend` line (e.g. hl-line / region): the
        // blank line resolves to the non-extending default face at its own bol,
        // so it must NOT inherit the previous line's fill (issue #185). A face
        // that covers the newline (hl-line's `[bol, next-bol)` overlay) stays
        // extending across the checkpoint and still fills its own row.
        if let Some(fill) = active_face_state.row_extend_fill() {
            row_extend.activate(row_geometry.current_row_marker(), fill);
        } else {
            row_extend.clear();
        }

        if box_face.is_active() && resolved_box_type == 0 {
            box_face.clear();
        }
        if resolved_box_type > 0 {
            box_face.activate(row_geometry.current_row_marker(), x);
        }
    }

    pub(crate) fn resolve_routed_position_face(
        &self,
        face_ids: &mut FrameFaceAttempt,
        pos: neovm_core::buffer::CharPos0,
    ) -> (FaceId, ResolvedFace) {
        crate::buffer_source::row_route::resolve_routed_position_face(
            self.buffer,
            self.face_resolver,
            face_ids,
            pos,
        )
    }

    pub(crate) fn routed_segment_item_face_diverges(
        &self,
        face_ids: &mut FrameFaceAttempt,
        pos: neovm_core::buffer::CharPos0,
        expected_face_id: FaceId,
    ) -> bool {
        crate::buffer_source::row_route::routed_segment_item_face_diverges_with_realizer(
            self.buffer,
            self.face_resolver,
            face_ids,
            self.default_resolved,
            self.default_face_id,
            pos,
            expected_face_id,
            self.face_realizer,
        )
    }

    pub(crate) fn resolve_display_string_base_face(
        &self,
        origin: DisplayOrigin,
        policy: BaseFacePolicy,
        active_base_face: Option<ActiveDisplayStringBaseFace<'_>>,
        default_install_policy: DisplayDefaultFaceInstallPolicy,
        face_ids: &mut FrameFaceAttempt,
    ) -> DisplayStringBaseFace {
        resolve_display_string_base_face_with_realizer(
            self.buffer,
            self.face_resolver,
            origin,
            policy,
            active_base_face,
            default_install_policy,
            face_ids,
            self.face_realizer,
        )
    }

    /// Measured-face PROBE for the routed row acquisition: returns the bound
    /// and measured face that `resolve_at_checkpoint` would install for
    /// `face_id`/`resolved`, WITHOUT installing it or touching row geometry.
    pub(crate) fn probe_measured_active_face<FS: crate::neovm_bridge::FaceServices>(
        &self,
        source_render: &mut TextRowSourceRenderState<'_, FS>,
        face_id: FaceId,
        resolved: ResolvedFace,
    ) -> DisplayRowResolvedMeasuredFace {
        let bound = source_render.bind_resolved_face(face_id, &resolved);
        source_render.resolve_measured_face_without_install(
            self.measurement_policy,
            bound,
            self.window_metrics.char_width(),
            self.window_metrics,
        )
    }

    #[cfg(test)]
    pub(crate) fn resolve_at_checkpoint<FS: crate::neovm_bridge::FaceServices>(
        &self,
        state: &mut BufferSourceFaceResolutionState<'_, '_, FS>,
        charpos: i64,
    ) -> bool {
        self.resolve_at_checkpoint_with_overlays(state, charpos, None, None)
    }

    pub(crate) fn resolve_at_checkpoint_with_overlays<FS: crate::neovm_bridge::FaceServices>(
        &self,
        state: &mut BufferSourceFaceResolutionState<'_, '_, FS>,
        charpos: i64,
        pre_fetched_overlays: Option<crate::neovm_bridge::LineOverlayWindow<'_>>,
        walk_faces: Option<&mut WalkMeasuredFaceCache>,
    ) -> bool {
        if !state.face_scan.should_resolve_at(charpos as usize) {
            return false;
        }

        let charpos_0 = neovm_core::buffer::CharPos0::new(charpos as usize);
        let (resolved_box_type, installed) = if let Some(walk_faces) = walk_faces {
            let overlay_source = match pre_fetched_overlays {
                Some(window) => crate::neovm_bridge::FaceOverlaySource::PreFetched(window),
                None => crate::neovm_bridge::FaceOverlaySource::BufferTree,
            };
            let cache_epoch = state.source_render.walk_face_cache_epoch();
            let resolution = walk_faces.resolve_at_pos(
                self.face_resolver,
                self.buffer,
                charpos_0,
                overlay_source,
                cache_epoch,
            );
            *state.face_scan.next_check_mut() = resolution.next_check;
            match resolution.lookup {
                crate::neovm_bridge::WalkFaceResolutionLookup::Cached(measured) => {
                    let measured = std::rc::Rc::clone(measured);
                    let box_type = measured.resolved_face().box_type;
                    let installed = state
                        .source_render
                        .install_probed_measured_face_ref(&measured);
                    (box_type, installed)
                }
                crate::neovm_bridge::WalkFaceResolutionLookup::Fresh {
                    ticket,
                    mut resolved,
                } => {
                    state.source_render.realize_face_for_display(&mut resolved);
                    let post_epoch = state.source_render.walk_face_cache_epoch();
                    let face_id = stable_face_id_for_resolved(state.face_ids, &resolved);
                    let box_type = resolved.box_type;
                    let measured = std::rc::Rc::new(self.probe_measured_active_face(
                        state.source_render,
                        face_id,
                        resolved,
                    ));
                    let installed = state
                        .source_render
                        .install_probed_measured_face_ref(&measured);
                    if let Some(ticket) = ticket {
                        walk_faces.record_committed(ticket, measured, post_epoch);
                    }
                    (box_type, installed)
                }
            }
        } else {
            let mut resolved = match pre_fetched_overlays {
                Some(window) => self.face_resolver.face_at_pos_with_line_overlays(
                    self.buffer,
                    charpos_0.get(),
                    state.face_scan.next_check_mut(),
                    window,
                ),
                None => {
                    let origin = DisplayOrigin::BufferText { charpos: charpos_0 };
                    self.face_resolver.default_base_face_for_origin(
                        Some(self.buffer),
                        &origin,
                        state.face_scan.next_check_mut(),
                    )
                }
            };
            state.source_render.realize_face_for_display(&mut resolved);
            let face_id = stable_face_id_for_resolved(state.face_ids, &resolved);
            let box_type = resolved.box_type;
            let bound = state.source_render.bind_resolved_face(face_id, &resolved);
            let installed = state.source_render.resolve_and_install_measured_face(
                self.measurement_policy,
                bound,
                self.window_metrics.char_width(),
                self.window_metrics,
            );
            (box_type, installed)
        };
        Self::apply_installed_active_face_to_row(
            state.active_face_state,
            state.row_geometry,
            state.row_extend,
            state.box_face,
            state.x,
            installed,
            resolved_box_type,
        );
        true
    }

    pub(crate) fn source_item_layout_resolution_context(
        self,
    ) -> BufferSourceItemLayoutResolutionContext<'a> {
        BufferSourceItemLayoutResolutionContext::new(
            self.measurement_policy,
            self.default_resolved,
            self.default_face_metrics,
            self.window_metrics,
        )
    }

    pub(crate) fn source_resolve_params(
        self,
        display_host: Option<&'a dyn DisplayHost>,
    ) -> DisplaySourceResolveParams<'a> {
        DisplaySourceResolveParams::new(
            DisplaySourceFaceBasis::new(
                self.face_resolver,
                self.default_face_id,
                self.default_resolved,
                self.default_face_metrics,
            )
            .with_face_realizer(self.face_realizer),
            display_host,
            self.image_scale_environment,
        )
        .with_category_lookup(Some(self.buffer()))
        .with_automatic_composition(self.buffer().layout_string_composition_rules())
    }

    pub(crate) fn string_source_resolve_params<'s>(
        &'s self,
        base: &'s DisplayStringBaseFace,
    ) -> DisplaySourceResolveParams<'s> {
        DisplaySourceResolveParams::new(
            DisplaySourceFaceBasis::new(
                self.face_resolver,
                base.face_id(),
                base.face(),
                self.default_face_metrics,
            )
            .with_face_realizer(self.face_realizer),
            None,
            self.image_scale_environment,
        )
        .with_category_lookup(Some(self.buffer()))
        .with_automatic_composition(self.buffer().layout_string_composition_rules())
    }

    pub(crate) fn install_pending_source_faces<FS: crate::neovm_bridge::FaceServices>(
        self,
        source_render: &mut TextRowSourceRenderState<'_, FS>,
        pending_faces: Vec<PendingDisplaySourceFace>,
    ) {
        // Pending faces include neighbours inspected for box-run boundaries.
        // Installing those resources must not enlarge this row: checkpoints
        // and appended items account for the faces actually used by it.
        for pending in pending_faces {
            let (face_id, resolved) = pending.into_parts();
            source_render.install_pending_resolved_measured_face(
                face_id,
                resolved,
                self.measurement_policy,
                self.window_metrics.char_width(),
                self.window_metrics,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve_at_checkpoint_with_source_state_and_overlays<
        FS: crate::neovm_bridge::FaceServices,
    >(
        &self,
        source_render: &mut TextRowSourceRenderState<'_, FS>,
        face_scan: &mut FaceScanCheckpoint,
        face_ids: &mut FrameFaceAttempt,
        active_face_state: &mut DisplayRowActiveFaceState,
        row_geometry: &mut DisplayRowGeometryState,
        row_extend: &mut DisplayRowExtendState,
        box_face: &mut BoxFaceRowState,
        x: f32,
        charpos: i64,
        pre_fetched_overlays: Option<crate::neovm_bridge::LineOverlayWindow<'_>>,
        walk_faces: Option<&mut WalkMeasuredFaceCache>,
    ) -> bool {
        self.resolve_at_checkpoint_with_overlays(
            &mut BufferSourceFaceResolutionState::new(
                source_render,
                face_scan,
                face_ids,
                active_face_state,
                row_geometry,
                row_extend,
                box_face,
                x,
            ),
            charpos,
            pre_fetched_overlays,
            walk_faces,
        )
    }
}

/// The original buffer source char of a display item plus the active
/// `nobreak-char-display` policy, threaded into face resolution so the nbsp /
/// nobreak-hyphen highlight branch can be keyed on the unsubstituted char.
///
/// GNU `get_next_display_element` reads `Vnobreak_char_display` with the
/// window's buffer current and classifies the raw `it->c`; we mirror that with
/// the original `source_step_char` (not the post-substitution `SourceMappedText`
/// item), so dpvec replacement-string `SourceMappedText` items -- which never
/// carry an nbsp/hyphen source char -- are untouched.
#[derive(Clone, Copy)]
pub(crate) struct DisplaySourceNobreakHint {
    source_char: char,
    nobreak_char_display: NobreakDisplayMode,
}

impl DisplaySourceNobreakHint {
    pub(crate) fn new(source_char: char, nobreak_char_display: NobreakDisplayMode) -> Self {
        Self {
            source_char,
            nobreak_char_display,
        }
    }

    /// The merge face name for a precluster substitute, or `None` when this char
    /// is not highlighted. In either typed highlight mode
    /// (`nobreak-char-display` is t), a non-ASCII space/hyphen paints in
    /// `nobreak-space`/`nobreak-hyphen`; the mode separately records whether
    /// GNU preserves the codepoint or uses its ASCII lookalike.
    /// Independent of that policy, a non-printable char (its `\`+octal escape,
    /// see [`is_escape_glyph_octal`]) paints in `escape-glyph` -- GNU always
    /// merges the escape glyph for these (xdisp.c:8631-8633).
    fn highlight_face_name(self) -> Option<&'static str> {
        if self.nobreak_char_display.highlights() {
            if nonascii_space_p(self.source_char) {
                return Some("nobreak-space");
            }
            if nonascii_hyphen_p(self.source_char) {
                return Some("nobreak-hyphen");
            }
        }
        if is_escape_glyph_octal(self.source_char) {
            return Some("escape-glyph");
        }
        None
    }
}

/// Ordinary items borrow the installed face. Only semantic overlays and
/// height adjustments own another face; boxing that uncommon case keeps
/// the per-glyph result small instead of moving a whole face through an enum.
pub(crate) enum ItemActiveFace<'a> {
    Current(&'a DisplayRowActiveFaceState),
    Adjusted(Box<DisplayRowActiveFaceState>),
}

impl std::ops::Deref for ItemActiveFace<'_> {
    type Target = DisplayRowActiveFaceState;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Current(face) => face,
            Self::Adjusted(face) => face,
        }
    }
}

impl BufferSourceItemLayoutResolutionContext<'_> {
    pub(crate) fn resolve_source_item_layout_for_active_face<
        'face,
        FS: crate::neovm_bridge::FaceServices,
    >(
        &self,
        source_render: &mut TextRowSourceRenderState<'_, FS>,
        face_ids: &mut FrameFaceAttempt,
        row_geometry: &mut DisplayRowGeometryState,
        active_face_state: &'face DisplayRowActiveFaceState,
        item: &mut DisplayItem,
        nobreak_hint: DisplaySourceNobreakHint,
    ) -> ItemActiveFace<'face> {
        item.face =
            RenderFaceRef::FaceId(render_face_ref_id(item.face, active_face_state.face_id()));

        // GNU merges semantic faces after resolving the source face:
        // `escape-glyph` for control notation and `glyphless-char` for every
        // visible glyphless representation.  The item kind owns this closed
        // decision so buffer and Lisp-string pipelines cannot disagree.
        if let Some(overlay) = item.kind.semantic_face_overlay()
            && let Some(merged) = self.merge_named_active_face(
                source_render,
                face_ids,
                row_geometry,
                active_face_state,
                item,
                overlay.face_name(),
            )
        {
            return ItemActiveFace::Adjusted(Box::new(merged));
        }

        // GNU `get_next_display_element` (xdisp.c:8594-8617): in highlight mode
        // (`nobreak-char-display` == t) a non-ASCII space / nobreak hyphen is
        // shown in the `nobreak-space` / `nobreak-hyphen` face MERGED over the
        // surrounding base face. `nobreak-char-ascii-display` decides whether
        // the glyph is the original codepoint or an ASCII lookalike. Unlike a
        // control char, nbsp/hyphen reach here as a plain `TextRun` item (they
        // classify as `Text`), so the branch is keyed on the ORIGINAL source char
        // (threaded via `nobreak_hint`), NOT `item.kind` -- this keeps display
        // table (dpvec) `SourceMappedText` substitutions and normal text
        // untouched. The substitute glyph itself is produced later on the
        // precluster Special path; merging the active face here makes that
        // append pick up the merged face id (mirrors the escape-glyph hook).
        if let Some(face_name) = nobreak_hint.highlight_face_name()
            && let Some(merged) = self.merge_named_active_face(
                source_render,
                face_ids,
                row_geometry,
                active_face_state,
                item,
                face_name,
            )
        {
            return ItemActiveFace::Adjusted(Box::new(merged));
        }

        let Some(factor) = item
            .layout
            .height
            .filter(|factor| factor.is_finite() && *factor > 0.0)
        else {
            return ItemActiveFace::Current(active_face_state);
        };

        item.layout.height = None;
        let Some(resolved) = height_adjusted_face(
            active_face_state.resolved_face(),
            DisplayHeightFaceBasis {
                canonical_face: self.default_resolved,
                base_face: self.default_resolved,
                fallback_metrics: self.default_face_metrics,
            },
            factor,
            source_render.height_face_measurement(),
        ) else {
            return ItemActiveFace::Current(active_face_state);
        };

        let face_id = stable_face_id_for_resolved(face_ids, &resolved);
        item.face = RenderFaceRef::FaceId(face_id);
        let resolved_active_face = {
            let bound = source_render.bind_resolved_face(face_id, &resolved);
            source_render.resolve_and_install_measured_face(
                self.measurement_policy,
                bound,
                self.window_metrics.char_width(),
                self.window_metrics,
            )
        };
        let metrics = resolved_active_face.metrics();
        row_geometry.include_row_extents(metrics.row_height(), metrics.ascent());
        ItemActiveFace::Adjusted(Box::new(resolved_active_face))
    }

    /// Realize the legacy escape/nobreak face merge.
    ///
    /// The no-op rule compares both colour slots.  GNU swaps a merged
    /// foreground into the background when the base face is `:inverse-video`
    /// (`load_face_colors`, src/xfaces.c:1389-1400), and `nobreak-space` can
    /// set `:background` outright (its `min-colors 8` branch), so a
    /// foreground-only comparison would discard a real colour change.
    fn merge_named_active_face<FS: crate::neovm_bridge::FaceServices>(
        &self,
        source_render: &mut TextRowSourceRenderState<'_, FS>,
        face_ids: &mut FrameFaceAttempt,
        row_geometry: &mut DisplayRowGeometryState,
        active_face_state: &DisplayRowActiveFaceState,
        item: &mut DisplayItem,
        face_name: &str,
    ) -> Option<DisplayRowActiveFaceState> {
        let base = active_face_state.resolved_face();
        let merged = source_render.merge_named_face_over(base, face_name);
        if merged.fg == base.fg
            && merged.bg == base.bg
            && merged.use_default_foreground == base.use_default_foreground
            && merged.use_default_background == base.use_default_background
        {
            return None;
        }
        Some(self.install_merged_active_face(source_render, face_ids, row_geometry, item, merged))
    }

    fn install_merged_active_face<FS: crate::neovm_bridge::FaceServices>(
        &self,
        source_render: &mut TextRowSourceRenderState<'_, FS>,
        face_ids: &mut FrameFaceAttempt,
        row_geometry: &mut DisplayRowGeometryState,
        item: &mut DisplayItem,
        merged: ResolvedFace,
    ) -> DisplayRowActiveFaceState {
        let face_id = stable_face_id_for_resolved(face_ids, &merged);
        item.face = RenderFaceRef::FaceId(face_id);
        let resolved_active_face = {
            let bound = source_render.bind_resolved_face(face_id, &merged);
            source_render.resolve_and_install_measured_face(
                self.measurement_policy,
                bound,
                self.window_metrics.char_width(),
                self.window_metrics,
            )
        };
        let metrics = resolved_active_face.metrics();
        row_geometry.include_row_extents(metrics.row_height(), metrics.ascent());
        resolved_active_face
    }
}

pub(crate) struct BufferSourceFaceResolutionState<
    'a,
    'source,
    FS: crate::neovm_bridge::FaceServices = crate::neovm_bridge::FaceResolver,
> {
    source_render: &'a mut TextRowSourceRenderState<'source, FS>,
    face_scan: &'a mut FaceScanCheckpoint,
    face_ids: &'a mut FrameFaceAttempt,
    active_face_state: &'a mut DisplayRowActiveFaceState,
    row_geometry: &'a mut DisplayRowGeometryState,
    row_extend: &'a mut DisplayRowExtendState,
    box_face: &'a mut BoxFaceRowState,
    x: f32,
}

impl<'a, 'source, FS: crate::neovm_bridge::FaceServices>
    BufferSourceFaceResolutionState<'a, 'source, FS>
{
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        source_render: &'a mut TextRowSourceRenderState<'source, FS>,
        face_scan: &'a mut FaceScanCheckpoint,
        face_ids: &'a mut FrameFaceAttempt,
        active_face_state: &'a mut DisplayRowActiveFaceState,
        row_geometry: &'a mut DisplayRowGeometryState,
        row_extend: &'a mut DisplayRowExtendState,
        box_face: &'a mut BoxFaceRowState,
        x: f32,
    ) -> Self {
        Self {
            source_render,
            face_scan,
            face_ids,
            active_face_state,
            row_geometry,
            row_extend,
            box_face,
            x,
        }
    }
}
