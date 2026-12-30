//! Evaluator ownership of worker admission. Tickets route a result to its
//! captured full key; the ordinary retained-row validator grants reuse.

use super::*;
use crate::buffer_source::face_resolution::BufferSourceFaceResolutionContext;
use crate::buffer_source::owned_capture::capture_source_fragment;
use crate::display_row::face_state::{
    DisplayRowFaceRealizer, DisplayRowGlyphMeasurer, DisplayRowMeasurementMode,
    DisplayRowMeasurementPolicy, stable_face_id_for_resolved,
};
use crate::display_row::metrics::DisplayRowFallbackMetrics;
use crate::frame_face_arena::{FrameFaceAttempt, PreparedFaceSnapshot};
use crate::neovm_bridge::{BorrowedLayoutBuffer, LayoutBufferView, LayoutVar};
use crate::row_directions::{RowDirections, WindowTextOrigin};
use crate::row_layout::program::{
    RowMeasurements, RowProgram, RowProgramError, RowProgramGeometry, RowProgramLimits,
};
use crate::row_layout::worker::{RowJobTicket, RowWorker};
use crate::string_property_snapshot::StringSourceRootScope;
use crate::window_output::prepared_body::position_buffer_rows;
use neovm_core::buffer::CharPos0;
use neovm_core::tagged::collection_reads::{self, CollectionReads};
use neovm_core::window::DisplayFrameManagerExt;
use neovm_core::window::{FrameId, WindowId};

/// Keep speculative work bounded, including cyclic user lists. Recheck at
/// admission because custom marker variables need not bump display ticks.
pub(super) fn inactive_overlay_arrows(
    evaluator: &neovm_core::emacs_core::Context,
    buffer_id: Option<neovm_core::buffer::BufferId>,
) -> bool {
    // The same GNU reads as the renderer: the list and each listed symbol are
    // `find_symbol_value` with the window's buffer current
    // (xdisp.c:17074-17083).  A buffer-local arrow must keep worker pages
    // from being reused, or the redisplay that draws it could be skipped.
    let read = |id| match buffer_id {
        Some(buffer_id) => crate::neovm_bridge::visible_display_value(evaluator, buffer_id, id),
        None => crate::neovm_bridge::visible_value(evaluator, id),
    };
    let mut tail =
        read(crate::fixed_symbols::OVERLAY_ARROW_VARIABLE_LIST.id()).unwrap_or(Value::NIL);
    for _ in 0..32 {
        if !tail.is_cons() {
            return true;
        }
        if let Some(sym) = tail.cons_car().as_bare_symbol_id()
            && read(sym).is_some_and(|value| !value.is_nil())
        {
            return false;
        }
        tail = tail.cons_cdr();
    }
    !tail.is_cons()
}

/// Whether another bounded maintenance slice can make progress immediately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollCoverageProgress {
    Continue,
    WorkerPending,
}

impl ScrollCoverageProgress {
    pub fn next_wake(self) -> std::time::Duration {
        std::time::Duration::from_millis(match self {
            Self::Continue => 1,
            Self::WorkerPending => 4,
        })
    }
}

struct Admission {
    roots: Vec<neovm_core::emacs_core::owned_roots::OwnedRoots>,
    display_strings: Vec<neovm_core::tagged::transport::SharedRoot>,
    reads: CollectionReads,
    frame: FrameId,
    window: DisplayWindowId,
    ticket: RowJobTicket,
    retained: RetainedWindowMatrix,
    faces: PreparedFaceSnapshot,
    row_base: usize,
    bridge_end: Option<CharPos0>,
    /// Resolved down to the last captured row, so that the finished rows need
    /// no evaluator.
    directions: RowDirections,
}

struct Capture {
    roots: Vec<neovm_core::emacs_core::owned_roots::OwnedRoots>,
    display_strings: Vec<neovm_core::tagged::transport::SharedRoot>,
    reads: Option<CollectionReads>,
    frame: FrameId,
    window: WindowId,
    retained: RetainedWindowMatrix,
    attempt: FrameFaceAttempt,
    faces: Option<PreparedFaceSnapshot>,
    row_base: usize,
    row_count: usize,
    next_preview_programs: Option<usize>,
    // Scheduling bound only; admission and export still prove freshness and
    // row adjacency. A backward bridge need not recapture the covered suffix.
    stop_at_source: Option<CharPos0>,
    char_budget: usize,
    directions: RowDirections,
    position: CharPos0,
    programs: Vec<RowProgram>,
    font_snapshots: crate::row_layout::font_measurement::FontSnapshotOwner,
    fringe: Option<crate::buffer_source::fringe_arrows::TruncationContinuationFringeRequest>,
}

pub(super) struct WindowCoverage {
    key: RetainedWindowKey,
    pub(super) targets: Vec<CharPos0>,
    // Remember pixel motion between source-row transitions and worker wakes.
    moving_backward: bool,
    // Source edge used to plan this queue, including after its bridge is popped.
    backward_edge: CharPos0,
    // Only the nearby bridge stops at this seam. The farther backward job
    // still prepares a complete viewport for page-up measurement and reuse.
    backward_bridge: Option<(CharPos0, CharPos0)>,
}

#[derive(Default)]
pub(super) struct ScrollCoverage {
    worker: RowWorker,
    admission: Option<Admission>,
    capture: Option<Capture>,
    // One paused acquisition, with the same per-page limits and root leases.
    // Urgent bridges share the existing worker; no unbounded producer queue.
    deferred: Option<Capture>,
    pub(super) frame: Option<FrameId>,
    // At most three targets per retained live window. Glyph storage remains
    // subject to PreparedViewports' global byte/row limits.
    pub(super) windows: rustc_hash::FxHashMap<DisplayWindowId, WindowCoverage>,
    last_window: Option<DisplayWindowId>,
    pub(super) publication_pending: bool,
    pub(super) publication_serial: u64,
    pub(super) refused_publication: Option<super::auxiliary_coverage::RefusedAuxiliaryKey>,
}

impl ScrollCoverage {
    pub(super) fn note_publication_pending(&mut self) {
        self.publication_pending = true;
        self.publication_serial = self.publication_serial.wrapping_add(1);
    }

    pub(super) fn clear_publication_pending(&mut self) {
        self.publication_pending = false;
        self.refused_publication = None;
    }
    #[cfg(test)]
    pub(super) fn fairness_owner_for_test(&self) -> Option<DisplayWindowId> {
        self.last_window
    }

    #[cfg(test)]
    pub(super) fn active_owner_for_test(&self) -> Option<DisplayWindowId> {
        self.active_window()
    }

    #[cfg(test)]
    pub(super) fn admission_owner_for_test(&self) -> Option<DisplayWindowId> {
        self.admission.as_ref().map(|admission| admission.window)
    }

    #[cfg(test)]
    pub(super) fn active_capture_start_for_test(&self) -> Option<usize> {
        self.capture
            .as_ref()
            .map(|capture| capture.retained.key.window_start as usize)
    }

    #[cfg(test)]
    pub(super) fn pending_source_start_for_test(&self) -> Option<usize> {
        self.active_capture_start_for_test().or_else(|| {
            self.admission
                .as_ref()
                .map(|admission| admission.retained.key.window_start as usize)
        })
    }

    #[cfg(test)]
    pub(super) fn active_capture_progress_for_test(&self) -> Option<(usize, usize, usize)> {
        self.capture.as_ref().map(|capture| {
            (
                capture.retained.key.window_start as usize,
                capture.position.get(),
                capture.programs.len(),
            )
        })
    }

    #[cfg(test)]
    pub(super) fn has_deferred_capture_for_test(&self) -> bool {
        self.deferred.is_some()
    }

    #[cfg(test)]
    pub(super) fn pending_backward_bridge_for_test(
        &self,
        window: DisplayWindowId,
    ) -> Option<(CharPos0, CharPos0)> {
        let observed = self.windows.get(&window)?;
        observed
            .backward_bridge
            .filter(|(start, _)| observed.targets.contains(start))
    }

    pub(super) fn cancel(&mut self) {
        self.cancel_active();
        self.frame = None;
        self.windows.clear();
        self.last_window = None;
        self.clear_publication_pending();
    }

    pub(super) fn cancel_active(&mut self) {
        self.worker.cancel();
        self.admission = None;
        self.capture = None;
        self.deferred = None;
    }

    fn active_window(&self) -> Option<DisplayWindowId> {
        self.capture
            .as_ref()
            .map(|capture| DisplayWindowId::new(capture.window.0 as i64))
            .or_else(|| self.admission.as_ref().map(|admission| admission.window))
            .or_else(|| {
                self.deferred
                    .as_ref()
                    .map(|capture| DisplayWindowId::new(capture.window.0 as i64))
            })
    }

    /// Validate completed worker coverage and publish bounded prepared rows.
    /// Reject stale admissions and do not publish incomplete bridge coverage.
    pub(super) fn drain(
        &mut self,
        destination: &mut PreparedViewports,
    ) -> Result<bool, RowProgramError> {
        let Some(result) = self.worker.take_completed() else {
            return Ok(false);
        };
        let Some(mut admission) = self.admission.take() else {
            return Err(RowProgramError::Cancelled);
        };
        // Retiring this admission consumes its owner's scheduling turn, even
        // when its result is rejected below. Frame redisplay and idle upkeep
        // share this handoff; the cursor grants no authority to reuse rows.
        self.last_window = Some(admission.window);
        if admission.ticket != result.ticket
            || admission.retained.key.fontset_generation
                != neovm_core::emacs_core::fontset::fontset_generation()
            || !admission.reads.unchanged()
        {
            return Err(RowProgramError::Cancelled);
        }
        let mut rows = result.rows?;
        let regions = &admission.retained.display_snapshot.regions;
        let bridge = admission.bridge_end.is_some();
        if let Some(end) = admission.bridge_end {
            // A backward bridge is useful at its connecting end. A tall or
            // wrapped prefix can fill a viewport before reaching that seam.
            // Keep acquiring until a closed row actually reaches the seam;
            // then retain its bounded suffix instead of discarding the join.
            let Some(last) = rows.iter().position(|row| {
                matches!(&row.source.end,
                        crate::display_item::DisplaySourcePosition::Buffer { char_pos, .. }
                        if *char_pos == end)
            }) else {
                tracing::debug!(target: "neomacs_layout_engine::scroll_coverage",
                    start = admission.retained.key.window_start, connecting_end = end.get(),
                    last_source = ?rows.last().map(|row| &row.source.end), rows = rows.len(),
                    "worker bridge has not reached its connecting seam");
                return Ok(false);
            };
            rows.truncate(last + 1);
            let capacity = crate::row_layout::worker::MAX_ROWS;
            let mut height = 0.0;
            let keep = rows
                .iter()
                .rev()
                .take(capacity)
                .take_while(|row| {
                    let take = height < regions.text_body.height;
                    if take {
                        height += row.row.height_px;
                    }
                    take
                })
                .count();
            rows.drain(..rows.len() - keep);
            let Some(crate::display_item::DisplaySourcePosition::Buffer { char_pos, .. }) =
                rows.first().map(|row| &row.source.start)
            else {
                return Err(RowProgramError::Unsupported);
            };
            admission.retained.key.window_start = char_pos.get() as i64;
        }
        // Shorter faces can fit more rows into the text body than the default
        // frame-font line height implies. Allow up to the worker's row cap so
        // prepared viewports fill the same pixel height as canonical layout.
        let capacity = crate::row_layout::worker::MAX_ROWS;
        let mut height = 0.0;
        let visible = rows
            .iter()
            .take(capacity)
            .take_while(|row| {
                let take = height < regions.text_body.height;
                if take {
                    height += row.row.height_px;
                }
                take
            })
            .count();
        let fills_viewport = height >= regions.text_body.height;
        // A suffix can start in a visual continuation: it certifies scroll
        // coverage, not a fresh viewport starting at that buffer character.
        // Only pixel coverage of the text body certifies a complete viewport;
        // clamping at MAX_ROWS must not falsely mark a short-face page complete.
        let complete_viewport = !bridge && fills_viewport;
        if !bridge {
            rows.truncate(visible);
        }
        let needed_matrix_rows = admission.row_base + rows.len();
        if admission.retained.matrix.rows.len() < needed_matrix_rows {
            admission
                .retained
                .matrix
                .rows
                .resize_with(needed_matrix_rows, || {
                    let mut row = neomacs_display_protocol::glyph_matrix::GlyphRow::new(
                        neomacs_display_protocol::frame_glyphs::GlyphRowRole::Text,
                    );
                    row.enabled = false;
                    neomacs_display_protocol::glyph_matrix::MatrixRow::new(row)
                });
        }
        let body = position_buffer_rows(
            rows,
            admission.row_base,
            regions.text_body.x,
            regions.text_body.y,
            regions.outer.y,
            admission.window.get() as u64,
            regions.outer,
            admission.retained.matrix.ncols,
            &admission.directions,
            #[cfg(any(test, feature = "redisplay-test-policy"))]
            admission
                .retained
                .display_snapshot
                .posn_object_extent_mode(),
        )?;
        let mut rows = body.glyph_rows.into_iter();
        for (index, row) in admission.retained.matrix.rows.iter_mut().enumerate() {
            if index < admission.row_base || RetainedWindowMatrix::is_chrome_role(row.role) {
                continue;
            }
            let computed = rows.next().unwrap_or_else(|| {
                let mut row = neomacs_display_protocol::glyph_matrix::GlyphRow::new(
                    neomacs_display_protocol::frame_glyphs::GlyphRowRole::Text,
                );
                row.enabled = false;
                row
            });
            *row = neomacs_display_protocol::glyph_matrix::MatrixRow::new(computed);
        }
        if rows.next().is_some() {
            return Err(RowProgramError::Unsupported);
        }
        let snapshot = std::sync::Arc::make_mut(&mut admission.retained.display_snapshot);
        snapshot.points = body.geometry.points;
        snapshot.point_rows = body.geometry.point_rows;
        snapshot.rows = body.geometry.rows;
        snapshot.shown_rows = snapshot
            .shown_rows
            .take()
            .map(|shown| shown.with_rows(&admission.retained.matrix.rows));
        snapshot.body_rows = body.geometry.body_rows;
        snapshot.display_strings = neovm_core::window::PresentedWindowDisplayStrings::new(
            admission.display_strings,
            body.display_string_glyphs,
        );
        snapshot.logical_cursor = None;
        snapshot.logical_cursor_dimensions = None;
        snapshot.phys_cursor = None;
        // Geometry remains private; keep the captured source identity separately
        // so bounded measurement can validate it together with the read certificate.
        let query_freshness = snapshot.layout_freshness.take();
        snapshot.window_end_record = None;
        admission.retained.presented_cursor = None;
        // A full regular preview cannot extend its admitted prefix further.
        // A backward bridge has already reached its connecting seam. Release
        // the producer instead of acquiring rows that neither case can use.
        if fills_viewport || bridge {
            self.capture = None;
        }
        tracing::debug!(target: "neomacs_layout_engine::scroll_coverage",
            start = admission.retained.key.window_start,
            connecting_end = ?admission.bridge_end.map(|end| end.get()),
            source_first = ?admission.retained.display_snapshot.rows.first().and_then(|row| row.start_buffer_pos),
            source_last = ?admission.retained.display_snapshot.rows.last().and_then(|row| row.end_buffer_pos),
            matrix_seam = ?admission.retained.matrix.rows.iter().rev()
                .find(|row| row.enabled && row.role == neomacs_display_protocol::frame_glyphs::GlyphRowRole::Text)
                .map(|row| (row.start_charpos, row.end_charpos, row.continued, row.next_buffer_row_start())),
            rows = admission.retained.display_snapshot.rows.len(), complete_viewport,
            "admitted worker coverage");
        let changed = destination.insert_computed(
            admission.frame,
            admission.window,
            admission.retained,
            admission.faces,
            admission.reads,
            admission.roots,
            complete_viewport,
            query_freshness,
        );
        if changed {
            self.note_publication_pending();
        }
        tracing::debug!(target: "neomacs_layout_engine::scroll_coverage",
            window = admission.window.get(), changed,
            "worker coverage retention decision");
        Ok(true)
    }
}

impl LayoutEngine {
    /// Retire original evaluator leases independently of presentation acceptance.
    /// Idle and aborted attempts still process deleted owners, including when
    /// every remaining frame is hidden or no selected frame exists.
    pub(super) fn retire_removed_frame_owners(
        &mut self,
        evaluator: &neovm_core::emacs_core::Context,
    ) {
        self.frame_visual_histories
            .retain_live(|frame| evaluator.frame_manager().get(frame).is_some());
        self.prepared_viewports
            .retain_live_frames(|frame| evaluator.frame_manager().get(frame).is_some());
        self.retained_by_frame
            .retain(|frame, _| evaluator.frame_manager().get(*frame).is_some());
        if self
            .cached_prepared_gui_fonts
            .as_ref()
            .is_some_and(|parked| evaluator.frame_manager().get(parked.key.frame_id).is_none())
        {
            self.invalidate_prepared_gui_fonts();
        }
        // Five cache retains and the global order lock run only after a
        // frame that owns fontset state has actually disappeared. A live
        // redisplay pays for a small frame-id set, not the CJK caches.
        let mut watched = crate::font::fallback_order::fallback_order_frames();
        if let Some(service) = self.fonts.owned() {
            watched.extend(service.keyed_fontset_frames());
        }
        let frame_died = watched.into_iter().any(|frame| {
            evaluator
                .frame_manager()
                .get(neovm_core::window::FrameId(frame))
                .is_none()
        });
        if frame_died {
            if let Some(service) = self.fonts.owned_mut() {
                service.prune_dead_frame_fontsets(|frame| {
                    evaluator
                        .frame_manager()
                        .get(neovm_core::window::FrameId(frame))
                        .is_some()
                });
            } else {
                crate::font::fallback_order::prune_fallback_orders(
                    &|fontset: &crate::font::fallback_order::FaceFontsetId| {
                        fontset.frame != 0
                            && evaluator
                                .frame_manager()
                                .get(neovm_core::window::FrameId(fontset.frame))
                                .is_none()
                    },
                );
            }
        }
        if self
            .retained_frame
            .is_some_and(|frame| evaluator.frame_manager().get(frame).is_none())
        {
            self.scroll_preview_coverage.clear();
            self.auxiliary_base = None;
        }
    }

    /// A completed idle page needs one fresh immutable transport publication.
    pub fn take_scroll_coverage_publication(&mut self) -> bool {
        let pending = std::mem::take(&mut self.scroll_coverage.publication_pending);
        if pending {
            self.scroll_coverage.refused_publication = None;
        }
        pending
    }

    /// Perform one bounded off-screen acquisition step during a command-loop
    /// idle wait. Never evaluate Lisp, publish a viewport, or wait for a worker.
    pub fn maintain_scroll_coverage(
        &mut self,
        evaluator: &neovm_core::emacs_core::Context,
    ) -> Option<ScrollCoverageProgress> {
        self.retire_removed_frame_owners(evaluator);
        self.prepared_viewports.retire_invalid_dependencies();
        if !self.prepared_viewports.invalidated.is_empty() {
            // Retire the old render-thread certificate even before a new
            // worker page is ready. Cache eviction alone cannot revoke it.
            self.scroll_coverage.note_publication_pending();
        }
        for (_, window) in self.prepared_viewports.invalidated.drain(..) {
            self.scroll_coverage.windows.remove(&window);
        }
        let frame = evaluator.frame_manager().selected_frame()?;
        // Pixel scroll coverage measures rows with fonts: a window-system frame
        // only, whatever else the process displays.
        if self.retained_frame != Some(frame.id) || !self.fonts.has_concrete_fonts_for(frame) {
            self.scroll_coverage.cancel();
            return None;
        }
        if self.scroll_coverage.frame != Some(frame.id) {
            self.scroll_coverage.cancel();
            self.scroll_coverage.frame = Some(frame.id);
        }
        // Remove deleted/replaced window owners before consulting in-flight
        // work. A split or selection change must not cancel another window's
        // still-valid page.
        let mut owners: Vec<_> = self
            .retained_window_matrices
            .keys()
            .copied()
            .filter(|owner| {
                let window = WindowId(owner.get() as u64);
                frame.minibuffer_window != Some(window)
                    && frame
                        .find_window(window)
                        .and_then(|window| window.buffer_id())
                        .is_some()
            })
            .collect();
        owners.sort_unstable_by_key(|owner| owner.get());
        self.scroll_coverage.windows.retain(|owner, _| {
            owners
                .binary_search_by_key(&owner.get(), |owner| owner.get())
                .is_ok()
        });
        if self.scroll_coverage.active_window().is_some_and(|owner| {
            owners
                .binary_search_by_key(&owner.get(), |owner| owner.get())
                .is_err()
        }) {
            self.scroll_coverage.cancel_active();
        }
        // One worker owns a whole bounded page. Between pages, round-robin
        // through pending/changed windows, starting with the selected one.
        let start = self
            .scroll_coverage
            .last_window
            .map(|last| owners.partition_point(|owner| owner.get() <= last.get()))
            .unwrap_or_else(|| {
                owners
                    .iter()
                    .position(|owner| owner.get() == frame.selected_window.0 as i64)
                    .unwrap_or(0)
            });
        if !owners.is_empty() {
            let count = owners.len();
            owners.rotate_left(start % count);
        }
        let window_id = self.scroll_coverage.active_window().or_else(|| {
            owners.iter().copied().find(|owner| {
                let retained = &self.retained_window_matrices[owner];
                self.scroll_coverage
                    .windows
                    .get(owner)
                    .is_none_or(|observed| {
                        !observed.targets.is_empty()
                            || !RetainedWindowKey::row_content_eligible(
                                &observed.key,
                                &retained.key,
                            )
                            || observed.key.window_start != retained.key.window_start
                            || observed.key.vscroll != retained.key.vscroll
                            || (observed.moving_backward
                                && self
                                    .prepared_viewports
                                    .backward_start(frame.id, *owner, &retained.key)
                                    .is_some_and(|edge| edge < observed.backward_edge))
                    })
            })
        })?;
        let window = WindowId(window_id.get() as u64);
        let retained = self.retained_window_matrices.get(&window_id)?;
        let compatible = self
            .scroll_coverage
            .windows
            .get(&window_id)
            .is_some_and(|observed| {
                RetainedWindowKey::row_content_eligible(&observed.key, &retained.key)
            });
        let moved = self
            .scroll_coverage
            .windows
            .get(&window_id)
            .is_some_and(|observed| observed.key.window_start != retained.key.window_start);
        let moving_backward = compatible
            && self
                .scroll_coverage
                .windows
                .get(&window_id)
                .is_some_and(|observed| {
                    if retained.key.window_start != observed.key.window_start {
                        retained.key.window_start < observed.key.window_start
                    } else if retained.key.vscroll != observed.key.vscroll {
                        observed
                            .key
                            .vscroll
                            .delta_to(retained.key.vscroll)
                            .content_shift_px()
                            .map_or_else(
                                || {
                                    retained.key.vscroll.raw_vscroll()
                                        > observed.key.vscroll.raw_vscroll()
                                },
                                |shift| shift.get() > 0,
                            )
                    } else {
                        observed.moving_backward
                    }
                });
        let reversing_backward = moving_backward
            && self
                .scroll_coverage
                .windows
                .get(&window_id)
                .is_some_and(|observed| !observed.moving_backward);
        let start = CharPos0::new(retained.key.window_start.max(0) as usize);
        let retained_start = start;
        let backward_start = if moving_backward {
            self.prepared_viewports
                .backward_start(frame.id, window_id, &retained.key)
                .unwrap_or(start)
        } else {
            start
        };
        let extended_backward = moving_backward
            && !moved
            && self
                .scroll_coverage
                .windows
                .get(&window_id)
                .is_some_and(|observed| backward_start < observed.backward_edge);
        let urgent_backward = moving_backward
            && self
                .scroll_preview_coverage
                .coverage(frame.id, window_id)
                .and_then(|coverage| {
                    coverage.content.text_clip_bounds.map(|bounds| {
                        // The same lower offset as ScrollSurface::clamp_offset;
                        // no glyph materialization is needed to schedule work.
                        let headroom = coverage.viewport.y + coverage.origin - bounds.y;
                        // Two physical lines of one short face are fewer
                        // pixels than `2 * char_height`. The tallest body
                        // row is that face when the page is uniform, and
                        // stays the frame font when any row is at least
                        // that tall. A clipped fragment must not shrink it.
                        let line = coverage
                            .content
                            .matrix
                            .rows
                            .iter()
                            .filter(|row| {
                                row.enabled
                                    && row.height_px > 0.0
                                    && !RetainedWindowMatrix::is_chrome_role(row.role)
                            })
                            .map(|row| row.height_px)
                            .fold(0.0_f32, f32::max);
                        let unit = if line > 0.0 && line + 1.0 < retained.key.char_height {
                            line
                        } else {
                            retained.key.char_height
                        };
                        headroom <= unit * 2.0
                    })
                })
                .unwrap_or(true);
        let mut headroom = None;
        if !compatible {
            self.scroll_coverage.cancel_active();
        }
        if !compatible || moved || reversing_backward || extended_backward {
            // Placement-only changes retarget future work without starving
            // the page already being captured during continuous scrolling.
            // A fractional reversal also needs the current exported edge:
            // the old bridge may now lie entirely inside prepared coverage.
            // Published bridges can extend that edge without viewport motion.
            // Follow only extensions; cache eviction must not create a retry
            // cycle between old and new edges while the viewport stays still.
            let mut targets = Vec::with_capacity(3);
            let buffer = evaluator
                .buffer_manager()
                .get(neovm_core::buffer::BufferId(retained.key.buffer_id))?;
            let rows: Vec<_> = retained
                .matrix
                .rows
                .iter()
                .filter(|row| row.enabled && !RetainedWindowMatrix::is_chrome_role(row.role))
                .collect();
            let begin = buffer.point_min_emacs_byte_pos().get();
            let begin_char = buffer
                .emacs_byte_pos_to_char_pos_clamped(neovm_core::buffer::EmacsBytePos::new(begin));
            let end_char =
                buffer.emacs_byte_pos_to_char_pos_clamped(buffer.point_max_emacs_byte_pos());
            let body_height = retained.key.partition.text_body().height.max(1.0);
            let measured = if compatible && let Some(arena) = self.frame_face_arenas.get(&frame.id)
            {
                Some(self.prepared_viewports.contiguous_headroom(
                    frame.id, window_id, retained, arena, begin_char, end_char,
                ))
            } else {
                None
            };
            headroom = measured;
            let in_flight_start = |candidate: CharPos0| -> bool {
                let expected = candidate.get() as i64;
                self.scroll_coverage.capture.as_ref().is_some_and(|c| {
                    c.frame == frame.id
                        && c.window == window
                        && c.retained.key.window_start == expected
                }) || self.scroll_coverage.admission.as_ref().is_some_and(|a| {
                    a.frame == frame.id
                        && a.window == window_id
                        && a.retained.key.window_start == expected
                })
            };
            let need_backward = reversing_backward
                || extended_backward
                || urgent_backward
                || measured
                    .is_none_or(|h| !h.backward_reaches_begin && h.backward_px < body_height);
            let need_forward =
                measured.is_none_or(|h| !h.forward_reaches_end && h.forward_px < body_height);

            // Backward acquisition scans at most 8 KiB, regardless of buffer
            // length. It stops only on a complete physical-line boundary.
            // During reversal, extend the connected coverage edge. Starting
            // a whole page just behind the viewport can recapture only rows
            // already available while a gap farther above goes unprepared.
            let mut backward_bridge = None;
            if need_backward {
                let start_byte = buffer
                    .char_pos_to_emacs_byte_pos_clamped(backward_start)
                    .get();
                let lower = start_byte.saturating_sub(8192).max(begin);
                let mut position = start_byte;
                let mut lines = 0;
                let mut near_backward = None;
                while position > lower {
                    position -= 1;
                    if buffer.emacs_byte_at_pos(neovm_core::buffer::EmacsBytePos::new(position))
                        == Some(b'\n')
                    {
                        lines += 1;
                        if lines == 5 {
                            near_backward = Some(position + 1);
                        }
                        if lines > rows.len().saturating_sub(2).max(1) {
                            position += 1;
                            break;
                        }
                    }
                }
                if position < start_byte
                    && (position == begin || lines > rows.len().saturating_sub(2).max(1))
                {
                    let far = buffer.emacs_byte_pos_to_char_pos_clamped(
                        neovm_core::buffer::EmacsBytePos::new(position),
                    );
                    if !in_flight_start(far) {
                        targets.push(far);
                    }
                }
                // Rich physical lines may consume several source fragments or
                // visual rows. A distant backward page can exhaust its bounded
                // job before reaching the live viewport. Prepare a nearer bridge
                // first; keep the farther target for idle page-up reuse.
                if let Some(byte) = near_backward {
                    let near = buffer.emacs_byte_pos_to_char_pos_clamped(
                        neovm_core::buffer::EmacsBytePos::new(byte),
                    );
                    if !targets.contains(&near) && !in_flight_start(near) {
                        targets.push(near);
                        backward_bridge = Some((near, backward_start));
                    }
                }
            }
            let mut forward_target = None;
            // Extend from the connected forward edge when contiguous prepared
            // coverage already reaches past the viewport; otherwise use a
            // two-row overlap matching page movement and wheel motions.
            if need_forward {
                let resolve_physical_start = |candidate: CharPos0| -> Option<CharPos0> {
                    if candidate <= start {
                        return None;
                    }
                    // A visual continuation is not an independent source
                    // entry point: capture must acquire its physical line so
                    // shaping, tabs and word-wrap state have their true origin.
                    let mut byte = buffer.char_pos_to_emacs_byte_pos_clamped(candidate).get();
                    let lower = byte.saturating_sub(8192).max(begin);
                    while byte > lower
                        && buffer.emacs_byte_at_pos(neovm_core::buffer::EmacsBytePos::new(byte - 1))
                            != Some(b'\n')
                    {
                        byte -= 1;
                    }
                    if byte == begin
                        || buffer.emacs_byte_at_pos(neovm_core::buffer::EmacsBytePos::new(byte - 1))
                            == Some(b'\n')
                    {
                        Some(buffer.emacs_byte_pos_to_char_pos_clamped(
                            neovm_core::buffer::EmacsBytePos::new(byte),
                        ))
                    } else {
                        None
                    }
                };
                // Try the connected forward edge first; if a >8 KiB physical
                // line prevents finding its origin (or no forward rows are
                // connected yet), fall back into the visible body. During
                // steady backward motion, anchoring at mid-viewport bridges
                // back into earlier forward pages and stays connected across
                // ~half a viewport of upward scrolling instead of
                // disconnecting every two lines.
                let fallback_index = if moving_backward && !reversing_backward {
                    rows.len() / 2
                } else {
                    rows.len().saturating_sub(2)
                };
                let viewport_fallback = rows
                    .get(fallback_index)
                    .map(|row| CharPos0::new(row.start_charpos));
                if let Some(physical_start) =
                    [measured.and_then(|h| h.forward_edge), viewport_fallback]
                        .into_iter()
                        .flatten()
                        .find_map(resolve_physical_start)
                    && !targets.contains(&physical_start)
                    && !in_flight_start(physical_start)
                {
                    targets.push(physical_start);
                    forward_target = Some(physical_start);
                }
            }
            // Targets are consumed from the end. Follow the observed motion
            // so repeated backward redisplays cannot keep replacing the queue
            // with another forward page. Usually an active page still finishes;
            // low backward headroom below can yield a forward producer.
            if moving_backward {
                if let Some(forward) = forward_target {
                    targets.retain(|target| *target != forward);
                    targets.insert(0, forward);
                }
            }
            self.scroll_coverage.windows.insert(
                window_id,
                WindowCoverage {
                    key: retained.key.clone(),
                    targets,
                    moving_backward,
                    backward_edge: backward_start,
                    backward_bridge,
                },
            );
        } else if let Some(observed) = self.scroll_coverage.windows.get_mut(&window_id) {
            observed.key.vscroll = retained.key.vscroll;
            observed.moving_backward = moving_backward;
        }
        if urgent_backward {
            // A four-line bridge can take longer to capture than the remaining
            // pixel headroom permits. Acquire the nearest physical line first.
            // Fractional reversal uses the same prepared source seam.
            if let Some(observed) = self.scroll_coverage.windows.get_mut(&window_id)
                && let Some((bridge, end)) = observed.backward_bridge
                && let Some(index) = observed.targets.iter().position(|target| *target == bridge)
                && let Some(buffer) = evaluator
                    .buffer_manager()
                    .get(neovm_core::buffer::BufferId(retained.key.buffer_id))
            {
                let end_byte = buffer.char_pos_to_emacs_byte_pos_clamped(end).get();
                let begin = buffer.point_min_emacs_byte_pos().get();
                let lower = end_byte.saturating_sub(8192).max(begin);
                let mut byte = end_byte;
                while byte > lower {
                    byte -= 1;
                    if buffer.emacs_byte_at_pos(neovm_core::buffer::EmacsBytePos::new(byte))
                        == Some(b'\n')
                        && byte + 1 < end_byte
                    {
                        byte += 1;
                        break;
                    }
                }
                if byte == begin
                    || (byte < end_byte
                        && buffer
                            .emacs_byte_at_pos(neovm_core::buffer::EmacsBytePos::new(byte - 1))
                            == Some(b'\n'))
                {
                    // One short physical line is cheaper than the four-line
                    // bridge. A line taller than the viewport is not a small
                    // slice: collapsing onto it drops the connected tail.
                    let body = retained.key.partition.text_body();
                    let columns = (body.width / retained.key.char_width.max(1.0)) as usize;
                    let span = end_byte.saturating_sub(byte);
                    let visual_rows = if columns == 0 {
                        1
                    } else {
                        span.div_ceil(columns).max(1)
                    };
                    let row_px = retained
                        .matrix
                        .rows
                        .iter()
                        .filter(|row| {
                            row.enabled
                                && row.height_px > 0.0
                                && !RetainedWindowMatrix::is_chrome_role(row.role)
                        })
                        .map(|row| row.height_px)
                        .fold(retained.key.char_height, f32::max)
                        .max(1.0);
                    let fits_in_viewport =
                        columns == 0 || (visual_rows as f32) * row_px < body.height;
                    if fits_in_viewport {
                        let near = buffer.emacs_byte_pos_to_char_pos_clamped(
                            neovm_core::buffer::EmacsBytePos::new(byte),
                        );
                        if near > bridge && near < end {
                            observed.targets[index] = near;
                            observed.backward_bridge = Some((near, end));
                        }
                    }
                }
            }
        }
        match self.scroll_coverage.drain(&mut self.prepared_viewports) {
            Ok(true) => {
                tracing::debug!(target: "neomacs_layout_engine::scroll_coverage", "worker page ready");
                return Some(ScrollCoverageProgress::Continue);
            }
            Err(error) => {
                tracing::debug!(target: "neomacs_layout_engine::scroll_coverage", ?error, "worker page rejected");
                return Some(ScrollCoverageProgress::Continue);
            }
            Ok(false) => {}
        }
        let queued_urgent_bridge = urgent_backward
            && self
                .scroll_coverage
                .windows
                .get(&window_id)
                .is_some_and(|observed| {
                    observed
                        .backward_bridge
                        .is_some_and(|(bridge, _)| observed.targets.contains(&bridge))
                });
        // A distant producer in either direction can consume the available
        // headroom. Pause its bounded acquisition, but let a connecting bridge
        // finish even if a newer viewport supplies another target meanwhile.
        if queued_urgent_bridge
            && self.scroll_coverage.deferred.is_none()
            && self
                .scroll_coverage
                .capture
                .as_ref()
                .is_some_and(|capture| capture.stop_at_source.is_none())
        {
            let capture = self.scroll_coverage.capture.take().unwrap();
            let start = CharPos0::new(capture.retained.key.window_start.max(0) as usize);
            let observed = self.scroll_coverage.windows.get_mut(&window_id).unwrap();
            // The deferred producer owns this origin; don't restart it later
            // from a duplicate queued target. Other new targets remain bounded.
            observed.targets.retain(|target| *target != start);
            tracing::debug!(target: "neomacs_layout_engine::scroll_coverage",
                window = window.0, start = start.get(), position = capture.position.get(),
                "pausing capture for urgent backward bridge");
            self.scroll_coverage.worker.cancel();
            self.scroll_coverage.admission = None;
            self.scroll_coverage.deferred = Some(capture);
        }
        if self.scroll_coverage.admission.is_some() {
            return Some(ScrollCoverageProgress::WorkerPending);
        }
        if self.scroll_coverage.capture.is_none()
            && !queued_urgent_bridge
            && let Some(capture) = self.scroll_coverage.deferred.take()
        {
            // Placement changes don't invalidate source capture. Content,
            // geometry and per-step read certificates retain their usual guards.
            if capture.frame == frame.id
                && capture.window == window
                && RetainedWindowKey::row_content_eligible(&capture.retained.key, &retained.key)
            {
                tracing::debug!(target: "neomacs_layout_engine::scroll_coverage",
                    window = window.0, start = capture.retained.key.window_start,
                    position = capture.position.get(), "resuming deferred capture");
                self.scroll_coverage.capture = Some(capture);
            }
        }
        if self.scroll_coverage.capture.is_none() {
            let Some(start) = self
                .scroll_coverage
                .windows
                .get_mut(&window_id)?
                .targets
                .pop()
            else {
                self.scroll_coverage.last_window = Some(window_id);
                return Some(ScrollCoverageProgress::Continue);
            };
            let bridge_end = self
                .scroll_coverage
                .windows
                .get(&window_id)?
                .backward_bridge
                .filter(|(bridge, _)| *bridge == start)
                .map(|(_, end)| end);
            if let Err(error) = self.begin_scroll_coverage(evaluator, frame.id, window, start) {
                tracing::debug!(target: "neomacs_layout_engine::scroll_coverage", ?error, start = start.get(), "capture not eligible");
                self.scroll_coverage.last_window = Some(window_id);
                return Some(ScrollCoverageProgress::Continue);
            }
            if compatible && headroom.is_none() {
                if let (Some(retained), Some(arena)) = (
                    self.retained_window_matrices.get(&window_id),
                    self.frame_face_arenas.get(&frame.id),
                ) && let Some(buffer) = evaluator
                    .buffer_manager()
                    .get(neovm_core::buffer::BufferId(retained.key.buffer_id))
                {
                    let begin_char = buffer
                        .emacs_byte_pos_to_char_pos_clamped(buffer.point_min_emacs_byte_pos());
                    let end_char = buffer
                        .emacs_byte_pos_to_char_pos_clamped(buffer.point_max_emacs_byte_pos());
                    headroom = Some(self.prepared_viewports.contiguous_headroom(
                        frame.id, window_id, retained, arena, begin_char, end_char,
                    ));
                }
            }
            if let Some(capture) = &mut self.scroll_coverage.capture {
                let preview_threshold = capture.retained.key.char_height.max(1.0) * 4.0;
                let needs_early_preview = !compatible
                    || bridge_end.is_some()
                    || urgent_backward
                    || headroom.is_none_or(|h| {
                        let dir_headroom = if start.get() >= retained_start.get() {
                            h.forward_px
                        } else {
                            h.backward_px
                        };
                        dir_headroom < preview_threshold
                    });
                capture.next_preview_programs = needs_early_preview.then_some(4);
                capture.stop_at_source = bridge_end;
            }
        }
        if let Err(error) = self.capture_scroll_step(evaluator) {
            tracing::debug!(target: "neomacs_layout_engine::scroll_coverage", ?error, "row capture rejected");
            self.scroll_coverage.last_window = Some(window_id);
        }
        Some(ScrollCoverageProgress::Continue)
    }

    /// Capture a bounded unseen page. No live start, point or presentation is
    /// changed. A failure leaves the normal synchronous path authoritative.
    pub(super) fn begin_scroll_coverage(
        &mut self,
        evaluator: &neovm_core::emacs_core::Context,
        frame: FrameId,
        window: WindowId,
        start: CharPos0,
    ) -> Result<(), RowProgramError> {
        if self.retained_frame != Some(frame) {
            return Err(RowProgramError::Unsupported);
        }
        let window_id = DisplayWindowId::new(window.0 as i64);
        let retained = self
            .retained_window_matrices
            .get(&window_id)
            .ok_or(RowProgramError::Unsupported)?;
        let key = &retained.key;
        if key.hscroll != 0
            || key.selective_display != 0
            || key.show_trailing_whitespace
            || key.display_line_numbers != crate::types::DisplayLineNumbersMode::Off
            || !key.line_prefix.is_empty()
            || !key.wrap_prefix.is_empty()
            || key.indicate_empty_lines != 0
            || key.display_table != Default::default()
        {
            return Err(RowProgramError::Unsupported);
        }
        let row_base = retained
            .matrix
            .rows
            .iter()
            .position(|row| row.enabled && !RetainedWindowMatrix::is_chrome_role(row.role))
            .ok_or(RowProgramError::Unsupported)?;
        // Retained matrices can keep spare rows after geometry changes and
        // incremental walks. Their allocation is not the visible row count.
        // Match the canonical window's row capacity, including its partially
        // visible frontier. Measured rows can stop earlier at the pixel bottom.
        let needed = (retained.display_snapshot.regions.text_body.height / key.char_height).ceil();
        if !needed.is_finite() || needed < 1.0 || needed > 64.0 || row_base > 64 {
            return Err(RowProgramError::Budget);
        }
        let row_count = needed as usize;
        let attempt = self
            .frame_face_arenas
            .get(&frame)
            .ok_or(RowProgramError::Unsupported)?
            .begin_attempt();
        // Copy only fixed window inputs, not spare matrix capacity, old glyphs,
        // points or Lisp chrome strings. This private template is never a
        // synchronous query certificate or a published window presentation.
        let snapshot = &retained.display_snapshot;
        let mut matrix = neomacs_display_protocol::glyph_matrix::GlyphMatrix::new(
            row_base + row_count,
            retained.matrix.ncols,
        );
        matrix.matrix_x = retained.matrix.matrix_x;
        matrix.matrix_y = retained.matrix.matrix_y;
        matrix.header_line = retained.matrix.header_line;
        matrix.tab_line = retained.matrix.tab_line;
        let mut retained = RetainedWindowMatrix {
            matrix,
            key: key.clone(),
            gnu_accuracy: None,
            validity: retained.validity,
            display_snapshot: std::sync::Arc::new(neovm_core::window::WindowDisplaySnapshot {
                window_id: window,
                layout_freshness: snapshot.layout_freshness.clone(),
                cell_origin: snapshot.cell_origin,
                regions: snapshot.regions,
                text_area_left_offset: snapshot.text_area_left_offset,
                mode_line_height: snapshot.mode_line_height,
                header_line_height: snapshot.header_line_height,
                tab_line_height: snapshot.tab_line_height,
                ..Default::default()
            }),
            presented_cursor: None,
            face_generation: retained.face_generation,
            text_props_mutation_tick: retained.text_props_mutation_tick,
            unchanged_modified_tick: retained.unchanged_modified_tick,
            recorded_overlay_start_bound:
                crate::incremental_layout::RecordedOverlayStartBound::Unknown,
            chrome_uses_column: false,
            chrome_modified_flag: retained.chrome_modified_flag,
            chrome_fingerprints: None,
            start_at_line_beg: retained.start_at_line_beg,
            cached_body_face_ids: std::sync::OnceLock::new(),
            cached_all_face_ids: std::sync::OnceLock::new(),
            cached_image_ids: std::sync::OnceLock::new(),
            body_content_id: 0,
        };
        tracing::debug!(target: "neomacs_layout_engine::scroll_coverage",
            window = window.0, start = start.get(), row_count,
            "starting offscreen capture");
        retained.key.window_start = start.get() as i64;
        retained.key.vscroll = retained.key.vscroll.with_zero_offset();
        let directions = RowDirections::begin(
            evaluator,
            WindowTextOrigin::of_retained(evaluator, frame, window, &retained.key, start),
        );
        self.scroll_coverage.worker.cancel();
        self.scroll_coverage.admission = None;
        self.scroll_coverage.capture = Some(Capture {
            roots: Vec::new(),
            display_strings: Vec::new(),
            reads: None,
            frame,
            window,
            retained,
            attempt,
            faces: None,
            row_base,
            row_count,
            next_preview_programs: None,
            stop_at_source: None,
            char_budget: 128,
            directions,
            position: start,
            programs: Vec::with_capacity(row_count),
            font_snapshots: Default::default(),
            fringe: None,
        });
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn request_scroll_coverage(
        &mut self,
        evaluator: &neovm_core::emacs_core::Context,
        frame: FrameId,
        window: WindowId,
        start: CharPos0,
    ) -> Result<(), RowProgramError> {
        self.begin_scroll_coverage(evaluator, frame, window, start)?;
        while self.capture_scroll_step(evaluator)? {}
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn request_scroll_bridge(
        &mut self,
        evaluator: &neovm_core::emacs_core::Context,
        frame: FrameId,
        window: WindowId,
        start: CharPos0,
        end: CharPos0,
    ) -> Result<(), RowProgramError> {
        self.begin_scroll_coverage(evaluator, frame, window, start)?;
        self.scroll_coverage
            .capture
            .as_mut()
            .unwrap()
            .stop_at_source = Some(end);
        while self.capture_scroll_step(evaluator)? {}
        Ok(())
    }

    /// Consume at most one bounded physical line. All evaluator references
    /// are dropped before returning to the command-input wait loop.
    pub(super) fn capture_scroll_step(
        &mut self,
        evaluator: &neovm_core::emacs_core::Context,
    ) -> Result<bool, RowProgramError> {
        let Some(mut capture) = self.scroll_coverage.capture.take() else {
            return Ok(false);
        };
        let arena = self
            .frame_face_arenas
            .get(&capture.frame)
            .ok_or(RowProgramError::Unsupported)?;
        capture.attempt = match &capture.faces {
            Some(faces) => arena
                .resume_prepared(faces)
                .map_err(|_| RowProgramError::Unsupported)?,
            None => arena.begin_attempt(),
        };
        // Each idle step extends the exact main-thread read certificate.
        // No Lisp values or collection identities are sent to the worker.
        let (result, reads) = collection_reads::capture_for_memo(
            collection_reads::ReleasableMemoKind::Layout,
            || {
                if capture
                    .reads
                    .as_ref()
                    .is_some_and(|reads| !reads.unchanged_and_observe())
                {
                    return Err(RowProgramError::Cancelled);
                }
                self.capture_scroll_row(evaluator, &mut capture)
            },
        );
        // Unsupported source syntax ends this page, not its already complete
        // prefix. Cancellation and a failed dependency certificate still
        // reject the whole page, including work captured in earlier steps.
        let frontier = match result {
            Ok(()) => false,
            Err(RowProgramError::Budget) if capture.char_budget > 16 => {
                // Inserted text and face metadata share the fragment's fixed
                // storage reservation. Retry with less buffer text on the
                // next idle step, without consuming the rejected source.
                capture.char_budget /= 2;
                tracing::debug!(target: "neomacs_layout_engine::scroll_coverage",
                    start = capture.retained.key.window_start,
                    position = capture.position.get(), char_budget = capture.char_budget,
                    "reducing offscreen capture fragment budget");
                false
            }
            Err(
                RowProgramError::Unsupported
                | RowProgramError::Budget
                | RowProgramError::Incomplete,
            ) if !capture.programs.is_empty() => true,
            Err(error) => return Err(error),
        };
        capture.reads = Some(reads.ok_or(RowProgramError::Budget)?);
        capture
            .directions
            .resolve_through(evaluator, capture.position);
        // Reserve after every bounded step: an intervening timer redisplay
        // may seal another arena generation before the next idle wake.
        let faces = self
            .frame_face_arenas
            .get_mut(&capture.frame)
            .ok_or(RowProgramError::Unsupported)?
            .reserve_prepared(&capture.attempt)
            .map_err(|_| RowProgramError::Unsupported)?;
        let bridge_complete = capture
            .stop_at_source
            .is_some_and(|end| capture.position >= end)
            && capture.programs.last().is_some_and(RowProgram::is_complete);
        if !frontier
            && !bridge_complete
            && capture.programs.len() < crate::row_layout::worker::MAX_PROGRAMS
            && capture
                .programs
                .iter()
                .filter(|program| program.is_complete())
                .count()
                < capture.row_count
        {
            // Publish growing closed prefixes while acquisition continues.
            // Doubling the fragment frontier bounds total preview replay by
            // the final page size, including long fragmented physical lines.
            // Snapshots and root leases share ownership, every copy obeys the
            // batch limits, and the previous admission must drain first.
            if capture
                .next_preview_programs
                .is_some_and(|next| capture.programs.len() >= next)
                && capture.programs.last().is_some_and(RowProgram::is_complete)
                && capture
                    .programs
                    .iter()
                    .filter(|program| program.is_complete())
                    .count()
                    >= 4
            {
                let (valid, reads) = collection_reads::capture_for_memo(
                    collection_reads::ReleasableMemoKind::Layout,
                    || {
                        capture
                            .reads
                            .as_ref()
                            .is_some_and(CollectionReads::unchanged_and_observe)
                    },
                );
                if !valid {
                    return Err(RowProgramError::Cancelled);
                }
                let reads = reads.ok_or(RowProgramError::Budget)?;
                let ticket = self
                    .scroll_coverage
                    .worker
                    .submit(capture.programs.clone())?;
                tracing::debug!(target: "neomacs_layout_engine::scroll_coverage",
                    start = capture.retained.key.window_start, rows = capture.programs.len(),
                    "submitting early closed prefix");
                self.scroll_coverage.admission = Some(Admission {
                    roots: capture.roots.clone(),
                    display_strings: capture.display_strings.clone(),
                    reads,
                    frame: capture.frame,
                    window: DisplayWindowId::new(capture.window.0 as i64),
                    ticket,
                    retained: capture.retained.clone(),
                    faces: faces.clone(),
                    row_base: capture.row_base,
                    bridge_end: capture.stop_at_source,
                    directions: capture.directions.clone(),
                });
                capture.next_preview_programs = Some(capture.programs.len().saturating_mul(2));
            }
            capture.faces = Some(faces);
            self.scroll_coverage.capture = Some(capture);
            return Ok(true);
        }
        tracing::debug!(target: "neomacs_layout_engine::scroll_coverage", start = capture.retained.key.window_start, rows = capture.programs.len(), "submitting unseen page");
        let ticket = self.scroll_coverage.worker.submit(capture.programs)?;
        self.scroll_coverage.admission = Some(Admission {
            roots: capture.roots,
            display_strings: capture.display_strings,
            reads: capture.reads.ok_or(RowProgramError::Unsupported)?,
            frame: capture.frame,
            window: DisplayWindowId::new(capture.window.0 as i64),
            ticket,
            retained: capture.retained,
            faces,
            row_base: capture.row_base,
            bridge_end: capture.stop_at_source,
            directions: capture.directions,
        });
        Ok(false)
    }

    fn capture_scroll_row(
        &mut self,
        evaluator: &neovm_core::emacs_core::Context,
        capture: &mut Capture,
    ) -> Result<(), RowProgramError> {
        let frame = capture.frame;
        let window = capture.window;
        let key = &capture.retained.key;
        let frame_data = evaluator
            .frame_manager()
            .get(frame)
            .ok_or(RowProgramError::Unsupported)?;
        let ws = frame_data
            .effective_window_system()
            .and_then(|value| value.as_bare_symbol_name().map(str::to_owned));
        if ws.is_none() {
            return Err(RowProgramError::Unsupported);
        }
        let bootstrap = crate::neovm_bridge::frame_params_from_neovm(
            frame_data,
            evaluator.face_table(),
            evaluator.variables(),
        );
        let epoch = self
            .frame_face_arenas
            .get(&frame)
            .map(|arena| arena.face_epoch().get())
            .unwrap_or_else(|| evaluator.face_change_count());
        let mut resolver = crate::neovm_bridge::FaceResolver::new_with_font_sizing_and_threshold(
            evaluator.face_table(),
            0xffffff,
            bootstrap.background,
            key.font_pixel_size,
            ws,
            self.font_sizing,
            bootstrap.face_near_same_color_threshold,
        );
        resolver.attach_gui_distant_cache(
            self.committed_gui_distant_cache(frame, crate::frame_face_arena::FaceEpoch::new(epoch)),
        );
        resolver.set_font_encoding_charset_alist_from_vars(evaluator.variables());
        if let Some(opened) =
            crate::font::frame_metrics::GraphicFontSizePx::new(key.font_pixel_size)
        {
            resolver.retain_opened_default_font_size(opened);
        }
        resolver.set_current_window_parameters(
            evaluator.frame_manager().window_parameters_pairs(window),
        );
        resolver.set_current_window_id(Some(window.0));
        let base_id = stable_face_id_for_resolved(&mut capture.attempt, resolver.default_face());
        if !self.fonts.is_visible() {
            return Err(RowProgramError::Unsupported);
        }
        if let Some(service) = self.fonts.frame_fonts().into_service() {
            service.set_realized_fontset_context(frame.0, epoch);
        }
        let default_face = DisplayRowFaceRealizer::new(self.fonts.frame_fonts()).realize_face(
            base_id,
            resolver.default_face(),
            key.char_width,
            key.char_height,
            key.char_height,
        );
        let metrics = DisplayRowFallbackMetrics::from_default_face_extents(
            key.char_width,
            key.char_height,
            default_face.metrics.ascent_px(),
        );
        let buffer_id = neovm_core::buffer::BufferId(key.buffer_id);
        let buffer = evaluator
            .buffer_manager()
            .get(buffer_id)
            .ok_or(RowProgramError::Unsupported)?;
        // A command or timer may have run between idle capture steps. Never
        // combine measurements from different buffer/display revisions into
        // one job, even though final replay also validates the complete key.
        if neovm_core::emacs_core::symbol::SymbolPropertyRevision::current()
            != key.symbol_property_revision
            || neovm_core::emacs_core::fontset::fontset_generation() != key.fontset_generation
            || buffer.chars_modified_tick() != key.chars_modified_tick
            || buffer.props_modified_tick() != key.props_modified_tick
            || buffer.overlay_modified_tick() != key.overlay_modified_tick
            || buffer.point_max_char_pos().get() as i64 != key.buffer_size
            || buffer.point_min_char_pos().get() as i64 != key.buffer_begv
            || evaluator.face_change_count() != key.face_change_count
            || evaluator.buffer_display_var_fingerprint(buffer_id) != key.display_vars
            || evaluator.window_display_table_fingerprint(frame, window) != key.window_display_table
            || evaluator.body_redisplay_revision(window, buffer_id) != key.body_redisplay
            || evaluator.media_generation() != key.media_generation
            || evaluator
                .frame_manager()
                .get(frame)
                .and_then(|frame| frame.find_window(window))
                .and_then(|window| window.buffer_id())
                != Some(buffer_id)
        {
            return Err(RowProgramError::Cancelled);
        }
        let view = BorrowedLayoutBuffer::for_window_with_symbols(
            buffer,
            evaluator.variables(),
            capture.position,
            128,
            crate::display_property::DisplayPropertyTarget::Graphical,
            evaluator.symbol_mode(),
        )
        .with_window_display_table(evaluator.frame_manager().window_display_table(window));
        if !inactive_overlay_arrows(evaluator, Some(buffer_id)) {
            return Err(RowProgramError::Unsupported);
        }
        if crate::neovm_bridge::active_buffer_display_table(&view).is_some() {
            return Err(RowProgramError::Unsupported);
        }
        // The complete body kernel will widen this domain; these policies
        // still belong to the buffer loop, not the item writer.
        for variable in [
            LayoutVar::FaceRemappingAlist,
            LayoutVar::LinePrefix,
            LayoutVar::WrapPrefix,
            LayoutVar::DisplayFillColumnIndicator,
            LayoutVar::IndicateBufferBoundaries,
            LayoutVar::OverlayArrowPosition,
            LayoutVar::BufferDisplayTable,
            LayoutVar::StandardDisplayTable,
        ] {
            if view
                .layout_buffer_local_value(variable)
                .is_some_and(|value| !value.is_nil())
            {
                return Err(RowProgramError::Unsupported);
            }
        }
        let context = BufferSourceFaceResolutionContext::new(
            &view,
            &resolver,
            DisplayRowMeasurementPolicy::for_mode(DisplayRowMeasurementMode::ConcreteFont),
            resolver.default_face(),
            base_id,
            metrics,
            metrics,
            Default::default(),
        );
        let display_string_source_base = capture.display_strings.len() as u64 + 1;
        let captured = capture_source_fragment(
            buffer_id,
            window.0,
            capture.position,
            capture.char_budget,
            32,
            capture
                .programs
                .last()
                .is_some_and(|program| !program.is_complete()),
            display_string_source_base,
            context,
            &mut capture.attempt,
            || false,
            StringSourceRootScope::Rooted(evaluator.owned_root_retainer()),
        )?;
        if !captured.display_strings.is_empty() {
            // SAFETY: captured display-string objects belong to `evaluator`'s
            // installed mutator and remain rooted by `captured.roots`.
            let shared = unsafe { evaluator.share_values(&captured.display_strings) }
                .map_err(|_| RowProgramError::Unsupported)?;
            capture.display_strings.extend(shared);
        }
        if !captured.roots.is_empty() {
            capture
                .roots
                .push(evaluator.retain_gc_roots(captured.roots));
        }
        let mut realizer = DisplayRowFaceRealizer::new(self.fonts.frame_fonts());
        let mut faces = vec![realizer.realize_face(
            base_id,
            resolver.default_face(),
            metrics.char_width(),
            metrics.ascent(),
            metrics.row_height(),
        )];
        for pending in captured.faces {
            if !faces.iter().any(|face| face.face_id == pending.face_id()) {
                faces.push(realizer.realize_face(
                    pending.face_id(),
                    pending.resolved(),
                    metrics.char_width(),
                    metrics.ascent(),
                    metrics.row_height(),
                ));
            }
        }
        let body_height = capture.retained.display_snapshot.regions.text_body.height;
        if let Some(shortest) = faces
            .iter()
            .map(|face| face.metrics.line_height_px())
            .filter(|height| *height >= 1.0 && *height + 1.0 <= key.char_height)
            .reduce(f32::min)
        {
            let widened = (body_height / shortest).ceil() as usize;
            if widened > crate::row_layout::worker::MAX_PROGRAMS {
                return Err(RowProgramError::Budget);
            }
            capture.row_count = capture.row_count.max(widened);
        }
        for face in &faces {
            let mut rendered = face.render_face();
            if let Some(fonts) = realizer.font_metrics_service_mut() {
                crate::font::metrics::realize_face_font(&mut rendered, fonts)
                    .ok_or(RowProgramError::Unsupported)?;
            }
            capture
                .attempt
                .import_face(rendered)
                .map_err(|_| RowProgramError::Unsupported)?;
        }
        // Resolve once per capture; the read certificate protects this policy
        // across idle steps, and the reserved face namespace survives them.
        if capture.programs.is_empty() {
            let fringe_face =
                resolver.resolve_fixed_face(neovm_core::emacs_core::intern::WellKnown::Fringe);
            let fringe_id = stable_face_id_for_resolved(&mut capture.attempt, &fringe_face);
            let arena = self
                .frame_face_arenas
                .get(&frame)
                .ok_or(RowProgramError::Unsupported)?;
            match capture
                .attempt
                .admit_prepared([fringe_id], &arena.prepared_snapshot(), arena)
            {
                Ok(()) | Err(crate::frame_face_arena::FrameFaceReuseError::MissingFace(_)) => {}
                Err(_) => return Err(RowProgramError::Unsupported),
            }
            let fringe_face = capture
                .attempt
                .bind_resolved_face(fringe_id, fringe_face)
                .map_err(|_| RowProgramError::Unsupported)?;
            capture
                .attempt
                .publish_face(&fringe_face.realized(None))
                .map_err(|_| RowProgramError::Unsupported)?;
            let regions = capture.retained.display_snapshot.regions;
            capture.fringe = crate::buffer_source::fringe_arrows::TruncationContinuationFringeRequest::for_fringe_widths(
                &view, evaluator,
                regions.left_fringe.map_or(0.0, |rect| rect.width),
                regions.right_fringe.map_or(0.0, |rect| rect.width),
                0, fringe_id,
            );
        }
        let geometry = RowProgramGeometry {
            inherited_line_spacing: key.extra_line_spacing,
            overline_margin: key.overline_margin,
            character_wrap: key.wrap_mode == crate::types::LineWrapMode::Wrap,
            word_wrap: key.word_wrap,
            word_wrap_policy: key.word_wrap_policy.clone(),
            fringe: capture.fringe.clone(),
            width: key.partition.text_body().width,
            text_origin: crate::display_row::geometry::DisplayRowTextAreaOrigin::at_frame_x(
                key.partition.text_body().x,
            )
            .map_err(|_| RowProgramError::Unsupported)?,
            metrics,
            tabs: crate::display_row::builder::DisplayTabPolicy::from_origin_and_tab_width(
                key.partition.text_body().x,
                key.tab_width,
            ),
            base_face: base_id,
            background: Color::from_pixel(bootstrap.background),
        };
        let limits = RowProgramLimits {
            items: 32,
            text_bytes: 512,
            glyphs: 256,
        };
        let native_fonts = if RowProgram::supports_deferred_text(&captured.items) {
            realizer.font_metrics_service_mut()
        } else {
            None
        };
        let program = if let Some(fonts) = native_fonts {
            capture.font_snapshots.capture_program(
                geometry,
                captured.items,
                faces,
                fonts,
                limits,
            )?
        } else {
            let mut measurer = DisplayRowGlyphMeasurer::with_mode(
                &faces,
                realizer.font_metrics_service_mut(),
                metrics.char_width(),
                DisplayRowMeasurementMode::ConcreteFont,
                key.overline_margin,
            );
            RowProgram::capture_fragment(
                geometry,
                captured.items,
                faces.clone(),
                RowMeasurements::Captured(&mut measurer),
                limits,
            )?
        };
        if program.is_complete() != captured.complete {
            return Err(RowProgramError::Unsupported);
        }
        capture.position = captured.end;
        capture.programs.push(
            program
                .with_trailing_text_continuation(captured.trailing_text_continues)
                .with_buffer_source_start(captured.source_start)
                .with_overlay_string_kinds(captured.overlay_string_kinds),
        );
        Ok(())
    }
}
