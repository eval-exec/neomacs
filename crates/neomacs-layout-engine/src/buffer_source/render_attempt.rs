//! Buffer source render-attempt state, retry, and publish lifecycle.

use crate::buffer_source::tail_render::{
    BufferSourcePostLoopRenderOutcome, BufferSourceRetryBounds,
};
use crate::buffer_source::window_source::ResolvedWindowStart;
use crate::coords::layout_i64_char_pos_to_lisp_char_pos;
use crate::display_face_policy::WindowBlankFaces;
use crate::display_frame_output::FrameOutputOwner;
use crate::display_row::face_environment::WindowFaces;
use crate::display_row::face_state::DisplayRowMeasurementMode;
use crate::display_row::source_render::{TextRowOutputRenderState, TextRowSourceRenderState};
use crate::display_text_window_row_lifecycle::{
    ForcedStartPointTarget, TextWindowBeginRequest, TextWindowCursorEffectsRequest,
    TextWindowVisibilityRetryOutcome,
};
use crate::font::frame_fonts::FrameFonts;
use crate::frame_face_arena::FrameFaceAttempt;
use crate::incremental_layout::ReusedMatrixRows;
use crate::layout_effect::{LayoutEffect, WindowScrollEffect, WindowScrollHookSite};
use crate::types::WindowParams;
use crate::viewport_resolution::ViewportDecision;
use crate::window_output::{
    TextWindowOutputRetryCheckpoint, TextWindowOutputTarget, TextWindowRedisplayPositions,
    WindowOutputEmitter, capture_text_window_retry_checkpoint,
    restore_text_window_retry_checkpoint,
};
use neovm_core::buffer::TextPositionAnchor;
use neovm_core::emacs_core::Context;
use neovm_core::emacs_core::xdisp::XdispContextExt;
use neovm_core::window::display::WindowDisplayContextExt;
use neovm_core::window::{FrameId, WindowId, WindowPresentationSnapshot};

/// Original source evidence selected by the walk that actually produced rows.
#[derive(Clone, Debug)]
pub(crate) enum BodySourceWalk {
    Canonical,
    Unchanged(crate::cursor_source_dependencies::CursorSourceDependencies),
    Partial(crate::cursor_source_dependencies::CursorSourceDependencies),
}

/// Projected measurements and echo substitution are not live-window rows.
#[derive(Clone, Debug)]
pub(crate) enum ProducedSnapshotIdentity {
    Live(neovm_core::window::WindowDisplaySnapshotFreshness),
    /// An explicit TextExtent query measures its own source without installing
    /// it in the live window or granting retained live-position authority.
    ProjectedTextExtent,
    InactiveEchoArea,
}
impl ProducedSnapshotIdentity {
    pub(crate) fn into_freshness(
        self,
    ) -> Option<neovm_core::window::WindowDisplaySnapshotFreshness> {
        match self {
            Self::Live(token) => Some(token),
            Self::ProjectedTextExtent | Self::InactiveEchoArea => None,
        }
    }
}

/// Retention signature for a window pass.
///
/// Full-frame `Redisplay`/`Snapshot` passes carry a [`RetainedWindowKey`] so
/// incremental fast paths and post-seal retention can validate reuse. Inert
/// single-window queries (`SynchronousQuery`, `MiniPreparation`) discard all
/// retained state on exit and never construct or hash a key.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WindowRetentionKey {
    Retained(crate::incremental_layout::RetainedWindowKey),
    InertQuery,
}

impl WindowRetentionKey {
    pub(crate) fn into_retained(self) -> Option<crate::incremental_layout::RetainedWindowKey> {
        match self {
            Self::Retained(key) => Some(key),
            Self::InertQuery => None,
        }
    }

    pub(crate) fn set_point(&mut self, point_charpos: i64) {
        if let Self::Retained(key) = self {
            key.point = point_charpos;
        }
    }
}

/// Body admission ends before GNU's late chrome callbacks. Original row inputs
/// remain unchanged in this certificate even if chrome makes them stale.
#[derive(Debug)]
pub(crate) struct CompletedBodyCertificate {
    pub(crate) attempt: neovm_core::window::WindowLayoutAttemptFreshness,
    pub(crate) key: WindowRetentionKey,
    pub(crate) freshness: ProducedSnapshotIdentity,
    pub(crate) buffer_modiff: i64,
    pub(crate) sources: crate::cursor_source_dependencies::CursorSourceDependencies,
}
impl std::ops::Deref for CompletedBodyCertificate {
    type Target = neovm_core::window::WindowLayoutAttemptFreshness;
    fn deref(&self) -> &Self::Target {
        &self.attempt
    }
}

pub(crate) struct BodyCompletionRequest<'a> {
    capture: &'a mut crate::cursor_source_dependencies::Capture,
    expected: neovm_core::window::WindowLayoutAttemptFreshness,
    key: WindowRetentionKey,
    freshness: ProducedSnapshotIdentity,
    buffer_modiff: i64,
    walk: BodySourceWalk,
}
impl<'a> BodyCompletionRequest<'a> {
    pub(crate) fn new(
        capture: &'a mut crate::cursor_source_dependencies::Capture,
        expected: neovm_core::window::WindowLayoutAttemptFreshness,
        key: WindowRetentionKey,
        freshness: ProducedSnapshotIdentity,
        buffer_modiff: i64,
        walk: BodySourceWalk,
    ) -> Self {
        Self {
            capture,
            expected,
            key,
            freshness,
            buffer_modiff,
            walk,
        }
    }

    fn reborrow(&mut self) -> BodyCompletionRequest<'_> {
        BodyCompletionRequest::new(
            self.capture,
            self.expected.clone(),
            self.key.clone(),
            self.freshness.clone(),
            self.buffer_modiff,
            self.walk.clone(),
        )
    }

    pub(crate) fn is_ordinary_cursor_source(&self) -> bool {
        self.capture.is_ordinary()
    }

    /// Check whether `after` matches this attempt's inputs after `force_start`
    /// clamped point to `point_lisp` (and nothing else mutated during
    /// `pre-redisplay-function`).
    pub(crate) fn matches_after_force_start_point_clamp(
        &self,
        after: &neovm_core::window::WindowLayoutAttemptFreshness,
        point_lisp: neovm_core::buffer::LispCharPos1,
    ) -> bool {
        self.expected
            .with_clamped_window_point(point_lisp)
            .remains_valid_across(
                after,
                neovm_core::window::WindowLayoutLispBoundary::BufferBody,
            )
    }

    /// Advance this attempt's point certificates after an in-place
    /// `force_start` point clamp was validated against live inputs.
    pub(crate) fn advance_for_force_start_point_clamp(
        &mut self,
        point_charpos: i64,
        point_lisp: neovm_core::buffer::LispCharPos1,
    ) {
        self.expected = self.expected.with_clamped_window_point(point_lisp);
        self.key.set_point(point_charpos);
        if let ProducedSnapshotIdentity::Live(ref mut token) = self.freshness {
            token.window.point = point_lisp;
        }
    }

    pub(crate) fn complete(
        &mut self,
        attempt: neovm_core::window::WindowLayoutAttemptFreshness,
    ) -> Option<CompletedBodyCertificate> {
        if !self.expected.remains_valid_across(
            &attempt,
            neovm_core::window::WindowLayoutLispBoundary::BufferBody,
        ) {
            return None;
        }
        if let BodySourceWalk::Unchanged(old) | BodySourceWalk::Partial(old) = &self.walk
            && !old.unchanged()
        {
            return None;
        }
        let observed = self.capture.seal_completed_body()?;
        let sources = match &self.walk {
            BodySourceWalk::Canonical => observed,
            BodySourceWalk::Unchanged(old) => old.clone(),
            BodySourceWalk::Partial(old) => old.after_partial_walk(observed)?,
        };
        Some(CompletedBodyCertificate {
            attempt,
            key: self.key.clone(),
            freshness: self.freshness.clone(),
            buffer_modiff: self.buffer_modiff,
            sources,
        })
    }
}

pub(crate) struct BufferSourceOutputState<'emit> {
    output: TextWindowOutputTarget<'emit>,
    evaluator: &'emit mut Context,
}

pub(crate) struct BufferSourceRenderAttemptContext<
    'a,
    'face,
    FS: crate::neovm_bridge::FaceServices = crate::neovm_bridge::FaceResolver,
> {
    output: BufferSourceOutputState<'a>,
    font_metrics: FrameFonts<'a>,
    face_resolver: &'face FS,
    face_attempt: FrameFaceAttempt,
    window_snapshot: &'a mut Option<WindowPresentationSnapshot>,
    body_completion: BodyCompletionRequest<'a>,
    chrome_eval_mode: crate::display_status_line::WindowChromeEvalMode<'a>,
    saved_force_start_point:
        &'a mut Option<neovm_core::emacs_core::eval::ForceStartSavedBufferPoint>,
}

/// Which live window state may be published by a completed row walk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WindowPositionPublication {
    #[default]
    Redisplay,
    /// GNU renderer-inert snapshot: use the exact live viewport without
    /// publishing starts/ends or entering scroll hooks, while rendering fresh
    /// chrome. This numeric policy is local to an exclusively borrowed row
    /// producer; independent mutators share no Lisp owner or mutable cache.
    Snapshot,
    /// This logical redisplay already acknowledged the window's scroll hook.
    /// Physical convergence retries may still commit a corrected live start,
    /// but they must not replay the Lisp callback.
    RedisplayResumedScrollHook,
    /// GNU has acknowledged conservative/recenter sites but the EOB after-
    /// string still has no cursor row. Finish at its bounded fallback without
    /// replaying either semantic callback during physical convergence.
    RedisplayMiniEobFallback,
    /// Redisplay's preliminary GNU `resize_mini_window` measurement.
    ///
    /// The row walk is lifted to `max-mini-window-height`. If it reaches ZV,
    /// point visibility relative to the old physical one-line allocation must
    /// not scroll the start chosen by the resize measurement.
    RedisplayMinibufferMeasurement,
    /// GNU's inactive echo-area walk temporarily substitutes the echo buffer
    /// without entering redisplay_window. It publishes neither the temporary
    /// start/end nor a window-scroll-functions effect to the live minibuffer.
    InactiveEchoArea,
    /// A GNU `window-end`/`vertical-motion`-style logical query. It walks from
    /// the exact live start and preserves the accepted chrome partition.
    SynchronousQueryEnd,
    /// A GNU text-extent query may measure a source buffer other than the
    /// live window's buffer. Its positions belong only to the query result.
    SynchronousQueryTextExtent,
    /// A GNU `pos-visible-in-window-p` / `posn-at-point` query. Unlike
    /// `window-end`, this path re-evaluates and measures the chrome formats
    /// before laying out the body, exactly as `pos_visible_p` does. A measured
    /// height that differs from the reserved one triggers the normal
    /// `WindowChrome` relayout so the text-area bounds come from the new row.
    SynchronousQueryPosition,
}

impl WindowPositionPublication {
    /// A logical `window-end` query walks from the live start marker exactly.
    ///
    /// Redisplay may resolve a different source start to keep point visible;
    /// GNU `Fwindow_end` does not run that viewport policy.
    pub(crate) const fn uses_exact_window_start(self) -> bool {
        matches!(
            self,
            Self::Snapshot
                | Self::InactiveEchoArea
                | Self::SynchronousQueryEnd
                | Self::SynchronousQueryTextExtent
                | Self::SynchronousQueryPosition
        )
    }

    /// Query walks publish no redisplay positions. Only Position queries
    /// additionally remeasure chrome.
    pub(crate) const fn is_synchronous_query(self) -> bool {
        matches!(
            self,
            Self::SynchronousQueryEnd
                | Self::SynchronousQueryTextExtent
                | Self::SynchronousQueryPosition
        )
    }

    /// Whether the query must evaluate and measure chrome before trusting the
    /// text-area partition (GNU `pos_visible_p`, src/xdisp.c:1732-1770).
    /// `window-end` deliberately keeps the accepted chrome metrics instead.
    pub(crate) const fn remeasures_chrome(self) -> bool {
        matches!(self, Self::SynchronousQueryPosition)
    }

    pub(crate) const fn keeps_complete_minibuffer_measurement_start(self) -> bool {
        matches!(self, Self::RedisplayMinibufferMeasurement)
    }

    /// Commit the candidate start before entering any Lisp-backed layout
    /// service, matching GNU `redisplay_window`'s force/scroll/recenter sites.
    pub(crate) fn publish_window_start(
        self,
        evaluator: &mut Context,
        frame_id: FrameId,
        window_id: WindowId,
        window_start: ResolvedWindowStart,
    ) -> Option<LayoutEffect> {
        let window_start_lisp = layout_i64_char_pos_to_lisp_char_pos(window_start.get());
        match self {
            Self::Redisplay => {
                let commit = evaluator.publish_redisplay_window_start(
                    frame_id,
                    window_id,
                    window_start_lisp,
                );
                if commit.runs_window_scroll_functions()
                    && evaluator.window_scroll_functions_may_run(window_id)
                {
                    return Some(LayoutEffect::RunWindowScrollFunctions(
                        WindowScrollEffect::new(WindowScrollHookSite::new(window_id, window_start)),
                    ));
                }
            }
            Self::RedisplayResumedScrollHook
            | Self::RedisplayMinibufferMeasurement
            | Self::RedisplayMiniEobFallback => {
                let _ = evaluator.publish_redisplay_window_start(
                    frame_id,
                    window_id,
                    window_start_lisp,
                );
            }
            Self::Snapshot
            | Self::InactiveEchoArea
            | Self::SynchronousQueryEnd
            | Self::SynchronousQueryTextExtent
            | Self::SynchronousQueryPosition => {}
        }
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferSourceRedisplayPublishRequest {
    frame_id: FrameId,
    window_id: WindowId,
    buffer_z: TextPositionAnchor,
    publication: WindowPositionPublication,
}

// Built and consumed once per layout attempt on the frame hot path; boxing
// the large variant would add a heap allocation per attempt.
#[allow(clippy::large_enum_variant)]
/// Producer-certified vertical translation proof for cached query geometry.
///
/// Only [`Self::Exact`] certifies integer vertical translation and may carry
/// clean source-line restart rows; fractional row heights, fractional
/// `line-spacing`, fractional `text_y`, or walks exceeding 256 rows degrade
/// to [`Self::Inexact`] with no restart rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum QueryTranslationProof {
    #[default]
    Inexact,
    Exact {
        restart_rows: Vec<(neovm_core::buffer::LispCharPos1, i64)>,
    },
}

impl QueryTranslationProof {
    pub(crate) fn is_exact(&self) -> bool {
        matches!(self, Self::Exact { .. })
    }

    pub(crate) fn restart_rows(&self) -> &[(neovm_core::buffer::LispCharPos1, i64)] {
        match self {
            Self::Inexact => &[],
            Self::Exact { restart_rows } => restart_rows,
        }
    }

    pub(crate) fn retain_restart_rows(
        &mut self,
        f: impl FnMut(&(neovm_core::buffer::LispCharPos1, i64)) -> bool,
    ) {
        if let Self::Exact { restart_rows } = self {
            restart_rows.retain(f);
        }
    }

    pub(crate) fn normalize_restart_rows(&mut self, max_rows: usize) {
        if let Self::Exact { restart_rows } = self {
            restart_rows.sort_unstable_by_key(|(_, index)| *index);
            restart_rows.dedup_by_key(|(_, index)| *index);
            restart_rows.truncate(max_rows);
        }
    }
}

#[derive(Debug)]
pub(crate) enum BufferSourceRenderAttemptOutcome {
    Skipped,
    /// A position query had no body under the retained partition. Measure
    /// chrome anyway so a shrinking row can restore usable body space.
    EmptyBodyChromeMeasured {
        measured: crate::window_layout::WindowChromeMetrics,
        freshness_before_chrome: CompletedBodyCertificate,
        chrome_lisp_admission: crate::attempt_freshness::LayoutLispAdmission,
    },
    /// Pre-chrome body-certificate validation failed (body inputs or replay
    /// certificate no longer match the live window/buffer projection).
    LogicalInputsChanged,
    /// Window chrome evaluation (`mode-line-format`, `header-line-format`, or
    /// `tab-line-format`) invalidated the window's live source projection.
    ChromeSourceInvalidated,
    /// The overlay view cannot certify the completed walk: either a range view
    /// was exhausted/underflowed, or a live view went stale after Lisp mutated
    /// overlays mid-attempt. The checkpoint was restored; the leaf retries.
    OverlayViewUnusable(crate::neovm_bridge::OverlayViewUnusable),
    /// Actual EOB producer rows did not admit point. The evaluator-owned GNU
    /// mini redisplay must visit its bounded conservative/recenter sites.
    GnuMiniEobCursorUnavailable {
        boundary: crate::buffer_source::tail_render::GnuMiniEobSourceBoundary,
    },
    Retry {
        window_start: i64,
        tall_point_row_settled: bool,
    },
    /// Resolve a viewport decision that cannot finish inside the row producer:
    /// either measure more display rows from a transient, unpublished probe or
    /// place the final start relative to point through core display motion.
    ResolveViewport {
        decision: ViewportDecision,
    },
    /// The window start is forced (GNU `w->force_start`): keep it and re-lay
    /// with POINT moved to the last fully-visible position instead of
    /// recomputing the start around point (GNU redisplay_window's
    /// force_start branch moves point when the cursor row is off-window).
    RetryPointIntoWindow {
        /// Layout 0-based charpos point should move to.
        point_charpos: i64,
        /// Whether `pre-redisplay-function` dirtied live inputs so the retry
        /// must re-collect `WindowParams` / `BufferSnapshot` before re-walking.
        re_collect_live_inputs: bool,
    },
    /// A bounded fast-path walk failed its post-walk validation
    /// (`ScrollReplay::expected_walk`): the regenerated span did not sync back
    /// up with the reused rows. The caller must re-lay this window with no
    /// replay plan; the checkpoint was already restored.
    ReplayMispredicted,
    /// The copied sync horizon ended before exact synchronization. The window
    /// render request consumes this before tail/chrome/end publication and
    /// retries using the same prepared buffer, without repeating Lisp hooks.
    SyncSourceHorizonExhausted {
        /// Still-unconsumed replay; boxed only on rare artificial exhaustion.
        /// No eager per-frame clone or new Lisp owner/cache is introduced.
        replay: Option<Box<crate::incremental_layout::ScrollReplay>>,
    },
    /// A synchronous query needs more source, before any EOB publication.
    QuerySourceHorizonExhausted,
    /// Actual GUI row production exceeded the semantic desired-matrix capacity.
    /// The coordinator owns scale growth and geometry recollection.
    GlyphMatrixCapacityExhausted,
    Finished {
        redisplay_positions: TextWindowRedisplayPositions,
        query_translation_proof: QueryTranslationProof,
        query_row_coverage: QueryRowCoverage,
        /// Whether this source policy admits a stop inside an ordinary target
        /// glyph. Completed viewport metrics cannot certify such a prefix.
        query_target_prefix_policy: bool,
        window_end_record: neovm_core::window::WindowEndRecord,
        /// Exact canonical inputs after body production and immediately before
        /// GNU's late `display_mode_lines` phase enters Lisp.
        freshness_before_chrome: CompletedBodyCertificate,
        /// Proven native chrome can pass the same complete token through the
        /// subsequent snapshot publication. All live formatters remain fresh.
        chrome_lisp_admission: crate::attempt_freshness::LayoutLispAdmission,
        /// The exact window-local faces of the blanks of this accepted body.
        /// Late TTY padding must consume this artifact rather than
        /// independently falling back to the frame default.
        blank_faces: WindowBlankFaces,
        /// Whether this window took the Phase 1 cursor-only fast path (body rows
        /// reused verbatim) rather than a full body walk.
        cursor_only: bool,
        /// Exact matrix rows installed from an incremental replay.  A localized
        /// edit can reuse rows on both sides of its regenerated span, so a
        /// prefix count cannot faithfully carry this provenance.
        reused_matrix_rows: Option<ReusedMatrixRows>,
        /// Pixel extent this accepted walk reserved for the line-number field
        /// (`LineNumberFieldLayout::extent`), zero when it reserved none.  The
        /// window metadata is published after the walk returns, so the accepted
        /// outcome is the only carrier that has already seen the measurement.
        line_number_field_width: f32,
    },
}

/// Numeric coverage of this attempt's final row. A target prefix answers only
/// its own position and cannot certify row completion or viewport placement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum QueryRowCoverage {
    #[default]
    Complete,
    TargetPrefix,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BufferSourceRetryPlan {
    window_id: i64,
    window_start: i64,
    point_charpos: i64,
    charpos_end: i64,
    rendered_rows_len: usize,
    retry_bounds: BufferSourceRetryBounds,
    retry: TextWindowVisibilityRetryOutcome,
}

impl<'emit> BufferSourceOutputState<'emit> {
    pub(crate) fn from_parts(
        output: TextWindowOutputTarget<'emit>,
        evaluator: &'emit mut Context,
    ) -> Self {
        Self { output, evaluator }
    }

    fn reborrow(&mut self) -> BufferSourceOutputState<'_> {
        BufferSourceOutputState::from_parts(self.output.reborrow(), self.evaluator)
    }

    pub(crate) fn capture_retry_checkpoint(&mut self) -> TextWindowOutputRetryCheckpoint {
        capture_text_window_retry_checkpoint(self.output.reborrow())
    }

    pub(crate) fn restore_retry_checkpoint(&mut self, checkpoint: TextWindowOutputRetryCheckpoint) {
        restore_text_window_retry_checkpoint(self.output.reborrow(), checkpoint);
    }

    pub(crate) fn evaluator(&mut self) -> &mut Context {
        self.evaluator
    }

    pub(crate) fn output_target(&mut self) -> TextWindowOutputTarget<'_> {
        self.output.reborrow()
    }

    pub(crate) fn evaluator_mut(&mut self) -> &mut Context {
        self.evaluator
    }

    pub(crate) fn into_parts(self) -> (TextWindowOutputTarget<'emit>, &'emit mut Context) {
        (self.output, self.evaluator)
    }

    pub(crate) fn install_cursor_effects(&mut self, params: &WindowParams) -> bool {
        TextWindowCursorEffectsRequest::new(
            params.window_id,
            params
                .cursor_effects
                .as_ref()
                .map(|effects| effects.as_ref().clone()),
        )
        .install_and_apply(self.output.reborrow())
    }

    pub(crate) fn begin_text_window_output(
        &mut self,
        begin_request: TextWindowBeginRequest,
    ) -> WindowOutputEmitter {
        begin_request.begin_and_apply(self.output.reborrow(), self.evaluator)
    }

    pub(crate) fn source_render_state<'output, FS: crate::neovm_bridge::FaceServices>(
        &'output mut self,
        output_emitter: &'output mut WindowOutputEmitter,
        font_metrics: FrameFonts<'output>,
        measurement_mode: DisplayRowMeasurementMode,
        overline_margin: crate::types::OverlineMargin,
        faces: WindowFaces<'output, FS>,
        pending_sync_images: Option<crate::types::PendingSyncImageQueue>,
    ) -> TextRowSourceRenderState<'output, FS> {
        TextRowSourceRenderState::from_output_render(
            TextRowOutputRenderState::from_parts(
                self.output.reborrow(),
                output_emitter,
                self.evaluator,
            )
            .with_pending_sync_images(pending_sync_images),
            font_metrics,
            measurement_mode,
            overline_margin,
            faces,
        )
    }
}

impl<'a, 'face, FS: crate::neovm_bridge::FaceServices>
    BufferSourceRenderAttemptContext<'a, 'face, FS>
{
    pub(crate) fn new(
        output: TextWindowOutputTarget<'a>,
        evaluator: &'a mut Context,
        font_metrics: FrameFonts<'a>,
        face_resolver: &'face FS,
        face_attempt: FrameFaceAttempt,
        window_snapshot: &'a mut Option<WindowPresentationSnapshot>,
        body_completion: BodyCompletionRequest<'a>,
        chrome_eval_mode: crate::display_status_line::WindowChromeEvalMode<'a>,
        saved_force_start_point: &'a mut Option<
            neovm_core::emacs_core::eval::ForceStartSavedBufferPoint,
        >,
    ) -> Self {
        Self {
            output: BufferSourceOutputState::from_parts(output, evaluator),
            font_metrics,
            face_resolver,
            face_attempt,
            window_snapshot,
            body_completion,
            chrome_eval_mode,
            saved_force_start_point,
        }
    }

    pub(crate) fn from_frame_output_owner(
        frame_output: &'a mut FrameOutputOwner,
        evaluator: &'a mut Context,
        font_metrics: FrameFonts<'a>,
        face_resolver: &'face FS,
        face_attempt: FrameFaceAttempt,
        window_snapshot: &'a mut Option<WindowPresentationSnapshot>,
        body_completion: BodyCompletionRequest<'a>,
        chrome_eval_mode: crate::display_status_line::WindowChromeEvalMode<'a>,
        saved_force_start_point: &'a mut Option<
            neovm_core::emacs_core::eval::ForceStartSavedBufferPoint,
        >,
    ) -> Self {
        Self::new(
            frame_output.text_window_output_target(),
            evaluator,
            font_metrics,
            face_resolver,
            face_attempt,
            window_snapshot,
            body_completion,
            chrome_eval_mode,
            saved_force_start_point,
        )
    }

    /// Borrow the same prepared leaf for one unpublished physical retry. The
    /// face attempt is the existing attempt-owned lineage; no Lisp cache or
    /// cross-mutator state is created by this borrow.
    pub(crate) fn reborrow(&mut self) -> BufferSourceRenderAttemptContext<'_, 'face, FS> {
        BufferSourceRenderAttemptContext {
            output: self.output.reborrow(),
            font_metrics: self.font_metrics.reborrow(),
            face_resolver: self.face_resolver,
            face_attempt: self.face_attempt.clone(),
            window_snapshot: self.window_snapshot,
            body_completion: self.body_completion.reborrow(),
            chrome_eval_mode: self.chrome_eval_mode.reborrow(),
            saved_force_start_point: self.saved_force_start_point,
        }
    }

    pub(crate) fn output_mut(&mut self) -> &mut BufferSourceOutputState<'a> {
        &mut self.output
    }

    pub(crate) fn realized_face_for_display(
        &mut self,
        face: crate::neovm_bridge::ResolvedFace,
    ) -> crate::neovm_bridge::DisplayRealizedFace {
        self.face_resolver
            .realized_for_display(face, self.output.evaluator())
    }

    pub(crate) fn face_services(&self) -> &FS {
        self.face_resolver
    }

    pub(crate) fn with_face_services<R>(&mut self, f: impl FnOnce(&FS, FrameFonts<'_>) -> R) -> R {
        f(self.face_resolver, self.font_metrics.reborrow())
    }

    pub(crate) fn into_parts(
        self,
    ) -> (
        BufferSourceOutputState<'a>,
        FrameFonts<'a>,
        &'face FS,
        FrameFaceAttempt,
        &'a mut Option<WindowPresentationSnapshot>,
        BodyCompletionRequest<'a>,
        crate::display_status_line::WindowChromeEvalMode<'a>,
        &'a mut Option<neovm_core::emacs_core::eval::ForceStartSavedBufferPoint>,
    ) {
        (
            self.output,
            self.font_metrics,
            self.face_resolver,
            self.face_attempt,
            self.window_snapshot,
            self.body_completion,
            self.chrome_eval_mode,
            self.saved_force_start_point,
        )
    }
}

impl BufferSourceRedisplayPublishRequest {
    pub(crate) fn new(
        frame_id: FrameId,
        window_id: WindowId,
        buffer_z: TextPositionAnchor,
        publication: WindowPositionPublication,
    ) -> Self {
        Self {
            frame_id,
            window_id,
            buffer_z,
            publication,
        }
    }

    pub(crate) fn publish_window_end(
        self,
        evaluator: &mut Context,
        positions: TextWindowRedisplayPositions,
    ) {
        let window_end = self.window_end_record(positions);
        match self.publication {
            WindowPositionPublication::Redisplay
            | WindowPositionPublication::RedisplayResumedScrollHook
            | WindowPositionPublication::RedisplayMiniEobFallback
            | WindowPositionPublication::RedisplayMinibufferMeasurement => {
                evaluator.publish_redisplay_window_end(self.frame_id, self.window_id, window_end);
            }
            // GNU's `Fwindow_end` uses a stack-local display iterator.  The
            // answer belongs to `WindowLayoutQuery`, not retained redisplay
            // state, so a query nested inside a hook cannot validate a
            // discarded attempt.
            WindowPositionPublication::Snapshot
            | WindowPositionPublication::InactiveEchoArea
            | WindowPositionPublication::SynchronousQueryEnd
            | WindowPositionPublication::SynchronousQueryTextExtent
            | WindowPositionPublication::SynchronousQueryPosition => {}
        }
    }

    pub(crate) const fn frame_id(self) -> FrameId {
        self.frame_id
    }

    pub(crate) fn window_end_record(
        self,
        positions: TextWindowRedisplayPositions,
    ) -> neovm_core::window::WindowEndRecord {
        let window_end = positions.window_end_position();
        neovm_core::window::WindowEndRecord::from_anchors(
            self.buffer_z,
            window_end.anchor(),
            window_end.matrix_row(),
        )
    }
}

impl BufferSourceRetryPlan {
    pub(crate) fn from_post_loop(
        window_id: i64,
        window_start: i64,
        point_charpos: i64,
        charpos_end: i64,
        retry_bounds: BufferSourceRetryBounds,
        post_loop: BufferSourcePostLoopRenderOutcome,
    ) -> Self {
        Self {
            window_id,
            window_start,
            point_charpos,
            charpos_end,
            rendered_rows_len: post_loop.rendered_rows_len,
            retry_bounds,
            retry: post_loop.retry,
        }
    }

    pub(crate) fn log_visibility_adjustments(&self) {
        if self.retry.scroll_down_window_start().is_some() {
            tracing::debug!(
                "layout_window_rust: point={} beyond visible_end={:?} (charpos_end={}), visible_rows={}, new_window_start={:?}",
                layout_i64_char_pos_to_lisp_char_pos(self.point_charpos).as_i64(),
                self.retry.visible_end_lisp(),
                self.charpos_end,
                self.rendered_rows_len,
                self.retry.scroll_down_window_start()
            );
        }
        if self.retry.point_row_window_start().is_some() {
            tracing::debug!(
                "layout_window_rust: point={} row partially visible within {}..{}, new_window_start={:?}",
                self.point_charpos,
                self.retry_bounds.text_area_top(),
                self.retry_bounds.text_area_bottom(),
                self.retry.point_row_window_start()
            );
        }
        if self.retry.point_line_window_start().is_some() {
            tracing::debug!(
                "layout_window_rust: point={} line continues below final visible row, new_window_start={:?}",
                self.point_charpos,
                self.retry.point_line_window_start()
            );
        }
    }

    pub(crate) fn retry_window_start(&self) -> Option<i64> {
        self.retry.retry_window_start()
    }

    /// The viewport decision the frame coordinator still has to act on, if
    /// any. `None` leaves the start to [`Self::should_retry`], which moves it
    /// only while retries remain; see [`ViewportDecision::resolve_with_budget`]
    /// for the GNU bound this enforces once the visibility retries are spent.
    pub(crate) fn viewport_resolution(
        &self,
        remaining_visibility_retries: usize,
    ) -> Option<ViewportDecision> {
        self.retry
            .viewport_decision()
            .resolve_with_budget(remaining_visibility_retries, self.retry.start())
    }

    /// Whether point fell outside the laid-out visible rows (above
    /// `window_start` or past `visible_end`).
    pub(crate) fn point_outside_visible_rows(&self) -> bool {
        self.retry.point_beyond_visible_span() || self.point_charpos < self.window_start
    }

    /// Target for GNU's `force_start` point move (`src/xdisp.c:20803,
    /// 20866-20872`): start charpos (layout 0-based) and body row index of the
    /// text row whose bottom reaches `window_box_height / 2`.
    pub(crate) fn forced_start_point_target(&self) -> Option<ForcedStartPointTarget> {
        self.retry.forced_start_point_target()
    }

    pub(crate) fn should_retry(&self, remaining_visibility_retries: usize) -> Option<i64> {
        self.retry_window_start().filter(|new_window_start| {
            remaining_visibility_retries > 0
                && *new_window_start != self.retry.semantic_window_start()
        })
    }

    /// Whether this visibility retry already ran a tall-row scroll or a
    /// recenter (so the committed pass must accept the tall row without
    /// scrolling again). When an off-screen point scrolled forward by a
    /// conservative/step amount (`scroll_down_window_start().is_some()`), the
    /// tall row has not yet been laid out, so GNU's `extra = 1, 2` continuation
    /// still runs if it lands partially visible on the next pass.
    pub(crate) fn is_tall_point_row_settled(
        &self,
        scroll_policy: crate::scroll_policy::ScrollPolicy,
    ) -> bool {
        self.retry.scroll_down_window_start().is_none()
            || matches!(scroll_policy, crate::scroll_policy::ScrollPolicy::Recenter)
    }

    pub(crate) fn log_retry(&self, new_window_start: i64, remaining_visibility_retries: usize) {
        tracing::debug!(
            "layout_window_rust: retrying window {} with adjusted window_start {} -> {} (remaining={})",
            self.window_id,
            self.window_start,
            new_window_start,
            remaining_visibility_retries
        );
    }
}
