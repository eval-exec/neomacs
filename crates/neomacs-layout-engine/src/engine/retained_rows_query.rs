//! Bounded GUI row queries over the last accepted layout.

use super::{LayoutEngine, prepared_viewports::measure_retained_rows};
use crate::display_when::DisplayWhenRecord;
use crate::fixed_symbols::{LINE_PREFIX, WRAP_PREFIX};
use crate::incremental_layout::{MatrixValidity, RetainedWindowMatrix};
use crate::neovm_bridge::{
    ForwardScrollMeasurement, LayoutBufferView, RustBufferAccess, point_breaks_static_composition,
    visible_display_value,
};
use neomacs_display_protocol::types::DisplayWindowId;
use neovm_core::emacs_core::{Context, Value};
use neovm_core::window::display::{
    FontificationSpan, SnapshotFontificationStatus, WindowDisplayContextExt,
    layout_query_plists_are_current, snapshot_fontification_status,
};
use neovm_core::window::{
    FontificationHookMatch, FrameId, SnapshotContentKind, SnapshotReuseScope, WindowId,
    WindowLayoutQuery, WindowLayoutQueryScope,
};

/// Projection scope for [`LayoutEngine::query_published_gui_rows`].
#[derive(Clone, Copy, Debug)]
enum PublishedGuiQuery {
    /// Bounded row slice (`WindowLayoutQueryScope::Rows`).
    Rows {
        scope: WindowLayoutQueryScope,
        start: neovm_core::buffer::LispCharPos1,
        count: std::num::NonZeroUsize,
    },
    /// Geometry-only text extent (`WindowLayoutQueryScope::TextExtentGeometry`,
    /// used by `window-text-pixel-size` when `direct_text_extent` declines on
    /// non-ASCII, `display` properties, or non-zero `vscroll`).
    TextExtentGeometry(PublishedTextExtentRequest),
}

#[derive(Clone, Copy, Debug)]
struct PublishedTextExtentRequest {
    buffer_id: neovm_core::buffer::BufferId,
    start: neovm_core::buffer::LispCharPos1,
    end: neovm_core::buffer::LispCharPos1,
    width: Option<usize>,
    height: Option<std::num::NonZeroUsize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowSelectionRequirement {
    AnyWindow,
    SelectedWindowOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VscrollRequirement {
    AnyVscroll,
    ZeroVscrollOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExtraLineSpacingRequirement {
    IntegerPixels,
    ZeroOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CursorSourceReplayRequirement {
    OrdinaryProofOnly,
    ReplayableAndUnchanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlayAndRemappingPolicy {
    FaceOnlyOverlaysAndNoRemapping,
    AllowDisjointOverlaysAndVerifiedRemapping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PublishedLineNumbersPolicy {
    /// Require `display-line-numbers` to be off.
    RequireOff,
    /// Allow `display-line-numbers` when point has not moved since publication
    /// and the caller proves the line-number gutter width is invariant for the
    /// requested starting row.
    AllowInvariantAbsoluteAtUnchangedPoint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PublishedBufferMutationPolicy {
    /// Require zero text, tracked-property, or raw interval-tree mutations
    /// since the retained matrix was committed.
    Unchanged,
    /// Allow tracked edits/property writes (or raw interval writes) strictly
    /// bounded by `unchanged_modified_tick`, `unchanged_text_props_mutation_tick`,
    /// and `effective_dirty_char_start()`.
    TrackedDirtyAfterStart,
}

#[derive(Clone, Copy, Debug)]
struct PublishedGuiMatrixRequirements {
    window_selection: WindowSelectionRequirement,
    expected_buffer: Option<neovm_core::buffer::BufferId>,
    vscroll: VscrollRequirement,
    extra_line_spacing: ExtraLineSpacingRequirement,
    cursor_sources: CursorSourceReplayRequirement,
    overlays_and_remapping: OverlayAndRemappingPolicy,
    line_numbers: PublishedLineNumbersPolicy,
}

struct ValidatedPublishedSnapshotBase<'a> {
    live_frame: &'a neovm_core::window::Frame,
    leaf: &'a neovm_core::window::Window,
    buffer_id: neovm_core::buffer::BufferId,
    buffer: &'a neovm_core::buffer::Buffer,
    retained: &'a RetainedWindowMatrix,
    published: std::sync::Arc<neovm_core::window::WindowDisplaySnapshot>,
    sources: &'a crate::cursor_source_dependencies::CursorSourceDependencies,
    dirty_start: Option<neovm_core::buffer::LispCharPos1>,
}

struct ValidatedPublishedGuiMatrix<'a> {
    buffer: &'a neovm_core::buffer::Buffer,
    retained: &'a RetainedWindowMatrix,
    accepted: &'a neovm_core::window::WindowDisplaySnapshot,
    current: neovm_core::window::WindowDisplaySnapshotFreshness,
}

/// Controls whether a `TextExtentGeometry` query may reuse an unchanged prefix
/// from the retained published GUI matrix after a localized buffer edit.
/// Using a typed enum makes recursive prefix splitting statically impossible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PartialDirtyTextExtentPolicy {
    AllowPrefixReuse,
    CanonicalTailOnly,
}

/// Typed splice proof returned when a partial-dirty `TextExtentGeometry` query
/// reuses an unchanged leading prefix `[start .. tail_start)` and delegates
/// `[tail_start .. tail_end]` to the canonical walk.
///
/// The copied `rows` are private to this module; the only way to combine them
/// with the canonical tail result is [`Self::splice_if_still_valid`], which
/// revalidates the prefix against post-tail inputs (catching any backward
/// mutation performed by `fontification-functions` or `display (when ...)`
/// during the tail walk) before releasing the spliced snapshot.
pub(super) struct PendingTextExtentPrefixSplice {
    frame: FrameId,
    window: WindowId,
    buffer_id: neovm_core::buffer::BufferId,
    start: neovm_core::buffer::LispCharPos1,
    tail_start: neovm_core::buffer::LispCharPos1,
    tail_end: neovm_core::buffer::LispCharPos1,
    top_y: i64,
    prefix_height: i64,
    remaining_height: Option<std::num::NonZeroUsize>,
    last_row_boxed: bool,
    published: std::sync::Weak<neovm_core::window::WindowDisplaySnapshot>,
    pre_tail_chars_tick: i64,
    pre_tail_overlay_tick: i64,
    pre_tail_accessible_chars: neovm_core::buffer::CharRange,
    pre_tail_accessible_bytes: neovm_core::buffer::EmacsByteRange,
    pre_tail_total_chars: neovm_core::buffer::CharLen,
    pre_tail_total_bytes: neovm_core::buffer::EmacsByteLen,
    pre_tail_face_change_count: u64,
    pre_tail_display_vars: neovm_core::window::DisplayVarFingerprint,
    pre_tail_face_remapping_alist: neovm_core::window::DisplayVarFingerprint,
    rows: Vec<neovm_core::window::DisplayRowSnapshot>,
}

impl PendingTextExtentPrefixSplice {
    pub(super) const fn tail_start(&self) -> neovm_core::buffer::LispCharPos1 {
        self.tail_start
    }

    pub(super) const fn tail_end(&self) -> neovm_core::buffer::LispCharPos1 {
        self.tail_end
    }

    pub(super) const fn remaining_height(&self) -> Option<std::num::NonZeroUsize> {
        self.remaining_height
    }

    /// Revalidate that the copied prefix `[start .. tail_start)` is still
    /// strictly valid after the canonical tail walk (which may have executed
    /// `fontification-functions`, `display (when ...)` forms, or face
    /// realization), and splice `tail` onto the prefix if and only if every
    /// prefix invariant still holds.
    pub(super) fn splice_if_still_valid(
        mut self,
        engine: &LayoutEngine,
        evaluator: &Context,
        tail: WindowLayoutQuery,
    ) -> Option<WindowLayoutQuery> {
        let base = engine.validate_published_snapshot_base_with_policy(
            evaluator,
            self.frame,
            self.window,
            PublishedBufferMutationPolicy::TrackedDirtyAfterStart,
        )?;
        if base.buffer_id != self.buffer_id
            || !self
                .published
                .upgrade()
                .is_some_and(|prev| std::sync::Arc::ptr_eq(&prev, &base.published))
            || !base.sources.can_replay()
            || !base.sources.unchanged()
        {
            return None;
        }
        let dirty_start_lisp = base.dirty_start?;
        let boundary_still_clean = if self.last_row_boxed {
            self.tail_start < dirty_start_lisp
        } else {
            self.tail_start <= dirty_start_lisp
        };
        if !boundary_still_clean {
            return None;
        }
        let buffer = base.buffer;
        let accepted = base.retained.display_snapshot.as_ref();
        let recorded = accepted.layout_freshness.as_ref()?;
        let post_current =
            evaluator.window_display_snapshot_freshness(self.frame, self.window, self.buffer_id)?;
        let post_face_remap = evaluator.buffer_face_remapping_alist_fingerprint(self.buffer_id);
        if post_current.buffer.chars_modified_tick != self.pre_tail_chars_tick
            || post_current.buffer.overlay_modified_tick != self.pre_tail_overlay_tick
            || post_current.buffer.accessible_chars != self.pre_tail_accessible_chars
            || post_current.buffer.accessible_bytes != self.pre_tail_accessible_bytes
            || post_current.buffer.total_chars != self.pre_tail_total_chars
            || post_current.buffer.total_emacs_bytes != self.pre_tail_total_bytes
            || post_current.face_change_count != self.pre_tail_face_change_count
            || post_current.display_vars != self.pre_tail_display_vars
            || post_face_remap != self.pre_tail_face_remapping_alist
            || post_current.window.hscroll != 0
            || buffer.point_lisp_char_pos() != post_current.window.point
            || point_breaks_static_composition(
                buffer,
                recorded.window.point.to_char_pos(),
                post_current.window.point.to_char_pos(),
            )
            || !recorded.matches_for_partial_dirty_prefix(&post_current)
            || !super::scroll_coverage::inactive_overlay_arrows(evaluator, Some(self.buffer_id))
            || [&LINE_PREFIX, &WRAP_PREFIX].into_iter().any(|property| {
                visible_display_value(evaluator, self.buffer_id, property.id())
                    .is_some_and(|value| !value.is_nil())
                    || buffer.layout_text_prop_present_anywhere(Value::symbol(property))
            })
        {
            return None;
        }
        if !post_current.overlays_face_only {
            let prefix_last = neovm_core::buffer::LispCharPos1::from_one_based_usize(
                self.tail_start.to_char_pos().get(),
            );
            if !no_overlay_overlaps_inclusive(buffer, self.start, prefix_last) {
                return None;
            }
        }
        if !layout_query_plists_are_current(
            evaluator,
            buffer,
            accepted,
            self.start,
            self.tail_start,
        ) {
            return None;
        }
        let tail_reached = tail.end();
        let mut tail_snapshot = tail.into_geometry()?;
        let tail_y_origin = tail_snapshot.rows.first().map_or(self.top_y, |r| r.y);
        let tail_row_origin = tail_snapshot.rows.first().map_or(0, |r| r.row);
        let tail_dy = (self.top_y + self.prefix_height) - tail_y_origin;
        let tail_dr = self.rows.len() as i64 - tail_row_origin;
        for row in &mut tail_snapshot.rows {
            row.row += tail_dr;
            row.y += tail_dy;
        }
        self.rows.extend(tail_snapshot.rows);
        let snapshot = neovm_core::window::WindowDisplaySnapshot::gui_row_geometry_only(
            self.window,
            self.rows,
        );
        Some(WindowLayoutQuery::new(tail_reached, Some(snapshot)))
    }
}

/// Result of scanning the retained published GUI matrix for an unchanged prefix
/// of a `TextExtentGeometry` request after a localized buffer edit strictly
/// after `start`.
pub(super) enum PartialDirtyTextExtentPrefix {
    /// The unchanged prefix already reached the requested `height` limit, so
    /// no tail walk is required.
    Complete(WindowLayoutQuery),
    /// Reuse `rows` covering `[start .. tail_start)`, run canonical
    /// `TextExtentGeometry` on `[tail_start .. tail_end]`, and revalidate via
    /// [`PendingTextExtentPrefixSplice::splice_if_still_valid`] before splicing.
    NeedsTail(PendingTextExtentPrefixSplice),
}


/// Relationship between a retained window snapshot and the live buffer's edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RetainedEditRelation {
    /// Buffer characters, properties, and direct text-property mutation ticks
    /// are completely unchanged since `retained` was published.
    Unchanged,
    /// A tracked edit occurred strictly at or after `dirty_start` (proved via
    /// `unchanged_modified_tick` + `changed_char_range()`, with `overlay_digest`
    /// unchanged and a matching `chars_modified_tick` or `props_modified_tick`
    /// bump).
    EditedStrictlyBelow {
        dirty_start: neovm_core::buffer::LispCharPos1,
    },
}

impl RetainedEditRelation {
    fn classify(
        retained: &RetainedWindowMatrix,
        buffer: &neovm_core::buffer::Buffer,
    ) -> Option<Self> {
        let chars_same = retained.key.chars_modified_tick == buffer.chars_modified_tick();
        let props_same = retained.key.props_modified_tick == buffer.props_modified_tick();
        let direct_props_same =
            retained.text_props_mutation_tick == Some(buffer.text_props_mutation_tick());
        if chars_same && props_same && direct_props_same {
            return Some(Self::Unchanged);
        }
        // Fail closed on silent untracked text-property writes that did not
        // bump `chars_modified_tick` or `props_modified_tick`, or when the
        // unchanged-region baseline was reset by another frame, or overlays
        // changed.
        if (chars_same && props_same)
            || retained.unchanged_modified_tick != Some(buffer.unchanged_modified_tick())
            || retained.key.overlay_digest != buffer.overlay_content_digest()
        {
            return None;
        }
        let (mut dirty_start_0, _dirty_end_0) = buffer.changed_char_range()?;
        if let Some(beg) = buffer.gnu_beg_unchanged() {
            dirty_start_0 = dirty_start_0.min(beg);
        }
        let dirty_start = neovm_core::buffer::LispCharPos1::from_one_based_usize(
            usize::try_from(dirty_start_0).ok()?.checked_add(1)?,
        );
        Some(Self::EditedStrictlyBelow { dirty_start })
    }
}

/// Typed motion-query scope eligible to reuse a window's complete published
/// `redisplay_snapshot` verbatim when only `point` may have moved since
/// publication.
pub(super) enum PublishedMotionSnapshotScope<'a> {
    /// `WindowLayoutQueryScope::Viewport` (`(pos-visible-in-window-p t nil t)`,
    /// `window-end`), keeping the accepted chrome partition.
    Viewport,
    /// `WindowLayoutQueryScope::Position { target }` AFTER
    /// `MeasuredPositionChrome` has freshly measured chrome and verified the
    /// live partition.
    Position {
        target: neovm_core::buffer::LispCharPos1,
        params: &'a super::WindowParams,
        layout: super::WindowLayoutBox,
    },
}

impl PublishedGuiQuery {
    fn from_scope(scope: WindowLayoutQueryScope) -> Option<Self> {
        match scope {
            WindowLayoutQueryScope::Rows { start, count }
            | WindowLayoutQueryScope::RowGeometry { start, count } => Some(Self::Rows {
                scope,
                start,
                count,
            }),
            WindowLayoutQueryScope::TextExtentGeometry {
                buffer,
                start,
                end,
                width,
                height,
            } => Some(Self::TextExtentGeometry(PublishedTextExtentRequest {
                buffer_id: buffer,
                start,
                end,
                width,
                height,
            })),
            _ => None,
        }
    }
}

impl LayoutEngine {
    pub(super) fn query_published_gui_rows(
        &self,
        evaluator: &Context,
        frame: FrameId,
        window: WindowId,
        scope: WindowLayoutQueryScope,
    ) -> Option<WindowLayoutQuery> {
        match PublishedGuiQuery::from_scope(scope)? {
            PublishedGuiQuery::Rows {
                scope,
                start,
                count,
            } => self.query_published_gui_rows_slice(evaluator, frame, window, scope, start, count),
            PublishedGuiQuery::TextExtentGeometry(request) => {
                self.query_published_gui_text_extent_geometry(evaluator, frame, window, request)
            }
        }
    }

    fn retained_window_matrix(
        &self,
        frame: FrameId,
        window_id: DisplayWindowId,
    ) -> Option<&RetainedWindowMatrix> {
        if self.retained_frame == Some(frame) {
            self.retained_window_matrices.get(&window_id)
        } else {
            self.retained_by_frame
                .get(&frame)
                .and_then(|parked| parked.matrices.get(&window_id))
        }
    }

    /// Common soundness gate shared by every published-snapshot reuse path
    /// (`Rows`, `TextExtentGeometry`, `Viewport`, and `Position`).
    ///
    /// Proves that the live window's published `redisplay_snapshot` is
    /// pointer-identical to a valid retained matrix in this engine, matches
    /// buffer char/prop/direct-text-prop mutation ticks, saw zero `display
    /// (when ...)` sites, and holds an unconditional
    /// `OrdinaryCursorSourceProof` (certifying both absence of explicit string
    /// `'cursor` overrides and unchanged `CollectionReads` across all observed
    /// strings, face plists, and cons/vector `display` specs).
    fn validate_published_snapshot_base<'a>(
        &'a self,
        evaluator: &'a Context,
        frame: FrameId,
        window: WindowId,
    ) -> Option<ValidatedPublishedSnapshotBase<'a>> {
        self.validate_published_snapshot_base_with_policy(
            evaluator,
            frame,
            window,
            PublishedBufferMutationPolicy::Unchanged,
        )
    }

    fn validate_published_snapshot_base_with_policy<'a>(
        &'a self,
        evaluator: &'a Context,
        frame: FrameId,
        window: WindowId,
        mutation_policy: PublishedBufferMutationPolicy,
    ) -> Option<ValidatedPublishedSnapshotBase<'a>> {
        let live_frame = evaluator.frame_manager().get(frame)?;
        let leaf = live_frame.find_window(window)?;
        let buffer_id = leaf.buffer_id()?;
        let buffer = evaluator.buffer_manager().get(buffer_id)?;
        let window_id = DisplayWindowId::new(window.0 as i64);
        let retained = self.retained_window_matrix(frame, window_id)?;
        let published = live_frame.shared_redisplay_snapshot(window)?;
        if retained.validity != MatrixValidity::Valid
            || !std::ptr::eq(retained.display_snapshot.as_ref(), published.as_ref())
            || published.window_id != window
            || !published.regions_materialized
            || published.layout_freshness.is_none()
        {
            return None;
        }
        let dirty_start = match mutation_policy {
            PublishedBufferMutationPolicy::Unchanged => {
                if retained.key.chars_modified_tick != buffer.chars_modified_tick()
                    || retained.key.props_modified_tick != buffer.props_modified_tick()
                    || retained.text_props_mutation_tick != Some(buffer.text_props_mutation_tick())
                {
                    return None;
                }
                None
            }
            PublishedBufferMutationPolicy::TrackedDirtyAfterStart => {
                // `unchanged_modified_tick` and `unchanged_text_props_mutation_tick`
                // jointly prove that no other frame reset the damage accumulators
                // since `retained` was published, and `effective_dirty_char_start()`
                // bounds BOTH tracked edits/property writes AND direct interval
                // writes (`text_props_put_property_in_emacs_byte_range`).
                if retained.unchanged_modified_tick != Some(buffer.unchanged_modified_tick())
                    || retained.text_props_mutation_tick
                        != Some(buffer.unchanged_text_props_mutation_tick())
                {
                    return None;
                }
                if retained.key.chars_modified_tick == buffer.chars_modified_tick()
                    && retained.key.props_modified_tick == buffer.props_modified_tick()
                    && retained.text_props_mutation_tick == Some(buffer.text_props_mutation_tick())
                {
                    return None;
                }
                let dirty_start_0 = buffer.effective_dirty_char_start()?;
                let dirty_start_lisp = neovm_core::buffer::LispCharPos1::from_one_based_usize(
                    usize::try_from(dirty_start_0).ok()?.checked_add(1)?,
                );
                Some(dirty_start_lisp)
            }
        };
        let history = self.frame_visual_histories.get(frame)?;
        if history.display_when_for(window_id)?.record != DisplayWhenRecord::NoSites {
            return None;
        }
        let sources = history.cursor_sources_ref(window_id)?;
        sources.ordinary_cursor_source_proof()?;
        Some(ValidatedPublishedSnapshotBase {
            live_frame,
            leaf,
            buffer_id,
            buffer,
            retained,
            published,
            sources,
            dirty_start,
        })
    }

    fn validate_published_gui_matrix<'a>(
        &'a self,
        evaluator: &'a Context,
        frame: FrameId,
        window: WindowId,
        requirements: PublishedGuiMatrixRequirements,
    ) -> Option<ValidatedPublishedGuiMatrix<'a>> {
        let base = self.validate_published_snapshot_base(evaluator, frame, window)?;
        if base.live_frame.effective_window_system().is_none() {
            return None;
        }
        let selection_ok = match requirements.window_selection {
            WindowSelectionRequirement::AnyWindow => true,
            WindowSelectionRequirement::SelectedWindowOnly => {
                base.live_frame.selected_window == window
            }
        };
        if !selection_ok {
            return None;
        }
        if requirements
            .expected_buffer
            .is_some_and(|expected| expected != base.buffer_id)
        {
            return None;
        }
        let buffer = base.buffer;
        let retained = base.retained;
        let accepted = retained.display_snapshot.as_ref();
        let line_spacing_ok = match requirements.extra_line_spacing {
            ExtraLineSpacingRequirement::ZeroOnly => retained.key.extra_line_spacing == 0.0,
            ExtraLineSpacingRequirement::IntegerPixels => {
                retained.key.extra_line_spacing.fract() == 0.0
            }
        };
        let line_numbers_ok = match requirements.line_numbers {
            PublishedLineNumbersPolicy::RequireOff => !retained.key.display_line_numbers.enabled(),
            PublishedLineNumbersPolicy::AllowInvariantAbsoluteAtUnchangedPoint => matches!(
                retained.key.display_line_numbers,
                crate::types::DisplayLineNumbersMode::Off
                    | crate::types::DisplayLineNumbersMode::Absolute
            ),
        };
        if retained.key.show_trailing_whitespace
            || !line_numbers_ok
            || retained.key.selective_display != 0
            || !line_spacing_ok
        {
            return None;
        }

        // The published body rows use body-relative row numbering. A walk
        // counts accepted header and tab rows before the first body row.
        if accepted.regions.header_line.is_some() || accepted.regions.tab_line.is_some() {
            return None;
        }

        let recorded = accepted.layout_freshness.as_ref()?;
        let current = evaluator.window_display_snapshot_freshness(frame, window, base.buffer_id)?;
        let pinned = recorded.match_for_reuse(
            &current,
            SnapshotReuseScope::ExactIgnoringPoint,
            FontificationHookMatch::DeferredToPendingFontificationCheck,
        )?;
        let overlays_ok = match requirements.overlays_and_remapping {
            OverlayAndRemappingPolicy::FaceOnlyOverlaysAndNoRemapping => current.overlays_face_only,
            OverlayAndRemappingPolicy::AllowDisjointOverlaysAndVerifiedRemapping => true,
        };
        let vscroll_ok = match requirements.vscroll {
            VscrollRequirement::ZeroVscrollOnly => current.window.vscroll == 0,
            VscrollRequirement::AnyVscroll => true,
        };
        if !overlays_ok
            || current.window.hscroll != 0
            || !vscroll_ok
            || (retained.key.display_line_numbers.enabled()
                && recorded.window.point != current.window.point)
            || buffer.point_lisp_char_pos() != current.window.point
            || point_breaks_static_composition(
                buffer,
                recorded.window.point.to_char_pos(),
                current.window.point.to_char_pos(),
            )
        {
            return None;
        }
        let SnapshotFontificationStatus::Satisfied(_) =
            snapshot_fontification_status(evaluator, buffer, accepted, pinned)
        else {
            return None;
        };

        let cursor_sources_ok = match requirements.cursor_sources {
            CursorSourceReplayRequirement::OrdinaryProofOnly => true,
            CursorSourceReplayRequirement::ReplayableAndUnchanged => {
                base.sources.can_replay() && base.sources.unchanged()
            }
        };
        let remapping_ok = match requirements.overlays_and_remapping {
            OverlayAndRemappingPolicy::AllowDisjointOverlaysAndVerifiedRemapping => {
                let live_face_remap =
                    evaluator.buffer_face_remapping_alist_fingerprint(base.buffer_id);
                retained.key.display_vars == current.display_vars
                    && retained.key.face_remapping_alist == live_face_remap
            }
            OverlayAndRemappingPolicy::FaceOnlyOverlaysAndNoRemapping => {
                crate::neovm_bridge::resolve_single_layout_var(
                    buffer,
                    evaluator.variables(),
                    crate::neovm_bridge::LayoutVar::FaceRemappingAlist,
                )
                .is_none_or(|value| value.is_nil())
            }
        };
        if !cursor_sources_ok
            || !super::scroll_coverage::inactive_overlay_arrows(evaluator, Some(base.buffer_id))
            || !remapping_ok
            || [&LINE_PREFIX, &WRAP_PREFIX].into_iter().any(|property| {
                visible_display_value(evaluator, base.buffer_id, property.id())
                    .is_some_and(|value| !value.is_nil())
                    || buffer.layout_text_prop_present_anywhere(Value::symbol(property))
            })
        {
            return None;
        }

        Some(ValidatedPublishedGuiMatrix {
            buffer,
            retained,
            accepted,
            current,
        })
    }

    fn query_published_gui_rows_slice(
        &self,
        evaluator: &Context,
        frame: FrameId,
        window: WindowId,
        scope: WindowLayoutQueryScope,
        start: neovm_core::buffer::LispCharPos1,
        count: std::num::NonZeroUsize,
    ) -> Option<WindowLayoutQuery> {
        let ValidatedPublishedGuiMatrix {
            buffer,
            retained,
            accepted,
            current,
        } = self.validate_published_gui_matrix(
            evaluator,
            frame,
            window,
            PublishedGuiMatrixRequirements {
                window_selection: WindowSelectionRequirement::SelectedWindowOnly,
                expected_buffer: None,
                vscroll: VscrollRequirement::ZeroVscrollOnly,
                extra_line_spacing: ExtraLineSpacingRequirement::IntegerPixels,
                cursor_sources: CursorSourceReplayRequirement::OrdinaryProofOnly,
                overlays_and_remapping: OverlayAndRemappingPolicy::FaceOnlyOverlaysAndNoRemapping,
                line_numbers: PublishedLineNumbersPolicy::RequireOff,
            },
        )?;

        // An interior slice needs a real source restart and a visible row
        // after the requested range. Display strings and clipped edges do
        // not prove either boundary.
        let first = accepted
            .rows
            .iter()
            .position(|row| row.start_buffer_pos == Some(start))?;
        let after = first.checked_add(count.get())?;
        let bracketed = accepted.rows.get(first.checked_sub(1)?..=after)?;
        let previous = bracketed.first()?;
        let previous_glyphs = retained
            .matrix
            .rows
            .get(usize::try_from(previous.row).ok()?)?;
        if previous_glyphs.continued
            || previous_glyphs.next_buffer_row_start() != Some(start.to_char_pos().get())
            || bracketed
                .iter()
                .any(|row| !row.end_source.is_buffer() || row.truncated_end_buffer_pos.is_some())
        {
            return None;
        }
        let source_start = start.as_i64() - 1;
        if RustBufferAccess::new(buffer).forward_scroll_measurement(source_start - 1, source_start)
            != ForwardScrollMeasurement::SourceLineEstimate
        {
            return None;
        }
        let body = accepted.regions.text_body;
        for row in accepted.rows.get(first..after)? {
            let glyphs = retained.matrix.rows.get(usize::try_from(row.row).ok()?)?;
            let top = accepted.regions.outer.y + glyphs.pixel_y;
            if top < body.y
                || top + glyphs.height_px > body.bottom()
                || glyphs.height_px.fract() != 0.0
                || glyphs.line_spacing_px.fract() != 0.0
            {
                return None;
            }
        }

        let query = measure_retained_rows(evaluator, retained, buffer, &current, scope, start)?;
        let end = query.end();
        if bracketed.last()?.start_buffer_pos != Some(end) {
            return None;
        }
        let mut snapshot = query.into_geometry()?;
        snapshot.posn_matrix = None;
        snapshot.eob_overlay_motion = Default::default();
        snapshot.trailing_newline_ascent = None;
        Some(WindowLayoutQuery::new(end, Some(snapshot)))
    }

    /// Answer `TextExtentGeometry` (`window-text-pixel-size`) directly from the
    /// window's validated published GUI matrix when `direct_text_extent`
    /// declined (e.g. CJK/NerdFont, `display` properties, or non-zero `vscroll`)
    /// and `[start, end)` is covered by non-wrapping, non-truncated, LTR buffer
    /// rows in the current accepted layout.
    fn query_published_gui_text_extent_geometry(
        &self,
        evaluator: &Context,
        frame: FrameId,
        window: WindowId,
        request: PublishedTextExtentRequest,
    ) -> Option<WindowLayoutQuery> {
        // GNU `window_text_pixel_size` with `x == 0` forces single-glyph
        // wrapping that cannot be answered from an unwrapped published row.
        if request.width == Some(0) {
            return None;
        }
        let ValidatedPublishedGuiMatrix {
            buffer,
            retained,
            accepted,
            current,
        } = self.validate_published_gui_matrix(
            evaluator,
            frame,
            window,
            PublishedGuiMatrixRequirements {
                window_selection: WindowSelectionRequirement::AnyWindow,
                expected_buffer: Some(request.buffer_id),
                vscroll: VscrollRequirement::AnyVscroll,
                extra_line_spacing: ExtraLineSpacingRequirement::ZeroOnly,
                cursor_sources: CursorSourceReplayRequirement::ReplayableAndUnchanged,
                overlays_and_remapping:
                    OverlayAndRemappingPolicy::AllowDisjointOverlaysAndVerifiedRemapping,
                line_numbers: PublishedLineNumbersPolicy::AllowInvariantAbsoluteAtUnchangedPoint,
            },
        )?;

        let accessible = buffer.accessible_char_region();
        let begv = accessible.start_lisp();
        let zv = accessible.end_lisp();
        let start = request.start.clamp(begv, zv);
        let end = request.end.clamp(begv, zv);
        if start >= end {
            return None;
        }
        // When non-face overlays exist (e.g. `ghostel--fake-cursor-overlay`
        // with an EOB `after-string`), prove no overlay overlaps `[start, end]`
        // inclusive before reusing published rows for `[start, end]`.
        if !current.overlays_face_only && !no_overlay_overlaps_inclusive(buffer, start, end) {
            return None;
        }
        if start != begv
            && buffer.char_before_emacs_byte_pos(buffer.lisp_pos_to_emacs_byte_pos(start))
                != Some('\n')
        {
            return None;
        }

        let first = accepted
            .rows
            .iter()
            .position(|row| row.start_buffer_pos == Some(start))?;
        if retained.key.display_line_numbers.enabled() {
            if request
                .width
                .is_some_and(|w| (w as f32) != accepted.regions.text_body.width)
            {
                // A narrower explicit measurement width can clamp
                // `display-line-numbers-width` in canonical layout; fail closed.
                return None;
            }
            if request.width.is_none()
                && crate::neovm_bridge::resolve_single_layout_var(
                    buffer,
                    evaluator.variables(),
                    crate::neovm_bridge::LayoutVar::DisplayLineNumbersWidth,
                )
                .and_then(|value| value.as_fixnum())
                .is_some_and(|width| width >= 0)
            {
                // Canonical `TextExtentGeometry` with `width: None` measures
                // with `measurement_width = Some(i32::MAX)`, which can unclamp
                // a `display-line-numbers-width` that full layout clamped to
                // `canonical_columns - 7` on a narrow window; fail closed.
                return None;
            }
            if accepted.line_number_cols <= 0 || accepted.line_number_pixel_width <= 0 {
                return None;
            }
            let old_window_start = accepted.rows.iter().find_map(|row| row.start_buffer_pos)?;
            let same_start = start == old_window_start;
            if !same_start
                && !(start > old_window_start
                    && absolute_line_number_width_invariant_on_forward_shift(
                        buffer, evaluator, accepted,
                    ))
            {
                return None;
            }
        }
        if first > 0 {
            let previous = accepted.rows.get(first - 1)?;
            let previous_glyphs = retained
                .matrix
                .rows
                .get(usize::try_from(previous.row).ok()?)?;
            if previous_glyphs.continued
                || previous_glyphs.next_buffer_row_start() != Some(start.to_char_pos().get())
            {
                return None;
            }
        }

        let end_preceded_by_newline =
            buffer.char_before_emacs_byte_pos(buffer.lisp_pos_to_emacs_byte_pos(end)) == Some('\n');
        let y_limit_px = request
            .height
            .map(|h| i64::try_from(h.get()).unwrap_or(i64::MAX));
        let max_width_px = request.width.map(|w| i64::try_from(w).unwrap_or(i64::MAX));
        let width_differs_from_body = request
            .width
            .is_none_or(|w| (w as f32) != accepted.regions.text_body.width);

        let available = accepted.rows.get(first..)?;
        let mut count = 0usize;
        let mut cum_height = 0i64;
        let mut reached_end = start;
        let mut covered_end = false;
        let mut stopped_by_y_limit = false;

        for row in available {
            let glyphs = retained.matrix.rows.get(usize::try_from(row.row).ok()?)?;
            let row_start = row.start_buffer_pos?;
            let _row_end = row.end_buffer_pos?;
            if row_start > end {
                return None;
            }
            if row_start == end {
                if end == zv && end_preceded_by_newline && glyphs.ends_at_zv {
                    if y_limit_px.is_some_and(|limit| cum_height >= limit) {
                        stopped_by_y_limit = true;
                        break;
                    }
                    if !row.end_source.is_buffer()
                        || row.height <= 0
                        || glyphs.height_px.fract() != 0.0
                        || glyphs.line_spacing_px.fract() != 0.0
                    {
                        return None;
                    }
                    count += 1;
                    reached_end = end;
                    covered_end = true;
                }
                break;
            }
            if y_limit_px.is_some_and(|limit| cum_height >= limit) {
                stopped_by_y_limit = true;
                break;
            }
            // GNU `window_text_pixel_size` disables bidi (`it.bidi_p = false`),
            // and non-wrapping/non-truncated lines have identical layout across
            // any `x_limit >= exact_width_px` (unless a Stretch glyph such as
            // `:align-to right/center` depends on the window width). Require
            // every text glyph to be pure LTR (`bidi_level == 0`) and sum exact
            // `f32` advances so fractional widths (e.g. `40.4px` vs `width: 40`)
            // cannot diverge from canonical wrapping.
            if !row.end_source.is_buffer()
                || !row_supports_ltr_text_extent_reuse(
                    row,
                    glyphs,
                    max_width_px,
                    width_differs_from_body,
                )
            {
                return None;
            }
            let next_start = neovm_core::buffer::LispCharPos1::from_one_based_usize(
                glyphs.next_buffer_row_start()?.checked_add(1)?,
            )
            .min(zv);
            if next_start > end {
                // `end` falls mid-line; defer to canonical walk.
                return None;
            }
            count += 1;
            cum_height = cum_height.checked_add(row.height)?;
            reached_end = next_start;
            if next_start == end {
                covered_end = true;
                if !(end == zv && end_preceded_by_newline) {
                    break;
                }
            } else if glyphs.ends_at_zv && end == zv {
                reached_end = end;
                covered_end = true;
                break;
            }
        }

        if count == 0 || (!covered_end && !stopped_by_y_limit) {
            return None;
        }
        let selected = available.get(..count)?;
        if selected
            .windows(2)
            .any(|pair| pair[0].y + pair[0].height != pair[1].y)
        {
            return None;
        }
        if retained.key.display_line_numbers.enabled()
            && selected
                .iter()
                .any(|row| row.start_x != accepted.line_number_pixel_width)
        {
            return None;
        }
        if !layout_query_plists_are_current(evaluator, buffer, accepted, start, reached_end) {
            return None;
        }

        let first_row = selected.first()?;
        let last_row = selected.last()?;
        let top = (accepted.regions.text_body.y - accepted.regions.outer.y).round() as i64;
        let dy = top.checked_sub(first_row.y)?;
        let dr = -first_row.row;

        // When `end < zv` is preceded by `'\n'` and `y_limit` was not reached,
        // canonical `TextExtent` emits an empty insertion row at `end`. Only
        // synthesize it with `default_line_pixel_height` when `end` is proven
        // to carry no face-affecting properties (face, font-lock-face,
        // category, aliases, default-text-properties, or overlays).
        let needs_trailing_empty_row = covered_end
            && !stopped_by_y_limit
            && end_preceded_by_newline
            && last_row.start_buffer_pos != Some(end)
            && y_limit_px.is_none_or(|limit| cum_height < limit);
        let trailing_empty_row = if needs_trailing_empty_row {
            let default_h = retained.key.default_line_pixel_height.max(1);
            if retained.key.display_line_numbers.enabled() {
                // With line numbers enabled, verify the published row at `end`
                // itself has height == `default_h` and matching line-number
                // gutter metrics so a taller `line-number` face or differing
                // gutter width cannot diverge from the synthesized empty row.
                let Some(next_row) = available.get(count) else {
                    return None;
                };
                if next_row.start_buffer_pos != Some(end)
                    || next_row.height != default_h
                    || next_row.start_x != accepted.line_number_pixel_width
                    || next_row.start_col != accepted.line_number_cols
                {
                    return None;
                }
            }
            let boundary_pos = end.to_char_pos();
            let boundary_has_no_face_props = ["face", "font-lock-face", "category"]
                .into_iter()
                .all(|prop| {
                    buffer
                        .text_props_get_property_at_char_pos(boundary_pos, Value::symbol(prop))
                        .is_none_or(Value::is_nil)
                })
                && [
                    crate::neovm_bridge::LayoutVar::CharPropertyAliasAlist,
                    crate::neovm_bridge::LayoutVar::DefaultTextProperties,
                ]
                .into_iter()
                .all(|var| {
                    crate::neovm_bridge::resolve_single_layout_var(
                        buffer,
                        evaluator.variables(),
                        var,
                    )
                    .is_none_or(|value| value.is_nil())
                });
            let next_row_proves_default_face_height = || -> Option<bool> {
                if !["display", "invisible"].into_iter().all(|prop| {
                    buffer
                        .text_props_get_property_at_char_pos(boundary_pos, Value::symbol(prop))
                        .is_none_or(Value::is_nil)
                }) {
                    return Some(false);
                }
                let next_row = available.get(count)?;
                if next_row.start_buffer_pos != Some(end) || next_row.height != default_h {
                    return Some(false);
                }
                let next_glyphs = retained
                    .matrix
                    .rows
                    .get(usize::try_from(next_row.row).ok()?)?;
                if !next_glyphs.displays_text {
                    return Some(false);
                }
                let first_glyph = next_glyphs.glyphs
                    [neomacs_display_protocol::glyph_matrix::GlyphArea::Text.index()]
                .first()?;
                if first_glyph.provenance
                    != (neomacs_display_protocol::glyph_matrix::GlyphProvenance::Buffer {
                        charpos: boundary_pos.get(),
                    })
                    || !matches!(
                        first_glyph.glyph_type,
                        neomacs_display_protocol::glyph_matrix::GlyphType::Char { .. }
                    )
                {
                    return Some(false);
                }
                let arena = self.frame_face_arenas.get(&frame)?;
                if arena.generation() != retained.face_generation {
                    return Some(false);
                }
                let face = arena.committed_face(first_glyph.face_id)?;
                let face_height =
                    i64::from(face.font_ascent.max(0)) + i64::from(face.font_descent.max(0));
                Some(
                    face.box_type == neomacs_display_protocol::face::BoxType::None
                        && !face
                            .attributes
                            .contains(neomacs_display_protocol::face::FaceAttributes::OVERLINE)
                        && face_height == default_h,
                )
            };
            let face_remapping_inactive = crate::neovm_bridge::resolve_single_layout_var(
                buffer,
                evaluator.variables(),
                crate::neovm_bridge::LayoutVar::FaceRemappingAlist,
            )
            .is_none_or(|value| value.is_nil());
            let boundary_face_is_default_height = no_overlay_overlaps_inclusive(buffer, end, end)
                && ((face_remapping_inactive && boundary_has_no_face_props)
                    || next_row_proves_default_face_height().unwrap_or(false));
            if !boundary_face_is_default_height {
                return None;
            }
            let next_row_idx = last_row.row + dr + 1;
            let next_y = last_row.y + dy + last_row.height;
            let (empty_x, empty_col) = if retained.key.display_line_numbers.enabled() {
                (accepted.line_number_pixel_width, accepted.line_number_cols)
            } else {
                (0, 0)
            };
            Some(neovm_core::window::DisplayRowSnapshot {
                row: next_row_idx,
                y: next_y,
                height: default_h,
                extra_line_spacing: 0,
                start_x: empty_x,
                start_col: empty_col,
                end_x: empty_x,
                end_col: empty_col,
                start_buffer_pos: Some(end),
                end_buffer_pos: Some(end),
                end_source: neovm_core::window::DisplayRowEndSource::Buffer,
                leading_skip: neovm_core::window::DisplayRowLeadingSkip::None,
                truncated_end_buffer_pos: None,
                fringe: Default::default(),
            })
        } else {
            None
        };
        let mut rows = selected.to_vec();
        for row in &mut rows {
            row.row += dr;
            row.y += dy;
        }
        if let Some(empty_row) = trailing_empty_row {
            rows.push(empty_row);
        }
        let mut snapshot =
            neovm_core::window::WindowDisplaySnapshot::gui_row_geometry_only(window, rows);
        snapshot.line_number_cols = accepted.line_number_cols;
        snapshot.line_number_pixel_width = accepted.line_number_pixel_width;
        snapshot.line_number_row_capacity = accepted.line_number_row_capacity;
        Some(WindowLayoutQuery::new(reached_end, Some(snapshot)))
    }

    /// Extract the longest unchanged leading prefix of a `TextExtentGeometry`
    /// request from the window's retained published GUI matrix when a localized
    /// buffer edit occurred strictly after `start` (e.g. a terminal redraw
    /// appending lines at EOB immediately followed by `window-text-pixel-size`
    /// to anchor the bottom of the window).
    ///
    /// Returns `None` if any non-edit layout input changed, if `begv` moved, if
    /// `buffer.unchanged_modified_tick()` no longer matches `retained`, or if
    /// fewer than one clean row can be proven before `dirty_start`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn query_partial_dirty_gui_text_extent_prefix(
        &self,
        evaluator: &Context,
        frame: FrameId,
        window: WindowId,
        buffer_id: neovm_core::buffer::BufferId,
        request_start: neovm_core::buffer::LispCharPos1,
        request_end: neovm_core::buffer::LispCharPos1,
        width: Option<usize>,
        height: Option<std::num::NonZeroUsize>,
    ) -> Option<PartialDirtyTextExtentPrefix> {
        if width == Some(0) {
            return None;
        }
        let base = self.validate_published_snapshot_base_with_policy(
            evaluator,
            frame,
            window,
            PublishedBufferMutationPolicy::TrackedDirtyAfterStart,
        )?;
        if base.live_frame.effective_window_system().is_none()
            || base.buffer_id != buffer_id
            || !base.sources.can_replay()
            || !base.sources.unchanged()
        {
            return None;
        }
        let buffer = base.buffer;
        let retained = base.retained;
        let dirty_start_lisp = base.dirty_start?;
        if retained.key.show_trailing_whitespace
            || retained.key.display_line_numbers.enabled()
            || retained.key.selective_display != 0
            || retained.key.extra_line_spacing != 0.0
        {
            return None;
        }
        let accepted = retained.display_snapshot.as_ref();
        if accepted.regions.header_line.is_some() || accepted.regions.tab_line.is_some() {
            return None;
        }

        // Verify every non-edit freshness field matches `accepted`, including
        // `begv` and the `zv` narrowing tail invariant.
        let recorded = accepted.layout_freshness.as_ref()?;
        let current = evaluator.window_display_snapshot_freshness(frame, window, buffer_id)?;
        if current.window.hscroll != 0
            || buffer.point_lisp_char_pos() != current.window.point
            || point_breaks_static_composition(
                buffer,
                recorded.window.point.to_char_pos(),
                current.window.point.to_char_pos(),
            )
            || !recorded.matches_for_partial_dirty_prefix(&current)
        {
            return None;
        }

        let live_face_remap = evaluator.buffer_face_remapping_alist_fingerprint(buffer_id);
        if retained.key.display_vars != current.display_vars
            || retained.key.face_remapping_alist != live_face_remap
            || !super::scroll_coverage::inactive_overlay_arrows(evaluator, Some(buffer_id))
            || [&LINE_PREFIX, &WRAP_PREFIX].into_iter().any(|property| {
                visible_display_value(evaluator, buffer_id, property.id())
                    .is_some_and(|value| !value.is_nil())
                    || buffer.layout_text_prop_present_anywhere(Value::symbol(property))
            })
        {
            return None;
        }

        let accessible = buffer.accessible_char_region();
        let begv = accessible.start_lisp();
        let zv = accessible.end_lisp();
        let start = request_start.clamp(begv, zv);
        let end = request_end.clamp(begv, zv);
        if start >= end || start >= dirty_start_lisp {
            return None;
        }
        if start != begv
            && buffer.char_before_emacs_byte_pos(buffer.lisp_pos_to_emacs_byte_pos(start))
                != Some('\n')
        {
            return None;
        }

        let first = accepted
            .rows
            .iter()
            .position(|row| row.start_buffer_pos == Some(start))?;
        if first > 0 {
            let previous = accepted.rows.get(first - 1)?;
            let previous_glyphs = retained
                .matrix
                .rows
                .get(usize::try_from(previous.row).ok()?)?;
            if previous_glyphs.continued
                || previous_glyphs.ends_in_ellipsis
                || previous_glyphs.ends_in_newline_from_string
                || previous.truncated_end_buffer_pos.is_some()
                || previous.end_source != neovm_core::window::DisplayRowEndSource::BufferNewline
                || previous_glyphs.next_buffer_row_start() != Some(start.to_char_pos().get())
            {
                return None;
            }
        }

        let y_limit_px = height.map(|h| i64::try_from(h.get()).unwrap_or(i64::MAX));
        let max_width_px = width.map(|w| i64::try_from(w).unwrap_or(i64::MAX));
        let width_differs_from_body =
            width.is_none_or(|w| (w as f32) != accepted.regions.text_body.width);

        let available = accepted.rows.get(first..)?;
        let mut count = 0usize;
        let mut cum_height = 0i64;
        let mut reached_end = start;
        let mut stopped_by_y_limit = false;
        let mut last_row_boxed = false;

        for row in available {
            let glyphs = retained.matrix.rows.get(usize::try_from(row.row).ok()?)?;
            let row_start = row.start_buffer_pos?;
            if row_start >= end || row_start >= dirty_start_lisp {
                break;
            }
            // Enforce contiguous buffer coverage so no skipped replacement or
            // invisible gap can hide `dirty_start_lisp`.
            if row_start != reached_end {
                break;
            }
            if y_limit_px.is_some_and(|limit| cum_height >= limit) {
                stopped_by_y_limit = true;
                break;
            }
            if glyphs.ends_at_zv
                || glyphs.ends_in_ellipsis
                || glyphs.ends_in_newline_from_string
                || row.end_source != neovm_core::window::DisplayRowEndSource::BufferNewline
                || !row_supports_ltr_text_extent_reuse(
                    row,
                    glyphs,
                    max_width_px,
                    width_differs_from_body,
                )
            {
                break;
            }
            let Some(next_start_0) = glyphs.next_buffer_row_start() else {
                break;
            };
            let Some(next_start_1) = next_start_0.checked_add(1) else {
                break;
            };
            let next_start = neovm_core::buffer::LispCharPos1::from_one_based_usize(next_start_1);
            if next_start >= end {
                break;
            }
            // Box-run end ownership depends on the following character's face
            // (GNU `end_of_box_run_p`), so a row with boxed glyphs must end
            // strictly before `dirty_start_lisp` rather than abutting it.
            let is_boxed = crate::incremental_layout::edit_sync::row_has_boxed_glyph(glyphs);
            let clean_boundary = if is_boxed {
                next_start < dirty_start_lisp
            } else {
                next_start <= dirty_start_lisp
            };
            if !clean_boundary {
                break;
            }
            let Some(next_height) = cum_height.checked_add(row.height) else {
                break;
            };
            count += 1;
            cum_height = next_height;
            reached_end = next_start;
            last_row_boxed = is_boxed;
        }

        if count == 0 || reached_end <= start || reached_end >= end {
            return None;
        }
        // `reached_end` must begin a fresh line right after a literal newline
        // so the canonical tail walk starts at a real display-line boundary.
        if buffer.char_before_emacs_byte_pos(buffer.lisp_pos_to_emacs_byte_pos(reached_end))
            != Some('\n')
        {
            return None;
        }
        // Prove no non-face overlay overlaps the reused prefix `[start, reached_end)`.
        if !current.overlays_face_only {
            let prefix_last = neovm_core::buffer::LispCharPos1::from_one_based_usize(
                reached_end.to_char_pos().get(),
            );
            if !no_overlay_overlaps_inclusive(buffer, start, prefix_last) {
                return None;
            }
        }
        if visible_display_value(
            evaluator,
            buffer_id,
            crate::fixed_symbols::FONTIFICATION_FUNCTIONS.id(),
        )
        .is_some_and(|value| !value.is_nil())
        {
            let fontified_sym = Value::symbol("fontified");
            let mut pos = start.to_char_pos();
            let end_pos = reached_end.to_char_pos();
            while pos < end_pos {
                let (val, _, run_end) = buffer.get_property_run_at_char_pos(pos, fontified_sym);
                if val.is_none_or(Value::is_nil) || run_end <= pos {
                    return None;
                }
                pos = run_end;
            }
        }
        let selected = available.get(..count)?;
        if selected
            .windows(2)
            .any(|pair| pair[0].y + pair[0].height != pair[1].y)
        {
            return None;
        }
        if !layout_query_plists_are_current(evaluator, buffer, accepted, start, reached_end) {
            return None;
        }

        let first_row = selected.first()?;
        let top_y = (accepted.regions.text_body.y - accepted.regions.outer.y).round() as i64;
        let dy = top_y.checked_sub(first_row.y)?;
        let dr = -first_row.row;
        let mut rows = selected.to_vec();
        for row in &mut rows {
            row.row += dr;
            row.y += dy;
        }

        if stopped_by_y_limit || y_limit_px.is_some_and(|limit| cum_height >= limit) {
            let snapshot =
                neovm_core::window::WindowDisplaySnapshot::gui_row_geometry_only(window, rows);
            return Some(PartialDirtyTextExtentPrefix::Complete(
                WindowLayoutQuery::new(reached_end, Some(snapshot)),
            ));
        }

        let remaining_height = match y_limit_px {
            Some(limit) => {
                let rem = usize::try_from(limit.checked_sub(cum_height)?).ok()?;
                Some(std::num::NonZeroUsize::new(rem)?)
            }
            None => None,
        };
        Some(PartialDirtyTextExtentPrefix::NeedsTail(
            PendingTextExtentPrefixSplice {
                frame,
                window,
                buffer_id,
                start,
                tail_start: reached_end,
                tail_end: end,
                top_y,
                prefix_height: cum_height,
                remaining_height,
                last_row_boxed,
                published: std::sync::Arc::downgrade(&base.published),
                pre_tail_chars_tick: current.buffer.chars_modified_tick,
                pre_tail_overlay_tick: current.buffer.overlay_modified_tick,
                pre_tail_accessible_chars: current.buffer.accessible_chars,
                pre_tail_accessible_bytes: current.buffer.accessible_bytes,
                pre_tail_total_chars: current.buffer.total_chars,
                pre_tail_total_bytes: current.buffer.total_emacs_bytes,
                pre_tail_face_change_count: current.face_change_count,
                pre_tail_display_vars: current.display_vars,
                pre_tail_face_remapping_alist: live_face_remap,
                rows,
            },
        ))
    }

    /// Answer `WindowLayoutQueryScope::Viewport` or `WindowLayoutQueryScope::Position`
    /// directly from the window's validated published `redisplay_snapshot` when
    /// only `point` may have moved since publication.
    ///
    /// Shares [`Self::validate_published_snapshot_base`] with `Rows` and
    /// `TextExtentGeometry` so every published-snapshot consumer enforces
    /// `MatrixValidity::Valid`, pointer equality with `retained.display_snapshot`,
    /// `text_props_mutation_tick`, `DisplayWhenRecord::NoSites`, and
    /// unconditional `OrdinaryCursorSourceProof` (including `CollectionReads`
    /// over observed strings, face plists, and cons/vector `display` specs).
    pub(super) fn query_published_motion_snapshot(
        &self,
        evaluator: &Context,
        frame: FrameId,
        window: WindowId,
        scope: PublishedMotionSnapshotScope<'_>,
    ) -> Option<WindowLayoutQuery> {
        let base = self.validate_published_snapshot_base(evaluator, frame, window)?;
        if base.published.content_kind != SnapshotContentKind::FullPresentation
            || base.leaf.window_end_valid() != Some(true)
        {
            return None;
        }
        let buffer_z = neovm_core::buffer::LispCharPos1::from_one_based_usize(
            base.buffer.point_max_char_pos().get().saturating_add(1),
        );
        let query_end = base.leaf.window_end_charpos(buffer_z)?;
        let current = evaluator.window_display_snapshot_freshness_at_live_point(
            frame,
            window,
            base.buffer_id,
        )?;
        let recorded = base.published.layout_freshness.as_ref()?;
        let point_moved = recorded.window.point != current.window.point;
        if (base.retained.key.show_trailing_whitespace
            || base.retained.key.display_line_numbers.enabled()
            || base.published.line_number_cols != 0)
            && point_moved
        {
            return None;
        }
        let fontification_span = match scope {
            PublishedMotionSnapshotScope::Viewport => FontificationSpan::EntireSnapshot,
            PublishedMotionSnapshotScope::Position {
                target,
                params,
                layout,
            } => {
                if params.display_line_numbers != base.retained.key.display_line_numbers
                    || params.hscroll != 0
                    || current.window.hscroll != 0
                    || super::WindowChromeMetrics::from_snapshot(&base.published) != layout.chrome()
                    || base.published.regions != layout.regions()
                {
                    return None;
                }
                FontificationSpan::PrefixThrough(target)
            }
        };
        let fresh = evaluator.fresh_published_redisplay_snapshot_for_motion_span(
            frame,
            window,
            base.buffer_id,
            &current,
            fontification_span,
        )?;
        if !std::sync::Arc::ptr_eq(&base.published, &fresh) {
            return None;
        }
        Some(WindowLayoutQuery::new_shared(query_end, base.published))
    }

    /// Reuse the window's retained `display_snapshot` for a `Position` query
    /// after `set-window-vscroll` or `set-window-start` cleared
    /// `live_frame.redisplay_snapshot(window)`, shifting retained row/point/
    /// `body_rows` vertical coordinates for:
    /// - pure `vscroll` content shifts (same `window-start`, `VscrollMode::ShiftContentUp`),
    /// - forward scrolls whose new `window-start` is a clean source-line restart row, and
    /// - backward scrolls whose `[new_start, old_start)` prefix is already
    ///   certified in `self.query_cache` (e.g. from `window-text-pixel-size`).
    pub(super) fn query_shifted_retained_position_snapshot(
        &self,
        evaluator: &Context,
        frame: FrameId,
        window: WindowId,
        target: neovm_core::buffer::LispCharPos1,
        params: &super::WindowParams,
        layout: super::WindowLayoutBox,
    ) -> Option<WindowLayoutQuery> {
        use crate::incremental_layout::{VscrollChange, VscrollMode};

        if params.hscroll != 0 {
            return None;
        }
        let buf_id = neovm_core::buffer::BufferId(params.buffer_id);
        let live_frame = evaluator.frame_manager().get(frame)?;
        let buffer = evaluator.buffer_manager().get(buf_id)?;
        let window_id = DisplayWindowId::new(window.0 as i64);
        let retained = self.retained_window_matrix(frame, window_id)?;
        if retained.validity != MatrixValidity::Valid
            || retained.key.display_line_numbers != params.display_line_numbers
        {
            return None;
        }
        let edit_relation = RetainedEditRelation::classify(retained, buffer)?;
        let published = match live_frame.redisplay_snapshot(window) {
            Some(live) => {
                if !std::ptr::eq(retained.display_snapshot.as_ref(), live) {
                    return None;
                }
                live
            }
            None => retained.display_snapshot.as_ref(),
        };
        if published.window_id != window
            || !published.regions_materialized
            || published.content_kind != SnapshotContentKind::FullPresentation
            || (!params.display_line_numbers.enabled() && published.line_number_cols != 0)
            || published.display_when_status
                != neovm_core::window::SnapshotDisplayWhenStatus::NoSites
            || super::WindowChromeMetrics::from_snapshot(published) != layout.chrome()
            || published.regions != layout.regions()
        {
            return None;
        }
        let body_top_f = layout.regions().text_body.y - layout.regions().outer.y;
        let body_bottom_f = layout.regions().text_body.bottom() - layout.regions().outer.y;
        if body_top_f.fract() != 0.0 || body_bottom_f.fract() != 0.0 {
            return None;
        }
        let body_top = body_top_f as i64;
        let body_bottom = body_bottom_f as i64;
        let history = self.frame_visual_histories.get(frame)?;
        if history.display_when_for(window_id)?.record != DisplayWhenRecord::NoSites {
            return None;
        }
        // Unconditionally require a live `OrdinaryCursorSourceProof`: never
        // bypass an invalidated or absent `CursorSourceDependencies` witness.
        history
            .cursor_sources_ref(window_id)?
            .ordinary_cursor_source_proof()?;

        let recorded = published.layout_freshness.as_ref()?;
        let prev_vscroll = VscrollMode::from_window_params(
            recorded.window.vscroll,
            params.window_system,
            params.is_minibuffer(),
        );
        let next_vscroll = VscrollMode::from_window_params(
            params.vscroll,
            params.window_system,
            params.is_minibuffer(),
        );
        let vscroll_change = prev_vscroll.delta_to(next_vscroll);
        if matches!(vscroll_change, VscrollChange::ViewportGeometryChanged) {
            return None;
        }
        // Reject ShrinkViewport even when unchanged (e.g. TTY/minibuffer with
        // positive/non-zero vscroll); only content-shift semantics apply here.
        if !matches!(next_vscroll, VscrollMode::ShiftContentUp { .. }) {
            return None;
        }
        let current =
            evaluator.window_display_snapshot_freshness_at_live_point(frame, window, buf_id)?;
        let point_moved = recorded.window.point != current.window.point;
        if current.window.hscroll != 0
            || (retained.key.show_trailing_whitespace && point_moved)
            || (params.display_line_numbers.enabled() && point_moved)
        {
            return None;
        }
        let mut point_aligned = current.clone();
        point_aligned.window.point = recorded.window.point;
        if matches!(
            edit_relation,
            RetainedEditRelation::EditedStrictlyBelow { .. }
        ) {
            if recorded.buffer.accessible_chars.start() != current.buffer.accessible_chars.start()
                || recorded.buffer.accessible_bytes.start()
                    != current.buffer.accessible_bytes.start()
            {
                return None;
            }
            point_aligned.buffer.modified_tick = recorded.buffer.modified_tick;
            point_aligned.buffer.chars_modified_tick = recorded.buffer.chars_modified_tick;
            point_aligned.buffer.props_modified_tick = recorded.buffer.props_modified_tick;
            point_aligned.buffer.accessible_chars = recorded.buffer.accessible_chars;
            point_aligned.buffer.accessible_bytes = recorded.buffer.accessible_bytes;
            point_aligned.buffer.total_chars = recorded.buffer.total_chars;
            point_aligned.buffer.total_emacs_bytes = recorded.buffer.total_emacs_bytes;
        }
        let pinned = recorded.match_for_reuse(
            &point_aligned,
            SnapshotReuseScope::QueryRowContent,
            FontificationHookMatch::DeferredToPendingFontificationCheck,
        )?;
        let has_composition = buffer.text_props_has_property_anywhere(Value::from_sym_id(
            neovm_core::emacs_core::intern::WellKnown::Composition.id(),
        ));
        if has_composition
            || point_breaks_static_composition(
                buffer,
                recorded.window.point.to_char_pos(),
                current.window.point.to_char_pos(),
            )
        {
            return None;
        }
        let current_line_hscroll = evaluator
            .variable_value_in_buffer_inline(
                Some(buffer),
                neovm_core::emacs_core::intern::WellKnown::AutoHscrollMode.id(),
            )
            .is_some_and(|value| value.is_symbol_named("current-line", evaluator.symbol_mode()));
        let composition_break_at_point =
            neovm_core::emacs_core::intern::lookup_interned("composition-break-at-point")
                .and_then(|sym| evaluator.variable_value_in_buffer_inline(Some(buffer), sym))
                .is_some_and(|value| !value.is_nil());
        if current_line_hscroll || (composition_break_at_point && point_moved) {
            return None;
        }
        match edit_relation {
            RetainedEditRelation::Unchanged => {
                let SnapshotFontificationStatus::Satisfied(_) =
                    snapshot_fontification_status(evaluator, buffer, published, pinned)
                else {
                    return None;
                };
            }
            RetainedEditRelation::EditedStrictlyBelow { .. } => {
                // Checked over the retained viewport span below after proving
                // the entire retained body lies strictly before `dirty_start`.
            }
        }
        let window_start = crate::coords::layout_i64_char_pos_to_lisp_char_pos(params.window_start);
        let body_rows: Vec<&neovm_core::window::DisplayRowSnapshot> = published
            .rows
            .iter()
            .filter(|row| row.start_buffer_pos.is_some())
            .collect();
        if body_rows.is_empty() {
            return None;
        }
        if let RetainedEditRelation::EditedStrictlyBelow { dirty_start } = edit_relation {
            // Prove the entire retained body (plus 1-char box-run lookbehind on
            // the final row) lies strictly before `dirty_start`, and that no
            // unfontified characters remain in the retained span when
            // `fontification-functions` is active.
            let last_retained = body_rows.last()?;
            let last_retained_glyphs = retained
                .matrix
                .rows
                .get(usize::try_from(last_retained.row).ok()?)?;
            let last_next_start_1 = last_retained_glyphs
                .next_buffer_row_start()?
                .checked_add(1)?;
            let last_next_lisp =
                neovm_core::buffer::LispCharPos1::from_one_based_usize(last_next_start_1);
            if last_retained_glyphs.ends_at_zv || last_next_lisp >= dirty_start {
                return None;
            }
            if visible_display_value(
                evaluator,
                buf_id,
                crate::fixed_symbols::FONTIFICATION_FUNCTIONS.id(),
            )
            .is_some_and(|value| !value.is_nil())
            {
                let fontified_sym = Value::symbol("fontified");
                let mut pos = body_rows[0].start_buffer_pos?.to_char_pos();
                let end_pos = last_next_lisp.to_char_pos();
                while pos < end_pos {
                    let (val, _, run_end) = buffer.get_property_run_at_char_pos(pos, fontified_sym);
                    if val.is_none_or(Value::is_nil) || run_end <= pos {
                        return None;
                    }
                    pos = run_end;
                }
            }
        }
        let old_window_start = body_rows[0].start_buffer_pos?;
        // Verify the retained first body row sits at the exact recorded top + vscroll.
        if body_rows[0].y != body_top.checked_add(i64::from(recorded.window.vscroll))? {
            return None;
        }
        let new_top_y = body_top.checked_add(i64::from(params.vscroll))?;

        let shift_plan = match (window_start == old_window_start, vscroll_change) {
            // Unshifted, unedited viewports are handled by `query_published_motion_snapshot`.
            // Unshifted viewports with an offscreen-below edit reuse the retained body verbatim.
            (true, VscrollChange::Unchanged) => match edit_relation {
                RetainedEditRelation::Unchanged => return None,
                RetainedEditRelation::EditedStrictlyBelow { .. } => {
                    ShiftedRetainedPositionPlan::PureVscroll { dy: 0 }
                }
            },
            (true, VscrollChange::ContentShift(shift)) => {
                if new_top_y > body_top || new_top_y.checked_add(body_rows[0].height)? <= body_top {
                    return None;
                }
                ShiftedRetainedPositionPlan::PureVscroll { dy: shift.get() }
            }
            (false, VscrollChange::Unchanged | VscrollChange::ContentShift(_)) => {
                if let Some(s) = body_rows
                    .iter()
                    .position(|row| row.start_buffer_pos == Some(window_start))
                {
                    if s == 0 {
                        return None;
                    }
                    if params.display_line_numbers.enabled()
                        && (params.display_line_numbers
                            != crate::types::DisplayLineNumbersMode::Absolute
                            || !absolute_line_number_width_invariant_on_forward_shift(
                                buffer, evaluator, published,
                            ))
                    {
                        return None;
                    }
                    // Prove `body_rows[s]` is a clean non-continued source-line restart
                    // on an exact integer row origin (no fractional-height phase drift).
                    let previous = body_rows[s - 1];
                    let previous_glyphs = retained
                        .matrix
                        .rows
                        .get(usize::try_from(previous.row).ok()?)?;
                    let target_glyphs = retained
                        .matrix
                        .rows
                        .get(usize::try_from(body_rows[s].row).ok()?)?;
                    let source_start = window_start.as_i64() - 1;
                    if previous_glyphs.continued
                        || target_glyphs.pixel_y.fract() != 0.0
                        || previous_glyphs.next_buffer_row_start()
                            != Some(window_start.to_char_pos().get())
                        || !previous.end_source.is_buffer()
                        || previous.truncated_end_buffer_pos.is_some()
                        || source_start <= 0
                        || RustBufferAccess::new(buffer)
                            .forward_scroll_measurement(source_start - 1, source_start)
                            != ForwardScrollMeasurement::SourceLineEstimate
                    {
                        return None;
                    }
                    if new_top_y > body_top
                        || new_top_y.checked_add(body_rows[s].height)? <= body_top
                    {
                        return None;
                    }
                    if published
                        .iter_points()
                        .any(|pt| pt.row >= body_rows[s].row && pt.buffer_pos < window_start)
                    {
                        return None;
                    }
                    let dy = new_top_y.checked_sub(body_rows[s].y)?;
                    ShiftedRetainedPositionPlan::ForwardScroll {
                        start_row_idx: s,
                        dy,
                    }
                } else if window_start < old_window_start
                    && target >= old_window_start
                    && !params.display_line_numbers.enabled()
                {
                    // Require a clean literal newline right before `old_window_start`
                    // so `DisplayVectorRewalk` at `target == old_window_start` never
                    // depends on omitted mid-line wrap/bidi context.
                    let old_source_start = old_window_start.as_i64() - 1;
                    let old_byte_pos = buffer.lisp_pos_to_emacs_byte_pos(old_window_start);
                    let display_table_active = live_frame
                        .find_window(window)
                        .and_then(|win| win.display())
                        .is_some_and(|display| !display.display_table.is_nil())
                        || [
                            crate::neovm_bridge::LayoutVar::BufferDisplayTable,
                            crate::neovm_bridge::LayoutVar::StandardDisplayTable,
                        ]
                        .into_iter()
                        .any(|var| {
                            crate::neovm_bridge::resolve_single_layout_var(
                                buffer,
                                evaluator.variables(),
                                var,
                            )
                            .is_some_and(|val| !val.is_nil())
                        });
                    if old_source_start <= 0
                        || display_table_active
                        || buffer.char_before_emacs_byte_pos(old_byte_pos) != Some('\n')
                        || RustBufferAccess::new(buffer)
                            .forward_scroll_measurement(old_source_start - 1, old_source_start)
                            != ForwardScrollMeasurement::SourceLineEstimate
                    {
                        return None;
                    }
                    let point_affects_geom = retained.key.show_trailing_whitespace
                        || current_line_hscroll
                        || composition_break_at_point
                        || has_composition;
                    let prefix = self.query_cache.cached_prefix_metrics_to(
                        evaluator,
                        super::query_cache::CachedPrefixMetricsRequest {
                            frame,
                            window,
                            start: window_start,
                            end: old_window_start,
                            point_move_affects_geometry: point_affects_geom,
                            text_body_width: layout.regions().text_body.width,
                            paragraph_direction: params.bidi_paragraph_directions.text,
                        },
                    )?;
                    if new_top_y > body_top
                        || new_top_y.checked_add(prefix.first_row_height)? <= body_top
                    {
                        return None;
                    }
                    let dy = new_top_y
                        .checked_add(prefix.height)?
                        .checked_sub(body_rows[0].y)?;
                    ShiftedRetainedPositionPlan::BackwardScroll {
                        prefix_rows: prefix.rows,
                        dy,
                    }
                } else {
                    return None;
                }
            }
            (_, VscrollChange::ViewportGeometryChanged) => return None,
        };

        let (start_row_idx, row_offset, dy) = match shift_plan {
            ShiftedRetainedPositionPlan::PureVscroll { dy } => (0usize, 0i64, dy),
            ShiftedRetainedPositionPlan::ForwardScroll { start_row_idx, dy } => {
                (start_row_idx, 0i64, dy)
            }
            ShiftedRetainedPositionPlan::BackwardScroll { prefix_rows, dy } => {
                (0usize, i64::try_from(prefix_rows).ok()?, dy)
            }
        };

        let slice = &body_rows[start_row_idx..];
        if slice.iter().any(|row| {
            row.height <= 0 || row.start_buffer_pos.is_none() || row.end_buffer_pos.is_none()
        }) || slice.windows(2).any(|pair| {
            pair[0].y.checked_add(pair[0].height) != Some(pair[1].y)
                || pair[0].row.checked_add(1) != Some(pair[1].row)
        }) {
            return None;
        }
        let span_end = slice
            .iter()
            .rev()
            .find_map(|row| row.end_buffer_pos)
            .unwrap_or(window_start);
        let plist_start = window_start.max(old_window_start);
        if !layout_query_plists_are_current(evaluator, buffer, published, plist_start, span_end) {
            return None;
        }
        let first_row_idx = body_rows[0].row;
        let min_old_row = slice.first()?.row;
        let row_delta = first_row_idx
            .checked_add(row_offset)?
            .checked_sub(min_old_row)?;
        let mut kept_len = 0usize;
        let mut max_old_row = min_old_row;
        for (offset, row) in slice.iter().enumerate() {
            let shifted_y = row.y.checked_add(dy)?;
            if shifted_y >= body_bottom {
                break;
            }
            if shifted_y.checked_add(row.height)? <= body_top {
                return None;
            }
            row.row.checked_add(row_delta)?;
            max_old_row = row.row;
            kept_len = offset + 1;
        }
        if kept_len == 0 {
            return None;
        }
        let mut last_row = (*slice[kept_len - 1]).clone();
        last_row.row = last_row.row.checked_add(row_delta)?;
        last_row.y = last_row.y.checked_add(dy)?;
        let last_glyphs = retained
            .matrix
            .rows
            .get(usize::try_from(max_old_row).ok()?)?;
        let _disposition = verify_shifted_position_target(
            published,
            target,
            window_start,
            min_old_row,
            max_old_row,
            body_bottom,
            &last_row,
            last_glyphs,
            slice.get(kept_len).copied(),
        )?;
        let query_end = slice[..kept_len]

        let map_row = |old_row: i64| -> Option<i64> {
            (old_row >= min_old_row && old_row <= max_old_row)
                .then(|| old_row.checked_add(row_delta))
                .flatten()
        };
        let mut shifted_points = Vec::with_capacity(published.points.len());
        for pt in &published.points {
            let Some(new_row) = map_row(pt.row) else {
                continue;
            };
            let mut p = pt.clone();
            p.row = new_row;
            p.y = p.y.checked_add(dy)?;
            shifted_points.push(p);
        }
        let shifted_point_rows = match published.point_rows.as_ref() {
            Some(rows) => {
                let mut mapped = Vec::with_capacity(rows.rows.len());
                for row in &rows.rows {
                    let Some(new_row) = map_row(row.row()) else {
                        continue;
                    };
                    mapped.push(row.try_replaced_placement(
                        new_row,
                        row.y().checked_add(dy)?,
                        0,
                    )?);
                }
                Some(neovm_core::window::DisplayPointRows { rows: mapped })
            }
            None => None,
        };
        let shifted_display_strings = published.display_strings.filter_map_glyphs(|mut glyph| {
            glyph.row = map_row(glyph.row)?;
            Some(glyph)
        });
        let zv = buffer.accessible_char_region().end_lisp();
        let query_end = if last_glyphs.ends_at_zv {
            zv
        } else {
            neovm_core::buffer::LispCharPos1::from_one_based_usize(
                last_glyphs.next_buffer_row_start()?.checked_add(1)?,
            )
            .min(zv)
        };
        let mut invisible_entry_starts = published.invisible_entry_starts.clone();
        invisible_entry_starts.retain(|&pos| pos >= window_start && pos <= query_end);
        let snapshot = published.project_shifted_body(neovm_core::window::ShiftedBodyProjection {
            rows: shifted_rows,
            body_rows: shifted_body_rows,
            points: shifted_points,
            point_rows: shifted_point_rows,
            display_strings: shifted_display_strings,
            invisible_entry_starts,
        });
        Some(WindowLayoutQuery::new(query_end, Some(snapshot)))
    }

    /// Reuse the window's retained `display_snapshot` for a `Viewport` query
    /// (e.g. `posn-at-x-y` in `pixel-scroll-precision` during back-to-back
    /// scroll events before redisplay or while live terminal output appends
    /// strictly below the viewport) whenever the shifted retained rows still
    /// cover the entire visible text body (`body_top .. body_bottom`) or reach
    /// `ZV` with no edits.
    pub(super) fn query_shifted_retained_viewport_snapshot(
        &self,
        evaluator: &Context,
        frame: FrameId,
        window: WindowId,
    ) -> Option<WindowLayoutQuery> {
        use crate::incremental_layout::{VscrollChange, VscrollMode};

        let live_frame = evaluator.frame_manager().get(frame)?;
        if live_frame.effective_window_system().is_none()
            || live_frame.minibuffer_window == Some(window)
        {
            return None;
        }
        let leaf = live_frame.find_window(window)?;
        if leaf.hscroll() != 0 {
            return None;
        }
        let buf_id = leaf.buffer_id()?;
        let buffer = evaluator.buffer_manager().get(buf_id)?;
        let window_id = DisplayWindowId::new(window.0 as i64);
        let retained = self.retained_window_matrix(frame, window_id)?;
        if retained.validity != MatrixValidity::Valid {
            return None;
        }
        let edit_relation = RetainedEditRelation::classify(retained, buffer)?;
        let published = match live_frame.redisplay_snapshot(window) {
            Some(live) => {
                if !std::ptr::eq(retained.display_snapshot.as_ref(), live) {
                    return None;
                }
                live
            }
            None => retained.display_snapshot.as_ref(),
        };
        if published.window_id != window
            || !published.regions_materialized
            || published.content_kind != SnapshotContentKind::FullPresentation
            || published.display_when_status
                != neovm_core::window::SnapshotDisplayWhenStatus::NoSites
        {
            return None;
        }
        let body_top_f = published.regions.text_body.y - published.regions.outer.y;
        let body_bottom_f = published.regions.text_body.bottom() - published.regions.outer.y;
        if body_top_f.fract() != 0.0 || body_bottom_f.fract() != 0.0 {
            return None;
        }
        let body_top = body_top_f as i64;
        let body_bottom = body_bottom_f as i64;
        let history = self.frame_visual_histories.get(frame)?;
        if history.display_when_for(window_id)?.record != DisplayWhenRecord::NoSites {
            return None;
        }
        history
            .cursor_sources_ref(window_id)?
            .ordinary_cursor_source_proof()?;

        let recorded = published.layout_freshness.as_ref()?;
        let current =
            evaluator.window_display_snapshot_freshness_at_live_point(frame, window, buf_id)?;
        let point_moved = recorded.window.point != current.window.point;
        if current.window.hscroll != 0
            || ((retained.key.show_trailing_whitespace
                || retained.key.display_line_numbers.enabled()
                || published.line_number_cols != 0)
                && point_moved)
        {
            return None;
        }
        let prev_vscroll = VscrollMode::from_window_params(recorded.window.vscroll, true, false);
        let next_vscroll = VscrollMode::from_window_params(current.window.vscroll, true, false);
        let vscroll_change = prev_vscroll.delta_to(next_vscroll);
        if matches!(vscroll_change, VscrollChange::ViewportGeometryChanged)
            || !matches!(next_vscroll, VscrollMode::ShiftContentUp { .. })
        {
            return None;
        }
        let mut point_aligned = current.clone();
        point_aligned.window.point = recorded.window.point;
        if matches!(
            edit_relation,
            RetainedEditRelation::EditedStrictlyBelow { .. }
        ) {
            if recorded.buffer.accessible_chars.start() != current.buffer.accessible_chars.start()
                || recorded.buffer.accessible_bytes.start()
                    != current.buffer.accessible_bytes.start()
            {
                return None;
            }
            point_aligned.buffer.modified_tick = recorded.buffer.modified_tick;
            point_aligned.buffer.chars_modified_tick = recorded.buffer.chars_modified_tick;
            point_aligned.buffer.props_modified_tick = recorded.buffer.props_modified_tick;
            point_aligned.buffer.accessible_chars = recorded.buffer.accessible_chars;
            point_aligned.buffer.accessible_bytes = recorded.buffer.accessible_bytes;
            point_aligned.buffer.total_chars = recorded.buffer.total_chars;
            point_aligned.buffer.total_emacs_bytes = recorded.buffer.total_emacs_bytes;
        }
        let pinned = recorded.match_for_reuse(
            &point_aligned,
            SnapshotReuseScope::QueryRowContent,
            FontificationHookMatch::DeferredToPendingFontificationCheck,
        )?;
        let has_composition = buffer.text_props_has_property_anywhere(Value::from_sym_id(
            neovm_core::emacs_core::intern::WellKnown::Composition.id(),
        ));
        if has_composition
            || point_breaks_static_composition(
                buffer,
                recorded.window.point.to_char_pos(),
                current.window.point.to_char_pos(),
            )
        {
            return None;
        }
        let current_line_hscroll = evaluator
            .variable_value_in_buffer_inline(
                Some(buffer),
                neovm_core::emacs_core::intern::WellKnown::AutoHscrollMode.id(),
            )
            .is_some_and(|value| value.is_symbol_named("current-line", evaluator.symbol_mode()));
        let composition_break_at_point =
            neovm_core::emacs_core::intern::lookup_interned("composition-break-at-point")
                .and_then(|sym| evaluator.variable_value_in_buffer_inline(Some(buffer), sym))
                .is_some_and(|value| !value.is_nil());
        if current_line_hscroll || (composition_break_at_point && point_moved) {
            return None;
        }
        match edit_relation {
            RetainedEditRelation::Unchanged => {
                let SnapshotFontificationStatus::Satisfied(_) =
                    snapshot_fontification_status(evaluator, buffer, published, pinned)
                else {
                    return None;
                };
            }
            RetainedEditRelation::EditedStrictlyBelow { .. } => {}
        }

        let body_rows: Vec<&neovm_core::window::DisplayRowSnapshot> = published
            .rows
            .iter()
            .filter(|row| row.start_buffer_pos.is_some())
            .collect();
        if body_rows.is_empty() {
            return None;
        }
        if let RetainedEditRelation::EditedStrictlyBelow { dirty_start } = edit_relation {
            let last_retained = body_rows.last()?;
            let last_retained_glyphs = retained
                .matrix
                .rows
                .get(usize::try_from(last_retained.row).ok()?)?;
            let last_next_start_1 = last_retained_glyphs
                .next_buffer_row_start()?
                .checked_add(1)?;
            let last_next_lisp =
                neovm_core::buffer::LispCharPos1::from_one_based_usize(last_next_start_1);
            if last_retained_glyphs.ends_at_zv || last_next_lisp >= dirty_start {
                return None;
            }
            if visible_display_value(
                evaluator,
                buf_id,
                crate::fixed_symbols::FONTIFICATION_FUNCTIONS.id(),
            )
            .is_some_and(|value| !value.is_nil())
            {
                let fontified_sym = Value::symbol("fontified");
                let mut pos = body_rows[0].start_buffer_pos?.to_char_pos();
                let end_pos = last_next_lisp.to_char_pos();
                while pos < end_pos {
                    let (val, _, run_end) = buffer.get_property_run_at_char_pos(pos, fontified_sym);
                    if val.is_none_or(Value::is_nil) || run_end <= pos {
                        return None;
                    }
                    pos = run_end;
                }
            }
        }
        let window_start = current.window.window_start;
        let old_window_start = body_rows[0].start_buffer_pos?;
        if body_rows[0].y != body_top.checked_add(i64::from(recorded.window.vscroll))? {
            return None;
        }
        let new_top_y = body_top.checked_add(i64::from(current.window.vscroll))?;
        let (start_row_idx, dy) = match (window_start == old_window_start, vscroll_change) {
            (true, VscrollChange::Unchanged) => match edit_relation {
                RetainedEditRelation::Unchanged => return None,
                RetainedEditRelation::EditedStrictlyBelow { .. } => (0usize, 0i64),
            },
            (true, VscrollChange::ContentShift(shift)) => {
                if new_top_y > body_top || new_top_y.checked_add(body_rows[0].height)? <= body_top {
                    return None;
                }
                (0usize, shift.get())
            }
            (false, VscrollChange::Unchanged | VscrollChange::ContentShift(_)) => {
                let s = body_rows
                    .iter()
                    .position(|row| row.start_buffer_pos == Some(window_start))?;
                if s == 0 || retained.key.display_line_numbers.enabled() {
                    return None;
                }
                let previous = body_rows[s - 1];
                let previous_glyphs = retained
                    .matrix
                    .rows
                    .get(usize::try_from(previous.row).ok()?)?;
                let target_glyphs = retained
                    .matrix
                    .rows
                    .get(usize::try_from(body_rows[s].row).ok()?)?;
                let source_start = window_start.as_i64() - 1;
                if previous_glyphs.continued
                    || target_glyphs.pixel_y.fract() != 0.0
                    || previous_glyphs.next_buffer_row_start()
                        != Some(window_start.to_char_pos().get())
                    || !previous.end_source.is_buffer()
                    || previous.truncated_end_buffer_pos.is_some()
                    || source_start <= 0
                    || RustBufferAccess::new(buffer)
                        .forward_scroll_measurement(source_start - 1, source_start)
                        != ForwardScrollMeasurement::SourceLineEstimate
                {
                    return None;
                }
                if new_top_y > body_top || new_top_y.checked_add(body_rows[s].height)? <= body_top {
                    return None;
                }
                if published
                    .iter_points()
                    .any(|pt| pt.row >= body_rows[s].row && pt.buffer_pos < window_start)
                {
                    return None;
                }
                (s, new_top_y.checked_sub(body_rows[s].y)?)
            }
            (_, VscrollChange::ViewportGeometryChanged) => return None,
        };

        let slice = &body_rows[start_row_idx..];
        if slice.iter().any(|row| {
            row.height <= 0 || row.start_buffer_pos.is_none() || row.end_buffer_pos.is_none()
        }) || slice.windows(2).any(|pair| {
            pair[0].y.checked_add(pair[0].height) != Some(pair[1].y)
                || pair[0].row.checked_add(1) != Some(pair[1].row)
        }) {
            return None;
        }
        let span_end = slice
            .iter()
            .rev()
            .find_map(|row| row.end_buffer_pos)
            .unwrap_or(window_start);
        let snapshot = published.translate_rows(neovm_core::window::SnapshotRowTranslation {
            row_range: min_old_row..=max_old_row,
            row_delta,
            y_delta: dy,
            points: neovm_core::window::SnapshotPointTranslation::Translate,
            body_rows: neovm_core::window::SnapshotBodyRowsTranslation::RebuildFromTranslatedRows {
                first_row_idx,
                body_top,
            },
            invisible_entries: neovm_core::window::InvisibleEntryFilter::Inclusive {
                start: window_start,
                end: query_end,
            },
            tail: neovm_core::window::SnapshotTailPreservation::TruncatedOrViewport,
            layout_freshness: None,
        })?;
        debug_assert_eq!(snapshot.rows.len(), kept_len);

        if !layout_query_plists_are_current(evaluator, buffer, published, window_start, span_end) {
            return None;
        }

        let first_row_idx = body_rows[0].row;
        let min_old_row = slice.first()?.row;
        let row_delta = first_row_idx.checked_sub(min_old_row)?;
        let mut shifted_rows = Vec::with_capacity(slice.len());
        let mut shifted_body_rows = Vec::with_capacity(slice.len());
        let mut max_old_row = min_old_row;
        for (offset, row) in slice.iter().enumerate() {
            let shifted_y = row.y.checked_add(dy)?;
            if shifted_y >= body_bottom {
                break;
            }
            if shifted_y.checked_add(row.height)? <= body_top {
                return None;
            }
            let new_row = first_row_idx.checked_add(i64::try_from(offset).ok()?)?;
            max_old_row = row.row;
            let mut r = (*row).clone();
            r.row = new_row;
            r.y = shifted_y;
            shifted_body_rows.push(neovm_core::window::PresentedBodyRowSnapshot {
                output_row: new_row,
                body_row: new_row.checked_sub(first_row_idx)?,
                body_y: shifted_y.checked_sub(body_top)?,
            });
            shifted_rows.push(r);
        }
        let last_row = shifted_rows.last()?;
        let last_glyphs = retained
            .matrix
            .rows
            .get(usize::try_from(max_old_row).ok()?)?;
        // A full `Viewport` query must cover down to `body_bottom` (or reach
        // `ZV` on an unedited buffer where no lines exist below).
        let covers_viewport = last_row.y.checked_add(last_row.height)? >= body_bottom
            || (last_glyphs.ends_at_zv && edit_relation == RetainedEditRelation::Unchanged);
        if !covers_viewport {
            return None;
        }
        let map_row = |old_row: i64| -> Option<i64> {
            (old_row >= min_old_row && old_row <= max_old_row)
                .then(|| old_row.checked_add(row_delta))
                .flatten()
        };
        let mut shifted_points = Vec::with_capacity(published.points.len());
        for pt in &published.points {
            let Some(new_row) = map_row(pt.row) else {
                continue;
            };
            let mut p = pt.clone();
            p.row = new_row;
            p.y = p.y.checked_add(dy)?;
            shifted_points.push(p);
        }
        let shifted_point_rows = match published.point_rows.as_ref() {
            Some(rows) => {
                let mut mapped = Vec::with_capacity(rows.rows.len());
                for row in &rows.rows {
                    let Some(new_row) = map_row(row.row()) else {
                        continue;
                    };
                    mapped.push(row.try_replaced_placement(
                        new_row,
                        row.y().checked_add(dy)?,
                        0,
                    )?);
                }
                Some(neovm_core::window::DisplayPointRows { rows: mapped })
            }
            None => None,
        };
        let shifted_display_strings = published.display_strings.filter_map_glyphs(|mut glyph| {
            glyph.row = map_row(glyph.row)?;
            Some(glyph)
        });
        let zv = buffer.accessible_char_region().end_lisp();
        let query_end = if last_glyphs.ends_at_zv {
            zv
        } else {
            neovm_core::buffer::LispCharPos1::from_one_based_usize(
                last_glyphs.next_buffer_row_start()?.checked_add(1)?,
            )
            .min(zv)
        };
        let mut invisible_entry_starts = published.invisible_entry_starts.clone();
        invisible_entry_starts.retain(|&pos| pos >= window_start && pos <= query_end);
        let snapshot = published.project_shifted_body(neovm_core::window::ShiftedBodyProjection {
            rows: shifted_rows,
            body_rows: shifted_body_rows,
            points: shifted_points,
            point_rows: shifted_point_rows,
            display_strings: shifted_display_strings,
            invisible_entry_starts,
        });
        Some(WindowLayoutQuery::new(query_end, Some(snapshot)))
    }
}

enum ShiftedRetainedPositionPlan {
    PureVscroll { dy: i64 },
    ForwardScroll { start_row_idx: usize, dy: i64 },
    BackwardScroll { prefix_rows: usize, dy: i64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShiftedPositionTargetDisposition {
    AboveWindowStart,
    VisibleInShiftedViewport,
    StrictlyBelowViewport,
}

#[allow(clippy::too_many_arguments)]
fn verify_shifted_position_target(
    published: &neovm_core::window::WindowDisplaySnapshot,
    target: neovm_core::buffer::LispCharPos1,
    window_start: neovm_core::buffer::LispCharPos1,
    first_shifted_old_row: i64,
    last_shifted_old_row: i64,
    body_bottom: i64,
    last_row: &neovm_core::window::DisplayRowSnapshot,
    last_glyphs: &neomacs_display_protocol::GlyphRow,
    after_last: Option<&neovm_core::window::DisplayRowSnapshot>,
) -> Option<ShiftedPositionTargetDisposition> {
    if target < window_start {
        return Some(ShiftedPositionTargetDisposition::AboveWindowStart);
    }
    let published_point = published.point_for_buffer_pos(target);
    let last_row_strictly_covers_viewport = last_row.y.checked_add(last_row.height)? >= body_bottom
        && last_glyphs.pixel_y.fract() == 0.0
        && last_glyphs.height_px.fract() == 0.0;
    let next_row_start = last_glyphs
        .next_buffer_row_start()
        .and_then(|pos| pos.checked_add(1))
        .map(neovm_core::buffer::LispCharPos1::from_one_based_usize);
    // When another retained row follows `last_row` in `published`, its
    // `start_buffer_pos` is the exact post-wrap/post-display resume position
    // and was already covered by `published`'s fontification check. When
    // `last_row` is the final row in `published`, require a clean non-continued
    // buffer newline break so neither an unfontified wrap-boundary character
    // nor a trailing replacing `'display` span at the wrap edge can be skipped.
    let boundary_proves_below = match after_last {
        Some(next_row) => {
            last_row.end_source.is_buffer()
                && next_row
                    .start_buffer_pos
                    .is_some_and(|start| target >= start)
        }
        None => {
            !last_glyphs.continued
                && last_row.end_source == neovm_core::window::DisplayRowEndSource::BufferNewline
        }
    };
    let target_strictly_below_viewport = last_row_strictly_covers_viewport
        && last_row.truncated_end_buffer_pos.is_none()
        && last_glyphs.displays_text
        && !last_glyphs.ends_at_zv
        && !last_glyphs.ends_in_ellipsis
        && !last_glyphs.ends_in_newline_from_string
        && boundary_proves_below
        && last_row.end_buffer_pos.is_some_and(|end| target > end)
        && next_row_start.is_some_and(|next| target >= next)
        && published_point
            .as_ref()
            .is_none_or(|pt| pt.row > last_shifted_old_row);
    if target_strictly_below_viewport {
        return Some(ShiftedPositionTargetDisposition::StrictlyBelowViewport);
    }
    let pt = published_point?;
    if pt.row < first_shifted_old_row
        || pt.row > last_shifted_old_row
        || !published.row_has_points(pt.row)
        || pt.role == neovm_core::window::DisplayPointRole::OverlaidMarker
    {
        return None;
    }
    Some(ShiftedPositionTargetDisposition::VisibleInShiftedViewport)
}

/// Returns `true` when no buffer overlay overlaps `[start, end]` inclusive of
/// both endpoints (so `before-string` at `start` and `after-string` at `end`
/// are excluded). Fails closed if the buffer has more than 32 overlays.
pub(super) fn no_overlay_overlaps_inclusive(
    buffer: &neovm_core::buffer::Buffer,
    start: neovm_core::buffer::LispCharPos1,
    end: neovm_core::buffer::LispCharPos1,
) -> bool {
    let overlays = buffer.overlays();
    if overlays.is_empty() {
        return true;
    }
    if overlays.len() > 32 {
        return false;
    }
    let start_byte = buffer.lisp_pos_to_emacs_byte_pos(start);
    let end_byte = buffer.lisp_pos_to_emacs_byte_pos(end);
    for overlay in overlays.overlays_in_gnu_lists_order() {
        let Some(ov_start) = overlays.overlay_start_emacs_byte_pos(overlay) else {
            return false;
        };
        let Some(ov_end) = overlays.overlay_end_emacs_byte_pos(overlay) else {
            return false;
        };
        if ov_start <= end_byte && ov_end >= start_byte {
            return false;
        }
    }
    true
}

/// Proves in O(1) that scrolling forward (or starting a `TextExtentGeometry`
/// query at a later visible row) in `DisplayLineNumbersMode::Absolute` cannot
/// change `lnum_width` (GNU `maybe_produce_line_number`, `src/xdisp.c:25574-25605`).
///
/// Since `new_start >= old_start`, `max_lnum_new >= max_lnum_old`, so
/// `lnum_width` cannot shrink. It can only grow if `max_lnum_new >= 10^w`,
/// where `w = published.line_number_cols - 2` (excluding the 2 surrounding
/// spaces, `src/xdisp.c:25608`). Bounding `max_lnum_new <= total_lines +
/// row_capacity` via the buffer's line index proves `lnum_width` is invariant.
fn absolute_line_number_width_invariant_on_forward_shift(
    buffer: &neovm_core::buffer::Buffer,
    evaluator: &Context,
    published: &neovm_core::window::WindowDisplaySnapshot,
) -> bool {
    let offset_zero = crate::neovm_bridge::resolve_single_layout_var(
        buffer,
        evaluator.variables(),
        crate::neovm_bridge::LayoutVar::DisplayLineNumbersOffset,
    )
    .is_none_or(|val| val.is_nil() || val.as_fixnum() == Some(0));
    if !offset_zero {
        return false;
    }
    let digits = published.line_number_cols.saturating_sub(2);
    if !(1..=18).contains(&digits) || published.line_number_row_capacity <= 0 {
        return false;
    }
    let Some(upper_exclusive) = 10i64.checked_pow(digits as u32) else {
        return false;
    };
    let widen = crate::neovm_bridge::resolve_single_layout_var(
        buffer,
        evaluator.variables(),
        crate::neovm_bridge::LayoutVar::DisplayLineNumbersWiden,
    )
    .is_some_and(|val| !val.is_nil());
    let accessible = buffer.accessible_emacs_byte_region();
    let range = if widen {
        neovm_core::buffer::EmacsByteRange::new(
            neovm_core::buffer::EmacsBytePos::ZERO,
            accessible.end(),
        )
    } else {
        neovm_core::buffer::EmacsByteRange::new(accessible.start(), accessible.end())
    };
    let Some(newlines) =
        buffer.indexed_newline_count(range, neovm_core::buffer::LineIndexBuild::ExistingOnly)
    else {
        return false;
    };
    let max_possible_lnum = (newlines as i64)
        .saturating_add(1)
        .saturating_add(published.line_number_row_capacity);
    max_possible_lnum < upper_exclusive
}

/// Shared per-row soundness check for reusing a published GUI row inside
/// `TextExtentGeometry` (clean and partial-dirty paths).
///
/// GNU `window_text_pixel_size` disables bidi (`it.bidi_p = false`), and
/// non-wrapping/non-truncated lines have identical layout across any
/// `x_limit >= exact_width_px` unless a `Stretch` glyph (such as `:align-to`)
/// depends on the window width.
fn row_supports_ltr_text_extent_reuse(
    row: &neovm_core::window::DisplayRowSnapshot,
    glyphs: &neomacs_display_protocol::glyph_matrix::GlyphRow,
    max_width_px: Option<i64>,
    width_differs_from_body: bool,
) -> bool {
    if !glyphs.displays_text
        || glyphs.reversed_p
        || glyphs.continued
        || glyphs.truncated_left
        || row.truncated_end_buffer_pos.is_some()
        || row.height <= 0
        || glyphs.height_px.fract() != 0.0
        || glyphs.line_spacing_px.fract() != 0.0
    {
        return false;
    }
    let mut exact_width_px = 0.0f32;
    for glyph in &glyphs.glyphs[neomacs_display_protocol::glyph_matrix::GlyphArea::Text.index()] {
        if glyph.bidi_level != 0 {
            return false;
        }
        if width_differs_from_body
            && matches!(
                glyph.glyph_type,
                neomacs_display_protocol::glyph_matrix::GlyphType::Stretch { .. }
            )
        {
            return false;
        }
        exact_width_px += glyph.pixel_width;
    }
    if let Some(limit) = max_width_px
        && (row.end_x > limit || exact_width_px > limit as f32)
    {
        return false;
    }
    true
}
