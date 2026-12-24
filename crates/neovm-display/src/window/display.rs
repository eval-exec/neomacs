use super::display_table_input::LayoutDisplayTableInputExt;
use super::invisibility_input::LayoutInvisibilityInputExt;
use super::{
    BufferLayoutInputState, FontificationHookMatch, Frame, FrameId, FrameManager,
    PinnedBufferSpanProof, SnapshotReuseScope, VerticalScrollBarType, Window,
    WindowDisplaySnapshot, WindowDisplaySnapshotFreshness, WindowDisplayState, WindowId,
};
use crate::emacs_core::neo::scroll::ScrollContextExt;
use crate::window::DisplayFrameExt;
use crate::window::DisplayFrameManagerExt;
use crate::window::LayoutPrefixInputExt;
use neovm_edit::buffer::{
    Buffer, BufferId, BufferManager, CharRange, EmacsByteLen, EmacsByteRange, LispCharPos1,
};
use neovm_eval::emacs_core::eval::data::window_layout_query::{
    LayoutQueryEntry, LayoutQueryExit, LayoutQueryInstallError,
};
use neovm_eval::emacs_core::eval::data::window_state::GnuWindowAccuracy;
use neovm_value::error::Flow;
use neovm_value::intern::WellKnown;
use neovm_value::value::{Value, borrow_string_text_properties_table_for_value};

/// Commit desired-matrix allocation at an explicit frame adjustment boundary.
/// The installed pure body query owns current geometry; getters never adjust it.
pub(crate) fn adjust_frame_glyph_matrices_in_state(
    frames: &FrameManager,
    buffers: &BufferManager,
    frame_id: FrameId,
) {
    let Some(frame) = frames.get(frame_id) else {
        return;
    };
    if frame.effective_window_system().is_none() {
        return;
    }
    // The pixel-division capacity needs a real graphical connection, matching
    // the evaluator-side adjuster in `redisplay_hooks::adjust_gui_glyph_matrices`
    // and GNU `FRAME_WINDOW_P`: a window-system parameter without a connection
    // keeps the line-count budget instead of dividing pixels by the sentinel 1.
    let smallest_font_height = match frame.display_identity() {
        crate::window::FrameDisplayIdentity::Graphical(identity) => {
            identity.smallest_opened_font_height()
        }
        crate::window::FrameDisplayIdentity::None => return,
    };
    for window_id in frame.all_leaf_ids() {
        let Some(window) = frame.find_window(window_id) else {
            continue;
        };
        let (Some(display), Some(redisplay)) = (window.display(), window.redisplay_state()) else {
            continue;
        };
        let Ok((_, body_height)) =
            neovm_eval::emacs_core::eval::display_query_hooks::window_body_dimensions(
                frames, buffers, frame_id, window_id,
            )
        else {
            continue;
        };
        let _ = display.glyph_matrix_row_scale.adjust(
            body_height,
            redisplay.vscroll,
            smallest_font_height,
        );
    }
}

/// One complete marker-backed viewport transition chosen by a scroll engine.
/// Row-based terminal and pixel-based graphical scrolling share its commit;
/// neither may leave point, start and the partial-row offset out of sync.
pub(crate) struct WindowScrollUpdate {
    pub frame: FrameId,
    pub window: WindowId,
    pub buffer: BufferId,
    pub start: LispCharPos1,
    pub point: LispCharPos1,
    pub(crate) hidden_top_pixels: i32,
}

impl WindowScrollUpdate {
    /// No Lisp callbacks occur between validating the target and updating all
    /// markers and redisplay flags. Callers validate their measurement inputs
    /// before entering this commit boundary.
    pub(crate) fn commit(
        self,
        eval: &mut neovm_eval::emacs_core::eval::Context,
    ) -> Result<(), neovm_value::error::Flow> {
        self.commit_with_matrix_adjustment(eval, false)
    }

    pub(crate) fn commit_with_matrix_adjustment(
        self,
        eval: &mut neovm_eval::emacs_core::eval::Context,
        force_matrix_adjustment: bool,
    ) -> Result<(), neovm_value::error::Flow> {
        use neovm_value::error::{LispCondition, signal};
        let invalid = || {
            signal(
                LispCondition::Error,
                vec![Value::string("Scroll window changed during measurement")],
            )
        };
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        let window = frames
            .get_mut(self.frame)
            .and_then(|frame| frame.find_window_mut(self.window))
            .ok_or_else(invalid)?;
        if window.buffer_id() != Some(self.buffer) {
            return Err(invalid());
        }
        let buffer = buffers.get(self.buffer).ok_or_else(invalid)?;
        let region = buffer.accessible_char_region();
        if self.start < region.start_lisp()
            || self.start > region.end_lisp()
            || self.point < region.start_lisp()
            || self.point > region.end_lisp()
        {
            return Err(invalid());
        }
        let position = buffer.lisp_pos_to_emacs_byte_pos(self.point);
        let adjust_old_point =
            matches!(window, Window::Leaf { point, old_point, .. } if point == old_point);
        buffers.goto_buffer_emacs_byte_pos(self.buffer, position);
        super::window_markers::set_window_point_with_marker(&mut buffers, window, self.point);
        super::window_markers::set_window_start_with_marker(&mut buffers, window, self.start);
        if adjust_old_point {
            super::window_markers::set_window_old_point_with_marker(
                &mut buffers,
                window,
                self.point,
            );
        }
        window.invalidate_window_end();
        let mut vscroll_grew = false;
        if let Window::Leaf {
            vscroll,
            preserve_vscroll_p,
            force_start,
            ..
        } = window
        {
            let next_vscroll = -self.hidden_top_pixels.max(0);
            vscroll_grew = next_vscroll < 0 && next_vscroll < *vscroll;
            *vscroll = next_vscroll;
            *preserve_vscroll_p = false;
            *force_start = true;
        }
        if vscroll_grew || force_matrix_adjustment {
            adjust_frame_glyph_matrices_in_state(
                eval.frame_manager(),
                eval.buffer_manager(),
                self.frame,
            );
        }
        eval.publish_committed_scroll_preview(self.frame, self.window);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WindowBufferDisplayDefaults {
    pub margins: Option<WindowMarginDefaults>,
    pub fringes: Option<WindowFringeDefaults>,
    pub scroll_bars: Option<WindowScrollBarDefaults>,
}

/// Raw buffer-local margin widths, extracted by the margins setter AFTER the
/// buffer is installed (GNU `set_window_margins`, src/window.c:8438).
#[derive(Clone, Copy, Debug)]
pub(crate) struct WindowMarginDefaults {
    pub left: Value,
    pub right: Value,
}

/// Raw buffer-local fringe settings. `right_width` is the buffer-local value,
/// not a copy of the left width: GNU passes both values to
/// `set_window_fringes`, where nil means the frame default.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WindowFringeDefaults {
    pub left_width: Value,
    pub right_width: Value,
    pub(crate) outside_margins: bool,
}

/// Raw buffer-local scroll-bar settings. Width and height are extracted in
/// GNU `set_window_scroll_bars` order, after the buffer install.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WindowScrollBarDefaults {
    pub(crate) vertical_width: Value,
    pub vertical_type: Value,
    pub(crate) horizontal_height: Value,
    pub(crate) horizontal_type: Value,
}

pub(crate) fn frame_line_height(frame: &Frame) -> i64 {
    frame.char_height.max(1.0).round() as i64
}

pub(crate) fn canon_y_from_pixel_y(frame: &Frame, y: i64) -> Value {
    let unit = frame_line_height(frame).max(1);
    if y % unit != 0 {
        Value::make_float(y as f64 / unit as f64)
    } else {
        Value::fixnum(y / unit)
    }
}

pub(crate) fn left_scroll_bar_area_width(frame: &Frame, display: &WindowDisplayState) -> i64 {
    if matches!(
        effective_vertical_scroll_bar_type(frame, display)
            .and_then(|value| VerticalScrollBarType::from_symbol_value(&value)),
        Some(VerticalScrollBarType::Left)
    ) {
        vertical_scroll_bar_area_width(frame, display)
    } else {
        0
    }
}

pub(crate) fn right_scroll_bar_area_width(frame: &Frame, display: &WindowDisplayState) -> i64 {
    if matches!(
        effective_vertical_scroll_bar_type(frame, display)
            .and_then(|value| VerticalScrollBarType::from_symbol_value(&value)),
        Some(VerticalScrollBarType::Right)
    ) {
        vertical_scroll_bar_area_width(frame, display)
    } else {
        0
    }
}

pub(crate) fn vertical_scroll_bar_cols(frame: &Frame, display: &WindowDisplayState) -> i64 {
    let width = vertical_scroll_bar_area_width(frame, display);
    if width == 0 {
        0
    } else {
        (width + frame.char_width.max(1.0).round() as i64 - 1)
            / frame.char_width.max(1.0).round() as i64
    }
}

/// Stage-4 W5/E13 upper extension trait over the eval-owned type.
#[doc(hidden)]
pub trait WindowDisplayContextExt {
    fn set_window_point_for_redisplay(
        &mut self,
        frame_id: FrameId,
        window_id: WindowId,
        point_lisp: LispCharPos1,
    );

    fn create_window_markers_for_root(&mut self, frame_id: FrameId, buffer_id: BufferId);

    fn create_window_markers_for_minibuffer(&mut self, frame_id: FrameId, buffer_id: BufferId);

    fn sync_window_positions(&mut self, buffer_id: BufferId);

    fn window_layout_attempt_freshness(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        source_buffer_id: BufferId,
    ) -> Option<crate::window::WindowLayoutAttemptFreshness>;

    fn window_layout_attempt_freshness_with_capture(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        source_buffer_id: BufferId,
        capture: impl FnMut(&Self, BufferId) -> Option<super::WindowBufferLayoutInputState>,
    ) -> Option<crate::window::WindowLayoutAttemptFreshness>;

    fn window_layout_attempt_freshness_after_span<'a>(
        &self,
        before: &'a crate::window::WindowLayoutAttemptFreshness,
        admission: super::WindowLayoutLispAdmission,
    ) -> Option<std::borrow::Cow<'a, crate::window::WindowLayoutAttemptFreshness>>;

    fn install_window_layout_query<F>(&mut self, query: F) -> Result<(), LayoutQueryInstallError>
    where
        F: FnMut(
                &mut Self,
                FrameId,
                WindowId,
                crate::window::WindowLayoutQueryScope,
            ) -> crate::window::WindowLayoutQueryOutcome
            + 'static;

    /// Whether a layout query is currently running on this owner.
    fn window_layout_query_running(&self) -> bool;

    /// Whether a nested layout query on this owner would be refused as `LayoutBusy`
    /// (exclusive non-reentrant callback or reentrant recursion cap reached).
    fn window_layout_query_cannot_reenter(&self) -> bool;

    fn query_window_layout(
        &mut self,
        frame_id: FrameId,
        window_id: WindowId,
    ) -> Result<crate::window::WindowLayoutQueryOutcome, Flow>;

    fn query_window_layout_scope(
        &mut self,
        frame_id: FrameId,
        window_id: WindowId,
        scope: crate::window::WindowLayoutQueryScope,
    ) -> Result<crate::window::WindowLayoutQueryOutcome, Flow>;

    #[must_use = "a committed window start owes window-scroll-functions a run"]
    fn publish_redisplay_window_start(
        &mut self,
        frame_id: FrameId,
        window_id: WindowId,
        window_start_lisp: LispCharPos1,
    ) -> crate::window::WindowStartCommit;

    /// Apply the result of GNU `compute_window_start_on_continuation_line`
    /// (`src/xdisp.c:19805`, `:20580`, `:21016`): update `w->start` silently
    /// without running `window-scroll-functions`, and set live `w->force_start`
    /// when `set_force_start` is true (Call site 2) while preserving any
    /// existing `w->force_start` when `set_force_start` is false (Call site 1).
    fn commit_continuation_window_start(
        &mut self,
        frame_id: FrameId,
        window_id: WindowId,
        window_start_lisp: LispCharPos1,
        set_force_start: bool,
    );

    fn publish_redisplay_window_end(
        &mut self,
        frame_id: FrameId,
        window_id: WindowId,
        window_end: crate::window::WindowEndRecord,
    );

    fn begin_redisplay_window_end_attempt(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> Option<crate::window::WindowEndAttempt>;

    fn reject_redisplay_window_end_attempt(&mut self, attempt: crate::window::WindowEndAttempt);

    fn buffer_layout_inputs(
        &self,
        buffer_id: BufferId,
    ) -> Option<super::WindowBufferLayoutInputState>;

    fn redisplay_buffer_layout_inputs(&self, buffer_id: BufferId)
    -> Option<BufferLayoutInputState>;

    fn capture_buffer_layout_inputs<Fontification>(
        &self,
        buffer_id: BufferId,
        capture_fontification: impl FnOnce(&neovm_edit::buffer::Buffer) -> Fontification,
    ) -> Option<BufferLayoutInputState<Fontification>>;

    fn layout_word_wrap_policy(&self, buffer_id: BufferId) -> Option<super::WordWrapPolicy>;

    fn layout_display_table_input(
        &self,
        buffer_id: BufferId,
    ) -> Option<super::LayoutDisplayTableInput>;

    fn layout_invisibility_input(
        &self,
        buffer_id: BufferId,
    ) -> Option<super::LayoutInvisibilityInput>;

    fn layout_prefix_inputs(&self, buffer_id: BufferId) -> Option<super::LayoutPrefixInputs>;

    fn window_display_snapshot_freshness(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> Option<WindowDisplaySnapshotFreshness>;

    fn window_display_snapshot_freshness_at_live_point(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> Option<WindowDisplaySnapshotFreshness>;

    fn fresh_window_display_snapshot(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> Option<&WindowDisplaySnapshot>;

    fn fresh_window_display_snapshot_for(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        current: &WindowDisplaySnapshotFreshness,
    ) -> Option<&WindowDisplaySnapshot>;

    fn fresh_window_display_snapshot_for_span(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        current: &WindowDisplaySnapshotFreshness,
        span: FontificationSpan,
    ) -> Option<&WindowDisplaySnapshot>;

    fn fresh_viewport_display_snapshot(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> Option<std::sync::Arc<WindowDisplaySnapshot>>;

    fn fresh_viewport_or_scroll_carried_snapshot(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> Option<std::sync::Arc<WindowDisplaySnapshot>>;

    fn fresh_viewport_or_scroll_carried_snapshot_for(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        current: &WindowDisplaySnapshotFreshness,
    ) -> Option<std::sync::Arc<WindowDisplaySnapshot>>;

    fn fresh_viewport_or_scroll_carried_snapshot_for_motion(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
        current: &WindowDisplaySnapshotFreshness,
    ) -> Option<std::sync::Arc<WindowDisplaySnapshot>>;

    fn fresh_published_redisplay_snapshot_for_motion_span(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
        current: &WindowDisplaySnapshotFreshness,
        span: FontificationSpan,
    ) -> Option<std::sync::Arc<WindowDisplaySnapshot>>;

    fn fresh_scroll_carried_snapshot_for_motion(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
        current: &WindowDisplaySnapshotFreshness,
    ) -> Option<std::sync::Arc<WindowDisplaySnapshot>>;

    fn fresh_scroll_carried_snapshot_for_motion_span(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
        current: &WindowDisplaySnapshotFreshness,
        span: FontificationSpan,
    ) -> Option<std::sync::Arc<WindowDisplaySnapshot>>;

    fn retained_position_rows_fresh_ignoring_point(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
        current: &WindowDisplaySnapshotFreshness,
    ) -> bool;

    fn retained_position_rows_fresh_ignoring_point_for_span(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
        current: &WindowDisplaySnapshotFreshness,
        span: FontificationSpan,
    ) -> bool;
    fn gnu_window_accuracy(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> Option<GnuWindowAccuracy>;

    fn gnu_current_matrix_snapshot(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> Option<&WindowDisplaySnapshot>;
}

impl WindowDisplayContextExt for neovm_eval::emacs_core::eval::Context {
    /// Move a window's point marker during redisplay (GNU force_start branch
    /// moving point into the window). The buffer point for the selected
    /// window is the caller's responsibility.
    fn set_window_point_for_redisplay(
        &mut self,
        frame_id: FrameId,
        window_id: WindowId,
        point_lisp: LispCharPos1,
    ) {
        let (frames, mut buffers) = self.frame_manager_and_buffer_view_mut();
        if let Some(window) = frames
            .get_mut(frame_id)
            .and_then(|frame| frame.find_window_mut(window_id))
        {
            super::window_markers::set_window_point_with_marker(&mut buffers, window, point_lisp);
        }
    }

    fn create_window_markers_for_root(&mut self, frame_id: FrameId, buffer_id: BufferId) {
        let (frames, mut buffers) = self.frame_manager_and_buffer_view_mut();
        let root = frames.get_mut(frame_id).unwrap().root_window_mut();
        debug_assert_eq!(root.buffer_id(), Some(buffer_id));
        super::window_markers::attach_window_position_markers(&mut buffers, root);
    }

    fn create_window_markers_for_minibuffer(&mut self, frame_id: FrameId, buffer_id: BufferId) {
        let (frames, mut buffers) = self.frame_manager_and_buffer_view_mut();
        let mini = frames.get_mut(frame_id).unwrap().minibuffer_leaf.as_mut();
        if let Some(mini) = mini {
            debug_assert_eq!(mini.buffer_id(), Some(buffer_id));
            super::window_markers::attach_window_position_markers(&mut buffers, mini);
        }
    }

    fn sync_window_positions(&mut self, buffer_id: BufferId) {
        for frame in self.frame_manager_mut().frames_mut() {
            super::window_markers::sync_window_positions_from_markers(frame, buffer_id);
        }
    }

    /// Capture both the live window and semantic source-buffer identity used by
    /// one speculative leaf layout.
    fn window_layout_attempt_freshness(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        source_buffer_id: BufferId,
    ) -> Option<crate::window::WindowLayoutAttemptFreshness> {
        self.window_layout_attempt_freshness_with_capture(
            frame_id,
            window_id,
            source_buffer_id,
            Self::buffer_layout_inputs,
        )
    }

    #[inline]
    fn window_layout_attempt_freshness_with_capture(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        source_buffer_id: BufferId,
        mut capture: impl FnMut(&Self, BufferId) -> Option<super::WindowBufferLayoutInputState>,
    ) -> Option<crate::window::WindowLayoutAttemptFreshness> {
        use strum::VariantArray;

        let frame = self.frame_manager().get(frame_id)?;
        let live_buffer_id = frame.find_window(window_id)?.buffer_id()?;
        let source_buffer = self.edit.buffers.get(source_buffer_id)?;
        let mut source_layout_variables = crate::window::WindowLayoutVariableState {
            values: [None; <crate::window::WindowLayoutVariable as strum::EnumCount>::COUNT],
        };
        for variable in crate::window::WindowLayoutVariable::VARIANTS {
            source_layout_variables.values[*variable as usize] = self
                .variable_value_in_buffer(Some(source_buffer), variable.sym_id())
                .map(crate::window::WindowLayoutValueIdentity::of);
        }
        // Keep the original native-read order. The canonical projections own
        // immutable snapshots and invoke no Lisp callbacks; cloning shares
        // native payloads, never mutable Lisp source data.
        let fontset_generation = crate::emacs_core::fontset::fontset_generation();
        let context_instance_id = self.context_instance_id();
        let window_topology_generation = self.frame_manager().window_topology_generation();
        let frame_inputs = frame.layout_inputs();
        let window_inputs =
            effective_window_layout_inputs(self, frame_id, window_id, live_buffer_id)?;
        let namespace_before = (live_buffer_id == source_buffer_id)
            .then(neovm_value::intern::symbol_registry_epoch_value);
        let live_buffer = capture(self, live_buffer_id)?;
        let source_buffer = if let Some(namespace_before) = namespace_before {
            let owned_source = live_buffer.clone();
            let namespace_after = neovm_value::intern::symbol_registry_epoch_value();
            // Another World may unintern the fontifier's process-global name
            // without borrowing this Context. Reuse requires the same observed
            // namespace epoch across the actual read and clone. This relies on
            // native intern retaining its positive entry until an observed
            // epoch change (no eviction): an unpublished removal under the
            // registry write lock also leaves the old second lookup a cache
            // hit. A miss waits for that writer and observes its publication.
            // Owner/buffer reads remain private and noncalling in this scope.
            if namespace_before == namespace_after {
                owned_source
            } else {
                capture(self, source_buffer_id)?
            }
        } else {
            capture(self, source_buffer_id)?
        };
        Some(crate::window::WindowLayoutAttemptFreshness {
            fontset_generation,
            context_instance_id,
            window_topology_generation,
            frame: frame_inputs,
            window: window_inputs,
            live_buffer,
            source_buffer,
            source_layout_variables,
            selection: crate::window::WindowLayoutSelectionState {
                selected_frame: self.frame_manager().selected_frame().map(|frame| frame.id),
                frame_selected_window: frame.selected_window,
                minibuffer_selected_window: (*self.minibuffer_selected_window()),
                active_minibuffer_window: (*self.active_minibuffer_window()),
            },
            face_change_count: self.face_change_count(),
            media_generation: self.media_generation(),
            body_redisplay: self.body_redisplay_revision(window_id, live_buffer_id),
            function_epoch: self.obarray().function_epoch(),
        })
    }

    /// Pass an owned token through native layout preparation/publication.
    ///
    /// Native admission is restricted to audited layout preparation/publication
    /// that changes no logical input and restores temporary buffer/point
    /// selection. Merely avoiding Lisp does not admit arbitrary native edits.
    /// Possible Lisp always recaptures. This is an attempt-local borrow, not
    /// retained state or a key-based cache. Each evaluator exclusively owns its
    /// inputs; independently published fontsets/dispatch and lazy native
    /// character-table initialization still require the checks below.
    fn window_layout_attempt_freshness_after_span<'a>(
        &self,
        before: &'a crate::window::WindowLayoutAttemptFreshness,
        admission: super::WindowLayoutLispAdmission,
    ) -> Option<std::borrow::Cow<'a, crate::window::WindowLayoutAttemptFreshness>> {
        use std::borrow::Cow;
        // Enumerate the complete projection: adding an input requires auditing
        // whether native preparation can change it without a Lisp boundary.
        let crate::window::WindowLayoutAttemptFreshness {
            fontset_generation,
            context_instance_id,
            window_topology_generation: _,
            frame,
            window,
            live_buffer: _,
            source_buffer,
            source_layout_variables: _,
            selection: _,
            face_change_count: _,
            media_generation: _,
            body_redisplay: _,
            function_epoch,
        } = before;
        if admission == super::WindowLayoutLispAdmission::NativeOnly
            && *context_instance_id == self.context_instance_id()
            && *fontset_generation == crate::emacs_core::fontset::fontset_generation()
            && window.char_table_mutation_epoch == current_char_table_layout_revision()
            && *function_epoch == self.obarray().function_epoch()
            && self.frame_manager().get(frame.id).is_some_and(|current| {
                current.layout_inputs().smallest_opened_font_height
                    == frame.smallest_opened_font_height
                    && current
                        .find_window(window.id)
                        .and_then(|window| window.display())
                        .is_some_and(|display| {
                            display.glyph_matrix_row_scale.snapshot()
                                == window.glyph_matrix_row_scale
                        })
            })
        {
            Some(Cow::Borrowed(before))
        } else {
            self.window_layout_attempt_freshness(frame.id, window.id, source_buffer.id)
                .map(Cow::Owned)
        }
    }

    /// Install the frontend half of the synchronous layout-query boundary.
    fn install_window_layout_query<F>(&mut self, query: F) -> Result<(), LayoutQueryInstallError>
    where
        F: FnMut(
                &mut Self,
                FrameId,
                WindowId,
                crate::window::WindowLayoutQueryScope,
            ) -> crate::window::WindowLayoutQueryOutcome
            + 'static,
    {
        self.install_window_layout_query_handler(query)
    }

    /// Whether a layout query is currently running on this owner.
    fn window_layout_query_running(&self) -> bool {
        self.window_layout_query_adapter().is_running()
    }

    /// Whether a nested layout query on this owner would be refused as `LayoutBusy`.
    fn window_layout_query_cannot_reenter(&self) -> bool {
        self.window_layout_query_adapter().cannot_reenter()
    }

    /// Refresh one window through the frontend's real layout engine and return
    /// the window-end record and display geometry produced by that one
    /// stack-local row walk.
    ///
    /// Like GNU `Fwindow_end`, this is an observation, not redisplay
    /// publication: retained window positions remain owned by an accepted
    /// presentation.
    fn query_window_layout(
        &mut self,
        frame_id: FrameId,
        window_id: WindowId,
    ) -> Result<crate::window::WindowLayoutQueryOutcome, Flow> {
        self.query_window_layout_scope(
            frame_id,
            window_id,
            crate::window::WindowLayoutQueryScope::Viewport,
        )
    }

    fn query_window_layout_scope(
        &mut self,
        frame_id: FrameId,
        window_id: WindowId,
        scope: crate::window::WindowLayoutQueryScope,
    ) -> Result<crate::window::WindowLayoutQueryOutcome, Flow> {
        let entry = self.enter_window_layout_query();
        match entry {
            LayoutQueryEntry::Unavailable => {
                return Ok(crate::window::WindowLayoutQueryOutcome::Unavailable);
            }
            LayoutQueryEntry::Busy => {
                // A position query can measure chrome whose :eval asks for
                // another position. If a non-reentrant test adapter owns the
                // walk or the recursion cap is reached, let the nested consumer
                // fall back to accepted geometry instead of turning an ordinary
                // chrome expression into a layout error.
                if matches!(
                    scope,
                    crate::window::WindowLayoutQueryScope::Position { .. }
                ) && crate::emacs_core::xdisp::mode_line_display_active(self)
                {
                    return Ok(crate::window::WindowLayoutQueryOutcome::Unavailable);
                }
                return Ok(crate::window::WindowLayoutQueryOutcome::LayoutBusy);
            }
            LayoutQueryEntry::Exclusive { .. } | LayoutQueryEntry::Reentrant { .. } => {}
        }
        // Only synchronize pending resize events, markers, and the selected
        // window's point once an adapter is actually ready to run. Mutating
        // `Window::Leaf.point` before discovering `Unavailable`/`Busy` leaks
        // a state change out of a query that never ran.
        self.sync_pending_resize_events();
        if let Some(buffer_id) = self
            .frame_manager()
            .get(frame_id)
            .and_then(|frame| frame.find_window(window_id))
            .and_then(Window::buffer_id)
        {
            crate::window::window_markers::sync_all_frames_for_buffer(
                self.frame_manager_mut(),
                buffer_id,
            );
        }
        // A queried frame need not be globally selected. Its locally selected
        // window still owns an independent point marker in that case.
        if self
            .frame_manager()
            .selected_frame()
            .is_some_and(|frame| frame.id == frame_id)
        {
            let (frames, mut buffers) = self.frame_manager_and_buffer_view_mut();
            crate::emacs_core::window_cmds::remember_selected_window_point_in_state(
                frames,
                &mut buffers,
                frame_id,
            );
        }
        // Redisplay observes the outermost restriction; motion observes the
        // caller's accessible region. Do not widen a measured motion query.
        let saved_restrictions = matches!(
            scope,
            crate::window::WindowLayoutQueryScope::Viewport
                | crate::window::WindowLayoutQueryScope::CoordinateY { .. }
                | crate::window::WindowLayoutQueryScope::Position { .. }
        )
        .then(|| self.edit.buffers.reset_outermost_restrictions());
        let (record, exit) = match entry {
            LayoutQueryEntry::Exclusive { mut callback, take } => {
                let record = callback(self, frame_id, window_id, scope);
                (record, LayoutQueryExit::Exclusive { callback, take })
            }
            LayoutQueryEntry::Reentrant { callback, token } => {
                let record = callback(self, frame_id, window_id, scope);
                (record, LayoutQueryExit::Reentrant(token))
            }
            LayoutQueryEntry::Unavailable | LayoutQueryEntry::Busy => {
                unreachable!("handled above")
            }
        };
        if let Some(saved_restrictions) = saved_restrictions {
            self.edit
                .buffers
                .restore_outermost_restrictions(saved_restrictions);
        }
        self.finish_window_layout_query(exit);
        // Drain both deferred display flow slots unconditionally for EVERY
        // query outcome (`Ready`, `Unavailable`, `LayoutBusy`, `Failed`) so a
        // throw from fontification, display `(when ...)`, or mode-line `:eval`
        // can never leak past a synchronous layout query into a later command.
        if let Some(flow) = self.take_deferred_display_flow() {
            return Err(flow);
        }
        Ok(record)
    }

    fn publish_redisplay_window_start(
        &mut self,
        frame_id: FrameId,
        window_id: WindowId,
        window_start_lisp: LispCharPos1,
    ) -> crate::window::WindowStartCommit {
        let (frames, mut buffers) = self.frame_manager_and_buffer_view_mut();
        let Some(frame) = frames.get_mut(frame_id) else {
            return crate::window::WindowStartCommit::Inherited;
        };

        let mut commit = crate::window::WindowStartCommit::Inherited;
        let mut update_window = |window: &mut Window| {
            // GNU decides between "the start was inherited" and "redisplay
            // committed a start" before it overwrites `w->start`: the
            // `force_start` branch (src/xdisp.c:20724) runs the hook even when
            // the forced start equals the old one, while `try_scrolling`
            // (src/xdisp.c:19645) and the recenter fallback
            // (src/xdisp.c:21227) are only reached because the start moved.
            let forced = matches!(
                window,
                Window::Leaf {
                    force_start: true,
                    ..
                }
            );
            let moved = window.window_start() != Some(window_start_lisp);
            commit = crate::window::WindowStartCommit::of(forced, moved);
            crate::window::window_markers::set_window_start_with_marker(
                &mut buffers,
                window,
                window_start_lisp,
            );
            // GNU clears `w->force_start` once redisplay has consumed it
            // (redisplay_window force_start branch) — one-shot semantics.
            if let Window::Leaf { force_start, .. } = window {
                *force_start = false;
            }
        };

        if let Some(window) = frame.tree_mut().find_mut(window_id) {
            update_window(window);
        } else if let Some(ref mut mini) = frame.minibuffer_leaf
            && mini.id() == window_id
        {
            update_window(mini);
        }
        commit
    }

    fn commit_continuation_window_start(
        &mut self,
        frame_id: FrameId,
        window_id: WindowId,
        window_start_lisp: LispCharPos1,
        set_force_start: bool,
    ) {
        let (frames, mut buffers) = self.frame_manager_and_buffer_view_mut();
        let Some(frame) = frames.get_mut(frame_id) else {
            return;
        };
        let mut update_window = |window: &mut Window| {
            crate::window::window_markers::set_window_start_with_marker(
                &mut buffers,
                window,
                window_start_lisp,
            );
            if set_force_start && let Window::Leaf { force_start, .. } = window {
                *force_start = true;
            }
        };
        if let Some(window) = frame.tree_mut().find_mut(window_id) {
            update_window(window);
        } else if let Some(ref mut mini) = frame.minibuffer_leaf
            && mini.id() == window_id
        {
            update_window(mini);
        }
    }

    /// Publish the final end record after the post-hook row walk completes.
    ///
    /// GNU invalidates `window_end_valid` before
    /// `run_window_scroll_functions` and marks the new end valid only after
    /// `try_window` succeeds. Keeping this separate from start publication
    /// prevents Lisp callbacks from observing a discarded attempt's end.
    fn publish_redisplay_window_end(
        &mut self,
        frame_id: FrameId,
        window_id: WindowId,
        window_end: crate::window::WindowEndRecord,
    ) {
        let Some(window) = self
            .frame_manager_mut()
            .get_mut(frame_id)
            .and_then(|frame| frame.find_window_mut(window_id))
        else {
            return;
        };
        window.set_window_end_record(window_end);
    }

    /// Start one speculative body/chrome publication scope.
    fn begin_redisplay_window_end_attempt(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> Option<crate::window::WindowEndAttempt> {
        let window = self.frame_manager().get(frame_id)?.find_window(window_id)?;
        if window.buffer_id()? != buffer_id {
            return None;
        }
        Some(crate::window::WindowEndAttempt {
            frame_id,
            window_id,
            buffer_id,
            previous: window.window_end_state()?,
        })
    }

    /// Reject a speculative end while preserving any explicit buffer switch
    /// performed by Lisp during chrome evaluation.
    fn reject_redisplay_window_end_attempt(&mut self, attempt: crate::window::WindowEndAttempt) {
        let Some(window) = self
            .frame_manager_mut()
            .get_mut(attempt.frame_id)
            .and_then(|frame| frame.find_window_mut(attempt.window_id))
        else {
            return;
        };
        if window.buffer_id() == Some(attempt.buffer_id) {
            window.restore_window_end_state(attempt.previous);
        }
    }

    /// Complete buffer projection for retained rows and speculative attempts.
    /// Installing a hook can change canonical motion without changing text
    /// ticks or the generic redisplay generation. Keep this effective identity
    /// read and the attempt's namespace guard at their existing boundaries.
    fn buffer_layout_inputs(
        &self,
        buffer_id: BufferId,
    ) -> Option<super::WindowBufferLayoutInputState> {
        // GNU reads the DEFSYM `Qfontification_functions`; this projection
        // runs for every layout attempt and previously re-interned the
        // spelling at each call.
        static FONTIFICATION_FUNCTIONS: WellKnown = WellKnown::FontificationFunctions;
        self.capture_buffer_layout_inputs(buffer_id, |buffer| {
            super::FontificationHookIdentity(
                self.variable_value_in_buffer_inline(Some(buffer), FONTIFICATION_FUNCTIONS.id())
                    .map(super::WindowLayoutValueIdentity::of),
            )
        })
    }

    /// Redisplay scheduling projection. GNU does not make replacing the
    /// fontification hook itself a repaint request. Fontification mutations
    /// still participate through the shared text/property/overlay revisions.
    /// Unit erases only that callback identity; full freshness consumers cannot
    /// accept this type in place of their required fontification payload.
    fn redisplay_buffer_layout_inputs(
        &self,
        buffer_id: BufferId,
    ) -> Option<BufferLayoutInputState> {
        self.capture_buffer_layout_inputs(buffer_id, |_| ())
    }

    #[inline]
    fn capture_buffer_layout_inputs<Fontification>(
        &self,
        buffer_id: BufferId,
        capture_fontification: impl FnOnce(&neovm_edit::buffer::Buffer) -> Fontification,
    ) -> Option<BufferLayoutInputState<Fontification>> {
        let buffer = self.edit.buffers.get(buffer_id)?;
        Some(BufferLayoutInputState {
            id: buffer.id(),
            modified_tick: buffer.modified_tick(),
            chars_modified_tick: buffer.chars_modified_tick(),
            props_modified_tick: buffer.props_modified_tick(),
            overlay_modified_tick: buffer.overlay_modified_tick(),
            accessible_chars: buffer.accessible_char_region().range(),
            accessible_bytes: buffer.accessible_emacs_byte_region().range(),
            total_chars: buffer.total_char_len(),
            total_emacs_bytes: buffer.total_emacs_byte_len(),
            fontification_functions: capture_fontification(buffer),
            prefixes: self.layout_prefix_inputs(buffer_id)?,
            invisibility: self.layout_invisibility_input(buffer_id)?,
            display_table: self.layout_display_table_input(buffer_id)?,
            word_wrap_policy: self.layout_word_wrap_policy(buffer_id)?,
        })
    }

    fn layout_word_wrap_policy(&self, buffer_id: BufferId) -> Option<super::WordWrapPolicy> {
        let buffer = self.edit.buffers.get(buffer_id)?;
        let enabled = |variable: super::WindowLayoutVariable| {
            self.variable_value_in_buffer(Some(buffer), variable.sym_id())
                .is_some_and(|value| value.is_truthy())
        };
        let mode = if enabled(super::WindowLayoutVariable::WordWrap)
            && enabled(super::WindowLayoutVariable::WordWrapByCategory)
        {
            super::WordWrapMode::Category
        } else {
            super::WordWrapMode::Whitespace
        };
        Some(super::word_wrap_policy_for_buffer(buffer, mode))
    }

    /// Capture glyph-vector inputs for the effective buffer/standard table.
    fn layout_display_table_input(
        &self,
        buffer_id: BufferId,
    ) -> Option<super::LayoutDisplayTableInput> {
        let buffer = self.edit.buffers.get(buffer_id)?;
        let value = |variable: super::WindowLayoutVariable| {
            self.variable_value_in_buffer(Some(buffer), variable.sym_id())
        };
        let table = value(super::WindowLayoutVariable::BufferDisplayTable)
            .filter(|value| !value.is_nil())
            .or_else(|| value(super::WindowLayoutVariable::StandardDisplayTable))
            .unwrap_or(Value::NIL);
        Some(super::LayoutDisplayTableInput::capture(table))
    }

    /// Capture ordered invisibility membership and ellipsis selection by value.
    fn layout_invisibility_input(
        &self,
        buffer_id: BufferId,
    ) -> Option<super::LayoutInvisibilityInput> {
        let buffer = self.edit.buffers.get(buffer_id)?;
        Some(super::LayoutInvisibilityInput::capture(
            self.variable_value_in_buffer(
                Some(buffer),
                super::WindowLayoutVariable::BufferInvisibilitySpec.sym_id(),
            )
            .unwrap_or(Value::NIL),
        ))
    }

    /// Capture effective buffer-local prefix values, never references to mutable
    /// Lisp strings. Every geometry consumer uses this same projection.
    fn layout_prefix_inputs(&self, buffer_id: BufferId) -> Option<super::LayoutPrefixInputs> {
        let buffer = self.edit.buffers.get(buffer_id)?;
        let capture = |variable: super::WindowLayoutVariable| {
            super::LayoutPrefixInput::capture(
                self.variable_value_in_buffer(Some(buffer), variable.sym_id()),
            )
        };
        Some(super::LayoutPrefixInputs {
            line: capture(super::WindowLayoutVariable::LinePrefix),
            wrap: capture(super::WindowLayoutVariable::WrapPrefix),
        })
    }

    /// Capture the complete layout identity for one live window.
    ///
    /// This is the single freshness boundary for consumers of retained rows.
    /// Its frame/window/buffer projections share every geometry input with
    /// redisplay scheduling. This full token additionally owns the effective
    /// fontification callback identity, which is not a repaint request.
    fn window_display_snapshot_freshness(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> Option<WindowDisplaySnapshotFreshness> {
        let frame = self.frame_manager().get(frame_id)?;
        let window = effective_window_layout_inputs(self, frame_id, window_id, buffer_id)?;
        if window.buffer_id != buffer_id {
            return None;
        }
        Some(WindowDisplaySnapshotFreshness {
            fontset_generation: crate::emacs_core::fontset::fontset_generation(),
            context_instance_id: self.context_instance_id(),
            window_topology_generation: self.frame_manager().window_topology_generation(),
            frame: frame.layout_inputs(),
            window,
            buffer: self.buffer_layout_inputs(buffer_id)?,
            face_change_count: self.face_change_count(),
            display_vars: self.buffer_display_var_fingerprint(buffer_id),
            window_display_table: self.window_display_table_fingerprint(frame_id, window_id),
            redisplay_generation: self.redisplay_generation(),
            body_redisplay: self.body_redisplay_revision(window_id, buffer_id),
            media_generation: self.media_generation(),
            function_epoch: self.obarray().function_epoch(),
            symbol_property_revision: neovm_value::symbol::SymbolPropertyRevision::current(),
            overlays_face_only: self
                .edit
                .buffers
                .get(buffer_id)
                .is_some_and(|buffer| buffer.overlays_are_face_only()),
        })
    }

    fn window_display_snapshot_freshness_at_live_point(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> Option<WindowDisplaySnapshotFreshness> {
        // `window_display_snapshot_freshness` itself reflects the selected
        // window's live clamped buffer point via `effective_window_layout_inputs`,
        // matching `neovm_bridge::window_params_from_neovm`.
        self.window_display_snapshot_freshness(frame_id, window_id, buffer_id)
    }

    /// Capture scalar GNU accuracy at the whole-frame acceptance boundary.
    /// It contains no source-reuse or current-position geometry certificate.
    fn gnu_window_accuracy(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> Option<GnuWindowAccuracy> {
        let window = self.frame_manager().get(frame_id)?.find_window(window_id)?;
        if window.buffer_id() != Some(buffer_id) {
            return None;
        }
        let buffer = self.edit.buffers.get(buffer_id)?;
        Some(GnuWindowAccuracy {
            buffer_id,
            modified_tick: buffer.modified_tick(),
            overlay_modified_tick: buffer.overlay_modified_tick(),
            accessible_chars: neovm_edit::buffer::CharRange::new(
                buffer.point_min_char_pos(),
                buffer.point_max_char_pos(),
            ),
            redisplay_optimizations: self.prevent_redisplay_optimizations_revision(buffer_id),
        })
    }

    /// GNU's current-matrix gate uses post-callback accuracy, not the stricter
    /// inputs from which the rows were produced. Fresh-position queries must
    /// continue using `fresh_window_display_snapshot` instead.
    fn gnu_current_matrix_snapshot(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> Option<&WindowDisplaySnapshot> {
        let frame = self.frame_manager().get(frame_id)?;
        let window = frame.find_window(window_id)?;
        let snapshot = frame.redisplay_snapshot(window_id)?;
        let accuracy = window
            .display()
            .and_then(|display| display.redisplay_output())
            .and_then(|output| output.gnu_accuracy);
        let Some(accuracy) = accuracy else {
            // Existing synthetic fixtures carry no acceptance stamp. Keep their
            // established strict/legacy freshness admission, never upgrade it.
            return self.fresh_window_display_snapshot(frame_id, window_id, buffer_id);
        };
        if !window.window_end_valid().unwrap_or(false)
            || self.gnu_current_matrix_change_pending()
            || self.edit.buffers.get(buffer_id)?.mode_line_clip_changed()
            || !accuracy.is_current_for(self.gnu_window_accuracy(frame_id, window_id, buffer_id)?)
        {
            return None;
        }
        Some(snapshot)
    }

    /// Return retained rows only while every layout input still matches.
    ///
    /// Older snapshots without a full token retain the legacy `buffer_modiff`
    /// gate. Fixtures with neither value explicitly opt into trusted synthetic
    /// geometry.
    fn fresh_window_display_snapshot(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> Option<&WindowDisplaySnapshot> {
        let current = self.window_display_snapshot_freshness(frame_id, window_id, buffer_id)?;
        self.fresh_window_display_snapshot_for(frame_id, window_id, &current)
    }

    fn fresh_window_display_snapshot_for(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        current: &WindowDisplaySnapshotFreshness,
    ) -> Option<&WindowDisplaySnapshot> {
        self.fresh_window_display_snapshot_for_span(
            frame_id,
            window_id,
            current,
            FontificationSpan::EntireSnapshot,
        )
    }

    fn fresh_window_display_snapshot_for_span(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        current: &WindowDisplaySnapshotFreshness,
        span: FontificationSpan,
    ) -> Option<&WindowDisplaySnapshot> {
        let Some(snapshot) = self
            .frame_manager()
            .get(frame_id)?
            .redisplay_snapshot(window_id)
        else {
            tracing::trace!(target: "neovm_core::motion_geometry", ?frame_id, ?window_id,
                "retained rows unavailable");
            return None;
        };
        if let Some(recorded) = &snapshot.layout_freshness {
            let freshness_matches = recorded.matches_for_reuse(
                current,
                SnapshotReuseScope::Exact,
                FontificationHookMatch::DeferredToPendingFontificationCheck,
            );
            tracing::trace!(target: "neovm_core::motion_geometry", ?frame_id, ?window_id,
                ?recorded, ?current, ?span,
                freshness_matches,
                fontset_matches = recorded.fontset_generation == current.fontset_generation,
                context_matches = recorded.context_instance_id == current.context_instance_id,
                topology_matches = recorded.window_topology_generation == current.window_topology_generation,
                point_matches = recorded.window.point == current.window.point,
                window_matches = recorded.window == current.window,
                buffer_matches = recorded.buffer == current.buffer,
                frame_matches = recorded.frame == current.frame,
                presentation_matches = recorded.redisplay_generation == current.redisplay_generation,
                body_matches = recorded.body_redisplay == current.body_redisplay,
                faces_match = recorded.face_change_count == current.face_change_count,
                display_vars_match = recorded.display_vars == current.display_vars,
                window_display_table_match =
                    recorded.window_display_table == current.window_display_table,
                media_match = recorded.media_generation == current.media_generation,
                functions_match = recorded.function_epoch == current.function_epoch,
                symbol_properties_match = recorded.symbol_property_revision == current.symbol_property_revision,
                "retained row freshness");
            return snapshot_matches_live_query(
                self,
                current.buffer.id,
                snapshot,
                recorded,
                current,
                SnapshotReuseScope::Exact,
                span,
                &mut None,
            )
            .then_some(snapshot);
        }
        let legacy_fresh = snapshot
            .buffer_modiff
            .is_none_or(|recorded_modiff| recorded_modiff == current.buffer.modified_tick);
        (legacy_fresh
            && snapshot_can_serve_live_query(
                self,
                current.buffer.id,
                snapshot,
                None,
                span,
                &mut None,
            ))
        .then_some(snapshot)
    }

    /// Return a shared handle to retained viewport rows while every layout
    /// input (except generic echo/chrome repaint requests) still matches.
    fn fresh_viewport_display_snapshot(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> Option<std::sync::Arc<WindowDisplaySnapshot>> {
        let current = self.window_display_snapshot_freshness(frame_id, window_id, buffer_id)?;
        let snapshot = self
            .frame_manager()
            .get(frame_id)?
            .shared_redisplay_snapshot(window_id)?;
        let fresh = if let Some(recorded) = &snapshot.layout_freshness {
            snapshot_matches_live_query(
                self,
                buffer_id,
                &snapshot,
                recorded,
                &current,
                SnapshotReuseScope::ViewportRows,
                FontificationSpan::EntireSnapshot,
                &mut None,
            )
        } else {
            snapshot
                .buffer_modiff
                .is_none_or(|recorded_modiff| recorded_modiff == current.buffer.modified_tick)
                && snapshot_can_serve_live_query(
                    self,
                    buffer_id,
                    &snapshot,
                    None,
                    FontificationSpan::EntireSnapshot,
                    &mut None,
                )
        };
        fresh.then_some(snapshot)
    }

    fn fresh_viewport_or_scroll_carried_snapshot(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> Option<std::sync::Arc<WindowDisplaySnapshot>> {
        let current = self.window_display_snapshot_freshness(frame_id, window_id, buffer_id)?;
        self.fresh_viewport_or_scroll_carried_snapshot_for(frame_id, window_id, &current)
    }

    fn fresh_viewport_or_scroll_carried_snapshot_for(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        current: &WindowDisplaySnapshotFreshness,
    ) -> Option<std::sync::Arc<WindowDisplaySnapshot>> {
        let frame = self.frame_manager().get(frame_id)?;
        let mut not_walked_lacks_display_when = None;
        if let Some(snapshot) = frame.shared_redisplay_snapshot(window_id) {
            let fresh = if let Some(recorded) = &snapshot.layout_freshness {
                snapshot_matches_live_query(
                    self,
                    current.buffer.id,
                    &snapshot,
                    recorded,
                    current,
                    SnapshotReuseScope::ViewportRows,
                    FontificationSpan::EntireSnapshot,
                    &mut not_walked_lacks_display_when,
                )
            } else {
                snapshot
                    .buffer_modiff
                    .is_none_or(|recorded_modiff| recorded_modiff == current.buffer.modified_tick)
                    && snapshot_can_serve_live_query(
                        self,
                        current.buffer.id,
                        &snapshot,
                        None,
                        FontificationSpan::EntireSnapshot,
                        &mut not_walked_lacks_display_when,
                    )
            };
            if fresh {
                return Some(snapshot);
            }
        }
        let snapshot = frame.shared_scroll_carried_snapshot(window_id)?;
        let recorded = snapshot.layout_freshness.as_ref()?;
        snapshot_matches_live_query(
            self,
            current.buffer.id,
            &snapshot,
            recorded,
            current,
            SnapshotReuseScope::ViewportRows,
            FontificationSpan::EntireSnapshot,
            &mut not_walked_lacks_display_when,
        )
        .then_some(snapshot)
    }

    fn fresh_viewport_or_scroll_carried_snapshot_for_motion(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
        current: &WindowDisplaySnapshotFreshness,
    ) -> Option<std::sync::Arc<WindowDisplaySnapshot>> {
        let scope = if point_move_affects_body_geometry(self, buffer_id, true) {
            SnapshotReuseScope::ViewportRows
        } else {
            SnapshotReuseScope::ViewportRowsIgnoringPoint
        };
        let mut not_walked_lacks_display_when = None;
        let frame = self.frame_manager().get(frame_id)?;
        if let Some(snapshot) = frame.shared_redisplay_snapshot(window_id) {
            let fresh = if let Some(recorded) = &snapshot.layout_freshness {
                snapshot_matches_live_query(
                    self,
                    buffer_id,
                    &snapshot,
                    recorded,
                    current,
                    scope,
                    FontificationSpan::EntireSnapshot,
                    &mut not_walked_lacks_display_when,
                )
            } else {
                snapshot
                    .buffer_modiff
                    .is_none_or(|recorded_modiff| recorded_modiff == current.buffer.modified_tick)
                    && snapshot_can_serve_live_query(
                        self,
                        buffer_id,
                        &snapshot,
                        None,
                        FontificationSpan::EntireSnapshot,
                        &mut not_walked_lacks_display_when,
                    )
            };
            if fresh {
                return Some(snapshot);
            }
        }
        let snapshot = frame.shared_scroll_carried_snapshot(window_id)?;
        let recorded = snapshot.layout_freshness.as_ref()?;
        snapshot_matches_live_query(
            self,
            buffer_id,
            &snapshot,
            recorded,
            current,
            scope,
            FontificationSpan::EntireSnapshot,
            &mut not_walked_lacks_display_when,
        )
        .then_some(snapshot)
    }

    fn fresh_published_redisplay_snapshot_for_motion_span(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
        current: &WindowDisplaySnapshotFreshness,
        span: FontificationSpan,
    ) -> Option<std::sync::Arc<WindowDisplaySnapshot>> {
        let frame = self.frame_manager().get(frame_id)?;
        let snapshot = frame.shared_redisplay_snapshot(window_id)?;
        let recorded = snapshot.layout_freshness.as_ref()?;
        let scope = if point_move_affects_body_geometry(self, buffer_id, true) {
            SnapshotReuseScope::ViewportRows
        } else {
            SnapshotReuseScope::ViewportRowsIgnoringPoint
        };
        snapshot_matches_live_query(
            self, buffer_id, &snapshot, recorded, current, scope, span, &mut None,
        )
        .then_some(snapshot)
    }

    fn fresh_scroll_carried_snapshot_for_motion(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
        current: &WindowDisplaySnapshotFreshness,
    ) -> Option<std::sync::Arc<WindowDisplaySnapshot>> {
        self.fresh_scroll_carried_snapshot_for_motion_span(
            frame_id,
            window_id,
            buffer_id,
            current,
            FontificationSpan::EntireSnapshot,
        )
    }

    fn fresh_scroll_carried_snapshot_for_motion_span(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
        current: &WindowDisplaySnapshotFreshness,
        span: FontificationSpan,
    ) -> Option<std::sync::Arc<WindowDisplaySnapshot>> {
        let frame = self.frame_manager().get(frame_id)?;
        let snapshot = frame.shared_scroll_carried_snapshot(window_id)?;
        let recorded = snapshot.layout_freshness.as_ref()?;
        let scope = if point_move_affects_body_geometry(self, buffer_id, true) {
            SnapshotReuseScope::ViewportRows
        } else {
            SnapshotReuseScope::ViewportRowsIgnoringPoint
        };
        snapshot_matches_live_query(
            self, buffer_id, &snapshot, recorded, current, scope, span, &mut None,
        )
        .then_some(snapshot)
    }

    fn retained_position_rows_fresh_ignoring_point(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
        current: &WindowDisplaySnapshotFreshness,
    ) -> bool {
        self.retained_position_rows_fresh_ignoring_point_for_span(
            frame_id,
            window_id,
            buffer_id,
            current,
            FontificationSpan::EntireSnapshot,
        )
    }

    fn retained_position_rows_fresh_ignoring_point_for_span(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
        current: &WindowDisplaySnapshotFreshness,
        span: FontificationSpan,
    ) -> bool {
        // Callers (`retained_rows_answer_for_live_window`) separately enforce
        // GNU's face-equality check for `display-line-numbers` and chrome.
        if point_move_affects_body_geometry(self, buffer_id, false) {
            return false;
        }
        let Some(frame) = self.frame_manager().get(frame_id) else {
            return false;
        };
        let Some(snapshot) = frame.redisplay_snapshot(window_id) else {
            return false;
        };
        let Some(recorded) = snapshot.layout_freshness.as_ref() else {
            return false;
        };
        snapshot_matches_live_query(
            self,
            buffer_id,
            snapshot,
            recorded,
            current,
            SnapshotReuseScope::PositionRowsIgnoringPoint,
            span,
            &mut None,
        )
    }
}

/// Compute `WindowLayoutInputState` for `(frame_id, window_id, buffer_id)`,
/// reflecting the selected window's live clamped buffer point — the exact same
/// rule `neovm_bridge::window_params_from_neovm` uses when laying out the
/// window. This ensures `layout_freshness` stamped by layout and freshness
/// tokens checked by motion/position queries always agree on `window.point`.
fn effective_window_layout_inputs(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    window_id: WindowId,
    buffer_id: BufferId,
) -> Option<crate::window::WindowLayoutInputState> {
    let frame = eval.frame_manager().get(frame_id)?;
    let mut window = frame.window_layout_inputs(window_id)?;
    let selected_live_window = eval
        .frame_manager()
        .selected_frame()
        .is_some_and(|selected| selected.id == frame_id && selected.selected_window == window_id);
    if selected_live_window
        && window.buffer_id == buffer_id
        && let Some(buffer) = eval.edit.buffers.get(buffer_id)
    {
        let accessible = buffer.accessible_emacs_byte_region();
        let live_byte = accessible.clamp(buffer.point_emacs_byte_pos());
        window.point = buffer.emacs_byte_pos_to_lisp_char_pos(live_byte);
    }
    Some(window)
}

/// Unified live-query admission gate: atomically pairs `WindowDisplaySnapshotFreshness`
/// comparison (deferring `buffer.fontification_functions`) with
/// [`snapshot_can_serve_live_query`] (which enforces [`SnapshotFontificationStatus::Satisfied`]
/// over the snapshot's covered span, matching GNU `handle_fontified_prop`, `src/xdisp.c:4679-4689`).
fn snapshot_matches_live_query(
    eval: &neovm_eval::emacs_core::eval::Context,
    buffer_id: BufferId,
    snapshot: &WindowDisplaySnapshot,
    recorded: &WindowDisplaySnapshotFreshness,
    current: &WindowDisplaySnapshotFreshness,
    scope: SnapshotReuseScope,
    span: FontificationSpan,
    not_walked_cache: &mut Option<bool>,
) -> bool {
    let Some(pinned) = recorded.match_for_reuse(
        current,
        scope,
        FontificationHookMatch::DeferredToPendingFontificationCheck,
    ) else {
        return false;
    };
    snapshot_can_serve_live_query(
        eval,
        buffer_id,
        snapshot,
        Some(pinned),
        span,
        not_walked_cache,
    )
}

/// Whether a retained `WindowDisplaySnapshot` may serve a live geometry or
/// position query at all (even when `window.point` has not moved).
///
/// Must only be called AFTER the caller has verified the snapshot's freshness
/// token (yielding `Some(pinned)`) or `buffer_modiff` for legacy synthetic
/// snapshots (`None`). Refuses reuse whenever GNU Emacs's fresh display
/// iterator would execute Lisp that can produce a different layout without
/// bumping any buffer or display-variable tick:
/// 1. `SnapshotDisplayWhenStatus`: `HasSitesOrUnknown` always denies reuse
///    because a `display (when FORM . SPEC)` site's arbitrary Lisp `FORM` may
///    have changed via `setq` without moving point (`src/xdisp.c:6134`);
///    `NotWalked` (synthetic/fallback/empty-splice snapshots) falls back to
///    `buffer_lacks_display_when_sources`.
/// 2. Pending fontification (`src/xdisp.c:4667-4689`, `handle_fontified_prop`):
///    `fontification-functions` is non-nil in the window's buffer AND the
///    snapshot's covered buffer span (backed up to the beginning of the first
///    row's buffer line for `Fvertical_motion`, `src/indent.c:2382`, and
///    clamped to `Z` rather than `ZV` for `IT_CHARPOS(*it) < Z`) still
///    contains an unfontified character. The interval-tree span walk visits
///    each interval in that span (`O(intervals * log n)`) at most once per
///    published snapshot and caches the result in `snapshot.fontified_span_memo`
///    only when `pinned` certifies `props_modified_tick` is unchanged, so
///    steady-state repeated queries under `jit-lock-mode` cost a single atomic load.
/// 3. The buffer span and its display strings can contain live plists that
///    affect a fresh query without changing any freshness input.
fn snapshot_can_serve_live_query(
    eval: &neovm_eval::emacs_core::eval::Context,
    buffer_id: BufferId,
    snapshot: &WindowDisplaySnapshot,
    pinned: Option<PinnedBufferSpanProof<'_>>,
    span: FontificationSpan,
    not_walked_cache: &mut Option<bool>,
) -> bool {
    if !snapshot_display_when_allows_live_reuse(
        eval,
        buffer_id,
        snapshot.display_when_status,
        not_walked_cache,
    ) {
        return false;
    }
    let Some(buffer) = eval.edit.buffers.get(buffer_id) else {
        return false;
    };
    let full_range = snapshot_motion_source_char_range(buffer, snapshot);
    let covered = full_range.unwrap_or_else(|| buffer.accessible_char_region().range());
    buffer.text_props_plist_facts_are_current_in_range(covered)
        && !snapshot_has_pending_fontification_for_span(
            eval, buffer, snapshot, span, full_range, pinned,
        )
        && snapshot_string_plists_are_current(eval, buffer, snapshot, || covered)
}

/// Admit the interval and display-string facts of retained synchronous query
/// geometry. The caller supplies the walked bounds, including source that may
/// have been skipped without emission, and checks its ordinary query tokens.
#[doc(hidden)]
pub fn layout_query_plists_are_current(
    eval: &neovm_eval::emacs_core::eval::Context,
    buffer: &Buffer,
    snapshot: &WindowDisplaySnapshot,
    start: LispCharPos1,
    end: LispCharPos1,
) -> bool {
    let range = std::cell::OnceCell::new();
    let covered = || {
        *range.get_or_init(|| {
            let (first, last) = snapshot_buffer_char_span(snapshot).unwrap_or((start, end));
            motion_source_char_range(buffer, first.min(start), last.max(end))
        })
    };
    (buffer.text_props_plist_facts_are_current()
        || buffer.text_props_plist_facts_are_current_in_range(covered()))
        && snapshot_string_plists_are_current(eval, buffer, snapshot, covered)
}

fn snapshot_string_plists_are_current(
    eval: &neovm_eval::emacs_core::eval::Context,
    buffer: &Buffer,
    snapshot: &WindowDisplaySnapshot,
    covered: impl Fn() -> CharRange,
) -> bool {
    let line_prefix = WellKnown::LinePrefix.id();
    let wrap_prefix = WellKnown::WrapPrefix.id();
    let properties = [WellKnown::Display.id(), line_prefix, wrap_prefix].map(Value::from_sym_id);
    // Check the replacements recorded by the walk as well as live sources
    // whose strings can gain visible glyphs after the snapshot was published.
    if !snapshot.display_strings.strings().iter().all(|root| {
        eval.materialize(root)
            .is_ok_and(|string| display_spec_plists_are_current(string.value(), &mut 128))
    }) || [line_prefix, wrap_prefix].into_iter().any(|variable| {
        eval.variable_value_in_buffer_inline(Some(buffer), variable)
            .is_some_and(|value| !display_spec_plists_are_current(value, &mut 128))
    }) {
        return false;
    }
    if properties
        .iter()
        .any(|&property| buffer.text_props_has_property_anywhere(property))
    {
        let covered = covered();
        let mut position = covered.start();
        while position < covered.end() {
            if properties.iter().any(|&property| {
                buffer
                    .text_props_get_property_at_char_pos(position, property)
                    .is_some_and(|value| !display_spec_plists_are_current(value, &mut 128))
            }) {
                return false;
            }
            position = buffer.next_watched_property_change_at_char_pos(
                position,
                covered.end(),
                &properties,
            );
        }
    }

    let overlays = buffer.overlays();
    let before = Value::from_sym_id(WellKnown::BeforeString.id());
    let after = Value::from_sym_id(WellKnown::AfterString.id());
    if ![before, after]
        .into_iter()
        .chain(properties)
        .any(|property| overlays.may_contain_property(property))
    {
        return true;
    }
    let accessible = buffer.accessible_emacs_byte_region();
    let covered = covered();
    let covered = EmacsByteRange::new(
        accessible.clamp(buffer.char_pos_to_emacs_byte_pos_clamped(covered.start())),
        accessible.clamp(buffer.char_pos_to_emacs_byte_pos_clamped(covered.end())),
    );
    // Before- and after-strings attach at the endpoints. Query either side
    // of the closed covered span so abutting overlays are included.
    let byte = EmacsByteLen::new(1);
    let scan = EmacsByteRange::new(
        covered.start().saturating_sub_len(byte),
        covered.end().add_len(byte),
    );
    overlays
        .iter_overlays_in_accessible_emacs_byte_range(scan, accessible.end())
        .filter(|&overlay| overlays.overlay_applies_to_window(overlay, Some(snapshot.window_id.0)))
        .all(|overlay| {
            let start = overlays.overlay_start_emacs_byte_pos(overlay);
            let end = overlays.overlay_end_emacs_byte_pos(overlay);
            let in_span = |pos| covered.start() <= pos && pos <= covered.end();
            let covers_text = start
                .zip(end)
                .is_some_and(|(start, end)| start <= covered.end() && end > covered.start());
            [(before, start), (after, end)]
                .into_iter()
                .filter_map(|(property, anchor)| {
                    anchor.filter(|&pos| in_span(pos)).map(|_| property)
                })
                .chain(properties.into_iter().filter(|_| covers_text))
                .filter_map(|property| overlays.overlay_get_named(overlay, property))
                .all(|value| display_spec_plists_are_current(value, &mut 128))
        })
}

fn display_spec_plists_are_current(value: Value, budget: &mut usize) -> bool {
    if let Some(properties) = borrow_string_text_properties_table_for_value(value) {
        return properties.plist_facts_are_current();
    }
    if !value.is_cons() && !value.is_vector() {
        return true;
    }
    // Display specifications can contain cycles. A bounded walk which
    // cannot account for its sources leaves the live query to the iterator.
    let Some(remaining) = budget.checked_sub(1) else {
        return false;
    };
    *budget = remaining;
    if value.is_cons() {
        display_spec_plists_are_current(value.cons_car(), budget)
            && display_spec_plists_are_current(value.cons_cdr(), budget)
    } else {
        value.as_vector_data().is_some_and(|entries| {
            entries
                .iter()
                .all(|entry| display_spec_plists_are_current(entry, budget))
        })
    }
}

fn snapshot_buffer_char_span(
    snapshot: &WindowDisplaySnapshot,
) -> Option<(LispCharPos1, LispCharPos1)> {
    let mut min_pos: Option<LispCharPos1> = None;
    let mut max_pos: Option<LispCharPos1> = None;
    for row in &snapshot.rows {
        for pos in [
            row.start_buffer_pos,
            row.end_buffer_pos,
            row.truncated_end_buffer_pos,
        ]
        .into_iter()
        .flatten()
        {
            min_pos = Some(min_pos.map_or(pos, |cur| cur.min(pos)));
            max_pos = Some(max_pos.map_or(pos, |cur| cur.max(pos)));
        }
    }
    match (min_pos, max_pos) {
        (Some(min), Some(max)) => Some((min, max)),
        _ => None,
    }
}

/// Buffer span over which GNU `handle_fontified_prop` (`src/xdisp.c:4679-4689`)
/// must invoke zero `fontification-functions` callbacks to reuse a snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum FontificationSpan {
    /// Every buffer character `< Z` in the snapshot's full covered span
    /// (required for `Viewport`, `Rows`, `Pixels`, `vertical-motion`,
    /// `posn-at-x-y`, and `retained_rows_query`).
    EntireSnapshot,
    /// Only buffer characters `< Z` from the start of the first row's line
    /// through the end of the display row containing `target` (matching GNU
    /// `pos_visible_p`, `src/xdisp.c:1772-1824`). Falls back to
    /// [`Self::EntireSnapshot`] if `target` is absent from the snapshot or if
    /// line numbers are enabled.
    PrefixThrough(LispCharPos1),
}

/// Compile-time proof that GNU `handle_fontified_prop` (`src/xdisp.c:4679-4689`)
/// invokes zero `fontification-functions` callbacks over a snapshot's verified
/// [`FontificationSpan`] (either `fontification-functions` is `nil` in the
/// buffer, or every buffer character `< Z` in that span already carries a
/// non-nil `fontified` text property).
///
/// Only constructible via [`snapshot_fontification_status`] or
/// [`snapshot_fontification_status_for_span`] given a
/// [`PinnedBufferSpanProof`], borrowing `snapshot` for `'snap` so deferring
/// `buffer.fontification_functions` in reuse/placement checks requires first
/// pinning the buffer span and verifying pending fontification on that exact
/// snapshot.
#[derive(Clone, Copy, Debug)]
#[must_use = "proof certifies pending fontification was verified cleared for this snapshot"]
#[doc(hidden)]
pub struct FontificationClearedProof<'snap> {
    snapshot: &'snap WindowDisplaySnapshot,
    span: FontificationSpan,
}

impl<'snap> FontificationClearedProof<'snap> {
    #[inline]
    pub fn covers(self, required: FontificationSpan) -> bool {
        match (self.span, required) {
            (FontificationSpan::EntireSnapshot, _) => true,
            (FontificationSpan::PrefixThrough(have), FontificationSpan::PrefixThrough(need)) => {
                have == need
            }
            (FontificationSpan::PrefixThrough(_), FontificationSpan::EntireSnapshot) => false,
        }
    }

    #[inline]
    pub fn matches_snapshot_for_span(
        self,
        other: &WindowDisplaySnapshot,
        required: FontificationSpan,
    ) -> bool {
        std::ptr::eq(self.snapshot, other) && self.covers(required)
    }
}

/// Result of evaluating GNU `handle_fontified_prop` (`src/xdisp.c:4679-4689`)
/// over a `WindowDisplaySnapshot`'s requested [`FontificationSpan`].
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum SnapshotFontificationStatus<'snap> {
    /// Either `fontification-functions` is `nil` in the window's buffer or
    /// every buffer character `< Z` in the requested span already carries a
    /// non-nil `fontified` text property.
    Satisfied(FontificationClearedProof<'snap>),
    /// `fontification-functions` is non-nil and at least one character `< Z`
    /// in the requested span lacks a non-nil `fontified` property (or the span
    /// is unknown).
    Pending,
}

fn fontification_hooks_non_nil(
    eval: &neovm_eval::emacs_core::eval::Context,
    buffer: &Buffer,
) -> bool {
    eval.variable_value_in_buffer_inline(Some(buffer), WellKnown::FontificationFunctions.id())
        .is_some_and(|value| !value.is_nil())
}

/// Evaluate whether GNU `handle_fontified_prop` (`src/xdisp.c:4679-4689`)
/// would skip all `fontification-functions` callbacks over `snapshot`'s full
/// covered buffer span.
#[doc(hidden)]
pub fn snapshot_fontification_status<'snap>(
    eval: &neovm_eval::emacs_core::eval::Context,
    buffer: &Buffer,
    snapshot: &'snap WindowDisplaySnapshot,
    pinned: PinnedBufferSpanProof<'snap>,
) -> SnapshotFontificationStatus<'snap> {
    snapshot_fontification_status_for_span(
        eval,
        buffer,
        snapshot,
        pinned,
        FontificationSpan::EntireSnapshot,
    )
}

/// Evaluate whether GNU `handle_fontified_prop` (`src/xdisp.c:4679-4689`)
/// would skip all `fontification-functions` callbacks over `span` of
/// `snapshot`.
///
/// Requiring `pinned: PinnedBufferSpanProof<'snap>` guarantees at compile time
/// that `snapshot.layout_freshness` pins `buffer.id`, `props_modified_tick`,
/// `chars_modified_tick`, `accessible_chars`, and `total_chars`, so
/// `snapshot.fontified_span_memo` is sound.
#[doc(hidden)]
pub fn snapshot_fontification_status_for_span<'snap>(
    eval: &neovm_eval::emacs_core::eval::Context,
    buffer: &Buffer,
    snapshot: &'snap WindowDisplaySnapshot,
    pinned: PinnedBufferSpanProof<'snap>,
    span: FontificationSpan,
) -> SnapshotFontificationStatus<'snap> {
    let Some(recorded) = snapshot.layout_freshness.as_ref() else {
        return SnapshotFontificationStatus::Pending;
    };
    if !pinned.matches_freshness(recorded) || buffer.id() != pinned.buffer_id() {
        return SnapshotFontificationStatus::Pending;
    }
    if !fontification_hooks_non_nil(eval, buffer) {
        return SnapshotFontificationStatus::Satisfied(FontificationClearedProof {
            snapshot,
            span,
        });
    }
    let full_range = snapshot_motion_source_char_range(buffer, snapshot);
    if snapshot_has_pending_fontification_for_span(
        eval,
        buffer,
        snapshot,
        span,
        full_range,
        Some(pinned),
    ) {
        SnapshotFontificationStatus::Pending
    } else {
        SnapshotFontificationStatus::Satisfied(FontificationClearedProof { snapshot, span })
    }
}

fn snapshot_has_pending_fontification_for_span(
    eval: &neovm_eval::emacs_core::eval::Context,
    buffer: &Buffer,
    snapshot: &WindowDisplaySnapshot,
    span: FontificationSpan,
    full_range: Option<CharRange>,
    pinned: Option<PinnedBufferSpanProof<'_>>,
) -> bool {
    if !fontification_hooks_non_nil(eval, buffer) {
        return false;
    }
    // Memoization in `snapshot.fontified_span_memo` is only sound when a
    // `PinnedBufferSpanProof` certifies this exact snapshot's freshness pins
    // `props_modified_tick`, `chars_modified_tick`, `accessible_chars`,
    // `total_chars`, and `buffer.id`. Legacy synthetic snapshots (`pinned: None`)
    // always walk live.
    let can_memo = pinned.is_some_and(|proof| {
        proof.buffer_id() == buffer.id()
            && snapshot
                .layout_freshness
                .as_ref()
                .is_some_and(|recorded| proof.matches_freshness(recorded))
    }) && (buffer.text_props_plist_facts_are_current()
        || full_range
            .is_some_and(|range| buffer.text_props_plist_facts_are_current_in_range(range)));
    match span {
        FontificationSpan::EntireSnapshot => {
            if can_memo && let Some(fully_fontified) = snapshot.fontified_span_memo.get() {
                return !fully_fontified;
            }
            let fully_fontified =
                full_range.is_some_and(|range| char_range_is_fully_fontified(buffer, range));
            if can_memo {
                snapshot.fontified_span_memo.set(fully_fontified);
            }
            !fully_fontified
        }
        FontificationSpan::PrefixThrough(target) => {
            // Resolve continuation bounds BEFORE consulting `fontified_span_memo`:
            // `EntireSnapshot` only checks `full_range` (rows present in the
            // snapshot), so a single-row wrapped snapshot whose covered span is
            // fontified can still have an unverified continuation char past its
            // final row. Never write `true` to `fontified_span_memo` from a
            // prefix check: rows below `target` may still lack `fontified`.
            match snapshot_prefix_source_char_range(buffer, snapshot, target) {
                PrefixFontificationRange::UnverifiedContinuation => true,
                PrefixFontificationRange::Resolved(range) => {
                    if can_memo && snapshot.fontified_span_memo.get() == Some(true) {
                        false
                    } else {
                        !char_range_is_fully_fontified(buffer, range)
                    }
                }
                PrefixFontificationRange::FallbackEntireSnapshot => {
                    if can_memo && let Some(fully_fontified) = snapshot.fontified_span_memo.get() {
                        !fully_fontified
                    } else {
                        !full_range
                            .is_some_and(|range| char_range_is_fully_fontified(buffer, range))
                    }
                }
            }
        }
    }
}

/// Resolution of the source range walked by GNU `pos_visible_p`
/// (`src/xdisp.c:1772-1824`) for a [`FontificationSpan::PrefixThrough`] query.
enum PrefixFontificationRange {
    /// Exact source range from the start of the first row's buffer line
    /// through the end of `target`'s display row (plus its wrap-boundary char
    /// when `target`'s row wrapped).
    Resolved(CharRange),
    /// Prefix bounds are unavailable (e.g., `target` is absent from `snapshot`,
    /// overlaid, or line numbers are active); fall back to checking the
    /// snapshot's full covered span.
    FallbackEntireSnapshot,
    /// `target`'s row wrapped/truncated before reaching the end of the walk
    /// and `snapshot` has no subsequent sourced row to bound the continuation
    /// character; fail closed so the live walk can inspect the wrap boundary.
    UnverifiedContinuation,
}

/// Source range walked by GNU `pos_visible_p` (`src/xdisp.c:1772-1824`) for
/// `target` inside `snapshot`.
fn snapshot_prefix_source_char_range(
    buffer: &Buffer,
    snapshot: &WindowDisplaySnapshot,
    target: LispCharPos1,
) -> PrefixFontificationRange {
    if snapshot.line_number_cols != 0 {
        return PrefixFontificationRange::FallbackEntireSnapshot;
    }
    let begv = buffer.point_min_char_pos();
    let zv = buffer.point_max_char_pos();
    let z = buffer.total_char_end_pos();
    if begv >= z {
        return PrefixFontificationRange::Resolved(CharRange::new(begv, begv));
    }
    let Some(pt) = snapshot.point_for_buffer_pos(target) else {
        return PrefixFontificationRange::FallbackEntireSnapshot;
    };
    if pt.buffer_pos != target || pt.role == crate::window::DisplayPointRole::OverlaidMarker {
        return PrefixFontificationRange::FallbackEntireSnapshot;
    }
    let Some(entry) = snapshot.prefix_row_span(pt.row) else {
        return PrefixFontificationRange::FallbackEntireSnapshot;
    };
    let (Some(min_lisp), Some(mut max_lisp)) = (entry.prefix_min, entry.prefix_max) else {
        return PrefixFontificationRange::FallbackEntireSnapshot;
    };
    // GNU `line_bottom_y` (`src/xdisp.c:1824`):
    // - On a clean rendered buffer-newline break (`DisplayRowEndSource::BufferNewline`,
    //   no truncation), GNU stops at that newline and does NOT visit the
    //   following row's first character.
    // - On a wrapped row (including a `buffer-display-table`-remapped `\n`
    //   drawn as a glyph rather than a row break), GNU inspects the
    //   wrap-boundary character that starts the next sourced row. When no
    //   subsequent sourced row exists in `snapshot` and characters remain
    //   before the end of the accessible walk (`ZV`, or `ZV + 1` when narrowed
    //   with `ZV < Z`), fail closed rather than skipping an unverified
    //   wrap-boundary character.
    let ends_at_rendered_buffer_newline = entry.end_source
        == crate::window::DisplayRowEndSource::BufferNewline
        && !entry.truncated
        && entry.row_end == Some(max_lisp);
    if !ends_at_rendered_buffer_newline {
        if let Some(next_start) = entry.next_sourced_row_start {
            max_lisp = max_lisp.max(next_start);
        } else {
            let max_end_char = neovm_edit::buffer::CharPos0::new(max_lisp.as_i64().max(0) as usize);
            let required_eob_end = if zv < z {
                neovm_edit::buffer::CharPos0::new(zv.get() + 1)
            } else {
                zv
            };
            if max_end_char < required_eob_end {
                return PrefixFontificationRange::UnverifiedContinuation;
            }
        }
    }
    PrefixFontificationRange::Resolved(motion_source_char_range(buffer, min_lisp, max_lisp))
}

fn snapshot_motion_source_char_range(
    buffer: &Buffer,
    snapshot: &WindowDisplaySnapshot,
) -> Option<CharRange> {
    let begv = buffer.point_min_char_pos();
    if begv >= buffer.total_char_end_pos() {
        return Some(CharRange::new(begv, begv));
    }
    let Some((min_lisp, max_lisp)) = snapshot_buffer_char_span(snapshot) else {
        // Synthetic/empty snapshot with active `fontification-functions`:
        // fail closed while buffer text `< Z` exists at or after `BEGV`.
        return None;
    };
    Some(motion_source_char_range(buffer, min_lisp, max_lisp))
}

fn motion_source_char_range(
    buffer: &Buffer,
    min_lisp: LispCharPos1,
    max_lisp: LispCharPos1,
) -> CharRange {
    let begv = buffer.point_min_char_pos();
    let zv = buffer.point_max_char_pos();
    let z = buffer.total_char_end_pos();
    let min_char = min_lisp.to_char_pos().clamp(begv, zv);
    // `Fvertical_motion` (`src/indent.c:2382`) reseats at the beginning of
    // point's buffer line before moving, so a continued first row can visit
    // characters between that line's start and `window-start`.
    let min_byte = buffer.char_pos_to_emacs_byte_pos_clamped(min_char);
    let begv_byte = buffer.accessible_emacs_byte_region().start();
    let start = match buffer.prev_newline_emacs_byte(min_byte, begv_byte) {
        Some(nl_byte) => buffer.emacs_byte_pos_to_char_pos_clamped(
            neovm_edit::buffer::EmacsBytePos::new(nl_byte.get() + 1),
        ),
        None => begv,
    };
    // `max_lisp` is 1-based; using its raw i64 value as the 0-based exclusive
    // upper bound checks through `max_lisp` inclusive, clamped to `Z` (not
    // `ZV`) so narrowed buffers with `ZV < Z` (including `BEGV == ZV < Z`)
    // still check `ZV`, matching GNU `IT_CHARPOS(*it) < Z`.
    let end = neovm_edit::buffer::CharPos0::new(max_lisp.as_i64().max(0) as usize).clamp(start, z);
    CharRange::new(start, end)
}

fn char_range_is_fully_fontified(buffer: &neovm_edit::buffer::Buffer, range: CharRange) -> bool {
    // GNU `handle_fontified_prop` (`src/xdisp.c:4684-4688`) checks
    // `NILP (Fget_char_property (pos, Qfontified, Qnil)) && IT_CHARPOS (*it) < Z`.
    // In `get_char_property_and_overlay` (`src/textprop.c:652`), overlays with
    // nil `fontified` are skipped, so an overlay can only make `fontified`
    // non-nil, never mask a non-nil text property. Checking text properties
    // alone is therefore sound without rejecting buffers that carry overlays
    // with `fontified`.
    let (start, end) = (range.start(), range.end());
    let fontified_key = Value::from_sym_id(WellKnown::Fontified.id());
    let mut pos = start;
    while pos < end {
        let (val, _, run_end) = buffer.get_property_run_at_char_pos(pos, fontified_key);
        if val.is_none_or(|v| v.is_nil()) || run_end <= pos {
            return false;
        }
        pos = run_end;
    }
    true
}

/// Shared body-geometry point-dependency check used by both motion queries
/// (`vertical-motion`, `line-pixel-height`, scroll motion) and position queries
/// (`pos-visible-in-window-p`, `posn-at-point`).
fn point_move_affects_body_geometry(
    eval: &neovm_eval::emacs_core::eval::Context,
    buffer_id: BufferId,
    reject_any_line_numbers: bool,
) -> bool {
    let Some(buffer) = eval.edit.buffers.get(buffer_id) else {
        return true;
    };
    // `display-line-numbers` can alter gutter width/height when point moves
    // (relative/visual counts or current-line face).
    let has_line_numbers = reject_any_line_numbers
        && eval
            .variable_value_in_buffer_inline(Some(buffer), WellKnown::DisplayLineNumbers.id())
            .is_some_and(|value| !value.is_nil());
    // GNU `src/xdisp.c:20554,20562-20563`: `composition-break-at-point` and
    // `hscrolling_current_line_p` (`auto-hscroll-mode` = `current-line`) are
    // read in the window's buffer (`w->contents`, NOT the current buffer) and
    // make row geometry depend on point (`#840` W3 F5).
    let composition_break_at_point =
        neovm_value::intern::lookup_interned("composition-break-at-point")
            .and_then(|sym| eval.variable_value_in_buffer_inline(Some(buffer), sym))
            .is_some_and(|value| !value.is_nil());
    let current_line_hscroll = eval
        .variable_value_in_buffer_inline(Some(buffer), WellKnown::AutoHscrollMode.id())
        .is_some_and(|value| value.is_symbol_named("current-line", eval.symbol_mode()));
    // GNU `src/xdisp.c:29577-29584`: `show-trailing-whitespace` suppresses the
    // `trailing-whitespace` face on the line containing point; moving point off
    // or onto trailing whitespace can change row height/wrapping if that face
    // has a taller font, box, or overline.
    let show_trailing_whitespace = neovm_value::intern::lookup_interned("show-trailing-whitespace")
        .and_then(|sym| eval.variable_value_in_buffer_inline(Some(buffer), sym))
        .is_some_and(|value| !value.is_nil());
    // GNU `composition_valid_p` / `valid_static_composition_at` uncomposes a
    // static `composition` property when point enters its interior.
    has_line_numbers
        || composition_break_at_point
        || current_line_hscroll
        || show_trailing_whitespace
        || buffer.text_props_has_property_anywhere(Value::from_sym_id(WellKnown::Composition.id()))
}

/// Whether `status` allows reusing retained body rows for a live query.
///
/// - `NoSites`: the walk settled `DisplayWhenRecord::NoSites`, so reuse is safe.
/// - `HasSitesOrUnknown`: the walk saw at least one `(when ...)` site or stayed
///   unsettled. Reuse is ALWAYS denied; a buffer property-name scan can NEVER
///   override a walk that recorded sites (for example inside overlay
///   `before-string`/`after-string`, buffer-local `line-prefix`/`wrap-prefix`,
///   `default-text-properties`, or `char-property-alias-alist`).
/// - `NotWalked`: synthetic/fallback snapshot — allow reuse only when a
///   conservative buffer scan proves none of those sources can supply `when`.
fn snapshot_display_when_allows_live_reuse(
    eval: &neovm_eval::emacs_core::eval::Context,
    buffer_id: BufferId,
    status: crate::window::SnapshotDisplayWhenStatus,
    not_walked_cache: &mut Option<bool>,
) -> bool {
    match status {
        crate::window::SnapshotDisplayWhenStatus::NoSites => true,
        crate::window::SnapshotDisplayWhenStatus::HasSitesOrUnknown => false,
        crate::window::SnapshotDisplayWhenStatus::NotWalked => *not_walked_cache
            .get_or_insert_with(|| buffer_lacks_display_when_sources(eval, buffer_id)),
    }
}

/// Conservative fallback scan for `SnapshotDisplayWhenStatus::NotWalked`.
/// Checks text properties, overlays (including `before-string`/`after-string`,
/// GNU `handle_display_prop` `src/xdisp.c:5919-5921`), buffer-local/visible
/// `line-prefix`/`wrap-prefix`, `default-text-properties`, and
/// `char-property-alias-alist`.
fn buffer_lacks_display_when_sources(
    eval: &neovm_eval::emacs_core::eval::Context,
    buffer_id: BufferId,
) -> bool {
    let Some(buffer) = eval.edit.buffers.get(buffer_id) else {
        return false;
    };
    let text_and_overlay_absent = [
        WellKnown::Display.id(),
        WellKnown::LinePrefix.id(),
        WellKnown::WrapPrefix.id(),
        WellKnown::Category.id(),
    ]
    .into_iter()
    .all(|prop| {
        let key = Value::from_sym_id(prop);
        buffer.text_props_property_name_presence(key)
            == neovm_edit::buffer::text_props::PropertyNamePresence::DefinitelyAbsent
            && !buffer.overlays().may_contain_property(key)
    });
    if !text_and_overlay_absent {
        return false;
    }
    // Overlay `before-string` / `after-string` can carry a string `display`
    // `(when ...)` property (`src/xdisp.c:5919-5921`).
    let overlay_strings_absent = [WellKnown::BeforeString.id(), WellKnown::AfterString.id()]
        .into_iter()
        .all(|prop| {
            !buffer
                .overlays()
                .may_contain_property(Value::from_sym_id(prop))
        });
    if !overlay_strings_absent {
        return false;
    }
    // Buffer-local/visible `line-prefix` / `wrap-prefix` variables,
    // `default-text-properties`, and `char-property-alias-alist` can also
    // supply point-dependent `display (when ...)` specs.
    let prefix_vars_nil = [WellKnown::LinePrefix.id(), WellKnown::WrapPrefix.id()]
        .into_iter()
        .all(|sym| {
            eval.variable_value_in_buffer_inline(Some(buffer), sym)
                .is_none_or(|value| value.is_nil())
        });
    if !prefix_vars_nil {
        return false;
    }
    let alias_and_defaults_nil = ["default-text-properties", "char-property-alias-alist"]
        .into_iter()
        .all(|name| {
            eval.variable_value_in_buffer(Some(buffer), neovm_value::intern::intern(name))
                .is_none_or(|value| value.is_nil())
        });
    alias_and_defaults_nil
}

// The default bodies above are the implementation; this binds them to the
// upper-layer type that owns the state.

#[cfg(test)]
#[path = "tests/attempt_freshness_reuse_test.rs"]
mod attempt_freshness_reuse_tests;

#[cfg(test)]
#[path = "tests/buffer_layout_projection_test.rs"]
mod buffer_layout_projection_tests;

#[cfg(test)]
#[path = "tests/gnu_window_accuracy_test.rs"]
mod gnu_window_accuracy_tests;

pub(crate) use neovm_eval::emacs_core::eval::data::window_state::{
    current_char_table_layout_revision, effective_vertical_scroll_bar_type,
    frame_config_scroll_bar_height, frame_config_scroll_bar_width, vertical_scroll_bar_area_width,
};
