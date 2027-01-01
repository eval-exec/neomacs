//! P3.5 G2 (`NEOMACS_LAYOUT_EDIT_SYNC`): an edit replay that reuses the rows
//! below the edit the way GNU's `try_window_id` does -- by walking from the
//! first dirty row until the walk reaches the first unchanged row's start,
//! with no prediction of how many rows the changed lines now take.
//!
//! The `prove` path reuses the rows below an edit only when it
//! can PROVE AHEAD that every changed line still occupies exactly one row:
//! printable-ASCII text, no structure properties, monospace glyphs, a width
//! that still fits. A tab, a CJK character, a `display` string or an
//! inserted newline anywhere in the line defeats the proof, and every row
//! below the edit is laid out again -- 20 rows per keystroke on the P3.5
//! `typemid` fixture, the common case when editing tab-indented Lisp.
//!
//! The `sync` path (the unset default) ports GNU's synchronization instead (xdisp.c:22561-23300):
//!
//! 1. `first_unchanged_at_end` is the first old row that starts at or after
//!    `Z - END_UNCHANGED + 1` in old coordinates (the `+ 1` keeps the
//!    newline before it unchanged too, `find_first_unchanged_at_end_row`,
//!    xdisp.c:22325-22380); continuation rows are skipped forward
//!    (xdisp.c:22944-22950).
//! 2. `stop_pos` is that row's start shifted by the size delta.
//! 3. The walk runs from the first dirty row while the next row does not
//!    begin at `stop_pos` (xdisp.c:22998-23005). The walker itself decides:
//!    see [`EditSyncStop::reached_at`].
//! 4. The old rows from `first_unchanged_at_end` on are then installed at
//!    `index + dvpos` and `y + dy`, where dvpos/dy are what the walk
//!    produced minus what the replaced rows occupied; rows pushed past the
//!    window bottom are dropped (xdisp.c:23026-23045, 23180-23225).
//!
//! What GNU also handles and this does not yet: rows moving UP (dy < 0, a
//! joined line), which needs a second walk at the window bottom
//! (xdisp.c:23237-23284). Such a walk simply does not stop at `stop_pos` and
//! continues to the bottom -- exactly today's above-only replay.
//!
//! | Knob | Default | Values | Gate |
//! | --- | --- | --- | --- |
//! | `NEOMACS_LAYOUT_EDIT_SYNC` | `sync` | `prove`; `sync`/`on`/`1`/`true`/`yes` | Synchronize the edit walk with unchanged rows below it. |
//! | `NEOMACS_EDIT_SYNC_DENSE_INDEX` | `on` | `off`, `on` | Use proved consecutive row indexes for edit-plan membership and surviving-row remapping; every unproved case keeps the original hash path. |
//! | `NEOMACS_EDIT_SYNC_FONTIFY_COVERAGE` | `on` | `off`; `on`/`1`/`true`/`yes` | Prove that an admitted edit-Sync attempt or a completed freshness-checked full/cursor/scroll walk has no uncovered point query using current immutable row extrema; unknown or intersecting ranges retain the full iterator. |
//! | `NEOMACS_EDIT_SYNC_STILL` | `off` | `off`, `on` | Transfer synchronized geometry without remapping when its placement and visibility are unchanged. |
//! | `NEOMACS_EDIT_SYNC_PROVE_FIRST` | `off` | `off`, `on` | Prefer a completely admitted bounded prove producer inside GNU sync; rejected proofs still use general sync. |
//! | `NEOMACS_EDIT_SYNC_LAZY_PROOF` | `on` | `off`, `on` | Defer source proof until bounded fallback is possible in general Sync with ProveFirst off. |
//! | `NEOMACS_EDIT_SYNC_DEFER_SHIFT` | `on` | `off`, `on` | Materialize candidate buffer-position shifts only when an edit walk successfully synchronizes; face admission uses immutable source rows. |
//! | `NEOMACS_EDIT_SYNC_SHIFT_SKIP` | `off` | `off`, `on` | Avoid synchronized-row shift provenance allocations when no row moved vertically. |
//! | `NEOMACS_LAYOUT_SCROLL_BACK` | `on` | `off`, `on` | Synchronize backward scrolls with the retained body. |

mod candidate_rows;
mod dense_index;
mod prepared_suffix;
pub(crate) use prepared_suffix::{
    BackwardScrollSyncCheck, EditSyncBodyRowIndex, EditSyncRowIndex, EditSyncRowLimit,
    EditSyncWindowY, PreparedEditSuffix, RestartFrontierRefusal, RestartInterest, RestartSelection,
    RetainedEditBody, SelectedEditSync,
};

use candidate_rows::CandidateRows;

#[cfg(test)]
use super::EditDamage;
use super::{EditReplayPositions, RetainedWindowMatrix};
use crate::types::LayoutCharPos0;
use neomacs_display_protocol::glyph_matrix::{
    GlyphPointerOccurrenceIdentity, GlyphPointerSourceKind, GlyphRow, MatrixRow,
};
use neovm_core::buffer::position::LispCharPos1;
use neovm_core::window::{DisplayPointSnapshot, DisplayRowSnapshot, ScrollMargin};

/// Pure process-selector parser: absence selects ON; explicit empty, invalid
/// and nonUnicode values select OFF. It reads no Lisp state and does not
/// depend on an active mutator.
#[inline]
fn parse_lazy_proof(value: Option<&std::ffi::OsStr>) -> bool {
    if value.is_none() {
        return true;
    }
    value
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "on" | "true" | "yes"
            )
        })
}

/// Process-wide immutable selector, published after initialization by
/// OnceLock. Independent Lisp mutators read the same initialized boolean;
/// test overrides contain only thread-owned numeric policy, never Lisp state.
#[inline]
pub(crate) fn lazy_proof_enabled() -> bool {
    #[cfg(test)]
    if let Some(value) = super::lazy_proof_test_support::forced() {
        return value;
    }
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        parse_lazy_proof(std::env::var_os("NEOMACS_EDIT_SYNC_LAZY_PROOF").as_deref())
    })
}

/// `NEOMACS_LAYOUT_EDIT_SYNC`: how an edit replay may reuse the rows below
/// the edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditSyncMode {
    /// Prove ahead that each changed line stays one row.
    Prove,
    /// Walk until the first unchanged row's start (GNU `try_window_id`).
    Sync,
}

#[cfg(test)]
thread_local! {
    static MODE_OVERRIDE: std::cell::Cell<Option<EditSyncMode>> =
        const { std::cell::Cell::new(None) };
}

/// Force the mode on this thread (tests only); `None` restores the knob.
#[cfg(test)]
pub(crate) fn set_edit_sync_mode_for_test(mode: Option<EditSyncMode>) {
    MODE_OVERRIDE.with(|cell| cell.set(mode));
}

/// Pure numeric knob parser: absence alone selects the unset default.
/// It retains no Lisp state, environment mutation or mutable cache. Independent
/// mutators may call it concurrently; the existing OnceLock publishes policy.
fn parse_edit_sync_mode(value: Option<&std::ffi::OsStr>) -> EditSyncMode {
    let Some(value) = value else {
        return EditSyncMode::Sync;
    };
    match value
        .to_str()
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("sync" | "on" | "1" | "true" | "yes") => EditSyncMode::Sync,
        _ => EditSyncMode::Prove,
    }
}

/// The mode in effect. Read once per process; unset default `sync`.
pub(crate) fn edit_sync_mode() -> EditSyncMode {
    #[cfg(test)]
    if let Some(mode) = MODE_OVERRIDE.with(std::cell::Cell::get) {
        return mode;
    }
    static MODE: std::sync::OnceLock<EditSyncMode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        parse_edit_sync_mode(std::env::var_os("NEOMACS_LAYOUT_EDIT_SYNC").as_deref())
    })
}

#[cfg(test)]
thread_local! {
    static STILL_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Force the unchanged-placement transfer on this thread (tests only).
#[cfg(test)]
fn set_edit_sync_still_for_test(enabled: Option<bool>) {
    STILL_OVERRIDE.with(|cell| cell.set(enabled));
}

/// `NEOMACS_EDIT_SYNC_STILL=on`: avoid a second geometry pass after the
/// synchronized rows keep their placement. Read once per process; default off.
/// The shared flag has no Lisp state; OnceLock publishes it for concurrent
/// readers. Each plan and its owned vectors belong to one layout attempt.
#[inline]
fn edit_sync_still_enabled() -> bool {
    #[cfg(test)]
    if let Some(enabled) = STILL_OVERRIDE.with(std::cell::Cell::get) {
        return enabled;
    }
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("NEOMACS_EDIT_SYNC_STILL")
            .ok()
            .is_some_and(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "on" | "1" | "true" | "yes"
                )
            })
    })
}

#[cfg(test)]
thread_local! {
    static PROVE_FIRST_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    static PROVE_FIRST_COUNTS: std::cell::Cell<ProveFirstCounts> =
        const { std::cell::Cell::new(ProveFirstCounts { preferred_prove: 0, sync_fallback: 0 }) };
}

/// Numeric test-only path witnesses; no Lisp state or cross-mutator cache.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProveFirstCounts {
    pub(crate) preferred_prove: u64,
    pub(crate) sync_fallback: u64,
}

#[cfg(test)]
pub(crate) fn set_prove_first_for_test(enabled: Option<bool>) {
    PROVE_FIRST_OVERRIDE.with(|cell| cell.set(enabled));
}

#[cfg(test)]
pub(crate) fn reset_prove_first_counts_for_test() {
    PROVE_FIRST_COUNTS.with(|cell| cell.set(ProveFirstCounts::default()));
}

#[cfg(test)]
pub(crate) fn prove_first_counts_for_test() -> ProveFirstCounts {
    PROVE_FIRST_COUNTS.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn note_prove_first_for_test(preferred: bool) {
    PROVE_FIRST_COUNTS.with(|cell| {
        let mut counts = cell.get();
        if preferred {
            counts.preferred_prove += 1;
        } else {
            counts.sync_fallback += 1;
        }
        cell.set(counts);
    });
}

/// Process-only numeric producer policy, default OFF. OnceLock publishes the
/// flag for concurrent readers; replay rows and probes remain attempt-owned.
/// No Lisp evaluation, TLS Lisp cache or published frame state lives here.
#[inline]
pub(crate) fn prove_first_enabled() -> bool {
    #[cfg(test)]
    if let Some(enabled) = PROVE_FIRST_OVERRIDE.with(std::cell::Cell::get) {
        return enabled;
    }
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("NEOMACS_EDIT_SYNC_PROVE_FIRST")
            .ok()
            .is_some_and(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "on" | "1" | "true" | "yes"
                )
            })
    })
}

#[cfg(test)]
thread_local! {
    static SHIFT_SKIP_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Force zero-dy shift-ledger elision on this thread (tests only).
#[cfg(test)]
pub(crate) fn set_shift_skip_for_test(enabled: Option<bool>) {
    SHIFT_SKIP_OVERRIDE.with(|cell| cell.set(enabled));
}

/// Process-wide numeric policy; concurrent readers share no Lisp or layout
/// state. OnceLock publishes the flag; each placement and ledger is owned by
/// its individual layout attempt.
#[inline]
fn shift_skip_enabled() -> bool {
    #[cfg(test)]
    if let Some(enabled) = SHIFT_SKIP_OVERRIDE.with(std::cell::Cell::get) {
        return enabled;
    }
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("NEOMACS_EDIT_SYNC_SHIFT_SKIP")
            .ok()
            .is_some_and(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "on" | "1" | "true" | "yes"
                )
            })
    })
}

#[cfg(test)]
thread_local! {
    static SCROLL_BACK_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Force `NEOMACS_LAYOUT_SCROLL_BACK` on this thread (tests only).
#[cfg(test)]
pub(crate) fn set_scroll_back_for_test(enabled: Option<bool>) {
    SCROLL_BACK_OVERRIDE.with(|cell| cell.set(enabled));
}

/// `NEOMACS_LAYOUT_SCROLL_BACK=on` (P3.5 G3): a window whose start moved
/// BACK reuses its old rows below the newly exposed ones (GNU
/// `try_window_reusing_current_matrix`, xdisp.c:21766). Read once; default
/// on. The engine limits this path to small backward moves; page-sized
/// moves rebuild because walking most of a page plus retaining its tail costs
/// more than a direct walk. Set the variable to `off` to disable reuse.
pub(crate) fn scroll_back_enabled() -> bool {
    #[cfg(test)]
    if let Some(enabled) = SCROLL_BACK_OVERRIDE.with(std::cell::Cell::get) {
        return enabled;
    }
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("NEOMACS_LAYOUT_SCROLL_BACK")
            .ok()
            .is_none_or(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "on" | "1" | "true" | "yes"
                )
            })
    })
}

/// The synchronization plan of a BACKWARD scroll: the walk runs from the
/// new window start until the next row would begin at the old first row's
/// start, and every old row is reused below what it produced, shifted down
/// by its height; rows pushed past the bottom are dropped (GNU
/// `try_window_reusing_current_matrix`, the "start moved backward" branch,
/// xdisp.c:21932-22060). `body` is the retained body rows in matrix order.
pub(crate) fn backward_scroll_plan(
    prev: &RetainedWindowMatrix,
    body: &[(usize, &MatrixRow)],
) -> Option<EditSyncPlan> {
    let &(first_index, first_row) = body.first()?;
    let mut indices =
        rustc_hash::FxHashSet::with_capacity_and_hasher(body.len(), Default::default());
    let rows = body
        .iter()
        .map(|&(index, row)| {
            indices.insert(index as i64);
            (index, shift_row_positions(row, 0, 0))
        })
        .collect();
    let (row_snapshots, points, point_rows, display_strings) = shifted_snapshots(prev, &indices, 0);
    Some(EditSyncPlan {
        stop_charpos: first_row.start_charpos,
        first_unchanged_index: first_index,
        first_unchanged_y: first_row.pixel_y,
        rows: CandidateRows::ready(rows),
        row_snapshots,
        points,
        point_rows,
        display_strings,
    })
}

/// Prepare a backward-scroll synchronization plan together with all admissible
/// fallback target rows below `body[0]` (GNU `try_window_reusing_current_matrix`,
/// `src/xdisp.c:21872-21897`). When the old top row began after an invisible
/// prefix that is now absorbed into a newly exposed row, the walk overshoots
/// `body[0].start_charpos` and synchronizes cleanly at `body[1]` (or the next
/// aligned retained row) instead of walking the entire window and falling back
/// to a second full layout.
pub(crate) fn prepare_backward_scroll(
    prev: &RetainedWindowMatrix,
    body: &[(usize, &MatrixRow)],
) -> Option<PreparedEditSuffix> {
    let plan = backward_scroll_plan(prev, body)?;
    let &(first_index, first_row) = body.first()?;
    let first_y = EditSyncWindowY::new(first_row.pixel_y)?;
    let mut origins = Vec::with_capacity(body.len());
    let mut last_source = first_row.start_charpos;
    origins.push(prepared_suffix::SuffixOrigin::new(
        neovm_core::buffer::CharPos0::new(last_source),
        EditSyncRowIndex::new(first_index),
        first_y,
    ));
    // Mirror GNU `xdisp.c:21878-21880`: stop advancing before the final row
    // (which may be partially visible or leaves no suffix worth shifting) and
    // skip EOB/non-text rows or non-increasing positions.
    if body.len() > 2 {
        for &(index, row) in &body[1..body.len() - 1] {
            if !row.displays_text
                || row.ends_at_zv
                || row.continued
                || row.truncated_left
                || row.start_charpos <= last_source
            {
                continue;
            }
            let Some(y) = EditSyncWindowY::new(row.pixel_y) else {
                continue;
            };
            last_source = row.start_charpos;
            origins.push(prepared_suffix::SuffixOrigin::new(
                neovm_core::buffer::CharPos0::new(last_source),
                EditSyncRowIndex::new(index),
                y,
            ));
        }
    }
    Some(PreparedEditSuffix::for_backward_scroll(plan, origins))
}

/// How an edit replay may reuse the rows below the edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BelowReuse {
    /// Above-only: every row from the edit down is walked.
    Off,
    /// The prove-ahead gates (the caller vetted the span).
    Prove,
    /// GNU's synchronization; `prove_fallback` says whether the prove-ahead
    /// path may still be tried when no synchronization row exists.
    Sync { prove_fallback: bool },
}

impl BelowReuse {
    pub(crate) fn prove_allowed(self) -> bool {
        matches!(
            self,
            Self::Prove
                | Self::Sync {
                    prove_fallback: true
                }
        )
    }
}

/// The rows below an edit that the walk may synchronize with, prepared at
/// plan time in OLD placement. Buffer positions are materialized only when
/// consumed by an installer if deferred shifting is selected.
#[derive(Clone, Debug)]
pub struct EditSyncPlan {
    /// Where the walk stops: the first unchanged row's start plus the size
    /// delta (GNU `stop_pos`), 0-based.
    pub(crate) stop_charpos: usize,
    /// Old matrix index of the first unchanged row.
    pub(crate) first_unchanged_index: usize,
    /// Old window-relative y of the first unchanged row.
    pub(crate) first_unchanged_y: f32,
    /// Attempt-owned candidates; source rows expose placement/face IDs only.
    rows: CandidateRows,
    /// Their display-snapshot rows (old `row`/`y`, shifted positions).
    pub(crate) row_snapshots: Vec<DisplayRowSnapshot>,
    /// Their display points (old `row`/`y`, shifted positions).
    pub(crate) points: Vec<DisplayPointSnapshot>,
    pub(crate) point_rows: Option<neovm_core::window::DisplayPointRows>,
    /// Display/overlay strings attached to those rows (old `row`, shifted positions).
    pub(crate) display_strings: neovm_core::window::PresentedWindowDisplayStrings,
}

/// Whether retained suffix rows may be shifted vertically during edit sync.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VerticalShiftPolicy {
    /// Normal retained rows may shift downward (`dy >= -0.5`).
    AllowDownward,
    /// A retained row contains a window-fitted video whose height depends on
    /// remaining viewport height; only an unshifted match (`|dy| <= 0.5`) is valid.
    RequireUnshifted,
}

/// What the row walker checks at every row boundary. Installed on the output
/// builder for the duration of one replay walk. Placements are
/// window-relative (the retained rows' `pixel_y`); the walker's absolute y is
/// converted with the window origin the builder already knows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EditSyncStop {
    stop_charpos: usize,
    first_unchanged_y: f32,
    shift_policy: VerticalShiftPolicy,
}

/// Where the walk synchronized: the matrix index and window-relative y at
/// which the first unchanged row now begins.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EditSyncReached {
    pub(crate) display_row_index: usize,
    pub(crate) y: f32,
}

/// Whether a candidate row placed at `new_y` is clipped by `bottom_y`.
///
/// Empty-line fillers (`!displays_text && ends_at_zv`) must fit wholly inside
/// the text area (matching `EndOfBufferRowsFillRequest::fill`,
/// `end_of_buffer_rows.rs:319`), whereas text rows stay visible while their
/// top edge is above `bottom_y - 0.5`.
#[inline]
pub(super) fn row_clipped_at_bottom(row: &GlyphRow, new_y: f32, bottom_y: f32) -> bool {
    if !row.displays_text && row.ends_at_zv {
        new_y + row.height_px > bottom_y + 0.5
    } else {
        new_y >= bottom_y - 0.5
    }
}

impl EditSyncPlan {
    /// Phase-A face admission does not inspect buffer positions or cursor bits.
    pub(crate) fn face_rows(&self) -> impl Iterator<Item = &GlyphRow> {
        self.rows.face_rows()
    }

    pub(super) fn vertical_shift_policy(&self) -> VerticalShiftPolicy {
        if self
            .rows
            .face_rows()
            .any(GlyphRow::contains_window_fitted_video)
        {
            VerticalShiftPolicy::RequireUnshifted
        } else {
            VerticalShiftPolicy::AllowDownward
        }
    }

    /// The walker's stop for this plan.
    pub(crate) fn stop(&self) -> EditSyncStop {
        EditSyncStop {
            stop_charpos: self.stop_charpos,
            first_unchanged_y: self.first_unchanged_y,
            shift_policy: self.vertical_shift_policy(),
        }
    }
}

impl EditSyncStop {
    #[inline]
    pub(crate) const fn stop_charpos(self) -> usize {
        self.stop_charpos
    }

    /// Whether a row about to begin at `start` (window-relative `y`, matrix
    /// index `display_row_index`) is where the walk synchronizes.
    ///
    /// GNU stops when `IT_CHARPOS >= stop_pos`. Here the stop must be exact:
    /// a walk that overshoots `stop_pos` (text that became invisible or a
    /// display string spanning it) has no row to synchronize with, and just
    /// continues to the window bottom. So does a walk whose rows now take
    /// LESS room than before: the rows below would move up and leave space at
    /// the bottom that only a second walk could fill. A row the shift leaves
    /// partly below the window bottom is kept as it is, as GNU keeps it: a
    /// full layout lays out the partly visible last row in full too.
    #[cold]
    #[inline(never)]
    pub(crate) fn reached_at(
        &self,
        start: LayoutCharPos0,
        y: f32,
        display_row_index: usize,
    ) -> Option<EditSyncReached> {
        if usize::try_from(start.get()).ok() != Some(self.stop_charpos) {
            return None;
        }
        let dy = y - self.first_unchanged_y;
        match self.shift_policy {
            VerticalShiftPolicy::AllowDownward if dy < -0.5 => return None,
            VerticalShiftPolicy::RequireUnshifted
                if dy.abs() >= 0.5 || y.floor() != self.first_unchanged_y.floor() =>
            {
                // Shifting a row containing a window-fitted video (including
                // exact `|dy| == 0.5` where installers shift, or subpixel moves
                // crossing a pixel floor boundary) would keep stale fitted height.
                return None;
            }
            VerticalShiftPolicy::AllowDownward | VerticalShiftPolicy::RequireUnshifted => {}
        }
        Some(EditSyncReached {
            display_row_index,
            y,
        })
    }
}

/// The synchronized rows, placed: `(new matrix index, row)` plus their
/// snapshots and points, and the uniform shift they took.
pub(crate) struct EditSyncInstall {
    pub(crate) rows: Vec<(usize, MatrixRow)>,
    pub(crate) row_snapshots: Vec<DisplayRowSnapshot>,
    pub(crate) points: Vec<DisplayPointSnapshot>,
    pub(crate) point_rows: Option<neovm_core::window::DisplayPointRows>,
    pub(crate) display_strings: neovm_core::window::PresentedWindowDisplayStrings,
    /// Vertical shift in pixels (GNU `dy`); 0 when the rows kept their place.
    pub(crate) dy: f32,
}

impl EditSyncInstall {
    /// Numeric provenance for rows that moved vertically. GNU adjusts row y
    /// only when dy is nonzero (xdisp.c:23218-23222). Successful synchronization
    /// is recorded independently by the caller when this ledger is absent.
    #[inline]
    pub(crate) fn shift_ledger(&self) -> Option<(Vec<usize>, f32)> {
        if shift_skip_enabled() && self.dy == 0.0 {
            return None;
        }
        Some((self.rows.iter().map(|(index, _)| *index).collect(), self.dy))
    }
}

impl EditSyncPlan {
    /// Cost-only numeric indexing for edit synchronization. Off and every
    /// unproved mapping call the original installer; backward scroll callers
    /// retain `install`. Plans are attempt-owned, never shared mutable state.
    #[inline]
    pub(crate) fn install_edit(
        self,
        reached: EditSyncReached,
        bottom_y: f32,
        index_limit: usize,
    ) -> EditSyncInstall {
        if !dense_index::enabled() {
            return self.install(reached, bottom_y, index_limit);
        }
        let Some(dvpos) = i64::try_from(reached.display_row_index)
            .ok()
            .and_then(|reached| {
                i64::try_from(self.first_unchanged_index)
                    .ok()
                    .and_then(|first| reached.checked_sub(first))
            })
        else {
            return self.install(reached, bottom_y, index_limit);
        };
        let dy = reached.y - self.first_unchanged_y;
        let shift_y = dy.abs() >= 0.5;
        // Existing Still transfer keeps precedence, including its original
        // vector-storage/Arc identity and original visibility predicates.
        if edit_sync_still_enabled()
            && dvpos == 0
            && !shift_y
            && self.rows.placement_rows().iter().all(|(index, row)| {
                !row_clipped_at_bottom(row, row.pixel_y, bottom_y) && *index < index_limit
            })
        {
            return self.install(reached, bottom_y, index_limit);
        }
        let Some(kept) = dense_index::installation_map(
            self.rows.placement_rows(),
            dvpos,
            dy,
            shift_y,
            bottom_y,
            index_limit,
        ) else {
            return self.install(reached, bottom_y, index_limit);
        };
        dense_index::install(self, kept, dvpos, dy, shift_y, bottom_y, index_limit)
    }

    /// Place the candidates after a walk that synchronized at `reached`:
    /// every row moves by the same `dvpos`/`dy`, and rows pushed to or past
    /// the window-relative `bottom_y`, or to a matrix index at or past
    /// `index_limit` (the first bottom chrome row), are dropped.
    pub(crate) fn install(
        self,
        reached: EditSyncReached,
        bottom_y: f32,
        index_limit: usize,
    ) -> EditSyncInstall {
        #[cfg(test)]
        dense_index_test_support::note_legacy_install();
        let dvpos = reached.display_row_index as i64 - self.first_unchanged_index as i64;
        let dy = reached.y - self.first_unchanged_y;
        let shift_y = dy.abs() >= 0.5;
        let candidate_rows = self.rows.into_positioned();
        // Candidate positions are now shifted; snapshots were selected eagerly.
        // When GNU's dvpos/dy are zero and clipping removes nothing, their
        // placement needs no second
        // pass: keep the vectors and immutable point cells as they are.
        if edit_sync_still_enabled()
            && dvpos == 0
            && !shift_y
            && candidate_rows.iter().all(|(index, row)| {
                !row_clipped_at_bottom(row, row.pixel_y, bottom_y) && *index < index_limit
            })
        {
            return EditSyncInstall {
                rows: candidate_rows,
                row_snapshots: self.row_snapshots,
                points: self.points,
                point_rows: self.point_rows,
                display_strings: self.display_strings,
                dy: 0.0,
            };
        }
        let dy_px = dy.round() as i64;
        let mut kept = rustc_hash::FxHashMap::<i64, i64>::with_capacity_and_hasher(
            candidate_rows.len(),
            Default::default(),
        );
        let mut rows = Vec::with_capacity(candidate_rows.len());
        for (old_index, row) in candidate_rows {
            let new_y = row.pixel_y + if shift_y { dy } else { 0.0 };
            let Ok(new_index) = usize::try_from(old_index as i64 + dvpos) else {
                continue;
            };
            if row_clipped_at_bottom(&row, new_y, bottom_y) || new_index >= index_limit {
                continue;
            }
            kept.insert(old_index as i64, new_index as i64);
            #[cfg(test)]
            dense_index_test_support::note_install_insertion();
            let row = if shift_y {
                // A shift changes the row's placement, so the reuse is a copy
                // (the scroll replay pays the same; `RowPlacement` removes it).
                let mut shifted = GlyphRow::clone(&row);
                shifted.pixel_y = new_y;
                shifted.keep_appearance_of(&row);
                MatrixRow::new(shifted)
            } else {
                row
            };
            rows.push((new_index, row));
        }
        let row_snapshots = self
            .row_snapshots
            .into_iter()
            .filter_map(|mut snapshot| {
                let new_row = *kept.get(&snapshot.row)?;
                snapshot.row = new_row;
                if shift_y {
                    snapshot.y += dy_px;
                }
                Some(snapshot)
            })
            .collect();
        let points = self
            .points
            .into_iter()
            .filter_map(|mut point| {
                let new_row = *kept.get(&point.row)?;
                point.row = new_row;
                if shift_y {
                    point.y += dy_px;
                }
                Some(point)
            })
            .collect();
        let point_rows = self
            .point_rows
            .map(|points| neovm_core::window::DisplayPointRows {
                rows: points
                    .rows
                    .into_iter()
                    .filter_map(|row| {
                        let new_row = *kept.get(&row.row())?;
                        Some(row.replaced_placement(
                            new_row,
                            row.y() + if shift_y { dy_px } else { 0 },
                            0,
                        ))
                    })
                    .collect(),
            });
        let display_strings = self.display_strings.map_rows(|row| kept.get(&row).copied());
        EditSyncInstall {
            rows,
            row_snapshots,
            points,
            point_rows,
            display_strings,
            dy: if shift_y { dy } else { 0.0 },
        }
    }
}

/// Whether a row's pointer identities (mouse-face ranges, display
/// replacement anchors) move with a shift of the text at or after
/// `dirty_start`: they must lie entirely at or after it.
pub(crate) fn pointers_shiftable(row: &GlyphRow, dirty_start: i64) -> bool {
    row.pointer_appearances().iter().all(|appearance| {
        let identity = appearance.source;
        let range_ok = identity.kind != GlyphPointerSourceKind::Buffer
            || identity.range_start as i64 >= dirty_start;
        let anchor_ok = match identity.occurrence {
            GlyphPointerOccurrenceIdentity::BufferDisplayReplacement { anchor, .. } => {
                anchor as i64 >= dirty_start
            }
            _ => true,
        };
        range_ok && anchor_ok
    })
}

/// A retained row below an edit, re-keyed to post-edit buffer positions:
/// every position at or after `dirty_start` moves by `delta`, cursor
/// decoration is stripped. `delta == 0` is a refcount bump.
pub(crate) fn shift_row_positions(row: &MatrixRow, dirty_start: i64, delta: i64) -> MatrixRow {
    if delta == 0 {
        return if row.cursor_col.is_some() || row.cursor_type.is_some() {
            let mut stripped = GlyphRow::clone(row);
            stripped.cursor_col = None;
            stripped.cursor_type = None;
            stripped.keep_appearance_of(row);
            MatrixRow::new(stripped)
        } else {
            MatrixRow::clone(row)
        };
    }
    let source = row;
    let mut row = GlyphRow::clone(row);
    row.cursor_col = None;
    row.cursor_type = None;
    // Positions and cursor decoration only: it draws what it drew.
    row.keep_appearance_of(source);
    // Every enabled body row below the edit sits at a real buffer position
    // past the edit, so all of them move by the delta -- including empty
    // lines (which carry their line's charpos) and the trailing EOB
    // placeholder (which carries ZV, and ZV moves by `delta`). Glyphs that
    // map to no buffer position keep their sentinel.
    row.start_charpos = (row.start_charpos as i64 + delta) as usize;
    row.end_charpos = (row.end_charpos as i64 + delta) as usize;
    let from = dirty_start.max(0) as usize;
    for area in row.glyphs.iter_mut() {
        for glyph in area.iter_mut() {
            glyph.provenance = glyph.provenance.shifted_buffer_positions(from, delta);
        }
    }
    // String indices are row-local and do not move; replacement coverage is
    // occurrence-wide, so shift each row side-table entry exactly once.
    row.shift_string_source_buffer_positions(from, delta);
    // Pointer identities carry buffer positions too. The shifting API is
    // add-only; callers admit a negative delta only for pointer-free rows.
    if delta > 0 {
        row.shift_pointer_appearance_buffer_positions(dirty_start.max(0) as u64, delta as u64);
    }
    MatrixRow::new(row)
}

/// The snapshot rows and points of the retained rows in `indices`, re-keyed
/// to post-edit buffer positions (their `row`/`y` are left as they were).
pub(crate) fn shifted_snapshots(
    prev: &RetainedWindowMatrix,
    indices: &rustc_hash::FxHashSet<i64>,
    delta: i64,
) -> (
    Vec<DisplayRowSnapshot>,
    Vec<DisplayPointSnapshot>,
    Option<neovm_core::window::DisplayPointRows>,
    neovm_core::window::PresentedWindowDisplayStrings,
) {
    let shift = |p: LispCharPos1| {
        LispCharPos1::from_one_based_usize((p.to_one_based_usize() as i64 + delta) as usize)
    };
    let rows = prev
        .display_snapshot
        .rows
        .iter()
        .filter(|row| indices.contains(&row.row))
        .map(|row| {
            let mut row = row.clone();
            row.start_buffer_pos = row.start_buffer_pos.map(shift);
            row.end_buffer_pos = row.end_buffer_pos.map(shift);
            row.truncated_end_buffer_pos = row.truncated_end_buffer_pos.map(shift);
            row
        })
        .collect();
    let points = prev
        .display_snapshot
        .points
        .iter()
        .filter(|point| indices.contains(&point.row))
        .map(|point| {
            let mut point = point.clone();
            point.buffer_pos = shift(point.buffer_pos);
            point
        })
        .collect();
    let point_rows = prev.display_snapshot.point_rows.as_ref().map(|points| {
        neovm_core::window::DisplayPointRows {
            rows: points
                .rows
                .iter()
                .filter(|row| indices.contains(&row.row()))
                .map(|row| row.replaced_placement(row.row(), row.y(), delta))
                .collect(),
        }
    });
    let display_strings = prev
        .display_snapshot
        .display_strings
        .map_rows_and_positions(|row| indices.contains(&row).then_some(row), &shift);
    (rows, points, point_rows, display_strings)
}

/// Whether the body row `row` carries a box face anywhere: only then can its
/// final glyph's box-run ownership depend on the first character after it
/// (GNU `end_of_box_run_p`), which is what the edit replay's one-character
/// lookbehind protects.
pub(crate) fn row_has_boxed_glyph(row: &GlyphRow) -> bool {
    row.glyphs.iter().any(|area| {
        area.iter().any(|glyph| {
            glyph.box_vertical_edges != neomacs_display_protocol::face::BoxVerticalEdges::Unboxed
        })
    })
}

/// GNU's `try_window_id` give-ups that concern the rows BELOW an edit
/// (xdisp.c:22630-22700): `word-wrap` (21), bidi reordering with an
/// automatic paragraph direction (22) -- an edit can flip the direction of
/// the rest of its paragraph --, `line-spacing` (23), `show-trailing-whitespace`
/// (11) and a horizontal scroll (7). Numbered gutters (24) are declined too:
/// the retained key has no proof that normal/current-line faces are equal,
/// and a position shift cannot regenerate absolute, relative or visual
/// prefixes. The existing Prove path remains available where its newline-
/// equality guard proves that these row positions have not changed. A scroll
/// margin is refused too: a row pushed into it would make the full layout
/// scroll, which a replay never does.
pub(crate) fn sync_allowed(
    curr: &super::RetainedWindowKey,
    scroll_margin: ScrollMargin,
    buffer: &neovm_core::buffer::Buffer,
) -> bool {
    // An edit can rewrite the rest of a paragraph, changing its automatic
    // direction; a face-only overlay change cannot. Both of the edit-only
    // refusals therefore live here, not in the shared set below.
    curr.extra_line_spacing == 0.0
        && !super::mode_line_gate::bidi_auto_paragraph(buffer)
        && sync_layout_conditions(curr, scroll_margin)
}

/// Structural refusals shared by every synchronized replay, whatever moved:
/// wrapped rows need a full rewalk, numbered gutters carry point-dependent
/// prefixes, trailing whitespace adds buffer-dependent glyphs, and a
/// horizontal scroll or scroll margin would make the full layout shift rows
/// that a replay leaves in place.
pub(crate) fn sync_layout_conditions(
    curr: &super::RetainedWindowKey,
    scroll_margin: ScrollMargin,
) -> bool {
    !curr.word_wrap
        && !curr.display_line_numbers.enabled()
        && !curr.show_trailing_whitespace
        && curr.hscroll == 0
        && scroll_margin.is_zero()
}

/// Build the synchronization plan for an edit, or `None` when no old row
/// below the edit can be synchronized with.
///
/// `body` is the retained body rows in matrix order; rows `[..first_dirty]`
/// are reused verbatim by the caller.
#[inline]
#[cfg(test)]
pub(crate) fn plan(
    prev: &RetainedWindowMatrix,
    body: &[(usize, &MatrixRow)],
    first_dirty: usize,
    damage: EditDamage,
) -> Option<EditSyncPlan> {
    plan_positions(prev, body, first_dirty, damage.into())
}

/// Position-only synchronization. All borrowed rows belong to the caller's
/// immutable retained matrix; no source proof or mutator state is consumed.
#[cfg(test)]
pub(crate) fn plan_positions(
    prev: &RetainedWindowMatrix,
    body: &[(usize, &MatrixRow)],
    first_dirty: usize,
    damage: EditReplayPositions,
) -> Option<EditSyncPlan> {
    let body = RetainedEditBody::new(body, EditSyncBodyRowIndex::new(first_dirty))?;
    let first = conservative_frontier(prev, &body, damage)?;
    materialize_suffix(prev, RetainedSuffixRows(&body.rows[first.get()..]), damage)
}

fn conservative_frontier(
    prev: &RetainedWindowMatrix,
    retained: &RetainedEditBody<'_, '_>,
    damage: EditReplayPositions,
) -> Option<EditSyncBodyRowIndex> {
    let body = retained.rows;
    let first_dirty = retained.first_dirty.get();
    let delta = damage.delta();
    let dirty_start = damage.start();
    // GNU handles upward row shifts with a second walk at the window bottom
    // (xdisp.c:23237-23284). We have no such walk: a capped Sync attempt after
    // a proved removed line boundary ordinarily exhausts its horizon and
    // retries. Decline that plan before allocating candidates/checkpoints;
    // the existing newline proof then keeps the unchanged prefix and walks
    // the rest once. Replacements and widened/unknown property damage retain
    // the ordinary exact Sync/retry path: a negative net delta alone cannot
    // prove that a line boundary was removed.
    if delta < 0
        && damage.end_old().checked_add(delta) == Some(dirty_start)
        && prev.key.display_table.is_unset()
        && body
            .windows(2)
            .skip(first_dirty)
            .filter(|pair| {
                !pair[0].1.continued
                    && pair[0].1.string_sources().is_empty()
                    && pair[0].1.pointer_appearances().is_empty()
                    && pair[0].1.end_charpos.checked_add(1) == Some(pair[1].1.start_charpos)
            })
            .map(|pair| pair[0].1.end_charpos as i64)
            .find(|end| *end >= dirty_start)
            .is_some_and(|end| end < damage.end_old())
    {
        return None;
    }
    // `last_unchanged_pos_old` in 0-based terms: the first old position whose
    // character AND predecessor are both outside the change.
    let min_start = damage.end_old().checked_add(1)?;
    // GNU searches back from the last text row for the smallest row starting
    // at or after that position (xdisp.c:22364-22376). Row starts increase
    // down the window, so the first such row going forward is the same row.
    // Every enabled body row carries its real start -- an empty line its
    // line's position, the end-of-buffer rows ZV -- so none is skipped.
    let mut first_unchanged = (first_dirty + 1..body.len())
        .find(|&index| body[index].1.start_charpos as i64 >= min_start)?;
    // A continuation row depends on the row before it: move forward to the
    // next line start (xdisp.c:22944-22950).
    while first_unchanged < body.len() && body[first_unchanged - 1].1.continued {
        first_unchanged += 1;
    }
    if first_unchanged >= body.len() {
        return None;
    }
    Some(EditSyncBodyRowIndex::new(first_unchanged))
}

/// Prepare the union once; only the source walk can admit its earlier frontier.
/// The conservative planner's predecessor protection remains authoritative.
pub(crate) fn prepare_positions(
    prev: &RetainedWindowMatrix,
    body: RetainedEditBody<'_, '_>,
    damage: EditReplayPositions,
) -> Option<PreparedEditSuffix> {
    let conservative = conservative_frontier(prev, &body, damage)?;
    match independent_frontier(&body, conservative, damage) {
        Ok(candidate) => {
            let union = materialize_suffix(
                prev,
                RetainedSuffixRows(&body.rows[candidate.first.get()..]),
                damage,
            )?;
            Some(PreparedEditSuffix::with_independent_frontier(
                union,
                candidate.conservative,
            ))
        }
        Err(
            prepared_suffix::IndependentFrontierRefusal::NoPredecessor
            | prepared_suffix::IndependentFrontierRefusal::OutsideDamageBoundary
            | prepared_suffix::IndependentFrontierRefusal::SourceTopology
            | prepared_suffix::IndependentFrontierRefusal::BoxDependency
            | prepared_suffix::IndependentFrontierRefusal::SourceProvenance
            | prepared_suffix::IndependentFrontierRefusal::EndOfBuffer
            | prepared_suffix::IndependentFrontierRefusal::InvalidGeometry,
        ) => materialize_suffix(
            prev,
            RetainedSuffixRows(&body.rows[conservative.get()..]),
            damage,
        )
        .map(PreparedEditSuffix::from),
    }
}

/// Old source rows alone never authorize stopping. These gates only decide
/// which additional row may be admitted by a live independent-newline proof.
#[derive(Debug)]
struct IndependentFrontierCandidate {
    first: EditSyncBodyRowIndex,
    conservative: prepared_suffix::SuffixOrigin,
}

fn independent_frontier(
    body: &RetainedEditBody<'_, '_>,
    conservative: EditSyncBodyRowIndex,
    damage: EditReplayPositions,
) -> Result<IndependentFrontierCandidate, prepared_suffix::IndependentFrontierRefusal> {
    use prepared_suffix::IndependentFrontierRefusal as Refusal;
    let early = conservative
        .get()
        .checked_sub(1)
        .ok_or(Refusal::NoPredecessor)?;
    if early <= body.first_dirty.get() {
        return Err(Refusal::NoPredecessor);
    }
    let previous = body.rows[early - 1].1;
    let row = body.rows[early].1;
    let next = body.rows[conservative.get()].1;
    if i64::try_from(row.start_charpos).ok() != Some(damage.end_old()) {
        return Err(Refusal::OutsideDamageBoundary);
    }
    if row.ends_at_zv || !row.displays_text {
        return Err(Refusal::EndOfBuffer);
    }
    if previous.continued
        || row.continued
        || row.truncated_left
        || row.reversed_p
        || previous.end_charpos.checked_add(1) != Some(row.start_charpos)
        || row.end_charpos.checked_add(1) != Some(next.start_charpos)
    {
        return Err(Refusal::SourceTopology);
    }
    if row_has_boxed_glyph(previous) || row_has_boxed_glyph(row) {
        return Err(Refusal::BoxDependency);
    }
    if !previous.string_sources().is_empty()
        || !row.string_sources().is_empty()
        || !previous.pointer_appearances().is_empty()
        || !row.pointer_appearances().is_empty()
    {
        return Err(Refusal::SourceProvenance);
    }
    prepared_suffix::SuffixOrigin::from_row(EditSyncRowIndex::new(body.rows[early].0), row, damage)
        .ok_or(Refusal::InvalidGeometry)?;
    let conservative = prepared_suffix::SuffixOrigin::from_row(
        EditSyncRowIndex::new(body.rows[conservative.get()].0),
        next,
        damage,
    )
    .ok_or(Refusal::InvalidGeometry)?;
    Ok(IndependentFrontierCandidate {
        first: EditSyncBodyRowIndex::new(early),
        conservative,
    })
}

#[derive(Debug)]
struct RetainedSuffixRows<'slice, 'row>(&'slice [(usize, &'row MatrixRow)]);
impl<'slice, 'row> AsRef<[(usize, &'row MatrixRow)]> for RetainedSuffixRows<'slice, 'row> {
    fn as_ref(&self) -> &[(usize, &'row MatrixRow)] {
        self.0
    }
}

fn materialize_suffix(
    prev: &RetainedWindowMatrix,
    candidates: RetainedSuffixRows<'_, '_>,
    damage: EditReplayPositions,
) -> Option<EditSyncPlan> {
    let candidates = candidates.as_ref();
    let delta = damage.delta();
    let dirty_start = damage.start();
    // Pointer identities shift with the text only when they lie wholly after
    // the edit, and the shift is add-only: a delete needs pointer-free rows.
    if !candidates
        .iter()
        .all(|(_, row)| pointers_shiftable(row, dirty_start))
    {
        return None;
    }
    if delta < 0
        && !candidates
            .iter()
            .all(|(_, row)| row.pointer_appearances().is_empty())
    {
        return None;
    }
    let (first_index, first_row) = candidates[0];
    let stop_charpos = first_row.start_charpos as i64 + delta;
    let stop_charpos = usize::try_from(stop_charpos).ok()?;
    let shift_mode = candidate_rows::mode();
    if dense_index::enabled()
        && let Some(plan) = dense_index::plan(
            prev,
            candidates,
            dirty_start,
            delta,
            stop_charpos,
            shift_mode,
        )
    {
        return Some(plan);
    }
    #[cfg(test)]
    dense_index_test_support::note_legacy_plan();
    let mut indices =
        rustc_hash::FxHashSet::with_capacity_and_hasher(candidates.len(), Default::default());
    let rows = CandidateRows::prepare(
        candidates.iter().map(|&(index, row)| {
            indices.insert(index as i64);
            #[cfg(test)]
            dense_index_test_support::note_plan_insertion();
            (index, row)
        }),
        dirty_start,
        delta,
        shift_mode,
    );
    let (row_snapshots, points, point_rows, display_strings) =
        shifted_snapshots(prev, &indices, delta);
    Some(EditSyncPlan {
        stop_charpos,
        first_unchanged_index: first_index,
        first_unchanged_y: first_row.pixel_y,
        rows,
        row_snapshots,
        points,
        point_rows,
        display_strings,
    })
}

#[cfg(test)]
#[path = "tests/edit_sync_lazy_proof_policy_aliases_test.rs"]
mod lazy_proof_policy_aliases;

#[cfg(test)]
#[path = "tests/edit_sync_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/edit_sync_lazy_proof_selector_test.rs"]
mod lazy_proof_selector_tests;

#[cfg(test)]
#[path = "tests/edit_sync_policy_aliases_test.rs"]
mod edit_sync_policy_aliases_tests;

#[cfg(test)]
#[path = "tests/edit_sync_default_policy_test.rs"]
mod edit_sync_default_policy_tests;

#[cfg(test)]
#[path = "tests/edit_sync_lazy_proof_policy_absence_test.rs"]
mod lazy_proof_policy_absence;

#[cfg(test)]
#[path = "tests/edit_sync_dense_index_support.rs"]
pub(crate) mod dense_index_test_support;

#[cfg(test)]
#[path = "tests/edit_sync_fontify_coverage_support.rs"]
pub(crate) mod fontify_coverage_test_support;

#[cfg(test)]
#[path = "tests/edit_sync_clone_row_parity_test.rs"]
mod clone_row_parity_tests;
