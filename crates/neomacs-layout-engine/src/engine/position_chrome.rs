//! Query-local chrome measurement, before any Position body reuse.
//!
//! The numeric witness belongs to one engine/Context query. It contains no Lisp
//! values or shared mutable cache; every consumer validates its original owner
//! and complete post-callback input token before using its partition.

use super::*;
use crate::display_frame_output::WindowFrameGeometry;
use crate::display_row::metrics::DisplayRowFallbackMetrics;
use crate::display_status_line::{
    ChromeRowRenderServices, WindowChromeRowsPlan, WindowChromeRowsRenderOutcome,
    WindowChromeRowsRenderState,
};
use crate::font::frame_fonts::FrameFonts;
use crate::output::builder::DisplayOutputBuilder;
use crate::output::window_request::OutputWindowRowCapacity;
use crate::window_output::{
    TextWindowOutputBegin, TextWindowOutputTarget, WindowOutputEmitter, begin_text_window_output,
};
use neovm_core::buffer::LispCharPos1;
use neovm_core::window::DisplayFrameManagerExt;
use neovm_core::window::display::{FontificationSpan, WindowDisplayContextExt};

#[derive(Debug)]
pub(super) enum MeasurementFailure {
    SourceChanged,
    DeferredExit,
}

/// Query-local chrome metrics measured synchronously before a Position query
/// body walk. Private fields guarantee only [`MeasuredPositionChrome::measure`]
/// can produce it; it stays separate from [`SizedChromeMetrics`] and never
/// enters [`AcceptedWindowChromeMetrics`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PositionChromeMetrics {
    window: DisplayWindowId,
    metrics: WindowChromeMetrics,
}

impl PositionChromeMetrics {
    pub(super) const fn display_window(self) -> DisplayWindowId {
        self.window
    }

    pub(super) const fn metrics(self) -> WindowChromeMetrics {
        self.metrics
    }
}

pub(super) struct MeasuredPositionChrome {
    frame: neovm_core::window::FrameId,
    window: neovm_core::window::WindowId,
    buffer: neovm_core::buffer::BufferId,
    after: neovm_core::window::WindowLayoutAttemptFreshness,
    metrics: WindowChromeMetrics,
}

/// Whether chrome measurement changed post-callback freshness inputs
/// (requiring re-collection of `LiveWindowLayoutInputs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChromeInputState {
    Unchanged,
    Changed,
}

struct MeasuredChromeOutcome {
    chrome: MeasuredPositionChrome,
    input_state: ChromeInputState,
}

/// Whether `sync_faces()` observed any face sync work, deferred redisplay flow,
/// or `face_change_count` bump after chrome measurement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FaceSyncState {
    Unchanged,
    Changed,
}

struct ChromeMeasureContext<'a> {
    resolver: &'a super::super::neovm_bridge::FaceResolver,
    font_metrics: FrameFonts<'a>,
    geometry: WindowFrameGeometry,
    face_arena: Option<&'a FrameFaceArena>,
    builder: &'a mut DisplayOutputBuilder,
    pass_records: &'a mut crate::pass_records::PassRecords,
    captured_chrome: &'a mut crate::display_status_line::CapturedChromeOutputs,
}

impl MeasuredPositionChrome {
    fn measure(
        evaluator: &mut neovm_core::emacs_core::Context,
        frame: neovm_core::window::FrameId,
        params: &WindowParams,
        layout_box: WindowLayoutBox,
        ctx: ChromeMeasureContext<'_>,
    ) -> Result<MeasuredChromeOutcome, MeasurementFailure> {
        let ChromeMeasureContext {
            resolver,
            font_metrics,
            geometry,
            face_arena,
            builder,
            pass_records,
            captured_chrome,
        } = ctx;
        let window = neovm_core::window::WindowId(params.window_id as u64);
        let buffer = neovm_core::buffer::BufferId(params.buffer_id);
        let before = evaluator
            .window_layout_attempt_freshness(frame, window, buffer)
            .ok_or(MeasurementFailure::SourceChanged)?;
        // When all three chrome bands are inactive, `WindowChromeRowsRenderRequest`
        // skips every row without entering Lisp or shaping glyphs. Return
        // directly so zero-chrome queries pay no builder/arena/snapshot overhead.
        if params.mode_line_height <= 0.0
            && params.header_line_height <= 0.0
            && params.tab_line_height <= 0.0
        {
            return Ok(MeasuredChromeOutcome {
                chrome: Self {
                    frame,
                    window,
                    buffer,
                    after: before,
                    metrics: WindowChromeMetrics {
                        tab_line_height: 0.0,
                        header_line_height: 0.0,
                        mode_line_height: 0.0,
                    },
                },
                input_state: ChromeInputState::Unchanged,
            });
        }
        let _window_face_scope = resolver.enter_window_scope(
            evaluator.frame_manager().window_parameters_pairs(window),
            Some(window.0),
        );
        let (plan, name) = {
            let source = evaluator
                .buffer_manager()
                .get(buffer)
                .ok_or(MeasurementFailure::SourceChanged)?;
            (
                WindowChromeRowsPlan::new(params, source, resolver),
                source.name_runtime_string_owned(),
            )
        };
        builder.reset();
        let mut face_ids = match face_arena {
            Some(arena) => arena.begin_attempt(),
            None => FrameFaceArena::default().begin_attempt(),
        };
        builder.set_face_attempt(face_ids.clone());
        let mut output = TextWindowOutputTarget::from_builder(builder);
        begin_text_window_output(
            output.reborrow(),
            TextWindowOutputBegin {
                window_id: window.0,
                rows: 3,
                cols: (params.bounds.width / params.char_width.max(1.0))
                    .ceil()
                    .max(1.0) as usize,
                bounds: params.bounds,
                text_bounds: params.text_bounds,
                text_clip_bounds: layout_box.body(),
                selected: params.selected,
                row_capacity: OutputWindowRowCapacity::Growing,
                bidi_paragraph_directions: params.bidi_paragraph_directions,
                text_geometry_units: if params.window_system {
                    neomacs_display_protocol::glyph_matrix::TextGeometryUnits::Pixels
                } else {
                    neomacs_display_protocol::glyph_matrix::TextGeometryUnits::TerminalCells
                },
                content_kind: neovm_core::window::SnapshotContentKind::FullPresentation,
            },
        );
        let mut emitter = WindowOutputEmitter::new_speculative(
            frame,
            window,
            0,
            params.text_bounds.x,
            params.bounds.y,
        );
        let request = plan.render_request(
            params,
            layout_box,
            2,
            geometry.reserve_terminal_right_border_col,
            DisplayRowFallbackMetrics::from_window_defaults(params),
            &name,
        );
        let services = ChromeRowRenderServices::new(
            font_metrics,
            resolver,
            &mut face_ids,
            crate::string_property_snapshot::StringSourceRootScope::Rooted(
                evaluator.owned_root_retainer(),
            ),
            params.overline_margin,
        )
        .with_pending_sync_images(params.pending_sync_images.clone());
        let outcome = request.measure_position(&mut WindowChromeRowsRenderState::new(
            output,
            &mut emitter,
            evaluator,
            services,
            None,
            crate::display_status_line::WindowChromeEvalMode::ReplayOrCapture {
                captured: captured_chrome,
            },
            pass_records,
        ));
        if evaluator.has_mode_line_display_flow() {
            return Err(MeasurementFailure::DeferredExit);
        }
        let (metrics, admission) = match outcome {
            WindowChromeRowsRenderOutcome::Rendered {
                metrics,
                lisp_admission,
            } => (metrics, lisp_admission),
            WindowChromeRowsRenderOutcome::SourceInvalidated => {
                return Err(MeasurementFailure::SourceChanged);
            }
        };
        let after = crate::attempt_freshness::after_span(
            evaluator,
            &before,
            admission,
            crate::attempt_freshness::mode(),
        )
        .ok_or(MeasurementFailure::SourceChanged)?;
        let input_state = if after.as_ref() == &before {
            ChromeInputState::Unchanged
        } else {
            ChromeInputState::Changed
        };
        // Unlike late redisplay chrome, GNU measures BEFORE the body here.
        // Lisp may legitimately change body inputs; the coordinator recollects
        // them after this call when `input_state` is `Changed` or chrome
        // heights shifted. This original AFTER token gates cache admission
        // only; physical body retries never evaluate the chrome again.
        Ok(MeasuredChromeOutcome {
            chrome: Self {
                frame,
                window,
                buffer,
                after: after.into_owned(),
                metrics,
            },
            input_state,
        })
    }

    pub(super) fn validate_owner(
        &self,
        frame: neovm_core::window::FrameId,
        params: &WindowParams,
    ) -> Result<(), MeasurementFailure> {
        if self.frame == frame
            && self.window.0 == params.window_id as u64
            && self.buffer.0 == params.buffer_id
        {
            Ok(())
        } else {
            Err(MeasurementFailure::SourceChanged)
        }
    }

    fn partition<'ctx>(
        &self,
        evaluator: &'ctx neovm_core::emacs_core::Context,
        params: &WindowParams,
        layout: WindowLayoutBox,
        face_sync: FaceSyncState,
    ) -> Option<PositionQueryPartition<'ctx>> {
        let freshness_current = match face_sync {
            FaceSyncState::Unchanged => true,
            FaceSyncState::Changed => {
                evaluator
                    .window_layout_attempt_freshness(self.frame, self.window, self.buffer)
                    .as_ref()
                    == Some(&self.after)
            }
        };
        (self.validate_owner(self.frame, params).is_ok()
            && freshness_current
            && layout.chrome() == self.metrics)
            .then_some(PositionQueryPartition {
                evaluator,
                frame: self.frame,
                window: self.window,
                partition: PositionBodyPartition::measured(layout),
            })
    }

    pub(super) fn position_metrics(&self) -> PositionChromeMetrics {
        PositionChromeMetrics {
            window: DisplayWindowId::new(self.window.0 as i64),
            metrics: self.metrics,
        }
    }
}

/// The measured physical key is separate from the existing complete source,
/// point, collection-read and placement proofs in QueryCache.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PositionBodyPartition {
    chrome: WindowChromeMetrics,
    regions: neovm_core::window::PresentedWindowRegions,
}

impl PositionBodyPartition {
    fn measured(layout: WindowLayoutBox) -> Self {
        Self {
            chrome: layout.chrome(),
            regions: layout.regions(),
        }
    }

    pub(super) fn observed(snapshot: &neovm_core::window::WindowDisplaySnapshot) -> Self {
        Self {
            chrome: WindowChromeMetrics::from_snapshot(snapshot),
            regions: snapshot.regions,
        }
    }
}

/// Native-only admission after the measurement's ORIGINAL owner was checked.
/// The immutable Context borrow prevents a Lisp callback between validation
/// and the cache's exact source/read-journal checks.
#[must_use]
pub(super) struct PositionQueryPartition<'ctx> {
    evaluator: &'ctx neovm_core::emacs_core::Context,
    frame: neovm_core::window::FrameId,
    window: neovm_core::window::WindowId,
    partition: PositionBodyPartition,
}

impl<'ctx> PositionQueryPartition<'ctx> {
    pub(super) fn into_parts(
        self,
    ) -> (
        &'ctx neovm_core::emacs_core::Context,
        neovm_core::window::FrameId,
        neovm_core::window::WindowId,
        PositionBodyPartition,
    ) {
        (self.evaluator, self.frame, self.window, self.partition)
    }
}

static_assertions::assert_not_impl_any!(PositionQueryPartition<'static>: Send, Sync);

/// The same typed request owns normalization and cache/body consumption.
#[derive(Clone, Copy)]
pub(super) struct Request {
    frame: neovm_core::window::FrameId,
    window: neovm_core::window::WindowId,
    target: LispCharPos1,
}

impl Request {
    pub(super) fn new(
        frame: neovm_core::window::FrameId,
        window: neovm_core::window::WindowId,
        target: LispCharPos1,
    ) -> Self {
        Self {
            frame,
            window,
            target,
        }
    }
}

/// Phase 1 (pre-capture) of a `Position` query.
///
/// Typestate enforces that chrome measurement ALWAYS completes outside
/// `CollectionReadScope` before transitioning into [`MeasuredQueryRun`] for the
/// body capture phase, making an unmeasured `Pending` state or chrome reads
/// inside the body's `CollectionReads` certificate unrepresentable at compile
/// time.
pub(super) struct UnmeasuredQueryRun<'run> {
    engine: &'run mut LayoutEngine,
    evaluator: &'run mut neovm_core::emacs_core::Context,
    lisp_ledger: &'run mut super::RedisplayLispLedger,
    request: Request,
}

/// Phase 2 (inside `CollectionReadScope`) of a `Position` query, carrying the
/// completed chrome preparation. Physical body retries borrow it and cannot
/// evaluate chrome again.
struct MeasuredQueryRun<'run> {
    engine: &'run mut LayoutEngine,
    evaluator: &'run mut neovm_core::emacs_core::Context,
    lisp_ledger: &'run mut super::RedisplayLispLedger,
    request: Request,
    prepared: ChromePreparation,
    face_sync: FaceSyncState,
}

enum ChromePreparation {
    RecursiveFormatter,
    Measured {
        chrome: MeasuredPositionChrome,
        inputs: LiveWindowLayoutInputs,
        layout: WindowLayoutBox,
    },
    Refused(MeasurementFailure),
}

impl<'run> UnmeasuredQueryRun<'run> {
    pub(super) fn new(
        engine: &'run mut LayoutEngine,
        evaluator: &'run mut neovm_core::emacs_core::Context,
        lisp_ledger: &'run mut super::RedisplayLispLedger,
        request: Request,
    ) -> Self {
        Self {
            engine,
            evaluator,
            lisp_ledger,
            request,
        }
    }

    /// Execute the complete two-phase `Position` query:
    /// 1. Measure chrome BEFORE opening `CollectionReadScope` (GNU
    ///    `pos_visible_p`, `src/xdisp.c:1732-1770`), so chrome's own Lisp reads
    ///    and mutations never pollute the body's `CollectionReads` certificate.
    /// 2. Enter `CollectionReadScope` to sync faces and either reuse
    ///    `query_cache` / scroll-carried geometry or run the canonical body
    ///    walk with scoped retry reset.
    pub(super) fn execute(
        self,
    ) -> (
        Option<neovm_core::window::WindowLayoutQuery>,
        Option<neovm_core::tagged::collection_reads::CollectionReads>,
    ) {
        let mut measured = self.measure_chrome();
        neovm_core::tagged::collection_reads::capture_normalized_with_retry_for_memo(
            neovm_core::tagged::collection_reads::ReleasableMemoKind::Query,
            &mut measured,
            |run| run.sync_faces(),
            |run, retry_reset| run.read(retry_reset),
        )
    }

    fn measure_chrome(mut self) -> MeasuredQueryRun<'run> {
        let Request {
            frame,
            window,
            target,
        } = self.request;
        self.evaluator.sync_runtime_faces_for_frame(frame);
        let prepared = if neovm_core::emacs_core::xdisp::mode_line_display_active(self.evaluator) {
            ChromePreparation::RecursiveFormatter
        } else {
            match self.measure(frame, window, target) {
                Ok((chrome, inputs, layout)) => ChromePreparation::Measured {
                    chrome,
                    inputs,
                    layout,
                },
                Err(reason) => ChromePreparation::Refused(reason),
            }
        };
        MeasuredQueryRun {
            engine: self.engine,
            evaluator: self.evaluator,
            lisp_ledger: self.lisp_ledger,
            request: self.request,
            prepared,
            face_sync: FaceSyncState::Changed,
        }
    }

    fn measure(
        &mut self,
        frame: neovm_core::window::FrameId,
        window: neovm_core::window::WindowId,
        target: LispCharPos1,
    ) -> Result<
        (
            MeasuredPositionChrome,
            LiveWindowLayoutInputs,
            WindowLayoutBox,
        ),
        MeasurementFailure,
    > {
        let font_inputs = self
            .engine
            .prepare_frame_font_inputs(self.evaluator, frame)
            .ok_or(MeasurementFailure::SourceChanged)?;
        let fonts = self
            .engine
            .realize_frame_fonts(self.evaluator, frame, &font_inputs);
        let path = self
            .evaluator
            .frame_manager()
            .leaf_window_path(frame, window)
            .ok_or(MeasurementFailure::SourceChanged)?;
        let purpose = WindowLayoutWalkPurpose::SynchronousQuery(
            neovm_core::window::WindowLayoutQueryScope::Position { target },
        );
        let accepted = WindowChromeMetricsScope::for_mode(
            FramePresentationMode::InertQuery { window_id: window },
            &self.engine.retained_window_chrome_metrics,
        );
        let inputs = collect_live_window_layout_inputs(
            self.evaluator,
            frame,
            window,
            &path,
            fonts.default_metrics.map(|metrics| metrics.ascent),
            self.engine.font_sizing,
            &accepted,
            None,
            purpose,
            crate::neovm_bridge::WindowParamsFaceResolver::PreparedFrame(&fonts.resolver),
            Some(&font_inputs.bootstrap),
            Some(&self.engine.pending_sync_images),
        )
        .ok_or(MeasurementFailure::SourceChanged)?;
        let geometry = WindowFrameGeometryRequest::new(
            &inputs.window,
            &inputs.frame,
            inputs.main_area_bottom,
            inputs.divider_corner,
        )
        .resolve();
        let layout = WindowLayoutBox::resolve(
            &inputs.window,
            WindowChromeMetrics::from_params(&inputs.window),
            WindowDividerLayout::resolve(&inputs.window, &inputs.frame, geometry),
        );
        let face_epoch = FaceEpoch::new(self.evaluator.face_change_count());
        let face_arena = self
            .engine
            .frame_face_arenas
            .get(&frame)
            .filter(|arena| arena.face_epoch() == face_epoch);
        let measured = MeasuredPositionChrome::measure(
            self.evaluator,
            frame,
            &inputs.window,
            layout,
            ChromeMeasureContext {
                resolver: &fonts.resolver,
                font_metrics: self.engine.fonts.frame_fonts(),
                geometry,
                face_arena,
                builder: &mut self.engine.chrome_measure_builder,
                pass_records: &mut self.engine.pass_records,
                captured_chrome: &mut self.lisp_ledger.captured_chrome_outputs,
            },
        );
        // An invalid-face diagnostic from an earlier row survives a later
        // deferred exit or source refusal, just as in the canonical renderer.
        let invalid = fonts.resolver.take_invalid_face_references();
        log_invalid_face_references(self.evaluator, &invalid);
        let MeasuredChromeOutcome {
            chrome,
            input_state,
        } = measured?;
        if input_state == ChromeInputState::Unchanged
            && chrome.position_metrics().metrics() == layout.chrome()
        {
            self.engine
                .park_prepared_gui_fonts(fonts.resolver, fonts.park_slot);
            return Ok((chrome, inputs, layout));
        }
        // Any Lisp edits or chrome height shifts precede the body observation.
        // Recollect from the original path, refusing replacement of the
        // window/buffer owner.
        let inputs = collect_live_window_layout_inputs(
            self.evaluator,
            frame,
            window,
            &path,
            fonts.default_metrics.map(|metrics| metrics.ascent),
            self.engine.font_sizing,
            &accepted,
            Some(chrome.position_metrics()),
            purpose,
            crate::neovm_bridge::WindowParamsFaceResolver::VerifyShared(&fonts.resolver),
            None,
            Some(&self.engine.pending_sync_images),
        )
        .ok_or(MeasurementFailure::SourceChanged)?;
        self.engine
            .park_prepared_gui_fonts(fonts.resolver, fonts.park_slot);
        chrome.validate_owner(frame, &inputs.window)?;
        let geometry = WindowFrameGeometryRequest::new(
            &inputs.window,
            &inputs.frame,
            inputs.main_area_bottom,
            inputs.divider_corner,
        )
        .resolve();
        let layout = WindowLayoutBox::resolve(
            &inputs.window,
            chrome.position_metrics().metrics(),
            WindowDividerLayout::resolve(&inputs.window, &inputs.frame, geometry),
        );
        Ok((chrome, inputs, layout))
    }
}

impl<'run> MeasuredQueryRun<'run> {
    fn sync_faces(&mut self) {
        let before = self.evaluator.face_change_count();
        let synced = self
            .evaluator
            .sync_runtime_faces_for_frame(self.request.frame);
        self.face_sync = if !synced
            && !self.evaluator.redisplay_hook_flow_pending()
            && !self.evaluator.has_mode_line_display_flow()
            && self.evaluator.face_change_count() == before
        {
            FaceSyncState::Unchanged
        } else {
            FaceSyncState::Changed
        };
    }

    fn read(
        &mut self,
        retry_reset: &mut neovm_core::tagged::collection_reads::CaptureRetryReset<'_>,
    ) -> Option<neovm_core::window::WindowLayoutQuery> {
        let Request {
            frame,
            window,
            target,
        } = self.request;
        let scope = neovm_core::window::WindowLayoutQueryScope::Position { target };
        let chrome = match &self.prepared {
            ChromePreparation::Refused(MeasurementFailure::DeferredExit) => return None,
            // When chrome `:eval` mutated the buffer or window tree (e.g. a
            // timer or mode-line `:eval` split/resized a sibling window),
            // discard only the pre-measured chrome partition and fall through
            // to the canonical single-window walk with fresh live inputs
            // (matching GNU `pos_visible_p`, issue #1144).
            ChromePreparation::Refused(MeasurementFailure::SourceChanged)
            | ChromePreparation::RecursiveFormatter => None,
            ChromePreparation::Measured {
                chrome,
                inputs,
                layout,
            } => {
                if let Some(partition) =
                    chrome.partition(self.evaluator, &inputs.window, *layout, self.face_sync)
                {
                    if let Some(query) = self.engine.query_cache.get_position(partition, target) {
                        self.engine.query_body_cache_state = QueryBodyCacheState::Reused;
                        return Some(query);
                    }
                    if let Some(query) = try_reuse_published_redisplay_snapshot_for_position(
                        self.evaluator,
                        &self.engine.frame_visual_histories,
                        frame,
                        window,
                        &inputs.window,
                        *layout,
                        target,
                    ) {
                        self.engine.query_body_cache_state = QueryBodyCacheState::Reused;
                        return Some(query);
                    }
                    if let Some(query) = try_reuse_scroll_carried_position_query(
                        self.evaluator,
                        frame,
                        window,
                        &inputs.window,
                        *layout,
                        target,
                    ) {
                        self.engine.query_body_cache_state = QueryBodyCacheState::Reused;
                        return Some(query);
                    }
                }
                Some(chrome)
            }
        };
        self.engine
            .layout_frame_rust_with_face_services(
                self.evaluator,
                frame,
                LayoutPurpose::SynchronousQuery {
                    window_id: window,
                    scope,
                },
                None,
                #[cfg(test)]
                None,
                &rows_face_services::NoopFaceServiceFactory,
                chrome,
                Some(self.lisp_ledger),
                Some(retry_reset),
            )
            .into_query()
    }
}

/// Reuse a fresh scroll-carried viewport (or overlap prefix) snapshot for a
/// `WindowLayoutQueryScope::Position` query AFTER `MeasuredPositionChrome` has
/// evaluated chrome and verified post-chrome freshness.
///
/// Shares the `#840` Wave 3 point-freshness gate (`fresh_scroll_carried_snapshot_for_motion`),
/// which enforces `SnapshotFontificationStatus::Satisfied`, and fails closed on
/// any hscroll, vscroll, line numbers, top chrome, chrome/region mismatch, or
/// missing point coverage.
fn try_reuse_scroll_carried_position_query(
    evaluator: &neovm_core::emacs_core::Context,
    frame: neovm_core::window::FrameId,
    window: neovm_core::window::WindowId,
    params: &WindowParams,
    layout: WindowLayoutBox,
    target: LispCharPos1,
) -> Option<neovm_core::window::WindowLayoutQuery> {
    if params.hscroll != 0
        || params.vscroll != 0
        || params.display_line_numbers != crate::types::DisplayLineNumbersMode::Off
        || layout.chrome().header_line_height != 0.0
        || layout.chrome().tab_line_height != 0.0
    {
        return None;
    }
    let buf_id = neovm_core::buffer::BufferId(params.buffer_id);
    let current =
        evaluator.window_display_snapshot_freshness_at_live_point(frame, window, buf_id)?;
    let carried = evaluator.fresh_scroll_carried_snapshot_for_motion_span(
        frame,
        window,
        buf_id,
        &current,
        FontificationSpan::PrefixThrough(target),
    )?;
    if carried.window_id != window
        || !carried.regions_materialized
        || carried.line_number_cols != 0
        || WindowChromeMetrics::from_snapshot(&carried) != layout.chrome()
        || carried.regions != layout.regions()
    {
        return None;
    }
    let window_start = crate::coords::layout_i64_char_pos_to_lisp_char_pos(params.window_start);
    let first_row = carried.rows.first()?;
    if first_row.start_buffer_pos != Some(window_start) {
        return None;
    }
    let zv = crate::coords::layout_i64_char_pos_to_lisp_char_pos(params.walk_end_charpos().get());
    let body_height = layout.regions().text_body.height.round().max(1.0) as i64;
    let target_covered = if let Some(pt) = carried.point_for_buffer_pos(target) {
        carried.row_has_points(pt.row)
            && pt.role != neovm_core::window::DisplayPointRole::OverlaidMarker
    } else {
        let last_visible = carried
            .rows
            .iter()
            .take_while(|row| row.y - first_row.y < body_height)
            .last()?;
        let covers_viewport = last_visible
            .y
            .saturating_add(last_visible.height)
            .saturating_sub(first_row.y)
            >= body_height
            || last_visible.end_buffer_pos == Some(zv);
        covers_viewport && last_visible.end_buffer_pos.is_some_and(|end| target > end)
    };
    if !target_covered {
        return None;
    }
    let query_end = carried
        .rows
        .iter()
        .take_while(|row| row.y - first_row.y < body_height)
        .filter_map(|row| row.end_buffer_pos)
        .last()
        .unwrap_or(window_start);
    Some(neovm_core::window::WindowLayoutQuery::new(
        query_end,
        Some((*carried).clone()),
    ))
}

/// Reuse the window's own published `redisplay_snapshot` for a
/// `WindowLayoutQueryScope::Position` query AFTER `MeasuredPositionChrome` has
/// freshly measured chrome and proved that `layout.chrome()` and
/// `layout.regions()` are unchanged.
///
/// Unlike `try_reuse_scroll_carried_position_query`, this covers the common
/// same-viewport point-motion case (e.g. `C-n` / `C-p` / `pos-visible-in-window-p`
/// / `posn-at-point` with a dynamic `:eval` mode-line, preserved non-zero
/// `vscroll`, and non-face overlays such as `after-string` without explicit
/// `cursor` properties).
fn try_reuse_published_redisplay_snapshot_for_position(
    evaluator: &neovm_core::emacs_core::Context,
    frame_visual_histories: &super::FrameVisualHistories,
    frame: neovm_core::window::FrameId,
    window: neovm_core::window::WindowId,
    params: &WindowParams,
    layout: WindowLayoutBox,
    target: LispCharPos1,
) -> Option<neovm_core::window::WindowLayoutQuery> {
    if params.display_line_numbers != crate::types::DisplayLineNumbersMode::Off {
        return None;
    }
    let buf_id = neovm_core::buffer::BufferId(params.buffer_id);
    let (snapshot, query_end) =
        super::retained_rows_query::fresh_published_redisplay_snapshot_for_point_move(
            evaluator,
            frame_visual_histories,
            frame,
            window,
            buf_id,
        )?;
    if WindowChromeMetrics::from_snapshot(&snapshot) != layout.chrome()
        || snapshot.regions != layout.regions()
        || snapshot.position_hidden_by_hscroll(target)
    {
        return None;
    }
    Some(neovm_core::window::WindowLayoutQuery::new(
        query_end,
        Some((*snapshot).clone()),
    ))
}
