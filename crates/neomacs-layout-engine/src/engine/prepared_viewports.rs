//! Bounded storage for accepted viewports outside the current window.
//!
//! Entries own their original face namespace and are admitted only after the
//! full layout key matches. This is content reuse, not a replay of old input or
//! old chrome. Opaque evaluator-side leases retain captured source objects;
//! they grant lifetime, while the read certificate grants freshness.

mod export;
mod measurement;
pub(super) use measurement::measure_retained_rows;

pub(in crate::engine) use export::StagedAuxiliaryLastExport;

#[cfg(test)]
#[path = "prepared_viewports/tests/certificate_test.rs"]
mod certificate_tests;

use super::*;
use crate::cursor_source_dependencies::CursorSourceDependencies;
use crate::frame_face_arena::PreparedFaceSnapshot;
use crate::frame_visual_history::FrameVisualHistory;
use crate::incremental_layout::WindowDelta;
use neomacs_display_protocol::GlyphRowRole;
use neovm_core::buffer::CharPos0;
use neovm_core::tagged::collection_reads::CollectionReads;
use std::collections::VecDeque;

const MAX_VIEWPORTS: usize = 8;
const MAX_ROWS: usize = 512;
const MAX_GLYPHS: usize = 65_536;

struct PreparedViewport {
    frame: neovm_core::window::FrameId,
    window: DisplayWindowId,
    // The complete export source has one identity. A mutation detaches it
    // while an export receipt retains the old matrix, faces and read proof.
    payload: std::rc::Rc<PreparedViewportPayload>,
    rows: usize,
    glyphs: usize,
    computed: bool,
    // Partial worker pages may extend coverage, but cannot replace a viewport.
    complete_viewport: bool,
}

#[derive(Clone)]
struct PreparedViewportPayload {
    retained: RetainedWindowMatrix,
    faces: PreparedFaceSnapshot,
    // The authority belongs to these original rows, not the latest viewport.
    cursor_sources: Option<CursorSourceDependencies>,
    query_freshness: Option<neovm_core::window::WindowDisplaySnapshotFreshness>,
}

impl std::ops::Deref for PreparedViewport {
    type Target = PreparedViewportPayload;

    fn deref(&self) -> &Self::Target {
        &self.payload
    }
}

impl PreparedViewport {
    fn export_eligible(
        &self,
        frame: neovm_core::window::FrameId,
        window: DisplayWindowId,
        key: &RetainedWindowKey,
    ) -> bool {
        self.computed
            && self.frame == frame
            && self.window == window
            && self.dependencies_valid()
            && RetainedWindowKey::row_content_eligible(&self.retained.key, key)
    }

    fn dependencies_valid(&self) -> bool {
        self.retained.key.fontset_generation
            == neovm_core::emacs_core::fontset::fontset_generation()
            && self
                .cursor_sources
                .as_ref()
                .is_some_and(|sources| sources.can_replay() && sources.unchanged())
    }
}

// The scheduling hint comes from the exact connected surface exported for
// this content revision, rather than an arbitrary cached page's start.
struct ExportedCoverage {
    frame: neovm_core::window::FrameId,
    window: DisplayWindowId,
    key: RetainedWindowKey,
    epoch: u64,
    // True while the current epoch has produced at least one exported
    // surface. Only a certified epoch may be renewed: a re-keyed epoch that
    // never exported anything has nothing retained to keep alive.
    certified: bool,
    last_export: Option<export::CoverageExportInputs>,
    backward_start: Option<CharPos0>,
    // Placement hint for eviction, updated even when the content epoch is
    // unchanged. It grants no authority to reuse source or geometry.
    visible_source: std::ops::Range<usize>,
}

#[derive(Default)]
pub(super) struct PreparedViewports {
    entries: VecDeque<PreparedViewport>,
    pub(super) invalidated: Vec<(neovm_core::window::FrameId, DisplayWindowId)>,
    exports: Vec<ExportedCoverage>,
}

impl PreparedViewports {
    pub(super) fn retain_live_frames(
        &mut self,
        live: impl Fn(neovm_core::window::FrameId) -> bool,
    ) {
        self.entries.retain(|entry| live(entry.frame));
        self.exports.retain(|export| live(export.frame));
        self.invalidated.retain(|(frame, _)| live(*frame));
    }

    pub(super) fn retire_invalid_dependencies(&mut self) {
        self.entries.retain(|entry| {
            if entry.dependencies_valid() {
                return true;
            }
            let owner = (entry.frame, entry.window);
            if !self.invalidated.contains(&owner) {
                self.invalidated.push(owner);
            }
            self.exports
                .retain(|export| (export.frame, export.window) != owner);
            false
        });
    }

    pub(super) fn backward_start(
        &self,
        frame: neovm_core::window::FrameId,
        window: DisplayWindowId,
        key: &RetainedWindowKey,
    ) -> Option<CharPos0> {
        self.exports
            .iter()
            .find(|export| {
                export.frame == frame
                    && export.window == window
                    && RetainedWindowKey::row_content_eligible(&export.key, key)
            })?
            .backward_start
            .filter(|start| start.get() < key.window_start.max(0) as usize)
    }

    pub(super) fn has_computed(
        &self,
        frame: neovm_core::window::FrameId,
        window: DisplayWindowId,
    ) -> bool {
        self.entries.iter().any(|entry| {
            entry.computed
                && entry.frame == frame
                && entry.window == window
                && entry.dependencies_valid()
        })
    }

    /// Whether retention may have changed the exported content or selection.
    pub(super) fn insert_computed(
        &mut self,
        frame: neovm_core::window::FrameId,
        window: DisplayWindowId,
        retained: RetainedWindowMatrix,
        faces: PreparedFaceSnapshot,
        reads: CollectionReads,
        source_roots: Vec<neovm_core::emacs_core::owned_roots::OwnedRoots>,
        complete_viewport: bool,
        query_freshness: Option<neovm_core::window::WindowDisplaySnapshotFreshness>,
    ) -> bool {
        let cursor_sources = CursorSourceDependencies::from_prepared_rows(reads, source_roots);
        if !cursor_sources.can_replay() || !cursor_sources.unchanged() {
            return false;
        }
        // Retargeting can revisit a page that is already prepared. A preview
        // must never shorten its still-valid coverage while the rest is being
        // captured again. Freshness and geometry must match before retaining
        // the old source roots and face namespace. A job that stopped at its
        // fragment budget may already own a longer partial prefix too.
        let body_rows = |matrix: &RetainedWindowMatrix| {
            matrix
                .matrix
                .rows
                .iter()
                .filter(|row| row.enabled && !RetainedWindowMatrix::is_chrome_role(row.role))
                .count()
        };
        let incoming_rows = body_rows(&retained);
        if !complete_viewport
            && let Some(index) = self.entries.iter().position(|entry| {
                entry.computed
                    && (entry.complete_viewport || body_rows(&entry.retained) >= incoming_rows)
                    && entry.frame == frame
                    && entry.window == window
                    && entry.retained.key.window_start == retained.key.window_start
                    && RetainedWindowKey::row_content_eligible(&entry.retained.key, &retained.key)
                    && entry.dependencies_valid()
            })
        {
            // Preserve insertion recency even when retaining the larger
            // payload; otherwise cache pressure can immediately evict it.
            let entry = self.entries.remove(index).expect("located prepared page");
            tracing::debug!(target: "neomacs_layout_engine::scroll_coverage",
                window = window.get(), start = retained.key.window_start,
                incoming_rows, retained_rows = body_rows(&entry.retained),
                complete_viewport = entry.complete_viewport,
                "retaining larger prepared prefix");
            self.entries.push_back(entry);
            return true;
        }
        let rows = retained.matrix.rows.len();
        let glyphs = retained
            .matrix
            .rows
            .iter()
            .flat_map(|row| &row.glyphs)
            .map(Vec::len)
            .sum();
        if rows > MAX_ROWS || glyphs > MAX_GLYPHS {
            return false;
        }
        let before = self.entries.len();
        let origin = retained.key.window_start;
        self.entries.retain(|entry| {
            entry.frame != frame
                || entry.window != window
                || entry.retained.key.window_start != retained.key.window_start
        });
        let replaced = self.entries.len() != before;
        self.entries.push_back(PreparedViewport {
            frame,
            window,
            payload: std::rc::Rc::new(PreparedViewportPayload {
                retained,
                faces,
                cursor_sources: Some(cursor_sources),
                query_freshness,
            }),
            rows,
            glyphs,
            computed: true,
            complete_viewport,
        });
        self.trim();
        // Removing only the newly appended entry leaves both payloads and
        // precedence unchanged. Do not make the evaluator redraw that no-op.
        replaced
            || self.entries.len() != before
            || self.entries.iter().any(|entry| {
                entry.frame == frame
                    && entry.window == window
                    && entry.retained.key.window_start == origin
            })
    }

    fn trim(&mut self) {
        while self.entries.len() > MAX_VIEWPORTS
            || self.entries.iter().map(|entry| entry.rows).sum::<usize>() > MAX_ROWS
            || self.entries.iter().map(|entry| entry.glyphs).sum::<usize>() > MAX_GLYPHS
        {
            // Command-driven history arrives much faster than worker pages.
            // Keep two recent history slots for exact page revisits, but do
            // not let each line scroll evict certified off-screen coverage.
            let history = self.entries.iter().filter(|entry| !entry.computed).count();
            let mut victim = if history > 2 {
                self.entries
                    .iter()
                    .position(|entry| !entry.computed)
                    .unwrap()
            } else {
                0
            };
            if self.entries[victim].computed {
                let owner = (self.entries[victim].frame, self.entries[victim].window);
                if let Some(export) = self
                    .exports
                    .iter()
                    .find(|export| (export.frame, export.window) == owner)
                {
                    // Preserve owner fairness and the history allowance.
                    // Overlapping full previews can all have zero distance,
                    // making a new connecting bridge the farthest page.
                    // Evict redundant source coverage first, then the farthest.
                    // Protect the newest full page for the upcoming command.
                    // Ranges are eviction hints only; export still proves read
                    // validity, wrap compatibility and row adjacency.
                    let mut ranges: Vec<_> = self
                        .entries
                        .iter()
                        .enumerate()
                        .filter(|(_, entry)| entry.computed && (entry.frame, entry.window) == owner)
                        .map(|(index, entry)| (index, text_source_range(&entry.retained)))
                        .collect();
                    ranges.push((usize::MAX, export.visible_source.clone()));
                    ranges.sort_unstable_by_key(|(_, range)| range.start);
                    let score = |index: usize| {
                        let source = &ranges.iter().find(|(entry, _)| *entry == index).unwrap().1;
                        let mut covered = source.start;
                        for (other, range) in &ranges {
                            if *other == index {
                                continue;
                            }
                            if range.start > covered || covered >= source.end {
                                break;
                            }
                            covered = covered.max(range.end);
                        }
                        let distance = export
                            .visible_source
                            .start
                            .saturating_sub(source.end)
                            .max(source.start.saturating_sub(export.visible_source.end));
                        (covered >= source.end, distance)
                    };
                    let mut worst = score(victim);
                    for (index, entry) in self.entries.iter().enumerate() {
                        if entry.computed
                            && !(entry.complete_viewport && index + 1 == self.entries.len())
                            && (entry.frame, entry.window) == owner
                        {
                            let candidate = score(index);
                            if candidate > worst {
                                victim = index;
                                worst = candidate;
                            }
                        }
                    }
                }
            }
            tracing::debug!(target: "neomacs_layout_engine::scroll_coverage",
                window = self.entries[victim].window.get(),
                start = self.entries[victim].retained.key.window_start,
                computed = self.entries[victim].computed,
                "evicting prepared viewport");
            self.entries.remove(victim);
        }
    }

    pub(super) fn replay(
        &self,
        frame: neovm_core::window::FrameId,
        window: DisplayWindowId,
        key: &RetainedWindowKey,
        force_start: bool,
    ) -> Option<(
        CursorOnlyReplay,
        PreparedFaceSnapshot,
        Option<CursorSourceDependencies>,
    )> {
        self.entries.iter().rev().find_map(|entry| {
            if !entry.complete_viewport
                || !entry.dependencies_valid()
                || entry.frame != frame
                || entry.window != window
                || entry.retained.key.window_start != key.window_start
            {
                return None;
            }
            let replay = entry
                .retained
                .cursor_only_replay_with_forced_start(key, force_start, None)
                .ok()?;
            // The cursor builder deliberately leaves chrome empty. Even when
            // revisiting a page, mode-line Lisp must run against today's state.
            Some((replay, entry.faces.clone(), entry.cursor_sources.clone()))
        })
    }

    /// Complete a small forward scroll from retained prefix rows and a worker
    /// page beginning inside that prefix. The overlap proves the source seam;
    /// placement uses measured heights, never a default-font row estimate.
    pub(super) fn complete_forward_scroll(
        &self,
        frame: neovm_core::window::FrameId,
        window: DisplayWindowId,
        key: &RetainedWindowKey,
        prefix: &ScrollReplay,
        geometry: crate::buffer_source::window_geometry::BufferWindowGeometry,
        arena: &FrameFaceArena,
        force_start: bool,
        prefix_sources: CursorSourceDependencies,
    ) -> Option<(
        CursorOnlyReplay,
        PreparedFaceSnapshot,
        Option<CursorSourceDependencies>,
    )> {
        if prefix.sync.is_some() || prefix.edit || prefix.face_generation != arena.generation() {
            return None;
        }
        self.entries.iter().rev().find_map(|entry| {
            if !entry.dependencies_valid()
                || !entry.computed
                || entry.frame != frame
                || entry.window != window
                || entry.retained.key.window_start <= key.window_start
                || !RetainedWindowKey::row_content_eligible(&entry.retained.key, key)
            {
                return None;
            }
            let seam = entry.retained.key.window_start as usize;
            let above: Vec<_> = prefix
                .reused_rows
                .iter()
                .take_while(|(_, row)| row.start_charpos < seam)
                .collect();
            let (last_index, last_row) = *above.last()?;
            if last_row.next_buffer_row_start()? != seam {
                return None;
            }
            let mut candidate = entry.retained.clone();
            candidate.key.window_start = key.window_start;
            candidate.key.vscroll = key.vscroll;
            // The destination was resized to this viewport. The cursor replay
            // still requires an exact key match, so the built matrix must name
            // the capacity it actually holds.
            candidate.key.viewport_rows = key.viewport_rows;
            let capacity = geometry.display_text_row_base + geometry.matrix_body_rows;
            candidate.matrix.resize(capacity, candidate.matrix.ncols);
            candidate.presented_cursor = None;
            let snapshot = std::sync::Arc::make_mut(&mut candidate.display_snapshot);
            snapshot.logical_cursor = None;
            snapshot.logical_cursor_dimensions = None;
            snapshot.phys_cursor = None;
            snapshot.shown_rows = None;
            snapshot.layout_freshness = None;
            snapshot.window_end_record = None;
            snapshot.rows = prefix
                .reused_row_snapshots
                .iter()
                .filter(|row| row.row <= *last_index as i64)
                .cloned()
                .collect();
            snapshot.point_rows = prefix.reused_point_rows.as_ref().map(|points| {
                neovm_core::window::DisplayPointRows {
                    rows: points
                        .rows
                        .iter()
                        .filter(|row| row.row() <= *last_index as i64)
                        .cloned()
                        .collect(),
                }
            });
            snapshot.points = prefix
                .reused_points
                .iter()
                .filter(|point| point.row <= *last_index as i64)
                .cloned()
                .collect();
            snapshot.display_strings = prefix
                .reused_display_strings
                .filter_map_glyphs(|glyph| (glyph.row <= *last_index as i64).then_some(glyph));
            for row in &mut candidate.matrix.rows {
                if !RetainedWindowMatrix::is_chrome_role(row.role) {
                    let mut disabled = neomacs_display_protocol::glyph_matrix::GlyphRow::new(
                        neomacs_display_protocol::frame_glyphs::GlyphRowRole::Text,
                    );
                    disabled.enabled = false;
                    *row = neomacs_display_protocol::glyph_matrix::MatrixRow::new(disabled);
                }
            }
            let mut placed_index = None;
            let mut placed_bottom = 0.0;
            for (index, row) in above {
                // A fractional offset can shrink the destination below the old
                // prefix. Rows past that capacity are below the new body; the
                // rows that still fit keep the page.
                if *index >= capacity {
                    break;
                }
                let Some(destination) = candidate.matrix.rows.get_mut(*index) else {
                    break;
                };
                if RetainedWindowMatrix::is_chrome_role(destination.role) {
                    return None;
                }
                placed_bottom = row.pixel_y + row.height_px;
                placed_index = Some(*index);
                *destination = row.clone();
            }
            let Some(placed_index) = placed_index else {
                return None;
            };
            snapshot.rows.retain(|row| row.row <= placed_index as i64);
            if let Some(points) = snapshot.point_rows.as_mut() {
                points.rows.retain(|row| row.row() <= placed_index as i64);
            }
            snapshot
                .points
                .retain(|point| point.row <= placed_index as i64);
            snapshot.display_strings = snapshot
                .display_strings
                .filter_map_glyphs(|glyph| (glyph.row <= placed_index as i64).then_some(glyph));
            let mut index = placed_index + 1;
            let mut y = placed_bottom;
            let bottom = snapshot.regions.text_body.bottom() - snapshot.regions.outer.y;
            let mut next = seam;
            let mut remap = rustc_hash::FxHashMap::default();
            for (source_index, row) in entry
                .retained
                .matrix
                .rows
                .iter()
                .enumerate()
                .filter(|(_, row)| row.enabled && !RetainedWindowMatrix::is_chrome_role(row.role))
            {
                if row.start_charpos != next {
                    return None;
                }
                if y >= bottom || index >= capacity {
                    break;
                }
                let destination = candidate.matrix.rows.get_mut(index)?;
                if RetainedWindowMatrix::is_chrome_role(destination.role) {
                    return None;
                }
                let dy = y - row.pixel_y;
                let mut shifted = row.as_ref().clone();
                shifted.pixel_y = y;
                shifted.cursor_col = None;
                shifted.cursor_type = None;
                *destination = neomacs_display_protocol::glyph_matrix::MatrixRow::new(shifted);
                remap.insert(source_index as i64, (index as i64, dy.round() as i64));
                next = row.next_buffer_row_start()?;
                y += row.height_px;
                index += 1;
            }
            // Any row intersecting the body is laid out in full, then clipped.
            // A prefix that already fills the shorter viewport is complete
            // without appending a prepared row below it.
            if y < bottom && index < capacity {
                return None;
            }
            snapshot.rows.extend(
                entry
                    .retained
                    .display_snapshot
                    .rows
                    .iter()
                    .filter_map(|row| {
                        let &(index, dy) = remap.get(&row.row)?;
                        let mut row = row.clone();
                        row.row = index;
                        row.y += dy;
                        Some(row)
                    }),
            );
            if let (Some(reused), Some(original)) = (
                &mut snapshot.point_rows,
                &entry.retained.display_snapshot.point_rows,
            ) {
                reused.rows.extend(original.rows.iter().filter_map(|row| {
                    let &(index, dy) = remap.get(&row.row())?;
                    Some(row.replaced_placement(index, row.y() + dy, 0))
                }));
            }
            snapshot
                .points
                .extend(
                    entry
                        .retained
                        .display_snapshot
                        .points
                        .iter()
                        .filter_map(|point| {
                            let &(index, dy) = remap.get(&point.row)?;
                            let mut point = point.clone();
                            point.row = index;
                            point.y += dy;
                            Some(point)
                        }),
                );
            let suffix_display_strings = entry
                .retained
                .display_snapshot
                .display_strings
                .filter_map_glyphs(|mut glyph| {
                    let &(index, _) = remap.get(&glyph.row)?;
                    glyph.row = index;
                    Some(glyph)
                });
            snapshot.display_strings = snapshot.display_strings.merge(&suffix_display_strings);
            let sources = CursorSourceDependencies::combine_originals([
                prefix_sources.clone(),
                entry.cursor_sources.clone()?,
            ])?;
            let replay = candidate
                .cursor_only_replay_with_forced_start(key, force_start, None)
                .ok()?;
            Some((
                replay,
                arena.prepared_with_retained(&entry.faces).ok()?,
                Some(sources),
            ))
        })
    }

    /// Reuse coverage from an older viewport when it supplies more rows than
    /// the immediately preceding presentation. In particular, a backward
    /// scroll can be a forward replay within an older prepared page.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn scroll_replay(
        &self,
        frame: neovm_core::window::FrameId,
        window: DisplayWindowId,
        key: &RetainedWindowKey,
        minimum_reused: usize,
        force_start: bool,
    ) -> Option<(
        ScrollReplay,
        PreparedFaceSnapshot,
        Option<CursorSourceDependencies>,
    )> {
        self.scroll_replay_with_buffer(frame, window, key, minimum_reused, force_start, None)
    }

    pub(super) fn scroll_replay_with_buffer(
        &self,
        frame: neovm_core::window::FrameId,
        window: DisplayWindowId,
        key: &RetainedWindowKey,
        minimum_reused: usize,
        force_start: bool,
        live_buffer: Option<&neovm_core::buffer::Buffer>,
    ) -> Option<(
        ScrollReplay,
        PreparedFaceSnapshot,
        Option<CursorSourceDependencies>,
    )> {
        self.entries.iter().rev().find_map(|entry| {
            if !entry.dependencies_valid()
                || entry.frame != frame
                || entry.window != window
                || entry.retained.key.window_start >= key.window_start
            {
                return None;
            }
            // Under `force_start`, if point lies past the reused rows from this
            // historical page (e.g. `scroll-down` leaving point at the bottom
            // of the new viewport where `force_start` will clamp it), walking
            // the remaining rows through `ScrollReplay` is guaranteed to reject
            // with `ReplayMispredicted` at `!point_row_on_screen`. Decline in
            // O(1) here unless the reused rows already contain `key.point`.
            if force_start && !entry.computed {
                let point_in_reused = entry.retained.matrix.rows.iter().any(|row| {
                    row.enabled
                        && !RetainedWindowMatrix::is_chrome_role(row.role)
                        && row.start_charpos as i64 >= key.window_start
                        && key.point >= row.start_charpos as i64
                        && key.point <= row.end_charpos as i64
                });
                if !point_in_reused {
                    return None;
                }
            }
            // Avoid allocating shifted glyph rows unless this entry can beat
            // the current plan. The canonical replay builder still decides
            // eligibility, including row boundaries, fringes and wrapping.
            let potential = entry
                .retained
                .matrix
                .rows
                .iter()
                .filter(|row| {
                    row.enabled
                        && !RetainedWindowMatrix::is_chrome_role(row.role)
                        && row.start_charpos as i64 >= key.window_start
                })
                .count();
            if potential <= minimum_reused || entry.retained.key.vscroll != key.vscroll {
                return None;
            }
            let mut replay = entry.retained.scroll_replay_with_buffer(key, live_buffer)?;
            if !entry.complete_viewport {
                // The synchronous walk must fill the rest of the viewport,
                // not merely replace the rows shifted out of this prefix.
                replay.exposed_row_count = entry
                    .retained
                    .matrix
                    .rows
                    .len()
                    .checked_sub(replay.exposed_row_base)?;
            }
            (replay.reused_rows.len() > minimum_reused)
                .then(|| (replay, entry.faces.clone(), entry.cursor_sources.clone()))
        })
    }

    pub(super) fn accept(
        &mut self,
        frame: neovm_core::window::FrameId,
        previous: rustc_hash::FxHashMap<DisplayWindowId, RetainedWindowMatrix>,
        next: &rustc_hash::FxHashMap<DisplayWindowId, RetainedWindowMatrix>,
        faces: Option<&FrameFaceArena>,
        previous_sources: Option<&FrameVisualHistory>,
    ) {
        self.retire_invalid_dependencies();
        self.entries.retain(|entry| {
            if entry.frame != frame {
                return true;
            }
            next.get(&entry.window).is_some_and(|current| {
                if entry.computed {
                    RetainedWindowKey::row_content_eligible(&entry.retained.key, &current.key)
                } else {
                    let delta = WindowDelta::between(&entry.retained.key, &current.key);
                    !delta.text_changed
                        && !delta.properties_changed
                        && !delta.overlays_changed
                        && delta.vscroll_change.is_unchanged()
                        && !delta.other_changed
                        && delta.window_start_moved
                }
            })
        });
        let Some(faces) = faces else {
            return;
        };
        for (window, retained) in previous {
            let cursor_sources =
                previous_sources.and_then(|history| history.cursor_sources_for(window));
            if !cursor_sources
                .as_ref()
                .is_some_and(|sources| sources.can_replay() && sources.unchanged())
            {
                continue;
            }
            let Some(current) = next.get(&window) else {
                continue;
            };
            let delta = WindowDelta::between(&retained.key, &current.key);
            if retained.validity != MatrixValidity::Valid
                || !RetainedWindowKey::trailing_whitespace_unchanged_by_point_motion(
                    &retained.key,
                    &current.key,
                )
                || !delta.window_start_moved
                || delta.text_changed
                || delta.properties_changed
                || delta.overlays_changed
                || !delta.vscroll_change.is_unchanged()
                || delta.other_changed
            {
                continue;
            }
            let rows = retained.matrix.rows.len();
            let glyphs = retained
                .matrix
                .rows
                .iter()
                .flat_map(|row| row.glyphs.iter())
                .map(Vec::len)
                .sum::<usize>();
            if rows > MAX_ROWS || glyphs > MAX_GLYPHS {
                continue;
            }
            // A visited viewport must not replace certified worker coverage
            // with history-only rows. Complete prepared pages already serve
            // exact revisits; partial pages coexist with the full history.
            if let Some(index) = self.entries.iter().position(|entry| {
                entry.computed
                    && entry.complete_viewport
                    && entry.frame == frame
                    && entry.window == window
                    && entry.retained.key.window_start == retained.key.window_start
                    && RetainedWindowKey::row_content_eligible(&entry.retained.key, &retained.key)
            }) {
                let entry = self.entries.remove(index).expect("located prepared page");
                self.entries.push_back(entry);
                continue;
            }
            self.entries.retain(|entry| {
                entry.computed
                    || entry.frame != frame
                    || entry.window != window
                    || entry.retained.key.window_start != retained.key.window_start
            });
            self.entries.push_back(PreparedViewport {
                frame,
                window,
                payload: std::rc::Rc::new(PreparedViewportPayload {
                    retained,
                    faces: faces.prepared_snapshot(),
                    cursor_sources,
                    query_freshness: None,
                }),
                rows,
                glyphs,
                computed: false,
                complete_viewport: true,
            });
        }
        self.trim();
    }
}

fn text_source_range(retained: &RetainedWindowMatrix) -> std::ops::Range<usize> {
    let start = retained.key.window_start.max(0) as usize;
    retained
        .matrix
        .rows
        .iter()
        .filter(|row| row.enabled && row.role == GlyphRowRole::Text)
        .fold(start..start, |range, row| {
            range.start.min(row.start_charpos)..range.end.max(row.end_charpos.saturating_add(1))
        })
}
