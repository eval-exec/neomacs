//! Display-walker chrome row rendering.
//!
//! Mode-line, header-line, tab-line, tab-bar, and minibuffer echo rows share
//! the face realization helpers defined here. The shared row renderer and
//! property harvester live in `display_row`; this module retains the status-line
//! filename because it grew from the older mode-line-only path.
//!
//! History: this module started as a divergent
//! parallel implementation of display-line rendering that did not
//! process display properties and dropped doom-modeline's
//! (space :align-to ...) forms. Steps 3.3' through 3.6 of the
//! display-engine unification plan merged it into the backend
//! trait and renamed the file to reflect its new role.

use super::neovm_bridge::{FaceResolver, LayoutBufferView, ResolvedFace, buffer_local_value};
use super::window_output::{
    ChromeRowOutput, ChromeRowProgress, DisplayProgressSink, TextWindowOutputTarget,
    WindowOutputEmitter,
};
use crate::display_origin::DisplayOrigin;
use crate::display_rendered_row_output_install::install_measured_frame_chrome_display_row;
use crate::display_row::builder::{
    DisplayRowAppendStartPolicy, DisplayTabPolicy, display_row_text_is_empty,
};
pub(crate) use crate::display_row::face_state::DisplayRowFaceRealizer;
use crate::display_row::face_state::DisplayRowMeasurementMode;
use crate::display_row::measured_state::{
    DisplayRowBoundsPolicy, DisplayRowOwner, FrameChromeKind, MeasuredDisplayRow, WindowChromeKind,
};
use crate::display_row::metrics::DisplayRowFallbackMetrics;
pub(crate) use crate::display_row::render_state::DisplayRowOutputProgress;
use crate::display_row::render_state::{DisplayRowRenderIntoRowResult, RenderedDisplayRow};
use crate::display_row::source_state::DisplayRowSourceState;
use crate::display_row::{
    DisplayRowGeometry, DisplayRowLispStringSourceRenderRequest, DisplayRowLispStringSourceRequest,
    DisplayRowRenderExecutor, DisplayRowSourceRenderRequest,
};
use crate::display_source::{DisplayItemSource, PushedLispString};
use crate::display_source_resolver::{
    CategorySymbolPropertyLookup, DisplaySourceFaceScope, RefCellCategoryLookup,
};
use crate::font::frame_fonts::FrameFonts;
use crate::frame_face_arena::FrameFaceAttempt;
use crate::incremental_layout::chrome_memo::{
    CHROME_MEMO_HITS, CHROME_MEMO_VERIFY_MISMATCHES, ChromeMemo, ChromeMemoMode,
    ChromeRowFingerprint, ChromeRowInputs, ChromeSourceBindings, ChromeSourceSpan,
    chrome_memo_mode, chrome_source_projection_mode, encode_symbol_values,
};
use crate::neovm_bridge::LayoutVar;
use crate::output::builder::DisplayOutputBuilder;
use crate::presentation::presented_pointer_map::{
    PointerAppearanceRangeId, PresentedPointerMapBuildError,
};
use crate::string_property_snapshot::StringSourceRootScope;
use crate::types::WindowParams;
use crate::window_layout::{WindowChromeMetrics, WindowLayoutBox};
#[cfg(test)]
use neomacs_display_protocol::FrameGlyphBuffer;
use neomacs_display_protocol::GnuPixelUnit;
use neomacs_display_protocol::face::BoxLineWidth;
#[cfg(test)]
use neomacs_display_protocol::face::BoxType;
use neomacs_display_protocol::frame_chrome::{
    BandRect, ChromeAction, ChromeHitRegion, InteractionId,
};
use neomacs_display_protocol::glyph_matrix::{
    Glyph, GlyphArea, GlyphProvenance, GlyphRow, GlyphStringId, GlyphType, MatrixRow,
    TerminalCharWidths, TextGeometryUnits, TextRowGeometry,
};
use neomacs_display_protocol::types::{Color, FaceId, Rect};
use neomacs_display_protocol::{
    FrameRect, PointerAppearanceId, PointerDrawMode, PointerImageRelief, PresentedPrimitiveKind,
};
use neovm_core::buffer::BufferId;
use neovm_core::display_evaluation::DisplayEvaluationContextExt;
use neovm_core::emacs_core::Context;
use neovm_core::emacs_core::Value;
use neovm_core::emacs_core::eval::DisplayHost;
use neovm_core::emacs_core::image_catalog::ImageScaleEnvironment;
use neovm_core::emacs_core::keymap::{KeymapMarker, MenuItemProperty, is_list_keymap};
use neovm_core::emacs_core::value::{eq_value, list_to_vec};
use neovm_core::emacs_core::xdisp::ModeLineDisplayOutput;
use neovm_core::keyboard::{PresentedMouseArea, PresentedMouseTarget};
use neovm_core::window::DisplayFrameManagerExt;
use neovm_core::window::DisplayRowSnapshot;
use neovm_core::window::{
    ChromeStringGlyph, PresentedWindowChromeArea, PresentedWindowChromeString,
};
use neovm_core::window::{FrameId, WindowId};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use strum::{EnumString, IntoStaticStr};

// Instrumentation: count how many times the mode line is *evaluated* (the
// expensive `format-mode-line` elisp run, ~4.3ms in a Doom config) per
// redisplay. GNU `display_mode_line` lays the mode line out exactly once per
// redisplay, after the window body is laid out (so `%p`/`%l` reflect the final
// window-start); neomacs matches that — the mode line is evaluated once, in the
// chrome render after the body, and its *measured* height (not the face-only
// estimate) is reported as `window-mode-line-height`. This counter proves the
// single-eval invariant: a measure-then-render two-pass approach increments it
// to 2, the single layout keeps it at 1. The counter is thread-local because
// layout runs on the evaluator's thread; `layout_frame_rust` resets it per
// frame.
thread_local! {
    static MODE_LINE_EVAL_COUNT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static HEADER_LINE_EVAL_COUNT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static TAB_LINE_EVAL_COUNT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Reset the per-redisplay mode-line eval counter. Called once at the start of
/// `layout_frame_rust`.
pub fn reset_mode_line_eval_count() {
    MODE_LINE_EVAL_COUNT.with(|count| count.set(0));
    HEADER_LINE_EVAL_COUNT.with(|count| count.set(0));
    TAB_LINE_EVAL_COUNT.with(|count| count.set(0));
}

/// How many times `mode-line-format` has been evaluated for display since the
/// last `reset_mode_line_eval_count`. Used by the single-eval invariant test.
pub fn mode_line_eval_count() -> u32 {
    MODE_LINE_EVAL_COUNT.with(std::cell::Cell::get)
}

/// As [`mode_line_eval_count`], for `header-line-format`. GNU regenerates all
/// three chrome formats together (`display_mode_lines`, xdisp.c:28027+), so a
/// chrome skip must move these counters together with the mode line's.
pub fn header_line_eval_count() -> u32 {
    HEADER_LINE_EVAL_COUNT.with(std::cell::Cell::get)
}

/// As [`mode_line_eval_count`], for `tab-line-format`.
pub fn tab_line_eval_count() -> u32 {
    TAB_LINE_EVAL_COUNT.with(std::cell::Cell::get)
}

/// What one window's chrome generation established this layout.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ChromeGenerationRecord {
    /// The chrome displayed `%c`/`%C`. GNU's `w->column_number_displayed`
    /// (consulted by `mode_line_update_needed`, xdisp.c:13831-13837), kept as
    /// a bare "was it displayed" because P5.2(b) refuses the skip rather than
    /// comparing the value.
    pub(crate) uses_column: bool,
}

// Which windows actually GENERATED chrome this layout lives in the engine's
// `PassRecords`: it is semantic pass output, not per-thread scratch. Two
// consumers at commit time: acknowledging the chrome dirty flag per window (a
// window that skipped must NOT be acknowledged, or its flag is eaten), and
// carrying `uses_column` into the retained matrix so the NEXT frame's skip
// decision can consult it.

fn record_mode_line_eval(kind: WindowChromeKind) {
    match kind {
        WindowChromeKind::ModeLine => {
            MODE_LINE_EVAL_COUNT.with(|count| count.set(count.get() + 1));
        }
        WindowChromeKind::HeaderLine => {
            HEADER_LINE_EVAL_COUNT.with(|count| count.set(count.get() + 1));
        }
        WindowChromeKind::TabLine => {
            TAB_LINE_EVAL_COUNT.with(|count| count.set(count.get() + 1));
        }
    }
}

// Large payload variant; boxing is a perf hint deferred out of the lint gate.
#[allow(clippy::large_enum_variant)]
pub(crate) enum FrameTabBarDisplayRowRender {
    Empty,
    Measured(MeasuredDisplayRow),
}

pub(crate) struct FrameChromeOutputTarget<'a> {
    output_builder: &'a mut DisplayOutputBuilder,
}

impl<'a> FrameChromeOutputTarget<'a> {
    pub(crate) fn from_builder(output_builder: &'a mut DisplayOutputBuilder) -> Self {
        Self { output_builder }
    }

    fn builder(&mut self) -> &mut DisplayOutputBuilder {
        self.output_builder
    }

    fn install_measured_frame_chrome_display_row(&mut self, measured: &MeasuredDisplayRow) {
        install_measured_frame_chrome_display_row(self.builder(), measured);
    }
}

pub(crate) struct ChromeRowRenderServices<'emit, 'face> {
    automatic_composition: Option<neovm_core::emacs_core::composite::AutomaticCompositionRules>,
    font_metrics: FrameFonts<'emit>,
    measurement_mode: DisplayRowMeasurementMode,
    overline_margin: crate::types::OverlineMargin,
    face_resolver: &'face FaceResolver,
    face_ids: &'emit mut FrameFaceAttempt,
    face_realizer: Option<&'emit dyn Fn(&mut ResolvedFace)>,
    category_lookup: Option<&'emit dyn CategorySymbolPropertyLookup>,
    root_scope: StringSourceRootScope,
    /// Cold header/mode-line images recorded for a post-walk size retry.
    pending_sync_images: Option<crate::types::PendingSyncImageQueue>,
}

impl<'emit, 'face> ChromeRowRenderServices<'emit, 'face> {
    /// The unit of the lines of a box. `None` on a terminal, where a box takes
    /// no room.
    fn box_line_unit(&self) -> Option<GnuPixelUnit> {
        match self.measurement_mode {
            DisplayRowMeasurementMode::LogicalCells => None,
            DisplayRowMeasurementMode::ConcreteFont => {
                Some(GnuPixelUnit::on_host(self.font_metrics.as_ref().map_or(
                    neomacs_display_protocol::DeviceScale::ONE,
                    |service| service.device_scale(),
                )))
            }
        }
    }

    /// What the advances of this frame's rows count.
    fn text_geometry_units(&self) -> TextGeometryUnits {
        if self.face_resolver.has_tty_realization() {
            TextGeometryUnits::TerminalCells
        } else {
            TextGeometryUnits::Pixels
        }
    }

    pub(crate) fn with_automatic_composition(
        mut self,
        rules: Option<neovm_core::emacs_core::composite::AutomaticCompositionRules>,
    ) -> Self {
        self.automatic_composition = rules;
        self
    }

    pub(crate) fn with_category_lookup(
        mut self,
        lookup: Option<&'emit dyn CategorySymbolPropertyLookup>,
    ) -> Self {
        self.category_lookup = lookup;
        self
    }

    pub(crate) fn new(
        font_metrics: FrameFonts<'emit>,
        face_resolver: &'face FaceResolver,
        face_ids: &'emit mut FrameFaceAttempt,
        root_scope: StringSourceRootScope,
        overline_margin: crate::types::OverlineMargin,
    ) -> Self {
        Self {
            automatic_composition: None,
            font_metrics,
            measurement_mode: DisplayRowMeasurementMode::from_frame_window_system(
                face_resolver.is_window_system(),
            ),
            overline_margin,
            face_resolver,
            face_ids,
            face_realizer: None,
            category_lookup: None,
            root_scope,
            pending_sync_images: None,
        }
    }

    pub(crate) fn with_pending_sync_images(
        mut self,
        queue: Option<crate::types::PendingSyncImageQueue>,
    ) -> Self {
        self.pending_sync_images = queue;
        self
    }

    pub(crate) fn with_face_realizer(
        mut self,
        realizer: Option<&'emit dyn Fn(&mut ResolvedFace)>,
    ) -> Self {
        self.face_realizer = realizer;
        self
    }

    pub(crate) fn reborrow(&mut self) -> ChromeRowRenderServices<'_, 'face> {
        ChromeRowRenderServices {
            automatic_composition: self.automatic_composition,
            font_metrics: self.font_metrics.reborrow(),
            measurement_mode: self.measurement_mode,
            overline_margin: self.overline_margin,
            face_resolver: self.face_resolver,
            face_ids: self.face_ids,
            face_realizer: self.face_realizer,
            category_lookup: self.category_lookup,
            root_scope: self.root_scope.clone(),
            pending_sync_images: self.pending_sync_images.clone(),
        }
    }

    pub(crate) fn resolve_frame_named_face(&self, name: &str) -> ResolvedFace {
        self.face_resolver.resolve_named_face(name)
    }

    pub(crate) fn face_ids(&mut self) -> &mut FrameFaceAttempt {
        self.face_ids
    }

    fn intrinsic_metrics_for_face(
        &mut self,
        face: &ResolvedFace,
        fallback: DisplayRowFallbackMetrics,
    ) -> DisplayRowFallbackMetrics {
        if !self.measurement_mode.uses_concrete_font_geometry() {
            return fallback;
        }
        DisplayRowFaceRealizer::new(self.font_metrics.reborrow()).row_metrics_for_face(
            face,
            fallback,
            self.overline_margin,
            self.measurement_mode,
        )
    }

    fn render_lisp_string_source_request(
        &mut self,
        request: DisplayRowLispStringSourceRenderRequest<'_>,
        display_host: Option<&dyn DisplayHost>,
    ) -> Option<RenderedDisplayRow> {
        let mut render_executor = DisplayRowRenderExecutor::new(
            self.font_metrics.reborrow(),
            self.measurement_mode,
            self.overline_margin,
            self.face_resolver,
            display_host,
            &mut *self.face_ids,
            self.root_scope.clone(),
        )
        .with_face_realizer(self.face_realizer)
        .with_category_lookup(self.category_lookup)
        .with_automatic_composition(self.automatic_composition)
        .with_pending_sync_images(self.pending_sync_images.as_ref());
        render_executor.render_lisp_string_source_request(request)
    }

    pub(crate) fn render_item_source_fragment_into_row(
        &mut self,
        request: DisplayRowSourceRenderRequest<'_>,
        row: &mut GlyphRow,
        source: &mut impl DisplayItemSource,
        source_state: &mut DisplayRowSourceState,
    ) -> Option<DisplayRowRenderIntoRowResult> {
        let mut render_executor = DisplayRowRenderExecutor::new(
            self.font_metrics.reborrow(),
            self.measurement_mode,
            self.overline_margin,
            self.face_resolver,
            None,
            &mut *self.face_ids,
            self.root_scope.clone(),
        )
        .with_face_realizer(self.face_realizer);
        render_executor.render_item_source_fragment_into_row(request, row, source, source_state)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_item_source_fragment_from_glyph_row_columns(
        &mut self,
        row: &mut GlyphRow,
        source: &mut impl DisplayItemSource,
        source_state: &mut DisplayRowSourceState,
        matrix_cols: usize,
        char_width: f32,
        face_id: FaceId,
        base_face: &ResolvedFace,
        start_col: usize,
        max_col: usize,
        area: GlyphArea,
    ) -> Option<DisplayRowRenderIntoRowResult> {
        // An in-place fragment extends the semantic row it was given.  Derive
        // the role here instead of accepting an independent value so callers
        // cannot accidentally turn mode/header/tab rows into text rows while
        // installing a decoration such as a terminal right border.
        let role = row.role;
        let request = crate::display_row::DisplayRowSourceFragmentFrame::from_glyph_row_columns(
            row,
            matrix_cols,
            char_width,
            role,
            face_id,
            base_face,
        )
        .render_request_from_column_for_area(start_col, max_col, area);
        self.render_item_source_fragment_into_row(request, row, source, source_state)
    }
}

pub(crate) struct FrameTabBarDisplayRowRequest<'face> {
    pub(crate) row_index: u32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) metrics: DisplayRowFallbackMetrics,
    pub(crate) base_face: &'face ResolvedFace,
    pub(crate) text: Value,
    pub(crate) face_scope: DisplaySourceFaceScope,
    pub(crate) image_scale_environment: ImageScaleEnvironment,
}

impl<'face> FrameTabBarDisplayRowRequest<'face> {
    fn lisp_string_row_request(&self) -> DisplayRowLispStringSourceRequest<'face> {
        DisplayRowLispStringSourceRequest::new(
            DisplayRowGeometry::new(
                self.y,
                self.width,
                self.metrics.row_height(),
                self.metrics.char_width(),
                self.metrics.ascent(),
                DisplayTabPolicy::every(8),
            ),
            DisplayOrigin::TabBar,
            self.base_face,
            self.text,
            self.face_scope,
        )
        .with_image_scale_environment(self.image_scale_environment)
    }

    fn lisp_string_source_request(
        &self,
        face_ids: &mut FrameFaceAttempt,
    ) -> DisplayRowLispStringSourceRenderRequest<'face> {
        self.lisp_string_row_request().into_render_request(face_ids)
    }

    fn bounds(&self) -> Rect {
        Rect::new(0.0, self.y, self.width, self.height)
    }

    pub(crate) fn render(
        self,
        state: &mut FrameTabBarDisplayRowRenderState<'_, '_, 'face>,
    ) -> Option<FrameTabBarDisplayRowRender> {
        let rendered = self
            .into_chrome_render_request(state.render_services.face_ids())
            .render_row(&mut state.render_services, state.display_host)?;
        if rendered.text_is_empty() {
            return Some(FrameTabBarDisplayRowRender::Empty);
        }
        let measured = rendered.measure();
        state
            .output
            .install_measured_frame_chrome_display_row(&measured);
        Some(FrameTabBarDisplayRowRender::Measured(measured))
    }

    fn into_chrome_render_request(
        self,
        face_ids: &mut FrameFaceAttempt,
    ) -> ChromeDisplayRowRenderRequest<'face> {
        let render_request = self.lisp_string_source_request(face_ids);
        ChromeDisplayRowRenderRequest {
            plan: ChromeDisplayRowPlan::FrameTabBar {
                right_edge: ChromeRowRightEdge::base_face(
                    render_request.base_face_id(),
                    self.base_face,
                    self.metrics,
                ),
            },
            display_row_index: self.row_index,
            bounds: self.bounds(),
            render_request,
        }
    }
}

pub(crate) struct FrameTabBarDisplayRowRenderState<'emit, 'output, 'face> {
    output: FrameChromeOutputTarget<'emit>,
    render_services: ChromeRowRenderServices<'emit, 'face>,
    display_host: Option<&'emit dyn DisplayHost>,
    _output: std::marker::PhantomData<&'output mut ()>,
}

impl<'emit, 'output, 'face> FrameTabBarDisplayRowRenderState<'emit, 'output, 'face> {
    pub(crate) fn new(
        output: FrameChromeOutputTarget<'emit>,
        render_services: ChromeRowRenderServices<'emit, 'face>,
        display_host: Option<&'emit dyn DisplayHost>,
    ) -> Self {
        Self {
            output,
            render_services,
            display_host,
            _output: std::marker::PhantomData,
        }
    }
}

pub(crate) struct WindowChromeDisplayRowRequest<'face> {
    pub(crate) window_id: u64,
    pub(crate) kind: WindowChromeKind,
    pub(crate) selected: bool,
    pub(crate) display_row_index: usize,
    pub(crate) output: ChromeRowOutput,
    pub(crate) bounds: Rect,
    pub(crate) text_area_left_px: f32,
    pub(crate) metrics: DisplayRowFallbackMetrics,
    pub(crate) tab_policy: DisplayTabPolicy,
    pub(crate) base_face: &'face ResolvedFace,
    pub(crate) symbol_values: std::collections::HashMap<String, Value>,
    pub(crate) formatted: ModeLineDisplayOutput,
    pub(crate) face_scope: DisplaySourceFaceScope,
    pub(crate) image_scale_environment: ImageScaleEnvironment,
    pub(crate) tty_glyphless_char_display: crate::neovm_bridge::TtyGlyphlessCharDisplay,
}

pub(crate) struct WindowChromeRowsRenderRequest<'face, 'params> {
    pub(crate) params: &'params WindowParams,
    pub(crate) layout_box: WindowLayoutBox,
    pub(crate) tab_line_face: Option<&'face ResolvedFace>,
    pub(crate) header_line_face: Option<&'face ResolvedFace>,
    pub(crate) mode_line_face: Option<&'face ResolvedFace>,
    pub(crate) tab_line_height: f32,
    pub(crate) header_line_height: f32,
    pub(crate) mode_line_height: f32,
    pub(crate) mode_line_display_row: usize,
    pub(crate) reserve_right_border_col: bool,
    pub(crate) metrics: DisplayRowFallbackMetrics,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WindowChromeTargetColumns {
    width: f32,
    char_width: f32,
    reserve_right_border_col: bool,
}

impl WindowChromeTargetColumns {
    pub(crate) fn new(width: f32, char_width: f32, reserve_right_border_col: bool) -> Self {
        Self {
            width,
            char_width,
            reserve_right_border_col,
        }
    }

    pub(crate) fn columns(self) -> usize {
        ((self.width / self.char_width.max(1.0)).round().max(1.0) as usize)
            .saturating_sub(usize::from(self.reserve_right_border_col))
            .max(1)
    }
}

pub(crate) struct WindowChromeRowsPlan {
    tab_line_face: Option<ResolvedFace>,
    header_line_face: Option<ResolvedFace>,
    mode_line_face: Option<ResolvedFace>,
    tab_line_height: f32,
    header_line_height: f32,
    mode_line_height: f32,
}

impl WindowChromeRowsPlan {
    pub(crate) fn new<B: LayoutBufferView>(
        params: &WindowParams,
        buffer: &B,
        face_resolver: &FaceResolver,
    ) -> Self {
        let mut next_check = buffer.layout_point_max_char_pos().get();
        let mode_line_face = (params.mode_line_height > 0.0).then(|| {
            face_resolver.default_base_face_for_origin(
                Some(buffer),
                &DisplayOrigin::ModeLine {
                    selected: params.mode_line_active,
                },
                &mut next_check,
            )
        });
        let header_line_face = (params.header_line_height > 0.0).then(|| {
            face_resolver.default_base_face_for_origin(
                Some(buffer),
                &DisplayOrigin::HeaderLine {
                    selected: params.mode_line_active,
                },
                &mut next_check,
            )
        });
        let tab_line_face = (params.tab_line_height > 0.0).then(|| {
            face_resolver.resolve_buffer_tab_line_face(
                buffer,
                crate::display_face_policy::TabLineFaceRole::from(params.mode_line_active),
            )
        });

        // `WindowParams` carries the frame attempt's canonical assumed
        // metrics: retained measured heights when known, otherwise the
        // bridge's face estimate.  Do not independently re-estimate here;
        // body allocation and chrome shaping must begin from one authority.
        let mode_line_height = mode_line_face
            .as_ref()
            .map_or(0.0, |_| params.mode_line_height.max(0.0));
        let header_line_height = header_line_face
            .as_ref()
            .map_or(0.0, |_| params.header_line_height.max(0.0));
        let tab_line_height = tab_line_face
            .as_ref()
            .map_or(0.0, |_| params.tab_line_height.max(0.0));

        Self {
            tab_line_face,
            header_line_face,
            mode_line_face,
            tab_line_height,
            header_line_height,
            mode_line_height,
        }
    }

    pub(crate) fn render_request<'face, 'params>(
        &'face self,
        params: &'params WindowParams,
        layout_box: WindowLayoutBox,
        mode_line_display_row: usize,
        reserve_right_border_col: bool,
        metrics: DisplayRowFallbackMetrics,
    ) -> WindowChromeRowsRenderRequest<'face, 'params> {
        WindowChromeRowsRenderRequest {
            params,
            layout_box,
            tab_line_face: self.tab_line_face.as_ref(),
            header_line_face: self.header_line_face.as_ref(),
            mode_line_face: self.mode_line_face.as_ref(),
            tab_line_height: self.tab_line_height,
            header_line_height: self.header_line_height,
            mode_line_height: self.mode_line_height,
            mode_line_display_row,
            reserve_right_border_col,
            metrics,
        }
    }
}

impl<'face, 'params> WindowChromeRowsRenderRequest<'face, 'params> {
    fn target_columns(&self) -> WindowChromeTargetColumns {
        let regions = self.layout_box.regions();
        let chrome_width = regions
            .mode_line
            .or(regions.header_line)
            .or(regions.tab_line)
            .map_or(regions.outer.width, |bounds| bounds.width);
        WindowChromeTargetColumns::new(
            chrome_width,
            self.metrics.char_width(),
            self.reserve_right_border_col,
        )
    }

    fn target_cols(&self) -> usize {
        self.target_columns().columns()
    }

    /// Evaluate each chrome row's `*-format` ONCE (after the body, so `%p`/`%l`
    /// reflect the final window-start) and install the built rows. Returns the
    /// *measured* row heights — GNU `display_mode_line` returns the laid-out
    /// row's `glyph_row->height`, which becomes `w->mode_line_height`. The
    /// caller reports these as `window-mode-line-height` etc. and uses them to
    /// place the rows below. A tall `display` element (doom-modeline's bar)
    /// therefore grows the reported height past the face-only estimate, instead
    /// of being clamped to it. The text-area geometry was already reserved from
    /// the face estimate (GNU `estimate_mode_line_height`); the mode line is
    /// pinned to the window bottom, so the measured height is taken from there.
    pub(crate) fn render(
        self,
        state: &mut WindowChromeRowsRenderState<'_, '_, 'face>,
    ) -> WindowChromeRowsRenderOutcome {
        let row_order = if state.render_services.face_resolver.has_tty_realization() {
            [
                WindowChromeKind::ModeLine,
                WindowChromeKind::TabLine,
                WindowChromeKind::HeaderLine,
            ]
        } else {
            [
                WindowChromeKind::TabLine,
                WindowChromeKind::HeaderLine,
                WindowChromeKind::ModeLine,
            ]
        };
        let window_id = self.params.window_id;
        let has_no_chrome = self.params.tab_line_height <= 0.0
            && self.params.header_line_height <= 0.0
            && self.params.mode_line_height <= 0.0;
        let outcome = self.render_in_order(state, &row_order);
        // When a non-skipped window has all chrome formats inactive, none of
        // the format evaluators above ran, yet GNU `mark_window_display_accurate`
        // (`src/xdisp.c:18013-18024, 18371`) unconditionally clears
        // `w->update_mode_line` for every displayed leaf at commit — including
        // swallowing a mid-pass `(force-mode-line-update t)` raised by a later
        // sibling's `:eval`, matching the chrome-bearing path (`engine.rs:6112`).
        if has_no_chrome && matches!(outcome, WindowChromeRowsRenderOutcome::Rendered { .. }) {
            state
                .pass_records
                .record_zero_chrome_acknowledged(window_id);
        }
        outcome
    }

    /// GNU pos_visible_p measures mode, tab, header before start_display,
    /// including on graphic frames (xdisp.c:1732-1770).
    pub(crate) fn measure_position(
        self,
        state: &mut WindowChromeRowsRenderState<'_, '_, 'face>,
    ) -> WindowChromeRowsRenderOutcome {
        self.render_in_order(
            state,
            &[
                WindowChromeKind::ModeLine,
                WindowChromeKind::TabLine,
                WindowChromeKind::HeaderLine,
            ],
        )
    }

    fn render_in_order(
        self,
        state: &mut WindowChromeRowsRenderState<'_, '_, 'face>,
        row_order: &[WindowChromeKind],
    ) -> WindowChromeRowsRenderOutcome {
        let params = self.params;
        let source = WindowChromeSourceIdentity::new(params.window_id, params.buffer_id);
        let regions = self.layout_box.regions();
        let chrome_width = regions
            .mode_line
            .or(regions.header_line)
            .or(regions.tab_line)
            .map_or(regions.outer.width, |bounds| bounds.width);
        let mut status_line_symbol_values = std::collections::HashMap::new();
        let tty_glyphless_char_display = state
            .evaluator
            .buffer_manager()
            .get(BufferId(params.buffer_id))
            .map(crate::neovm_bridge::TtyGlyphlessCharDisplay::capture)
            .unwrap_or_default();
        if let Some(value) = state
            .evaluator
            .buffer_manager()
            .get(BufferId(params.buffer_id))
            .and_then(|buffer| {
                buffer.buffer_local_value_id(
                    neovm_core::emacs_core::intern::WellKnown::HeaderLineIndentWidth.id(),
                )
            })
        {
            status_line_symbol_values.insert("header-line-indent-width".to_string(), value);
        }
        let chrome_tab_policy = DisplayTabPolicy::from_origin_and_tab_width(0.0, params.tab_width);
        let text_area_left_px = (params.text_bounds.x - params.bounds.x).max(0.0);
        let target_cols = self.target_cols();
        let mut measured = WindowChromeMetrics {
            tab_line_height: self.tab_line_height,
            header_line_height: self.header_line_height,
            mode_line_height: self.mode_line_height,
        };

        // GNU display_mode_lines realizes used row faces in mode, tab, header
        // order (xdisp.c:28085-28122). Rendering at those actual row boundaries
        // preserves advice order without demanding any speculative faces.
        // Preserve the ownership transfer to the last visible row. Earlier
        // rows need copies; the final row consumes the shared inputs directly.
        let final_row = row_order.iter().rev().copied().find(|kind| match kind {
            WindowChromeKind::TabLine => params.tab_line_height > 0.0,
            WindowChromeKind::HeaderLine => params.header_line_height > 0.0,
            WindowChromeKind::ModeLine => params.mode_line_height > 0.0,
        });
        let mut shared_row_inputs = Some((chrome_tab_policy, status_line_symbol_values));
        let mut inputs_for_row = |kind| {
            if final_row == Some(kind) {
                shared_row_inputs.take().expect("final chrome row inputs")
            } else {
                shared_row_inputs
                    .as_ref()
                    .expect("remaining chrome row inputs")
                    .clone()
            }
        };
        for &kind in row_order {
            if kind == WindowChromeKind::TabLine && params.tab_line_height > 0.0 {
                let (chrome_tab_policy, status_line_symbol_values) = inputs_for_row(kind);
                let tab_line_y = regions.tab_line.map_or(regions.outer.y, |bounds| bounds.y);
                let tab_line_text = state.format_chrome_row_output(
                    WindowChromeKind::TabLine,
                    params.window_id,
                    params.buffer_id,
                    target_cols,
                );
                if state.evaluator.has_mode_line_display_flow() {
                    return WindowChromeRowsRenderOutcome::SourceInvalidated;
                }
                let Some(face_scope) = state.face_scope_for_source(source) else {
                    return WindowChromeRowsRenderOutcome::SourceInvalidated;
                };
                if let Some(height) = state.render_display_row(
                    WindowChromeDisplayRowRequest {
                        window_id: params.window_id as u64,
                        kind: WindowChromeKind::TabLine,
                        selected: if state.render_services.face_resolver.has_tty_realization() {
                            params.mode_line_active
                        } else {
                            params.selected
                        },
                        display_row_index: 0,
                        output: ChromeRowOutput::new(0, tab_line_y),
                        bounds: Rect::new(
                            regions.outer.x,
                            tab_line_y,
                            chrome_width,
                            self.tab_line_height,
                        ),
                        text_area_left_px,
                        metrics: self.metrics,
                        tab_policy: chrome_tab_policy,
                        base_face: self
                            .tab_line_face
                            .expect("tab-line face should exist when tab-line height is positive"),
                        symbol_values: status_line_symbol_values,
                        formatted: tab_line_text,
                        face_scope,
                        image_scale_environment: params.image_scale_environment,
                        tty_glyphless_char_display,
                    },
                    ChromeRowVerticalAnchor::Top,
                ) {
                    measured.tab_line_height = height;
                }
            }

            if kind == WindowChromeKind::HeaderLine && params.header_line_height > 0.0 {
                let (chrome_tab_policy, status_line_symbol_values) = inputs_for_row(kind);
                // The header line sits directly below the (measured) tab line,
                // except during ExhaustionSnapshot where retries are impossible
                // and rows must remain inside their reserved semantic regions.
                let header_line_y = if state.eval_mode.is_exhaustion_snapshot() {
                    regions
                        .header_line
                        .map_or(regions.outer.y + measured.tab_line_height, |bounds| {
                            bounds.y
                        })
                } else {
                    regions.outer.y + measured.tab_line_height
                };
                let header_line_text = state.format_chrome_row_output(
                    WindowChromeKind::HeaderLine,
                    params.window_id,
                    params.buffer_id,
                    target_cols,
                );
                if state.evaluator.has_mode_line_display_flow() {
                    return WindowChromeRowsRenderOutcome::SourceInvalidated;
                }
                let Some(face_scope) = state.face_scope_for_source(source) else {
                    return WindowChromeRowsRenderOutcome::SourceInvalidated;
                };
                if let Some(height) = state.render_display_row(
                    WindowChromeDisplayRowRequest {
                        window_id: params.window_id as u64,
                        kind: WindowChromeKind::HeaderLine,
                        selected: params.mode_line_active,
                        display_row_index: usize::from(self.tab_line_height > 0.0),
                        output: ChromeRowOutput::new(
                            i64::from(self.tab_line_height > 0.0),
                            header_line_y,
                        ),
                        bounds: Rect::new(
                            regions.outer.x,
                            header_line_y,
                            chrome_width,
                            self.header_line_height,
                        ),
                        text_area_left_px,
                        metrics: self.metrics,
                        tab_policy: chrome_tab_policy,
                        base_face: self.header_line_face.expect(
                            "header-line face should exist when header-line height is positive",
                        ),
                        symbol_values: status_line_symbol_values,
                        formatted: header_line_text,
                        face_scope,
                        image_scale_environment: params.image_scale_environment,
                        tty_glyphless_char_display,
                    },
                    ChromeRowVerticalAnchor::Top,
                ) {
                    measured.header_line_height = height;
                }
            }

            if kind == WindowChromeKind::ModeLine && params.mode_line_height > 0.0 {
                // `measurement_pixels` walks use a growing body row grid whose
                // count may exceed `display_text_rows`; they must stay
                // synchronous-only (`PreserveReservedMetrics`) and never emit
                // a mode-line row against `mode_line_display_row`. Assert before
                // evaluating mode-line Lisp so any invariant violation fires
                // without side effects.
                debug_assert!(
                    params.measurement_pixels.is_none(),
                    "measurement_pixels walks must stay synchronous-only and emit no mode-line row"
                );
                let (chrome_tab_policy, status_line_symbol_values) = inputs_for_row(kind);
                let window_bottom = regions
                    .bottom_divider
                    .map_or(regions.outer.y + regions.outer.height, |bounds| bounds.y);
                // Provisional Y from the face estimate; `render_and_apply` re-pins
                // the row to `window_bottom − measured_height` once it knows the
                // real height.
                let mode_line_y = window_bottom - self.mode_line_height;
                let mode_line_text = {
                    let result = state.format_chrome_row_output(
                        WindowChromeKind::ModeLine,
                        params.window_id,
                        params.buffer_id,
                        target_cols,
                    );
                    tracing::debug!(
                        "mode-line eval result: {:?} (len={})",
                        result
                            .value()
                            .as_utf8_str()
                            .map(|s| &s[..s.floor_char_boundary(120)])
                            .unwrap_or(""),
                        result.value().as_utf8_str().map(str::len).unwrap_or(0)
                    );
                    result
                };
                if state.evaluator.has_mode_line_display_flow() {
                    return WindowChromeRowsRenderOutcome::SourceInvalidated;
                }
                let Some(face_scope) = state.face_scope_for_source(source) else {
                    return WindowChromeRowsRenderOutcome::SourceInvalidated;
                };
                if let Some(height) = state.render_display_row(
                    WindowChromeDisplayRowRequest {
                        window_id: params.window_id as u64,
                        kind: WindowChromeKind::ModeLine,
                        selected: params.mode_line_active,
                        display_row_index: self.mode_line_display_row,
                        output: ChromeRowOutput::new(
                            self.mode_line_display_row as i64,
                            mode_line_y,
                        ),
                        bounds: Rect::new(
                            regions.outer.x,
                            mode_line_y,
                            chrome_width,
                            self.mode_line_height,
                        ),
                        text_area_left_px,
                        metrics: self.metrics,
                        tab_policy: chrome_tab_policy,
                        base_face: self.mode_line_face.expect(
                            "mode-line face should exist when mode-line height is positive",
                        ),
                        symbol_values: status_line_symbol_values,
                        formatted: mode_line_text,
                        face_scope,
                        image_scale_environment: params.image_scale_environment,
                        tty_glyphless_char_display,
                    },
                    ChromeRowVerticalAnchor::Bottom(window_bottom),
                ) {
                    measured.mode_line_height = height;
                }
            }
        }

        WindowChromeRowsRenderOutcome::Rendered {
            metrics: measured,
            lisp_admission: if final_row.is_none() || state.eval_mode.is_exhaustion_snapshot() {
                crate::attempt_freshness::LayoutLispAdmission::NativeOnly
            } else {
                crate::attempt_freshness::LayoutLispAdmission::MayHaveEntered
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowChromeSourceIdentity {
    window_id: WindowId,
    buffer_id: BufferId,
}

impl WindowChromeSourceIdentity {
    fn new(window_id: i64, buffer_id: u64) -> Self {
        Self {
            window_id: WindowId(window_id as u64),
            buffer_id: BufferId(buffer_id),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum WindowChromeRowsRenderOutcome {
    Rendered {
        metrics: WindowChromeMetrics,
        lisp_admission: crate::attempt_freshness::LayoutLispAdmission,
    },
    /// A chrome `:eval` deleted the window, killed its buffer, or retargeted
    /// the window. The containing frame transaction must discard every row
    /// produced from the stale source projection and recollect live inputs.
    SourceInvalidated,
}

struct ChromeDisplayRowRenderRequest<'face> {
    plan: ChromeDisplayRowPlan,
    display_row_index: u32,
    bounds: Rect,
    render_request: DisplayRowLispStringSourceRenderRequest<'face>,
}

struct ChromeDisplayRowRenderedRequest {
    box_line_unit: Option<GnuPixelUnit>,
    plan: ChromeDisplayRowPlan,
    display_row_index: u32,
    bounds: Rect,
    rendered: RenderedDisplayRow,
}

/// Couples a chrome row's semantic owner to the measurement and right-edge
/// completion rules that belong to that owner.
///
/// GNU completes both window chrome (`display_mode_line`) and frame tab bars
/// (`display_tab_bar` / `display_tab_bar_line`) with an owner-selected face.
/// Keeping those facts in one exhaustive plan prevents a new chrome owner
/// from silently selecting an intrinsic-width row or the wrong owner's face.
#[derive(Clone, Copy, Debug, PartialEq)]
enum ChromeDisplayRowPlan {
    WindowChrome {
        window_id: u64,
        kind: WindowChromeKind,
        right_edge: ChromeRowRightEdge,
    },
    FrameTabBar {
        right_edge: ChromeRowRightEdge,
    },
}

impl ChromeDisplayRowPlan {
    fn owner(self) -> DisplayRowOwner {
        match self {
            Self::WindowChrome {
                window_id, kind, ..
            } => DisplayRowOwner::WindowChrome { window_id, kind },
            Self::FrameTabBar { .. } => DisplayRowOwner::FrameChrome {
                kind: FrameChromeKind::TabBar,
            },
        }
    }

    fn bounds_policy(self) -> DisplayRowBoundsPolicy {
        match self {
            Self::WindowChrome { .. } => DisplayRowBoundsPolicy::MeasureIntrinsic,
            Self::FrameTabBar { .. } => DisplayRowBoundsPolicy::MeasureContent,
        }
    }

    fn complete(self, measured: &mut MeasuredDisplayRow, box_line_unit: Option<GnuPixelUnit>) {
        let right_edge = match self {
            Self::WindowChrome { right_edge, .. } | Self::FrameTabBar { right_edge } => right_edge,
        };
        measured.fill_trailing_background(
            right_edge.face_id,
            right_edge
                .box_line_width
                .zip(box_line_unit)
                .map(|(line_width, unit)| line_width.logical_geometry(unit)),
            right_edge.metrics,
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ChromeRowRightEdge {
    face_id: FaceId,
    /// The lines of the box of this face, if it has one.
    box_line_width: Option<BoxLineWidth>,
    /// The size of a space in this face.
    metrics: DisplayRowFallbackMetrics,
}

impl ChromeRowRightEdge {
    fn base_face(face_id: FaceId, face: &ResolvedFace, metrics: DisplayRowFallbackMetrics) -> Self {
        Self {
            face_id,
            box_line_width: (face.box_type > 0).then_some(face.box_line_width),
            metrics,
        }
    }
}

impl<'face> ChromeDisplayRowRenderRequest<'face> {
    fn render_row(
        self,
        render_services: &mut ChromeRowRenderServices<'_, '_>,
        display_host: Option<&dyn DisplayHost>,
    ) -> Option<ChromeDisplayRowRenderedRequest> {
        let rendered =
            render_services.render_lisp_string_source_request(self.render_request, display_host)?;
        Some(ChromeDisplayRowRenderedRequest {
            box_line_unit: render_services.box_line_unit(),
            plan: self.plan,
            display_row_index: self.display_row_index,
            bounds: self.bounds,
            rendered,
        })
    }
}

impl ChromeDisplayRowRenderedRequest {
    fn text_is_empty(&self) -> bool {
        display_row_text_is_empty(self.rendered.row())
    }

    fn measure(self) -> MeasuredDisplayRow {
        let mut measured = MeasuredDisplayRow::new(
            self.plan.owner(),
            self.display_row_index,
            self.bounds,
            self.rendered,
            self.plan.bounds_policy(),
        );
        self.plan.complete(&mut measured, self.box_line_unit);
        measured
    }
}

struct WindowChromeDisplayRowRenderRequest<'face> {
    output: ChromeRowOutput,
    row: ChromeDisplayRowRenderRequest<'face>,
    chrome_strings: WindowChromeStringSources,
    char_width: f32,
}

/// Joins formatter-owned Lisp sources to protocol-safe string ids for one
/// chrome row. Every glyph is remapped to the Lisp string that GNU's
/// `glyph->object` has: the element of the format it comes from, or the string
/// a `display` property showed instead.
struct WindowChromeStringSources {
    area: PresentedWindowChromeArea,
    presented: Vec<PresentedWindowChromeString>,
    spans: Vec<ChromeSourceSpan>,
    /// The row's number of a string that a `display` property showed, and the
    /// number that string has in `presented`.
    pushed: Vec<(GlyphStringId, GlyphStringId)>,
}

impl WindowChromeStringSources {
    fn with_bindings(
        area: PresentedWindowChromeArea,
        formatted: &ModeLineDisplayOutput,
        evaluator: &Context,
        bindings: Option<ChromeSourceBindings>,
    ) -> Result<Self, neovm_core::tagged::transport::SharedRootError> {
        match bindings {
            Some(bindings) => {
                let (presented, spans) = bindings.into_rooted(area, evaluator)?;
                Ok(Self {
                    area,
                    presented,
                    spans,
                    pushed: Vec::new(),
                })
            }
            None => Self::new(area, formatted, evaluator),
        }
    }

    fn new(
        area: PresentedWindowChromeArea,
        formatted: &ModeLineDisplayOutput,
        evaluator: &Context,
    ) -> Result<Self, neovm_core::tagged::transport::SharedRootError> {
        let root_id = crate::display_row::root_lisp_string_id();
        let root_value = formatted.value();
        let mut values = vec![root_value];
        let mut string_ids = vec![root_id];
        let mut source_ids: Vec<(Value, GlyphStringId)> = Vec::new();
        let mut spans = Vec::with_capacity(formatted.source_spans().len());

        for span in formatted.source_spans().iter().copied() {
            let source = span.source();
            let string_id = if eq_value(&source, &root_value) {
                root_id
            } else if let Some((_, id)) = source_ids
                .iter()
                .find(|(value, _)| eq_value(value, &source))
            {
                *id
            } else {
                let id = GlyphStringId::new(source_ids.len().saturating_add(2) as u64);
                source_ids.push((source, id));
                values.push(source);
                string_ids.push(id);
                id
            };
            spans.push(ChromeSourceSpan::new(
                span.output_start(),
                span.output_end(),
                span.source_start(),
                span.mapping(),
                string_id,
            ));
        }

        // SAFETY: these formatter objects belong to `evaluator`'s installed
        // mutator. The row-render entry scratch-roots the flattened string
        // and source sidecar across Lisp callbacks. Vector allocation invokes
        // no Lisp or collection; its private lease is installed before those
        // scratch roots are restored. Context collections trace shared roots.
        let roots = unsafe { evaluator.share_values(&values) }?;
        let presented = string_ids
            .into_iter()
            .zip(roots)
            .map(|(id, root)| PresentedWindowChromeString::new(area, id, root))
            .collect();
        Ok(Self {
            area,
            presented,
            spans,
            pushed: Vec::new(),
        })
    }

    /// Add the strings the row showed for `display` properties.
    ///
    /// The row and the formatter number their strings independently, so each
    /// gets the next free number here.
    fn with_pushed_strings(
        mut self,
        pushed: &[PushedLispString],
        evaluator: &Context,
    ) -> Result<Self, neovm_core::tagged::transport::SharedRootError> {
        if pushed.is_empty() {
            return Ok(self);
        }
        let values: Vec<Value> = pushed.iter().map(|string| string.value).collect();
        // SAFETY: each `PushedLispString` keeps its value rooted on the
        // evaluator that rendered the row, and PUSHED is borrowed here.
        let roots = unsafe { evaluator.share_values(&values) }?;
        let last = self.presented.iter().map(|string| string.string_id().get());
        let mut next = last.max().unwrap_or_default();
        for (string, root) in pushed.iter().zip(roots) {
            next += 1;
            let id = GlyphStringId::new(next);
            self.pushed.push((string.source_id, id));
            self.presented
                .push(PresentedWindowChromeString::new(self.area, id, root));
        }
        Ok(self)
    }

    /// The strings with the glyphs that the finished ROW shows them by.
    ///
    /// GNU's `mode_line_string` looks for the string in the row itself, so
    /// this reads the installed row: its glyphs are in visual order and name
    /// their own strings.
    fn placed_on(
        self,
        row: &GlyphRow,
        units: TextGeometryUnits,
        char_width: f32,
    ) -> Vec<PresentedWindowChromeString> {
        let mut glyphs: rustc_hash::FxHashMap<GlyphStringId, Vec<ChromeStringGlyph>> =
            rustc_hash::FxHashMap::default();
        TextRowGeometry::new_with_units(
            row,
            Rect::ZERO,
            char_width,
            units,
            TerminalCharWidths::new(neovm_core::encoding::char_width),
        )
        .for_each_glyph(|placed| {
            let GlyphProvenance::Str { source, index } = placed.glyph.provenance else {
                return;
            };
            let (Some(source), Ok(charpos), Ok(col)) = (
                row.string_source(source),
                u32::try_from(index),
                i64::try_from(placed.index),
            ) else {
                return;
            };
            let x = placed.x.round() as i64;
            glyphs
                .entry(source.string())
                .or_default()
                .push(ChromeStringGlyph {
                    col,
                    x,
                    width: (placed.x + placed.width).round() as i64 - x,
                    charpos,
                });
        });
        // The formatted string is the format's own output, which GNU never
        // builds. Its glyphs without a source, such as padding, have no object.
        let formatted = crate::display_row::root_lisp_string_id();
        let is_source = self.spans.iter().any(|span| span.string_id() == formatted);
        self.presented
            .into_iter()
            .filter(|string| is_source || string.string_id() != formatted)
            .map(|string| match glyphs.remove(&string.string_id()) {
                Some(glyphs) => string.with_glyphs(glyphs),
                None => string,
            })
            .collect()
    }

    /// The string, and the character of it, behind character INDEX of the
    /// row's own string STRING.
    fn source_position(
        &self,
        string: GlyphStringId,
        index: usize,
    ) -> Option<(GlyphStringId, usize)> {
        if string == crate::display_row::root_lisp_string_id() {
            return self
                .spans
                .iter()
                .find_map(|span| span.source_position(index));
        }
        self.pushed
            .iter()
            .find(|(source_id, _)| *source_id == string)
            .map(|(_, id)| (*id, index))
    }
}

/// How a chrome row is anchored vertically once its real (measured) height is
/// known. Top-anchored rows (tab line, header line) keep the Y they were laid
/// out at; the bottom-anchored mode line is pinned to the window bottom, so its
/// top moves up when its measured height exceeds the face-only estimate. This
/// is the only place the laid-out row's Y is adjusted for the measured height —
/// GNU pins `display_mode_line`'s row to the bottom of the window the same way.
#[derive(Clone, Copy)]
enum ChromeRowVerticalAnchor {
    Top,
    /// The window-bottom Y; the row's top is `bottom − measured_height`.
    Bottom(f32),
}

impl<'face> WindowChromeDisplayRowRenderRequest<'face> {
    #[cfg(test)]
    fn render_measured(
        self,
        render_services: &mut ChromeRowRenderServices<'_, '_>,
        display_host: Option<&dyn DisplayHost>,
    ) -> Option<WindowChromeDisplayRowRender> {
        let measured = self
            .row
            .render_row(render_services, display_host)?
            .measure();
        Some(WindowChromeDisplayRowRender {
            output: self.output,
            measured,
        })
    }

    /// Evaluate-and-build the row ONCE, measure its real height, re-anchor it
    /// (mode line → window bottom), then install + emit. Returns the measured
    /// row height so the caller can report it as `window-mode-line-height` and
    /// position any rows below it. The single `format-mode-line` eval already
    /// happened in `eval_status_line_format_output`; nothing is re-evaluated.
    fn render_and_apply(
        self,
        state: &mut WindowChromeRowsRenderState<'_, '_, '_>,
        anchor: ChromeRowVerticalAnchor,
        automatic_composition: Option<neovm_core::emacs_core::composite::AutomaticCompositionRules>,
    ) -> Option<f32> {
        let output = self.output;
        let chrome_strings = self.chrome_strings;
        let char_width = self.char_width;
        let reserved_bounds = self.row.bounds;
        let mut rendered = {
            let resolver = state.render_services.face_resolver;
            let (display_host, obarray, evaluator) = if resolver.has_tty_realization() {
                (None, None, Some(&mut *state.evaluator))
            } else {
                (
                    state.evaluator.local_display_host_ref(),
                    Some(state.evaluator.obarray()),
                    None,
                )
            };
            let evaluator = std::cell::RefCell::new(evaluator);
            let tty_category_lookup = RefCellCategoryLookup(&evaluator);
            let category_lookup: &dyn CategorySymbolPropertyLookup = match obarray {
                Some(obarray) => obarray,
                None => &tty_category_lookup,
            };
            let realize = |face: &mut ResolvedFace| {
                if let Some(evaluator) = evaluator.borrow_mut().as_deref_mut() {
                    resolver.realize_for_display(face, evaluator);
                }
            };
            let realizer = resolver
                .has_tty_realization()
                .then_some(&realize as &dyn Fn(&mut ResolvedFace));
            let mut render_services = state
                .render_services
                .reborrow()
                .with_face_realizer(realizer)
                .with_category_lookup(Some(category_lookup))
                .with_automatic_composition(automatic_composition);
            self.row.render_row(&mut render_services, display_host)
        }?;
        let pushed = rendered.rendered.take_pushed_strings();
        let chrome_strings = match chrome_strings.with_pushed_strings(&pushed, state.evaluator) {
            Ok(chrome_strings) => chrome_strings,
            Err(error) => {
                tracing::error!(?error, "failed to root chrome display strings");
                return None;
            }
        };
        rendered
            .rendered
            .remap_string_provenance(|string, index| chrome_strings.source_position(string, index));
        // Measure before owner-level width completion.  The fill is paint, not
        // content: letting its synthetic ascent/descent participate here can
        // combine maxima from different glyphs and spuriously grow a 16px row
        // to 17px, forcing a second format-mode-line evaluation.
        let mut measured = rendered.measure();
        let measured_height = measured.row_height();
        let (final_y, effective_height) = if state.eval_mode.is_exhaustion_snapshot() {
            // ExhaustionSnapshot cannot trigger a chrome-height retry; keep the
            // row strictly inside its reserved semantic chrome band so
            // PresentedHitIndex containment cannot reject the frame (#1317).
            let clamped_height = measured_height.min(reserved_bounds.height);
            let y = match anchor {
                ChromeRowVerticalAnchor::Top => reserved_bounds.y,
                ChromeRowVerticalAnchor::Bottom(window_bottom) => window_bottom - clamped_height,
            };
            measured.clamp_vertical_band(y, clamped_height);
            (y, clamped_height)
        } else {
            let y = match anchor {
                ChromeRowVerticalAnchor::Top => measured.bounds().y,
                ChromeRowVerticalAnchor::Bottom(window_bottom) => window_bottom - measured_height,
            };
            measured.reanchor_y(y);
            (y, measured_height)
        };
        let progress = measured.output_progress();
        let row_index = measured.row_index() as usize;
        state.output.install_measured_window_display_row(measured);
        let units = state.render_services.text_geometry_units();
        if let Some(row) = state.output.builder().current_window_row(row_index) {
            state.output_emitter.replace_chrome_area_strings(
                chrome_strings.area,
                chrome_strings.placed_on(row, units, char_width),
            );
        }
        state.output_emitter.emit_chrome_progress(
            state.evaluator,
            ChromeRowProgress::new(output.with_y(final_y), progress),
        );
        Some(effective_height)
    }
}

#[cfg(test)]
struct WindowChromeDisplayRowRender {
    output: ChromeRowOutput,
    measured: MeasuredDisplayRow,
}

impl<'face> WindowChromeDisplayRowRequest<'face> {
    fn with_base_face(self, base_face: &ResolvedFace) -> WindowChromeDisplayRowRequest<'_> {
        WindowChromeDisplayRowRequest {
            window_id: self.window_id,
            kind: self.kind,
            selected: self.selected,
            display_row_index: self.display_row_index,
            output: self.output,
            bounds: self.bounds,
            text_area_left_px: self.text_area_left_px,
            metrics: self.metrics,
            tab_policy: self.tab_policy,
            base_face,
            symbol_values: self.symbol_values,
            formatted: self.formatted,
            face_scope: self.face_scope,
            image_scale_environment: self.image_scale_environment,
            tty_glyphless_char_display: self.tty_glyphless_char_display,
        }
    }

    fn lisp_string_row_request(&self) -> DisplayRowLispStringSourceRequest<'face> {
        DisplayRowLispStringSourceRequest::new(
            DisplayRowGeometry::new(
                self.bounds.y,
                self.bounds.width,
                // Intrinsic display properties such as `(height 2.0)` are
                // relative to the row's face/font metrics, not to the retained
                // allocation being validated.  Feeding `bounds.height` back into
                // shaping makes every retry multiply the previous measurement
                // (3 -> 6 -> 12 -> ...), so intrinsic measurement could never
                // converge.
                self.metrics.row_height(),
                self.metrics.char_width(),
                self.metrics.ascent(),
                self.tab_policy.clone(),
            ),
            window_chrome_display_origin(self.kind, self.selected),
            self.base_face,
            self.formatted.value(),
            self.face_scope,
        )
        .with_image_scale_environment(self.image_scale_environment)
        .with_tty_glyphless_char_display(self.tty_glyphless_char_display)
    }

    #[cfg(test)]
    fn into_render_request(
        self,
        face_ids: &mut FrameFaceAttempt,
        evaluator: &Context,
        source_bindings: Option<ChromeSourceBindings>,
    ) -> Result<
        WindowChromeDisplayRowRenderRequest<'face>,
        neovm_core::tagged::transport::SharedRootError,
    > {
        self.into_render_request_keeping_format(face_ids, evaluator, source_bindings)
            .map(|(request, _formatted)| request)
    }

    /// Build the render request and return the formatted chrome so the caller
    /// can root it when glyph production queued an image. Moving it is not a
    /// clone: an image-free row drops it.
    fn into_render_request_keeping_format(
        self,
        face_ids: &mut FrameFaceAttempt,
        evaluator: &Context,
        source_bindings: Option<ChromeSourceBindings>,
    ) -> Result<
        (
            WindowChromeDisplayRowRenderRequest<'face>,
            ModeLineDisplayOutput,
        ),
        neovm_core::tagged::transport::SharedRootError,
    > {
        let chrome_strings = WindowChromeStringSources::with_bindings(
            presented_window_chrome_area(self.kind),
            &self.formatted,
            evaluator,
            source_bindings,
        )?;
        let composition_regions = self
            .formatted
            .source_spans()
            .iter()
            .filter(|span| {
                span.source()
                    .as_lisp_string()
                    .is_some_and(|string| string.is_multibyte())
            })
            .map(|span| {
                neovm_core::buffer::CharRange::new(
                    neovm_core::buffer::CharPos0::new(span.output_start()),
                    neovm_core::buffer::CharPos0::new(span.output_end()),
                )
            })
            .collect();
        let render_request = self
            .lisp_string_row_request()
            .with_symbol_values(self.symbol_values)
            .into_render_request(face_ids)
            .with_append_start_policy(DisplayRowAppendStartPolicy::ExactIntegerFreshChrome)
            .with_chrome_text_area_left_px(self.text_area_left_px)
            .with_composition_source(
                crate::display_source::LispStringCompositionSource::FormattedRegions(
                    composition_regions,
                ),
            );
        let formatted = self.formatted;
        let row = ChromeDisplayRowRenderRequest {
            plan: ChromeDisplayRowPlan::WindowChrome {
                window_id: self.window_id,
                kind: self.kind,
                right_edge: ChromeRowRightEdge::base_face(
                    render_request.base_face_id(),
                    self.base_face,
                    self.metrics,
                ),
            },
            display_row_index: self.display_row_index.min(u32::MAX as usize) as u32,
            bounds: self.bounds,
            render_request,
        };
        Ok((
            WindowChromeDisplayRowRenderRequest {
                output: self.output,
                row,
                chrome_strings,
                char_width: self.metrics.char_width(),
            },
            formatted,
        ))
    }
}

/// Plain-value cache of the most recent non-flow chrome outputs evaluated for
/// each `(window, chrome kind)` during one logical frame attempt's retry
/// Chrome outputs captured during converging passes and synchronous-query
/// image-resolve retries. Each entry owns its `OwnedRoots` lease directly for
/// the lifetime of this map, independent of any nested `ScratchGcRootScope`.
#[derive(Default)]
pub(crate) struct CapturedChromeOutputs {
    entries: rustc_hash::FxHashMap<
        (
            neomacs_display_protocol::types::DisplayWindowId,
            WindowChromeKind,
        ),
        (
            ModeLineDisplayOutput,
            Option<neovm_core::emacs_core::owned_roots::OwnedRoots>,
        ),
    >,
    captures: usize,
}

impl CapturedChromeOutputs {
    pub(crate) fn remember(
        &mut self,
        key: (
            neomacs_display_protocol::types::DisplayWindowId,
            WindowChromeKind,
        ),
        output: ModeLineDisplayOutput,
        retainer: &neovm_core::emacs_core::owned_roots::OwnedRootRetainer,
    ) {
        let roots = retainer.retain(
            std::iter::once(output.value())
                .chain(output.source_spans().iter().map(|span| span.source())),
        );
        self.entries.insert(key, (output, roots));
    }

    pub(crate) fn record(
        &mut self,
        key: (
            neomacs_display_protocol::types::DisplayWindowId,
            WindowChromeKind,
        ),
        output: ModeLineDisplayOutput,
        retainer: &neovm_core::emacs_core::owned_roots::OwnedRootRetainer,
    ) {
        self.captures += 1;
        self.remember(key, output, retainer);
    }

    pub(crate) fn get(
        &self,
        key: &(
            neomacs_display_protocol::types::DisplayWindowId,
            WindowChromeKind,
        ),
    ) -> Option<&ModeLineDisplayOutput> {
        self.entries.get(key).map(|(output, _)| output)
    }

    pub(crate) const fn captures(&self) -> usize {
        self.captures
    }
}

pub(crate) enum WindowChromeEvalMode<'a> {
    Converging {
        captured: Option<&'a mut CapturedChromeOutputs>,
        /// `record` (counts an exhaustion capture) versus `remember` (keeps
        /// the string for an image-geometry retry without counting one).
        count_capture: bool,
        /// Queue the row's image eval may push. A row is rooted only when
        /// this length grows during format or during the glyph walk, so an
        /// image-free header is not cloned on every converging pass. A
        /// display-property image is queued by row render, after format
        /// returns.
        pending_sync_images: Option<&'a crate::types::PendingSyncImageQueue>,
    },
    /// Replay a previously captured chrome output for `(window, kind)` if
    /// present; otherwise evaluate once and retain it (with ledger-owned
    /// `OwnedRoots`) so retry passes within the same synchronous layout query
    /// do not re-evaluate `:eval` chrome Lisp.
    ReplayOrCapture {
        captured: &'a mut CapturedChromeOutputs,
    },
    ExhaustionSnapshot {
        captured: &'a CapturedChromeOutputs,
    },
}

impl WindowChromeEvalMode<'_> {
    pub(crate) fn reborrow(&mut self) -> WindowChromeEvalMode<'_> {
        match self {
            Self::Converging {
                captured,
                count_capture,
                pending_sync_images,
            } => WindowChromeEvalMode::Converging {
                captured: captured.as_deref_mut(),
                count_capture: *count_capture,
                pending_sync_images: *pending_sync_images,
            },
            Self::ReplayOrCapture { captured } => WindowChromeEvalMode::ReplayOrCapture {
                captured: &mut **captured,
            },
            Self::ExhaustionSnapshot { captured } => {
                WindowChromeEvalMode::ExhaustionSnapshot { captured }
            }
        }
    }

    pub(crate) const fn is_exhaustion_snapshot(&self) -> bool {
        matches!(self, Self::ExhaustionSnapshot { .. })
    }
}

pub(crate) struct WindowChromeRowsRenderState<'state, 'services, 'face> {
    output: TextWindowOutputTarget<'state>,
    output_emitter: &'state mut WindowOutputEmitter,
    evaluator: &'state mut Context,
    render_services: ChromeRowRenderServices<'services, 'face>,
    /// `NEOMACS_CHROME_MEMO`: the previous frame's rows this frame's
    /// evaluations may render from.
    memo: Option<&'state ChromeMemo>,
    eval_mode: WindowChromeEvalMode<'state>,
    /// Chrome generation and row fingerprints for the engine running this pass.
    pass_records: &'state mut crate::pass_records::PassRecords,
}

impl<'state, 'services, 'face> WindowChromeRowsRenderState<'state, 'services, 'face> {
    pub(crate) fn new(
        output: TextWindowOutputTarget<'state>,
        output_emitter: &'state mut WindowOutputEmitter,
        evaluator: &'state mut Context,
        render_services: ChromeRowRenderServices<'services, 'face>,
        memo: Option<&'state ChromeMemo>,
        eval_mode: WindowChromeEvalMode<'state>,
        pass_records: &'state mut crate::pass_records::PassRecords,
    ) -> Self {
        Self {
            output,
            output_emitter,
            evaluator,
            render_services,
            memo,
            eval_mode,
            pass_records,
        }
    }

    fn format_chrome_row_output(
        &mut self,
        kind: WindowChromeKind,
        window_id: i64,
        buffer_id: u64,
        target_cols: usize,
    ) -> ModeLineDisplayOutput {
        let key = (
            neomacs_display_protocol::types::DisplayWindowId::new(window_id),
            kind,
        );
        match &mut self.eval_mode {
            WindowChromeEvalMode::Converging {
                captured,
                count_capture,
                pending_sync_images,
            } => {
                let count_capture = *count_capture;
                let pending_sync_images = *pending_sync_images;
                let queued_before = pending_sync_images.map(|queue| queue.len()).unwrap_or(0);
                let output = eval_status_line_format_output(
                    self.evaluator,
                    self.pass_records,
                    kind,
                    window_id,
                    buffer_id,
                    target_cols,
                );
                let queued_after = pending_sync_images.map(|queue| queue.len()).unwrap_or(0);
                // Root the string only for an exhaustion count or a row that
                // actually recorded a cold image. Image-free chrome stays
                // unrooted across converging passes.
                let keep_for_retry = count_capture || queued_after > queued_before;
                if keep_for_retry
                    && !self.evaluator.has_mode_line_display_flow()
                    && let Some(captured) = captured.as_deref_mut()
                {
                    let retainer = self.evaluator.owned_root_retainer();
                    if count_capture {
                        captured.record(key, output.clone(), &retainer);
                    } else {
                        captured.remember(key, output.clone(), &retainer);
                    }
                }
                output
            }
            WindowChromeEvalMode::ReplayOrCapture { captured } => {
                if let Some(previous) = captured.get(&key) {
                    self.pass_records.record_chrome_generated(window_id, false);
                    previous.clone()
                } else {
                    let output = eval_status_line_format_output(
                        self.evaluator,
                        self.pass_records,
                        kind,
                        window_id,
                        buffer_id,
                        target_cols,
                    );
                    if !self.evaluator.has_mode_line_display_flow() {
                        let retainer = self.evaluator.owned_root_retainer();
                        captured.record(key, output.clone(), &retainer);
                    }
                    output
                }
            }
            WindowChromeEvalMode::ExhaustionSnapshot { captured } => {
                if let Some(previous) = captured.get(&key) {
                    self.pass_records.record_chrome_generated(window_id, false);
                    previous.clone()
                } else {
                    eval_status_line_format_output_inhibit_lisp(
                        self.evaluator,
                        self.pass_records,
                        kind,
                        window_id,
                        buffer_id,
                        target_cols,
                    )
                }
            }
        }
    }

    fn face_scope_for_source(
        &self,
        source: WindowChromeSourceIdentity,
    ) -> Option<DisplaySourceFaceScope> {
        let live_buffer_id = self
            .evaluator
            .frame_manager()
            .lookup_window(source.window_id)
            .and_then(neovm_core::window::Window::buffer_id)?;
        if live_buffer_id != source.buffer_id {
            return None;
        }
        let vars = self.evaluator.variables();
        self.evaluator
            .buffer_manager()
            .get(source.buffer_id)
            .map(|buffer| DisplaySourceFaceScope::for_buffer_with_vars(buffer, vars))
    }

    fn render_display_row(
        &mut self,
        request: WindowChromeDisplayRowRequest<'_>,
        anchor: ChromeRowVerticalAnchor,
    ) -> Option<f32> {
        // `:eval` chrome elements can return fresh strings held only by the
        // formatter sidecar. Keep both the flattened text and every original
        // source alive across display-property evaluation during row render.
        let saved_roots = neovm_core::emacs_core::eval::save_scratch_gc_roots();
        neovm_core::emacs_core::eval::push_scratch_gc_root(request.formatted.value());
        for span in request.formatted.source_spans() {
            neovm_core::emacs_core::eval::push_scratch_gc_root(span.source());
        }
        for value in [
            request.face_scope.char_property_alias_alist(),
            request.face_scope.default_text_properties(),
            request.face_scope.font_encoding_charset_alist(),
        ]
        .into_iter()
        .flatten()
        {
            neovm_core::emacs_core::eval::push_scratch_gc_root(value);
        }
        let mut realized_base = request.base_face.clone();
        self.render_services
            .face_resolver
            .realize_for_display(&mut realized_base, self.evaluator);
        let mut request = request.with_base_face(&realized_base);
        request.metrics = self
            .render_services
            .intrinsic_metrics_for_face(request.base_face, request.metrics);
        let rules = crate::neovm_bridge::window_string_composition_rules(
            self.evaluator,
            neovm_core::window::WindowId(request.window_id),
        );
        let memo_mode = if self.eval_mode.is_exhaustion_snapshot() {
            ChromeMemoMode::Off
        } else {
            chrome_memo_mode()
        };
        let (memo_hit, source_bindings, primitive_reuse) = if memo_mode.enabled() {
            self.memoize_chrome_row(
                &request,
                crate::incremental_layout::chrome_memo::ChromeCompositionRules::from(&rules),
            )
        } else {
            (
                None,
                None,
                crate::display_row::builder::ChromePrimitiveReuse::Canonical,
            )
        };
        if memo_mode == ChromeMemoMode::On
            && let Some((index, row, snapshot)) = memo_hit
        {
            let height = self.install_memo_row(&request, index, row, snapshot, source_bindings);
            neovm_core::emacs_core::eval::restore_scratch_gc_roots(saved_roots);
            return match height {
                Ok(height) => Some(height),
                Err(error) => {
                    tracing::error!(?error, "failed to root chrome memo sources");
                    None
                }
            };
        }
        // A display image is queued while the glyphs are built, not while
        // `:eval` runs. The formatted string is moved, not cloned, and rooted
        // only when that queue grew. An image-free row drops it.
        let retry_kind = request.kind;
        let retry_window = request.window_id;
        let queued_before = self.converging_pending_len();
        let can_retain = self.converging_can_retain_chrome(retry_kind, retry_window);
        let rendered = match request.into_render_request_keeping_format(
            self.render_services.face_ids(),
            self.evaluator,
            source_bindings,
        ) {
            Ok((mut request, formatted)) => {
                request.row.render_request = request
                    .row
                    .render_request
                    .with_chrome_primitive_reuse(primitive_reuse);
                let height = request.render_and_apply(self, anchor, rules);
                if can_retain {
                    self.retain_chrome_row_if_images_queued(
                        retry_kind,
                        retry_window,
                        queued_before,
                        formatted,
                    );
                }
                height
            }
            Err(error) => {
                tracing::error!(?error, "failed to root chrome row sources");
                None
            }
        };
        if let Some((index, row, _)) = memo_hit {
            self.verify_memo_row(index, &row);
        }
        neovm_core::emacs_core::eval::restore_scratch_gc_roots(saved_roots);
        rendered
    }

    fn converging_pending_len(&self) -> usize {
        match &self.eval_mode {
            WindowChromeEvalMode::Converging {
                pending_sync_images: Some(queue),
                ..
            } => queue.len(),
            WindowChromeEvalMode::Converging { .. }
            | WindowChromeEvalMode::ReplayOrCapture { .. }
            | WindowChromeEvalMode::ExhaustionSnapshot { .. } => 0,
        }
    }

    /// The protocol identity of a chrome row's raw Emacs window id.
    ///
    /// Emacs hands out window ids from a monotonic positive counter, so the
    /// protocol's `i64` carrier holds the same value; this is the one named
    /// conversion, not an `as` cast at each key construction.
    fn chrome_window_identity(window_id: u64) -> neomacs_display_protocol::types::DisplayWindowId {
        neomacs_display_protocol::types::DisplayWindowId::new(
            i64::try_from(window_id).expect("Emacs window ids fit i64"),
        )
    }

    /// Whether this converging row can still be rooted for an image retry.
    /// Image-free rows fail the queue-growth check later and are not cloned.
    fn converging_can_retain_chrome(&self, kind: WindowChromeKind, window_id: u64) -> bool {
        let WindowChromeEvalMode::Converging {
            captured: Some(captured),
            pending_sync_images: Some(_),
            ..
        } = &self.eval_mode
        else {
            return false;
        };
        let key = (Self::chrome_window_identity(window_id), kind);
        captured.get(&key).is_none()
    }

    /// Root `output` when glyph production queued a cold image after format
    /// returned. Format already roots a row whose `:eval` queued the image
    /// itself; this covers a display property on the returned string.
    fn retain_chrome_row_if_images_queued(
        &mut self,
        kind: WindowChromeKind,
        window_id: u64,
        queued_before: usize,
        output: ModeLineDisplayOutput,
    ) {
        let count_capture = match &self.eval_mode {
            WindowChromeEvalMode::Converging {
                count_capture,
                pending_sync_images,
                captured,
            } => {
                let queued_after = pending_sync_images.map(|queue| queue.len()).unwrap_or(0);
                if queued_after <= queued_before || captured.is_none() {
                    return;
                }
                *count_capture
            }
            WindowChromeEvalMode::ReplayOrCapture { .. }
            | WindowChromeEvalMode::ExhaustionSnapshot { .. } => return,
        };
        if self.evaluator.has_mode_line_display_flow() {
            return;
        }
        let key = (Self::chrome_window_identity(window_id), kind);
        let retainer = self.evaluator.owned_root_retainer();
        let WindowChromeEvalMode::Converging {
            captured: Some(captured),
            ..
        } = &mut self.eval_mode
        else {
            return;
        };
        if captured.get(&key).is_some() {
            return;
        }
        if count_capture {
            captured.record(key, output, &retainer);
        } else {
            captured.remember(key, output, &retainer);
        }
    }

    /// P3.5 E2: fingerprint this evaluated chrome row, record it for the next
    /// frame, and return the previous frame's row when it was rendered from
    /// an equal fingerprint.
    #[inline(never)]
    fn memoize_chrome_row(
        &mut self,
        request: &WindowChromeDisplayRowRequest<'_>,
        automatic_composition: crate::incremental_layout::chrome_memo::ChromeCompositionRules,
    ) -> (
        Option<(usize, MatrixRow, DisplayRowSnapshot)>,
        Option<ChromeSourceBindings>,
        crate::display_row::builder::ChromePrimitiveReuse,
    ) {
        let (fingerprint, bindings) =
            match self.chrome_row_fingerprint(request, automatic_composition) {
                Some((fingerprint, bindings)) => (Some(fingerprint), bindings),
                None => (None, None),
            };
        let hit = match (self.memo, fingerprint.as_ref()) {
            (Some(memo), Some(fingerprint)) => memo
                .hit(fingerprint)
                .map(|hit| (hit.index, hit.row.clone(), hit.snapshot.clone())),
            _ => None,
        };
        // Whole-row hits pay no reservoir validation or rendering. A partial
        // owner is admitted from the very same freshly captured context.
        let primitive_reuse = if hit.is_none() {
            self.memo
                .zip(fingerprint.as_ref())
                .and_then(|(memo, fingerprint)| memo.glyph_reservoir(fingerprint))
                .map(crate::display_row::builder::ChromePrimitiveReuse::Retained)
                .unwrap_or_default()
        } else {
            crate::display_row::builder::ChromePrimitiveReuse::Canonical
        };
        if tracing::enabled!(target: "neomacs::chrome_memo", tracing::Level::DEBUG) {
            let miss = match (self.memo, fingerprint.as_ref(), hit.is_some()) {
                (_, _, true) => "",
                (None, _, false) => "no memo in this frame",
                (Some(_), None, false) => "not memoizable",
                (Some(memo), Some(fingerprint), false) => memo.miss_reason(fingerprint),
            };
            tracing::debug!(
                target: "neomacs::chrome_memo",
                window = request.window_id,
                kind = ?request.kind,
                hit = hit.is_some(),
                miss,
                "chrome memo"
            );
        }
        self.pass_records
            .record_fingerprint(request.window_id as i64, request.kind, fingerprint);
        (hit, bindings, primitive_reuse)
    }

    fn chrome_row_fingerprint(
        &self,
        request: &WindowChromeDisplayRowRequest<'_>,
        automatic_composition: crate::incremental_layout::chrome_memo::ChromeCompositionRules,
    ) -> Option<(ChromeRowFingerprint, Option<ChromeSourceBindings>)> {
        let extra_scope_vars = [
            (
                "char-property-alias-alist",
                request
                    .face_scope
                    .char_property_alias_alist()
                    .unwrap_or(Value::NIL),
            ),
            (
                "default-text-properties",
                request
                    .face_scope
                    .default_text_properties()
                    .unwrap_or(Value::NIL),
            ),
            (
                "font-encoding-charset-alist",
                request
                    .face_scope
                    .font_encoding_charset_alist()
                    .unwrap_or(Value::NIL),
            ),
        ];
        // When the formatted chrome string carries `category` properties,
        // encode each referenced category symbol's live plist contents so even
        // in-place cons mutations (e.g. `(setcar (cdr (get 'cat 'face)) ...)`)
        // invalidate the chrome memo. O(1) skipped when `category` is absent.
        let mut category_plists: Vec<(String, Value)> = Vec::new();
        let formatted_val = request.formatted.value();
        if let Some(table) =
            neovm_core::emacs_core::value::borrow_string_text_properties_table_for_value(
                formatted_val,
            )
            && let Some(char_len) = formatted_val.as_lisp_string().map(|s| s.schars())
        {
            let category_property = Value::symbol(&crate::fixed_symbols::CATEGORY);
            if table.property_name_presence(category_property)
                != neovm_core::buffer::text_props::PropertyNamePresence::DefinitelyAbsent
            {
                let end = neovm_core::buffer::CharPos0::new(char_len);
                let mut seen = rustc_hash::FxHashSet::default();
                let mut pos = neovm_core::buffer::CharPos0::ZERO;
                let obarray = self.evaluator.obarray();
                while pos < end {
                    if let Some(cat_id) = table
                        .get_property_at_char_pos(pos, category_property)
                        .and_then(|value| value.as_bare_symbol_id())
                        && seen.insert(cat_id)
                    {
                        neovm_core::emacs_core::symbol::SymbolPropertyRevision::observe(cat_id);
                        category_plists.push((
                            format!("category-plist:{cat_id:?}"),
                            obarray.symbol_plist_id(cat_id),
                        ));
                    }
                    let Some(next) =
                        table.next_single_property_change_after_char_pos(pos, category_property)
                    else {
                        break;
                    };
                    if next <= pos {
                        break;
                    }
                    pos = next.min(end);
                }
            }
        }
        let symbol_values = encode_symbol_values(
            request
                .symbol_values
                .iter()
                .map(|(name, value)| (name.as_str(), *value))
                .chain(extra_scope_vars)
                .chain(
                    category_plists
                        .iter()
                        .map(|(name, value)| (name.as_str(), *value)),
                ),
        )?;
        ChromeRowFingerprint::capture_with_sources(
            ChromeRowInputs {
                kind: request.kind,
                display_row_index: request.display_row_index,
                bounds: request.bounds,
                text_area_left_px: request.text_area_left_px,
                selected: request.selected,
                metrics: request.metrics,
                tab_policy: request.tab_policy.clone(),
                base_face: request.base_face.clone(),
                image_scale_environment: request.image_scale_environment,
                glyphless_table_bits: request.tty_glyphless_char_display.table_bits(),
                automatic_composition,
                face_change_count: self.evaluator.face_change_count(),
                char_table_revision: neovm_core::window::current_char_table_layout_revision(),
                symbol_property_revision:
                    neovm_core::emacs_core::symbol::SymbolPropertyRevision::current(),
                media_generation: self.evaluator.media_generation(),
                symbol_values,
            },
            &request.formatted,
            chrome_source_projection_mode(),
        )
    }

    /// Install the memo's row for this evaluation: the three effects of
    /// `render_and_apply` -- the row, its snapshot, and the chrome string
    /// sources, which come from THIS evaluation so mouse targets see this
    /// frame's `help-echo` and keymaps. Face ids were admitted with the
    /// replay's retained faces.
    fn install_memo_row(
        &mut self,
        request: &WindowChromeDisplayRowRequest<'_>,
        index: usize,
        row: MatrixRow,
        snapshot: DisplayRowSnapshot,
        source_bindings: Option<ChromeSourceBindings>,
    ) -> Result<f32, neovm_core::tagged::transport::SharedRootError> {
        let chrome_strings = WindowChromeStringSources::with_bindings(
            presented_window_chrome_area(request.kind),
            &request.formatted,
            self.evaluator,
            source_bindings,
        )?;
        let units = self.render_services.text_geometry_units();
        self.output_emitter.replace_chrome_area_strings(
            chrome_strings.area,
            chrome_strings.placed_on(&row, units, request.metrics.char_width()),
        );
        let height = row.height_px;
        self.output
            .builder()
            .install_finalized_output_row(index, row);
        self.output_emitter.push_reused_chrome(vec![snapshot]);
        CHROME_MEMO_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(height)
    }

    /// `NEOMACS_CHROME_MEMO=verify`: the row just rendered must equal the
    /// memo's.
    #[cold]
    #[inline(never)]
    fn verify_memo_row(&mut self, index: usize, memo_row: &MatrixRow) {
        CHROME_MEMO_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // The row hash is computed when the frame is sealed; the memo row
        // carries its sealed hash and the fresh row does not have one yet.
        let rendered = self.output.builder().current_window_row(index).map(|row| {
            let mut row = row.clone();
            row.hash = memo_row.hash;
            row
        });
        if rendered.as_ref() != Some(memo_row.as_ref()) {
            CHROME_MEMO_VERIFY_MISMATCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tracing::warn!(
                target: "neomacs::chrome_memo",
                index,
                rendered = ?rendered,
                memo = ?memo_row.as_ref(),
                "chrome memo verify: the memo row differs from the rendered row"
            );
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
pub(crate) enum ResizeMiniWindowsMode {
    #[strum(to_string = "nil")]
    Disabled,
    #[strum(to_string = "grow-only")]
    GrowOnly,
    #[strum(to_string = "t")]
    Exact,
}

impl ResizeMiniWindowsMode {
    pub(crate) fn from_lisp_value(value: Option<&Value>) -> Self {
        let Some(value) = value else {
            return Self::Exact;
        };
        if value.is_nil() {
            return Self::Disabled;
        }
        value
            .as_bare_symbol_name()
            .and_then(|name| name.parse().ok())
            .unwrap_or(Self::Exact)
    }

    pub(crate) fn should_grow(self) -> bool {
        !matches!(self, Self::Disabled)
    }

    /// Mirror GNU `resize_mini_window` (src/xdisp.c:13395-13406).
    ///
    /// With `resize-mini-windows` = `grow-only`, the mini-window shrinks back
    /// only when `height < old_height && (exact_p || BEGV == ZV)`
    /// (xdisp.c:13401): i.e. when its buffer is empty, OR when an exact resize
    /// was requested. The exact case is GNU's `resize_echo_area_exactly`
    /// (xdisp.c:13228-13245), which passes `exact_p = (minibuf_level == 0)` and
    /// is run after every command from `command_loop_1` (keyboard.c:1344) — so
    /// a finished command with no active minibuffer shrinks even a NON-EMPTY
    /// shorter message to fit. With `resize-mini-windows` = `t`, always shrink.
    pub(crate) fn should_shrink(self, exact: bool, visible_region_empty: bool) -> bool {
        match self {
            Self::Disabled => false,
            Self::GrowOnly => exact || visible_region_empty,
            Self::Exact => true,
        }
    }
}

#[cfg(test)]
pub(crate) fn eval_status_line_format(
    evaluator: &mut Context,
    kind: WindowChromeKind,
    window_id: i64,
    buffer_id: u64,
    target_cols: usize,
) -> Option<String> {
    eval_status_line_format_value(evaluator, kind, window_id, buffer_id, target_cols)
        .as_runtime_string_owned()
}

#[cfg(test)]
pub(crate) fn eval_status_line_format_value(
    evaluator: &mut Context,
    kind: WindowChromeKind,
    window_id: i64,
    buffer_id: u64,
    target_cols: usize,
) -> Value {
    let mut pass_records = crate::pass_records::PassRecords::default();
    eval_status_line_format_output(
        evaluator,
        &mut pass_records,
        kind,
        window_id,
        buffer_id,
        target_cols,
    )
    .into_value()
}

fn resolve_status_line_format_value(
    evaluator: &mut Context,
    kind: WindowChromeKind,
    window_id: i64,
    buffer_id: u64,
) -> Value {
    let format_var = kind.format_var();
    evaluator.setup_thread_locals();
    // GNU Emacs (xdisp.c:28187): format-mode-line reads the format
    // variable from the TARGET buffer, not the caller's current
    // buffer. We must read the buffer-local value of mode-line-format
    // from the specified buffer BEFORE calling the walker.
    let window_format_value = evaluator
        .frame_manager()
        .window_parameter(WindowId(window_id as u64), &Value::symbol(format_var));
    window_format_value
        .filter(|value| !value.is_nil())
        .unwrap_or_else(|| {
            evaluator
                .buffer_manager()
                .get(BufferId(buffer_id))
                .and_then(|buf| buf.buffer_local_value_id(format_var.id()))
                .unwrap_or_else(|| {
                    // GNU's display_mode_line falls back to `BVAR
                    // (current_buffer, mode_line_format)` with the window's
                    // buffer current (xdisp.c:28088-28095); the visible read
                    // gives that buffer's slot, a live `let`, then the
                    // default.
                    crate::neovm_bridge::visible_display_value(
                        evaluator,
                        BufferId(buffer_id),
                        format_var.id(),
                    )
                    .unwrap_or(Value::NIL)
                })
        })
}

fn eval_status_line_format_output(
    evaluator: &mut Context,
    pass_records: &mut crate::pass_records::PassRecords,
    kind: WindowChromeKind,
    window_id: i64,
    buffer_id: u64,
    target_cols: usize,
) -> ModeLineDisplayOutput {
    let format_value = resolve_status_line_format_value(evaluator, kind, window_id, buffer_id);
    // GNU `display_mode_line` (xdisp.c:27911) runs the mode-line
    // walker in `MODE_LINE_DISPLAY` mode, which makes `%-` expand to
    // dashes filling the remaining row width. Our layout engine is the
    // equivalent redisplay path, so we call
    // `format_mode_line_for_display` directly rather than going
    // through the Lisp-facing `format-mode-line` builtin (which uses
    // `MODE_LINE_STRING` and returns `"--"` for `%-`).
    //
    // `target_cols` is the window's width in character cells, which
    // the DISPLAY walker uses to size the dash fill for `%-`.
    //
    // Count this eval for the single-eval invariant: each redisplay runs the
    // mode-line format exactly once (in the chrome render, after the body, so
    // `%p`/`%l` reflect the final window-start). The reserved/reported height
    // is the *measured* row height, not a second eval.
    record_mode_line_eval(kind);
    // Arm the `%c`/`%C` detector for exactly this expansion. P5.2(b)'s chrome
    // skip refuses whenever a column was displayed, because a column is the one
    // point-dependent construct its same-screen-row precondition does not pin.
    neovm_core::emacs_core::xdisp::reset_column_spec_consumed();
    let rendered = neovm_core::emacs_core::xdisp::format_mode_line_for_display_with_sources(
        evaluator,
        format_value,
        Value::make_window(window_id as u64),
        Value::make_buffer(BufferId(buffer_id)),
        target_cols,
    );
    pass_records.record_chrome_generated(
        window_id,
        neovm_core::emacs_core::xdisp::column_spec_consumed(),
    );
    rendered
}

fn eval_status_line_format_output_inhibit_lisp(
    evaluator: &mut Context,
    pass_records: &mut crate::pass_records::PassRecords,
    kind: WindowChromeKind,
    window_id: i64,
    buffer_id: u64,
    target_cols: usize,
) -> ModeLineDisplayOutput {
    let format_value = resolve_status_line_format_value(evaluator, kind, window_id, buffer_id);
    neovm_core::emacs_core::xdisp::reset_column_spec_consumed();
    let rendered =
        neovm_core::emacs_core::xdisp::format_mode_line_for_display_with_sources_inhibit_lisp(
            evaluator,
            format_value,
            Value::make_window(window_id as u64),
            Value::make_buffer(BufferId(buffer_id)),
            target_cols,
        );
    pass_records.record_chrome_generated(
        window_id,
        neovm_core::emacs_core::xdisp::column_spec_consumed(),
    );
    rendered
}

fn tab_bar_menu_item(
    entry: Value,
    symbol_mode: neovm_core::tagged::SymbolMode,
) -> Option<(Value, Value, Value, Value)> {
    if let Some(items) = list_to_vec(&entry)
        && items
            .get(1)
            .is_some_and(|value| KeymapMarker::MenuItem.is_value(*value, symbol_mode))
    {
        let caption = *items.get(2)?;
        let binding = *items.get(3)?;
        return caption.is_string().then(|| {
            (
                *items.first().expect("checked item key"),
                caption,
                binding,
                Value::list(items[4..].to_vec()),
            )
        });
    }

    if !entry.is_cons() {
        return None;
    }
    let pair_cdr = entry.cons_cdr();
    let items = list_to_vec(&pair_cdr)?;
    if !items
        .first()
        .is_some_and(|value| KeymapMarker::MenuItem.is_value(*value, symbol_mode))
    {
        return None;
    }
    let caption = *items.get(1)?;
    let binding = *items.get(2)?;
    caption.is_string().then(|| {
        (
            entry.cons_car(),
            caption,
            binding,
            Value::list(items[3..].to_vec()),
        )
    })
}

fn tab_bar_item_enabled(evaluator: &mut Context, plist: Value) -> bool {
    let Some(items) = list_to_vec(&plist) else {
        return true;
    };
    items
        .chunks_exact(2)
        .find(|pair| MenuItemProperty::Enable.is_value(pair[0], evaluator.symbol_mode()))
        .map(|pair| {
            evaluator
                .eval_form(pair[1])
                .is_ok_and(|value| !value.is_nil())
        })
        .unwrap_or(true)
}

#[derive(Clone)]
pub(crate) struct TabBarSourceItem {
    pub(crate) caption: Value,
    pub(crate) key: Value,
    pub(crate) binding: Value,
    pub(crate) char_range: Range<usize>,
    pub(crate) enabled: bool,
}

#[derive(Clone)]
pub(crate) struct BuiltTabBar {
    pub(crate) text: Value,
    pub(crate) source_items: Vec<TabBarSourceItem>,
}

struct TabBarDisplayBuildRequest {
    frame_id: u64,
}

impl TabBarDisplayBuildRequest {
    fn new(frame_id: u64) -> Self {
        Self { frame_id }
    }

    fn build(self, evaluator: &mut Context, gc_roots: &ScratchGcRootScope) -> Option<TabBarBuild> {
        evaluator.setup_thread_locals();
        if !evaluator.obarray().fboundp("tab-bar-make-keymap-1") {
            return None;
        }

        let result = evaluator
            .with_frame_display_context(FrameId(self.frame_id), |evaluator| {
                Self::make_keymap(evaluator)
                    .inspect(|keymap| gc_roots.root(*keymap))
                    .and_then(|keymap| TabBarDisplaySource::from_keymap(evaluator, keymap))
                    .and_then(|source| {
                        if source.entries.is_empty() {
                            Some(TabBarBuild::NoItems)
                        } else {
                            source.into_built_tab_bar(evaluator).map(TabBarBuild::Items)
                        }
                    })
            })
            .flatten();
        if let Some(TabBarBuild::Items(tab_bar)) = &result {
            gc_roots.root(tab_bar.text);
            for item in &tab_bar.source_items {
                gc_roots.root(item.caption);
                gc_roots.root(item.key);
                gc_roots.root(item.binding);
            }
        }
        result
    }

    fn make_keymap(evaluator: &mut Context) -> Option<Value> {
        evaluator
            .eval_form(Value::list(vec![Value::symbol(
                neovm_core::emacs_core::intern::WellKnown::TabBarMakeKeymap1,
            )]))
            .ok()
    }
}

struct TabBarDisplaySource {
    entries: Vec<TabBarDisplayEntry>,
}

struct TabBarDisplayEntry {
    caption: Value,
    key: Value,
    binding: Value,
    enabled: bool,
}

impl TabBarDisplaySource {
    fn from_keymap(evaluator: &mut Context, keymap: Value) -> Option<Self> {
        let keymap_entries = list_to_vec(&keymap)?;
        let mut display_entries = Vec::new();
        for (index, entry) in keymap_entries.iter().enumerate() {
            if index == 0 && KeymapMarker::Keymap.is_value(*entry, evaluator.symbol_mode()) {
                continue;
            }

            if is_list_keymap(entry, evaluator.symbol_mode()) {
                break;
            }

            if let Some((key, caption, binding, plist)) =
                tab_bar_menu_item(*entry, evaluator.symbol_mode())
            {
                display_entries.push(TabBarDisplayEntry {
                    caption,
                    key,
                    binding,
                    enabled: tab_bar_item_enabled(evaluator, plist),
                });
            }
        }
        Some(Self {
            entries: display_entries,
        })
    }

    fn into_built_tab_bar(self, evaluator: &mut Context) -> Option<BuiltTabBar> {
        let mut char_start = 0usize;
        let item_char_ranges: Vec<_> = self
            .entries
            .iter()
            .map(|entry| {
                let char_len = entry
                    .caption
                    .as_runtime_string_owned()
                    .map_or(0, |caption| caption.chars().count());
                let range = char_start..char_start + char_len;
                char_start += char_len;
                range
            })
            .collect();
        let source_items = self
            .entries
            .iter()
            .zip(item_char_ranges.iter().cloned())
            .map(|(entry, char_range)| TabBarSourceItem {
                caption: entry.caption,
                key: entry.key,
                binding: entry.binding,
                char_range,
                enabled: entry.enabled,
            })
            .collect();
        let mut concat_form = Vec::with_capacity(self.entries.len() + 1);
        concat_form.push(Value::symbol(
            neovm_core::emacs_core::intern::WellKnown::Concat,
        ));
        concat_form.extend(self.entries.iter().map(|entry| entry.caption));
        let text = evaluator.eval_form(Value::list(concat_form)).ok()?;
        text.as_runtime_string_owned()
            .is_some_and(|text| !text.is_empty())
            .then_some(BuiltTabBar { text, source_items })
    }
}

fn quoted(value: Value) -> Value {
    Value::list(vec![
        Value::symbol(neovm_core::emacs_core::intern::WellKnown::Quote),
        value,
    ])
}

fn tab_bar_close_at(evaluator: &mut Context, text: Value, char_index: usize) -> bool {
    evaluator
        .eval_form(Value::list(vec![
            Value::symbol(neovm_core::emacs_core::intern::WellKnown::GetTextProperty),
            Value::fixnum(char_index as i64),
            quoted(Value::symbol(
                neovm_core::emacs_core::intern::WellKnown::CloseTab,
            )),
            quoted(text),
        ]))
        .is_ok_and(|value| !value.is_nil())
}

fn tab_bar_mouse_face_at(evaluator: &mut Context, text: Value, char_index: usize) -> Value {
    evaluator
        .eval_form(Value::list(vec![
            Value::symbol(neovm_core::emacs_core::intern::WellKnown::GetTextProperty),
            Value::fixnum(char_index as i64),
            quoted(Value::symbol(
                neovm_core::emacs_core::intern::WellKnown::MouseFace,
            )),
            quoted(text),
        ]))
        .unwrap_or(Value::NIL)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TabBarPointerSlotPlan {
    col: u16,
    source_char_index: usize,
    source_char_end: usize,
    x: f32,
    width: f32,
    item_index: usize,
    enabled: bool,
    close: bool,
    mouse_face: Value,
}

pub(crate) fn tab_bar_pointer_slot_plan(
    evaluator: &mut Context,
    rendered: &RenderedDisplayRow,
    text: Value,
    items: &[TabBarSourceItem],
) -> Vec<TabBarPointerSlotPlan> {
    let mut slots = Vec::new();
    for slot in rendered.source_slots() {
        let Some(source_chars) = slot.primitive_source_chars() else {
            continue;
        };
        let Some(char_index) = slot.source().lisp_string_char_index() else {
            continue;
        };
        let item_index = items.partition_point(|item| item.char_range.end <= char_index);
        let Some(item) = items
            .get(item_index)
            .filter(|item| item.char_range.contains(&char_index))
        else {
            continue;
        };
        slots.push(TabBarPointerSlotPlan {
            col: u16::try_from(slot.col()).unwrap_or(u16::MAX),
            source_char_index: char_index,
            source_char_end: char_index + source_chars.get(),
            x: slot.x_px(),
            width: slot.width_px(),
            item_index,
            enabled: item.enabled,
            close: tab_bar_close_at(evaluator, text, char_index),
            mouse_face: tab_bar_mouse_face_at(evaluator, text, char_index),
        });
    }
    slots
}

pub(crate) fn tab_bar_effective_mouse_faces(slots: &[TabBarPointerSlotPlan]) -> Vec<Value> {
    let mut faces = Vec::new();
    for slot in slots {
        let face = slot.mouse_face;
        if !face.is_nil() && !faces.contains(&face) {
            faces.push(face);
        }
    }
    faces
}

fn tab_bar_posn_string(
    evaluator: &mut Context,
    item: &TabBarSourceItem,
    close: bool,
) -> Option<Value> {
    let menu_item = Value::list(vec![
        item.key,
        item.binding,
        if close { Value::T } else { Value::NIL },
    ]);
    let caption = evaluator
        .eval_form(Value::list(vec![
            Value::symbol(neovm_core::emacs_core::intern::WellKnown::Propertize),
            Value::list(vec![
                Value::symbol(neovm_core::emacs_core::intern::WellKnown::CopySequence),
                quoted(item.caption),
            ]),
            quoted(Value::symbol(
                neovm_core::emacs_core::intern::WellKnown::MenuItem,
            )),
            quoted(menu_item),
        ]))
        .ok()?;
    Some(Value::cons(caption, Value::fixnum(0)))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TabBarPointerAppearanceStyle {
    raised: PointerImageRelief,
    sunken: PointerImageRelief,
}

impl TabBarPointerAppearanceStyle {
    pub(crate) const fn new(raised: PointerImageRelief, sunken: PointerImageRelief) -> Self {
        Self { raised, sunken }
    }
}

fn gnu_relief_color(background: u32, factor: f64, delta: u16) -> Color {
    const DARK_BOOST_LIMIT: f64 = 48_000.0;
    let channels = [
        ((background >> 16) & 0xff) as u16 * 257,
        ((background >> 8) & 0xff) as u16 * 257,
        (background & 0xff) as u16 * 257,
    ];
    let brightness =
        (2 * u32::from(channels[0]) + 3 * u32::from(channels[1]) + u32::from(channels[2])) as f64
            / 6.0;
    let dimness = if brightness < DARK_BOOST_LIMIT {
        1.0 - brightness / DARK_BOOST_LIMIT
    } else {
        0.0
    };
    let adjustment = f64::from(delta) * dimness * factor / 2.0;
    let mut output = channels.map(|channel| {
        let scaled = f64::from(channel) * factor;
        if factor < 1.0 {
            (scaled - adjustment).clamp(0.0, f64::from(u16::MAX)) as u16
        } else {
            (scaled + adjustment).clamp(0.0, f64::from(u16::MAX)) as u16
        }
    });
    if output == channels {
        output = channels.map(|channel| channel.saturating_add(delta));
    }
    let pixel = (u32::from(output[0] >> 8) << 16)
        | (u32::from(output[1] >> 8) << 8)
        | u32::from(output[2] >> 8);
    Color::from_pixel(pixel)
}

pub(crate) fn gnu_tab_bar_pointer_appearance_style(
    relief_background: u32,
    frame_background: u32,
    horizontal_margin: f32,
    vertical_margin: f32,
    thickness: f32,
) -> TabBarPointerAppearanceStyle {
    let light = gnu_relief_color(relief_background, 1.2, 0x8000);
    let dark = gnu_relief_color(relief_background, 0.6, 0x4000);
    let margins = neomacs_display_protocol::PointerReliefMargins::new(
        horizontal_margin,
        vertical_margin,
        horizontal_margin,
        vertical_margin,
    );
    let edges = neomacs_display_protocol::PointerReliefEdges::new(true, true, true, true);
    let corner_erase = neomacs_display_protocol::PointerReliefCornerErase::new(
        Color::from_pixel(frame_background),
        6.0,
        1.0,
    );
    TabBarPointerAppearanceStyle::new(
        PointerImageRelief::new(light, dark, thickness, margins, edges, corner_erase),
        PointerImageRelief::new(dark, light, thickness, margins, edges, corner_erase),
    )
}

fn protocol_color_pixel(color: Color) -> u32 {
    let color = color.linear_to_srgb();
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u32;
    (channel(color.r) << 16) | (channel(color.g) << 8) | channel(color.b)
}

pub(crate) fn gnu_image_relief_background(
    box_shadow: Option<Color>,
    opaque_image_background: Option<u32>,
    glyph_face_background: Color,
) -> u32 {
    box_shadow
        .map(protocol_color_pixel)
        .or(opaque_image_background)
        .unwrap_or_else(|| protocol_color_pixel(glyph_face_background))
}

fn glyph_at_visual_column(row: &GlyphRow, target_col: u16) -> Option<&Glyph> {
    let mut col = 0u16;
    for glyph in &row.glyphs[GlyphArea::Text.index()] {
        if glyph.padding {
            continue;
        }
        if col == target_col {
            return Some(glyph);
        }
        col = col.saturating_add(glyph.materialized_slot_span());
    }
    None
}

pub(crate) fn tab_bar_image_relief_styles(
    rendered: &RenderedDisplayRow,
    fallback_background: u32,
    frame_background: u32,
    horizontal_margin: f32,
    vertical_margin: f32,
    thickness: f32,
) -> Vec<(u16, TabBarPointerAppearanceStyle)> {
    let mut col = 0u16;
    rendered.row().glyphs[GlyphArea::Text.index()]
        .iter()
        .filter(|glyph| !glyph.padding)
        .filter_map(|glyph| {
            let glyph_col = col;
            col = col.saturating_add(glyph.materialized_slot_span());
            let GlyphType::Image {
                opaque_background, ..
            } = glyph.glyph_type
            else {
                return None;
            };
            let face = glyph_at_visual_column(rendered.row(), glyph_col).and_then(|glyph| {
                rendered
                    .faces()
                    .iter()
                    .map(|face| face.face())
                    .find(|face| face.id == glyph.face_id)
            });
            let background = gnu_image_relief_background(
                face.and_then(|face| face.box_color),
                opaque_background.get(),
                face.map(|face| face.background)
                    .unwrap_or_else(|| Color::from_pixel(fallback_background)),
            );
            Some((
                glyph_col,
                gnu_tab_bar_pointer_appearance_style(
                    background,
                    frame_background,
                    horizontal_margin,
                    vertical_margin,
                    thickness,
                ),
            ))
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum TabBarPointerPaintKind {
    Face,
    Image,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TabBarPointerAppearancePlan {
    identity: PointerAppearanceRangeId,
    kind: TabBarPointerPaintKind,
    hover: PointerDrawMode,
    pressed: PointerDrawMode,
}

#[derive(Clone, Debug, PartialEq)]
struct TabBarPointerRunPlan {
    local_bounds: FrameRect,
    col: u16,
    primitive_len: u32,
    interaction: InteractionId,
    appearance: Option<TabBarPointerAppearancePlan>,
}

fn push_coalesced_tab_pointer_run(
    runs: &mut Vec<TabBarPointerRunPlan>,
    next: TabBarPointerRunPlan,
) {
    if let Some(previous) = runs.last_mut()
        && previous.interaction == next.interaction
        && previous.appearance == next.appearance
        && previous.local_bounds.y() == next.local_bounds.y()
        && previous.local_bounds.height() == next.local_bounds.height()
        && (previous.local_bounds.x() + previous.local_bounds.width() - next.local_bounds.x()).abs()
            <= f32::EPSILON
    {
        previous.local_bounds = FrameRect::new(
            previous.local_bounds.x(),
            previous.local_bounds.y(),
            previous.local_bounds.width() + next.local_bounds.width(),
            previous.local_bounds.height(),
        )
        .expect("union of adjacent tab pointer runs is valid");
        previous.primitive_len = previous
            .primitive_len
            .checked_add(next.primitive_len)
            .expect("tab pointer run length fits u32");
    } else {
        runs.push(next);
    }
}

fn push_coalesced_tab_hit_region(hit_regions: &mut Vec<ChromeHitRegion>, next: ChromeHitRegion) {
    if let Some(previous) = hit_regions.last()
        && previous.action() == next.action()
    {
        let previous_bounds = previous.local_bounds().raw();
        let next_bounds = next.local_bounds().raw();
        if previous_bounds.y == next_bounds.y
            && previous_bounds.height == next_bounds.height
            && (previous_bounds.x + previous_bounds.width - next_bounds.x).abs() <= f32::EPSILON
        {
            let action = previous.action().clone();
            *hit_regions.last_mut().expect("last region still exists") = ChromeHitRegion::new(
                BandRect::new(
                    previous_bounds.x,
                    previous_bounds.y,
                    previous_bounds.width + next_bounds.width,
                    previous_bounds.height,
                )
                .expect("union of adjacent tab hit regions is valid"),
                action,
            );
            return;
        }
    }
    hit_regions.push(next);
}

pub(crate) struct TabBarPresentedPointerPlan {
    runs: Vec<TabBarPointerRunPlan>,
    hit_regions: Vec<ChromeHitRegion>,
}

impl TabBarPresentedPointerPlan {
    pub(crate) fn hit_regions(&self) -> &[ChromeHitRegion] {
        &self.hit_regions
    }

    pub(crate) fn into_source_map(
        self,
        band: FrameRect,
        canonical_row: u32,
    ) -> Result<neomacs_display_protocol::PresentedPointerSourceMap, PresentedPointerMapBuildError>
    {
        let mut appearance_bounds: HashMap<PointerAppearanceRangeId, FrameRect> = HashMap::new();
        for run in &self.runs {
            let Some(appearance) = run.appearance else {
                continue;
            };
            let bounds = FrameRect::new(
                band.x() + run.local_bounds.x(),
                band.y() + run.local_bounds.y(),
                run.local_bounds.width(),
                run.local_bounds.height(),
            )
            .expect("tab-bar band placement keeps finite positive geometry");
            appearance_bounds
                .entry(appearance.identity)
                .and_modify(|aggregate| {
                    let left = aggregate.x().min(bounds.x());
                    let top = aggregate.y().min(bounds.y());
                    let right =
                        (aggregate.x() + aggregate.width()).max(bounds.x() + bounds.width());
                    let bottom =
                        (aggregate.y() + aggregate.height()).max(bounds.y() + bounds.height());
                    *aggregate = FrameRect::new(left, top, right - left, bottom - top)
                        .expect("union of valid tab-bar regions is valid");
                })
                .or_insert(bounds);
        }
        let mut appearance_positions = HashMap::new();
        let mut appearances: Vec<(
            Vec<neomacs_display_protocol::PresentedSourcePaintSpan>,
            PointerDrawMode,
            PointerDrawMode,
        )> = Vec::new();
        let mut published_spans = HashSet::new();
        for run in &self.runs {
            let Some(appearance) = run.appearance else {
                continue;
            };
            let index = *appearance_positions
                .entry(appearance.identity)
                .or_insert_with(|| {
                    appearances.push((Vec::new(), appearance.hover, appearance.pressed));
                    appearances.len() - 1
                });
            if published_spans.insert((appearance.identity, appearance.kind, run.col)) {
                appearances[index].0.push(
                    neomacs_display_protocol::PresentedSourcePaintSpan::new_run(
                        match appearance.kind {
                            TabBarPointerPaintKind::Face => PresentedPrimitiveKind::Glyph,
                            TabBarPointerPaintKind::Image => PresentedPrimitiveKind::Image,
                        },
                        neomacs_display_protocol::GlyphRowRole::TabBar,
                        neomacs_display_protocol::DisplaySlotId {
                            window_id: neomacs_display_protocol::DisplayWindowId::new(0),
                            row: canonical_row,
                            col: run.col,
                        },
                        run.primitive_len,
                        appearance_bounds[&appearance.identity],
                    ),
                );
            }
        }
        let appearances = appearances
            .into_iter()
            .map(|(spans, hover, pressed)| {
                neomacs_display_protocol::PresentedPointerSourceAppearance::new(
                    spans, hover, pressed,
                )
            })
            .collect::<Vec<_>>();
        let mut regions = Vec::with_capacity(self.runs.len());
        for run in self.runs {
            let hit_bounds = FrameRect::new(
                band.x() + run.local_bounds.x(),
                band.y() + run.local_bounds.y(),
                run.local_bounds.width(),
                run.local_bounds.height(),
            )
            .expect("tab-bar band placement keeps finite positive geometry");
            let appearance = run
                .appearance
                .map(|appearance| {
                    PointerAppearanceId::try_from(appearance_positions[&appearance.identity])
                        .map_err(|_| PresentedPointerMapBuildError::TooManyAppearances)
                })
                .transpose()?;
            regions.push(neomacs_display_protocol::PresentedPointerRegion::new_owned(
                neomacs_display_protocol::PresentedRegionId::new(
                    None,
                    neomacs_display_protocol::PresentedRegionKind::TabBar,
                ),
                hit_bounds,
                Some(run.interaction),
                appearance,
            ));
        }
        Ok(neomacs_display_protocol::PresentedPointerSourceMap::new(
            regions,
            appearances,
        ))
    }

    #[cfg(test)]
    pub(crate) fn install_into(
        self,
        frame: &mut FrameGlyphBuffer,
        band: FrameRect,
    ) -> Result<(), PresentedPointerMapBuildError> {
        let source = self.into_source_map(band, 0)?;
        frame
            .install_presented_pointer_source_map(&source)
            .map_err(Into::into)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn tab_bar_presented_pointer_plan(
    evaluator: &mut Context,
    presentation: u64,
    slots: &[TabBarPointerSlotPlan],
    items: &[TabBarSourceItem],
    height: f32,
    style: TabBarPointerAppearanceStyle,
    image_styles: &[(u16, TabBarPointerAppearanceStyle)],
    mouse_faces: &[(Value, FaceId)],
) -> TabBarPresentedPointerPlan {
    let mut targets: HashMap<(usize, bool), u32> = HashMap::new();
    let mut runs = Vec::new();
    let mut hit_regions = Vec::new();
    let mut next_appearance = 0_u64;
    let mut last_mouse_face: Option<(usize, usize, Value, PointerAppearanceRangeId)> = None;
    let mut relief_by_item: HashMap<usize, PointerAppearanceRangeId> = HashMap::new();

    for slot in slots {
        let item_index = slot.item_index;
        let item = &items[item_index];
        if !slot.enabled {
            last_mouse_face = None;
            continue;
        }
        let close = slot.close;
        let interaction = if let Some(interaction) = targets.get(&(item_index, close)).copied() {
            interaction
        } else {
            let Some(posn_string) = tab_bar_posn_string(evaluator, item, close) else {
                continue;
            };
            let interaction = evaluator.register_presented_mouse_target(
                presentation,
                PresentedMouseTarget {
                    area: PresentedMouseArea::TabBar,
                    posn_string,
                },
            );
            targets.insert((item_index, close), interaction);
            interaction
        };
        let local_bounds = FrameRect::new(slot.x, 0.0, slot.width, height)
            .expect("rendered tab source slots have valid geometry");
        let mouse_face = slot.mouse_face;
        let appearance = if !mouse_face.is_nil() {
            let Some((_, mouse_face_id)) =
                mouse_faces.iter().find(|(value, _)| *value == mouse_face)
            else {
                last_mouse_face = None;
                let interaction = InteractionId::new(interaction);
                push_coalesced_tab_pointer_run(
                    &mut runs,
                    TabBarPointerRunPlan {
                        local_bounds,
                        col: slot.col,
                        primitive_len: 1,
                        interaction,
                        appearance: None,
                    },
                );
                push_coalesced_tab_hit_region(
                    &mut hit_regions,
                    ChromeHitRegion::new(
                        BandRect::new(slot.x, 0.0, slot.width, height)
                            .expect("rendered tab source slots have valid geometry"),
                        ChromeAction::Presented { interaction },
                    ),
                );
                continue;
            };
            let identity = if let Some((previous_item, previous_end, previous_face, identity)) =
                last_mouse_face
                && previous_item == item_index
                && previous_end == slot.source_char_index
                && previous_face == mouse_face
            {
                identity
            } else {
                let identity = PointerAppearanceRangeId::new(next_appearance);
                next_appearance += 1;
                identity
            };
            last_mouse_face = Some((item_index, slot.source_char_end, mouse_face, identity));
            Some(TabBarPointerAppearancePlan {
                identity,
                kind: TabBarPointerPaintKind::Face,
                hover: PointerDrawMode::Face(*mouse_face_id),
                pressed: PointerDrawMode::Face(*mouse_face_id),
            })
        } else if item.key.as_bare_symbol_name() == Some("add-tab") {
            last_mouse_face = None;
            let identity = *relief_by_item.entry(item_index).or_insert_with(|| {
                let identity = PointerAppearanceRangeId::new(next_appearance);
                next_appearance += 1;
                identity
            });
            let style = image_styles
                .iter()
                .find_map(|(col, style)| (*col == slot.col).then_some(*style))
                .unwrap_or(style);
            Some(TabBarPointerAppearancePlan {
                identity,
                kind: TabBarPointerPaintKind::Image,
                hover: PointerDrawMode::ImageRelief(style.raised),
                pressed: PointerDrawMode::ImageRelief(style.sunken),
            })
        } else {
            last_mouse_face = None;
            None
        };
        let interaction = InteractionId::new(interaction);
        push_coalesced_tab_pointer_run(
            &mut runs,
            TabBarPointerRunPlan {
                local_bounds,
                col: slot.col,
                primitive_len: 1,
                interaction,
                appearance,
            },
        );
        push_coalesced_tab_hit_region(
            &mut hit_regions,
            ChromeHitRegion::new(
                BandRect::new(slot.x, 0.0, slot.width, height)
                    .expect("rendered tab source slots have valid geometry"),
                ChromeAction::Presented { interaction },
            ),
        );
    }

    TabBarPresentedPointerPlan { runs, hit_regions }
}

pub(crate) struct ScratchGcRootScope {
    saved_len: usize,
}

impl ScratchGcRootScope {
    pub(crate) fn new() -> Self {
        Self {
            saved_len: neovm_core::emacs_core::eval::save_scratch_gc_roots(),
        }
    }

    fn root(&self, value: Value) {
        neovm_core::emacs_core::eval::push_scratch_gc_root(value);
    }
}

impl Drop for ScratchGcRootScope {
    fn drop(&mut self) {
        neovm_core::emacs_core::eval::restore_scratch_gc_roots(self.saved_len);
    }
}

/// The tab-bar keymap of a frame, as redisplay builds it.
#[derive(Clone)]
pub(crate) enum TabBarBuild {
    /// Items to lay out.
    Items(BuiltTabBar),
    /// The keymap has no tab-bar items (`tab-bar-format` nil): GNU's
    /// desired tab-bar string is empty and measures 0 px.
    NoItems,
}

pub(crate) fn build_tab_bar_display(
    evaluator: &mut Context,
    frame_id: u64,
    gc_roots: &ScratchGcRootScope,
) -> Option<TabBarBuild> {
    TabBarDisplayBuildRequest::new(frame_id).build(evaluator, gc_roots)
}

pub(crate) fn max_mini_window_lines(evaluator: &Context, frame_rows: f32) -> f32 {
    // GNU reads Vmax_mini_window_height from the C global (xdisp.c:13340), so
    // a live `let` is visible.
    let raw = crate::neovm_bridge::visible_value(
        evaluator,
        crate::fixed_symbols::MAX_MINI_WINDOW_HEIGHT.id(),
    )
    .unwrap_or_else(|| Value::make_float(0.25));
    max_mini_window_lines_from_value(raw, frame_rows)
}

pub(crate) fn max_mini_window_lines_for_buffer<B: LayoutBufferView>(
    evaluator: &Context,
    buffer: &B,
    frame_rows: f32,
) -> f32 {
    let raw = buffer_local_value(buffer, LayoutVar::MaxMiniWindowHeight)
        .or_else(|| {
            crate::neovm_bridge::visible_value(
                evaluator,
                crate::fixed_symbols::MAX_MINI_WINDOW_HEIGHT.id(),
            )
        })
        .unwrap_or_else(|| Value::make_float(0.25));
    max_mini_window_lines_from_value(raw, frame_rows)
}

pub(crate) fn max_mini_window_lines_from_value(raw: Value, frame_rows: f32) -> f32 {
    match raw.kind() {
        neovm_core::emacs_core::value::ValueKind::Float => {
            (frame_rows * raw.as_float().unwrap_or(0.25) as f32).max(1.0)
        }
        neovm_core::emacs_core::value::ValueKind::Fixnum(_) => raw.as_int().unwrap_or(1) as f32,
        _ => 1.0,
    }
}

fn window_chrome_display_origin(kind: WindowChromeKind, selected: bool) -> DisplayOrigin {
    match kind {
        WindowChromeKind::TabLine => DisplayOrigin::TabLine,
        WindowChromeKind::HeaderLine => DisplayOrigin::HeaderLine { selected },
        WindowChromeKind::ModeLine => DisplayOrigin::ModeLine { selected },
    }
}

fn presented_window_chrome_area(kind: WindowChromeKind) -> PresentedWindowChromeArea {
    match kind {
        WindowChromeKind::TabLine => PresentedWindowChromeArea::TabLine,
        WindowChromeKind::HeaderLine => PresentedWindowChromeArea::HeaderLine,
        WindowChromeKind::ModeLine => PresentedWindowChromeArea::ModeLine,
    }
}

#[cfg(test)]
pub(crate) fn window_chrome_row_height_for_face(
    font_metrics: FrameFonts<'_>,
    face: &ResolvedFace,
    fallback_metrics: DisplayRowFallbackMetrics,
) -> f32 {
    window_chrome_row_height_for_face_at_scale(
        font_metrics,
        face,
        fallback_metrics,
        neomacs_display_protocol::DeviceScale::ONE,
    )
}

#[cfg(test)]
pub(crate) fn window_chrome_row_height_for_face_at_scale(
    font_metrics: FrameFonts<'_>,
    face: &ResolvedFace,
    fallback_metrics: DisplayRowFallbackMetrics,
    device_scale: neomacs_display_protocol::DeviceScale,
) -> f32 {
    DisplayRowFaceRealizer::new_with_device_scale(font_metrics, device_scale).row_height_for_face(
        face,
        fallback_metrics.char_width(),
        fallback_metrics.ascent(),
        fallback_metrics.row_height(),
        crate::types::OverlineMargin::GNU_DEFAULT,
    )
}

#[cfg(test)]
#[path = "display_status_line/tests/display_status_line_test.rs"]
mod tests;

/// Carrier park: reset the per-thread chrome eval counters. Generation and
/// fingerprint records live on the engine pass lease, not in thread-local
/// storage.
pub(crate) fn reset_carrier_tls() {
    reset_mode_line_eval_count();
}

/// Debug-only carrier TLS fingerprint.
#[cfg(debug_assertions)]
pub(crate) fn carrier_tls_fingerprint(h: &mut u64) {
    let counts = MODE_LINE_EVAL_COUNT.with(std::cell::Cell::get) as u64
        ^ ((HEADER_LINE_EVAL_COUNT.with(std::cell::Cell::get) as u64) << 8)
        ^ ((TAB_LINE_EVAL_COUNT.with(std::cell::Cell::get) as u64) << 16);
    *h = (*h ^ counts).wrapping_mul(0x0000_0100_0000_01b3);
}
